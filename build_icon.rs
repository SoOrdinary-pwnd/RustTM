//! The RustTM logo, shared by every build script in the workspace (rusttm.exe, the installer,
//! the context-menu package). Included with `#[path]`, so there are no binary assets in the repo.
//! Same drawing as src/ui/logo.rs.
#![allow(dead_code)]

/// The logo: rounded dark tile with a soft gradient and four rust-orange bars.
/// Returns straight-alpha RGBA, supersampled 4x4 for smooth edges.
pub fn logo_rgba(n: usize) -> Vec<u8> {
    let mut px = vec![0u8; n * n * 4];
    let ss = 4;
    for y in 0..n {
        for x in 0..n {
            let (mut r, mut g, mut b, mut a) = (0f32, 0f32, 0f32, 0f32);
            for sy in 0..ss {
                for sx in 0..ss {
                    let u = (x as f32 + (sx as f32 + 0.5) / ss as f32) / n as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / ss as f32) / n as f32;
                    if let Some((cr, cg, cb)) = sample(u, v) {
                        r += cr;
                        g += cg;
                        b += cb;
                        a += 1.0;
                    }
                }
            }
            let i = (y * n + x) * 4;
            if a > 0.0 {
                px[i] = (r / a) as u8;
                px[i + 1] = (g / a) as u8;
                px[i + 2] = (b / a) as u8;
                px[i + 3] = (a / (ss * ss) as f32 * 255.0) as u8;
            }
        }
    }
    px
}

fn sample(u: f32, v: f32) -> Option<(f32, f32, f32)> {
    // Rounded square, radius 0.22, inset 0.04.
    let (inset, rad) = (0.04, 0.22);
    let qx = ((u - 0.5).abs() - (0.5 - inset - rad)).max(0.0);
    let qy = ((v - 0.5).abs() - (0.5 - inset - rad)).max(0.0);
    if qx * qx + qy * qy > rad * rad {
        return None;
    }
    // Bars (x0, top) in unit space, bottom at 0.80, width 0.13.
    let bars = [(0.17, 0.52), (0.35, 0.34), (0.53, 0.58), (0.71, 0.22)];
    for (bx, top) in bars {
        if u >= bx && u < bx + 0.13 && v >= top && v < 0.80 {
            // Orange → amber vertical gradient.
            let t = (v - top) / (0.80 - top);
            return Some((247.0 - 20.0 * t, 140.0 - 30.0 * t, 60.0 - 10.0 * t));
        }
    }
    // Tile: deep slate gradient.
    let t = (u + v) * 0.5;
    Some((30.0 + 14.0 * (1.0 - t), 32.0 + 12.0 * (1.0 - t), 44.0 + 20.0 * (1.0 - t)))
}

/// ICO with 32-bit BMP entries (works for every size, including 256).
pub fn make_ico(sizes: &[usize]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&n| bmp_entry(n)).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len();
    for (&n, img) in sizes.iter().zip(&images) {
        let d = if n >= 256 { 0 } else { n as u8 };
        out.extend_from_slice(&[d, d, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(img.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += img.len();
    }
    for img in images {
        out.extend_from_slice(&img);
    }
    out
}

fn bmp_entry(n: usize) -> Vec<u8> {
    let rgba = logo_rgba(n);
    let mut b = Vec::new();
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(n as i32).to_le_bytes());
    b.extend_from_slice(&((n * 2) as i32).to_le_bytes()); // XOR + AND masks
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&32u16.to_le_bytes());
    b.extend_from_slice(&[0u8; 24]);
    for y in (0..n).rev() {
        for x in 0..n {
            let i = (y * n + x) * 4;
            b.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    let row = n.div_ceil(32) * 4;
    b.extend(std::iter::repeat_n(0u8, row * n));
    b
}

/// Embed an application manifest (asInvoker, Windows 10/11, modern common controls) with
/// the MSVC linker. `/MANIFESTUAC:NO` because the manifest file has its own trustInfo.
pub fn embed_manifest(path: &std::path::Path) {
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", path.display());
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
}

/// VERSIONINFO + icon resource script. `icon`: path of the .ico (None = no icon).
pub fn rc_script(icon: Option<&std::path::Path>, description: &str, product: &str, file_name: &str, file_type: &str) -> String {
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let mut parts: Vec<u16> = ver.split('.').filter_map(|p| p.parse().ok()).collect();
    parts.resize(4, 0);
    let commas = format!("{},{},{},{}", parts[0], parts[1], parts[2], parts[3]);
    let icon_line = icon
        .map(|p| format!("1 ICON \"{}\"\n", p.display().to_string().replace('\\', "\\\\")))
        .unwrap_or_default();
    let internal = file_name.rsplit_once('.').map(|(a, _)| a).unwrap_or(file_name);
    format!(
        r#"#include <winver.h>
{icon_line}VS_VERSION_INFO VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
FILEOS VOS_NT_WINDOWS32
FILETYPE {file_type}
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "RustTM"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{ver}"
      VALUE "InternalName", "{internal}"
      VALUE "LegalCopyright", "MIT License"
      VALUE "OriginalFilename", "{file_name}"
      VALUE "ProductName", "{product}"
      VALUE "ProductVersion", "{ver}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    )
}
