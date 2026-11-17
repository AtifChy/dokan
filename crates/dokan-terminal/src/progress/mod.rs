mod buckets;
mod discovery;
mod layout;
mod output;
mod packages;
mod summary;
#[cfg(test)]
mod tests;
mod writer;

use std::{
    collections::{HashMap, HashSet},
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use buckets::BucketRow;
use console::Style;
use dokan_core::{
    BucketBatchEvent, BucketBatchObserver, BucketEvent, BucketObserver, DownloadEvent,
    DownloadObserver, DownloadState, InstallPackageEvent, InstallPackageObserver, InstallPhase,
    InstallPhaseObserver,
};
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use layout::RowLayout;
use packages::FetchRow;
pub use summary::{BatchAction, BucketChange, Outcome, batch_wording, update_wording};
pub use writer::ProgressWriter;

const REFRESH_HZ: u8 = 10;
const TICK_INTERVAL: Duration = Duration::from_millis(100);
const TICK_CHARS: &str = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ ";
const SPINNER_TEMPLATE: &str = "  {spinner:.cyan} {msg}";
const WAITING_TEMPLATE: &str = "    {msg}";
const COMMIT_TEMPLATE: &str = "{msg}";
/// Baseline gauge width before active rows reuse the elapsed-time columns.
const BAR_WIDTH: usize = 20;
const LABEL_WIDTH: usize = 24;
/// Right-aligned columns shared by all committed rows of a command.
/// Sized for paired transfer ranges like `115.6/318.4 MiB`.
const SIZE_WIDTH: usize = 16;
const TIME_WIDTH: usize = 6;
/// Columns between the label and size fields: gap, gauge, then another gap.
/// Active gauges may extend into unused elapsed-time columns. Committed rows
/// retain this base slot so their size and time fields keep their positions.
const GAUGE_SLOT: usize = BAR_WIDTH + 2;

#[derive(Clone)]
pub struct Progress {
    inner: Arc<Inner>,
}

struct Inner {
    multi: MultiProgress,
    rows: Mutex<Rows>,
    output: Mutex<output::Output>,
    target: Box<dyn Fn() -> ProgressDrawTarget + Send + Sync>,
    width: Box<dyn Fn() -> usize + Send + Sync>,
    enabled: bool,
    palette: Palette,
    active_style: ProgressStyle,
    waiting_style: ProgressStyle,
    committed_style: ProgressStyle,
}

#[derive(Default)]
struct Rows {
    /// Discovery stays editable until the update's total is known.
    discovery: Option<discovery::Discovery>,
    /// Resolved package labels in batch order, reused for install rows.
    labels: Vec<(String, String)>,
    /// Batch-wide label column so committed rows share aligned columns.
    max_label: usize,
    /// Waiting rows are formatted once after the complete announcement pass.
    fetch_ready: bool,
    fetch: HashMap<String, FetchRow>,
    suggestions: HashMap<String, String>,
    install: HashMap<String, ProgressBar>,
    operation_versions: HashMap<String, String>,
    active_package: Option<String>,
    operands: HashMap<PathBuf, String>,
    reported: HashSet<PathBuf>,
    bucket: HashMap<String, BucketRow>,
    finished: Vec<ProgressBar>,
}

/// Terminal attributes for manually composed committed and heading text.
/// Applied only on interactive stderr, honoring the console detection.
#[derive(Clone, Copy)]
struct Palette {
    colors: bool,
}

impl Palette {
    /// Wrap one text fragment in a styled attribute, or return it plain.
    fn wrap(self, style: Style, text: &str) -> String {
        style.force_styling(self.colors).apply_to(text).to_string()
    }

    /// Bold text for emphasized package names.
    fn bold(self, text: &str) -> String {
        self.wrap(Style::new().bold(), text)
    }

    /// Dim text for secondary details like versions, gauges and sizes.
    fn dim(self, text: &str) -> String {
        self.wrap(Style::new().dim(), text)
    }
}

/// Strip control characters from borrowed manifest strings before display.
fn sanitize(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).collect()
}

/// Binary byte sizes with two decimals, matching the reference layout.
fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes == 0 {
        return "0 B".to_owned();
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// Paired transfer progress shares one unit, like `0.9/1.7 MiB`.
fn ratio_text(bytes: u64, total: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut scale = 1.0f64;
    let mut unit = 0;
    let known = total.max(bytes) as f64;
    while known >= scale * 1024.0 && unit + 1 < UNITS.len() {
        scale *= 1024.0;
        unit += 1;
    }
    format!(
        "{:.1}/{:.1} {}",
        bytes as f64 / scale,
        total as f64 / scale,
        UNITS[unit]
    )
}

/// Draw a two-segment gauge at the width selected by the terminal layout.
fn bar_text(palette: Palette, bytes: u64, total: u64, width: usize) -> String {
    let fill = if total > 0 {
        let ratio = bytes as f64 / total as f64;
        (ratio * width as f64) as usize
    } else {
        0
    };
    let fill = fill.min(width);
    let segments = [
        (fill, palette.wrap(Style::new().cyan(), "━")),
        (
            usize::from(fill < width),
            palette.wrap(Style::new().cyan(), "╸"),
        ),
        (
            width.saturating_sub(fill + usize::from(fill < width)),
            palette.dim("━"),
        ),
    ];
    segments
        .into_iter()
        .map(|(count, text)| text.repeat(count))
        .collect()
}

/// Bold name and dim version padded to the batch-wide label column.
fn label_with(palette: Palette, name: &str, version: &str, max_label: usize) -> String {
    let mut label = palette.bold(name);
    if !version.is_empty() {
        label += &palette.dim(&format!(" {version}"));
    }
    label.push_str(
        &" ".repeat(
            max_label
                .max(LABEL_WIDTH)
                .saturating_sub(label_width(name, version)),
        ),
    );
    label
}

/// Match terminal display columns for opaque Unicode versions without allocating a label.
fn label_width(name: &str, version: &str) -> usize {
    console::measure_text_width(name)
        + console::measure_text_width(version)
        + usize::from(!version.is_empty())
}

/// Active transfer row: labels, the reserved gauge column and aligned bytes.
fn active_line(
    palette: Palette,
    layout: RowLayout,
    name: &str,
    version: &str,
    bytes: u64,
    total: Option<u64>,
) -> String {
    let gauge = total.filter(|total| *total > 0).map(|total| (bytes, total));
    let size = match total.filter(|total| *total > 0) {
        Some(total) => ratio_text(bytes, total),
        None => size_text(bytes),
    };
    layout.line(palette, name, version, gauge, &palette.dim(&size), None)
}

/// Committed success row: check, labels, reserved gauge and ordered columns.
fn success_line(
    palette: Palette,
    layout: RowLayout,
    name: &str,
    version: &str,
    size: Option<&str>,
    started: Option<Instant>,
) -> String {
    format!(
        "  {} {}",
        palette.wrap(Style::new().green(), "✔"),
        layout.line(
            palette,
            name,
            version,
            None,
            &palette.dim(size.unwrap_or("")),
            started.map(|started| started.elapsed())
        )
    )
}

/// Keep short failures in the detail column and preserve longer reasons below the label.
fn failure_line(
    palette: Palette,
    layout: RowLayout,
    name: &str,
    version: &str,
    reason: Option<&str>,
) -> String {
    format!(
        "  {} {}",
        palette.wrap(Style::new().red(), "✘"),
        layout.line(
            palette,
            name,
            version,
            None,
            &palette.wrap(Style::new().red(), reason.unwrap_or("")),
            None
        )
    )
}

/// Elapsed seconds with one decimal, right-aligned in the shared time column.
fn time_text(elapsed: Duration) -> String {
    format!("{:>TIME_WIDTH$}", format!("{:.1}s", elapsed.as_secs_f64()))
}

impl Progress {
    /// Apply the same terminal budget to package, bucket and completed rows.
    fn layout(&self, max_label: usize) -> RowLayout {
        RowLayout::new(max_label, (self.inner.width)())
    }

    /// Select the coordinated terminal path without changing redirected output.
    pub fn enabled(&self) -> bool {
        self.inner.enabled
    }

    /// Retain one terminal reporting error until the caller finishes its mutations.
    pub fn take_output_error(&self) -> Option<io::Error> {
        self.inner
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take_error()
    }

    /// Write a persistent terminal record above the current active row.
    pub fn message(&self, text: &str) {
        if self.inner.enabled {
            self.inner
                .output
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .line(&self.inner.multi, text);
        }
    }

    /// Put dim error details beneath completed rows with dim red prefixes.
    pub fn error(&self, text: &str) {
        self.detail(text, false);
    }

    /// Retain manifest suggestions until the matching package reports a successful install.
    pub fn register_suggestion(&self, name: &str, suggestion: &str) {
        if self.inner.enabled {
            self.inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .suggestions
                .insert(sanitize(name), sanitize(suggestion));
        }
    }

    /// Show recipe suggestions above the error in subdued yellow when colors are enabled.
    fn suggestion(&self, text: &str) {
        if !self.inner.enabled {
            return;
        }
        {
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.preserve_finished(&mut rows);
        }
        let text = self.inner.palette.wrap(
            Style::new().yellow().dim(),
            &format!("suggest: {}", sanitize(text)),
        );
        let columns = self.block_columns();
        self.inner
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .raw(
                &self.inner.multi,
                text.as_bytes(),
                true,
                output::BlockStyle {
                    colors: self.inner.palette.colors,
                    prefix: output::PrefixStyle::Suggestion,
                    dim_text: false,
                },
                columns,
            );
    }

    /// Keep dim warning details beneath the result without marking it as a failure.
    pub fn warning(&self, text: &str) {
        self.detail(&format!("warning: {text}"), true);
    }

    /// Preserve completed rows before writing outcome-styled diagnostic lines.
    fn detail(&self, text: &str, succeeded: bool) {
        if !self.inner.enabled {
            return;
        }
        {
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.preserve_finished(&mut rows);
        }
        let style = output::BlockStyle {
            colors: self.inner.palette.colors,
            prefix: if succeeded {
                output::PrefixStyle::Success
            } else {
                output::PrefixStyle::Failure
            },
            dim_text: true,
        };
        let columns = self.block_columns();
        if self.discovery_detail(text, style, columns) {
            return;
        }
        self.inner
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .raw(&self.inner.multi, text.as_bytes(), true, style, columns);
    }

    /// Keep output text within the completed row's content columns.
    fn block_columns(&self) -> usize {
        let max_label = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .max_label;
        let columns = max_label.max(LABEL_WIDTH) + GAUGE_SLOT + SIZE_WIDTH;
        columns
            .min((self.inner.width)().saturating_sub(output::PREFIX_COLUMNS))
            .max(1)
    }

    /// Capture original operands for contextual reports from a borrowed recipe result.
    pub fn register_operand(&self, path: &Path, label: &str) {
        if self.inner.enabled {
            self.inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .operands
                .insert(path.to_owned(), label.to_owned());
        }
    }

    /// Avoid replaying an outcome already delivered by the package observer.
    pub fn was_reported(&self, path: &Path) -> bool {
        self.inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .reported
            .contains(path)
    }

    /// Determine the shared label column before a mutation batch starts.
    pub fn register_labels<'a>(&self, names: impl IntoIterator<Item = &'a str>) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for name in names {
            rows.max_label = rows
                .max_label
                .max(console::measure_text_width(&sanitize(name)));
        }
    }

    /// Start one package or bucket operation using the shared row layout.
    pub fn operation(&self, name: &str, status: &str) {
        if self.inner.enabled {
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.start_operation(&mut rows, &sanitize(name), "", status);
        }
    }

    /// Update real operation boundaries without replacing the active spinner.
    pub fn operation_status(&self, name: &str, status: &str) {
        if !self.inner.enabled {
            return;
        }
        let rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.update_operation(&rows, &sanitize(name), status);
    }

    /// Commit a refreshed bucket row as soon as its Git work settles, then place
    /// the full error beneath it. Cancellation keeps the failure mark without a
    /// reason because the run reports it once. Targets cancelled before dispatch
    /// never announced a row, so they receive their final row here.
    fn settle_bucket_row(&self, name: &str, failed: bool, error: Option<String>) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let name = sanitize(name);
        if !rows.install.contains_key(&name) {
            let status = if failed { "failed" } else { "updated" };
            self.start_operation(&mut rows, &name, "", status);
        }
        let outcome = if failed { Err(None) } else { Ok(()) };
        self.settle_install(&mut rows, &name, outcome);
        self.preserve_finished(&mut rows);
        drop(rows);
        if let Some(error) = error {
            self.error(&format!("error: {name}: {error}"));
        }
    }

    /// Commit one mutation result without conflating a missing reason with success.
    pub fn finish_operation(&self, name: &str, ok: bool) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.settle_install(
            &mut rows,
            &sanitize(name),
            if ok { Ok(()) } else { Err(None) },
        );
    }

    /// Commit a preflight install failure row before placing its diagnostic beneath it.
    pub fn failed_install(&self, name: &str, detail: &str) {
        self.operation(name, "installing");
        self.finish_operation(name, false);
        self.error(detail);
    }

    /// Remove a transient index status without adding a second persistent bucket result.
    pub fn discard_operation(&self, name: &str) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let name = sanitize(name);
        rows.operation_versions.remove(&name);
        if let Some(bar) = rows.install.remove(&name) {
            bar.disable_steady_tick();
            bar.finish_and_clear();
            self.inner.multi.remove(&bar);
        }
    }

    /// Keep prior completed records in history before starting the next active row.
    fn start_operation(&self, rows: &mut Rows, name: &str, version: &str, status: &str) {
        if rows.install.is_empty() {
            self.preserve_finished(rows);
        }
        rows.max_label = rows.max_label.max(label_width(name, version));
        rows.operation_versions
            .insert(name.to_owned(), version.to_owned());
        rows.install.insert(name.to_owned(), self.new_bar());
        self.update_operation(rows, name, status);
    }

    /// Script names and operation statuses occupy the shared detail column.
    fn update_operation(&self, rows: &Rows, name: &str, status: &str) {
        self.update_operation_gauge(rows, name, status, None);
    }

    /// Render known phase counts through the same gauge layout used by bucket clones.
    fn update_operation_gauge(
        &self,
        rows: &Rows,
        name: &str,
        status: &str,
        gauge: Option<(u64, u64)>,
    ) {
        if let Some(bar) = rows.install.get(name) {
            let version = rows
                .operation_versions
                .get(name)
                .map(String::as_str)
                .unwrap_or("");
            let line = self.layout(rows.max_label).line(
                self.inner.palette,
                name,
                version,
                gauge,
                &self.inner.palette.dim(status),
                None,
            );
            bar.set_message(line);
        }
    }

    /// Show captured script text without hiding authored messages or blank lines.
    fn process_output(&self, output: &dokan_core::ProcessOutput, succeeded: bool) {
        let truncated = output.stdout.truncated() || output.stderr.truncated();
        if output.stdout.tail.is_empty() && output.stderr.tail.is_empty() && !truncated {
            return;
        }
        let columns = self.block_columns();
        let mut writer = self
            .inner
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let style = output::BlockStyle {
            colors: self.inner.palette.colors,
            prefix: if succeeded {
                output::PrefixStyle::Success
            } else {
                output::PrefixStyle::Failure
            },
            dim_text: succeeded,
        };
        writer.raw(
            &self.inner.multi,
            &output.stdout.tail,
            false,
            style,
            columns,
        );
        writer.raw(&self.inner.multi, &output.stderr.tail, true, style, columns);
        if truncated {
            writer.line(
                &self.inner.multi,
                "    warning: script output was truncated",
            );
        }
    }

    /// Preserve available failure output before rendering the contextual error once.
    fn operation_error(&self, operand: Option<&str>, error: &dokan_core::InstallError) {
        if matches!(error, dokan_core::InstallError::Cancelled) {
            // Cancellation is reported once for the whole run, so no row detail repeats it.
            return;
        }
        if let Some(output) = error.output() {
            self.process_output(output, false);
        }
        let redundant_operand = match error {
            dokan_core::InstallError::State(
                dokan_core::StateError::AlreadyInstalled { name }
                | dokan_core::StateError::NotInstalled { name }
                | dokan_core::StateError::Name { name }
                | dokan_core::StateError::Hooks { name },
            )
            | dokan_core::InstallError::Duplicate { name } => {
                operand.is_some_and(|operand| operand.eq_ignore_ascii_case(name))
            }
            _ => false,
        };
        if let Some(operand) = operand.filter(|_| !redundant_operand) {
            self.error(&format!("error: {operand}: {error}"));
        } else {
            self.error(&format!("error: {error}"));
        }
    }

    /// Keep output, integrity notices and cache warnings beside their package result.
    fn package_report(&self, package: &dokan_core::InstalledPackage) {
        let suggestion = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .suggestions
            .remove(&package.record.name);
        if let Some(suggestion) = suggestion {
            self.suggestion(&suggestion);
        }
        if let Some(output) = &package.script_output {
            self.process_output(output, true);
        }
        for (index, reason) in &package.record.unverified_artifacts {
            let reason = match reason {
                dokan_core::UnverifiedReason::MissingHash => "no hash was supplied",
                dokan_core::UnverifiedReason::Nightly => "nightly build",
                dokan_core::UnverifiedReason::ExplicitSkip => {
                    "hash checking was explicitly skipped"
                }
            };
            self.warning(&format!(
                "{} download {} is unverified: {reason}",
                package.record.name,
                index + 1
            ));
        }
        for notice in &package.notices {
            self.warning(notice);
        }
    }

    /// Draw only on interactive stderr, independently of diagnostic filtering.
    /// Colors follow console's stderr spec, liking NO_COLOR and CLICOLOR rules.
    pub fn new() -> Result<Self, indicatif::style::TemplateError> {
        let target = || ProgressDrawTarget::stderr_with_hz(REFRESH_HZ);
        let enabled =
            io::stderr().is_terminal() && io::stdout().is_terminal() && !target().is_hidden();
        let colors = enabled && console::colors_enabled_stderr();
        Self::with_flags(target, enabled, colors, || {
            usize::from(console::Term::stderr().size().1)
        })
    }

    /// Keep quiet commands free of progress callbacks and routine notices.
    pub fn quiet() -> Result<Self, indicatif::style::TemplateError> {
        Self::with_flags(ProgressDrawTarget::hidden, false, false, || 80)
    }

    /// Test-friendly constructor with manual colors off and a fixed draw target.
    #[cfg(test)]
    fn with_target(
        target: impl Fn() -> ProgressDrawTarget + Send + Sync + 'static,
        enabled: bool,
    ) -> Result<Self, indicatif::style::TemplateError> {
        Self::with_flags(target, enabled, false, || 80)
    }

    /// Share one progress owner between downloads, phases and diagnostic writes.
    fn with_flags(
        target: impl Fn() -> ProgressDrawTarget + Send + Sync + 'static,
        enabled: bool,
        colors: bool,
        width: impl Fn() -> usize + Send + Sync + 'static,
    ) -> Result<Self, indicatif::style::TemplateError> {
        Ok(Self {
            inner: Arc::new(Inner {
                multi: MultiProgress::with_draw_target(target()),
                rows: Mutex::new(Rows::default()),
                output: Mutex::new(output::Output::default()),
                target: Box::new(target),
                width: Box::new(width),
                enabled,
                palette: Palette { colors },
                active_style: ProgressStyle::with_template(SPINNER_TEMPLATE)?
                    .tick_chars(TICK_CHARS),
                waiting_style: ProgressStyle::with_template(WAITING_TEMPLATE)?,
                committed_style: ProgressStyle::with_template(COMMIT_TEMPLATE)?,
            }),
        })
    }

    /// Avoid progress callbacks entirely for redirected stderr or unsupported terminals.
    pub fn observer(&self) -> Option<DownloadObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |event: DownloadEvent<'_>| progress.update(event)) as DownloadObserver
        })
    }

    /// Number ordinary installation phases from the first step.
    pub fn phase_observer(&self) -> Option<InstallPhaseObserver> {
        self.phase_observer_after(0)
    }

    /// Continue package numbering once update discovery has found work to perform.
    pub fn phase_observer_after(&self, preceding_steps: usize) -> Option<InstallPhaseObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |phase| match phase {
                InstallPhase::Preparing => {
                    progress.resolve_discovery_total(preceding_steps + 3);
                    progress.step(
                        preceding_steps + 1,
                        preceding_steps + 3,
                        "Preparing packages",
                    );
                }
                InstallPhase::Fetching => progress.step(
                    preceding_steps + 2,
                    preceding_steps + 3,
                    "Fetching packages",
                ),
                InstallPhase::Installing => {
                    progress.commit_cached();
                    progress.step(
                        preceding_steps + 3,
                        preceding_steps + 3,
                        "Installing packages",
                    );
                }
            }) as InstallPhaseObserver
        })
    }

    /// Receive per-package identity and outcomes without rendering text in the core.
    pub fn package_observer(&self) -> Option<InstallPackageObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |event: InstallPackageEvent<'_>| progress.on_package(event))
                as InstallPackageObserver
        })
    }

    /// Route bucket clone observations to one terminal row keyed by bucket name.
    pub fn bucket_observer(&self, name: &str) -> Option<BucketObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            let name = sanitize(name);
            Arc::new(move |event: BucketEvent| progress.on_bucket(&name, event)) as BucketObserver
        })
    }

    /// Keep each bucket's phase gauge on its existing row, committing the row when
    /// that bucket's Git work settles.
    pub fn refresh_batch_observer(&self) -> Option<BucketBatchObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |event: BucketBatchEvent<'_>| match event {
                BucketBatchEvent::Started { name, .. } => progress.operation(name, "updating"),
                BucketBatchEvent::Progress { name, event, .. } => {
                    progress.refresh_operation(name, event);
                }
                BucketBatchEvent::Completed { name, result, .. } => {
                    // Cancellation is reported once for the whole run, so the row stays bare.
                    let failed = result.is_err();
                    let error = result
                        .as_ref()
                        .err()
                        .filter(|error| !matches!(error, dokan_core::BucketError::Cancelled))
                        .map(ToString::to_string);
                    progress.settle_bucket_row(name, failed, error)
                }
            }) as BucketBatchObserver
        })
    }

    /// Commit a clone row after the caller learned clone success or failure.
    pub fn finish_bucket(&self, name: &str, ok: bool) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(mut row) = rows.bucket.remove(name) else {
            return;
        };
        self.preserve_finished(&mut rows);
        if !row.attached {
            // A detached row joins only for its final committed frame.
            self.attach_bucket_bar(&mut row);
        }
        let width = console::measure_text_width(name);
        // Checkout rows report the file total; transfer rows report pack bytes.
        let size = if row.files > 0 {
            format!("{} files", row.files)
        } else {
            size_text(row.bytes)
        };
        let line = if ok {
            success_line(
                self.inner.palette,
                self.layout(width),
                name,
                "",
                Some(&size),
                Some(row.started),
            )
        } else {
            failure_line(self.inner.palette, self.layout(width), name, "", None)
        };
        row.bar.disable_steady_tick();
        row.bar.set_style(self.inner.committed_style.clone());
        row.bar.finish_with_message(line);
        rows.finished.push(row.bar);
        // Freeze the committed line at once, so subsequent raw stdout output or
        // the outcome line never interleaves with a live drawing region.
        self.preserve_finished(&mut rows);
    }

    /// Print persistent headings without changing machine-readable command output.
    pub fn step(&self, index: usize, total: usize, label: &str) {
        self.step_with_total(index, &total.to_string(), label);
    }

    /// Keep discovery numbered before the remaining work and total are known.
    pub fn step_unknown_total(&self, index: usize, label: &str) {
        self.discovery_step(index, label);
    }

    /// Share heading styling for known totals and update discovery's unknown total.
    fn step_with_total(&self, index: usize, total: &str, label: &str) {
        if self.inner.enabled {
            let heading = self.step_text(index, total, label);
            self.write_heading(&heading);
        }
    }

    /// Keep editable and committed headings identical apart from their total.
    fn step_text(&self, index: usize, total: &str, label: &str) -> String {
        let palette = self.inner.palette;
        format!(
            "{bracket}{index}{slash}{total}{close} {label}",
            bracket = palette.bold("["),
            index = palette.wrap(Style::new().cyan(), &index.to_string()),
            slash = palette.bold("/"),
            total = palette.bold(total),
            close = palette.bold("]"),
            label = palette.bold(label),
        )
    }

    /// Commit completed rows before the next heading enters terminal history.
    fn write_heading(&self, heading: &str) {
        {
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.preserve_finished(&mut rows);
        }
        self.message(heading);
    }

    /// Buffer each tracing record before writing above the active progress rows.
    pub fn writer(&self) -> ProgressWriter {
        ProgressWriter::new(self.inner.multi.clone())
    }

    /// Clear abandoned rows so committed labels stay aligned across commands.
    pub fn session(&self) -> Session {
        self.clear();
        self.inner
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .begin_session();
        Session {
            progress: self.clone(),
            started: Instant::now(),
        }
    }

    /// Start a spinner bar enabled for steady redraws while its row is active.
    fn new_bar(&self) -> ProgressBar {
        let bar = self.inner.multi.add(ProgressBar::new_spinner());
        bar.set_style(self.inner.active_style.clone());
        bar.enable_steady_tick(TICK_INTERVAL);
        bar
    }

    /// Leave indicatif's finished drawing in history before later headings or raw output.
    /// Detach the native draw target before releasing handles, avoiding zombie redraws.
    fn preserve_finished(&self, rows: &mut Rows) {
        if rows.finished.is_empty() || rows.discovery.is_some() {
            return;
        }
        self.inner
            .multi
            .set_draw_target(ProgressDrawTarget::hidden());
        for bar in rows.finished.drain(..) {
            self.inner.multi.remove(&bar);
        }
        self.inner.multi.set_draw_target((self.inner.target)());
    }

    /// Clear unfinished rows while retaining committed records already in history.
    fn clear(&self) {
        self.finish_discovery();
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (_, row) in rows.fetch.drain() {
            if !row.committed {
                row.bar.disable_steady_tick();
                row.bar.finish_and_clear();
                self.inner.multi.remove(&row.bar);
            }
        }
        for (_, bar) in rows.install.drain() {
            bar.disable_steady_tick();
            bar.finish_and_clear();
            self.inner.multi.remove(&bar);
        }
        for (_, row) in rows.bucket.drain() {
            row.bar.disable_steady_tick();
            row.bar.finish_and_clear();
            self.inner.multi.remove(&row.bar);
        }
        self.preserve_finished(&mut rows);
        rows.labels.clear();
        rows.max_label = 0;
        rows.fetch_ready = false;
        rows.operation_versions.clear();
        rows.active_package = None;
        rows.operands.clear();
        rows.reported.clear();
        rows.suggestions.clear();
    }
}

pub struct Session {
    progress: Progress,
    started: Instant,
}

impl Session {
    /// Print persistent outcome lines only on interactive stderr.
    pub fn finish_with(self, outcome: Outcome<'_>) {
        self.progress.clear();
        if self.progress.inner.enabled {
            let palette = self.progress.inner.palette;
            let (reporting_failed, has_content) = {
                let output = self
                    .progress
                    .inner
                    .output
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                (output.failed(), output.has_content())
            };
            let outcome = if reporting_failed {
                outcome.reporting_failed()
            } else {
                outcome
            };
            let line = outcome.line(palette, self.started.elapsed());
            self.progress.message(&if has_content {
                format!("\n{line}")
            } else {
                line
            });
        }
    }
}

impl Drop for Session {
    /// Remove unfinished rows without erasing headings or completed package records.
    fn drop(&mut self) {
        self.progress.clear();
    }
}
