//! Windows-safe relative names, independent of the build host's path parser.
//! Unicode names retain their spelling and both archive separators are accepted.

use std::{collections::BTreeMap, path::PathBuf};

use super::{StagingError, StagingLimits};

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
    let stem = part
        .split('.')
        .next()
        .unwrap()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered.is_some_and(|n| {
        matches!(
            n,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
    }) {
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

/// Compare Unicode aliases using Windows ordinal rules without normalizing the stored name.
pub(super) fn same_name(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        return left.eq_ignore_ascii_case(right);
    }
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};
        let left: Vec<_> = left.encode_utf16().collect();
        let right: Vec<_> = right.encode_utf16().collect();
        // SAFETY: Both slices remain alive for the call and carry their exact lengths.
        unsafe { CompareStringOrdinal(&left, &right, true) == CSTR_EQUAL }
    }
    #[cfg(not(windows))]
    {
        left.to_uppercase() == right.to_uppercase()
    }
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
