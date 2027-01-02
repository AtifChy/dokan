use super::*;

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

/// Bucket-add failures align their diagnostic gutter with the cross and label.
#[test]
fn bucket_add_failure_diagnostic_aligns_beneath_result_label() {
    let (progress, term) = progress();
    let observe = progress.bucket_observer("broken").unwrap();
    observe(BucketEvent::Connecting);
    progress.finish_bucket("broken", false);
    progress.error("error: broken: checkout failed");

    let text = term.contents();
    assert!(
        text.lines()
            .zip(text.lines().skip(1))
            .any(|(row, detail)| row == "  ✘ broken"
                && detail == "  │ error: broken: checkout failed"),
        "{text}"
    );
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

/// Bucket sync, named rows, clone/checkout and transient rows share the live timer.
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

    // Generic named rows still render the live timer.
    progress.live_start_named("named-row", "main", "", "indexing");
    let index_bar = rows(&progress).live[&live::LiveId::Named("named-row".to_owned())]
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
    progress.live_remove_named("named-row");

    // Search indexing is a transient phase with no bucket child rows and settles in place.
    progress.transient_phase("Updating search index");
    let search_bar = rows(&progress).transient.as_ref().unwrap().bar.clone();
    search_bar.set_elapsed(Duration::from_millis(2_600));
    search_bar.force_draw();
    {
        let snapshot = rows(&progress);
        assert!(snapshot.bucket.is_empty());
        assert!(snapshot.live.is_empty());
    }
    let search_text = term.contents();
    let search_line = term_line(&search_text, "Updating search index");
    assert!(search_line.contains("2.6s"), "{search_line:?}");
    progress.finish_phase();
    let settled_text = term.contents();
    let settled_line = term_line(&settled_text, ":: Updating search index");
    assert!(settled_line.contains("2.6s"), "{settled_line:?}");
    {
        let snapshot = rows(&progress);
        assert!(snapshot.bucket.is_empty());
        assert!(snapshot.live.is_empty());
    }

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
    let transient_bar = rows(&progress).transient.as_ref().unwrap().bar.clone();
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
    let narrow_bar = rows(&narrow).transient.as_ref().unwrap().bar.clone();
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
