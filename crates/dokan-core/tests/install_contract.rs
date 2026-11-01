#![cfg(windows)]

use std::{env, path::PathBuf};

use dokan_core::{
    CancellationToken, PowerShellExecutionPolicy, PowerShellScript, ProcessLimits, run_powershell,
};
use serde_json::json;

/// Execute pinned upstream selection and ordering with inert integrations in an owned root.
#[tokio::test]
async fn pinned_scoop_install_selection_order_wrappers_and_independent_mode() {
    let path = env::var_os("PATH").unwrap();
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .into_iter()
        .filter_map(|name| {
            env::split_paths(&path)
                .map(|directory| directory.join(name))
                .find(|candidate| candidate.is_file())
        })
        .collect();
    assert!(
        !engines.is_empty(),
        "PowerShell is required for compatibility fixtures"
    );
    for engine in engines {
        let root = tempfile::tempdir().unwrap();
        let mut script = PowerShellScript::new(
            engine,
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/scoop/install-contract-driver.ps1"),
            root.path().to_owned(),
        );
        script.args.push(root.path().as_os_str().to_owned());
        script.environment = env::vars_os().collect();
        script.execution_policy = PowerShellExecutionPolicy::Bypass;
        let output = run_powershell(script, ProcessLimits::default(), &CancellationToken::new())
            .await
            .unwrap();
        let text = String::from_utf8(output.stdout.tail).unwrap();
        let result: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        let extraction = result["extraction"].as_array().unwrap();
        assert_eq!(
            extraction
                .iter()
                .map(|row| row["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["zip", "7z", "msi", "inno"]
        );
        assert_eq!(extraction[0]["to"], "zip-out");
        assert_eq!(extraction[1]["wrapper"], "wrapped");
        assert_eq!(result["installation"][0]["kind"], "file");
        assert_eq!(result["installation"][1]["kind"], "script");
        assert_eq!(result["installation"][0]["args"][1], "opaque-version");
        assert_eq!(result["installation"][0]["args"][2], "True");
        assert_eq!(
            result["modes"],
            json!([["dependency-of-requested", "requested"], ["requested"]])
        );
        let wrappers = result["wrappers"].as_array().unwrap();
        assert!(
            wrappers.iter().any(|row| row["name"] == "alias-cmd.cmd"
                && row["text"].as_str().unwrap().contains("%*"))
        );
        assert!(wrappers.iter().any(|row| row["name"] == "alias-ps1.ps1"
            && row["text"].as_str().unwrap().contains("$input | &")));
    }
}
