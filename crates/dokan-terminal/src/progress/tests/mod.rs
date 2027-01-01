use std::io::Write;

use dokan_core::{BucketEvent, InstallPackageEvent, InstallPhase};
use indicatif::{InMemoryTerm, ProgressDrawTarget, TermLike};
use tracing_subscriber::{Layer, layer::SubscriberExt};

use super::{writer::LogWriter, *};

mod buckets;
mod dashboard;
mod transcript;

/// Send complete tracing lines to the same virtual terminal used by indicatif.
#[derive(Clone)]
struct TerminalWriter<T>(T);

/// Snapshot committed frames on flush so live ticks cannot expose half-cleared rows.
#[derive(Clone, Debug)]
struct TestTerm {
    inner: InMemoryTerm,
    committed: std::sync::Arc<std::sync::Mutex<String>>,
}

impl TestTerm {
    /// Construct a virtual terminal with an empty initial committed snapshot.
    fn new(height: u16, width: u16) -> Self {
        Self {
            inner: InMemoryTerm::new(height, width),
            committed: std::sync::Arc::new(std::sync::Mutex::new(String::new())),
        }
    }

    /// Return the latest complete flushed terminal snapshot.
    fn contents(&self) -> String {
        self.committed.lock().unwrap().clone()
    }

    /// Publish the current backing buffer as a committed frame.
    fn commit(&self) {
        *self.committed.lock().unwrap() = self.inner.contents();
    }
}

impl TermLike for TestTerm {
    fn width(&self) -> u16 {
        self.inner.width()
    }
    fn height(&self) -> u16 {
        self.inner.height()
    }
    fn move_cursor_up(&self, n: usize) -> io::Result<()> {
        self.inner.move_cursor_up(n)
    }
    fn move_cursor_down(&self, n: usize) -> io::Result<()> {
        self.inner.move_cursor_down(n)
    }
    fn move_cursor_right(&self, n: usize) -> io::Result<()> {
        self.inner.move_cursor_right(n)
    }
    fn move_cursor_left(&self, n: usize) -> io::Result<()> {
        self.inner.move_cursor_left(n)
    }
    fn write_line(&self, text: &str) -> io::Result<()> {
        self.inner.write_line(text)
    }
    fn write_str(&self, text: &str) -> io::Result<()> {
        self.inner.write_str(text)
    }
    fn clear_line(&self) -> io::Result<()> {
        self.inner.clear_line()
    }
    fn flush(&self) -> io::Result<()> {
        self.inner.flush()?;
        self.commit();
        Ok(())
    }
}

/// Limit indicatif's live viewport while retaining a larger virtual history for assertions.
#[derive(Debug)]
struct TestViewport(InMemoryTerm, Option<&'static str>);
impl TermLike for TestViewport {
    /// Keep the backing terminal's width.
    fn width(&self) -> u16 {
        self.0.width()
    }
    /// Clip live rows while retaining enough backing storage to inspect history.
    fn height(&self) -> u16 {
        3
    }
    /// Delegate cursor movement to the virtual terminal.
    fn move_cursor_up(&self, n: usize) -> io::Result<()> {
        self.0.move_cursor_up(n)
    }
    /// Delegate cursor movement to the virtual terminal.
    fn move_cursor_down(&self, n: usize) -> io::Result<()> {
        self.0.move_cursor_down(n)
    }
    /// Delegate cursor movement to the virtual terminal.
    fn move_cursor_right(&self, n: usize) -> io::Result<()> {
        self.0.move_cursor_right(n)
    }
    /// Delegate cursor movement to the virtual terminal.
    fn move_cursor_left(&self, n: usize) -> io::Result<()> {
        self.0.move_cursor_left(n)
    }
    /// Record persistent lines in the backing history.
    fn write_line(&self, text: &str) -> io::Result<()> {
        self.0.write_line(text)
    }
    /// Record native terminal drawing in the backing history.
    fn write_str(&self, text: &str) -> io::Result<()> {
        if self.1.is_some_and(|marker| text.contains(marker)) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.0.write_str(text)
    }
    /// Clear transient drawing without deleting older terminal history.
    fn clear_line(&self) -> io::Result<()> {
        self.0.clear_line()
    }
    /// Flush the virtual terminal.
    fn flush(&self) -> io::Result<()> {
        self.0.flush()
    }
}
impl<T: TermLike> Write for TerminalWriter<T> {
    /// Match the newline translation provided by an interactive terminal.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
        self.0.write_str(&text.replace('\n', "\r\n"))?;
        self.0.flush()?;
        Ok(bytes.len())
    }
    /// Commit pending virtual terminal writes.
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Keep row assertions independent of ticker timing and actual terminal settings.
fn progress() -> (Progress, TestTerm) {
    progress_with_size(20, 80)
}

/// Give command-flow checks enough terminal history without depending on a real console.
fn progress_with_size(height: u16, width: u16) -> (Progress, TestTerm) {
    progress_with_layout(height, width, width)
}

/// Allow a wider capture surface to distinguish emitted newlines from terminal reflow.
fn progress_with_layout(height: u16, width: u16, capture_width: u16) -> (Progress, TestTerm) {
    let term = TestTerm::new(height, capture_width);
    let progress = Progress::with_flags(
        {
            let term = term.clone();
            move || ProgressDrawTarget::term_like(Box::new(term.clone()))
        },
        true,
        false,
        move || (usize::from(height), usize::from(width)),
    )
    .unwrap();
    progress.inner.output.lock().unwrap().writer = Some(Box::new(TerminalWriter(term.clone())));
    (progress, term)
}

/// Build a minimal installed package record for progress reporting tests.
fn fixture_installed(name: &str, version: &str) -> dokan_core::InstalledPackage {
    dokan_core::InstalledPackage {
        record: dokan_core::InstalledRecord {
            schema_version: 4,
            scope: dokan_core::InstallScope::User,
            name: name.to_owned(),
            version: version.to_owned(),
            architecture: dokan_core::Architecture::X64,
            source_manifest: PathBuf::from("fixture.json"),
            bucket: None,
            dependencies: Vec::new(),
            independent: false,
            held: false,
            generation: "gen".to_owned(),
            manifest_sha256: "sha".to_owned(),
            unverified_artifacts: Vec::new(),
            shims: Vec::new(),
            shim_launcher_sha256: None,
            persistence: Vec::new(),
            persist_permission: false,
            environment_target: None,
            environment: Vec::new(),
            integration_targets: dokan_core::IntegrationTargets::default(),
            shortcuts: Vec::new(),
            module: None,
            source_identity: None,
            retained_bucket_assets: None,
            extensions: std::collections::BTreeMap::new(),
            updated_at: None,
        },
        prefix: PathBuf::from("prefix"),
        payload: PathBuf::from("payload"),
        shims_directory: PathBuf::from("shims"),
        notices: Vec::new(),
        script_output: None,
        notes: Vec::new(),
    }
}

fn rows(progress: &Progress) -> std::sync::MutexGuard<'_, Rows> {
    progress.inner.rows.lock().unwrap()
}

fn send(event: &mut DownloadEvent<'static>, state: DownloadState) -> DownloadEvent<'static> {
    *event = DownloadEvent { state, ..*event };
    *event
}

const BAT: (&str, &str) = ("bat", "0.26.1");

/// Find the first terminal line containing the marker text.
fn term_line<'a>(text: &'a str, marker: &'a str) -> &'a str {
    text.lines()
        .find(|line| line.contains(marker))
        .expect("marker line")
}
