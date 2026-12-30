use std::{
    collections::HashMap,
    fs,
    sync::{Arc, Mutex},
};

use dokan_core::{
    Architecture, InstallOptions, InstallStore, LocalRepository, PortableInstaller, ProxyPolicy,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Shared loopback repository and store fixture for dependency and update tests.
pub struct Fixture {
    pub directory: tempfile::TempDir,
    pub root: InstallStore,
    pub url: String,
    pub requests: Arc<Mutex<Vec<String>>>,
    pub bodies: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    initial_version: &'static str,
    pub server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    /// Serve controlled artifacts and own every installation path used by the test.
    pub async fn new(initial_version: &'static str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = InstallStore::initialize(&directory.path().join("root")).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let bodies = Arc::new(Mutex::new(HashMap::<String, Vec<u8>>::new()));
        let served = bodies.clone();
        let router = axum::Router::new().fallback(move |request: axum::extract::Request| {
            let path = request.uri().path().to_owned();
            seen.lock().unwrap().push(path.clone());
            let body = served.lock().unwrap().get(&path).cloned();
            async move {
                if let Some(body) = body {
                    body
                } else if path.contains("bad") {
                    b"bad".to_vec()
                } else {
                    b"abc".to_vec()
                }
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            directory,
            root,
            url,
            requests,
            bodies,
            initial_version,
            server,
        }
    }

    /// Build a recipe whose checked artifact comes only from the loopback fixture.
    pub fn write(&self, bucket: &str, name: &str, depends: Value) {
        let path = self.directory.path().join(bucket);
        fs::create_dir_all(&path).unwrap();
        let mut value = json!({
            "version": self.initial_version,
            "url": format!("{}/{name}.txt", self.url),
            "hash": hex::encode(Sha256::digest(b"abc")),
        });
        if !depends.is_null() {
            value["depends"] = depends;
        }
        fs::write(
            path.join(format!("{name}.json")),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
    }

    /// Preserve explicit bucket ordering without reading the user's registrations.
    pub fn repository(&self, buckets: &[&str]) -> LocalRepository {
        let mut repository = LocalRepository::new();
        for bucket in buckets {
            repository
                .add_bucket(bucket, self.directory.path().join(bucket))
                .unwrap();
        }
        repository
    }

    /// Disable proxies and caching unless the test specifically exercises cache reuse.
    pub fn installer(&self) -> PortableInstaller {
        let mut options = InstallOptions::new(Architecture::X64);
        options.downloads.proxy = ProxyPolicy::Disabled;
        options.cache = dokan_core::CacheMode::Bypass;
        PortableInstaller::new(options).unwrap()
    }

    /// Change one fixture property without reconstructing its other execution inputs.
    pub fn edit(&self, bucket: &str, name: &str, field: &str, value: Value) {
        let path = self
            .directory
            .path()
            .join(bucket)
            .join(format!("{name}.json"));
        let mut document: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        document[field] = value;
        fs::write(path, serde_json::to_vec(&document).unwrap()).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
