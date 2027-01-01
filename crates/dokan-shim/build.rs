//! Build configuration for keeping the standalone MSVC launcher small and CRT-free.

use std::env;

/// Apply binary-scoped linker flags so test executables keep standard runtime libraries.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let windows = env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some("windows".as_ref());
    let x86_64 = env::var_os("CARGO_CFG_TARGET_ARCH").as_deref() == Some("x86_64".as_ref());
    let msvc = env::var_os("CARGO_CFG_TARGET_ENV").as_deref() == Some("msvc".as_ref());
    let release = env::var_os("PROFILE").as_deref() == Some("release".as_ref());
    if !(windows && x86_64 && msvc && release) {
        return;
    }

    for arg in [
        "/NODEFAULTLIB:vcruntime.lib",
        "/NODEFAULTLIB:ucrt.lib",
        "/DEBUG:NONE",
        "/NOCOFFGRPINFO",
        "/MERGE:.pdata=.rdata",
    ] {
        println!("cargo:rustc-link-arg-bin=dokan-shim={arg}");
    }
}
