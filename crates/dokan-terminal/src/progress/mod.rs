mod buckets;
mod columns;
mod layout;
mod live;
mod output;
mod packages;
mod rate;
mod summary;
#[cfg(test)]
mod tests;
mod writer;

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use buckets::BucketRow;
use console::Style;
use dokan_core::{
    BucketEvent, BucketObserver, DownloadEvent, DownloadObserver, DownloadState,
    InstallPackageEvent, InstallPackageObserver, InstallPhase, InstallPhaseObserver,
};
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressState, ProgressStyle};
use layout::RowLayout;
use packages::FetchRow;
pub use summary::{
    BatchAction, BucketChange, Outcome, batch_wording, cache_rm_detail, cache_rm_plain,
    cleanup_wording, update_wording,
};
pub use writer::ProgressWriter;

const REFRESH_HZ: u8 = 10;
const TICK_INTERVAL: Duration = Duration::from_millis(100);
const TICK_CHARS: &str = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏ ";
const SPINNER_TEMPLATE: &str = "  {spinner:.cyan} {msg}";
const TIMED_SPINNER_TEMPLATE: &str = "  {spinner:.cyan} {msg}{elapsed_col}";
const PHASE_SPINNER_TEMPLATE: &str = "{prefix}{spinner}";
const TIMED_PHASE_SPINNER_TEMPLATE: &str = "{prefix}{spinner}{msg}{elapsed_col}";
const GAP_PHASE_SPINNER_TEMPLATE: &str = "\n{prefix}{spinner}";
const TIMED_GAP_PHASE_SPINNER_TEMPLATE: &str = "\n{prefix}{spinner}{msg}{elapsed_col}";
const PHASE_ELLIPSIS_WIDTH: usize = 3;
const WAITING_TEMPLATE: &str = "    {msg}";
const COMMIT_TEMPLATE: &str = "{msg}";
/// Template constants for live and committed progress rows.

#[derive(Clone)]
pub struct Progress {
    inner: Arc<Inner>,
}

struct Inner {
    multi: MultiProgress,
    rows: Mutex<Rows>,
    output: Mutex<output::Output>,
    target: Box<dyn Fn() -> ProgressDrawTarget + Send + Sync>,
    size: Box<dyn Fn() -> (usize, usize) + Send + Sync>,
    verbose: AtomicBool,
    enabled: bool,
    palette: Palette,
    active_style: ProgressStyle,
    timed_active_style: ProgressStyle,
    phase_active_style: ProgressStyle,
    timed_phase_active_style: ProgressStyle,
    gap_phase_active_style: ProgressStyle,
    timed_gap_phase_active_style: ProgressStyle,
    waiting_style: ProgressStyle,
    committed_style: ProgressStyle,
}

#[derive(Default)]
struct Rows {
    live: HashMap<live::LiveId, live::LiveRow>,
    /// Resolved package labels in batch order, reused for install rows.
    labels: Vec<(String, String)>,
    /// Batch-wide label column so committed rows share aligned columns.
    max_label: usize,
    /// Shared name-only column width for install, update and removal rows.
    name_max: usize,
    /// Shared version column width for install and update rows.
    version_max: usize,
    /// Package names that failed during this session, for the final summary.
    failed_names: Vec<String>,
    /// Package names that completed with warnings during this session.
    warned_names: Vec<String>,
    /// Compact label column shared only by bucket refresh rows.
    bucket_max_label: usize,
    /// Scheduled bucket batch indices not yet started or settled.
    batch_pending: BTreeSet<usize>,
    /// Waiting rows are formatted once after the complete announcement pass.
    fetch_ready: bool,
    fetch: HashMap<String, FetchRow>,
    dashboard: packages::Dashboard,
    suggestions: HashMap<String, String>,
    footer_suggestions: Vec<(String, String)>,
    footer_notes: Vec<(String, String)>,
    hooks: HashMap<String, Vec<HookRow>>,
    active_package: Option<String>,
    operands: HashMap<PathBuf, String>,
    reported: HashSet<PathBuf>,
    bucket: HashMap<String, BucketRow>,
    finished: Vec<ProgressBar>,
    transient: Option<PhaseSpinner>,
    has_section: bool,
}

struct PhaseSpinner {
    bar: ProgressBar,
    label: String,
    gap: bool,
    timed: bool,
}

impl Rows {
    /// Record a failed package name once for the end-of-run summary.
    fn record_failed(&mut self, name: &str) {
        let name = sanitize(name);
        if !name.is_empty() && !self.failed_names.contains(&name) {
            self.failed_names.push(name);
        }
    }

    /// Record a warned package name once for the end-of-run summary.
    fn record_warned(&mut self, name: &str) {
        let name = sanitize(name);
        if !name.is_empty() && !self.warned_names.contains(&name) {
            self.warned_names.push(name);
        }
    }
}

struct HookRow {
    phase: dokan_core::HookPhase,
    started: Instant,
    elapsed: Option<Duration>,
    succeeded: bool,
    output: Vec<(String, bool)>,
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

/// Write the flush-right dim elapsed time column shared by live timed rows.
fn write_elapsed_col(palette: Palette, state: &ProgressState, w: &mut dyn std::fmt::Write) {
    let text = summary::elapsed_text(state.elapsed());
    let slot = 2 + layout::INSTALL_TIME_WIDTH;
    let lead = slot
        .saturating_sub(console::measure_text_width(&text))
        .max(1);
    let _ = write!(w, "{}{}", " ".repeat(lead), palette.dim(&text));
}

/// Build a timed spinner style sharing the flush-right elapsed time column.
fn timed_spinner_style(
    template: &str,
    palette: Palette,
) -> Result<ProgressStyle, indicatif::style::TemplateError> {
    Ok(ProgressStyle::with_template(template)?
        .tick_chars(TICK_CHARS)
        .with_key(
            "elapsed_col",
            move |state: &ProgressState, w: &mut dyn std::fmt::Write| {
                write_elapsed_col(palette, state, w);
            },
        ))
}

/// Build a heading style with fixed-width animated dots ending in an ellipsis.
fn phase_spinner_style(
    template: &str,
    palette: Palette,
    timed: bool,
) -> Result<ProgressStyle, indicatif::style::TemplateError> {
    let frames = [
        palette.bold(".  "),
        palette.bold(".. "),
        palette.bold("..."),
        palette.bold("…"),
    ];
    let mut ticks = Vec::with_capacity(10);
    for frame in &frames[..3] {
        ticks.extend(std::iter::repeat_n(frame.as_str(), 3));
    }
    ticks.push(frames[3].as_str());
    let style = ProgressStyle::with_template(template)?.tick_strings(&ticks);
    if timed {
        Ok(style.with_key(
            "elapsed_col",
            move |state: &ProgressState, w: &mut dyn std::fmt::Write| {
                write_elapsed_col(palette, state, w);
            },
        ))
    } else {
        Ok(style)
    }
}

/// Strip control characters from borrowed manifest strings before display.
fn sanitize(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).collect()
}

const SUMMARY_PREFIX: usize = 14;

/// Sort, deduplicate and wrap summary package names to fit beside the row prefix.
fn summary_name_lines(names: &[String], max_width: usize) -> Vec<String> {
    let mut sorted: Vec<String> = names.to_vec();
    sorted.sort();
    sorted.dedup();
    let budget = max_width.saturating_sub(SUMMARY_PREFIX).max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut used = 0usize;
    for name in sorted {
        let name_width = console::measure_text_width(&name);
        if current.is_empty() {
            current.push_str(&name);
            used = name_width;
        } else if used + 2 + name_width <= budget {
            current.push_str(", ");
            current.push_str(&name);
            used += 2 + name_width;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(&name);
            used = name_width;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Merge package suggestion groups into stable target rows and one install command.
fn suggestion_footer(suggestions: &[(String, String)]) -> Vec<String> {
    let mut targets = std::collections::BTreeMap::<String, (String, Vec<String>)>::new();
    for (source, groups) in suggestions {
        for group in groups.split("; ") {
            let Some((description, names)) = group.split_once(": ") else {
                continue;
            };
            for name in names.split(", ").filter(|name| !name.is_empty()) {
                let entry = targets
                    .entry(name.to_owned())
                    .or_insert_with(|| (description.to_owned(), Vec::new()));
                if !entry.1.contains(source) {
                    entry.1.push(source.clone());
                }
            }
        }
    }
    if targets.is_empty() {
        return Vec::new();
    }
    let width = targets
        .keys()
        .map(|name| console::measure_text_width(name))
        .max()
        .unwrap_or_default();
    let mut lines = targets
        .iter()
        .map(|(name, (description, sources))| {
            format!("  {name:<width$}  {description} ({})", sources.join(", "))
        })
        .collect::<Vec<_>>();
    lines.push(format!(
        "  Install with: dokan install {}",
        targets.keys().cloned().collect::<Vec<_>>().join(" ")
    ));
    lines
}

/// One completed row for non-streaming commands such as cache removal and cleanup.
pub struct ResultRow<'a> {
    pub name: &'a str,
    pub detail: &'a str,
    pub size: Option<u64>,
}

const RESULT_SIZE_WIDTH: usize = 10;

/// Binary byte sizes with two decimals, matching the reference layout.
pub fn size_text(bytes: u64) -> String {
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

/// Format a batch label and pad it to the batch's registered width.
fn batch_label(palette: Palette, name: &str, version: &str, max_label: usize) -> String {
    let mut label = palette.bold(name);
    if !version.is_empty() {
        label += &palette.dim(&format!(" {version}"));
    }
    label.push_str(&" ".repeat(max_label.saturating_sub(label_width(name, version))));
    label
}

/// Match terminal display columns for opaque Unicode versions without allocating a label.
fn label_width(name: &str, version: &str) -> usize {
    console::measure_text_width(name)
        + console::measure_text_width(version)
        + usize::from(!version.is_empty())
}

/// Render package downloads on the shared batch label, bar and detail columns.
fn batch_active_line(
    palette: Palette,
    layout: RowLayout,
    name: &str,
    version: &str,
    max_label: usize,
    transfer: rate::Transfer,
) -> String {
    let known = transfer.total.filter(|total| *total > 0);
    let gauge = known.map(|total| (transfer.bytes, total));
    let stats = layout.columns(max_label).stats;
    let detail = rate::transfer_stats(stats, transfer.bytes, known, transfer.rate);
    layout.batch_line(
        palette,
        name,
        version,
        max_label,
        gauge,
        &palette.dim(&detail),
    )
}

/// Compute committed row columns covering both batch maxima and this row's text.
fn row_columns(
    layout: RowLayout,
    name_max: usize,
    version_max: usize,
    name: &str,
    version: &str,
) -> layout::InstallColumns {
    let name_need = name_max.max(console::measure_text_width(name));
    let version_need = if version_max == 0 && version.is_empty() {
        0
    } else {
        version_max.max(console::measure_text_width(version))
    };
    layout.install_columns(name_need, version_need)
}

/// Align a committed success row onto the shared column grid or compact fallback.
fn batch_success_line(
    palette: Palette,
    layout: RowLayout,
    cols: layout::InstallColumns,
    name: &str,
    version: &str,
    detail: Option<&str>,
    elapsed: Option<Duration>,
) -> String {
    let body = if cols.show_action {
        layout.install_line(
            palette,
            cols,
            layout::InstallRow {
                name,
                version,
                status: detail.unwrap_or_default(),
                status_red: false,
                elapsed,
            },
        )
    } else {
        let mut left = palette.bold(name);
        if !version.is_empty() {
            left.push_str(&palette.dim(&format!(" {version}")));
        }
        let mut right_text = detail.unwrap_or_default().to_owned();
        if let Some(elapsed) = elapsed {
            if !right_text.is_empty() {
                right_text.push_str("  ");
            }
            right_text.push_str(&summary::elapsed_text(elapsed));
        }
        let right = if right_text.is_empty() {
            String::new()
        } else {
            palette.dim(&right_text)
        };
        layout.committed_line(&left, &right)
    };
    format!(
        "{}{} {body}",
        columns::ROW_MARGIN,
        palette.wrap(Style::new().green(), "✔")
    )
}

/// Align a committed failure row onto the shared column grid or compact fallback.
fn batch_failure_line(
    palette: Palette,
    layout: RowLayout,
    cols: layout::InstallColumns,
    name: &str,
    version: &str,
    reason: Option<&str>,
) -> String {
    let body = if cols.show_action {
        layout.install_line(
            palette,
            cols,
            layout::InstallRow {
                name,
                version,
                status: reason.unwrap_or_default(),
                status_red: true,
                elapsed: None,
            },
        )
    } else {
        let mut left = palette.bold(name);
        if !version.is_empty() {
            left.push_str(&palette.dim(&format!(" {version}")));
        }
        let right = match reason {
            Some(text) if !text.is_empty() => palette.wrap(Style::new().red(), text),
            _ => String::new(),
        };
        layout.committed_line(&left, &right)
    };
    format!(
        "{}{} {body}",
        columns::ROW_MARGIN,
        palette.wrap(Style::new().red(), "✘")
    )
}

impl Progress {
    /// Apply the same terminal budget to package, bucket and completed rows.
    fn layout(&self, max_label: usize) -> RowLayout {
        RowLayout::new(max_label, self.width())
    }

    /// Return the current terminal column count.
    fn width(&self) -> usize {
        (self.inner.size)().1
    }

    /// Return the current terminal row count.
    fn height(&self) -> usize {
        (self.inner.size)().0
    }

    /// Enable or disable per-package fetch rows and detailed progress output.
    pub fn set_verbose(&self, verbose: bool) {
        self.inner.verbose.store(verbose, Ordering::Relaxed);
    }

    /// Report whether verbose progress output was requested for this instance.
    fn verbose(&self) -> bool {
        self.inner.verbose.load(Ordering::Relaxed)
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

    /// Write one green-checked summary line inside an interactive command section.
    pub fn summary_item(&self, text: &str) {
        if self.inner.enabled {
            {
                let mut rows = self
                    .inner
                    .rows
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                self.settle_phase_locked(&mut rows);
                self.preserve_finished(&mut rows);
            }
            let line = format!(
                "  {} {}",
                self.inner.palette.wrap(Style::new().green(), "✔"),
                sanitize(text)
            );
            self.message(&line);
        }
    }

    /// Render aligned permanent result rows for commands such as cache rm and cleanup.
    pub fn result_rows(&self, rows: &[ResultRow<'_>]) {
        if !self.inner.enabled || rows.is_empty() {
            return;
        }
        {
            let mut state = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.settle_phase_locked(&mut state);
            self.preserve_finished(&mut state);
        }
        let palette = self.inner.palette;
        let width = self.width().min(columns::COMMITTED_WIDTH);
        let prepared: Vec<(String, String, Option<u64>)> = rows
            .iter()
            .map(|row| (sanitize(row.name), sanitize(row.detail), row.size))
            .collect();
        let name_need = prepared
            .iter()
            .map(|(name, _, _)| console::measure_text_width(name))
            .max()
            .unwrap_or(0);
        let detail_need = prepared
            .iter()
            .map(|(_, detail, _)| console::measure_text_width(detail))
            .max()
            .unwrap_or(0);
        let has_size = prepared.iter().any(|(_, _, size)| size.is_some());
        let max_name = if width >= 70 { 28 } else { 20 };
        let name_col = name_need.clamp(6, max_name);
        let show_size =
            has_size && width >= 50 && columns::INDENT + name_col + 2 + RESULT_SIZE_WIDTH <= width;
        let size_reserve = if show_size { 2 + RESULT_SIZE_WIDTH } else { 0 };
        let avail_detail = width.saturating_sub(columns::INDENT + name_col + 2 + size_reserve);
        let detail_col =
            (detail_need > 0 && width >= 50 && avail_detail >= 8).then_some(avail_detail);
        let check = palette.wrap(Style::new().green(), "✔");
        for (name, detail, size) in prepared {
            let name_width = console::measure_text_width(&name);
            let mut line = if name_width <= name_col {
                let mut text = format!("  {check} {}", palette.bold(&name));
                text.push_str(&" ".repeat(name_col - name_width));
                text
            } else {
                format!(
                    "  {check} {}\n    {}",
                    palette.bold(&name),
                    " ".repeat(name_col)
                )
            };
            if let Some(d_col) = detail_col {
                let short = columns::truncate_middle(&detail, d_col);
                let short_width = console::measure_text_width(&short);
                line.push_str("  ");
                line.push_str(&palette.dim(&short));
                if show_size && size.is_some() {
                    line.push_str(&" ".repeat(d_col.saturating_sub(short_width)));
                }
            } else if !detail.is_empty() {
                let current = line
                    .rsplit('\n')
                    .next()
                    .map_or(0, console::measure_text_width);
                let detail_width = console::measure_text_width(&detail);
                if !show_size && current + 2 + detail_width <= width {
                    line.push_str("  ");
                    line.push_str(&palette.dim(&detail));
                } else {
                    line.push_str("\n    ");
                    line.push_str(&palette.dim(&detail));
                }
            }
            if show_size && let Some(bytes) = size {
                let formatted = format!("{:>RESULT_SIZE_WIDTH$}", size_text(bytes));
                let current = line
                    .rsplit('\n')
                    .next()
                    .map_or(0, console::measure_text_width);
                if current + 2 + RESULT_SIZE_WIDTH <= width {
                    line.push_str(&" ".repeat(width - current - RESULT_SIZE_WIDTH));
                    line.push_str(&palette.dim(&formatted));
                } else {
                    line.push_str("  ");
                    line.push_str(&palette.dim(&formatted));
                }
            } else if size.is_none() {
                while line.ends_with(' ') {
                    line.pop();
                }
            }
            self.message(&line);
        }
    }

    /// Put readable error details beneath completed rows with red prefixes.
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
            self.settle_phase_locked(&mut rows);
            self.preserve_finished(&mut rows);
        }
        let style = output::BlockStyle {
            colors: self.inner.palette.colors,
            prefix: if succeeded {
                output::PrefixStyle::Success
            } else {
                output::PrefixStyle::Failure
            },
            dim_text: succeeded,
            margin: columns::ROW_MARGIN,
        };
        let detail = style.wrap(text.as_bytes(), self.width());
        self.inner
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .raw(&self.inner.multi, detail.as_ref(), true, style);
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
            let width = console::measure_text_width(&sanitize(name));
            rows.max_label = rows.max_label.max(width);
            rows.name_max = rows.name_max.max(width);
        }
    }

    /// Determine the compact bucket label column before refresh workers start.
    pub fn register_bucket_labels<'a>(&self, names: impl IntoIterator<Item = &'a str>) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rows.bucket_max_label = 0;
        rows.batch_pending.clear();
        for name in names {
            rows.bucket_max_label = rows
                .bucket_max_label
                .max(console::measure_text_width(&sanitize(name)));
        }
    }

    /// Record scheduled bucket sync indices so completions flush in request order.
    pub fn register_bucket_batch(&self, indices: impl IntoIterator<Item = usize>) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        rows.batch_pending = indices.into_iter().collect();
    }

    /// Commit a failed named row before placing its diagnostic beneath it.
    pub fn failed_row(&self, name: &str, detail: &str) {
        if !self.inner.enabled {
            return;
        }
        self.inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .record_failed(name);
        self.live_start_named(name, name, "", "failed");
        self.live_finish_named(name, name, Err(Some(detail)));
    }

    /// Commit a preflight install failure row before placing its diagnostic beneath it.
    pub fn failed_install(&self, name: &str, detail: &str) {
        self.failed_row(name, detail);
    }

    /// Show captured script text without hiding authored messages or blank lines.
    fn process_output(&self, output: &dokan_core::ProcessOutput, succeeded: bool) {
        let truncated = output.stdout.truncated() || output.stderr.truncated();
        if output.stdout.tail.is_empty() && output.stderr.tail.is_empty() && !truncated {
            return;
        }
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
            margin: columns::ROW_MARGIN,
        };
        writer.raw(&self.inner.multi, &output.stdout.tail, false, style);
        writer.raw(&self.inner.multi, &output.stderr.tail, true, style);
        if truncated {
            let warning = output::render_detail(
                "warning: script output was truncated",
                output::BlockStyle {
                    dim_text: true,
                    ..style
                },
                self.width(),
            );
            writer.line(&self.inner.multi, &warning);
        }
    }

    /// Preserve available failure output before rendering the contextual error once.
    fn operation_error(&self, operand: Option<&str>, error: &dokan_core::InstallError) {
        if let Some(output) = error.output() {
            self.process_output(output, false);
        }
        if error.is_cancelled() {
            // Cancellation is reported once for the whole run, so no row detail repeats it.
            return;
        }
        let redundant_operand = match error {
            dokan_core::InstallError::State(
                dokan_core::StateError::AlreadyInstalled { name }
                | dokan_core::StateError::NotInstalled { name }
                | dokan_core::StateError::Name { name }
                | dokan_core::StateError::Hooks { name }
                | dokan_core::StateError::DeferredCleanupBusy { name, .. }
                | dokan_core::StateError::DeferredCleanupLimit { name, .. },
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
        {
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(suggestion) = rows.suggestions.remove(&package.record.name) {
                rows.footer_suggestions
                    .push((package.record.name.clone(), suggestion));
            }
            for note in &package.notes {
                rows.footer_notes
                    .push((package.record.name.clone(), note.clone()));
            }
        }
        if self.verbose()
            && let Some(output) = &package.script_output
        {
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
            let (rows, cols) = console::Term::stderr().size();
            (usize::from(rows), usize::from(cols))
        })
    }

    /// Keep quiet commands free of progress callbacks and routine notices.
    pub fn quiet() -> Result<Self, indicatif::style::TemplateError> {
        Self::with_flags(ProgressDrawTarget::hidden, false, false, || (24, 80))
    }

    /// Test-friendly constructor with manual colors off and a fixed draw target.
    #[cfg(test)]
    fn with_target(
        target: impl Fn() -> ProgressDrawTarget + Send + Sync + 'static,
        enabled: bool,
    ) -> Result<Self, indicatif::style::TemplateError> {
        Self::with_flags(target, enabled, false, || (24, 80))
    }

    /// Share one progress owner between downloads, phases and diagnostic writes.
    fn with_flags(
        target: impl Fn() -> ProgressDrawTarget + Send + Sync + 'static,
        enabled: bool,
        colors: bool,
        size: impl Fn() -> (usize, usize) + Send + Sync + 'static,
    ) -> Result<Self, indicatif::style::TemplateError> {
        let palette = Palette { colors };
        let timed_active_style = timed_spinner_style(TIMED_SPINNER_TEMPLATE, palette)?;
        let phase_active_style = phase_spinner_style(PHASE_SPINNER_TEMPLATE, palette, false)?;
        let timed_phase_active_style =
            phase_spinner_style(TIMED_PHASE_SPINNER_TEMPLATE, palette, true)?;
        let gap_phase_active_style =
            phase_spinner_style(GAP_PHASE_SPINNER_TEMPLATE, palette, false)?;
        let timed_gap_phase_active_style =
            phase_spinner_style(TIMED_GAP_PHASE_SPINNER_TEMPLATE, palette, true)?;
        Ok(Self {
            inner: Arc::new(Inner {
                multi: MultiProgress::with_draw_target(target()),
                rows: Mutex::new(Rows::default()),
                output: Mutex::new(output::Output::default()),
                target: Box::new(target),
                size: Box::new(size),
                verbose: AtomicBool::new(false),
                enabled,
                palette,
                active_style: ProgressStyle::with_template(SPINNER_TEMPLATE)?
                    .tick_chars(TICK_CHARS),
                timed_active_style,
                phase_active_style,
                timed_phase_active_style,
                gap_phase_active_style,
                timed_gap_phase_active_style,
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

    /// Show package phases with a consistent marker instead of speculative totals.
    pub fn phase_observer(&self) -> Option<InstallPhaseObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |phase| match phase {
                InstallPhase::Preparing => progress.transient_phase("Preparing packages"),
                InstallPhase::Fetching => progress.heading("Fetching packages"),
                InstallPhase::Installing => {
                    progress.finish_fetch();
                    progress.heading("Installing packages");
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
        let layout = self.layout(width);
        let cols = layout.install_columns(width, 0);
        let line = if ok {
            batch_success_line(
                self.inner.palette,
                layout,
                cols,
                name,
                "",
                Some(&size),
                Some(row.started.elapsed()),
            )
        } else {
            batch_failure_line(self.inner.palette, layout, cols, name, "", None)
        };
        row.bar.disable_steady_tick();
        row.bar.set_style(self.inner.committed_style.clone());
        row.bar.finish_with_message(line);
        rows.finished.push(row.bar);
        // Freeze the committed line at once, so subsequent raw stdout output or
        // the outcome line never interleaves with a live drawing region.
        self.preserve_finished(&mut rows);
    }

    /// Show a top-level live phase spinner that settles into a permanent heading.
    pub fn transient_phase(&self, label: &str) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.settle_phase_locked(&mut rows);
        self.preserve_finished(&mut rows);
        let label = sanitize(label);
        let gap = rows.has_section;
        let prefix = format!(
            "{} {}",
            self.inner.palette.wrap(Style::new().cyan(), "::"),
            self.inner.palette.bold(&label)
        );
        let prefix_width = console::measure_text_width(&prefix) + PHASE_ELLIPSIS_WIDTH;
        let (pad, timed) = self
            .layout(0)
            .reserve_live_timer_with_prefix(String::new(), prefix_width);
        let style = match (gap, timed) {
            (true, true) => &self.inner.timed_gap_phase_active_style,
            (true, false) => &self.inner.gap_phase_active_style,
            (false, true) => &self.inner.timed_phase_active_style,
            (false, false) => &self.inner.phase_active_style,
        };
        let bar = self.inner.multi.add(ProgressBar::new_spinner());
        bar.set_style(style.clone());
        bar.set_prefix(prefix);
        bar.set_message(pad);
        bar.enable_steady_tick(TICK_INTERVAL);
        rows.transient = Some(PhaseSpinner {
            bar,
            label,
            gap,
            timed,
        });
    }

    /// Transform the active phase spinner into a permanent heading with elapsed time.
    pub fn finish_phase(&self) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.settle_phase_locked(&mut rows);
        self.preserve_finished(&mut rows);
    }

    /// Replace the active phase spinner with its settled `::` heading and final duration.
    fn settle_phase_locked(&self, rows: &mut Rows) {
        let Some(phase) = rows.transient.take() else {
            return;
        };
        let heading = format!(
            "{} {}",
            self.inner.palette.wrap(Style::new().cyan(), "::"),
            self.inner.palette.bold(&format!("{}…", phase.label))
        );
        let line = if phase.timed {
            let elapsed = summary::elapsed_text(phase.bar.elapsed());
            let (padded, fits) = self
                .layout(0)
                .reserve_live_timer_with_prefix(heading.clone(), 0);
            if fits {
                let slot = 2 + layout::INSTALL_TIME_WIDTH;
                let lead = slot
                    .saturating_sub(console::measure_text_width(&elapsed))
                    .max(1);
                format!(
                    "{padded}{}{}",
                    " ".repeat(lead),
                    self.inner.palette.dim(&elapsed)
                )
            } else {
                heading
            }
        } else {
            heading
        };
        let committed = if phase.gap { format!("\n{line}") } else { line };
        phase.bar.disable_steady_tick();
        phase.bar.set_style(self.inner.committed_style.clone());
        phase.bar.finish_with_message(committed);
        rows.finished.push(phase.bar);
        rows.has_section = true;
    }

    /// Adapt self-update events to the shared fetch and package row renderers.
    pub fn self_update(&self, event: dokan_core::self_update::Event) {
        use dokan_core::self_update::Event;

        if !self.inner.enabled {
            return;
        }
        match event {
            Event::CheckingInstallation => self.transient_phase("Checking Dokan installation"),
            Event::Recovering => self.transient_phase("Recovering Dokan installation"),
            Event::CheckingReleases => self.transient_phase("Checking for Dokan updates"),
            Event::FetchingChecksum(version) => {
                self.heading("Fetching Dokan");
                self.on_package(InstallPackageEvent::Fetched {
                    name: "dokan",
                    version: &version,
                    cached: 0,
                    downloads: 1,
                });
                self.self_update_transfer(DownloadState::Started);
                self.self_update_fetch_status("fetching checksum");
            }
            Event::Downloading { received, total } => {
                self.self_update_transfer(DownloadState::Receiving {
                    bytes: received,
                    total,
                });
            }
            Event::VerifyingChecksum => self.self_update_fetch_status("verifying checksum"),
            Event::Extracting => {
                self.self_update_transfer(DownloadState::Complete);
                let Some(target) = self
                    .inner
                    .rows
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .fetch
                    .get("dokan")
                    .map(|row| row.version.clone())
                else {
                    return;
                };
                self.heading("Updating Dokan");
                self.on_package(InstallPackageEvent::Updating {
                    name: "dokan",
                    previous: env!("CARGO_PKG_VERSION"),
                    version: &target,
                });
                self.on_package(InstallPackageEvent::Extracting { name: "dokan" });
            }
            Event::CheckingVersion => self.live_update_named("dokan", "checking version", None),
            Event::Installing(_) => {
                self.on_package(InstallPackageEvent::Activating { name: "dokan" })
            }
        }
    }

    /// The release archive is the only artifact in the self-update fetch.
    fn self_update_transfer(&self, state: DownloadState) {
        self.update(DownloadEvent {
            index: 0,
            filename: "dokan",
            package: Some("dokan"),
            state,
        });
    }

    /// Replace a live fetch row's detail while retaining the shared fetch layout.
    fn self_update_fetch_status(&self, status: &str) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let max_label = rows.max_label;
        if let Some(row) = rows.fetch.get_mut("dokan")
            && !row.committed
        {
            row.bar.set_message(self.layout(max_label).batch_line(
                self.inner.palette,
                &row.label,
                &row.version,
                max_label,
                None,
                &self.inner.palette.dim(status),
            ));
        }
    }

    /// Settle the self-update row only after the updater returns its actual outcome.
    pub fn finish_self_update(&self, success: bool) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.settle_phase_locked(&mut rows);
        self.preserve_finished(&mut rows);
        if rows.active_package.as_deref() == Some("dokan") {
            let result = if success { Ok(()) } else { Err(None) };
            self.settle_install(&mut rows, "dokan", result, false);
        } else if !success && rows.fetch.get("dokan").is_some_and(|row| !row.committed) {
            drop(rows);
            self.self_update_transfer(DownloadState::Failed { reason: "failed" });
        }
    }

    /// Clear any active transient spinner before printing uncoordinated output.
    pub fn clear_transient(&self) {
        if !self.inner.enabled {
            return;
        }
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.clear_transient_locked(&mut rows);
    }

    /// Clear any active transient spinner without leaving a permanent heading line.
    fn clear_transient_locked(&self, rows: &mut Rows) {
        if let Some(phase) = rows.transient.take() {
            phase.bar.disable_steady_tick();
            phase.bar.finish_and_clear();
            self.inner.multi.remove(&phase.bar);
        }
    }

    /// Append an in-progress phase heading separated from prior sections by one blank line.
    pub fn heading(&self, label: &str) {
        if self.inner.enabled {
            let need_gap = {
                let mut rows = self
                    .inner
                    .rows
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                self.settle_phase_locked(&mut rows);
                self.preserve_finished(&mut rows);
                std::mem::replace(&mut rows.has_section, true)
            };
            if need_gap {
                self.message("");
            }
            self.message(&format!(
                "{} {}",
                self.inner.palette.wrap(Style::new().cyan(), "::"),
                self.inner.palette.bold(&format!("{label}…"))
            ));
        }
    }

    /// Style footer titles separately from phase headings, which end in an ellipsis.
    fn section_heading(&self, label: &str) {
        if self.inner.enabled {
            self.write_heading(&format!(
                "{} {}",
                self.inner
                    .palette
                    .wrap(Style::new().yellow().bright(), "::"),
                self.inner.palette.bold(label)
            ));
        }
    }

    /// Materialize announced package rows before acknowledging fetch cancellation.
    pub fn show_pending_fetches(&self) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.prepare_fetch(&mut rows);
    }

    /// Commit every remaining fetch row once after cancellation callbacks finish.
    fn settle_cancelled_fetches(&self) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.prepare_fetch(&mut rows);
        let palette = self.inner.palette;
        let max_label = rows.max_label;
        let name_max = rows.name_max;
        let version_max = rows.version_max;
        let layout = self.layout(max_label);
        let format_cancelled = |row: &FetchRow| {
            let cols = row_columns(layout, name_max, version_max, &row.label, &row.version);
            if row.downloads == 0 && row.cached > 0 {
                batch_success_line(
                    palette,
                    layout,
                    cols,
                    &row.label,
                    &row.version,
                    Some("cached"),
                    None,
                )
            } else {
                batch_failure_line(
                    palette,
                    layout,
                    cols,
                    &row.label,
                    &row.version,
                    Some("cancelled"),
                )
            }
        };
        if rows.dashboard.mode == packages::FetchMode::Dashboard {
            rows.dashboard.collapsed = true;
            self.clear_dashboard_bars(&mut rows);
            let mut lines = Vec::new();
            let ordered: Vec<String> = rows.labels.iter().map(|(name, _)| name.clone()).collect();
            for name in ordered {
                if let Some(row) = rows.fetch.get_mut(&name)
                    && !row.committed
                {
                    lines.push(format_cancelled(row));
                    row.committed = true;
                }
            }
            for row in rows.fetch.values_mut().filter(|row| !row.committed) {
                lines.push(format_cancelled(row));
                row.committed = true;
            }
            self.preserve_finished(&mut rows);
            drop(rows);
            for line in lines {
                self.message(&line);
            }
            return;
        }
        let mut committed = Vec::new();
        for row in rows.fetch.values_mut().filter(|row| !row.committed) {
            let line = format_cancelled(row);
            row.bar.disable_steady_tick();
            row.bar.set_style(self.inner.committed_style.clone());
            row.bar.finish_with_message(line);
            committed.push(std::mem::replace(&mut row.bar, ProgressBar::hidden()));
            row.committed = true;
        }
        rows.finished.extend(committed);
        self.preserve_finished(&mut rows);
    }

    /// Settle any active phase spinner and commit completed rows before a heading enters history.
    fn write_heading(&self, heading: &str) {
        {
            let mut rows = self
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            self.settle_phase_locked(&mut rows);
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

    /// Update a live bar's message and toggle its timer style only when the slot changes.
    pub(super) fn set_live_bar(
        &self,
        bar: &ProgressBar,
        timed_state: &mut bool,
        line: String,
        timed: bool,
    ) {
        if *timed_state != timed {
            if timed {
                bar.set_message(line);
                bar.set_style(self.inner.timed_active_style.clone());
            } else {
                bar.set_style(self.inner.active_style.clone());
                bar.set_message(line);
            }
            *timed_state = timed;
        } else {
            bar.set_message(line);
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
        let mut settled_batches = Vec::new();
        for (id, mut row) in rows.live.drain() {
            if let live::LiveId::Batch(batch_id) = id
                && let Some(line) = row.settled.take()
            {
                settled_batches.push((batch_id, line));
            }
            self.remove_live_bar(&row.bar);
        }
        settled_batches.sort_by_key(|(batch_id, _)| *batch_id);
        let flush_lines: Vec<String> = settled_batches.into_iter().map(|(_, line)| line).collect();
        self.clear_dashboard_bars(&mut rows);
        for (_, row) in rows.fetch.drain() {
            if !row.committed {
                row.bar.disable_steady_tick();
                row.bar.finish_and_clear();
                self.inner.multi.remove(&row.bar);
            }
        }
        for (_, row) in rows.bucket.drain() {
            row.bar.disable_steady_tick();
            row.bar.finish_and_clear();
            self.inner.multi.remove(&row.bar);
        }
        self.clear_transient_locked(&mut rows);
        self.preserve_finished(&mut rows);
        rows.has_section = false;
        rows.labels.clear();
        rows.max_label = 0;
        rows.name_max = 0;
        rows.version_max = 0;
        rows.bucket_max_label = 0;
        rows.batch_pending.clear();
        rows.failed_names.clear();
        rows.warned_names.clear();
        rows.fetch_ready = false;
        rows.dashboard = packages::Dashboard::default();
        rows.active_package = None;
        rows.operands.clear();
        rows.reported.clear();
        rows.hooks.clear();
        rows.suggestions.clear();
        rows.footer_suggestions.clear();
        rows.footer_notes.clear();
        drop(rows);
        for line in flush_lines {
            self.message(&line);
        }
    }
}

pub struct Session {
    progress: Progress,
    started: Instant,
}

impl Session {
    /// Clear transient rows without adding a misleading completion summary.
    pub fn finish_cancelled(self) {
        self.progress.settle_cancelled_fetches();
        self.progress.clear();
    }

    /// Print persistent outcome lines only on interactive stderr.
    pub fn finish_with(self, outcome: Outcome<'_>) {
        let (notes, suggestions, failed_names, warned_names) = {
            let mut rows = self
                .progress
                .inner
                .rows
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            (
                std::mem::take(&mut rows.footer_notes),
                std::mem::take(&mut rows.footer_suggestions),
                std::mem::take(&mut rows.failed_names),
                std::mem::take(&mut rows.warned_names),
            )
        };
        self.progress.finish_phase();
        self.progress.clear();
        if self.progress.inner.enabled {
            let palette = self.progress.inner.palette;
            let reporting_failed = {
                let output = self
                    .progress
                    .inner
                    .output
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                output.failed()
            };
            let outcome = if reporting_failed {
                outcome.reporting_failed()
            } else {
                outcome
            };
            let suggestion_lines = suggestion_footer(&suggestions);
            let has_notes_or_suggestions = !notes.is_empty() || !suggestion_lines.is_empty();
            if has_notes_or_suggestions {
                self.progress.message("");
            }
            if !notes.is_empty() {
                self.progress.section_heading("Notes");
                for (name, note) in notes {
                    self.progress.message(&format!("  {}", sanitize(&name)));
                    for line in note.split('\n') {
                        let line = format!("  │ {}", sanitize(line.trim_end_matches('\r')));
                        self.progress
                            .message(&palette.wrap(Style::new().dim(), &line));
                    }
                }
            }
            if !suggestion_lines.is_empty() {
                self.progress.section_heading("Suggestions");
                for line in suggestion_lines {
                    let line = palette.wrap(Style::new().yellow().dim(), &sanitize(&line));
                    self.progress.message(&line);
                }
            }
            let has_summary_items = !failed_names.is_empty() || !warned_names.is_empty();
            if has_summary_items {
                self.progress.message("");
                self.progress.section_heading("Summary");
                let max_width = self.progress.width().min(columns::COMMITTED_WIDTH);
                let indent = " ".repeat(SUMMARY_PREFIX);
                if !failed_names.is_empty() {
                    let glyph = palette.wrap(Style::new().red(), "✘");
                    let label = palette.wrap(Style::new().red(), "failed  ");
                    for (index, chunk) in summary_name_lines(&failed_names, max_width)
                        .into_iter()
                        .enumerate()
                    {
                        let line = if index == 0 {
                            format!("  {glyph} {label}  {chunk}")
                        } else {
                            format!("{indent}{chunk}")
                        };
                        self.progress.message(&line);
                    }
                }
                if !warned_names.is_empty() {
                    let glyph = palette.wrap(Style::new().yellow(), "⚠");
                    let label = palette.wrap(Style::new().yellow(), "warnings");
                    for (index, chunk) in summary_name_lines(&warned_names, max_width)
                        .into_iter()
                        .enumerate()
                    {
                        let line = if index == 0 {
                            format!("  {glyph} {label}  {chunk}")
                        } else {
                            format!("{indent}{chunk}")
                        };
                        self.progress.message(&line);
                    }
                }
            } else if has_notes_or_suggestions {
                self.progress.message("");
            }
            let line = outcome.line(palette, self.started.elapsed());
            self.progress.message(&line);
        }
    }
}

impl Drop for Session {
    /// Remove unfinished rows without erasing headings or completed package records.
    fn drop(&mut self) {
        self.progress.clear();
    }
}
