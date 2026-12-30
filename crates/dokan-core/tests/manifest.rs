use dokan_core::{Error, LoadedManifest, MAX_MANIFEST_BYTES};

const PORTABLE: &[u8] = include_bytes!("fixtures/portable.json");
const ARCHITECTURES: &[u8] = include_bytes!("fixtures/architectures.json");

#[test]
fn reads_a_local_manifest_and_derives_its_name() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/portable.json");
    let info = LoadedManifest::from_path(path).unwrap().info();
    assert_eq!(info.name, "portable");
    assert_eq!(info.version, "1.2.3");
    assert_eq!(info.downloads["default"].urls.len(), 1);
    assert!(info.unknown_fields.is_empty());
    assert_eq!(info.license.unwrap().identifier, "MIT");
    assert_eq!(
        info.installation["default"].binaries[0].path,
        "portable.exe"
    );
}

#[test]
fn resolves_architecture_downloads_and_preserves_script_content() {
    let loaded = LoadedManifest::from_slice("app", ARCHITECTURES).unwrap();
    let info = loaded.info();
    assert_eq!(info.version, "2026.10-preview");
    assert_eq!(info.dependencies, ["main/git", "7zip"]);
    assert_eq!(info.downloads["64bit"].urls.len(), 2);
    assert_eq!(info.downloads["64bit"].hashes.len(), 2);
    assert_eq!(
        info.downloads["arm64"].hashes,
        info.downloads["default"].hashes
    );
    assert_eq!(
        info.script_hooks,
        ["architecture.64bit.post_install", "installer.script"]
    );
    assert_eq!(loaded.document()["future_extension"]["nested"][1], true);
    assert_eq!(loaded.document()["persist"], "settings");
}

#[test]
fn separates_unknown_extensions_from_typed_standard_fields() {
    let info = LoadedManifest::from_slice("app", ARCHITECTURES)
        .unwrap()
        .info();
    assert_eq!(info.unknown_fields, ["future_extension"]);
}

#[test]
fn equivalent_key_orders_produce_identical_json() {
    let left = br#"{"version":"nightly","architecture":{"arm64":{"url":"https://example.com/a"},"64bit":{"url":"https://example.com/b"}},"z":1,"a":2}"#;
    let right = br#"{"a":2,"z":1,"architecture":{"64bit":{"url":"https://example.com/b"},"arm64":{"url":"https://example.com/a"}},"version":"nightly"}"#;
    let inspect = |bytes| {
        serde_json::to_string_pretty(&LoadedManifest::from_slice("app", bytes).unwrap().info())
            .unwrap()
    };
    assert_eq!(inspect(left.as_slice()), inspect(right.as_slice()));
}

#[test]
fn normalizes_string_and_array_forms_without_reordering_dependencies() {
    let one = br#"{"version":"1","url":"https://example.com/a","depends":"git"}"#;
    let many = br#"{"version":"1","url":["https://example.com/a"],"depends":["git"]}"#;
    assert_eq!(
        LoadedManifest::from_slice("app", one).unwrap().info(),
        LoadedManifest::from_slice("app", many).unwrap().info()
    );
}

#[test]
fn rejects_invalid_modeled_fields_and_architectures() {
    for json in [
        r#"{"version":1}"#,
        r#"{"description":"missing version"}"#,
        r#"{"version":"1","depends":[false]}"#,
        r#"{"version":"1","architecture":{"mips":{}}}"#,
        r#"{"version":"1","architecture":{"64bit":[]}}"#,
        "not json",
    ] {
        assert!(
            LoadedManifest::from_slice("app", json.as_bytes()).is_err(),
            "accepted {json}"
        );
    }
}

#[test]
fn rejects_empty_versions_and_empty_string_lists() {
    assert!(matches!(
        LoadedManifest::from_slice("app", br#"{"version":" "}"#),
        Err(Error::EmptyVersion)
    ));
    for json in ["{\"version\":\"1\\u00002\"}", "{\"version\":\"1\\n2\"}"] {
        assert!(
            matches!(
                LoadedManifest::from_slice("app", json.as_bytes()),
                Err(Error::InvalidField { field, .. }) if field == "version"
            ),
            "accepted {json}"
        );
    }
    let opaque = LoadedManifest::from_slice(
        "app",
        br#"{"version":"release/with:opaque-version","homepage":"https://example.com","license":"MIT","url":"https://example.com/app.zip"}"#,
    )
    .unwrap();
    assert!(
        opaque
            .validate_schema()
            .unwrap_err()
            .violations()
            .iter()
            .any(|v| { v.path == "version" && v.rule == dokan_core::SchemaRule::InvalidVersion })
    );
    for json in [
        r#"{"version":"1","url":[]}"#,
        r#"{"version":"1","hash":" "}"#,
        r#"{"version":"1","depends":["git",""]}"#,
        r#"{"version":"1","architecture":{"arm64":{"url":""}}}"#,
    ] {
        assert!(matches!(
            LoadedManifest::from_slice("app", json.as_bytes()),
            Err(Error::EmptyStrings { .. })
        ));
    }
}

#[test]
fn rejects_oversized_input_before_parsing() {
    let bytes = vec![b' '; MAX_MANIFEST_BYTES as usize + 1];
    assert!(matches!(
        LoadedManifest::from_slice("app", &bytes),
        Err(Error::ManifestTooLarge { .. })
    ));
}

#[test]
fn read_errors_retain_the_input_path() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/does-not-exist.json");
    assert!(
        matches!(LoadedManifest::from_path(&path), Err(Error::ReadManifest { path: actual, .. }) if actual == path)
    );
}

#[test]
fn preserves_the_original_json_structure() {
    let loaded = LoadedManifest::from_slice("portable", PORTABLE).unwrap();
    assert_eq!(
        loaded.document(),
        &serde_json::from_slice::<serde_json::Value>(PORTABLE).unwrap()
    );
}
