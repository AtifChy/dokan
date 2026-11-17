use std::io::Write;

use dokan_core::{BucketEvent, InstallPackageEvent, InstallPhase};
use indicatif::{InMemoryTerm, ProgressDrawTarget, TermLike};
use tracing_subscriber::{Layer, layer::SubscriberExt};

/// Parallel sync gauges stay on their original rows and reset for each measured Git phase.
#[test]
fn bucket_sync_gauges_track_phases_and_preserve_completed_discovery() {
    for width in [120, 80, 40] {
        let (progress, term) = progress_with_size(40, width);
        let session = progress.session();
        progress.step_unknown_total(1, "Syncing buckets");
        progress.register_labels(["main", "extras"]);
        let observer = progress.refresh_batch_observer().unwrap();
        observer(BucketBatchEvent::Started {
            index: 0,
            name: "main",
        });
        observer(BucketBatchEvent::Started {
            index: 1,
            name: "extras",
        });
        let main = rows(&progress).install["main"].clone();
        let extras = rows(&progress).install["extras"].clone();
        observer(BucketBatchEvent::Progress {
            index: 0,
            name: "main",
            event: BucketEvent::Receiving {
                received: 1,
                total: 8,
                bytes: 1024,
            },
        });
        observer(BucketBatchEvent::Progress {
            index: 1,
            name: "extras",
            event: BucketEvent::Receiving {
                received: 7,
                total: 8,
                bytes: 4096,
            },
        });
        assert!(main.message().contains("receiving 1/8"));
        assert!(extras.message().contains("receiving 7/8"));
        if width >= 80 {
            assert!(main.message().contains('━'));
            assert!(main.message().find('╸').unwrap() < extras.message().find('╸').unwrap());
        }
        let other = extras.message();
        for (event, expected) in [
            (
                BucketEvent::Receiving {
                    received: 8,
                    total: 8,
                    bytes: 4096,
                },
                "receiving 8/8",
            ),
            (
                BucketEvent::Indexing {
                    indexed: 0,
                    total: 8,
                },
                "indexing 0/8",
            ),
            (
                BucketEvent::Deltas {
                    resolved: 2,
                    total: 4,
                },
                "deltas 2/4",
            ),
            (
                BucketEvent::Checkout {
                    completed: 1,
                    total: 2,
                },
                "checkout 1/2",
            ),
        ] {
            observer(BucketBatchEvent::Progress {
                index: 0,
                name: "main",
                event,
            });
            let line = main.message();
            assert!(line.contains(expected), "{line}");
            assert_eq!(line.contains('━'), width >= 80, "{line}");
            if width >= 80 {
                assert_eq!(
                    line.contains('╸'),
                    !matches!(event, BucketEvent::Receiving { received: 8, .. }),
                    "{line}"
                );
            }
            assert_eq!(extras.message(), other);
            assert_eq!(rows(&progress).install.len(), 2);
        }
        for event in [
            BucketEvent::Connecting,
            BucketEvent::Receiving {
                received: 0,
                total: 0,
                bytes: 0,
            },
            BucketEvent::Indexing {
                indexed: 0,
                total: 0,
            },
            BucketEvent::Deltas {
                resolved: 0,
                total: 0,
            },
            BucketEvent::Checkout {
                completed: 0,
                total: 0,
            },
            BucketEvent::Validating {
                entries: 4,
                bytes: 4096,
                complete: true,
            },
        ] {
            observer(BucketBatchEvent::Progress {
                index: 0,
                name: "main",
                event,
            });
            assert!(!main.message().contains(['━', '╸']), "{}", main.message());
        }
        observer(BucketBatchEvent::Progress {
            index: 0,
            name: "main",
            event: BucketEvent::Checkout {
                completed: 1,
                total: 2,
            },
        });
        let mut writer = LogWriter::new(progress.inner.multi.clone(), TerminalWriter(term.clone()));
        writeln!(writer, "sync diagnostic").unwrap();
        writer.flush().unwrap();
        main.force_draw();
        extras.force_draw();
        assert!(term.contents().contains("checkout 1/2"));
        let success = Ok(dokan_core::BucketRecord {
            name: "main".into(),
            source: dokan_core::BucketSource::Git {
                repository: "fixture".into(),
            },
            revision: None,
            updated_at: None,
        });
        observer(BucketBatchEvent::Completed {
            index: 0,
            name: "main",
            result: &success,
        });
        let failed = Err(dokan_core::BucketError::Cancelled);
        observer(BucketBatchEvent::Completed {
            index: 1,
            name: "extras",
            result: &failed,
        });
        assert!(!main.message().contains(['━', '╸']));
        assert!(!extras.message().contains(['━', '╸']));
        progress.finish_operation("main", true);
        progress.finish_operation("extras", false);
        progress.resolve_discovery_total(1);
        session.finish_with(Outcome::Batch {
            action: BatchAction::UpdateBuckets,
            succeeded: 1,
            failed: 1,
        });
        let text = term.contents();
        assert_eq!(text.matches("✔ main").count(), 1, "{text}");
        assert_eq!(text.matches("✘ extras").count(), 1, "{text}");
        assert_eq!(text.matches("sync diagnostic").count(), 1, "{text}");
        assert!(!text.contains(['━', '╸']), "{text}");
        assert!(!text.contains("/?]"), "{text}");
    }
}

use super::{writer::LogWriter, *};

/// Discovering the total replaces both live question marks without replaying rows or warnings.
#[test]
fn discovery_headings_acquire_totals_in_place_with_ordered_results_and_logs() {
    for total in [2, 5] {
        let (progress, term) = progress_with_size(40, 100);
        let session = progress.session();
        progress.step_unknown_total(1, "Syncing buckets");
        assert!(term.contents().contains("[1/?] Syncing buckets"));
        for name in ["main", "extras", "versions"] {
            progress.operation(name, "updating");
        }
        progress.finish_operation("main", true);
        progress.warning("main cache warning");
        progress.finish_operation("extras", false);
        progress.error("error: extras: local changes");
        progress.finish_operation("versions", true);
        progress.step_unknown_total(2, "Checking for updates");
        assert!(term.contents().contains("[2/?] Checking for updates"));
        let mut writer = LogWriter::new(progress.inner.multi.clone(), TerminalWriter(term.clone()));
        writeln!(writer, "log during discovery").unwrap();
        writer.flush().unwrap();
        progress.resolve_discovery_total(total);
        progress.resolve_discovery_total(2);
        session.finish_with(Outcome::Update {
            updated: usize::from(total == 5),
            installed: 0,
            failed: 0,
            buckets_failed: 0,
        });
        let text = term.contents();
        assert!(!text.contains("/?]"), "{text}");
        assert_eq!(text.matches("log during discovery").count(), 1, "{text}");
        let mut previous = 0;
        for marker in [
            format!("[1/{total}] Syncing buckets"),
            "✔ main".into(),
            "warning: main cache warning".into(),
            "✘ extras".into(),
            "error: extras: local changes".into(),
            "✔ versions".into(),
            format!("[2/{total}] Checking for updates"),
        ] {
            assert_eq!(text.matches(&marker).count(), 1, "{text}");
            let position = text[previous..]
                .find(&marker)
                .unwrap_or_else(|| panic!("missing {marker}: {text}"));
            previous += position + marker.len();
        }
    }
}

/// Dropping interrupted discovery resolves only reached steps and removes unfinished spinners.
#[test]
fn interrupted_discovery_leaves_no_question_marks_or_unfinished_rows() {
    let (progress, term) = progress();
    let session = progress.session();
    progress.step_unknown_total(1, "Syncing buckets");
    progress.operation("done", "updating");
    progress.finish_operation("done", true);
    progress.operation("abandoned", "updating");
    drop(session);
    let text = term.contents();
    assert!(text.contains("[1/1] Syncing buckets"), "{text}");
    assert_eq!(text.matches("✔ done").count(), 1, "{text}");
    assert!(!text.contains("abandoned"), "{text}");
    assert!(!text.contains("/?]"), "{text}");
}

/// A clipped live display still commits every finalized heading and result to terminal history.
#[test]
fn discovery_taller_than_the_viewport_preserves_all_final_rows() {
    let term = InMemoryTerm::new(40, 100);
    let progress = Progress::with_flags(
        {
            let term = term.clone();
            move || ProgressDrawTarget::term_like(Box::new(ShortViewport(term.clone())))
        },
        true,
        false,
        || 100,
    )
    .unwrap();
    let session = progress.session();
    progress.step_unknown_total(1, "Syncing buckets");
    for index in 0..10 {
        let name = format!("bucket-{index}");
        progress.operation(&name, "updating");
        progress.finish_operation(&name, true);
    }
    progress.step_unknown_total(2, "Checking for updates");
    progress.resolve_discovery_total(2);
    session.finish_with(Outcome::Update {
        updated: 0,
        installed: 0,
        failed: 0,
        buckets_failed: 0,
    });
    let text = term.contents();
    assert_eq!(text.matches("[1/2] Syncing buckets").count(), 1, "{text}");
    assert_eq!(
        text.matches("[2/2] Checking for updates").count(),
        1,
        "{text}"
    );
    for index in 0..10 {
        assert_eq!(
            text.matches(&format!("✔ bucket-{index} ")).count(),
            1,
            "{text}"
        );
    }
    assert!(!text.contains("/?]"), "{text}");
}

/// Deferred diagnostic failures remain observable and never allow an up-to-date success summary.
#[test]
fn discovery_commit_retains_reporting_errors() {
    struct Broken;
    impl Write for Broken {
        /// Reject real output while letting the live diagnostic preview finish.
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        /// No buffered data remains after the rejected write.
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let (progress, term) = progress();
    progress.inner.output.lock().unwrap().writer = Some(Box::new(Broken));
    let session = progress.session();
    progress.step_unknown_total(1, "Syncing buckets");
    progress.operation("main", "updating");
    progress.finish_operation("main", true);
    progress.warning("cache unavailable");
    assert!(progress.take_output_error().is_none());
    progress.step_unknown_total(2, "Checking for updates");
    progress.resolve_discovery_total(2);
    session.finish_with(Outcome::Update {
        updated: 0,
        installed: 0,
        failed: 0,
        buckets_failed: 0,
    });
    assert_eq!(
        progress.take_output_error().unwrap().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert!(!term.contents().contains("Everything is up to date"));
}

/// Concurrent refresh rows commit independently, in completion order, and keep each
/// final record and diagnostic once.
#[test]
fn parallel_refresh_rows_commit_as_each_bucket_finishes() {
    let (progress, term) = progress_with_size(40, 120);
    let session = progress.session();
    let observer = progress.refresh_batch_observer().unwrap();
    progress.register_labels(["first", "second", "third"]);
    for (index, name) in ["first", "second", "third"].into_iter().enumerate() {
        observer(BucketBatchEvent::Started { index, name });
        observer(BucketBatchEvent::Progress {
            index,
            name,
            event: BucketEvent::Connecting,
        });
    }
    assert_eq!(rows(&progress).install.len(), 3);
    let success = Ok(dokan_core::BucketRecord {
        name: "first".into(),
        source: dokan_core::BucketSource::Git {
            repository: "fixture".into(),
        },
        revision: Some("abc".into()),
        updated_at: None,
    });
    observer(BucketBatchEvent::Completed {
        index: 0,
        name: "first",
        result: &success,
    });
    // The finished bucket leaves the live region while the others keep running.
    {
        let rows = rows(&progress);
        assert!(!rows.install.contains_key("first"));
        assert!(rows.install.contains_key("second"));
        assert!(rows.install.contains_key("third"));
    }
    assert!(
        term.contents().contains("✔ first"),
        "the first row must commit before the batch ends: {}",
        term.contents()
    );
    let failed = Err(dokan_core::BucketError::Dirty {
        name: "second".to_owned(),
    });
    observer(BucketBatchEvent::Completed {
        index: 1,
        name: "second",
        result: &failed,
    });
    observer(BucketBatchEvent::Completed {
        index: 2,
        name: "third",
        result: &success,
    });
    session.finish_with(Outcome::Batch {
        action: BatchAction::UpdateBuckets,
        succeeded: 2,
        failed: 1,
    });
    let text = term.contents();
    for label in ["first", "second", "third"] {
        assert!(text.contains(label), "{text}");
    }
    assert_eq!(text.matches("error: second:").count(), 1, "{text}");
    assert_eq!(
        text.matches("Updated 2 of 3 buckets in ").count(),
        1,
        "{text}"
    );
    let first = text.find("✔ first").unwrap();
    let failed_row = text.find("✘ second").unwrap();
    let error = text.find("error: second:").unwrap();
    let third_row = text.find("✔ third").unwrap();
    assert!(
        first < failed_row,
        "rows commit in completion order: {text}"
    );
    // The failure detail stays between its own row and the next committed row.
    assert!(failed_row < error && error < third_row, "{text}");
    assert!(rows(&progress).install.is_empty());
    assert!(
        Progress::quiet()
            .unwrap()
            .refresh_batch_observer()
            .is_none()
    );
}

/// A committed row keeps the time measured up to its own completion.
#[test]
fn refresh_rows_keep_the_time_each_bucket_finished() {
    let (progress, term) = progress_with_size(40, 120);
    let session = progress.session();
    let observer = progress.refresh_batch_observer().unwrap();
    for (index, name) in ["early", "late"].into_iter().enumerate() {
        observer(BucketBatchEvent::Started { index, name });
    }
    let success = Ok(dokan_core::BucketRecord {
        name: "early".into(),
        source: dokan_core::BucketSource::Git {
            repository: "fixture".into(),
        },
        revision: Some("abc".into()),
        updated_at: None,
    });
    observer(BucketBatchEvent::Completed {
        index: 0,
        name: "early",
        result: &success,
    });
    // The batch keeps running after the first bucket finishes.
    std::thread::sleep(std::time::Duration::from_millis(200));
    observer(BucketBatchEvent::Completed {
        index: 1,
        name: "late",
        result: &success,
    });
    session.finish_with(Outcome::Batch {
        action: BatchAction::UpdateBuckets,
        succeeded: 2,
        failed: 0,
    });
    let text = term.contents();
    let settled_time = |name: &str| {
        text.lines()
            .find(|line| line.contains(name))
            .and_then(|line| line.split_whitespace().last())
            .unwrap_or_default()
            .to_owned()
    };
    assert_ne!(
        settled_time("early"),
        settled_time("late"),
        "each row must keep its own finish time: {text}"
    );
}

/// A target cancelled before dispatch still receives one bare final row.
#[test]
fn cancelled_refresh_targets_still_commit_a_row() {
    let (progress, term) = progress_with_size(40, 120);
    let session = progress.session();
    let observer = progress.refresh_batch_observer().unwrap();
    let cancelled = Err(dokan_core::BucketError::Cancelled);
    observer(BucketBatchEvent::Completed {
        index: 0,
        name: "queued",
        result: &cancelled,
    });
    session.finish_with(Outcome::Batch {
        action: BatchAction::UpdateBuckets,
        succeeded: 0,
        failed: 1,
    });
    let text = term.contents();
    assert!(text.contains("✘ queued"), "{text}");
    // The run reports cancellation once, so the row keeps no per-target reason.
    assert!(!text.contains("error:"), "{text}");
}

/// Update rows retain version transitions while unchanged packages stay out of the summary.
#[test]
fn update_progress_distinguishes_replacement_unchanged_and_blocked_work() {
    let term = InMemoryTerm::new(45, 120);
    let progress = Progress::with_flags(
        {
            let term = term.clone();
            move || ProgressDrawTarget::term_like(Box::new(term.clone()))
        },
        true,
        false,
        || 120,
    )
    .unwrap();
    progress.inner.output.lock().unwrap().writer = Some(Box::new(TerminalWriter(term.clone())));
    let session = progress.session();
    progress.on_package(InstallPackageEvent::Fetched {
        name: "dependency",
        version: "2",
        cached: 1,
        downloads: 0,
    });
    progress.on_package(InstallPackageEvent::Updating {
        name: "dependency",
        previous: "1",
        version: "2",
    });
    progress.on_package(InstallPackageEvent::Installed { name: "dependency" });
    progress.on_package(InstallPackageEvent::Unchanged {
        name: "same",
        version: "1",
        manifest: Path::new("same.json"),
    });
    progress.on_package(InstallPackageEvent::Installing { name: "parent" });
    progress.on_package(InstallPackageEvent::Failed {
        name: "parent",
        reason: Some("blocked"),
    });
    session.finish_with(Outcome::Update {
        updated: 1,
        installed: 0,
        failed: 1,
        buckets_failed: 0,
    });
    let text = term.contents();
    assert!(text.contains("1 -> 2"), "{text}");
    assert!(!text.contains("is unchanged"), "{text}");
    assert!(text.contains("blocked"), "{text}");
    assert!(text.contains("Updated 1 package (1 failed)"), "{text}");
    assert!(!text.contains("already installed"));
    assert!(Progress::quiet().unwrap().package_observer().is_none());
}

/// Script output and contextual diagnostics stop before time and fit narrow terminals.
#[test]
fn output_blocks_wrap_before_time_columns() {
    for (terminal, label) in [(80, 24), (100, 35), (30, 24)] {
        let term = InMemoryTerm::new(40, terminal as u16);
        let progress = Progress::with_flags(
            {
                let term = term.clone();
                move || ProgressDrawTarget::term_like(Box::new(term.clone()))
            },
            true,
            false,
            move || terminal,
        )
        .unwrap();
        progress.inner.rows.lock().unwrap().max_label = label;
        progress.inner.output.lock().unwrap().writer = Some(Box::new(TerminalWriter(term.clone())));
        let note = "The 'liberationmono-nf' Font family has been uninstalled and will not be present after restarting your computer.";
        let mut output = dokan_core::ProcessOutput::default();
        output.stdout.tail = note.as_bytes().to_vec();
        output.stderr.tail =
            b"Additional script diagnostic with enough words to wrap at a narrow width.".to_vec();
        progress.process_output(&output, true);
        progress.error(
            "error: a contextual diagnostic with enough words to wrap before the elapsed time",
        );
        progress.warning("a contextual warning with enough words to wrap before the elapsed time");
        let text = term.contents();
        let lines: Vec<_> = text.lines().collect();
        let edge = terminal.min(4 + label.max(LABEL_WIDTH) + GAUGE_SLOT + SIZE_WIDTH);
        assert!(lines.len() > 4, "{text}");
        for line in &lines {
            assert!(line.starts_with("  │ "), "{line:?}");
            assert!(console::measure_text_width(line) <= edge, "{line:?}");
        }
        if terminal == 80 {
            assert_eq!(
                lines[0],
                "  │ The 'liberationmono-nf' Font family has been uninstalled and"
            );
            assert_eq!(
                lines[1],
                "  │ will not be present after restarting your computer."
            );
        }
    }
}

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
        "[1/4] Connecting to bucket",
        "[2/4] Cloning bucket",
        "[3/4] Checking out bucket",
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
    assert!(text.contains("[1/4] Connecting to bucket"), "{text}");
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
            "[2/4] Cloning bucket",
        ),
        (
            BucketEvent::Indexing {
                indexed: 2,
                total: 5,
            },
            "indexing 2/5",
            "[2/4] Cloning bucket",
        ),
        (
            BucketEvent::Deltas {
                resolved: 1,
                total: 3,
            },
            "deltas 1/3",
            "[2/4] Cloning bucket",
        ),
        (
            BucketEvent::Checkout {
                completed: 0,
                total: 7,
            },
            "checkout 0/7",
            "[3/4] Checking out bucket",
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

/// A successful add names its bucket in the final outcome line.
#[test]
fn bucket_success_prints_action_outcome() {
    let (progress, term) = progress();
    let observe = progress.bucket_observer("main").unwrap();
    observe(BucketEvent::Receiving {
        received: 5,
        total: 5,
        bytes: 10240,
    });
    progress.finish_bucket("main", true);
    let session = progress.session();
    session.finish_with(Outcome::Bucket {
        change: BucketChange::Add,
        name: "main",
        succeeded: true,
    });
    let text = term.contents();
    assert!(text.contains("Added bucket 'main' in "), "{text}");
}

/// Send complete tracing lines to the same virtual terminal used by indicatif.
#[derive(Clone)]
struct TerminalWriter(InMemoryTerm);

/// Limit indicatif's live viewport while retaining a larger virtual history for assertions.
#[derive(Debug)]
struct ShortViewport(InMemoryTerm);
impl TermLike for ShortViewport {
    /// Keep the backing terminal's width.
    fn width(&self) -> u16 {
        self.0.width()
    }
    /// Force the pending discovery group to exceed the visible region.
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
    progress_with_size(20, 80)
}

/// Give command-flow checks enough terminal history without depending on a real console.
fn progress_with_size(height: u16, width: u16) -> (Progress, InMemoryTerm) {
    let term = InMemoryTerm::new(height, width);
    let progress = Progress::with_flags(
        {
            let term = term.clone();
            move || ProgressDrawTarget::term_like(Box::new(term.clone()))
        },
        true,
        false,
        move || usize::from(width),
    )
    .unwrap();
    progress.inner.output.lock().unwrap().writer = Some(Box::new(TerminalWriter(term.clone())));
    (progress, term)
}

/// Script output follows each terminal row and never reappears after the summary.
#[test]
fn per_package_output_stays_ordered_and_is_not_replayed() {
    let (progress, term) = progress();
    let session = progress.session();
    let observe = progress.package_observer().unwrap();
    for name in ["first", "second"] {
        observe(InstallPackageEvent::Removing { name });
        observe(InstallPackageEvent::Hook {
            name,
            phase: dokan_core::HookPhase::PreUninstall,
            running: true,
        });
        assert!(
            rows(&progress).install[name]
                .message()
                .contains("pre_uninstall")
        );
        observe(InstallPackageEvent::Hook {
            name,
            phase: dokan_core::HookPhase::PreUninstall,
            running: false,
        });
        assert!(rows(&progress).install[name].message().contains("removing"));
        let mut output = dokan_core::ProcessOutput::default();
        output.stdout.tail = format!("{name} stdout\n").into_bytes();
        output.stdout.bytes_read = output.stdout.tail.len() as u64;
        output.stderr.tail = format!("{name} stderr without newline").into_bytes();
        output.stderr.bytes_read = output.stderr.tail.len() as u64 + 1;
        let result = Ok(Some(output));
        observe(InstallPackageEvent::RemovalReport {
            name,
            result: &result,
        });
        observe(InstallPackageEvent::Removed { name });
        observe(InstallPackageEvent::RemovalReport {
            name,
            result: &result,
        });
        observe(InstallPackageEvent::Removed { name });
    }
    session.finish_with(Outcome::Batch {
        action: BatchAction::Remove,
        succeeded: 2,
        failed: 0,
    });
    let text = term.contents();
    let mut previous = 0;
    for marker in [
        "✔ first",
        "first stdout",
        "first stderr",
        "✔ second",
        "second stdout",
        "second stderr",
        "Removed 2 packages in ",
    ] {
        let offset = text[previous..]
            .find(marker)
            .unwrap_or_else(|| panic!("missing {marker}: {text}"));
        previous += offset + marker.len();
        assert_eq!(text.matches(marker).count(), 1, "{text}");
    }
    assert!(!text.contains("script output:"), "{text}");
    assert!(text.contains("  │ first stdout"), "{text}");
    assert!(text.contains("  │ second stderr"), "{text}");
    assert!(!text.contains("— script output"), "{text}");
    assert_eq!(
        text.matches("warning: script output was truncated").count(),
        2,
        "{text}"
    );
    assert!(!text.contains("Uninstalled"), "{text}");
}

/// Small terminals keep package identity and transfer details without wrapping the grid.
#[test]
fn narrow_terminal_compacts_active_and_completed_downloads() {
    let (progress, term) = progress_with_size(30, 40);
    let session = progress.session();
    progress.package_observer().unwrap()(InstallPackageEvent::Fetched {
        name: "alpha",
        version: "1.2.0",
        cached: 0,
        downloads: 1,
    });
    let observe = progress.observer().unwrap();
    let mut event = DownloadEvent {
        index: 0,
        filename: "alpha.zip",
        package: Some("alpha"),
        state: DownloadState::Started,
    };
    observe(event);
    observe(send(
        &mut event,
        DownloadState::Receiving {
            bytes: 4096,
            total: Some(8192),
        },
    ));
    let bar = rows(&progress).fetch["alpha"].bar.clone();
    let message = bar.message();
    assert!(!message.contains('━'), "{message}");
    assert!(console::measure_text_width(&message) + 4 <= 40, "{message}");
    assert!(message.contains("alpha 1.2.0"), "{message}");
    observe(send(&mut event, DownloadState::Complete));
    let message = rows(&progress).finished[0].message();
    assert!(console::measure_text_width(&message) <= 40, "{message}");
    assert!(message.contains("4.00 KiB"), "{message}");
    session.finish_with(Outcome::Batch {
        action: BatchAction::Install,
        succeeded: 1,
        failed: 0,
    });
    assert_eq!(term.contents().matches("alpha 1.2.0").count(), 1);
}

/// Bucket counters use the same compact mode as package rows.
#[test]
fn narrow_terminal_compacts_bucket_progress() {
    let (progress, _term) = progress_with_size(30, 40);
    let observe = progress.bucket_observer("extras").unwrap();
    observe(BucketEvent::Receiving {
        received: 12,
        total: 24,
        bytes: 4096,
    });
    let message = rows(&progress).bucket["extras"].bar.message();
    assert!(!message.contains('━'), "{message}");
    assert!(console::measure_text_width(&message) + 4 <= 40, "{message}");
    assert!(message.contains("receiving 12/24"), "{message}");
    progress.finish_bucket("extras", true);
}

/// Growing Git counters use spare detail space without making the gauge disappear.
#[test]
fn large_bucket_counts_keep_the_bar_in_its_original_column() {
    let (progress, _term) = progress();
    let observe = progress.bucket_observer("extras").unwrap();
    let mut columns = Vec::new();
    for received in [1, 12345] {
        observe(BucketEvent::Receiving {
            received,
            total: 20000,
            bytes: 4096,
        });
        let message = rows(&progress).bucket["extras"].bar.message();
        let gauge = message.find(['━', '╸']).unwrap();
        columns.push(console::measure_text_width(&message[..gauge]));
        assert!(!message.contains('\n'), "{message}");
        assert!(console::measure_text_width(&message) + 4 <= 80, "{message}");
        assert!(
            message.contains(&format!("receiving {received}/20000")),
            "{message}"
        );
    }
    assert_eq!(columns[0], columns[1]);
    progress.finish_bucket("extras", true);
}

/// Width thresholds remove elapsed time before dropping the bar and its reserved slot.
#[test]
fn row_layout_preserves_columns_at_terminal_width_boundaries() {
    let palette = Palette { colors: false };
    for (width, gauge_visible, time_visible) in [
        (80, true, true),
        (74, true, true),
        (73, true, false),
        (66, true, false),
        (65, false, false),
        (40, false, false),
    ] {
        let layout = RowLayout::new(11, width);
        let active = active_line(palette, layout, "alpha", "1.2.0", 4096, Some(8192));
        let completed = layout.line(
            palette,
            "alpha",
            "1.2.0",
            None,
            "cached",
            Some(Duration::from_secs(2)),
        );
        assert_eq!(
            active.contains('━'),
            gauge_visible,
            "width {width}: {active}"
        );
        assert_eq!(
            completed.contains("2.0s"),
            time_visible,
            "width {width}: {completed}"
        );
        for line in [&active, &completed] {
            assert!(
                console::measure_text_width(line) + 4 <= width,
                "width {width}: {line}"
            );
        }
        if gauge_visible {
            // Active counters end at the time column when that column fits.
            let active_end =
                console::measure_text_width(&active[..active.find("KiB").unwrap() + 3]);
            let completed_end = if time_visible {
                console::measure_text_width(completed.trim_end())
            } else {
                console::measure_text_width(&completed[..completed.find("cached").unwrap() + 6])
            };
            assert_eq!(active_end, completed_end, "width {width}");
            let gauge_width = active
                .chars()
                .filter(|character| matches!(character, '━' | '╸'))
                .count();
            assert_eq!(
                gauge_width,
                if time_visible { 28 } else { 20 },
                "width {width}"
            );
            let unknown = active_line(palette, layout, "alpha", "1.2.0", 4096, None);
            assert!(!unknown.contains('━'), "{unknown}");
            assert_eq!(
                console::measure_text_width(&unknown),
                console::measure_text_width(&completed[..completed.find("cached").unwrap() + 6]),
                "width {width}"
            );
        }
    }
}

/// Checkout counters trade spare time columns for gauge width without moving either edge.
#[test]
fn active_checkout_reuses_elapsed_space_with_fixed_gauge_start() {
    let (progress, _term) = progress();
    let observe = progress.bucket_observer("extras").unwrap();
    observe(BucketEvent::Receiving {
        received: 1,
        total: 1,
        bytes: 4096,
    });
    let mut gauge_column = None;
    let completed = success_line(
        Palette { colors: false },
        RowLayout::new(6, 80),
        "extras",
        "",
        Some("2.55 MiB"),
        Some(Instant::now()),
    );
    for (count, expected_width) in [(0, 28), (539, 27), (2643, 26)] {
        observe(BucketEvent::Checkout {
            completed: count,
            total: 2643,
        });
        let message = rows(&progress).bucket["extras"].bar.message();
        let column = console::measure_text_width(&message[..message.find(['━', '╸']).unwrap()]);
        assert_eq!(*gauge_column.get_or_insert(column), column, "{message}");
        assert_eq!(
            message
                .chars()
                .filter(|character| matches!(character, '━' | '╸'))
                .count(),
            expected_width,
            "{message}"
        );
        assert_eq!(
            console::measure_text_width(&message) + 4,
            console::measure_text_width(&completed),
            "{message}"
        );
        assert!(
            message.contains(&format!("checkout {count}/2643")),
            "{message}"
        );
        if count == 2643 {
            assert!(!message.contains('╸'), "{message}");
        }
    }
    observe(BucketEvent::Checkout {
        completed: usize::MAX / 2,
        total: usize::MAX,
    });
    let message = rows(&progress).bucket["extras"].bar.message();
    assert_eq!(
        message
            .chars()
            .filter(|character| matches!(character, '━' | '╸'))
            .count(),
        20,
        "{message}"
    );
    assert!(
        message.contains(&format!("checkout {}/{}", usize::MAX / 2, usize::MAX)),
        "{message}"
    );
    progress.finish_bucket("extras", true);
}

/// Neither wide Unicode identities nor long failure details are truncated to fit a row.
#[test]
fn compact_rows_preserve_unicode_and_move_long_details_below_the_label() {
    let palette = Palette { colors: false };
    let name = "工具-alpha";
    let version = "构建版2026";
    let reason = "connection refused by remote host";
    let message = failure_line(
        palette,
        RowLayout::new(label_width(name, version), 40),
        name,
        version,
        Some(reason),
    );
    let lines: Vec<_> = message.lines().collect();
    assert_eq!(lines.len(), 2, "{message}");
    assert_eq!(lines[0], format!("  ✘ {name} {version}"));
    assert_eq!(lines[1], format!("    {reason}"));
    assert!(
        lines
            .iter()
            .all(|line| console::measure_text_width(line) <= 40)
    );
}

/// Successful scripts with no captured content do not leave an empty output heading.
#[test]
fn empty_script_output_adds_no_block_or_blank_lines() {
    let (progress, term) = progress();
    let session = progress.session();
    progress.process_output(&dokan_core::ProcessOutput::default(), true);
    assert!(term.contents().is_empty());
    drop(session);
    assert!(term.contents().is_empty());
}

/// Typed install errors follow the failed row and retain the original operand once.
#[test]
fn borrowed_failure_report_uses_operand_and_commits_once() {
    let (progress, term) = progress();
    let session = progress.session();
    let manifest = Path::new("private/bucket/app.json");
    progress.register_operand(manifest, "main/app");
    let observe = progress.package_observer().unwrap();
    observe(InstallPackageEvent::Installing { name: "app" });
    let result = Err(dokan_core::InstallError::Unsupported {
        reason: "fixture blocker",
    });
    observe(InstallPackageEvent::Report {
        manifest,
        result: &result,
    });
    assert!(progress.was_reported(manifest));
    observe(InstallPackageEvent::Failed {
        name: "app",
        reason: None,
    });
    session.finish_with(Outcome::Failed(BatchAction::Install));
    let text = term.contents();
    assert_eq!(text.matches("fixture blocker").count(), 1, "{text}");
    assert!(text.contains("  │ error: main/app:"), "{text}");
    assert!(!text.contains("private/bucket"), "{text}");
    assert!(
        text.find("✘ app").unwrap() < text.find("fixture blocker").unwrap(),
        "{text}"
    );
    assert!(!text.contains("Done in"), "{text}");
}

/// A cancelled package report keeps a bare row and leaves the run-wide line to the CLI.
#[test]
fn cancelled_package_report_commits_a_row_without_repeating_the_reason() {
    let (progress, term) = progress();
    let session = progress.session();
    let manifest = Path::new("private/bucket/app.json");
    progress.register_operand(manifest, "main/app");
    let observe = progress.package_observer().unwrap();
    observe(InstallPackageEvent::Installing { name: "app" });
    let result = Err(dokan_core::InstallError::Download {
        artifact: 0,
        source: dokan_core::DownloadError::Cancelled,
    });
    observe(InstallPackageEvent::Report {
        manifest,
        result: &result,
    });
    session.finish_with(Outcome::Update {
        updated: 0,
        installed: 0,
        failed: 1,
        buckets_failed: 0,
    });
    let text = term.contents();
    assert!(text.contains("✘ app"), "{text}");
    assert!(text.contains("cancelled"), "{text}");
    assert!(!text.contains("error:"), "{text}");
    assert!(text.contains("Failed to update 1 package"), "{text}");
}

/// Typed package errors omit redundant bare names while retaining qualified source operands.
#[test]
fn installation_errors_keep_source_context_without_repeating_bare_names() {
    for (operand, expected) in [
        ("bat", "error: 'bat' is already installed"),
        ("BAT", "error: 'bat' is already installed"),
        ("main/bat", "error: main/bat: 'bat' is already installed"),
        (
            r".\recipes\bat.json",
            r"error: .\recipes\bat.json: 'bat' is already installed",
        ),
    ] {
        let (progress, term) = progress();
        let session = progress.session();
        let manifest = Path::new("private/bucket/bat.json");
        progress.register_operand(manifest, operand);
        let result = Err(dokan_core::InstallError::State(
            dokan_core::StateError::AlreadyInstalled { name: "bat".into() },
        ));
        progress.package_observer().unwrap()(InstallPackageEvent::Report {
            manifest,
            result: &result,
        });
        session.finish_with(Outcome::Failed(BatchAction::Install));
        let text = term.contents();
        assert!(text.contains(&format!("  │ {expected}")), "{text}");
        assert_eq!(text.matches("already installed").count(), 1, "{text}");
        assert!(!text.contains("private/bucket"), "{text}");
    }
}

/// Preflight install failures still get a committed cross row before their diagnostic.
#[test]
fn preflight_install_failure_has_a_progress_row() {
    let (progress, term) = progress();
    let session = progress.session();
    progress.step(1, 1, "Preparing packages");
    progress.register_suggestion("bat", "feature: helper");
    progress.failed_install("bat", "error: bat: 'bat' is already installed");
    session.finish_with(Outcome::Install {
        installed: 0,
        reused: 0,
        failed: 1,
    });

    let text = term.contents();
    let preparing = text.find("[1/1] Preparing packages").unwrap();
    let row = text.find("✘ bat").unwrap();
    let detail = text.find("error: bat: 'bat' is already installed").unwrap();
    assert!(preparing < row && row < detail, "{text}");
    assert!(!text.contains("suggest:"), "{text}");
    assert!(text.contains("Failed to install 1 package in "), "{text}");
}

/// Suggestion labels use the required lowercase spelling.
#[test]
fn suggestion_label_is_lowercase() {
    let (progress, term) = progress();
    let session = progress.session();
    progress.suggestion("feature: helper");
    session.finish_with(Outcome::Sources);

    assert!(term.contents().contains("suggest: feature: helper"));
}

/// Reporting failures do not stop subsequent work or produce a successful summary.
#[test]
fn output_failure_is_retained_until_mutations_finish() {
    struct BrokenOutput;
    impl Write for BrokenOutput {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let (progress, term) = progress();
    progress.inner.output.lock().unwrap().writer = Some(Box::new(BrokenOutput));
    let session = progress.session();
    let observe = progress.package_observer().unwrap();
    observe(InstallPackageEvent::Removing { name: "first" });
    let mut output = dokan_core::ProcessOutput::default();
    output.stdout.tail = b"fixture output".to_vec();
    let result = Ok(Some(output));
    observe(InstallPackageEvent::RemovalReport {
        name: "first",
        result: &result,
    });
    observe(InstallPackageEvent::Removed { name: "first" });
    observe(InstallPackageEvent::Removing { name: "second" });
    observe(InstallPackageEvent::Removed { name: "second" });
    session.finish_with(Outcome::Batch {
        action: BatchAction::Remove,
        succeeded: 2,
        failed: 0,
    });
    let text = term.contents();
    assert!(text.contains("✔ second"), "{text}");
    assert!(!text.contains("Done in"), "{text}");
    assert!(!text.contains("Removed 2 packages in "), "{text}");
    assert_eq!(
        progress.take_output_error().unwrap().kind(),
        io::ErrorKind::BrokenPipe
    );
}

/// Failed workers retain their available diagnostics beneath the package failure row.
#[cfg(windows)]
#[test]
fn failed_script_output_is_written_once_after_the_cross() {
    for (removal, worker_failed) in [(false, false), (false, true), (true, false), (true, true)] {
        let (progress, term) = progress();
        let session = progress.session();
        let observe = progress.package_observer().unwrap();
        let manifest = Path::new("private/bucket/broken.json");
        progress.register_operand(manifest, "main/broken");
        if removal {
            observe(InstallPackageEvent::Removing { name: "broken" });
        } else {
            observe(InstallPackageEvent::Installing { name: "broken" });
        }
        let mut output = dokan_core::ProcessOutput::default();
        output.stdout.tail = b"last recipe output\n".to_vec();
        output.stdout.bytes_read = output.stdout.tail.len() as u64;
        let mut error =
            dokan_core::PowerShellSessionError::from(dokan_core::SessionFailure::Cancelled);
        if worker_failed {
            error.worker_error = Some(Box::new(dokan_core::PowerShellError::Process(
                dokan_core::ProcessError {
                    failure: dokan_core::ProcessFailure::Cancelled,
                    output: Box::new(output),
                    cleanup_failures: Vec::new(),
                },
            )));
        } else {
            error.output = Some(Box::new(output));
        }
        let error = dokan_core::InstallError::PowerShell(Box::new(error));
        if removal {
            let result = Err(error);
            observe(InstallPackageEvent::RemovalReport {
                name: "broken",
                result: &result,
            });
        } else {
            let result = Err(error);
            observe(InstallPackageEvent::Report {
                manifest,
                result: &result,
            });
        }
        observe(InstallPackageEvent::Failed {
            name: "broken",
            reason: None,
        });
        session.finish_with(Outcome::Failed(if removal {
            BatchAction::Remove
        } else {
            BatchAction::Install
        }));
        let text = term.contents();
        assert_eq!(text.matches("last recipe output").count(), 1, "{text}");
        assert_eq!(text.matches("✘ broken").count(), 1, "{text}");
        assert!(text.contains("  │ last recipe output"), "{text}");
        assert!(!text.contains("script output:"), "{text}");
        assert!(
            text.find("✘ broken").unwrap() < text.find("last recipe output").unwrap(),
            "{text}"
        );
        assert!(!text.contains("Done in"), "{text}");
    }
}

/// Both command families reserve identical label and gauge columns, including wide text.
#[test]
fn bucket_and_package_columns_share_minimum_and_unicode_width_rules() {
    let palette = Palette { colors: false };
    let short = label_with(palette, "main", "", 0);
    let package = label_with(palette, "bat", "0.26.1", 0);
    assert_eq!(console::measure_text_width(&short), LABEL_WIDTH);
    assert_eq!(console::measure_text_width(&package), LABEL_WIDTH);
    let name = "a-very-long-package-name";
    let version = "构建版2026";
    let width = label_width(name, version);
    let label = label_with(palette, name, version, width);
    assert!(width > LABEL_WIDTH);
    assert_eq!(console::measure_text_width(&label), width);
    let layout = RowLayout::new(width, 120);
    let bucket = active_line(palette, layout, "main", "", 1, Some(2));
    let package = active_line(palette, layout, name, version, 1, Some(2));
    let gauge_column = |line: &str| console::measure_text_width(&line[..line.find('━').unwrap()]);
    assert_eq!(gauge_column(&bucket), gauge_column(&package));
    assert_eq!(gauge_column(&package), width + 1);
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
    session.finish_with(Outcome::Batch {
        action: BatchAction::Install,
        succeeded: 0,
        failed: 1,
    });
    let text = term.contents();
    assert!(text.contains("Failed to install 1 package in "), "{text}");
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
    session.finish_with(Outcome::Batch {
        action: BatchAction::Install,
        succeeded: 1,
        failed: 0,
    });
    let text = term.contents();
    assert!(text.contains("Installed 1 package in "), "{text}");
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
    session.finish_with(Outcome::Batch {
        action: BatchAction::Install,
        succeeded: 1,
        failed: 1,
    });
    let text = term.contents();
    assert!(text.contains("cached 2"), "{text}");
    assert!(text.contains("hash mismatch"), "{text}");
    assert!(text.contains("Installed 1 of 2 packages in "), "{text}");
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
        "Installed 1 of 2 packages in ",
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
        || 80,
    )
    .unwrap();
    progress.inner.output.lock().unwrap().writer = Some(Box::new(TerminalWriter(term.clone())));
    let session = progress.session();
    let mut output = dokan_core::ProcessOutput::default();
    output.stdout.tail = b"configured\n".to_vec();
    progress.process_output(&output, true);
    session.finish_with(Outcome::Batch {
        action: BatchAction::Install,
        succeeded: 1,
        failed: 0,
    });
    let formatted = String::from_utf8(term.contents_formatted()).unwrap();
    assert!(formatted.contains("[32m"), "{formatted:?}");
    assert!(formatted.contains("Installed 1 package"), "{formatted:?}");
    assert!(formatted.contains("[2m"), "{formatted:?}");
    assert!(!formatted.contains("script output:"), "{formatted:?}");
    assert!(formatted.contains("configured"), "{formatted:?}");
}
