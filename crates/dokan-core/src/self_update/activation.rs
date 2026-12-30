//! The updater lease serializes changes in the private bin directory. Existing
//! reparse points are rejected. Concurrent changes by other writers to that
//! directory or its ancestors are outside the lease's protection.
//!
//! The synced journal precedes publication. The CLI is replaced last and its
//! old image remains launchable under the backup name. A crash between the two
//! CLI renames requires recovery from that backup or an external repair path.
//! The renames are individual steps, not a multi-file power-loss guarantee.

use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{CLI, Error, MARKER, SHIM, hash_verified_file};

pub(super) const JOURNAL: &str = ".dokan-self-update.json";
pub(super) const CLI_BACKUP: &str = ".dokan-self-update-old.exe";
const SHIM_BACKUP: &str = ".dokan-self-update-old-shim.exe";
const MARKER_BACKUP: &str = ".dokan-self-update-old-marker.json";
const JOURNAL_VERSION: u32 = 1;
const JOURNAL_LIMIT: u64 = 4096;

// Journal entries use this order. Reversing it restores the CLI first.
const FILES: [(&str, &str); 3] = [
    (SHIM, SHIM_BACKUP),
    (MARKER, MARKER_BACKUP),
    (CLI, CLI_BACKUP),
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    files: [Hashes; FILES.len()],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Hashes {
    old: String,
    new: String,
}

struct Observed {
    live: Option<String>,
    backup: Option<String>,
}

/// Replace verified files under the caller's lease, retaining renamed images
/// until a later invocation can remove them.
pub(super) fn activate(bin: &Path, stage: &Path) -> Result<(), Error> {
    let stage_name = stage
        .file_name()
        .filter(|_| stage.parent() == Some(bin))
        .ok_or(Error::Invalid("self-update stage must be inside bin"))?;
    let bin = ordinary_bin(bin)?;
    let stage = bin.join(stage_name);
    if !metadata(&stage)?.is_some_and(|entry| entry.is_dir()) {
        return Err(Error::Invalid("invalid self-update staging directory"));
    }
    let journal = prepare(&bin, &stage)?;
    publish(&bin, &stage, &journal)
}

/// Bind recovery to the marker for the running build before any filesystem mutations.
pub(super) fn recover_owned(bin: &Path, current: &str) -> Result<(), Error> {
    let Some(journal) = read_journal(bin)? else {
        return Ok(());
    };
    let observed = observe(bin)?;
    let committed = complete(&observed, &journal);
    let marker = if !committed && observed[1].backup.is_some() {
        MARKER_BACKUP
    } else {
        MARKER
    };
    let record = super::read_marker(bin, marker, current)?;
    for index in [0, 2] {
        let hashes = &journal.files[index];
        let expected = if committed { &hashes.new } else { &hashes.old };
        if record.files.get(FILES[index].0) != Some(expected) {
            return Err(Error::Invalid(
                "self-update journal does not match bootstrap ownership",
            ));
        }
    }
    settle(bin, &journal, observed)
}

/// Settle fixture transactions independently of the bootstrap marker parser.
#[cfg(test)]
pub(super) fn recover(bin: &Path) -> Result<(), Error> {
    let bin = ordinary_bin(bin)?;
    let Some(journal) = read_journal(&bin)? else {
        return Ok(());
    };
    let observed = observe(&bin)?;
    settle(&bin, &journal, observed)
}

/// The last rename commits only when all three live names hold the expected bytes.
fn complete(observed: &[Observed; FILES.len()], journal: &Journal) -> bool {
    observed
        .iter()
        .zip(&journal.files)
        .all(|(actual, hashes)| actual.live.as_deref() == Some(hashes.new.as_str()))
}

/// Finish cleanup after a committed update or restore the old installation.
fn settle(bin: &Path, journal: &Journal, observed: [Observed; FILES.len()]) -> Result<(), Error> {
    if complete(&observed, journal) {
        // All live names match the prepared release, so only cleanup remains.
        // Check every backup before deleting any of them.
        validate_backups(&observed, journal)?;
        for ((_, backup), actual) in FILES.into_iter().zip(observed) {
            if actual.backup.is_some() {
                fs::remove_file(bin.join(backup))?;
            }
        }
        fs::remove_file(bin.join(JOURNAL))?;
        Ok(())
    } else {
        rollback(bin, journal, &observed)
    }
}

/// Validate the bin leaf before producing an absolute Windows API path.
fn ordinary_bin(bin: &Path) -> Result<PathBuf, Error> {
    if !metadata(bin)?.is_some_and(|entry| entry.is_dir()) {
        return Err(Error::Invalid("invalid self-update bin directory"));
    }
    Ok(bin.canonicalize()?)
}

/// Refuse pending journals or occupied backup names before recording intent.
fn prepare(bin: &Path, stage: &Path) -> Result<Journal, Error> {
    if metadata(&bin.join(JOURNAL))?.is_some() {
        return Err(Error::Invalid("a self-update journal is still pending"));
    }
    let mut files = Vec::with_capacity(FILES.len());
    for (name, backup) in FILES {
        if metadata(&bin.join(backup))?.is_some() {
            return Err(Error::Invalid("self-update backup path is occupied"));
        }
        let source = stage.join(name);
        let new = required_hash(&source)?;
        OpenOptions::new().write(true).open(&source)?.sync_all()?;
        files.push(Hashes {
            old: required_hash(&bin.join(name))?,
            new,
        });
    }
    let journal = Journal {
        version: JOURNAL_VERSION,
        files: files
            .try_into()
            .map_err(|_| Error::Invalid("invalid self-update journal file count"))?,
    };
    let mut temporary = tempfile::NamedTempFile::new_in(stage)?;
    serde_json::to_writer(&mut temporary, &journal)?;
    temporary.as_file().sync_all()?;
    let temporary = temporary.into_temp_path();
    move_new(&temporary, &bin.join(JOURNAL))?;
    Ok(journal)
}

/// Publish each changed file and try to restore the old release on error.
fn publish(bin: &Path, stage: &Path, journal: &Journal) -> Result<(), Error> {
    let result = (|| {
        for ((name, backup), hashes) in FILES.into_iter().zip(&journal.files) {
            if hashes.old != hashes.new {
                let live = bin.join(name);
                move_new(&live, &bin.join(backup))?;
                move_new(&stage.join(name), &live)?;
            }
        }
        Ok(())
    })();
    if let Err(publish_error) = result {
        if let Err(rollback_error) = observe(bin).and_then(|actual| rollback(bin, journal, &actual))
        {
            tracing::error!(
                error = %rollback_error,
                "self-update rollback remains pending"
            );
        }
        return Err(publish_error);
    }
    Ok(())
}

/// Read a bounded journal with a fixed file set and no serialized paths.
fn read_journal(bin: &Path) -> Result<Option<Journal>, Error> {
    let path = bin.join(JOURNAL);
    let Some(entry) = metadata(&path)? else {
        return Ok(None);
    };
    if !entry.is_file() || entry.len() > JOURNAL_LIMIT {
        return Err(Error::Invalid("invalid self-update journal file"));
    }
    let mut bytes = Vec::new();
    File::open(&path)?
        .take(JOURNAL_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > JOURNAL_LIMIT {
        return Err(Error::Invalid("self-update journal is too large"));
    }
    let journal: Journal = serde_json::from_slice(&bytes)?;
    if journal.version != JOURNAL_VERSION
        || journal.files.iter().any(|hashes| {
            [&hashes.old, &hashes.new]
                .into_iter()
                .any(|hash| hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        })
    {
        return Err(Error::Invalid("invalid self-update journal contents"));
    }
    Ok(Some(journal))
}

/// Verify that any named backup contains the recorded old file.
fn validate_backups(observed: &[Observed; FILES.len()], journal: &Journal) -> Result<(), Error> {
    for (actual, hashes) in observed.iter().zip(&journal.files) {
        if let Some(backup) = &actual.backup
            && (backup != &hashes.old || hashes.old == hashes.new)
        {
            return Err(Error::Invalid(
                "self-update backup does not match the journal",
            ));
        }
    }
    Ok(())
}

/// Restore the previous release using only matching live files and backups.
fn rollback(
    bin: &Path,
    journal: &Journal,
    observed: &[Observed; FILES.len()],
) -> Result<(), Error> {
    validate_backups(observed, journal)?;
    for (actual, hashes) in observed.iter().zip(&journal.files) {
        if actual.live.as_deref() != Some(hashes.old.as_str())
            && (actual.backup.is_none()
                || actual.live.as_ref().is_some_and(|live| live != &hashes.new))
        {
            return Err(Error::Invalid("self-update files do not match the journal"));
        }
    }
    for (((name, backup), actual), hashes) in
        FILES.into_iter().zip(observed).zip(&journal.files).rev()
    {
        let live = bin.join(name);
        let backup = bin.join(backup);
        if actual.live.as_deref() == Some(hashes.old.as_str()) {
            // The non-Windows no-clobber move can be interrupted after linking.
            if actual.backup.is_some() {
                fs::remove_file(backup)?;
            }
            continue;
        }
        if actual.live.is_some() {
            fs::remove_file(&live)?;
        }
        move_new(&backup, &live)?;
    }
    fs::remove_file(bin.join(JOURNAL))?;
    Ok(())
}

/// Snapshot just the six journal-controlled file slots.
fn observe(bin: &Path) -> Result<[Observed; FILES.len()], Error> {
    let [shim, marker, cli] = FILES.map(|(name, backup)| {
        Ok::<_, Error>(Observed {
            live: optional_hash(&bin.join(name))?,
            backup: optional_hash(&bin.join(backup))?,
        })
    });
    Ok([shim?, marker?, cli?])
}

/// Require an ordinary present file for the initial transaction snapshot.
fn required_hash(path: &Path) -> Result<String, Error> {
    optional_hash(path)?.ok_or(Error::Invalid("a required self-update file is missing"))
}

/// Hash an ordinary file and distinguish a missing slot from a foreign entry.
fn optional_hash(path: &Path) -> Result<Option<String>, Error> {
    match metadata(path)? {
        Some(entry) if entry.is_file() => hash_verified_file(path, &entry).map(Some),
        Some(_) => Err(Error::Invalid("expected an ordinary self-update file")),
        None => Ok(None),
    }
}

/// Reject symbolic links and Windows reparse points without following them.
fn metadata(path: &Path) -> Result<Option<Metadata>, Error> {
    match fs::symlink_metadata(path) {
        Ok(entry) if crate::fs_checks::is_link(&entry) => Err(Error::Invalid(
            "self-update paths must not be reparse points",
        )),
        Ok(entry) => Ok(Some(entry)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Rename on Windows without removing a running image or replacing a target.
#[cfg(windows)]
fn move_new(source: &Path, destination: &Path) -> Result<(), Error> {
    use std::os::windows::ffi::OsStrExt;

    use windows::{
        Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW},
        core::PCWSTR,
    };

    let source: Vec<u16> = source.as_os_str().encode_wide().chain([0]).collect();
    let destination: Vec<u16> = destination.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: These are live, NUL-terminated paths from the private bin layout.
    // The flags disallow overwrite and cross-volume copying.
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|error| io::Error::from_raw_os_error(error.code().0 & 0xffff))?;
    Ok(())
}

/// Keep no-clobber semantics on non-Windows test filesystems.
#[cfg(not(windows))]
fn move_new(source: &Path, destination: &Path) -> Result<(), Error> {
    fs::hard_link(source, destination)?;
    fs::remove_file(source)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keep all update paths isolated in a temporary private bin.
    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let bin = tempfile::tempdir().unwrap();
        let stage = bin.path().join("stage");
        fs::create_dir(&stage).unwrap();
        for (name, _) in FILES {
            fs::write(bin.path().join(name), format!("old {name}")).unwrap();
            fs::write(stage.join(name), format!("new {name}")).unwrap();
        }
        (bin, stage)
    }

    /// Verify the live release and all backup slots after settlement.
    fn assert_settled(bin: &Path, version: &str) {
        for (name, backup) in FILES {
            assert_eq!(
                fs::read_to_string(bin.join(name)).unwrap(),
                format!("{version} {name}")
            );
            assert!(!bin.join(backup).exists());
        }
        assert!(!bin.join(JOURNAL).exists());
    }

    #[test]
    fn interrupted_publication_recovers_without_the_stage() {
        for completed_moves in 0..=FILES.len() * 2 {
            let (bin, stage) = fixture();
            let bin = bin.path();
            prepare(bin, &stage).unwrap();
            for (index, (name, backup)) in FILES.into_iter().enumerate() {
                if completed_moves > index * 2 {
                    move_new(&bin.join(name), &bin.join(backup)).unwrap();
                }
                if completed_moves > index * 2 + 1 {
                    move_new(&stage.join(name), &bin.join(name)).unwrap();
                }
            }
            fs::remove_dir_all(stage).unwrap();
            recover(bin).unwrap();
            recover(bin).unwrap();
            let version = if completed_moves == FILES.len() * 2 {
                "new"
            } else {
                "old"
            };
            assert_settled(bin, version);
        }
    }

    #[test]
    fn publication_failure_restores_the_previous_release() {
        let (bin, stage) = fixture();
        let bin = bin.path();
        let journal = prepare(bin, &stage).unwrap();
        fs::remove_file(stage.join(CLI)).unwrap();
        assert!(publish(bin, &stage, &journal).is_err());
        assert_settled(bin, "old");
    }

    #[test]
    fn recovery_keeps_verified_release_after_partial_backup_cleanup() {
        let (bin, stage) = fixture();
        let bin = bin.path();
        fs::copy(bin.join(MARKER), stage.join(MARKER)).unwrap();
        activate(bin, &stage).unwrap();
        assert!(!bin.join(MARKER_BACKUP).exists());
        fs::remove_file(bin.join(SHIM_BACKUP)).unwrap();
        recover(bin).unwrap();
        assert_eq!(
            fs::read(bin.join(CLI)).unwrap(),
            format!("new {CLI}").as_bytes()
        );
        assert_eq!(
            fs::read(bin.join(MARKER)).unwrap(),
            format!("old {MARKER}").as_bytes()
        );
        assert!(!bin.join(CLI_BACKUP).exists());
        assert!(!bin.join(JOURNAL).exists());
    }

    #[test]
    fn foreign_backup_survives_activation_and_recovery() {
        let (bin, stage) = fixture();
        let bin = bin.path();
        let backup = bin.join(CLI_BACKUP);
        fs::write(&backup, "foreign").unwrap();
        assert!(activate(bin, &stage).is_err());
        assert_eq!(fs::read(&backup).unwrap(), b"foreign");
        fs::remove_file(&backup).unwrap();
        assert_settled(bin, "old");

        activate(bin, &stage).unwrap();
        fs::write(&backup, "foreign").unwrap();
        assert!(recover(bin).is_err());
        assert_eq!(fs::read(backup).unwrap(), b"foreign");
        assert!(bin.join(JOURNAL).exists());
        assert!(bin.join(SHIM_BACKUP).exists());
    }

    #[test]
    fn recovery_preserves_a_foreign_live_file() {
        let (bin, stage) = fixture();
        let bin = bin.path();
        prepare(bin, &stage).unwrap();
        move_new(&bin.join(SHIM), &bin.join(SHIM_BACKUP)).unwrap();
        fs::write(bin.join(SHIM), "foreign").unwrap();
        assert!(recover(bin).is_err());
        assert_eq!(fs::read(bin.join(SHIM)).unwrap(), b"foreign");
        assert!(bin.join(SHIM_BACKUP).exists());
        assert!(bin.join(JOURNAL).exists());
    }

    #[test]
    fn malformed_or_oversized_journal_is_never_removed() {
        let (bin, _) = fixture();
        let path = bin.path().join(JOURNAL);
        for bytes in [b"{".to_vec(), vec![b' '; JOURNAL_LIMIT as usize + 1]] {
            fs::write(&path, &bytes).unwrap();
            assert!(recover(bin.path()).is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[cfg(windows)]
    #[test]
    fn reparse_point_stage_is_rejected() {
        let (bin, stage) = fixture();
        let junction = bin.path().join("junction");
        junction::create(&stage, &junction).unwrap();
        assert!(activate(bin.path(), &junction).is_err());
        junction::delete(junction).unwrap();
        assert_settled(bin.path(), "old");
    }

    #[cfg(windows)]
    #[test]
    fn live_windows_executable_can_be_activated() {
        use std::{io::Write, process::Command};

        const CHILD_BIN: &str = "DOKAN_ACTIVATION_TEST_CHILD_BIN";
        if let Some(bin) = std::env::var_os(CHILD_BIN) {
            let bin = PathBuf::from(bin);
            activate(&bin, &bin.join("stage")).unwrap();
            assert!(bin.join(CLI_BACKUP).is_file());
            return;
        }

        let (bin, stage) = fixture();
        let live = bin.path().join(CLI);
        let next = stage.join(CLI);
        let test_exe = std::env::current_exe().unwrap();
        fs::copy(&test_exe, &live).unwrap();
        fs::copy(&test_exe, &next).unwrap();
        OpenOptions::new()
            .append(true)
            .open(&next)
            .unwrap()
            .write_all(b"updated test executable")
            .unwrap();

        let module = module_path!().split_once("::").unwrap().1;
        let output = Command::new(&live)
            .args([
                "--exact",
                &format!("{module}::live_windows_executable_can_be_activated"),
            ])
            .env(CHILD_BIN, bin.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(
            crate::self_update::file_hash(&bin.path().join(CLI_BACKUP)).unwrap(),
            crate::self_update::file_hash(&test_exe).unwrap()
        );
        recover(bin.path()).unwrap();
        assert!(!bin.path().join(CLI_BACKUP).exists());
        let output = Command::new(&live).arg("--list").output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
