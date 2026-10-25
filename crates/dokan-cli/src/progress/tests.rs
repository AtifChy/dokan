use super::writer::LogWriter;
use super::*;
use dokan_core::{BucketEvent, InstallPackageEvent, InstallPhase};
use indicatif::{InMemoryTerm, ProgressDrawTarget, TermLike};
use std::io::Write;
use tracing_subscriber::{Layer, layer::SubscriberExt};

/// One receiving event creates an active clone row.
#[test]
fn bucket_event_creates_row() {
    let (progress, _term) = progress();
    let observe = progress.bucket_observer("main").unwrap();
    observe(BucketEvent::Receiving {
        received: 2,
        total: 5,
        bytes: 4096,
    });
    let rows = rows(&progress);
    assert!(!rows.bucket.is_empty(), "clone row stays active");
}

/// Clone phases share one live row and leave no committed line behind.
#[test]
fn bucket_phases_draw_one_row_per_status() {
    let (progress, term) = progress();
    let observe = progress.bucket_observer("main").unwrap();
    observe(BucketEvent::Receiving {
        received: 1,
        total: 4,
        bytes: 1024,
    });
    observe(BucketEvent::Indexing {
        indexed: 2,
        total: 4,
    });
    {
        let rows = rows(&progress);
        assert_eq!(rows.bucket.len(), 1, "one live row across phase changes");
        let message = rows.bucket["main"].bar.message();
        assert!(message.contains("indexing 2/4"), "{message}");
    }
    assert!(
        !term.contents().contains("✔ main"),
        "phase changes clear frames without committing"
    );
}

/// A finished clone commits one shared-format success line.
#[test]
fn bucket_row_finish_commits_success() {
    let (progress, term) = progress();
    let observe = progress.bucket_observer("main").unwrap();
    observe(BucketEvent::Receiving {
        received: 5,
        total: 5,
        bytes: 10240,
    });
    progress.finish_bucket("main", true);
    let text = term.contents();
    assert!(text.contains("✔ main "), "{text}");
    assert!(text.contains("10.00 KiB"), "{text}");
}

/// Unknown totals render, and failing clones commit a cross row without a summary.
#[test]
fn bucket_failure_commits_cross_row() {
    let (progress, term) = progress();
    let observe = progress.bucket_observer("broken").unwrap();
    observe(BucketEvent::Receiving {
        received: 1,
        total: 0,
        bytes: 512,
    });
    progress.finish_bucket("broken", false);
    let text = term.contents();
    assert!(text.contains("✘ broken"), "{text}");
    assert!(!text.contains("Done in"), "{text}");
}

/// Clone and checkout each commit a line beneath their corresponding heading.
#[test]
fn bucket_clone_rows_track_phases_and_commit_one_line() {
    let (progress, term) = progress();
    let observe = progress.bucket_observer("main").unwrap();
    observe(BucketEvent::Connecting);
    observe(BucketEvent::Receiving {
        received: 2,
        total: 5,
        bytes: 4096,
    });
    observe(BucketEvent::Receiving {
        received: 5,
        total: 5,
        bytes: 10240,
    });
    observe(BucketEvent::Indexing {
        indexed: 5,
        total: 5,
    });
    observe(BucketEvent::Checkout {
        completed: 3,
        total: 7,
    });
    let text = term.contents();
    let mut previous = 0;
    for heading in [
        "[1/3] Connecting to bucket",
        "[2/3] Cloning bucket",
        "[3/3] Checking out bucket",
    ] {
        let offset = text[previous..]
            .find(heading)
            .unwrap_or_else(|| panic!("missing {heading}: {text}"));
        previous += offset + heading.len();
    }
    // The transfer row commits its own line when the checkout phase starts.
    assert!(text.contains("✔ main "), "{text}");
    assert!(text.contains("10.00 KiB"), "{text}");
    progress.finish_bucket("main", true);
    let text = term.contents();
    // The checkout row commits with the file total under the checkout step.
    assert!(text.matches("✔ main ").count() >= 2, "{text}");
    assert!(text.contains("7 files"), "{text}");
    let rows = rows(&progress);
    assert!(
        rows.bucket.is_empty(),
        "committed rows leave the active map"
    );
}

/// Connection feedback renders before any transfer event and cleans up on failure.
#[test]
fn connection_wait_is_visible_before_transfer_callbacks() {
    let (progress, term) = progress();
    let session = progress.session();
    let observe = progress.bucket_observer("main").unwrap();
    observe(BucketEvent::Connecting);
    let text = term.contents();
    assert!(text.contains("[1/3] Connecting to bucket"), "{text}");
    assert!(!text.contains("Cloning bucket"), "{text}");
    assert!(!text.contains('%'), "{text}");
    assert!(
        rows(&progress).bucket["main"]
            .bar
            .message()
            .contains("connecting")
    );
    progress.finish_bucket("main", false);
    assert!(term.contents().contains("✘ main"));
    drop(session);
    assert!(rows(&progress).bucket.is_empty());
}

/// Every stage renders immediately, including a checkout with no later callback.
#[test]
fn bucket_spinner_stays_visible_across_phase_and_logging_handoffs() {
    let (progress, term) = progress();
    let session = progress.session();
    let observe = progress.bucket_observer("main").unwrap();
    observe(BucketEvent::Connecting);
    let transfer_bar = rows(&progress).bucket["main"].bar.clone();
    for (event, expected, heading) in [
        (
            BucketEvent::Receiving {
                received: 1,
                total: 5,
                bytes: 4096,
            },
            "receiving 1/5",
            "[2/3] Cloning bucket",
        ),
        (
            BucketEvent::Indexing {
                indexed: 2,
                total: 5,
            },
            "indexing 2/5",
            "[2/3] Cloning bucket",
        ),
        (
            BucketEvent::Deltas {
                resolved: 1,
                total: 3,
            },
            "deltas 1/3",
            "[2/3] Cloning bucket",
        ),
        (
            BucketEvent::Checkout {
                completed: 0,
                total: 7,
            },
            "checkout 0/7",
            "[3/3] Checking out bucket",
        ),
    ] {
        observe(event);
        let bar = rows(&progress).bucket["main"].bar.clone();
        assert!(
            !bar.is_hidden(),
            "{expected}: stage must attach before returning"
        );
        bar.force_draw();
        let text = term.contents();
        let heading_index = text
            .find(heading)
            .unwrap_or_else(|| panic!("missing {heading}: {text}"));
        assert!(text[heading_index..].contains(expected), "{text}");
        if !matches!(event, BucketEvent::Checkout { .. }) {
            assert!(
                !transfer_bar.is_finished(),
                "transfer stages retain their active spinner"
            );
        }
        let mut writer = LogWriter::new(progress.inner.multi.clone(), TerminalWriter(term.clone()));
        writeln!(writer, "phase diagnostic").unwrap();
        writer.flush().unwrap();
        assert!(
            term.contents().contains(expected),
            "logging must retain {expected}"
        );
    }
    // Finishing without a second checkout event must preserve the committed row.
    progress.finish_bucket("main", true);
    let text = term.contents();
    assert!(text.contains("7 files"), "{text}");
    assert_eq!(text.matches("✔ main").count(), 2, "{text}");
    drop(session);
}

/// A successful add ends with the shared Done outcome line.
#[test]
fn bucket_success_prints_done_outcome() {
    let (progress, term) = progress();
    let observe = progress.bucket_observer("main").unwrap();
    observe(BucketEvent::Receiving {
        received: 5,
        total: 5,
        bytes: 10240,
    });
    progress.finish_bucket("main", true);
    let session = progress.session();
    session.finish_with(Outcome::Done(Some("bucket 'main' added".to_owned())));
    let text = term.contents();
    assert!(text.contains("Done in "), "{text}");
    assert!(text.contains("bucket 'main' added"), "{text}");
}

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

fn rows(progress: &Progress) -> std::sync::MutexGuard<'_, Rows> {
    progress.inner.rows.lock().unwrap()
}

fn send(event: &mut DownloadEvent<'static>, state: DownloadState) -> DownloadEvent<'static> {
    *event = DownloadEvent { state, ..*event };
    *event
}

const BAT: (&str, &str) = ("bat", "0.26.1");

/// Fetch rows announce, transfer and commit as one aligned line per package.
#[test]
fn failed_packages_commit_visible_cross_rows_with_reasons() {
    let (progress, term) = progress();
    let session = progress.session();
    let mut ev: DownloadEvent<'static> = DownloadEvent {
        index: 0,
        filename: "bat.zip",
        package: Some(BAT.0),
        state: DownloadState::Started,
    };
    let observe = progress.observer().unwrap();
    let packages = progress.package_observer().unwrap();
    let phase = progress.phase_observer().unwrap();
    phase(InstallPhase::Preparing);
    phase(InstallPhase::Fetching);
    packages(InstallPackageEvent::Fetched {
        name: BAT.0,
        version: BAT.1,
        cached: 0,
        downloads: 1,
    });
    observe(send(&mut ev, DownloadState::Started));
    observe(send(
        &mut ev,
        DownloadState::Receiving {
            bytes: 4096,
            total: Some(4096),
        },
    ));
    let text = term.contents();
    assert!(text.contains("bat 0.26.1"), "{text}");
    assert!(text.contains("4.0/4.0 KiB"), "{text}");
    assert!(rows(&progress).fetch.contains_key("bat"));
    observe(send(
        &mut ev,
        DownloadState::Failed {
            reason: "timed out",
        },
    ));
    let text = term.contents();
    assert!(text.contains("timed out"), "{text}");
    assert!(text.contains("✘"), "{text}");
    assert!(rows(&progress).fetch["bat"].committed);
    drop(rows(&progress));
    session.finish_with(Outcome::Failed(Some(
        "Failed: 1 of 1 packages (bat). Retry with 'dokan install bat'".to_owned(),
    )));
    let text = term.contents();
    assert!(text.contains("Failed: 1 of 1 packages (bat)"), "{text}");
    assert!(!text.contains("Done"), "{text}");
}

/// Committed success rows keep sizes and per-row timing without later redraws.
#[test]
fn completed_packages_commit_single_lines_with_sizes_and_times() {
    let (progress, term) = progress();
    let session = progress.session();
    let observe = progress.observer().unwrap();
    let packages = progress.package_observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "bat",
        version: "0.26.1",
        cached: 0,
        downloads: 1,
    });
    let mut ev: DownloadEvent<'static> = DownloadEvent {
        index: 0,
        filename: "bat.zip",
        package: Some("bat"),
        state: DownloadState::Started,
    };
    observe(send(&mut ev, DownloadState::Started));
    observe(send(
        &mut ev,
        DownloadState::Receiving {
            bytes: 4096,
            total: Some(4096),
        },
    ));
    observe(send(&mut ev, DownloadState::Complete));
    {
        let rows = rows(&progress);
        assert!(rows.fetch["bat"].committed);
        assert_eq!(rows.finished.len(), 1);
    }
    drop(rows(&progress));
    session.finish_with(Outcome::Done(Some("1 packages installed".to_owned())));
    let text = term.contents();
    assert!(text.contains("Done in "), "{text}");
    assert!(text.contains("1 packages installed"), "{text}");
    assert!(text.contains("4.00 KiB"), "{text}");
    assert!(text.contains("✔"), "{text}");
    assert!(text.matches("bat 0.26.1").count() == 1, "{text}");
}

/// Find the first terminal line containing the marker text.
fn term_line<'a>(text: &'a str, marker: &'a str) -> &'a str {
    text.lines()
        .find(|line| line.contains(marker))
        .expect("marker line")
}

/// Fully cached packages wait for the announcement pass and then align with labels.
#[test]
fn cached_packages_commit_early_and_install_rows_align() {
    let (progress, term) = progress();
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    let phase = progress.phase_observer().unwrap();
    phase(InstallPhase::Fetching);
    packages(InstallPackageEvent::Fetched {
        name: "cached",
        version: "2",
        cached: 1,
        downloads: 0,
    });
    packages(InstallPackageEvent::Fetched {
        name: "downloaded",
        version: "3",
        cached: 0,
        downloads: 1,
    });
    let cached_committed = match rows(&progress).fetch.get("cached") {
        Some(row) => !row.committed,
        None => false,
    };
    assert!(
        cached_committed,
        "cache rows stay active during the fetch section"
    );
    assert!(
        rows(&progress)
            .fetch
            .values()
            .all(|row| row.bar.is_hidden())
    );
    // The first dispatch materializes all waiting rows with the final label width.
    progress.observer().unwrap()(DownloadEvent {
        index: 0,
        filename: "downloaded.zip",
        package: Some("downloaded"),
        state: DownloadState::Started,
    });
    let (cached_waiting, other_waiting) = {
        let rows = rows(&progress);
        (
            rows.fetch["cached"].bar.message(),
            rows.fetch["downloaded"].bar.message(),
        )
    };
    assert_eq!(
        cached_waiting.chars().count(),
        other_waiting.chars().count(),
        "waiting columns share the final label pad: {cached_waiting:?} vs {other_waiting:?}"
    );

    phase(InstallPhase::Installing);
    packages(InstallPackageEvent::Installing { name: "cached" });
    packages(InstallPackageEvent::Installed { name: "cached" });
    packages(InstallPackageEvent::Installing { name: "downloaded" });
    packages(InstallPackageEvent::Failed {
        name: "downloaded",
        reason: Some("hash mismatch"),
    });
    session.finish_with(Outcome::Failed(Some(
        "Failed: 1 of 2 packages (downloaded)".to_owned(),
    )));
    let text = term.contents();
    assert!(text.contains("cached 2"), "{text}");
    assert!(text.contains("hash mismatch"), "{text}");
    assert!(text.contains("Failed: 1 of 2 packages"), "{text}");
    // Cache-only rows commit after the full announcement pass, so their shared
    // size field starts on the same byte column as every later failure reason.
    // Compare field starts, not text starts, since right-aligned words differ.
    let cached_line = term_line(&text, "cached 2");
    let failed_line = term_line(&text, "hash mismatch");
    let cached_field = cached_line.rfind("cached").unwrap() - (SIZE_WIDTH - "cached".len());
    let failed_field = failed_line.find("hash").unwrap() - (SIZE_WIDTH - "hash mismatch".len());
    assert_eq!(
        cached_field, failed_field,
        "columns align: {cached_line:?} vs {failed_line:?}"
    );
    let mut previous = 0;
    for marker in [
        "[2/3] Fetching packages",
        "cached 2",
        "[3/3] Installing packages",
        "Failed: 1",
    ] {
        let position = text[previous..]
            .find(marker)
            .unwrap_or_else(|| panic!("missing {marker}: {text}"));
        previous += position + marker.len();
    }
}

/// Failures remain failures even when no short phrase is available for the row.
#[test]
fn install_failure_without_reason_never_commits_a_success_mark() {
    let (progress, _term) = progress();
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "broken",
        version: "1",
        cached: 1,
        downloads: 0,
    });
    progress.phase_observer().unwrap()(InstallPhase::Installing);
    packages(InstallPackageEvent::Installing { name: "broken" });
    let bar = rows(&progress).install["broken"].clone();
    packages(InstallPackageEvent::Failed {
        name: "broken",
        reason: None,
    });
    assert!(bar.message().contains("✘ broken 1"), "{}", bar.message());
    assert!(!bar.message().contains('✔'), "{}", bar.message());
    drop(session);
}

/// Announcements do no drawing, queued rows stay static and partial packages pause.
#[test]
fn queued_cached_and_between_transfer_rows_do_not_animate() {
    let (progress, term) = progress();
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    for (name, downloads) in [("active", 2), ("waiting", 1), ("cached", 0)] {
        packages(InstallPackageEvent::Fetched {
            name,
            version: "1",
            cached: usize::from(downloads == 0),
            downloads,
        });
    }
    assert!(
        term.contents().is_empty(),
        "announcements must not draw rows"
    );
    let observe = progress.observer().unwrap();
    let mut event = DownloadEvent {
        index: 0,
        filename: "first.zip",
        package: Some("active"),
        state: DownloadState::Started,
    };
    observe(event);
    let bar = rows(&progress).fetch["active"].bar.clone();
    bar.force_draw();
    for name in ["waiting", "cached"] {
        let text = term.contents();
        let line = term_line(&text, name);
        assert!(
            line.starts_with("    "),
            "waiting row has no spinner: {line}"
        );
    }
    observe(send(&mut event, DownloadState::Complete));
    bar.force_draw();
    assert!(!rows(&progress).fetch["active"].committed);
    assert!(term_line(&term.contents(), "active").starts_with("    "));
    event.index = 1;
    observe(send(&mut event, DownloadState::Started));
    observe(send(&mut event, DownloadState::Complete));
    assert!(bar.message().contains("✔ active 1"), "{}", bar.message());
    drop(session);
}

/// A new command computes its own label width instead of retaining the prior batch.
#[test]
fn consecutive_sessions_reset_batch_alignment_and_waiting_rows() {
    let (progress, _term) = progress();
    for name in ["a-very-wide-package", "x"] {
        let session = progress.session();
        progress.package_observer().unwrap()(InstallPackageEvent::Fetched {
            name,
            version: "1",
            cached: 1,
            downloads: 0,
        });
        progress.phase_observer().unwrap()(InstallPhase::Installing);
        assert_eq!(rows(&progress).max_label, name.len() + 2);
        assert!(rows(&progress).fetch[name].committed);
        drop(session);
    }
}

/// Progress remains active with diagnostics off, and dropping its owner clears
/// unfinished rows while committed package records stay in terminal history.
#[test]
fn unknown_sizes_need_no_log_filter_and_session_drop_clears_interrupted_rows() {
    let (progress, term) = progress();
    let session = progress.session();
    let observe = progress.observer().unwrap();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer().with_filter(tracing_subscriber::filter::LevelFilter::OFF),
    );
    let mut ev: DownloadEvent<'static> = DownloadEvent {
        index: 0,
        filename: "unknown.zip",
        package: None,
        state: DownloadState::Started,
    };
    tracing::subscriber::with_default(subscriber, || {
        observe(send(&mut ev, DownloadState::Started));
        observe(send(
            &mut ev,
            DownloadState::Receiving {
                bytes: 2048,
                total: None,
            },
        ));
        tracing::info!("This must be filtered");
    });
    let bar = rows(&progress).fetch["#0 unknown.zip"].bar.clone();
    bar.force_draw();
    let text = term.contents();
    assert!(text.contains("unknown.zip"), "{text}");
    assert!(!text.contains("This must be filtered"), "{text}");
    assert!(
        bar.message().contains("2.00 KiB"),
        "unknown totals show accepted bytes: {:?}",
        bar.message()
    );
    drop(session);
    assert!(bar.is_finished());
    assert!(rows(&progress).fetch.is_empty());
    assert!(
        !term.contents().contains("unknown.zip"),
        "abandoned rows clear on drop"
    );
}

/// Hidden targets suppress progress and diagnostic coordination still buffers records.
#[test]
fn redirected_logging_keeps_complete_records_when_progress_is_disabled() {
    let progress = Progress::with_target(ProgressDrawTarget::hidden, false).unwrap();
    assert!(progress.observer().is_none());
    assert!(progress.package_observer().is_none());
    assert!(progress.bucket_observer("main").is_none());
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

/// Manual palette colors only reach terminals with colors enabled, per NO_COLOR rules.
#[test]
fn colored_outcomes_wrap_lines_with_ansi_attributes() {
    let term = InMemoryTerm::new(20, 80);
    let progress = Progress::with_flags(
        {
            let term = term.clone();
            move || ProgressDrawTarget::term_like(Box::new(term.clone()))
        },
        true,
        true,
    )
    .unwrap();
    let session = progress.session();
    session.finish_with(Outcome::Done(None));
    let formatted = String::from_utf8(term.contents_formatted()).unwrap();
    assert!(formatted.contains("[32m"), "{formatted:?}");
    assert!(formatted.contains("Done"), "{formatted:?}");
}
