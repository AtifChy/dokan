use std::{env, fs, path::PathBuf};

/// Discover canonical paths for available PowerShell engines on PATH.
pub fn engines() -> Vec<PathBuf> {
    let path = env::var_os("PATH").expect("PowerShell tests require PATH");
    let engines: Vec<_> = ["powershell.exe", "pwsh.exe"]
        .into_iter()
        .filter_map(|name| {
            env::split_paths(&path)
                .map(|directory| directory.join(name))
                .find(|candidate| candidate.is_file())
                .map(|candidate| {
                    fs::canonicalize(candidate).expect("resolve PowerShell executable")
                })
        })
        .collect();
    assert!(
        !engines.is_empty(),
        "PowerShell tests require powershell.exe or pwsh.exe on PATH"
    );
    engines
}
