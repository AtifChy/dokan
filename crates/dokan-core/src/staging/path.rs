//! Windows-safe relative names, independent of the build host's path parser.
//! Initial policy is ASCII, with both ZIP separator spellings accepted.

use std::{collections::BTreeMap, path::PathBuf};

use super::{StagingError, StagingLimits};

pub(super) fn components(
    value: &str,
    directory: bool,
    limits: &StagingLimits,
) -> Result<Vec<String>, StagingError> {
    let invalid = |reason| StagingError::UnsafePath {
        name: value.to_owned(),
        reason,
    };
    if value.len() > limits.max_path_bytes || !value.is_ascii() {
        return Err(invalid("path must be ASCII and within the byte limit"));
    }
    let value = value.replace('\\', "/");
    let value = if directory {
        value.strip_suffix('/').unwrap_or(&value)
    } else {
        &value
    };
    let mut result = Vec::new();
    for part in value.split('/') {
        if part.is_empty()
            || matches!(part, "." | "..")
            || part.len() > 255
            || part.ends_with(['.', ' '])
            || part
                .bytes()
                .any(|b| b < 32 || b == 127 || b"<>:\"|?*".contains(&b))
        {
            return Err(invalid(
                "empty, traversing, absolute, or Windows-invalid component",
            ));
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
        ) || numbered.is_some_and(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9'))
        {
            return Err(invalid("Windows device names are not allowed"));
        }
        result.push(part.to_owned());
        if result.len() > limits.max_path_depth {
            return Err(invalid("path depth limit exceeded"));
        }
    }
    Ok(result)
}

pub(super) fn relative(parts: &[String]) -> PathBuf {
    parts.iter().collect()
}

#[derive(Default)]
pub(super) struct Paths {
    // Key is case-folded; original spelling catches directory aliases as well.
    nodes: BTreeMap<String, (String, bool)>,
}

impl Paths {
    pub fn insert(
        &mut self,
        parts: &[String],
        directory: bool,
        limits: &StagingLimits,
    ) -> Result<(), StagingError> {
        let mut spelling = String::new();
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                spelling.push('/')
            }
            spelling.push_str(part);
            let key = spelling.to_ascii_lowercase();
            let is_dir = index + 1 < parts.len() || directory;
            if let Some((previous, previous_dir)) = self.nodes.get(&key) {
                if previous != &spelling || !previous_dir || !is_dir {
                    return Err(StagingError::Collision { name: spelling });
                }
            } else {
                if self.nodes.len() >= limits.max_output_nodes {
                    return Err(StagingError::Limit {
                        resource: "filesystem nodes",
                    });
                }
                self.nodes.insert(key, (spelling.clone(), is_dir));
            }
        }
        Ok(())
    }

    pub fn directory_count(&self) -> usize {
        self.nodes
            .values()
            .filter(|(_, directory)| *directory)
            .count()
    }
}
