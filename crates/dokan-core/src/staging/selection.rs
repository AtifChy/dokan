//! Shared layout admission for every archive backend before output creation.
use super::*;

/// Validate every source path and compose extraction slots into one collision-checked layout.
pub(super) fn prepare(
    entries: impl IntoIterator<Item = Result<(usize, String, bool, u64), StagingError>>,
    artifact: usize,
    extraction: ArchiveExtraction<'_>,
    paths: &mut Paths,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<Vec<Entry>, StagingError> {
    let wrapper = extraction
        .extract_dir
        .map(|name| components(name, false, limits))
        .transpose()?;
    let prefix = extraction
        .extract_to
        .map(|name| components(name, false, limits))
        .transpose()?
        .unwrap_or_default();
    let mut wrapper_found = wrapper.is_none();
    let mut raw_paths = Paths::default();
    let mut selected_entries = Vec::new();
    for entry in entries {
        check_cancel(cancel)?;
        let (index, name, directory, size) = entry?;
        budget.path_bytes = budget
            .path_bytes
            .checked_add(name.len())
            .filter(|&n| n <= limits.max_total_path_bytes)
            .ok_or(StagingError::Limit {
                resource: "total entry path bytes",
            })?;
        let parts = components(&name, directory, limits)?;
        if raw_paths.insert(&parts, directory, limits)? {
            return Err(StagingError::Collision { name: name.clone() });
        }
        let selected = match &wrapper {
            None => &parts[..],
            Some(wrapper) => {
                if parts.len() < wrapper.len()
                    || !parts
                        .iter()
                        .zip(wrapper)
                        .all(|(a, b)| path::same_name(a, b))
                {
                    continue;
                }
                if parts.len() == wrapper.len() {
                    if directory {
                        wrapper_found = true
                    }
                    continue;
                }
                wrapper_found = true;
                &parts[wrapper.len()..]
            }
        };
        if selected.is_empty() {
            continue;
        }
        let mut output = prefix.clone();
        output.extend_from_slice(selected);
        // Composition can exceed limits even when both inputs individually fit.
        let output = components(&output.join("/"), false, limits)?;
        let duplicate = paths.insert(&output, directory, limits)?;
        if size > limits.max_file_bytes {
            return Err(StagingError::Limit {
                resource: "expanded file bytes",
            });
        }
        if !directory {
            add(
                &mut budget.expanded,
                size,
                limits.max_total_bytes,
                "expanded bytes",
            )?
        }
        selected_entries.push(Entry {
            index,
            relative: relative(&output),
            directory,
            duplicate,
            size,
        });
    }
    if !wrapper_found {
        return Err(StagingError::MissingExtractDir {
            artifact,
            name: extraction.extract_dir.unwrap().to_owned(),
        });
    }
    Ok(selected_entries)
}
