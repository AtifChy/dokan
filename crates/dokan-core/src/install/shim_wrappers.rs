//! Owned shell wrappers with literal paths and explicit interpreter selection.
use std::{collections::BTreeMap, path::Path};

use super::{StateError, fs::invalid};

/// Parse fixed arguments using Windows argument rules before emitting PowerShell literals.
#[cfg(windows)]
fn fixed_arguments(text: &str) -> Result<Vec<String>, StateError> {
    use windows::{
        Win32::{
            Foundation::{HLOCAL, LocalFree},
            UI::Shell::CommandLineToArgvW,
        },
        core::PCWSTR,
    };
    let wide: Vec<_> = format!("dokan-fixed {text}")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut count = 0;
    // SAFETY: Input is terminated UTF-16 and count is a writable output. Windows
    // owns the returned contiguous allocation until the matching LocalFree below.
    unsafe {
        let pointer = CommandLineToArgvW(PCWSTR(wide.as_ptr()), &mut count);
        if pointer.is_null() {
            return Err(invalid(
                Path::new("bin"),
                "could not parse fixed command arguments",
            ));
        }
        let parsed = std::slice::from_raw_parts(pointer, count as usize)
            .iter()
            .skip(1)
            .map(|value| {
                value.to_string().map_err(|_| {
                    invalid(
                        Path::new("bin"),
                        "fixed command argument is invalid Unicode",
                    )
                })
            })
            .collect();
        let _ = LocalFree(Some(HLOCAL(pointer.cast())));
        parsed
    }
}

/// Generate wrappers without looking up an engine or changing the caller's shell policy.
#[cfg(windows)]
pub(super) fn render(
    name: &str,
    target: &Path,
    arguments: Option<&str>,
) -> Result<BTreeMap<String, Vec<u8>>, StateError> {
    let path = dunce::simplified(target)
        .to_str()
        .ok_or_else(|| invalid(target, "wrapper path is not Unicode"))?
        .replace('\'', "''");
    let arguments = arguments.unwrap_or_default();
    let fixed = fixed_arguments(arguments)?
        .iter()
        .map(|value| format!("'{}'", value.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ");
    let ps = format!(
        "$path = '{path}'\r\n$fixed = @({fixed})\r\nif ($MyInvocation.ExpectingInput) {{ $input | & $path @fixed @args }} else {{ & $path @fixed @args }}\r\nexit $LASTEXITCODE\r\n"
    );
    // Delegate batch parsing and Unicode paths to the UTF-16 native launcher.
    let cmd = format!(
        "@echo off\r\n@setlocal DisableDelayedExpansion\r\n@\"%~dp0{name}.exe\" %*\r\n@exit /b %errorlevel%\r\n"
    );
    // A BOM is required for Unicode source on Windows PowerShell 5.1.
    let mut ps_bytes = vec![0xef, 0xbb, 0xbf];
    ps_bytes.extend(ps.as_bytes());
    Ok(BTreeMap::from([
        ("ps1".to_owned(), ps_bytes),
        ("cmd".to_owned(), cmd.into_bytes()),
    ]))
}
