use std::io::{self, Write};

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
pub(super) fn render_detail(text: &str, style: BlockStyle) -> String {
    let mut bytes = Vec::new();
    // Vec's Write implementation is infallible.
    let _ = write_block(&mut bytes, text.as_bytes(), style);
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
    fn detail_keeps_long_warning_and_failure_lines_unbroken() {
        let long_line = "this warning or failure remains on one line ".repeat(8);
        for (prefix, text) in [
            (PrefixStyle::Success, format!("warning: {long_line}")),
            (PrefixStyle::Failure, format!("failure: {long_line}")),
        ] {
            let rendered = render_detail(
                &text,
                BlockStyle {
                    colors: false,
                    prefix,
                    dim_text: false,
                    margin: "",
                },
            );
            assert_eq!(rendered, format!("│ {text}"));
            assert!(!rendered.contains('\n'));
        }

        let rendered = render_detail(
            "warning: first line\nfailure: second line",
            BlockStyle {
                colors: false,
                prefix: PrefixStyle::Failure,
                dim_text: false,
                margin: "",
            },
        );
        assert_eq!(rendered, "│ warning: first line\n│ failure: second line");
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
