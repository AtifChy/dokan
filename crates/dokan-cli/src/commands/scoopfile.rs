use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use dokan_core::{
    Architecture, BucketRecord, BucketSource, BucketStore, InstallStore, InstalledPackage,
};
use serde::{Deserialize, Serialize};

use crate::{
    cli::{ExportArgs, InstallArgs},
    commands::diagnostic,
    error::CliError,
    progress::Progress,
};

const MAX_SCOOPFILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SCOOPFILE_APPS: usize = 4096;
const MAX_IMPORT_BATCH: usize = 64;

#[derive(Serialize)]
struct Scoopfile {
    buckets: Vec<ExportBucket>,
    apps: Vec<ExportApp>,
}

#[derive(Serialize)]
struct ExportBucket {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Source")]
    source: String,
    #[serde(rename = "Updated")]
    updated: String,
    #[serde(rename = "Manifests")]
    manifests: usize,
}

#[derive(Serialize)]
struct ExportApp {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Version")]
    version: String,
    #[serde(rename = "Source")]
    source: String,
    #[serde(rename = "Updated")]
    updated: String,
    #[serde(rename = "Info")]
    info: String,
}

#[derive(Deserialize)]
struct ImportFile {
    #[serde(default)]
    buckets: Vec<ImportBucket>,
    #[serde(default)]
    apps: Vec<ImportApp>,
}

#[derive(Deserialize)]
struct ImportBucket {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Source")]
    source: String,
}

#[derive(Deserialize)]
struct ImportApp {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Version")]
    _version: String,
    #[serde(rename = "Source")]
    source: String,
    #[serde(rename = "Info", default)]
    info: String,
}

#[derive(Clone)]
enum AppSource {
    Bucket(String),
    Local(PathBuf),
}

#[derive(Clone)]
struct PendingInstall {
    operand: OsString,
    architecture: Option<crate::cli::Architecture>,
    name: String,
    source: AppSource,
    global: bool,
    held: bool,
}

/// Export installed packages and buckets as Scoop-compatible JSON without writing configuration.
pub(crate) fn export(root: Option<PathBuf>, _args: ExportArgs) -> Result<(), CliError> {
    let root = crate::root::path(root)?;
    let buckets = BucketStore::new(&root).list()?;
    let counts: HashMap<_, _> = BucketStore::new(&root)
        .repository()?
        .manifest_counts(dokan_core::CatalogLimits::default())?
        .into_iter()
        .collect();
    let mut apps: Vec<(InstalledPackage, bool)> = installed_readonly(&root)?
        .into_iter()
        .map(|package| (package, false))
        .collect();
    if let Some((_, global_apps)) = crate::scope::global_packages_readonly() {
        apps.extend(global_apps.into_iter().map(|package| (package, true)));
    }
    apps.sort_by(|(left, left_global), (right, right_global)| {
        left.record
            .name
            .cmp(&right.record.name)
            .then_with(|| left_global.cmp(right_global))
    });
    let default_architecture = default_architecture();
    let file = Scoopfile {
        buckets: buckets
            .into_iter()
            .map(|bucket| export_bucket(bucket, &counts))
            .collect(),
        apps: apps
            .into_iter()
            .map(|(package, is_global)| export_app(package, is_global, default_architecture))
            .collect(),
    };
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &file)?;
    writeln!(stdout)?;
    Ok(())
}

/// Convert one registered source to Scoop's export field names and values.
fn export_bucket(bucket: BucketRecord, counts: &HashMap<String, usize>) -> ExportBucket {
    let source = match bucket.source {
        BucketSource::Git { repository } => repository,
        BucketSource::Local { path } => path,
    };
    ExportBucket {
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

/// Convert installed state to Scoop's app record, including a non-default architecture marker.
fn export_app(
    package: InstalledPackage,
    is_global: bool,
    default_architecture: Option<Architecture>,
) -> ExportApp {
    let record = package.record;
    let mut markers = Vec::new();
    if is_global || record.scope == dokan_core::InstallScope::Global {
        markers.push("Global install");
    }
    if Some(record.architecture) != default_architecture {
        markers.push(architecture_name(record.architecture));
    }
    if record.held {
        markers.push("Held package");
    }
    let info = markers.join(", ");
    ExportApp {
        name: record.name,
        version: record.version,
        source: record
            .bucket
            .unwrap_or_else(|| record.source_manifest.to_string_lossy().into_owned()),
        updated: record
            .updated_at
            .map_or_else(String::new, |value| value.to_string()),
        info,
    }
}

/// Import Scoopfile buckets and apps while preserving successful independent work.
pub(crate) fn import(
    root: Option<PathBuf>,
    scoopfile: OsString,
    powershell: Option<PathBuf>,
    progress: &Progress,
) -> Result<(), CliError> {
    let path = PathBuf::from(scoopfile);
    let input = read_scoopfile(&path)?;
    if input.buckets.len() > dokan_core::MAX_BUCKETS || input.apps.len() > MAX_SCOOPFILE_APPS {
        return Err(CliError::ScoopfileLimit);
    }

    let root = crate::root::path(root)?;
    let store = BucketStore::new(&root);
    let mut failures = 0;
    let mut unavailable_buckets = HashSet::new();
    let mut buckets = store.list()?;
    let mut attempted = HashMap::<String, String>::new();

    for bucket in input.buckets {
        let key = bucket.name.to_ascii_lowercase();
        if let Some(previous) = attempted.get(&key) {
            if previous == &bucket.source {
                continue;
            }
            failures += 1;
            unavailable_buckets.insert(key);
            diagnostic(
                progress,
                &format!(
                    "error: bucket '{}': conflicting sources in Scoopfile",
                    bucket.name
                ),
            )?;
            continue;
        }
        attempted.insert(key.clone(), bucket.source.clone());

        if let Some(existing) = buckets
            .iter()
            .find(|record| record.name.eq_ignore_ascii_case(&bucket.name))
        {
            if same_bucket_source(existing, &bucket.source) {
                continue;
            }
            failures += 1;
            unavailable_buckets.insert(key);
            diagnostic(
                progress,
                &format!(
                    "error: bucket '{}': registered source conflicts with Scoopfile",
                    bucket.name
                ),
            )?;
            continue;
        }

        let source = bucket_source(&bucket.source);
        match store.add(&bucket.name, source) {
            Ok(record) => {
                super::warnings(super::refresh_catalog(&store, &record.name))?;
                buckets.push(record);
            }
            Err(error) => {
                failures += 1;
                unavailable_buckets.insert(key);
                diagnostic(
                    progress,
                    &format!("error: could not add bucket '{}': {error}", bucket.name),
                )?;
            }
        }
    }

    let installed_user = installed_readonly(&root)?;
    let installed_global = crate::scope::global_packages_readonly()
        .map(|(_, packages)| packages)
        .unwrap_or_default();
    let mut seen_apps = HashMap::<(bool, String), String>::new();
    let mut pending = Vec::new();
    for app in input.apps {
        if app.name.trim().is_empty() || app.source.trim().is_empty() {
            failures += 1;
            diagnostic(progress, "error: Scoopfile app is missing Name or Source")?;
            continue;
        }
        let is_global = has_info(&app.info, "global install");
        let key = (is_global, app.name.to_ascii_lowercase());
        let source = match app_source(&app, &buckets, &unavailable_buckets) {
            Ok(source) => source,
            Err(reason) => {
                failures += 1;
                diagnostic(progress, &format!("error: {}: {reason}", app.name))?;
                continue;
            }
        };
        let identity = source_identity(&source);
        if let Some(previous) = seen_apps.get(&key) {
            if previous == &identity {
                progress.warning(&format!("Skipping duplicate import entry for {}", app.name));
            } else {
                failures += 1;
                diagnostic(
                    progress,
                    &format!("error: {}: conflicting sources in Scoopfile", app.name),
                )?;
            }
            continue;
        }
        seen_apps.insert(key, identity);

        let architecture = match app_architecture(&app.info) {
            Ok(architecture) => architecture,
            Err(reason) => {
                failures += 1;
                diagnostic(progress, &format!("error: {}: {reason}", app.name))?;
                continue;
            }
        };
        if is_global && let Err(error) = crate::scope::require_elevated("install") {
            failures += 1;
            diagnostic(progress, &format!("error: {}: {error}", app.name))?;
            continue;
        }
        if has_info(&app.info, "held package") {
            progress.warning(&format!(
                "{} is marked held in the Scoopfile; Dokan does not restore holds",
                app.name
            ));
        }
        if !app._version.is_empty() && matches!(&source, AppSource::Bucket(_)) {
            progress.warning(&format!(
                "{} requests version {}, but bucket imports install the current version",
                app.name, app._version
            ));
        }
        if let AppSource::Local(path) = &source
            && !path.is_file()
        {
            failures += 1;
            diagnostic(
                progress,
                &format!(
                    "error: {}: local manifest '{}' does not exist",
                    app.name,
                    path.display()
                ),
            )?;
            continue;
        }

        let installed = if is_global {
            &installed_global
        } else {
            &installed_user
        };
        if let Some(installed_package) = installed
            .iter()
            .find(|item| item.record.name.eq_ignore_ascii_case(&app.name))
        {
            let requested_architecture = architecture.map(Into::into).or_else(default_architecture);
            if same_app_source(&installed_package.record, &source)
                && requested_architecture
                    .is_none_or(|value| installed_package.record.architecture == value)
            {
                if has_info(&app.info, "held package") {
                    let opened = if is_global {
                        crate::scope::global_store(false)
                    } else {
                        InstallStore::open(&root).map_err(CliError::from)
                    };
                    if let Err(error) = opened
                        .and_then(|store| store.set_held(&app.name, true).map_err(CliError::from))
                    {
                        failures += 1;
                        diagnostic(
                            progress,
                            &format!("error: {}: could not restore hold: {error}", app.name),
                        )?;
                        continue;
                    }
                }
                progress.warning(&format!(
                    "Skipping already installed package {} {}",
                    app.name, installed_package.record.version
                ));
            } else {
                failures += 1;
                diagnostic(
                    progress,
                    &format!(
                        "error: {}: installed package has a different source or architecture",
                        app.name
                    ),
                )?;
            }
            continue;
        }

        let operand = match &source {
            AppSource::Bucket(bucket) => OsString::from(format!("{bucket}/{}", app.name)),
            AppSource::Local(path) => path.clone().into_os_string(),
        };
        pending.push(PendingInstall {
            operand,
            architecture,
            name: app.name,
            source,
            global: is_global,
            held: has_info(&app.info, "held package"),
        });
    }

    let batches = install_batches(pending);
    for (is_global, architecture, batch) in batches {
        let held: Vec<_> = batch.iter().filter(|item| item.held).cloned().collect();
        let count = batch.len();
        let args = InstallArgs {
            apps: batch.into_iter().map(|item| item.operand).collect(),
            global: is_global,
            independent: false,
            no_cache: false,
            skip_hash_check: false,
            no_update_scoop: true,
            arch: architecture,
            verbose: false,
        };
        match super::install::install(Some(root.clone()), args, powershell.clone(), progress) {
            Ok(()) => (),
            Err(CliError::Partial { count }) => failures += count,
            Err(error) => {
                failures += count;
                diagnostic(progress, &format!("error: import batch failed: {error}"))?;
            }
        }
        let store = match if is_global {
            crate::scope::global_store(false)
        } else {
            InstallStore::open(&root).map_err(CliError::from)
        } {
            Ok(store) => store,
            Err(error) => {
                for item in held {
                    failures += 1;
                    diagnostic(
                        progress,
                        &format!("error: {}: could not restore hold: {error}", item.name),
                    )?;
                }
                continue;
            }
        };
        for item in held {
            let installed = match store.find(&item.name) {
                Ok(Some(installed))
                    if same_app_source(&installed.record, &item.source)
                        && item.architecture.is_none_or(|architecture| {
                            installed.record.architecture == architecture.into()
                        }) =>
                {
                    installed
                }
                Ok(_) => continue,
                Err(error) => {
                    failures += 1;
                    diagnostic(
                        progress,
                        &format!("error: {}: could not restore hold: {error}", item.name),
                    )?;
                    continue;
                }
            };
            if let Err(error) = store.set_held(&installed.record.name, true) {
                failures += 1;
                diagnostic(
                    progress,
                    &format!("error: {}: could not restore hold: {error}", item.name),
                )?;
            }
        }
    }

    if failures == 0 {
        Ok(())
    } else {
        Err(CliError::Partial { count: failures })
    }
}

/// Read and decode a size-bounded Scoopfile, accepting Windows PowerShell's UTF-16 output.
fn read_scoopfile(path: &Path) -> Result<ImportFile, CliError> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_SCOOPFILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SCOOPFILE_BYTES {
        return Err(CliError::ScoopfileLimit);
    }
    let decoded = decode_json_bytes(&bytes).map_err(|source| CliError::ScoopfileJson {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_slice(&decoded).map_err(|source| CliError::ScoopfileJson {
        path: path.to_owned(),
        source,
    })
}

/// Normalize UTF BOMs to UTF-8 before JSON parsing.
fn decode_json_bytes(bytes: &[u8]) -> Result<Vec<u8>, serde_json::Error> {
    if let Some(bytes) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return Ok(bytes.to_vec());
    }
    let (little_endian, bytes) = if let Some(bytes) = bytes.strip_prefix(&[0xff, 0xfe]) {
        (Some(true), bytes)
    } else if let Some(bytes) = bytes.strip_prefix(&[0xfe, 0xff]) {
        (Some(false), bytes)
    } else {
        (None, bytes)
    };
    let Some(little_endian) = little_endian else {
        return Ok(bytes.to_vec());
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
    Ok(text.into_bytes())
}

/// Resolve whether the exported source identifies a bucket or a local manifest path.
fn app_source(
    app: &ImportApp,
    buckets: &[BucketRecord],
    unavailable: &HashSet<String>,
) -> Result<AppSource, &'static str> {
    if app.source == "<auto-generated>" || app.source.contains("://") {
        return Err("remote and auto-generated manifest sources are not supported");
    }
    if let Some(bucket) = buckets
        .iter()
        .find(|bucket| bucket.name.eq_ignore_ascii_case(&app.source))
    {
        if unavailable.contains(&bucket.name.to_ascii_lowercase()) {
            return Err("source bucket could not be imported");
        }
        return Ok(AppSource::Bucket(bucket.name.clone()));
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
        return Ok(AppSource::Local(path));
    }
    Err("source is not a registered bucket or a local manifest path")
}

/// Convert an exported bucket source string to an owned or referenced bucket source.
fn bucket_source(source: &str) -> BucketSource {
    let path = PathBuf::from(source);
    if path.is_dir() {
        BucketSource::Local { path }
    } else {
        BucketSource::Git { repository: path }
    }
}

/// Compare an imported source with an existing bucket registration without mutating either.
fn same_bucket_source(record: &BucketRecord, source: &str) -> bool {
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

/// Read installed packages only when the portable state layout already exists.
fn installed_readonly(root: &Path) -> Result<Vec<InstalledPackage>, CliError> {
    if root.join("apps").exists() || root.join("state").join("install").exists() {
        Ok(InstallStore::list_readonly(root)?)
    } else {
        Ok(Vec::new())
    }
}

/// Compare a package's retained source with the Scoopfile's bucket or local path.
fn same_app_source(record: &dokan_core::InstalledRecord, source: &AppSource) -> bool {
    match source {
        AppSource::Bucket(bucket) => record
            .bucket
            .as_deref()
            .is_some_and(|installed| installed.eq_ignore_ascii_case(bucket)),
        AppSource::Local(path) => {
            record.bucket.is_none() && same_path(&record.source_manifest, path)
        }
    }
}

/// Canonicalize local paths when possible while preserving exact comparison for unavailable files.
fn same_path(left: &Path, right: &Path) -> bool {
    left.canonicalize()
        .ok()
        .zip(right.canonicalize().ok())
        .is_some_and(|(left, right)| left == right)
        || left == right
}

/// Turn repeated scope and architecture groups into deterministic batches within the request cap.
fn install_batches(
    pending: Vec<PendingInstall>,
) -> Vec<(bool, Option<crate::cli::Architecture>, Vec<PendingInstall>)> {
    let mut batches: Vec<(bool, Option<crate::cli::Architecture>, Vec<PendingInstall>)> =
        Vec::new();
    for package in pending {
        if batches.last().is_none_or(|(global, architecture, batch)| {
            *global != package.global
                || *architecture != package.architecture
                || batch.len() >= MAX_IMPORT_BATCH
        }) {
            batches.push((package.global, package.architecture, Vec::new()));
        }
        batches
            .last_mut()
            .expect("a batch was just created")
            .2
            .push(package);
    }
    batches
}

/// Map Scoop's architecture marker to the CLI's finite architecture selection.
fn app_architecture(info: &str) -> Result<Option<crate::cli::Architecture>, &'static str> {
    let markers = info
        .split(',')
        .map(str::trim)
        .filter_map(|value| match value.to_ascii_lowercase().as_str() {
            "32bit" => Some(crate::cli::Architecture::X86),
            "64bit" => Some(crate::cli::Architecture::X64),
            "arm64" => Some(crate::cli::Architecture::Arm64),
            _ => None,
        })
        .collect::<Vec<_>>();
    match markers.as_slice() {
        [] => Ok(None),
        [architecture] => Ok(Some(*architecture)),
        _ => Err("Info contains conflicting architecture markers"),
    }
}

fn has_info(info: &str, expected: &str) -> bool {
    info.split(',')
        .any(|value| value.trim().eq_ignore_ascii_case(expected))
}

fn source_identity(source: &AppSource) -> String {
    match source {
        AppSource::Bucket(bucket) => format!("bucket:{}", bucket.to_ascii_lowercase()),
        AppSource::Local(path) => format!("local:{}", path.to_string_lossy().to_ascii_lowercase()),
    }
}

fn default_architecture() -> Option<Architecture> {
    match std::env::consts::ARCH {
        "x86_64" => Some(Architecture::X64),
        "x86" => Some(Architecture::X86),
        "aarch64" => Some(Architecture::Arm64),
        _ => None,
    }
}

fn architecture_name(architecture: Architecture) -> &'static str {
    match architecture {
        Architecture::X86 => "32bit",
        Architecture::X64 => "64bit",
        Architecture::Arm64 => "arm64",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoopfile_reader_decodes_utf8_and_windows_powershell_utf16_boms() {
        let json = r#"{"buckets":[],"apps":[]}"#;
        assert_eq!(
            decode_json_bytes(&[&[0xef, 0xbb, 0xbf][..], json.as_bytes()].concat()).unwrap(),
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
            assert_eq!(decode_json_bytes(&bytes).unwrap(), json.as_bytes());
        }
    }

    #[test]
    fn architecture_markers_and_source_identity_are_handled_consistently() {
        assert_eq!(
            app_architecture("Held package, 64bit").unwrap(),
            Some(crate::cli::Architecture::X64)
        );
        assert!(app_architecture("32bit, 64bit").is_err());
        assert!(has_info("Global install, Held package", "global install"));
        assert_eq!(
            source_identity(&AppSource::Bucket("Main".to_owned())),
            "bucket:main"
        );
    }

    #[test]
    fn install_batches_stay_within_the_engine_request_limit() {
        let pending = (0..130)
            .map(|index| PendingInstall {
                operand: OsString::from(format!("main/app-{index}")),
                architecture: Some(crate::cli::Architecture::X64),
                name: format!("app-{index}"),
                source: AppSource::Bucket("main".to_owned()),
                global: false,
                held: false,
            })
            .collect();
        let batches = install_batches(pending);
        assert_eq!(
            batches
                .iter()
                .map(|(_, _, batch)| batch.len())
                .collect::<Vec<_>>(),
            [64, 64, 2]
        );
    }
}
