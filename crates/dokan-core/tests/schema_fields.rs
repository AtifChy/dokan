//! Named-field coverage for Scoop schema.json at e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f.
//! This deliberately does not claim complete JSON Schema validation.
use dokan_core::{
    Architecture, Error, LoadedManifest,
    manifest::updates::{CheckVersion, HashSources, SourceForge},
};
use serde_json::json;

#[test]
fn every_named_root_field_is_represented_and_typed_without_unknown_fallback() {
    let loaded =
        LoadedManifest::from_slice("app", include_bytes!("fixtures/schema-fields.json")).unwrap();
    let fields = [
        "$schema",
        "_comment",
        "##",
        "architecture",
        "autoupdate",
        "bin",
        "persist",
        "checkver",
        "cookie",
        "depends",
        "description",
        "env_add_path",
        "env_set",
        "extract_dir",
        "extract_to",
        "hash",
        "homepage",
        "innosetup",
        "installer",
        "license",
        "notes",
        "post_install",
        "post_uninstall",
        "pre_install",
        "pre_uninstall",
        "psmodule",
        "shortcuts",
        "suggest",
        "uninstaller",
        "url",
        "version",
    ];
    assert_eq!(loaded.document().as_object().unwrap().len(), fields.len());
    for field in fields {
        assert!(
            loaded.document().get(field).is_some(),
            "missing fixture field {field}"
        );
    }
    let recipe = loaded.manifest();
    let report = loaded.info();
    assert!(
        report.unknown_fields.is_empty(),
        "{:?}",
        report.unknown_fields
    );
    assert_eq!(
        recipe.schema.as_deref(),
        Some("https://example.com/schema.json")
    );
    assert!(recipe.comments.is_some() && recipe.legacy_comments.is_some());
    assert_eq!(
        recipe.cookie.as_ref().unwrap()["session"],
        "synthetic-test-value"
    );
    assert_eq!(report.license.as_ref().unwrap().identifier, "MIT");
    assert_eq!(report.dependencies, ["main/git"]);
    assert_eq!(report.persist[1].source, "data");
    assert_eq!(report.persist[1].target, "saved-data");
    assert_eq!(report.notes, ["Literal note"]);
    assert_eq!(report.suggestions["feature"], ["helper"]);
    assert_eq!(
        report.psmodule.as_ref().unwrap().name.as_deref(),
        Some("Module")
    );
    let root = &report.installation["default"];
    assert_eq!(
        root.installer
            .as_ref()
            .unwrap()
            .args
            .as_ref()
            .unwrap()
            .as_slice(),
        ["/quiet", ""]
    );
    assert_eq!(
        root.uninstaller.as_ref().unwrap().file.as_deref(),
        Some("uninstall.exe")
    );
    assert_eq!(root.shortcuts[0].icon.as_deref(), Some("app.ico"));
    assert_eq!(report.installation["64bit"].binaries[0].path, "x64.exe");
    // A hash-only branch must inherit the root URL, never the root hash.
    assert_eq!(
        report.downloads["arm64"].urls,
        ["https://example.com/app.zip"]
    );
    assert!(report.script_hooks.contains(&"checkver.script".into()));
    let update = recipe.autoupdate.as_ref().unwrap();
    let Some(HashSources::One(hash)) = &update.fields.hash else {
        panic!("expected object hash source")
    };
    assert_eq!(hash.jp.as_deref(), Some("$.hash"));
    assert_eq!(hash.jsonpath.as_deref(), Some("$.hash"));
    assert_eq!(hash.algorithm.as_deref(), Some("sha256"));
    assert!(matches!(
        update.architecture[&Architecture::X64].hash,
        Some(HashSources::Many(_))
    ));
}

#[test]
fn sourceforge_supports_string_and_object_forms() {
    for value in [json!("app"), json!({"project":"app", "path":"/releases"})] {
        let document = json!({"version":"1", "checkver":{"sourceforge":value}});
        let loaded =
            LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap()).unwrap();
        let Some(CheckVersion::Rules(rules)) = &loaded.manifest().installation.checkver else {
            panic!("expected checkver rules")
        };
        assert!(matches!(
            &rules.sourceforge,
            Some(SourceForge::Project(_)) | Some(SourceForge::Details { .. })
        ));
    }
}

#[test]
fn nested_extension_paths_and_architecture_validation_paths_keep_separators() {
    let document = json!({
        "version":"1", "license":{"identifier":"MIT", "custom":true},
        "checkver":{"sourceforge":{"project":"app", "custom":true}},
        "autoupdate":{"architecture":{"arm64":{"hash":[{"url":"$url.sha256", "custom":true}]}}}
    });
    let report = LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap())
        .unwrap()
        .info();
    assert_eq!(
        report.unknown_fields,
        [
            "autoupdate.architecture.arm64.hash[0].custom",
            "checkver.sourceforge.custom",
            "license.custom"
        ]
    );
    let invalid = br#"{"version":"1","autoupdate":{"architecture":{"arm64":{"url":[]}}}}"#;
    assert!(
        matches!(LoadedManifest::from_slice("app", invalid), Err(Error::EmptyStrings { field }) if field == "autoupdate.architecture.arm64.url")
    );
}
