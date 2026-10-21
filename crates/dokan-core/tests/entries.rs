//! Regression coverage for the public manifest-loading and normalization boundary.

use dokan_core::{
    Error, LoadedManifest, ManifestInfo,
    manifest::{BinaryInfo, PersistInfo},
};
use serde_json::{Value, json};

fn load(field: &str, value: Value) -> Result<LoadedManifest, Error> {
    let mut document = json!({"version":"1"});
    document[field] = value;
    LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap())
}

fn info(field: &str, value: Value) -> ManifestInfo {
    load(field, value).unwrap().info()
}

#[test]
fn scalar_singleton_list_and_single_path_tuple_have_equivalent_results() {
    for (field, path) in [("bin", "app.exe"), ("persist", "settings")] {
        let scalar = info(field, json!(path));
        assert_eq!(
            scalar,
            info(field, json!([path])),
            "{field}: flat singleton"
        );
        assert_eq!(
            scalar,
            info(field, json!([[path]])),
            "{field}: nested singleton"
        );
    }
}

#[test]
fn flat_binary_list_is_two_binaries_while_nested_pair_is_one_aliased_binary() {
    let flat = info("bin", json!(["app.exe", "myapp"]));
    assert_eq!(
        flat.installation["default"].binaries,
        vec![
            BinaryInfo {
                path: "app.exe".into(),
                alias: None,
                arguments: None
            },
            BinaryInfo {
                path: "myapp".into(),
                alias: None,
                arguments: None
            },
        ]
    );

    let nested = info("bin", json!([["app.exe", "myapp"]]));
    assert_eq!(
        nested.installation["default"].binaries,
        vec![BinaryInfo {
            path: "app.exe".into(),
            alias: Some("myapp".into()),
            arguments: None
        },]
    );
}

#[test]
fn mixed_binary_entries_preserve_order_aliases_and_argument_text() {
    let arguments = r#" --config "folder with spaces\config.json" --portable "#;
    let report = info(
        "bin",
        json!([
            ["app.exe", "myapp", arguments],
            "helper.exe",
            ["empty.exe", "empty", ""],
            "helper.exe"
        ]),
    );
    assert_eq!(
        report.installation["default"].binaries,
        vec![
            BinaryInfo {
                path: "app.exe".into(),
                alias: Some("myapp".into()),
                arguments: Some(arguments.into())
            },
            BinaryInfo {
                path: "helper.exe".into(),
                alias: None,
                arguments: None
            },
            BinaryInfo {
                path: "empty.exe".into(),
                alias: Some("empty".into()),
                arguments: Some(String::new())
            },
            BinaryInfo {
                path: "helper.exe".into(),
                alias: None,
                arguments: None
            },
        ]
    );
    // Empty arguments must survive serialization rather than becoming absent.
    let json = serde_json::to_value(report).unwrap();
    let binaries = &json["installation"]["default"]["binaries"];
    assert!(binaries[1].get("alias").is_none());
    assert!(binaries[1].get("arguments").is_none());
    assert_eq!(binaries[2]["arguments"], "");
}

#[test]
fn persistence_defaults_targets_and_preserves_explicit_mapping_direction() {
    let report = info(
        "persist",
        json!([
            "settings",
            ["default-config.json", "config.json"],
            ["cache"],
            "settings"
        ]),
    );
    assert_eq!(
        report.persist,
        vec![
            PersistInfo {
                source: "settings".into(),
                target: "settings".into()
            },
            PersistInfo {
                source: "default-config.json".into(),
                target: "config.json".into()
            },
            PersistInfo {
                source: "cache".into(),
                target: "cache".into()
            },
            PersistInfo {
                source: "settings".into(),
                target: "settings".into()
            },
        ]
    );
    assert_eq!(
        info("persist", json!(["a", "b"])).persist,
        vec![
            PersistInfo {
                source: "a".into(),
                target: "a".into()
            },
            PersistInfo {
                source: "b".into(),
                target: "b".into()
            },
        ]
    );
}

#[test]
fn invalid_entry_lengths_and_blank_required_values_fail_before_normalization() {
    for field in ["bin", "persist"] {
        for value in [
            json!([]),
            json!([[]]),
            json!(""),
            json!("  "),
            json!([""]),
            json!([[""]]),
            json!([["path", " "]]),
        ] {
            assert!(
                matches!(load(field, value.clone()), Err(Error::InvalidField { .. })),
                "accepted {field}: {value}"
            );
        }
    }
    for (field, value) in [
        ("bin", json!([["path", "alias", "args", "extra"]])),
        ("persist", json!([["source", "target", "extra"]])),
    ] {
        assert!(matches!(
            load(field, value),
            Err(Error::InvalidField { .. })
        ));
    }
}

#[test]
fn wrong_entry_types_are_rejected_while_null_means_an_absent_optional_field() {
    for field in ["bin", "persist"] {
        for value in [
            json!(42),
            json!(true),
            json!({"path":"app.exe"}),
            json!([null]),
            json!([false]),
            json!([["path", 42]]),
            json!([[["path"]]]),
        ] {
            assert!(
                matches!(load(field, value.clone()), Err(Error::Json(_))),
                "accepted {field}: {value}"
            );
        }
        let report = info(field, Value::Null);
        if field == "bin" {
            assert!(report.installation["default"].binaries.is_empty());
        } else {
            assert!(report.persist.is_empty());
        }
    }
}

#[test]
fn architecture_binary_overrides_replace_the_complete_property() {
    let document = json!({
        "version":"1",
        "bin":[["root.exe", "app", "--root"], "helper.exe"],
        "architecture":{
            "64bit":{"url":"https://example.com/x64.zip"},
            "arm64":{"bin":[["arm.exe", "app"]]}
        }
    });
    let report = LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap())
        .unwrap()
        .info();
    assert_eq!(
        report.installation["64bit"].binaries,
        report.installation["default"].binaries
    );
    assert_eq!(
        report.installation["arm64"].binaries,
        vec![BinaryInfo {
            path: "arm.exe".into(),
            alias: Some("app".into()),
            arguments: None
        },]
    );

    let invalid = json!({"version":"1", "architecture":{"arm64":{"bin":[["path", " "]]}}});
    assert!(
        matches!(LoadedManifest::from_slice("app", &serde_json::to_vec(&invalid).unwrap()), Err(Error::InvalidField { field, .. }) if field == "architecture.arm64.bin[0]")
    );
}
