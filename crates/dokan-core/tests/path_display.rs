#![cfg(windows)]

use std::{error::Error as _, io, path::PathBuf};

use dokan_core::{
    BucketError, CacheError, DownloadSetupError, Error, PowerShellError, ProcessFailure,
    SearchCacheError, StagingError, StateError,
};

/// Format ordinary drive paths consistently while preserving structured path/source data.
#[test]
fn path_errors_simplify_windows_drive_names_without_mutating_fields() {
    let path = PathBuf::from(r"\\?\C:\Users\日本語\bucket\bat.json");
    let shown = r"C:\Users\日本語\bucket\bat.json";
    let error = Error::ReadManifest {
        path: path.clone(),
        source: io::Error::other("source detail"),
    };
    assert_eq!(
        error.to_string(),
        format!("could not read manifest '{shown}': source detail")
    );
    assert!(matches!(&error, Error::ReadManifest { path: stored, .. } if stored == &path));
    assert_eq!(error.source().unwrap().to_string(), "source detail");
    for message in [
        StateError::Invalid {
            path: path.clone(),
            reason: "test",
        }
        .to_string(),
        BucketError::UnsafePath {
            path: path.clone(),
            expected: "directory",
        }
        .to_string(),
        CacheError::Busy { path: path.clone() }.to_string(),
        DownloadSetupError::Directory {
            path: path.clone(),
            source: io::Error::other("test"),
        }
        .to_string(),
        StagingError::Output {
            operation: "write",
            path: path.clone(),
            source: io::Error::other("test"),
        }
        .to_string(),
        ProcessFailure::Spawn {
            path: path.clone(),
            source: io::Error::other("test"),
        }
        .to_string(),
        PowerShellError::ScriptPath { path: path.clone() }.to_string(),
        SearchCacheError::SourceChanged { path }.to_string(),
    ] {
        assert!(message.contains(shown), "{message}");
        assert!(!message.contains(r"\\?\"), "{message}");
    }
}

/// Retain namespace syntax when removing it could change a special or long path's meaning.
#[test]
fn path_errors_preserve_unc_devices_reserved_names_and_extended_length_paths() {
    for value in [
        r"\\server\share\file.json".to_owned(),
        r"\\?\UNC\server\share\file.json".to_owned(),
        r"\\.\COM1".to_owned(),
        r"\\?\C:\NUL".to_owned(),
        r"\\?\C:\trailing.".to_owned(),
        format!(r"\\?\C:\{}file.json", "nested\\".repeat(50)),
    ] {
        let error = StateError::Invalid {
            path: value.clone().into(),
            reason: "test",
        };
        assert!(error.to_string().contains(&value), "{error}");
    }
}
