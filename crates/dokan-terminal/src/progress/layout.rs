use std::time::Duration;

use dokan_core::DownloadSegments;

use super::{
    Palette, bar_text,
    columns::{self, Columns, DETAIL_GAP, INDENT, LABEL_GAP, truncate_middle},
    label_width,
};

pub(super) const ACTION_WIDTH: usize = 12;
pub(super) const INSTALL_TIME_WIDTH: usize = 6;
const MIN_INSTALL_NAME: usize = 6;
const MAX_INSTALL_NAME: usize = 28;
const MIN_INSTALL_VERSION: usize = 8;

/// Shared column widths for install, update and removal rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct InstallColumns {
    pub name: usize,
    pub version: Option<usize>,
    pub show_action: bool,
    pub show_time: bool,
    pub width: usize,
}

impl InstallColumns {
    /// Compute aligned name, version, action and elapsed columns anchored to the committed rail.
    pub fn compute(terminal: usize, name_need: usize, version_need: usize) -> Self {
        let width = terminal.min(columns::COMMITTED_WIDTH);
        let max_name = if width >= 70 { MAX_INSTALL_NAME } else { 20 };
        let name = name_need.clamp(MIN_INSTALL_NAME, max_name);
        let show_time = width >= 50 && INDENT + name + 2 + INSTALL_TIME_WIDTH <= width;
        let time_reserve = if show_time { 2 + INSTALL_TIME_WIDTH } else { 0 };
        let show_action = width >= 50 && INDENT + name + 2 + ACTION_WIDTH + time_reserve <= width;
        let action_reserve = if show_action { 2 + ACTION_WIDTH } else { 0 };
        let right_reserve = action_reserve + time_reserve;
        let avail_version = width.saturating_sub(INDENT + name + 2 + right_reserve);
        let version = (version_need > 0
            && width >= 70
            && show_action
            && avail_version >= MIN_INSTALL_VERSION)
            .then_some(avail_version);
        Self {
            name,
            version,
            show_action,
            show_time,
            width,
        }
    }

    /// Return the visible column where the right-aligned elapsed time ends.
    pub fn time_end(self) -> Option<usize> {
        self.show_time.then_some(self.width)
    }
}

/// Borrowed fields rendered onto one install, update or removal row.
pub(super) struct InstallRow<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub status: &'a str,
    pub status_red: bool,
    pub elapsed: Option<Duration>,
}

/// Share the terminal width budget while dropping optional columns on small terminals.
#[derive(Clone, Copy)]
pub(super) struct RowLayout {
    terminal: usize,
}

/// Keep gauge snapshots Copy and allocation-free with up to 16 inline segments.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy)]
pub(super) enum BatchGauge {
    Whole(u64, u64),
    Split(DownloadSegments),
}

impl RowLayout {
    /// Return the shared right rail column for committed scrollback rows.
    pub fn committed_width(self) -> usize {
        self.terminal.min(columns::COMMITTED_WIDTH)
    }

    /// Align committed left text and right metadata onto the shared right rail.
    pub fn committed_line(self, left: &str, right: &str) -> String {
        if right.is_empty() {
            return left.to_owned();
        }
        let rail = self.committed_width();
        let left_w = console::measure_text_width(left);
        let right_w = console::measure_text_width(right);
        if INDENT + left_w + 2 + right_w <= rail {
            let pad = rail - INDENT - left_w - right_w;
            format!("{left}{}{right}", " ".repeat(pad))
        } else if INDENT + left_w + 2 + right_w <= self.terminal.min(columns::MAX_CONTENT) {
            format!("{left}  {right}")
        } else {
            format!("{left}\n    {right}")
        }
    }

    /// Render a live bucket or single-row status anchored to the shared status column.
    pub fn bucket_live_line(
        self,
        palette: Palette,
        name: &str,
        max_label: usize,
        gauge: Option<(u64, u64)>,
        detail: &str,
    ) -> String {
        let rail = self.committed_width();
        let detail_w = console::measure_text_width(detail);
        let status_col = rail.saturating_sub(columns::STATUS_WIDTH);
        let label_col = max_label.clamp(12, 24);
        if let Some((worked, total)) = gauge {
            let gauge_start = INDENT + label_col + 2;
            let base_bar = status_col.saturating_sub(gauge_start + 2);
            if base_bar >= columns::MIN_BAR {
                let shrink = if status_col + detail_w > rail {
                    (status_col + detail_w - rail).min(base_bar - columns::MIN_BAR)
                } else {
                    0
                };
                let bar_width = base_bar - shrink;
                let name_width = console::measure_text_width(name);
                let mut line = if name_width <= label_col {
                    let mut text = palette.bold(name);
                    text.push_str(&" ".repeat(label_col - name_width));
                    text
                } else {
                    format!("{}\n    {}", palette.bold(name), " ".repeat(label_col))
                };
                line.push_str("  ");
                line.push_str(&bar_text(palette, worked, total, bar_width));
                line.push_str("  ");
                if gauge_start + bar_width + 2 + detail_w <= self.terminal.min(columns::MAX_CONTENT)
                {
                    line.push_str(detail);
                } else {
                    while line.ends_with(' ') {
                        line.pop();
                    }
                    line.push_str("\n    ");
                    line.push_str(detail);
                }
                return line;
            }
        }
        let left = palette.bold(name);
        let left_w = console::measure_text_width(&left);
        if !detail.is_empty()
            && rail >= 50
            && INDENT + left_w + 2 <= status_col
            && status_col + detail_w <= self.terminal.min(columns::MAX_CONTENT)
        {
            format!("{left}{}{detail}", " ".repeat(status_col - INDENT - left_w))
        } else {
            self.committed_line(&left, detail)
        }
    }

    /// Receive terminal width explicitly so virtual-terminal tests use the same layout.
    pub fn new(_label: usize, terminal: usize) -> Self {
        Self { terminal }
    }

    /// Keep package and bucket batch rows on the same fixed label/bar/detail grid.
    pub fn batch_line(
        self,
        palette: Palette,
        name: &str,
        version: &str,
        max_label: usize,
        gauge: Option<(u64, u64)>,
        detail: &str,
    ) -> String {
        self.batch_gauge_line(
            palette,
            name,
            version,
            max_label,
            gauge.map(|(bytes, total)| BatchGauge::Whole(bytes, total)),
            detail,
        )
    }

    /// Compute adaptive batch columns for this terminal width and shared label need.
    pub fn columns(self, label_need: usize) -> Columns {
        Columns::compute(self.terminal, label_need)
    }

    /// Render side-by-side range bars inside the same columns as a whole-file bar.
    pub fn batch_gauge_line(
        self,
        palette: Palette,
        name: &str,
        version: &str,
        max_label: usize,
        gauge: Option<BatchGauge>,
        detail: &str,
    ) -> String {
        let cols = self.columns(max_label);
        let own = label_width(name, version);
        let name_width = console::measure_text_width(name);
        let mut line = if own <= cols.label {
            super::batch_label(palette, name, version, cols.label)
        } else if !version.is_empty() && name_width + 1 + 2 <= cols.label {
            let version_budget = cols.label - name_width - 1;
            let truncated = truncate_middle(version, version_budget);
            super::batch_label(palette, name, &truncated, cols.label)
        } else {
            let mut overflow = palette.bold(name);
            if !version.is_empty() {
                overflow.push_str(&palette.dim(&format!(" {version}")));
            }
            overflow.push_str("\n    ");
            overflow.push_str(&" ".repeat(cols.label));
            overflow
        };

        self.append_batch_gauge_and_detail(&mut line, palette, cols, gauge, detail);
        line
    }

    /// Append the gauge column (whole or split) and fit the detail text inside remaining cells.
    fn append_batch_gauge_and_detail(
        self,
        line: &mut String,
        palette: Palette,
        cols: Columns,
        gauge: Option<BatchGauge>,
        detail: &str,
    ) {
        if let Some(bar_width) = cols.bar {
            line.push_str(&" ".repeat(LABEL_GAP));
            match gauge {
                Some(BatchGauge::Whole(bytes, total)) => {
                    line.push_str(&bar_text(palette, bytes, total, bar_width));
                }
                Some(BatchGauge::Split(segments)) => {
                    let segments = segments.as_slice();
                    let count = segments.len();
                    if bar_width >= 2 * count - 1 {
                        let columns = bar_width - (count - 1);
                        for (index, segment) in segments.iter().enumerate() {
                            if index > 0 {
                                line.push(' ');
                            }
                            let width = columns / count + usize::from(index < columns % count);
                            line.push_str(&bar_text(palette, segment.bytes, segment.total, width));
                        }
                    } else {
                        let bytes = segments.iter().map(|segment| segment.bytes).sum();
                        let total = segments.iter().map(|segment| segment.total).sum();
                        line.push_str(&bar_text(palette, bytes, total, bar_width));
                    }
                }
                None => line.push_str(&" ".repeat(bar_width)),
            }
            line.push_str(&" ".repeat(DETAIL_GAP));
        } else {
            line.push_str(&" ".repeat(DETAIL_GAP));
        }

        let detail_columns = console::measure_text_width(detail);
        let used = INDENT
            + cols.label
            + match cols.bar {
                Some(bar_width) => LABEL_GAP + bar_width + DETAIL_GAP,
                None => DETAIL_GAP,
            };
        let available = cols.width.saturating_sub(used);
        if detail_columns <= available {
            line.push_str(detail);
        } else {
            line.push_str("\n    ");
            line.push_str(detail);
        }
    }

    /// Compute adaptive install columns for this terminal width and batch needs.
    pub fn install_columns(self, name_need: usize, version_need: usize) -> InstallColumns {
        InstallColumns::compute(self.terminal, name_need, version_need)
    }

    /// Render an install, update or removal row anchored to the shared committed right rail.
    pub fn install_line(
        self,
        palette: Palette,
        cols: InstallColumns,
        row: InstallRow<'_>,
    ) -> String {
        let time_reserve = if cols.show_time {
            2 + INSTALL_TIME_WIDTH
        } else {
            0
        };
        let action_col = cols.width.saturating_sub(ACTION_WIDTH + time_reserve);
        let name_width = console::measure_text_width(row.name);
        let single_line_long_name = cols.version.is_none()
            && ((cols.show_action && INDENT + name_width + 2 <= action_col)
                || (!cols.show_action
                    && row.status.is_empty()
                    && cols.show_time
                    && INDENT + name_width + 2 + INSTALL_TIME_WIDTH <= cols.width)
                || (row.status.is_empty() && row.elapsed.is_none()));
        let mut line = if name_width <= cols.name {
            let mut text = palette.bold(row.name);
            text.push_str(&" ".repeat(cols.name - name_width));
            text
        } else if single_line_long_name {
            palette.bold(row.name)
        } else {
            let mut text = palette.bold(row.name);
            text.push_str("\n    ");
            text.push_str(&" ".repeat(cols.name));
            text
        };

        if let Some(version_width) = cols.version {
            let short = truncate_middle(row.version, version_width);
            let short_width = console::measure_text_width(&short);
            line.push_str("  ");
            line.push_str(&palette.dim(&short));
            line.push_str(&" ".repeat(version_width.saturating_sub(short_width)));
        }

        let styled_status = if row.status.is_empty() {
            String::new()
        } else if row.status_red {
            palette.wrap(console::Style::new().red(), row.status)
        } else {
            palette.dim(row.status)
        };
        let status_width = console::measure_text_width(row.status);
        if cols.show_action {
            if cols.version.is_some() {
                line.push_str("  ");
            } else {
                let current = line.rsplit('\n').next().map_or(0, |tail| {
                    if line.contains('\n') {
                        console::measure_text_width(tail)
                    } else {
                        INDENT + console::measure_text_width(tail)
                    }
                });
                line.push_str(&" ".repeat(action_col.saturating_sub(current).max(2)));
            }
            if action_col + status_width <= self.terminal.min(columns::MAX_CONTENT) {
                line.push_str(&styled_status);
                if cols.show_time && row.elapsed.is_some() {
                    line.push_str(&" ".repeat(ACTION_WIDTH.saturating_sub(status_width)));
                }
            } else {
                while line.ends_with(' ') {
                    line.pop();
                }
                line.push_str("\n    ");
                line.push_str(&styled_status);
            }
        } else if row.status_red && !row.status.is_empty() {
            let current = line
                .rsplit('\n')
                .next()
                .map_or(0, |tail| INDENT + console::measure_text_width(tail));
            if current + 2 + status_width <= cols.width {
                line.push_str("  ");
                line.push_str(&styled_status);
            } else {
                line.push_str("\n    ");
                line.push_str(&styled_status);
            }
        }

        if cols.show_time
            && let Some(elapsed) = row.elapsed
        {
            let text = super::summary::elapsed_text(elapsed);
            let padded = format!("{text:>INSTALL_TIME_WIDTH$}");
            let current = line.rsplit('\n').next().map_or(0, |tail| {
                if line.contains('\n') {
                    console::measure_text_width(tail)
                } else {
                    INDENT + console::measure_text_width(tail)
                }
            });
            let time_width = console::measure_text_width(&padded);
            if current + 2 + time_width <= cols.width {
                let pad = cols.width - current - time_width;
                line.push_str(&" ".repeat(pad));
                line.push_str(&palette.dim(&padded));
            }
        }

        if row.elapsed.is_none() && row.status.is_empty() {
            while line.ends_with(' ') {
                line.pop();
            }
        }
        line
    }

    /// Pad an active line to the trailing live timer slot when it fits on the rail.
    pub fn reserve_live_timer(self, line: String) -> (String, bool) {
        self.reserve_live_timer_with_prefix(line, INDENT)
    }

    /// Pad an active line using an explicit single-line prefix width before the text.
    pub fn reserve_live_timer_with_prefix(
        self,
        mut line: String,
        prefix_width: usize,
    ) -> (String, bool) {
        let rail = self.committed_width();
        if rail < 50 {
            return (line, false);
        }
        let current = line.rsplit('\n').next().map_or(0, |tail| {
            if line.contains('\n') {
                console::measure_text_width(tail)
            } else {
                prefix_width + console::measure_text_width(tail)
            }
        });
        let slot_start = rail.saturating_sub(2 + INSTALL_TIME_WIDTH);
        if current <= slot_start {
            line.push_str(&" ".repeat(slot_start - current));
            (line, true)
        } else {
            (line, false)
        }
    }

    /// Format an active install row and report whether a trailing live timer slot fits.
    pub fn install_live_line(
        self,
        palette: Palette,
        cols: InstallColumns,
        row: InstallRow<'_>,
    ) -> (String, bool) {
        let line = self.install_line(palette, cols, row);
        if !cols.show_time {
            return (line, false);
        }
        self.reserve_live_timer(line)
    }

    /// Render an indented multi-artifact child row aligned with its parent gauge column.
    pub fn batch_child_line(
        self,
        palette: Palette,
        branch: &str,
        filename: &str,
        max_label: usize,
        gauge: Option<BatchGauge>,
        detail: &str,
    ) -> String {
        let cols = self.columns(max_label);
        let branch_width = console::measure_text_width(branch);
        let name_budget = cols.label.saturating_sub(branch_width);
        let short = truncate_middle(filename, name_budget);
        let used_label = branch_width + console::measure_text_width(&short);
        let mut line = palette.dim(branch);
        line.push_str(&short);
        line.push_str(&" ".repeat(cols.label.saturating_sub(used_label)));
        self.append_batch_gauge_and_detail(&mut line, palette, cols, gauge, detail);
        line
    }
}
