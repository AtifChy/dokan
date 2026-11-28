use std::{fs, path::Path};

use dokan_core::{CatalogLimits, Error, LocalRepository};
use tempfile::TempDir;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn binary_stems_filenames_and_aliases_match_without_duplicate_results() {
    let fixture = TempDir::new().unwrap();
    write(
        &fixture.path().join("app.json"),
        r#"{
        "version":"1", "bin":["dir/tool.exe",["dir/tool.exe","tool.exe"]],
        "architecture":{"arm64":{"bin":["arm/tool.exe",["other.exe","tool.exe"]]}}
    }"#,
    );
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", fixture.path()).unwrap();
    for query in ["^tool$", "^tool\\.exe$"] {
        let report = repository
            .search(Some(query), CatalogLimits::default())
            .unwrap();
        assert!(report.errors.is_empty());
        assert_eq!(report.matches.len(), 1);
        assert_eq!(report.matches[0].binaries, ["tool.exe"]);
    }
}

#[test]
fn search_never_matches_file_extensions_of_binaries() {
    let fixture = TempDir::new().unwrap();
    write(
        &fixture.path().join("pkg.json"),
        r#"{"version":"1","bin":["tool.exe","tool.bat"]}"#,
    );
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", fixture.path()).unwrap();
    assert!(
        repository
            .search(Some("^bat$"), CatalogLimits::default())
            .unwrap()
            .matches
            .is_empty()
    );
    let result = repository
        .search(Some("^tool$"), CatalogLimits::default())
        .unwrap();
    assert!(result.errors.is_empty());
    assert_eq!(result.matches.len(), 1);
    assert_eq!(result.matches[0].binaries, ["tool.exe", "tool.bat"]);
}

#[test]
fn pattern_length_and_nesting_limits_fail_without_initializing_storage() {
    let repository = LocalRepository::new();
    assert!(matches!(
        repository.search(Some(&"x".repeat(4097)), CatalogLimits::default()),
        Err(Error::CatalogLimit {
            resource: "query bytes",
            ..
        })
    ));
    let nested = format!("{}x{}", "(".repeat(150), ")".repeat(150));
    assert!(matches!(
        repository.search(Some(&nested), CatalogLimits::default()),
        Err(Error::SearchPattern(_))
    ));
}

#[cfg(windows)]
#[test]
fn modern_bucket_directory_junction_is_rejected_during_registration() {
    let fixture = TempDir::new().unwrap();
    let source = fixture.path().join("source");
    let outside = fixture.path().join("outside");
    fs::create_dir(&source).unwrap();
    write(&outside.join("keep.json"), r#"{"version":"keep"}"#);
    junction::create(&outside, source.join("bucket")).unwrap();
    let mut repository = LocalRepository::new();
    assert!(matches!(
        repository.add_bucket("main", &source),
        Err(Error::BucketEntryLink { .. })
    ));
    assert!(repository.buckets().is_empty());
    assert_eq!(
        fs::read_to_string(outside.join("keep.json")).unwrap(),
        r#"{"version":"keep"}"#
    );
    junction::delete(source.join("bucket")).unwrap();
}

#[test]
fn search_handles_modern_legacy_nested_recipes_and_registration_priority() {
    let fixture = TempDir::new().unwrap();
    let main = fixture.path().join("main");
    let extras = fixture.path().join("extras");
    write(
        &main.join("bucket/r/ripgrep.json"),
        r#"{"version":"14","description":"Fast text finder","bin":[["rg.exe","find-text","--literal"]],"architecture":{"arm64":{"bin":"arm\\rg-arm.exe"}}}"#,
    );
    write(&main.join("ripgrep.json"), "outside selected modern layout");
    write(&extras.join("ripgrep.json"), r#"{"version":"15"}"#);
    write(&extras.join("alpha.json"), r#"{"version":"opaque"}"#);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", &main).unwrap();
    repository.add_bucket("extras", &extras).unwrap();
    // A nested match in the first bucket wins over a flat match in the second.
    assert_eq!(
        repository
            .load(&"RIPGREP".parse().unwrap())
            .unwrap()
            .id()
            .to_string(),
        "main/ripgrep"
    );
    assert_eq!(
        repository
            .load(&"extras/ripgrep".parse().unwrap())
            .unwrap()
            .manifest()
            .manifest()
            .version,
        "15"
    );
    let all = repository.search(None, CatalogLimits::default()).unwrap();
    assert_eq!(
        all.matches
            .iter()
            .map(|m| m.id.to_string())
            .collect::<Vec<_>>(),
        ["main/ripgrep", "extras/alpha", "extras/ripgrep"]
    );
    for pattern in [
        "^RIPGREP$",
        "^main/ripgrep$",
        "^rg$",
        "^find-text$",
        "rg-arm",
    ] {
        let result = repository
            .search(Some(pattern), CatalogLimits::default())
            .unwrap();
        assert!(result.errors.is_empty());
        assert!(
            result
                .matches
                .iter()
                .any(|m| m.id.to_string() == "main/ripgrep"),
            "no match for {pattern}"
        );
    }
    assert!(
        repository
            .search(Some("^absent$"), CatalogLimits::default())
            .unwrap()
            .matches
            .is_empty()
    );
    assert!(matches!(
        repository.search(Some("["), CatalogLimits::default()),
        Err(Error::SearchPattern(_))
    ));
}

#[test]
fn search_prioritizes_package_names_then_qualified_names_then_binaries() {
    let fixture = TempDir::new().unwrap();
    let main = fixture.path().join("main");
    let extras = fixture.path().join("extras");
    write(&main.join("tool.json"), r#"{"version":"1","bin":"rg.exe"}"#);
    write(&main.join("rg-z.json"), r#"{"version":"1"}"#);
    write(&main.join("rg.json"), r#"{"version":"1"}"#);
    write(&extras.join("rg-a.json"), r#"{"version":"1"}"#);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", &main).unwrap();
    repository.add_bucket("extras", &extras).unwrap();

    let names_first = repository
        .search(Some("rg"), CatalogLimits::default())
        .unwrap();
    assert_eq!(
        names_first
            .matches
            .iter()
            .map(|item| item.id.to_string())
            .collect::<Vec<_>>(),
        ["main/rg", "main/rg-z", "extras/rg-a", "main/tool"]
    );

    let qualified = repository
        .search(Some("^main/"), CatalogLimits::default())
        .unwrap();
    assert_eq!(
        qualified
            .matches
            .iter()
            .map(|item| item.id.to_string())
            .collect::<Vec<_>>(),
        ["main/rg", "main/rg-z", "main/tool"]
    );
}

#[test]
fn malformed_recipes_are_reported_alongside_valid_results_without_running_hooks() {
    let fixture = TempDir::new().unwrap();
    write(
        &fixture.path().join("good.json"),
        r#"{"version":"nightly","post_install":"throw 'never execute'","x-data":{"literal":"$version"}}"#,
    );
    write(&fixture.path().join("bad.json"), "not JSON");
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", fixture.path()).unwrap();
    let result = repository.search(None, CatalogLimits::default()).unwrap();
    assert_eq!(result.matches.len(), 1);
    assert_eq!(result.matches[0].id.to_string(), "main/good");
    assert!(
        matches!(&result.errors[0], Error::PackageManifest { package, .. } if package == "main/bad")
    );
}

#[test]
fn search_does_not_load_or_validate_installation_recipes() {
    let fixture = TempDir::new().unwrap();
    let document = serde_json::json!({
        "version":"opaque/version", "description":"Find this tool",
        "bin":["folder/tool.exe", ["other.exe", "my-alias", {"not":"an argument string"}]],
        "architecture":{"arm64":{"bin":"arm/arm-tool.exe", "installer":42}},
        "license":42, "hash":{"invalid":"hash"}, "depends":true,
        "persist":{}, "installer":42, "post_install":{"not":"a script"},
        "autoupdate":{"bin":42}, "extension":{"keep":"literal"}
    });
    write(&fixture.path().join("tool.json"), &document.to_string());
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", fixture.path()).unwrap();
    assert!(repository.load(&"tool".parse().unwrap()).is_err());
    for query in [None, Some("^tool$"), Some("^my-alias$"), Some("^arm-tool$")] {
        let report = repository.search(query, CatalogLimits::default()).unwrap();
        assert!(report.errors.is_empty(), "{query:?}: {:?}", report.errors);
        assert_eq!(report.matches.len(), 1);
        assert_eq!(report.matches[0].version, "opaque/version");
    }
    assert_eq!(
        fs::read_to_string(fixture.path().join("tool.json")).unwrap(),
        document.to_string()
    );
}

#[test]
fn malformed_or_missing_metadata_is_tolerated_and_escaped_aliases_match() {
    let fixture = TempDir::new().unwrap();
    write(
        &fixture.path().join("partial.json"),
        r#"{"version":42,"description":false,"bin":[null,[],[42,"ali\u0061s"],"tool.exe"],"architecture":{"arm64":42},"installer":false}"#,
    );
    write(
        &fixture.path().join("minimal.json"),
        r#"{"bin":42,"architecture":false}"#,
    );
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", fixture.path()).unwrap();
    let result = repository
        .search(Some("^alias$"), CatalogLimits::default())
        .unwrap();
    assert!(result.errors.is_empty());
    assert_eq!(result.matches.len(), 1);
    assert_eq!(result.matches[0].version, "");
    assert_eq!(result.matches[0].description, None);
    assert_eq!(result.matches[0].binaries, ["alias"]);
    let all = repository.search(None, CatalogLimits::default()).unwrap();
    assert!(all.errors.is_empty());
    assert_eq!(all.matches.len(), 2);
}

#[test]
fn metadata_reader_retains_per_file_byte_limit_without_loading_a_manifest() {
    let fixture = TempDir::new().unwrap();
    write(
        &fixture.path().join("large.json"),
        &" ".repeat(1024 * 1024 + 1),
    );
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", fixture.path()).unwrap();
    let result = repository.search(None, CatalogLimits::default()).unwrap();
    assert_eq!(result.errors.len(), 1);
    assert!(
        matches!(&result.errors[0], Error::PackageManifest { source, .. } if matches!(**source, Error::ManifestTooLarge { .. }))
    );
}

#[test]
fn flat_precedence_nested_ambiguity_and_discovery_limits_are_explicit() {
    let fixture = TempDir::new().unwrap();
    write(
        &fixture.path().join("a/app.json"),
        r#"{"version":"nested"}"#,
    );
    write(&fixture.path().join("b/app.json"), r#"{"version":"other"}"#);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", fixture.path()).unwrap();
    assert!(matches!(
        repository.load(&"app".parse().unwrap()),
        Err(Error::AmbiguousManifest { .. })
    ));
    write(&fixture.path().join("app.json"), r#"{"version":"flat"}"#);
    assert_eq!(
        repository
            .search(None, CatalogLimits::default())
            .unwrap()
            .matches[0]
            .version,
        "flat"
    );
    for limits in [
        CatalogLimits {
            max_entries: 0,
            ..CatalogLimits::default()
        },
        CatalogLimits {
            max_depth: 0,
            ..CatalogLimits::default()
        },
        CatalogLimits {
            max_manifests: 0,
            ..CatalogLimits::default()
        },
        CatalogLimits {
            max_manifest_bytes: 1,
            ..CatalogLimits::default()
        },
    ] {
        assert!(matches!(
            repository.search(None, limits),
            Err(Error::CatalogLimit { .. })
        ));
    }
}

#[test]
fn nested_discovery_is_fresh_for_each_lookup_and_resolution() {
    let fixture = TempDir::new().unwrap();
    write(&fixture.path().join("a/app.json"), r#"{"version":"1"}"#);
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", fixture.path()).unwrap();
    assert!(repository.load(&"new".parse().unwrap()).is_err());
    write(
        &fixture.path().join("n/new.json"),
        r#"{"version":"2","depends":"app"}"#,
    );
    assert_eq!(
        repository
            .load(&"new".parse().unwrap())
            .unwrap()
            .manifest()
            .manifest()
            .version,
        "2"
    );
    let graph = repository.resolve(&["new".parse().unwrap()]).unwrap();
    assert_eq!(graph.packages().len(), 2);
    write(
        &fixture.path().join("m/more.json"),
        r#"{"version":"3","depends":"new"}"#,
    );
    assert_eq!(
        repository
            .resolve(&["more".parse().unwrap()])
            .unwrap()
            .packages()
            .len(),
        3
    );
}

#[cfg(windows)]
#[test]
fn recursive_catalog_does_not_follow_junctions() {
    let fixture = TempDir::new().unwrap();
    let bucket = fixture.path().join("bucket");
    let outside = fixture.path().join("outside");
    fs::create_dir(&bucket).unwrap();
    write(&outside.join("app.json"), r#"{"version":"1"}"#);
    junction::create(&outside, bucket.join("escape")).unwrap();
    let mut repository = LocalRepository::new();
    repository.add_bucket("main", &bucket).unwrap();
    assert!(matches!(
        repository.search(None, CatalogLimits::default()),
        Err(Error::BucketEntryLink { .. })
    ));
    junction::delete(bucket.join("escape")).unwrap();
}
