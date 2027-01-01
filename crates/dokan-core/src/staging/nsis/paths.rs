//! Static output paths for NSIS SetOutPath and File instructions.
use std::collections::{BTreeMap, BTreeSet};

use super::*;

const SET_DIRECTORY: u32 = 11;
const EXTRACT_FILE: u32 = 20;
const RECORD_SIZE: usize = 28;

/// Read one bounded NSIS string, keeping recognized variable roots local.
fn string(table: &[u8], index: u32, max: usize) -> Result<(bool, String), StagingError> {
    let wide = table.starts_with(&[0, 0]);
    let offset = (index as usize)
        .checked_mul(if wide { 2 } else { 1 })
        .ok_or_else(invalid)?;
    let bytes = table.get(offset..).ok_or_else(invalid)?;
    let mut bytes = &bytes[..bytes.len().min(max.saturating_add(4).saturating_mul(2))];
    let variable = match bytes {
        [3, 0, low, high, tail @ ..] if wide => {
            bytes = tail;
            Some((*low, *high))
        }
        [0xfd | 3, low, high, tail @ ..] if !wide => {
            bytes = tail;
            Some((*low, *high))
        }
        _ => None,
    };
    let text = if wide {
        let units = bytes.as_chunks::<2>().0;
        let n = units
            .iter()
            .position(|u| *u == [0, 0])
            .ok_or_else(invalid)?;
        String::from_utf16(
            &units[..n]
                .iter()
                .map(|u| u16::from_le_bytes(*u))
                .collect::<Vec<_>>(),
        )
        .map_err(|_| invalid())?
    } else {
        let n = bytes.iter().position(|&b| b == 0).ok_or_else(invalid)?;
        if !bytes[..n].is_ascii() {
            return Err(invalid());
        }
        String::from_utf8(bytes[..n].to_vec()).map_err(|_| invalid())?
    };
    let low = match variable {
        None => return Ok((false, text)),
        Some((low, 0x80)) => low,
        _ => return Err(invalid()),
    };
    let root = match low {
        0x95 | 0x9f => String::new(), // $INSTDIR and the saved output directory
        0x9a => "$PLUGINSDIR".to_owned(),
        0x80..=0x89 => format!("${}", low - 0x80),
        0x8a..=0x93 => format!("$R{}", low - 0x8a),
        _ => return Err(invalid()),
    };
    if text.is_empty() {
        return Ok((true, root));
    }
    let tail = text.strip_prefix('\\').ok_or_else(invalid)?;
    Ok((
        true,
        if root.is_empty() {
            tail.to_owned()
        } else {
            format!("{root}/{tail}")
        },
    ))
}

/// Read only the instruction and string tables, accounting for PE32+ block offsets.
pub(super) fn members(
    header: &[u8],
    pe64: bool,
    budget: &mut Budget,
    limits: &StagingLimits,
    cancel: &CancellationToken,
) -> Result<Vec<(String, u32)>, StagingError> {
    let stride = if pe64 { 12 } else { 8 };
    let block = |index: usize| -> Result<usize, StagingError> {
        let pos = 4 + index * stride;
        let data = header.get(pos..pos + stride).ok_or_else(invalid)?;
        if pe64 && pe::u32_at(data, 4) != 0 {
            return Err(invalid());
        }
        Ok(pe::u32_at(data, 0) as usize)
    };
    let start = block(2)?;
    let strings = block(3)?;
    let table = header.get(strings..block(4)?).ok_or_else(invalid)?;
    let records = header.get(start..strings).ok_or_else(invalid)?;
    if start < 4 + 5 * stride
        || records.len() as u64 != u64::from(pe::u32_at(header, 3 * stride)) * RECORD_SIZE as u64
    {
        return Err(invalid());
    }
    let mut current = String::new();
    let mut directories = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut paths = Vec::new();
    let mut work = 0;
    for record in records.as_chunks::<RECORD_SIZE>().0 {
        check_cancel(cancel)?;
        match pe::u32_at(record, 0) {
            SET_DIRECTORY if pe::u32_at(record, 8) != 0 => {
                current = string(table, pe::u32_at(record, 4), limits.max_path_bytes)?.1;
                add(
                    &mut work,
                    current.len() as u64,
                    limits.max_total_path_bytes as u64,
                    "NSIS path bytes",
                )?;
                if !current.is_empty() {
                    components(&current, true, limits)?;
                }
            }
            EXTRACT_FILE => {
                budget.entries = budget
                    .entries
                    .checked_add(1)
                    .filter(|&n| n <= limits.max_entries)
                    .ok_or(StagingError::Limit {
                        resource: "NSIS file records",
                    })?;
                let (rooted, mut name) =
                    string(table, pe::u32_at(record, 8), limits.max_path_bytes)?;
                if !rooted && !current.is_empty() {
                    name = format!("{current}/{name}");
                }
                add(
                    &mut work,
                    name.len() as u64,
                    limits.max_total_path_bytes as u64,
                    "NSIS path bytes",
                )?;
                let mut parts = components(&name, false, limits)?;
                // SetOutPath can spell the same Windows directory as Doc and doc.
                let mut parent = 0;
                let parents = parts.len() - 1;
                for part in &mut parts[..parents] {
                    let id = directories.len() + 1;
                    let (id, spelling) = directories
                        .entry((parent, part.to_ascii_lowercase()))
                        .or_insert_with(|| (id, part.clone()));
                    if *id > limits.max_output_nodes {
                        return Err(StagingError::Limit {
                            resource: "NSIS directories",
                        });
                    }
                    parent = *id;
                    part.clone_from(spelling);
                }
                let name = parts.join("/");
                let offset = pe::u32_at(record, 12);
                if seen.insert((name.clone(), offset)) {
                    paths.push((name, offset));
                }
            }
            _ => {}
        }
    }
    if paths.is_empty() {
        return Err(invalid());
    }
    preserve_variants(&mut paths);
    Ok(paths)
}

/// Keep the final variant at the authored path like 7-Zip. Common admission
/// checks numbered alternatives against every other destination.
fn preserve_variants(paths: &mut [(String, u32)]) {
    let mut counts = BTreeMap::new();
    for (name, _) in paths.iter_mut().rev() {
        let count = counts.entry(name.clone()).or_insert(0usize);
        if *count != 0 {
            *name = path::add_suffix(name, *count);
        }
        *count += 1;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn last_variant_keeps_the_launcher_name() {
        let mut paths = [
            ("tool.exe".to_owned(), 0),
            ("bin/64/tool.ex2".to_owned(), 0),
            ("tool.exe".to_owned(), 100),
            ("tool.exe".to_owned(), 200),
        ];
        super::preserve_variants(&mut paths);
        assert_eq!(
            paths.map(|(name, _)| name),
            ["tool,2.exe", "bin/64/tool.ex2", "tool,1.exe", "tool.exe"]
        );
    }
}
