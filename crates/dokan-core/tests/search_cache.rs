use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use dokan_core::{BucketSource, BucketStore, CatalogLimits, Error};
use git2::{Repository, RepositoryInitOptions};

const INDEX_MAGIC: &[u8; 8] = b"DOKANIDX";
const INDEX_FORMAT_VERSION: u32 = 1;

fn write_raw_index(path: &Path, header_bytes: &[u8], rows: &[(&str, &[u8])]) {
    let mut prefix = [0_u8; 16];
    prefix[..8].copy_from_slice(INDEX_MAGIC);
    prefix[8..12].copy_from_slice(&INDEX_FORMAT_VERSION.to_le_bytes());
    prefix[12..16].copy_from_slice(&(header_bytes.len() as u32).to_le_bytes());
    let mut header_crc = crc32fast::Hasher::new();
    header_crc.update(&prefix);
    header_crc.update(header_bytes);

    let mut body = Vec::new();
    body.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for (key, value) in rows {
        body.extend_from_slice(&(key.len() as u32).to_le_bytes());
        body.extend_from_slice(key.as_bytes());
        body.extend_from_slice(&(value.len() as u32).to_le_bytes());
        body.extend_from_slice(value);
    }
    let rows_crc = crc32fast::hash(&body);

    let mut file = Vec::new();
    file.extend_from_slice(&prefix);
    file.extend_from_slice(header_bytes);
    file.extend_from_slice(&header_crc.finalize().to_le_bytes());
    file.extend_from_slice(&rows_crc.to_le_bytes());
    file.extend_from_slice(&body);
    fs::write(path, file).unwrap();
}

/// Reconciliation starts before publication, settles once and stays silent on warm hits.
#[test]
fn observed_refresh_reports_only_actual_index_work() {
    use std::sync::{Arc, Mutex};

    use dokan_core::{SearchCacheEvent, SearchCacheObserver};
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    let events = Arc::new(Mutex::new(Vec::new()));
    let observer: SearchCacheObserver = {
        let events = events.clone();
        let path = cache(&store);
        Arc::new(move |event: SearchCacheEvent<'_>| match event {
            SearchCacheEvent::Started { bucket } => {
                assert_eq!(bucket, "main");
                if events.lock().unwrap().is_empty() {
                    assert!(!path.exists());
                }
                events.lock().unwrap().push("started");
            }
            SearchCacheEvent::Completed { result, .. } => {
                assert!(result.is_ok());
                assert!(path.is_file());
                events.lock().unwrap().push("completed");
            }
        })
    };
    store
        .refresh_search_cache_observed("main", CatalogLimits::default(), Some(observer.clone()))
        .unwrap();
    let warm = store
        .refresh_search_cache_observed("main", CatalogLimits::default(), Some(observer.clone()))
        .unwrap();
    assert_eq!(warm.stats.hits, 1);
    assert_eq!(*events.lock().unwrap(), ["started", "completed"]);
    write(
        &source.join("a.json"),
        r#"{"version":"new","description":"changed"}"#,
    );
    fs::remove_file(source.join("b.json")).unwrap();
    let changed = store
        .refresh_search_cache_observed("main", CatalogLimits::default(), Some(observer.clone()))
        .unwrap();
    assert_eq!(changed.stats.parsed, 1);
    assert_eq!(changed.stats.removed, 1);
    assert_eq!(
        *events.lock().unwrap(),
        ["started", "completed", "started", "completed"]
    );
    fs::write(cache(&store), b"corrupt cache").unwrap();
    let repaired = store
        .refresh_search_cache_observed("main", CatalogLimits::default(), Some(observer))
        .unwrap();
    assert_eq!(repaired.stats.rebuilds, 1);
    assert_eq!(events.lock().unwrap().len(), 6);
}

/// A blocked writer settles its observation and leaves the old index intact during fallback.
#[test]
fn observed_refresh_reports_writer_failure_without_publishing_stale_rows() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use dokan_core::{SearchCacheError, SearchCacheEvent};
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    store
        .refresh_search_cache("main", CatalogLimits::default())
        .unwrap();
    let before = indexed_state(&store);
    write(&source.join("a.json"), r#"{"version":"changed"}"#);
    let guard = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(store.root().join("cache/search/main.lock"))
        .unwrap();
    guard.try_lock_shared().unwrap();
    let events = Arc::new(AtomicUsize::new(0));
    let observer = {
        let events = events.clone();
        Arc::new(move |event: SearchCacheEvent<'_>| {
            if let SearchCacheEvent::Completed { result, .. } = event {
                assert!(matches!(result, Err(SearchCacheError::Busy)));
            }
            events.fetch_add(1, Ordering::SeqCst);
        })
    };
    let report = store
        .refresh_search_cache_observed("main", CatalogLimits::default(), Some(observer))
        .unwrap();
    assert_eq!(events.load(Ordering::SeqCst), 2);
    assert_eq!(report.notices.len(), 1);
    assert_eq!(indexed_state(&store), before);
    assert!(
        report
            .report
            .matches
            .iter()
            .any(|item| item.version == "changed")
    );
}
fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    // Explicit timestamp changes keep tests independent of clock/filesystem
    // granularity. No sleeps or mutation of global process state.
    let next = SystemTime::now() + Duration::from_secs(10 + text.len() as u64);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(next))
        .unwrap();
}
fn local(parent: &Path) -> (BucketStore, PathBuf) {
    let source = parent.join("recipes");
    write(
        &source.join("a.json"),
        r#"{"version":"1","description":"text finder","bin":[["dir/rg.exe","alias.with.dot","--literal"]],"architecture":{"arm64":{"bin":"arm/arm-rg.exe"}},"installer":42}"#,
    );
    write(
        &source.join("b.json"),
        r#"{"version":"2","bin":"helper.exe"}"#,
    );
    let store = BucketStore::new(parent.join("dokan"));
    store
        .add(
            "main",
            BucketSource::Local {
                path: source.clone(),
            },
        )
        .unwrap();
    (store, source)
}

#[test]
fn multi_megabyte_database_reopens_without_using_the_per_row_size_cap() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    let description = "x".repeat(200_000);
    for index in 0..18 {
        write(
            &source.join(format!("large{index}.json")),
            &serde_json::json!({"version":"1","description":description}).to_string(),
        );
    }
    let initial = store
        .search_cached(Some("^main/a$"), CatalogLimits::default())
        .unwrap();
    assert!(initial.notices.is_empty(), "{:?}", initial.notices);
    assert!(fs::metadata(cache(&store)).unwrap().len() > 2 * 1024 * 1024);
    let warm = store
        .search_cached(Some("^main/a$"), CatalogLimits::default())
        .unwrap();
    assert!(warm.notices.is_empty(), "{:?}", warm.notices);
    assert_eq!(warm.stats.hits, 1);
    assert_eq!(warm.stats.parsed, 0);
    assert_eq!(warm.report.matches.len(), 1);
    assert_eq!(warm.report.matches[0].id.name(), "a");
}

#[test]
fn cleanup_and_empty_search_do_not_initialize_an_absent_root() {
    let fixture = tempfile::tempdir().unwrap();
    let store = BucketStore::new(fixture.path().join("absent"));
    store.remove_search_cache("main").unwrap();
    let report = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(report.report.matches.is_empty());
    assert!(report.notices.is_empty());
    assert!(!store.root().exists());
}

#[test]
fn targeted_refresh_does_not_open_unrelated_missing_buckets() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, _) = local(fixture.path());
    let other = fixture.path().join("other");
    fs::create_dir(&other).unwrap();
    store
        .add(
            "other",
            BucketSource::Local {
                path: other.clone(),
            },
        )
        .unwrap();
    fs::remove_dir(&other).unwrap();
    let refreshed = store
        .refresh_search_cache("MAIN", CatalogLimits::default())
        .unwrap();
    assert!(refreshed.notices.is_empty());
    assert_eq!(refreshed.report.matches.len(), 2);
    assert_eq!(refreshed.stats.parsed, 2);
    assert!(matches!(
        store.refresh_search_cache("unknown", CatalogLimits::default()),
        Err(dokan_core::BucketError::Source(Error::UnknownBucket { .. }))
    ));
}

#[test]
fn outdated_schema_rebuilds_without_decoding_old_row_layout() {
    #[derive(serde::Deserialize, serde::Serialize)]
    struct State {
        schema: u32,
        directory: String,
        inventory: String,
        revision: Option<String>,
        count: usize,
    }
    let fixture = tempfile::tempdir().unwrap();
    let (store, _) = local(fixture.path());
    store.search_cached(None, CatalogLimits::default()).unwrap();
    let mut state: State = postcard::from_bytes(&indexed_state(&store)).unwrap();
    assert_eq!(state.schema, 1);
    state.schema = 2;
    let encoded_state = postcard::to_allocvec(&state).unwrap();
    write_raw_index(
        &cache(&store),
        &encoded_state,
        &[("a.json", b"old row format")],
    );
    let rebuilt = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(rebuilt.notices.is_empty(), "{:?}", rebuilt.notices);
    assert_eq!(rebuilt.stats.rebuilds, 1);
    assert_eq!(rebuilt.stats.parsed, 2);
    assert!(rebuilt.report.errors.is_empty());
    assert_eq!(
        store
            .search_cached(None, CatalogLimits::default())
            .unwrap()
            .stats
            .hits,
        1
    );
}

#[test]
fn corrupt_row_paths_and_missing_tables_rebuild_before_returning_results() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    store.search_cached(None, CatalogLimits::default()).unwrap();
    let state = indexed_state(&store);
    for missing in [false, true] {
        if missing {
            let mut bytes = fs::read(cache(&store)).unwrap();
            let header_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
            bytes.truncate(16 + header_len + 4);
            fs::write(cache(&store), bytes).unwrap();
        } else {
            write_raw_index(
                &cache(&store),
                &state,
                &[("../escape.json", b"invalid row")],
            );
        }
        let rebuilt = store.search_cached(None, CatalogLimits::default()).unwrap();
        assert!(rebuilt.notices.is_empty(), "{:?}", rebuilt.notices);
        assert_eq!(rebuilt.stats.parsed, 2);
        assert_eq!(rebuilt.report.matches.len(), 2);
        assert!(rebuilt.report.errors.is_empty());
        assert!(source.join("a.json").is_file());
    }
}

#[test]
fn cached_and_direct_search_share_binary_deduplication() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    write(
        &source.join("b.json"),
        r#"{"version":"2","bin":["dir/tool.exe",["dir/tool.exe","tool.exe"]],"architecture":{"arm64":{"bin":"arm/tool.exe"}}}"#,
    );
    for _ in 0..2 {
        let cached = store
            .search_cached(Some("tool"), CatalogLimits::default())
            .unwrap();
        let direct = store
            .repository()
            .unwrap()
            .search(Some("tool"), CatalogLimits::default())
            .unwrap();
        assert_eq!(cached.report.matches[0].binaries, ["tool.exe"]);
        assert_eq!(
            serde_json::to_value(cached.report.matches).unwrap(),
            serde_json::to_value(direct.matches).unwrap()
        );
    }
}
fn cache(store: &BucketStore) -> PathBuf {
    store.root().join("cache/search/main.idx")
}
fn indexed_state(store: &BucketStore) -> Vec<u8> {
    let bytes = fs::read(cache(store)).unwrap();
    assert_eq!(&bytes[..8], INDEX_MAGIC);
    let header_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    bytes[16..16 + header_len].to_vec()
}
#[path = "support/git_fixture.rs"]
mod git_fixture;

fn commit(repo: &Repository) -> String {
    git_fixture::commit_all(repo, "Cache fixture", "fixture")
}
fn git(parent: &Path) -> (BucketStore, Repository, PathBuf) {
    git_layout(parent, "bucket")
}

/// Commit manifests under bucket/ or directly in the legacy repository root.
fn git_layout(parent: &Path, layout: &str) -> (BucketStore, Repository, PathBuf) {
    let source = parent.join("upstream");
    let repo = Repository::init_opts(
        &source,
        RepositoryInitOptions::new().initial_head("trunk").unwrap(),
    )
    .unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    for name in ["a", "b", "c"] {
        write(
            &source.join(layout).join(format!("{name}.json")),
            r#"{"version":"1"}"#,
        );
    }
    commit(&repo);
    let store = BucketStore::new(parent.join("dokan"));
    store
        .add(
            "main",
            BucketSource::Git {
                repository: source.clone(),
            },
        )
        .unwrap();
    (store, repo, source)
}

/// Even one inventory entry would exhaust the scan budget on a warm hit.
#[test]
fn clean_git_maintenance_skips_inventory_until_the_revision_changes() {
    for layout in ["bucket", ""] {
        let fixture = tempfile::tempdir().unwrap();
        let (store, repo, source) = git_layout(fixture.path(), layout);
        let limits = CatalogLimits::default();
        store.maintain_search_cache("main", limits).unwrap();
        let no_scan = CatalogLimits {
            max_entries: 0,
            ..limits
        };
        let unchanged = store.update("main").unwrap();
        let warm = store
            .maintain_search_cache_after_update(&unchanged, no_scan)
            .unwrap();
        assert_eq!(warm.stats.hits, 1);

        write(&source.join(layout).join("a.json"), r#"{"version":"2"}"#);
        commit(&repo);
        let changed = store.update("main").unwrap();
        assert!(
            store
                .maintain_search_cache_after_update(&changed, no_scan)
                .is_err()
        );
        let refreshed = store
            .maintain_search_cache_after_update(&changed, limits)
            .unwrap();
        assert_eq!(refreshed.stats.parsed, 1);
        assert_eq!(refreshed.stats.reused, 2);
    }
}

#[test]
fn successful_git_refresh_reuses_only_a_clean_error_free_revision_index() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, repository, source) = git(fixture.path());
    let initial = store
        .maintain_search_cache("main", CatalogLimits::default())
        .unwrap();
    assert_eq!(initial.stats.parsed, 3);

    let unchanged = store.update("main").unwrap();
    let warm = store
        .maintain_search_cache_after_update(&unchanged, CatalogLimits::default())
        .unwrap();
    assert_eq!(warm.stats.hits, 1);
    assert_eq!(warm.stats.reused, 3);
    assert_eq!(warm.stats.parsed, 0);

    fs::write(cache(&store), b"corrupt cache").unwrap();
    let repaired = store
        .maintain_search_cache_after_update(&unchanged, CatalogLimits::default())
        .unwrap();
    assert_eq!(repaired.stats.rebuilds, 1);

    write(&source.join("bucket/a.json"), r#"{"version":"2"}"#);
    commit(&repository);
    let changed = store.update("main").unwrap();
    let reconciled = store
        .maintain_search_cache_after_update(&changed, CatalogLimits::default())
        .unwrap();
    assert_eq!(reconciled.stats.parsed, 1);
    assert_eq!(reconciled.stats.reused, 2);

    write(&source.join("bucket/b.json"), "invalid JSON");
    commit(&repository);
    let malformed = store.update("main").unwrap();
    let indexed_search = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert_eq!(indexed_search.report.errors.len(), 1);
    let with_diagnostic = store
        .maintain_search_cache_after_update(&malformed, CatalogLimits::default())
        .unwrap();
    assert_eq!(with_diagnostic.errors.len(), 1);
    let repeat = store
        .maintain_search_cache_after_update(&malformed, CatalogLimits::default())
        .unwrap();
    assert_eq!(repeat.errors.len(), 1);
}

#[test]
fn cached_search_matches_direct_search_without_install_validation() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, _) = local(fixture.path());
    let first = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(first.notices.is_empty(), "{:?}", first.notices);
    assert_eq!(first.stats.parsed, 2);
    assert!(cache(&store).is_file());
    for query in [
        None,
        Some("^rg$"),
        Some("^alias.with.dot$"),
        Some("^arm-rg$"),
        Some("text FINDER"),
        Some("^main/a$"),
    ] {
        let direct = store
            .repository()
            .unwrap()
            .search(query, CatalogLimits::default())
            .unwrap();
        let cached = store
            .search_cached(query, CatalogLimits::default())
            .unwrap();
        assert!(cached.notices.is_empty(), "{:?}", cached.notices);
        assert_eq!(cached.stats.hits, 1);
        assert_eq!(cached.stats.parsed, 0);
        assert_eq!(
            serde_json::to_value(direct.matches).unwrap(),
            serde_json::to_value(cached.report.matches).unwrap()
        );
    }
    assert!(
        store
            .repository()
            .unwrap()
            .load(&"a".parse().unwrap())
            .is_err()
    );
}

#[test]
fn cached_search_prioritizes_package_names_over_binary_matches() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    write(&source.join("rg-name.json"), r#"{"version":"3"}"#);
    write(&source.join("rg.json"), r#"{"version":"4"}"#);
    let direct = store
        .repository()
        .unwrap()
        .search(Some("rg"), CatalogLimits::default())
        .unwrap();
    let cached = store
        .search_cached(Some("rg"), CatalogLimits::default())
        .unwrap();
    let names = |matches: &[dokan_core::SearchMatch]| {
        matches
            .iter()
            .map(|item| item.id.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&direct.matches),
        ["main/rg", "main/rg-name", "main/a"]
    );
    assert_eq!(names(&cached.report.matches), names(&direct.matches));
}

#[test]
fn local_edits_additions_deletions_and_nested_precedence_reconcile_incrementally() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    store.search_cached(None, CatalogLimits::default()).unwrap();
    write(&source.join("b.json"), r#"{"version":"a new version"}"#);
    write(&source.join("nested/c.json"), r#"{"version":"nested"}"#);
    let changed = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert_eq!(changed.stats.parsed, 2);
    assert_eq!(changed.stats.reused, 1);
    write(&source.join("c.json"), r#"{"version":"flat"}"#);
    fs::remove_file(source.join("a.json")).unwrap();
    let changed = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert_eq!(changed.stats.parsed, 1);
    assert_eq!(changed.stats.removed, 2); // a and displaced nested/c
    assert_eq!(
        changed
            .report
            .matches
            .iter()
            .map(|item| item.version.as_str())
            .collect::<Vec<_>>(),
        ["a new version", "flat"]
    );
    write(&source.join("other/c.json"), r#"{"version":"ambiguous"}"#);
    fs::remove_file(source.join("c.json")).unwrap();
    assert!(matches!(
        store.search_cached(None, CatalogLimits::default()),
        Err(dokan_core::BucketError::Source(
            Error::AmbiguousManifest { .. }
        ))
    ));
}

#[test]
fn git_refresh_updates_changed_and_renamed_rows_and_deletes_removed_rows() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, repo, source) = git(fixture.path());
    let initial = store
        .refresh_search_cache("main", CatalogLimits::default())
        .unwrap();
    assert_eq!(initial.stats.parsed, 3);
    let before = indexed_state(&store);
    write(&source.join("bucket/a.json"), r#"{"version":"2"}"#);
    fs::remove_file(source.join("bucket/b.json")).unwrap();
    fs::rename(source.join("bucket/c.json"), source.join("bucket/d.json")).unwrap();
    let revision = commit(&repo);
    assert_eq!(
        store.update("main").unwrap().revision.as_deref(),
        Some(revision.as_str())
    );
    let updated = store
        .refresh_search_cache("main", CatalogLimits::default())
        .unwrap();
    assert!(updated.notices.is_empty(), "{:?}", updated.notices);
    assert_eq!(updated.stats.parsed, 2);
    assert_eq!(updated.stats.removed, 2);
    assert!(updated.stats.git_changed_paths >= 3);
    assert_ne!(indexed_state(&store), before);
    assert_eq!(
        updated
            .report
            .matches
            .iter()
            .map(|item| (item.id.name(), item.version.as_str()))
            .collect::<Vec<_>>(),
        [("a", "2"), ("d", "1")]
    );
    assert_eq!(
        store
            .search_cached(None, CatalogLimits::default())
            .unwrap()
            .stats
            .parsed,
        0
    );
}

#[test]
fn git_diff_invalidates_changed_content_even_when_file_stamp_is_preserved() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, _, _) = git(fixture.path());
    store
        .refresh_search_cache("main", CatalogLimits::default())
        .unwrap();
    let checkout = store.root().join("buckets/main");
    let file = checkout.join("bucket/a.json");
    let before = fs::metadata(&file).unwrap();
    fs::write(&file, br#"{"version":"2"}"#).unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(before.modified().unwrap()))
        .unwrap();
    let after = fs::metadata(&file).unwrap();
    assert_eq!(before.len(), after.len());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
    assert_eq!(before.created().ok(), after.created().ok());
    let repo = Repository::open(checkout).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("bucket/a.json")).unwrap();
    index.write().unwrap();
    drop(index);
    commit(&repo);
    let result = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(result.notices.is_empty(), "{:?}", result.notices);
    assert_eq!(result.stats.git_changed_paths, 1);
    assert_eq!(result.stats.parsed, 1);
    assert_eq!(result.stats.reused, 2);
    assert_eq!(result.report.matches[0].version, "2");
}

#[test]
fn malformed_json_diagnostics_are_cached_but_recipe_schema_is_not_enforced() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    write(&source.join("bad.json"), "not JSON");
    for expected_hits in [0, 1] {
        let result = store.search_cached(None, CatalogLimits::default()).unwrap();
        assert_eq!(result.stats.hits, expected_hits);
        assert_eq!(result.report.errors.len(), 1);
        assert_eq!(result.report.matches.len(), 2);
        assert!(result.report.errors[0].to_string().contains("main/bad"));
    }
    write(
        &source.join("bad.json"),
        r#"{"version":42,"license":false,"installer":42}"#,
    );
    let repaired = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert_eq!(repaired.stats.parsed, 1);
    assert!(repaired.report.errors.is_empty());
    assert_eq!(
        repaired
            .report
            .matches
            .iter()
            .find(|item| item.id.name() == "bad")
            .unwrap()
            .version,
        ""
    );
}

#[test]
fn corrupt_database_and_corrupt_rows_rebuild_without_losing_source() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    store.search_cached(None, CatalogLimits::default()).unwrap();
    fs::write(cache(&store), b"not a database").unwrap();
    let result = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(result.notices.is_empty(), "{:?}", result.notices);
    assert_eq!(result.stats.parsed, 2);
    write_raw_index(&cache(&store), b"invalid postcard", &[]);
    let result = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(result.notices.is_empty(), "{:?}", result.notices);
    assert_eq!(result.stats.parsed, 2);
    assert!(source.join("a.json").is_file());
    assert!(
        fs::read_dir(store.root().join("cache/search"))
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().starts_with("corrupt-"))
    );
}

#[test]
fn busy_cache_falls_back_to_fresh_metadata_and_shared_readers_can_use_cache() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    store.search_cached(None, CatalogLimits::default()).unwrap();
    let lease = fs::File::options()
        .read(true)
        .write(true)
        .open(store.root().join("cache/search/main.lock"))
        .unwrap();
    lease.try_lock_shared().unwrap();
    assert_eq!(
        store
            .search_cached(None, CatalogLimits::default())
            .unwrap()
            .stats
            .hits,
        1
    );
    write(
        &source.join("b.json"),
        r#"{"version":"fresh despite lease"}"#,
    );
    let fallback = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(!fallback.notices.is_empty());
    assert_eq!(fallback.report.matches[1].version, "fresh despite lease");
    drop(lease);
    assert_eq!(
        store
            .search_cached(None, CatalogLimits::default())
            .unwrap()
            .stats
            .parsed,
        1
    );
}

#[test]
fn warm_cache_still_enforces_discovery_limits_and_removal_cleans_only_owned_cache() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(
        store
            .search_cached(
                None,
                CatalogLimits {
                    max_manifests: 1,
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert!(store.remove_search_cache("../escape").is_err());
    store.remove("main").unwrap();
    store.remove_search_cache("main").unwrap();
    assert!(!cache(&store).exists());
    assert!(source.join("a.json").exists());
    assert!(
        store
            .search_cached(None, CatalogLimits::default())
            .unwrap()
            .report
            .matches
            .is_empty()
    );
}

#[cfg(windows)]
#[test]
fn warm_cache_never_opens_recipe_files_and_failed_reindex_preserves_old_transaction() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    store.search_cached(None, CatalogLimits::default()).unwrap();
    let before = indexed_state(&store);
    let guard = fs::File::options()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(source.join("a.json"))
        .unwrap();
    let cached = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(cached.notices.is_empty());
    assert_eq!(cached.stats.hits, 1);
    assert!(
        store
            .repository()
            .unwrap()
            .search(None, CatalogLimits::default())
            .unwrap()
            .errors
            .len()
            == 1
    );
    write(
        &source.join("b.json"),
        r#"{"version":"must not commit while another source fails"}"#,
    );
    // Change a's inventory while its bytes are locked, forcing a real reindex.
    fs::File::set_times(
        &guard,
        fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(200)),
    )
    .unwrap();
    let failed = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(!failed.notices.is_empty());
    assert_eq!(indexed_state(&store), before);
    drop(guard);
    let repaired = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(repaired.notices.is_empty());
    assert_eq!(repaired.stats.parsed, 2);
}

#[cfg(windows)]
#[test]
fn cache_directory_reparse_points_are_not_followed() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, _) = local(fixture.path());
    let outside = fixture.path().join("outside");
    fs::create_dir(&outside).unwrap();
    write(&outside.join("keep"), "user");
    fs::create_dir_all(store.root().join("cache")).unwrap();
    junction::create(&outside, store.root().join("cache/search")).unwrap();
    let result = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert!(!result.notices.is_empty());
    assert_eq!(result.report.matches.len(), 2);
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"user");
    assert!(!outside.join("main.idx").exists());
    junction::delete(store.root().join("cache/search")).unwrap();
}

/// Compare direct reads, index construction and reopened hits on one owned fixture.
#[test]
#[ignore = "local release benchmark with 4096 manifest files"]
fn search_disk_benchmark() {
    use std::time::Instant;

    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .without_time()
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("recipes");
    fs::create_dir(&source).unwrap();
    let padding = "x".repeat(3000);
    for index in 0..4096 {
        let manifest = serde_json::json!({
            "version": "opaque-release-1",
            "description": "Example utility",
            "bin": [["bin/tool.exe", if index % 16 == 0 { "needle" } else { "tool" }, "--literal"]],
            "extension": padding,
        });
        fs::write(
            source.join(format!("app{index:04}.json")),
            manifest.to_string(),
        )
        .unwrap();
    }
    let store = BucketStore::new(fixture.path().join("dokan"));
    store
        .add("main", BucketSource::Local { path: source })
        .unwrap();
    let repository = store.repository().unwrap();
    let limits = CatalogLimits::default();
    let started = Instant::now();
    let direct = repository.search(Some("needle"), limits).unwrap();
    let direct_elapsed = started.elapsed();
    assert!(direct.errors.is_empty());
    assert_eq!(direct.matches.len(), 256);
    let started = Instant::now();
    let initial = store.search_cached(Some("needle"), limits).unwrap();
    let initial_elapsed = started.elapsed();
    assert!(initial.notices.is_empty());
    assert!(initial.report.errors.is_empty());
    assert_eq!(initial.stats.parsed, 4096);
    let mut warm_times = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        let warm = store.search_cached(Some("needle"), limits).unwrap();
        warm_times.push(started.elapsed());
        assert!(warm.notices.is_empty());
        assert!(warm.report.errors.is_empty());
        assert_eq!(warm.stats.parsed, 0);
        assert_eq!(warm.stats.hits, 1);
        assert_eq!(
            serde_json::to_value(&warm.report.matches).unwrap(),
            serde_json::to_value(&direct.matches).unwrap()
        );
    }
    println!(
        "4096 manifests, direct={direct_elapsed:?}, initial_index={initial_elapsed:?}, reopened_hits={warm_times:?}"
    );
    let started = Instant::now();
    let maintenance = store.maintain_search_cache("main", limits).unwrap();
    println!("Maintenance without matches: {:?}", started.elapsed());
    assert_eq!(maintenance.stats.hits, 1);
    assert!(maintenance.errors.is_empty());
    // Idle alone does not guarantee that Windows evicts filesystem cache pages.
    std::thread::sleep(Duration::from_secs(30));
    let started = Instant::now();
    let after_idle = store.search_cached(Some("needle"), limits).unwrap();
    let idle_elapsed = started.elapsed();
    assert!(after_idle.notices.is_empty());
    assert!(after_idle.report.errors.is_empty());
    assert_eq!(after_idle.stats.hits, 1);
    assert_eq!(after_idle.stats.parsed, 0);
    assert_eq!(
        serde_json::to_value(&after_idle.report.matches).unwrap(),
        serde_json::to_value(&direct.matches).unwrap()
    );
    println!("Existing index after 30 seconds idle: {idle_elapsed:?}");
}

/// Maintenance preserves diagnostics through cold, warm and fallback paths.
#[test]
fn maintenance_preserves_diagnostics_without_search_results() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, source) = local(fixture.path());
    write(&source.join("broken.json"), "invalid JSON");
    let cold = store
        .maintain_search_cache("main", CatalogLimits::default())
        .unwrap();
    assert_eq!(cold.stats.parsed, 3);
    assert_eq!(cold.errors.len(), 1);
    let warm = store
        .maintain_search_cache("main", CatalogLimits::default())
        .unwrap();
    assert_eq!(warm.stats.hits, 1);
    assert_eq!(warm.errors[0].to_string(), cold.errors[0].to_string());
    let search = store.search_cached(None, CatalogLimits::default()).unwrap();
    assert_eq!(search.report.matches.len(), 2);
    assert_eq!(
        search.report.errors[0].to_string(),
        cold.errors[0].to_string()
    );
    fs::write(cache(&store), "corrupt").unwrap();
    let rebuilt = store
        .maintain_search_cache("main", CatalogLimits::default())
        .unwrap();
    assert_eq!(rebuilt.stats.rebuilds, 1);
    assert_eq!(rebuilt.errors.len(), 1);
    store.remove_search_cache("main").unwrap();
    fs::create_dir(cache(&store)).unwrap();
    let fallback = store
        .maintain_search_cache("main", CatalogLimits::default())
        .unwrap();
    assert!(!fallback.notices.is_empty());
    assert_eq!(fallback.errors.len(), 1);
}

#[test]
fn quarantine_pruning_caps_repeated_corruptions_and_preserves_live_indexes() {
    use std::time::{Duration, SystemTime};

    let fixture = tempfile::tempdir().unwrap();
    let (store, _repo, _source) = git(fixture.path());
    store
        .maintain_search_cache("main", CatalogLimits::default())
        .unwrap();
    let dir = cache(&store).parent().unwrap().to_owned();

    // Repeated corruptions cap quarantined files at 4 automatically.
    for _ in 0..7 {
        fs::write(cache(&store), b"corrupt").unwrap();
        let rebuilt = store
            .maintain_search_cache("main", CatalogLimits::default())
            .unwrap();
        assert_eq!(rebuilt.stats.rebuilds, 1);
    }
    let count_quarantined = || {
        fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("corrupt-"))
            .count()
    };
    assert!(count_quarantined() <= 4, "count={}", count_quarantined());
    assert!(cache(&store).is_file());

    // Remove the automatic quarantine files before testing explicit timestamp/count pruning.
    assert_eq!(store.prune_search_cache_quarantine(None, 0).unwrap(), 4);
    assert_eq!(count_quarantined(), 0);
    assert!(cache(&store).is_file());

    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(20_000);
    let old_file = dir.join("corrupt-old");
    let fresh_file = dir.join("corrupt-fresh");
    fs::File::create(&old_file)
        .unwrap()
        .set_modified(now - Duration::from_secs(3600))
        .unwrap();
    fs::File::create(&fresh_file)
        .unwrap()
        .set_modified(now - Duration::from_secs(60))
        .unwrap();
    let removed = store
        .prune_search_cache_quarantine_at(Some(Duration::from_secs(1800)), 1, now)
        .unwrap();
    assert_eq!(removed, 1);
    assert!(!old_file.exists());
    assert!(fresh_file.exists());
    assert_eq!(count_quarantined(), 1);
    assert!(cache(&store).is_file());
}
