use std::io::{self, IsTerminal, Write};

use console::{Style, measure_text_width};
use dokan_core::Timestamp;

/// Select human-facing tables independently of mutation progress visibility.
#[derive(Clone, Copy)]
pub(crate) enum TableOutput {
    Redirected,
    Terminal,
}

impl TableOutput {
    /// Return true when stdout is an interactive terminal.
    pub(crate) fn is_terminal(self) -> bool {
        matches!(self, Self::Terminal)
    }
}

/// Inspect stdout only so redirecting diagnostic does not disable aligned tables.
pub(crate) fn stdout_output() -> TableOutput {
    if io::stdout().is_terminal() {
        TableOutput::Terminal
    } else {
        TableOutput::Redirected
    }
}

/// Render headers and rows with terminal styling or uncolored ASCII borders for redirection.
pub(crate) fn write_rows<const N: usize>(
    writer: &mut impl Write,
    headers: [&str; N],
    rows: impl IntoIterator<Item = [String; N]>,
    output: TableOutput,
) -> io::Result<()> {
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .map(|row| row.into_iter().collect())
        .collect();
    write_rows_dyn(writer, &headers, &rows, output)
}

/// Non-generic table renderer shared across every column count to avoid monomorphization.
fn write_rows_dyn(
    writer: &mut dyn Write,
    headers: &[&str],
    rows: &[Vec<String>],
    output: TableOutput,
) -> io::Result<()> {
    if rows.is_empty() || headers.is_empty() {
        return Ok(());
    }
    let cols = headers.len();
    let width = |text: &str| split_lines(text).map(measure_text_width).max().unwrap_or(0);
    let mut widths: Vec<usize> = headers.iter().map(|header| width(header)).collect();
    for row in rows {
        for (idx, cell) in row.iter().take(cols).enumerate() {
            widths[idx] = widths[idx].max(width(cell));
        }
    }

    let rounded = output.is_terminal();
    let mut out = String::new();
    if rounded {
        push_border(&mut out, &widths, '╭', '─', '┬', '╮');
    } else {
        push_border(&mut out, &widths, '+', '-', '+', '+');
    }

    let header_style = Style::new().green().bold().force_styling(true);
    let header_cells: Vec<Vec<&str>> = headers.iter().map(|h| split_lines(h).collect()).collect();
    push_row(
        &mut out,
        &header_cells,
        &widths,
        rounded,
        rounded,
        rounded.then_some(&header_style),
    );

    if rounded {
        push_border(&mut out, &widths, '├', '─', '┼', '┤');
    } else {
        push_border(&mut out, &widths, '+', '-', '+', '+');
    }

    writer.write_all(out.as_bytes())?;
    for row in rows {
        out.clear();
        let cells: Vec<Vec<&str>> = (0..cols)
            .map(|i| split_lines(row.get(i).map_or("", String::as_str)).collect())
            .collect();
        push_row(&mut out, &cells, &widths, rounded, false, None);
        writer.write_all(out.as_bytes())?;
    }

    out.clear();
    if rounded {
        push_border(&mut out, &widths, '╰', '─', '┴', '╯');
    } else {
        push_border(&mut out, &widths, '+', '-', '+', '+');
    }

    writer.write_all(out.as_bytes())
}

fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

fn push_border(out: &mut String, widths: &[usize], left: char, fill: char, mid: char, right: char) {
    out.push(left);
    for (idx, &width) in widths.iter().enumerate() {
        if idx > 0 {
            out.push(mid);
        }
        for _ in 0..width + 2 {
            out.push(fill);
        }
    }
    out.push(right);
    out.push('\n');
}

/// Align cells at their natural widths, including any explicit line breaks.
fn push_row(
    out: &mut String,
    cells: &[Vec<&str>],
    widths: &[usize],
    rounded: bool,
    center: bool,
    style: Option<&Style>,
) {
    let height = cells.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let sep = if rounded { '│' } else { '|' };
    for line_idx in 0..height {
        out.push(sep);
        for (col_idx, cell) in cells.iter().enumerate() {
            let width = widths[col_idx];
            let text = cell.get(line_idx).copied().unwrap_or("");
            let visible = measure_text_width(text);
            let pad = width.saturating_sub(visible);
            let (left_pad, right_pad) = if center {
                let left = pad / 2;
                (left, pad - left)
            } else {
                (0, pad)
            };
            out.push(' ');
            for _ in 0..left_pad {
                out.push(' ');
            }
            if let Some(style) = style {
                out.push_str(&style.apply_to(text).to_string());
            } else {
                out.push_str(text);
            }
            for _ in 0..right_pad {
                out.push(' ');
            }
            out.push(' ');
            out.push(sep);
        }
        out.push('\n');
    }
}

/// Format recorded UTC metadata in the system time zone, leaving unknown dates explicit.
pub(crate) fn updated_stamp(timestamp: Option<Timestamp>) -> String {
    timestamp
        .map(Timestamp::format_local_minute)
        .unwrap_or_else(|| "-".to_owned())
}

/// Accept an explicit offset so formatting tests do not depend on machine settings.
#[cfg(test)]
fn updated_stamp_in(timestamp: Option<Timestamp>, offset_minutes: i32) -> String {
    timestamp
        .map(|ts| ts.format_offset_minute(offset_minutes))
        .unwrap_or_else(|| "-".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dates use the selected zone, with minute precision and an explicit unknown marker.
    #[test]
    fn updated_dates_respect_time_zone_and_missing_metadata() {
        let timestamp = Some("2026-10-26T22:15:37Z".parse().unwrap());
        assert_eq!(updated_stamp_in(timestamp, 0), "2026-10-26 22:15");
        assert_eq!(updated_stamp_in(timestamp, 360), "2026-10-27 04:15");
        assert_eq!(updated_stamp_in(None, 0), "-");
    }

    /// Redirected tables have ASCII borders and headers without terminal escape sequences.
    #[test]
    fn updated_column_survives_redirected_and_terminal_rendering() {
        let headers = ["Name", "Updated"];
        let rows = || [["tool".to_owned(), "2026-10-27 04:15".to_owned()]];
        let mut plain = Vec::new();
        write_rows(&mut plain, headers, rows(), TableOutput::Redirected).unwrap();
        assert_eq!(
            String::from_utf8(plain).unwrap(),
            concat!(
                "+------+------------------+\n",
                "| Name | Updated          |\n",
                "+------+------------------+\n",
                "| tool | 2026-10-27 04:15 |\n",
                "+------+------------------+\n",
            )
        );
        let mut terminal = Vec::new();
        write_rows(&mut terminal, headers, rows(), TableOutput::Terminal).unwrap();
        let terminal = String::from_utf8(terminal).unwrap();
        assert!(terminal.contains("Updated") && terminal.contains("2026-10-27 04:15"));
        assert!(terminal.contains('╭') && terminal.contains("\x1b["));
    }

    /// Tables preserve complete long values, Unicode and authored line breaks.
    #[test]
    fn tables_keep_natural_width_and_multiline_cells() {
        let source = format!("https://example.test/{}", "a".repeat(100));
        for mode in [TableOutput::Redirected, TableOutput::Terminal] {
            let mut bytes = Vec::new();
            write_rows(
                &mut bytes,
                ["Name", "Source"],
                [["日本語\nsecond line".to_owned(), source.clone()]],
                mode,
            )
            .unwrap();
            let output = String::from_utf8(bytes).unwrap();
            assert_eq!(output.contains('\x1b'), mode.is_terminal());
            assert!(output.contains("Name") && output.contains("Source"));
            assert!(output.contains(&source));
            assert!(output.contains("日本語") && output.contains("second line"));
            assert_eq!(output.lines().count(), 6);
            assert!(output.lines().all(|line| !line.ends_with(' ')));
        }
    }

    /// Empty selections have no table, including headers, in either output mode.
    #[test]
    fn empty_tables_emit_nothing() {
        for mode in [TableOutput::Redirected, TableOutput::Terminal] {
            let mut bytes = Vec::new();
            write_rows(&mut bytes, ["Name"], std::iter::empty(), mode).unwrap();
            assert!(bytes.is_empty());
        }
    }
}
