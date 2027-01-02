use core::{
    mem::{size_of, size_of_val},
    ptr::{null, null_mut},
};

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_INVALID_HANDLE, GENERIC_READ,
        GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    },
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Security::SECURITY_ATTRIBUTES,
    Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileAttributesW, GetFullPathNameW, OPEN_EXISTING, ReadFile, WriteFile,
    },
    System::{
        Console::{
            GetConsoleCP, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE,
            STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
        },
        Environment::GetCommandLineW,
        LibraryLoader::GetModuleFileNameW,
        Threading::{
            CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList,
            EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, GetStartupInfoW,
            INFINITE, InitializeProcThreadAttributeList, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOEXW,
            STARTUPINFOW, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

use crate::format::{HEADER, SHIM_CONFIG_LIMIT, parse_config};

const WIDE_LIMIT: usize = 32_768;
const LEGACY_PATH_LIMIT: usize = 260;
const SW_HIDE: u16 = 0;
const QUOTE: u16 = b'"' as u16;
const SPACE: u16 = b' ' as u16;
const TAB: u16 = b'\t' as u16;
const SLASH: u16 = b'\\' as u16;
const FORWARD_SLASH: u16 = b'/' as u16;
const COLON: u16 = b':' as u16;
const DOT: u16 = b'.' as u16;
const VERBATIM: &[u16] = &[SLASH, SLASH, b'?' as u16, SLASH];
const VERBATIM_UNC: &[u16] = &[
    SLASH,
    SLASH,
    b'?' as u16,
    SLASH,
    b'U' as u16,
    b'N' as u16,
    b'C' as u16,
    SLASH,
];
const SHIM_EXTENSION: &[u16] = &[
    b'.' as u16,
    b's' as u16,
    b'h' as u16,
    b'i' as u16,
    b'm' as u16,
    0,
];
const NULL_DEVICE: &[u16] = &[b'N' as u16, b'U' as u16, b'L' as u16, 0];
const PYTHON_MARKER: &[u16] = &[
    COLON,
    b'p' as u16,
    b'y' as u16,
    b't' as u16,
    b'h' as u16,
    b'o' as u16,
    b'n' as u16,
    b'3' as u16,
];
const PYTHON_NAMES: [&[u16]; 2] = [
    &[
        b'p' as u16,
        b'y' as u16,
        b't' as u16,
        b'h' as u16,
        b'o' as u16,
        b'n' as u16,
        b'3' as u16,
        DOT,
        b'e' as u16,
        b'x' as u16,
        b'e' as u16,
    ],
    &[
        b'p' as u16,
        b'y' as u16,
        b't' as u16,
        b'h' as u16,
        b'o' as u16,
        b'n' as u16,
        DOT,
        b'e' as u16,
        b'x' as u16,
        b'e' as u16,
    ],
];
const INVALID_CONFIG: &[u8] = b"dokan-shim: invalid native shim config\r\n";
const START_FAILED: &[u8] = b"dokan-shim: could not start target\r\n";
const PYTHON_MISSING: &[u8] =
    b"dokan-shim: Python was not found on PATH (python3.exe or python.exe)\r\n";

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: This wrapper owns every non-sentinel handle it contains.
            unsafe { CloseHandle(self.0) };
        }
    }
}

// Keep the launcher waiting while the child handles the shared console signal.
unsafe extern "system" fn console_control(event: u32) -> i32 {
    i32::from(event <= 1)
}

/// Remove argv[0] without reparsing or requoting the caller's arguments.
fn argument_tail(command: &[u16]) -> &[u16] {
    let mut quoted = false;
    let mut tail = command;
    while let Some((&unit, rest)) = tail.split_first() {
        match unit {
            QUOTE => quoted = !quoted,
            SPACE | TAB if !quoted => break,
            _ => (),
        }
        tail = rest;
    }
    while let Some((&(SPACE | TAB), rest)) = tail.split_first() {
        tail = rest;
    }
    tail
}

/// Borrow the process command line kept alive by Windows.
fn raw_arguments() -> Option<&'static [u16]> {
    // SAFETY: Windows owns this NUL-terminated array for the lifetime of this process.
    unsafe {
        let command = GetCommandLineW();
        if command.is_null() {
            return None;
        }
        for length in 0..WIDE_LIMIT {
            if *command.add(length) == 0 {
                return Some(argument_tail(core::slice::from_raw_parts(command, length)));
            }
        }
    }
    None
}

/// Check that CreateProcessW receives an absolute executable path, not a lookup name.
fn absolute_executable(path: &[u16]) -> bool {
    let separator = |unit| matches!(unit, SLASH | FORWARD_SLASH);
    let absolute = match path {
        [drive, COLON, root, ..] => {
            u8::try_from(*drive).is_ok_and(|drive| drive.is_ascii_alphabetic()) && separator(*root)
        }
        [first, second, next, ..] => separator(*first) && separator(*second) && *next != DOT,
        _ => false,
    };
    absolute
        && split_extension(path)
            .is_some_and(|(_, ext)| ascii_extension(ext, b".exe") || ascii_extension(ext, b".com"))
        && !path.contains(&QUOTE)
}

/// Resolve only the reserved marker against absolute directories in the launcher's PATH.
fn python_target<'a>(path: &mut [u16], resolved: &'a mut [u16]) -> Option<&'a [u16]> {
    // SAFETY: The environment name is NUL-terminated and path is writable stack storage.
    let length = unsafe {
        windows_sys::Win32::System::Environment::GetEnvironmentVariableW(
            windows_sys::w!("PATH"),
            path.as_mut_ptr(),
            path.len() as u32,
        )
    } as usize;
    if length == 0 || length >= path.len() {
        return None;
    }
    let search = path.get(..length)?;
    for name in PYTHON_NAMES {
        let mut start = 0;
        while start < search.len() {
            let mut quoted = false;
            let mut end = start;
            while end < search.len() {
                match search[end] {
                    QUOTE => quoted = !quoted,
                    unit if unit == b';' as u16 && !quoted => break,
                    _ => (),
                }
                end += 1;
            }
            let mut directory = search.get(start..end)?;
            let balanced_quotes = !quoted;
            if directory.first() == Some(&QUOTE) && directory.last() == Some(&QUOTE) {
                directory = directory.get(1..directory.len().checked_sub(1)?)?;
            }
            if !balanced_quotes {
                start = end.saturating_add(1);
                continue;
            }
            if directory.is_empty() || !absolute_directory(directory) {
                start = end.saturating_add(1);
                continue;
            }
            let capacity = resolved.len();
            let mut remaining = &mut *resolved;
            remaining = append(remaining, directory)?;
            if !matches!(directory.last(), Some(&SLASH | &FORWARD_SLASH)) {
                remaining = append(remaining, &[SLASH])?;
            }
            remaining = append(remaining, name)?;
            *remaining.first_mut()? = 0;
            let length = capacity.checked_sub(remaining.len())?;
            if absolute_executable(resolved.get(..length)?) {
                // SAFETY: Resolved contains a NUL-terminated absolute candidate path.
                let attributes = unsafe { GetFileAttributesW(resolved.as_ptr()) };
                if attributes != u32::MAX && attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
                    return resolved.get(..length);
                }
            }
            start = end.saturating_add(1);
        }
    }
    None
}

/// Accept drive-rooted and UNC search directories, never relative PATH entries.
fn absolute_directory(path: &[u16]) -> bool {
    matches!(path, [drive, COLON, SLASH | FORWARD_SLASH, ..]
        if u8::try_from(*drive).is_ok_and(|drive| drive.is_ascii_alphabetic()))
        || matches!(path, [SLASH, SLASH, next, ..] if *next != DOT)
}

/// Split off a candidate native executable extension.
fn split_extension(path: &[u16]) -> Option<(&[u16], &[u16])> {
    path.split_at_checked(path.len().checked_sub(4)?)
}

/// Compare an extension without narrowing non-ASCII Windows path units.
fn ascii_extension(extension: &[u16], expected: &[u8; 4]) -> bool {
    extension.iter().zip(expected).all(|(&unit, expected)| {
        u8::try_from(unit).is_ok_and(|unit| unit.eq_ignore_ascii_case(expected))
    })
}

/// Compare UTF-16 slices inline so the linker does not pull in CRT memcmp.
fn eq_units(left: &[u16], right: &[u16]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| a == b)
}

/// Remove a leading UTF-16 prefix inline without pulling in CRT memcmp.
fn strip_units<'a>(units: &'a [u16], prefix: &[u16]) -> Option<&'a [u16]> {
    let (head, tail) = units.split_at_checked(prefix.len())?;
    eq_units(head, prefix).then_some(tail)
}

/// Construct an adjacent sidecar path, including a verbatim prefix for long paths.
fn sidecar_path<'a>(module: &[u16], buffer: &'a mut [u16]) -> Option<&'a [u16]> {
    let (name, extension) = split_extension(module)?;
    if !ascii_extension(extension, b".exe") {
        return None;
    }
    let spare = if module.len() + 2 <= LEGACY_PATH_LIMIT || strip_units(module, VERBATIM).is_some()
    {
        let spare = append(buffer, name)?;
        append(spare, SHIM_EXTENSION)?
    } else if let Some(tail) = strip_units(name, &[SLASH, SLASH]) {
        let spare = append(buffer, VERBATIM_UNC)?;
        let spare = append(spare, tail)?;
        append(spare, SHIM_EXTENSION)?
    } else {
        let spare = append(buffer, VERBATIM)?;
        let spare = append(spare, name)?;
        append(spare, SHIM_EXTENSION)?
    };
    let unused = spare.len();
    buffer.get(..buffer.len() - unused)
}

/// Use a short DOS path for compatibility with targets that reject verbatim module paths.
fn application_name<'a>(target: &'a [u16], candidate: &'a mut [u16]) -> &'a [u16] {
    let Some(short) = short_application_name(target, candidate) else {
        return target;
    };
    let mut full = [0; LEGACY_PATH_LIMIT];
    // SAFETY: short includes its NUL and full is a writable, non-overlapping buffer.
    let length = unsafe {
        GetFullPathNameW(
            short.as_ptr(),
            full.len() as u32,
            full.as_mut_ptr(),
            null_mut(),
        )
    } as usize;
    // Keep the verbatim path if dropping the prefix changes what it resolves to.
    if length != 0
        && full
            .get(..length + 1)
            .is_some_and(|path| eq_units(path, short))
    {
        short
    } else {
        target
    }
}

/// Form a conventional path from a short verbatim DOS or UNC name for validation.
fn short_application_name<'a>(target: &[u16], candidate: &'a mut [u16]) -> Option<&'a [u16]> {
    let spare = if let Some(tail) = strip_units(target, VERBATIM_UNC) {
        let spare = append(candidate, &[SLASH, SLASH])?;
        append(spare, tail)?
    } else {
        let tail = strip_units(target, VERBATIM)?;
        if !matches!(tail, [_, COLON, SLASH, ..]) {
            return None;
        }
        append(candidate, tail)?
    };
    let unused = spare.len();
    candidate.get(..candidate.len() - unused)
}

/// Open and read the adjacent sidecar without allocating or reading beyond the limit.
fn read_config(path: &[u16], buffer: &mut [u16]) -> Result<usize, &'static [u8]> {
    // SAFETY: The caller supplies a NUL-terminated path and writable, initialized storage.
    let file = Handle(unsafe {
        CreateFileW(
            path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    });
    if file.0 == INVALID_HANDLE_VALUE {
        return Err(b"dokan-shim: could not open shim config\r\n");
    }
    // SAFETY: u16 has no invalid bit patterns and the byte view stays within buffer.
    let capacity = size_of_val(buffer);
    let mut remaining = unsafe {
        core::slice::from_raw_parts_mut(buffer.as_mut_ptr().cast::<u8>(), size_of_val(buffer))
    };
    while !remaining.is_empty() {
        let mut read = 0;
        // SAFETY: The file is open and the destination and output count are writable.
        if unsafe {
            ReadFile(
                file.0,
                remaining.as_mut_ptr(),
                remaining.len() as u32,
                &mut read,
                null_mut(),
            )
        } == 0
        {
            return Err(b"dokan-shim: could not read shim config\r\n");
        }
        if read == 0 {
            let bytes = capacity - remaining.len();
            return if bytes.is_multiple_of(2) && bytes <= SHIM_CONFIG_LIMIT as usize {
                Ok(bytes / 2)
            } else {
                Err(INVALID_CONFIG)
            };
        }
        let Some(rest) = remaining.get_mut(read as usize..) else {
            return Err(INVALID_CONFIG);
        };
        remaining = rest;
    }
    Err(INVALID_CONFIG)
}

/// Duplicate a valid standard handle or provide NUL when the parent supplied a stale one.
fn child_stream(stream: STD_HANDLE, access: u32) -> Option<Handle> {
    // SAFETY: The standard handle is borrowed and only the returned duplicate is owned.
    unsafe {
        let handle = GetStdHandle(stream);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Some(Handle(null_mut()));
        }
        let process = GetCurrentProcess();
        let mut duplicate = null_mut();
        if DuplicateHandle(
            process,
            handle,
            process,
            &mut duplicate,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        ) != 0
        {
            return Some(Handle(duplicate));
        }
        if GetLastError() != ERROR_INVALID_HANDLE {
            return None;
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let handle = CreateFileW(
            NULL_DEVICE.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &attributes,
            OPEN_EXISTING,
            0,
            null_mut(),
        );
        (handle != INVALID_HANDLE_VALUE).then_some(Handle(handle))
    }
}

/// Append a field and leave the unused part of the fixed buffer for later fields.
fn append<'a>(buffer: &'a mut [u16], part: &[u16]) -> Option<&'a mut [u16]> {
    let (head, rest) = buffer.split_at_mut_checked(part.len())?;
    for (slot, &unit) in head.iter_mut().zip(part) {
        *slot = unit;
    }
    Some(rest)
}

/// Build a quoted argv[0] followed by the three untouched argument segments.
fn command_line(buffer: &mut [u16], target: &[u16], segments: [&[u16]; 3]) -> Option<()> {
    let mut remaining = buffer;
    for part in [&[QUOTE][..], target, &[QUOTE]] {
        remaining = append(remaining, part)?;
    }
    for part in segments.into_iter().filter(|part| !part.is_empty()) {
        let (separator, rest) = remaining.split_first_mut()?;
        *separator = SPACE;
        remaining = append(rest, part)?;
    }
    *remaining.first_mut()? = 0;
    Some(())
}

/// Start the target with inherited environment, directory, streams and window visibility.
fn start(target: &[u16], command: &mut [u16]) -> Option<u32> {
    let input = child_stream(STD_INPUT_HANDLE, GENERIC_READ)?;
    let output = child_stream(STD_OUTPUT_HANDLE, GENERIC_WRITE)?;
    let error = child_stream(STD_ERROR_HANDLE, GENERIC_WRITE)?;
    // Inheriting the originals as well would leave extra pipe writers in descendants.
    let mut streams = [null_mut(); 3];
    let mut stream_count = 0;
    for handle in [input.0, output.0, error.0] {
        if !handle.is_null() {
            streams[stream_count] = handle;
            stream_count += 1;
        }
    }
    let has_streams = stream_count != 0;
    let mut parent_startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: Windows fills the initialized startup structure.
    unsafe { GetStartupInfoW(&mut parent_startup) };
    let hide_window =
        parent_startup.dwFlags & STARTF_USESHOWWINDOW != 0 && parent_startup.wShowWindow == SW_HIDE;
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        dwFlags: (if has_streams { STARTF_USESTDHANDLES } else { 0 })
            | if hide_window { STARTF_USESHOWWINDOW } else { 0 },
        wShowWindow: SW_HIDE,
        hStdInput: input.0,
        hStdOutput: output.0,
        hStdError: error.0,
        ..Default::default()
    };
    let mut child = PROCESS_INFORMATION::default();
    // A launcher without a console must not cause Windows to open one for the target.
    // SAFETY: GetConsoleCP queries the calling process and takes no arguments.
    let mut creation_flags = if unsafe { GetConsoleCP() } == 0 {
        CREATE_NO_WINDOW
    } else {
        0
    };
    // Bound the opaque list to aligned stack storage. Fail closed if Windows needs more.
    let mut attribute_storage = [0usize; 64];
    let mut attribute_size = size_of_val(&attribute_storage);
    let mut extended_startup = STARTUPINFOEXW {
        StartupInfo: startup,
        lpAttributeList: null_mut(),
    };
    if has_streams {
        creation_flags |= EXTENDED_STARTUPINFO_PRESENT;
        extended_startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        extended_startup.lpAttributeList = attribute_storage.as_mut_ptr().cast();
        // SAFETY: The aligned storage has the supplied size and remains alive through
        // deletion. The handle list is readable and contains only owned child handles.
        unsafe {
            if InitializeProcThreadAttributeList(
                extended_startup.lpAttributeList,
                1,
                0,
                &mut attribute_size,
            ) == 0
            {
                return None;
            }
            if UpdateProcThreadAttribute(
                extended_startup.lpAttributeList,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                streams.as_ptr().cast(),
                stream_count * size_of::<HANDLE>(),
                null_mut(),
                null_mut(),
            ) == 0
            {
                DeleteProcThreadAttributeList(extended_startup.lpAttributeList);
                return None;
            }
        }
    }
    // SAFETY: The two strings are NUL-terminated. Startup handles and attribute data
    // live through the call, and the handler remains valid for the process lifetime.
    unsafe {
        let created = SetConsoleCtrlHandler(Some(console_control), 1) != 0
            && CreateProcessW(
                target.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                i32::from(has_streams),
                creation_flags,
                null(),
                null(),
                core::ptr::from_ref(&extended_startup).cast(),
                &mut child,
            ) != 0;
        if has_streams {
            DeleteProcThreadAttributeList(extended_startup.lpAttributeList);
        }
        if !created {
            return None;
        }
        let process = Handle(child.hProcess);
        drop(Handle(child.hThread));
        drop((input, output, error));
        let mut code = 0;
        if WaitForSingleObject(process.0, INFINITE) != WAIT_OBJECT_0
            || GetExitCodeProcess(process.0, &mut code) == 0
        {
            return None;
        }
        Some(code)
    }
}

/// Load the launch data for this alias and return its target's exit code.
fn launch() -> Result<u32, &'static [u8]> {
    let mut path = [0; WIDE_LIMIT];
    // SAFETY: The path buffer can hold the supplied number of UTF-16 code units.
    let length =
        unsafe { GetModuleFileNameW(null_mut(), path.as_mut_ptr(), WIDE_LIMIT as u32) } as usize;
    let own_path = path
        .get(..length)
        .filter(|p| !p.is_empty() && p.len() < WIDE_LIMIT)
        .ok_or(INVALID_CONFIG)?;
    let mut scratch = [0; WIDE_LIMIT];
    let sidecar = sidecar_path(own_path, &mut scratch).ok_or(INVALID_CONFIG)?;
    let mut units = [0; SHIM_CONFIG_LIMIT as usize / 2 + 1];
    let end = read_config(sidecar, &mut units)?;
    let units = units.get(..end).ok_or(INVALID_CONFIG)?;
    let config = parse_config(units).ok_or(INVALID_CONFIG)?;
    let is_python = eq_units(config.target, PYTHON_MARKER);
    let mut python_path = [0; WIDE_LIMIT];
    let resolved = if is_python {
        python_target(&mut scratch, &mut python_path).ok_or(PYTHON_MISSING)?
    } else {
        config.target
    };
    // SAFETY: Both paths are readable for the specified lengths.
    let is_self = unsafe {
        CompareStringOrdinal(
            own_path.as_ptr(),
            own_path.len() as i32,
            resolved.as_ptr(),
            resolved.len() as i32,
            1,
        )
    } == CSTR_EQUAL;
    if !absolute_executable(resolved) || is_self {
        return Err(INVALID_CONFIG);
    }
    let command = scratch.get_mut(..WIDE_LIMIT - 1).ok_or(START_FAILED)?;
    command_line(
        command,
        resolved,
        [
            config.prefix,
            raw_arguments().ok_or(START_FAILED)?,
            config.suffix,
        ],
    )
    .ok_or(START_FAILED)?;
    let mut launch_path = [0; LEGACY_PATH_LIMIT];
    if is_python {
        let terminated = resolved
            .len()
            .checked_add(1)
            .and_then(|n| python_path.get(..n))
            .ok_or(START_FAILED)?;
        start(terminated, command).ok_or(START_FAILED)
    } else {
        let terminated = units
            .get(HEADER.len()..HEADER.len() + config.target.len() + 1)
            .ok_or(INVALID_CONFIG)?;
        start(application_name(terminated, &mut launch_path), command).ok_or(START_FAILED)
    }
}

/// Write a short diagnostic without pulling in formatting or console I/O support.
#[inline(never)]
pub(super) fn run() -> u32 {
    match launch() {
        Ok(code) => code,
        Err(message) => {
            let mut count = 0;
            // SAFETY: The message is readable for its length and count is writable.
            unsafe {
                WriteFile(
                    GetStdHandle(STD_ERROR_HANDLE),
                    message.as_ptr(),
                    message.len() as u32,
                    &mut count,
                    null_mut(),
                );
            }
            1
        }
    }
}
