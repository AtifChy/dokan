use std::process::Output;

/// Assert command success and return UTF-8 stdout, keeping stderr on failure.
pub fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
