use std::cmp::Ordering;

use dokan_core::compare_versions;

/// Cover numeric coercion, separators, suffixes, dates and comparison-equivalent spellings.
fn pairs() -> Vec<[String; 2]> {
    let versions = [
        "0",
        "1",
        "01",
        "1.0",
        "1.00",
        "1.0.0",
        "1.9",
        "1.10",
        "v1.0",
        "v1.0rc1",
        "1.0-alpha",
        "1.0-beta2",
        "1.0-rc1",
        "1.0-pre2",
        "1.0+1",
        "1.0-1",
        "1_1",
        "1_10",
        "1..0",
        "1.0_final",
        "2025.12.31",
        "2026.01.01",
        "20260101",
        "1.0a",
        "1.0b",
        "1.0Z",
        "1.0z",
        "1.0-preview",
        "2.0",
        "2.0-0",
        "1-2_3.4",
        "1.2_3-4",
        "1.2+meta1",
        "release-20",
        "release-100",
    ];
    versions
        .iter()
        .flat_map(|a| versions.iter().map(move |b| [a.to_string(), b.to_string()]))
        .collect()
}

#[test]
fn bounded_comparison_is_reflexive_and_antisymmetric() {
    for [a, b] in pairs() {
        assert_eq!(
            compare_versions(&a, &b).unwrap(),
            compare_versions(&b, &a).unwrap().reverse(),
            "{a} -> {b}"
        );
    }
    for value in [
        "2.0.9223372036854775808",
        "0-9223372036854775808",
        "1/2",
        "1 2",
        "1:2",
        "1\u{00a0}2",
    ] {
        assert!(compare_versions("1", value).is_err());
    }
}

/// Compare the native implementation against unmodified pinned Scoop functions on available engines.
#[cfg(windows)]
#[tokio::test]
async fn pinned_scoop_comparison_and_update_lifecycle_order() {
    use std::{fs, path::PathBuf};

    use dokan_core::{
        CancellationToken, PowerShellExecutionPolicy, PowerShellScript, ProcessLimits,
        run_powershell,
    };
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .into_iter()
        .filter_map(|n| {
            std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|p| p.join(n))
                .find(|p| p.is_file())
        })
        .collect();
    assert!(!engines.is_empty());
    let pairs = pairs();
    for engine in engines {
        let temp = tempfile::tempdir().unwrap();
        let input = temp.path().join("pairs.json");
        fs::write(&input, serde_json::to_vec(&pairs).unwrap()).unwrap();
        let mut script = PowerShellScript::new(
            engine,
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/scoop/update-driver.ps1"),
            temp.path().to_owned(),
        );
        script.args.push(input.into_os_string());
        script.environment = std::env::vars_os().collect();
        script.execution_policy = PowerShellExecutionPolicy::Bypass;
        let output = run_powershell(script, ProcessLimits::default(), &CancellationToken::new())
            .await
            .unwrap();
        let text = String::from_utf8(output.stdout.tail).unwrap();
        let result: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        for ([a, b], expected) in pairs.iter().zip(result["comparisons"].as_array().unwrap()) {
            let actual = match compare_versions(a, b).unwrap() {
                Ordering::Less => -1,
                Ordering::Equal => 0,
                Ordering::Greater => 1,
            };
            assert_eq!(actual, expected.as_i64().unwrap(), "{a} -> {b}");
        }
        assert_eq!(
            result["phases"],
            serde_json::json!([
                "pre_uninstall",
                "uninstaller",
                "deactivate",
                "post_uninstall",
                "pre_install",
                "installer",
                "post_install"
            ])
        );
    }
}
