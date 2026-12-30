use std::{fs, path::Path};

use serde_json::{Value, json};

/// Move recorded Git bucket sync timestamps outside the rest interval.
pub fn expire_bucket_sync(root: &Path) {
    let registry_path = root.join("state/buckets.json");
    let mut registry: Value = serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
    if let Some(buckets) = registry["buckets"].as_array_mut() {
        for bucket in buckets {
            if bucket["source"]["kind"] == "git" {
                bucket["synced_at"] = json!("2020-01-01T00:00:00Z");
            }
        }
    }
    fs::write(&registry_path, serde_json::to_vec(&registry).unwrap()).unwrap();
}
