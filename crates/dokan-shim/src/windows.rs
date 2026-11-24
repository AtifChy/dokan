use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read},
    os::windows::{ffi::OsStringExt, process::CommandExt},
    process::{Command, Stdio},
};

use dokan_shim::{SHIM_CONFIG_LIMIT, ShimConfig};
use windows::{
    Win32::{
        Foundation::{ERROR_INVALID_HANDLE, GetHandleInformation},
        System::{
            Console::{
                GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
                SetConsoleCtrlHandler,
            },
            Environment::GetCommandLineW,
        },
    },
    core::{BOOL, HRESULT},
};

// The shim keeps waiting while the target handles the shared console signal.
unsafe extern "system" fn console_control(event: u32) -> BOOL {
    (event <= 1).into()
}

/// Remove only argv[0], leaving the caller's quoting and UTF-16 tail untouched.
fn argument_tail(command: &[u16]) -> &[u16] {
    let mut quoted = false;
    let mut position = 0;
    while position < command.len() {
        match command[position] {
            34 => quoted = !quoted,
            32 | 9 if !quoted => break,
            _ => (),
        }
        position += 1;
    }
    while position < command.len() && matches!(command[position], 32 | 9) {
        position += 1;
    }
    &command[position..]
}

/// Borrow Windows' process command line and copy its untouched argument tail.
fn raw_arguments() -> io::Result<OsString> {
    // SAFETY: Windows owns this immutable, NUL-terminated process command line
    // for the process lifetime. Windows command lines are at most 32767 units.
    unsafe {
        let pointer = GetCommandLineW();
        if pointer.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut length = 0;
        while length < 32768 && *pointer.0.add(length) != 0 {
            length += 1;
        }
        if length == 32768 {
            return Err(io::Error::other("command line exceeds the Windows limit"));
        }
        let command = std::slice::from_raw_parts(pointer.0, length);
        Ok(OsString::from_wide(argument_tail(command)))
    }
}

/// Use NUL for stale standard handles that would otherwise prevent spawning.
fn inherited_stdio(stream: STD_HANDLE) -> Stdio {
    // SAFETY: The stream is a standard handle selector and flags is writable.
    // Neither call takes ownership of the handle.
    unsafe {
        let mut flags = 0;
        if let Ok(handle) = GetStdHandle(stream)
            && GetHandleInformation(handle, &mut flags)
                .is_err_and(|error| error.code() == HRESULT::from_win32(ERROR_INVALID_HANDLE.0))
        {
            return Stdio::null();
        }
    }
    Stdio::inherit()
}

/// Read the bounded adjacent config and synchronously forward to the native target.
pub(super) fn run() -> io::Result<i32> {
    let executable = std::env::current_exe()?;
    let config_path = executable.with_extension("shim");
    let mut bytes = Vec::new();
    File::open(&config_path)?
        .take(SHIM_CONFIG_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > SHIM_CONFIG_LIMIT {
        return Err(io::Error::other("shim config exceeds 64 KiB"));
    }
    let config: ShimConfig = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    if !matches!(config.schema_version, 1 | 2)
        || !config.target.is_absolute()
        || config.target == executable
        || !config
            .target
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com"))
    {
        return Err(io::Error::other("invalid native shim config"));
    }
    // SAFETY: The callback uses no shared state and remains valid until exit.
    // A custom handler is not inherited by the spawned target process.
    unsafe {
        SetConsoleCtrlHandler(Some(console_control), true)?;
    }
    let mut command = Command::new(config.target);
    command
        .stdin(inherited_stdio(STD_INPUT_HANDLE))
        .stdout(inherited_stdio(STD_OUTPUT_HANDLE))
        .stderr(inherited_stdio(STD_ERROR_HANDLE));
    if let Some(arguments) = config.arguments.filter(|args| !args.is_empty()) {
        command.raw_arg(arguments);
    }
    let arguments = raw_arguments()?;
    if !arguments.is_empty() {
        command.raw_arg(arguments);
    }
    if let Some(suffix) = config.argument_suffix.filter(|text| !text.is_empty()) {
        command.raw_arg(suffix);
    }
    let status = command.status()?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    /// Preserve Windows quoting and raw UTF-16 after removing only argv[0].
    fn skips_only_the_program_name_and_preserves_the_raw_utf16_tail() {
        for (line, tail) in [
            (
                r#""C:\with spaces\alias.exe"  "" "a\"b" trailing\"#,
                r#""" "a\"b" trailing\"#,
            ),
            ("alias.exe\t日本語  --flag", "日本語  --flag"),
            ("alias.exe", ""),
        ] {
            let command: Vec<_> = line.encode_utf16().collect();
            assert_eq!(
                argument_tail(&command),
                tail.encode_utf16().collect::<Vec<_>>()
            );
        }
        let raw = [b'a' as u16, b' ' as u16, 0xd800, b'x' as u16];
        assert_eq!(argument_tail(&raw), &[0xd800, b'x' as u16]);
    }
}
