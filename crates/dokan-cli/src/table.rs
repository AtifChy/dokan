use std::io::{self, IsTerminal, Write};

use console::{Style, measure_text_width, strip_ansi_codes};
use dokan_core::Timestamp;

/// Select human-facing tables independently of mutation progress visibility.
#[derive(Clone, Copy)]
pub(crate) enum TableOutput {
    Redirected,
    Terminal { columns: usize },
}

impl TableOutput {
    /// Return true when stdout is an interactive terminal.
    pub(crate) fn is_terminal(self) -> bool {
        matches!(self, Self::Terminal { .. })
    }

    /// Return terminal column width or unbounded width when stdout is redirected.
    pub(crate) fn summary_width(self) -> usize {
        match self {
            Self::Terminal { columns } => columns,
            Self::Redirected => usize::MAX,
        }
    }
}

/// Inspect stdout only so redirecting diagnostic does not disable aligned tables.
pub(crate) fn stdout_output() -> TableOutput {
    if io::stdout().is_terminal() {
        let columns = usize::from(console::Term::stdout().size().1);
        TableOutput::Terminal {
            columns: if columns == 0 { 80 } else { columns },
        }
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
    let mut widths: Vec<usize> = headers.iter().map(|h| measure_text_width(h)).collect();
    for row in rows {
        for (idx, cell) in row.iter().take(cols).enumerate() {
            for line in split_lines(cell) {
                widths[idx] = widths[idx].max(measure_text_width(line));
            }
        }
    }

    let rounded = matches!(output, TableOutput::Terminal { .. });
    if let TableOutput::Terminal { columns } = output {
        // Keep two visible cells per column so tiny terminals cannot erase fields.
        let target = columns.max(cols.saturating_mul(4).saturating_sub(2));
        let overhead = cols * 3 + 1;
        let available = target.saturating_sub(overhead);
        fit_widths(&mut widths, available);
    }

    let mut out = String::new();
    if rounded {
        push_border(&mut out, &widths, '╭', '─', '┬', '╮');
    } else {
        push_border(&mut out, &widths, '+', '-', '+', '+');
    }

    let header_style = Style::new().green().bold().force_styling(true);
    let header_cells: Vec<Vec<String>> = headers
        .iter()
        .enumerate()
        .map(|(i, h)| wrap_cell(h, widths[i], rounded))
        .collect();
    push_wrapped_row(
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

    for row in rows {
        let cells: Vec<Vec<String>> = (0..cols)
            .map(|i| {
                let text = row.get(i).map_or("", String::as_str);
                wrap_cell(text, widths[i], rounded)
            })
            .collect();
        push_wrapped_row(&mut out, &cells, &widths, rounded, false, None);
    }

    if rounded {
        push_border(&mut out, &widths, '╰', '─', '┴', '╯');
    } else {
        push_border(&mut out, &widths, '+', '-', '+', '+');
    }

    for line in out.lines() {
        writeln!(writer, "{}", line.trim_end_matches(' '))?;
    }
    Ok(())
}

fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
}

/// Iteratively narrow the widest column until total content width fits within `available`.
fn fit_widths(widths: &mut [usize], available: usize) {
    let min_width = if available >= widths.len() * 2 { 2 } else { 1 };
    while widths.iter().sum::<usize>() > available {
        let Some((idx, &max)) = widths.iter().enumerate().max_by_key(|(_, w)| **w) else {
            break;
        };
        if max <= min_width {
            break;
        }
        widths[idx] = max - 1;
    }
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

fn push_wrapped_row(
    out: &mut String,
    cells: &[Vec<String>],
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
            let text = cell.get(line_idx).map_or("", String::as_str);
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

/// Split cell text into visual lines wrapped to `width` when rendering inside a terminal.
fn wrap_cell(text: &str, width: usize, wrap: bool) -> Vec<String> {
    let mut lines = Vec::new();
    for raw in split_lines(text) {
        if !wrap || measure_text_width(raw) <= width {
            lines.push(raw.to_owned());
            continue;
        }
        let plain = strip_ansi_codes(raw);
        let mut current = String::new();
        let mut current_width = 0_usize;
        for word in plain.split(' ') {
            let word_width = measure_text_width(word);
            let needed = if current.is_empty() {
                word_width
            } else {
                current_width + 1 + word_width
            };
            if needed <= width {
                if !current.is_empty() {
                    current.push(' ');
                    current_width += 1;
                }
                current.push_str(word);
                current_width += word_width;
                continue;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                current_width = 0;
            }
            if word_width <= width {
                current.push_str(word);
                current_width = word_width;
            } else {
                let mut chunk = String::new();
                let mut chunk_width = 0_usize;
                for ch in word.chars() {
                    let mut buf = [0_u8; 4];
                    let ch_width = measure_text_width(ch.encode_utf8(&mut buf));
                    if !chunk.is_empty() && chunk_width + ch_width > width {
                        lines.push(std::mem::take(&mut chunk));
                        chunk_width = 0;
                    }
                    chunk.push(ch);
                    chunk_width += ch_width;
                }
                if !chunk.is_empty() {
                    current = chunk;
                    current_width = chunk_width;
                }
            }
        }
        if !current.is_empty() || lines.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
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
        write_rows(
            &mut terminal,
            headers,
            rows(),
            TableOutput::Terminal { columns: 80 },
        )
        .unwrap();
        let terminal = String::from_utf8(terminal).unwrap();
        assert!(terminal.contains("Updated") && terminal.contains("2026-10-27 04:15"));
        assert!(terminal.contains('╭') && terminal.contains("\x1b["));
    }

    /// Redirection preserves complete long values, Unicode and authored line breaks.
    #[test]
    fn redirected_tables_keep_natural_width_and_multiline_cells() {
        let source = format!("https://example.test/{}", "a".repeat(100));
        let mut bytes = Vec::new();
        write_rows(
            &mut bytes,
            ["Name", "Source"],
            [["日本語\nsecond line".to_owned(), source.clone()]],
            TableOutput::Redirected,
        )
        .unwrap();
        let output = String::from_utf8(bytes).unwrap();
        assert!(output.starts_with('+'));
        assert!(output.contains("| Name") && output.contains("Source"));
        assert!(output.contains(&source));
        assert!(output.contains("日本語") && output.contains("second line"));
        assert!(!output.contains('\t') && !output.contains('\x1b'));
        assert!(output.lines().all(|line| !line.ends_with(' ')));
    }

    /// Empty selections have no table, including headers, in either output mode.
    #[test]
    fn empty_tables_emit_nothing() {
        for mode in [
            TableOutput::Redirected,
            TableOutput::Terminal { columns: 80 },
        ] {
            let mut bytes = Vec::new();
            write_rows(&mut bytes, ["Name"], std::iter::empty(), mode).unwrap();
            assert!(bytes.is_empty());
        }
    }
}
