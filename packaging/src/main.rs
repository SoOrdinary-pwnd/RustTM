//! `rusttm-pack <layout dir>`: writes the RustTM.ContextMenu sparse package layout
//! (AppxManifest.xml + logo PNGs) that build.bat / packaging/build-package.ps1 then packs
//! with makeappx.exe and signs with signtool.exe. Pure Rust, no SDK needed for this step.
//!
//! `rusttm-pack --logo <size> <file.png>`: saves the RustTM logo as a PNG (e.g. for the README).

use std::path::PathBuf;

#[path = "../../build_icon.rs"]
mod icon;

const MANIFEST: &str = include_str!("../AppxManifest.xml");

fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "--logo") {
        let size = args.get(1).and_then(|s| s.to_str()?.parse::<usize>().ok()).filter(|n| (16..=2048).contains(n));
        let (Some(size), Some(path)) = (size, args.get(2).map(PathBuf::from)) else {
            eprintln!("usage: rusttm-pack --logo <size 16..2048> <file.png>");
            std::process::exit(2);
        };
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&path, png(size, &icon::logo_rgba(size))) {
            eprintln!("rusttm-pack: {e}");
            std::process::exit(1);
        }
        println!("{}", path.display());
        return;
    }
    let Some(dir) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: rusttm-pack <layout dir>");
        std::process::exit(2);
    };
    if let Err(e) = write_layout(&dir) {
        eprintln!("rusttm-pack: {e}");
        std::process::exit(1);
    }
    println!("{}", dir.display());
}

fn write_layout(dir: &std::path::Path) -> std::io::Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    let assets = dir.join("Assets");
    std::fs::create_dir_all(&assets)?;
    std::fs::write(dir.join("AppxManifest.xml"), MANIFEST.replace("{VERSION}", &package_version()))?;
    for (name, size) in [("StoreLogo.png", 50), ("Square150x150Logo.png", 150), ("Square44x44Logo.png", 44)] {
        std::fs::write(assets.join(name), png(size, &icon::logo_rgba(size)))?;
    }
    Ok(())
}

/// MSIX wants four numeric parts: the crate version + ".0".
fn package_version() -> String {
    let mut parts: Vec<u16> = env!("CARGO_PKG_VERSION").split('.').filter_map(|p| p.parse().ok()).collect();
    parts.resize(4, 0);
    parts.iter().map(u16::to_string).collect::<Vec<_>>().join(".")
}

/// Minimal RGBA PNG encoder (no filtering, zlib from miniz_oxide).
fn png(n: usize, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(n * (n * 4 + 1));
    for row in rgba.chunks(n * 4) {
        raw.push(0); // filter: none
        raw.extend_from_slice(row);
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(n as u32).to_be_bytes());
    ihdr.extend_from_slice(&(n as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 9));
    chunk(&mut out, b"IEND", &[]);
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut c = Crc::new();
    c.update(kind);
    c.update(data);
    out.extend_from_slice(&c.finish().to_be_bytes());
}

struct Crc(u32);

impl Crc {
    fn new() -> Self {
        Crc(0xFFFF_FFFF)
    }
    fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.0 ^= b as u32;
            for _ in 0..8 {
                self.0 = if self.0 & 1 != 0 { (self.0 >> 1) ^ 0xEDB8_8320 } else { self.0 >> 1 };
            }
        }
    }
    fn finish(&self) -> u32 {
        !self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_reference() {
        let mut c = Crc::new();
        c.update(b"IEND");
        assert_eq!(c.finish(), 0xAE42_6082);
    }

    #[test]
    fn version_has_four_parts() {
        assert_eq!(package_version().split('.').count(), 4);
        assert!(MANIFEST.contains("{VERSION}"));
    }
}
