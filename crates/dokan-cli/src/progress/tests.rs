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

/// Exercise actual command dispatch while retaining deterministic terminal capture.
fn run_command(
    progress: &Progress,
    root: &Path,
    args: &[&std::ffi::OsStr],
) -> Result<(), crate::error::CliError> {
    use clap::Parser;
    let mut operands = vec![
        std::ffi::OsString::from("dokan"),
        "--root".into(),
        root.as_os_str().to_owned(),
    ];
    operands.extend(args.iter().map(|value| value.to_os_string()));
    crate::run(crate::cli::Cli::try_parse_from(operands).unwrap(), progress)
}

/// Interactive handlers deliver script text once and do not replay plain confirmations.
#[cfg(windows)]
#[test]
fn interactive_install_uninstall_and_local_bucket_commands_share_one_transcript() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let source = fixture.path().join("recipes");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("sample.json"),
        br#"{"version":"1","url":"http://127.0.0.1:9/data.txt","hash":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad","pre_install":"Write-Host 'recipe-owned line'"}"#,
    )
    .unwrap();
    let (progress, term) = progress_with_size(80, 120);
    run_command(
        &progress,
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "local".as_ref(),
            source.as_os_str(),
            "--local".as_ref(),
        ],
    )
    .unwrap();
    // Seed a verified cache fixture so this command flow makes no HTTP requests.
    let loaded = dokan_core::LoadedManifest::from_path(source.join("sample.json")).unwrap();
    let plan = loaded.plan(dokan_core::Architecture::X64).unwrap();
    let key = dokan_core::CacheKey::from_requirement(&plan.downloads[0].verification).unwrap();
    let cache =
        dokan_core::ArtifactCache::open(&root.join("cache"), dokan_core::CacheOptions::default())
            .unwrap();
    std::fs::write(root.join("cache/artifacts").join(key.to_string()), b"abc").unwrap();
    drop(cache);
    run_command(
        &progress,
        &root,
        &["install".as_ref(), "local/sample".as_ref()],
    )
    .unwrap_or_else(|error| panic!("{error:?}\n{}", term.contents()));
    let text = term.contents();
    assert_eq!(text.matches("recipe-owned line").count(), 1, "{text}");
    assert!(!text.contains("Running pre_install script"), "{text}");
    assert!(!text.contains("Installed sample"), "{text}");
    assert!(
        text.rfind("✔ sample 1").unwrap() < text.find("recipe-owned line").unwrap(),
        "{text}"
    );
    run_command(&progress, &root, &["uninstall".as_ref(), "sample".as_ref()]).unwrap();
    run_command(
        &progress,
        &root,
        &["bucket".as_ref(), "rm".as_ref(), "local".as_ref()],
    )
    .unwrap();
    let text = term.contents();
    assert_eq!(text.matches("Done in").count(), 4, "{text}");
    for duplicate in [
        "Added bucket",
        "Removed bucket",
        "Installed sample",
        "Uninstalled sample",
    ] {
        assert!(!text.contains(duplicate), "{text}");
    }
    assert!(
        dokan_core::InstallStore::open(&root)
            .unwrap()
            .list()
            .unwrap()
            .is_empty()
    );
    assert!(source.join("sample.json").exists());
}

/// Managed clone, explicit refresh and bare update all use the coordinated result path.
#[test]
fn interactive_bucket_clone_refresh_and_bare_update_share_one_transcript() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    let source = fixture.path().join("upstream");
    let repo = git2::Repository::init(&source).unwrap();
    std::fs::create_dir(source.join("bucket")).unwrap();
    std::fs::write(source.join("bucket/sample.json"), br#"{"version":"1"}"#).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("bucket/sample.json")).unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let signature = git2::Signature::now("Fixture", "fixture@example.invalid").unwrap();
    repo.commit(Some("HEAD"), &signature, &signature, "fixture", &tree, &[])
        .unwrap();
    let (progress, term) = progress_with_size(80, 120);
    run_command(
        &progress,
        &root,
        &[
            "bucket".as_ref(),
            "add".as_ref(),
            "main".as_ref(),
            source.as_os_str(),
        ],
    )
    .unwrap();
    run_command(
        &progress,
        &root,
        &["bucket".as_ref(), "update".as_ref(), "main".as_ref()],
    )
    .unwrap();
    run_command(&progress, &root, &["update".as_ref()]).unwrap();
    let text = term.contents();
    assert!(text.contains("[4/4] Updating search index"), "{text}");
    assert_eq!(text.matches("Done in").count(), 3, "{text}");
    assert!(!text.contains("Added bucket"), "{text}");
    assert!(!text.contains("Refreshed main at"), "{text}");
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
    session.finish_with(Outcome::Done(Some("2 packages removed".into())));
    let text = term.contents();
    let mut previous = 0;
    for marker in [
        "✔ first",
        "first stdout",
        "first stderr",
        "✔ second",
        "second stdout",
        "second stderr",
        "Done in",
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
    session.finish(true);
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
            // Right-aligned detail fields end at the same column in every state.
            let active_end =
                console::measure_text_width(&active[..active.find("KiB").unwrap() + 3]);
            let completed_end =
                console::measure_text_width(&completed[..completed.find("cached").unwrap() + 6]);
            assert_eq!(active_end, completed_end, "width {width}");
        }
    }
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
    session.finish(true);
    assert!(!term.contents().contains("script output"));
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
    session.finish(false);
    let text = term.contents();
    assert_eq!(text.matches("fixture blocker").count(), 1, "{text}");
    assert!(text.contains("  │ main/app:"), "{text}");
    assert!(!text.contains("private/bucket"), "{text}");
    assert!(
        text.find("✘ app").unwrap() < text.find("fixture blocker").unwrap(),
        "{text}"
    );
    assert!(!text.contains("Done in"), "{text}");
}

/// Missing packages keep one prefixed error directly beneath each failed removal row.
#[test]
fn missing_package_removal_errors_follow_their_failed_rows() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("root");
    dokan_core::InstallStore::initialize(&root).unwrap();
    let (progress, term) = progress_with_size(30, 100);
    let result = run_command(
        &progress,
        &root,
        &[
            "uninstall".as_ref(),
            "bat".as_ref(),
            "sed".as_ref(),
            "ripgrep".as_ref(),
            "liberationmono-nf".as_ref(),
        ],
    );
    assert!(result.is_err());
    let text = term.contents();
    let mut previous = 0;
    for name in ["bat", "sed", "ripgrep", "liberationmono-nf"] {
        let row = format!("✘ {name}");
        let error = format!("  │ error: '{name}' is not installed");
        let row_position = text[previous..].find(&row).unwrap() + previous;
        let error_position = text[row_position..].find(&error).unwrap() + row_position;
        assert_eq!(text.matches(&row).count(), 1, "{text}");
        assert_eq!(text.matches(&error).count(), 1, "{text}");
        previous = error_position + error.len();
    }
    assert!(
        text[previous..].contains("Failed: 4 package removals"),
        "{text}"
    );
    assert!(!text.contains("Done in"), "{text}");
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
    session.finish(true);
    let text = term.contents();
    assert!(text.contains("✔ second"), "{text}");
    assert!(!text.contains("Done in"), "{text}");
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
        session.finish(false);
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
        || 80,
    )
    .unwrap();
    progress.inner.output.lock().unwrap().writer = Some(Box::new(TerminalWriter(term.clone())));
    let session = progress.session();
    let mut output = dokan_core::ProcessOutput::default();
    output.stdout.tail = b"configured\n".to_vec();
    progress.process_output(&output, true);
    session.finish_with(Outcome::Done(None));
    let formatted = String::from_utf8(term.contents_formatted()).unwrap();
    assert!(formatted.contains("[32m"), "{formatted:?}");
    assert!(formatted.contains("Done"), "{formatted:?}");
    assert!(formatted.contains("[2m"), "{formatted:?}");
    assert!(!formatted.contains("script output:"), "{formatted:?}");
    assert!(formatted.contains("configured"), "{formatted:?}");
}
