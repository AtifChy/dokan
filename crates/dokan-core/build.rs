//! Strip full-line comments and surrounding whitespace from embedded PowerShell scripts.

use std::{env, fs, path::PathBuf};

fn strip_script(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        out.push_str(trimmed);
        out.push('\n');
    }
    out
}

fn main() {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR must be set"));
    for name in ["bridge.ps1", "compat.ps1"] {
        let input = PathBuf::from("src/powershell").join(name);
        println!("cargo:rerun-if-changed={}", input.display());
        let source = fs::read_to_string(&input).expect("read embedded PowerShell script");
        let stripped = strip_script(&source);
        fs::write(out_dir.join(name), stripped).expect("write stripped PowerShell script");
    }
}
