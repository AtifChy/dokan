//! Read embedded Inno payloads without executing setup logic or discovering adjacent slices.
use std::collections::{BTreeMap, HashMap};

use super::*;

/// Validate every user-file record and finish its checksum while retaining authored constant paths.
pub(super) fn prepare(
    file: File,
    parent: &Path,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<native::Decoded, StagingError> {
    check_cancel(cancel)?;
    let mut archive = ::inno::Inno::new(file).map_err(StagingError::Inno)?;
    if archive.setup_loader().data_offset() == 0 {
        return Err(StagingError::InnoExternalSlices);
    }
    if archive.file_entries().len() > limits.max_entries {
        return Err(StagingError::Limit {
            resource: "Inno file entries",
        });
    }
    let mut plan = plan_entries(&archive, budget, limits, cancel)?;
    let mut sink = cabinet::Sink::new(parent, budget, limits, cancel)?;
    let mut files = archive
        .streaming_files(|entry| entry.file().r#type() == ::inno::entry::file::FileType::UserFile);
    let mut keep = Vec::new();
    while let Some(entry) = files.next() {
        let (entry, mut input) = entry.map_err(StagingError::Inno)?;
        let record = plan
            .records
            .get_mut(entry.index())
            .and_then(Option::take)
            .ok_or_else(|| {
                StagingError::Input(io::Error::other("Inno user file was not planned"))
            })?;
        sink.push(
            record.name.replace('\\', "/"),
            entry.file_location().file().size(),
            &mut input,
        )?;
        keep.push(!record.redundant);
    }
    if plan.records.iter().any(Option::is_some) {
        return Err(StagingError::Input(io::Error::other(
            "Inno member was not extracted",
        )));
    }
    check_cancel(cancel)?;
    let mut decoded = sink.finish();
    // Remove only layout entries. The original spool indices still address the checked bytes.
    decoded
        .entries
        .retain(|(index, _, _, _)| keep.get(*index).copied().unwrap_or(false));
    Ok(decoded)
}

#[derive(Clone)]
struct PlannedRecord {
    name: String,
    redundant: bool,
}

struct InnoPlan {
    records: Vec<Option<PlannedRecord>>,
}

struct AuthoredRecord {
    index: usize,
    location: u32,
    attributes: u32,
    size: u64,
    mapped: String,
}

struct InnoPlanner<'a> {
    paths: crate::staging::path::Paths,
    groups: BTreeMap<&'a str, Vec<AuthoredRecord>>,
    records: Vec<Option<PlannedRecord>>,
    path_total: usize,
}

impl<'a> InnoPlanner<'a> {
    /// Reserve one slot per installer record so stream order cannot change output names.
    fn new(entry_count: usize, existing_path_bytes: usize) -> Self {
        Self {
            paths: crate::staging::path::Paths::default(),
            groups: BTreeMap::new(),
            records: vec![None; entry_count],
            path_total: existing_path_bytes,
        }
    }

    /// Group only identical authored paths, rejecting aliases before any numbering.
    fn push(
        &mut self,
        authored: &'a str,
        index: usize,
        location: u32,
        attributes: u32,
        size: u64,
        limits: &StagingLimits,
    ) -> Result<(), StagingError> {
        let mapped = map_code_root(authored)?;
        let parts = components(&mapped, false, limits)?;
        self.path_total = self
            .path_total
            .checked_add(mapped.len())
            .filter(|&total| total <= limits.max_total_path_bytes)
            .ok_or(StagingError::Limit {
                resource: "archive path bytes",
            })?;
        let duplicate = self.paths.insert(&parts, false, limits)?;
        if duplicate && !self.groups.contains_key(authored) {
            return Err(StagingError::Collision {
                name: authored.to_owned(),
            });
        }
        self.groups
            .entry(authored)
            .or_default()
            .push(AuthoredRecord {
                index,
                location,
                attributes,
                size,
                mapped,
            });
        Ok(())
    }

    /// Number distinct locations in authored order and charge paths omitted from selection.
    fn finish(
        mut self,
        budget: &mut Budget,
        limits: &StagingLimits,
        cancel: &CancellationToken,
    ) -> Result<InnoPlan, StagingError> {
        for (authored, group_records) in self.groups {
            check_cancel(cancel)?;
            let mut locations = HashMap::<u32, (u32, u64)>::new();
            let mut unique = Vec::new();
            let mut redundant = Vec::new();
            for record in group_records {
                check_cancel(cancel)?;
                if let Some((previous_attributes, previous_size)) = locations.get(&record.location)
                {
                    if (*previous_attributes, *previous_size) != (record.attributes, record.size) {
                        return Err(StagingError::Collision {
                            name: authored.to_owned(),
                        });
                    }
                    redundant.push(record);
                    continue;
                }
                locations.insert(record.location, (record.attributes, record.size));
                unique.push(record);
            }
            let count = unique.len();
            for (ordinal, record) in unique.into_iter().enumerate() {
                check_cancel(cancel)?;
                let original_len = record.mapped.len();
                let name = if count == 1 {
                    record.mapped
                } else {
                    add_suffix(&record.mapped, ordinal + 1)
                };
                if count > 1 {
                    let parts = components(&name, false, limits)?;
                    if self.paths.insert(&parts, false, limits)? {
                        return Err(StagingError::Collision { name });
                    }
                }
                self.path_total = self
                    .path_total
                    .checked_add(name.len() - original_len)
                    .filter(|&total| total <= limits.max_total_path_bytes)
                    .ok_or(StagingError::Limit {
                        resource: "archive path bytes",
                    })?;
                self.records[record.index] = Some(PlannedRecord {
                    name,
                    redundant: false,
                });
            }
            for record in redundant {
                check_cancel(cancel)?;
                budget.path_bytes = budget
                    .path_bytes
                    .checked_add(record.mapped.len())
                    .filter(|&total| total <= limits.max_total_path_bytes)
                    .ok_or(StagingError::Limit {
                        resource: "archive path bytes",
                    })?;
                self.records[record.index] = Some(PlannedRecord {
                    name: record.mapped,
                    redundant: true,
                });
            }
        }
        Ok(InnoPlan {
            records: self.records,
        })
    }
}

/// Admit authored destinations and assign stable suffixes before decoding payloads.
fn plan_entries(
    archive: &::inno::Inno<File>,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<InnoPlan, StagingError> {
    let mut planner = InnoPlanner::new(archive.file_entries().len(), budget.path_bytes);
    for (index, file) in archive.file_entries().iter().enumerate() {
        if file.r#type() != ::inno::entry::file::FileType::UserFile {
            continue;
        }
        check_cancel(cancel)?;
        let destination = file.destination().ok_or_else(|| {
            StagingError::Input(io::Error::other("Inno user file has no destination"))
        })?;
        let authored = destination.as_str();
        let location = file.location();
        let location_entry = archive
            .file_locations()
            .get(location as usize)
            .ok_or_else(|| {
                StagingError::Input(io::Error::other("Inno user file has no embedded location"))
            })?;
        let chunk = location_entry.chunk();
        if chunk.first_slice() != 0 || chunk.last_slice() != 0 {
            return Err(StagingError::InnoSplitMember {
                name: authored.to_owned(),
            });
        }
        if chunk.is_encrypted() {
            return Err(StagingError::InnoEncryptedMember {
                name: authored.to_owned(),
            });
        }
        if file.attributes() & 0x400 != 0 {
            return Err(StagingError::InnoReparseMember {
                name: authored.to_owned(),
            });
        }
        if location_entry.file().size() > limits.max_file_bytes {
            return Err(StagingError::Limit {
                resource: "Inno member bytes",
            });
        }
        planner.push(
            authored,
            index,
            location,
            file.attributes(),
            location_entry.file().size(),
            limits,
        )?;
    }
    planner.finish(budget, limits, cancel)
}

/// Add an Inno duplicate ordinal before the final extension, or at the end.
fn add_suffix(name: &str, ordinal: usize) -> String {
    let split = name.rfind(['/', '\\']).map_or(0, |index| index + 1);
    match name[split..].rfind('.') {
        Some(extension) if extension > 0 => {
            let point = split + extension;
            format!("{},{}{}", &name[..point], ordinal, &name[point..])
        }
        _ => format!("{name},{}", ordinal),
    }
}

/// Map only a leading Inno code constant to a literal Windows-safe root.
fn map_code_root(name: &str) -> Result<String, StagingError> {
    let Some(rest) = name.strip_prefix("{code:") else {
        return Ok(name.to_owned());
    };
    let end = rest.find('}').ok_or_else(|| unsafe_inno_path(name))?;
    let identifier = &rest[..end];
    if identifier.is_empty()
        || !identifier.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
    {
        return Err(unsafe_inno_path(name));
    }
    let suffix = &rest[end + 1..];
    if !suffix.is_empty() && !suffix.starts_with('\\') && !suffix.starts_with('/') {
        return Err(unsafe_inno_path(name));
    }
    Ok(format!("{{code_{identifier}}}{suffix}"))
}

fn unsafe_inno_path(name: &str) -> StagingError {
    StagingError::UnsafePath {
        name: name.to_owned(),
        reason: "invalid Inno code constant root",
    }
}

#[cfg(test)]
mod tests {
    use super::{CancellationToken, InnoPlanner, add_suffix, components, map_code_root};
    use crate::staging::{Budget, StagingError, StagingLimits};

    #[test]
    fn maps_only_valid_leading_code_roots() {
        assert_eq!(
            map_code_root(r"{code:GetInstallDir}\Zed.exe").unwrap(),
            r"{code_GetInstallDir}\Zed.exe"
        );
        let mapped = map_code_root(r"{code:GetInstallDir}\Zed.exe").unwrap();
        assert_eq!(
            components(&mapped, false, &StagingLimits::default()).unwrap(),
            ["{code_GetInstallDir}", "Zed.exe"]
        );
        assert!(
            components(
                r"{code:GetInstallDir}\Zed.exe",
                false,
                &StagingLimits::default()
            )
            .is_err()
        );
        let traversal = map_code_root(r"{code:GetInstallDir}\..\escape").unwrap();
        assert!(components(&traversal, false, &StagingLimits::default()).is_err());
        assert!(map_code_root(r"folder\{code:GetInstallDir}\Zed.exe").is_ok());
        for path in [
            "{code:}",
            "{code:GetInstallDir",
            "{code:Bad-Name}\\file",
            "{code:GetInstallDir}suffix",
            "{code:GetInstallDir}:stream",
        ] {
            assert!(map_code_root(path).is_err(), "{path}");
        }
    }

    #[test]
    fn mapped_and_raw_case_aliases_fail_shared_path_admission() {
        let limits = StagingLimits::default();
        for (left, right) in [
            (
                r"{code:GetInstallDir}\Zed.exe",
                r"{code_GetInstallDir}\Zed.exe",
            ),
            (r"Folder\Zed.exe", "folder/Zed.exe"),
            (r"Folder\Zed.exe", "Folder/Zed.exe"),
        ] {
            let mut planner = InnoPlanner::new(2, 0);
            planner.push(left, 0, 0, 0, 4, &limits).unwrap();
            assert!(matches!(
                planner.push(right, 1, 1, 0, 4, &limits),
                Err(StagingError::Collision { .. })
            ));
        }
    }

    #[test]
    fn duplicate_suffix_precedes_extension_and_appends_without_one() {
        assert_eq!(add_suffix(r"bin\tool.exe", 1), r"bin\tool,1.exe");
        assert_eq!(add_suffix("README", 2), "README,2");
        assert_eq!(add_suffix(".profile", 1), ".profile,1");
    }

    #[test]
    fn duplicate_path_budget_counts_only_the_added_suffix_bytes() {
        for (limit, accepted) in [(13, false), (14, true)] {
            let limits = StagingLimits {
                max_total_path_bytes: limit,
                ..StagingLimits::default()
            };
            let mut planner = InnoPlanner::new(2, 0);
            planner.push("a.txt", 0, 0, 0, 1, &limits).unwrap();
            planner.push("a.txt", 1, 1, 0, 1, &limits).unwrap();
            let result = planner.finish(&mut Budget::default(), &limits, &CancellationToken::new());
            assert_eq!(result.is_ok(), accepted);
        }
    }

    #[test]
    fn authored_suffix_is_reserved_before_duplicate_numbering() {
        let limits = StagingLimits::default();
        let mut planner = InnoPlanner::new(3, 0);
        planner.push("app.exe", 0, 4, 0, 4, &limits).unwrap();
        planner.push("app.exe", 1, 5, 0, 4, &limits).unwrap();
        planner.push("app,1.exe", 2, 6, 0, 4, &limits).unwrap();
        assert!(matches!(
            planner.finish(&mut Budget::default(), &limits, &CancellationToken::new()),
            Err(StagingError::Collision { .. })
        ));
    }

    #[test]
    fn repeated_location_conflicts_and_redundant_path_bytes_are_planned() {
        let limits = StagingLimits::default();
        let mut conflict = InnoPlanner::new(2, 0);
        conflict.push("same.bin", 0, 7, 0x20, 9, &limits).unwrap();
        conflict.push("same.bin", 1, 7, 0x21, 9, &limits).unwrap();
        assert!(matches!(
            conflict.finish(&mut Budget::default(), &limits, &CancellationToken::new()),
            Err(StagingError::Collision { .. })
        ));

        let mut duplicate = InnoPlanner::new(2, 0);
        duplicate.push("same.bin", 0, 7, 0x20, 9, &limits).unwrap();
        duplicate.push("same.bin", 1, 7, 0x20, 9, &limits).unwrap();
        let mut budget = Budget::default();
        let plan = duplicate
            .finish(&mut budget, &limits, &CancellationToken::new())
            .unwrap();
        assert_eq!(budget.path_bytes, "same.bin".len());
        assert!(!plan.records[0].as_ref().unwrap().redundant);
        assert!(plan.records[1].as_ref().unwrap().redundant);
    }

    #[test]
    fn all_unique_locations_are_numbered_in_entry_order() {
        let limits = StagingLimits::default();
        let mut planner = InnoPlanner::new(4, 0);
        planner.push("tool.exe", 0, 3, 0, 2, &limits).unwrap();
        planner.push("tool.exe", 1, 2, 0, 2, &limits).unwrap();
        planner.push("tool.exe", 2, 3, 0, 2, &limits).unwrap();
        planner.push("tool.exe", 3, 8, 0, 2, &limits).unwrap();
        let plan = planner
            .finish(&mut Budget::default(), &limits, &CancellationToken::new())
            .unwrap();
        assert_eq!(plan.records[0].as_ref().unwrap().name, "tool,1.exe");
        assert_eq!(plan.records[1].as_ref().unwrap().name, "tool,2.exe");
        assert!(plan.records[2].as_ref().unwrap().redundant);
        assert_eq!(plan.records[3].as_ref().unwrap().name, "tool,3.exe");
    }
}
