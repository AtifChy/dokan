//! Strip full-line comments and surrounding whitespace from embedded PowerShell scripts.
//! Every embedded script must avoid indentation-sensitive multiline string literals.

use std::{env, fs, path::PathBuf};

const UTF8_BOM: &[u8] = &[0xef, 0xbb, 0xbf];

fn strip_script(source: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(UTF8_BOM.len() + source.len());
    out.extend_from_slice(UTF8_BOM);
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        out.extend_from_slice(trimmed.as_bytes());
        out.push(b'\n');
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
