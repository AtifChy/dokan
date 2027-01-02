//! Scoopfile JSON model, bounded UTF-8/UTF-16 reader, export builder, and import planning helpers.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    Architecture, BucketRecord, BucketSource, InstallScope, InstalledPackage, InstalledRecord,
    MAX_BUCKETS, config::Config,
};

pub const MAX_SCOOPFILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_SCOOPFILE_APPS: usize = 4096;
pub const MAX_IMPORT_BATCH: usize = 64;

/// Errors produced when reading, decoding, or bounding a Scoopfile.
#[derive(Debug, thiserror::Error)]
pub enum ScoopfileError {
    #[error("could not fetch Scoopfile: {0}")]
    Remote(#[from] Box<crate::RemoteManifestError>),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("Scoopfile exceeds its size or entry-count limit")]
    Limit,
    #[error("invalid Scoopfile '{}': {source}", dunce::simplified(path).display())]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Exported Scoop-compatible JSON document listing registered buckets and installed apps.
#[derive(Debug, Serialize)]
pub struct Scoopfile {
    pub buckets: Vec<ScoopfileBucket>,
    pub apps: Vec<ScoopfileApp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Config>,
}

/// Exported bucket entry using Scoop's capitalized field names.
#[derive(Debug, Serialize)]
pub struct ScoopfileBucket {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Source")]
    pub source: String,
    #[serde(rename = "Updated")]
    pub updated: String,
    #[serde(rename = "Manifests")]
    pub manifests: usize,
}

/// Exported installed app entry using Scoop's capitalized field names.
#[derive(Debug, Serialize)]
pub struct ScoopfileApp {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Version")]
    pub version: String,
    #[serde(rename = "Source")]
    pub source: String,
    #[serde(rename = "Updated")]
    pub updated: String,
    #[serde(rename = "Info")]
    pub info: String,
}

/// Deserialized Scoopfile input read from disk.
#[derive(Debug, Deserialize)]
pub struct ImportScoopfile {
    #[serde(default)]
    pub buckets: Vec<ImportBucket>,
    #[serde(default)]
    pub apps: Vec<ImportApp>,
    #[serde(default)]
    pub config: Option<Config>,
}

/// Bucket record declared in an imported Scoopfile.
#[derive(Debug, Deserialize)]
pub struct ImportBucket {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Source")]
    pub source: String,
}

/// App record declared in an imported Scoopfile.
#[derive(Debug, Deserialize)]
pub struct ImportApp {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Version")]
    pub version: String,
    #[serde(rename = "Source")]
    pub source: String,
    #[serde(rename = "Info", default)]
    pub info: String,
}

/// Resolved source kind for an imported app entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportAppSource {
    Bucket(String),
    Historical(String),
    Local(PathBuf),
}

/// Validated Scoopfile app queued for installation or hold restoration.
#[derive(Debug, Clone)]
pub struct PlannedImportApp {
    pub name: String,
    pub source: ImportAppSource,
    pub architecture: Option<Architecture>,
    pub global: bool,
    pub held: bool,
}

/// Homogeneous scope and architecture batch bounded by `MAX_IMPORT_BATCH`.
#[derive(Debug, Clone)]
pub struct ImportBatch {
    pub global: bool,
    pub architecture: Option<Architecture>,
    pub apps: Vec<PlannedImportApp>,
}

/// Return the default architecture matching the current build target.
pub fn host_architecture() -> Option<Architecture> {
    match std::env::consts::ARCH {
        "x86_64" => Some(Architecture::X64),
        "x86" => Some(Architecture::X86),
        "aarch64" => Some(Architecture::Arm64),
        _ => None,
    }
}

/// Build a sorted Scoop-compatible export document from buckets, manifest counts, and apps.
pub fn build_scoopfile(
    buckets: Vec<BucketRecord>,
    counts: &HashMap<String, usize>,
    mut apps: Vec<(InstalledPackage, bool)>,
    default_architecture: Option<Architecture>,
) -> Scoopfile {
    apps.sort_by(|(left, left_global), (right, right_global)| {
        left.record
            .name
            .cmp(&right.record.name)
            .then_with(|| left_global.cmp(right_global))
    });
    Scoopfile {
        buckets: buckets
            .into_iter()
            .map(|bucket| export_bucket(bucket, counts))
            .collect(),
        apps: apps
            .into_iter()
            .map(|(package, is_global)| export_app(package, is_global, default_architecture))
            .collect(),
        config: None,
    }
}

/// Read and decode a bounded Scoopfile, normalizing UTF-8 and UTF-16 BOMs.
pub fn read_scoopfile(path: &Path) -> Result<ImportScoopfile, ScoopfileError> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_SCOOPFILE_BYTES + 1).read_to_end(&mut bytes)?;
    decode_scoopfile(path, &bytes)
}

/// Fetch a Scoopfile without requiring a package filename or exposing URL secrets.
pub async fn fetch_scoopfile(
    input: &str,
    cancel: &crate::CancellationToken,
) -> Result<ImportScoopfile, ScoopfileError> {
    use crate::manifest::remote::{document_url, fetch_document};

    let url = document_url(input).map_err(Box::new)?;
    let bytes = fetch_document(url, MAX_SCOOPFILE_BYTES, cancel)
        .await
        .map_err(Box::new)?;
    decode_scoopfile(Path::new("remote Scoopfile"), &bytes)
}

/// Enforce identical size, encoding and entry limits for local and remote inputs.
fn decode_scoopfile(path: &Path, bytes: &[u8]) -> Result<ImportScoopfile, ScoopfileError> {
    if bytes.len() as u64 > MAX_SCOOPFILE_BYTES {
        return Err(ScoopfileError::Limit);
    }
    let decoded = decode_json_bytes(bytes).map_err(|source| ScoopfileError::Json {
        path: path.to_owned(),
        source,
    })?;
    let input: ImportScoopfile =
        serde_json::from_slice(&decoded).map_err(|source| ScoopfileError::Json {
            path: path.to_owned(),
            source,
        })?;
    if input.buckets.len() > MAX_BUCKETS || input.apps.len() > MAX_SCOOPFILE_APPS {
        return Err(ScoopfileError::Limit);
    }
    Ok(input)
}

/// Resolve bucket, generated version and local manifest entries before batching.
pub fn resolve_import_app_source(
    app: &ImportApp,
    buckets: &[BucketRecord],
    unavailable: &HashSet<String>,
) -> Result<ImportAppSource, &'static str> {
    if !crate::package::valid_component(&app.name) {
        return Err("invalid app name");
    }
    if app.source.eq_ignore_ascii_case("<auto-generated>") {
        let version = &app.version;
        if version.is_empty()
            || version.trim() != version
            || version.bytes().any(|byte| byte.is_ascii_control())
            || version.contains(['/', '\\'])
            || version.to_ascii_lowercase().ends_with(".json")
        {
            return Err("invalid generated package version");
        }
        return Ok(ImportAppSource::Historical(version.clone()));
    }
    if app.source.contains("://") {
        return Err("remote manifest sources are not supported");
    }
    if let Some(bucket) = buckets
        .iter()
        .find(|bucket| bucket.name.eq_ignore_ascii_case(&app.source))
    {
        if unavailable.contains(&bucket.name.to_ascii_lowercase()) {
            return Err("source bucket could not be imported");
        }
        return Ok(ImportAppSource::Bucket(bucket.name.clone()));
    }
    if unavailable.contains(&app.source.to_ascii_lowercase()) {
        return Err("source bucket could not be imported");
    }
    let path = PathBuf::from(&app.source);
    let path_like = path.is_absolute()
        || path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        || app.source.starts_with('.')
        || app.source.contains(['/', '\\']);
    if path_like {
        return Ok(ImportAppSource::Local(path));
    }
    Err("source is not a registered bucket or a local manifest path")
}

/// Convert an exported bucket source string into a local reference or Git repository source.
pub fn bucket_source_from_export(source: &str) -> BucketSource {
    let path = PathBuf::from(source);
    if path.is_dir() {
        BucketSource::Local { path }
    } else {
        BucketSource::Git { repository: path }
    }
}

/// Compare an imported source string with an existing bucket registration without mutating it.
pub fn same_bucket_source(record: &BucketRecord, source: &str) -> bool {
    match &record.source {
        BucketSource::Git { repository } => {
            repository == Path::new(source)
                || (repository.exists()
                    && Path::new(source).exists()
                    && same_path(repository, Path::new(source)))
        }
        BucketSource::Local { path } => same_path(path, Path::new(source)),
    }
}

/// Generated entries identify a bucket installation by version without naming its bucket.
pub fn same_app_source(record: &InstalledRecord, source: &ImportAppSource) -> bool {
    match source {
        ImportAppSource::Historical(version) => {
            record.bucket.is_some() && record.version == *version
        }
        ImportAppSource::Bucket(bucket) => record
            .bucket
            .as_deref()
            .is_some_and(|installed| installed.eq_ignore_ascii_case(bucket)),
        ImportAppSource::Local(path) => {
            record.bucket.is_none() && same_path(&record.source_manifest, path)
        }
    }
}

/// Parse an optional Scoop architecture marker from the comma-separated `Info` field.
pub fn parse_import_architecture(info: &str) -> Result<Option<Architecture>, &'static str> {
    let markers = info
        .split(',')
        .map(str::trim)
        .filter_map(|value| match value.to_ascii_lowercase().as_str() {
            "32bit" => Some(Architecture::X86),
            "64bit" => Some(Architecture::X64),
            "arm64" => Some(Architecture::Arm64),
            _ => None,
        })
        .collect::<Vec<_>>();
    match markers.as_slice() {
        [] => Ok(None),
        [architecture] => Ok(Some(*architecture)),
        _ => Err("Info contains conflicting architecture markers"),
    }
}

/// Report whether the comma-separated `Info` field contains `expected` case-insensitively.
pub fn has_info_marker(info: &str, expected: &str) -> bool {
    info.split(',')
        .any(|value| value.trim().eq_ignore_ascii_case(expected))
}

/// Return a case-insensitive identity string for deduplicating imported app entries.
pub fn import_source_identity(source: &ImportAppSource) -> String {
    match source {
        ImportAppSource::Historical(version) => format!("historical:{version}"),
        ImportAppSource::Bucket(bucket) => format!("bucket:{}", bucket.to_ascii_lowercase()),
        ImportAppSource::Local(path) => {
            format!("local:{}", path.to_string_lossy().to_ascii_lowercase())
        }
    }
}

/// Group pending imports into deterministic batches bounded by `MAX_IMPORT_BATCH`.
pub fn plan_import_batches(pending: Vec<PlannedImportApp>) -> Vec<ImportBatch> {
    let mut batches: Vec<ImportBatch> = Vec::new();
    for package in pending {
        if batches.last().is_none_or(|batch| {
            batch.global != package.global
                || batch.architecture != package.architecture
                || batch.apps.len() >= MAX_IMPORT_BATCH
        }) {
            batches.push(ImportBatch {
                global: package.global,
                architecture: package.architecture,
                apps: Vec::new(),
            });
        }
        batches
            .last_mut()
            .expect("a batch was just created")
            .apps
            .push(package);
    }
    batches
}

fn export_bucket(bucket: BucketRecord, counts: &HashMap<String, usize>) -> ScoopfileBucket {
    let source = match bucket.source {
        BucketSource::Git { repository } => repository,
        BucketSource::Local { path } => path,
    };
    ScoopfileBucket {
        name: bucket.name.clone(),
        source: source.to_string_lossy().into_owned(),
        updated: bucket
            .updated_at
            .map_or_else(String::new, |value| value.to_string()),
        manifests: counts
            .get(&bucket.name.to_ascii_lowercase())
            .copied()
            .unwrap_or_default(),
    }
}

fn export_app(
    package: InstalledPackage,
    is_global: bool,
    default_architecture: Option<Architecture>,
) -> ScoopfileApp {
    let record = package.record;
    let mut markers = Vec::new();
    if is_global || record.scope == InstallScope::Global {
        markers.push("Global install");
    }
    if Some(record.architecture) != default_architecture {
        markers.push(record.architecture.as_str());
    }
    if record.held {
        markers.push("Held package");
    }
    ScoopfileApp {
        name: record.name,
        version: record.version,
        source: record
            .bucket
            .unwrap_or_else(|| record.source_manifest.to_string_lossy().into_owned()),
        updated: record
            .updated_at
            .map_or_else(String::new, |value| value.to_string()),
        info: markers.join(", "),
    }
}

fn decode_json_bytes(bytes: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, serde_json::Error> {
    use std::borrow::Cow;
    if let Some(bytes) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return Ok(Cow::Borrowed(bytes));
    }
    let (little_endian, bytes) = if let Some(bytes) = bytes.strip_prefix(&[0xff, 0xfe]) {
        (Some(true), bytes)
    } else if let Some(bytes) = bytes.strip_prefix(&[0xfe, 0xff]) {
        (Some(false), bytes)
    } else {
        (None, bytes)
    };
    let Some(little_endian) = little_endian else {
        return Ok(Cow::Borrowed(bytes));
    };
    if !bytes.len().is_multiple_of(2) {
        return Err(serde_json::Error::io(io::Error::new(
            io::ErrorKind::InvalidData,
            "UTF-16 input has an odd byte count",
        )));
    }
    let words = bytes.as_chunks::<2>().0.iter().map(|pair| {
        if little_endian {
            u16::from_le_bytes([pair[0], pair[1]])
        } else {
            u16::from_be_bytes([pair[0], pair[1]])
        }
    });
    let text = char::decode_utf16(words)
        .collect::<Result<String, _>>()
        .map_err(|error| {
            serde_json::Error::io(io::Error::new(io::ErrorKind::InvalidData, error))
        })?;
    Ok(Cow::Owned(text.into_bytes()))
}

fn same_path(left: &Path, right: &Path) -> bool {
    left.canonicalize()
        .ok()
        .zip(right.canonicalize().ok())
        .is_some_and(|(left, right)| left == right)
        || left == right
}

#[cfg(test)]
mod tests {
    /// A generated entry must stay a version request when passed to the install resolver.
    #[test]
    fn generated_entries_cannot_select_a_manifest_path() {
        for version in ["", " 1", "1\n", "../other", "a\\b", "1.JsOn"] {
            let app = ImportApp {
                name: "app".into(),
                source: "<auto-generated>".into(),
                version: version.into(),
                info: String::new(),
            };
            assert!(resolve_import_app_source(&app, &[], &HashSet::new()).is_err());
        }
    }

    use std::collections::BTreeMap;

    use super::*;
    use crate::IntegrationTargets;

    #[test]
    fn scoopfile_reader_decodes_utf8_and_windows_powershell_utf16_boms() {
        let json = r#"{"buckets":[],"apps":[]}"#;
        assert_eq!(
            decode_json_bytes(&[&[0xef, 0xbb, 0xbf][..], json.as_bytes()].concat())
                .unwrap()
                .as_ref(),
            json.as_bytes()
        );
        for little_endian in [true, false] {
            let mut bytes = if little_endian {
                vec![0xff, 0xfe]
            } else {
                vec![0xfe, 0xff]
            };
            for unit in json.encode_utf16() {
                bytes.extend(if little_endian {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            assert_eq!(decode_json_bytes(&bytes).unwrap().as_ref(), json.as_bytes());
        }
    }

    #[test]
    fn architecture_markers_and_source_identity_are_handled_consistently() {
        assert_eq!(
            parse_import_architecture("Held package, 64bit").unwrap(),
            Some(Architecture::X64)
        );
        assert!(parse_import_architecture("32bit, 64bit").is_err());
        assert!(has_info_marker(
            "Global install, Held package",
            "global install"
        ));
        assert_eq!(
            import_source_identity(&ImportAppSource::Bucket("Main".to_owned())),
            "bucket:main"
        );
    }

    #[test]
    fn imported_config_ignores_unknown_keys_and_validates_supported_values() {
        let input: ImportScoopfile = serde_json::from_str(
            r#"{"config":{"bucket_update_interval":30,"header_gap":false,"use_dokan_path":false,"gh_token":"do-not-export"},"buckets":[],"apps":[]}"#,
        )
        .unwrap();
        let config = input.config.unwrap();
        assert_eq!(config.bucket_update_interval, Some(30));
        assert_eq!(config.header_gap, Some(false));
        assert_eq!(config.use_dokan_path, Some(false));
        assert!(config.bucket_update_workers.is_none());
        assert!(
            serde_json::from_str::<ImportScoopfile>(
                r#"{"config":{"bucket_update_workers":33},"buckets":[],"apps":[]}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<ImportScoopfile>(
                r#"{"config":{"header_gap":"false"},"buckets":[],"apps":[]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn install_batches_stay_within_the_engine_request_limit() {
        let pending = (0..130)
            .map(|index| PlannedImportApp {
                name: format!("app-{index}"),
                source: ImportAppSource::Bucket("main".to_owned()),
                architecture: Some(Architecture::X64),
                global: false,
                held: false,
            })
            .collect();
        let batches = plan_import_batches(pending);
        assert_eq!(
            batches
                .iter()
                .map(|batch| batch.apps.len())
                .collect::<Vec<_>>(),
            [64, 64, 2]
        );
    }

    #[test]
    fn build_scoopfile_sorts_apps_and_formats_markers() {
        let make_pkg =
            |name: &str, arch: Architecture, held: bool, scope: InstallScope| InstalledPackage {
                record: InstalledRecord {
                    schema_version: 4,
                    scope,
                    name: name.to_owned(),
                    version: "1.0.0".to_owned(),
                    architecture: arch,
                    source_manifest: PathBuf::from("local.json"),
                    bucket: Some("main".to_owned()),
                    dependencies: Vec::new(),
                    independent: false,
                    held,
                    generation: "g1".to_owned(),
                    manifest_sha256: "0".repeat(64),
                    unverified_artifacts: Vec::new(),
                    shims: Vec::new(),
                    shim_launcher_sha256: None,
                    persistence: Vec::new(),
                    persist_permission: false,
                    environment_target: None,
                    environment: Vec::new(),
                    integration_targets: IntegrationTargets::default(),
                    shortcuts: Vec::new(),
                    module: None,
                    source_identity: None,
                    retained_bucket_assets: None,
                    extensions: BTreeMap::new(),
                    updated_at: None,
                },
                prefix: PathBuf::new(),
                payload: PathBuf::new(),
                shims_directory: PathBuf::new(),
                notices: Vec::new(),
                script_output: None,
                notes: Vec::new(),
            };
        let buckets = vec![BucketRecord {
            name: "main".to_owned(),
            source: BucketSource::Git {
                repository: PathBuf::from("https://example.invalid/main"),
            },
            revision: None,
            updated_at: None,
            synced_at: None,
        }];
        let counts = HashMap::from([("main".to_owned(), 42)]);
        let apps = vec![
            (
                make_pkg("zeta", Architecture::X86, true, InstallScope::Global),
                true,
            ),
            (
                make_pkg("alpha", Architecture::X64, false, InstallScope::User),
                false,
            ),
        ];
        let exported = build_scoopfile(buckets, &counts, apps, Some(Architecture::X64));
        assert_eq!(exported.buckets[0].manifests, 42);
        assert_eq!(exported.apps[0].name, "alpha");
        assert_eq!(exported.apps[0].info, "");
        assert_eq!(exported.apps[1].name, "zeta");
        assert_eq!(exported.apps[1].info, "Global install, 32bit, Held package");
    }
}
