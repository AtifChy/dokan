use std::{env, fs, path::Path, process::Command};

/// Generate both scripts without touching package state or setting up logging.
#[test]
fn completion_scripts_are_clean_and_do_not_create_a_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");

    for (shell, markers) in [
        (
            "nushell",
            [
                r#"export extern "dokan bucket add""#,
                "--manifest: path",
                r#""32bit" "64bit" "arm64""#,
            ],
        ),
        (
            "powershell",
            ["Register-ArgumentCompleter", "bucket", "--manifest"],
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args(["completions", shell, "--root"])
            .arg(&root)
            .env("RUST_LOG", "dokan=invalid-level")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let script = String::from_utf8(output.stdout).unwrap();
        for marker in markers {
            assert!(script.contains(marker), "{shell}: missing {marker}");
        }
    }
    assert!(!root.exists());
}

/// Let Clap advertise and validate the supported shells.
#[test]
fn completion_help_and_invalid_shells_use_clap() {
    let help = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(["completions", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success(), "{help:?}");
    let help = String::from_utf8(help.stdout).unwrap();
    for text in ["dokan completions", "powershell", "nushell"] {
        assert!(help.contains(text), "{help}");
    }

    for (args, message) in [
        (&["completions"][..], "required arguments"),
        (&["completions", "unknown"][..], "invalid value"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(message), "{error}");
    }
}

/// Put the just-built Dokan on PATH without changing the parent shell.
fn shell_command(shell: &str, directory: &Path) -> Command {
    let binary = Path::new(env!("CARGO_BIN_EXE_dokan"));
    let path = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(
        std::iter::once(binary.parent().unwrap().to_path_buf()).chain(env::split_paths(&path)),
    )
    .unwrap();
    let mut command = Command::new(shell);
    command
        .current_dir(directory)
        .env("PATH", path)
        .env_remove("RUST_LOG");
    command
}

/// Save a generated script in a test-owned directory for a real shell to import.
fn save_script(shell: &str, path: &Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(["completions", shell])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    fs::write(path, output.stdout).unwrap();
}

/// Import all externs, check actual suggestions, and run a normal Dokan command.
#[test]
#[ignore = "requires Nushell with commandline complete on PATH"]
fn nushell_loads_and_completes_the_generated_module() {
    let temp = tempfile::tempdir().unwrap();
    save_script("nushell", &temp.path().join("dokan-completions.nu"));
    fs::write(temp.path().join("my manifest.json"), r#"{"version":"1.0"}"#).unwrap();
    let output = shell_command("nu", temp.path())
        .args([
            "--no-config-file",
            "-c",
            r#"
use ./dokan-completions.nu *
let nested = 'dokan bucket ' | commandline complete
let flags = 'dokan inspect --' | commandline complete
let arch = 'dokan install example --arch ' | commandline complete
let paths = 'dokan inspect --manifest my' | commandline complete
let report = dokan inspect --manifest 'my manifest.json' --json | from json
{nested: $nested, flags: $flags, arch: $arch, paths: $paths, version: $report.version} | to json
"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        json["nested"]
            .as_array()
            .unwrap()
            .contains(&"dokan bucket add".into()),
        "{json}"
    );
    assert!(
        json["flags"]
            .as_array()
            .unwrap()
            .contains(&"--manifest".into()),
        "{json}"
    );
    for arch in ["32bit", "64bit", "arm64"] {
        assert!(
            json["arch"].as_array().unwrap().contains(&arch.into()),
            "{json}"
        );
    }
    assert!(
        json["paths"].as_array().unwrap().iter().any(|value| value
            .as_str()
            .is_some_and(|path| path.contains("my manifest.json"))),
        "{json}"
    );
    assert_eq!(json["version"], "1.0");
}

/// Check PowerShell's argument completer after dot-sourcing the script.
#[test]
#[ignore = "requires PowerShell 7 on PATH"]
fn powershell_registers_and_completes_the_generated_script() {
    let temp = tempfile::tempdir().unwrap();
    save_script("powershell", &temp.path().join("dokan-completions.ps1"));
    let output = shell_command("pwsh", temp.path())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference = 'Stop'; . ./dokan-completions.ps1; \
             (TabExpansion2 'dokan bucket a' 14).CompletionMatches.CompletionText",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .any(|line| line == "add")
    );
}
