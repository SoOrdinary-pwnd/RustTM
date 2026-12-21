//! Version info for rusttm_shellext.dll (shown in Explorer → Properties → Details).

use std::path::PathBuf;

#[path = "../build_icon.rs"]
mod icon;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../build_icon.rs");
    let target_windows = std::env::var("CARGO_CFG_TARGET_OS").map(|t| t == "windows").unwrap_or(false);
    let host_windows = std::env::var("HOST").map(|h| h.contains("windows")).unwrap_or(false);
    if !target_windows || !host_windows {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc = icon::rc_script(None, "RustTM right-click menu", "RustTM", "rusttm_shellext.dll", "VFT_DLL");
    let rc_path = out.join("shellext.rc");
    std::fs::write(&rc_path, rc).unwrap();
    embed_resource::compile_for_cdylib(&rc_path, embed_resource::NONE).manifest_optional().unwrap();
}
