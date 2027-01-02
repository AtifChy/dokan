use std::{
    fs,
    io::{self, Write},
    sync::{Arc, Mutex},
};

use dokan_core::{
    Architecture, BucketSource, BucketStore, CancellationToken, CatalogLimits, InstallOptions,
    InstallStore, LoadedManifest, PortableInstaller, ProxyPolicy,
};
use sha2::Digest;
use tracing::{Instrument, instrument::WithSubscriber};
use tracing_subscriber::{filter::Targets, fmt::MakeWriter, prelude::*};

#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Output {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Output {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Capture the existing diagnostic level used by privacy and Git progress checks.
fn subscriber(output: Output) -> impl tracing::Subscriber + Send + Sync {
    subscriber_at(output, tracing::level_filters::LevelFilter::DEBUG)
}

/// Capture a selected severity without relying on the process-global subscriber.
fn subscriber_at(
    output: Output,
    level: tracing::level_filters::LevelFilter,
) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::registry()
        .with(Targets::new().with_target("dokan_core", level))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .without_time()
                .with_target(true)
                .with_writer(output),
        )
}

#[test]
fn search_diagnostics_include_module_and_bucket_without_recipe_contents() {
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("recipes");
    fs::create_dir(&source).unwrap();
    fs::write(
        source.join("tool.json"),
        r#"{"version":"1","post_install":"private-script-text"}"#,
    )
    .unwrap();
    let store = BucketStore::new(fixture.path().join("root"));
    let output = Output::default();
    tracing::subscriber::with_default(subscriber(output.clone()), || {
        tracing::debug!(target: "other_crate", "unrelated event");
        store
            .add("local", BucketSource::Local { path: source })
            .unwrap();
        for _ in 0..2 {
            let result = store.search_cached(None, CatalogLimits::default()).unwrap();
            assert_eq!(result.report.matches.len(), 1);
        }
    });
    let text = output.text();
    assert!(text.contains("dokan_core::buckets"), "{text}");
    assert!(text.contains("bucket=local"), "{text}");
    assert!(text.contains("hits=1"), "{text}");
    assert!(!text.contains("private-script-text"));
    assert!(!text.contains("unrelated event"));
    assert!(!text.contains(fixture.path().to_str().unwrap()));
}

#[test]
fn git_bucket_logs_transfer_checkout_and_refresh_phases_without_source_paths() {
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("private-upstream");
    let mut options = git2::RepositoryInitOptions::new();
    options.initial_head("main").unwrap();
    let repo = git2::Repository::init_opts(&source, &options).unwrap();
    repo.config()
        .unwrap()
        .set_bool("core.autocrlf", false)
        .unwrap();
    fs::create_dir(source.join("bucket")).unwrap();
    let commit = |version: &str| {
        fs::write(
            source.join("bucket/tool.json"),
            format!(r#"{{"version":"{version}","post_install":"private-script-text"}}"#),
        )
        .unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_path(std::path::Path::new("bucket/tool.json"))
            .unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let signature =
            git2::Signature::new("Fixture", "fixture@example.invalid", &git2::Time::new(1, 0))
                .unwrap();
        let parent = repo.head().ok().map(|head| head.peel_to_commit().unwrap());
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            "fixture",
            &tree,
            &parent.iter().collect::<Vec<_>>(),
        )
        .unwrap();
    };
    commit("1");
    let store = BucketStore::new(fixture.path().join("root"));
    let output = Output::default();
    tracing::subscriber::with_default(subscriber(output.clone()), || {
        store
            .add(
                "main",
                BucketSource::Git {
                    repository: source.clone(),
                },
            )
            .unwrap();
        commit("2");
        store.update("main").unwrap();
        store.update("main").unwrap();
    });
    let text = output.text();
    let mut remaining = text.as_str();
    for phase in [
        "Cloning bucket",
        "Receiving objects:",
        "Checking bucket tree",
        "Bucket tree checked",
        "Checking out bucket",
        "Checking out files:",
        "Bucket clone complete",
        "Fetching bucket",
        "Bucket fetch complete",
        "Bucket fast-forward complete",
        "Bucket is up to date",
    ] {
        let index = remaining
            .find(phase)
            .unwrap_or_else(|| panic!("missing phase {phase}: {text}"));
        remaining = &remaining[index + phase.len()..];
    }
    for line in text
        .lines()
        .filter(|line| line.contains("Receiving objects:") || line.contains("Checking out files:"))
    {
        assert!(line.contains("bucket=main"), "{line}");
    }
    assert!(text.contains("Git transfer complete:"), "{text}");
    for phase in [
        "Bucket workspace fingerprinted",
        "Bucket fetch and checkout finished",
        "Bucket publication finished",
        "Bucket private tree cleaned",
        "Bucket transaction settled",
    ] {
        let line = text
            .lines()
            .find(|line| line.contains(phase))
            .unwrap_or_else(|| panic!("missing {phase}: {text}"));
        assert!(
            line.contains("elapsed_ms=") && line.contains("bucket=main"),
            "{line}"
        );
    }
    assert!(text.contains('%'), "{text}");
    assert!(text.contains(" B") || text.contains(" KiB"), "{text}");
    assert!(!text.contains("private-upstream"));
    assert!(!text.contains("private-script-text"));
    assert!(!text.contains("file://"));
    let package = store
        .repository()
        .unwrap()
        .load(&"main/tool".parse().unwrap())
        .unwrap();
    assert_eq!(package.manifest().manifest().version, "2");
}

#[tokio::test]
async fn install_diagnostics_keep_async_and_blocking_context_without_download_secrets() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/tool.txt?token=private-download-token",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(|| async { "private-payload" }),
        )
        .await
        .unwrap();
    });
    for level in [
        tracing::level_filters::LevelFilter::INFO,
        tracing::level_filters::LevelFilter::DEBUG,
        tracing::level_filters::LevelFilter::TRACE,
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(&fixture.path().join("state")).unwrap();
        let hash = hex::encode(sha2::Sha256::digest(b"private-payload"));
        let document =
            serde_json::to_vec(&serde_json::json!({"version":"1", "url":url, "hash":hash}))
                .unwrap();
        let mut sources = Vec::new();
        for name in ["first", "second"] {
            let path = fixture.path().join(format!("{name}.json"));
            fs::write(&path, &document).unwrap();
            sources.push((path, LoadedManifest::from_slice(name, &document).unwrap()));
        }
        let mut options = InstallOptions::new(Architecture::X64);
        options.downloads.proxy = ProxyPolicy::Disabled;
        let mut installer = PortableInstaller::new(options).unwrap();
        let output = Output::default();
        async {
            let caller = tracing::info_span!(target: "dokan_core", "caller", operation = 73);
            async {
                let results = installer.install_loaded(&root, sources, &CancellationToken::new()).await.unwrap();
                assert!(results.iter().all(|result| result.result.is_ok()));
                let record = &results[0].result.as_ref().unwrap().record;
                let removal = root
                    .path()
                    .join(format!("state/install/journals/removals/{}.json", record.name));
                fs::create_dir_all(removal.parent().unwrap()).unwrap();
                fs::write(removal, serde_json::to_vec(&serde_json::json!({
                    "schema_version":record.schema_version, "operation":"uninstall", "name":record.name, "generation":record.generation, "purge":false
                })).unwrap()).unwrap();
                assert!(root.recover().unwrap());
            }.instrument(caller).await;
        }.with_subscriber(subscriber_at(output.clone(), level)).await;
        let text = output.text();
        for event in ["Download complete", "Package staged", "Package activated"] {
            let lines: Vec<_> = text.lines().filter(|line| line.contains(event)).collect();
            assert_eq!(lines.len(), 2, "{level}: {text}");
            assert!(
                lines.iter().all(|line| line.contains("INFO")
                    && line.contains("operation=73")
                    && line.contains("install_batch")),
                "{level}: {text}"
            );
        }
        for event in [
            "Starting downloads",
            "Downloads complete",
            "Installation finished",
        ] {
            assert!(
                text.lines()
                    .any(|line| line.contains(event) && line.contains("INFO")),
                "{level}: {text}"
            );
        }
        assert_eq!(
            text.contains("Package ready for download"),
            level >= tracing::level_filters::LevelFilter::DEBUG,
            "{level}: {text}"
        );
        assert_eq!(
            text.contains("Artifact cache miss"),
            level >= tracing::level_filters::LevelFilter::DEBUG,
            "{level}: {text}"
        );
        assert_eq!(
            text.contains("Sending download request"),
            level == tracing::level_filters::LevelFilter::TRACE,
            "{level}: {text}"
        );
        assert!(
            text.lines()
                .any(|line| line.contains("WARN") && line.contains("Recovering package removal")),
            "{level}: {text}"
        );
        for name in ["first", "second"] {
            assert!(
                text.lines().any(|line| line.contains("Package staged")
                    && line.contains(&format!("package={name}"))),
                "{level}: {text}"
            );
        }
        assert!(!text.contains("private-download-token"));
        assert!(!text.contains("private-payload"));
        assert!(!text.contains("http://"));
    }
    server.abort();
}

/// Info-level bucket milestones must retain identity while hiding transfer and tree diagnostics.
#[test]
fn info_bucket_events_keep_identity_and_do_not_enable_debug_details() {
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("recipes");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("tool.json"), br#"{"version":"1"}"#).unwrap();
    let store = BucketStore::new(fixture.path().join("root"));
    let output = Output::default();
    tracing::subscriber::with_default(
        subscriber_at(output.clone(), tracing::level_filters::LevelFilter::INFO),
        || {
            store
                .add("local", BucketSource::Local { path: source })
                .unwrap();
            store.remove("local").unwrap();
        },
    );
    let text = output.text();
    for event in [
        "Adding bucket",
        "Bucket added",
        "Removing bucket",
        "Bucket removed",
    ] {
        assert!(
            text.lines().any(|line| line.contains("INFO")
                && line.contains(event)
                && line.contains("bucket=local")),
            "{text}"
        );
    }
    assert!(!text.contains(fixture.path().to_str().unwrap()));
}

/// Hook and removal milestones must be visible at info without exposing process details or script contents.
#[cfg(windows)]
#[tokio::test]
async fn info_hook_and_removal_events_keep_package_context_without_debug_details() {
    let path = std::env::var_os("PATH").unwrap();
    let engine = ["pwsh.exe", "powershell.exe"]
        .into_iter()
        .find_map(|name| {
            std::env::split_paths(&path)
                .map(|directory| directory.join(name))
                .find(|path| path.is_absolute() && path.is_file())
        })
        .expect("hook logging tests require PowerShell on PATH");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/tool.txt?secret=private-token",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().fallback(|| async { "private-payload" }),
        )
        .await
        .unwrap();
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&fixture.path().join("root")).unwrap();
    let manifest = fixture.path().join("hooked.json");
    fs::write(&manifest, serde_json::to_vec(&serde_json::json!({
        "version":"1", "url":url, "hash":hex::encode(sha2::Sha256::digest(b"private-payload")),
        "pre_install":"[IO.File]::WriteAllText(\"$dir/config\", 'private-config')", "persist":"config",
        "installer":{"script":"Write-Output 'private-script-output'"},
        "post_install":"Write-Output 'private-script-output'",
        "pre_uninstall":"Write-Output 'private-script-output'",
        "uninstaller":{"script":"Write-Output 'private-script-output'"},
        "post_uninstall":"Write-Output 'private-script-output'"
    })).unwrap()).unwrap();
    let mut options = InstallOptions::new(Architecture::X64);
    options.powershell = Some(engine);
    options.environment = std::env::vars_os().collect();
    options.execution_policy = dokan_core::PowerShellExecutionPolicy::Bypass;
    options.downloads.proxy = ProxyPolicy::Disabled;
    let output = Output::default();
    async {
        let mut installer = PortableInstaller::new(options).unwrap();
        installer
            .install(&root, vec![manifest], &CancellationToken::new())
            .await
            .unwrap()
            .pop()
            .unwrap()
            .result
            .unwrap();
        installer
            .uninstall(&root, "hooked", true, &CancellationToken::new())
            .await
            .unwrap();
    }
    .with_subscriber(subscriber_at(
        output.clone(),
        tracing::level_filters::LevelFilter::INFO,
    ))
    .await;
    server.abort();
    let text = output.text();
    for phase in [
        "pre_install",
        "installer",
        "post_install",
        "pre_uninstall",
        "uninstaller",
        "post_uninstall",
    ] {
        assert!(
            text.lines().any(|line| line.contains("INFO")
                && line.contains("Running PowerShell hook")
                && line.contains(&format!("phase=\"{phase}\""))
                && line.contains("package=hooked")),
            "{phase}: {text}"
        );
    }
    for event in ["Package activated", "Removing package", "Package removed"] {
        assert!(
            text.lines().any(|line| line.contains("INFO")
                && line.contains(event)
                && line.contains("package=hooked")),
            "{text}"
        );
    }
    for detail in [
        "DEBUG",
        "TRACE",
        "Starting managed process",
        "PowerShell session ready",
        "Applying persistence",
        "private-script",
        "private-config",
        "private-payload",
        "private-token",
        "http://",
    ] {
        assert!(!text.contains(detail), "{detail}: {text}");
    }
}
