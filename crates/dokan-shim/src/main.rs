//! Standalone native command launcher with a C entry point on Windows.
#![cfg_attr(all(windows, not(test)), no_main)]
#![cfg_attr(all(windows, not(test), panic = "abort"), no_std)]

#[cfg(all(windows, not(test)))]
mod format;
#[cfg(all(windows, not(test)))]
mod windows;

/// Bypass Rust's executable startup so unneeded runtime code can be stripped.
#[cfg(all(windows, not(test)))]
#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    windows::run() as i32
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
