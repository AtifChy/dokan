//! Standalone native command launcher.
#[cfg(windows)]
mod windows;

/// Launch the configured target and preserve its exit status for the calling shell.
fn main() {
    #[cfg(windows)]
    match windows::run() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("dokan-shim: {error}");
            std::process::exit(1);
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("dokan-shim requires Windows");
        std::process::exit(1);
    }
}
