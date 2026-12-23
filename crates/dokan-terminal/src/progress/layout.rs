use std::time::Duration;

use dokan_core::DownloadSegments;

use super::{
    BAR_WIDTH, GAUGE_SLOT, LABEL_WIDTH, Palette, SIZE_WIDTH, TIME_WIDTH, bar_text,
    columns::{self, Columns, DETAIL_GAP, INDENT, LABEL_GAP, truncate_middle},
    label_width, rate, time_text,
};

pub(super) const ACTION_WIDTH: usize = 12;
pub(super) const INSTALL_TIME_WIDTH: usize = 6;
const MAX_VERSION: usize = 24;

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
    /// Compute aligned name, version, action and elapsed columns for this terminal width.
    pub fn compute(terminal: usize, name_need: usize, version_need: usize) -> Self {
        let width = terminal.min(columns::MAX_CONTENT);
        let min_name = if width >= columns::WIDE { 24 } else { 12 };
        let name = name_need
            .max(min_name)
            .min(columns::MAX_LABEL.max(min_name));
        let version_target = if version_need == 0 {
            0
        } else {
            version_need
                .max(if width >= 90 { 20 } else { 14 })
                .min(MAX_VERSION)
        };
        let show_time = width >= 50 && INDENT + name + 2 + INSTALL_TIME_WIDTH <= width;
        let time_reserve = if show_time { 2 + INSTALL_TIME_WIDTH } else { 0 };
        let show_action = width >= 50 && INDENT + name + 2 + ACTION_WIDTH + time_reserve <= width;
        let version = (version_target > 0
            && width >= 70
            && show_action
            && INDENT + name + 2 + version_target + 2 + ACTION_WIDTH + time_reserve <= width)
            .then_some(version_target);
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
        if !self.show_time {
            return None;
        }
        let mut col = INDENT + self.name;
        if let Some(version) = self.version {
            col += 2 + version;
        }
        if self.show_action {
            col += 2 + ACTION_WIDTH;
        }
        Some(col + 2 + INSTALL_TIME_WIDTH)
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

/// Share a batch's label width while dropping optional columns on small terminals.
#[derive(Clone, Copy)]
pub(super) struct RowLayout {
    label: usize,
    terminal: usize,
}

#[derive(Clone, Copy)]
pub(super) enum BatchGauge {
    Whole(u64, u64),
    Split(DownloadSegments),
}

impl RowLayout {
    /// Receive terminal width explicitly so virtual-terminal tests use the same layout.
    pub fn new(label: usize, terminal: usize) -> Self {
        Self { label, terminal }
    }

    /// Preserve full identities and details when the fixed grid cannot fit.
    pub fn line(
        self,
        palette: Palette,
        name: &str,
        version: &str,
        gauge: Option<(u64, u64)>,
        detail: &str,
        elapsed: Option<Duration>,
    ) -> String {
        let visible_label = label_width(name, version);
        let label_columns = self.label.max(visible_label);
        let grid_label = label_columns.max(LABEL_WIDTH);
        let detail_columns = console::measure_text_width(detail);
        let grid_prefix = 4 + grid_label + GAUGE_SLOT;
        let grid = grid_prefix + SIZE_WIDTH <= self.terminal;
        let mut label = if grid {
            super::label_with(palette, name, version, grid_label)
        } else {
            let mut label = palette.bold(name);
            if !version.is_empty() {
                label.push_str(&palette.dim(&format!(" {version}")));
            }
            label
        };
        if grid {
            let detail_field = SIZE_WIDTH.max(detail_columns);
            let expansion = if gauge.is_some()
                && elapsed.is_none()
                && grid_prefix + SIZE_WIDTH + 2 + TIME_WIDTH <= self.terminal
            {
                (2 + TIME_WIDTH).saturating_sub(detail_field - SIZE_WIDTH)
            } else {
                0
            };
            label.push(' ');
            if let Some((worked, total)) = gauge {
                label.push_str(&bar_text(palette, worked, total, BAR_WIDTH + expansion));
            } else {
                label.push_str(&" ".repeat(BAR_WIDTH));
            }
            label.push(' ');
            let grid_width = grid_prefix + expansion + detail_field;
            if grid_width <= self.terminal {
                label.push_str(&" ".repeat(detail_field - detail_columns));
                label.push_str(detail);
                if let Some(elapsed) = elapsed
                    && grid_width + 2 + TIME_WIDTH <= self.terminal
                {
                    let time = time_text(elapsed);
                    if grid_width + 2 + console::measure_text_width(&time) <= self.terminal {
                        label.push_str("  ");
                        label.push_str(&palette.dim(&time));
                    }
                }
            } else {
                label.push_str("\n    ");
                label.push_str(detail);
            }
        } else if !detail.is_empty() {
            let available = self.terminal.saturating_sub(4 + label_columns + 2);
            if detail_columns <= available {
                label.push_str(&" ".repeat(label_columns - visible_label + 2));
                label.push_str(
                    &" ".repeat(available.min(SIZE_WIDTH).saturating_sub(detail_columns)),
                );
                label.push_str(detail);
            } else {
                label.push_str("\n    ");
                label.push_str(detail);
            }
        }
        label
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
        line
    }

    /// Compute adaptive install columns for this terminal width and batch needs.
    pub fn install_columns(self, name_need: usize, version_need: usize) -> InstallColumns {
        InstallColumns::compute(self.terminal, name_need, version_need)
    }

    /// Render an install, update or removal row with separate name, version and action columns.
    pub fn install_line(
        self,
        palette: Palette,
        cols: InstallColumns,
        row: InstallRow<'_>,
    ) -> String {
        let name_width = console::measure_text_width(row.name);
        let mut line = if name_width <= cols.name {
            let mut text = palette.bold(row.name);
            text.push_str(&" ".repeat(cols.name - name_width));
            text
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

        let styled_status = if row.status_red {
            palette.wrap(console::Style::new().red(), row.status)
        } else {
            palette.dim(row.status)
        };
        if cols.show_action {
            line.push_str("  ");
            line.push_str(&styled_status);
            if cols.show_time && row.elapsed.is_some() {
                let status_width = console::measure_text_width(row.status);
                line.push_str(&" ".repeat(ACTION_WIDTH.saturating_sub(status_width)));
            }
        } else if row.status_red && !row.status.is_empty() {
            let current = line
                .rsplit('\n')
                .next()
                .map_or(0, |tail| INDENT + console::measure_text_width(tail));
            let status_width = console::measure_text_width(row.status);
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
            let text = if elapsed.as_secs() < 60 {
                format!("{:.1}s", elapsed.as_secs_f64())
            } else {
                rate::duration_text(elapsed)
            };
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
                line.push_str("  ");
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

    /// Render an indented multi-artifact child row aligned with its parent gauge column.
    pub fn batch_child_line(
        self,
        palette: Palette,
        branch: &str,
        filename: &str,
        max_label: usize,
        gauge: Option<(u64, u64)>,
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
        if let Some(bar_width) = cols.bar {
            line.push_str(&" ".repeat(LABEL_GAP));
            match gauge {
                Some((bytes, total)) => line.push_str(&bar_text(palette, bytes, total, bar_width)),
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
        line
    }
}
