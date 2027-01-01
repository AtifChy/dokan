use std::{
    borrow::Cow,
    io::{self, Write},
};

use indicatif::MultiProgress;

/// Color the block prefix independently from any styling embedded in its text.
#[derive(Clone, Copy)]
pub(super) enum PrefixStyle {
    Success,
    Failure,
}

/// Keep decorative prefixes subdued while making failure diagnostics fully readable.
#[derive(Clone, Copy)]
pub(super) struct BlockStyle {
    pub colors: bool,
    pub prefix: PrefixStyle,
    pub dim_text: bool,
    pub margin: &'static str,
}

impl BlockStyle {
    /// Return the visible width of this block's repeated gutter.
    pub(super) fn prefix_columns(self) -> usize {
        console::measure_text_width(self.margin) + console::measure_text_width("│ ")
    }

    /// Wrap block contents within the capped terminal rail after reserving this gutter.
    pub(super) fn wrap(self, bytes: &[u8], terminal_width: usize) -> Cow<'_, [u8]> {
        let width = terminal_width
            .min(super::columns::COMMITTED_WIDTH)
            .saturating_sub(self.prefix_columns())
            .max(1);
        wrap_block(bytes, width, self.prefix_columns())
    }
}

/// Serialize command output with redraws and retain the first reporting failure.
#[derive(Default)]
pub(super) struct Output {
    error: Option<io::Error>,
    #[cfg(test)]
    pub writer: Option<Box<dyn Write + Send>>,
}

impl Output {
    /// Keep persistent messages inside the same display owner as progress rows.
    pub fn line(&mut self, multi: &MultiProgress, message: &str) {
        if self.error.is_none() {
            let result = multi.println(message);
            self.record(result);
        }
    }

    /// Preserve captured line breaks while applying the existing prefix and styling.
    pub fn raw(&mut self, multi: &MultiProgress, bytes: &[u8], stderr: bool, style: BlockStyle) {
        if self.error.is_some() || bytes.is_empty() {
            return;
        }
        let result = multi.suspend(|| {
            #[cfg(test)]
            if let Some(writer) = &mut self.writer {
                return write_block(writer, bytes, style);
            }
            if stderr {
                write_block(&mut io::stderr().lock(), bytes, style)
            } else {
                write_block(&mut io::stdout().lock(), bytes, style)
            }
        });
        self.record(result);
    }

    /// Delay reporting failures until authorized mutation work has finished.
    fn record(&mut self, result: io::Result<()>) {
        if self.error.is_none() {
            self.error = result.err();
        }
    }

    /// Prevent a successful summary after any coordinated write has failed.
    pub fn failed(&self) -> bool {
        self.error.is_some()
    }
    /// Return the original I/O error for the command's broken-pipe policy.
    pub fn take_error(&mut self) -> Option<io::Error> {
        self.error.take()
    }
}

/// Render a diagnostic for a multi-line transcript record.
pub(super) fn render_detail(text: &str, style: BlockStyle, terminal_width: usize) -> String {
    let wrapped = style.wrap(text.as_bytes(), terminal_width);
    let mut bytes = Vec::new();
    // Vec's Write implementation is infallible.
    let _ = write_block(&mut bytes, &wrapped, style);
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    } else if let Some(body) = text.strip_suffix("\n\x1b[0m") {
        text = format!("{}\x1b[0m", body.strip_suffix('\r').unwrap_or(body));
    }
    text
}

/// Separate authored line endings without normalizing their bytes.
fn line_parts(line: &[u8]) -> (&[u8], &[u8]) {
    if let Some(body) = line.strip_suffix(b"\r\n") {
        (body, b"\r\n")
    } else if let Some(body) = line.strip_suffix(b"\n") {
        (body, b"\n")
    } else {
        (line, b"")
    }
}

/// Find a word boundary within the visible width without splitting ANSI codes.
fn wrap_at(text: &str, limit: usize, prefix_columns: usize) -> usize {
    let mut used = 0;
    let mut offset = 0;
    let mut fitted = 0;
    let mut last_space = None;
    let mut has_word = false;
    let mut utf8 = [0; 4];

    for (part, ansi) in console::AnsiCodeIterator::new(text) {
        if ansi {
            offset += part.len();
            fitted = offset;
            continue;
        }
        for (index, character) in part.char_indices() {
            let start = offset + index;
            let end = start + character.len_utf8();
            let space = character.is_whitespace();
            let width = if character == '\t' {
                8 - (prefix_columns + used) % 8
            } else {
                console::measure_text_width(character.encode_utf8(&mut utf8))
            };

            if used + width > limit {
                if space && has_word {
                    return start;
                }
                return last_space.unwrap_or(if used == 0 { end } else { fitted });
            }
            used += width;
            fitted = end;
            if space {
                if has_word {
                    last_space = Some(start);
                }
            } else if width > 0 {
                has_word = true;
            }
        }
        offset += part.len();
    }
    text.len()
}

/// Add soft wraps while retaining authored lines and undecodable bytes.
fn wrap_block(bytes: &[u8], columns: usize, prefix_columns: usize) -> Cow<'_, [u8]> {
    let columns = columns.max(1);
    let needs_wrap = bytes
        .split_inclusive(|byte| *byte == b'\n')
        .filter_map(|line| std::str::from_utf8(line_parts(line).0).ok())
        .any(|line| wrap_at(line, columns, prefix_columns) < line.len());
    if !needs_wrap {
        return Cow::Borrowed(bytes);
    }

    let mut wrapped = Vec::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let (body, ending) = line_parts(line);
        let Ok(mut rest) = std::str::from_utf8(body) else {
            wrapped.extend_from_slice(line);
            continue;
        };
        if rest.is_empty() {
            wrapped.extend_from_slice(ending);
            continue;
        }
        while !rest.is_empty() {
            let end = wrap_at(rest, columns, prefix_columns);
            wrapped.extend_from_slice(&rest.as_bytes()[..end]);
            let tail = &rest[end..];
            if tail.is_empty() {
                wrapped.extend_from_slice(ending);
                break;
            }
            rest = tail.trim_start_matches(char::is_whitespace);
            if rest.is_empty() {
                wrapped.extend_from_slice(ending);
                break;
            }
            wrapped.extend_from_slice(if ending.is_empty() { b"\n" } else { ending });
        }
    }
    Cow::Owned(wrapped)
}

/// Keep authored lines intact inside their block and terminate partial final lines.
fn write_block(output: &mut impl Write, bytes: &[u8], style: BlockStyle) -> io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        output.write_all(style.margin.as_bytes())?;
        if style.colors {
            output.write_all(match style.prefix {
                PrefixStyle::Success => b"\x1b[2m",
                PrefixStyle::Failure => b"\x1b[2;31m",
            })?;
        }
        output.write_all("│".as_bytes())?;
        if style.colors {
            output.write_all(b"\x1b[0m")?;
        }
        output.write_all(b" ")?;
        if style.colors && style.dim_text {
            output.write_all(b"\x1b[2m")?;
        }
        output.write_all(line)?;
        if style.colors {
            output.write_all(b"\x1b[0m")?;
        }
    }
    if !bytes.ends_with(b"\n") {
        output.write_all(b"\n")?;
    }
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Soft wraps retain authored indentation, empty lines and original line endings.
    #[test]
    fn wrapped_blocks_preserve_authored_lines() {
        for (input, expected) in [
            ("alpha beta gamma", "alpha beta\ngamma"),
            ("alpha beta gamma\r\n", "alpha beta\r\ngamma\r\n"),
            ("alpha beta gamma\n\n  foo", "alpha beta\ngamma\n\n  foo"),
            ("0123456789x", "0123456789\nx"),
            ("alpha beta ", "alpha beta"),
            ("  alpha beta gamma", "  alpha\nbeta gamma"),
        ] {
            assert_eq!(
                wrap_block(input.as_bytes(), 10, 0).as_ref(),
                expected.as_bytes()
            );
        }
        assert!(matches!(wrap_block(b"short\n", 10, 0), Cow::Borrowed(_)));
        assert!(wrap_block(b"", 0, 0).is_empty());
    }

    /// Width counts visible Unicode and tabs while retaining escape sequences and bytes.
    #[test]
    fn wrapping_handles_unicode_ansi_tabs_and_non_utf8() {
        assert_eq!(
            wrap_block("你好世界你好".as_bytes(), 6, 0).as_ref(),
            "你好世\n界你好".as_bytes()
        );
        assert_eq!(
            wrap_block(b"\x1b[32malpha beta gamma\x1b[0m", 10, 0).as_ref(),
            b"\x1b[32malpha beta\ngamma\x1b[0m"
        );
        assert_eq!(
            wrap_block(b"bad\xff long line\nalpha beta gamma", 10, 0).as_ref(),
            b"bad\xff long line\nalpha beta\ngamma"
        );
        assert_eq!(
            wrap_block(b"\talpha beta", 10, 6).as_ref(),
            b"\talpha\nbeta"
        );
        assert_eq!(wrap_block(b"abc", 0, 0).as_ref(), b"a\nb\nc");
    }

    /// Every authored line receives the same prefix reset and outcome text attributes.
    #[test]
    fn raw_output_preserves_lines_and_repeats_outcome_styles() {
        for (colors, prefix, dim_text, expected) in [
            (false, PrefixStyle::Success, true, "    │ alpha beta\n"),
            (
                true,
                PrefixStyle::Success,
                true,
                "    \x1b[2m│\x1b[0m \x1b[2malpha beta\x1b[0m\n",
            ),
            (
                true,
                PrefixStyle::Failure,
                false,
                "    \x1b[2;31m│\x1b[0m alpha beta\x1b[0m\n",
            ),
            (
                true,
                PrefixStyle::Failure,
                true,
                "    \x1b[2;31m│\x1b[0m \x1b[2malpha beta\x1b[0m\n",
            ),
        ] {
            let bytes = std::sync::Arc::default();
            let capture = Capture(bytes);
            let mut output = Output {
                writer: Some(Box::new(capture.clone())),
                ..Output::default()
            };
            output.raw(
                &MultiProgress::new(),
                b"alpha beta",
                false,
                BlockStyle {
                    colors,
                    prefix,
                    dim_text,
                    margin: super::super::columns::NESTED_MARGIN,
                },
            );
            assert_eq!(*capture.0.lock().unwrap(), expected.as_bytes());
        }
    }

    #[test]
    fn raw_output_keeps_long_paths_and_authored_line_breaks() {
        let bytes = std::sync::Arc::default();
        let capture = Capture(bytes);
        let mut output = Output {
            writer: Some(Box::new(capture.clone())),
            ..Output::default()
        };
        let input = b"note: run:\nreg import\n\"C:\\Users\\Atif\\AppData\\Local\\dokan\\apps\\neovide\\current\\install-context.reg\"";
        output.raw(
            &MultiProgress::new(),
            input,
            true,
            BlockStyle {
                colors: false,
                prefix: PrefixStyle::Success,
                dim_text: true,
                margin: super::super::columns::NESTED_MARGIN,
            },
        );
        assert_eq!(
            *capture.0.lock().unwrap(),
            b"    \xe2\x94\x82 note: run:\n    \xe2\x94\x82 reg import\n    \xe2\x94\x82 \"C:\\Users\\Atif\\AppData\\Local\\dokan\\apps\\neovide\\current\\install-context.reg\"\n"
        );
    }

    /// Indentation preserves CRLF, authored empty lines, byte sequences and partial lines.
    #[test]
    fn script_blocks_preserve_authored_bytes_and_line_breaks() {
        for (input, expected) in [
            (
                &b"one\r\n\r\ntwo\r\n"[..],
                &b"    \xe2\x94\x82 one\r\n    \xe2\x94\x82 \r\n    \xe2\x94\x82 two\r\n"[..],
            ),
            (
                &b"one\npartial"[..],
                &b"    \xe2\x94\x82 one\n    \xe2\x94\x82 partial\n"[..],
            ),
            (&b"\xff\n"[..], &b"    \xe2\x94\x82 \xff\n"[..]),
        ] {
            let mut output = Vec::new();
            write_block(
                &mut output,
                input,
                BlockStyle {
                    colors: false,
                    prefix: PrefixStyle::Success,
                    dim_text: true,
                    margin: super::super::columns::NESTED_MARGIN,
                },
            )
            .unwrap();
            assert_eq!(output, expected);
        }
        let mut dimmed = Vec::new();
        write_block(
            &mut dimmed,
            b"one\r\n\xff",
            BlockStyle {
                colors: true,
                prefix: PrefixStyle::Success,
                dim_text: true,
                margin: super::super::columns::NESTED_MARGIN,
            },
        )
        .unwrap();
        assert_eq!(dimmed, b"    \x1b[2m\xe2\x94\x82\x1b[0m \x1b[2mone\r\n\x1b[0m    \x1b[2m\xe2\x94\x82\x1b[0m \x1b[2m\xff\x1b[0m\n");
        let mut failure = Vec::new();
        write_block(
            &mut failure,
            b"denied\n",
            BlockStyle {
                colors: true,
                prefix: PrefixStyle::Failure,
                dim_text: false,
                margin: super::super::columns::NESTED_MARGIN,
            },
        )
        .unwrap();
        assert_eq!(
            failure,
            b"    \x1b[2;31m\xe2\x94\x82\x1b[0m denied\n\x1b[0m"
        );
        let mut error = Vec::new();
        write_block(
            &mut error,
            b"error: not installed",
            BlockStyle {
                colors: true,
                prefix: PrefixStyle::Failure,
                dim_text: true,
                margin: super::super::columns::NESTED_MARGIN,
            },
        )
        .unwrap();
        assert_eq!(
            error,
            b"    \x1b[2;31m\xe2\x94\x82\x1b[0m \x1b[2merror: not installed\x1b[0m\n"
        );
    }
}
