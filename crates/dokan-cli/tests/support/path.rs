use std::{fs, path::Path};

/// Resolve a fixture path so 8.3 short temp names do not decide comparisons.
pub fn resolved(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap();
    let text = canonical.to_string_lossy().into_owned();
    text.strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or(text)
}
