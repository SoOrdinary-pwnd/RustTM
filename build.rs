//! Embeds the RustTM icon + version info into the exe, so Windows shows the
//! logo and the name "RustTM" in Explorer, the taskbar, menus and Task Manager.
//! The icon is generated here (no binary assets in the repo).

use std::path::PathBuf;

#[path = "build_icon.rs"]
mod icon;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build_icon.rs");
    println!("cargo:rerun-if-changed=rusttm.manifest");
    let target_windows = std::env::var("CARGO_CFG_TARGET_OS").map(|t| t == "windows").unwrap_or(false);
    let host_windows = std::env::var("HOST").map(|h| h.contains("windows")).unwrap_or(false);
    if !target_windows || !host_windows {
        return; // cross-checking from Linux: skip the resource compiler
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let ico = out.join("rusttm.ico");
    std::fs::write(&ico, icon::make_ico(&[16, 20, 24, 32, 40, 48, 64, 256])).unwrap();
    let rc = icon::rc_script(Some(&ico), "RustTM", "RustTM", "rusttm.exe", "VFT_APP");
    let rc_path = out.join("rusttm.rc");
    std::fs::write(&rc_path, rc).unwrap();
    embed_resource::compile(&rc_path, embed_resource::NONE).manifest_optional().unwrap();
    // Modern message boxes (uninstall) and a proper asInvoker manifest.
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("rusttm.manifest");
    icon::embed_manifest(&manifest);
}
