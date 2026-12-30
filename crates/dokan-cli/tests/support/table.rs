/// Parse redirected ASCII table cells without depending on border padding.
pub fn table_rows(output: &str) -> Vec<Vec<&str>> {
    assert!(output.starts_with('+') && !output.contains('\x1b') && !output.contains('\t'));
    output
        .lines()
        .filter(|line| line.starts_with('|'))
        .map(|line| line.trim_matches('|').split('|').map(str::trim).collect())
        .collect()
}
