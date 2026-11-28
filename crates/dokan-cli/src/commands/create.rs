use std::{
    fs::{self, OpenOptions},
    io::{self, IsTerminal, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use dokan_core::{DownloadSource, LoadedManifest, PackageSpec};

use crate::error::CliError;

static TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);

/// Prompt for a small manifest draft and publish it without replacing a file.
pub(crate) fn create(url: &str) -> Result<(), CliError> {
    let source =
        DownloadSource::parse(url).map_err(|error| CliError::CreateUrl(error.to_string()))?;
    let parsed = url::Url::parse(url).map_err(|error| CliError::CreateUrl(error.to_string()))?;
    let segments: Vec<_> = parsed
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect();
    let default_name = source
        .filename()
        .rsplit_once('.')
        .map_or(source.filename(), |(stem, _)| stem);
    let name = choose("App name", &segments, Some(default_name))?;
    let name = if name.trim().is_empty() {
        default_name.to_owned()
    } else {
        name.trim().to_owned()
    };
    let spec: PackageSpec = name
        .parse()
        .map_err(|_| CliError::CreateName(name.clone()))?;
    if spec.bucket().is_some() {
        return Err(CliError::CreateName(name));
    }
    let version = choose("Version", &segments, None)?;
    let version = version.trim();
    if version.is_empty() {
        return Err(CliError::CreateVersion);
    }

    let document = serde_json::json!({
        "version": version,
        "url": url,
    });
    let bytes = serde_json::to_vec_pretty(&document)?;
    LoadedManifest::from_slice(&name, &bytes)?;
    let destination = PathBuf::from(format!("{name}.json"));
    publish_new(&destination, &bytes)?;
    writeln!(
        io::stdout().lock(),
        "Created '{}'.",
        fs::canonicalize(&destination)
            .unwrap_or(destination)
            .display()
    )?;
    Ok(())
}

fn choose(prompt: &str, candidates: &[String], default: Option<&str>) -> Result<String, CliError> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return Err(CliError::CreateInteractive);
    }
    let mut output = io::stdout().lock();
    for (index, candidate) in candidates.iter().enumerate() {
        writeln!(output, "{}) {candidate}", index + 1)?;
    }
    write!(output, "{prompt}")?;
    if let Some(default) = default {
        write!(output, " [{default}]")?;
    }
    write!(output, ": ")?;
    output.flush()?;

    let mut answer = String::new();
    if stdin.read_line(&mut answer)? == 0 {
        return Err(CliError::CreateInteractive);
    }
    let answer = answer.trim();
    if answer.is_empty() {
        return default.map(str::to_owned).ok_or(CliError::CreateVersion);
    }
    if let Ok(selection) = answer.parse::<usize>() {
        if let Some(candidate) = selection
            .checked_sub(1)
            .and_then(|index| candidates.get(index))
        {
            return Ok(candidate.clone());
        }
        return Err(CliError::CreateSelection {
            selection: answer.to_owned(),
        });
    }
    Ok(answer.to_owned())
}

fn publish_new(destination: &std::path::Path, bytes: &[u8]) -> Result<(), CliError> {
    let parent = destination
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let (temporary, mut file) = (0..16)
        .find_map(|_| {
            let id = TEMPORARY_ID.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!(".dokan-create-{}-{id}.tmp", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => Some(Ok((path, file))),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
                Err(error) => Some(Err(error)),
            }
        })
        .ok_or_else(|| io::Error::other("could not allocate a temporary manifest name"))??;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&temporary, destination)?;
        Ok::<_, io::Error>(())
    })();
    let cleanup = fs::remove_file(&temporary);
    result?;
    cleanup?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_new_does_not_overwrite_an_existing_manifest() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sample.json");
        fs::write(&path, b"existing").unwrap();

        assert!(publish_new(&path, b"new").is_err());
        assert_eq!(fs::read(path).unwrap(), b"existing");
        assert_eq!(
            fs::read_dir(directory.path()).unwrap().count(),
            1,
            "temporary files are cleaned up after publication failure"
        );
    }
}
