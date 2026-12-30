//! Bounded snapshots of bucket manifests and script assets retained per generation.
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{StateError, fs as owned};

pub(super) const BUCKET_ASSETS_DIR: &str = "bucket-assets";
const BUCKET_SUBDIR: &str = "bucket";
const SCRIPTS_SUBDIR: &str = "scripts";
const MAX_ASSET_FILES: usize = 256;
const MAX_ASSET_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ASSET_DEPTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BucketSourceIdentity {
    pub bucket: String,
    pub source: String,
    pub revision: Option<String>,
    pub modern_layout: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedBucketAssets {
    pub bucket: String,
    pub modern_layout: bool,
    pub files: BTreeMap<PathBuf, String>,
}

/// Check structural bounds on retained asset metadata without touching the filesystem.
pub(super) fn valid_metadata(assets: &RetainedBucketAssets) -> bool {
    !assets.bucket.is_empty()
        && assets.files.len() <= MAX_ASSET_FILES
        && assets.files.iter().all(|(rel, digest)| {
            is_safe_relative(rel)
                && digest.len() == 64
                && digest.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

/// Snapshot the app manifest and relevant bucket scripts into the candidate generation.
pub(super) fn snapshot_for_generation(
    bucket_root: &Path,
    bucket_name: &str,
    app_name: &str,
    generation_dir: &Path,
) -> Result<Option<(BucketSourceIdentity, RetainedBucketAssets)>, StateError> {
    let store = crate::BucketStore::new(bucket_root);
    let Ok(records) = store.list() else {
        return Ok(None);
    };
    let Some(record) = records
        .iter()
        .find(|entry| entry.name.eq_ignore_ascii_case(bucket_name))
    else {
        return Ok(None);
    };
    let Ok(repository) = store.repository_from_records(std::slice::from_ref(record)) else {
        return Ok(None);
    };
    let Some(bucket) = repository.buckets().first() else {
        return Ok(None);
    };

    let checkout_root = bucket.checkout_directory();
    let manifest_dir = bucket.directory();
    let modern_layout = manifest_dir != checkout_root;
    let source = match &record.source {
        crate::BucketSource::Git { repository } => {
            dunce::simplified(repository).to_string_lossy().into_owned()
        }
        crate::BucketSource::Local { path } => path
            .canonicalize()
            .map(|resolved| dunce::simplified(&resolved).to_string_lossy().into_owned())
            .unwrap_or_else(|_| dunce::simplified(path).to_string_lossy().into_owned()),
    };
    let identity = BucketSourceIdentity {
        bucket: record.name.clone(),
        source,
        revision: record.revision.clone(),
        modern_layout,
    };

    let dest_root = generation_dir.join(BUCKET_ASSETS_DIR);
    owned::ensure_directory(&dest_root)?;
    let mut files = BTreeMap::new();
    let mut total_bytes = 0u64;

    let manifest_filename = format!("{app_name}.json");
    let manifest_src = manifest_dir.join(&manifest_filename);
    if let Some(meta) = owned::metadata(&manifest_src)?
        && meta.is_file()
    {
        let rel = if modern_layout {
            PathBuf::from(BUCKET_SUBDIR).join(&manifest_filename)
        } else {
            PathBuf::from(&manifest_filename)
        };
        copy_asset(
            &manifest_src,
            &dest_root,
            &rel,
            &mut files,
            &mut total_bytes,
        )?;
    }

    let scripts_src = checkout_root.join(SCRIPTS_SUBDIR);
    if let Some(meta) = owned::metadata(&scripts_src)? {
        if !meta.is_dir() {
            return Err(owned::invalid(
                &scripts_src,
                "bucket scripts entry is not an ordinary directory",
            ));
        }
        copy_scripts_dir(
            &scripts_src,
            &dest_root,
            app_name,
            &mut files,
            &mut total_bytes,
        )?;
    }

    let assets = RetainedBucketAssets {
        bucket: record.name.clone(),
        modern_layout,
        files,
    };
    Ok(Some((identity, assets)))
}

/// Verify every retained bucket asset against its recorded SHA-256 and stage an owned copy
/// so `post_uninstall` can still read assets after the package generation is removed.
pub(super) fn verify_retained(
    generation_dir: &Path,
    assets: &RetainedBucketAssets,
    work_dir: &Path,
) -> Result<crate::powershell::RetainedBucketDirectory, StateError> {
    if !valid_metadata(assets) {
        return Err(owned::invalid(
            generation_dir,
            "invalid retained bucket asset metadata",
        ));
    }
    let assets_dir = generation_dir.join(BUCKET_ASSETS_DIR);
    owned::directory(&assets_dir)?;
    let staged = tempfile::Builder::new()
        .prefix(".dokan-bucket-assets-")
        .tempdir_in(work_dir)
        .map_err(|source| owned::error("stage retained bucket assets", work_dir, source))?;

    let mut total_bytes = 0u64;
    for (rel, expected_sha256) in &assets.files {
        let path = resolve_checked_file(&assets_dir, rel)?;
        let meta = owned::metadata(&path)?
            .ok_or_else(|| owned::invalid(&path, "retained bucket asset is missing"))?;
        if !meta.is_file() {
            return Err(owned::invalid(
                &path,
                "retained bucket asset is not a regular file",
            ));
        }
        total_bytes = total_bytes
            .checked_add(meta.len())
            .filter(|&n| n <= MAX_ASSET_BYTES)
            .ok_or_else(|| {
                owned::invalid(&assets_dir, "retained bucket assets exceed size limit")
            })?;
        let bytes = owned::bytes(&path, MAX_ASSET_BYTES)?;
        if owned::digest(&bytes) != *expected_sha256 {
            return Err(owned::invalid(
                &path,
                "retained bucket asset integrity check failed",
            ));
        }
        let dest = staged.path().join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|source| {
                owned::error("create staged bucket asset directory", parent, source)
            })?;
        }
        owned::write_new(&dest, &bytes)?;
    }

    let checkout_root = staged.path().to_owned();
    let manifest_dir = if assets.modern_layout {
        checkout_root.join(BUCKET_SUBDIR)
    } else {
        checkout_root.clone()
    };
    Ok(crate::powershell::RetainedBucketDirectory {
        bucket: assets.bucket.clone(),
        checkout_root,
        manifest_dir,
        _keepalive: Some(std::sync::Arc::new(staged)),
    })
}

fn copy_scripts_dir(
    scripts_src: &Path,
    dest_root: &Path,
    app_name: &str,
    files: &mut BTreeMap<PathBuf, String>,
    total_bytes: &mut u64,
) -> Result<(), StateError> {
    for entry in fs::read_dir(scripts_src)
        .map_err(|source| owned::error("read bucket scripts", scripts_src, source))?
    {
        let entry =
            entry.map_err(|source| owned::error("read bucket scripts", scripts_src, source))?;
        let name = entry.file_name();
        let src_path = entry.path();
        let meta = owned::metadata(&src_path)?
            .ok_or_else(|| owned::invalid(&src_path, "bucket script entry disappeared"))?;
        if meta.is_file() {
            let rel = PathBuf::from(SCRIPTS_SUBDIR).join(&name);
            copy_asset(&src_path, dest_root, &rel, files, total_bytes)?;
        } else if meta.is_dir()
            && name
                .to_str()
                .is_some_and(|text| crate::fs_checks::ordinal_eq(text, app_name))
        {
            let rel_prefix = PathBuf::from(SCRIPTS_SUBDIR).join(&name);
            copy_dir_recursive(&src_path, dest_root, &rel_prefix, 1, files, total_bytes)?;
        }
    }
    Ok(())
}

fn copy_dir_recursive(
    src_dir: &Path,
    dest_root: &Path,
    rel_dir: &Path,
    depth: usize,
    files: &mut BTreeMap<PathBuf, String>,
    total_bytes: &mut u64,
) -> Result<(), StateError> {
    if depth > MAX_ASSET_DEPTH {
        return Err(owned::invalid(
            src_dir,
            "bucket script directory exceeds maximum depth",
        ));
    }
    for entry in fs::read_dir(src_dir)
        .map_err(|source| owned::error("read bucket script directory", src_dir, source))?
    {
        let entry = entry
            .map_err(|source| owned::error("read bucket script directory", src_dir, source))?;
        let name = entry.file_name();
        let src_path = entry.path();
        let meta = owned::metadata(&src_path)?
            .ok_or_else(|| owned::invalid(&src_path, "bucket script entry disappeared"))?;
        let rel = rel_dir.join(&name);
        if meta.is_file() {
            copy_asset(&src_path, dest_root, &rel, files, total_bytes)?;
        } else if meta.is_dir() {
            copy_dir_recursive(&src_path, dest_root, &rel, depth + 1, files, total_bytes)?;
        } else {
            return Err(owned::invalid(
                &src_path,
                "unsupported entry in bucket script directory",
            ));
        }
    }
    Ok(())
}

fn copy_asset(
    src: &Path,
    dest_root: &Path,
    rel: &Path,
    files: &mut BTreeMap<PathBuf, String>,
    total_bytes: &mut u64,
) -> Result<(), StateError> {
    if !is_safe_relative(rel) {
        return Err(owned::invalid(rel, "unsafe retained bucket asset path"));
    }
    if files.len() >= MAX_ASSET_FILES {
        return Err(owned::invalid(
            src,
            "retained bucket assets exceed file count limit",
        ));
    }
    let meta =
        owned::metadata(src)?.ok_or_else(|| owned::invalid(src, "bucket asset disappeared"))?;
    *total_bytes = total_bytes
        .checked_add(meta.len())
        .filter(|&n| n <= MAX_ASSET_BYTES)
        .ok_or_else(|| owned::invalid(src, "retained bucket assets exceed size limit"))?;
    let bytes = owned::bytes(src, MAX_ASSET_BYTES)?;
    let digest = owned::digest(&bytes);
    let dest = dest_root.join(rel);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|source| owned::error("create retained asset directory", parent, source))?;
    }
    owned::write_new(&dest, &bytes)?;
    files.insert(rel.to_owned(), digest);
    Ok(())
}

fn is_safe_relative(path: &Path) -> bool {
    let mut depth = 0usize;
    for component in path.components() {
        if !matches!(component, Component::Normal(_)) {
            return false;
        }
        depth += 1;
        if depth > MAX_ASSET_DEPTH {
            return false;
        }
    }
    depth > 0
}

fn resolve_checked_file(root: &Path, rel: &Path) -> Result<PathBuf, StateError> {
    let mut current = root.to_owned();
    let count = rel.components().count();
    for (index, component) in rel.components().enumerate() {
        let Component::Normal(part) = component else {
            return Err(owned::invalid(rel, "unsafe retained bucket asset path"));
        };
        current.push(part);
        let meta = owned::metadata(&current)?
            .ok_or_else(|| owned::invalid(&current, "retained bucket asset is missing"))?;
        if index + 1 < count && !meta.is_dir() {
            return Err(owned::invalid(
                &current,
                "retained bucket asset parent is not a directory",
            ));
        }
    }
    Ok(current)
}
