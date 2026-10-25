#[cfg(test)]
mod tests;
mod writer;

use dokan_core::{
    DownloadEvent, DownloadObserver, DownloadState, InstallPhase, InstallPhaseObserver,
};
use indicatif::{
    HumanDuration, MultiProgress, ProgressBar, ProgressDrawTarget, ProgressState, ProgressStyle,
};
use std::{
    collections::HashMap,
    io::{self, IsTerminal},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) use writer::ProgressWriter;

const REFRESH_HZ: u8 = 10;
const TICK_INTERVAL: Duration = Duration::from_millis(100);
const BAR_TEMPLATE: &str = "{prefix:.bold}\n{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {bytes}/{total_bytes} ({eta}) {msg}";
const SPINNER_TEMPLATE: &str =
    "{prefix:.bold}\n{spinner:.green} [{elapsed_precise}] {bytes} ({bytes_per_sec}) {msg}";

#[derive(Clone)]
pub(crate) struct Progress {
    inner: Arc<Inner>,
}

struct Inner {
    multi: MultiProgress,
    rows: Mutex<Rows>,
    target: Box<dyn Fn() -> ProgressDrawTarget + Send + Sync>,
    enabled: bool,
    bar_style: ProgressStyle,
    spinner_style: ProgressStyle,
}

#[derive(Default)]
struct Rows {
    active: HashMap<usize, ProgressBar>,
    finished: Vec<ProgressBar>,
}

impl Progress {
    /// Draw only on interactive stderr, independently of diagnostic filtering.
    pub(crate) fn new() -> Result<Self, indicatif::style::TemplateError> {
        let target = || ProgressDrawTarget::stderr_with_hz(REFRESH_HZ);
        let enabled = io::stderr().is_terminal() && !target().is_hidden();
        Self::with_target(target, enabled)
    }

    /// Share one progress owner between download rendering and diagnostic writes.
    fn with_target(
        target: impl Fn() -> ProgressDrawTarget + Send + Sync + 'static,
        enabled: bool,
    ) -> Result<Self, indicatif::style::TemplateError> {
        Ok(Self {
            inner: Arc::new(Inner {
                multi: MultiProgress::with_draw_target(target()),
                rows: Mutex::new(Rows::default()),
                target: Box::new(target),
                enabled,
                bar_style: ProgressStyle::with_template(BAR_TEMPLATE)?
                    .with_key(
                        "eta",
                        |state: &ProgressState, output: &mut dyn std::fmt::Write| {
                            let _ = write!(output, "{:.1}s", state.eta().as_secs_f64());
                        },
                    )
                    .progress_chars("#>-"),
                spinner_style: ProgressStyle::with_template(SPINNER_TEMPLATE)?,
            }),
        })
    }

    /// Avoid progress callbacks entirely for redirected stderr or unsupported terminals.
    pub(crate) fn observer(&self) -> Option<DownloadObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |event: DownloadEvent<'_>| progress.update(event)) as DownloadObserver
        })
    }

    /// Map installation boundaries to the same numbered steps used by other commands.
    pub(crate) fn phase_observer(&self) -> Option<InstallPhaseObserver> {
        self.inner.enabled.then(|| {
            let progress = self.clone();
            Arc::new(move |phase| match phase {
                InstallPhase::Preparing => progress.step(1, 3, "Preparing packages"),
                InstallPhase::Fetching => progress.step(2, 3, "Fetching packages"),
                InstallPhase::Installing => progress.step(3, 3, "Installing packages"),
            }) as InstallPhaseObserver
        })
    }

    /// Wrap a command's real work with one numbered step and an elapsed-time outcome.
    pub(crate) fn run<T, E>(
        &self,
        label: &str,
        action: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let session = self.session();
        self.step(1, 1, label);
        let result = action();
        session.finish(result.is_ok());
        result
    }

    /// Print persistent headings without changing machine-readable command output.
    fn step(&self, index: usize, total: usize, label: &str) {
        if self.inner.enabled {
            {
                let mut rows = self
                    .inner
                    .rows
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                self.preserve_finished(&mut rows);
            }
            let _ = self
                .inner
                .multi
                .println(format!("[{index}/{total}] {label}..."));
        }
    }

    /// Buffer each tracing record before writing above the active progress rows.
    pub(crate) fn writer(&self) -> ProgressWriter {
        ProgressWriter::new(self.inner.multi.clone())
    }

    /// Clear any abandoned rows before reusing input indices for a new batch.
    pub(crate) fn session(&self) -> Session {
        self.clear();
        Session {
            progress: self.clone(),
            started: Instant::now(),
        }
    }

    /// Render absolute snapshots so concurrent transfers never share byte counters.
    fn update(&self, event: DownloadEvent<'_>) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        match event.state {
            DownloadState::Started => {
                let bar = self.inner.multi.add(ProgressBar::new_spinner());
                bar.set_style(self.inner.spinner_style.clone());
                let label = match event.package {
                    Some(package) => format!("{package}/{}", event.filename),
                    None => event.filename.to_owned(),
                };
                bar.set_prefix(
                    label
                        .chars()
                        .filter(|c| !c.is_control())
                        .collect::<String>(),
                );
                bar.enable_steady_tick(TICK_INTERVAL);
                rows.active.insert(event.index, bar);
            }
            DownloadState::Receiving { bytes, total } => {
                if let Some(bar) = rows.active.get(&event.index) {
                    if let Some(total) = total
                        && bar.length() != Some(total)
                    {
                        bar.set_style(self.inner.bar_style.clone());
                        bar.set_length(total);
                    }
                    bar.set_position(bytes);
                }
            }
            DownloadState::Complete => {
                if let Some(bar) = rows.active.remove(&event.index) {
                    bar.finish_with_message("Downloaded");
                    rows.finished.push(bar);
                }
            }
            DownloadState::Failed | DownloadState::Cancelled => {
                if let Some(bar) = rows.active.remove(&event.index) {
                    bar.finish_and_clear();
                    self.inner.multi.remove(&bar);
                }
            }
        }
    }

    /// Leave indicatif's finished drawing in history before later headings or raw output.
    /// Detach the native draw target before releasing handles, avoiding zombie redraws.
    fn preserve_finished(&self, rows: &mut Rows) {
        if !rows.active.is_empty() || rows.finished.is_empty() {
            return;
        }
        self.inner
            .multi
            .set_draw_target(ProgressDrawTarget::hidden());
        for bar in rows.finished.drain(..) {
            self.inner.multi.remove(&bar);
        }
        self.inner.multi.set_draw_target((self.inner.target)());
    }

    /// Clear unfinished rows while retaining indicatif's completed output.
    fn clear(&self) {
        let mut rows = self
            .inner
            .rows
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for (_, bar) in rows.active.drain() {
            bar.finish_and_clear();
            self.inner.multi.remove(&bar);
        }
        self.preserve_finished(&mut rows);
    }
}

pub(crate) struct Session {
    progress: Progress,
    started: Instant,
}

impl Session {
    /// Preserve completed rows and report success only when the command succeeded.
    pub(crate) fn finish(self, succeeded: bool) {
        self.progress.clear();
        if self.progress.inner.enabled {
            let status = if succeeded {
                "Done"
            } else {
                "Finished with errors"
            };
            let _ = self.progress.inner.multi.println(format!(
                "{status} in {}",
                HumanDuration(self.started.elapsed())
            ));
        }
    }
}

impl Drop for Session {
    /// Remove unfinished rows without erasing headings or completed download records.
    fn drop(&mut self) {
        self.progress.clear();
    }
}
