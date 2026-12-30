//! Shared directory placeholder expansion matching Scoop's longest-first substitution.
use std::path::Path;

/// Replace `$original_dir`, `$persist_dir`, and `$dir`, leaving unknown tokens literal.
pub(super) fn expand_dir_placeholders(
    value: &str,
    current: &Path,
    original: &Path,
    persist: &Path,
) -> String {
    value
        .replace("$original_dir", &original.to_string_lossy())
        .replace("$persist_dir", &persist.to_string_lossy())
        .replace("$dir", &current.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_known_directory_placeholders_and_preserves_unknown_text() {
        let expanded = expand_dir_placeholders(
            "--cur \"$dir\" --orig \"$original_dir\" --save \"$persist_dir\" --lit $version $other",
            Path::new(r"C:\dokan\apps\app\current"),
            Path::new(r"C:\dokan\apps\app\generations\g1\payload"),
            Path::new(r"C:\dokan\persist\app"),
        );
        assert_eq!(
            expanded,
            r#"--cur "C:\dokan\apps\app\current" --orig "C:\dokan\apps\app\generations\g1\payload" --save "C:\dokan\persist\app" --lit $version $other"#
        );
    }
}
