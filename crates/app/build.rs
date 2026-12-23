//! Packs the tray glyph mask and embeds `lince.manifest` into lince.exe
//! (MSVC linker only).
//!
//! Release builds ask for administrator rights (the NTFS file index needs
//! them); debug builds run as invoker so development works without UAC.

use std::env;
use std::fs;
use std::path::PathBuf;

/// Channels per mask pixel.
const PLANES: usize = 4;

/// Run-length encode: a control byte below 128 is followed by that many plus
/// one literal bytes; from 128 on, the next byte repeats `control - 127` times.
fn pack(data: &[u8]) -> Vec<u8> {
    let run_at = |i: usize| {
        data[i..]
            .iter()
            .take(128)
            .take_while(|&&b| b == data[i])
            .count()
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let run = run_at(i);
        if run >= 3 {
            out.extend([127 + run as u8, data[i]]);
            i += run;
            continue;
        }
        let start = i;
        while i < data.len() && i - start < 128 && run_at(i) < 3 {
            i += 1;
        }
        out.push((i - start - 1) as u8);
        out.extend_from_slice(&data[start..i]);
    }
    out
}

/// `src/lynx.mask` holds 4 interleaved coverage channels. Stored one channel
/// after another and run-length encoded it takes about 3 KB of lince.exe
/// instead of 64 KB (`icon.rs` unpacks it).
fn pack_mask() {
    println!("cargo:rerun-if-changed=src/lynx.mask");
    let mask = fs::read("src/lynx.mask").expect("src/lynx.mask");
    let planar: Vec<u8> = (0..PLANES)
        .flat_map(|c| mask.iter().skip(c).step_by(PLANES).copied())
        .collect();
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(out.join("lynx.rle"), pack(&planar)).expect("write lynx.rle");
}

fn main() {
    println!("cargo:rerun-if-changed=lince.manifest");
    println!("cargo:rerun-if-changed=build.rs");
    pack_mask();

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        println!("cargo:warning=lince: manifest is only embedded with the MSVC linker");
        return;
    }

    let dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let manifest = dir.join("lince.manifest");
    let level = match env::var("PROFILE").as_deref() {
        Ok("debug") => "asInvoker",
        _ => "requireAdministrator",
    };

    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        manifest.display()
    );
    // No spaces in the value: uiAccess defaults to false.
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='{level}'");
}
