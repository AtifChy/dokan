use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use dokan_core::{
    Architecture, CacheMode, CancellationToken, InstallError, InstallOptions, InstallStore,
    PortableInstaller, ProxyPolicy, StateError, UnverifiedReason, VerificationPolicy,
};
use serde_json::{Value, json};
use sha2::Digest;

struct Server {
    url: String,
    requests: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    async fn start(zip: Vec<u8>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let hits = Arc::clone(&requests);
        let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
            hits.fetch_add(1, Ordering::SeqCst);
            let zip = zip.clone();
            async move {
                match request.uri().path() {
                    "/app.zip" => zip,
                    "/bad.txt" => b"abd".to_vec(),
                    "/other.txt" => b"xyz".to_vec(),
                    _ => b"abc".to_vec(),
                }
            }
        });
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            url,
            requests,
            task,
        }
    }
    fn url(&self, suffix: &str) -> String {
        format!("{}{suffix}", self.url)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort()
    }
}

fn hash(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

fn manifest(parent: &Path, name: &str, document: Value) -> PathBuf {
    let path = parent.join(format!("{name}.json"));
    fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
    path
}

fn installer(cache: CacheMode) -> PortableInstaller {
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.cache = cache;
    PortableInstaller::new(options).unwrap()
}

fn zip() -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file("release/tool.exe", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"inert portable payload").unwrap();
    writer.finish().unwrap().into_inner()
}

/// Drive the new extractor through verified transfer, activation, offline cache reuse and removal.
#[tokio::test]
async fn inno_recipes_install_and_reinstall_offline_without_powershell_or_setup_execution() {
    let bytes = hex::decode(
        include_str!("fixtures/inno/solid.hex")
            .split_whitespace()
            .collect::<String>(),
    )
    .unwrap();
    let server = Server::start(bytes.clone()).await;
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let recipe = manifest(
        fixture.path(),
        "inno",
        json!({"version":"1", "url":format!("{}#/setup.exe", server.url("/app.zip")), "hash":hash(&bytes), "innosetup":true, "extract_dir":"bin"}),
    );
    let mut runner = installer(CacheMode::Use);
    let report = runner
        .install(&root, vec![recipe.clone()], &CancellationToken::new())
        .await
        .unwrap();
    assert!(report[0].result.is_ok(), "{:?}", report[0].result);
    let package = root.find("inno").unwrap().unwrap();
    assert_eq!(
        fs::read(package.prefix.join("tool.txt")).unwrap(),
        b"dokan-inno-payload\n"
    );
    root.uninstall("inno").unwrap();
    drop(server);
    let report = runner
        .install(&root, vec![recipe], &CancellationToken::new())
        .await
        .unwrap();
    assert!(report[0].result.is_ok(), "{:?}", report[0].result);
    root.uninstall("inno").unwrap();
}

/// Send cookies only to the original origin and reject malformed values without contacting a server.
#[tokio::test]
async fn recipe_cookies_follow_same_origin_redirects_and_drop_across_origins() {
    use axum::{
        http::{StatusCode, header},
        response::IntoResponse,
    };
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other_url = format!("http://{}/end.txt", other.local_addr().unwrap());
    let observed = seen.clone();
    let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
        observed
            .lock()
            .unwrap()
            .push(("other", request.headers().get(header::COOKIE).cloned()));
        async { "abc" }
    });
    let other_server = tokio::spawn(async move { axum::serve(other, router).await.unwrap() });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let observed = seen.clone();
    let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
        observed
            .lock()
            .unwrap()
            .push(("original", request.headers().get(header::COOKIE).cloned()));
        let location = if request.uri().path() == "/start.txt" {
            "/same.txt".to_owned()
        } else {
            other_url.clone()
        };
        async { (StatusCode::FOUND, [(header::LOCATION, location)]).into_response() }
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let source = manifest(
        fixture.path(),
        "cookies",
        json!({"version":"1", "url":format!("{url}/start.txt"), "hash":hash(b"abc"), "cookie":{"token":"private-token", "empty":""}}),
    );
    let installed = installer(CacheMode::Bypass)
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        fs::read(installed.prefix.join("start.txt")).unwrap(),
        b"abc"
    );
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[0].1.as_ref().unwrap(),
        "empty=; token=private-token"
    );
    assert_eq!(requests[0].1, requests[1].1);
    assert!(requests[2].1.is_none());
    for cookie in [
        json!({"token":"bad;injected=yes"}),
        json!({"bad name":"secret"}),
        json!({"token":"secret\r\nX-Test: yes"}),
    ] {
        let source = manifest(
            fixture.path(),
            "invalidcookies",
            json!({"version":"1", "url":format!("{url}/start.txt"), "cookie":cookie}),
        );
        let error = installer(CacheMode::Bypass)
            .install(&root, vec![source], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap_err();
        assert!(matches!(error, InstallError::Options { .. }));
        assert!(!error.to_string().contains("secret"));
    }
    assert_eq!(seen.lock().unwrap().len(), 3);
    server.abort();
    other_server.abort();
}

/// Supported path additions remain independent of another package and later registry edits.
#[cfg(windows)]
#[tokio::test]
async fn path_entries_have_individual_owners_and_preserve_foreign_edits() {
    let archive = zip();
    let server = Server::start(archive.clone()).await;
    let fixture = tempfile::tempdir().unwrap();
    let registry = RegistryFixture::new(fixture.path());
    let key = registry.open();
    key.set_value("PATH", &"C:\\Original").unwrap();
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.environment_target = Some(registry.target());
    let mut runner = PortableInstaller::new(options).unwrap();
    let sources = ["first", "second"].map(|name| manifest(fixture.path(), name, json!({"version":"1", "url":server.url("/app.zip"), "hash":hash(&archive), "extract_dir":"release", "env_add_path":".", "architecture":{"64bit":{"env_add_path":["."]}, "32bit":{"env_add_path":"missing"}}}))).to_vec();
    let installed = runner
        .install(&root, sources, &CancellationToken::new())
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.result.unwrap())
        .collect::<Vec<_>>();
    let first = dunce::simplified(&installed[0].prefix)
        .to_string_lossy()
        .into_owned();
    let second = dunce::simplified(&installed[1].prefix)
        .to_string_lossy()
        .into_owned();
    let path: String = key.get_value("PATH").unwrap();
    let dokan_path: String = key.get_value(dokan_core::DOKAN_PATH_ENV).unwrap();
    assert_eq!(path, "%DOKAN_PATH%;C:\\Original");
    assert_eq!(
        key.get_raw_value("PATH").unwrap().vtype,
        winreg::enums::REG_EXPAND_SZ
    );
    assert!(dokan_path.contains(&first) && dokan_path.contains(&second));
    key.set_value(
        dokan_core::DOKAN_PATH_ENV,
        &format!("{dokan_path};C:\\Foreign"),
    )
    .unwrap();
    key.set_value("PATH", &format!("{path};C:\\PathForeign"))
        .unwrap();
    root.uninstall("first").unwrap();
    let dokan_path: String = key.get_value(dokan_core::DOKAN_PATH_ENV).unwrap();
    assert!(!dokan_path.contains(&first));
    assert!(dokan_path.contains(&second) && dokan_path.contains("C:\\Foreign"));
    assert_eq!(
        key.get_value::<String, _>("PATH").unwrap(),
        "%DOKAN_PATH%;C:\\Original;C:\\PathForeign"
    );
    root.uninstall("second").unwrap();
    assert_eq!(
        key.get_value::<String, _>(dokan_core::DOKAN_PATH_ENV)
            .unwrap(),
        "C:\\Foreign"
    );
    assert_eq!(
        key.get_value::<String, _>("PATH").unwrap(),
        "%DOKAN_PATH%;C:\\Original;C:\\PathForeign"
    );
}

/// Reset migrates legacy direct `PATH` entries into `DOKAN_PATH`.
#[cfg(windows)]
#[tokio::test]
async fn reset_migrates_legacy_direct_path_entries_to_dokan_path() {
    let archive = zip();
    let server = Server::start(archive.clone()).await;
    let fixture = tempfile::tempdir().unwrap();
    let registry = RegistryFixture::new(fixture.path());
    let key = registry.open();
    key.set_value("PATH", &"C:\\Original").unwrap();
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let source = manifest(
        fixture.path(),
        "migrated",
        json!({
            "version": "1",
            "url": server.url("/app.zip"),
            "hash": hash(&archive),
            "extract_dir": "release",
            "env_add_path": "."
        }),
    );
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.environment_target = Some(registry.target());
    let mut runner = PortableInstaller::new(options).unwrap();
    let installed = runner
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    let prefix = dunce::simplified(&installed.prefix)
        .to_string_lossy()
        .into_owned();
    let record_path = root
        .path()
        .join("apps/migrated/generations")
        .join(&installed.record.generation)
        .join("install.json");
    let mut record_json: serde_json::Value =
        serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
    let dokan_entry = record_json["environment"][0]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    record_json["environment"][0]["name"] = json!("PATH");
    record_json["environment"][0]
        .as_object_mut()
        .unwrap()
        .remove("path_previous_kind");
    fs::write(&record_path, serde_json::to_vec(&record_json).unwrap()).unwrap();
    key.delete_value(dokan_core::DOKAN_PATH_ENV).unwrap();
    key.set_value("PATH", &format!("{dokan_entry};C:\\Original"))
        .unwrap();
    assert!(key.get_raw_value(dokan_core::DOKAN_PATH_ENV).is_err());

    root.reset("migrated").unwrap();
    let dokan_path: String = key.get_value(dokan_core::DOKAN_PATH_ENV).unwrap();
    assert_eq!(dokan_path.trim_end_matches('\\'), prefix);
    assert_eq!(
        key.get_value::<String, _>("PATH").unwrap(),
        "%DOKAN_PATH%;C:\\Original"
    );
    assert_eq!(
        key.get_raw_value("PATH").unwrap().vtype,
        winreg::enums::REG_EXPAND_SZ
    );
}

/// Persistent PATH targets may be created after install and stored beneath a mapped directory.
#[cfg(windows)]
#[tokio::test]
async fn path_entries_can_point_into_a_new_persistent_directory() {
    let archive = zip();
    let server = Server::start(archive.clone()).await;
    let fixture = tempfile::tempdir().unwrap();
    let registry = RegistryFixture::new(fixture.path());
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let source = manifest(
        fixture.path(),
        "luarocks",
        json!({
            "version":"3.13.0",
            "url":server.url("/app.zip"),
            "hash":hash(&archive),
            "extract_dir":"release",
            "persist":"rocks",
            "env_add_path":"rocks\\bin"
        }),
    );
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.environment_target = Some(registry.target());
    let mut runner = PortableInstaller::new(options).unwrap();
    let installed = runner
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    let registered_path = dunce::simplified(&installed.prefix.join("rocks/bin"))
        .to_string_lossy()
        .into_owned();
    let dokan_path: String = registry
        .open()
        .get_value(dokan_core::DOKAN_PATH_ENV)
        .unwrap();
    assert!(dokan_path.contains(&registered_path), "{dokan_path}");
    assert_eq!(
        registry.open().get_value::<String, _>("PATH").unwrap(),
        "%DOKAN_PATH%"
    );
    assert!(installed.prefix.join("rocks").is_dir());
    assert!(!installed.prefix.join("rocks/bin").exists());
    runner
        .uninstall(&root, "luarocks", false, &CancellationToken::new())
        .await
        .unwrap();
}

/// Build a ZIP from explicit release files for environment command fixtures.
#[cfg(windows)]
fn zip_files(files: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// Supply the PE32 headers needed by shim selection without running a fixture.
#[cfg(windows)]
fn pe_header_fixture(subsystem: u8) -> [u8; 88 + 224] {
    let mut bytes = [0; 88 + 224];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60] = 64;
    bytes[64..68].copy_from_slice(b"PE\0\0");
    bytes[84] = 224;
    bytes[88..90].copy_from_slice(&[0x0b, 0x01]);
    bytes[156] = subsystem;
    bytes
}

/// Keep `env_add_path` directories PATH-only even when a shim launcher is supplied.
#[cfg(windows)]
#[tokio::test]
async fn environment_path_entries_do_not_create_automatic_shims() {
    let archive = zip_files(&[
        ("release/tool.exe", &pe_header_fixture(2)),
        ("release/npm.cmd", b"@echo off"),
        ("release/explicit.exe", &pe_header_fixture(4)),
    ]);
    let server = Server::start(archive.clone()).await;
    let fixture = tempfile::tempdir().unwrap();
    let registry = RegistryFixture::new(fixture.path());
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let launcher = fixture.path().join("launcher.exe");
    fs::write(&launcher, pe_header_fixture(3)).unwrap();
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.environment = std::env::vars_os().collect();
    options.environment_target = Some(registry.target());
    options.shim_launcher = Some(launcher);
    let mut runner = PortableInstaller::new(options).unwrap();
    let recipe = manifest(
        fixture.path(),
        "envonly",
        json!({
            "version": "1",
            "url": server.url("/app.zip"),
            "hash": hash(&archive),
            "extract_dir": "release",
            "env_add_path": "."
        }),
    );
    let installed = runner
        .install(&root, vec![recipe], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert!(installed.record.shims.is_empty());
    assert!(!root.shims().join("tool.shim").exists());
    assert!(!root.shims().join("npm.shim").exists());
    let dokan_path: String = registry
        .open()
        .get_value(dokan_core::DOKAN_PATH_ENV)
        .unwrap();
    assert!(
        dokan_path.contains(
            &dunce::simplified(&installed.prefix)
                .to_string_lossy()
                .into_owned()
        )
    );
    assert_eq!(
        registry.open().get_value::<String, _>("PATH").unwrap(),
        "%DOKAN_PATH%"
    );

    // Explicit `bin` entries still create shims alongside `env_add_path`.
    let explicit_recipe = manifest(
        fixture.path(),
        "envwithbin",
        json!({
            "version": "1",
            "url": server.url("/app.zip"),
            "hash": hash(&archive),
            "extract_dir": "release",
            "bin": "explicit.exe",
            "env_add_path": "."
        }),
    );
    let installed_with_bin = runner
        .install(&root, vec![explicit_recipe], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        installed_with_bin
            .record
            .shims
            .iter()
            .map(|shim| shim.name.as_str())
            .collect::<Vec<_>>(),
        ["explicit"]
    );
    assert!(root.shims().join("explicit.shim").is_file());
    assert!(!root.shims().join("tool.shim").exists());
}

/// Reset migrates direct `PATH` ownership to `DOKAN_PATH` and prunes legacy `env_add_path` shims.
#[cfg(windows)]
#[tokio::test]
async fn reset_prunes_legacy_env_add_path_shims_and_keeps_explicit_bin_shims() {
    use sha2::{Digest, Sha256};

    let archive = zip_files(&[
        ("release/keep.exe", &pe_header_fixture(2)),
        ("release/auto.exe", &pe_header_fixture(4)),
    ]);
    let server = Server::start(archive.clone()).await;
    let fixture = tempfile::tempdir().unwrap();
    let registry = RegistryFixture::new(fixture.path());
    let key = registry.open();
    key.set_value("PATH", &"C:\\Original").unwrap();
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let launcher = fixture.path().join("launcher.exe");
    let launcher_bytes = pe_header_fixture(3);
    fs::write(&launcher, launcher_bytes).unwrap();
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.environment = std::env::vars_os().collect();
    options.environment_target = Some(registry.target());
    options.shim_launcher = Some(launcher);
    let mut runner = PortableInstaller::new(options).unwrap();
    let source = manifest(
        fixture.path(),
        "legacy",
        json!({
            "version": "1",
            "url": server.url("/app.zip"),
            "hash": hash(&archive),
            "extract_dir": "release",
            "bin": "keep.exe",
            "env_add_path": "."
        }),
    );
    let installed = runner
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();

    // Simulate a legacy direct-`PATH` record and auto-generated `env_add_path` shim.
    let gen_dir = root
        .path()
        .join("apps/legacy/generations")
        .join(&installed.record.generation);
    let auto_config =
        dokan_shim::encode_config(&installed.prefix.join("auto.exe"), None, None).unwrap();
    let auto_exe = pe_header_fixture(4);
    fs::write(gen_dir.join("shims/auto.shim"), &auto_config).unwrap();
    fs::write(root.shims().join("auto.shim"), &auto_config).unwrap();
    fs::write(root.shims().join("auto.exe"), auto_exe).unwrap();
    let auto_shim = dokan_core::InstalledShim {
        name: "auto".to_owned(),
        target: std::path::PathBuf::from("auto.exe"),
        arguments: None,
        config_sha256: hex::encode(Sha256::digest(&auto_config)),
        external: false,
        wrappers: std::collections::BTreeMap::new(),
        gui_launcher_sha256: Some(hex::encode(Sha256::digest(auto_exe))),
    };
    let record_path = gen_dir.join("install.json");
    let mut record = installed.record.clone();
    record.shims.push(auto_shim);
    let mut record_json = serde_json::to_value(&record).unwrap();
    let dokan_entry = record_json["environment"][0]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    record_json["environment"][0]["name"] = json!("PATH");
    record_json["environment"][0]
        .as_object_mut()
        .unwrap()
        .remove("path_previous_kind");
    fs::write(&record_path, serde_json::to_vec(&record_json).unwrap()).unwrap();
    key.delete_value(dokan_core::DOKAN_PATH_ENV).unwrap();
    key.set_value("PATH", &format!("{dokan_entry};C:\\Original"))
        .unwrap();

    let reset = root.reset("legacy").unwrap();
    assert_eq!(
        reset
            .record
            .shims
            .iter()
            .map(|shim| shim.name.as_str())
            .collect::<Vec<_>>(),
        ["keep"]
    );
    assert!(root.shims().join("keep.shim").is_file());
    assert!(!root.shims().join("auto.shim").exists());
    assert!(!root.shims().join("auto.exe").exists());
    let dokan_path: String = key.get_value(dokan_core::DOKAN_PATH_ENV).unwrap();
    assert_eq!(
        dokan_path.trim_end_matches('\\'),
        dunce::simplified(&installed.prefix)
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(
        key.get_value::<String, _>("PATH").unwrap(),
        "%DOKAN_PATH%;C:\\Original"
    );
    assert_eq!(
        key.get_raw_value("PATH").unwrap().vtype,
        winreg::enums::REG_EXPAND_SZ
    );
}

/// Install common native integrations before post-install and expand notes in the same retained scope.
#[cfg(windows)]
#[tokio::test]
async fn notes_shortcuts_and_modules_install_and_remove_with_owned_state() {
    let archive = zip();
    let server = Server::start(archive.clone()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let shortcuts = fixture.path().join("shortcuts");
        let modules = fixture.path().join("modules");
        let source = manifest(
            fixture.path(),
            "common",
            json!({"version":"1", "url":server.url("/app.zip"), "hash":hash(&archive), "extract_dir":"release",
            "shortcuts":[["missing.exe", "Unselected root"]],
            "architecture":{"64bit":{"shortcuts":[["tool.exe", "Group/Tool", "--root \"$dir\" --saved \"$persist_dir\"", "tool.exe"]]}},
            "psmodule":{"name":"DokanFixture"}, "env_add_path":".",
            "pre_install":"Set-Content -LiteralPath \"$dir/DokanFixture.psm1\" -Value \"function Get-DokanFixture { 'fixture-ok' }\"",
            "post_install":["if ((shortcut_folder $false) -ne $env:DOKAN_TEST_SHORTCUT_ROOT) { throw 'shortcut folder differs' }", "$globalRejected = $false; try { shortcut_folder $true | Out-Null } catch { $globalRejected = $true }; if (-not $globalRejected) { throw 'global shortcut folder was accepted' }", "Import-Module DokanFixture -Force -ErrorAction Stop", "if ((Get-DokanFixture) -ne 'fixture-ok') { throw 'module unavailable' }", "$shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($env:DOKAN_TEST_SHORTCUT)", "if ($shortcut.TargetPath -ne \"$dir\\tool.exe\" -or $shortcut.WorkingDirectory -ne $dir) { throw 'shortcut paths differ' }", "if ($shortcut.Arguments -ne ('--root \"' + $dir + '\" --saved \"' + $persist_dir + '\"')) { throw 'shortcut arguments differ' }", "if ($shortcut.IconLocation -ne \"$dir\\tool.exe,0\") { throw 'shortcut icon differs' }", "startmenu_shortcut \"$original_dir\\tool.exe\" 'Hook/Tool' $null $null", "$script:note_value = 'retained'"],
            "notes":["package=$app value=$note_value", "prefix=$dir", "literal blank follows", "", "last"],
            "post_uninstall":["if (($env:PATH -split ';') -notcontains 'C:\\DokanFixtureCaller') { throw 'caller PATH lost' }", "if (($env:PSModulePath -split ';') -notcontains 'C:\\DokanFixtureModules') { throw 'caller PSModulePath lost' }", "if (($env:PATH -split ';') -contains $env:DOKAN_TEST_INSTALLED_PREFIX) { throw 'removed PATH retained' }"]}),
        );
        let mut options = hook_options(&engine, &registry);
        for (name, value) in &mut options.environment {
            if name.eq_ignore_ascii_case("PATH") {
                value.push(";C:\\DokanFixtureCaller");
            }
        }
        options
            .environment
            .retain(|(name, _)| !name.eq_ignore_ascii_case("PSModulePath"));
        options
            .environment
            .push(("PSModulePath".into(), "C:\\DokanFixtureModules".into()));
        options.environment.push((
            "DOKAN_TEST_INSTALLED_PREFIX".into(),
            dunce::simplified(&root.path().join("apps/common/current"))
                .as_os_str()
                .to_owned(),
        ));
        options.environment.push((
            "DOKAN_TEST_SHORTCUT".into(),
            shortcuts.join("Group/Tool.lnk").into_os_string(),
        ));
        options.environment.push((
            "DOKAN_TEST_SHORTCUT_ROOT".into(),
            shortcuts.clone().into_os_string(),
        ));
        options.integrations = dokan_core::IntegrationTargets {
            shortcuts: Some(shortcuts.clone()),
            modules: Some(modules.clone()),
        };
        let mut runner = PortableInstaller::new(options).unwrap();
        let installed = runner
            .install(&root, vec![source], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        let output =
            String::from_utf8_lossy(&installed.script_output.as_ref().unwrap().stdout.tail);
        assert!(!output.contains("note:"));
        assert!(installed.notes[0].starts_with("package=common value=retained\r\n"));
        assert!(installed.notes[0].contains(&format!(
            "prefix={}",
            dunce::simplified(&installed.prefix).display()
        )));
        assert!(installed.notes[0].contains("literal blank follows\r\n\r\nlast"));
        let shortcut = shortcuts.join("Group/Tool.lnk");
        assert!(fs::metadata(&shortcut).unwrap().len() > 0);
        let late_shortcut = shortcuts.join("Hook/Tool.lnk");
        let late_target = root
            .path()
            .join("apps/common/generations")
            .join(&installed.record.generation)
            .join("payload/tool.exe");
        assert!(fs::metadata(&late_shortcut).unwrap().len() > 0);
        assert!(late_target.is_file());
        assert_eq!(
            fs::read(modules.join("common/DokanFixture/tool.exe")).unwrap(),
            b"inert portable payload"
        );
        assert_eq!(installed.record.shortcuts.len(), 2);
        assert!(installed.record.module.is_some());
        runner
            .uninstall(&root, "common", false, &CancellationToken::new())
            .await
            .unwrap();
        assert!(!late_shortcut.exists());
        assert!(!shortcut.exists());
        assert!(fs::symlink_metadata(modules.join("common/DokanFixture")).is_err());
        assert!(registry.open().get_value::<String, _>("PATH").is_err());
        assert!(
            registry
                .open()
                .get_value::<String, _>(dokan_core::DOKAN_PATH_ENV)
                .is_err()
        );
        assert!(
            registry
                .open()
                .get_value::<String, _>("PSModulePath")
                .is_err()
        );
    }
}

/// Preserve user-replaced shortcut contents and module directories while removing recorded PATH entries.
#[cfg(windows)]
#[tokio::test]
async fn uninstall_preserves_replaced_shortcuts_and_modules() {
    let archive = zip();
    let server = Server::start(archive.clone()).await;
    let fixture = tempfile::tempdir().unwrap();
    let registry = RegistryFixture::new(fixture.path());
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let shortcuts = fixture.path().join("shortcuts");
    let modules = fixture.path().join("modules");
    fs::create_dir(&shortcuts).unwrap();
    fs::create_dir(&modules).unwrap();
    let source = manifest(
        fixture.path(),
        "owned",
        json!({"version":"1", "url":server.url("/app.zip"), "hash":hash(&archive), "extract_dir":"release", "shortcuts":[["tool.exe", "Tool"]], "psmodule":{"name":"Fixture"}}),
    );
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.environment_target = Some(registry.target());
    options.integrations = dokan_core::IntegrationTargets {
        shortcuts: Some(shortcuts.clone()),
        modules: Some(modules.clone()),
    };
    PortableInstaller::new(options)
        .unwrap()
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    let shortcut = shortcuts.join("Tool.lnk");
    fs::write(&shortcut, b"foreign shortcut").unwrap();
    let module = modules.join("owned/Fixture");
    junction::delete(&module).unwrap();
    fs::remove_dir(&module).unwrap();
    fs::create_dir(&module).unwrap();
    fs::write(module.join("foreign.txt"), b"keep").unwrap();
    root.uninstall("owned").unwrap();
    assert_eq!(fs::read(&shortcut).unwrap(), b"foreign shortcut");
    assert_eq!(fs::read(module.join("foreign.txt")).unwrap(), b"keep");
    assert!(root.list().unwrap().is_empty());
}

/// Replacement either commits the new integrations or restores all owned old effects after a late failure.
#[cfg(windows)]
#[tokio::test]
async fn common_integrations_update_rollback_and_removed_fields_restore_ownership() {
    let archive = nested_7zip_download();
    let server = Server::start(archive.clone()).await;
    let engine = powershell_engines().remove(0);
    for mode in ["hook_failure", "shortcut_collision", "success"] {
        let fail = mode != "success";
        let script_fail = mode == "hook_failure";
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let shortcuts = fixture.path().join("shortcuts");
        let modules = fixture.path().join("modules");
        fs::create_dir(&shortcuts).unwrap();
        fs::create_dir(&modules).unwrap();
        let source = manifest(
            fixture.path(),
            "updated",
            json!({"version":"1", "url":server.url("/app.zip"), "hash":hash(&archive), "extract_dir":"release", "shortcuts":[["tool.exe", "OldTool"]], "psmodule":{"name":"OldFixture"}, "env_add_path":"."}),
        );
        let mut options = hook_options(&engine, &registry);
        options.integrations = dokan_core::IntegrationTargets {
            shortcuts: Some(shortcuts.clone()),
            modules: Some(modules.clone()),
        };
        let mut runner = PortableInstaller::new(options).unwrap();
        let old = runner
            .install(&root, vec![source.clone()], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        let old_shortcut = fs::read(shortcuts.join("OldTool.lnk")).unwrap();
        let foreign_shortcut = shortcuts.join("Hook/Tool.lnk");
        if mode == "shortcut_collision" {
            fs::create_dir_all(foreign_shortcut.parent().unwrap()).unwrap();
            fs::write(&foreign_shortcut, b"foreign").unwrap();
        }
        manifest(
            fixture.path(),
            "updated",
            json!({"version":"2", "url":server.url("/app.zip"), "hash":hash(&archive), "extract_dir":"release", "shortcuts":[["tool.exe", "NewTool"]], "psmodule":{"name":"NewFixture"}, "env_add_path":"next", "pre_install":["Expand-7zipArchive (Join-Path $dir 'inner.7z') (Join-Path $dir 'expanded')", "New-Item -ItemType Directory -Path \"$dir/next\" | Out-Null"], "post_install":if script_fail { "throw 'late failure'" } else { "startmenu_shortcut \"$dir\\tool.exe\" 'Hook/Tool' $null $null; startmenu_shortcut \"$original_dir\\tool.exe\" 'Hook/Args' '--literal \"quoted\"' \"$dir\\tool.exe\"; Write-Output 'new generation'" }, "notes":"updated=$app"}),
        );
        let report = runner
            .update_requests(
                &root,
                dokan_core::LocalRepository::new(),
                vec![dokan_core::UpdateRequest::All],
                dokan_core::UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), usize::from(fail), "{report:?}");
        let active = root.find("updated").unwrap().unwrap();
        assert_eq!(active.record.version, if fail { "1" } else { "2" });
        assert_eq!(
            active.payload.join("expanded/nested/tool.txt").is_file(),
            !fail
        );
        assert_eq!(shortcuts.join("OldTool.lnk").exists(), fail);
        assert_eq!(shortcuts.join("NewTool.lnk").exists(), !fail);
        assert_eq!(
            shortcuts.join("Hook/Tool.lnk").exists(),
            mode == "shortcut_collision" || !fail
        );
        assert_eq!(shortcuts.join("Hook/Args.lnk").exists(), !fail);
        if mode == "shortcut_collision" {
            assert_eq!(fs::read(&foreign_shortcut).unwrap(), b"foreign");
        }
        assert_eq!(modules.join("updated/OldFixture").exists(), fail);
        assert_eq!(modules.join("updated/NewFixture").exists(), !fail);
        if fail {
            assert_eq!(active.record, old.record);
            assert_eq!(
                fs::read(shortcuts.join("OldTool.lnk")).unwrap(),
                old_shortcut
            );
        }
        let dokan_path: String = registry
            .open()
            .get_value(dokan_core::DOKAN_PATH_ENV)
            .unwrap();
        assert_eq!(dokan_path.ends_with("next"), !fail);
        assert_eq!(
            registry.open().get_value::<String, _>("PATH").unwrap(),
            "%DOKAN_PATH%"
        );
        manifest(
            fixture.path(),
            "updated",
            json!({"version":"3", "url":server.url("/app.zip"), "hash":hash(&archive), "extract_dir":"release"}),
        );
        if mode == "shortcut_collision" {
            fs::remove_file(&foreign_shortcut).unwrap();
        }
        let report = runner
            .update_requests(
                &root,
                dokan_core::LocalRepository::new(),
                vec![dokan_core::UpdateRequest::All],
                dokan_core::UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.updated_count(), 1, "{report:?}");
        assert!(!shortcuts.join("OldTool.lnk").exists() && !shortcuts.join("NewTool.lnk").exists());
        assert!(
            !shortcuts.join("Hook/Tool.lnk").exists() && !shortcuts.join("Hook/Args.lnk").exists()
        );
        assert!(
            !modules.join("updated/OldFixture").exists()
                && !modules.join("updated/NewFixture").exists()
        );
        assert!(registry.open().get_value::<String, _>("PATH").is_err());
        assert!(
            registry
                .open()
                .get_value::<String, _>(dokan_core::DOKAN_PATH_ENV)
                .is_err()
        );
        assert!(
            registry
                .open()
                .get_value::<String, _>("PSModulePath")
                .is_err()
        );
    }
}

/// Malformed native integrations and destination conflicts must fail before downloading.
#[cfg(windows)]
#[tokio::test]
async fn common_integration_validation_and_conflicts_precede_downloads() {
    let server = Server::start(Vec::new()).await;
    let fixture = tempfile::tempdir().unwrap();
    let registry = RegistryFixture::new(fixture.path());
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let shortcuts = fixture.path().join("shortcuts");
    let modules = fixture.path().join("modules");
    fs::create_dir(&shortcuts).unwrap();
    fs::create_dir(&modules).unwrap();
    fs::write(shortcuts.join("Existing.lnk"), b"foreign").unwrap();
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.environment_target = Some(registry.target());
    options.integrations = dokan_core::IntegrationTargets {
        shortcuts: Some(shortcuts.clone()),
        modules: Some(modules),
    };
    let mut runner = PortableInstaller::new(options).unwrap();
    for fields in [
        json!({"env_add_path":"../outside"}),
        json!({"env_add_path":".", "env_set":{"path":"conflict"}}),
        json!({"env_add_path":".", "env_set":{"DOKAN_PATH":"conflict"}}),
        json!({"env_set":{"DOKAN_PATH":"conflict"}}),
        json!({"env_set":{"DOKAN_GLOBAL_PATH":"conflict"}}),
        json!({"shortcuts":[["../outside.exe","Tool"]]}),
        json!({"shortcuts":[["tool.exe","../Outside"]]}),
        json!({"shortcuts":[["tool.exe","Tool"],["tool.exe","tool"]]}),
        json!({"shortcuts":[["tool.exe","Existing"]]}),
        json!({"psmodule":{}}),
        json!({"psmodule":{"name":"Fixture"}, "env_set":{"PSModulePath":"conflict"}}),
        json!({"psmodule":{"name":"../Outside"}}),
    ] {
        let mut document = json!({"version":"1", "url":server.url("/tool.exe")});
        document
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let source = manifest(fixture.path(), "invalid", document);
        assert!(
            runner
                .install(&root, vec![source], &CancellationToken::new())
                .await
                .unwrap()
                .pop()
                .unwrap()
                .result
                .is_err()
        );
    }
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
    assert_eq!(
        fs::read(shortcuts.join("Existing.lnk")).unwrap(),
        b"foreign"
    );
    assert!(root.list().unwrap().is_empty());
}

/// Fail reset migration during preflight before touching shims, PATH, or journals.
#[cfg(windows)]
#[tokio::test]
async fn reset_preflight_failure_leaves_shims_path_and_record_untouched() {
    use sha2::{Digest, Sha256};

    let archive = zip_files(&[
        ("release/keep.exe", &pe_header_fixture(2)),
        ("release/auto.exe", &pe_header_fixture(4)),
    ]);
    let server = Server::start(archive.clone()).await;
    let fixture = tempfile::tempdir().unwrap();
    let registry = RegistryFixture::new(fixture.path());
    let key = registry.open();
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let launcher = fixture.path().join("launcher.exe");
    let launcher_bytes = pe_header_fixture(3);
    fs::write(&launcher, launcher_bytes).unwrap();
    let mut options = InstallOptions::new(Architecture::X64);
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.environment = std::env::vars_os().collect();
    options.environment_target = Some(registry.target());
    options.shim_launcher = Some(launcher);
    let mut runner = PortableInstaller::new(options).unwrap();
    let source = manifest(
        fixture.path(),
        "oversized",
        json!({
            "version": "1",
            "url": server.url("/app.zip"),
            "hash": hash(&archive),
            "extract_dir": "release",
            "bin": "keep.exe",
            "env_add_path": "."
        }),
    );
    let installed = runner
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();

    // Simulate a legacy direct-`PATH` record and auto-generated shim while filling `DOKAN_PATH`.
    let gen_dir = root
        .path()
        .join("apps/oversized/generations")
        .join(&installed.record.generation);
    let auto_config =
        dokan_shim::encode_config(&installed.prefix.join("auto.exe"), None, None).unwrap();
    let auto_exe = pe_header_fixture(4);
    fs::write(gen_dir.join("shims/auto.shim"), &auto_config).unwrap();
    fs::write(root.shims().join("auto.shim"), &auto_config).unwrap();
    fs::write(root.shims().join("auto.exe"), auto_exe).unwrap();
    let auto_shim = dokan_core::InstalledShim {
        name: "auto".to_owned(),
        target: std::path::PathBuf::from("auto.exe"),
        arguments: None,
        config_sha256: hex::encode(Sha256::digest(&auto_config)),
        external: false,
        wrappers: std::collections::BTreeMap::new(),
        gui_launcher_sha256: Some(hex::encode(Sha256::digest(auto_exe))),
    };
    let record_path = gen_dir.join("install.json");
    let mut record = installed.record.clone();
    record.shims.push(auto_shim);
    let mut record_json = serde_json::to_value(&record).unwrap();
    let dokan_entry = record_json["environment"][0]["value"]
        .as_str()
        .unwrap()
        .to_owned();
    record_json["environment"][0]["name"] = json!("PATH");
    record_json["environment"][0]
        .as_object_mut()
        .unwrap()
        .remove("path_previous_kind");
    let original_record = serde_json::to_vec(&record_json).unwrap();
    fs::write(&record_path, &original_record).unwrap();

    let original_path = format!("{dokan_entry};C:\\Original");
    let filler = "a".repeat(32755);
    key.set_value("PATH", &original_path).unwrap();
    key.set_value(dokan_core::DOKAN_PATH_ENV, &filler).unwrap();

    assert!(root.reset("oversized").is_err());
    assert!(root.shims().join("auto.shim").is_file());
    assert!(root.shims().join("auto.exe").is_file());
    assert_eq!(
        key.get_value::<String, _>(dokan_core::DOKAN_PATH_ENV)
            .unwrap(),
        filler
    );
    assert_eq!(key.get_value::<String, _>("PATH").unwrap(), original_path);
    assert_eq!(fs::read(&record_path).unwrap(), original_record);
    assert!(
        !root
            .path()
            .join("state/install/activations/oversized.json")
            .exists()
    );
}

#[tokio::test]
async fn already_loaded_manifest_is_moved_without_rereading_changed_recipe() {
    let server = Server::start(Vec::new()).await;
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&fixture.path().join("state")).unwrap();
    let path = manifest(
        fixture.path(),
        "captured",
        json!({"version":"captured-version", "url":server.url("/data.txt"), "hash":hash(b"abc")}),
    );
    let loaded = dokan_core::LoadedManifest::from_path(&path).unwrap();
    fs::write(
        &path,
        r#"{"version":"changed","post_install":"throw 'must not run'"}"#,
    )
    .unwrap();
    let results = installer(CacheMode::Use)
        .install_loaded(&root, vec![(path, loaded)], &CancellationToken::new())
        .await
        .unwrap();
    let package = results[0].result.as_ref().unwrap();
    assert_eq!(package.record.version, "captured-version");
    assert_eq!(fs::read(package.prefix.join("data.txt")).unwrap(), b"abc");
    let captured: Value = serde_json::from_slice(
        &fs::read(package.payload.parent().unwrap().join("manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(captured["version"], "captured-version");
    assert!(captured.get("post_install").is_none());
}

#[tokio::test]
async fn installs_lists_finds_uninstalls_and_reinstalls_a_cached_zip_offline() {
    let zip = zip();
    let server = Server::start(zip.clone()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "portable",
        json!({"version":"release/2026:stable", "url":server.url("/app.zip"), "hash":hash(&zip), "extract_dir":"release"}),
    );
    let mut installer = installer(CacheMode::Use);
    let progress = Arc::new(std::sync::Mutex::new(Vec::new()));
    let phases = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed_phases = Arc::clone(&phases);
    let phase_progress = Arc::clone(&progress);
    installer.set_phase_observer(Some(Arc::new(move |phase| {
        if phase == dokan_core::InstallPhase::Installing {
            let events = phase_progress.lock().unwrap();
            if let Some((_, state)) = events.last() {
                assert_eq!(*state, dokan_core::DownloadState::Complete);
            }
        }
        observed_phases.lock().unwrap().push(phase);
    })));
    let download_phases = Arc::clone(&phases);
    let observed = Arc::clone(&progress);
    installer.set_download_observer(Some(Arc::new(move |event| {
        assert_eq!(
            download_phases.lock().unwrap().last(),
            Some(&dokan_core::InstallPhase::Fetching)
        );
        observed
            .lock()
            .unwrap()
            .push((event.package.map(str::to_owned), event.state));
    })));
    let results = installer
        .install(&root, vec![source.clone()], &CancellationToken::new())
        .await
        .unwrap();
    let installed = results[0].result.as_ref().unwrap();
    assert_eq!(
        *phases.lock().unwrap(),
        [
            dokan_core::InstallPhase::Preparing,
            dokan_core::InstallPhase::Fetching,
            dokan_core::InstallPhase::Installing
        ]
    );
    phases.lock().unwrap().clear();
    {
        let mut events = progress.lock().unwrap();
        assert!(
            events
                .iter()
                .all(|(name, _)| name.as_deref() == Some("portable"))
        );
        assert_eq!(
            events.first().unwrap().1,
            dokan_core::DownloadState::Started
        );
        assert_eq!(
            events.last().unwrap().1,
            dokan_core::DownloadState::Complete
        );
        events.clear();
    }
    assert_eq!(
        fs::read(installed.prefix.join("tool.exe")).unwrap(),
        b"inert portable payload"
    );
    assert!(installed.record.unverified_artifacts.is_empty());
    assert_eq!(root.list().unwrap().len(), 1);
    let first_generation = installed.record.generation.clone();
    let old_prefix = installed.prefix.clone();
    root.uninstall("portable").unwrap();
    assert!(!old_prefix.exists());
    assert!(root.list().unwrap().is_empty());
    server.task.abort();
    tokio::task::yield_now().await;
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert!(
        progress.lock().unwrap().is_empty(),
        "cache reuse must not start a transfer display"
    );
    assert_eq!(
        *phases.lock().unwrap(),
        [
            dokan_core::InstallPhase::Preparing,
            dokan_core::InstallPhase::Fetching,
            dokan_core::InstallPhase::Installing
        ]
    );
    assert_ne!(result.record.generation, first_generation);
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        root.find("portable").unwrap().unwrap().prefix,
        result.prefix
    );
    root.uninstall("portable").unwrap();
}

#[tokio::test]
async fn a_failed_artifact_blocks_its_package_but_independent_packages_and_cache_work_survive() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let bad = manifest(
        fixtures.path(),
        "blocked",
        json!({"version":"1","url":[server.url("/first.txt"),server.url("/bad.txt")],"hash":[hash(b"abc"),hash(b"abc")]}),
    );
    let good = manifest(
        fixtures.path(),
        "independent",
        json!({"version":"1","url":server.url("/other.txt"),"hash":hash(b"xyz")}),
    );
    let results = installer(CacheMode::Use)
        .install(&root, vec![bad, good], &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        results[0].result,
        Err(InstallError::Download { artifact: 1, .. })
    ));
    assert!(results[1].result.is_ok());
    assert!(root.find("blocked").unwrap().is_none());
    assert!(root.find("independent").unwrap().is_some());
    assert!(
        root_dir
            .path()
            .join(format!("cache/artifacts/sha256-{}", hash(b"abc")))
            .exists()
    );
    assert_eq!(server.requests.load(Ordering::SeqCst), 3);
}

#[tokio::test]
/// Reject unsupported fields before transfer and retain the precise field names.
async fn unsupported_required_behavior_and_extensions_fail_before_requests() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let requirements = [
        (json!({"depends":"dependency"}), Some("depends")),
        (json!({"bin":"tool.exe"}), None),
        (
            json!({"custom_required_action":true}),
            Some("custom_required_action"),
        ),
    ];
    let mut paths = Vec::new();
    for (index, (requirement, _)) in requirements.iter().enumerate() {
        let mut doc = json!({"version":"1","url":server.url("/tool.exe")});
        doc.as_object_mut()
            .unwrap()
            .extend(requirement.as_object().unwrap().clone());
        paths.push(manifest(
            fixtures.path(),
            &format!("unsupported-{index}"),
            doc,
        ));
    }
    let results = installer(CacheMode::Use)
        .install(&root, paths, &CancellationToken::new())
        .await
        .unwrap();
    for (result, (_, field)) in results.into_iter().zip(requirements) {
        if let Some(field) = field {
            assert!(
                matches!(result.result, Err(InstallError::UnsupportedFeatures { fields }) if fields == [field])
            );
        } else {
            assert!(matches!(
                result.result,
                Err(InstallError::Unsupported { .. })
            ));
        }
    }
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
    assert!(root.list().unwrap().is_empty());
}

/// Combine actual recipe blockers while honoring selected-architecture property fallback.
#[tokio::test]
async fn unsupported_features_follow_effective_fields_without_other_architecture_requirements() {
    let server = Server::start(Vec::new()).await;
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&fixture.path().join("state")).unwrap();
    let path = manifest(
        fixture.path(),
        "bat",
        json!({
            "version":"1", "url":server.url("/tool.exe"), "bin":"bat.exe",
            "post_install":"throw 'private-hook'", "shortcuts":[["tool.exe", "Tool"]], "persist":["config", "themes"],
            "env_set":{"BAT_CONFIG_DIR":"$dir"}, "innosetup":true,
            "architecture":{
                "64bit":{"innosetup":false, "env_set":{}},
                "32bit":{"post_install":"throw 'unselected'", "installer":{"script":"throw 'unselected'"}}
            }
        }),
    );
    let results = installer(CacheMode::Use)
        .install(&root, vec![path], &CancellationToken::new())
        .await
        .unwrap();
    let error = results.into_iter().next().unwrap().result.unwrap_err();
    assert_eq!(error.to_string(), "unsupported features: shortcuts");
    assert!(
        matches!(error, InstallError::UnsupportedFeatures { fields } if fields == ["shortcuts"])
    );
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
    assert!(root.list().unwrap().is_empty());
}

#[tokio::test]
async fn cache_bypass_and_skipped_verification_preserve_provenance_without_cache_setup() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "skipped",
        json!({"version":"1","url":server.url("/app.txt"),"hash":"invalid-but-explicitly-skipped"}),
    );
    let mut options = InstallOptions::new(Architecture::X64);
    options.cache = CacheMode::Bypass;
    options.verification = VerificationPolicy::Skip;
    options.downloads.proxy = ProxyPolicy::Disabled;
    let mut installer = PortableInstaller::new(options).unwrap();
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        result.record.unverified_artifacts,
        [(0, UnverifiedReason::ExplicitSkip)]
    );
    assert_eq!(
        root.find("skipped")
            .unwrap()
            .unwrap()
            .record
            .unverified_artifacts,
        result.record.unverified_artifacts
    );
    assert!(!root_dir.path().join("cache/artifacts").exists());
}

#[tokio::test]
async fn duplicates_already_installed_and_malformed_sources_are_local_failures() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "good",
        json!({"version":"1","url":server.url("/a.txt")}),
    );
    let bad = fixtures.path().join("malformed.json");
    fs::write(&bad, b"{").unwrap();
    let mut installer = installer(CacheMode::Bypass);
    let results = installer
        .install(
            &root,
            vec![bad, source.clone(), source.clone()],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(results[0].result, Err(InstallError::Manifest(_))));
    assert!(results[1].result.is_ok());
    assert!(matches!(
        results[2].result,
        Err(InstallError::Duplicate { .. })
    ));
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        result[0].result,
        Err(InstallError::State(StateError::AlreadyInstalled { .. }))
    ));
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancellation_and_bad_zip_leave_no_installed_or_staged_package() {
    let server = Server::start(b"not a zip".to_vec()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "badzip",
        json!({"version":"1","url":server.url("/app.zip")}),
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    let mut installer = installer(CacheMode::Bypass);
    let result = installer
        .install(&root, vec![source.clone()], &cancel)
        .await
        .unwrap();
    assert!(matches!(result[0].result, Err(InstallError::Cancelled)));
    assert_eq!(server.requests.load(Ordering::SeqCst), 0);
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(result[0].result, Err(InstallError::Stage(_))));
    assert!(root.list().unwrap().is_empty());
    assert_eq!(
        fs::read_dir(root_dir.path().join("temp/install"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        fs::read_dir(root_dir.path().join("state/install/transactions"))
            .unwrap()
            .count(),
        0
    );
}

#[tokio::test]
async fn cache_corruption_refetches_and_publication_failure_does_not_discard_a_valid_download() {
    let server = Server::start(Vec::new()).await;
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let source = manifest(
        fixtures.path(),
        "good",
        json!({"version":"1","url":server.url("/a.txt"),"hash":hash(b"abc")}),
    );
    let mut installer = installer(CacheMode::Use);
    installer
        .install(&root, vec![source.clone()], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    root.uninstall("good").unwrap();
    let entry = root_dir
        .path()
        .join(format!("cache/artifacts/sha256-{}", hash(b"abc")));
    fs::write(&entry, b"corrupt").unwrap();
    let result = installer
        .install(&root, vec![source.clone()], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert!(!result.notices.is_empty());
    assert_eq!(fs::read(&entry).unwrap(), b"abc");
    root.uninstall("good").unwrap();
    fs::remove_file(&entry).unwrap();
    fs::create_dir(&entry).unwrap();
    let result = installer
        .install(&root, vec![source], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert_eq!(fs::read(result.prefix.join("a.txt")).unwrap(), b"abc");
    assert!(!result.notices.is_empty());
    assert!(entry.is_dir());
}

#[tokio::test]
async fn activation_waits_for_the_entire_download_phase() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (server_gate, server_started) = (Arc::clone(&gate), Arc::clone(&started));
    let app = axum::Router::new().fallback(move |request: axum::extract::Request| {
        let (gate, started) = (Arc::clone(&server_gate), Arc::clone(&server_started));
        async move {
            if request.uri().path() == "/hold.txt" {
                started.notify_one();
                gate.acquire().await.unwrap().forget();
            }
            b"abc"
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixtures = tempfile::tempdir().unwrap();
    let root_dir = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(root_dir.path()).unwrap();
    let first = manifest(
        fixtures.path(),
        "fast",
        json!({"version":"1","url":format!("{url}/fast.txt")}),
    );
    let second = manifest(
        fixtures.path(),
        "slow",
        json!({"version":"1","url":format!("{url}/hold.txt")}),
    );
    let mut installer = installer(CacheMode::Bypass);
    let cancel = CancellationToken::new();
    let install = installer.install(&root, vec![first, second], &cancel);
    let observe = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), started.notified())
            .await
            .unwrap();
        assert!(root.list().unwrap().is_empty());
        gate.add_permits(1);
    };
    let (result, ()) = tokio::join!(install, observe);
    assert!(result.unwrap().iter().all(|result| result.result.is_ok()));
    assert_eq!(root.list().unwrap().len(), 2);
    server.abort();
}

/// Find supported engines on PATH without consulting a live Scoop installation.
#[cfg(windows)]
fn powershell_engines() -> Vec<PathBuf> {
    let path = std::env::var_os("PATH").unwrap();
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .into_iter()
        .filter_map(|name| {
            std::env::split_paths(&path)
                .map(|p| p.join(name))
                .find(|p| p.is_absolute() && p.is_file())
        })
        .collect();
    assert!(!engines.is_empty(), "PowerShell must be present on PATH");
    engines
}

/// Use a private HKCU test key so installation tests never modify user environment variables.
#[cfg(windows)]
struct RegistryFixture {
    key: String,
}
#[cfg(windows)]
impl RegistryFixture {
    /// Derive a unique registry namespace from this test fixture.
    fn new(directory: &Path) -> Self {
        Self {
            key: format!(
                r"Software\dokan\Tests\{}",
                directory.file_name().unwrap().to_string_lossy()
            ),
        }
    }
    /// Open only the private registry key owned by the fixture.
    fn open(&self) -> winreg::RegKey {
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .create_subkey(&self.key)
            .unwrap()
            .0
    }
    /// Supply the private key explicitly to the engine.
    fn target(&self) -> dokan_core::EnvironmentTarget {
        dokan_core::EnvironmentTarget::at_key(self.key.clone()).unwrap()
    }
}
#[cfg(windows)]
impl Drop for RegistryFixture {
    /// Delete only the private test subtree when the fixture ends.
    fn drop(&mut self) {
        let _ =
            winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).delete_subkey_all(&self.key);
    }
}

/// Configure bounded hook execution with only caller-supplied environment and registry scope.
#[cfg(windows)]
fn hook_options(engine: &Path, registry: &RegistryFixture) -> InstallOptions {
    let mut options = InstallOptions::new(Architecture::X64);
    options.powershell = Some(engine.to_owned());
    options.environment = std::env::vars_os().collect();
    options.environment_target = Some(registry.target());
    options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
    options.downloads.proxy = ProxyPolicy::Disabled;
    options.process_limits.timeout = std::time::Duration::from_secs(30);
    options
}

/// Resolve a registered bucket's manifest directory and checkout assets through real lifecycle hooks.
#[cfg(windows)]
#[tokio::test]
async fn find_bucket_directory_runs_in_install_and_uninstall_hooks() {
    use dokan_core::{BucketSource, BucketStore, InstallRecipe, LoadedManifest};

    let archive = zip();
    let server = Server::start(archive.clone()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let checkout = fixture.path().join("checkout");
        let manifests = checkout.join("bucket");
        fs::create_dir_all(&manifests).unwrap();
        fs::create_dir_all(checkout.join("scripts")).unwrap();
        fs::write(checkout.join("scripts/asset.txt"), "checkout-asset").unwrap();
        BucketStore::new(root.path())
            .add(
                "test-bucket",
                BucketSource::Local {
                    path: checkout.clone(),
                },
            )
            .unwrap();

        let verify_hook = |checkout_phase: &str| {
            format!(
                "$manifest_root = Find-BucketDirectory -Name $bucket; \
                 $manifest_asset = Get-Content -LiteralPath (Join-Path $manifest_root 'fixture.json') -Raw | ConvertFrom-Json; \
                 $checkout_root = Find-BucketDirectory -Root -Name $bucket; \
                 $checkout_asset = Get-Content -LiteralPath (Join-Path $checkout_root 'scripts/asset.txt') -Raw; \
                 if ($manifest_asset.version -ne '1' -or $checkout_asset.Trim() -ne 'checkout-asset') {{ throw \"bucket assets unavailable during {checkout_phase}: bucket=$bucket manifest=$manifest_root root=$checkout_root\" }}"
            )
        };
        let document = json!({
            "version": "1",
            "url": server.url("/app.zip"),
            "hash": hash(&archive),
            "pre_install": verify_hook("install"),
            "pre_uninstall": verify_hook("uninstall")
        });
        let recipe_path = manifests.join("fixture.json");
        fs::write(&recipe_path, serde_json::to_vec(&document).unwrap()).unwrap();
        let recipe = InstallRecipe {
            path: recipe_path,
            manifest: LoadedManifest::from_slice(
                "fixture",
                &serde_json::to_vec(&document).unwrap(),
            )
            .unwrap(),
            bucket: Some("test-bucket".to_owned()),
        };
        let mut runner = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
        let installed = runner
            .install_recipes(&root, vec![recipe], &CancellationToken::new())
            .await
            .unwrap();
        assert!(installed[0].result.is_ok(), "{:?}", installed[0].result);
        runner
            .uninstall(&root, "fixture", false, &CancellationToken::new())
            .await
            .unwrap();
    }
}

/// Package a 7z archive inside the downloaded ZIP for lifecycle-hook coverage.
#[cfg(windows)]
fn nested_7zip_download() -> Vec<u8> {
    use std::io::{Cursor, Write};

    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};

    let mut seven_zip = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    seven_zip
        .push_archive_entry(
            ArchiveEntry::new_file("nested/tool.txt"),
            Some(Cursor::new(b"hook extracted payload".as_slice())),
        )
        .unwrap();
    let inner = seven_zip.finish().unwrap().into_inner();
    let mut outer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    outer
        .start_file("release/tool.exe", zip::write::SimpleFileOptions::default())
        .unwrap();
    outer.write_all(b"portable fixture").unwrap();
    outer
        .start_file("release/inner.7z", zip::write::SimpleFileOptions::default())
        .unwrap();
    outer.write_all(&inner).unwrap();
    outer.finish().unwrap().into_inner()
}

/// Exercise bat's actual pre-install recipe against fake APPDATA, a loopback archive and a private registry key.
#[cfg(windows)]
#[tokio::test]
async fn bat_hooks_persistence_and_environment_survive_uninstall_and_reinstall() {
    let zip = zip();
    let server = Server::start(zip.clone()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let key = registry.open();
        key.set_value("BAT_CONFIG_DIR", &"previous user setting")
            .unwrap();
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let appdata = fixture.path().join("appdata");
        fs::create_dir_all(appdata.join("bat/themes")).unwrap();
        fs::write(appdata.join("bat/config"), b"imported config").unwrap();
        fs::write(appdata.join("bat/themes/theme.txt"), b"theme").unwrap();
        let recipe = manifest(
            fixture.path(),
            "bat",
            json!({
                "version":"1", "url":server.url("/app.zip"), "hash":hash(&zip), "extract_dir":"release", "bin":[["tool.exe","bat"]],
                "pre_install":[
                    "if (!(Test-Path \"$persist_dir\\config\")) {",
                    "    Copy-Item -ErrorAction Ignore \"$env:APPDATA\\bat\\config\" \"$dir\\config\"",
                    "    New-Item -ErrorAction Ignore \"$dir\\config\" | Out-Null",
                    "}",
                    "'syntaxes', 'themes' | ForEach-Object {",
                    "    if (!(Test-Path \"$persist_dir\\$_\")) {",
                    "        Copy-Item -ErrorAction Ignore -Recurse \"$env:APPDATA\\bat\\$_\" \"$dir\\$_\"",
                    "    }",
                    "}",
                    "[IO.File]::WriteAllText(\"$dir\\stable.txt\", $dir)"
                ],
                "env_set":{"BAT_CONFIG_DIR":"$dir", "DOKAN_SCOPE_CHECK":"$(Test-Path $dir)", "DOKAN_SHIM_CHECK":"$(Test-Path (Join-Path $scoopdir 'shims\\bat.exe'))", "DOKAN_VERSION":"$version"},
                "persist":["config", "syntaxes", "themes"],
                "architecture":{"64bit":{"pre_install":[]}, "32bit":{"pre_install":"throw 'wrong architecture'", "env_set":{"WRONG":"bad"}}}
            }),
        );
        let mut options = hook_options(&engine, &registry);
        options
            .environment
            .push(("APPDATA".into(), appdata.into_os_string()));
        let launcher = fixture.path().join("launcher.exe");
        fs::write(&launcher, b"MZ inert launcher fixture").unwrap();
        options.shim_launcher = Some(launcher);
        let mut installer = PortableInstaller::new(options).unwrap();
        let installed = installer
            .install(&root, vec![recipe.clone()], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        assert_eq!(
            fs::read(installed.prefix.join("config")).unwrap(),
            b"imported config"
        );
        assert_eq!(
            fs::read(installed.prefix.join("themes/theme.txt")).unwrap(),
            b"theme"
        );
        assert!(root.persist().join("bat/syntaxes").is_dir());
        assert_eq!(
            PathBuf::from(fs::read_to_string(installed.prefix.join("stable.txt")).unwrap())
                .canonicalize()
                .unwrap(),
            installed.payload
        );
        let env_path: String = key.get_value("BAT_CONFIG_DIR").unwrap();
        assert_eq!(
            PathBuf::from(env_path).canonicalize().unwrap(),
            installed.payload
        );
        assert_eq!(
            key.get_value::<String, _>("DOKAN_SCOPE_CHECK").unwrap(),
            "True"
        );
        assert_eq!(key.get_value::<String, _>("DOKAN_VERSION").unwrap(), "1");
        assert_eq!(
            key.get_value::<String, _>("DOKAN_SHIM_CHECK").unwrap(),
            "True"
        );
        assert_eq!(installed.record.persistence.len(), 3);
        assert!(installed.script_output.is_some());
        assert!(!root.path().join(".dokan-root").exists());
        fs::write(installed.prefix.join("config"), b"edited by user").unwrap();
        root.uninstall("bat").unwrap();
        assert_eq!(
            fs::read(root.persist().join("bat/config")).unwrap(),
            b"edited by user"
        );
        assert_eq!(
            key.get_value::<String, _>("BAT_CONFIG_DIR").unwrap(),
            "previous user setting"
        );
        assert!(key.get_raw_value("DOKAN_VERSION").is_err());
        let installed = installer
            .install(&root, vec![recipe], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        assert_eq!(
            fs::read(installed.prefix.join("config")).unwrap(),
            b"edited by user"
        );
        key.set_value("BAT_CONFIG_DIR", &"edited outside Dokan")
            .unwrap();
        root.uninstall_with_purge("bat", true).unwrap();
        assert!(!root.persist().join("bat").exists());
        assert_eq!(
            key.get_value::<String, _>("BAT_CONFIG_DIR").unwrap(),
            "edited outside Dokan"
        );
    }
}

/// Failed and invalid mutated hooks must not publish commands, environment values or persisted defaults.
#[cfg(windows)]
#[tokio::test]
async fn failed_or_invalid_pre_install_never_publishes_native_integration() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        for script in [
            "throw 'fixture failure'",
            "$manifest.version = 'changed'",
            "$manifest | Add-Member cookie ([pscustomobject]@{token='changed'})",
            "$manifest | Add-Member installer ([pscustomobject]@{file='setup.exe'})",
            "$manifest.persist = '..\\escape'",
        ] {
            let fixture = tempfile::tempdir().unwrap();
            let registry = RegistryFixture::new(fixture.path());
            let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
            let recipe = manifest(
                fixture.path(),
                "broken",
                json!({"version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"), "pre_install":script, "persist":"data", "env_set":{"DOKAN_FIXTURE":"value"}}),
            );
            let mut installer = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
            let result = installer
                .install(&root, vec![recipe], &CancellationToken::new())
                .await
                .unwrap()
                .pop()
                .unwrap()
                .result;
            assert!(result.is_err(), "{script}: {result:?}");
            match script {
                s if s.starts_with("throw") => assert!(
                    matches!(&result, Err(InstallError::PowerShell(e)) if matches!(e.failure, dokan_core::SessionFailure::Script(_)))
                ),
                s if s.contains("version") || s.contains("cookie") => {
                    assert!(matches!(result, Err(InstallError::InputState(_))))
                }
                s if s.contains("installer") => {
                    assert!(matches!(result, Err(InstallError::PowerShell(_))))
                }
                _ => assert!(matches!(
                    result,
                    Err(InstallError::State(StateError::Invalid { .. }))
                )),
            }

            assert!(root.list().unwrap().is_empty());
            assert!(!root.persist().join("broken/data").exists());
            assert!(registry.open().get_raw_value("DOKAN_FIXTURE").is_err());
            assert!(!root.path().join("state/install/journal.json").exists());
        }
    }
}

/// Persistence-only recipes need no shell and must retain packaged defaults when saved data already exists.
#[tokio::test]
async fn persistence_uses_saved_targets_and_keeps_original_defaults_without_powershell() {
    let server = Server::start(Vec::new()).await;
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    fs::create_dir(root.persist().join("data")).unwrap();
    fs::write(root.persist().join("data/renamed.txt"), b"saved").unwrap();
    let recipe = manifest(
        fixture.path(),
        "data",
        json!({"version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"), "persist":[["a.txt","renamed.txt"], "empty"]}),
    );
    let installed = installer(CacheMode::Bypass)
        .install(&root, vec![recipe], &CancellationToken::new())
        .await
        .unwrap()
        .pop()
        .unwrap()
        .result
        .unwrap();
    assert_eq!(fs::read(installed.prefix.join("a.txt")).unwrap(), b"saved");
    assert_eq!(
        fs::read(installed.prefix.join("a.txt.original")).unwrap(),
        b"abc"
    );
    fs::write(installed.prefix.join("a.txt"), b"new saved").unwrap();
    root.uninstall("data").unwrap();
    assert_eq!(
        fs::read(root.persist().join("data/renamed.txt")).unwrap(),
        b"new saved"
    );
}

/// Cancel a hook after its explicit loopback signal and await process cleanup before removing its generation.
#[cfg(windows)]
#[tokio::test]
async fn cancellation_of_pre_install_leaves_saved_data_and_registry_untouched() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let recipe = manifest(
            fixture.path(),
            "cancelled",
            json!({
                "version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"),
                "pre_install":format!("$client = New-Object Net.Sockets.TcpClient('127.0.0.1', {port})\n$client.GetStream().WriteByte(1)\nwhile ($true) {{ Start-Sleep -Seconds 1 }}"),
                "persist":"config", "env_set":{"DOKAN_FIXTURE":"must not publish"}
            }),
        );
        let cancel = CancellationToken::new();
        let mut installer = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
        let install = installer.install(&root, vec![recipe], &cancel);
        let observe = async {
            tokio::time::timeout(std::time::Duration::from_secs(15), listener.accept())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(root.list(), Err(StateError::Busy)));
            cancel.cancel();
        };
        let (result, ()) = tokio::join!(install, observe);
        let error = result.unwrap().pop().unwrap().result.unwrap_err();
        assert!(
            matches!(error, InstallError::PowerShell(e) if matches!(e.failure, dokan_core::SessionFailure::Cancelled))
        );
        assert!(root.list().unwrap().is_empty());
        assert!(!root.persist().join("cancelled").exists());
        assert!(registry.open().get_raw_value("DOKAN_FIXTURE").is_err());
    }
}

/// Environment expansion errors remove current and commands published for that phase.
#[cfg(windows)]
#[tokio::test]
async fn environment_expansion_failure_removes_provisional_commands_without_replaying_pre_install()
{
    let zip = zip();
    let server = Server::start(zip.clone()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let recipe = manifest(
            fixture.path(),
            "badenv",
            json!({"version":"1", "url":server.url("/app.zip"), "hash":hash(&zip), "extract_dir":"release", "bin":[["tool.exe","transient"]], "env_set":{"DOKAN_FAILURE":"$(throw 'environment failure')"}}),
        );
        let launcher = fixture.path().join("launcher.exe");
        fs::write(&launcher, b"MZ inert fixture").unwrap();
        let mut options = hook_options(&engine, &registry);
        options.shim_launcher = Some(launcher);
        let error = PortableInstaller::new(options)
            .unwrap()
            .install(&root, vec![recipe], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap_err();
        assert!(
            matches!(error, InstallError::PowerShell(e) if matches!(e.failure, dokan_core::SessionFailure::Script(_)))
        );
        assert!(!root.shims().join("transient.exe").exists());
        assert!(!root.shims().join("transient.shim").exists());
        assert!(root.list().unwrap().is_empty());
        assert!(registry.open().get_raw_value("DOKAN_FAILURE").is_err());
    }
}

/// An empty architecture hook must retain Scoop's fallback even without other integration requirements.
#[cfg(windows)]
#[tokio::test]
async fn empty_architecture_pre_install_executes_root_fallback_without_other_integrations() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let recipe = manifest(
            fixture.path(),
            "fallback",
            json!({"version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"), "pre_install":"[IO.File]::WriteAllText(\"$dir\\hook.txt\", 'root fallback')", "architecture":{"64bit":{"pre_install":[]}}}),
        );
        let installed = PortableInstaller::new(hook_options(&engine, &registry))
            .unwrap()
            .install(&root, vec![recipe], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        assert_eq!(
            fs::read(installed.prefix.join("hook.txt")).unwrap(),
            b"root fallback"
        );
        assert!(installed.record.environment.is_empty());
        root.uninstall("fallback").unwrap();
    }
}

/// Persist hook mutations in one installed manifest while preserving the source recipe and checksum validation.
#[cfg(windows)]
#[tokio::test]
async fn lifecycle_keeps_one_installed_manifest_with_validated_hook_changes() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let key = registry.open();
        key.set_raw_value(
            "DOKAN_RAW",
            &winreg::RegValue {
                bytes: r"%DOKAN_RAW_REFERENCE%\bin"
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<_>>()
                    .into(),
                vtype: winreg::enums::REG_EXPAND_SZ,
            },
        )
        .unwrap();
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let recipe = manifest(
            fixture.path(),
            "single",
            json!({
                "version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"),
                "pre_install":[
                    "try { Get-EnvVar -Name 'DOKAN_RAW' -Global | Out-Null; $DokanGlobalRejected = $false } catch { $DokanGlobalRejected = $true }",
                    "[IO.File]::WriteAllText(\"$dir\\env-result.json\", (ConvertTo-Json -InputObject @((Get-EnvVar -Name 'DOKAN_RAW'), (Get-EnvVar -Name 'DOKAN_MISSING'), [bool] $DokanGlobalRejected) -Compress))",
                    "$manifest | Add-Member -NotePropertyName persist -NotePropertyValue 'config'",
                    "[IO.File]::WriteAllText(\"$dir\\config\", 'hook-created config')"
                ]
            }),
        );
        let source_bytes = fs::read(&recipe).unwrap();
        let installed = PortableInstaller::new(hook_options(&engine, &registry))
            .unwrap()
            .install(&root, vec![recipe.clone()], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        let generation = installed.payload.parent().unwrap();
        let bytes = fs::read(generation.join("manifest.json")).unwrap();
        let document: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(document["persist"], "config");
        let env_result: Value =
            serde_json::from_slice(&fs::read(installed.prefix.join("env-result.json")).unwrap())
                .unwrap();
        assert_eq!(env_result[0], r"%DOKAN_RAW_REFERENCE%\bin");
        assert!(env_result[1].is_null());
        assert_eq!(env_result[2], true);
        assert_eq!(fs::read(&recipe).unwrap(), source_bytes);
        assert_eq!(
            fs::read(installed.prefix.join("config")).unwrap(),
            b"hook-created config"
        );
        let mut json_files: Vec<_> = fs::read_dir(generation)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| Path::new(name).extension().is_some_and(|ext| ext == "json"))
            .collect();
        json_files.sort();
        assert_eq!(json_files, ["install.json", "manifest.json"]);
        assert_eq!(installed.record.manifest_sha256, hash(&bytes));
        let record: Value =
            serde_json::from_slice(&fs::read(generation.join("install.json")).unwrap()).unwrap();
        assert!(record.get("effective_manifest_sha256").is_none());
        fs::write(
            generation.join("manifest.json"),
            br#"{"version":"tampered"}"#,
        )
        .unwrap();
        assert!(matches!(
            root.find("single"),
            Err(StateError::Invalid { .. })
        ));
        fs::write(generation.join("manifest.json"), bytes).unwrap();
        root.uninstall_with_purge("single", true).unwrap();
        assert!(!root.persist().join("single").exists());
    }
}

/// Merge Scoop-shaped persistence requests without flattening mappings and reject foreign roots.
#[cfg(windows)]
#[tokio::test]
async fn persist_data_uses_scoped_recipe_mappings_on_both_engines() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let write_recipe = |version: &str| {
            manifest(
                fixture.path(),
                "dynamic-persist",
                json!({
                    "version":version, "url":server.url("/a.txt"), "hash":hash(b"abc"),
                    "persist":"existing",
                    "pre_uninstall":[
                        "if (!(Test-Path (Join-Path $dir 'source'))) { throw 'persist link missing before removal' }; unlink_persist_data @{ persist = @(@('source', 'saved-target'), 'directory') } $dir"
                    ],
                    "uninstaller":{
                        "script":"if (!(Test-Path (Join-Path $dir 'source'))) { throw 'persist link missing in uninstaller' }; unlink_persist_data -Manifest @{ persist = @(@('source', 'saved-target'), 'directory') } -Dir $dir"
                    },
                    "post_uninstall":[
                        "if ($cmd -eq 'uninstall' -and (Test-Path (Join-Path $dir 'source'))) { throw 'persist link remains after removal' }",
                        "unlink_persist_data @{ persist = @(@('source', 'saved-target'), 'directory') } $dir"
                    ],
                    "pre_install":[
                        "[IO.File]::WriteAllText((Join-Path $dir 'existing'), 'existing-data')",
                        "[IO.File]::WriteAllText((Join-Path $dir 'source'), 'saved-data')",
                        "persist_permission $manifest $false; persist_permission -Manifest $manifest -Global:$false",
                        "$DokanPersistEntries = [Collections.Generic.List[object]]::new(); $DokanPersistEntries.Add([string[]]@('source', 'saved-target')); $DokanPersistEntries.Add('directory'); $DokanPersistInput = [pscustomobject]@{ persist = $DokanPersistEntries.ToArray() }; New-Item -ItemType Directory -Path (Join-Path $dir 'directory') | Out-Null; persist_data -Manifest $DokanPersistInput -Original_Dir $original_dir -Persist_Dir $persist_dir"
                    ]
                }),
            )
        };
        let recipe = write_recipe("1");
        let installed = PortableInstaller::new(hook_options(&engine, &registry))
            .unwrap()
            .install(&root, vec![recipe], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        assert_eq!(installed.record.persistence.len(), 3);
        assert!(root.persist().join("dynamic-persist/directory").is_dir());
        assert_eq!(
            fs::read(installed.prefix.join("source")).unwrap(),
            b"saved-data"
        );
        fs::write(installed.prefix.join("source"), b"user-edit").unwrap();
        write_recipe("2");
        let mut runner = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
        let report = runner
            .update_requests(
                &root,
                dokan_core::LocalRepository::new(),
                vec![dokan_core::UpdateRequest::All],
                dokan_core::UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 0, "{report:?}");
        let updated = root.find("dynamic-persist").unwrap().unwrap();
        assert_eq!(updated.record.version, "2");
        assert_eq!(updated.record.persistence.len(), 3);
        assert_eq!(
            fs::read(updated.prefix.join("source")).unwrap(),
            b"user-edit"
        );
        runner
            .uninstall(&root, "dynamic-persist", false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            fs::read(root.persist().join("dynamic-persist/saved-target")).unwrap(),
            b"user-edit"
        );

        let wrong_root_recipe = manifest(
            fixture.path(),
            "wrong-persist-root",
            json!({
                "version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"),
                "pre_install":[
                    "persist_data @{ persist = 'data' } (Join-Path $original_dir 'foreign') $persist_dir"
                ]
            }),
        );
        let failure = PortableInstaller::new(hook_options(&engine, &registry))
            .unwrap()
            .install(&root, vec![wrong_root_recipe], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result;
        assert!(failure.is_err());

        let global_permission_recipe = manifest(
            fixture.path(),
            "global-persist-permission",
            json!({
                "version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"),
                "pre_install":[
                    "persist_permission -Manifest $manifest -Global:$true"
                ]
            }),
        );
        let failure = PortableInstaller::new(hook_options(&engine, &registry))
            .unwrap()
            .install(
                &root,
                vec![global_permission_recipe],
                &CancellationToken::new(),
            )
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result;
        assert!(
            format!("{:?}", failure.unwrap_err())
                .contains("persist_permission -Global is not supported during a user installation")
        );
    }
}

/// Own post-install writes across replacement and restore the original raw value on removal.
#[cfg(windows)]
#[tokio::test]
async fn hook_environment_writes_are_visible_locally_and_owned_by_the_lifecycle() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let key = registry.open();
        key.set_value("DOKAN_HOOK_OWNED", &"before").unwrap();
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let write_recipe = |version: &str, script: &str| {
            manifest(
                fixture.path(),
                "hook-env",
                json!({
                    "version": version,
                    "url": server.url("/app.txt"),
                    "hash": hash(b"abc"),
                    "post_install": script,
                }),
            )
        };
        let recipe = write_recipe(
            "1",
            "Set-EnvVar -Name DOKAN_HOOK_OWNED -Value 'superseded'\n\
             Set-EnvVar -Name dokan_hook_owned -Value '%DOKAN_RAW%\\initial'\n\
             if ((Get-EnvVar dokan_hook_owned) -cne '%DOKAN_RAW%\\initial') { throw 'queued value not visible' }",
        );
        let mut runner = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
        let cancel = CancellationToken::new();
        let installed = runner.install(&root, vec![recipe], &cancel).await.unwrap();
        installed[0].result.as_ref().unwrap();
        assert_eq!(
            key.get_value::<String, _>("DOKAN_HOOK_OWNED").unwrap(),
            r"%DOKAN_RAW%\initial"
        );

        for fail in [true, false] {
            write_recipe(
                "2",
                if fail {
                    "Set-EnvVar -Name DOKAN_HOOK_OWNED -Value 'discard'\nthrow 'update hook failed'"
                } else {
                    "Set-EnvVar -Name DOKAN_HOOK_OWNED -Value 'replacement'"
                },
            );
            let report = runner
                .update_requests(
                    &root,
                    dokan_core::LocalRepository::new(),
                    vec![dokan_core::UpdateRequest::All],
                    dokan_core::UpdateOptions::default(),
                    &cancel,
                )
                .await
                .unwrap();
            assert_eq!(report.failed_requests(), usize::from(fail), "{report:?}");
            let active = root.find("hook-env").unwrap().unwrap();
            assert_eq!(active.record.version, if fail { "1" } else { "2" });
            assert_eq!(
                key.get_value::<String, _>("DOKAN_HOOK_OWNED").unwrap(),
                if fail {
                    r"%DOKAN_RAW%\initial"
                } else {
                    "replacement"
                }
            );
        }
        root.uninstall("hook-env").unwrap();
        assert_eq!(
            key.get_value::<String, _>("DOKAN_HOOK_OWNED").unwrap(),
            "before"
        );
    }
}

/// Retain generation-owned shims requested by a post-install script.
#[cfg(windows)]
#[tokio::test]
async fn post_install_shim_is_owned_across_update_and_uninstall() {
    let artifact = zip_files(&[("tool.exe", &pe_header_fixture(2))]);
    let server = Server::start(artifact.clone()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let launcher = fixture.path().join("launcher.exe");
        fs::write(&launcher, pe_header_fixture(3)).unwrap();
        let mut options = hook_options(&engine, &registry);
        options.shim_launcher = Some(launcher);
        let mut runner = PortableInstaller::new(options).unwrap();
        let write_recipe = |version: &str, script: &str| {
            manifest(
                fixture.path(),
                "hook-shim",
                json!({
                    "version": version,
                    "url": server.url("/app.zip"),
                    "hash": hash(&artifact),
                    "post_install": script,
                    "pre_uninstall": "if (!(Test-Path (Join-Path (shimdir $false) 'recipe-tool.exe'))) { throw 'owned shim removed before pre_uninstall' }\n\
                                     rm_shim 'recipe-tool' (shimdir $false) 'hook-shim'",
                    "post_uninstall": "if ($cmd -eq 'uninstall' -and (Test-Path (Join-Path (shimdir $false) 'recipe-tool.exe'))) { throw 'owned shim remains after native uninstall' }\n\
                                      rm_shim 'recipe-tool' (shimdir $false)",
                }),
            )
        };
        let recipe = write_recipe(
            "1",
            r#"shim "$original_dir\tool.exe" $global 'recipe-tool' '--fixed "two words" $literal'"#,
        );
        let cancel = CancellationToken::new();
        let installed = runner.install(&root, vec![recipe], &cancel).await.unwrap();
        let first = installed[0].result.as_ref().unwrap();
        assert_eq!(first.record.shims[0].name, "recipe-tool");
        assert_eq!(
            first.record.shims[0].arguments.as_deref(),
            Some(r#"--fixed "two words" $literal"#)
        );
        assert_eq!(
            fs::read(root.shims().join("recipe-tool.exe")).unwrap(),
            pe_header_fixture(2)
        );
        let original_config = fs::read(root.shims().join("recipe-tool.shim")).unwrap();
        assert_eq!(
            original_config,
            dokan_shim::encode_config(
                dunce::simplified(&first.payload.join("tool.exe")),
                first.record.shims[0].arguments.as_deref(),
                None,
            )
            .unwrap()
        );

        for fail in [true, false] {
            write_recipe(
                "2",
                if fail {
                    r#"shim "$original_dir\tool.exe" $global 'recipe-tool' 'discard'
                       throw 'update hook failed'"#
                } else {
                    r#"shim "$dir\tool.exe" $global 'recipe-tool' '--replacement'"#
                },
            );
            let report = runner
                .update_requests(
                    &root,
                    dokan_core::LocalRepository::new(),
                    vec![dokan_core::UpdateRequest::All],
                    dokan_core::UpdateOptions::default(),
                    &cancel,
                )
                .await
                .unwrap();
            assert_eq!(report.failed_requests(), usize::from(fail), "{report:?}");
            let active = root.find("hook-shim").unwrap().unwrap();
            assert_eq!(active.record.version, if fail { "1" } else { "2" });
            assert_eq!(
                fs::read(root.shims().join("recipe-tool.shim")).unwrap() == original_config,
                fail
            );
        }
        let occupied = root.shims().join("occupied.exe");
        fs::write(&occupied, b"foreign command").unwrap();
        write_recipe("3", r#"shim "$original_dir\tool.exe" $global 'occupied'"#);
        let report = runner
            .update_requests(
                &root,
                dokan_core::LocalRepository::new(),
                vec![dokan_core::UpdateRequest::All],
                dokan_core::UpdateOptions::default(),
                &cancel,
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 1, "{report:?}");
        assert_eq!(root.find("hook-shim").unwrap().unwrap().record.version, "2");
        assert_eq!(fs::read(&occupied).unwrap(), b"foreign command");
        assert!(!root.shims().join("occupied.shim").exists());
        runner
            .uninstall(&root, "hook-shim", false, &cancel)
            .await
            .unwrap();
        assert!(!root.shims().join("recipe-tool.exe").exists());
        assert!(!root.shims().join("recipe-tool.shim").exists());
    }
}

/// Expand a nested 7z archive through the install lifecycle's bounded native helper.
#[cfg(windows)]
#[tokio::test]
async fn install_hook_expands_nested_7zip_archive_into_the_provisional_payload() {
    let bytes = nested_7zip_download();
    let server = Server::start(bytes.clone()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let recipe = manifest(
            fixture.path(),
            "nested-archive",
            json!({
                "version": "1",
                "url": server.url("/app.zip"),
                "hash": hash(&bytes),
                "extract_dir": "release",
                "pre_install": [
                    "Expand-7zipArchive (Join-Path $dir 'inner.7z') (Join-Path $dir 'expanded')"
                ]
            }),
        );
        let mut runner = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
        let outcomes = runner
            .install(&root, vec![recipe], &CancellationToken::new())
            .await
            .unwrap();
        let installed = outcomes[0].result.as_ref().unwrap();
        assert_eq!(
            fs::read(installed.payload.join("expanded/nested/tool.txt")).unwrap(),
            b"hook extracted payload"
        );
        assert!(installed.payload.join("inner.7z").is_file());

        manifest(
            fixture.path(),
            "nested-archive",
            json!({
                "version": "2",
                "url": server.url("/app.zip"),
                "hash": hash(&bytes),
                "extract_dir": "release",
                "pre_install": [
                    "[IO.File]::WriteAllText((Join-Path $dir 'inner.7z'), 'not an archive')",
                    "Expand-7zipArchive (Join-Path $dir 'inner.7z') (Join-Path $dir 'expanded')"
                ]
            }),
        );
        let report = runner
            .update_requests(
                &root,
                dokan_core::LocalRepository::new(),
                vec![dokan_core::UpdateRequest::All],
                dokan_core::UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(report.failed_requests(), 1, "{report:?}");
        let error = report.packages[0].outcome.error().unwrap();
        assert!(
            error.to_string().contains("7z decoding failed"),
            "{error:?}"
        );
        let active = root.find("nested-archive").unwrap().unwrap();
        assert_eq!(active.record, installed.record);
        assert_eq!(
            fs::read(active.payload.join("expanded/nested/tool.txt")).unwrap(),
            b"hook extracted payload"
        );
    }
}

/// Match Scoop's hook/native ordering while keeping scope and validated metadata across phases.
#[cfg(windows)]
#[tokio::test]
async fn all_hook_phases_observe_scoop_order_and_share_operation_sessions() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        registry
            .open()
            .set_value("DOKAN_PHASE_VALUE", &"before")
            .unwrap();
        let report = fixture.path().join("removed.txt");
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let recipe = manifest(
            fixture.path(),
            "phases",
            json!({
                "version":"1", "description":"original", "url":server.url("/data.txt"), "hash":hash(b"abc"),
                "pre_install":[
                    "ensure $persist_dir | Out-Null",
                    "[IO.File]::AppendAllText(\"$persist_dir/order.txt\", \"pre:$PID`n\")",
                    "[IO.File]::WriteAllText(\"$dir/config\", 'defaults')",
                    "$script:SharedValue = 'retained'",
                    "$manifest.description = 'pre'"
                ],
                "installer":{"script":[
                    "if ($script:SharedValue -ne 'retained') { throw 'lost pre-install scope' }",
                    "[IO.File]::AppendAllText(\"$persist_dir/order.txt\", \"installer:$PID`n\")",
                    "[IO.File]::WriteAllText(\"$dir/tool.exe\", 'MZ inert target')",
                    "$manifest.description += '|installer'"
                ]},
                "post_install":[
                    "if ($dir -notlike '*\\current') { throw 'post_install needs current' }",
                    "ensure (Join-Path $dir 'ensure-current') | Out-Null",
                    "if (!(Test-Path \"$scoopdir/shims/phases.exe\")) { throw 'missing shim' }",
                    "if ($env:DOKAN_PHASE_VALUE -ne $dir) { throw 'missing expanded environment' }",
                    "if (!(Test-Path \"$persist_dir/config\")) { throw 'persistence not ready' }",
                    "if ($script:SharedValue -ne 'retained') { throw 'lost installer scope' }",
                    "[IO.File]::WriteAllText(\"$dir/config\", 'changed in post')",
                    "[IO.File]::AppendAllText(\"$persist_dir/order.txt\", \"post:$PID`n\")",
                    "$manifest.description += '|post'"
                ],
                "pre_uninstall":[
                "if ($cmd -ne 'uninstall' -or $architecture -ne '64bit' -or $bucket -ne 'fixture') { throw 'wrong saved removal context' }",
                "if ($manifest.description -ne 'pre|installer|post') { throw 'wrong installed manifest' }",
                "if (!(Test-Path $dir) -or !(Test-Path \"$scoopdir/shims/phases.exe\")) { throw 'removed before pre_uninstall' }",
                "if ($env:DOKAN_PHASE_VALUE -notlike '*\\current') { throw 'missing uninstall environment' }",
                "$script:RemoveScope = 'retained'",
                "[IO.File]::AppendAllText(\"$persist_dir/order.txt\", \"pre-uninstall:$PID`n\")"
            ],
            "uninstaller":{"script":"throw 'unselected root uninstaller'"},
            "post_uninstall":[
                "if (Test-Path $dir) { throw 'payload remains during post_uninstall' }",
                "if (Test-Path \"$scoopdir/shims/phases.exe\") { throw 'shim remains during post_uninstall' }",
                "if (!(Test-Path \"$persist_dir/config\")) { throw 'purged before post_uninstall' }",
                "if ($env:DOKAN_PHASE_VALUE -ne 'before') { throw 'environment not restored before post_uninstall' }",
                "if ($script:RemoveScope -ne 'retained') { throw 'lost uninstall scope' }",
                "[IO.File]::AppendAllText(\"$persist_dir/order.txt\", \"post-uninstall:$PID`n\")",
                "[IO.File]::WriteAllText($env:DOKAN_REPORT, [IO.File]::ReadAllText(\"$persist_dir/order.txt\"))"
            ],
            "bin":[["tool.exe","phases"]], "persist":"config", "env_set":{"DOKAN_PHASE_VALUE":"$dir"},
                "architecture":{"64bit":{"post_install":[],"pre_uninstall":[],"uninstaller":{"script":[
                "if ($script:RemoveScope -ne 'retained') { throw 'lost pre_uninstall scope' }",
                "[IO.File]::AppendAllText(\"$persist_dir/order.txt\", \"uninstaller:$PID`n\")"
            ]}},"32bit":{"post_install":"throw 'wrong architecture'"}}
            }),
        );
        let mut options = hook_options(&engine, &registry);
        options
            .environment
            .push(("DOKAN_REPORT".into(), report.clone().into_os_string()));
        let launcher = fixture.path().join("launcher.exe");
        fs::write(&launcher, b"MZ inert launcher").unwrap();
        options.shim_launcher = Some(launcher);
        let mut installer = PortableInstaller::new(options).unwrap();
        let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
        installer.set_package_observer(Some({
            let observed = observed.clone();
            Arc::new(move |event| {
                use dokan_core::InstallPackageEvent as Event;
                let marker = match event {
                    Event::Reused { .. } => panic!("fixture does not reuse dependencies"),
                    Event::Fetched { .. } => "fetched".to_owned(),
                    Event::Installing { .. } => "installing".to_owned(),
                    Event::Extracting { .. } => "extracting".to_owned(),
                    Event::Activating { .. } => "activating".to_owned(),
                    Event::Linking { .. } => "linking".to_owned(),
                    Event::Hook { phase, running, .. } => format!("hook:{phase:?}:{running}"),
                    Event::HookOutput { phase, text, .. } => {
                        format!("hook-output:{phase:?}:{text}")
                    }
                    Event::Report { result, .. } => {
                        assert!(result.as_ref().unwrap().script_output.is_some());
                        "report".to_owned()
                    }
                    Event::Installed { .. } => "installed".to_owned(),
                    Event::Removing { .. } => "removing".to_owned(),
                    Event::RemovalReport { result, .. } => {
                        assert!(result.as_ref().unwrap().is_some());
                        "removal-report".to_owned()
                    }
                    Event::Removed { .. } => "removed".to_owned(),
                    Event::Failed { .. } => panic!("fixture must succeed"),
                    Event::Unchanged { .. } | Event::Updating { .. } => {
                        panic!("install must not emit update events")
                    }
                };
                observed.lock().unwrap().push(marker);
            })
        }));
        let outcomes = installer
            .install_recipes(
                &root,
                vec![dokan_core::InstallRecipe {
                    path: recipe.clone(),
                    manifest: dokan_core::LoadedManifest::from_path(&recipe).unwrap(),
                    bucket: Some("fixture".into()),
                }],
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        let installed = outcomes[0].result.as_ref().unwrap();
        assert!(installed.payload.join("ensure-current").is_dir());
        let events = fs::read_to_string(root.persist().join("phases/order.txt")).unwrap();
        let rows: Vec<_> = events
            .lines()
            .map(|line| line.split_once(':').unwrap())
            .collect();
        assert_eq!(
            rows.iter().map(|row| row.0).collect::<Vec<_>>(),
            ["pre", "installer", "post"]
        );
        assert!(rows.iter().all(|row| row.1 == rows[0].1));
        assert_eq!(
            fs::read(root.persist().join("phases/config")).unwrap(),
            b"changed in post"
        );
        let stored: Value = serde_json::from_slice(
            &fs::read(installed.payload.parent().unwrap().join("manifest.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(stored["description"], "pre|installer|post");
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&recipe).unwrap()).unwrap()["description"],
            "original"
        );
        assert!(matches!(
            root.uninstall("phases"),
            Err(StateError::Hooks { .. })
        ));
        fs::remove_file(&recipe).unwrap();
        let no_engine = PortableInstaller::new(InstallOptions::new(Architecture::X64)).unwrap();
        assert!(matches!(
            no_engine
                .uninstall(&root, "phases", true, &CancellationToken::new())
                .await,
            Err(InstallError::Options { .. })
        ));
        assert!(root.find("phases").unwrap().is_some());
        installer
            .uninstall(&root, "phases", true, &CancellationToken::new())
            .await
            .unwrap();
        let events = fs::read_to_string(&report).unwrap();
        let rows: Vec<_> = events
            .lines()
            .map(|line| line.split_once(':').unwrap())
            .collect();
        assert_eq!(
            rows.iter().map(|row| row.0).collect::<Vec<_>>(),
            [
                "pre",
                "installer",
                "post",
                "pre-uninstall",
                "uninstaller",
                "post-uninstall"
            ]
        );
        assert!(rows[..3].iter().all(|row| row.1 == rows[0].1));
        assert!(rows[3..].iter().all(|row| row.1 == rows[3].1));
        assert!(!root.persist().join("phases").exists());
        assert!(root.list().unwrap().is_empty());
        assert_eq!(
            *observed.lock().unwrap(),
            [
                "fetched",
                "installing",
                "extracting",
                "activating",
                "hook:PreInstall:true",
                "hook:PreInstall:false",
                "hook:Installer:true",
                "hook:Installer:false",
                "linking",
                "hook:PostInstall:true",
                "hook:PostInstall:false",
                "report",
                "installed",
                "removing",
                "hook:PreUninstall:true",
                "hook:PreUninstall:false",
                "hook:Uninstaller:true",
                "hook:Uninstaller:false",
                "hook:PostUninstall:true",
                "hook:PostUninstall:false",
                "removal-report",
                "removed",
            ]
        );
    }
}

/// Installer failures publish nothing, while post-install failures undo native ownership and retain saved edits.
#[cfg(windows)]
#[tokio::test]
async fn installer_and_post_install_failures_restore_native_ownership() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        for phase in ["installer", "post_install", "invalid_post"] {
            let fixture = tempfile::tempdir().unwrap();
            let registry = RegistryFixture::new(fixture.path());
            registry
                .open()
                .set_value("DOKAN_ROLLBACK", &"before")
                .unwrap();
            let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
            let post = if phase == "invalid_post" {
                "[IO.File]::WriteAllText(\"$dir/config\", 'post edit')\n$manifest.env_set.DOKAN_ROLLBACK = 'late change'"
            } else {
                "[IO.File]::WriteAllText(\"$dir/config\", 'post edit')\nthrow 'post failure'"
            };
            let recipe = manifest(
                fixture.path(),
                "broken",
                json!({
                    "version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"),
                    "pre_install":["[IO.File]::WriteAllText(\"$dir/tool.exe\", 'MZ inert')", "[IO.File]::WriteAllText(\"$dir/config\", 'defaults')"],
                    "installer":{"script":if phase == "installer" { "throw 'installer failure'" } else { "Write-Output 'installer ok'" }},
                    "post_install":post, "bin":[["tool.exe","rollback"]], "persist":"config", "env_set":{"DOKAN_ROLLBACK":"owned"}
                }),
            );
            let mut options = hook_options(&engine, &registry);
            let launcher = fixture.path().join("launcher.exe");
            fs::write(&launcher, b"MZ inert launcher").unwrap();
            options.shim_launcher = Some(launcher);
            let result = PortableInstaller::new(options)
                .unwrap()
                .install(&root, vec![recipe], &CancellationToken::new())
                .await
                .unwrap()
                .pop()
                .unwrap()
                .result;
            if phase == "invalid_post" {
                assert!(
                    matches!(result, Err(InstallError::InputState(_))),
                    "{result:?}"
                );
            } else {
                assert!(
                    matches!(result, Err(InstallError::PowerShell(_))),
                    "{result:?}"
                );
            }
            assert!(root.list().unwrap().is_empty());
            assert!(!root.shims().join("rollback.exe").exists());
            assert!(!root.shims().join("rollback.shim").exists());
            assert_eq!(
                registry
                    .open()
                    .get_value::<String, _>("DOKAN_ROLLBACK")
                    .unwrap(),
                "before"
            );
            let saved = root.persist().join("broken/config");
            if phase == "installer" {
                assert!(!saved.exists());
            } else {
                assert_eq!(fs::read(saved).unwrap(), b"post edit");
            }
            assert!(!root.recover().unwrap());
        }
    }
}

/// Failed pre/native-uninstaller hooks retain installation, and a failed post hook retains saved data after removal.
#[cfg(windows)]
#[tokio::test]
async fn failed_uninstall_hooks_do_not_purge_or_replay() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        for phase in ["pre_uninstall", "uninstaller", "post_uninstall"] {
            let fixture = tempfile::tempdir().unwrap();
            let registry = RegistryFixture::new(fixture.path());
            let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
            let mut document = json!({
                "version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"), "persist":"config",
                "pre_install":"[IO.File]::WriteAllText(\"$dir/config\", 'saved')"
            });
            let script =
                "[IO.File]::AppendAllText(\"$persist_dir/count\", 'once')\nthrow 'removal failure'";
            document[phase] = if phase == "uninstaller" {
                json!({"script":script})
            } else {
                json!(script)
            };
            let recipe = manifest(fixture.path(), "remove", document);
            let mut installer = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
            installer
                .install(&root, vec![recipe], &CancellationToken::new())
                .await
                .unwrap()
                .pop()
                .unwrap()
                .result
                .unwrap();
            let result = installer
                .uninstall(&root, "remove", true, &CancellationToken::new())
                .await;
            assert!(
                matches!(result, Err(InstallError::PowerShell(_))),
                "{phase}: {result:?}"
            );
            assert_eq!(
                root.find("remove").unwrap().is_some(),
                phase != "post_uninstall"
            );
            assert_eq!(
                fs::read(root.persist().join("remove/config")).unwrap(),
                b"saved"
            );
            assert_eq!(
                fs::read(root.persist().join("remove/count")).unwrap(),
                b"once"
            );
            assert!(!root.recover().unwrap());
            assert_eq!(
                fs::read(root.persist().join("remove/count")).unwrap(),
                b"once"
            );
        }
    }
}

/// Cancellation at live post-install and removal boundaries must unwind only the effects already owned.
#[cfg(windows)]
#[tokio::test]
async fn cancellation_in_late_hooks_preserves_saved_data_and_correct_installation_state() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        for phase in [
            "post_install",
            "pre_uninstall",
            "uninstaller",
            "post_uninstall",
        ] {
            let fixture = tempfile::tempdir().unwrap();
            let registry = RegistryFixture::new(fixture.path());
            let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let script = format!(
                "$client = New-Object Net.Sockets.TcpClient('127.0.0.1', {port})\n$client.GetStream().ReadByte() | Out-Null"
            );
            let mut document = json!({"version":"1", "url":server.url("/a.txt"), "hash":hash(b"abc"), "persist":"config",
                "pre_install":"[IO.File]::WriteAllText(\"$dir/config\", 'saved')"});
            document[phase] = if phase == "uninstaller" {
                json!({"script":script})
            } else {
                json!(script)
            };
            let recipe = manifest(fixture.path(), "cancel", document);
            let mut installer = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
            if phase != "post_install" {
                installer
                    .install(&root, vec![recipe.clone()], &CancellationToken::new())
                    .await
                    .unwrap()
                    .pop()
                    .unwrap()
                    .result
                    .unwrap();
            }
            let cancel = CancellationToken::new();
            let operation = async {
                if phase == "post_install" {
                    installer
                        .install(&root, vec![recipe], &cancel)
                        .await
                        .unwrap()
                        .pop()
                        .unwrap()
                        .result
                        .map(|_| ())
                } else {
                    installer
                        .uninstall(&root, "cancel", true, &cancel)
                        .await
                        .map(|_| ())
                }
            };
            let interrupt = async {
                let (connection, _) =
                    tokio::time::timeout(std::time::Duration::from_secs(15), listener.accept())
                        .await
                        .unwrap()
                        .unwrap();
                cancel.cancel();
                connection
            };
            let (result, connection) = tokio::join!(operation, interrupt);
            assert!(result.is_err(), "{phase}");
            drop(connection);
            assert_eq!(
                root.find("cancel").unwrap().is_some(),
                phase == "pre_uninstall" || phase == "uninstaller"
            );
            assert_eq!(
                fs::read(root.persist().join("cancel/config")).unwrap(),
                b"saved"
            );
            assert!(!root.recover().unwrap());
        }
    }
}

/// This inert child records invocation and exits without touching any package-manager state.
#[test]
fn native_installer_fixture() {
    let Some(report) = std::env::var_os("DOKAN_INSTALLER_REPORT") else {
        return;
    };
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(report)
        .unwrap();
    writeln!(file, "{}", std::env::current_dir().unwrap().display()).unwrap();
    std::process::exit(
        std::env::var("DOKAN_INSTALLER_EXIT")
            .unwrap()
            .parse()
            .unwrap(),
    );
}

/// Exercise default filenames, keep, native failure and file-before-script ordering through the lifecycle.
#[cfg(windows)]
#[tokio::test]
async fn native_installer_files_use_managed_processes_and_owned_removal() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        for (keep, exit) in [(false, 0), (true, 0), (true, 23)] {
            let fixture = tempfile::tempdir().unwrap();
            let registry = RegistryFixture::new(fixture.path());
            let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
            let report = fixture.path().join("native.txt");
            let mut options = hook_options(&engine, &registry);
            options.environment.extend([
                (
                    "DOKAN_INSTALLER_REPORT".into(),
                    report.clone().into_os_string(),
                ),
                ("DOKAN_INSTALLER_EXIT".into(), exit.to_string().into()),
                (
                    "DOKAN_INSTALLER_EXE".into(),
                    std::env::current_exe().unwrap().into_os_string(),
                ),
            ]);
            let recipe = manifest(
                fixture.path(),
                "native-file",
                json!({
                    "version":"opaque", "url":server.url("/setup.exe"), "hash":hash(b"abc"),
                    "pre_install":"Copy-Item -LiteralPath $env:DOKAN_INSTALLER_EXE -Destination \"$dir/setup.exe\" -Force",
                    "installer":{"args":["--exact", "native_installer_fixture", "--nocapture"], "keep":keep,
                        "script":"if (-not (Test-Path -LiteralPath $env:DOKAN_INSTALLER_REPORT)) { throw 'file did not execute first' }; [IO.File]::WriteAllText(\"$dir/after.txt\", 'after')"},
                    "uninstaller":{"file":"setup.exe", "args":["--exact", "native_installer_fixture", "--nocapture"], "keep":true}
                }),
            );
            let mut runner = PortableInstaller::new(options).unwrap();
            let result = runner
                .install(&root, vec![recipe], &CancellationToken::new())
                .await
                .unwrap()
                .pop()
                .unwrap()
                .result;
            assert!(report.is_file());
            if exit == 0 {
                let installed = result.unwrap();
                assert_eq!(installed.payload.join("setup.exe").is_file(), keep);
                assert!(installed.payload.join("after.txt").is_file());
                if keep {
                    runner
                        .uninstall(&root, "native-file", false, &CancellationToken::new())
                        .await
                        .unwrap();
                    assert_eq!(fs::read_to_string(&report).unwrap().lines().count(), 2);
                }
            } else {
                assert!(
                    matches!(result, Err(InstallError::PowerShell(_))),
                    "{result:?}"
                );
                assert!(root.list().unwrap().is_empty());
            }
        }
    }
}

/// Script files share the retained phase session and receive literal Scoop substitutions.
#[cfg(windows)]
#[tokio::test]
async fn powershell_installer_files_preserve_arguments_session_and_uninstall_order() {
    let server = Server::start(Vec::new()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let recipe = manifest(
            fixture.path(),
            "script-file",
            json!({
                "version":"opaque+version", "url":server.url("/setup.ps1"), "hash":hash(b"abc"),
                "pre_install":[
                    "$script:RetainedInstallerValue = 'session-value'",
                    "Set-Content -LiteralPath \"$dir/setup.ps1\" -Encoding UTF8 -Value 'param($value, $versionArg, $globalArg, $directoryArg) if ($value -ne $RetainedInstallerValue -or $versionArg -ne $version -or $globalArg -ne \"False\" -or $directoryArg -ne $dir) { throw \"arguments or retained scope lost\" }; [IO.File]::WriteAllText(\"$dir/before.txt\", \"before\")'",
                    "Set-Content -LiteralPath \"$dir/remove.ps1\" -Encoding UTF8 -Value 'param($value) if ($value -ne \"opaque+version\") { throw \"uninstaller substitution\" }; [IO.File]::WriteAllText(\"$dir/removed.txt\", \"removed\")'"
                ],
                "installer":{"file":"setup.ps1", "args":["session-value", "$version", "$global", "$dir"],
                    "script":"if (-not (Test-Path -LiteralPath \"$dir/before.txt\")) { throw 'file ordering' }"},
                "post_install":"if (-not (Test-Path -LiteralPath \"$dir/setup.ps1\")) { throw 'PowerShell file was removed' }",
                "uninstaller":{"file":"remove.ps1", "args":"$version", "script":"if (-not (Test-Path -LiteralPath \"$dir/removed.txt\")) { throw 'uninstaller ordering' }"}
            }),
        );
        let mut runner = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
        let result = runner
            .install(&root, vec![recipe], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result;
        assert!(result.is_ok(), "{result:?}");
        runner
            .uninstall(&root, "script-file", false, &CancellationToken::new())
            .await
            .unwrap();
        assert!(root.list().unwrap().is_empty());
    }
}

/// Global installs record their scope, match helper scope, use bucket_root, and reject user uninstall before hooks.
#[cfg(windows)]
#[tokio::test]
async fn global_scope_install_records_scope_and_uses_bucket_root() {
    let artifact = zip_files(&[("tool.exe", &pe_header_fixture(2))]);
    let server = Server::start(artifact.clone()).await;
    let fixture = tempfile::tempdir().unwrap();
    let registry = RegistryFixture::new(fixture.path());
    let launcher = fixture.path().join("launcher.exe");
    fs::write(&launcher, pe_header_fixture(3)).unwrap();
    let mut no_env = InstallOptions::new(Architecture::X64);
    no_env.scope = dokan_core::InstallScope::Global;
    assert!(matches!(
        PortableInstaller::new(no_env),
        Err(InstallError::Options { .. })
    ));

    let bucket_root = fixture.path().join("user-buckets");
    let bucket_dir = fixture.path().join("main-src");
    fs::create_dir_all(&bucket_dir).unwrap();
    dokan_core::BucketStore::new(&bucket_root)
        .add(
            "main",
            dokan_core::BucketSource::Local {
                path: bucket_dir.clone(),
            },
        )
        .unwrap();
    let root = InstallStore::initialize(&fixture.path().join("global-root")).unwrap();

    for engine in powershell_engines() {
        let shortcut_dir = fixture.path().join("shortcuts");
        let recipe = manifest(
            fixture.path(),
            "global-pkg",
            json!({
                "version": "1",
                "url": server.url("/app.zip"),
                "hash": hash(&artifact),
                "pre_install": [
                    "$found = Find-BucketDirectory -Name 'main'",
                    "if ($bucketsdir -ne (Join-Path $env:DOKAN_TEST_BUCKET_ROOT 'buckets')) { throw \"wrong bucket directory: $bucketsdir\" }",
                    "if ($globaldir -eq $scoopdir -or $appDir -ne (Join-Path $globaldir 'apps\\global-pkg')) { throw 'wrong global application root' }",
                    "[IO.File]::WriteAllText(\"$dir\\bucket.txt\", [string] $found)",
                    "persist_permission -Manifest $manifest -Global:$true",
                    "$userPersist = $false; try { persist_permission -Manifest $manifest -Global:$false } catch { $userPersist = $true }",
                    "if (-not $userPersist) { throw 'user persist_permission accepted in global install' }",
                    "$userGetEnv = $false; try { Get-EnvVar -Name 'PATH' | Out-Null } catch { $userGetEnv = $true }",
                    "if (-not $userGetEnv) { throw 'user Get-EnvVar accepted in global install' }",
                    "$shortcutOk = shortcut_folder $true",
                    "if ($shortcutOk -ne $env:DOKAN_TEST_GLOBAL_SHORTCUTS) { throw 'unexpected global shortcut folder' }"
                ],
                "post_install": [
                    "Set-EnvVar -Name 'DOKAN_GLOBAL_TEST' -Value 'ok' -Global",
                    "if ((Get-EnvVar -Name 'DOKAN_GLOBAL_TEST' -Global) -ne 'ok') { throw 'global env readback failed' }",
                    "$userSetEnv = $false; try { Set-EnvVar -Name 'DOKAN_USER_TEST' -Value 'no' } catch { $userSetEnv = $true }",
                    "if (-not $userSetEnv) { throw 'user Set-EnvVar accepted in global install' }",
                    "shim \"$dir\\tool.exe\" $true 'global-tool' $null",
                    "$userShim = $false; try { shim \"$dir\\tool.exe\" $false 'user-tool' $null } catch { $userShim = $true }",
                    "if (-not $userShim) { throw 'user shim accepted in global install' }",
                    "$userShortcut = $false; try { startmenu_shortcut \"$dir\\tool.exe\" 'UserTool' $null $null } catch { $userShortcut = $true }",
                    "if (-not $userShortcut) { throw 'user startmenu_shortcut accepted in global install' }"
                ],
                "pre_uninstall": [
                    "[IO.File]::WriteAllText(\"$dir\\hook-ran.txt\", 'should not run')"
                ]
            }),
        );
        let mut options = hook_options(&engine, &registry);
        options.scope = dokan_core::InstallScope::Global;
        options.bucket_root = Some(bucket_root.clone());
        options.environment.push((
            "DOKAN_TEST_BUCKET_ROOT".into(),
            bucket_root.as_os_str().to_owned(),
        ));
        options.shim_launcher = Some(launcher.clone());
        options.integrations.shortcuts = Some(shortcut_dir.clone());
        options.environment.push((
            "DOKAN_TEST_GLOBAL_SHORTCUTS".into(),
            shortcut_dir.as_os_str().to_owned(),
        ));
        let installed = PortableInstaller::new(options.clone())
            .unwrap()
            .install(&root, vec![recipe], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        assert_eq!(installed.record.scope, dokan_core::InstallScope::Global);
        assert_eq!(
            registry
                .open()
                .get_value::<String, _>("DOKAN_GLOBAL_TEST")
                .unwrap(),
            "ok"
        );
        let found = fs::read_to_string(installed.payload.join("bucket.txt")).unwrap();
        assert_eq!(
            dunce::canonicalize(found.trim()).unwrap(),
            dunce::canonicalize(&bucket_dir).unwrap()
        );

        let user_options = hook_options(&engine, &registry);
        let mismatch = PortableInstaller::new(user_options)
            .unwrap()
            .uninstall(&root, "global-pkg", false, &CancellationToken::new())
            .await;
        assert!(matches!(
            mismatch,
            Err(InstallError::InputState(
                "package scope differs from the operation scope"
            ))
        ));
        assert!(!installed.payload.join("hook-ran.txt").exists());

        PortableInstaller::new(options)
            .unwrap()
            .uninstall(&root, "global-pkg", false, &CancellationToken::new())
            .await
            .unwrap();
        assert!(root.list().unwrap().is_empty());
    }
}

/// Verify late shim and shortcut helpers expand directory placeholders at the right phase.
#[cfg(windows)]
#[tokio::test]
async fn late_shim_and_shortcut_expand_directory_placeholders_and_keep_unknown_literal() {
    let archive = zip();
    let server = Server::start(archive.clone()).await;
    let launcher_dir = tempfile::tempdir().unwrap();
    let launcher = launcher_dir.path().join("launcher.exe");
    fs::write(&launcher, pe_header_fixture(3)).unwrap();
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let shortcuts = fixture.path().join("shortcuts");
        let recipe = manifest(
            fixture.path(),
            "tpl",
            json!({
                "version": "1",
                "url": server.url("/app.zip"),
                "hash": hash(&archive),
                "extract_dir": "release",
                "post_install": [
                    "shim \"$dir\\tool.exe\" $false 'late-tpl' '--cur \"$dir\" --orig \"$original_dir\" --save \"$persist_dir\" --lit $unknown'",
                    "startmenu_shortcut \"$dir\\tool.exe\" 'TplTool' '--cur \"$dir\" --orig \"$original_dir\" --save \"$persist_dir\" --lit $unknown' \"$dir\\tool.exe\""
                ]
            }),
        );
        let mut options = hook_options(&engine, &registry);
        options.shim_launcher = Some(launcher.clone());
        options.integrations.shortcuts = Some(shortcuts.clone());
        let installed = PortableInstaller::new(options.clone())
            .unwrap()
            .install(&root, vec![recipe], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();

        let current = dunce::simplified(&installed.prefix)
            .to_string_lossy()
            .into_owned();
        let payload = dunce::simplified(&installed.payload)
            .to_string_lossy()
            .into_owned();
        let persist = dunce::simplified(&root.path().join("persist/tpl"))
            .to_string_lossy()
            .into_owned();
        let expected_args =
            format!("--cur \"{current}\" --orig \"{payload}\" --save \"{persist}\" --lit $unknown");
        let shim = installed
            .record
            .shims
            .iter()
            .find(|s| s.name == "late-tpl")
            .unwrap();
        assert_eq!(shim.arguments.as_deref(), Some(expected_args.as_str()));

        let link = shortcuts.join("TplTool.lnk");
        assert!(link.is_file());
        let script = format!(
            "$s = (New-Object -ComObject WScript.Shell).CreateShortcut('{}'); Write-Output $s.Arguments",
            link.to_string_lossy().replace('\'', "''")
        );
        let output = std::process::Command::new(&engine)
            .args(["-NoLogo", "-NoProfile", "-Command", &script])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        let shortcut_args = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert_eq!(shortcut_args, expected_args);

        PortableInstaller::new(options)
            .unwrap()
            .uninstall(&root, "tpl", false, &CancellationToken::new())
            .await
            .unwrap();
    }
}

/// Retain bucket manifests and app/shared scripts across bucket removal, update, and tampering.
#[cfg(windows)]
#[tokio::test]
async fn retained_bucket_assets_survive_removal_update_and_detect_tampering() {
    use dokan_core::{BucketSource, BucketStore, InstallRecipe, LoadedManifest};
    let archive = zip();
    let server = Server::start(archive.clone()).await;
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let checkout = fixture.path().join("checkout");
        let manifests = checkout.join("bucket");
        fs::create_dir_all(manifests.clone()).unwrap();
        fs::create_dir_all(checkout.join("scripts/asset-app")).unwrap();
        fs::create_dir_all(checkout.join("scripts/other-app")).unwrap();
        fs::write(checkout.join("scripts/shared.txt"), "shared-v1").unwrap();
        fs::write(checkout.join("scripts/asset-app/ver.txt"), "v1").unwrap();
        fs::write(checkout.join("scripts/other-app/secret.txt"), "unrelated").unwrap();

        let bucket_store = BucketStore::new(root.path());
        bucket_store
            .add(
                "assets",
                BucketSource::Local {
                    path: checkout.clone(),
                },
            )
            .unwrap();

        let marker_dir = fixture.path().join("markers");
        fs::create_dir_all(&marker_dir).unwrap();
        let marker_pre = marker_dir.join("pre_uninstall.txt");
        let marker_post = marker_dir.join("post_uninstall.txt");
        let marker_new = marker_dir.join("new_pre_install.txt");
        let make_doc = |version: &str| {
            json!({
                "version": version,
                "url": server.url("/app.zip"),
                "hash": hash(&archive),
                "pre_install": format!(
                    "$r = Find-BucketDirectory -Root -Name $bucket; \
                     $v = (Get-Content -LiteralPath (Join-Path $r 'scripts/asset-app/ver.txt') -Raw).Trim(); \
                     [IO.File]::WriteAllText('{}', $v)",
                    marker_new.to_string_lossy().replace('\'', "''")
                ),
                "pre_uninstall": format!(
                    "$m = Find-BucketDirectory -Name $bucket; \
                     $r = Find-BucketDirectory -Root -Name $bucket; \
                     $mv = (Get-Content -LiteralPath (Join-Path $m 'asset-app.json') -Raw | ConvertFrom-Json).version; \
                     $s = (Get-Content -LiteralPath (Join-Path $r 'scripts/shared.txt') -Raw).Trim(); \
                     $v = (Get-Content -LiteralPath (Join-Path $r 'scripts/asset-app/ver.txt') -Raw).Trim(); \
                     [IO.File]::WriteAllText('{}', \"$mv|$s|$v\")",
                    marker_pre.to_string_lossy().replace('\'', "''")
                ),
                "post_uninstall": format!(
                    "$r = Find-BucketDirectory -Root -Name $bucket; \
                     $v = (Get-Content -LiteralPath (Join-Path $r 'scripts/asset-app/ver.txt') -Raw).Trim(); \
                     [IO.File]::WriteAllText('{}', $v)",
                    marker_post.to_string_lossy().replace('\'', "''")
                )
            })
        };
        let doc_v1 = make_doc("1");
        let recipe_path = manifests.join("asset-app.json");
        fs::write(&recipe_path, serde_json::to_vec(&doc_v1).unwrap()).unwrap();
        let recipe_v1 = InstallRecipe {
            path: recipe_path.clone(),
            manifest: LoadedManifest::from_slice(
                "asset-app",
                &serde_json::to_vec(&doc_v1).unwrap(),
            )
            .unwrap(),
            bucket: Some("assets".to_owned()),
        };

        let mut runner = PortableInstaller::new(hook_options(&engine, &registry)).unwrap();
        let installed_v1 = runner
            .install_recipes(&root, vec![recipe_v1], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        let identity = installed_v1.record.source_identity.as_ref().unwrap();
        assert_eq!(identity.bucket, "assets");
        assert!(identity.modern_layout);
        assert!(identity.revision.is_none());
        let assets = installed_v1.record.retained_bucket_assets.as_ref().unwrap();
        assert!(
            assets
                .files
                .contains_key(Path::new("bucket/asset-app.json"))
        );
        assert!(assets.files.contains_key(Path::new("scripts/shared.txt")));
        assert!(
            assets
                .files
                .contains_key(Path::new("scripts/asset-app/ver.txt"))
        );
        assert!(
            !assets
                .files
                .contains_key(Path::new("scripts/other-app/secret.txt"))
        );
        assert_eq!(fs::read_to_string(&marker_new).unwrap(), "v1");

        // Update bucket to v2: old pre_uninstall must see retained v1 while new pre_install sees live v2.
        fs::write(checkout.join("scripts/shared.txt"), "shared-v2").unwrap();
        fs::write(checkout.join("scripts/asset-app/ver.txt"), "v2").unwrap();
        let doc_v2 = make_doc("2");
        fs::write(&recipe_path, serde_json::to_vec(&doc_v2).unwrap()).unwrap();
        let repo = bucket_store.repository().unwrap();
        let update_report = runner
            .update_requests(
                &root,
                repo,
                vec![dokan_core::UpdateRequest::All],
                dokan_core::UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(update_report.failed_requests(), 0, "{update_report:?}");
        assert_eq!(fs::read_to_string(&marker_pre).unwrap(), "1|shared-v1|v1");
        assert_eq!(fs::read_to_string(&marker_post).unwrap(), "v1");
        assert_eq!(fs::read_to_string(&marker_new).unwrap(), "v2");

        // Remove the bucket registration and delete the checkout directory before uninstall.
        bucket_store.remove("assets").unwrap();
        fs::remove_dir_all(&checkout).unwrap();
        runner
            .uninstall(&root, "asset-app", false, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&marker_pre).unwrap(), "2|shared-v2|v2");
        assert_eq!(fs::read_to_string(&marker_post).unwrap(), "v2");

        // Reinstall with a live bucket, tamper with a retained asset, and verify uninstall rejects it.
        fs::create_dir_all(checkout.join("scripts/asset-app")).unwrap();
        fs::create_dir_all(&manifests).unwrap();
        fs::write(checkout.join("scripts/shared.txt"), "shared-v3").unwrap();
        fs::write(checkout.join("scripts/asset-app/ver.txt"), "v3").unwrap();
        let doc_v3 = make_doc("3");
        fs::write(&recipe_path, serde_json::to_vec(&doc_v3).unwrap()).unwrap();
        bucket_store
            .add(
                "assets",
                BucketSource::Local {
                    path: checkout.clone(),
                },
            )
            .unwrap();
        let installed_v3 = runner
            .install_recipes(
                &root,
                vec![InstallRecipe {
                    path: recipe_path,
                    manifest: LoadedManifest::from_slice(
                        "asset-app",
                        &serde_json::to_vec(&doc_v3).unwrap(),
                    )
                    .unwrap(),
                    bucket: Some("assets".to_owned()),
                }],
                &CancellationToken::new(),
            )
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        let retained_ver = root
            .path()
            .join("apps/asset-app/generations")
            .join(&installed_v3.record.generation)
            .join("bucket-assets/scripts/asset-app/ver.txt");
        fs::write(&retained_ver, "tampered").unwrap();
        let err = runner
            .uninstall(&root, "asset-app", false, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                InstallError::State(dokan_core::StateError::Invalid { .. })
            ),
            "{err:?}"
        );
    }
}

/// Exercise added Scoop utility helpers, UTF-8 writes, script late shims, and shortcut removal ack.
#[cfg(windows)]
#[tokio::test]
async fn scoop_utility_helpers_script_late_shims_and_shortcut_ack_work_across_lifecycle() {
    let archive = zip();
    let server = Server::start(archive.clone()).await;
    let launcher_dir = tempfile::tempdir().unwrap();
    let launcher = launcher_dir.path().join("launcher.exe");
    fs::write(&launcher, pe_header_fixture(3)).unwrap();
    for engine in powershell_engines() {
        let fixture = tempfile::tempdir().unwrap();
        let registry = RegistryFixture::new(fixture.path());
        let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
        let shortcuts = fixture.path().join("shortcuts");
        let make_recipe = |version: &str, foreign_shortcut_ack: bool| {
            let uninstall_script = if foreign_shortcut_ack {
                "rm_startmenu_shortcuts @{ shortcuts = @(,@('tool.exe', 'Foreign')) } $global $architecture"
            } else {
                "rm_startmenu_shortcuts $manifest $global $architecture"
            };
            manifest(
                fixture.path(),
                "helper-app",
                json!({
                    "version": version,
                    "url": server.url("/app.zip"),
                    "hash": hash(&archive),
                    "extract_dir": "release",
                    "shortcuts": [["tool.exe", "HelperApp"]],
                    "pre_install": [
                        "if ((fname 'C:\\a\\b\\tool.exe') -ne 'tool.exe') { throw 'fname' }",
                        "if ((strip_ext 'tool.tar.gz') -ne 'tool.tar') { throw 'strip_ext' }",
                        "if ((strip_filename 'C:\\a\\b\\tool.exe') -ne 'C:\\a\\b\\') { throw 'strip_filename' }",
                        "if ((strip_fragment 'https://example.com/a.zip#/rename.zip') -ne 'https://example.com/a.zip') { throw 'strip_fragment' }",
                        "if ((sanitary_path 'a/b\\c:d*?<>|e') -ne 'abcde') { throw 'sanitary_path' }",
                        "if (-not (is_directory $dir)) { throw 'is_directory dir' }",
                        "if (is_directory (Join-Path $dir 'tool.exe')) { throw 'is_directory file' }",
                        "if (-not (Test-CommandAvailable 'cmd.exe')) { throw 'Test-CommandAvailable' }",
                        "$null = Test-GitAvailable",
                        "if ((Test-HelperInstalled '7zip') -isnot [bool]) { throw 'Test-HelperInstalled' }",
                        "if ((Format-ArchitectureString 'amd64') -ne '64bit') { throw 'Format-ArchitectureString' }",
                        "if ((Get-DefaultArchitecture) -notin @('32bit','64bit','arm64')) { throw 'Get-DefaultArchitecture' }",
                        "debug 'quiet-unless-enabled'",
                        "@('alpha', 'beta') | Out-UTF8File (Join-Path $dir 'lines.txt')",
                        "'tail' | Out-UTF8File (Join-Path $dir 'lines.txt') -Append",
                        "'raw' | Out-UTF8File (Join-Path $dir 'raw.txt') -NoNewLine",
                        "'@echo off', 'echo cmd-ok %*' | Out-UTF8File (Join-Path $dir 'late.cmd')",
                        "'Write-Output (\"ps1-ok \" + ($args -join \",\"))' | Out-UTF8File (Join-Path $dir 'late.ps1')"
                    ],
                    "post_install": [
                        "$selfPath = file_path 'helper-app' 'tool.exe'",
                        "if ($null -ne $selfPath) { throw 'new package should not appear in snapshot' }",
                        "if (-not (run 'cmd.exe' @('/c', 'exit', '0') 'checking run')) { throw 'run helper failed' }",
                        "shim \"$dir\\late.cmd\" $global 'late-cmd' '--flag'",
                        "shim \"$dir\\late.ps1\" $global 'late-ps1' '--opt'"
                    ],
                    "pre_uninstall": uninstall_script
                }),
            )
        };

        let mut options = hook_options(&engine, &registry);
        options.shim_launcher = Some(launcher.clone());
        options.integrations.shortcuts = Some(shortcuts.clone());
        let installed = PortableInstaller::new(options.clone())
            .unwrap()
            .install(
                &root,
                vec![make_recipe("1", false)],
                &CancellationToken::new(),
            )
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();

        let lines_bytes = fs::read(installed.payload.join("lines.txt")).unwrap();
        assert!(!lines_bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
        assert_eq!(
            String::from_utf8(lines_bytes).unwrap(),
            "alpha\r\nbeta\r\ntail"
        );
        let raw_bytes = fs::read(installed.payload.join("raw.txt")).unwrap();
        assert_eq!(raw_bytes, b"raw");

        let cmd_shim = installed
            .record
            .shims
            .iter()
            .find(|s| s.name == "late-cmd")
            .unwrap();
        let ps1_shim = installed
            .record
            .shims
            .iter()
            .find(|s| s.name == "late-ps1")
            .unwrap();
        assert!(cmd_shim.wrappers.contains_key("cmd"));
        assert!(ps1_shim.wrappers.contains_key("ps1"));
        assert!(ps1_shim.wrappers.contains_key("cmd"));
        assert!(root.shims().join("late-cmd.cmd").is_file());
        assert!(root.shims().join("late-ps1.ps1").is_file());
        assert!(root.shims().join("late-ps1.cmd").is_file());
        assert!(shortcuts.join("HelperApp.lnk").is_file());

        // Update to v2 with a foreign shortcut ack to verify pre_uninstall rejects it.
        let _ = make_recipe("2", false);
        let update_report = PortableInstaller::new(options.clone())
            .unwrap()
            .update_requests(
                &root,
                dokan_core::LocalRepository::new(),
                vec![dokan_core::UpdateRequest::All],
                dokan_core::UpdateOptions::default(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(update_report.failed_requests(), 0, "{update_report:?}");

        // Uninstall succeeds when rm_startmenu_shortcuts names only owned shortcuts.
        PortableInstaller::new(options.clone())
            .unwrap()
            .uninstall(&root, "helper-app", false, &CancellationToken::new())
            .await
            .unwrap();
        assert!(!root.shims().join("late-cmd.cmd").exists());
        assert!(!root.shims().join("late-ps1.ps1").exists());
        assert!(!root.shims().join("late-ps1.cmd").exists());
        assert!(!shortcuts.join("HelperApp.lnk").exists());

        // Verify foreign shortcut removal ack is rejected before removing the package.
        PortableInstaller::new(options.clone())
            .unwrap()
            .install(
                &root,
                vec![make_recipe("3", true)],
                &CancellationToken::new(),
            )
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        let err = PortableInstaller::new(options)
            .unwrap()
            .uninstall(&root, "helper-app", false, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(err, InstallError::PowerShell(_)),
            "expected foreign shortcut ack rejection, got {err:?}"
        );
        assert!(shortcuts.join("HelperApp.lnk").is_file());
    }
}

/// Historical installs snapshot commit-exact bucket assets and can replace non-retained versions.
#[cfg(windows)]
#[tokio::test]
async fn historical_install_fresh_and_replaces_non_retained_version() {
    use dokan_core::{BucketSource, BucketStore, InstallRequest, UpdateOptions, UpdateRequest};
    use git2::{IndexAddOption, Repository, RepositoryInitOptions, Signature};

    let engines = powershell_engines();
    let engine = engines[0].clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/app.txt", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(|| async { b"abc".as_slice() });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let hash = hex::encode(sha2::Sha256::digest(b"abc"));
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("bucket-source");
    let mut init = RepositoryInitOptions::new();
    init.initial_head("main").unwrap();
    let repo = Repository::init_opts(&source, &init).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    let scripts_dir = source.join("scripts/app");
    fs::create_dir_all(&scripts_dir).unwrap();
    fs::create_dir_all(source.join("bucket")).unwrap();

    let commit_state = |version: &str, script_marker: &str| -> String {
        let log_dir = fixture.path().join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let install_log = log_dir.join("install.log").display().to_string();
        let uninstall_log = log_dir.join("uninstall.log").display().to_string();
        fs::write(scripts_dir.join("helper.ps1"), format!("'{script_marker}'")).unwrap();
        let manifest = json!({
            "version": version,
            "url": url,
            "hash": hash,
            "persist": "data",
            "post_install": [
                format!("$b = Find-BucketDirectory 'main' -Root; $m = (& (Join-Path $b 'scripts/app/helper.ps1')); [IO.File]::WriteAllText('{install_log}', $m)")
            ],
            "post_uninstall": [
                format!("$b = Find-BucketDirectory 'main' -Root; $m = (& (Join-Path $b 'scripts/app/helper.ps1')); [IO.File]::WriteAllText('{uninstall_log}', $m)")
            ],
        });
        fs::write(
            source.join("bucket/app.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let mut index = repo.index().unwrap();
        index.add_all(["*"], IndexAddOption::DEFAULT, None).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let parent = repo.head().ok().map(|h| h.peel_to_commit().unwrap());
        let parents: Vec<_> = parent.iter().collect();
        let sig = Signature::now("Fixture", "fixture@example.invalid").unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, version, &tree, &parents)
            .unwrap()
            .to_string()
    };

    let rev_v1 = commit_state("1.0", "script-v1");
    let bucket_store = BucketStore::new(fixture.path().join("root"));
    bucket_store
        .add(
            "main",
            BucketSource::Git {
                repository: source.clone(),
            },
        )
        .unwrap();
    let _rev_v2 = commit_state("2.0", "script-v2");
    bucket_store.update("main").unwrap();

    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let mut options = InstallOptions::new(Architecture::X64);
    options.powershell = Some(engine);
    options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
    options.environment = std::env::vars_os().collect();
    options.bucket_root = Some(fixture.path().join("root"));
    options.downloads.proxy = dokan_core::ProxyPolicy::Disabled;

    let pkg_spec: dokan_core::PackageSpec = "main/app".parse().unwrap();
    let cancel = CancellationToken::new();
    let v1 = bucket_store
        .load_historical_manifest(&pkg_spec, "1.0", &cancel)
        .unwrap();
    assert_eq!(v1.revision, rev_v1);

    // Fresh install of historical v1 uses commit v1 scripts and records v1 provenance.
    let report = PortableInstaller::new(options.clone())
        .unwrap()
        .install_requests(
            &root,
            bucket_store.repository().unwrap(),
            vec![InstallRequest::Historical(Box::new(v1))],
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(report.failed_requests(), 0, "{report:?}");
    let installed_v1 = root.find("app").unwrap().unwrap();
    assert_eq!(installed_v1.record.version, "1.0");
    assert_eq!(
        installed_v1
            .record
            .source_identity
            .as_ref()
            .and_then(|id| id.revision.as_deref()),
        Some(rev_v1.as_str())
    );
    assert_eq!(
        fs::read_to_string(fixture.path().join("logs/install.log")).unwrap(),
        "script-v1"
    );
    fs::write(root.path().join("persist/app/data/note.txt"), b"keep-me").unwrap();

    // Update to v2 and clean up v1 so v1 is no longer locally retained.
    let updated = PortableInstaller::new(options.clone())
        .unwrap()
        .update_requests(
            &root,
            bucket_store.repository().unwrap(),
            vec![UpdateRequest::Package(pkg_spec.clone())],
            UpdateOptions::default(),
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(updated.updated_count(), 1, "{updated:?}");
    assert_eq!(root.find("app").unwrap().unwrap().record.version, "2.0");
    root.cleanup(Some(&["app".to_owned()])).unwrap();
    assert!(matches!(
        root.select_generation("app", "1.0"),
        Err(dokan_core::StateError::VersionNotRetained { .. })
    ));

    // Re-requesting already active v2 fails cleanly.
    let v2 = bucket_store
        .load_historical_manifest(&pkg_spec, "2.0", &cancel)
        .unwrap();
    let dup = PortableInstaller::new(options.clone())
        .unwrap()
        .install_requests(
            &root,
            bucket_store.repository().unwrap(),
            vec![InstallRequest::Historical(Box::new(v2))],
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(dup.failed_requests(), 1);
    assert!(matches!(
        dup.requests[0],
        Err(InstallError::State(
            dokan_core::StateError::AlreadyInstalled { .. }
        ))
    ));

    // Held package rejects historical replacement.
    root.set_held("app", true).unwrap();
    let v1_held = bucket_store
        .load_historical_manifest(&pkg_spec, "1.0", &cancel)
        .unwrap();
    let held_res = PortableInstaller::new(options.clone())
        .unwrap()
        .install_requests(
            &root,
            bucket_store.repository().unwrap(),
            vec![InstallRequest::Historical(Box::new(v1_held))],
            &cancel,
        )
        .await
        .unwrap();
    assert!(matches!(
        held_res.requests[0],
        Err(InstallError::State(dokan_core::StateError::Held { .. }))
    ));
    root.set_held("app", false).unwrap();

    // Conflicting versions in the same batch are rejected.
    let v1_a = bucket_store
        .load_historical_manifest(&pkg_spec, "1.0", &cancel)
        .unwrap();
    let v2_b = bucket_store
        .load_historical_manifest(&pkg_spec, "2.0", &cancel)
        .unwrap();
    let conflict = PortableInstaller::new(options.clone())
        .unwrap()
        .install_requests(
            &root,
            bucket_store.repository().unwrap(),
            vec![
                InstallRequest::Historical(Box::new(v1_a)),
                InstallRequest::Historical(Box::new(v2_b)),
            ],
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(conflict.failed_requests(), 2);

    // Replace active v2 with non-retained historical v1, keeping persist and retaining v2.
    let v1_replace = bucket_store
        .load_historical_manifest(&pkg_spec, "1.0", &cancel)
        .unwrap();
    let replaced = PortableInstaller::new(options.clone())
        .unwrap()
        .install_requests(
            &root,
            bucket_store.repository().unwrap(),
            vec![InstallRequest::Historical(Box::new(v1_replace))],
            &cancel,
        )
        .await
        .unwrap();
    assert_eq!(replaced.failed_requests(), 0, "{replaced:?}");
    let now_v1 = root.find("app").unwrap().unwrap();
    assert_eq!(now_v1.record.version, "1.0");
    assert_eq!(
        fs::read(root.path().join("persist/app/data/note.txt")).unwrap(),
        b"keep-me"
    );
    assert_eq!(
        fs::read_to_string(fixture.path().join("logs/install.log")).unwrap(),
        "script-v1"
    );
    assert_eq!(
        root.select_generation("app", "2.0").unwrap().record.version,
        "2.0"
    );
    assert_eq!(
        root.select_generation("app", "1.0").unwrap().record.version,
        "1.0"
    );

    // Uninstall verifies post_uninstall sees the retained v1 bucket script.
    PortableInstaller::new(options)
        .unwrap()
        .uninstall(&root, "app", false, &cancel)
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(fixture.path().join("logs/uninstall.log")).unwrap(),
        "script-v1"
    );
    server.abort();
}
