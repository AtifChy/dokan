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
                r#"export extern "dokan self-update""#,
                "--json",
                r#""32bit" "64bit" "arm64""#,
            ],
        ),
        (
            "powershell",
            [
                "Register-ArgumentCompleter",
                "bucket",
                "self-update",
                "--json",
            ],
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

/// Populate a temporary dokan root with two local buckets for completion tests.
fn seed_buckets(base: &Path) -> std::path::PathBuf {
    let root = base.join("root");
    let main_dir = base.join("main");
    let extras_dir = base.join("extras");
    fs::create_dir(&main_dir).unwrap();
    fs::create_dir(&extras_dir).unwrap();
    for file in ["git.json", "git-lfs.json", "ripgrep.json"] {
        fs::write(main_dir.join(file), br#"{}"#).unwrap();
    }
    for file in ["git.json", "vscode.json"] {
        fs::write(extras_dir.join(file), br#"{}"#).unwrap();
    }
    for (name, dir) in [("main", &main_dir), ("extras", &extras_dir)] {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .arg("--root")
            .arg(&root)
            .args(["bucket", "add", name])
            .arg(dir)
            .arg("--local")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    root
}

/// Query `__complete` against the test binary and return output lines.
fn complete(root: &Path, args: &[&str]) -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(args)
        .env("DOKAN_ROOT", root)
        .env("DOKAN_GLOBAL_ROOT", root.with_file_name("no-global"))
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Verify install, search, discovery, and bucket completions return expected values.
#[test]
fn install_and_search_completions_return_bucket_packages() {
    let temp = tempfile::tempdir().unwrap();
    let root = seed_buckets(temp.path());
    let root_arg = root.to_str().unwrap();

    assert_eq!(
        complete(&root, &["__complete", "1", "install", ""]),
        ["git", "git-lfs", "ripgrep", "vscode"]
    );
    assert_eq!(
        complete(&root, &["__complete", "2", "install", "GIT", "gi"]),
        ["git-lfs"]
    );
    assert_eq!(
        complete(&root, &["__complete", "1", "install", "MAIN/"]),
        ["main/git", "main/git-lfs", "main/ripgrep"]
    );
    assert_eq!(
        complete(
            &root,
            &["__complete", "2", "install", "MAIN/GIT", "main/gi"]
        ),
        ["main/git-lfs"]
    );
    assert_eq!(
        complete(&root, &["__complete", "2", "install", "-g", "gi"]),
        ["git", "git-lfs"]
    );
    assert_eq!(
        complete(
            &root,
            &["__complete", "3", "--root", root_arg, "install", "ri"]
        ),
        ["ripgrep"]
    );
    assert_eq!(
        complete(
            &root,
            &["__complete", "1", "install", "vs", "--root", root_arg]
        ),
        ["vscode"]
    );
    assert_eq!(
        complete(&root, &["__complete", "1", "install", "./app"]),
        ["__dokan_fallback"]
    );
    assert_eq!(
        complete(&root, &["__complete", "1", "search", "gi"]),
        ["git", "git-lfs"]
    );
    assert_eq!(
        complete(&root, &["__complete", "2", "search", "--json", "extras/"]),
        ["extras/git", "extras/vscode"]
    );
    assert_eq!(
        complete(&root, &["__complete", "2", "search", "git", ""]),
        ["__dokan_fallback"]
    );

    for cmd in ["info", "cat", "depends", "home", "download"] {
        assert_eq!(
            complete(&root, &["__complete", "1", cmd, "gi"]),
            ["git", "git-lfs"],
            "{cmd}"
        );
        assert_eq!(
            complete(&root, &["__complete", "1", cmd, "main/g"]),
            ["main/git", "main/git-lfs"],
            "{cmd}"
        );
        assert_eq!(
            complete(&root, &["__complete", "1", cmd, "./app"]),
            ["__dokan_fallback"],
            "{cmd}"
        );
    }

    let known_unregistered = complete(&root, &["__complete", "2", "bucket", "add", ""]);
    assert!(!known_unregistered.contains(&"main".to_owned()));
    assert!(!known_unregistered.contains(&"extras".to_owned()));
    assert!(known_unregistered.contains(&"versions".to_owned()));
    assert_eq!(
        complete(&root, &["__complete", "3", "bucket", "add", "versions", ""]),
        ["__dokan_fallback"]
    );
    assert_eq!(
        complete(&root, &["__complete", "2", "bucket", "rm", ""]),
        ["extras", "main"]
    );
    assert!(complete(&root, &["__complete", "2", "bucket", "update", ""]).is_empty());
}

/// Verify config completions list supported settings and stored settings without creating storage.
#[test]
fn config_completions_return_supported_and_stored_settings() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("fresh-root");
    let other = temp.path().join("other-root");
    let all = [
        "bucket_update_interval",
        "bucket_update_workers",
        "download_max_active_files",
        "download_max_segments",
        "header_gap",
        "use_dokan_path",
    ];

    assert_eq!(complete(&root, &["__complete", "1", "config", ""]), all);
    let with_subcommands = complete(&root, &["__complete", "--subcommands", "1", "config", ""]);
    for expected in all.into_iter().chain(["help", "rm"]) {
        assert!(
            with_subcommands.contains(&expected.to_owned()),
            "{with_subcommands:?}"
        );
    }
    assert_eq!(
        complete(&root, &["__complete", "--subcommands", "1", "config", "r"]),
        ["rm"]
    );
    assert_eq!(
        complete(
            &root,
            &[
                "__complete",
                "--subcommands",
                "2",
                "config",
                "--default",
                ""
            ]
        ),
        all
    );
    assert_eq!(
        complete(&root, &["__complete", "2", "config", "--path", ""]),
        ["__dokan_fallback"]
    );
    assert_eq!(
        complete(
            &root,
            &["__complete", "2", "config", "bucket_update_interval", ""]
        ),
        ["__dokan_fallback"]
    );
    assert!(complete(&root, &["__complete", "2", "config", "rm", ""]).is_empty());
    assert!(!root.exists());

    for (name, value) in [
        ("bucket_update_workers", "8"),
        ("download_max_segments", "3"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
            .arg("--root")
            .arg(&root)
            .args(["config", name, value])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    assert_eq!(
        complete(&root, &["__complete", "2", "config", "rm", ""]),
        ["bucket_update_workers", "download_max_segments"]
    );
    assert_eq!(
        complete(&root, &["__complete", "2", "config", "rm", "d"]),
        ["download_max_segments"]
    );
    assert!(
        complete(
            &root,
            &[
                "__complete",
                "4",
                "--root",
                other.to_str().unwrap(),
                "config",
                "rm",
                ""
            ]
        )
        .is_empty()
    );
    assert!(!other.exists());
}

/// Import all externs and check suggestions for active command options and packages.
#[test]
#[ignore = "requires Nushell with commandline complete on PATH"]
fn nushell_loads_and_completes_the_generated_module() {
    let temp = tempfile::tempdir().unwrap();
    let root = seed_buckets(temp.path());
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("--root")
        .arg(&root)
        .args(["config", "bucket_update_workers", "8"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    save_script("nushell", &temp.path().join("dokan-completions.nu"));
    let output = shell_command("nu", temp.path())
        .env("DOKAN_ROOT", &root)
        .args([
            "--no-config-file",
            "-c",
            r#"
use ./dokan-completions.nu *
let nested = 'dokan bucket ' | commandline complete
let flags = 'dokan info --' | commandline complete
let arch = 'dokan install example --arch ' | commandline complete
let search_all = 'dokan search ' | commandline complete
let search_g = 'dokan search g' | commandline complete
let install_all = 'dokan install ' | commandline complete
let install_g = 'dokan install g' | commandline complete
let install_main = 'dokan install main/' | commandline complete
let install_main_g = 'dokan install main/g' | commandline complete
let install_after_git = 'dokan install git ' | commandline complete
let info_all = 'dokan info ' | commandline complete
let info_main_g = 'dokan info main/g' | commandline complete
let bucket_rm = 'dokan bucket rm ' | commandline complete
let bucket_add = 'dokan bucket add ' | commandline complete
let config_all = 'dokan config ' | commandline complete
let config_d = 'dokan config d' | commandline complete
let config_r = 'dokan config r' | commandline complete
let config_default = 'dokan config --default ' | commandline complete
let config_rm = 'dokan config rm ' | commandline complete
{
  nested: $nested,
  flags: $flags,
  arch: $arch,
  search_all: $search_all,
  search_g: $search_g,
  install_all: $install_all,
  install_g: $install_g,
  install_main: $install_main,
  install_main_g: $install_main_g,
  install_after_git: $install_after_git,
  info_all: $info_all,
  info_main_g: $info_main_g,
  bucket_rm: $bucket_rm,
  bucket_add: $bucket_add,
  config_all: $config_all,
  config_d: $config_d,
  config_r: $config_r,
  config_default: $config_default,
  config_rm: $config_rm,
} | to json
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
        json["flags"].as_array().unwrap().contains(&"--json".into()),
        "{json}"
    );
    for arch in ["32bit", "64bit", "arm64"] {
        assert!(
            json["arch"].as_array().unwrap().contains(&arch.into()),
            "{json}"
        );
    }
    assert_eq!(
        json["search_all"],
        serde_json::json!(["git", "git-lfs", "ripgrep", "vscode"])
    );
    assert_eq!(json["search_g"], serde_json::json!(["git", "git-lfs"]));
    assert_eq!(
        json["install_all"],
        serde_json::json!(["git", "git-lfs", "ripgrep", "vscode"])
    );
    assert_eq!(json["install_g"], serde_json::json!(["git", "git-lfs"]));
    assert_eq!(
        json["install_main"],
        serde_json::json!(["main/git", "main/git-lfs", "main/ripgrep"])
    );
    assert_eq!(
        json["install_main_g"],
        serde_json::json!(["main/git", "main/git-lfs"])
    );
    assert_eq!(
        json["install_after_git"],
        serde_json::json!(["git-lfs", "ripgrep", "vscode"])
    );
    assert_eq!(
        json["info_all"],
        serde_json::json!(["git", "git-lfs", "ripgrep", "vscode"])
    );
    assert_eq!(
        json["info_main_g"],
        serde_json::json!(["main/git", "main/git-lfs"])
    );
    assert_eq!(json["bucket_rm"], serde_json::json!(["extras", "main"]));
    let bucket_add = json["bucket_add"].as_array().unwrap();
    assert!(!bucket_add.contains(&"main".into()), "{json}");
    assert!(!bucket_add.contains(&"extras".into()), "{json}");
    assert!(bucket_add.contains(&"versions".into()), "{json}");
    let settings = [
        "bucket_update_interval",
        "bucket_update_workers",
        "download_max_active_files",
        "download_max_segments",
        "header_gap",
        "use_dokan_path",
    ];
    let config_all = json["config_all"].as_array().unwrap();
    for setting in settings {
        assert!(config_all.contains(&setting.into()), "{json}");
    }
    assert!(config_all.contains(&"dokan config rm".into()), "{json}");
    assert!(!config_all.contains(&"rm".into()), "{json}");
    assert_eq!(
        json["config_d"],
        serde_json::json!(["download_max_active_files", "download_max_segments"])
    );
    assert_eq!(json["config_r"], serde_json::json!(["dokan config rm"]));
    assert_eq!(json["config_default"], serde_json::json!(settings));
    assert_eq!(
        json["config_rm"],
        serde_json::json!(["bucket_update_workers"])
    );
}

/// Keep the removed development command out of the supported CLI surface.
#[test]
fn inspect_is_not_a_registered_command() {
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .args(["inspect", "--manifest", "app.json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand"),
        "{output:?}"
    );
}

/// Check PowerShell's argument completer after dot-sourcing the script.
#[test]
#[ignore = "requires PowerShell 7 on PATH"]
fn powershell_registers_and_completes_the_generated_script() {
    let temp = tempfile::tempdir().unwrap();
    let root = seed_buckets(temp.path());
    let output = Command::new(env!("CARGO_BIN_EXE_dokan"))
        .arg("--root")
        .arg(&root)
        .args(["config", "bucket_update_workers", "8"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    save_script("powershell", &temp.path().join("dokan-completions.ps1"));
    let output = shell_command("pwsh", temp.path())
        .env("DOKAN_ROOT", &root)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$ErrorActionPreference = 'Stop'; . ./dokan-completions.ps1; \
             @{ \
               bucket = @((TabExpansion2 'dokan bucket a' 14).CompletionMatches.CompletionText); \
               bucket_rm = @((TabExpansion2 'dokan bucket rm ' 16).CompletionMatches.CompletionText); \
               info = @((TabExpansion2 'dokan info g' 12).CompletionMatches.CompletionText); \
               search = @((TabExpansion2 'dokan search g' 14).CompletionMatches.CompletionText); \
               install = @((TabExpansion2 'dokan install main/g' 20).CompletionMatches.CompletionText); \
               config_all = @((TabExpansion2 'dokan config ' 13).CompletionMatches.CompletionText); \
               config_d = @((TabExpansion2 'dokan config d' 14).CompletionMatches.CompletionText); \
               config_r = @((TabExpansion2 'dokan config r' 14).CompletionMatches.CompletionText); \
               config_default = @((TabExpansion2 'dokan config --default ' 23).CompletionMatches.CompletionText); \
               config_rm = @((TabExpansion2 'dokan config rm ' 16).CompletionMatches.CompletionText) \
             } | ConvertTo-Json -Compress",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        json["bucket"].as_array().unwrap().contains(&"add".into()),
        "{json}"
    );
    assert_eq!(json["bucket_rm"], serde_json::json!(["extras", "main"]));
    assert_eq!(json["info"], serde_json::json!(["git", "git-lfs"]));
    assert_eq!(json["search"], serde_json::json!(["git", "git-lfs"]));
    assert_eq!(
        json["install"],
        serde_json::json!(["main/git", "main/git-lfs"])
    );
    let settings = [
        "bucket_update_interval",
        "bucket_update_workers",
        "download_max_active_files",
        "download_max_segments",
        "header_gap",
        "use_dokan_path",
    ];
    let config_all = json["config_all"].as_array().unwrap();
    for setting in settings {
        assert!(config_all.contains(&setting.into()), "{json}");
    }
    assert!(config_all.contains(&"rm".into()), "{json}");
    assert_eq!(
        json["config_d"],
        serde_json::json!(["download_max_active_files", "download_max_segments"])
    );
    assert_eq!(json["config_r"], serde_json::json!(["rm"]));
    assert_eq!(json["config_default"], serde_json::json!(settings));
    assert_eq!(
        json["config_rm"],
        serde_json::json!(["bucket_update_workers"])
    );
}
