//! Build configuration for keeping the standalone MSVC launcher small and CRT-free.

use std::{env, fs, path::PathBuf};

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

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let stub_path = out_dir.join("dokan-shim-dos-stub.bin");
    let mut stub = [0u8; 69];
    let stub_len = stub.len() as u16;
    stub[0..2].copy_from_slice(b"MZ");
    // A 64-byte header followed by a five-byte DOS exit(1) program
    stub[2..4].copy_from_slice(&stub_len.to_le_bytes()); // e_cblp: bytes in last page
    stub[4..6].copy_from_slice(&1u16.to_le_bytes()); // e_cp: pages in file
    stub[8..10].copy_from_slice(&4u16.to_le_bytes()); // e_cparhdr: header paragraphs
    stub[10..12].copy_from_slice(&0u16.to_le_bytes()); // e_minalloc
    stub[12..14].copy_from_slice(&0xffffu16.to_le_bytes()); // e_maxalloc
    stub[16..18].copy_from_slice(&0x00b8u16.to_le_bytes()); // e_sp: initial stack pointer
    stub[24..26].copy_from_slice(&0x40u16.to_le_bytes()); // e_lfarlc: relocation table offset
    // LINK writes the final PE header offset into e_lfanew.
    stub[64..].copy_from_slice(&[0xb8, 0x01, 0x4c, 0xcd, 0x21]);
    fs::write(&stub_path, stub).expect("write minimal DOS stub");

    // With tool-version metadata omitted, the four-section shim fits its PE
    // headers in 512 bytes while retaining the normal file/section alignment.
    for arg in [
        "/NODEFAULTLIB:vcruntime.lib",
        "/NODEFAULTLIB:ucrt.lib",
        "/DEBUG:NONE",
        "/NOCOFFGRPINFO",
        "/MERGE:.pdata=.rdata",
        "/EMITTOOLVERSIONINFO:NO",
    ] {
        println!("cargo:rustc-link-arg-bin=dokan-shim={arg}");
    }
    println!(
        "cargo:rustc-link-arg-bin=dokan-shim=/STUB:{}",
        stub_path.display()
    );
}
