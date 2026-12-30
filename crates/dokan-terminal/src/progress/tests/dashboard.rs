use super::*;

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
            messages.push(bar.message());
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
        let message = bar.message();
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
        rows.dashboard.footer.as_ref().unwrap().message()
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
        rows.dashboard.footer.as_ref().unwrap().message()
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
