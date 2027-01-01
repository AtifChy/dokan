//! Windows-safe relative names, independent of the build host's path parser.
//! Unicode names retain their spelling and both archive separators are accepted.

use std::{collections::BTreeMap, path::PathBuf};

use super::{StagingError, StagingLimits};
pub(super) use crate::fs_checks::ordinal_eq as same_name;

/// Add an installer duplicate ordinal before the final extension, or at the end.
pub(super) fn add_suffix(name: &str, ordinal: usize) -> String {
    let split = name.rfind(['/', '\\']).map_or(0, |index| index + 1);
    match name[split..].rfind('.') {
        Some(extension) if extension > 0 => {
            let point = split + extension;
            format!("{},{}{}", &name[..point], ordinal, &name[point..])
        }
        _ => format!("{name},{}", ordinal),
    }
}

/// Reject Windows namespace aliases and paths outside the private output tree.
pub(super) fn components(
    value: &str,
    directory: bool,
    limits: &StagingLimits,
) -> Result<Vec<String>, StagingError> {
    let invalid = |reason| StagingError::UnsafePath {
        name: value.to_owned(),
        reason,
    };
    if value.len() > limits.max_path_bytes {
        return Err(invalid("path byte limit exceeded"));
    }
    let value = value.replace('\\', "/");
    let value = if directory {
        value.strip_suffix('/').unwrap_or(&value)
    } else {
        &value
    };
    let mut result = Vec::new();
    for part in value.split('/') {
        if let Some(reason) = windows_component_error(part) {
            return Err(invalid(reason));
        }
        result.push(part.to_owned());
        if result.len() > limits.max_path_depth {
            return Err(invalid("path depth limit exceeded"));
        }
    }
    Ok(result)
}

/// Reject invalid Win32 names and namespace aliases in one path component.
pub(crate) fn windows_component_error(part: &str) -> Option<&'static str> {
    if part.is_empty()
        || part.len() > 255
        || part.ends_with(['.', ' '])
        || part
            .bytes()
            .any(|b| b < 32 || b == 127 || b"<>:\"/\\|?*".contains(&b))
    {
        return Some("empty, traversing, absolute, or Windows-invalid component");
    }
    let stem = part.split('.').next().unwrap().trim_end_matches(' ');
    let unicode_port = stem.len() > 3
        && stem.is_char_boundary(3)
        && (stem[..3].eq_ignore_ascii_case("COM") || stem[..3].eq_ignore_ascii_case("LPT"))
        && matches!(&stem[3..], "¹" | "²" | "³");
    if crate::fs_checks::is_windows_device_stem(stem)
        || stem.eq_ignore_ascii_case("CONIN$")
        || stem.eq_ignore_ascii_case("CONOUT$")
        || unicode_port
    {
        return Some("Windows device names are not allowed");
    }
    None
}

pub(super) fn relative(parts: &[String]) -> PathBuf {
    parts.iter().collect()
}

#[derive(Default)]
pub(super) struct Paths {
    // Key is case-folded; original spelling catches directory aliases as well.
    nodes: BTreeMap<String, (String, bool)>,
    // Bucket non-ASCII paths by UTF-16 length so ASCII inserts stay O(log N).
    unicode_nodes: BTreeMap<usize, Vec<(String, bool)>>,
}

impl Paths {
    pub fn insert(
        &mut self,
        parts: &[String],
        directory: bool,
        limits: &StagingLimits,
    ) -> Result<bool, StagingError> {
        let mut spelling = String::new();
        let mut duplicate_file = false;
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                spelling.push('/')
            }
            spelling.push_str(part);
            let key = spelling.to_ascii_lowercase();
            let is_dir = index + 1 < parts.len() || directory;
            let existing = self.nodes.get(&key).or_else(|| {
                (!spelling.is_ascii())
                    .then(|| {
                        let utf16_len = spelling.encode_utf16().count();
                        self.unicode_nodes.get(&utf16_len).and_then(|bucket| {
                            bucket
                                .iter()
                                .find(|(previous, _)| same_name(previous, &spelling))
                        })
                    })
                    .flatten()
            });
            if let Some((previous, previous_dir)) = existing {
                if previous != &spelling || *previous_dir != is_dir {
                    return Err(StagingError::Collision { name: spelling });
                }
                if index + 1 == parts.len() && !is_dir {
                    duplicate_file = true;
                }
            } else {
                if self.nodes.len() >= limits.max_output_nodes {
                    return Err(StagingError::Limit {
                        resource: "filesystem nodes",
                    });
                }
                if !spelling.is_ascii() {
                    let utf16_len = spelling.encode_utf16().count();
                    self.unicode_nodes
                        .entry(utf16_len)
                        .or_default()
                        .push((spelling.clone(), is_dir));
                }
                self.nodes.insert(key, (spelling.clone(), is_dir));
            }
        }
        Ok(duplicate_file)
    }

    pub fn directory_count(&self) -> usize {
        self.nodes
            .values()
            .filter(|(_, directory)| *directory)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Detect Unicode ordinal case collisions without scanning ASCII-only entries.
    #[test]
    fn unicode_case_collisions_are_detected_without_scanning_ascii_nodes() {
        let limits = StagingLimits::default();
        let mut paths = Paths::default();
        assert!(
            !paths
                .insert(&["über".to_owned(), "file.txt".to_owned()], false, &limits)
                .unwrap()
        );
        assert!(matches!(
            paths.insert(&["ÜBER".to_owned(), "file.txt".to_owned()], false, &limits),
            Err(StagingError::Collision { .. })
        ));
        assert!(matches!(
            paths.insert(&["über".to_owned(), "FILE.TXT".to_owned()], false, &limits),
            Err(StagingError::Collision { .. })
        ));
        #[cfg(windows)]
        {
            // Windows ordinal casing keeps non-ASCII Kelvin/long-s distinct from ASCII letters.
            assert!(!paths.insert(&["k".to_owned()], false, &limits).unwrap());
            assert!(!paths.insert(&["K".to_owned()], false, &limits).unwrap());
            assert!(!paths.insert(&["s".to_owned()], false, &limits).unwrap());
            assert!(!paths.insert(&["ſ".to_owned()], false, &limits).unwrap());
        }
    }

    /// Keep large mixed ASCII and Unicode trees fast by isolating non-ASCII checks.
    #[test]
    fn large_mixed_ascii_and_unicode_tree_inserts_linearly() {
        let limits = StagingLimits::default();
        let mut paths = Paths::default();
        paths
            .insert(
                &["日本語".to_owned(), "marker.txt".to_owned()],
                false,
                &limits,
            )
            .unwrap();
        for index in 0..10_000 {
            let dir = format!("dir{}", index / 100);
            let file = format!("file{index}.txt");
            paths.insert(&[dir, file], false, &limits).unwrap();
        }
        assert_eq!(paths.directory_count(), 101);
    }
}
