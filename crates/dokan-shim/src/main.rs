//! Standalone native command launcher for Windows.
#![cfg_attr(all(windows, not(test)), no_main)]
#![cfg_attr(all(windows, not(test), panic = "abort"), no_std)]
#![cfg_attr(windows, windows_subsystem = "console")]

#[cfg(all(windows, not(test)))]
mod format;
#[cfg(all(windows, not(test)))]
mod windows;

/// Keep CRT startup on other architectures, toolchains and unwinding builds.
#[cfg(all(
    windows,
    not(test),
    not(all(target_arch = "x86_64", target_env = "msvc", panic = "abort"))
))]
#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    windows::run() as i32
}

/// MSVC's console entry symbol. Keep this frame free of buffers and cookie checks.
/// Only Win32 and static msvcrt helpers are available before CRT startup.
/// Do not rely on dynamic initializers, CRT streams or exit callbacks here.
#[cfg(all(
    windows,
    not(test),
    target_arch = "x86_64",
    target_env = "msvc",
    panic = "abort"
))]
#[unsafe(export_name = "mainCRTStartup")]
extern "system" fn entry() -> ! {
    // Supply the Win32 imports used by the security cookie initializer.
    #[link(name = "kernel32")]
    unsafe extern "C" {}
    unsafe extern "C" {
        fn __security_init_cookie();
    }
    // SAFETY: Called once before entering any protected frame in this executable.
    unsafe { __security_init_cookie() };
    let code = windows::run();
    // SAFETY: The child has completed or launch failed. No CRT teardown is needed.
    unsafe { windows_sys::Win32::System::Threading::ExitProcess(code) }
}

/// End the standalone process on an unexpected internal panic.
#[cfg(all(windows, not(test), panic = "abort"))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    // SAFETY: This terminates only the shim process and takes no pointers.
    unsafe { windows_sys::Win32::System::Threading::ExitProcess(1) }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("dokan-shim requires Windows");
    std::process::exit(1);
}
