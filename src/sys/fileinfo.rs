//! File metadata helpers for the Startup / Services pages: version info
//! (FileDescription / CompanyName), .lnk shortcut targets, file icons as RGBA,
//! the Explorer "Properties" dialog and command-line → executable resolution.
//!
//! Everything except `show_properties` is meant to run on a worker thread.
//! Shortcut resolution and icon extraction need COM: hold a [`ComGuard`] on
//! that thread while calling them.

use std::path::{Path, PathBuf};

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP,
    HGDIOBJ, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile,
    STGM_READ,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON,
    SHGetFileInfoW, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, ICONINFO, SW_SHOWNORMAL};
use windows::core::{HSTRING, Interface, w};

/// Initialises COM (apartment threaded) for the current thread while alive.
pub struct ComGuard(bool);

impl ComGuard {
    pub fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        ComGuard(hr.is_ok())
    }
}

impl Default for ComGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct VersionInfo {
    pub description: Option<String>,
    pub company: Option<String>,
}

/// FileDescription and CompanyName from the file's version resource.
pub fn version_info(path: &Path) -> VersionInfo {
    let mut out = VersionInfo::default();
    let hpath = HSTRING::from(path.as_os_str());
    let size = unsafe { GetFileVersionInfoSizeW(&hpath, None) };
    if size == 0 {
        return out;
    }
    // u32 buffer keeps the block DWORD aligned, which the resource parser expects.
    let mut buf = vec![0u32; (size as usize).div_ceil(4) + 1];
    if unsafe { GetFileVersionInfoW(&hpath, None, size, buf.as_mut_ptr().cast()) }.is_err() {
        return out;
    }
    let block = buf.as_ptr() as *const core::ffi::c_void;

    let mut langs: Vec<String> = Vec::new();
    unsafe {
        let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(block, w!("\\VarFileInfo\\Translation"), &mut p, &mut len).as_bool()
            && !p.is_null()
            && len >= 4
        {
            let pairs = std::slice::from_raw_parts(p as *const u16, (len / 2) as usize);
            for c in pairs.chunks_exact(2) {
                langs.push(format!("{:04x}{:04x}", c[0], c[1]));
            }
        }
    }
    for fallback in ["040904b0", "040904e4", "04090000", "000004b0"] {
        if !langs.iter().any(|l| l == fallback) {
            langs.push(fallback.into());
        }
    }

    let query = |lang: &str, key: &str| -> Option<String> {
        let sub = HSTRING::from(format!("\\StringFileInfo\\{lang}\\{key}"));
        let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        unsafe {
            if !VerQueryValueW(block, &sub, &mut p, &mut len).as_bool() || p.is_null() || len == 0 {
                return None;
            }
            let s = std::slice::from_raw_parts(p as *const u16, len as usize);
            let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
            let v = String::from_utf16_lossy(&s[..end]).trim().to_string();
            (!v.is_empty()).then_some(v)
        }
    };
    for l in &langs {
        if out.description.is_none() {
            out.description = query(l, "FileDescription");
        }
        if out.company.is_none() {
            out.company = query(l, "CompanyName");
        }
        if out.description.is_some() && out.company.is_some() {
            break;
        }
    }
    out
}

/// Target path and arguments of a .lnk shortcut. Needs COM on this thread.
pub fn resolve_shortcut(lnk: &Path) -> Option<(PathBuf, String)> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        pf.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut path = [0u16; 1024];
        link.GetPath(&mut path, std::ptr::null_mut(), 0).ok()?;
        let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
        if end == 0 {
            return None;
        }
        let target = PathBuf::from(String::from_utf16_lossy(&path[..end]));
        let mut args = [0u16; 2048];
        let args = if link.GetArguments(&mut args).is_ok() {
            let e = args.iter().position(|&c| c == 0).unwrap_or(args.len());
            String::from_utf16_lossy(&args[..e])
        } else {
            String::new()
        };
        Some((target, args))
    }
}

/// The file's shell icon as straight (non-premultiplied) RGBA pixels:
/// `(width, height, rgba)`. `large` = 32 px, otherwise 16 px.
/// Needs COM on this thread.
pub fn icon_rgba(path: &Path, large: bool) -> Option<(usize, usize, Vec<u8>)> {
    let mut info = SHFILEINFOW::default();
    let flags = SHGFI_ICON | if large { SHGFI_LARGEICON } else { SHGFI_SMALLICON };
    let r = unsafe {
        SHGetFileInfoW(
            &HSTRING::from(path.as_os_str()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if r == 0 || info.hIcon.is_invalid() {
        return None;
    }
    let hicon = info.hIcon;
    unsafe {
        let mut ii = ICONINFO::default();
        let res = if GetIconInfo(hicon, &mut ii).is_ok() {
            let px = bitmap_pixels(ii.hbmColor, ii.hbmMask);
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
            }
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
            }
            px
        } else {
            None
        };
        let _ = DestroyIcon(hicon);
        res
    }
}

unsafe fn read_bits(hbm: HBITMAP, w: i32, h: i32) -> Option<Vec<u8>> {
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut px = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(dc, hbm, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (n == h).then_some(px)
    }
}

unsafe fn bitmap_pixels(color: HBITMAP, mask: HBITMAP) -> Option<(usize, usize, Vec<u8>)> {
    if color.is_invalid() {
        return None; // monochrome icon: not worth handling
    }
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(HGDIOBJ(color.0), std::mem::size_of::<BITMAP>() as i32, Some((&mut bm as *mut BITMAP).cast()))
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > 256 || bm.bmHeight > 256 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    let mut px = unsafe { read_bits(color, w, h) }?;
    let has_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
    if !has_alpha {
        // Old-style icon: take transparency from the AND mask (black = opaque).
        let m = if mask.is_invalid() { None } else { unsafe { read_bits(mask, w, h) } };
        for (i, p) in px.chunks_exact_mut(4).enumerate() {
            p[3] = match &m {
                Some(m) if m[i * 4] != 0 => 0,
                _ => 255,
            };
        }
    }
    // BGRA → RGBA
    for p in px.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    Some((w as usize, h as usize, px))
}

/// Opens Explorer's Properties dialog for a file. Call from the UI thread.
pub fn show_properties(path: &Path) -> bool {
    let file = HSTRING::from(path.as_os_str());
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        lpVerb: w!("properties"),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut sei) }.is_ok()
}

/// Expands `%VAR%` references using the process environment.
pub fn expand_env(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Best-effort executable path from a command line (`"C:\x\a.exe" -arg`,
/// `C:\Program Files\x\a.exe -arg`, `%windir%\foo.exe`, `ctfmon.exe`,
/// `rundll32.exe C:\x\y.dll,Entry` → the DLL).
pub fn exe_from_command(cmd: &str) -> Option<PathBuf> {
    let c = expand_env(cmd.trim());
    if c.is_empty() {
        return None;
    }
    let (first, rest) = if let Some(r) = c.strip_prefix('"') {
        let end = r.find('"').unwrap_or(r.len());
        (r[..end].to_string(), r.get(end + 1..).unwrap_or("").trim().to_string())
    } else {
        let lower = c.to_ascii_lowercase();
        let mut cut = None;
        for ext in [".exe", ".com", ".bat", ".cmd", ".lnk"] {
            if let Some(i) = lower.find(ext) {
                let end = i + ext.len();
                if lower[end..].is_empty() || lower[end..].starts_with(' ') {
                    cut = Some(cut.map_or(end, |c: usize| c.min(end)));
                }
            }
        }
        match cut {
            Some(end) => (c[..end].to_string(), c[end..].trim().to_string()),
            None => {
                let mut it = c.splitn(2, ' ');
                (it.next().unwrap_or("").to_string(), it.next().unwrap_or("").trim().to_string())
            }
        }
    };
    let exe = find_on_path(&first)?;
    let name = exe.file_name().map(|f| f.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if name == "rundll32.exe" {
        let dll = rest.trim_matches('"').split(',').next().unwrap_or("").trim().trim_matches('"');
        if !dll.is_empty()
            && let Some(p) = find_on_path(dll)
        {
            return Some(p);
        }
    }
    Some(exe)
}

fn find_on_path(p: &str) -> Option<PathBuf> {
    let p = p.trim();
    if p.is_empty() {
        return None;
    }
    let path = PathBuf::from(p);
    if path.is_absolute() {
        return Some(path);
    }
    let windir = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
    let mut dirs = vec![PathBuf::from(&windir).join("System32"), PathBuf::from(&windir)];
    if let Some(pv) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&pv));
    }
    let names: Vec<String> =
        if path.extension().is_some() { vec![p.to_string()] } else { vec![format!("{p}.exe"), p.to_string()] };
    for d in &dirs {
        for n in &names {
            let cand = d.join(n);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    Some(path)
}

/// Area-average (box filter) downscale of straight RGBA to `size`×`size`,
/// premultiplying while averaging so transparent edges don't darken.
/// Used to get crisp icons at fractional display scales (e.g. 32 px → 20 px at 125 %).
pub fn downscale_rgba(w: usize, h: usize, px: &[u8], size: usize) -> Vec<u8> {
    if size == 0 || (size >= w && size >= h) || px.len() < w * h * 4 {
        return px.to_vec();
    }
    let mut out = vec![0u8; size * size * 4];
    let sx = w as f32 / size as f32;
    let sy = h as f32 / size as f32;
    for oy in 0..size {
        let y0 = oy as f32 * sy;
        let y1 = y0 + sy;
        for ox in 0..size {
            let x0 = ox as f32 * sx;
            let x1 = x0 + sx;
            let mut acc = [0f32; 4];
            let mut area = 0f32;
            let mut y = y0.floor() as usize;
            while (y as f32) < y1 && y < h {
                let wy = (y1.min(y as f32 + 1.0) - y0.max(y as f32)).max(0.0);
                let mut x = x0.floor() as usize;
                while (x as f32) < x1 && x < w {
                    let wx = (x1.min(x as f32 + 1.0) - x0.max(x as f32)).max(0.0);
                    let wgt = wx * wy;
                    let i = (y * w + x) * 4;
                    let a = px[i + 3] as f32 / 255.0;
                    acc[0] += px[i] as f32 * a * wgt;
                    acc[1] += px[i + 1] as f32 * a * wgt;
                    acc[2] += px[i + 2] as f32 * a * wgt;
                    acc[3] += a * wgt;
                    area += wgt;
                    x += 1;
                }
                y += 1;
            }
            let o = (oy * size + ox) * 4;
            if area > 0.0 && acc[3] > 0.0 {
                out[o] = (acc[0] / acc[3]).round().clamp(0.0, 255.0) as u8;
                out[o + 1] = (acc[1] / acc[3]).round().clamp(0.0, 255.0) as u8;
                out[o + 2] = (acc[2] / acc[3]).round().clamp(0.0, 255.0) as u8;
                out[o + 3] = (acc[3] / area * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}
