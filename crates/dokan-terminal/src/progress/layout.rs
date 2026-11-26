use std::time::Duration;

use super::{
    BAR_WIDTH, GAUGE_SLOT, LABEL_WIDTH, Palette, SIZE_WIDTH, TIME_WIDTH, bar_text, label_width,
    time_text,
};

/// Share a batch's label width while dropping optional columns on small terminals.
#[derive(Clone, Copy)]
pub(super) struct RowLayout {
    label: usize,
    terminal: usize,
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
        const BAR_WIDTH: usize = 30;
        const BAR_GAP: usize = 8;
        const MIN_DETAIL_WIDTH: usize = 20;

        let label_columns = max_label.max(label_width(name, version));
        let prefix = 4 + label_columns;
        const DETAIL_GAP: usize = 2;
        let show_gauge =
            prefix + BAR_GAP + BAR_WIDTH + DETAIL_GAP + MIN_DETAIL_WIDTH <= self.terminal;
        let mut line = super::batch_label(palette, name, version, label_columns);

        if show_gauge {
            line.push_str(&" ".repeat(BAR_GAP));
            if let Some((worked, total)) = gauge {
                line.push_str(&bar_text(palette, worked, total, BAR_WIDTH));
            } else {
                line.push_str(&" ".repeat(BAR_WIDTH));
            }
            line.push_str(&" ".repeat(DETAIL_GAP));
        } else {
            line.push_str(&" ".repeat(DETAIL_GAP));
        }

        let detail_columns = console::measure_text_width(detail);
        let available = self.terminal.saturating_sub(
            prefix
                + if show_gauge {
                    BAR_GAP + BAR_WIDTH + DETAIL_GAP
                } else {
                    DETAIL_GAP
                },
        );
        if detail_columns <= available {
            line.push_str(detail);
        } else {
            line.push_str("\n    ");
            line.push_str(detail);
        }
        line
    }
}
