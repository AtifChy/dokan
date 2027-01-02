use dokan_core::{
    Architecture, DigestAlgorithm, DigestParseError, Error, ExpectedDigest, LoadedManifest,
    RequiredCapability,
};

#[test]
fn resolves_each_architecture_property_independently_and_borrows_values() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "depends":["git", "7zip"],
        "url":"https://example.com/common.zip", "hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "extract_dir":"common", "extract_to":"tools",
        "architecture":{"64bit":{"url":"https://example.com/x64.zip","extract_dir":"x64"}}
    }"#,
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(plan.architecture, Architecture::X64);
    assert_eq!(plan.downloads[0].url, "https://example.com/x64.zip");
    assert_eq!(
        plan.downloads[0].verification.expected_digest(),
        Some(&ExpectedDigest::Sha256([0xaa; 32]))
    );
    let archive = plan.extraction.for_archive(0);
    assert_eq!(archive.extract_dir, Some("x64"));
    assert_eq!(archive.extract_to, Some("tools"));
    assert_eq!(plan.dependencies, ["git", "7zip"]);
    let again = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(plan, again);
    assert!(std::ptr::eq(plan.version.as_ptr(), again.version.as_ptr()));
    assert!(std::ptr::eq(
        plan.downloads[0].url.as_ptr(),
        again.downloads[0].url.as_ptr()
    ));
}

#[test]
fn explicit_architecture_uses_root_settings_but_never_another_cpu_branch() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/universal.zip",
        "architecture":{"64bit":{"url":"https://example.com/x64.zip"}}
    }"#,
    )
    .unwrap();
    assert_eq!(
        loaded.plan(Architecture::Arm64).unwrap().downloads[0].url,
        "https://example.com/universal.zip"
    );
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "architecture":{"64bit":{"url":"https://example.com/x64.zip"}}
    }"#,
    )
    .unwrap();
    assert!(matches!(
        loaded.plan(Architecture::Arm64),
        Err(Error::NoDownloads {
            architecture: Architecture::Arm64
        })
    ));
    assert!(matches!(
        LoadedManifest::from_slice("app", br#"{"version":"1"}"#)
            .unwrap()
            .plan(Architecture::X86),
        Err(Error::NoDownloads { .. })
    ));
}

#[test]
fn pairs_hashes_by_url_order_and_leaves_missing_hashes_explicit() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":["https://example.com/a.zip","https://example.com/b.zip"],
        "hash":["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"]
    }"#,
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(
        plan.downloads[0].verification.expected_digest(),
        Some(&ExpectedDigest::Sha256([0xaa; 32]))
    );
    assert_eq!(
        plan.downloads[1].verification.expected_digest(),
        Some(&ExpectedDigest::Sha256([0xbb; 32]))
    );
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{"version":"nightly","url":"https://example.com/a.zip"}"#,
    )
    .unwrap();
    assert_eq!(
        loaded.plan(Architecture::X64).unwrap().downloads[0]
            .verification
            .expected_digest(),
        None
    );
}

#[test]
fn rejects_hash_count_mismatches_including_inherited_hashes() {
    for json in [
        r#"{"version":"1","url":["https://example.com/a","https://example.com/b"],"hash":"one"}"#,
        r#"{"version":"1","url":"https://example.com/a","hash":["one","two"]}"#,
        r#"{"version":"1","hash":"one","architecture":{"64bit":{"url":["https://example.com/a","https://example.com/b"]}}}"#,
    ] {
        let loaded = LoadedManifest::from_slice("app", json.as_bytes()).unwrap();
        assert!(
            matches!(loaded.plan(Architecture::X64), Err(Error::FieldCount { field, .. }) if field == "hash")
        );
    }
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":["https://example.com/a","https://example.com/b"], "architecture":{"64bit":{"hash":"one"}}
    }"#,
    )
    .unwrap();
    assert!(
        matches!(loaded.plan(Architecture::X64), Err(Error::FieldCount { field, expected: 2, actual: 1 }) if field == "architecture.64bit.hash")
    );
}

#[test]
fn extraction_settings_follow_archive_order_and_allow_empty_placeholders() {
    let loaded = LoadedManifest::from_slice("app", br#"{
        "version":"1", "url":["https://example.com/plain.exe","https://example.com/a.zip","https://example.com/b.zip"],
        "extract_dir":["", "nested"], "extract_to":["tools"]
    }"#).unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(plan.downloads.len(), 3);
    // No extraction slot is attached to plain.exe. The extractor will request
    // slot zero for a.zip and slot one for b.zip after classifying filenames.
    assert_eq!(plan.extraction.for_archive(0).extract_dir, None);
    assert_eq!(plan.extraction.for_archive(0).extract_to, Some("tools"));
    assert_eq!(plan.extraction.for_archive(1).extract_dir, Some("nested"));
    assert_eq!(plan.extraction.for_archive(1).extract_to, None);
    assert_eq!(plan.extraction.for_archive(2).extract_dir, None);
    assert_eq!(plan.extraction.for_archive(2).extract_to, None);
}

#[test]
fn rejects_extra_extraction_slots_and_invalid_shapes() {
    for field in ["extract_dir", "extract_to"] {
        let json =
            format!(r#"{{"version":"1","url":"https://example.com/a","{field}":["a","b"]}}"#);
        let loaded = LoadedManifest::from_slice("app", json.as_bytes()).unwrap();
        assert!(matches!(
            loaded.plan(Architecture::X64),
            Err(Error::InvalidField { .. })
        ));
        for value in ["true", "42", "[null]", "{}"] {
            let json = format!(r#"{{"version":"1","{field}":{value}}}"#);
            assert!(LoadedManifest::from_slice("app", json.as_bytes()).is_err());
        }
    }
}

#[test]
fn reports_unknown_fields_only_for_selected_architecture_and_preserves_scripts() {
    let script = "throw 'never run'";
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/a.zip", "persist":"settings", "future_root":true,
        "architecture":{
            "64bit":{"post_install":"throw 'never run'", "future_x64":true},
            "arm64":{"installer":{"script":"throw 'never run either'"}, "future_arm":true}
        }
    }"#,
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(
        plan.unknown_fields,
        ["architecture.64bit.future_x64", "future_root"]
    );
    assert_eq!(
        loaded.document()["architecture"]["64bit"]["post_install"],
        script
    );
    assert_eq!(loaded.info().unknown_fields.len(), 3);
}

#[test]
fn inspection_includes_effective_extraction_options() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "extract_to":"tools",
        "architecture":{"64bit":{"url":"https://example.com/a.zip","extract_dir":"wrapper"}}
    }"#,
    )
    .unwrap();
    let info = loaded.info();
    assert_eq!(info.schema_version, 1);
    assert_eq!(info.installation["64bit"].extract_dir, ["wrapper"]);
    assert_eq!(info.installation["64bit"].extract_to, ["tools"]);
    assert!(info.unknown_fields.is_empty());
}

#[test]
fn nulls_inherit_but_empty_extraction_lists_and_false_replace_root_values() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/a.exe", "hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "extract_dir":"root", "extract_to":"tools", "innosetup":true,
        "architecture":{"64bit":{
            "url":null, "hash":null, "extract_dir":[], "extract_to":null, "innosetup":false
        }}
    }"#,
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(plan.downloads[0].url, "https://example.com/a.exe");
    assert_eq!(
        plan.downloads[0].verification.expected_digest(),
        Some(&ExpectedDigest::Sha256([0xaa; 32]))
    );
    assert_eq!(plan.extraction.for_archive(0).extract_dir, None);
    assert_eq!(plan.extraction.for_archive(0).extract_to, Some("tools"));
    assert!(!plan.extraction.innosetup);
    assert!(
        loaded
            .plan(Architecture::Arm64)
            .unwrap()
            .extraction
            .innosetup
    );
}

#[test]
fn empty_scalar_extraction_options_mean_root_and_templates_remain_literal() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/a.zip",
        "extract_dir":"", "extract_to":"$version"
    }"#,
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(plan.extraction.for_archive(0).extract_dir, None);
    assert_eq!(plan.extraction.for_archive(0).extract_to, Some("$version"));
    assert_eq!(plan.extraction.extract_dir, [""]);
}

#[test]
fn required_capabilities_cover_integration_and_uninstall_without_running_scripts() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/a.exe", "bin":"a.exe", "persist":"data",
        "env_add_path":"bin", "shortcuts":[["a.exe","App"]],
        "psmodule":{"name":"App"}, "post_install":"throw 'do not run'",
        "pre_uninstall":"throw 'do not run'", "installer":{"file":"a.exe"},
        "uninstaller":{"script":"throw 'do not run'"}, "innosetup":true
    }"#,
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(
        plan.required_capabilities,
        [
            RequiredCapability::Shims,
            RequiredCapability::Persistence,
            RequiredCapability::Environment,
            RequiredCapability::Shortcuts,
            RequiredCapability::PowerShellModule,
            RequiredCapability::InstallHooks,
            RequiredCapability::UninstallHooks,
            RequiredCapability::Installer,
            RequiredCapability::Uninstaller,
            RequiredCapability::InnoSetupExtraction,
        ]
    );
    let serialized = serde_json::to_value(&plan).unwrap();
    assert_eq!(serialized["required_capabilities"][0], "shims");
    assert_eq!(loaded.document()["post_install"], "throw 'do not run'");
}

#[test]
fn requirements_use_selected_branch_and_preserve_explicit_false() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/a.zip", "innosetup":true,
        "architecture":{
            "64bit":{"bin":"a.exe", "env_set":{"APP":"$dir"}, "innosetup":false},
            "arm64":{"post_install":"throw 'do not run'"}
        }
    }"#,
    )
    .unwrap();
    assert_eq!(
        loaded
            .plan(Architecture::X64)
            .unwrap()
            .required_capabilities,
        [RequiredCapability::Shims, RequiredCapability::Environment]
    );
    assert_eq!(
        loaded
            .plan(Architecture::Arm64)
            .unwrap()
            .required_capabilities,
        [
            RequiredCapability::InstallHooks,
            RequiredCapability::InnoSetupExtraction
        ]
    );
    let plain = LoadedManifest::from_slice(
        "plain",
        br#"{"version":"1","url":"https://example.com/a.zip"}"#,
    )
    .unwrap();
    assert!(
        plain
            .plan(Architecture::X64)
            .unwrap()
            .required_capabilities
            .is_empty()
    );
}

#[test]
fn malformed_digest_errors_include_effective_field_and_artifact_index() {
    let root = serde_json::json!({
        "version":"1", "url":["https://example.com/a.zip", "https://example.com/b.zip"],
        "hash":["a".repeat(64), "sha256:bad"]
    });
    let loaded = LoadedManifest::from_slice("app", &serde_json::to_vec(&root).unwrap()).unwrap();
    let error = loaded.plan(Architecture::X64).unwrap_err();
    assert!(matches!(error, Error::InvalidDigest { ref field, index: 1,
        source: DigestParseError::InvalidLength {
            algorithm: DigestAlgorithm::Sha256, expected: 64, actual: 3
        }
    } if field == "hash"));
    assert!(std::error::Error::source(&error).is_some());

    let overridden = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/a.zip",
        "architecture":{"64bit":{"hash":"sha384:abcd"}}
    }"#,
    )
    .unwrap();
    assert!(matches!(overridden.plan(Architecture::X64),
        Err(Error::InvalidDigest { field, index: 0,
            source: DigestParseError::UnsupportedAlgorithm { algorithm }
        }) if field == "architecture.64bit.hash" && algorithm == "sha384"));
}

#[test]
fn only_the_effective_selected_digest_is_validated_during_planning() {
    let document = serde_json::json!({
        "version":"1", "url":"https://example.com/a.zip", "hash":"bad-root-hash",
        "architecture":{
            "64bit":{"hash":format!("sha1:{}", "ab".repeat(20))},
            "arm64":{"hash":"bad-arm-hash"}
        }
    });
    let loaded =
        LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap()).unwrap();
    assert_eq!(
        loaded.plan(Architecture::X64).unwrap().downloads[0]
            .verification
            .expected_digest(),
        Some(&ExpectedDigest::Sha1([0xab; 20]))
    );
    assert!(matches!(loaded.plan(Architecture::X86),
        Err(Error::InvalidDigest { field, .. }) if field == "hash"));
    assert!(matches!(loaded.plan(Architecture::Arm64),
        Err(Error::InvalidDigest { field, .. }) if field == "architecture.arm64.hash"));
    // Inspection remains tolerant and retains the source's literal text.
    assert_eq!(loaded.document()["hash"], "bad-root-hash");
    assert_eq!(loaded.info().downloads["default"].hashes, ["bad-root-hash"]);
}

#[test]
fn plan_json_records_verification_requirements_and_keeps_inspection_literal() {
    let raw = format!("SHA256:{}", "AB".repeat(32));
    let document =
        serde_json::json!({"version":"1", "url":"https://example.com/a.zip", "hash":raw});
    let loaded =
        LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap()).unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    let report = serde_json::to_value(&plan).unwrap();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(
        report["downloads"][0]["verification"]["expected"],
        format!("sha256:{}", "ab".repeat(32))
    );
    assert_eq!(loaded.info().downloads["default"].hashes, [raw]);
    let missing = LoadedManifest::from_slice(
        "app",
        br#"{"version":"1","url":"https://example.com/a.zip"}"#,
    )
    .unwrap();
    let missing = serde_json::to_value(missing.plan(Architecture::X64).unwrap()).unwrap();
    assert_eq!(
        missing["downloads"][0]["verification"]["mode"],
        "unverified"
    );
    assert_eq!(
        missing["downloads"][0]["verification"]["reason"],
        "missing_hash"
    );
    assert!(missing["downloads"][0].get("hash").is_none());
    assert!(
        missing["downloads"][0]["verification"]
            .get("expected")
            .is_none()
    );
}

#[test]
fn artifact_source_keeps_recipe_identity_but_prepares_a_fragment_free_request() {
    let raw = "https://EXAMPLE.com/get?id=42#/tool%20kit.zip";
    let document = serde_json::json!({"version":"1", "url":raw});
    let loaded =
        LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap()).unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    let artifact = &plan.downloads[0];
    assert_eq!(artifact.url, raw);
    assert_eq!(
        artifact.source.request_url().as_str(),
        "https://example.com/get?id=42"
    );
    assert_eq!(artifact.source.filename(), "tool kit.zip");
    let json = serde_json::to_value(&plan).unwrap();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["downloads"][0]["source"]["filename"], "tool kit.zip");
    assert_eq!(loaded.info().downloads["default"].urls, [raw]);
}

#[test]
fn local_download_names_reject_duplicate_case_and_percent_decoded_collisions() {
    for urls in [
        ["https://example.com/a.zip", "https://example.com/a.zip"],
        ["https://example.com/A.ZIP", "https://other.example/a.zip"],
        [
            "https://example.com/a%20b.zip",
            "https://example.com/get#/A%20B.zip",
        ],
        [
            "https://example.com/a.zip?v=1",
            "https://example.com/a.zip?v=2",
        ],
    ] {
        let document = serde_json::json!({"version":"1", "url":urls});
        let loaded =
            LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap()).unwrap();
        assert!(matches!(loaded.plan(Architecture::X64),
            Err(Error::DownloadFilenameConflict { field, first: 0, second: 1, .. }) if field == "url"));
    }
    let loaded = LoadedManifest::from_slice("app", br#"{
        "version":"1", "url":["https://example.com/a.zip#/first.zip", "https://example.com/a.zip#/second.zip"]
    }"#).unwrap();
    assert_eq!(loaded.plan(Architecture::X64).unwrap().downloads.len(), 2);
}

#[test]
fn selected_source_errors_retain_field_and_artifact_index() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"bad-root",
        "architecture":{"64bit":{"url":["https://example.com/a.zip", "relative.zip"]}}
    }"#,
    )
    .unwrap();
    let error = loaded.plan(Architecture::X64).unwrap_err();
    assert!(matches!(&error, Error::InvalidDownload { field, index: 1,
        source: dokan_core::DownloadSourceError::InvalidUrl(_)
    } if field == "architecture.64bit.url"));
    assert!(std::error::Error::source(&error).is_some());
    assert!(matches!(loaded.plan(Architecture::Arm64),
        Err(Error::InvalidDownload { field, index: 0, .. }) if field == "url"));
}

#[test]
fn invalid_unselected_sources_do_not_prevent_a_valid_selected_preview() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"bad-root",
        "architecture":{
            "64bit":{"url":"https://example.com/a.zip"},
            "arm64":{"url":["https://example.com/A.zip", "https://example.com/a.zip"]}
        }
    }"#,
    )
    .unwrap();
    assert_eq!(
        loaded.plan(Architecture::X64).unwrap().downloads[0]
            .source
            .filename(),
        "a.zip"
    );
    assert!(matches!(loaded.plan(Architecture::Arm64),
        Err(Error::DownloadFilenameConflict { field, .. }) if field == "architecture.arm64.url"));
    assert_eq!(loaded.document()["url"], "bad-root");
}

#[test]
fn default_missing_hash_is_unverified_and_default_check_matches_explicit_check() {
    use dokan_core::{UnverifiedReason, VerificationPolicy};
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/a.zip"
    }"#,
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(
        plan,
        loaded
            .plan_with_policy(Architecture::X64, VerificationPolicy::Check)
            .unwrap()
    );
    assert_eq!(
        plan.downloads[0].verification.unverified_reason(),
        Some(UnverifiedReason::MissingHash)
    );
    assert_eq!(plan.downloads[0].verification.expected_digest(), None);
}

#[test]
fn explicit_skip_bypasses_digest_parsing_and_hash_counts_but_keeps_artifacts() {
    use dokan_core::{UnverifiedReason, VerificationPolicy};
    for hashes in [
        serde_json::json!(["sha384:bad"]),
        serde_json::json!(["bad", "bad", "bad"]),
    ] {
        let document = serde_json::json!({"version":"1",
            "url":["https://example.com/a.zip", "https://example.com/b.zip"], "hash":hashes});
        let loaded =
            LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap()).unwrap();
        assert!(matches!(
            loaded.plan(Architecture::X64),
            Err(Error::FieldCount { .. })
        ));
        let plan = loaded
            .plan_with_policy(Architecture::X64, VerificationPolicy::Skip)
            .unwrap();
        assert_eq!(plan.downloads.len(), 2);
        assert!(
            plan.downloads
                .iter()
                .all(|artifact| artifact.verification.unverified_reason()
                    == Some(UnverifiedReason::ExplicitSkip))
        );
    }
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"1", "url":"https://example.com/a.zip", "hash":"sha384:bad"
    }"#,
    )
    .unwrap();
    assert!(matches!(
        loaded.plan(Architecture::X64),
        Err(Error::InvalidDigest { .. })
    ));
    assert!(
        loaded
            .plan_with_policy(Architecture::X64, VerificationPolicy::Skip)
            .is_ok()
    );
}

#[test]
fn nightly_bypasses_hash_interpretation_without_rewriting_version_or_source() {
    use dokan_core::{UnverifiedReason, VerificationPolicy};
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"Nightly", "url":"https://example.com/a.zip", "hash":["bad", "also-bad"]
    }"#,
    )
    .unwrap();
    let plan = loaded.plan(Architecture::X64).unwrap();
    assert_eq!(plan.version, "Nightly");
    assert_eq!(
        plan.downloads[0].verification.unverified_reason(),
        Some(UnverifiedReason::Nightly)
    );
    assert_eq!(
        loaded.info().downloads["default"].hashes,
        ["bad", "also-bad"]
    );
    assert_eq!(loaded.document()["version"], "Nightly");
    assert_eq!(
        loaded
            .plan_with_policy(Architecture::X64, VerificationPolicy::Skip)
            .unwrap()
            .downloads[0]
            .verification
            .unverified_reason(),
        Some(UnverifiedReason::ExplicitSkip)
    );
}

#[test]
fn skip_still_rejects_invalid_urls_names_and_duplicate_destinations() {
    use dokan_core::VerificationPolicy;
    for url in [
        "relative.zip",
        "ftp://example.com/a.zip",
        "https://example.com/#/../outside.zip",
    ] {
        let document = serde_json::json!({"version":"1", "url":url, "hash":"bad"});
        let loaded =
            LoadedManifest::from_slice("app", &serde_json::to_vec(&document).unwrap()).unwrap();
        assert!(matches!(
            loaded.plan_with_policy(Architecture::X64, VerificationPolicy::Skip),
            Err(Error::InvalidDownload { .. })
        ));
    }
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"nightly", "url":["https://example.com/A.zip", "https://example.com/a.zip"]
    }"#,
    )
    .unwrap();
    assert!(matches!(
        loaded.plan(Architecture::X64),
        Err(Error::DownloadFilenameConflict { .. })
    ));
    assert!(matches!(
        loaded.plan_with_policy(Architecture::X64, VerificationPolicy::Skip),
        Err(Error::DownloadFilenameConflict { .. })
    ));
}

#[test]
fn unicode_download_filenames_collide_by_windows_ordinal_case() {
    let loaded = LoadedManifest::from_slice(
        "app",
        br#"{
        "version":"nightly",
        "url":["https://example.com/caf%C3%A9.zip", "https://example.com/CAF%C3%89.zip"]
    }"#,
    )
    .unwrap();
    assert!(matches!(
        loaded.plan(Architecture::X64),
        Err(Error::DownloadFilenameConflict {
            first: 0,
            second: 1,
            ..
        })
    ));
}
