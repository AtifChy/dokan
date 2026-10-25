#[cfg(test)]
mod tests;
mod writer;

use console::Style;
use dokan_core::{
    BucketEvent, BucketObserver, DownloadEvent, DownloadObserver, DownloadState,
    InstallPackageEvent, InstallPackageObserver, InstallPhase, InstallPhaseObserver,
};
use indicatif::{HumanDuration, MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use std::{
    collections::HashMap,
    io::{self, IsTerminal},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) use writer::ProgressWriter;

const REFRESH_HZ: u8 = 10;
const TICK_INTERVAL: Duration = Duration::from_millis(100);
const TICK_CHARS: &str = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ ";
const SPINNER_TEMPLATE: &str = "  {spinner:.cyan} {msg}";
const WAITING_TEMPLATE: &str = "    {msg}";
const COMMIT_TEMPLATE: &str = "{msg}";
/// Fixed gauge so every active line matches the reference layout exactly.
const BAR_WIDTH: usize = 20;
/// Right-aligned columns shared by all committed rows of a command.
/// Sized for paired transfer ranges like `115.6/318.4 MiB`.
const SIZE_WIDTH: usize = 16;
const TIME_WIDTH: usize = 6;
/// Columns between the label and size fields: gap, gauge, then another gap.
/// Active rows show the gap around the gauge; committed rows blank the whole
/// slot so size, reason and time columns never move while transfers run.
const GAUGE_SLOT: usize = BAR_WIDTH + 2;

#[derive(Clone)]
pub(crate) struct Progress {
    inner: Arc<Inner>,
}

struct Inner {
    multi: MultiProgress,
    rows: Mutex<Rows>,
    target: Box<dyn Fn() -> ProgressDrawTarget + Send + Sync>,
    enabled: bool,
    palette: Palette,
    active_style: ProgressStyle,
    waiting_style: ProgressStyle,
    committed_style: ProgressStyle,
}

#[derive(Default)]
struct Rows {
    /// Resolved package labels in batch order, reused for install rows.
    labels: Vec<(String, String)>,
    /// Batch-wide label column so committed rows share aligned columns.
    max_label: usize,
    /// Waiting rows are formatted once after the complete announcement pass.
    fetch_ready: bool,
    fetch: HashMap<String, FetchRow>,
    install: HashMap<String, ProgressBar>,
    bucket: HashMap<String, BucketRow>,
    finished: Vec<ProgressBar>,
}

/// Clone stages sharing one live row until checkout starts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum BucketPhase {
    Connecting,
    Receiving,
    Indexing,
    Deltas,
    Checkout,
}

/// One bucket clone observation mapped to a single terminal row.
struct BucketRow {
    bar: ProgressBar,
    /// Whether the bar already joined the multi and can render.
    attached: bool,
    started: Instant,
    bytes: u64,
    /// Whether the checkout step heading already printed for this row.
    checkout_step: bool,
    /// Checked-out file total from the latest checkout event.
    files: usize,
    /// Phase this row's gauge currently renders.
    phase: BucketPhase,
}

struct FetchRow {
    bar: ProgressBar,
    label: String,
    version: String,
    /// usize::MAX commits on any Complete when batch sizes are unknown.
    downloads: usize,
    /// Fully cached artifact count, used for the shared committed column text.
    cached: usize,
    started: Option<Instant>,
    artifacts: HashMap<usize, (u64, Option<u64>, bool)>,
    bytes: u64,
    total: Option<u64>,
    committed: bool,
}

impl FetchRow {
    /// A row created outside a known batch commits on its next terminal event.
    fn new(
        bar: ProgressBar,
        label: String,
        version: String,
        cached: usize,
        downloads: usize,
    ) -> Self {
        Self {
            bar,
            label,
            version,
            cached,
            downloads,
            started: None,
            artifacts: HashMap::new(),
            bytes: 0,
            total: None,
            committed: false,
        }
    }

    /// Count a terminal transfer and report whether its whole package settled.
    fn settled(&mut self, index: usize) -> bool {
        let entry = self.artifacts.entry(index).or_insert((0, None, false));
        entry.2 = true;
        self.downloads == usize::MAX
            || self.artifacts.values().filter(|(_, _, done)| *done).count() == self.downloads
    }

    /// Sum absolute per-artifact snapshots and keep unknown totals unset.
    fn aggregate(&self) -> (u64, Option<u64>) {
        let bytes = self.artifacts.values().map(|(bytes, _, _)| bytes).sum();
        let total = if self.artifacts.values().all(|(_, total, _)| total.is_some()) {
            Some(
                self.artifacts
                    .values()
                    .map(|(_, total, _)| total.unwrap_or(0))
                    .sum(),
            )
        } else {
            None
        };
        (bytes, total)
    }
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

/// Fixed-width two-segment gauge with a half-block tip like the reference.
fn bar_text(palette: Palette, bytes: u64, total: u64) -> String {
    let fill = if total > 0 {
        let ratio = bytes as f64 / total as f64;
        (ratio * BAR_WIDTH as f64) as usize
    } else {
        0
    };
    let fill = fill.min(BAR_WIDTH);
    let segments = [
        (fill, palette.wrap(Style::new().cyan(), "━")),
        (
            usize::from(fill < BAR_WIDTH),
            palette.wrap(Style::new().cyan(), "╸"),
        ),
        (
            BAR_WIDTH.saturating_sub(fill + usize::from(fill < BAR_WIDTH)),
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
    let plain = if version.is_empty() {
        name.to_owned()
    } else {
        format!("{name} {version}")
    };
    let mut label = palette.bold(name);
    if !version.is_empty() {
        label += &palette.dim(&format!(" {version}"));
    }
    label.push_str(&" ".repeat(max_label.saturating_sub(plain.chars().count())));
    label
}

/// Active transfer row: labels, the reserved gauge column and aligned bytes.
fn active_line(
    palette: Palette,
    max_label: usize,
    name: &str,
    version: &str,
    bytes: u64,
    total: Option<u64>,
) -> String {
    let mut line = label_with(palette, name, version, max_label);
    line.push_str(&" ".repeat(GAUGE_SLOT - BAR_WIDTH - 1));
    if let Some(total) = total.filter(|total| *total > 0) {
        line.push_str(&bar_text(palette, bytes, total));
    } else {
        // Unknown transfers keep the shared column layout with blank gauge.
        line.push_str(&" ".repeat(BAR_WIDTH));
    }
    line.push(' ');
    let size = match total.filter(|total| *total > 0) {
        Some(total) => ratio_text(bytes, total),
        None => size_text(bytes),
    };
    line.push_str(&palette.dim(&format!("{size:>SIZE_WIDTH$}")));
    line
}

/// Committed success row: check, labels, reserved gauge and ordered columns.
fn success_line(
    palette: Palette,
    max_label: usize,
    name: &str,
    version: &str,
    size: Option<&str>,
    started: Option<Instant>,
) -> String {
    let mut line = format!(
        "  {} {}",
        palette.wrap(Style::new().green(), "✔"),
        label_with(palette, name, version, max_label)
    );
    if let Some(size) = size
        && !size.is_empty()
    {
        line.push_str(&" ".repeat(GAUGE_SLOT));
        line.push_str(&palette.dim(&format!("{size:>SIZE_WIDTH$}")));
    }
    if let Some(started) = started {
        line.push_str("  ");
        line.push_str(&palette.dim(&time_text(started.elapsed())));
    }
    line
}

/// Committed failure row that keeps its visible reason in the size column.
fn failure_line(
    palette: Palette,
    max_label: usize,
    name: &str,
    version: &str,
    reason: Option<&str>,
) -> String {
    let mut line = format!(
        "  {} {}",
        palette.wrap(Style::new().red(), "✘"),
        label_with(palette, name, version, max_label)
    );
    if let Some(reason) = reason
        && !reason.is_empty()
    {
        line.push_str(&" ".repeat(GAUGE_SLOT));
        line.push_str(&palette.wrap(Style::new().red(), &format!("{reason:>SIZE_WIDTH$}")));
    }
    line
}

/// Elapsed seconds with one decimal, right-padded to the shared time column.
fn time_text(elapsed: Duration) -> String {
    format!("{:>TIME_WIDTH$}", format!("{:.1}s", elapsed.as_secs_f64()))
}

impl Progress {
    /// Draw only on interactive stderr, independently of diagnostic filtering.
    /// Colors follow console's stderr spec, liking NO_COLOR and CLICOLOR rules.
    pub(crate) fn new() -> Result<Self, indicatif::style::TemplateError> {
        let target = || ProgressDrawTarget::stderr_with_hz(REFRESH_HZ);
        let enabled = io::stderr().is_terminal() && !target().is_hidden();
        let colors = enabled && console::colors_enabled_stderr();
        Self::with_flags(target, enabled, colors)
    }

    /// Test-friendly constructor with manual colors off and a fixed draw target.
    #[cfg(test)]
    fn with_target(
        target: impl Fn() -> ProgressDrawTarget + Send + Sync + 'static,
        enabled: bool,
    ) -> Result<Self, indicatif::style::TemplateError> {
        Self::with_flags(target, enabled, false)
    }

    /// Share one progress owner between downloads, phases and diagnostic writes.
    fn with_flags(
        target: impl Fn() -> ProgressDrawTarget + Send + Sync + 'static,
        enabled: bool,
        colors: bool,
    ) -> Result<Self, indicatif::style::TemplateError> {
        Ok(Self {
            inner: Arc::new(Inner {
                multi: MultiProgress::with_draw_target(target()),
                rows: Mutex::new(Rows::default()),
                target: Box::new(target),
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
    pub(crate) fn observer(&self) -> Option<DownloadObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |event: DownloadEvent<'_>| progress.update(event)) as DownloadObserver
        })
    }

    /// Map installation boundaries to the same numbered steps used by install.
    pub(crate) fn phase_observer(&self) -> Option<InstallPhaseObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |phase| match phase {
                InstallPhase::Preparing => progress.step(1, 3, "Preparing packages"),
                InstallPhase::Fetching => progress.step(2, 3, "Fetching packages"),
                InstallPhase::Installing => {
                    progress.commit_cached();
                    progress.step(3, 3, "Installing packages");
                }
            }) as InstallPhaseObserver
        })
    }

    /// Receive per-package identity and outcomes without rendering text in the core.
    pub(crate) fn package_observer(&self) -> Option<InstallPackageObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |event: InstallPackageEvent<'_>| progress.on_package(event))
                as InstallPackageObserver
        })
    }

    /// Route bucket clone observations to one terminal row keyed by bucket name.
    pub(crate) fn bucket_observer(&self, name: &str) -> Option<BucketObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            let name = sanitize(name);
            Arc::new(move |event: BucketEvent| progress.on_bucket(&name, event)) as BucketObserver
        })
    }

    /// Commit a clone row after the caller learned clone success or failure.
    pub(crate) fn finish_bucket(&self, name: &str, ok: bool) {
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
        let width = name.chars().count();
        // Checkout rows report the file total; transfer rows report pack bytes.
        let size = if row.files > 0 {
            format!("{} files", row.files)
        } else {
            size_text(row.bytes)
        };
        let line = if ok {
            success_line(
                self.inner.palette,
                width,
                name,
                "",
                Some(&size),
                Some(row.started),
            )
        } else {
            failure_line(self.inner.palette, width, name, "", None)
        };
        row.bar.disable_steady_tick();
        row.bar.set_style(self.inner.committed_style.clone());
        row.bar.finish_with_message(line);
        rows.finished.push(row.bar);
        // Freeze the committed line at once, so subsequent raw stdout output or
        // the outcome line never interleaves with a live drawing region.
        self.preserve_finished(&mut rows);
    }

    /// Keep clone stages on one live row and attach checkout below its heading.
    fn on_bucket(&self, name: &str, event: BucketEvent) {
        let (worked, total, text, bytes, phase) = match event {
            BucketEvent::Connecting => (0, 0, "connecting".to_owned(), 0, BucketPhase::Connecting),
            BucketEvent::Receiving {
                received,
                total,
                bytes,
            } => {
                let text = if total > 0 {
                    format!("receiving {received}/{total}")
                } else {
                    format!("receiving {received}")
                };
                (received, total, text, bytes, BucketPhase::Receiving)
            }
            BucketEvent::Indexing { indexed, total } => (
                indexed,
                total,
                format!("indexing {indexed}/{total}"),
                0,
                BucketPhase::Indexing,
            ),
            BucketEvent::Deltas { resolved, total } => (
                resolved,
                total,
                format!("deltas {resolved}/{total}"),
                0,
                BucketPhase::Deltas,
            ),
            BucketEvent::Checkout { completed, total } => (
                completed,
                total,
                format!("checkout {completed}/{total}"),
                0,
                BucketPhase::Checkout,
            ),
        };
        // Heading choices and row rotation happen under the rows lock, while the
        // heading itself prints after it drops, since step() takes the same lock.
        let heading = {
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let mut heading = None;
            let mut row = rows.bucket.remove(name);
            match row.as_mut() {
                Some(existing) if phase == BucketPhase::Checkout && !existing.checkout_step => {
                    existing.checkout_step = true;
                    heading = Some((3, 3, "Checking out bucket"));
                    // Like install's fetch section, commit the transfer row so its
                    // ✔ line stays under the clone step. The checkout row starts
                    // detached and joins the multi after this event's heading
                    // reaches the terminal record.
                    let finished = std::mem::replace(
                        existing,
                        BucketRow {
                            bar: ProgressBar::hidden(),
                            attached: false,
                            started: Instant::now(),
                            bytes: 0,
                            checkout_step: true,
                            files: 0,
                            phase: BucketPhase::Checkout,
                        },
                    );
                    let width = name.chars().count();
                    let line = success_line(
                        self.inner.palette,
                        width,
                        name,
                        "",
                        Some(&size_text(finished.bytes)),
                        Some(finished.started),
                    );
                    finished.bar.disable_steady_tick();
                    finished.bar.set_style(self.inner.committed_style.clone());
                    finished.bar.finish_with_message(line);
                    rows.finished.push(finished.bar);
                }
                Some(existing)
                    if existing.phase == BucketPhase::Connecting
                        && phase != BucketPhase::Connecting =>
                {
                    existing.phase = phase;
                    heading = Some((2, 3, "Cloning bucket"));
                }
                Some(existing) if phase > existing.phase => {
                    // Keep the same ticking handle through all transfer stages.
                    existing.phase = phase;
                }
                None => {
                    let (index, label) = match phase {
                        BucketPhase::Connecting => (1, "Connecting to bucket"),
                        BucketPhase::Checkout => (3, "Checking out bucket"),
                        _ => (2, "Cloning bucket"),
                    };
                    heading = Some((index, 3, label));
                    row = Some(BucketRow {
                        bar: self.new_bar(),
                        attached: true,
                        started: Instant::now(),
                        bytes: 0,
                        checkout_step: false,
                        files: 0,
                        phase,
                    });
                }
                _ => {}
            }
            if let Some(existing) = row.as_mut() {
                existing.bytes = bytes.max(existing.bytes);
                if phase == BucketPhase::Checkout {
                    existing.files = total;
                }
                let width = name.chars().count();
                let mut line = label_with(self.inner.palette, name, "", width);
                line.push_str(&" ".repeat(GAUGE_SLOT - BAR_WIDTH - 1));
                if total > 0 {
                    line.push_str(&bar_text(self.inner.palette, worked as u64, total as u64));
                } else {
                    line.push_str(&" ".repeat(BAR_WIDTH));
                }
                line.push(' ');
                line.push_str(&self.inner.palette.dim(&format!("{text:>SIZE_WIDTH$}")));
                // A new checkout row attaches below its heading before this
                // callback returns, even if no further callback arrives.
                if !existing.attached && heading.is_none() {
                    self.attach_bucket_bar(existing);
                }
                existing.bar.set_message(line);
            }
            rows.bucket
                .insert(name.to_owned(), row.expect("row exists"));
            heading
        };
        if let Some((index, step_total, label)) = heading {
            self.step(index, step_total, label);
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(row) = rows.bucket.get_mut(name)
                && !row.attached
            {
                self.attach_bucket_bar(row);
            }
        }
    }

    /// Attach the existing row without discarding its prepared phase message.
    fn attach_bucket_bar(&self, row: &mut BucketRow) {
        row.bar.set_style(self.inner.active_style.clone());
        row.bar = self.inner.multi.add(row.bar.clone());
        row.bar.enable_steady_tick(TICK_INTERVAL);
        row.bar.force_draw();
        row.attached = true;
    }

    /// Print persistent headings without changing machine-readable command output.
    fn step(&self, index: usize, total: usize, label: &str) {
        if self.inner.enabled {
            {
                let mut rows = self
                    .inner
                    .rows
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                self.preserve_finished(&mut rows);
            }
            let palette = self.inner.palette;
            let heading = format!(
                "{bracket}{index}{slash}{total}{close} {label}",
                bracket = palette.bold("["),
                index = palette.wrap(Style::new().cyan(), &index.to_string()),
                slash = palette.bold("/"),
                total = palette.bold(&total.to_string()),
                close = palette.bold("]"),
                label = palette.bold(label),
            );
            let _ = self.inner.multi.println(heading);
        }
    }

    /// Buffer each tracing record before writing above the active progress rows.
    pub(crate) fn writer(&self) -> ProgressWriter {
        ProgressWriter::new(self.inner.multi.clone())
    }

    /// Clear abandoned rows so committed labels stay aligned across commands.
    pub(crate) fn session(&self) -> Session {
        self.clear();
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

    /// Materialize ordered waiting rows once, after every package label is known.
    /// Waiting and cache-only rows have no ticker threads or animated spinner.
    fn prepare_fetch(&self, rows: &mut Rows) {
        if rows.fetch_ready {
            return;
        }
        rows.fetch_ready = true;
        for (name, _) in &rows.labels {
            let Some(row) = rows.fetch.get_mut(name) else {
                continue;
            };
            let message = if row.downloads == 0 {
                let mut line =
                    label_with(self.inner.palette, &row.label, &row.version, rows.max_label);
                line.push_str(&" ".repeat(GAUGE_SLOT));
                if row.cached > 0 {
                    line.push_str(
                        &self
                            .inner
                            .palette
                            .dim(&format!("{:>SIZE_WIDTH$}", "cached")),
                    );
                }
                line
            } else {
                active_line(
                    self.inner.palette,
                    rows.max_label,
                    &row.label,
                    &row.version,
                    0,
                    None,
                )
            };
            let bar = ProgressBar::new_spinner();
            bar.set_style(self.inner.waiting_style.clone());
            row.bar = self.inner.multi.add(bar);
            row.bar.set_message(message);
        }
    }

    /// Render package-keyed absolute snapshots so concurrent transfers never mix counters.
    fn update(&self, event: DownloadEvent<'_>) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.prepare_fetch(&mut rows);
        let palette = self.inner.palette;
        let max_label = rows.max_label;
        let key = match event.package {
            Some(package) => sanitize(package),
            None => format!("#{} {}", event.index, sanitize(event.filename)),
        };
        match event.state {
            DownloadState::Started => {
                let row = rows.fetch.entry(key).or_insert_with(|| {
                    FetchRow::new(
                        self.inner.multi.add(ProgressBar::new_spinner()),
                        sanitize(event.filename),
                        String::new(),
                        0,
                        usize::MAX,
                    )
                });
                if row.started.is_none() {
                    row.started = Some(Instant::now());
                }
                if !row.committed {
                    if row.artifacts.values().all(|(_, _, done)| *done) {
                        row.bar.set_style(self.inner.active_style.clone());
                        row.bar.enable_steady_tick(TICK_INTERVAL);
                    }
                    row.artifacts.entry(event.index).or_default();
                    let line = active_line(
                        palette,
                        max_label,
                        &row.label,
                        &row.version,
                        row.bytes,
                        row.total,
                    );
                    row.bar.set_message(line);
                }
            }
            DownloadState::Receiving { bytes, total } => {
                if let Some(row) = rows.fetch.get_mut(&key)
                    && !row.committed
                {
                    let entry = row.artifacts.entry(event.index).or_default();
                    entry.0 = bytes;
                    entry.1 = entry.1.or(total);
                    let (bytes, total) = row.aggregate();
                    row.bytes = bytes;
                    row.total = total;
                    let line = active_line(
                        palette,
                        max_label,
                        &row.label,
                        &row.version,
                        row.bytes,
                        row.total,
                    );
                    row.bar.set_message(line);
                }
            }
            DownloadState::Complete => {
                if let Some(row) = rows.fetch.get_mut(&key)
                    && !row.committed
                {
                    if row.settled(event.index) {
                        let size = size_text(row.bytes);
                        let line = success_line(
                            palette,
                            max_label,
                            &row.label,
                            &row.version,
                            Some(&size),
                            row.started,
                        );
                        self.commit_fetch(&mut rows, &key, line);
                    } else if row.artifacts.values().all(|(_, _, done)| *done) {
                        row.bar.disable_steady_tick();
                        row.bar.set_style(self.inner.waiting_style.clone());
                    }
                }
            }
            DownloadState::Failed { .. } | DownloadState::Cancelled => {
                if let Some(row) = rows.fetch.get_mut(&key)
                    && !row.committed
                {
                    let reason = match event.state {
                        DownloadState::Failed { reason } => Some(sanitize(reason)),
                        _ => Some("cancelled".to_owned()),
                    };
                    let line = failure_line(
                        palette,
                        max_label,
                        &row.label,
                        &row.version,
                        reason.as_deref(),
                    );
                    self.commit_fetch(&mut rows, &key, line);
                }
            }
        }
    }

    /// Commit cache-only rows at the installing boundary so their columns match
    /// every later label. The caller guarantees the announcement pass is over.
    fn commit_cached(&self) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.prepare_fetch(&mut rows);
        let palette = self.inner.palette;
        let max_label = rows.max_label;
        let mut committed = Vec::new();
        for row in rows
            .fetch
            .values_mut()
            .filter(|row| row.downloads == 0 && !row.committed)
        {
            let line = success_line(
                palette,
                max_label,
                &row.label,
                &row.version,
                (row.cached > 0).then_some("cached"),
                None,
            );
            row.bar.disable_steady_tick();
            row.bar.set_style(self.inner.committed_style.clone());
            row.bar.finish_with_message(line);
            committed.push(std::mem::replace(&mut row.bar, ProgressBar::hidden()));
            row.committed = true;
        }
        rows.finished.extend(committed);
    }

    /// Commit a settled fetch row once so finished lines never redraw or move.
    fn commit_fetch(&self, rows: &mut Rows, key: &str, line: String) {
        if let Some(row) = rows.fetch.get_mut(key) {
            row.bar.disable_steady_tick();
            row.bar.set_style(self.inner.committed_style.clone());
            row.bar.finish_with_message(line);
            rows.finished
                .push(std::mem::replace(&mut row.bar, ProgressBar::hidden()));
            row.committed = true;
        }
    }

    /// Register per-package identity before transfers and outcomes during install.
    fn on_package(&self, event: InstallPackageEvent<'_>) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let palette = self.inner.palette;
        match event {
            InstallPackageEvent::Fetched {
                name,
                version,
                cached,
                downloads,
            } => {
                let name = sanitize(name);
                let version = sanitize(version);
                let plain = if version.is_empty() {
                    name.clone()
                } else {
                    format!("{name} {version}")
                };
                rows.max_label = rows.max_label.max(plain.chars().count());
                rows.labels.push((name.clone(), version.clone()));
                let row = FetchRow::new(
                    ProgressBar::hidden(),
                    name.clone(),
                    version,
                    cached,
                    downloads,
                );
                rows.fetch.insert(name, row);
            }
            InstallPackageEvent::Installing { name } => {
                let key = sanitize(name);
                if !rows.install.contains_key(&key)
                    && let Some(row) = rows.fetch.get(&key)
                {
                    let max_label = rows.max_label;
                    let bar = self.new_bar();
                    bar.set_message(palette.dim(&label_with(
                        palette,
                        &key,
                        &row.version,
                        max_label,
                    )));
                    rows.install.insert(key, bar);
                }
            }
            InstallPackageEvent::Installed { name } => {
                self.settle_install(&mut rows, &key_of(name), Ok(()));
            }
            InstallPackageEvent::Failed { name, reason } => {
                self.settle_install(&mut rows, &key_of(name), Err(reason));
            }
        }
    }

    /// Commit a finished install row so only remaining or future rows redraw.
    fn settle_install(&self, rows: &mut Rows, key: &str, outcome: Result<(), Option<&str>>) {
        let palette = self.inner.palette;
        let max_label = rows.max_label;
        if let Some(bar) = rows.install.remove(key)
            && let Some(row) = rows.fetch.get(key)
        {
            let line = match outcome {
                Err(reason) => failure_line(palette, max_label, key, &row.version, reason),
                Ok(()) => success_line(palette, max_label, key, &row.version, None, None),
            };
            bar.disable_steady_tick();
            bar.set_style(self.inner.committed_style.clone());
            bar.finish_with_message(line);
            rows.finished.push(bar);
        }
    }

    /// Leave indicatif's finished drawing in history before later headings or raw output.
    /// Detach the native draw target before releasing handles, avoiding zombie redraws.
    fn preserve_finished(&self, rows: &mut Rows) {
        if rows.finished.is_empty() {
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
    }
}

fn key_of(name: &str) -> String {
    sanitize(name)
}

/// Outcomes rendered as final summary lines without changing machine-readable output.
pub(crate) enum Outcome {
    /// Success timing with an optional installed package count detail.
    Done(Option<String>),
    /// Failure detail replaces the timing line when install outcomes are known.
    Failed(Option<String>),
}

pub(crate) struct Session {
    progress: Progress,
    started: Instant,
}

impl Session {
    /// Preserve completed rows and report success only when the command succeeded.
    pub(crate) fn finish(self, succeeded: bool) {
        self.finish_with(if succeeded {
            Outcome::Done(None)
        } else {
            Outcome::Failed(None)
        });
    }

    /// Print persistent outcome lines only on interactive stderr.
    pub(crate) fn finish_with(self, outcome: Outcome) {
        self.progress.clear();
        if self.progress.inner.enabled {
            let palette = self.progress.inner.palette;
            match outcome {
                Outcome::Done(detail) => {
                    let time =
                        palette.dim(&format!("in {}", HumanDuration(self.started.elapsed())));
                    let mut line =
                        format!("{} {}", palette.wrap(Style::new().green(), "Done"), time);
                    if let Some(detail) = detail {
                        line.push_str(&palette.dim(&format!(" ({detail})")));
                    }
                    let _ = self.progress.inner.multi.println(line);
                }
                Outcome::Failed(Some(summary)) => {
                    let _ = self
                        .progress
                        .inner
                        .multi
                        .println(palette.wrap(Style::new().red(), &summary));
                }
                Outcome::Failed(None) => {
                    let time =
                        palette.dim(&format!("in {}", HumanDuration(self.started.elapsed())));
                    let _ = self.progress.inner.multi.println(format!(
                        "{} {}",
                        palette.wrap(Style::new().red(), "Finished with errors"),
                        time
                    ));
                }
            }
        }
    }
}

impl Drop for Session {
    /// Remove unfinished rows without erasing headings or completed package records.
    fn drop(&mut self) {
        self.progress.clear();
    }
}
