use std::io::{self, IsTerminal, Write};

use jiff::{Timestamp, tz::TimeZone};
use tabled::{
    builder::Builder,
    settings::{
        Alignment, Color, Modify, Padding, Style, Width, object::Rows, peaker::PriorityMax,
    },
};

/// Select human-facing tables independently of mutation progress visibility.
#[derive(Clone, Copy)]
pub(crate) enum TableOutput {
    Redirected,
    Terminal { columns: usize },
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
    let mut rows = rows.into_iter().peekable();
    if rows.peek().is_none() {
        return Ok(());
    }

    let mut builder = Builder::default();
    builder.push_record(headers);
    for row in rows {
        builder.push_record(row);
    }

    let mut table = builder.build();
    table
        .with(Alignment::left())
        .with(Alignment::top())
        .with(Padding::new(1, 1, 0, 0));

    match output {
        TableOutput::Redirected => {
            // Files and pipes keep natural content widths and receive no terminal styling.
            table.with(Style::ascii());
        }
        TableOutput::Terminal { columns } => {
            // Keep two visible cells per column so tiny terminals cannot erase fields.
            let columns = columns.max(N.saturating_mul(4).saturating_sub(2));
            table
                .with(Style::rounded())
                .with(
                    Modify::new(Rows::first())
                        .with(Alignment::center())
                        .with(Color::FG_GREEN | Color::BOLD),
                )
                .with(
                    Width::wrap(columns)
                        .keep_words(true)
                        .priority(PriorityMax::default()),
                );
        }
    }

    for line in table.to_string().lines() {
        writeln!(writer, "{}", line.trim_end_matches(' '))?;
    }

    Ok(())
}

/// Format recorded UTC metadata in the system time zone, leaving unknown dates explicit.
pub(crate) fn updated_stamp(timestamp: Option<Timestamp>) -> String {
    updated_stamp_in(timestamp, TimeZone::system())
}

/// Accept an explicit zone so formatting tests do not depend on machine settings.
fn updated_stamp_in(timestamp: Option<Timestamp>, zone: TimeZone) -> String {
    timestamp
        .map(|ts| {
            ts.to_zoned_datetime(zone)
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "-".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dates use the selected zone, with minute precision and an explicit unknown marker.
    #[test]
    fn updated_dates_respect_time_zone_and_missing_metadata() {
        let timestamp = Some("2026-10-26T22:15:37Z".parse().unwrap());
        assert_eq!(
            updated_stamp_in(timestamp, TimeZone::UTC),
            "2026-10-26 22:15"
        );
        assert_eq!(
            updated_stamp_in(timestamp, jiff::tz::offset(6).to_time_zone()),
            "2026-10-27 04:15"
        );
        assert_eq!(updated_stamp_in(None, TimeZone::UTC), "-");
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
