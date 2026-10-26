use indicatif::MultiProgress;
use std::io::{self, Write};

/// Keep decorative prefixes subdued while making failure diagnostics fully readable.
#[derive(Clone, Copy)]
pub(super) struct BlockStyle {
    pub colors: bool,
    pub succeeded: bool,
    pub dim_text: bool,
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

    /// Prefix captured bytes with outcome styling without decoding or changing streams.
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

/// Keep authored lines intact inside their block and terminate partial final lines.
fn write_block(output: &mut impl Write, bytes: &[u8], style: BlockStyle) -> io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        output.write_all(b"  ")?;
        if style.colors {
            output.write_all(if style.succeeded {
                b"\x1b[2m"
            } else {
                b"\x1b[2;31m"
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

    /// Indentation preserves CRLF, authored empty lines, byte sequences and partial lines.
    #[test]
    fn script_blocks_preserve_authored_bytes_and_line_breaks() {
        for (input, expected) in [
            (
                &b"one\r\n\r\ntwo\r\n"[..],
                &b"  \xe2\x94\x82 one\r\n  \xe2\x94\x82 \r\n  \xe2\x94\x82 two\r\n"[..],
            ),
            (
                &b"one\npartial"[..],
                &b"  \xe2\x94\x82 one\n  \xe2\x94\x82 partial\n"[..],
            ),
            (&b"\xff\n"[..], &b"  \xe2\x94\x82 \xff\n"[..]),
        ] {
            let mut output = Vec::new();
            write_block(
                &mut output,
                input,
                BlockStyle {
                    colors: false,
                    succeeded: true,
                    dim_text: true,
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
                succeeded: true,
                dim_text: true,
            },
        )
        .unwrap();
        assert_eq!(dimmed, b"  \x1b[2m\xe2\x94\x82\x1b[0m \x1b[2mone\r\n\x1b[0m  \x1b[2m\xe2\x94\x82\x1b[0m \x1b[2m\xff\x1b[0m\n");
        let mut failure = Vec::new();
        write_block(
            &mut failure,
            b"denied\n",
            BlockStyle {
                colors: true,
                succeeded: false,
                dim_text: false,
            },
        )
        .unwrap();
        assert_eq!(failure, b"  \x1b[2;31m\xe2\x94\x82\x1b[0m denied\n\x1b[0m");
        let mut error = Vec::new();
        write_block(
            &mut error,
            b"error: not installed",
            BlockStyle {
                colors: true,
                succeeded: false,
                dim_text: true,
            },
        )
        .unwrap();
        assert_eq!(
            error,
            b"  \x1b[2;31m\xe2\x94\x82\x1b[0m \x1b[2merror: not installed\x1b[0m\n"
        );
    }
}
