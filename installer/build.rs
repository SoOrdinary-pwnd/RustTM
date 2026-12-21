//! RustTM-Setup.exe: icon + version info ("RustTM Setup"), an asInvoker manifest (never asks
//! for admin by itself), and the payload: rusttm.exe and the Windows 11 menu files,
//! zlib-compressed into the exe so Setup is one self-contained file.
//!
//! The payload comes from the folder in `RUSTTM_PAYLOAD_DIR` (build.bat assembles it):
//!   rusttm.exe                (required — without it Setup shows "built without RustTM")
//!   rusttm_shellext.dll       ┐
//!   RustTM.ContextMenu.msix   ├ optional, all three: the Windows 11 right-click menu
//!   RustTM.cer                ┘

use std::path::PathBuf;

#[path = "../build_icon.rs"]
mod icon;

/// (env var the code reads, file name in the payload folder)
const FILES: &[(&str, &str)] = &[
    ("RTM_PAYLOAD_EXE", "rusttm.exe"),
    ("RTM_PAYLOAD_DLL", "rusttm_shellext.dll"),
    ("RTM_PAYLOAD_MSIX", "RustTM.ContextMenu.msix"),
    ("RTM_PAYLOAD_CER", "RustTM.cer"),
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../build_icon.rs");
    println!("cargo:rerun-if-changed=setup.manifest");
    println!("cargo:rerun-if-env-changed=RUSTTM_PAYLOAD_DIR");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let payload = std::env::var_os("RUSTTM_PAYLOAD_DIR").map(PathBuf::from);
    // Without RUSTTM_PAYLOAD_DIR (plain `cargo check`) the payload is empty and Setup says
    // "built without RustTM inside".
    for (var, name) in FILES {
        let src = payload.as_ref().map(|d| d.join(name));
        let data = match &src {
            Some(p) => {
                println!("cargo:rerun-if-changed={}", p.display());
                std::fs::read(p).ok()
            }
            None => None,
        };
        if *name == "rusttm.exe" && payload.is_some() && data.is_none() {
            println!("cargo:warning=No rusttm.exe in RUSTTM_PAYLOAD_DIR.");
        }
        let packed = data.map(|d| miniz_oxide::deflate::compress_to_vec_zlib(&d, 7)).unwrap_or_default();
        let dst = out.join(format!("{name}.z"));
        if std::fs::read(&dst).ok().as_deref() != Some(&packed[..]) {
            std::fs::write(&dst, &packed).unwrap();
        }
        println!("cargo:rustc-env={var}={}", dst.display());
    }

    let target_windows = std::env::var("CARGO_CFG_TARGET_OS").map(|t| t == "windows").unwrap_or(false);
    let host_windows = std::env::var("HOST").map(|h| h.contains("windows")).unwrap_or(false);
    if !target_windows || !host_windows {
        return; // cross-checking from Linux: skip the resource compiler
    }
    let ico = out.join("setup.ico");
    std::fs::write(&ico, icon::make_ico(&[16, 20, 24, 32, 40, 48, 64, 256])).unwrap();
    let rc = icon::rc_script(Some(&ico), "RustTM Setup", "RustTM Setup", "RustTM-Setup.exe", "VFT_APP");
    let rc_path = out.join("setup.rc");
    std::fs::write(&rc_path, rc).unwrap();
    embed_resource::compile(&rc_path, embed_resource::NONE).manifest_optional().unwrap();
    icon::embed_manifest(&PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("setup.manifest"));
}
