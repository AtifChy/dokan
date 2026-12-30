//! Named-field coverage and strict schema contract tests for Scoop schema.json
//! pinned at e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f.
use std::collections::BTreeSet;

use dokan_core::{
    Architecture, CookieError, Error, LoadedManifest, SchemaRule,
    manifest::{
        schema::{
            ARCHITECTURE_FIELDS, ARCHITECTURE_KEYS, AUTOUPDATE_ARCH_FIELDS, AUTOUPDATE_FIELDS,
            AUTOUPDATE_INSTALLER_FIELDS, CHECKVER_FIELDS, HASH_EXTRACTION_FIELDS,
            HASH_EXTRACTION_MODES, HASH_EXTRACTION_TYPES, INSTALLER_FIELDS, LICENSE_FIELDS,
            PSMODULE_FIELDS, ROOT_FIELDS, SOURCEFORGE_FIELDS, UNINSTALLER_FIELDS,
        },
        updates::{CheckVersion, HashSources, SourceForge},
    },
    manifest_cookie_headers,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn keys(object: &serde_json::Map<String, Value>) -> BTreeSet<&str> {
    object.keys().map(String::as_str).collect()
}

fn set<'a>(items: &[&'a str]) -> BTreeSet<&'a str> {
    items.iter().copied().collect()
}

fn schema_enum(value: &Value) -> BTreeSet<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect()
}

fn strict_violations(document: Value) -> Vec<(String, SchemaRule)> {
    let loaded =
        LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap()).unwrap();
    loaded
        .validate_schema()
        .unwrap_err()
        .violations()
        .iter()
        .map(|v| (v.path.clone(), v.rule))
        .collect()
}

fn base_valid() -> Value {
    json!({
        "version": "1.2.3",
        "homepage": "https://example.com",
        "license": "MIT",
        "url": "https://example.com/app.zip",
        "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    })
}

#[test]
fn pinned_schema_matches_provenance_and_rust_contract_constants() {
    let schema_bytes = include_bytes!("fixtures/scoop/schema.json");
    let provenance: Value =
        serde_json::from_slice(include_bytes!("fixtures/scoop/schema-provenance.json")).unwrap();
    let digest = hex::encode(Sha256::digest(schema_bytes));
    assert_eq!(provenance["sha256"].as_str(), Some(digest.as_str()));

    let schema: Value = serde_json::from_slice(schema_bytes).unwrap();
    let defs = schema["definitions"].as_object().unwrap();

    assert_eq!(
        keys(schema["properties"].as_object().unwrap()),
        set(ROOT_FIELDS)
    );
    assert_eq!(
        keys(
            schema["properties"]["architecture"]["properties"]
                .as_object()
                .unwrap()
        ),
        set(ARCHITECTURE_KEYS)
    );
    assert_eq!(
        keys(defs["architecture"]["properties"].as_object().unwrap()),
        set(ARCHITECTURE_FIELDS)
    );
    assert_eq!(
        keys(defs["autoupdate"]["properties"].as_object().unwrap()),
        set(AUTOUPDATE_FIELDS)
    );
    assert_eq!(
        keys(defs["autoupdateArch"]["properties"].as_object().unwrap()),
        set(AUTOUPDATE_ARCH_FIELDS)
    );
    assert_eq!(
        keys(
            defs["autoupdate"]["properties"]["installer"]["properties"]
                .as_object()
                .unwrap()
        ),
        set(AUTOUPDATE_INSTALLER_FIELDS)
    );
    assert_eq!(
        keys(
            defs["autoupdateArch"]["properties"]["installer"]["properties"]
                .as_object()
                .unwrap()
        ),
        set(AUTOUPDATE_INSTALLER_FIELDS)
    );
    assert_eq!(
        keys(defs["installer"]["properties"].as_object().unwrap()),
        set(INSTALLER_FIELDS)
    );
    assert_eq!(
        keys(defs["uninstaller"]["properties"].as_object().unwrap()),
        set(UNINSTALLER_FIELDS)
    );
    assert_eq!(
        keys(
            defs["checkver"]["anyOf"][1]["properties"]
                .as_object()
                .unwrap()
        ),
        set(CHECKVER_FIELDS)
    );
    assert_eq!(
        keys(
            defs["checkver"]["anyOf"][1]["properties"]["sourceforge"]["anyOf"][1]["properties"]
                .as_object()
                .unwrap()
        ),
        set(SOURCEFORGE_FIELDS)
    );
    assert_eq!(
        keys(defs["hashExtraction"]["properties"].as_object().unwrap()),
        set(HASH_EXTRACTION_FIELDS)
    );
    assert_eq!(
        schema_enum(&defs["hashExtraction"]["properties"]["mode"]["enum"]),
        set(HASH_EXTRACTION_MODES)
    );
    assert_eq!(
        schema_enum(&defs["hashExtraction"]["properties"]["type"]["enum"]),
        set(HASH_EXTRACTION_TYPES)
    );
    assert_eq!(
        keys(
            defs["license"]["anyOf"][1]["properties"]
                .as_object()
                .unwrap()
        ),
        set(LICENSE_FIELDS)
    );
    assert_eq!(
        keys(
            schema["properties"]["psmodule"]["properties"]
                .as_object()
                .unwrap()
        ),
        set(PSMODULE_FIELDS)
    );
}

#[test]
fn strict_validation_checks_required_fields_conditional_url_and_nulls() {
    let missing = json!({"version": "1.0.0"});
    let violations = strict_violations(missing);
    assert!(violations.contains(&("homepage".into(), SchemaRule::MissingRequired)));
    assert!(violations.contains(&("license".into(), SchemaRule::MissingRequired)));
    assert!(violations.contains(&("url".into(), SchemaRule::MissingRequired)));

    let arch_url = json!({
        "version": "1.0.0",
        "homepage": "https://example.com",
        "license": "MIT",
        "architecture": {
            "64bit": { "url": "https://example.com/x64.zip" }
        }
    });
    LoadedManifest::from_slice("app", &serde_json::to_vec(&arch_url).unwrap())
        .unwrap()
        .validate_schema()
        .unwrap();

    let with_nulls = json!({
        "version": "1.0.0",
        "homepage": "https://example.com",
        "license": "MIT",
        "url": null,
        "description": null,
        "architecture": {
            "64bit": {
                "url": "https://example.com/x64.zip",
                "hash": null
            }
        }
    });
    let violations = strict_violations(with_nulls);
    assert!(violations.contains(&("url".into(), SchemaRule::NullValue)));
    assert!(violations.contains(&("description".into(), SchemaRule::NullValue)));
    assert!(violations.contains(&("architecture.64bit.hash".into(), SchemaRule::NullValue)));
}

#[test]
fn strict_validation_enforces_context_keys_uninstaller_oneof_and_extensions() {
    let mut doc = base_valid();
    doc["extra_extension"] = json!(true);
    doc["architecture"] = json!({
        "64bit": {
            "extract_to": "sub",
            "innosetup": true,
            "uninstaller": { "file": "unins.exe", "script": "Write-Host 'hi'" }
        }
    });
    doc["uninstaller"] = json!({ "args": ["/S"], "keep": true });
    doc["autoupdate"] = json!({
        "installer": { "file": "setup.exe", "args": "/S" },
        "architecture": {
            "64bit": {
                "notes": "disallowed in autoupdate arch",
                "url": "https://example.com/app-$version.zip"
            }
        }
    });

    let violations = strict_violations(doc);
    for expected in [
        ("extra_extension", SchemaRule::UnknownField),
        ("architecture.64bit.extract_to", SchemaRule::UnknownField),
        ("architecture.64bit.innosetup", SchemaRule::UnknownField),
        (
            "architecture.64bit.uninstaller",
            SchemaRule::UninstallerOneOf,
        ),
        ("uninstaller", SchemaRule::UninstallerOneOf),
        ("uninstaller.keep", SchemaRule::UnknownField),
        ("autoupdate.installer.args", SchemaRule::UnknownField),
        (
            "autoupdate.architecture.64bit.notes",
            SchemaRule::UnknownField,
        ),
    ] {
        assert!(
            violations.contains(&(expected.0.into(), expected.1)),
            "missing {expected:?} in {violations:?}"
        );
    }
}

#[test]
fn strict_validation_checks_versions_uris_templates_hashes_and_arrays() {
    let doc = json!({
        "version": "1.0 beta",
        "homepage": "not a uri",
        "$schema": "also not a uri",
        "license": { "identifier": "MIT", "url": "bad-uri" },
        "url": [
            "https://example.com/app-$version.zip",
            "https://example.com/same.zip",
            "https://example.com/same.zip"
        ],
        "hash": [
            "not-a-hash",
            "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        ],
        "notes": [],
        "pre_install": [],
        "autoupdate": {
            "url": ["not a template uri", "https://example.com/$version.zip", "https://example.com/$version.zip"],
            "hash": {
                "url": "not-valid-hash-url",
                "mode": "unknown-mode",
                "type": "crc32",
                "find": "[unclosed",
                "jp": "badpath",
                "xpath": "//item[(unclosed"
            }
        }
    });

    let violations = strict_violations(doc);
    for expected in [
        ("version", SchemaRule::InvalidVersion),
        ("homepage", SchemaRule::InvalidUri),
        ("$schema", SchemaRule::InvalidUri),
        ("license.url", SchemaRule::InvalidUri),
        ("url[0]", SchemaRule::TemplateNotAllowed),
        ("url[2]", SchemaRule::DuplicateItem),
        ("hash[0]", SchemaRule::InvalidHash),
        ("hash[2]", SchemaRule::DuplicateItem),
        ("notes", SchemaRule::EmptyArray),
        ("pre_install", SchemaRule::EmptyArray),
        ("autoupdate.url[0]", SchemaRule::InvalidUri),
        ("autoupdate.url[2]", SchemaRule::DuplicateItem),
        ("autoupdate.hash.url", SchemaRule::InvalidUri),
        ("autoupdate.hash.mode", SchemaRule::InvalidEnum),
        ("autoupdate.hash.type", SchemaRule::InvalidEnum),
        ("autoupdate.hash.find", SchemaRule::InvalidPattern),
        ("autoupdate.hash.jp", SchemaRule::InvalidJsonPath),
        ("autoupdate.hash.xpath", SchemaRule::InvalidXPath),
    ] {
        assert!(
            violations.contains(&(expected.0.into(), expected.1)),
            "missing {expected:?} in {violations:?}"
        );
    }
}

#[test]
fn strict_validation_accepts_dotnet_regex_jsonpath_xpath_and_template_urls() {
    let mut doc = base_valid();
    doc["version"] = json!("2026.10_rc+1-preview");
    doc["checkver"] = json!({
        "url": "https://example.com/releases",
        "regex": "(?<=v)\\d+\\.\\d+(?=\\.zip)",
        "jsonpath": "$.assets[0].name",
        "xpath": "//entry[contains(@id,'win')]/title"
    });
    doc["autoupdate"] = json!({
        "url": "https://example.com/releases/v$version/app-${match1}.zip",
        "hash": {
            "url": "$url.sha256",
            "mode": "extract",
            "type": "sha256",
            "find": "(?<hash>[a-fA-F0-9]{64})\\s+\\k<hash>?"
        }
    });
    LoadedManifest::from_slice("app", &serde_json::to_vec(&doc).unwrap())
        .unwrap()
        .validate_schema()
        .unwrap();
}

#[test]
fn representative_real_world_scoop_manifests_pass_tolerant_and_strict_validation() {
    let fixtures = [
        // Multi-architecture CLI archive (ripgrep-style)
        json!({
            "version": "14.1.1",
            "description": "Recursively searches directories for a regex pattern.",
            "homepage": "https://github.com/BurntSushi/ripgrep",
            "license": "MIT|Unlicense",
            "architecture": {
                "64bit": {
                    "url": "https://github.com/BurntSushi/ripgrep/releases/download/14.1.1/ripgrep-14.1.1-x86_64-pc-windows-msvc.zip",
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "extract_dir": "ripgrep-14.1.1-x86_64-pc-windows-msvc"
                },
                "32bit": {
                    "url": "https://github.com/BurntSushi/ripgrep/releases/download/14.1.1/ripgrep-14.1.1-i686-pc-windows-msvc.zip",
                    "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "extract_dir": "ripgrep-14.1.1-i686-pc-windows-msvc"
                }
            },
            "bin": "rg.exe",
            "checkver": "github",
            "autoupdate": {
                "architecture": {
                    "64bit": {
                        "url": "https://github.com/BurntSushi/ripgrep/releases/download/$version/ripgrep-$version-x86_64-pc-windows-msvc.zip",
                        "extract_dir": "ripgrep-$version-x86_64-pc-windows-msvc"
                    }
                },
                "hash": { "url": "$url.sha256" }
            }
        }),
        // InnoSetup GUI app with shortcuts and env_add_path
        json!({
            "version": "8.7.0",
            "homepage": "https://example.com/editor",
            "license": { "identifier": "GPL-3.0-only", "url": "https://example.com/LICENSE" },
            "url": "https://example.com/editor-8.7.0.exe",
            "hash": "sha512:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            "innosetup": true,
            "env_add_path": "bin",
            "shortcuts": [["editor.exe", "Editor", "--gui", "editor.ico"]]
        }),
        // Cookie download with installer._comment and uninstaller script
        json!({
            "version": "21.0.4",
            "homepage": "https://example.com/jdk",
            "license": "GPL-2.0-only",
            "cookie": { "oraclelicense": "\"accept-securebackup-cookie\"" },
            "url": "https://example.com/jdk-21.0.4.exe",
            "hash": "sha1:dddddddddddddddddddddddddddddddddddddddd",
            "installer": { "_comment": "Silent setup", "args": ["/s"], "keep": false },
            "uninstaller": { "script": "Write-Host 'cleaning up'" }
        }),
        // PowerShell module with persist and uninstaller file
        json!({
            "version": "0.9.0",
            "homepage": "https://example.com/psmod",
            "license": "Apache-2.0",
            "url": "https://example.com/psmod-0.9.0.zip",
            "hash": "md5:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            "persist": ["settings.json", ["defaults", "data"]],
            "psmodule": { "name": "ExampleModule" },
            "uninstaller": { "file": "uninstall.exe", "args": "/quiet" }
        }),
    ];

    for (index, fixture) in fixtures.into_iter().enumerate() {
        let loaded = LoadedManifest::from_slice("app", &serde_json::to_vec(&fixture).unwrap())
            .unwrap_or_else(|e| panic!("fixture {index} failed tolerant load: {e}"));
        loaded
            .validate_schema()
            .unwrap_or_else(|e| panic!("fixture {index} failed strict schema: {e:?}"));
    }
}

#[test]
fn cookie_headers_support_unquoted_and_quoted_rfc6265_values_and_reject_invalid() {
    let valid = json!({
        "version": "1",
        "cookie": {
            "plain": "abc123",
            "quoted": "\"value-with-token\"",
            "empty_quoted": "\"\""
        }
    });
    let loaded = LoadedManifest::from_slice("app", &serde_json::to_vec(&valid).unwrap()).unwrap();
    let headers = manifest_cookie_headers(&loaded).unwrap();
    let cookie = headers.get(dokan_core::download_headers::COOKIE).unwrap();
    assert!(cookie.is_sensitive());
    assert_eq!(
        cookie.to_str().unwrap(),
        "empty_quoted=\"\"; plain=abc123; quoted=\"value-with-token\""
    );

    for bad_value in [
        "has space",
        "has;semi",
        "\"unbalanced",
        "unbalanced\"",
        "\"has space\"",
        "a,b",
        "a\\b",
        "ctrl\x07",
    ] {
        let doc = json!({ "version": "1", "cookie": { "k": bad_value } });
        let loaded = LoadedManifest::from_slice("app", &serde_json::to_vec(&doc).unwrap()).unwrap();
        assert_eq!(
            manifest_cookie_headers(&loaded).unwrap_err(),
            CookieError::InvalidPair,
            "accepted {bad_value:?}"
        );
    }

    let too_large = json!({ "version": "1", "cookie": { "big": "a".repeat(16 * 1024) } });
    let loaded =
        LoadedManifest::from_slice("app", &serde_json::to_vec(&too_large).unwrap()).unwrap();
    assert_eq!(
        manifest_cookie_headers(&loaded).unwrap_err(),
        CookieError::TooLarge
    );
}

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
