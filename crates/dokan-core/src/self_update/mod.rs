//! Explicit upgrades of the bootstrap installer's Windows binaries.
//! This module never resolves a package root or opens the package store.

mod activation;
mod release;
#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{CancellationToken, ProcessCommand, ProcessLimits, Timestamp, run_process};

const CLI: &str = "dokan.exe";
const SHIM: &str = crate::SHIM_LAUNCHER_FILE;
const MARKER: &str = "installed.json";
const BIN: &str = "bin";
const LOCK: &str = ".self-update.lock";
const STAGE: &str = ".self-update-stage-";
const TARGET: &str = "x86_64-pc-windows-msvc";
const REPOSITORY: &str = "AtifChy/dokan";
const MAX_FILE: u64 = 128 * 1024 * 1024;
const MAX_MARKER: u64 = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("self-update requires a Dokan installation managed by install.ps1: {}", .0.display())]
    Unmanaged(PathBuf),
    #[error("self-update: {0}")]
    Invalid(&'static str),
    #[error("self-update filesystem error: {0}")]
    Io(#[from] io::Error),
    #[error("could not fetch the Dokan release: {0}")]
    Http(#[from] reqwest::Error),
    #[error("GitHub release request failed: HTTP {0}")]
    Status(reqwest::StatusCode),
    #[error("invalid Dokan installation or release metadata: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid Dokan archive: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("could not verify the downloaded Dokan executable: {0}")]
    Probe(#[from] crate::ProcessError),
    #[error("self-update worker failed: {0}")]
    Worker(#[from] tokio::task::JoinError),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    pub check: bool,
    pub force: bool,
    pub prerelease: bool,
    pub recover: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Current,
    Available(String),
    Updated(String),
    Recovered,
}

/// A self-update phase or byte-count update for caller-owned progress displays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    CheckingInstallation,
    Recovering,
    CheckingReleases,
    FetchingChecksum(String),
    Downloading { received: u64, total: Option<u64> },
    VerifyingChecksum,
    Extracting,
    CheckingVersion,
    Installing(String),
}

// Dokan's release policy orders numbered candidates numerically before the final release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Build {
    Candidate(u64),
    Stable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version(u64, u64, u64, Build);

impl Version {
    fn is_prerelease(&self) -> bool {
        matches!(self.3, Build::Candidate(_))
    }
}

impl FromStr for Version {
    type Err = Error;

    /// Accept only the canonical versions produced by scripts/release-files.ps1.
    fn from_str(text: &str) -> Result<Self, Error> {
        const BAD: Error = Error::Invalid("invalid Dokan release version");
        let number = |s: &str| s.parse::<u64>().map_err(|_| BAD);
        let (base, build) = match text.split_once("-rc") {
            Some((base, rc)) => (base, Build::Candidate(number(rc)?)),
            None => (text, Build::Stable),
        };
        let mut parts = base.split('.');
        let mut next = || number(parts.next().ok_or(BAD)?);
        let version = Self(next()?, next()?, next()?, build);
        if build == Build::Candidate(0) || version.to_string() != text {
            return Err(BAD);
        }
        Ok(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)?;
        if let Build::Candidate(n) = self.3 {
            write!(f, "-rc{n}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Marker {
    schema_version: u32,
    source: String,
    repository: String,
    version: String,
    tag: String,
    target: String,
    commit: String,
    installed_at: String,
    root: PathBuf,
    files: BTreeMap<String, String>,
}

/// Refuse redirection through symlinks, junctions and other Windows reparse points.
fn ordinary(path: &Path, directory: bool) -> Result<fs::Metadata, Error> {
    let meta = fs::symlink_metadata(path)?;
    if crate::fs_checks::is_link(&meta) {
        return Err(Error::Invalid("refusing a redirected installation path"));
    }
    if (directory && meta.is_dir()) || (!directory && meta.is_file()) {
        Ok(meta)
    } else {
        Err(Error::Invalid("unexpected installation file type"))
    }
}

/// Bound reads even if a file grows after the metadata check.
fn file_hash(path: &Path) -> Result<String, Error> {
    let meta = ordinary(path, false)?;
    hash_verified_file(path, &meta)
}

/// Hash an already-validated ordinary file while bounding reads against growth.
fn hash_verified_file(path: &Path, meta: &fs::Metadata) -> Result<String, Error> {
    if meta.len() > MAX_FILE {
        return Err(Error::Invalid("installation file is too large"));
    }
    let mut file = File::open(path)?.take(MAX_FILE + 1);
    let mut digest = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    if file.limit() == 0 {
        return Err(Error::Invalid("installation file is too large"));
    }
    Ok(hex::encode(digest.finalize()))
}

/// Match the bootstrap marker's exact pair of owned files.
fn hashes(bin: &Path) -> Result<BTreeMap<String, String>, Error> {
    [CLI, SHIM]
        .into_iter()
        .map(|name| Ok((name.to_owned(), file_hash(&bin.join(name))?)))
        .collect()
}

/// Only the invoked binary's own bootstrap directory is eligible for replacement.
fn installation(executable: &Path, backup: bool) -> Result<&Path, Error> {
    let unmanaged = || Error::Unmanaged(executable.to_owned());
    let bin = executable.parent().ok_or_else(unmanaged)?;
    let root = bin.parent().ok_or_else(unmanaged)?;
    if !executable.is_absolute()
        || !executable.file_name().is_some_and(|n| {
            n.eq_ignore_ascii_case(if backup { activation::CLI_BACKUP } else { CLI })
        })
        || !bin.file_name().is_some_and(|n| n.eq_ignore_ascii_case(BIN))
    {
        return Err(unmanaged());
    }
    ordinary(root, true)?;
    ordinary(bin, true)?;
    ordinary(executable, false)?;
    if !bin.join(MARKER).try_exists()? && !bin.join(activation::JOURNAL).try_exists()? {
        return Err(unmanaged());
    }
    Ok(bin)
}

/// Validate the recorded origin, current build and file identities before any download.
fn read_marker(bin: &Path, name: &str, current: &str) -> Result<Marker, Error> {
    let path = bin.join(name);
    ordinary(&path, false)?;
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_MARKER + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MARKER {
        return Err(Error::Invalid("installation marker is too large"));
    }
    let record: Marker = serde_json::from_slice(&bytes)?;
    if record.schema_version != 1
        || record.source != "github-release"
        || !record.repository.eq_ignore_ascii_case(REPOSITORY)
        || record.target != TARGET
        || record.version != current
        || record.tag != format!("v{current}")
        || !record.root.is_absolute()
        || fs::canonicalize(record.root.join(BIN))? != fs::canonicalize(bin)?
    {
        return Err(Error::Unmanaged(bin.join(CLI)));
    }
    Ok(record)
}

/// Refuse to replace even one modified binary, including on forced updates.
fn owned(bin: &Path, current: &str) -> Result<Marker, Error> {
    let record = read_marker(bin, MARKER, current)?;
    if record.files != hashes(bin)? {
        return Err(Error::Invalid(
            "installed binaries have changed. Repair with install.ps1 -Force",
        ));
    }
    Ok(record)
}

/// Share a create-exclusive, delete-on-close lease with the PowerShell installer.
fn acquire(bin: &Path) -> Result<File, Error> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0).custom_flags(0x04000000); // FILE_FLAG_DELETE_ON_CLOSE
    }
    match options.open(bin.join(LOCK)) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists || e.raw_os_error() == Some(32) => Err(
            Error::Invalid("another Dokan installation or update is in progress"),
        ),
        result => Ok(result?),
    }
}

/// Confirm the verified archive contains a runnable CLI reporting the promised version.
async fn probe(stage: &Path, version: &str) -> Result<(), Error> {
    let mut command = ProcessCommand::new(stage.join(CLI), stage.to_owned());
    command.args.push("--version".into());
    let limits = ProcessLimits {
        timeout: Duration::from_secs(10),
        max_output_bytes: 4096,
        tail_bytes: 4096,
        ..Default::default()
    };
    let output = run_process(&command, limits, &CancellationToken::new()).await?;
    if String::from_utf8_lossy(&output.stdout.tail).trim() != format!("dokan {version}") {
        return Err(Error::Invalid(
            "downloaded Dokan version does not match the release",
        ));
    }
    Ok(())
}

/// Prepare the new ownership record in staging. Only activation touches live files.
fn prepare(stage: &Path, mut marker: Marker, version: String, commit: String) -> Result<(), Error> {
    marker.tag = format!("v{version}");
    marker.version = version;
    marker.commit = commit;
    marker.installed_at = Timestamp::now().to_string();
    marker.files = hashes(stage)?;
    let mut file = File::create_new(stage.join(MARKER))?;
    file.write_all(&serde_json::to_vec_pretty(&marker)?)?;
    file.sync_all()?;
    Ok(())
}

/// Check or upgrade the explicitly selected bootstrap installation. Never downgrade.
pub async fn run(executable: &Path, current: &str, options: Options) -> Result<Outcome, Error> {
    run_with_progress(executable, current, options, |_| {}).await
}

/// Check or upgrade the selected bootstrap installation and report its progress.
pub async fn run_with_progress(
    executable: &Path,
    current: &str,
    options: Options,
    mut progress: impl FnMut(Event),
) -> Result<Outcome, Error> {
    if !cfg!(all(windows, target_arch = "x86_64", target_env = "msvc")) {
        return Err(Error::Invalid("self-update requires Windows x64 MSVC"));
    }
    if options.check && options.force {
        return Err(Error::Invalid("--check and --force cannot be combined"));
    }
    if options.recover && (options.check || options.force || options.prerelease) {
        return Err(Error::Invalid("--recover must be used alone"));
    }
    let installed: Version = current.parse()?;
    progress(if options.recover {
        Event::Recovering
    } else {
        Event::CheckingInstallation
    });
    let backup = options.recover
        && executable
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(activation::CLI_BACKUP));
    let bin = installation(executable, backup)?.to_owned();
    let directory = bin.clone();
    let (lease, marker) = tokio::task::spawn_blocking(move || {
        let current_version = installed.to_string();
        let lease = if options.check {
            None
        } else {
            let lease = acquire(&directory)?;
            if backup
                && (directory.join(CLI).try_exists()?
                    || !directory.join(activation::JOURNAL).try_exists()?)
            {
                return Err(Error::Invalid("run recovery from the installed dokan.exe"));
            }
            activation::recover_owned(&directory, &current_version)?;
            Some(lease)
        };
        Ok::<_, Error>((lease, owned(&directory, &current_version)?))
    })
    .await??;
    if options.recover {
        return Ok(Outcome::Recovered);
    }
    progress(Event::CheckingReleases);
    let client = release::client()?;
    let release = release::discover(&client, options.prerelease).await?;
    if release < installed || (release == installed && !options.force) {
        return Ok(Outcome::Current);
    }
    let version = release.to_string();
    if options.check {
        return Ok(Outcome::Available(version));
    }
    let stage = tempfile::Builder::new().prefix(STAGE).tempdir_in(&bin)?;
    let commit = release::stage(&client, release, stage.path(), &mut progress).await?;
    progress(Event::CheckingVersion);
    probe(stage.path(), &version).await?;
    progress(Event::Installing(version.clone()));
    tokio::task::spawn_blocking(move || {
        let _lease = lease;
        if owned(&bin, &marker.version)? != marker {
            return Err(Error::Invalid("installation changed during self-update"));
        }
        prepare(stage.path(), marker, version.clone(), commit)?;
        activation::activate(&bin, stage.path())?;
        Ok(Outcome::Updated(version))
    })
    .await?
}
