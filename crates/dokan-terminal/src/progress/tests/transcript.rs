use super::*;

/// Header-gap opt-out applies to live headings, settled headings and footer sections.
#[test]
fn disabled_header_gap_keeps_progress_sections_adjacent() {
    let term = TestTerm::new(40, 100);
    let progress = Progress::with_flags_and_header_gap(
        {
            let term = term.clone();
            move || ProgressDrawTarget::term_like(Box::new(term.clone()))
        },
        true,
        false,
        false,
        || (40, 100),
    )
    .unwrap();
    progress.inner.output.lock().unwrap().writer = Some(Box::new(TerminalWriter(term.clone())));
    let session = progress.session();
    progress.transient_phase("First live phase");
    progress.transient_phase("Second live phase");
    progress.finish_phase();
    progress.heading("Settled phase");
    {
        let mut rows = progress.inner.rows.lock().unwrap();
        rows.footer_notes.push(("package".into(), "A note".into()));
        rows.footer_suggestions
            .push(("package".into(), "tool: helper".into()));
        rows.failed_names.push("failed-package".into());
    }
    session.finish_with(Outcome::Install {
        installed: 0,
        reused: 0,
        failed: 1,
    });

    let text = term.contents();
    assert!(text.contains(":: First live phase…"), "{text}");
    assert!(text.contains(":: Second live phase…"), "{text}");
    assert!(text.contains(":: Settled phase…"), "{text}");
    assert!(text.contains(":: Notes\n"), "{text}");
    assert!(text.contains(":: Suggestions\n"), "{text}");
    assert!(text.contains(":: Summary\n"), "{text}");
    assert!(text.contains("failed-package"), "{text}");
    assert!(
        text.contains("failed-package\nFailed to install 1 package"),
        "{text}"
    );
    assert!(!text.contains("\n\n::"), "{text}");
}

/// Search-index warnings stay beneath the settled phase without becoming child rows.
#[test]
fn search_index_warnings_stay_with_settled_heading_before_update_check() {
    for header_gap in [true, false] {
        let term = TestTerm::new(40, 100);
        let progress = Progress::with_flags_and_header_gap(
            {
                let term = term.clone();
                move || ProgressDrawTarget::term_like(Box::new(term.clone()))
            },
            true,
            false,
            header_gap,
            || (40, 100),
        )
        .unwrap();
        progress.inner.output.lock().unwrap().writer = Some(Box::new(TerminalWriter(term.clone())));
        let session = progress.session();

        progress.heading("Syncing buckets");
        progress.transient_phase("Updating search index");
        progress.finish_phase();
        progress
            .heading_warning("main: index entry could not be refreshed\nretrying from the bucket");
        progress.heading_warning("extras: index metadata is incomplete");
        progress.transient_phase("Checking for updates");
        progress.finish_phase();
        drop(session);

        let text = term.contents();
        let lines: Vec<_> = text.lines().collect();
        let index = lines
            .iter()
            .position(|line| line.contains(":: Updating search index"))
            .expect("settled search-index heading");
        let checking = lines
            .iter()
            .position(|line| line.contains(":: Checking for updates"))
            .expect("checking heading");
        let mut expected = vec![
            "   │ warning: main: index entry could not be refreshed",
            "   │ retrying from the bucket",
            "   │ warning: extras: index metadata is incomplete",
        ];
        if header_gap {
            expected.push("");
        }
        assert_eq!(&lines[index + 1..checking], expected, "{text}");
    }
}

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
        progress.transient_phase("Updating search index");
        progress.finish_phase();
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
        assert!(rows(&progress).bucket.is_empty());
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
        let messages = [0, 1, 2].map(|id| rows.live[&live::LiveId::Batch(id)].bar.message());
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
                .filter(|line| line.starts_with("  │ The '")
                    || line.starts_with("  │ Additional script"))
                .count(),
            2,
            "{text}"
        );
        assert!(lines.iter().any(|line| line.starts_with("  │ error: ")));
        assert!(lines.iter().any(|line| line.starts_with("  │ warning: ")));
        assert!(!lines.iter().any(|line| line.starts_with("    │ ")));
    }
}

/// Top-level diagnostics preserve logical lines instead of wrapping to the layout width.
#[test]
fn top_level_diagnostic_preserves_long_logical_lines() {
    let (progress, term) = progress_with_layout(24, 24, 200);
    let first = "error: bucket: a long diagnostic with enough words to exceed the narrow layout";
    let second = "second explicit diagnostic line that also exceeds the narrow layout";
    progress.error(&format!("{first}\n{second}"));
    let text = term.contents();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(
        lines,
        [format!("  │ {first}"), format!("  │ {second}")],
        "{text}"
    );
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

/// Width thresholds drop gauges before falling back to compact inline status.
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
fn compact_rows_preserve_unicode_and_long_details_inline() {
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
    assert_eq!(message, format!("  ✘ {name} {version}  {reason}"));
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

/// Failed packages align script and unheaded hook output with the error gutter.
#[test]
fn failed_package_output_and_unheaded_hook_output_align_with_error_gutter() {
    let (progress, term) = progress_with_size(24, 100);
    let session = progress.session();
    let observe = progress.package_observer().unwrap();
    observe(InstallPackageEvent::Updating {
        name: "git",
        previous: "2.56.1.2",
        version: "2.56.1.2",
    });
    observe(InstallPackageEvent::Hook {
        name: "git",
        phase: dokan_core::HookPhase::PreInstall,
        running: true,
    });
    observe(InstallPackageEvent::HookOutput {
        name: "git",
        phase: dokan_core::HookPhase::PreInstall,
        text: "restoring config",
        truncated: false,
    });
    observe(InstallPackageEvent::Hook {
        name: "git",
        phase: dokan_core::HookPhase::PreInstall,
        running: false,
    });
    let mut output = dokan_core::ProcessOutput::default();
    output.stdout.tail = b"installer output\n".to_vec();
    output.stdout.bytes_read = output.stdout.tail.len() as u64 + 1;
    let error = dokan_core::InstallError::LifecycleOutput {
        source: Box::new(dokan_core::InstallError::Unsupported {
            reason: "cannot retain changed old program files",
        }),
        output: Box::new(output),
    };
    let result = Err(error);
    observe(InstallPackageEvent::Report {
        manifest: Path::new("git.json"),
        result: &result,
    });
    session.finish_with(Outcome::Failed(BatchAction::UpdatePackages));
    let text = term.contents();
    assert!(text.contains("  │ restoring config"), "{text}");
    assert!(text.contains("  │ installer output"), "{text}");
    assert!(
        text.contains("  │ warning: script output was truncated"),
        "{text}"
    );
    assert!(text.contains("  │ error: "), "{text}");
    assert!(!text.contains("    │ "), "{text}");
    assert!(!text.contains("    warning: "), "{text}");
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
        assert!(text.contains(&format!("  │ {expected}")), "{text}");
        assert_eq!(text.matches("already installed").count(), 1, "{text}");
        assert!(!text.contains("private/bucket"), "{text}");
    }
}

/// Deferred cleanup errors render without repeating the package name prefix.
#[test]
fn deferred_cleanup_errors_do_not_repeat_bare_package_name() {
    for (error, expected) in [
        (
            dokan_core::StateError::DeferredCleanupBusy {
                name: "nu".into(),
                path: PathBuf::from(r"C:\dokan\temp\install\update-txn-abc\displaced"),
                source: std::io::Error::from_raw_os_error(5),
            },
            "  │ error: previous files for 'nu' are still in use",
        ),
        (
            dokan_core::StateError::DeferredCleanupLimit {
                name: "nu".into(),
                path: PathBuf::from(r"C:\dokan\temp\install\update-txn-abc\displaced"),
                source: std::io::Error::from_raw_os_error(5),
            },
            "  │ error: 'nu' has too many previous versions still in use",
        ),
    ] {
        let (progress, term) = progress_with_size(24, 100);
        let session = progress.session();
        let manifest = Path::new("nu.json");
        progress.register_operand(manifest, "nu");
        let result = Err(dokan_core::InstallError::State(error));
        progress.package_observer().unwrap()(InstallPackageEvent::Report {
            manifest,
            result: &result,
        });
        session.finish_with(Outcome::Failed(BatchAction::UpdatePackages));
        let text = term.contents();
        assert!(text.contains(expected), "{text}");
        assert!(!text.contains("error: nu: "), "{text}");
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

/// Context-free warnings and errors follow headings with heading margin and rows with row margin.
#[test]
fn context_aware_warnings_and_errors_follow_heading_or_row_margin() {
    let (progress, term) = progress();
    progress.heading("Importing Scoopfile");
    progress.warning("under heading");
    progress.error("error under heading");
    progress.summary_item("done item");
    progress.warning("under row");
    progress.error("error under row");

    let text = term.contents();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(
        lines,
        [
            ":: Importing Scoopfile…",
            "   │ warning: under heading",
            "   │ error under heading",
            "  ✔ done item",
            "  │ warning: under row",
            "  │ error under row",
        ],
        "{text}"
    );
}

/// Footer suggestion lines render in yellow without dimming.
#[test]
fn suggestions_render_in_yellow_without_dim() {
    let term = TestTerm::new(40, 100);
    let progress = Progress::with_flags_and_header_gap(
        {
            let term = term.clone();
            move || ProgressDrawTarget::term_like(Box::new(term.clone()))
        },
        true,
        true,
        true,
        || (40, 100),
    )
    .unwrap();
    progress.inner.output.lock().unwrap().writer = Some(Box::new(TerminalWriter(term.clone())));
    let session = progress.session();
    {
        let mut rows = progress.inner.rows.lock().unwrap();
        rows.footer_suggestions
            .push(("git".into(), "tool: gpg".into()));
    }
    session.finish_with(Outcome::Install {
        installed: 1,
        reused: 0,
        failed: 0,
    });
    let formatted = String::from_utf8(term.inner.contents_formatted()).unwrap();
    let suggestion_line = formatted
        .lines()
        .find(|line| line.contains("Install with: dokan install gpg"))
        .expect("suggestion line");
    assert!(suggestion_line.contains("\x1b[33m"), "{suggestion_line:?}");
    assert!(!suggestion_line.contains("\x1b[2m"), "{suggestion_line:?}");
    assert!(
        !suggestion_line.contains("\x1b[2;33m") && !suggestion_line.contains("\x1b[33;2m"),
        "{suggestion_line:?}"
    );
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

/// Long summary name lists sort alphabetically on one logical line.
#[test]
fn summary_keeps_sorted_names_on_one_line() {
    let (progress, term) = progress_with_layout(24, 50, 160);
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
    assert!(
        term_line(&text, "✘ failed")
            .contains("alpha, beta, delta, epsilon, eta, gamma, theta, zeta"),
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
        assert!(text.contains("  │ last recipe output"), "{text}");
        assert!(!text.contains("script output:"), "{text}");
        assert!(
            text.find("✘ broken").unwrap() < text.find("last recipe output").unwrap(),
            "{text}"
        );
        assert!(!text.contains("Done in"), "{text}");
    }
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
            text.contains("    │ hello from hook"),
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

/// Phase spinners transform into permanent headings with aligned elapsed times and single blank lines.
#[test]
fn phase_spinners_settle_into_headings_with_spacing() {
    let (progress, term) = progress_with_size(24, 120);
    let session = progress.session();
    progress.transient_phase("Checking for updates");
    rows(&progress)
        .transient
        .as_ref()
        .unwrap()
        .bar
        .set_elapsed(Duration::from_millis(300));
    progress.transient_phase("Preparing packages");
    rows(&progress)
        .transient
        .as_ref()
        .unwrap()
        .bar
        .set_elapsed(Duration::from_millis(1_400));
    progress.heading("Fetching packages");
    progress.heading("Installing packages");
    drop(session);
    let text = term.contents();
    assert!(!text.contains("\n\n\n"), "{text:?}");
    let checking = term_line(&text, ":: Checking for updates…");
    assert!(checking.contains("0.3s"), "{checking:?}");
    assert_eq!(
        console::measure_text_width(&checking[..checking.find("0.3s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{checking:?}"
    );
    let preparing = term_line(&text, ":: Preparing packages…");
    assert!(preparing.contains("1.4s"), "{preparing:?}");
    assert_eq!(
        console::measure_text_width(&preparing[..preparing.find("1.4s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{preparing:?}"
    );
    assert!(
        text.contains(":: Checking for updates…")
            && text.contains("\n\n:: Preparing packages…")
            && text.contains("\n\n:: Fetching packages…\n\n:: Installing packages…"),
        "{text:?}"
    );
}

/// Phase spinners start at column 0 with a gap after prior sections and settle into `::` headings.
#[test]
fn top_level_phase_spinners_settle_with_elapsed_time_and_section_spacing() {
    // Without a preceding section, a phase heading animates its trailing dots at column 0 and settles with elapsed time.
    let (standalone, standalone_term) = progress_with_size(24, 120);
    let session = standalone.session();
    standalone.transient_phase("Preparing packages");
    let bar = rows(&standalone).transient.as_ref().unwrap().bar.clone();
    bar.disable_steady_tick();
    bar.set_elapsed(Duration::from_millis(1_200));
    bar.force_draw();
    let live_text = standalone_term.contents();
    assert!(!live_text.starts_with('\n'), "{live_text:?}");
    let frame_one = term_line(&live_text, ":: Preparing packages.");
    assert!(
        frame_one.starts_with(":: Preparing packages."),
        "{frame_one:?}"
    );
    assert_eq!(
        console::measure_text_width(&frame_one[..frame_one.find("1.2s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{frame_one:?}"
    );
    for _ in 0..3 {
        bar.tick();
    }
    bar.force_draw();
    let frame_two_text = standalone_term.contents();
    let frame_two = term_line(&frame_two_text, ":: Preparing packages..");
    assert!(
        frame_two.starts_with(":: Preparing packages.."),
        "{frame_two:?}"
    );
    assert_eq!(
        console::measure_text_width(&frame_two[..frame_two.find("1.2s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{frame_two:?}"
    );
    for _ in 0..3 {
        bar.tick();
    }
    bar.force_draw();
    let frame_three_text = standalone_term.contents();
    let frame_three = term_line(&frame_three_text, ":: Preparing packages...");
    assert!(
        frame_three.starts_with(":: Preparing packages..."),
        "{frame_three:?}"
    );
    assert_eq!(
        console::measure_text_width(&frame_three[..frame_three.find("1.2s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{frame_three:?}"
    );
    standalone.finish_phase();
    let settled_text = standalone_term.contents();
    let settled_line = term_line(&settled_text, ":: Preparing packages…");
    assert!(settled_line.contains("1.2s"), "{settled_line:?}");
    assert_eq!(
        console::measure_text_width(&settled_line[..settled_line.find("1.2s").unwrap() + 4]),
        columns::COMMITTED_WIDTH,
        "{settled_line:?}"
    );
    drop(session);

    // Narrow terminals omit elapsed time both while animating and after settling.
    let (narrow, narrow_term) = progress_with_size(24, 40);
    let session = narrow.session();
    narrow.transient_phase("Preparing packages");
    let bar = rows(&narrow).transient.as_ref().unwrap().bar.clone();
    bar.set_elapsed(Duration::from_millis(1_200));
    narrow.finish_phase();
    let narrow_text = narrow_term.contents();
    let narrow_line = term_line(&narrow_text, ":: Preparing packages…");
    assert!(!narrow_line.contains("1.2s"), "{narrow_line:?}");
    drop(session);

    // After Syncing buckets, each phase settles into a `::` heading separated by exactly one blank line.
    let (progress, term) = progress_with_size(24, 120);
    let session = progress.session();
    let phase = progress.phase_observer().unwrap();
    let packages = progress.package_observer().unwrap();
    progress.register_bucket_labels(["main"]);
    progress.heading("Syncing buckets");
    progress.live_start(0, "main", "connecting");
    progress.live_finish(0, "main", Ok(()));
    progress.transient_phase("Checking for updates");
    rows(&progress)
        .transient
        .as_ref()
        .unwrap()
        .bar
        .set_elapsed(Duration::from_millis(300));
    rows(&progress).transient.as_ref().unwrap().bar.force_draw();
    let discovery_text = term.contents();
    let bucket_pos = discovery_text.find("✔ main").unwrap();
    let discovery_pos = discovery_text.find(":: Checking for updates.").unwrap();
    assert!(
        discovery_text[bucket_pos..discovery_pos].contains("\n\n"),
        "{discovery_text:?}"
    );
    let discovery_line = term_line(&discovery_text, ":: Checking for updates.");
    assert!(
        discovery_line.starts_with(":: Checking for updates."),
        "{discovery_line:?}"
    );

    phase(InstallPhase::Preparing);
    rows(&progress)
        .transient
        .as_ref()
        .unwrap()
        .bar
        .set_elapsed(Duration::from_millis(1_400));
    phase(InstallPhase::Fetching);
    assert!(rows(&progress).transient.is_none());
    packages(InstallPackageEvent::Fetched {
        name: "bat",
        version: "0.26.1",
        cached: 1,
        downloads: 0,
    });
    phase(InstallPhase::Installing);
    drop(session);

    let text = term.contents();
    assert!(!text.contains("\n\n\n"), "{text:?}");
    let syncing = text.find(":: Syncing buckets…").unwrap();
    let checking = text.find("\n\n:: Checking for updates…").unwrap();
    let preparing = text.find("\n\n:: Preparing packages…").unwrap();
    let fetching = text.find("\n\n:: Fetching packages…").unwrap();
    let cached = text.find("bat").unwrap();
    let installing = text.find("\n\n:: Installing packages…").unwrap();
    assert!(
        syncing < checking
            && checking < preparing
            && preparing < fetching
            && fetching < cached
            && cached < installing,
        "{text:?}"
    );
    assert!(
        term_line(&text, ":: Checking for updates…").contains("0.3s"),
        "{text:?}"
    );
    assert!(
        term_line(&text, ":: Preparing packages…").contains("1.4s"),
        "{text:?}"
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

/// Checking or recovering settles into its phase heading without leaving download headings.
#[test]
fn self_update_checks_settle_into_headings_without_fetch_rows() {
    use dokan_core::self_update::Event;
    for (event, heading) in [
        (
            Event::CheckingInstallation,
            ":: Checking Dokan installation…",
        ),
        (Event::CheckingReleases, ":: Checking for Dokan updates…"),
        (Event::Recovering, ":: Recovering Dokan installation…"),
    ] {
        let (progress, term) = progress_with_size(24, 80);
        let session = progress.session();
        progress.self_update(event);
        assert!(rows(&progress).transient.is_some());
        progress.finish_self_update(true);
        assert!(rows(&progress).transient.is_none());
        drop(session);
        let text = term.contents();
        assert!(text.contains(heading), "{text:?}");
        assert!(!text.contains("Fetching Dokan"), "{text:?}");
    }
}

/// A complete self-update commits one fetch row and one versioned update row.
#[test]
fn self_update_transcript_commits_the_fetch_and_update() {
    use dokan_core::self_update::Event;
    for width in [30, 40, 80, 120, 160] {
        let (progress, term) = progress_with_size(24, width);
        let session = progress.session();
        progress.self_update(Event::CheckingInstallation);
        progress.self_update(Event::CheckingReleases);
        progress.self_update(Event::FetchingChecksum("2.0.0".to_owned()));
        progress.self_update(Event::Downloading {
            received: 512,
            total: Some(1024),
        });
        let fetch = rows(&progress).fetch["dokan"].bar.message();
        assert!(fetch.contains("dokan"), "{fetch}");
        assert!(fetch.contains("2.0.0"), "{fetch}");
        if width >= 80 {
            assert!(fetch.contains("0.5/1.0 KiB"), "{fetch}");
        }
        assert!(fetch.contains("50%"), "{fetch}");
        for line in fetch.lines() {
            assert!(
                console::measure_text_width(line) <= usize::from(width).min(columns::MAX_CONTENT),
                "width={width}, line={line:?}"
            );
        }
        progress.self_update(Event::Downloading {
            received: 1024,
            total: Some(1024),
        });
        progress.self_update(Event::VerifyingChecksum);
        progress.self_update(Event::Extracting);
        progress.self_update(Event::CheckingVersion);
        progress.self_update(Event::Installing("2.0.0".to_owned()));
        progress.finish_self_update(true);
        session.finish_with(Outcome::SelfUpdate(Some("Updated Dokan to 2.0.0")));

        let text = term.contents();
        assert!(text.contains("Fetching Dokan"), "{text}");
        assert!(text.contains("Updating Dokan"), "{text}");
        if width >= 80 {
            assert!(text.contains(" → 2.0.0"), "{text}");
        }
        assert_eq!(text.matches("✔ dokan").count(), 2, "{text}");
        assert_eq!(
            text.matches("Updated Dokan to 2.0.0 in ").count(),
            1,
            "{text}"
        );
    }
}

/// Quiet progress does not render self-update events or final rows.
#[test]
fn self_update_transcript_is_hidden_when_disabled() {
    let progress = Progress::quiet().unwrap();
    progress.self_update(dokan_core::self_update::Event::CheckingReleases);
    progress.self_update(dokan_core::self_update::Event::Downloading {
        received: 512,
        total: Some(1024),
    });
    progress.finish_self_update(true);
    assert!(rows(&progress).transient.is_none());
    assert!(rows(&progress).fetch.is_empty());
}

/// A failed update preserves the verified fetch while a failed fetch has no success row.
#[test]
fn self_update_failure_commits_only_a_failure_row() {
    for fail_during_update in [false, true] {
        let (progress, term) = progress_with_size(24, 80);
        let session = progress.session();
        progress.self_update(dokan_core::self_update::Event::FetchingChecksum(
            "2.0.0".to_owned(),
        ));
        progress.self_update(dokan_core::self_update::Event::Downloading {
            received: 512,
            total: Some(1024),
        });
        if fail_during_update {
            progress.self_update(dokan_core::self_update::Event::VerifyingChecksum);
            progress.self_update(dokan_core::self_update::Event::Extracting);
            progress.self_update(dokan_core::self_update::Event::CheckingVersion);
            progress.self_update(dokan_core::self_update::Event::Installing(
                "2.0.0".to_owned(),
            ));
        }
        progress.finish_self_update(false);
        drop(session);
        let text = term.contents();
        assert!(text.contains("✘ dokan"), "{text}");
        assert_eq!(
            text.matches("✔ dokan").count(),
            usize::from(fail_during_update),
            "{text}"
        );
        assert!(!text.contains("Updated Dokan"), "{text}");
    }
}

/// Bucket sync rows anchor live statuses onto column 60.
#[test]
fn bucket_sync_uses_status_column_60() {
    let (progress, _term) = progress_with_size(24, 120);
    let session = progress.session();
    progress.live_start(0, "main", "connecting");
    let rows = rows(&progress);
    let sync = rows.live[&live::LiveId::Batch(0)].bar.message();
    assert_eq!(
        columns::INDENT + console::measure_text_width(&sync[..sync.find("connecting").unwrap()]),
        60,
        "{sync:?}"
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

/// Long names and their version stay together.
#[test]
fn install_rows_keep_long_names_and_versions_together() {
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
    assert!(term_line(&text, "bat").contains("0.27.0"), "{text}");
    assert!(term_line(&text, long_name).contains("1.0.0"), "{text}");
    drop(session);
}

/// Keep package details and sizes aligned even when a row exceeds the layout width.
#[test]
fn result_rows_align_columns_and_preserve_long_names() {
    let long_name = "extremely-long-package-name-for-overflow-test";
    for width in [100u16, 60] {
        let (progress, term) = progress_with_layout(24, width, 160);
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
        assert_eq!(bat.find("MiB"), codex.find("MiB"), "{text}");
        assert!(term_line(&text, long_name).contains("1.0.0"), "{text}");
        assert!(bat.contains("14.20 MiB"), "{text}");
        assert!(codex.contains("188.50 MiB"), "{text}");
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
    assert_eq!(
        term_line(&cleaned, ":: Cleaning up packages"),
        ":: Cleaning up packages…",
        "{cleaned}"
    );
    assert!(cleaned.contains("4 outdated files"), "{cleaned}");
    assert!(
        cleaned.contains("Cleaned 1 package and 4 cached files · 259.30 MiB freed in "),
        "{cleaned}"
    );
}

/// Cleanup failures keep the heading untimed, commit one failed row and emit the summary.
#[test]
fn cleanup_failure_keeps_untimed_heading_and_renders_failed_row_with_summary() {
    let (progress, term) = progress_with_layout(24, 80, 200);
    let session = progress.session();
    progress.heading("Cleaning up packages");
    let detail = "error: previous files for 'gpg4win' are still in use because a very long diagnostic exceeds the narrow layout";
    progress.failed_row("gpg4win", detail);
    session.finish_with(Outcome::Failed(BatchAction::Clean));

    let text = term.contents();
    assert_eq!(
        term_line(&text, ":: Cleaning up packages"),
        ":: Cleaning up packages…",
        "{text}"
    );
    assert_eq!(text.matches(detail).count(), 1, "{text}");
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("  │ error: previous files"))
            .collect::<Vec<_>>(),
        [format!("  │ {detail}")],
        "{text}"
    );
    let heading_pos = text.find(":: Cleaning up packages…\n").unwrap();
    let row_pos = text.find("✘ gpg4win").unwrap();
    let detail_pos = text.find(detail).unwrap();
    let summary_pos = text.find(":: Summary").unwrap();
    let failed_pos = text.find("✘ failed    gpg4win").unwrap();
    let footer_pos = text.find("Failed to clean packages in ").unwrap();
    assert!(
        heading_pos < row_pos
            && row_pos < detail_pos
            && detail_pos < summary_pos
            && summary_pos < failed_pos
            && failed_pos < footer_pos,
        "{text}"
    );
}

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
