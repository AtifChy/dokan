use std::borrow::Cow;

pub(super) const MAX_CONTENT: usize = 120;
/// Margin shared by result rows and their top-level diagnostics.
pub(super) const ROW_MARGIN: &str = "  ";
/// Align the warning bar with the heading text following `:: `.
pub(super) const HEADING_MARGIN: &str = "   ";
/// Margin retained for nested hook and script output.
pub(super) const NESTED_MARGIN: &str = "    ";
const RESULT_MARKER_WIDTH: usize = 1;
const RESULT_MARKER_GAP: usize = 1;
/// Shared right rail width for committed scrollback rows across all phases.
pub(super) const COMMITTED_WIDTH: usize = 80;
/// Fixed width reserved for the status/action and elapsed columns on the rail.
pub(super) const STATUS_WIDTH: usize = 20;
pub(super) const INDENT: usize = ROW_MARGIN.len() + RESULT_MARKER_WIDTH + RESULT_MARKER_GAP;
pub(super) const LABEL_GAP: usize = 2;
pub(super) const DETAIL_GAP: usize = 2;
pub(super) const MIN_BAR: usize = 8;
pub(super) const MAX_BAR: usize = 40;
pub(super) const MAX_LABEL: usize = 40;
pub(super) const WIDE: usize = 100;

/// Statistics tier shown after the gauge, ordered from richest to leanest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stats {
    Full,
    NoEta,
    Sizes,
    Received,
    Percent,
}

impl Stats {
    /// Width reserved for the statistics column of this tier.
    pub fn cells(self) -> usize {
        match self {
            Self::Full => 45,
            Self::NoEta => 36,
            Self::Sizes => 23,
            Self::Received => 15,
            Self::Percent => 4,
        }
    }

    /// Smallest gauge width accepted before falling back to a leaner tier.
    pub fn min_bar(self) -> usize {
        match self {
            Self::Full => 24,
            Self::NoEta => 16,
            Self::Sizes => 10,
            Self::Received => MIN_BAR,
            Self::Percent => 0,
        }
    }
}

/// Shared column widths for every batch row at a given terminal width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Columns {
    pub label: usize,
    pub bar: Option<usize>,
    pub stats: Stats,
    pub width: usize,
}

impl Columns {
    /// Reserve statistics first, then the bounded label column, then the gauge.
    pub fn compute(terminal: usize, label_need: usize) -> Self {
        let width = terminal.min(MAX_CONTENT);
        let min_label = if width >= WIDE { 24 } else { 12 };
        let label = label_need.max(min_label).min(MAX_LABEL.max(min_label));
        for stats in [Stats::Full, Stats::NoEta, Stats::Sizes, Stats::Received] {
            let fixed = INDENT + label + LABEL_GAP + DETAIL_GAP + stats.cells();
            if fixed + stats.min_bar() <= width {
                let bar = (width - fixed).min(MAX_BAR);
                return Self {
                    label,
                    bar: Some(bar),
                    stats,
                    width,
                };
            }
        }
        Self {
            label,
            bar: None,
            stats: Stats::Percent,
            width,
        }
    }
}

/// Shorten text to at most `width` display cells by replacing its middle with `…`.
pub(super) fn truncate_middle(text: &str, width: usize) -> Cow<'_, str> {
    if console::measure_text_width(text) <= width {
        return Cow::Borrowed(text);
    }
    if width == 0 {
        return Cow::Borrowed("");
    }
    if width == 1 {
        return Cow::Borrowed("…");
    }
    let budget = width - 1;
    let head_budget = budget / 2;
    let tail_budget = budget - head_budget;
    let mut head_end = 0;
    let mut head_width = 0;
    let mut buffer = [0u8; 4];
    for (index, ch) in text.char_indices() {
        let ch_width = console::measure_text_width(ch.encode_utf8(&mut buffer));
        if head_width + ch_width > head_budget {
            break;
        }
        head_width += ch_width;
        head_end = index + ch.len_utf8();
    }
    let mut tail_start = text.len();
    let mut tail_width = 0;
    for (index, ch) in text.char_indices().rev() {
        if index < head_end {
            break;
        }
        let ch_width = console::measure_text_width(ch.encode_utf8(&mut buffer));
        if tail_width + ch_width > tail_budget {
            break;
        }
        tail_width += ch_width;
        tail_start = index;
    }
    let mut out = String::with_capacity(head_end + '…'.len_utf8() + (text.len() - tail_start));
    out.push_str(&text[..head_end]);
    out.push('…');
    out.push_str(&text[tail_start..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify selected label, gauge and stats tiers across representative widths.
    #[test]
    fn compute_matches_width_tiers() {
        let cases = [
            (30, 8, 12, None, Stats::Percent, 30),
            (50, 8, 12, Some(15), Stats::Received, 50),
            (60, 8, 12, Some(17), Stats::Sizes, 60),
            (80, 8, 12, Some(24), Stats::NoEta, 80),
            (100, 8, 24, Some(32), Stats::NoEta, 100),
            (120, 8, 24, Some(40), Stats::Full, 120),
            (140, 8, 24, Some(40), Stats::Full, 120),
            (200, 8, 24, Some(40), Stats::Full, 120),
            (30, 24, 24, None, Stats::Percent, 30),
            (50, 24, 24, None, Stats::Percent, 50),
            (60, 24, 24, Some(13), Stats::Received, 60),
            (80, 24, 24, Some(25), Stats::Sizes, 80),
            (100, 24, 24, Some(32), Stats::NoEta, 100),
            (120, 24, 24, Some(40), Stats::Full, 120),
            (140, 24, 24, Some(40), Stats::Full, 120),
            (200, 24, 24, Some(40), Stats::Full, 120),
            (30, 45, 40, None, Stats::Percent, 30),
            (50, 45, 40, None, Stats::Percent, 50),
            (60, 45, 40, None, Stats::Percent, 60),
            (80, 45, 40, Some(17), Stats::Received, 80),
            (100, 45, 40, Some(16), Stats::NoEta, 100),
            (120, 45, 40, Some(27), Stats::Full, 120),
            (140, 45, 40, Some(27), Stats::Full, 120),
            (200, 45, 40, Some(27), Stats::Full, 120),
        ];
        for (terminal, need, label, bar, stats, width) in cases {
            let expected = Columns {
                label,
                bar,
                stats,
                width,
            };
            assert_eq!(
                Columns::compute(terminal, need),
                expected,
                "terminal={terminal} need={need}"
            );
        }
    }

    /// Guarantee every visible gauge fits within the capped terminal width.
    #[test]
    fn compute_invariants_hold_across_widths() {
        for terminal in 0..=220 {
            for need in [0, 10, 30, 60] {
                let cols = Columns::compute(terminal, need);
                assert_eq!(cols.width, terminal.min(MAX_CONTENT));
                if let Some(bar) = cols.bar {
                    assert!(bar >= MIN_BAR);
                    assert!(bar <= MAX_BAR);
                    assert!(
                        INDENT + cols.label + LABEL_GAP + bar + DETAIL_GAP + cols.stats.cells()
                            <= cols.width,
                        "overflow for terminal={terminal} need={need}: {cols:?}"
                    );
                } else {
                    assert_eq!(cols.stats, Stats::Percent);
                }
            }
        }
    }

    /// Middle truncation preserves head and tail and respects Unicode display widths.
    #[test]
    fn truncate_middle_handles_ascii_cjk_combining_and_tiny_widths() {
        assert!(matches!(
            truncate_middle("short.zip", 12),
            Cow::Borrowed("short.zip")
        ));
        let truncated = truncate_middle("vc_redist.x64.exe", 14);
        assert_eq!(console::measure_text_width(&truncated), 14);
        assert!(truncated.contains('…'));
        assert!(truncated.starts_with("vc_red"), "{truncated}");
        assert!(truncated.ends_with("x64.exe"), "{truncated}");

        for width in 0..=20 {
            let cjk = truncate_middle("日本語のファイル.zip", width);
            assert!(
                console::measure_text_width(&cjk) <= width,
                "width={width} got={cjk:?}"
            );
            let combining = truncate_middle("cafe\u{0301}-archive-x64.zip", width);
            assert!(
                console::measure_text_width(&combining) <= width,
                "width={width} got={combining:?}"
            );
        }

        assert_eq!(truncate_middle("abcdef", 0), "");
        assert_eq!(truncate_middle("abcdef", 1), "…");
        assert_eq!(truncate_middle("abcdef", 2), "…f");
    }
}
