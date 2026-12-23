use std::time::Duration;

use dokan_core::DownloadSegments;

use super::{
    BAR_WIDTH, GAUGE_SLOT, LABEL_WIDTH, Palette, SIZE_WIDTH, TIME_WIDTH, bar_text,
    columns::{Columns, DETAIL_GAP, INDENT, LABEL_GAP, truncate_middle},
    label_width, time_text,
};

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
