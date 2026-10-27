//! Bounded comparison of the ASCII version forms used by Scoop recipes.
use std::cmp::Ordering;

const MAX_VERSION_BYTES: usize = 1024;
const MAX_PARTS: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum VersionError {
    #[error("unsupported version '{version}': {reason}")]
    Unsupported {
        version: String,
        reason: &'static str,
    },
}

/// Compare the candidate to the reference, preserving their original spelling.
/// The supported contract follows pinned Scoop Compare-Version, without executing PowerShell.
pub fn compare_versions(reference: &str, candidate: &str) -> Result<Ordering, VersionError> {
    for version in [reference, candidate] {
        if version.is_empty()
            || version.len() > MAX_VERSION_BYTES
            || !version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
        {
            return Err(invalid(
                version,
                "expected at most 1024 ASCII letters, digits or .-_+",
            ));
        }
        let mut count = 0;
        for segment in version
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
        {
            segment
                .parse::<i64>()
                .map_err(|_| invalid(version, "numeric segment exceeds signed 64-bit range"))?;
            count += 1;
            if count > MAX_PARTS {
                return Err(invalid(version, "more than 256 comparison parts"));
            }
        }
        if !version.bytes().any(|b| b.is_ascii_alphanumeric()) {
            return Err(invalid(version, "version has no comparison parts"));
        }
        for delimiter in *b"-._" {
            parts(version, delimiter)?;
        }
    }
    Ok(compare(reference, candidate, b'-')?.unwrap_or(Ordering::Equal))
}

/// Keep failures contextual without interpreting unsupported upstream strings.
fn invalid(version: &str, reason: &'static str) -> VersionError {
    VersionError::Unsupported {
        version: version.chars().take(MAX_VERSION_BYTES).collect(),
        reason,
    }
}

enum Part<'a> {
    Number(i64),
    Text(&'a str),
}

/// Separate ASCII letter runs and delimiters like Scoop SplitVersion.
fn parts(version: &str, delimiter: u8) -> Result<Vec<Part<'_>>, VersionError> {
    let mut result = Vec::new();
    let bytes = version.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        if bytes[start] == delimiter || bytes[start] == b'+' {
            start += 1;
            continue;
        }
        let letters = bytes[start].is_ascii_alphabetic();
        let mut end = start + 1;
        while end < bytes.len()
            && bytes[end] != delimiter
            && bytes[end] != b'+'
            && bytes[end].is_ascii_alphabetic() == letters
        {
            end += 1;
        }
        let text = &version[start..end];
        if text.bytes().all(|b| b.is_ascii_digit()) {
            result.push(Part::Number(text.parse().map_err(|_| {
                invalid(version, "numeric segment exceeds signed 64-bit range")
            })?));
        } else {
            result.push(Part::Text(text));
        }
        if result.len() > MAX_PARTS {
            return Err(invalid(version, "more than 256 comparison parts"));
        }
        start = end;
    }
    if result.is_empty() {
        return Err(invalid(version, "version has no comparison parts"));
    }
    Ok(result)
}

/// Recurse only through the fixed -, . and _ delimiter hierarchy.
fn compare(
    reference: &str,
    candidate: &str,
    delimiter: u8,
) -> Result<Option<Ordering>, VersionError> {
    let normalize = |b: u8| {
        if b == b'+' {
            b'-'
        } else {
            b.to_ascii_lowercase()
        }
    };
    if reference
        .bytes()
        .map(normalize)
        .eq(candidate.bytes().map(normalize))
    {
        return Ok(Some(Ordering::Equal));
    }
    let left = parts(reference, delimiter)?;
    let right = parts(candidate, delimiter)?;
    for i in 0..left.len().max(right.len()) {
        let order = match (left.get(i), right.get(i)) {
            (None, Some(part)) => {
                if prerelease(part) {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (Some(part), None) => {
                if prerelease(part) {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (Some(Part::Number(a)), Some(Part::Number(b))) => b.cmp(a),
            (Some(a), Some(b)) => {
                let a = text(a);
                let b = text(b);
                if delimiter == b'-' && (a.contains('.') || b.contains('.')) {
                    match compare(&a, &b, b'.')? {
                        Some(order) => order,
                        None => return Ok(None),
                    }
                } else if delimiter != b'_' && (a.contains('_') || b.contains('_')) {
                    match compare(&a, &b, b'_')? {
                        Some(order) => order,
                        None => return Ok(None),
                    }
                } else {
                    b.to_ascii_lowercase().cmp(&a.to_ascii_lowercase())
                }
            }
            (None, None) => Ordering::Equal,
        };
        if order != Ordering::Equal {
            return Ok(Some(order));
        }
    }
    // Pinned Scoop falls through without output for token-equivalent spellings.
    // Its recursive caller returns that empty result immediately, even before later suffixes.
    Ok(None)
}

/// Mixed numeric/text comparison uses canonical numeric text, matching PowerShell coercion.
fn text<'a>(part: &'a Part<'_>) -> std::borrow::Cow<'a, str> {
    match part {
        Part::Number(n) => n.to_string().into(),
        Part::Text(s) => (*s).into(),
    }
}

/// Scoop treats alpha, beta, rc and pre suffixes as prerelease markers.
fn prerelease(part: &Part<'_>) -> bool {
    let value = text(part).to_ascii_lowercase();
    ["alpha", "beta", "rc", "pre"]
        .iter()
        .any(|marker| value.contains(marker))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Numeric, textual and suffix ordering follow the supported upstream comparison contract.
    #[test]
    fn versions_cover_non_semver_shapes_without_changing_strings() {
        for (old, new, expected) in [
            ("1.9", "1.10", Ordering::Greater),
            ("1.01", "1.1", Ordering::Equal),
            ("1.2", "1.2.0", Ordering::Greater),
            ("1.2-beta", "1.2", Ordering::Greater),
            ("1.2", "1.2-rc1", Ordering::Less),
            ("1.0", "1.0+2", Ordering::Greater),
            ("2025.12.31", "2026.01.01", Ordering::Greater),
            ("1_2", "1_10", Ordering::Greater),
            ("v1.2", "v1.3", Ordering::Greater),
            ("1.0-RC1", "1.0-rc1", Ordering::Equal),
        ] {
            assert_eq!(
                compare_versions(old, new).unwrap(),
                expected,
                "{old} -> {new}"
            );
        }
    }
    /// Unsupported and oversized input fails instead of silently choosing an ordering.
    #[test]
    fn versions_reject_unknown_forms_and_overflow() {
        for value in ["", "../1", "1:2", "rélease", "9223372036854775808", "___"] {
            assert!(compare_versions("1", value).is_err(), "{value}");
        }
        assert!(compare_versions("1", &"1".repeat(1025)).is_err());
        assert!(compare_versions("1", &"1-".repeat(257)).is_err());
    }
}
