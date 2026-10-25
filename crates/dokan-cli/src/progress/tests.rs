use super::writer::LogWriter;
use super::*;
use indicatif::{InMemoryTerm, TermLike};
use std::io::Write;
use tracing_subscriber::{Layer, layer::SubscriberExt};

/// Send complete tracing lines to the same virtual terminal used by indicatif.
#[derive(Clone)]
struct TerminalWriter(InMemoryTerm);
impl Write for TerminalWriter {
    /// Match the newline translation provided by an interactive terminal.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
        self.0.write_str(&text.replace('\n', "\r\n"))?;
        Ok(bytes.len())
    }
    /// Commit pending virtual terminal writes.
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Keep row assertions independent of ticker timing and actual terminal settings.
fn progress() -> (Progress, InMemoryTerm) {
    let term = InMemoryTerm::new(20, 80);
    let progress = Progress::with_target(
        {
            let term = term.clone();
            move || ProgressDrawTarget::term_like(Box::new(term.clone()))
        },
        true,
    )
    .unwrap();
    (progress, term)
}

/// Duplicate local filenames retain independent counters through their batch indices.
#[test]
fn concurrent_rows_and_log_lines_share_the_terminal_without_overwriting() {
    let (progress, term) = progress();
    let session = progress.session();
    let observe = progress.observer().unwrap();
    for index in 0..2 {
        observe(DownloadEvent {
            index,
            filename: "file.zip",
            package: Some(if index == 0 { "first" } else { "second" }),
            state: DownloadState::Started,
        });
        observe(DownloadEvent {
            index,
            filename: "file.zip",
            package: None,
            state: DownloadState::Receiving {
                bytes: (index as u64 + 1) * 1024,
                total: Some(4096),
            },
        });
    }
    let multi = progress.inner.multi.clone();
    let output = TerminalWriter(term.clone());
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .without_time()
            .with_ansi(false)
            .with_writer(move || LogWriter::new(multi.clone(), output.clone())),
    );
    let dispatch = tracing::Dispatch::new(subscriber);
    tracing::dispatcher::with_default(&dispatch, || tracing::info!("Still downloading"));
    let text = term.contents();
    assert_eq!(text.matches("Still downloading").count(), 1, "{text}");
    assert!(text.contains("first/file.zip"), "{text}");
    assert!(text.contains("second/file.zip"), "{text}");
    assert_eq!(
        text.lines().count(),
        5,
        "one log plus two native two-line download rows: {text}"
    );
    let rows = progress.inner.rows.lock().unwrap();
    let bars = &rows.active;
    assert_eq!(bars.len(), 2);
    assert_eq!(bars[&0].position(), 1024);
    assert_eq!(bars[&1].position(), 2048);
    drop(rows);
    for (index, state) in [(0, DownloadState::Complete), (1, DownloadState::Failed)] {
        observe(DownloadEvent {
            index,
            filename: "file.zip",
            package: None,
            state,
        });
    }
    {
        let rows = progress.inner.rows.lock().unwrap();
        assert!(rows.active.is_empty());
        assert_eq!(rows.finished.len(), 1);
        assert!(rows.finished[0].is_finished());
        assert_eq!(rows.finished[0].message(), "Downloaded");
    }
    tracing::dispatcher::with_default(&dispatch, || tracing::info!("Transfers settled"));
    let text = term.contents();
    assert_eq!(text.matches("Still downloading").count(), 1, "{text}");
    assert!(text.contains("first/file.zip"), "{text}");
    assert!(text.contains("Downloaded"), "{text}");
    assert!(!text.contains("second/file.zip"), "{text}");
    drop(session);
    let multi = progress.inner.multi.clone();
    let output = TerminalWriter(term.clone());
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .without_time()
            .with_ansi(false)
            .with_writer(move || LogWriter::new(multi.clone(), output.clone())),
    );
    tracing::subscriber::with_default(subscriber, || tracing::info!("Reporting installation"));
    let text = term.contents();
    assert_eq!(text.matches("first/file.zip").count(), 1, "{text}");
    assert!(
        text.contains("Downloaded") && text.contains("Reporting installation"),
        "{text}"
    );
}

/// Progress remains active with diagnostics off, and dropping its owner clears abandoned rows.
#[test]
fn unknown_sizes_need_no_log_filter_and_session_drop_clears_interrupted_rows() {
    let (progress, term) = progress();
    let session = progress.session();
    let observe = progress.observer().unwrap();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer().with_filter(tracing_subscriber::filter::LevelFilter::OFF),
    );
    tracing::subscriber::with_default(subscriber, || {
        observe(DownloadEvent {
            index: 0,
            filename: "unknown.zip",
            package: None,
            state: DownloadState::Started,
        });
        observe(DownloadEvent {
            index: 0,
            filename: "unknown.zip",
            package: None,
            state: DownloadState::Receiving {
                bytes: 2048,
                total: None,
            },
        });
        tracing::info!("This must be filtered");
    });
    let text = term.contents();
    assert!(text.contains("unknown.zip"), "{text}");
    assert!(!text.contains("[1]"), "{text}");
    assert!(
        !text.contains("ETA") && !text.contains('%') && !text.contains("This must be filtered"),
        "{text}"
    );
    let bar = progress.inner.rows.lock().unwrap().active[&0].clone();
    assert_eq!(bar.length(), None);
    assert_eq!(bar.position(), 2048);
    drop(session);
    assert!(bar.is_finished());
    assert!(progress.inner.rows.lock().unwrap().active.is_empty());
    assert!(!term.contents().contains("unknown.zip"));
}

/// A hidden progress target must never suppress or duplicate diagnostic records.
#[test]
fn redirected_logging_keeps_complete_records_when_progress_is_disabled() {
    let progress = Progress::with_target(ProgressDrawTarget::hidden, false).unwrap();
    assert!(progress.observer().is_none());
    assert!(progress.phase_observer().is_none());
    let term = InMemoryTerm::new(20, 80);
    {
        let mut writer = LogWriter::new(progress.inner.multi.clone(), TerminalWriter(term.clone()));
        writer.write_all(b"INFO ").unwrap();
        writer.write_all(b"first line\n").unwrap();
        assert!(term.contents().is_empty());
        writer.flush().unwrap();
    }
    assert_eq!(term.contents(), "INFO first line");
}

/// Shared command framing preserves return values and distinguishes failed work.
#[test]
fn command_flow_reports_real_results_without_emojis_or_false_success() {
    let (progress, term) = progress();
    assert_eq!(
        progress.run("Searching buckets", || Ok::<_, &str>(7)),
        Ok(7)
    );
    let text = term.contents();
    assert!(text.starts_with("[1/1] Searching buckets..."), "{text}");
    assert!(text.contains("Done in "), "{text}");
    assert!(text.is_ascii(), "{text}");
    term.reset();
    assert_eq!(
        progress.run("Removing packages", || Err::<(), _>("denied")),
        Err("denied")
    );
    let text = term.contents();
    assert!(text.contains("[1/1] Removing packages..."), "{text}");
    assert!(
        text.contains("Finished with errors in ") && !text.contains("Done"),
        "{text}"
    );
}

/// Phase headings and completed rows remain ordered after final summaries and later logs.
#[test]
fn install_flow_keeps_completed_rows_through_summary_and_later_output() {
    let (progress, term) = progress();
    let session = progress.session();
    let phase = progress.phase_observer().unwrap();
    let observe = progress.observer().unwrap();
    phase(InstallPhase::Preparing);
    phase(InstallPhase::Fetching);
    observe(DownloadEvent {
        index: 0,
        filename: "bat.zip",
        package: Some("bat"),
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "bat.zip",
        package: Some("bat"),
        state: DownloadState::Receiving {
            bytes: 4096,
            total: Some(4096),
        },
    });
    observe(DownloadEvent {
        index: 0,
        filename: "bat.zip",
        package: Some("bat"),
        state: DownloadState::Complete,
    });
    phase(InstallPhase::Installing);
    session.finish(true);
    progress
        .run("Listing installed packages", || Ok::<_, ()>(()))
        .unwrap();
    let mut output = TerminalWriter(term.clone());
    output.write_all(b"Installed bat 1.0\n").unwrap();
    let text = term.contents();
    let mut previous = 0;
    for label in [
        "[1/3] Preparing packages...",
        "[2/3] Fetching packages...",
        "Downloaded",
        "[3/3] Installing packages...",
        "Done in ",
        "[1/1] Listing installed packages...",
        "Installed bat 1.0",
    ] {
        let position = text[previous..]
            .find(label)
            .unwrap_or_else(|| panic!("missing {label}: {text}"));
        previous += position + label.len();
    }
    assert_eq!(text.matches("bat/bat.zip").count(), 1, "{text}");
    assert!(
        text.contains("4.00 KiB/4.00 KiB") && text.contains("(0.0s)"),
        "{text}"
    );
    assert!(text.is_ascii(), "{text}");
}

/// Unknown-length and empty artifacts keep their actual final byte count after cleanup.
#[test]
fn unknown_and_empty_downloads_keep_completed_records() {
    let (progress, term) = progress();
    let session = progress.session();
    let observe = progress.observer().unwrap();
    for (index, filename, bytes) in [(0, "unknown.zip", 2048), (1, "empty.zip", 0)] {
        observe(DownloadEvent {
            index,
            filename,
            package: None,
            state: DownloadState::Started,
        });
        observe(DownloadEvent {
            index,
            filename,
            package: None,
            state: DownloadState::Receiving { bytes, total: None },
        });
        observe(DownloadEvent {
            index,
            filename,
            package: None,
            state: DownloadState::Complete,
        });
    }
    drop(session);
    let text = term.contents();
    assert_eq!(text.matches("Downloaded").count(), 2, "{text}");
    assert!(
        text.contains("unknown.zip") && text.contains("2.00 KiB"),
        "{text}"
    );
    assert!(text.contains("empty.zip") && text.contains("0 B"), "{text}");
    assert!(!text.contains("ETA"), "{text}");
    assert!(progress.inner.rows.lock().unwrap().active.is_empty());
}

/// Native completed bars retain their handles, full labels and width after logging.
#[test]
fn completed_downloads_keep_indicatif_rendering_and_use_the_terminal_width() {
    let filename = "bat-v0.26.1-x86_64-pc-windows-msvc.zip";
    let mut widths = Vec::new();
    for columns in [80, 160] {
        let term = InMemoryTerm::new(20, columns);
        let progress = Progress::with_target(
            {
                let term = term.clone();
                move || ProgressDrawTarget::term_like(Box::new(term.clone()))
            },
            true,
        )
        .unwrap();
        let session = progress.session();
        let observe = progress.observer().unwrap();
        observe(DownloadEvent {
            index: 0,
            filename,
            package: Some("bat"),
            state: DownloadState::Started,
        });
        observe(DownloadEvent {
            index: 0,
            filename,
            package: Some("bat"),
            state: DownloadState::Receiving {
                bytes: 4096,
                total: Some(4096),
            },
        });
        observe(DownloadEvent {
            index: 0,
            filename,
            package: Some("bat"),
            state: DownloadState::Complete,
        });
        let text = term.contents();
        assert!(text.contains(&format!("bat/{filename}")), "{text}");
        assert!(!text.contains("[1]"), "{text}");
        let bar_line = text
            .lines()
            .find(|line| line.contains("4.00 KiB/4.00 KiB"))
            .unwrap();
        widths.push(bar_line.chars().filter(|ch| *ch == '#').count());
        assert!(
            bar_line.contains("[00:00:") && bar_line.contains("(0.0s)"),
            "{bar_line}"
        );
        drop(session);
        assert!(term.contents().contains(filename));
    }
    assert_eq!(widths[1] - widths[0], 80, "{widths:?}");
}

/// Exercise console's ANSI detection in a child so parallel tests keep their own environment.
#[test]
fn native_bar_colors_survive_completion_and_cleanup() {
    const CHILD: &str = "DOKAN_TEST_NATIVE_PROGRESS_COLORS";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "progress::tests::native_bar_colors_survive_completion_and_cleanup",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("CLICOLOR_FORCE", "1")
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let (progress, term) = progress();
    let session = progress.session();
    let observe = progress.observer().unwrap();
    observe(DownloadEvent {
        index: 0,
        filename: "native.zip",
        package: None,
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "native.zip",
        package: None,
        state: DownloadState::Receiving {
            bytes: 2048,
            total: Some(4096),
        },
    });
    progress.inner.rows.lock().unwrap().active[&0].force_draw();
    let formatted = String::from_utf8(term.contents_formatted()).unwrap();
    for color in ["32", "36", "34"] {
        assert!(
            formatted
                .split('\u{1b}')
                .filter_map(|part| part.strip_prefix('[')?.split_once('m'))
                .any(|(codes, _)| codes.split(';').any(|code| code == color)),
            "missing ANSI {color}: {formatted:?}"
        );
    }
    observe(DownloadEvent {
        index: 0,
        filename: "native.zip",
        package: None,
        state: DownloadState::Receiving {
            bytes: 4096,
            total: Some(4096),
        },
    });
    observe(DownloadEvent {
        index: 0,
        filename: "native.zip",
        package: None,
        state: DownloadState::Complete,
    });
    drop(session);
    let formatted = String::from_utf8(term.contents_formatted()).unwrap();
    assert!(
        formatted.contains("Downloaded") && formatted.contains("native.zip"),
        "{formatted:?}"
    );
    assert!(
        formatted
            .split('\u{1b}')
            .filter_map(|part| part.strip_prefix('[')?.split_once('m'))
            .any(|(codes, _)| codes.split(';').any(|code| code == "36")),
        "missing finished cyan bar: {formatted:?}"
    );
}
