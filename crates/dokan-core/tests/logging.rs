use dokan_core::{
    Architecture, BucketSource, BucketStore, CancellationToken, CatalogLimits, InstallOptions,
    InstallStore, LoadedManifest, PortableInstaller, ProxyPolicy,
};
use sha2::Digest;
use std::{
    fs,
    io::{self, Write},
    sync::{Arc, Mutex},
};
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

fn subscriber(output: Output) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::registry()
        .with("dokan_core=debug".parse::<Targets>().unwrap())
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
    options.initial_head("main");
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
    let fixture = tempfile::tempdir().unwrap();
    let root = InstallStore::initialize(&fixture.path().join("state")).unwrap();
    let hash = hex::encode(sha2::Sha256::digest(b"private-payload"));
    let document =
        serde_json::to_vec(&serde_json::json!({"version":"1", "url":url, "hash":hash})).unwrap();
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
        let caller = tracing::debug_span!(target: "dokan_core", "caller", operation = 73);
        async {
            let results = installer
                .install_loaded(&root, sources, &CancellationToken::new())
                .await
                .unwrap();
            assert!(results.iter().all(|result| result.result.is_ok()));
        }
        .instrument(caller)
        .await;
    }
    .with_subscriber(subscriber(output.clone()))
    .await;
    server.abort();
    let text = output.text();
    for event in [
        "Package ready for download",
        "Sending download request",
        "Package staged",
        "Package activated",
    ] {
        let lines: Vec<_> = text.lines().filter(|line| line.contains(event)).collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(
            lines
                .iter()
                .all(|line| line.contains("operation=73") && line.contains("install_batch")),
            "{text}"
        );
    }
    for name in ["first", "second"] {
        assert!(
            text.lines()
                .any(|line| line.contains("Package staged")
                    && line.contains(&format!("package={name}"))),
            "{text}"
        );
    }
    assert!(!text.contains("private-download-token"));
    assert!(!text.contains("private-payload"));
    assert!(!text.contains("http://"));
}
