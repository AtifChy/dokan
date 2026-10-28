use std::io::{self, Write};

use indicatif::MultiProgress;
use tracing_subscriber::fmt::MakeWriter;

#[derive(Clone)]
pub(crate) struct ProgressWriter {
    multi: MultiProgress,
}

impl ProgressWriter {
    /// Use the same MultiProgress lock for diagnostics and download redraws.
    pub(super) fn new(multi: MultiProgress) -> Self {
        Self { multi }
    }
}

impl<'a> MakeWriter<'a> for ProgressWriter {
    type Writer = LogWriter<io::Stderr>;
    /// Keep fragmented formatter writes together as one terminal operation.
    fn make_writer(&'a self) -> Self::Writer {
        LogWriter::new(self.multi.clone(), io::stderr())
    }
}

pub(crate) struct LogWriter<W: Write> {
    multi: MultiProgress,
    output: W,
    buffer: Vec<u8>,
}

impl<W: Write> LogWriter<W> {
    /// Delay terminal writes until the full diagnostic record is available.
    pub(super) fn new(multi: MultiProgress, output: W) -> Self {
        Self {
            multi,
            output,
            buffer: Vec::new(),
        }
    }
}

impl<W: Write> Write for LogWriter<W> {
    /// Accept formatter fragments without redrawing for each field.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    /// Suspend still runs when progress is hidden, preserving redirected diagnostics.
    fn flush(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        self.multi.suspend(|| {
            self.output.write_all(&self.buffer)?;
            self.output.flush()
        })?;
        self.buffer.clear();
        Ok(())
    }
}

impl<W: Write> Drop for LogWriter<W> {
    /// Tracing drops its per-record writer instead of explicitly flushing it.
    fn drop(&mut self) {
        let _ = self.flush();
    }
}
