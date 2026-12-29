use std::io::Write;

use dokan_core::{BucketEvent, InstallPackageEvent, InstallPhase};
use indicatif::{InMemoryTerm, ProgressDrawTarget, TermLike};
use tracing_subscriber::{Layer, layer::SubscriberExt};

use super::{writer::LogWriter, *};

/// A result and its diagnostic stay adjacent while other work continues.
#[test]
fn live_results_append_while_other_rows_keep_updating() {
    for width in [40, 120] {
        let (progress, term) = progress_with_size(40, width);
        let session = progress.session();
        progress.heading("Syncing buckets");
        progress.live_start(0, "main", "connecting");
        progress.live_start(1, "extras", "connecting");
        progress.live_update(0, "receiving 2/8", Some((2, 8)));
        let main = rows(&progress).live[&live::LiveId::Batch(0)].bar.clone();
        main.force_draw();
        assert!(term.contents().contains("receiving 2/8"));
        assert_eq!(main.message().contains('━'), width == 120);
        assert!(term.contents().contains("connecting"));
        progress.live_finish(1, "extras", Err(Some("error: extras: local changes")));
        let text = term.contents();
        assert!(
            text.lines()
                .zip(text.lines().skip(1))
                .any(|(row, detail)| row.contains("✘ extras")
                    && detail.contains("error: extras: local changes")),
            "{text}"
        );
        let mut writer = LogWriter::new(progress.inner.multi.clone(), TerminalWriter(term.clone()));
        writeln!(writer, "sync diagnostic").unwrap();
        writer.flush().unwrap();
        progress.live_update(0, "checking 4 entries", None);
        main.force_draw();
        assert!(term.contents().contains("checking 4 entries"));
        assert!(!main.message().contains('━'));
        progress.live_finish(0, "main", Ok(()));
        progress.heading("Updating search index");
        progress.live_start(0, "main", "indexing");
        progress.live_remove(0);
        progress.live_start(0, "abandoned", "connecting");
        drop(session);
        let text = term.contents();
        assert!(!text.contains("abandoned"), "{text}");
        assert!(!text.contains("indexing"), "{text}");
        let mut previous = 0;
        for marker in [
            "Syncing buckets",
            "sync diagnostic",
            "✔ main",
            "✘ extras",
            "error: extras: local changes",
            "Updating search index",
        ] {
            assert_eq!(text.matches(marker).count(), 1, "{text}");
            let position = text[previous..]
                .find(marker)
                .unwrap_or_else(|| panic!("missing {marker}: {text}"));
            previous += position + marker.len();
        }
    }
}

/// Bucket batch rows align gauges and status edges onto the shared committed rail.
#[test]
fn batch_live_rows_use_a_fixed_gauge_and_status_column() {
    for (width, has_gauge) in [(35, false), (120, true)] {
        let (progress, _) = progress_with_size(40, width);
        progress.register_bucket_labels(["main", "nerd-fonts", "extras"]);
        progress.live_start(0, "main", "connecting");
        progress.live_start(1, "nerd-fonts", "connecting");
        progress.live_start(2, "extras", "connecting");
        progress.live_update(0, "receiving 940/940", Some((940, 940)));
        progress.live_update(2, "receiving 1509/1509", Some((1509, 1509)));

        let rows = rows(&progress);
        assert_eq!(rows.max_label, 0);
        assert_eq!(rows.bucket_max_label, 10);
        let messages = [0, 1, 2].map(|id| {
            rows.live[&live::LiveId::Batch(id)]
                .bar
                .message()
                .to_string()
        });
        let track_lengths = messages.each_ref().map(|message| {
            message
                .chars()
                .filter(|character| matches!(character, '━' | '╸'))
                .count()
        });
        if has_gauge {
            let status_col_in_msg =
                columns::COMMITTED_WIDTH - columns::STATUS_WIDTH - columns::INDENT;
            let expected_bar = status_col_in_msg - (12 + 2 + 2);
            assert_eq!(
                track_lengths,
                [expected_bar, 0, expected_bar],
                "{messages:?}"
            );
            let track_columns = [messages[0].as_str(), messages[2].as_str()].map(|message| {
                let track = message.find('━').unwrap();
                console::measure_text_width(&message[..track])
            });
            assert_eq!(track_columns, [14, 14], "{messages:?}");
            for (message, status) in
                messages
                    .iter()
                    .zip(["receiving 940/940", "connecting", "receiving 1509/1509"])
            {
                assert_eq!(
                    console::measure_text_width(&message[..message.find(status).unwrap()]),
                    status_col_in_msg,
                    "{message:?}"
                );
                assert!(
                    columns::INDENT + console::measure_text_width(message)
                        <= columns::COMMITTED_WIDTH,
                    "{message:?}"
                );
            }
            let layout = RowLayout::new(rows.bucket_max_label, usize::from(width));
            let completed = batch_success_line(
                Palette { colors: false },
                layout,
                layout.install_columns(rows.bucket_max_label, 0),
                "main",
                "",
                None,
                Some(Duration::from_millis(1200)),
            );
            assert_eq!(
                console::measure_text_width(&completed),
                columns::COMMITTED_WIDTH,
                "{completed:?}"
            );
        } else {
            assert_eq!(track_lengths, [0, 0, 0], "{messages:?}");
            assert!(messages[0].contains("receiving 940/940"));
            assert!(messages[1].contains("connecting"));
            assert!(messages[2].contains("receiving 1509/1509"));
            for message in &messages {
                assert!(
                    columns::INDENT + console::measure_text_width(message) <= usize::from(width),
                    "{message:?}"
                );
            }
        }
    }
}

/// Cancellation commits only started rows and does not add a completion footer.
#[test]
fn cancelled_rows_are_distinct_and_sessions_skip_the_footer() {
    let (progress, term) = progress();
    let session = progress.session();
    progress.heading("Syncing buckets");
    progress.live_start(0, "main", "connecting");
    progress.heading("Cancelling update");
    progress.live_mark_batches_cancelling();
    assert!(
        rows(&progress).live[&live::LiveId::Batch(0)]
            .bar
            .message()
            .contains("cancelling")
    );
    progress.live_cancelled(0);
    progress.live_cancelled(1);
    session.finish_cancelled();

    let text = term.contents();
    assert!(text.contains(":: Syncing buckets…"), "{text}");
    assert!(text.contains(":: Cancelling update…"), "{text}");
    assert!(text.contains("− main"), "{text}");
    assert!(text.contains("cancelled"), "{text}");
    assert!(!text.contains("extras"), "{text}");
    assert!(!text.contains("Updated"), "{text}");
}

/// Cancellation retains each interrupted fetch once and settles cache-only rows once.
#[test]
fn cancelled_fetch_rows_are_not_duplicated_by_package_settlement() {
    let (progress, term) = progress();
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "ant",
        version: "1.5.19",
        cached: 0,
        downloads: 1,
    });
    packages(InstallPackageEvent::Fetched {
        name: "bat-new",
        version: "0.27.0",
        cached: 0,
        downloads: 1,
    });
    packages(InstallPackageEvent::Fetched {
        name: "cached",
        version: "1.0",
        cached: 1,
        downloads: 0,
    });
    let observe = progress.observer().unwrap();
    let mut event = DownloadEvent {
        index: 0,
        filename: "ant.zip",
        package: Some("ant"),
        state: DownloadState::Started,
    };
    observe(event);
    progress.show_pending_fetches();
    progress.heading("Cancelling update");
    observe(send(&mut event, DownloadState::Cancelled));
    session.finish_cancelled();

    let text = term.contents();
    assert_eq!(text.matches("✘ ant").count(), 1, "{text}");
    assert_eq!(text.matches("✘ bat-new").count(), 1, "{text}");
    assert_eq!(text.matches("✔ cached").count(), 1, "{text}");
}

/// Errors remain in history when multiple bucket workers fail in sequence.
#[test]
fn multiple_live_failures_survive_later_phases() {
    let (progress, term) = progress();
    let session = progress.session();
    progress.heading("Syncing buckets");
    for (index, (name, reason)) in [
        (0, ("main", "error: main: local changes")),
        (1, ("extras", "error: extras: fetch failed")),
    ] {
        progress.live_start(index, name, "connecting");
        progress.live_finish(index, name, Err(Some(reason)));
    }
    progress.heading("Checking for updates");
    session.finish_with(Outcome::CheckUpdates {
        available: 0,
        unknown: 0,
        failed: 0,
        skipped: 5,
        buckets_failed: 2,
        buckets_outdated: 0,
    });

    let text = term.contents();
    for marker in [
        "✘ main",
        "error: main: local changes",
        "✘ extras",
        "error: extras: fetch failed",
        "Update check incomplete (2 buckets failed, 5 apps skipped)",
    ] {
        assert_eq!(text.matches(marker).count(), 1, "{text}");
    }
}

/// A clipped live display still commits every finalized heading and result to terminal history.
#[test]
fn live_rows_taller_than_the_viewport_preserve_all_final_rows() {
    let term = InMemoryTerm::new(40, 100);
    let progress = Progress::with_flags(
        {
            let term = term.clone();
            move || ProgressDrawTarget::term_like(Box::new(TestViewport(term.clone(), None)))
        },
        true,
        false,
        || (40, 100),
    )
    .unwrap();
    let session = progress.session();
    progress.heading("Syncing buckets");
    for index in 0..10 {
        let name = format!("bucket-{index}");
        progress.live_start(index, &name, "updating");
    }
    for index in (0..10).rev() {
        let name = format!("bucket-{index}");
        progress.live_finish(index, &name, Ok(()));
    }
    progress.heading("Checking for updates");
    session.finish_with(Outcome::Update {
        updated: 0,
        installed: 0,
        failed: 0,
        buckets_failed: 0,
    });
    let text = term.contents();
    assert_eq!(text.matches("Syncing buckets").count(), 1, "{text}");
    assert_eq!(text.matches("Checking for updates").count(), 1, "{text}");
    let mut previous = 0;
    for index in 0..10 {
        let marker = format!("✔ bucket-{index} ");
        assert_eq!(text.matches(&marker).count(), 1, "{text}");
        let position = text[previous..]
            .find(&marker)
            .unwrap_or_else(|| panic!("out of order {marker}: {text}"));
        previous += position + marker.len();
    }
}

/// A failed transcript write is retained until the command finishes.
#[test]
fn live_result_retains_a_transcript_write_failure() {
    let term = InMemoryTerm::new(20, 100);
    let progress = Progress::with_flags(
        {
            let term = term.clone();
            move || {
                ProgressDrawTarget::term_like(Box::new(TestViewport(
                    term.clone(),
                    Some("fixture detail"),
                )))
            }
        },
        true,
        false,
        || (40, 100),
    )
    .unwrap();
    let session = progress.session();
    progress.live_finish(0, "first", Err(Some("fixture detail")));
    progress.live_start(1, "second", "connecting");
    progress.live_finish(1, "second", Ok(()));
    session.finish_with(Outcome::Batch {
        action: BatchAction::UpdateBuckets,
        succeeded: 1,
        failed: 1,
    });
    assert_eq!(
        progress.take_output_error().unwrap().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert!(!term.contents().contains("Updated 1 of 2 buckets"));
}

/// A committed row keeps the time measured up to its own completion.
#[test]
fn live_results_keep_the_time_each_row_finished() {
    let (progress, term) = progress_with_size(40, 120);
    let session = progress.session();
    for (index, name) in ["early", "late"].into_iter().enumerate() {
        progress.live_start(index, name, "updating");
    }
    rows(&progress).live[&live::LiveId::Batch(0)]
        .bar
        .set_elapsed(Duration::from_secs(1));
    progress.live_finish(0, "early", Ok(()));
    let early = term.contents();
    let early = early.lines().find(|line| line.contains("✔ early")).unwrap();
    rows(&progress).live[&live::LiveId::Batch(1)]
        .bar
        .set_elapsed(Duration::from_secs(8));
    progress.live_finish(1, "late", Ok(()));
    session.finish_with(Outcome::Batch {
        action: BatchAction::UpdateBuckets,
        succeeded: 2,
        failed: 0,
    });
    let text = term.contents();
    assert!(text.lines().any(|line| line == early), "{text}");
    let late = text.lines().find(|line| line.contains("✔ late")).unwrap();
    assert_ne!(
        early.split_whitespace().last(),
        late.split_whitespace().last()
    );
}

/// A target cancelled before dispatch still receives one bare final row.
#[test]
fn cancelled_refresh_targets_still_commit_a_row() {
    let (progress, term) = progress_with_size(40, 120);
    let session = progress.session();
    progress.live_finish(0, "queued", Err(None));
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
        || (40, 120),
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
    assert!(text.contains("1 → 2"), "{text}");
    assert!(text.contains("updated"), "{text}");
    assert!(!text.contains("is unchanged"), "{text}");
    assert!(text.contains("blocked"), "{text}");
    assert!(text.contains("Updated 1 package (1 failed)"), "{text}");
    assert!(!text.contains("already installed"));
    assert!(Progress::quiet().unwrap().package_observer().is_none());
}

/// Script output and contextual diagnostics preserve long lines in narrow terminals.
#[test]
fn output_blocks_preserve_long_lines() {
    for (terminal, label) in [(80, 24), (100, 35), (30, 24)] {
        let term = InMemoryTerm::new(40, terminal as u16);
        let progress = Progress::with_flags(
            {
                let term = term.clone();
                move || ProgressDrawTarget::term_like(Box::new(term.clone()))
            },
            true,
            false,
            move || (40, terminal),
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
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("    │ "))
                .count(),
            4,
            "{text}"
        );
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
        ":: Connecting to bucket",
        ":: Cloning bucket",
        ":: Checking out bucket",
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
    assert!(text.contains(":: Connecting to bucket"), "{text}");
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
            ":: Cloning bucket",
        ),
        (
            BucketEvent::Indexing {
                indexed: 2,
                total: 5,
            },
            "indexing 2/5",
            ":: Cloning bucket",
        ),
        (
            BucketEvent::Deltas {
                resolved: 1,
                total: 3,
            },
            "deltas 1/3",
            ":: Cloning bucket",
        ),
        (
            BucketEvent::Checkout {
                completed: 0,
                total: 7,
            },
            "checkout 0/7",
            ":: Checking out bucket",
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
    let term = TestTerm::new(height, width);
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

/// Script output follows each terminal row and never reappears after the summary.
#[test]
fn per_package_output_stays_ordered_and_is_not_replayed() {
    let (progress, term) = progress();
    progress.set_verbose(true);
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
            rows(&progress).live[&live::LiveId::Named(name.to_owned())]
                .bar
                .message()
                .contains("pre_uninstall")
        );
        observe(InstallPackageEvent::Hook {
            name,
            phase: dokan_core::HookPhase::PreUninstall,
            running: false,
        });
        assert!(
            rows(&progress).live[&live::LiveId::Named(name.to_owned())]
                .bar
                .message()
                .contains("removing")
        );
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
    assert!(text.contains("    │ first stdout"), "{text}");
    assert!(text.contains("    │ second stderr"), "{text}");
    assert!(!text.contains("— script output"), "{text}");
    assert_eq!(
        text.matches("warning: script output was truncated").count(),
        2,
        "{text}"
    );
    assert!(!text.contains("Uninstalled"), "{text}");
}

/// All five mini-bars use a single space gap and keep the aggregate counter.
#[test]
fn split_download_draws_one_horizontal_bar_per_range_and_keeps_the_total() {
    for (width, shows_gauges) in [(120, true), (40, false)] {
        let (progress, _term) = progress_with_size(30, width);
        let observe = progress.observer().unwrap();
        let mut event = DownloadEvent {
            index: 0,
            filename: "archive.zip",
            package: None,
            state: DownloadState::Started,
        };
        observe(event);
        observe(send(
            &mut event,
            DownloadState::ReceivingSegments {
                segments: dokan_core::DownloadSegments::new(
                    &[4096, 0, 4096, 0, 4096]
                        .map(|bytes| dokan_core::DownloadSegment { bytes, total: 4096 }),
                )
                .unwrap(),
            },
        ));
        let message = rows(&progress).fetch["#0 archive.zip"].bar.message();
        assert!(!message.contains('│'), "{message}");
        assert!(message.contains("12.0/20.0 KiB"), "{message}");
        if shows_gauges {
            let cols = columns::Columns::compute(usize::from(width), "archive.zip".len());
            let gauge_start = message.find(['━', '╸']).unwrap();
            let gauge_end = message.find(" 60%").unwrap() - columns::DETAIL_GAP;
            let gauge = &message[gauge_start..gauge_end];
            let bars: Vec<_> = gauge.split(' ').collect();
            assert_eq!(bars.len(), 5, "{message}");
            assert_eq!(
                console::measure_text_width(gauge),
                cols.bar.unwrap(),
                "{message}"
            );
            assert!(
                bars[1].starts_with('╸') && bars[3].starts_with('╸'),
                "{message}"
            );
            assert!(!bars[0].contains('╸'), "{message}");
        } else {
            assert!(!message.contains('━'), "{message}");
        }
        observe(send(&mut event, DownloadState::Complete));
        assert!(!rows(&progress).finished[0].message().contains('━'));
    }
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

/// Width thresholds drop gauges before falling back to compact inline or wrapped status.
#[test]
fn row_layout_preserves_columns_at_terminal_width_boundaries() {
    let palette = Palette { colors: false };
    for (width, gauge_visible) in [(80, true), (66, true), (60, true), (50, true), (40, false)] {
        let layout = RowLayout::new(11, width);
        let active = layout.bucket_live_line(palette, "alpha", 11, Some((4, 8)), "receiving 4/8");
        let completed = batch_success_line(
            palette,
            layout,
            layout.install_columns(11, 0),
            "alpha",
            "",
            Some("cached"),
            Some(Duration::from_secs(2)),
        );
        assert!(!completed.contains(" · "), "width {width}: {completed:?}");
        if width >= 50 {
            assert_eq!(
                console::measure_text_width(&completed[..completed.find("cached").unwrap()]),
                width.saturating_sub(columns::STATUS_WIDTH),
                "width {width}: {completed:?}"
            );
            assert_eq!(
                console::measure_text_width(&completed[..completed.find("2.0s").unwrap() + 4]),
                width,
                "width {width}: {completed:?}"
            );
        }
        assert_eq!(
            active.contains('━'),
            gauge_visible,
            "width {width}: {active}"
        );
        assert!(
            console::measure_text_width(&completed) <= width,
            "width {width}: {completed}"
        );
        assert!(
            console::measure_text_width(&active) + 4 <= width,
            "width {width}: {active}"
        );
        if gauge_visible {
            let gauge_start = console::measure_text_width(&active[..active.find('━').unwrap()]);
            assert_eq!(gauge_start, 14, "width {width}: {active}");
            let status_pos =
                console::measure_text_width(&active[..active.find("receiving").unwrap()]);
            assert_eq!(
                columns::INDENT + status_pos,
                width.saturating_sub(columns::STATUS_WIDTH),
                "width {width}: {active}"
            );
            let unknown = layout.bucket_live_line(palette, "alpha", 11, None, "connecting");
            assert!(!unknown.contains('━'), "{unknown}");
            assert_eq!(
                columns::INDENT
                    + console::measure_text_width(&unknown[..unknown.find("connecting").unwrap()]),
                width.saturating_sub(columns::STATUS_WIDTH),
                "width {width}: {unknown}"
            );
        }
    }
}

/// Checkout counters keep a fixed gauge start and shrink cleanly for long counts inside the rail.
#[test]
fn active_checkout_reuses_elapsed_space_with_fixed_gauge_start() {
    let (progress, _term) = progress();
    let observe = progress.bucket_observer("extras").unwrap();
    observe(BucketEvent::Receiving {
        received: 1,
        total: 1,
        bytes: 4096,
    });
    let layout = RowLayout::new(6, 80);
    let completed = batch_success_line(
        Palette { colors: false },
        layout,
        layout.install_columns(6, 0),
        "extras",
        "",
        Some("2.55 MiB"),
        Some(Duration::ZERO),
    );
    assert_eq!(console::measure_text_width(&completed), 80);
    let mut gauge_column = None;
    for count in [0, 539, 2643] {
        observe(BucketEvent::Checkout {
            completed: count,
            total: 2643,
        });
        let message = rows(&progress).bucket["extras"].bar.message();
        let column = console::measure_text_width(&message[..message.find(['━', '╸']).unwrap()]);
        assert_eq!(*gauge_column.get_or_insert(column), column, "{message}");
        assert_eq!(column, 14, "{message}");
        assert!(
            columns::INDENT + console::measure_text_width(&message) <= 80,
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
    let layout = RowLayout::new(label_width(name, version), 40);
    let message = batch_failure_line(
        palette,
        layout,
        row_columns(layout, 0, 0, name, version),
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
    assert!(text.contains("    │ error: main/app:"), "{text}");
    assert!(!text.contains("private/bucket"), "{text}");
    assert!(
        text.find("✘ app").unwrap() < text.find("fixture blocker").unwrap(),
        "{text}"
    );
    assert!(!text.contains("Done in"), "{text}");
}

/// A failed install keeps its started hook visible as a failed child row.
#[test]
fn failed_install_hook_is_reported_under_its_package() {
    let (progress, term) = progress();
    let session = progress.session();
    let manifest = Path::new("app.json");
    let observe = progress.package_observer().unwrap();
    observe(InstallPackageEvent::Installing { name: "app" });
    observe(InstallPackageEvent::Hook {
        name: "app",
        phase: dokan_core::HookPhase::PreInstall,
        running: true,
    });
    observe(InstallPackageEvent::HookOutput {
        name: "app",
        phase: dokan_core::HookPhase::PreInstall,
        text: "hook text",
        truncated: false,
    });
    let result = Err(dokan_core::InstallError::Unsupported {
        reason: "hook failed",
    });
    observe(InstallPackageEvent::Report {
        manifest,
        result: &result,
    });
    session.finish_with(Outcome::Failed(BatchAction::Install));
    let text = term.contents();
    let package = text.find("✘ app").unwrap();
    let hook = text.find("✘ pre-install").unwrap();
    let output = text.find("hook text").unwrap();
    assert!(package < hook, "{text}");
    assert!(hook < output, "{text}");
    assert!(text.contains("    ✘ pre-install"), "{text}");
    assert!(text.contains("    │ hook text"), "{text}");
}

/// Hook results align their elapsed time with install rows when verbose mode is on.
#[test]
fn hook_rows_align_details_with_package_rows() {
    let (progress, term) = progress();
    progress.set_verbose(true);
    let session = progress.session();
    {
        let mut rows = progress.inner.rows.lock().unwrap();
        rows.name_max = 24;
        rows.version_max = 10;
    }
    progress.hook_report(
        vec![HookRow {
            phase: dokan_core::HookPhase::PreInstall,
            started: Instant::now(),
            elapsed: Some(Duration::from_millis(46)),
            succeeded: true,
            output: Vec::new(),
        }],
        true,
    );
    session.finish_with(Outcome::Sources);

    let text = term.contents();
    let hook = text
        .lines()
        .find(|line| line.contains("pre-install"))
        .unwrap();
    assert!(hook.contains("✔"), "{hook}");
    let layout = RowLayout::new(24, 80);
    let cols = layout.install_columns(24, 10);
    let package_line = format!(
        "  ✔ {}",
        layout.install_line(
            Palette { colors: false },
            cols,
            layout::InstallRow {
                name: "luarocks",
                version: "3.13.0",
                status: "installed",
                status_red: false,
                elapsed: Some(Duration::from_secs_f64(1.8)),
            },
        )
    );
    let hook_end = console::measure_text_width(&hook[..hook.find("46ms").unwrap() + 4]);
    let pkg_end =
        console::measure_text_width(&package_line[..package_line.find("1.8s").unwrap() + 4]);
    assert_eq!(hook_end, pkg_end, "{hook:?} vs {package_line:?}");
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
        assert!(text.contains(&format!("    │ {expected}")), "{text}");
        assert_eq!(text.matches("already installed").count(), 1, "{text}");
        assert!(!text.contains("private/bucket"), "{text}");
    }
}

/// Preflight install failures still get a committed cross row before their diagnostic.
#[test]
fn preflight_install_failure_has_a_progress_row() {
    let (progress, term) = progress();
    let session = progress.session();
    progress.heading("Preparing packages");
    progress.register_suggestion("bat", "feature: helper");
    progress.failed_install("bat", "error: bat: 'bat' is already installed");
    session.finish_with(Outcome::Install {
        installed: 0,
        reused: 0,
        failed: 1,
    });

    let text = term.contents();
    let preparing = text.find(":: Preparing packages").unwrap();
    let row = text.find("✘ bat").unwrap();
    let detail = text.find("error: bat: 'bat' is already installed").unwrap();
    assert!(preparing < row && row < detail, "{text}");
    assert!(!text.contains("suggest:"), "{text}");
    let summary = text.find("Failed to install 1 package in ").unwrap();
    assert!(!text[..summary].ends_with("\n\n"), "{text}");
}

/// Notes and deduplicated suggestions precede the summary heading and final outcome line.
#[test]
fn install_footer_orders_notes_and_suggestions_after_summary() {
    let (progress, term) = progress();
    let session = progress.session();
    {
        let mut rows = progress.inner.rows.lock().unwrap();
        rows.footer_notes
            .push(("luarocks".into(), "Add ~/.luarocks/bin to PATH".into()));
        rows.footer_suggestions.extend([
            ("luarocks".into(), "text editor: neovim".into()),
            (
                "lua-lsp".into(),
                "text editor: neovim; formatter: stylua".into(),
            ),
        ]);
    }
    session.finish_with(Outcome::Install {
        installed: 4,
        reused: 0,
        failed: 0,
    });
    let text = term.contents();
    let notes = text.find(":: Notes").unwrap();
    let suggestions = text.find(":: Suggestions").unwrap();
    let outcome = text.find("Installed 4 packages").unwrap();
    assert!(notes < suggestions && suggestions < outcome, "{text}");
    assert!(!text.contains(":: Summary"), "{text}");
    assert!(text.contains("  │ Add ~/.luarocks/bin to PATH"), "{text}");
    assert!(text.contains("\n\nInstalled 4 packages"), "{text}");
    assert!(
        text.contains("neovim  text editor (luarocks, lua-lsp)"),
        "{text}"
    );
    assert!(
        text.contains("Install with: dokan install neovim stylua"),
        "{text}"
    );
    assert_eq!(text.matches("neovim").count(), 2, "{text}");
}

/// Summary lists sorted failed and warned package names aligned after Notes.
#[test]
fn summary_block_lists_sorted_failed_and_warned_names_after_notes() {
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    let mut nu = fixture_installed("nu", "0.117.0");
    nu.notices.push("Cleanup deferred.".to_owned());
    nu.notes
        .push("Restart shell to reload completions.".to_owned());
    let nu_result: Result<_, dokan_core::InstallError> = Ok(nu);
    packages(InstallPackageEvent::Installing { name: "nu" });
    packages(InstallPackageEvent::Report {
        manifest: Path::new("nu.json"),
        result: &nu_result,
    });
    let fail_result: Result<dokan_core::InstalledPackage, dokan_core::InstallError> =
        Err(dokan_core::InstallError::Unsupported { reason: "failed" });
    packages(InstallPackageEvent::Installing { name: "opencode" });
    packages(InstallPackageEvent::Report {
        manifest: Path::new("opencode.json"),
        result: &fail_result,
    });
    session.finish_with(Outcome::Update {
        updated: 38,
        installed: 0,
        failed: 1,
        buckets_failed: 0,
    });
    let text = term.contents();
    let notes = text.find(":: Notes").unwrap();
    let summary = text.find(":: Summary").unwrap();
    let failed = text.find("✘ failed    opencode").unwrap();
    let warned = text.find("⚠ warnings  nu").unwrap();
    let outcome = text.find("Updated 38 packages (1 failed) in ").unwrap();
    assert!(
        notes < summary && summary < failed && failed < warned && warned < outcome,
        "{text}"
    );
    let failed_line = term_line(&text, "✘ failed");
    let warned_line = term_line(&text, "⚠ warnings");
    assert_eq!(
        console::measure_text_width(&failed_line[..failed_line.find("opencode").unwrap()]),
        14,
        "{failed_line:?}"
    );
    assert_eq!(
        console::measure_text_width(&warned_line[..warned_line.find("nu").unwrap()]),
        14,
        "{warned_line:?}"
    );
}

/// Committed rows across phases share an 80-column right rail and 4-space gutters.
#[test]
fn committed_phases_share_right_rail_and_unified_gutters() {
    let (progress, term) = progress_with_size(40, 120);
    let session = progress.session();
    progress.register_bucket_labels(["main", "nerd-fonts"]);
    progress.heading("Syncing buckets");
    progress.live_start(0, "main", "updating");
    rows(&progress).live[&live::LiveId::Batch(0)]
        .bar
        .set_elapsed(Duration::from_millis(700));
    progress.live_finish(0, "main", Ok(()));
    progress.live_start(1, "nerd-fonts", "updating");
    rows(&progress).live[&live::LiveId::Batch(1)]
        .bar
        .set_elapsed(Duration::from_millis(1100));
    progress.live_finish(1, "nerd-fonts", Ok(()));

    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    let phase = progress.phase_observer().unwrap();
    phase(InstallPhase::Fetching);
    for name in ["bun", "clink"] {
        packages(InstallPackageEvent::Fetched {
            name,
            version: if name == "bun" { "1.5.0" } else { "1.9.38" },
            cached: 0,
            downloads: 1,
        });
    }
    for (index, name) in ["bun", "clink"].into_iter().enumerate() {
        observe(DownloadEvent {
            index,
            filename: "pkg.zip",
            package: Some(name),
            state: DownloadState::Started,
        });
        observe(DownloadEvent {
            index,
            filename: "pkg.zip",
            package: Some(name),
            state: DownloadState::Receiving {
                bytes: 1024 * 1024,
                total: Some(1024 * 1024),
            },
        });
        observe(DownloadEvent {
            index,
            filename: "pkg.zip",
            package: Some(name),
            state: DownloadState::Complete,
        });
    }

    phase(InstallPhase::Installing);
    packages(InstallPackageEvent::Updating {
        name: "bun",
        previous: "1.5.0",
        version: "1.5.0",
    });
    packages(InstallPackageEvent::Hook {
        name: "bun",
        phase: dokan_core::HookPhase::PostInstall,
        running: true,
    });
    packages(InstallPackageEvent::HookOutput {
        name: "bun",
        phase: dokan_core::HookPhase::PostInstall,
        text: "hook detail",
        truncated: false,
    });
    packages(InstallPackageEvent::Hook {
        name: "bun",
        phase: dokan_core::HookPhase::PostInstall,
        running: false,
    });
    let mut bun_pkg = fixture_installed("bun", "1.5.0");
    bun_pkg
        .notes
        .push("Use versions/bun1.3 for Zig.".to_owned());
    let bun_res: Result<_, dokan_core::InstallError> = Ok(bun_pkg);
    packages(InstallPackageEvent::Report {
        manifest: Path::new("bun.json"),
        result: &bun_res,
    });
    packages(InstallPackageEvent::Updating {
        name: "clink",
        previous: "1.9.38",
        version: "1.9.38",
    });
    packages(InstallPackageEvent::Installed { name: "clink" });
    session.finish_with(Outcome::Update {
        updated: 2,
        installed: 0,
        failed: 0,
        buckets_failed: 0,
    });

    let text = term.contents();
    for marker in [
        "✔ main",
        "✔ nerd-fonts",
        "✔ 2 packages · 2.00 MiB",
        "✔ bun",
        "✔ clink",
    ] {
        let line = term_line(&text, marker);
        assert_eq!(
            console::measure_text_width(line),
            columns::COMMITTED_WIDTH,
            "rail mismatch for {marker}: {line:?}"
        );
    }
    assert!(!text.contains("hook detail"), "{text}");
    assert!(text.contains("  │ Use versions/bun1.3 for Zig."), "{text}");
    assert!(!text.contains(":: Summary"), "{text}");
    assert!(text.contains("\n\nUpdated 2 packages in "), "{text}");

    let (single, single_term) = progress_with_size(24, 120);
    let session = single.session();
    single.package_observer().unwrap()(InstallPackageEvent::Fetched {
        name: "bun",
        version: "1.5.0",
        cached: 0,
        downloads: 1,
    });
    let observe = single.observer().unwrap();
    observe(DownloadEvent {
        index: 0,
        filename: "bun.zip",
        package: Some("bun"),
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "bun.zip",
        package: Some("bun"),
        state: DownloadState::Receiving {
            bytes: 2048,
            total: Some(2048),
        },
    });
    observe(DownloadEvent {
        index: 0,
        filename: "bun.zip",
        package: Some("bun"),
        state: DownloadState::Complete,
    });
    drop(session);
    let single_text = single_term.contents();
    let bun_fetch = term_line(&single_text, "✔ bun");
    assert!(bun_fetch.contains("1.5.0"), "{bun_fetch:?}");
    assert!(bun_fetch.contains("2.00 KiB"), "{bun_fetch:?}");
    assert!(!bun_fetch.contains(" · "), "{bun_fetch:?}");
    assert_eq!(
        console::measure_text_width(bun_fetch),
        columns::COMMITTED_WIDTH,
        "single fetch rail mismatch: {bun_fetch:?}"
    );
}

/// Clean run without notes, suggestions, failures or warnings omits the Summary heading.
#[test]
fn clean_run_without_notes_omits_summary_heading() {
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    session.finish_with(Outcome::Install {
        installed: 2,
        reused: 0,
        failed: 0,
    });
    let text = term.contents();
    assert!(text.starts_with("Installed 2 packages in "), "{text:?}");
    assert!(!text.contains(":: Summary"), "{text:?}");
}

/// Long summary name lists sort alphabetically and wrap aligned under the first name.
#[test]
fn summary_wraps_long_name_lists_aligned_under_first_name() {
    let (progress, term) = progress_with_size(24, 50);
    let session = progress.session();
    let names = [
        "zeta", "alpha", "epsilon", "delta", "gamma", "beta", "eta", "theta",
    ];
    {
        let mut rows = progress.inner.rows.lock().unwrap();
        for name in names {
            rows.record_failed(name);
        }
    }
    session.finish_with(Outcome::Batch {
        action: BatchAction::Install,
        succeeded: 0,
        failed: names.len(),
    });
    let text = term.contents();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.contains("✘ failed"))
        .unwrap();
    let end = lines
        .iter()
        .position(|line| line.contains("Failed to install"))
        .unwrap();
    assert!(end - start >= 2, "{text}");
    let joined: Vec<&str> = lines[start..end]
        .iter()
        .flat_map(|line| {
            assert!(
                console::measure_text_width(line) <= 50,
                "overflow: {line:?}"
            );
            let body = if line.contains("✘ failed") {
                &line[line.find("alpha").unwrap()..]
            } else {
                assert!(line.starts_with(&" ".repeat(14)), "{line:?}");
                line.trim_start()
            };
            body.split(", ").filter(|item| !item.is_empty())
        })
        .collect();
    assert_eq!(
        joined,
        vec![
            "alpha", "beta", "delta", "epsilon", "eta", "gamma", "theta", "zeta"
        ],
        "{text}"
    );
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
    progress.set_verbose(true);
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
        assert!(text.contains("    │ last recipe output"), "{text}");
        assert!(!text.contains("script output:"), "{text}");
        assert!(
            text.find("✘ broken").unwrap() < text.find("last recipe output").unwrap(),
            "{text}"
        );
        assert!(!text.contains("Done in"), "{text}");
    }
}

/// Both live bucket rows and committed rows handle wide Unicode identities safely.
#[test]
fn bucket_and_package_columns_share_minimum_and_unicode_width_rules() {
    let palette = Palette { colors: false };
    let name = "a-very-long-package-name";
    let version = "构建版2026";
    let width = label_width(name, version);
    let label = batch_label(palette, name, version, width);
    assert_eq!(console::measure_text_width(&label), width);
    let layout = RowLayout::new(width, 120);
    let bucket = layout.bucket_live_line(palette, "main", 12, Some((1, 2)), "receiving 1/2");
    let package = layout.batch_line(palette, name, version, width, Some((1, 2)), "50%");
    let gauge_column = |line: &str| console::measure_text_width(&line[..line.find('━').unwrap()]);
    assert_eq!(gauge_column(&bucket), 14);
    assert_eq!(gauge_column(&package), width + columns::LABEL_GAP);
}

/// Package batch details keep the same fixed column across fetch and install rows.
#[test]
fn package_batch_detail_column_stays_aligned() {
    let palette = Palette { colors: false };
    let layout = RowLayout::new(24, 120);
    let fetched = layout.batch_line(palette, "bat", "0.26.1", 24, None, "3.45 MiB");
    let installing = layout.batch_line(palette, "bat", "0.26.1 -> 0.26.1", 24, None, "1.2s");
    let detail_column =
        |line: &str, detail: &str| console::measure_text_width(&line[..line.find(detail).unwrap()]);
    let cols = columns::Columns::compute(120, 24);
    let expected = cols.label + columns::LABEL_GAP + cols.bar.unwrap() + columns::DETAIL_GAP;
    assert_eq!(detail_column(&fetched, "3.45 MiB"), expected, "{fetched:?}");
    assert_eq!(
        detail_column(&installing, "1.2s"),
        expected,
        "{installing:?}"
    );
}

/// Update version transitions align their action column with other install rows.
#[test]
fn update_transition_keeps_the_shared_detail_column() {
    let (progress, term) = progress();
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "tiny",
        version: "2.0",
        cached: 1,
        downloads: 0,
    });
    progress.phase_observer().unwrap()(InstallPhase::Installing);
    packages(InstallPackageEvent::Updating {
        name: "tiny",
        previous: "1.0.0",
        version: "2.0",
    });
    let updating_line = rows(&progress).live[&live::LiveId::Named("tiny".to_owned())]
        .bar
        .message();
    assert!(updating_line.contains("1.0.0 → 2.0"), "{updating_line:?}");
    assert!(updating_line.contains("updating"), "{updating_line:?}");
    packages(InstallPackageEvent::Installing { name: "other" });
    let installing_line = rows(&progress).live[&live::LiveId::Named("other".to_owned())]
        .bar
        .message();
    let update_col =
        console::measure_text_width(&updating_line[..updating_line.find("updating").unwrap()]);
    let install_col = console::measure_text_width(
        &installing_line[..installing_line.find("installing").unwrap()],
    );
    assert_eq!(
        update_col, install_col,
        "{updating_line:?} vs {installing_line:?}"
    );
    packages(InstallPackageEvent::Installed { name: "tiny" });
    let completed = term.contents();
    assert!(completed.contains("1.0.0 → 2.0"), "{completed}");
    assert!(completed.contains("updated"), "{completed}");
    drop(session);
}

/// Batch rows align gauges across short, medium and overflowing labels at wide and narrow widths.
#[test]
fn adaptive_batch_rows_align_gauges_and_wrap_long_labels() {
    let entries = [
        ("bat", "0.27.0"),
        ("vcredist2022", "14.44.35211"),
        ("extremely-long-package-name-for-overflow-test", "1.0.0"),
    ];
    for width in [60u16, 100, 160] {
        let (progress, term) = progress_with_size(30, width);
        let session = progress.session();
        let packages = progress.package_observer().unwrap();
        let observe = progress.observer().unwrap();
        for (name, version) in entries {
            packages(InstallPackageEvent::Fetched {
                name,
                version,
                cached: 0,
                downloads: 1,
            });
        }
        for (index, (name, _)) in entries.iter().enumerate() {
            let mut event = DownloadEvent {
                index,
                filename: "pkg.zip",
                package: Some(name),
                state: DownloadState::Started,
            };
            observe(event);
            observe(send(
                &mut event,
                DownloadState::Receiving {
                    bytes: 5120,
                    total: Some(10240),
                },
            ));
        }
        let max_label = rows(&progress).max_label;
        let cols = columns::Columns::compute(usize::from(width), max_label);
        let expected_gauge = cols.label + columns::LABEL_GAP;
        let mut messages = Vec::new();
        for (name, _) in entries {
            let bar = rows(&progress).fetch[name].bar.clone();
            bar.force_draw();
            messages.push(bar.message().to_string());
        }
        for (index, message) in messages.iter().enumerate() {
            let (gauge_line, gauge_offset) = if index == 2 {
                let mut lines = message.lines();
                let first = lines.next().unwrap();
                assert!(
                    first.contains(entries[2].0),
                    "width={width} missing name: {message:?}"
                );
                let second = lines.next().unwrap();
                assert!(
                    second.starts_with("    "),
                    "width={width} missing continuation indent: {message:?}"
                );
                (second, 4)
            } else {
                (message.as_str(), 0)
            };
            if cols.bar.is_some() {
                let pos = gauge_line.find(['━', '╸']).unwrap_or_else(|| {
                    panic!("width={width} missing gauge: {message:?}");
                });
                let col = console::measure_text_width(&gauge_line[gauge_offset..pos]);
                assert_eq!(col, expected_gauge, "width={width} {message:?}");
            }
        }
        let rendered = term.contents();
        for (index, line) in rendered.lines().enumerate() {
            // Unbroken overflowing package names are never truncated and may exceed narrow widths.
            if line.contains(entries[2].0) {
                continue;
            }
            assert!(
                console::measure_text_width(line) <= usize::from(width).min(columns::MAX_CONTENT),
                "width={width} line {index} overflowed: {line:?}"
            );
        }
        drop(session);
    }
}

/// Active fetch rows show percentage and amounts per tier without premature speed text.
#[test]
fn active_fetch_rows_show_percentage_and_reserve_speed_columns() {
    let (name, version) = ("my-longish-pkg", "1.0.0");
    for width in [160u16, 100, 60, 40] {
        let (progress, term) = progress_with_size(20, width);
        let session = progress.session();
        progress.package_observer().unwrap()(InstallPackageEvent::Fetched {
            name,
            version,
            cached: 0,
            downloads: 1,
        });
        let observe = progress.observer().unwrap();
        let mut event = DownloadEvent {
            index: 0,
            filename: "pkg.zip",
            package: Some(name),
            state: DownloadState::Started,
        };
        observe(event);
        observe(send(
            &mut event,
            DownloadState::Receiving {
                bytes: 5120,
                total: Some(10240),
            },
        ));
        let bar = rows(&progress).fetch[name].bar.clone();
        bar.force_draw();
        let message = bar.message().to_string();
        let cols = columns::Columns::compute(usize::from(width), label_width(name, version));
        assert!(message.contains("50%"), "width={width} {message:?}");
        if cols.stats == columns::Stats::Received {
            assert!(message.contains("5.0 KiB"), "width={width} {message:?}");
            assert!(
                !message.contains("5.0/10.0 KiB"),
                "width={width} {message:?}"
            );
        } else {
            assert!(
                message.contains("5.0/10.0 KiB"),
                "width={width} {message:?}"
            );
        }
        assert!(!message.contains("/s"), "width={width} {message:?}");
        for line in term.contents().lines() {
            assert!(
                console::measure_text_width(line) <= usize::from(width).min(columns::MAX_CONTENT),
                "width={width} overflow: {line:?}"
            );
        }
        drop(session);
    }
}

/// Parallel rates add together while the slowest remaining transfer determines the ETA.
#[test]
fn dashboard_combines_rates_and_waits_for_known_sizes() {
    let mut dashboard = packages::Dashboard {
        total: 3,
        ..Default::default()
    };
    let transfers = [
        rate::Transfer {
            bytes: 1024,
            total: Some(1024 * 101),
            rate: Some(1024.0),
        },
        rate::Transfer {
            bytes: 1024 * 9,
            total: Some(1024 * 11),
            rate: Some(2048.0),
        },
    ];
    let (queued, eta) = dashboard.aggregate(transfers.into_iter());
    assert_eq!((queued.total, eta), (None, None));
    dashboard.completed = 1;
    dashboard.completed_bytes = 1024 * 8;
    let (combined, eta) = dashboard.aggregate(transfers.into_iter());
    assert_eq!(combined.bytes, 1024 * 18);
    assert_eq!(combined.total, Some(1024 * 120));
    assert_eq!(combined.rate, Some(3072.0));
    assert_eq!(eta, Some(Duration::from_secs(100)));
}

/// Keep hidden and finished downloads in the byte totals without double counting them.
#[test]
fn dashboard_total_tracks_bytes_across_promotion() {
    let (progress, term) = progress_with_size(8, 120);
    let _session = progress.session();
    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    for name in ["small", "large"] {
        packages(InstallPackageEvent::Fetched {
            name,
            version: "1",
            cached: 0,
            downloads: 1,
        });
    }
    let event = |index, state| DownloadEvent {
        index,
        filename: "pkg.zip",
        package: Some(["small", "large"][index]),
        state,
    };
    for index in 0..2 {
        observe(event(index, DownloadState::Started));
        observe(event(
            index,
            DownloadState::Receiving {
                bytes: 1024,
                total: Some([2048, 8192][index]),
            },
        ));
    }
    let footer = rows(&progress).dashboard.footer.clone().unwrap();
    footer.force_draw();
    let screen = term.contents();
    let lines: Vec<_> = screen.lines().collect();
    let total = lines
        .iter()
        .position(|line| line.contains("Total (0/2)"))
        .unwrap();
    assert!(lines[total - 1].trim().is_empty(), "{screen}");
    assert!(
        lines[total].contains("20%") && lines[total].contains("2.0/10.0 KiB"),
        "{screen}"
    );
    for marker in ['━', '%'] {
        let column = |line: &str| console::measure_text_width(line.split_once(marker).unwrap().0);
        assert_eq!(column(lines[total]), column(lines[total - 2]), "{screen}");
    }
    observe(event(
        0,
        DownloadState::Receiving {
            bytes: 2048,
            total: Some(2048),
        },
    ));
    observe(event(0, DownloadState::Complete));
    let message = footer.message();
    assert!(
        message.contains("Total (1/2)") && message.contains("30%"),
        "{message}"
    );
}

/// Dashboard caps visible active rows to viewport height minus overhead and promotes hidden ones.
#[test]
fn dashboard_caps_visible_rows_by_terminal_height_and_promotes_hidden() {
    let (progress, term) = progress_with_size(12, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    let names: Vec<String> = (0..10).map(|i| format!("pkg-{i:02}")).collect();
    for name in &names {
        packages(InstallPackageEvent::Fetched {
            name,
            version: "1.0.0",
            cached: 0,
            downloads: 1,
        });
    }
    for (index, name) in names.iter().enumerate() {
        observe(DownloadEvent {
            index,
            filename: "pkg.zip",
            package: Some(name),
            state: DownloadState::Started,
        });
    }
    let footer = {
        let rows = rows(&progress);
        assert_eq!(rows.dashboard.mode, packages::FetchMode::Dashboard);
        assert!(
            rows.dashboard.visible.len() <= 5,
            "{:?}",
            rows.dashboard.visible
        );
        assert_eq!(rows.dashboard.hidden.len(), 5);
        rows.dashboard
            .footer
            .as_ref()
            .unwrap()
            .message()
            .to_string()
    };
    assert!(
        footer.starts_with("\n    Total (0/10) +5 more"),
        "{footer:?}"
    );
    assert!(
        !footer.contains("active") && !footer.contains('%'),
        "{footer:?}"
    );

    let first_visible = rows(&progress).dashboard.visible[0].clone();
    let first_index = names.iter().position(|n| n == &first_visible).unwrap();
    observe(DownloadEvent {
        index: first_index,
        filename: "pkg.zip",
        package: Some(&first_visible),
        state: DownloadState::Complete,
    });
    let footer = {
        let rows = rows(&progress);
        assert_eq!(rows.dashboard.visible.len(), 5);
        assert_eq!(rows.dashboard.hidden.len(), 4);
        rows.dashboard
            .footer
            .as_ref()
            .unwrap()
            .message()
            .to_string()
    };
    assert!(footer.contains("Total (1/10) +4 more"), "{footer:?}");
    let _ = term.contents();
    drop(session);
}

/// Multi-file dashboard packages show an aggregate bar and aligned per-file child rows.
#[test]
fn dashboard_renders_multi_file_children_aligned_with_parent() {
    let (progress, _term) = progress_with_size(24, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "vcredist2022",
        version: "14.44.35211",
        cached: 0,
        downloads: 2,
    });
    packages(InstallPackageEvent::Fetched {
        name: "bat",
        version: "0.27.0",
        cached: 0,
        downloads: 1,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "vc_redist.x64.exe",
        package: Some("vcredist2022"),
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 1,
        filename: "vc_redist.x86.exe",
        package: Some("vcredist2022"),
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "vc_redist.x64.exe",
        package: Some("vcredist2022"),
        state: DownloadState::ReceivingSegments {
            segments: dokan_core::DownloadSegments::new(
                &[4096, 4096, 0, 0].map(|bytes| dokan_core::DownloadSegment { bytes, total: 4096 }),
            )
            .unwrap(),
        },
    });
    observe(DownloadEvent {
        index: 1,
        filename: "vc_redist.x86.exe",
        package: Some("vcredist2022"),
        state: DownloadState::Receiving {
            bytes: 2048,
            total: Some(8192),
        },
    });
    let (message, max_label) = {
        let rows = rows(&progress);
        assert_eq!(rows.dashboard.mode, packages::FetchMode::Dashboard);
        (rows.fetch["vcredist2022"].bar.message(), rows.max_label)
    };
    let cols = columns::Columns::compute(100, max_label);
    let expected_gauge = cols.label + columns::LABEL_GAP;
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(lines.len(), 3, "{message}");
    assert!(lines[1].contains("├─ vc_redist.x64.exe"), "{message}");
    assert!(lines[2].contains("└─ vc_redist.x86.exe"), "{message}");
    for (index, line) in lines.iter().enumerate() {
        let offset = if index == 0 { 0 } else { 4 };
        let pos = line.find(['━', '╸']).unwrap();
        let col = console::measure_text_width(&line[offset..pos]);
        assert_eq!(col, expected_gauge, "line {index}: {message}");
        let gauge_chars: String = line[pos..]
            .chars()
            .take_while(|c| matches!(c, '━' | '╸'))
            .collect();
        assert_eq!(
            gauge_chars.chars().count(),
            cols.bar.unwrap(),
            "no split mini-bars in dashboard mode: line {index}: {message}"
        );
    }
    drop(session);
}

/// Dashboard keeps failure rows, collapses successes into one line, and skips summary if all fail.
#[test]
fn dashboard_preserves_failures_and_collapses_successes_at_install() {
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    let phase = progress.phase_observer().unwrap();
    phase(InstallPhase::Fetching);
    packages(InstallPackageEvent::Fetched {
        name: "ok1",
        version: "1.0.0",
        cached: 0,
        downloads: 1,
    });
    packages(InstallPackageEvent::Fetched {
        name: "bad",
        version: "2.0.0",
        cached: 0,
        downloads: 1,
    });
    packages(InstallPackageEvent::Fetched {
        name: "cached",
        version: "3.0.0",
        cached: 1,
        downloads: 0,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "ok1.zip",
        package: Some("ok1"),
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "ok1.zip",
        package: Some("ok1"),
        state: DownloadState::Receiving {
            bytes: 4096,
            total: Some(4096),
        },
    });
    observe(DownloadEvent {
        index: 0,
        filename: "ok1.zip",
        package: Some("ok1"),
        state: DownloadState::Complete,
    });
    observe(DownloadEvent {
        index: 1,
        filename: "bad.zip",
        package: Some("bad"),
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 1,
        filename: "bad.zip",
        package: Some("bad"),
        state: DownloadState::Failed {
            reason: "network error",
        },
    });
    phase(InstallPhase::Installing);
    let text = term.contents();
    let bad_pos = text.find("✘ bad").unwrap_or_else(|| panic!("{text}"));
    let summary_marker = "✔ 2 packages · 4.00 KiB · 1 cached";
    let summary_pos = text
        .find(summary_marker)
        .unwrap_or_else(|| panic!("{text}"));
    let install_pos = text
        .find(":: Installing packages…")
        .unwrap_or_else(|| panic!("{text}"));
    assert_eq!(text.matches("✘ bad").count(), 1, "{text}");
    assert_eq!(text.matches(summary_marker).count(), 1, "{text}");
    assert_eq!(text.matches(":: Installing packages…").count(), 1, "{text}");
    assert!(bad_pos < summary_pos && summary_pos < install_pos, "{text}");
    assert!(!text.contains("✔ ok1"), "{text}");
    drop(session);

    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    let phase = progress.phase_observer().unwrap();
    phase(InstallPhase::Fetching);
    for name in ["fail1", "fail2"] {
        packages(InstallPackageEvent::Fetched {
            name,
            version: "1.0.0",
            cached: 0,
            downloads: 1,
        });
    }
    for (index, name) in ["fail1", "fail2"].iter().enumerate() {
        observe(DownloadEvent {
            index,
            filename: "f.zip",
            package: Some(name),
            state: DownloadState::Started,
        });
        observe(DownloadEvent {
            index,
            filename: "f.zip",
            package: Some(name),
            state: DownloadState::Failed { reason: "boom" },
        });
    }
    phase(InstallPhase::Installing);
    let text = term.contents();
    assert!(text.contains("✘ fail1"), "{text}");
    assert!(text.contains("✘ fail2"), "{text}");
    assert!(!text.contains('✔'), "{text}");
    drop(session);
}

/// Single-package multi-file fetches render aligned tree rows matching dashboard mode.
#[test]
fn single_package_multi_file_renders_aligned_tree_children() {
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "bun",
        version: "1.5.0",
        cached: 0,
        downloads: 2,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "bun-windows-x64.zip",
        package: Some("bun"),
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "bun-windows-x64.zip",
        package: Some("bun"),
        state: DownloadState::ReceivingSegments {
            segments: dokan_core::DownloadSegments::new(
                &[4096, 4096, 0, 0].map(|bytes| dokan_core::DownloadSegment { bytes, total: 4096 }),
            )
            .unwrap(),
        },
    });
    {
        let rows = rows(&progress);
        assert_eq!(rows.dashboard.mode, packages::FetchMode::Detailed);
        let message = rows.fetch["bun"].bar.message();
        let lines: Vec<&str> = message.lines().collect();
        assert_eq!(lines.len(), 2, "{message}");
        assert!(lines[1].contains("└─ bun-windows-x64.zip"), "{message}");
    }
    observe(DownloadEvent {
        index: 1,
        filename: "bun-windows-x64-baseline.zip",
        package: Some("bun"),
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 1,
        filename: "bun-windows-x64-baseline.zip",
        package: Some("bun"),
        state: DownloadState::Receiving {
            bytes: 2048,
            total: Some(8192),
        },
    });
    let (message, max_label) = {
        let rows = rows(&progress);
        assert_eq!(rows.dashboard.mode, packages::FetchMode::Detailed);
        (rows.fetch["bun"].bar.message(), rows.max_label)
    };
    let cols = columns::Columns::compute(100, max_label);
    let expected_gauge = cols.label + columns::LABEL_GAP;
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(lines.len(), 3, "{message}");
    assert!(lines[0].contains("bun 1.5.0"), "{message}");
    assert!(lines[1].contains("├─ bun-windows-x64.zip"), "{message}");
    assert!(lines[2].contains("└─ bun-window…seline.zip"), "{message}");
    for (index, line) in lines.iter().enumerate() {
        let offset = if index == 0 { 0 } else { 4 };
        let pos = line.find(['━', '╸']).unwrap();
        let col = console::measure_text_width(&line[offset..pos]);
        assert_eq!(col, expected_gauge, "line {index}: {message}");
        let end = line[pos..].find("  ").map_or(line.len(), |rel| pos + rel);
        let gauge = &line[pos..end];
        if index == 1 {
            assert_eq!(
                gauge.split(' ').count(),
                4,
                "expected 4 split mini-bars on segmented child: {message}"
            );
            assert_eq!(
                console::measure_text_width(gauge),
                cols.bar.unwrap(),
                "split child gauge width: {message}"
            );
        } else {
            assert_eq!(
                gauge.split(' ').count(),
                1,
                "expected continuous bar on line {index}: {message}"
            );
            assert_eq!(
                console::measure_text_width(gauge),
                cols.bar.unwrap(),
                "continuous gauge width on line {index}: {message}"
            );
        }
    }
    observe(DownloadEvent {
        index: 0,
        filename: "bun-windows-x64.zip",
        package: Some("bun"),
        state: DownloadState::Complete,
    });
    {
        let message = rows(&progress).fetch["bun"].bar.message();
        let lines: Vec<&str> = message.lines().collect();
        assert_eq!(lines.len(), 3, "{message}");
        assert!(lines[1].contains("├─ bun-windows-x64.zip"), "{message}");
        assert!(lines[2].contains("└─ bun-window…seline.zip"), "{message}");
        let pos = lines[1].find(['━', '╸']).unwrap();
        let end = lines[1][pos..]
            .find("  ")
            .map_or(lines[1].len(), |rel| pos + rel);
        assert_eq!(lines[1][pos..end].split(' ').count(), 1, "{message}");
    }
    observe(DownloadEvent {
        index: 1,
        filename: "bun-windows-x64-baseline.zip",
        package: Some("bun"),
        state: DownloadState::Complete,
    });
    let committed = term.contents();
    let bun_line = term_line(&committed, "✔ bun");
    assert!(bun_line.contains("1.5.0"), "{committed}");
    assert!(
        !bun_line.contains("├─") && !bun_line.contains("└─"),
        "{committed}"
    );
    drop(session);

    let (narrow, _term) = progress_with_size(24, 40);
    let session = narrow.session();
    narrow.package_observer().unwrap()(InstallPackageEvent::Fetched {
        name: "bun",
        version: "1.5.0",
        cached: 0,
        downloads: 2,
    });
    let observe = narrow.observer().unwrap();
    for (index, filename) in ["bun-windows-x64.zip", "bun-windows-x64-baseline.zip"]
        .into_iter()
        .enumerate()
    {
        observe(DownloadEvent {
            index,
            filename,
            package: Some("bun"),
            state: DownloadState::Started,
        });
    }
    let message = rows(&narrow).fetch["bun"].bar.message();
    assert!(
        !message.contains("├─") && !message.contains("└─"),
        "{message}"
    );
    for line in message.lines() {
        assert!(
            console::measure_text_width(line) + 4 <= 40,
            "narrow overflow: {line:?}"
        );
    }
    drop(session);
}

/// Single-package runs stay in detailed mode with split bars and a committed success row.
#[test]
fn single_package_stays_detailed_with_split_bars_and_committed_row() {
    let (progress, term) = progress_with_size(24, 120);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "codex",
        version: "0.177.3",
        cached: 0,
        downloads: 1,
    });
    let mut ev = DownloadEvent {
        index: 0,
        filename: "codex.zip",
        package: Some("codex"),
        state: DownloadState::Started,
    };
    observe(ev);
    observe(send(
        &mut ev,
        DownloadState::ReceivingSegments {
            segments: dokan_core::DownloadSegments::new(
                &[4096, 0, 4096, 0, 4096]
                    .map(|bytes| dokan_core::DownloadSegment { bytes, total: 4096 }),
            )
            .unwrap(),
        },
    ));
    let message = {
        let rows = rows(&progress);
        assert_eq!(rows.dashboard.mode, packages::FetchMode::Detailed);
        rows.fetch["codex"].bar.message()
    };
    let gauge_start = message.find(['━', '╸']).unwrap();
    let gauge_end = message.find(" 60%").unwrap() - columns::DETAIL_GAP;
    assert_eq!(
        message[gauge_start..gauge_end].split(' ').count(),
        5,
        "{message}"
    );
    observe(send(&mut ev, DownloadState::Complete));
    assert!(term.contents().contains("✔ codex"), "{}", term.contents());
    drop(session);
}

/// Cancelling a dashboard fetch emits per-package outcomes without a collapsed success line.
#[test]
fn dashboard_cancellation_commits_pending_rows_without_collapsed_summary() {
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "active",
        version: "1.0.0",
        cached: 0,
        downloads: 1,
    });
    packages(InstallPackageEvent::Fetched {
        name: "pending",
        version: "1.0.0",
        cached: 0,
        downloads: 1,
    });
    packages(InstallPackageEvent::Fetched {
        name: "cached",
        version: "1.0.0",
        cached: 1,
        downloads: 0,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "active.zip",
        package: Some("active"),
        state: DownloadState::Started,
    });
    session.finish_cancelled();
    let text = term.contents();
    assert_eq!(text.matches("✘ active").count(), 1, "{text}");
    assert_eq!(text.matches("✘ pending").count(), 1, "{text}");
    assert_eq!(text.matches("✔ cached").count(), 1, "{text}");
    assert!(!text.contains("packages"), "{text}");
}

/// Install rows separate name, version, action and elapsed columns and distinguish outcomes.
#[test]
fn install_rows_distinguish_reinstalled_updated_installed_and_align_columns() {
    for width in [60u16, 100, 140] {
        let (progress, term) = progress_with_size(24, width);
        let session = progress.session();
        let packages = progress.package_observer().unwrap();
        packages(InstallPackageEvent::Fetched {
            name: "bat",
            version: "0.27.0",
            cached: 1,
            downloads: 0,
        });
        packages(InstallPackageEvent::Fetched {
            name: "codex",
            version: "0.177.3",
            cached: 1,
            downloads: 0,
        });
        packages(InstallPackageEvent::Fetched {
            name: "vcredist2022",
            version: "14.44.35211",
            cached: 1,
            downloads: 0,
        });
        progress.phase_observer().unwrap()(InstallPhase::Installing);
        packages(InstallPackageEvent::Updating {
            name: "bat",
            previous: "0.27.0",
            version: "0.27.0",
        });
        packages(InstallPackageEvent::Installed { name: "bat" });
        packages(InstallPackageEvent::Updating {
            name: "codex",
            previous: "0.176.0",
            version: "0.177.3",
        });
        packages(InstallPackageEvent::Installed { name: "codex" });
        packages(InstallPackageEvent::Installing {
            name: "vcredist2022",
        });
        packages(InstallPackageEvent::Installed {
            name: "vcredist2022",
        });
        drop(session);
        let text = term.contents();
        let bat = term_line(&text, "reinstalled");
        let codex = term_line(&text, "updated");
        let vc = term_line(&text, "  installed");
        assert!(bat.contains("bat"), "{text}");
        assert!(codex.contains("codex"), "{text}");
        assert!(vc.contains("vcredist2022"), "{text}");
        let max_w = usize::from(width).min(columns::MAX_CONTENT);
        for line in text.lines() {
            assert!(
                console::measure_text_width(line) <= max_w,
                "width={width} overflow: {line:?}"
            );
        }
        if width == 60 {
            assert!(!bat.contains("0.27.0"), "{bat:?}");
            assert!(!codex.contains("0.176.0 → 0.177.3"), "{codex:?}");
        } else {
            assert!(bat.contains("0.27.0"), "{bat:?}");
            assert!(codex.contains("0.176.0 → 0.177.3"), "{codex:?}");
            assert!(vc.contains("14.44.35211"), "{vc:?}");
            let ver_cols = [
                console::measure_text_width(&bat[..bat.find("0.27.0").unwrap()]),
                console::measure_text_width(&codex[..codex.find("0.176.0").unwrap()]),
                console::measure_text_width(&vc[..vc.find("14.44.35211").unwrap()]),
            ];
            assert_eq!(ver_cols[0], ver_cols[1], "{text}");
            assert_eq!(ver_cols[1], ver_cols[2], "{text}");
            let act_cols = [
                console::measure_text_width(&bat[..bat.find("reinstalled").unwrap()]),
                console::measure_text_width(&codex[..codex.find("updated").unwrap()]),
                console::measure_text_width(&vc[..vc.find("installed").unwrap()]),
            ];
            assert_eq!(act_cols[0], act_cols[1], "{text}");
            assert_eq!(act_cols[1], act_cols[2], "{text}");
        }
    }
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

/// Warned and failed package reports use distinct glyphs and record summary names.
#[test]
fn install_report_marks_warnings_with_glyph_and_records_names() {
    assert_eq!(console::measure_text_width("⚠"), 1);
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "nu",
        version: "0.117.0",
        cached: 1,
        downloads: 0,
    });
    packages(InstallPackageEvent::Fetched {
        name: "nightly-tool",
        version: "1.0.0",
        cached: 1,
        downloads: 0,
    });
    packages(InstallPackageEvent::Fetched {
        name: "opencode",
        version: "2.5.1",
        cached: 1,
        downloads: 0,
    });
    progress.phase_observer().unwrap()(InstallPhase::Installing);

    let mut nu = fixture_installed("nu", "0.117.0");
    nu.notices
        .push("Cleanup deferred. Close running programs.".to_owned());
    let nu_result: Result<_, dokan_core::InstallError> = Ok(nu);
    packages(InstallPackageEvent::Updating {
        name: "nu",
        previous: "0.117.0",
        version: "0.117.0",
    });
    packages(InstallPackageEvent::Report {
        manifest: Path::new("nu.json"),
        result: &nu_result,
    });

    let mut unverified = fixture_installed("nightly-tool", "1.0.0");
    unverified
        .record
        .unverified_artifacts
        .push((0, dokan_core::UnverifiedReason::MissingHash));
    let unverified_result: Result<_, dokan_core::InstallError> = Ok(unverified);
    packages(InstallPackageEvent::Installing {
        name: "nightly-tool",
    });
    packages(InstallPackageEvent::Report {
        manifest: Path::new("nightly-tool.json"),
        result: &unverified_result,
    });

    let fail_result: Result<dokan_core::InstalledPackage, dokan_core::InstallError> =
        Err(dokan_core::InstallError::Unsupported { reason: "failed" });
    packages(InstallPackageEvent::Installing { name: "opencode" });
    packages(InstallPackageEvent::Report {
        manifest: Path::new("opencode.json"),
        result: &fail_result,
    });

    {
        let rows = rows(&progress);
        assert_eq!(rows.warned_names, vec!["nu", "nightly-tool"]);
        assert_eq!(rows.failed_names, vec!["opencode"]);
    }
    let text = term.contents();
    assert!(text.contains("  ⚠ nu"), "{text}");
    assert!(text.contains("  ⚠ nightly-tool"), "{text}");
    assert!(text.contains("  ✘ opencode"), "{text}");
    drop(session);
}

/// Successful hook timings stay hidden by default and appear only in verbose mode.
#[test]
fn successful_hook_timings_hide_by_default_and_show_when_verbose() {
    for verbose in [false, true] {
        let (progress, term) = progress_with_size(24, 100);
        progress.set_verbose(verbose);
        let session = progress.session();
        let packages = progress.package_observer().unwrap();
        packages(InstallPackageEvent::Installing { name: "bun" });
        packages(InstallPackageEvent::Hook {
            name: "bun",
            phase: dokan_core::HookPhase::PostInstall,
            running: true,
        });
        packages(InstallPackageEvent::HookOutput {
            name: "bun",
            phase: dokan_core::HookPhase::PostInstall,
            text: "hello from hook",
            truncated: false,
        });
        packages(InstallPackageEvent::Hook {
            name: "bun",
            phase: dokan_core::HookPhase::PostInstall,
            running: false,
        });
        let pkg = Ok(fixture_installed("bun", "1.4.5"));
        packages(InstallPackageEvent::Report {
            manifest: Path::new("bun.json"),
            result: &pkg,
        });
        let text = term.contents();
        assert_eq!(
            text.contains("│ hello from hook"),
            verbose,
            "verbose={verbose}: {text}"
        );
        assert_eq!(
            text.contains("✔ post-install"),
            verbose,
            "verbose={verbose}: {text}"
        );
        drop(session);
    }
}

/// Extracting and activating events show real staging status and keep the package action verb.
#[test]
fn extracting_and_activating_events_preserve_package_action_verb() {
    let (progress, term) = progress_with_size(24, 120);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    packages(InstallPackageEvent::Updating {
        name: "clink",
        previous: "1.9.38",
        version: "1.9.38",
    });
    let message = |p: &Progress| {
        rows(p).live[&live::LiveId::Named("clink".to_owned())]
            .bar
            .message()
    };
    assert!(message(&progress).contains("reinstalling"));
    packages(InstallPackageEvent::Extracting { name: "clink" });
    assert!(message(&progress).contains("extracting"));
    packages(InstallPackageEvent::Activating { name: "clink" });
    assert!(message(&progress).contains("reinstalling"));
    packages(InstallPackageEvent::Hook {
        name: "clink",
        phase: dokan_core::HookPhase::PreInstall,
        running: true,
    });
    assert!(message(&progress).contains("pre-install"));
    packages(InstallPackageEvent::Hook {
        name: "clink",
        phase: dokan_core::HookPhase::PreInstall,
        running: false,
    });
    assert!(message(&progress).contains("reinstalling"));
    packages(InstallPackageEvent::Linking { name: "clink" });
    assert!(message(&progress).contains("linking"));
    packages(InstallPackageEvent::Installed { name: "clink" });
    assert!(term.contents().contains("reinstalled"));
    drop(session);
}

/// Transient phase spinners disappear cleanly and permanent headings separate with blank lines.
#[test]
fn transient_phase_clears_without_leaving_empty_headings_and_sections_have_spacing() {
    let (progress, term) = progress_with_size(24, 120);
    let session = progress.session();
    progress.transient_phase("Checking for updates");
    progress.transient_phase("Preparing packages");
    progress.heading("Fetching packages");
    progress.heading("Installing packages");
    drop(session);
    let text = term.contents();
    assert!(!text.contains("Checking for updates"), "{text}");
    assert!(!text.contains("Preparing packages"), "{text}");
    assert!(
        text.contains(":: Fetching packages…\n\n:: Installing packages…"),
        "{text}"
    );
}

/// Clearing a transient spinner explicitly removes it and stays safe when repeated.
#[test]
fn clear_transient_removes_active_spinner_and_is_idempotent() {
    let (progress, term) = progress_with_size(24, 120);
    let session = progress.session();
    progress.transient_phase("Checking for updates");
    assert!(rows(&progress).transient.is_some());
    progress.clear_transient();
    assert!(rows(&progress).transient.is_none());
    progress.clear_transient();
    drop(session);
    let text = term.contents();
    assert!(!text.contains("Checking for updates"), "{text}");
}

/// Search index and bucket sync rows anchor live statuses onto the same column 60.
#[test]
fn search_index_and_bucket_sync_share_status_column_60() {
    let (progress, _term) = progress_with_size(24, 120);
    let session = progress.session();
    progress.live_start(0, "main", "connecting");
    progress.live_start_named("search-index", "main", "", "indexing");
    let rows = rows(&progress);
    let sync = rows.live[&live::LiveId::Batch(0)].bar.message();
    let index = rows.live[&live::LiveId::Named("search-index".to_owned())]
        .bar
        .message();
    assert_eq!(
        columns::INDENT + console::measure_text_width(&sync[..sync.find("connecting").unwrap()]),
        60,
        "{sync:?}"
    );
    assert_eq!(
        columns::INDENT + console::measure_text_width(&index[..index.find("indexing").unwrap()]),
        60,
        "{index:?}"
    );
    drop(rows);
    drop(session);
}

/// Clean success hides script and hook output while failures and warnings always stay visible.
#[test]
fn quiet_success_hides_script_output_while_keeping_warnings_and_failure_output() {
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    packages(InstallPackageEvent::Installing { name: "bun" });
    packages(InstallPackageEvent::Hook {
        name: "bun",
        phase: dokan_core::HookPhase::PostInstall,
        running: true,
    });
    packages(InstallPackageEvent::HookOutput {
        name: "bun",
        phase: dokan_core::HookPhase::PostInstall,
        text: "routine hook output",
        truncated: false,
    });
    packages(InstallPackageEvent::Hook {
        name: "bun",
        phase: dokan_core::HookPhase::PostInstall,
        running: false,
    });
    let mut pkg = fixture_installed("bun", "1.5.0");
    let mut proc_out = dokan_core::ProcessOutput::default();
    proc_out.stdout.tail = b"routine script stdout\n".to_vec();
    pkg.script_output = Some(proc_out);
    pkg.notices.push("Heads up notice".to_owned());
    let ok = Ok(pkg);
    packages(InstallPackageEvent::Report {
        manifest: Path::new("bun.json"),
        result: &ok,
    });
    let text = term.contents();
    assert!(!text.contains("routine hook output"), "{text}");
    assert!(!text.contains("routine script stdout"), "{text}");
    assert!(text.contains("Heads up notice"), "{text}");
    drop(session);
}

/// Long package names stay unbroken on line 1 while version, action and time wrap aligned.
#[test]
fn install_rows_wrap_long_names_without_truncation() {
    let long_name = "extremely-long-package-name-for-overflow-test";
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    packages(InstallPackageEvent::Fetched {
        name: "bat",
        version: "0.27.0",
        cached: 1,
        downloads: 0,
    });
    packages(InstallPackageEvent::Fetched {
        name: long_name,
        version: "1.0.0",
        cached: 1,
        downloads: 0,
    });
    progress.phase_observer().unwrap()(InstallPhase::Installing);
    packages(InstallPackageEvent::Installing { name: "bat" });
    packages(InstallPackageEvent::Installed { name: "bat" });
    packages(InstallPackageEvent::Installing { name: long_name });
    packages(InstallPackageEvent::Installed { name: long_name });
    let text = term.contents();
    let bat = term_line(&text, "bat");
    let lines: Vec<&str> = text.lines().collect();
    let long_idx = lines
        .iter()
        .position(|line| line.contains(long_name))
        .unwrap();
    assert!(lines[long_idx].contains(long_name), "{text}");
    let cont = lines[long_idx + 1];
    assert!(cont.starts_with("    "), "{text}");
    let bat_ver = console::measure_text_width(&bat[..bat.find("0.27.0").unwrap()]);
    let cont_ver = console::measure_text_width(&cont[..cont.find("1.0.0").unwrap()]);
    assert_eq!(bat_ver, cont_ver, "{text}");
    drop(session);
}

/// Result rows align detail and right-aligned size columns and wrap overflowing names.
#[test]
fn result_rows_align_columns_and_wrap_long_names() {
    let long_name = "extremely-long-package-name-for-overflow-test";
    for width in [100u16, 60] {
        let (progress, term) = progress_with_size(24, width);
        let session = progress.session();
        progress.heading("Cleaning up packages");
        progress.result_rows(&[
            ResultRow {
                name: "bat",
                detail: "0.26.0, 0.26.1",
                size: Some(14_889_779),
            },
            ResultRow {
                name: "codex",
                detail: "0.176.0",
                size: Some(197_656_576),
            },
            ResultRow {
                name: long_name,
                detail: "1.0.0",
                size: Some(1024),
            },
        ]);
        session.finish_with(Outcome::Cleanup {
            packages: 3,
            cache_files: 0,
            cache_references: 0,
            bytes: 212_547_379,
        });
        let text = term.contents();
        let bat = term_line(&text, "0.26.0");
        let codex = term_line(&text, "0.176.0");
        if width == 100 {
            let bat_size_end = console::measure_text_width(&bat[..bat.find("MiB").unwrap() + 3]);
            let codex_size_end =
                console::measure_text_width(&codex[..codex.find("MiB").unwrap() + 3]);
            assert_eq!(bat_size_end, codex_size_end, "{text}");
            let lines: Vec<&str> = text.lines().collect();
            let idx = lines.iter().position(|l| l.contains(long_name)).unwrap();
            assert!(lines[idx].contains(long_name), "{text}");
            assert!(lines[idx + 1].starts_with("    "), "{text}");
        } else {
            assert!(text.contains("14.20 MiB"), "{text}");
            assert!(text.contains("188.50 MiB"), "{text}");
        }
    }
}

/// Interactive cache rm and cleanup transcripts match headings, rows and final outcomes.
#[test]
fn cache_rm_and_cleanup_render_interactive_transcripts() {
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    progress.heading("Clearing cache");
    progress.result_rows(&[
        ResultRow {
            name: "bat",
            detail: "1 file",
            size: Some(4_016_046),
        },
        ResultRow {
            name: "nightly-tool",
            detail: "1 unverified",
            size: Some(4_299_161),
        },
    ]);
    session.finish_with(Outcome::CacheRm {
        all: false,
        checked_files: 1,
        unverified_files: 1,
        references: 2,
        bytes: 8_315_207,
    });
    let named = term.contents();
    assert!(named.contains(":: Clearing cache…"), "{named}");
    assert!(named.contains("✔ bat"), "{named}");
    assert!(
        named.contains("Removed 2 files · 7.93 MiB freed in "),
        "{named}"
    );

    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    progress.heading("Clearing cache");
    progress.summary_item(&cache_rm_detail(14, 2, 16, 432_852_172));
    session.finish_with(Outcome::CacheRm {
        all: true,
        checked_files: 14,
        unverified_files: 2,
        references: 16,
        bytes: 432_852_172,
    });
    let all = term.contents();
    assert!(
        all.contains("✔ 14 cached files · 2 unverified · 412.80 MiB freed"),
        "{all}"
    );
    assert!(all.contains("Cleared cache in "), "{all}");

    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    session.finish_with(Outcome::CacheRm {
        all: true,
        checked_files: 0,
        unverified_files: 0,
        references: 0,
        bytes: 0,
    });
    assert!(term.contents().contains("Cache is already empty in "));

    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    progress.heading("Cleaning up packages");
    progress.result_rows(&[
        ResultRow {
            name: "bat",
            detail: "0.26.0, 0.26.1",
            size: Some(14_889_779),
        },
        ResultRow {
            name: "cache",
            detail: "4 outdated files",
            size: Some(257_005_977),
        },
    ]);
    session.finish_with(Outcome::Cleanup {
        packages: 1,
        cache_files: 4,
        cache_references: 4,
        bytes: 271_895_756,
    });
    let cleaned = term.contents();
    assert!(cleaned.contains(":: Cleaning up packages…"), "{cleaned}");
    assert!(cleaned.contains("4 outdated files"), "{cleaned}");
    assert!(
        cleaned.contains("Cleaned 1 package and 4 cached files · 259.30 MiB freed in "),
        "{cleaned}"
    );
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
    let cols = columns::Columns::compute(80, label_width("bat", "0.26.1"));
    let bar = cols.bar.unwrap();
    let download_line = rows(&progress).fetch["bat"].bar.message();
    assert_eq!(
        download_line
            .chars()
            .filter(|character| matches!(character, '━' | '╸'))
            .count(),
        bar,
        "{download_line}"
    );
    assert!(download_line.contains("4.0/4.0 KiB"), "{download_line}");
    let detail_column =
        console::measure_text_width(&download_line[..download_line.find("100%").unwrap()]);
    assert_eq!(
        detail_column,
        cols.label + columns::LABEL_GAP + bar + columns::DETAIL_GAP,
        "{download_line}"
    );
    drop(rows(&progress));
    observe(send(&mut ev, DownloadState::Complete));
    packages(InstallPackageEvent::Installing { name: "bat" });
    let install_line = rows(&progress).live[&live::LiveId::Named("bat".to_owned())]
        .bar
        .message();
    assert_eq!(
        install_line
            .chars()
            .filter(|character| matches!(character, '━' | '╸'))
            .count(),
        0,
        "{install_line}"
    );
    assert!(install_line.contains("bat"), "{install_line}");
    assert!(install_line.contains("0.26.1"), "{install_line}");
    assert!(install_line.contains("installing"), "{install_line}");
    drop(rows(&progress));
    packages(InstallPackageEvent::Installed { name: "bat" });
    {
        let rows = rows(&progress);
        assert!(rows.fetch["bat"].committed);
        assert!(
            !rows
                .live
                .contains_key(&live::LiveId::Named("bat".to_owned()))
        );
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
    let fetch_line = term_line(&text, "4.00 KiB");
    let installed_line = term_line(&text, "installed");
    assert!(!fetch_line.contains(" · "), "{fetch_line:?}");
    assert_eq!(
        console::measure_text_width(&fetch_line[..fetch_line.find("0.26.1").unwrap()]),
        console::measure_text_width(&installed_line[..installed_line.find("0.26.1").unwrap()]),
        "version column mismatch: {fetch_line:?} vs {installed_line:?}"
    );
    assert_eq!(
        console::measure_text_width(&fetch_line[..fetch_line.find("4.00 KiB").unwrap()]),
        console::measure_text_width(&installed_line[..installed_line.find("installed").unwrap()]),
        "detail/action column mismatch: {fetch_line:?} vs {installed_line:?}"
    );
    assert_eq!(
        console::measure_text_width(fetch_line),
        console::measure_text_width(installed_line),
        "right rail mismatch: {fetch_line:?} vs {installed_line:?}"
    );
    assert!(text.contains("✔"), "{text}");
    assert!(fetch_line.contains("bat"), "{fetch_line:?}");
    assert!(installed_line.contains("bat"), "{installed_line:?}");
    assert_eq!(text.matches("0.26.1").count(), 2, "{text}");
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
    progress.set_verbose(true);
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
    let (cached_waiting, other_waiting, max_label) = {
        let rows = rows(&progress);
        (
            rows.fetch["cached"].bar.message(),
            rows.fetch["downloaded"].bar.message(),
            rows.max_label,
        )
    };
    let cached_detail =
        console::measure_text_width(&cached_waiting[..cached_waiting.rfind("cached").unwrap()]);
    let other_detail =
        console::measure_text_width(&other_waiting[..other_waiting.find("0 B").unwrap()]);
    let stats = columns::Columns::compute(progress.width(), max_label).stats;
    match stats {
        columns::Stats::Full | columns::Stats::NoEta | columns::Stats::Sizes => {
            assert_eq!(
                other_detail + "0 B".len(),
                cached_detail + 4 + 2 + 17,
                "waiting details share a column: {cached_waiting:?} vs {other_waiting:?}"
            );
        }
        columns::Stats::Received => {
            assert_eq!(
                other_detail + "0 B".len(),
                cached_detail + 4 + 2 + 9,
                "waiting details share a column: {cached_waiting:?} vs {other_waiting:?}"
            );
        }
        columns::Stats::Percent => {
            assert_eq!(
                other_detail, cached_detail,
                "waiting details share a column: {cached_waiting:?} vs {other_waiting:?}"
            );
        }
    }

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
    let cached_fetch = term_line(&text, "✔ cached");
    assert!(cached_fetch.contains('2'), "{cached_fetch:?}");
    assert!(cached_fetch.contains("cached"), "{cached_fetch:?}");
    assert!(text.contains("hash mismatch"), "{text}");
    assert!(text.contains("Installed 1 of 2 packages in "), "{text}");
    // Fetch and install rows share aligned name, version and action columns across outcomes.
    let installed_line = term_line(&text, "  installed");
    let failed_line = term_line(&text, "hash mismatch");
    let cached_version_col =
        console::measure_text_width(&cached_fetch[..cached_fetch.find('2').unwrap()]);
    let installed_version_col =
        console::measure_text_width(&installed_line[..installed_line.find('2').unwrap()]);
    assert_eq!(
        cached_version_col, installed_version_col,
        "version columns align: {cached_fetch:?} vs {installed_line:?}"
    );
    let cached_field =
        console::measure_text_width(&cached_fetch[..cached_fetch.rfind("cached").unwrap()]);
    let installed_field =
        console::measure_text_width(&installed_line[..installed_line.find("installed").unwrap()]);
    let failed_field =
        console::measure_text_width(&failed_line[..failed_line.find("hash").unwrap()]);
    assert_eq!(
        cached_field, installed_field,
        "columns align: {cached_fetch:?} vs {installed_line:?}"
    );
    assert_eq!(
        installed_field, failed_field,
        "columns align: {installed_line:?} vs {failed_line:?}"
    );
    let mut previous = 0;
    for marker in [
        ":: Fetching packages",
        "✔ cached",
        ":: Installing packages",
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
    let bar = rows(&progress).live[&live::LiveId::Named("broken".to_owned())]
        .bar
        .clone();
    packages(InstallPackageEvent::Failed {
        name: "broken",
        reason: None,
    });
    let message = bar.message();
    assert!(message.contains("✘ broken"), "{message}");
    assert!(message.contains('1'), "{message}");
    assert!(message.contains("failed"), "{message}");
    assert!(!message.contains('✔'), "{message}");
    drop(session);
}

/// Announcements do no drawing, queued rows stay static and partial packages pause.
#[test]
fn queued_cached_and_between_transfer_rows_do_not_animate() {
    let (progress, term) = progress();
    progress.set_verbose(true);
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
    let committed = bar.message();
    assert!(
        committed.contains("✔ active") && committed.contains('1'),
        "{committed}"
    );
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
        bar.message().contains("2.0 KiB"),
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
        || (20, 80),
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

/// Fetch, install and bucket committed rows share one column grid without middots.
#[test]
fn committed_fetch_bucket_and_install_rows_share_columns() {
    let status_col = columns::COMMITTED_WIDTH - columns::STATUS_WIDTH;

    // Single-package update aligns bucket sync, fetch and install rows on the same columns.
    let (progress, term) = progress_with_size(40, 120);
    let session = progress.session();
    progress.register_bucket_labels(["main", "nerd-fonts"]);
    progress.heading("Syncing buckets");
    progress.live_start(0, "main", "updating");
    rows(&progress).live[&live::LiveId::Batch(0)]
        .bar
        .set_elapsed(Duration::from_millis(500));
    progress.live_finish(0, "main", Ok(()));
    let phase = progress.phase_observer().unwrap();
    let packages = progress.package_observer().unwrap();
    let observe = progress.observer().unwrap();
    phase(InstallPhase::Fetching);
    packages(InstallPackageEvent::Fetched {
        name: "zed",
        version: "1.33.0",
        cached: 0,
        downloads: 1,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "zed.exe",
        package: Some("zed"),
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 0,
        filename: "zed.exe",
        package: Some("zed"),
        state: DownloadState::Receiving {
            bytes: 71_219_281,
            total: Some(71_219_281),
        },
    });
    observe(DownloadEvent {
        index: 0,
        filename: "zed.exe",
        package: Some("zed"),
        state: DownloadState::Complete,
    });
    phase(InstallPhase::Installing);
    packages(InstallPackageEvent::Updating {
        name: "zed",
        previous: "1.33.0",
        version: "1.33.0",
    });
    rows(&progress).live[&live::LiveId::Named("zed".to_owned())]
        .bar
        .set_elapsed(Duration::from_millis(11_800));
    packages(InstallPackageEvent::Installed { name: "zed" });
    drop(session);

    let text = term.contents();
    let bucket_line = term_line(&text, "✔ main");
    let fetch_line = term_line(&text, "67.92 MiB");
    let install_line = term_line(&text, "reinstalled");
    for line in [bucket_line, fetch_line, install_line] {
        assert!(!line.contains(" · "), "{line:?}");
        assert_eq!(
            console::measure_text_width(line),
            columns::COMMITTED_WIDTH,
            "{line:?}"
        );
    }
    assert_eq!(
        console::measure_text_width(&fetch_line[..fetch_line.find("1.33.0").unwrap()]),
        console::measure_text_width(&install_line[..install_line.find("1.33.0").unwrap()]),
        "{fetch_line:?} vs {install_line:?}"
    );
    assert_eq!(
        console::measure_text_width(&fetch_line[..fetch_line.find("67.92 MiB").unwrap()]),
        status_col,
        "{fetch_line:?}"
    );
    assert_eq!(
        console::measure_text_width(&install_line[..install_line.find("reinstalled").unwrap()]),
        status_col,
        "{install_line:?}"
    );

    // Multi-package verbose fetch keeps version, detail and elapsed aligned with install rows.
    let (multi, multi_term) = progress_with_size(40, 120);
    multi.set_verbose(true);
    let session = multi.session();
    let phase = multi.phase_observer().unwrap();
    let packages = multi.package_observer().unwrap();
    let observe = multi.observer().unwrap();
    phase(InstallPhase::Fetching);
    for (name, version) in [("bun", "1.5.0"), ("ripgrep", "14.1.1")] {
        packages(InstallPackageEvent::Fetched {
            name,
            version,
            cached: 0,
            downloads: 1,
        });
    }
    for (index, name) in ["bun", "ripgrep"].into_iter().enumerate() {
        observe(DownloadEvent {
            index,
            filename: "pkg.zip",
            package: Some(name),
            state: DownloadState::Started,
        });
        observe(DownloadEvent {
            index,
            filename: "pkg.zip",
            package: Some(name),
            state: DownloadState::Receiving {
                bytes: 2 * 1024 * 1024,
                total: Some(2 * 1024 * 1024),
            },
        });
        observe(DownloadEvent {
            index,
            filename: "pkg.zip",
            package: Some(name),
            state: DownloadState::Complete,
        });
    }
    phase(InstallPhase::Installing);
    packages(InstallPackageEvent::Updating {
        name: "bun",
        previous: "1.5.0",
        version: "1.5.0",
    });
    packages(InstallPackageEvent::Installed { name: "bun" });
    packages(InstallPackageEvent::Updating {
        name: "ripgrep",
        previous: "14.1.1",
        version: "14.1.1",
    });
    packages(InstallPackageEvent::Installed { name: "ripgrep" });
    drop(session);

    let multi_text = multi_term.contents();
    let fetch_lines: Vec<&str> = multi_text
        .lines()
        .filter(|line| line.contains("2.00 MiB"))
        .collect();
    let install_lines: Vec<&str> = multi_text
        .lines()
        .filter(|line| line.contains("reinstalled"))
        .collect();
    assert_eq!(fetch_lines.len(), 2, "{multi_text}");
    assert_eq!(install_lines.len(), 2, "{multi_text}");
    let expected_ver_col =
        console::measure_text_width(&install_lines[0][..install_lines[0].find("1.5.0").unwrap()]);
    for line in fetch_lines.iter().chain(install_lines.iter()) {
        assert!(!line.contains(" · "), "{line:?}");
        assert_eq!(
            console::measure_text_width(line),
            columns::COMMITTED_WIDTH,
            "{line:?}"
        );
    }
    let bun_fetch = fetch_lines.iter().find(|l| l.contains("bun")).unwrap();
    let rg_fetch = fetch_lines.iter().find(|l| l.contains("ripgrep")).unwrap();
    assert_eq!(
        console::measure_text_width(&bun_fetch[..bun_fetch.find("1.5.0").unwrap()]),
        expected_ver_col,
        "{multi_text}"
    );
    assert_eq!(
        console::measure_text_width(&rg_fetch[..rg_fetch.find("14.1.1").unwrap()]),
        expected_ver_col,
        "{multi_text}"
    );
    assert_eq!(
        console::measure_text_width(&bun_fetch[..bun_fetch.find("2.00 MiB").unwrap()]),
        status_col,
        "{multi_text}"
    );
    assert_eq!(
        console::measure_text_width(&rg_fetch[..rg_fetch.find("2.00 MiB").unwrap()]),
        status_col,
        "{multi_text}"
    );

    // Bucket clone and checkout rows place size and file count at the shared status column.
    let (bucket, bucket_term) = progress_with_size(24, 120);
    let session = bucket.session();
    let bucket_obs = bucket.bucket_observer("extras").unwrap();
    bucket_obs(BucketEvent::Receiving {
        received: 10,
        total: 10,
        bytes: 2 * 1024 * 1024,
    });
    bucket_obs(BucketEvent::Checkout {
        completed: 42,
        total: 42,
    });
    bucket.finish_bucket("extras", true);
    drop(session);

    let bucket_text = bucket_term.contents();
    let clone_row = term_line(&bucket_text, "2.00 MiB");
    let checkout_row = term_line(&bucket_text, "42 files");
    for (row, marker) in [(clone_row, "2.00 MiB"), (checkout_row, "42 files")] {
        assert!(!row.contains(" · "), "{row:?}");
        assert_eq!(
            console::measure_text_width(&row[..row.find(marker).unwrap()]),
            status_col,
            "{row:?}"
        );
        assert_eq!(
            console::measure_text_width(row),
            columns::COMMITTED_WIDTH,
            "{row:?}"
        );
    }

    // Long single-column filenames stay on one line when they fit before the status column.
    let long_name = "my-very-long-archive-name-x64.tar.z";
    assert_eq!(long_name.len(), 35);
    let (dl, dl_term) = progress_with_size(24, 120);
    let session = dl.session();
    let observe = dl.observer().unwrap();
    observe(DownloadEvent {
        index: 0,
        filename: long_name,
        package: None,
        state: DownloadState::Started,
    });
    observe(DownloadEvent {
        index: 0,
        filename: long_name,
        package: None,
        state: DownloadState::Receiving {
            bytes: 4096,
            total: Some(4096),
        },
    });
    observe(DownloadEvent {
        index: 0,
        filename: long_name,
        package: None,
        state: DownloadState::Complete,
    });
    drop(session);

    let dl_text = dl_term.contents();
    let dl_line = term_line(&dl_text, long_name);
    assert!(!dl_line.contains('\n'), "{dl_line:?}");
    assert!(!dl_line.contains(" · "), "{dl_line:?}");
    assert_eq!(
        console::measure_text_width(&dl_line[..dl_line.find("4.00 KiB").unwrap()]),
        status_col,
        "{dl_line:?}"
    );
    assert_eq!(
        console::measure_text_width(dl_line),
        columns::COMMITTED_WIDTH,
        "{dl_line:?}"
    );
}

/// Active install, update and removal rows show a live 0.1s timer aligned with the rail.
#[test]
fn live_install_rows_tick_elapsed_time_at_tenth_second_precision() {
    let (progress, term) = progress_with_size(24, 120);
    let session = progress.session();
    let packages = progress.package_observer().unwrap();
    packages(InstallPackageEvent::Updating {
        name: "zed",
        previous: "1.33.0",
        version: "1.33.0",
    });
    let bar = rows(&progress).live[&live::LiveId::Named("zed".to_owned())]
        .bar
        .clone();
    bar.set_elapsed(Duration::from_millis(2_300));
    bar.force_draw();
    let first_text = term.contents();
    let first_line = term_line(&first_text, "zed");
    assert!(first_line.contains("2.3s"), "{first_line:?}");
    assert_eq!(
        console::measure_text_width(&first_line[..first_line.find("2.3s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{first_line:?}"
    );

    bar.set_elapsed(Duration::from_millis(11_800));
    bar.force_draw();
    let second_text = term.contents();
    let second_line = term_line(&second_text, "zed");
    assert!(second_line.contains("11.8s"), "{second_line:?}");
    assert_eq!(
        console::measure_text_width(&second_line[..second_line.find("11.8s").unwrap() + 5]),
        columns::COMMITTED_WIDTH,
        "{second_line:?}"
    );

    packages(InstallPackageEvent::Installed { name: "zed" });
    let committed_text = term.contents();
    let committed_line = term_line(&committed_text, "reinstalled");
    assert_eq!(
        committed_line.matches("11.8s").count(),
        1,
        "{committed_line:?}"
    );
    assert_eq!(
        console::measure_text_width(&committed_line[..committed_line.find("11.8s").unwrap() + 5]),
        columns::COMMITTED_WIDTH,
        "{committed_line:?}"
    );

    // Wide hook status hides the live timer so the active row never overflows the rail.
    packages(InstallPackageEvent::Removing { name: "tool" });
    let tool_bar = rows(&progress).live[&live::LiveId::Named("tool".to_owned())]
        .bar
        .clone();
    tool_bar.set_elapsed(Duration::from_millis(4_500));
    packages(InstallPackageEvent::Hook {
        name: "tool",
        phase: dokan_core::HookPhase::PostUninstall,
        running: true,
    });
    tool_bar.force_draw();
    let hook_text = term.contents();
    let hook_line = term_line(&hook_text, "post_uninstall");
    assert!(!hook_line.contains("4.5s"), "{hook_line:?}");
    assert!(
        console::measure_text_width(hook_line) <= columns::COMMITTED_WIDTH,
        "{hook_line:?}"
    );
    packages(InstallPackageEvent::Hook {
        name: "tool",
        phase: dokan_core::HookPhase::PostUninstall,
        running: false,
    });
    tool_bar.force_draw();
    let resumed_text = term.contents();
    let resumed_line = term_line(&resumed_text, "removing");
    assert!(resumed_line.contains("4.5s"), "{resumed_line:?}");
    assert_eq!(
        console::measure_text_width(&resumed_line[..resumed_line.find("4.5s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{resumed_line:?}"
    );
    drop(session);

    // Narrow terminals omit the live timer and stay within the viewport width.
    let (narrow, narrow_term) = progress_with_size(24, 40);
    let session = narrow.session();
    narrow.package_observer().unwrap()(InstallPackageEvent::Installing { name: "bat" });
    let narrow_bar = rows(&narrow).live[&live::LiveId::Named("bat".to_owned())]
        .bar
        .clone();
    narrow_bar.set_elapsed(Duration::from_millis(3_400));
    narrow_bar.force_draw();
    let narrow_text = narrow_term.contents();
    let narrow_line = term_line(&narrow_text, "bat");
    assert!(!narrow_line.contains("3.4s"), "{narrow_line:?}");
    assert!(
        console::measure_text_width(narrow_line) <= 40,
        "{narrow_line:?}"
    );
    drop(session);

    // Color terminals dim the live elapsed timer using ANSI attributes.
    let color_term = InMemoryTerm::new(24, 120);
    let colored = Progress::with_flags(
        {
            let term = color_term.clone();
            move || ProgressDrawTarget::term_like(Box::new(term.clone()))
        },
        true,
        true,
        || (24, 120),
    )
    .unwrap();
    let session = colored.session();
    colored.package_observer().unwrap()(InstallPackageEvent::Installing { name: "rg" });
    let color_bar = rows(&colored).live[&live::LiveId::Named("rg".to_owned())]
        .bar
        .clone();
    color_bar.set_elapsed(Duration::from_millis(1_200));
    color_bar.force_draw();
    let formatted = String::from_utf8(color_term.contents_formatted()).unwrap();
    assert!(formatted.contains("\x1b[2m1.2s\x1b[m"), "{formatted:?}");
    drop(session);
}

/// Bucket sync, search-index, clone/checkout and transient rows share the live 0.1s timer.
#[test]
fn live_timers_render_across_bucket_standard_clone_and_transient_rows() {
    let (progress, term) = progress_with_size(30, 120);
    let session = progress.session();
    progress.register_bucket_labels(["main"]);
    progress.heading("Syncing buckets");
    progress.live_start(0, "main", "connecting");
    let sync_bar = rows(&progress).live[&live::LiveId::Batch(0)].bar.clone();
    sync_bar.set_elapsed(Duration::from_millis(1_400));
    sync_bar.force_draw();
    let sync_text = term.contents();
    let sync_line = term_line(&sync_text, "connecting");
    assert!(sync_line.contains("1.4s"), "{sync_line:?}");
    assert_eq!(
        console::measure_text_width(&sync_line[..sync_line.find("1.4s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{sync_line:?}"
    );

    // Wide counters hide the live timer to avoid colliding with the right edge.
    progress.live_update(0, "receiving 940/940", Some((940, 940)));
    sync_bar.force_draw();
    let wide_text = term.contents();
    let wide_line = term_line(&wide_text, "receiving 940/940");
    assert!(!wide_line.contains("1.4s"), "{wide_line:?}");
    assert!(
        console::measure_text_width(wide_line) <= columns::COMMITTED_WIDTH,
        "{wide_line:?}"
    );

    // Returning to a short status restores the live timer flush-right on the rail.
    progress.live_update(0, "cancelling", None);
    sync_bar.force_draw();
    let cancel_text = term.contents();
    let cancel_line = term_line(&cancel_text, "cancelling");
    assert!(cancel_line.contains("1.4s"), "{cancel_line:?}");
    assert_eq!(
        console::measure_text_width(&cancel_line[..cancel_line.find("1.4s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{cancel_line:?}"
    );
    progress.live_remove(0);

    // Standard named rows such as search indexing also render the live timer.
    progress.heading("Updating search index");
    progress.live_start_named("search-index", "main", "", "indexing");
    let index_bar = rows(&progress).live[&live::LiveId::Named("search-index".to_owned())]
        .bar
        .clone();
    index_bar.set_elapsed(Duration::from_millis(2_600));
    index_bar.force_draw();
    let index_text = term.contents();
    let index_line = term_line(&index_text, "indexing");
    assert!(index_line.contains("2.6s"), "{index_line:?}");
    assert_eq!(
        console::measure_text_width(&index_line[..index_line.find("2.6s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{index_line:?}"
    );
    progress.live_remove_named("search-index");

    // Bucket clone rows show the live timer on short phases and hide it on wide counters.
    let observe = progress.bucket_observer("extras").unwrap();
    observe(BucketEvent::Connecting);
    let clone_bar = rows(&progress).bucket["extras"].bar.clone();
    clone_bar.set_elapsed(Duration::from_millis(3_100));
    clone_bar.force_draw();
    let conn_text = term.contents();
    let conn_line = term_line(&conn_text, "connecting");
    assert!(conn_line.contains("3.1s"), "{conn_line:?}");
    assert_eq!(
        console::measure_text_width(&conn_line[..conn_line.find("3.1s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{conn_line:?}"
    );

    observe(BucketEvent::Receiving {
        received: 100,
        total: 2000,
        bytes: 4096,
    });
    clone_bar.force_draw();
    let recv_text = term.contents();
    let recv_line = term_line(&recv_text, "receiving 100/2000");
    assert!(!recv_line.contains("3.1s"), "{recv_line:?}");
    assert!(
        console::measure_text_width(recv_line) <= columns::COMMITTED_WIDTH,
        "{recv_line:?}"
    );

    observe(BucketEvent::Checkout {
        completed: 3,
        total: 7,
    });
    let checkout_bar = rows(&progress).bucket["extras"].bar.clone();
    checkout_bar.set_elapsed(Duration::from_millis(4_200));
    checkout_bar.force_draw();
    let checkout_text = term.contents();
    let checkout_line = term_line(&checkout_text, "checkout 3/7");
    assert!(checkout_line.contains("4.2s"), "{checkout_line:?}");
    assert_eq!(
        console::measure_text_width(&checkout_line[..checkout_line.find("4.2s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{checkout_line:?}"
    );
    progress.finish_bucket("extras", true);

    // Transient phase spinners render the live timer on wide terminals.
    progress.transient_phase("Checking for updates");
    let transient_bar = rows(&progress).transient.clone().unwrap();
    transient_bar.set_elapsed(Duration::from_millis(5_700));
    transient_bar.force_draw();
    let transient_text = term.contents();
    let transient_line = term_line(&transient_text, "Checking for updates");
    assert!(transient_line.contains("5.7s"), "{transient_line:?}");
    assert_eq!(
        console::measure_text_width(&transient_line[..transient_line.find("5.7s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{transient_line:?}"
    );
    drop(session);

    // Narrow terminals omit the live timer on transient phase spinners.
    let (narrow, narrow_term) = progress_with_size(24, 40);
    let session = narrow.session();
    narrow.transient_phase("Checking for updates");
    let narrow_bar = rows(&narrow).transient.clone().unwrap();
    narrow_bar.set_elapsed(Duration::from_millis(6_800));
    narrow_bar.force_draw();
    let narrow_text = narrow_term.contents();
    let narrow_line = term_line(&narrow_text, "Checking for updates");
    assert!(!narrow_line.contains("6.8s"), "{narrow_line:?}");
    assert!(
        console::measure_text_width(narrow_line) <= 40,
        "{narrow_line:?}"
    );
    drop(session);
}

/// Concurrent bucket sync keeps live and committed rows in registered request order.
#[test]
fn bucket_sync_preserves_order_across_concurrent_starts_completions_and_cancellations() {
    // Out-of-order starts render active rows in ascending bucket index order.
    let (progress, term) = progress_with_size(30, 120);
    let session = progress.session();
    progress.register_bucket_labels(["alpha", "beta", "gamma", "delta"]);
    progress.heading("Syncing buckets");
    for (index, name) in [(2, "gamma"), (0, "alpha"), (3, "delta"), (1, "beta")] {
        progress.live_start(index, name, "connecting");
    }
    let active_text = term.contents();
    let mut previous = 0;
    for name in ["alpha", "beta", "gamma", "delta"] {
        let pos = active_text[previous..]
            .find(name)
            .unwrap_or_else(|| panic!("out of order {name}: {active_text}"));
        previous += pos + name.len();
    }
    drop(session);

    // A later bucket finishing before an earlier scheduled bucket flushes in order with its own time.
    let (progress, term) = progress_with_size(30, 120);
    let session = progress.session();
    progress.register_bucket_labels(["skip-0", "first", "skip-2", "middle", "last"]);
    progress.register_bucket_batch([1, 3, 4]);
    progress.heading("Syncing buckets");
    progress.live_start(3, "middle", "updating");
    rows(&progress).live[&live::LiveId::Batch(3)]
        .bar
        .set_elapsed(Duration::from_millis(400));
    progress.live_finish(3, "middle", Ok(()));
    assert!(
        rows(&progress).live[&live::LiveId::Batch(3)]
            .settled
            .is_some()
    );

    progress.live_start(1, "first", "updating");
    rows(&progress).live[&live::LiveId::Batch(1)]
        .bar
        .set_elapsed(Duration::from_millis(1_200));
    progress.live_start(4, "last", "updating");
    rows(&progress).live[&live::LiveId::Batch(4)]
        .bar
        .set_elapsed(Duration::from_millis(2_300));
    progress.live_finish(1, "first", Ok(()));
    progress.live_finish(4, "last", Ok(()));
    drop(session);

    let text = term.contents();
    let mut previous = 0;
    for marker in ["✔ first", "✔ middle", "✔ last"] {
        let pos = text[previous..]
            .find(marker)
            .unwrap_or_else(|| panic!("out of order {marker}: {text}"));
        previous += pos + marker.len();
    }
    assert!(term_line(&text, "✔ first").contains("1.2s"), "{text}");
    assert!(term_line(&text, "✔ middle").contains("0.4s"), "{text}");
    assert!(term_line(&text, "✔ last").contains("2.3s"), "{text}");
    assert!(!text.contains("skip-0"), "{text}");
    assert!(!text.contains("skip-2"), "{text}");

    // Settled rows stay intact on cancellation while unstarted indices emit no row.
    let (progress, term) = progress_with_size(30, 120);
    let session = progress.session();
    progress.register_bucket_labels(["one", "two", "three"]);
    progress.register_bucket_batch([0, 1, 2]);
    progress.heading("Syncing buckets");
    progress.live_start(1, "two", "updating");
    rows(&progress).live[&live::LiveId::Batch(1)]
        .bar
        .set_elapsed(Duration::from_millis(500));
    progress.live_finish(1, "two", Ok(()));
    progress.live_start(0, "one", "updating");
    progress.live_mark_batches_cancelling();
    assert!(
        rows(&progress).live[&live::LiveId::Batch(0)]
            .bar
            .message()
            .contains("cancelling")
    );
    assert!(
        rows(&progress).live[&live::LiveId::Batch(1)]
            .bar
            .message()
            .contains("✔ two")
    );
    progress.live_cancelled(0);
    progress.live_cancelled(2);
    drop(session);

    let text = term.contents();
    let cancel_pos = text.find("− one").unwrap_or_else(|| panic!("{text}"));
    let done_pos = text.find("✔ two").unwrap_or_else(|| panic!("{text}"));
    assert!(cancel_pos < done_pos, "{text}");
    assert!(!text.contains("three"), "{text}");
}
