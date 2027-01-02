#![cfg(windows)]

#[path = "support/cabinet.rs"]
mod support_cabinet;

use std::{collections::BTreeMap, env, fs, path::Path, time::Duration};

use dokan_core::{
    Architecture, CancellationToken, HookContext, HookOperation, HookPhase, LoadedManifest,
    PhaseContext, PowerShellEventKind, PowerShellExecutionPolicy, PowerShellMessageLevel,
    PowerShellScript, PowerShellSession, SessionFailure, SessionOptions, run_powershell,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

#[path = "support/powershell_engines.rs"]
mod powershell_engines;

use powershell_engines::engines;

fn burn_bundle() -> Vec<u8> {
    let manifest = br#"<BurnManifest xmlns="http://schemas.microsoft.com/wix/2008/Burn"><UX><Payload SourcePath="u1" FilePath="named\tool.exe" /></UX><Payload SourcePath="a1" FilePath="packages\setup.msi" Packaging="embedded" /><Payload SourcePath="external" FilePath="external.msi" Packaging="external" /></BurnManifest>"#;
    let entries: [(&str, &[u8]); 2] = [("0", manifest), ("u1", b"burn-payload")];
    let cabinet = support_cabinet::mszip_cabinet(&entries);
    let attached_entries = [("a1", &b"attached-payload"[..])];
    let attached = support_cabinet::mszip_cabinet(&attached_entries);
    let mut bundle = vec![0; 512 + cabinet.len() + attached.len()];
    bundle[..2].copy_from_slice(b"MZ");
    bundle[60..64].copy_from_slice(&64u32.to_le_bytes());
    bundle[64..68].copy_from_slice(b"PE\0\0");
    bundle[70..72].copy_from_slice(&1u16.to_le_bytes());
    bundle[84..86].copy_from_slice(&224u16.to_le_bytes());
    bundle[88..90].copy_from_slice(&0x10bu16.to_le_bytes());
    bundle[312..320].copy_from_slice(b".wixburn");
    bundle[328..332].copy_from_slice(&56u32.to_le_bytes());
    bundle[332..336].copy_from_slice(&400u32.to_le_bytes());
    bundle[400..404].copy_from_slice(&0x00f1_4300u32.to_le_bytes());
    bundle[404..408].copy_from_slice(&2u32.to_le_bytes());
    bundle[424..428].copy_from_slice(&512u32.to_le_bytes());
    bundle[440..444].copy_from_slice(&1u32.to_le_bytes());
    bundle[444..448].copy_from_slice(&2u32.to_le_bytes());
    bundle[448..452].copy_from_slice(&(cabinet.len() as u32).to_le_bytes());
    bundle[452..456].copy_from_slice(&(attached.len() as u32).to_le_bytes());
    bundle[512..512 + cabinet.len()].copy_from_slice(&cabinet);
    bundle[512 + cabinet.len()..].copy_from_slice(&attached);
    bundle
}

/// The helper launches only this test executable, never a user program or installed package.
#[test]
fn native_helper_process_fixture() {
    if std::env::var("DOKAN_NATIVE_HELPER_FIXTURE").as_deref() != Ok("run") {
        return;
    }
    std::io::Write::write_all(&mut std::io::stdout(), b"native-helper-bytes\xff").unwrap();
    std::io::Write::write_all(&mut std::io::stderr(), b"native-helper-stderr\xfe").unwrap();
    std::process::exit(23);
}

#[tokio::test]
async fn expand_dark_archive_maps_ux_payload_and_removes_only_after_success() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        let source = payload.join("bundle.exe");
        fs::write(&source, burn_bundle()).unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-DarkArchive (Join-Path $dir 'bundle.exe') (Join-Path $dir 'expanded') -Removal"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read(payload.join("expanded/UX/named/tool.exe")).unwrap(),
            b"burn-payload"
        );
        assert_eq!(
            fs::read(payload.join("expanded/AttachedContainer/packages/setup.msi")).unwrap(),
            b"attached-payload"
        );
        assert!(payload.join("expanded/UX/manifest.xml").is_file());
        assert!(
            !payload
                .join("expanded/AttachedContainer/external.msi")
                .exists()
        );
        assert!(!source.exists());
        session.shutdown().await.unwrap();

        fs::write(&source, burn_bundle()).unwrap();
        let unsupported = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-DarkArchive (Join-Path $dir 'bundle.exe') (Join-Path $dir 'failed') -Switches @('-quiet')"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &unsupported,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .is_err()
        );
        assert!(source.exists());
        assert!(!payload.join("failed").exists());

        let mut malformed = burn_bundle();
        let ux_size = u32::from_le_bytes(malformed[448..452].try_into().unwrap()) as usize;
        malformed[512 + ux_size] = 0;
        fs::write(&source, malformed).unwrap();
        let malformed_manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-DarkArchive (Join-Path $dir 'bundle.exe') (Join-Path $dir 'malformed-output') -Removal"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &malformed_manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .is_err()
        );
        assert!(source.exists());
        assert!(!payload.join("malformed-output").exists());
    }
}

/// Compare actual managed helper completion and output with Scoop's explicit exit-code policy.
#[tokio::test]
async fn helper_requests_execute_during_hooks_and_preserve_native_bytes_and_exit_policy() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let mut settings = options(&engine, root.path());
        settings.environment.push((
            "DOKAN_NATIVE_HELPER_EXE".into(),
            std::env::current_exe().unwrap().into_os_string(),
        ));
        settings
            .environment
            .push(("DOKAN_NATIVE_HELPER_FIXTURE".into(), "run".into()));
        let source = json!({"version":"1", "post_install": [
            "$accepted = Invoke-ExternalCommand $env:DOKAN_NATIVE_HELPER_EXE @('--exact', 'native_helper_process_fixture', '--nocapture', '--quiet') -ContinueExitCodes @{23='expected continuation'}",
            "$rejected = Invoke-ExternalCommand $env:DOKAN_NATIVE_HELPER_EXE @('--exact', 'native_helper_process_fixture', '--nocapture', '--quiet')",
            "$manifest | Add-Member -NotePropertyName helper_accepted -NotePropertyValue ([bool] $accepted)",
            "$manifest | Add-Member -NotePropertyName helper_rejected -NotePropertyValue ([bool] $rejected)"
        ]});
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            settings,
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::process_helper_handler(
            dokan_core::ProcessLimits::default(),
        )));
        let result = session
            .run(HookPhase::PostInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(result.manifest.document()["helper_accepted"], true);
        assert_eq!(result.manifest.document()["helper_rejected"], false);
        let output = session.shutdown().await.unwrap();
        assert!(
            output
                .stdout
                .tail
                .windows(b"native-helper-bytes\xff".len())
                .any(|bytes| bytes == b"native-helper-bytes\xff")
        );
        assert!(
            output
                .stderr
                .tail
                .windows(b"native-helper-stderr\xfe".len())
                .any(|bytes| bytes == b"native-helper-stderr\xfe")
        );
    }
}

#[tokio::test]
async fn rejected_helper_cannot_be_caught_and_reported_as_success() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({"version":"1", "post_install":"try { Invoke-DokanHelper @{kind='process'; executable='C:/none.exe'; directory=$dir; arguments=@(); raw_arguments=$null; environment=@{}; success_codes=@(0)} } catch { Write-Output 'caught' }"});
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let error = session
            .run(HookPhase::PostInstall, phase(root.path()))
            .await
            .unwrap_err();
        assert!(
            matches!(error.failure, SessionFailure::Helper(_)),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn helper_ids_are_validated_before_the_dispatcher_can_execute() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({"version":"1", "post_install":"Write-DokanFrame @{type='helper'; id=$script:DokanActiveId; call_id=2; action=@{kind='process'; executable='C:/none.exe'; directory=$dir; arguments=@(); raw_arguments=$null; environment=@{}; success_codes=@(0)}}; Read-DokanFrame"});
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        session.set_helper_handler(Some(Arc::new(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(dokan_core::PowerShellHelperResult::Value(json!(true))) })
        })));
        let error = session
            .run(HookPhase::PostInstall, phase(root.path()))
            .await
            .unwrap_err();
        assert!(
            matches!(error.failure, SessionFailure::Protocol(_)),
            "{error:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn helper_deadline_cancels_and_awaits_the_action_before_worker_teardown() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let mut settings = options(&engine, root.path());
        settings.phase_timeout = Duration::from_secs(2);
        let source = json!({"version":"1", "post_install":"Invoke-DokanHelper @{kind='process'; executable='C:/none.exe'; directory=$dir; arguments=@(); raw_arguments=$null; environment=@{}; success_codes=@(0)}"});
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            settings,
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let finished = Arc::new(AtomicBool::new(false));
        let observed = finished.clone();
        session.set_helper_handler(Some(Arc::new(move |call| {
            let finished = observed.clone();
            Box::pin(async move {
                call.cancel.cancelled().await;
                finished.store(true, Ordering::SeqCst);
                Err(dokan_core::PowerShellHelperError::Rejected(
                    "cancelled".to_owned(),
                ))
            })
        })));
        let error = session
            .run(HookPhase::PostInstall, phase(root.path()))
            .await
            .unwrap_err();
        assert!(
            matches!(error.failure, SessionFailure::Timeout),
            "{error:?}"
        );
        assert!(finished.load(Ordering::SeqCst));
    }
}

fn options(engine: &Path, root: &Path) -> SessionOptions {
    let mut options = SessionOptions::new(engine.to_owned(), root.to_owned(), root.to_owned());
    options.environment = env::vars_os()
        .filter(|(key, _)| !key.to_string_lossy().starts_with("DOKAN_SESSION_"))
        .collect();
    options.execution_policy = PowerShellExecutionPolicy::Bypass;
    options.process_limits.timeout = Duration::from_secs(60);
    options.startup_timeout = Duration::from_secs(30);
    options.phase_timeout = Duration::from_secs(20);
    options
}

/// Suppress only helper framing and report only hooks that PowerShell actually selects.
#[tokio::test]
async fn hook_status_policy_preserves_authored_output_and_actual_boundaries() {
    use std::sync::{Arc, Mutex};
    for engine in engines() {
        for show in [false, true] {
            let root = TempDir::new().unwrap();
            let manifest = LoadedManifest::from_slice("fixture", &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": ["Write-Host 'Running pre_install script... Done.'", "Write-Output 'owned output'"],
                "post_install": ""
            })).unwrap()).unwrap();
            let source = manifest.document().clone();
            let mut settings = options(&engine, root.path());
            settings.show_hook_status = show;
            let mut session = PowerShellSession::start(
                settings,
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let observed = Arc::new(Mutex::new(Vec::new()));
            session.set_hook_observer(Some({
                let observed = observed.clone();
                Arc::new(move |phase, running| observed.lock().unwrap().push((phase, running)))
            }));
            session
                .run(HookPhase::PreInstall, phase(root.path()))
                .await
                .unwrap();
            session
                .run(HookPhase::PostInstall, phase(root.path()))
                .await
                .unwrap();
            let output = session.shutdown().await.unwrap();
            let text = String::from_utf8_lossy(&output.stdout.tail);
            assert_eq!(
                text.matches("Running pre_install script...").count(),
                if show { 2 } else { 1 },
                "{engine:?}: {text}"
            );
            assert_eq!(
                text.matches("Done.").count(),
                if show { 2 } else { 1 },
                "{engine:?}: {text}"
            );
            assert!(text.contains("owned output"), "{text}");
            assert_eq!(
                *observed.lock().unwrap(),
                [
                    (HookPhase::PreInstall, true),
                    (HookPhase::PreInstall, false)
                ]
            );
            assert_eq!(manifest.document(), &source);
        }
    }
}

/// Captured script output is delivered with its hook phase and removed from package stdout.
#[tokio::test]
async fn hook_output_observer_receives_bounded_script_text() {
    use std::sync::{Arc, Mutex};
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            br#"{"version":"1","pre_install":["Write-Host 'host text'","Write-Output 'hook text'"]}"#,
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let observed = Arc::new(Mutex::new(Vec::new()));
        session.set_hook_output_observer(Some({
            let observed = observed.clone();
            Arc::new(move |phase, text, truncated| {
                observed
                    .lock()
                    .unwrap()
                    .push((phase, text.to_owned(), truncated));
            })
        }));
        session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        let output = session.shutdown().await.unwrap();
        assert_eq!(
            *observed.lock().unwrap(),
            [
                (HookPhase::PreInstall, "host text".to_owned(), false),
                (HookPhase::PreInstall, "hook text".to_owned(), false)
            ]
        );
        let stdout = String::from_utf8_lossy(&output.stdout.tail);
        assert!(!stdout.contains("host text"));
        assert!(!stdout.contains("hook text"));
    }
}

/// Notes and captured output must keep surrogate pairs intact at both UTF-16 limits.
#[tokio::test]
async fn notes_and_hook_output_truncate_before_split_surrogate_pairs() {
    use std::sync::{Arc, Mutex};

    let manifest = LoadedManifest::from_slice(
        "fixture",
        br#"{
            "version": "1",
            "notes": "$('x' * 8191)$([char]::ConvertFromUtf32(0x1F600))",
            "pre_install": [
                "$pair = [char]::ConvertFromUtf32(0x1F600)",
                "('x' * 8191) + $pair",
                "1..6 | ForEach-Object { 'y' * 8192 }",
                "'x' * 8191",
                "'a' + $pair",
                "'b'",
                "'exhausted'"
            ]
        }"#,
    )
    .unwrap();
    let prefix = "x".repeat(8191);
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let observed = Arc::new(Mutex::new(Vec::new()));
        session.set_hook_output_observer(Some({
            let observed = observed.clone();
            Arc::new(move |_, text, truncated| {
                observed.lock().unwrap().push((text.to_owned(), truncated));
            })
        }));
        session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        let notes = session.notes(phase(root.path())).await.unwrap();
        session.shutdown().await.unwrap();
        assert_eq!(
            notes,
            Some(format!("{prefix}\nwarning: expanded notes were truncated"))
        );

        let mut expected = vec![(prefix.clone(), true)];
        expected.extend(vec![("y".repeat(8192), false); 6]);
        expected.push((prefix.clone(), false));
        // Two units remain. Dropping the pair after 'a' leaves room for 'b'.
        expected.extend([
            ("a".into(), true),
            ("b".into(), false),
            (String::new(), true),
        ]);
        assert_eq!(*observed.lock().unwrap(), expected);
    }
}

/// Streaming hook capture must bound empty frames, preserve order and complete trailing side effects.
#[tokio::test]
async fn hook_output_streams_with_frame_cap_and_finishes_hook_side_effects() {
    use std::sync::{Arc, Mutex};

    let manifest = LoadedManifest::from_slice(
        "fixture",
        br#"{
            "version": "1",
            "pre_install": [
                "Write-Host 'host-first'",
                "'stdout-second'",
                "1..4100 | ForEach-Object { '' }",
                "Set-Content -LiteralPath (Join-Path $dir 'finished.txt') -Value 'done'"
            ],
            "post_install": [
                "throw 'boom'"
            ]
        }"#,
    )
    .unwrap();
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let current = phase(root.path()).dir;
        std::fs::create_dir_all(&current).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let observed = Arc::new(Mutex::new(Vec::new()));
        session.set_hook_output_observer(Some({
            let observed = observed.clone();
            Arc::new(move |_, text, truncated| {
                observed.lock().unwrap().push((text.to_owned(), truncated));
            })
        }));
        session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(current.join("finished.txt"))
                .unwrap()
                .trim(),
            "done"
        );
        let lines = observed.lock().unwrap().clone();
        assert_eq!(lines[0], ("host-first".into(), false));
        assert_eq!(lines[1], ("stdout-second".into(), false));
        // 4096 accepted frames plus one final empty truncation notice.
        assert_eq!(lines.len(), 4097);
        assert_eq!(lines.last(), Some(&(String::new(), true)));

        let error = session
            .run(HookPhase::PostInstall, phase(root.path()))
            .await
            .unwrap_err();
        assert!(matches!(error.failure, SessionFailure::Script(_)));
    }
}

fn context(root: &Path, architecture: Architecture, global: bool) -> HookContext {
    HookContext {
        app: "fixture".into(),
        architecture,
        global,
        cmd: HookOperation::Install,
        dir: root.join("apps/fixture/generation"),
        original_dir: root.join("apps/fixture/generation"),
        persist_dir: root.join("persist/fixture"),
        app_dir: root.join("apps/fixture"),
        scoop_dir: root.join("user"),
        global_dir: root.join("global"),
        cache_dir: root.join("cache"),
        config_file: root.join("config.json"),
        config: json!({"flag": false, "empty": "", "null": null, "text": "日本語"}),
        bucket: Some("test-bucket".into()),
        url: Some("https://example.invalid/fixture.json".into()),
        filenames: vec!["archive with spaces.zip".into()],
        install_info: json!({"architecture": architecture}),
        installed_versions: [("lua".into(), "5.5.0".into())].into(),
    }
}

fn phase(root: &Path) -> PhaseContext {
    PhaseContext {
        dir: root.join("apps/fixture/current"),
        environment: BTreeMap::new(),
    }
}

const OBSERVE: &str = r#"
$manifest._test.rows += [pscustomobject]@{
    phase = $HookType
    processor = $ProcessorArchitecture
    app = $app
    version = $version
    architecture = $architecture
    global = $global
    cmd = $cmd
    dir = $dir
    original = $original_dir
    persist = $persist_dir
    app_dir = $appDir
    bucket = $bucket
    url = $url
    filename = $fname[0]
    config_file = $configFile
    cache = $cachedir
    base = (basedir $global)
    apps = (appsdir $global)
    shims = (shimdir $global)
    modules = (modulesdir $global)
    app_path = (appdir $app $global)
    version_path = (versiondir $app $version $global)
    persist_path = (persistdir $app $global)
    flag = (get_config FLAG 'fallback')
    empty = (get_config EMPTY 'fallback')
    null = (get_config NULL 'fallback')
    missing = (get_config MISSING 'fallback')
    config_type = $scoopConfig.GetType().FullName
    manifest_type = $manifest.GetType().FullName
    architecture_type = $architecture.GetType().FullName
    global_type = $global.GetType().FullName
    installer_path = $Path
    installer_name = $Name
    installer_app = $AppName
    installer_type = $type
    env_before = $env:DOKAN_SESSION_VALUE
    local_before = [bool] (Get-Variable -Name FixtureLocal -ErrorAction SilentlyContinue)
    same_process = (!$env:DOKAN_SESSION_PID -or $env:DOKAN_SESSION_PID -eq [string] $PID)
}
$FixtureLocal = 'must not escape'
$dir = 'must not escape'
$env:DOKAN_SESSION_PID = [string] $PID
$env:DOKAN_SESSION_VALUE = 'from hook 日本語'
$manifest._test.literal = 'literal $version $(throw "data")'
$manifest = [pscustomobject]@{ version = 'local replacement' }
Write-Output 'ordinary output {"type":"complete","id":999}'
info 'message'
warn 'warning'
error 'message only'
success 'success'
"#;

fn source() -> Value {
    json!({
        "version": "upstream-opaque+version", "_test": {"rows": [], "literal": "", "selected": ""},
        "pre_install": OBSERVE, "post_install": [OBSERVE, ""],
        "pre_uninstall": OBSERVE, "post_uninstall": OBSERVE,
        "installer": {"script": OBSERVE}, "uninstaller": {"script": [OBSERVE]},
        "architecture": { "64bit": {"pre_install": ["$manifest._test.selected = 'architecture'", OBSERVE]},
            "32bit": {"pre_install": [], "installer": {"keep": true}},
            "arm64": {"pre_install": "", "post_install": []} }
    })
}

fn all_phases() -> [HookPhase; 6] {
    [
        HookPhase::PreInstall,
        HookPhase::Installer,
        HookPhase::PostInstall,
        HookPhase::PreUninstall,
        HookPhase::Uninstaller,
        HookPhase::PostUninstall,
    ]
}

async fn reference(
    engine: &Path,
    root: &Path,
    context: &HookContext,
    source: &Value,
    phases: &[(HookPhase, PhaseContext)],
) -> (Vec<Value>, Vec<u8>) {
    let input = root.join("reference");
    fs::create_dir(&input).unwrap();
    for (name, text) in [
        (
            "reference.ps1",
            include_str!("fixtures/scoop/reference.ps1"),
        ),
        ("driver.ps1", include_str!("fixtures/scoop/driver.ps1")),
    ] {
        let mut bytes = vec![0xef, 0xbb, 0xbf];
        bytes.extend_from_slice(text.as_bytes());
        fs::write(input.join(name), bytes).unwrap();
    }
    fs::write(
        input.join("context.json"),
        serde_json::to_vec(context).unwrap(),
    )
    .unwrap();
    fs::write(
        input.join("source.json"),
        serde_json::to_vec(source).unwrap(),
    )
    .unwrap();
    let phases: Vec<_> = phases
        .iter()
        .map(|(name, context)| json!({"name": name, "context": context}))
        .collect();
    fs::write(
        input.join("phases.json"),
        serde_json::to_vec(&phases).unwrap(),
    )
    .unwrap();
    let options = options(engine, root);
    let mut script =
        PowerShellScript::new(engine.to_owned(), input.join("driver.ps1"), root.to_owned());
    script.args.push(input.clone().into_os_string());
    script.environment = options.environment;
    script.execution_policy = options.execution_policy;
    let output = run_powershell(script, options.process_limits, &CancellationToken::new())
        .await
        .unwrap();
    let snapshots: Vec<String> =
        serde_json::from_slice(&fs::read(input.join("snapshots.json")).unwrap()).unwrap();
    (
        snapshots
            .iter()
            .map(|source| serde_json::from_str(source).unwrap())
            .collect(),
        output.stdout.tail,
    )
}

#[tokio::test]
async fn pretty_json_handles_scoop_manifest_shapes_and_pipeline_boundaries_on_both_engines() {
    let input = json!({
        "nested": {"values": [1, {"text": "quote: \\\" slash: \\\\ line: \\n tab: \\t"}]},
        "one": ["single"],
        "multiline": " first \r\n second "
    });
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let script_path = root.path().join("pretty-json.ps1");
        let script = format!(
            ". ([scriptblock]::Create(@'\n{}\n'@))\n\
             $manifestInput = '{}' | ConvertFrom-Json\n\
             $jetbrains = @{{ autostart = $false; install_location = 'C:\\apps'; update = @{{ install_automatically = $false }} }}\n\
             $ydl = @{{ UpdateInterval = 'Never'; DefaultDownloadArchive = ''; DefaultDownloadDirectory = 'C:\\persist\\download' }}\n\
             $multi = @(@(1, 2) | ConvertToPrettyJson)\n\
             $result = [ordered]@{{ nested = (ConvertToPrettyJson -data $manifestInput); jetbrains = (ConvertToPrettyJson -data $jetbrains); ydl = ($ydl | ConvertToPrettyJson); top_array = (ConvertToPrettyJson -data @(1, @{{ value = 2 }})); multi = $multi; empty_object = (ConvertToPrettyJson -data ([pscustomobject]@{{}})); empty_array = (ConvertToPrettyJson -data @()) }}\n\
             ConvertTo-Json -InputObject $result -Depth 8 -Compress",
            include_str!("../src/powershell/compat.ps1"),
            serde_json::to_string(&input).unwrap().replace('\'', "''")
        );
        fs::write(&script_path, script).unwrap();
        let settings = options(&engine, root.path());
        let mut process = PowerShellScript::new(engine, script_path, root.path().to_owned());
        process.environment = settings.environment;
        process.execution_policy = settings.execution_policy;
        let output = run_powershell(process, settings.process_limits, &CancellationToken::new())
            .await
            .unwrap();
        let output = String::from_utf8(output.stdout.tail).unwrap();
        let results: Value = serde_json::from_str(output.trim()).unwrap();
        let pretty = results["nested"].as_str().unwrap();
        let parsed: Value = serde_json::from_str(pretty).unwrap();
        assert_eq!(
            parsed["nested"]["values"][1]["text"],
            input["nested"]["values"][1]["text"]
        );
        assert_eq!(parsed["one"], "single");
        assert_eq!(parsed["multiline"], json!(["first", "second"]));
        assert!(pretty.contains("\r\n"));
        assert!(pretty.contains("    \"nested\""));
        for key in ["jetbrains", "ydl"] {
            let encoded = results[key].as_str().unwrap();
            let value: Value = serde_json::from_str(encoded).unwrap();
            assert!(value.is_object());
            assert!(encoded.contains("\r\n"));
        }
        let top_array: Value =
            serde_json::from_str(results["top_array"].as_str().unwrap()).unwrap();
        assert_eq!(top_array, json!([1, {"value": 2}]));
        let multi = results["multi"].as_array().unwrap();
        assert_eq!(multi.len(), 2);
        assert_eq!(multi[0], "1");
        assert_eq!(multi[1], "2");
        assert_eq!(results["empty_object"], "{}");
        assert_eq!(results["empty_array"], "[]");
    }
}

#[tokio::test]
async fn shortcut_folder_is_read_only_and_rejects_missing_or_global_destinations() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let destination = root.path().join("not-created");
        let script_path = root.path().join("shortcut-folder.ps1");
        let script = format!(
            ". ([scriptblock]::Create(@'\n{}\n'@))\n\
             $script:DokanShortcutFolder = '{}'\n\
             $configured = shortcut_folder $false\n\
             $created = Test-Path -LiteralPath $script:DokanShortcutFolder\n\
             $globalRejected = $false\n\
             try {{ shortcut_folder $true | Out-Null }} catch {{ $globalRejected = $true }}\n\
             $script:DokanShortcutFolder = $null\n\
             $missingRejected = $false\n\
             try {{ shortcut_folder $false | Out-Null }} catch {{ $missingRejected = $true }}\n\
             ConvertTo-Json -Compress -InputObject @{{ configured = $configured; created = $created; global_rejected = $globalRejected; missing_rejected = $missingRejected }}",
            include_str!("../src/powershell/compat.ps1"),
            destination.to_string_lossy().replace('\'', "''")
        );
        fs::write(&script_path, script).unwrap();
        let settings = options(&engine, root.path());
        let mut process = PowerShellScript::new(engine, script_path, root.path().to_owned());
        process.environment = settings.environment;
        process.execution_policy = settings.execution_policy;
        let output = run_powershell(process, settings.process_limits, &CancellationToken::new())
            .await
            .unwrap();
        let result: Value =
            serde_json::from_slice(&output.stdout.tail).expect("PowerShell emits JSON");
        assert_eq!(result["configured"], destination.to_string_lossy().as_ref());
        assert_eq!(result["created"], false);
        assert_eq!(result["global_rejected"], true);
        assert_eq!(result["missing_rejected"], true);
        assert!(!destination.exists());
    }
}

#[tokio::test]
async fn session_matches_pinned_scoop_context_scope_helpers_and_all_hook_phases() {
    for engine in engines() {
        for (architecture, global, operation) in [
            (Architecture::X64, false, HookOperation::Install),
            (Architecture::X86, true, HookOperation::Uninstall),
            (Architecture::Arm64, false, HookOperation::Update),
        ] {
            let root = TempDir::new().unwrap();
            let source = source();
            let manifest =
                LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap())
                    .unwrap();
            let mut context = context(root.path(), architecture, global);
            context.cmd = operation;
            let mut phases: Vec<_> = all_phases()
                .into_iter()
                .map(|name| (name, phase(root.path())))
                .collect();
            phases[0].1.dir = context.dir.clone();
            phases[2]
                .1
                .environment
                .insert("DOKAN_SESSION_VALUE".into(), Some("from native".into()));
            phases[3]
                .1
                .environment
                .insert("DOKAN_SESSION_VALUE".into(), None);
            let (expected, stdout) =
                reference(&engine, root.path(), &context, &source, &phases).await;
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                context,
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            assert!(matches!(
                session.engine().edition.as_str(),
                "Desktop" | "Core"
            ));
            for ((name, phase), expected) in phases.into_iter().zip(expected) {
                let result = session.run(name, phase).await.unwrap();
                assert_eq!(
                    result.manifest.document(),
                    &expected,
                    "{engine:?} {architecture:?} {name:?}"
                );
                for row in result.manifest.document()["_test"]["rows"]
                    .as_array()
                    .unwrap()
                {
                    assert_eq!(row["same_process"], true);
                    assert_eq!(row["local_before"], false);
                }
            }
            let output = session.shutdown().await.unwrap();
            assert_eq!(output.stdout.tail, stdout, "{engine:?} output differs");
            assert_eq!(manifest.document(), &source);
        }
    }
}

#[tokio::test]
async fn admin_and_friendly_path_helpers_match_scoop_behavior() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "$DokanAdminRole = [Security.Principal.WindowsBuiltInRole]::Administrator",
                "$DokanIdentity = [Security.Principal.WindowsIdentity]::GetCurrent()",
                "$DokanPrincipal = [Security.Principal.WindowsPrincipal] $DokanIdentity",
                "$manifest | Add-Member -NotePropertyName is_admin_result -NotePropertyValue (is_admin) -Force",
                "$manifest | Add-Member -NotePropertyName expected_admin -NotePropertyValue ($DokanPrincipal.IsInRole($DokanAdminRole)) -Force",
                "$DokanHome = (Get-PSProvider 'FileSystem').Home.TrimEnd('\\')",
                "$DokanOutside = Join-Path $env:ProgramFiles 'dokan-helper-test'",
                "$manifest | Add-Member -NotePropertyName friendly_home -NotePropertyValue (friendly_path \"$DokanHome\\dokan-helper-test\") -Force",
                "$manifest | Add-Member -NotePropertyName friendly_outside -NotePropertyValue (friendly_path $DokanOutside) -Force",
                "$manifest | Add-Member -NotePropertyName original_outside -NotePropertyValue $DokanOutside -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(
            result.manifest.document()["is_admin_result"],
            result.manifest.document()["expected_admin"]
        );
        assert_eq!(
            result.manifest.document()["friendly_home"],
            "~\\dokan-helper-test"
        );
        assert_eq!(
            result.manifest.document()["friendly_outside"],
            result.manifest.document()["original_outside"]
        );
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn installed_and_currentdir_use_the_explicit_portable_snapshot() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "$manifest | Add-Member -NotePropertyName installed_qualified -NotePropertyValue (installed 'bucket/lua') -Force",
                "$manifest | Add-Member -NotePropertyName installed_local -NotePropertyValue (installed 'lua' $false) -Force",
                "$manifest | Add-Member -NotePropertyName installed_global_positional -NotePropertyValue (installed 'lua' $true) -Force",
                "$manifest | Add-Member -NotePropertyName installed_switch -NotePropertyValue (installed 'lua' -Global) -Force",
                "$manifest | Add-Member -NotePropertyName installed_missing -NotePropertyValue (installed 'missing') -Force",
                "$manifest | Add-Member -NotePropertyName current_local -NotePropertyValue (currentdir 'lua') -Force",
                "$manifest | Add-Member -NotePropertyName current_global_positional -NotePropertyValue (currentdir 'lua' $true) -Force",
                "$manifest | Add-Member -NotePropertyName current_global_switch -NotePropertyValue (currentdir 'lua' -Global:$true) -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        let document = result.manifest.document();
        assert_eq!(document["installed_qualified"], true);
        assert_eq!(document["installed_local"], true);
        assert_eq!(document["installed_global_positional"], false);
        assert_eq!(document["installed_switch"], false);
        assert_eq!(document["installed_missing"], false);
        let normalize_path = |value: &str| value.replace('\\', "/");
        assert_eq!(
            normalize_path(document["current_local"].as_str().unwrap()),
            normalize_path(
                root.path()
                    .join("user/apps/lua/current")
                    .to_string_lossy()
                    .as_ref()
            )
        );
        assert_eq!(
            normalize_path(document["current_global_positional"].as_str().unwrap()),
            normalize_path(
                root.path()
                    .join("global/apps/lua/current")
                    .to_string_lossy()
                    .as_ref()
            )
        );
        assert_eq!(
            normalize_path(document["current_global_switch"].as_str().unwrap()),
            normalize_path(
                root.path()
                    .join("global/apps/lua/current")
                    .to_string_lossy()
                    .as_ref()
            )
        );
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn get_app_file_path_is_limited_to_installed_current_payloads() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "$manifest | Add-Member -NotePropertyName app_file -NotePropertyValue (Get-AppFilePath 'bucket/lua' 'bin/swift.exe') -Force",
                "$manifest | Add-Member -NotePropertyName missing_file -NotePropertyValue (Get-AppFilePath 'lua' 'missing.exe') -Force",
                "$manifest | Add-Member -NotePropertyName missing_app -NotePropertyValue (Get-AppFilePath 'absent' 'bin/swift.exe') -Force",
                "$manifest | Add-Member -NotePropertyName traversal -NotePropertyValue (Get-AppFilePath 'lua' '../outside') -Force",
                "$manifest | Add-Member -NotePropertyName rooted -NotePropertyValue (Get-AppFilePath 'lua' 'C:\\outside') -Force",
                "$manifest | Add-Member -NotePropertyName wildcard -NotePropertyValue (Get-AppFilePath 'lua' 'bin/*.exe') -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        let document = result.manifest.document();
        for key in [
            "app_file",
            "missing_file",
            "missing_app",
            "traversal",
            "rooted",
            "wildcard",
        ] {
            assert!(document[key].is_null(), "{key}");
        }
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn get_env_var_reads_raw_user_values_and_rejects_global_scope() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "$DokanEnvironmentKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')",
                "try { $DokanExpectedEnv = $DokanEnvironmentKey.GetValue('PATH', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames) } finally { if ($DokanEnvironmentKey) { $DokanEnvironmentKey.Dispose() } }",
                "$manifest | Add-Member -NotePropertyName expected_user_env -NotePropertyValue $DokanExpectedEnv -Force",
                "$manifest | Add-Member -NotePropertyName actual_user_env -NotePropertyValue (Get-EnvVar -Name 'PATH') -Force",
                "try { Get-EnvVar -Name 'PATH' -Global | Out-Null; $DokanGlobalRejected = $false } catch { $DokanGlobalRejected = $true }",
                "$manifest | Add-Member -NotePropertyName global_env_rejected -NotePropertyValue $DokanGlobalRejected -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(
            result.manifest.document()["actual_user_env"],
            result.manifest.document()["expected_user_env"]
        );
        assert!(
            result.manifest.document()["global_env_rejected"]
                .as_bool()
                .unwrap()
        );
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn absolute_path_helpers_resolve_missing_paths_and_preserve_roots() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "$DokanInputPath = (Join-Path $dir 'missing-path') + '\\'",
                "$DokanResolvedPath = Get-AbsolutePath $DokanInputPath",
                "$manifest | Add-Member -NotePropertyName absolute_path -NotePropertyValue $DokanResolvedPath -Force",
                "$manifest | Add-Member -NotePropertyName legacy_fullpath -NotePropertyValue (fullpath $DokanInputPath) -Force",
                "$manifest | Add-Member -NotePropertyName root_path -NotePropertyValue (Get-AbsolutePath ([System.IO.Path]::GetPathRoot($dir))) -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        let absolute = result.manifest.document()["absolute_path"]
            .as_str()
            .unwrap();
        assert!(std::path::Path::new(absolute).is_absolute());
        assert!(absolute.ends_with("missing-path"));
        assert_eq!(
            result.manifest.document()["legacy_fullpath"],
            result.manifest.document()["absolute_path"]
        );
        assert_eq!(
            result.manifest.document()["root_path"],
            std::path::Path::new(absolute)
                .ancestors()
                .last()
                .unwrap()
                .to_string_lossy()
                .as_ref()
        );
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn relative_path_helpers_enforce_directory_boundaries() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "$DokanFrom = Join-Path $dir 'Parent'",
                "$DokanInside = Join-Path $DokanFrom 'Child'",
                "$DokanSibling = Join-Path $dir 'Parent-other\\Child'",
                "$manifest | Add-Member -NotePropertyName relative_path -NotePropertyValue (Get-RelativePath $DokanFrom $DokanInside) -Force",
                "$manifest | Add-Member -NotePropertyName same_directory -NotePropertyValue (is_in_dir $DokanFrom $DokanFrom) -Force",
                "$manifest | Add-Member -NotePropertyName inside_directory -NotePropertyValue (is_in_dir $DokanFrom $DokanInside) -Force",
                "$manifest | Add-Member -NotePropertyName sibling_is_outside -NotePropertyValue (-not (is_in_dir $DokanFrom $DokanSibling)) -Force",
                "$manifest | Add-Member -NotePropertyName outside_relative -NotePropertyValue (Get-RelativePath $DokanFrom $DokanSibling) -Force",
                "$manifest | Add-Member -NotePropertyName sibling_path -NotePropertyValue $DokanSibling -Force",
                "$manifest | Add-Member -NotePropertyName case_insensitive -NotePropertyValue (is_in_dir ($DokanFrom.ToUpperInvariant()) ($DokanInside.ToUpperInvariant())) -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(result.manifest.document()["relative_path"], "Child");
        for key in [
            "same_directory",
            "inside_directory",
            "sibling_is_outside",
            "case_insensitive",
        ] {
            assert!(result.manifest.document()[key].as_bool().unwrap(), "{key}");
        }
        assert_eq!(
            result.manifest.document()["outside_relative"],
            result.manifest.document()["sibling_path"]
        );
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn command_and_path_matching_helpers_are_read_only() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let shim_dir = root.path().join("user").join("shims");
        fs::create_dir_all(&shim_dir).unwrap();
        let launcher = shim_dir.join("owned.exe");
        fs::write(&launcher, b"test launcher").unwrap();
        fs::write(shim_dir.join("owned.shim"), b"not Scoop path= syntax").unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "$DokanBeforePath = $env:PATH",
                "$DokanParts = @(Split-PathLikeEnvVar -Pattern @('*\\tools', 'C:\\Apps\\*') -Path 'C:\\Apps\\one;C:\\Else;C:\\tools;;')",
                "$DokanEmptyCount = @(Split-PathLikeEnvVar -Pattern @('*') -Path '').Count",
                "$DokanNullCount = @(Split-PathLikeEnvVar -Pattern @('*') -Path $null).Count",
                "$manifest | Add-Member -NotePropertyName matched_paths -NotePropertyValue $DokanParts[0] -Force",
                "$manifest | Add-Member -NotePropertyName remaining_paths -NotePropertyValue $DokanParts[1] -Force",
                "$manifest | Add-Member -NotePropertyName empty_split_count -NotePropertyValue $DokanEmptyCount -Force",
                "$manifest | Add-Member -NotePropertyName null_split_count -NotePropertyValue $DokanNullCount -Force",
                "$manifest | Add-Member -NotePropertyName path_unchanged -NotePropertyValue ($env:PATH -ceq $DokanBeforePath) -Force",
                "$DokanKnownCommandPath = Get-CommandPath 'powershell.exe'",
                "$manifest | Add-Member -NotePropertyName known_command -NotePropertyValue ([bool]$DokanKnownCommandPath) -Force",
                "$manifest | Add-Member -NotePropertyName known_command_path -NotePropertyValue $DokanKnownCommandPath -Force",
                "$manifest | Add-Member -NotePropertyName managed_command_path -NotePropertyValue (Get-CommandPath 'owned') -Force",
                "Set-Alias -Name dokan-pwsh-alias -Value powershell.exe",
                "$manifest | Add-Member -NotePropertyName alias_path -NotePropertyValue (Get-CommandPath 'dokan-pwsh-alias') -Force",
                "Set-Alias -Name dokan-cycle-a -Value dokan-cycle-b",
                "Set-Alias -Name dokan-cycle-b -Value dokan-cycle-a",
                "$manifest | Add-Member -NotePropertyName alias_cycle_stops -NotePropertyValue ($null -eq (Get-CommandPath 'dokan-cycle-a')) -Force",
                "$manifest | Add-Member -NotePropertyName wildcard_command -NotePropertyValue ([bool](Get-CommandPath 'powershell*')) -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut settings = options(&engine, root.path());
        let path = env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![shim_dir.clone()];
        paths.extend(env::split_paths(&path));
        let session_path = env::join_paths(paths).unwrap();
        if let Some((_, value)) = settings
            .environment
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        {
            *value = session_path;
        } else {
            settings.environment.push(("PATH".into(), session_path));
        }
        let mut session = PowerShellSession::start(
            settings,
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(
            result.manifest.document()["matched_paths"],
            "C:\\tools;C:\\Apps\\one"
        );
        assert_eq!(result.manifest.document()["remaining_paths"], "C:\\Else");
        assert_eq!(result.manifest.document()["empty_split_count"], 2);
        assert_eq!(result.manifest.document()["null_split_count"], 2);
        for key in ["path_unchanged", "known_command"] {
            assert!(result.manifest.document()[key].as_bool().unwrap(), "{key}");
        }
        for key in ["alias_cycle_stops", "wildcard_command"] {
            assert!(result.manifest.document()[key].as_bool().unwrap(), "{key}");
        }
        assert_eq!(
            result.manifest.document()["managed_command_path"],
            launcher.to_string_lossy().as_ref()
        );
        assert_eq!(
            result.manifest.document()["alias_path"],
            result.manifest.document()["known_command_path"]
        );
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn scoop_add_and_remove_path_helpers_update_the_effective_integration() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let path = root.path().join("persist").join("fixture").join("bin");
        fs::create_dir_all(&path).unwrap();
        let source = json!({
            "version": "1",
            "pre_install": "Add-Path -Path (Join-Path $persist_dir 'bin') -Force -Quiet",
            "uninstaller": {
                "script": [
                    "Remove-Path -Path (Join-Path $persist_dir 'bin') -Quiet",
                    "$manifest | Add-Member -NotePropertyName path_after_remove -NotePropertyValue $env:PATH -Force"
                ]
            }
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut settings = options(&engine, root.path());
        settings
            .environment
            .retain(|(name, _)| !name.eq_ignore_ascii_case("PATH"));
        settings
            .environment
            .push(("PATH".into(), "C:\\DokanTestSeed".into()));
        let mut session = PowerShellSession::start(
            settings,
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        let installed = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(
            installed.manifest.document()["env_add_path"],
            json!([path.to_string_lossy()])
        );

        let removed = session
            .run(HookPhase::Uninstaller, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(
            removed.manifest.document()["env_add_path"],
            installed.manifest.document()["env_add_path"]
        );
        let path_after_remove = removed.manifest.document()["path_after_remove"]
            .as_str()
            .unwrap();
        assert!(path_after_remove.contains("C:\\DokanTestSeed"));
        assert!(!path_after_remove.contains(&path.to_string_lossy().to_string()));
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn ensure_creates_only_under_payload_or_persist_and_returns_the_path() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        let current = root.path().join("apps/fixture/current");
        let persist = root.path().join("persist/fixture");
        fs::create_dir_all(&payload).unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "$payload_created = ensure (Join-Path $dir 'config\\nested')",
                "$persist_created = ensure (Join-Path $persist_dir 'settings\\nested')",
                "$manifest | Add-Member -NotePropertyName ensure_results -NotePropertyValue @($payload_created, $persist_created) -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![
                (current.clone(), payload.clone()),
                (persist.clone(), persist.clone()),
            ],
            payload.clone(),
        )));

        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(
            result.manifest.document()["ensure_results"],
            json!([
                payload.join("config").join("nested").to_string_lossy(),
                persist.join("settings").join("nested").to_string_lossy()
            ])
        );
        assert!(payload.join("config").join("nested").is_dir());
        assert!(persist.join("settings").join("nested").is_dir());
        session.shutdown().await.unwrap();

        let outside = root.path().join("outside");
        let source = json!({
            "version": "1",
            "pre_install": format!("ensure '{}'", outside.display())
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(current, payload.clone()), (persist.clone(), persist)],
            payload,
        )));
        assert!(
            session
                .run(HookPhase::PreInstall, phase(root.path()))
                .await
                .is_err()
        );
        assert!(!outside.exists());
    }
}

/// Exercise Scoop movedir through the lifecycle bridge on both PowerShell engines.
#[tokio::test]
async fn movedir_flattens_payload_and_preserves_source_on_collision_on_both_engines() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        let current = payload.clone();
        let persist = root.path().join("persist/fixture");
        fs::create_dir_all(payload.join("wrapper")).unwrap();
        fs::write(payload.join("wrapper").join("app.exe"), b"app").unwrap();
        fs::write(payload.join("wrapper").join("occupied"), b"source").unwrap();
        fs::write(payload.join("occupied"), b"destination").unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "movedir (Join-Path $dir 'wrapper') $dir"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(current, payload.clone()), (persist.clone(), persist)],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .is_err()
        );
        assert_eq!(
            fs::read(payload.join("wrapper").join("app.exe")).unwrap(),
            b"app"
        );
        assert_eq!(fs::read(payload.join("occupied")).unwrap(), b"destination");
        assert!(!payload.join("app.exe").exists());
        session.shutdown().await.unwrap_err();
    }
}

#[tokio::test]
async fn movedir_successfully_flattens_and_rejects_external_or_wrong_phase_paths() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        let current = payload.clone();
        let persist = root.path().join("persist/fixture");
        fs::create_dir_all(payload.join("wrapper")).unwrap();
        fs::write(payload.join("wrapper").join("app.exe"), b"app").unwrap();
        let source = json!({
            "version": "1",
            "pre_install": ["movedir (Join-Path $dir 'wrapper') $dir"]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![
                (current.clone(), payload.clone()),
                (persist.clone(), persist.clone()),
            ],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(fs::read(payload.join("app.exe")).unwrap(), b"app");
        assert!(!payload.join("wrapper").exists());
        session.shutdown().await.unwrap();

        let external = root.path().join("outside");
        fs::create_dir(&external).unwrap();
        let source = json!({
            "version": "1",
            "post_install": [format!("movedir '{}' $dir", external.display())]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(current, payload.clone()), (persist.clone(), persist)],
            payload,
        )));
        assert!(
            session
                .run(HookPhase::PostInstall, phase(root.path()))
                .await
                .is_err()
        );
        assert!(external.is_dir());
        session.shutdown().await.unwrap_err();
    }
}

#[tokio::test]
async fn movedir_rejects_payload_junctions_before_mutation_on_both_engines() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        let persist = root.path().join("persist/fixture");
        let outside = root.path().join("outside");
        fs::create_dir_all(payload.join("source")).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"outside").unwrap();
        junction::create(&outside, payload.join("source/linked")).unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": ["movedir (Join-Path $dir 'source') (Join-Path $dir 'destination')"]
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![
                (payload.clone(), payload.clone()),
                (persist.clone(), persist),
            ],
            payload.clone(),
        )));
        let failure = session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(failure.failure, SessionFailure::Helper(_)));
        assert!(payload.join("source/linked").exists());
        assert!(!payload.join("destination").exists());
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"outside");
        session.shutdown().await.unwrap_err();
        junction::delete(payload.join("source/linked")).unwrap();
    }
}

/// Build a tiny in-memory 7z archive for helper-session tests.
fn seven_zip_fixture(name: &str, bytes: &[u8]) -> Vec<u8> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};

    let mut writer = ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    writer
        .push_archive_entry(
            ArchiveEntry::new_file(name),
            Some(std::io::Cursor::new(bytes)),
        )
        .unwrap();
    writer.finish().unwrap().into_inner()
}

fn seven_zip_tree_fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};

    let mut writer = ArchiveWriter::new(std::io::Cursor::new(Vec::new())).unwrap();
    for (name, bytes) in entries {
        writer
            .push_archive_entry(
                ArchiveEntry::new_file(name),
                Some(std::io::Cursor::new(bytes.to_vec())),
            )
            .unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn zip_tree_fixture(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut writer, bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn hook_msi_fixture(cabinet_name: &str, embedded: Option<&[u8]>, has_file: bool) -> Vec<u8> {
    use std::io::Write;

    use msi::{Column, Insert, Package, PackageType, Value};
    let mut package =
        Package::create(PackageType::Installer, std::io::Cursor::new(Vec::new())).unwrap();
    for (table, columns) in [
        (
            "Directory",
            vec![
                Column::build("Directory").primary_key().string(72),
                Column::build("Directory_Parent").nullable().string(72),
                Column::build("DefaultDir").string(255),
            ],
        ),
        (
            "Component",
            vec![
                Column::build("Component").primary_key().string(72),
                Column::build("Directory_").string(72),
            ],
        ),
        (
            "File",
            vec![
                Column::build("File").primary_key().string(72),
                Column::build("Component_").string(72),
                Column::build("FileName").string(255),
                Column::build("FileSize").int32(),
                Column::build("Sequence").int32(),
            ],
        ),
        (
            "Media",
            vec![
                Column::build("DiskId").primary_key().int16(),
                Column::build("LastSequence").int32(),
                Column::build("Cabinet").nullable().string(255),
            ],
        ),
    ] {
        package.create_table(table, columns).unwrap();
    }
    package
        .insert_rows(
            Insert::into("Directory")
                .row(vec![
                    Value::from("ROOT"),
                    Value::Null,
                    Value::from("SourceDir"),
                ])
                .row(vec![
                    Value::from("APP"),
                    Value::from("ROOT"),
                    Value::from("App"),
                ]),
        )
        .unwrap();
    package
        .insert_rows(Insert::into("Component").row(vec![Value::from("C"), Value::from("APP")]))
        .unwrap();
    if has_file {
        package
            .insert_rows(Insert::into("File").row(vec![
                Value::from("F"),
                Value::from("C"),
                Value::from("tool.exe"),
                Value::from(7),
                Value::from(1),
            ]))
            .unwrap();
    }
    package
        .insert_rows(Insert::into("Media").row(vec![
            Value::from(1),
            Value::from(1),
            if cabinet_name.is_empty() {
                Value::Null
            } else {
                Value::from(cabinet_name)
            },
        ]))
        .unwrap();
    if let Some(bytes) = embedded {
        package
            .write_stream(cabinet_name.strip_prefix('#').unwrap())
            .unwrap()
            .write_all(bytes)
            .unwrap();
    }
    package.into_inner().unwrap().into_inner()
}

fn hook_cabinet_fixture() -> Vec<u8> {
    support_cabinet::mszip_cabinet(&[("F", b"payload")])
}

#[tokio::test]
async fn msi_archive_helper_flattens_selects_removes_and_rejects_external_media() {
    for engine in engines() {
        for (extract_dir, expected) in [(None, "App/tool.exe"), (Some("App"), "tool.exe")] {
            let root = TempDir::new().unwrap();
            let payload = root.path().join("apps/fixture/generation");
            fs::create_dir_all(&payload).unwrap();
            fs::write(
                payload.join("package.msi"),
                hook_msi_fixture("#payload.cab", Some(&hook_cabinet_fixture()), true),
            )
            .unwrap();
            let script = match extract_dir {
                Some(dir) => format!(
                    "Expand-MsiArchive (Join-Path $dir 'package.msi') -ExtractDir '{dir}' -Removal"
                ),
                None => "Expand-MsiArchive (Join-Path $dir 'package.msi') -Removal".to_owned(),
            };
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({"version":"1","pre_install":script})).unwrap(),
            )
            .unwrap();
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
                dokan_core::ProcessLimits::default(),
                dokan_core::StagingLimits::default(),
                vec![(payload.clone(), payload.clone())],
                payload.clone(),
            )));
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .unwrap();
            assert_eq!(fs::read(payload.join(expected)).unwrap(), b"payload");
            assert!(!payload.join("package.msi").exists());
            session.shutdown().await.unwrap();
        }

        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        fs::write(
            payload.join("package.msi"),
            zip_tree_fixture(&[("tool.exe", b"not an MSI")]),
        )
        .unwrap();
        let destination = payload.join("zip-output");
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-MsiArchive (Join-Path $dir 'package.msi') (Join-Path $dir 'zip-output') -Removal"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new()
                    }
                )
                .await
                .is_err()
        );
        assert!(payload.join("package.msi").exists());
        assert!(!destination.exists());
        let _ = session.shutdown().await;

        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        fs::write(payload.join("empty.msi"), hook_msi_fixture("", None, false)).unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-MsiArchive (Join-Path $dir 'empty.msi')"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert!(payload.join("empty.msi").exists());
        session.shutdown().await.unwrap();

        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        fs::write(
            payload.join("package.msi"),
            hook_msi_fixture("external.cab", None, true),
        )
        .unwrap();
        let manifest = LoadedManifest::from_slice("fixture", &serde_json::to_vec(&json!({"version":"1","pre_install":"Expand-MsiArchive (Join-Path $dir 'package.msi')"})).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new()
                    }
                )
                .await
                .is_err()
        );
        assert!(payload.join("package.msi").exists());
        let _ = session.shutdown().await;

        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-MsiArchive (Join-Path $dir 'package.msi') -Switches @('/quiet')"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new()
                    }
                )
                .await
                .is_err()
        );
        assert!(payload.join("package.msi").exists());
        let _ = session.shutdown().await;
    }
}

#[tokio::test]
async fn inno_archive_helper_selects_flattens_removes_and_rejects_switches() {
    let fixture = hex::decode(
        include_str!("fixtures/inno/bzip2.hex")
            .split_whitespace()
            .collect::<String>(),
    )
    .unwrap();
    let duplicate_fixture = hex::decode(
        include_str!("fixtures/inno/duplicate.hex")
            .split_whitespace()
            .collect::<String>(),
    )
    .unwrap();
    for engine in engines() {
        for (selector, archive, expected) in [
            (
                None,
                &duplicate_fixture,
                &[
                    ("dupe,1.txt", "TEXT_A\n"),
                    ("dupe,2.txt", "TEXT_B\n"),
                    ("repeat.dat", "REPEAT\n"),
                ][..],
            ),
            (
                Some("bin"),
                &fixture,
                &[("tool.txt", "dokan-inno-payload\n")][..],
            ),
            (
                Some("{tmp}"),
                &fixture,
                &[("outside.txt", "dokan-inno-payload\n")][..],
            ),
        ] {
            let root = TempDir::new().unwrap();
            let payload = root.path().join("apps/fixture/generation");
            fs::create_dir_all(&payload).unwrap();
            fs::write(payload.join("setup.exe"), archive).unwrap();
            let script = match selector {
                Some(selector) => format!(
                    "Expand-InnoArchive (Join-Path $dir 'setup.exe') -ExtractDir '{selector}' -Removal"
                ),
                None => "Expand-InnoArchive (Join-Path $dir 'setup.exe') -Removal".to_owned(),
            };
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({"version":"1","pre_install":script})).unwrap(),
            )
            .unwrap();
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
                dokan_core::ProcessLimits::default(),
                dokan_core::StagingLimits::default(),
                vec![(payload.clone(), payload.clone())],
                payload.clone(),
            )));
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .unwrap();
            for (name, contents) in expected {
                assert_eq!(fs::read_to_string(payload.join(name)).unwrap(), *contents);
            }
            assert!(!payload.join("setup.exe").exists());
            session.shutdown().await.unwrap();
        }

        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        fs::write(payload.join("setup.exe"), &fixture).unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({"version":"1","pre_install":"Expand-InnoArchive (Join-Path $dir 'setup.exe') -Switches @('/quiet') -Removal"})).unwrap(),
        ).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    }
                )
                .await
                .is_err()
        );
        assert!(payload.join("setup.exe").exists());
        assert!(!payload.join("bin").exists());
        let _ = session.shutdown().await;
    }
}

#[tokio::test]
async fn inno_code_root_recipe_calls_decode_select_and_remove_on_both_engines() {
    let fixture = hex::decode(
        include_str!("fixtures/inno/code.hex")
            .split_whitespace()
            .collect::<String>(),
    )
    .unwrap();
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        let archive = payload.join("archive with spaces.zip");
        fs::write(&archive, &fixture).unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1.32.0",
                "installer": {"script": [
                    "Expand-InnoArchive -Path \"$dir\\$fname\" -ExtractDir '{app}'",
                    "Expand-InnoArchive -Path \"$dir\\$fname\" -ExtractDir '{code_GetInstallDir}' -Removal"
                ]}
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::Installer,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read(payload.join("bin/zed-under-app.txt")).unwrap(),
            b"dokan-inno-payload\n"
        );
        assert_eq!(
            fs::read(payload.join("Zed.exe")).unwrap(),
            b"dokan-inno-payload\n"
        );
        assert!(!archive.exists());
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn zip_archive_helper_detects_content_selects_subtrees_and_removes_only_on_success() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        fs::write(
            payload.join("package.msix"),
            zip_tree_fixture(&[
                ("wrapper/bin/tool.txt", b"selected"),
                ("other.txt", b"skip"),
            ]),
        )
        .unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-ZipArchive (Join-Path $dir 'package.msix') (Join-Path $dir 'selected') -ExtractDir 'wrapper' -Removal"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read(payload.join("selected/bin/tool.txt")).unwrap(),
            b"selected"
        );
        assert!(!payload.join("package.msix").exists());
        session.shutdown().await.unwrap();

        fs::write(
            payload.join("renamed.bin"),
            zip_tree_fixture(&[("from-7zip.txt", b"ZIP detected by the 7z helper")]),
        )
        .unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-7zipArchive (Join-Path $dir 'renamed.bin') (Join-Path $dir 'detected')"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read(payload.join("detected/from-7zip.txt")).unwrap(),
            b"ZIP detected by the 7z helper"
        );
        session.shutdown().await.unwrap();

        fs::write(
            payload.join("collision.zip"),
            zip_tree_fixture(&[("existing.txt", b"replacement")]),
        )
        .unwrap();
        fs::create_dir_all(payload.join("collision-output")).unwrap();
        fs::write(payload.join("collision-output/existing.txt"), b"original").unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-ZipArchive (Join-Path $dir 'collision.zip') (Join-Path $dir 'collision-output') -Removal"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .is_err()
        );
        assert_eq!(
            fs::read(payload.join("collision-output/existing.txt")).unwrap(),
            b"original"
        );
        assert!(payload.join("collision.zip").exists());

        fs::write(
            payload.join("not-zip.zip"),
            seven_zip_fixture("tool.txt", b"7z"),
        )
        .unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-ZipArchive (Join-Path $dir 'not-zip.zip') (Join-Path $dir 'failed') -Removal"
            }))
            .unwrap(),
        ).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    }
                )
                .await
                .is_err()
        );
        assert!(payload.join("not-zip.zip").exists());
        assert!(!payload.join("failed").exists());
    }
}

#[tokio::test]
async fn zip_archive_helper_keeps_unix_symlinks_inert_but_sevenzip_rejects_them() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();

        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .add_symlink(
                "git_filter_repo.py",
                "git-filter-repo",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer
            .add_symlink(
                "escape-link",
                "../../outside/target",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        let archive = writer.finish().unwrap().into_inner();
        fs::write(payload.join("links.zip"), &archive).unwrap();

        let run_helper = |helper: &str, destination: &str| {
            let engine = engine.clone();
            let root_path = root.path().to_path_buf();
            let payload = payload.clone();
            let command =
                format!("{helper} (Join-Path $dir 'links.zip') (Join-Path $dir '{destination}')");
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({
                    "version": "1",
                    "pre_install": command
                }))
                .unwrap(),
            )
            .unwrap();
            async move {
                let mut session = PowerShellSession::start(
                    options(&engine, &root_path),
                    context(&root_path, Architecture::X64, false),
                    &manifest,
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
                session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
                    dokan_core::ProcessLimits::default(),
                    dokan_core::StagingLimits::default(),
                    vec![(payload.clone(), payload.clone())],
                    payload.clone(),
                )));
                let result = session
                    .run(
                        HookPhase::PreInstall,
                        PhaseContext {
                            dir: payload.clone(),
                            environment: BTreeMap::new(),
                        },
                    )
                    .await;
                result?;
                session.shutdown().await
            }
        };

        run_helper("Expand-ZipArchive", "zip-output").await.unwrap();
        assert_eq!(
            fs::read(payload.join("zip-output/git_filter_repo.py")).unwrap(),
            b"git-filter-repo"
        );
        assert_eq!(
            fs::read(payload.join("zip-output/escape-link")).unwrap(),
            b"../../outside/target"
        );
        assert!(
            fs::symlink_metadata(payload.join("zip-output/escape-link"))
                .unwrap()
                .file_type()
                .is_file()
        );

        let result = run_helper("Expand-7zipArchive", "sevenzip-output").await;
        assert!(
            result.is_err(),
            "the strict 7-Zip helper must reject ZIP links"
        );
        assert!(!payload.join("sevenzip-output").exists());

        // The DOS reparse-point attribute remains forbidden even for the ZIP helper.
        let mut reparse = zip_tree_fixture(&[("reparse.txt", b"literal")]);
        let central = reparse
            .windows(4)
            .position(|window| window == b"PK\x01\x02")
            .unwrap();
        reparse[central + 38..central + 42].copy_from_slice(&0x400u32.to_le_bytes());
        fs::write(payload.join("links.zip"), reparse).unwrap();
        let result = run_helper("Expand-ZipArchive", "reparse-output").await;
        assert!(
            result.is_err(),
            "the ZIP helper must reject reparse entries"
        );
        assert!(!payload.join("reparse-output").exists());
    }
}

#[tokio::test]
async fn expand_7zip_archive_extracts_pe_sfx_with_selection_and_removal() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        let archive = seven_zip_fixture("wrapper/tool.txt", b"sfx payload");
        let opt_size = 0xf0usize;
        let nt = 64usize;
        let opt = nt + 24;
        let table = opt + opt_size;
        let raw_offset = table + 40;
        let mut sfx = vec![0u8; raw_offset + 64];
        sfx[..2].copy_from_slice(b"MZ");
        sfx[60..64].copy_from_slice(&(nt as u32).to_le_bytes());
        sfx[nt..nt + 4].copy_from_slice(b"PE\0\0");
        sfx[nt + 4..nt + 6].copy_from_slice(&0x8664u16.to_le_bytes());
        sfx[nt + 6..nt + 8].copy_from_slice(&1u16.to_le_bytes());
        sfx[nt + 20..nt + 22].copy_from_slice(&(opt_size as u16).to_le_bytes());
        sfx[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        sfx[table..table + 5].copy_from_slice(b".text");
        sfx[table + 16..table + 20].copy_from_slice(&64u32.to_le_bytes());
        sfx[table + 20..table + 24].copy_from_slice(&(raw_offset as u32).to_le_bytes());
        sfx.extend_from_slice(&archive);
        fs::write(payload.join("setup.7z.exe"), sfx).unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-7zipArchive (Join-Path $dir 'setup.7z.exe') (Join-Path $dir 'out') -ExtractDir 'wrapper' -Removal"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read(payload.join("out/tool.txt")).unwrap(),
            b"sfx payload"
        );
        assert!(!payload.join("setup.7z.exe").exists());
        session.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn expand_7zip_archive_uses_bounded_payload_scoped_staging() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        fs::write(
            payload.join("inner.7z"),
            seven_zip_fixture("nested/payload.txt", b"nested archive content"),
        )
        .unwrap();
        fs::write(
            payload.join("default.7z"),
            seven_zip_fixture("default.txt", b"default destination"),
        )
        .unwrap();
        fs::create_dir_all(payload.join("other")).unwrap();
        fs::write(
            payload.join("other/default.7z"),
            seven_zip_fixture("other.txt", b"other default destination"),
        )
        .unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "Expand-7zipArchive -Path (Join-Path $dir 'inner.7z') -DestinationPath (Join-Path $dir 'unpacked')",
                "@((Join-Path $dir 'default.7z'), (Join-Path $dir 'other/default.7z')) | Expand-7zipArchive",
                "$manifest | Add-Member -NotePropertyName description -NotePropertyValue 'expanded' -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        let phase = PhaseContext {
            dir: payload.clone(),
            environment: BTreeMap::new(),
        };
        let result = session.run(HookPhase::PreInstall, phase).await.unwrap();
        assert_eq!(result.manifest.document()["description"], "expanded");
        assert_eq!(
            fs::read(payload.join("unpacked/nested/payload.txt")).unwrap(),
            b"nested archive content"
        );
        assert_eq!(
            fs::read(payload.join("default.txt")).unwrap(),
            b"default destination"
        );
        assert_eq!(
            fs::read(payload.join("other/other.txt")).unwrap(),
            b"other default destination"
        );
        assert!(payload.join("inner.7z").is_file());
        session.shutdown().await.unwrap();

        let outside = root.path().join("outside");
        let source = json!({
            "version": "1",
            "pre_install": format!(
                "Expand-7zipArchive (Join-Path $dir 'inner.7z') '{}'",
                outside.display()
            )
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        let phase = PhaseContext {
            dir: payload.clone(),
            environment: BTreeMap::new(),
        };
        assert!(session.run(HookPhase::PreInstall, phase).await.is_err());
        assert!(!outside.exists());

        let late_destination = payload.join("late");
        let source = json!({
            "version": "1",
            "post_install": "Expand-7zipArchive (Join-Path $dir 'inner.7z') (Join-Path $dir 'late')"
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PostInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .is_err()
        );
        assert!(!late_destination.exists());

        fs::write(
            payload.join("collision.7z"),
            seven_zip_fixture("nested/payload.txt", b"must not overwrite"),
        )
        .unwrap();
        fs::write(payload.join("unpacked/nested/payload.txt"), b"original").unwrap();
        let source = json!({
            "version": "1",
            "pre_install": "Expand-7zipArchive (Join-Path $dir 'collision.7z') (Join-Path $dir 'unpacked') -Removal"
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        let phase = PhaseContext {
            dir: payload.clone(),
            environment: BTreeMap::new(),
        };
        assert!(session.run(HookPhase::PreInstall, phase).await.is_err());
        assert_eq!(
            fs::read(payload.join("unpacked/nested/payload.txt")).unwrap(),
            b"original"
        );
        assert!(payload.join("collision.7z").exists());
    }
}

#[tokio::test]
async fn expand_7zip_archive_extract_dir_selects_and_flattens_before_destination_mutation() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        fs::write(
            payload.join("tree.7z"),
            seven_zip_tree_fixture(&[
                ("wrapper/bin/tool.exe", b"selected"),
                ("wrapper/share/readme.txt", b"also selected"),
                ("other/ignored.txt", b"excluded"),
            ]),
        )
        .unwrap();

        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-7zipArchive (Join-Path $dir 'tree.7z') (Join-Path $dir 'selected') -ExtractDir 'wrapper'"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read(payload.join("selected/bin/tool.exe")).unwrap(),
            b"selected"
        );
        assert_eq!(
            fs::read(payload.join("selected/share/readme.txt")).unwrap(),
            b"also selected"
        );
        assert!(!payload.join("selected/wrapper").exists());
        assert!(!payload.join("selected/other").exists());
        session.shutdown().await.unwrap();

        for selector in ["missing", "wrapper/bin/tool.exe", "../wrapper"] {
            let destination = payload.join("failed");
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({
                    "version": "1",
                    "pre_install": format!(
                        "Expand-7zipArchive (Join-Path $dir 'tree.7z') (Join-Path $dir 'failed') -ExtractDir '{selector}' -Removal"
                    )
                }))
                .unwrap(),
            )
            .unwrap();
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
                dokan_core::ProcessLimits::default(),
                dokan_core::StagingLimits::default(),
                vec![(payload.clone(), payload.clone())],
                payload.clone(),
            )));
            assert!(
                session
                    .run(
                        HookPhase::PreInstall,
                        PhaseContext {
                            dir: payload.clone(),
                            environment: BTreeMap::new(),
                        },
                    )
                    .await
                    .is_err()
            );
            assert!(!destination.exists());
            assert!(payload.join("tree.7z").exists());
        }
    }
}

#[tokio::test]
async fn expand_7zip_archive_accepts_native_cabinet_bytes_with_selection_and_safe_removal() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        let source = payload.join("zoom.bin");
        fs::write(
            &source,
            support_cabinet::mszip_cabinet(&[
                ("wrapper/Zoom.exe", b"zoom payload"),
                ("other.txt", b"skip"),
            ]),
        )
        .unwrap();

        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-7zipArchive (Join-Path $dir 'zoom.bin') (Join-Path $dir 'selected') -ExtractDir 'wrapper' -Removal"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read(payload.join("selected/Zoom.exe")).unwrap(),
            b"zoom payload"
        );
        assert!(!payload.join("selected/other.txt").exists());
        assert!(!source.exists());
        session.shutdown().await.unwrap();

        let source = payload.join("wrong.bin");
        fs::write(&source, b"not an archive").unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-7zipArchive (Join-Path $dir 'wrong.bin') (Join-Path $dir 'failed') -Removal"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .is_err()
        );
        assert!(source.exists());
        assert!(!payload.join("failed").exists());
    }
}

#[tokio::test]
async fn expand_7zip_archive_accepts_tar_suffixes_with_selection_and_safe_removal() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        let source = payload.join("tree.tar");
        let mut builder = tar::Builder::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in [
            ("wrapper/bin/tool.exe", &b"selected"[..]),
            ("elsewhere/ignored.txt", &b"ignored"[..]),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, bytes).unwrap();
        }
        fs::write(&source, builder.into_inner().unwrap().into_inner()).unwrap();

        let gzip_source = payload.join("standalone.txt.gz");
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gzip, b"standalone gzip payload").unwrap();
        fs::write(&gzip_source, gzip.finish().unwrap()).unwrap();

        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": [
                    "Expand-7zipArchive (Join-Path $dir 'tree.tar') (Join-Path $dir 'selected') -ExtractDir 'wrapper' -Removal",
                    "Expand-7zipArchive (Join-Path $dir 'standalone.txt.gz') $dir -Removal"
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        session
            .run(
                HookPhase::PreInstall,
                PhaseContext {
                    dir: payload.clone(),
                    environment: BTreeMap::new(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read(payload.join("selected/bin/tool.exe")).unwrap(),
            b"selected"
        );
        assert!(!payload.join("selected/elsewhere").exists());
        assert!(!source.exists());
        assert_eq!(
            fs::read(payload.join("standalone.txt")).unwrap(),
            b"standalone gzip payload"
        );
        assert!(!gzip_source.exists());
        session.shutdown().await.unwrap();

        for (name, bytes) in [
            ("wrong.gz", b"not gzip".as_slice()),
            ("wrong.tar.gz", b"not gzip".as_slice()),
            ("corrupt.tar", b"not a tar archive".as_slice()),
        ] {
            let source = payload.join(name);
            fs::write(&source, bytes).unwrap();
            let destination = payload.join("failed");
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({
                    "version": "1",
                    "pre_install": format!(
                        "Expand-7zipArchive (Join-Path $dir '{name}') (Join-Path $dir 'failed') -Removal"
                    )
                }))
                .unwrap(),
            )
            .unwrap();
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
                dokan_core::ProcessLimits::default(),
                dokan_core::StagingLimits::default(),
                vec![(payload.clone(), payload.clone())],
                payload.clone(),
            )));
            assert!(
                session
                    .run(
                        HookPhase::PreInstall,
                        PhaseContext {
                            dir: payload.clone(),
                            environment: BTreeMap::new(),
                        },
                    )
                    .await
                    .is_err()
            );
            assert!(source.exists());
            assert!(!destination.exists());
            drop(session);
        }
    }
}

#[tokio::test]
async fn expand_7zip_archive_removal_is_opt_in_and_follows_success() {
    for engine in engines() {
        for (suffix, remove_source) in [
            ("", false),
            (" -Removal:$false", false),
            (" -Removal", true),
        ] {
            let root = TempDir::new().unwrap();
            let payload = root.path().join("apps/fixture/generation");
            fs::create_dir_all(&payload).unwrap();
            let source = payload.join("archive.7z");
            fs::write(&source, seven_zip_fixture("tool.exe", b"tool")).unwrap();
            fs::write(payload.join("unrelated.txt"), b"keep").unwrap();
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({
                    "version": "1",
                    "pre_install": format!(
                        "Expand-7zipArchive (Join-Path $dir 'archive.7z') (Join-Path $dir 'expanded'){suffix}"
                    )
                }))
                .unwrap(),
            )
            .unwrap();
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
                dokan_core::ProcessLimits::default(),
                dokan_core::StagingLimits::default(),
                vec![(payload.clone(), payload.clone())],
                payload.clone(),
            )));
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .unwrap();
            assert_eq!(source.exists(), !remove_source);
            assert_eq!(fs::read(payload.join("unrelated.txt")).unwrap(), b"keep");
            assert!(payload.join("expanded").exists());
            session.shutdown().await.unwrap();
        }

        let root = TempDir::new().unwrap();
        let payload = root.path().join("apps/fixture/generation");
        fs::create_dir_all(&payload).unwrap();
        let source = payload.join("corrupt.7z");
        fs::write(&source, b"not a 7z archive").unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "Expand-7zipArchive (Join-Path $dir 'corrupt.7z') (Join-Path $dir 'expanded') -Removal"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        session.set_helper_handler(Some(dokan_core::lifecycle_helper_handler(
            dokan_core::ProcessLimits::default(),
            dokan_core::StagingLimits::default(),
            vec![(payload.clone(), payload.clone())],
            payload.clone(),
        )));
        assert!(
            session
                .run(
                    HookPhase::PreInstall,
                    PhaseContext {
                        dir: payload,
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .is_err()
        );
        assert!(source.exists());
        let _ = session.shutdown().await;
    }
}

#[test]
fn expand_7zip_helper_accepts_older_requests_without_extract_dir() {
    let action: dokan_core::PowerShellHelperAction = serde_json::from_value(json!({
        "kind": "expand_7zip_archive",
        "path": "archive.7z",
        "destination": "destination"
    }))
    .unwrap();
    assert!(matches!(
        action,
        dokan_core::PowerShellHelperAction::Expand7zipArchive {
            extract_dir: None,
            ..
        }
    ));
}

#[tokio::test]
async fn recipe_failure_and_early_exit_poison_the_session() {
    for engine in engines() {
        for hook in [
            "throw 'synthetic failure'",
            "Add-Path -Path $persist_dir -Global",
            "abort 'synthetic abort' 23",
            "exit 0",
            "$manifest.version = 42",
            "missing_dokan_helper -ErrorAction Stop",
            "missing_dokan_helper",
            "Write-DokanFrame @{ type = 'complete'\n id = 999 }",
            "Write-DokanFrame @{ type = 'unexpected' }",
            "$script:DokanWriter.Write([uint32] 65537)\n$script:DokanWriter.Flush()",
        ] {
            let root = TempDir::new().unwrap();
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({"version": "1", "pre_install": hook})).unwrap(),
            )
            .unwrap();
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let error = session
                .run(HookPhase::PreInstall, phase(root.path()))
                .await
                .unwrap_err();
            assert!(
                !matches!(error.failure, SessionFailure::Timeout),
                "{error:?}"
            );
            assert!(error.worker_error.is_some() || error.output.is_some());
            if hook == "abort 'synthetic abort' 23" {
                assert!(
                    matches!(error.worker_error.as_deref(), Some(dokan_core::PowerShellError::Process(error)) if matches!(error.failure, dokan_core::ProcessFailure::Exit { status } if status.code() == Some(23)))
                );
            }
            assert!(matches!(
                session
                    .run(HookPhase::PostInstall, phase(root.path()))
                    .await
                    .unwrap_err()
                    .failure,
                SessionFailure::Closed
            ));
        }
    }
}

#[tokio::test]
async fn nonterminating_errors_stderr_and_native_exit_codes_match_scoop() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({"version": "1", "_test": {"last": 0}, "pre_install": [
            "& $env:ComSpec /d /c exit 23",
            "$manifest._test.last = $LASTEXITCODE",
            "Write-Error 'deliberate nonterminating error'",
            "[Console]::Error.WriteLine('native stderr')",
            "Write-Output 'continued after errors'"
        ]});
        let context = context(root.path(), Architecture::X64, false);
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let phases = [(HookPhase::PreInstall, phase(root.path()))];
        let (expected, stdout) = reference(&engine, root.path(), &context, &source, &phases).await;
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context,
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(result.manifest.document(), &expected[0]);
        assert_eq!(result.manifest.document()["_test"]["last"], 23);
        let output = session.shutdown().await.unwrap();
        assert_eq!(output.stdout.tail, stdout);
        let stderr = String::from_utf8_lossy(&output.stderr.tail);
        assert!(stderr.contains("deliberate nonterminating error"));
        assert!(stderr.contains("native stderr"));
    }
}

#[tokio::test]
async fn effective_recipe_changes_are_visible_to_later_phases_and_preserve_the_source() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({
            "version": "opaque", "bin": "original.exe", "_test": {"observed": "", "literal": ""},
            "pre_install": [
                "$manifest._test.literal = @'",
                "literal $version $(throw 'not evaluated')",
                "日本語",
                "'@",
                "$manifest.bin = ,@('new.exe', 'alias', '--literal=$version')",
                "$manifest.post_install = '$manifest._test.observed = $manifest.bin[0][1]'",
                "$manifest | Add-Member extra @{ nested = @(1, '日本語', $false, $null) }"
            ],
            "post_install": "throw 'must be replaced before execution'"
        });
        let context = context(root.path(), Architecture::X64, false);
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let phases = [
            (HookPhase::PreInstall, phase(root.path())),
            (HookPhase::PostInstall, phase(root.path())),
        ];
        let (expected, stdout) = reference(&engine, root.path(), &context, &source, &phases).await;
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context,
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        for ((name, context), expected) in phases.into_iter().zip(expected) {
            assert_eq!(
                session
                    .run(name, context)
                    .await
                    .unwrap()
                    .manifest
                    .document(),
                &expected
            );
        }
        assert_eq!(session.shutdown().await.unwrap().stdout.tail, stdout);
        assert_eq!(manifest.document(), &source);
    }
}

#[tokio::test]
async fn cancelled_startup_invalid_context_and_missing_engine_fail_without_reuse() {
    let root = TempDir::new().unwrap();
    let manifest = LoadedManifest::from_slice("fixture", br#"{"version":"1"}"#).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = PowerShellSession::start(
        options(&root.path().join("absent.exe"), root.path()),
        context(root.path(), Architecture::X64, false),
        &manifest,
        &cancel,
    )
    .await;
    assert!(matches!(
        result.err().unwrap().failure,
        SessionFailure::Cancelled
    ));
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    let mut invalid = context(root.path(), Architecture::X64, false);
    invalid.dir = "relative".into();
    let result = PowerShellSession::start(
        options(&root.path().join("absent.exe"), root.path()),
        invalid,
        &manifest,
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        result.err().unwrap().failure,
        SessionFailure::Options(_)
    ));
    let result = PowerShellSession::start(
        options(&root.path().join("absent.exe"), root.path()),
        context(root.path(), Architecture::X64, false),
        &manifest,
        &CancellationToken::new(),
    )
    .await;
    let error = result.err().unwrap();
    assert!(matches!(error.failure, SessionFailure::WorkerExited));
    assert!(
        matches!(error.worker_error.as_deref(), Some(dokan_core::PowerShellError::Process(error)) if matches!(error.failure, dokan_core::ProcessFailure::Spawn { .. }))
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn dropping_a_phase_future_cancels_the_worker_and_poisons_the_session() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hook = format!(
            "$client = New-Object Net.Sockets.TcpClient('127.0.0.1', {port})\n$client.GetStream().WriteByte(1)\n[Threading.Thread]::Sleep(-1)"
        );
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({"version": "1", "pre_install": hook})).unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let mut run = Box::pin(session.run(HookPhase::PreInstall, phase(root.path())));
        let mut socket = tokio::select! {
            result = &mut run => panic!("hook ended before readiness: {result:?}"),
            ready = listener.accept() => ready.unwrap().0,
        };
        assert_eq!(socket.read_u8().await.unwrap(), 1);
        drop(run);
        assert!(matches!(
            session
                .run(HookPhase::PostInstall, phase(root.path()))
                .await
                .unwrap_err()
                .failure,
            SessionFailure::Closed
        ));
        session.cancel().await;
        let mut byte = [0];
        match tokio::time::timeout(Duration::from_secs(5), socket.read(&mut byte))
            .await
            .unwrap()
        {
            Ok(count) => assert_eq!(count, 0),
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset),
        }
    }
}

#[tokio::test]
async fn cancelling_a_running_hook_cleans_up_and_prevents_reuse() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hook = format!(
            "$client = New-Object Net.Sockets.TcpClient('127.0.0.1', {port})\n$client.GetStream().WriteByte(1)\n[Threading.Thread]::Sleep(-1)"
        );
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({"version": "1", "pre_install": hook})).unwrap(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &cancel,
        )
        .await
        .unwrap();
        let ready = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert_eq!(socket.read_u8().await.unwrap(), 1);
            cancel.cancel();
            let mut byte = [0];
            match socket.read(&mut byte).await {
                Ok(count) => assert_eq!(count, 0),
                Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset),
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(
                session.run(HookPhase::PreInstall, phase(root.path())),
                ready
            )
        })
        .await
        .unwrap();
        assert!(matches!(
            result.unwrap_err().failure,
            SessionFailure::Cancelled
        ));
    }
}

#[tokio::test]
async fn timeout_and_snapshot_and_output_budgets_are_enforced() {
    for engine in engines() {
        for (hook, kind) in [
            ("[Threading.Thread]::Sleep(-1)", "timeout"),
            ("$manifest | Add-Member extra ('x' * 1048576)", "snapshot"),
            (
                "[Console]::Write(('x' * 65536))\n[Threading.Thread]::Sleep(-1)",
                "output",
            ),
        ] {
            let root = TempDir::new().unwrap();
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({"version": "1", "pre_install": hook})).unwrap(),
            )
            .unwrap();
            let mut options = options(&engine, root.path());
            if kind == "timeout" {
                options.phase_timeout = Duration::from_millis(100);
            }
            if kind == "output" {
                options.process_limits.max_output_bytes = 4096;
                options.process_limits.tail_bytes = 1024;
            }
            let mut session = PowerShellSession::start(
                options,
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let error = session
                .run(HookPhase::PreInstall, phase(root.path()))
                .await
                .unwrap_err();
            match kind {
                "timeout" => assert!(matches!(error.failure, SessionFailure::Timeout)),
                "snapshot" => assert!(matches!(error.failure, SessionFailure::Script(_))),
                "output" => assert!(
                    matches!(error.worker_error.as_deref(), Some(dokan_core::PowerShellError::Process(error)) if matches!(error.failure, dokan_core::ProcessFailure::OutputLimit { .. }))
                ),
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn pinned_scoop_fixture_has_recorded_provenance_and_an_unchanged_excerpt() {
    use sha2::{Digest, Sha256};
    let metadata: Value =
        serde_json::from_str(include_str!("fixtures/scoop/provenance.json")).unwrap();
    assert_eq!(
        metadata["revision"],
        "e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f"
    );
    assert_eq!(
        metadata["excerpt_sha256"],
        hex::encode(Sha256::digest(include_bytes!(
            "fixtures/scoop/reference.ps1"
        )))
    );
}

#[tokio::test]
async fn typed_helper_messages_arrive_during_execution_and_keep_console_output() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hook = format!(
            r#"info 'ready 日本語 $version'
$client = New-Object Net.Sockets.TcpClient('127.0.0.1', {port})
$null = $client.GetStream().ReadByte()
$client.Dispose()
warn 'warning'
error 'message only'
success 'finished'
[Console]::WriteLine('{{"type":"message","id":999,"level":"info","text":"console only"}}')
"#
        );
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1", "pre_install": hook, "post_install": "info 'next phase'"
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let mut receiver = session.take_events().unwrap();
        assert!(session.take_events().is_none());
        let work = async {
            let first = session
                .run(HookPhase::PreInstall, phase(root.path()))
                .await
                .unwrap();
            assert_eq!(first.events.received_events, 4);
            let second = session
                .run(HookPhase::PostInstall, phase(root.path()))
                .await
                .unwrap();
            assert_eq!(second.events, session.event_stats());
            assert_eq!(second.events.received_events, 5);
            assert_eq!(second.events.dropped_events, 0);
            session.shutdown().await.unwrap()
        };
        let consume = async {
            let first = receiver.recv().await.unwrap();
            assert!(
                matches!(&first.kind, PowerShellEventKind::Message { level: PowerShellMessageLevel::Info, text, truncated: false } if text == "ready 日本語 $version")
            );
            let (mut socket, _) = listener.accept().await.unwrap();
            socket.write_u8(1).await.unwrap();
            let mut events = vec![first];
            while let Some(event) = receiver.recv().await {
                events.push(event);
            }
            events
        };
        let (output, events) = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(work, consume)
        })
        .await
        .unwrap();
        assert_eq!(events.len(), 5);
        for (event, expected) in events.iter().zip([
            PowerShellMessageLevel::Info,
            PowerShellMessageLevel::Warn,
            PowerShellMessageLevel::Error,
            PowerShellMessageLevel::Success,
            PowerShellMessageLevel::Info,
        ]) {
            assert!(
                matches!(&event.kind, PowerShellEventKind::Message { level, .. } if *level == expected)
            );
        }
        assert!(
            events[..4]
                .iter()
                .all(|event| event.request_id == 1 && event.phase == HookPhase::PreInstall)
        );
        assert_eq!(events[4].request_id, 2);
        assert_eq!(events[4].phase, HookPhase::PostInstall);
        let stdout = String::from_utf8(output.stdout.tail).unwrap();
        assert!(stdout.contains("INFO  ready 日本語 $version"));
        assert!(stdout.contains("WARN  warning"));
        assert!(stdout.contains("ERROR message only"));
        assert!(stdout.contains("finished"));
        assert!(stdout.contains("next phase"));
        assert!(stdout.contains("console only"));
    }
}

#[tokio::test]
async fn structured_metadata_preserves_helper_and_native_information_stream_redirection() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let manifest = LoadedManifest::from_slice("fixture", &serde_json::to_vec(&json!({
            "version": "1", "_test": {"helper_count": 0, "native_count": 0},
            "pre_install": [
                "$manifest._test.helper_count = @(info 'redirected helper' 6>&1).Count",
                "$manifest._test.native_count = @(Write-Host 'redirected native host' 6>&1).Count",
                "[Console]::WriteLine('native stdout')"
            ]
        })).unwrap()).unwrap();
        let context = context(root.path(), Architecture::X64, false);
        let (expected, reference_stdout) = reference(
            &engine,
            root.path(),
            &context,
            manifest.document(),
            &[(HookPhase::PreInstall, phase(root.path()))],
        )
        .await;
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context,
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let mut events = session.take_events().unwrap();
        let result = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert_eq!(result.manifest.document()["_test"]["helper_count"], 1);
        assert_eq!(result.manifest.document(), &expected[0]);
        assert_eq!(result.manifest.document()["_test"]["native_count"], 1);
        assert!(
            matches!(events.try_recv().unwrap().kind, PowerShellEventKind::Message { text, .. } if text == "redirected helper")
        );
        assert_eq!(result.events.received_events, 1);
        let output = session.shutdown().await.unwrap();
        assert_eq!(output.stdout.tail, reference_stdout);
        let stdout = String::from_utf8(output.stdout.tail).unwrap();
        assert!(stdout.contains("native stdout"));
        assert!(!stdout.contains("redirected helper"));
        assert!(!stdout.contains("redirected native host"));
    }
}

#[tokio::test]
async fn abort_console_output_and_exit_code_survive_a_full_metadata_queue() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let hook = "info 'queued message'\nabort 'stopped 日本語' 23";
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({"version": "1", "pre_install": hook})).unwrap(),
        )
        .unwrap();
        let mut options = options(&engine, root.path());
        options.event_capacity = 1;
        let mut session = PowerShellSession::start(
            options,
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let error = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap_err();
        assert_eq!(error.events.received_events, 2);
        assert_eq!(error.events.dropped_events, 1);
        let Some(dokan_core::PowerShellError::Process(worker)) = error.worker_error.as_deref()
        else {
            panic!("expected process exit details")
        };
        assert!(
            matches!(worker.failure, dokan_core::ProcessFailure::Exit { status } if status.code() == Some(23)),
            "{engine:?}: {:?}",
            worker.failure
        );
        let stdout = String::from_utf8_lossy(&worker.output.stdout.tail);
        assert!(stdout.contains("stopped 日本語"));
        assert!(stdout.contains("INFO  queued message"));
    }
}

#[tokio::test]
async fn script_errors_export_error_records_without_parsing_rendered_stderr() {
    for engine in engines() {
        for terminating in [false, true] {
            let root = TempDir::new().unwrap();
            let hook = if terminating {
                r#"$exception = [InvalidOperationException]::new('structured 日本語 failure')
$record = [Management.Automation.ErrorRecord]::new($exception, 'Dokan.Fixture', 'InvalidData', 'target object is not exported')
throw $record"#
            } else {
                "Write-Error -Message 'structured 日本語 failure' -ErrorId 'Dokan.Fixture' -Category InvalidData"
            };
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({"version": "1", "pre_install": hook})).unwrap(),
            )
            .unwrap();
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let mut receiver = session.take_events().unwrap();
            let result = session.run(HookPhase::PreInstall, phase(root.path())).await;
            let event = receiver.try_recv().expect("structured ErrorRecord event");
            let PowerShellEventKind::Error {
                record,
                terminating: actual,
            } = event.kind
            else {
                panic!("expected ErrorRecord")
            };
            assert_eq!(actual, terminating);
            assert_eq!(record.message, "structured 日本語 failure");
            assert!(record.error_id.starts_with("Dokan.Fixture"), "{record:?}");
            assert_eq!(record.category, "InvalidData");
            assert!(!record.exception_type.is_empty());
            assert!(record.position.as_ref().unwrap().line.unwrap() > 0);
            assert!(
                record
                    .stack_trace
                    .as_ref()
                    .unwrap()
                    .contains("Invoke-HookScript")
            );
            assert!(!record.truncated);
            assert!(
                !serde_json::to_string(&record)
                    .unwrap()
                    .contains("target object is not exported")
            );
            if terminating {
                let error = result.unwrap_err();
                assert!(
                    matches!(&error.failure, SessionFailure::Script(failure) if **failure == record)
                );
                assert_eq!(error.events.received_events, 1);
            } else {
                assert_eq!(result.unwrap().events.received_events, 1);
                let output = session.shutdown().await.unwrap();
                assert!(
                    String::from_utf8_lossy(&output.stderr.tail)
                        .contains("structured 日本語 failure")
                );
            }
        }
    }
}

#[tokio::test]
async fn earlier_nonterminating_error_metadata_survives_a_later_terminating_error() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1", "pre_install": [
                    "Write-Error -Message 'earlier diagnostic' -ErrorId Earlier.Fixture",
                    "throw 'terminal diagnostic'"
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let mut receiver = session.take_events().unwrap();
        let error = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap_err();
        assert!(
            matches!(error.failure, SessionFailure::Script(record) if record.message == "terminal diagnostic")
        );
        let mut records = Vec::new();
        while let Some(event) = receiver.recv().await {
            if let PowerShellEventKind::Error {
                record,
                terminating,
            } = event.kind
            {
                records.push((record.message, terminating));
            }
        }
        assert_eq!(
            records,
            [
                ("earlier diagnostic".into(), false),
                ("terminal diagnostic".into(), true)
            ]
        );
    }
}

#[tokio::test]
async fn full_or_closed_event_queues_preserve_completion_and_terminal_error_metadata() {
    for engine in engines() {
        for closed in [false, true] {
            let root = TempDir::new().unwrap();
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({
                    "version": "1", "pre_install": "1..10 | ForEach-Object { info \"message $_\" }",
                    "post_install": "throw 'terminal metadata survives'"
                }))
                .unwrap(),
            )
            .unwrap();
            let mut options = options(&engine, root.path());
            options.event_capacity = 1;
            let mut session = PowerShellSession::start(
                options,
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let receiver = session.take_events().unwrap();
            let receiver = if closed {
                drop(receiver);
                None
            } else {
                Some(receiver)
            };
            let result = session
                .run(HookPhase::PreInstall, phase(root.path()))
                .await
                .unwrap();
            assert_eq!(result.events.received_events, 10);
            assert_eq!(result.events.dropped_events, if closed { 10 } else { 9 });
            let error = session
                .run(HookPhase::PostInstall, phase(root.path()))
                .await
                .unwrap_err();
            assert!(
                matches!(error.failure, SessionFailure::Script(record) if record.message == "terminal metadata survives")
            );
            assert_eq!(error.events.received_events, 11);
            assert_eq!(error.events.dropped_events, if closed { 11 } else { 10 });
            drop(receiver);
        }
    }
}

#[tokio::test]
async fn diagnostic_text_is_bounded_without_splitting_unicode_surrogate_pairs() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let manifest = LoadedManifest::from_slice("fixture", &serde_json::to_vec(&json!({
            "version": "1", "pre_install": "info (('x' * 8191) + [char]::ConvertFromUtf32(128512))",
            "post_install": "throw (('日本語' + [char]::ConvertFromUtf32(128512)) * 10000)"
        })).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, false),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let mut receiver = session.take_events().unwrap();
        session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        assert!(
            matches!(receiver.try_recv().unwrap().kind, PowerShellEventKind::Message { text, truncated: true, .. } if text == "x".repeat(8191))
        );
        let error = session
            .run(HookPhase::PostInstall, phase(root.path()))
            .await
            .unwrap_err();
        let SessionFailure::Script(record) = error.failure else {
            panic!(
                "expected bounded script failure for {engine:?}: {:?}",
                error.failure
            )
        };
        assert!(record.truncated);
        assert!(record.message.encode_utf16().count() <= 4096);
        assert!(record.error_id.encode_utf16().count() <= 512);
        assert!(serde_json::to_vec(&record).unwrap().len() < 65536);
    }
}

#[tokio::test]
async fn diagnostic_byte_budgets_stop_floods_but_keep_terminal_failure_details() {
    for engine in engines() {
        for terminal in [false, true] {
            let root = TempDir::new().unwrap();
            let hook = if terminal {
                "throw 'terminal failure'"
            } else {
                "1..100 | ForEach-Object { info ('x' * 512) }"
            };
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({"version": "1", "pre_install": hook})).unwrap(),
            )
            .unwrap();
            let mut options = options(&engine, root.path());
            options.max_event_bytes = if terminal { 1 } else { 1024 };
            let mut session = PowerShellSession::start(
                options,
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let error = session
                .run(HookPhase::PreInstall, phase(root.path()))
                .await
                .unwrap_err();
            if terminal {
                assert!(
                    matches!(error.failure, SessionFailure::Script(record) if record.message == "terminal failure")
                );
                assert_eq!(error.events.dropped_events, 1);
            } else {
                assert!(matches!(
                    error.failure,
                    SessionFailure::EventLimit { limit: 1024 }
                ));
                assert!(error.events.received_bytes > 1024);
                assert!(error.events.dropped_events > 0);
            }
        }
    }
}

#[tokio::test]
async fn diagnostic_frames_reject_wrong_ids_unknown_levels_and_incomplete_error_records() {
    for engine in engines() {
        for hook in [
            "Write-DokanFrame @{ type = 'message'\n id = 999\n level = 'info'\n text = 'stale'\n truncated = $false }",
            "Write-DokanFrame @{ type = 'message'\n id = 1\n level = 'invalid'\n text = 'bad level'\n truncated = $false }",
            "Write-DokanFrame @{ type = 'failed'\n id = 1\n error = @{ message = 'missing metadata' } }",
            "Write-DokanFrame @{ type = 'failed'\n id = 999\n error = @{ type = 'RuntimeException'\n message = 'stale failure'\n truncated = $false } }",
        ] {
            let root = TempDir::new().unwrap();
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({"version": "1", "pre_install": hook})).unwrap(),
            )
            .unwrap();
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                context(root.path(), Architecture::X64, false),
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let error = session
                .run(HookPhase::PreInstall, phase(root.path()))
                .await
                .unwrap_err();
            assert!(
                matches!(
                    error.failure,
                    SessionFailure::Protocol(_) | SessionFailure::Json(_)
                ),
                "{error:?}"
            );
            assert!(matches!(
                session
                    .run(HookPhase::PostInstall, phase(root.path()))
                    .await
                    .unwrap_err()
                    .failure,
                SessionFailure::Closed
            ));
        }
    }
}

/// Unsafe installer paths must fail before either PowerShell or native payload execution.
#[tokio::test]
async fn installer_files_reject_traversal_absolute_paths_and_reparse_points() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let payload = root.path().join("payload");
        fs::create_dir(&payload).unwrap();
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("setup.ps1"), "throw 'unsafe file executed'").unwrap();
        junction::create(&outside, payload.join("linked")).unwrap();
        for file in [
            "../outside/setup.ps1".to_owned(),
            outside.join("setup.ps1").to_string_lossy().into_owned(),
            "linked/setup.ps1".to_owned(),
            "missing.ps1".to_owned(),
            "x:stream.ps1".to_owned(),
        ] {
            let manifest = LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&json!({"version":"1", "installer":{"file":file}})).unwrap(),
            )
            .unwrap();
            let mut ctx = context(root.path(), Architecture::X64, false);
            ctx.dir = payload.clone();
            ctx.original_dir = payload.clone();
            let mut session = PowerShellSession::start(
                options(&engine, root.path()),
                ctx,
                &manifest,
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let error = session
                .run(
                    HookPhase::Installer,
                    PhaseContext {
                        dir: payload.clone(),
                        environment: BTreeMap::new(),
                    },
                )
                .await
                .unwrap_err();
            assert!(
                matches!(error.failure, SessionFailure::Script(_)),
                "{file}: {error:?}"
            );
            assert!(!format!("{error:?}").contains("unsafe file executed"));
        }
        junction::delete(payload.join("linked")).unwrap();
    }
}

/// Expose Scoop's bucketsdir variable relative to the explicit scoop_dir root.
#[tokio::test]
async fn hook_context_exposes_bucketsdir_under_scoop_dir() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let manifest = LoadedManifest::from_slice(
            "fixture",
            &serde_json::to_vec(&json!({
                "version": "1",
                "pre_install": "$manifest | Add-Member -NotePropertyName _bucketsdir -NotePropertyValue $bucketsdir -Force"
            }))
            .unwrap(),
        )
        .unwrap();
        let ctx = context(root.path(), Architecture::X64, false);
        let expected = ctx.scoop_dir.join("buckets");
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            ctx,
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let outcome = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        let recorded = outcome
            .manifest
            .document()
            .pointer("/_bucketsdir")
            .unwrap()
            .as_str()
            .unwrap();
        assert_eq!(Path::new(recorded), expected);
    }
}

/// Global-scope sessions accept -Global helper requests and reject user-scope equivalents.
#[tokio::test]
async fn global_scope_session_enforces_matching_helper_scope() {
    for engine in engines() {
        let root = TempDir::new().unwrap();
        let source = json!({
            "version": "1",
            "pre_install": [
                "$manifest | Add-Member -NotePropertyName installed_global -NotePropertyValue (installed 'lua' $true) -Force",
                "$manifest | Add-Member -NotePropertyName installed_user -NotePropertyValue (installed 'lua' $false) -Force",
                "Add-Path -Path 'bin' -Global",
                "Remove-Path -Path 'bin' -Global",
                "$userAddPathRejected = $false; try { Add-Path -Path 'bin' } catch { $userAddPathRejected = $true }",
                "$manifest | Add-Member -NotePropertyName user_add_path_rejected -NotePropertyValue $userAddPathRejected -Force",
                "$userRemovePathRejected = $false; try { Remove-Path -Path 'bin' } catch { $userRemovePathRejected = $true }",
                "$manifest | Add-Member -NotePropertyName user_remove_path_rejected -NotePropertyValue $userRemovePathRejected -Force",
                "$userShortcutRejected = $false; try { shortcut_folder $false | Out-Null } catch { $userShortcutRejected = $true }",
                "$manifest | Add-Member -NotePropertyName user_shortcut_rejected -NotePropertyValue $userShortcutRejected -Force"
            ]
        });
        let manifest =
            LoadedManifest::from_slice("fixture", &serde_json::to_vec(&source).unwrap()).unwrap();
        let mut session = PowerShellSession::start(
            options(&engine, root.path()),
            context(root.path(), Architecture::X64, true),
            &manifest,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let pre = session
            .run(HookPhase::PreInstall, phase(root.path()))
            .await
            .unwrap();
        let doc = pre.manifest.document();
        assert_eq!(doc["installed_global"], true);
        assert_eq!(doc["installed_user"], false);
        assert_eq!(doc["user_add_path_rejected"], true);
        assert_eq!(doc["user_remove_path_rejected"], true);
        assert_eq!(doc["user_shortcut_rejected"], true);
        session.shutdown().await.unwrap();
    }
}
