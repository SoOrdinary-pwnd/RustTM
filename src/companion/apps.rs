//! App shortcuts for the island's dock: the list of installed apps (exactly what Start's
//! "All apps" shows, Store apps included, through the shell's AppsFolder), their icons,
//! a "Browse for a program" dialog, and launching.
//!
//! Everything here except [`launch`] needs COM on the calling thread ([`ComGuard`]) and may
//! block for a while: call it from a worker thread.

use std::ffi::c_void;
use std::path::Path;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
    ReleaseDC,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOS_FILEMUSTEXIST, FileOpenDialog, IEnumShellItems, IFileOpenDialog, IShellItem, IShellItemImageFactory,
    SHCreateItemFromParsingName, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::core::{HSTRING, w};

pub use crate::sys::fileinfo::ComGuard;

use super::config::{CLAUDE_TARGET, RUSTTM_TARGET};

/// An installed app as Start lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub name: String,
    /// `shell:AppsFolder\<id>`: opens it the way Start does.
    pub target: String,
}

fn display_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

/// All apps from Start (shell:AppsFolder), sorted by name. Needs COM.
pub fn installed_apps() -> Vec<App> {
    let mut out = Vec::new();
    unsafe {
        let Ok(folder) = SHCreateItemFromParsingName::<_, Option<&IBindCtx>, IShellItem>(w!("shell:AppsFolder"), None) else {
            return out;
        };
        let Ok(list) = folder.BindToHandler::<Option<&IBindCtx>, IEnumShellItems>(None, &BHID_EnumItems) else {
            return out;
        };
        loop {
            let mut items = [None];
            let mut got = 0u32;
            if list.Next(&mut items, Some(&mut got)).is_err() || got == 0 {
                break;
            }
            let Some(item) = items[0].take() else { break };
            let (Some(name), Some(id)) = (display_name(&item, SIGDN_NORMALDISPLAY), display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING))
            else {
                continue;
            };
            let id = id.trim_start_matches("shell:AppsFolder\\").to_string();
            if name.trim().is_empty() || id.is_empty() {
                continue;
            }
            // Uninstallers, help files and web links clutter the list.
            let lower = name.to_lowercase();
            if lower.starts_with("uninstall") || lower.contains("readme") {
                continue;
            }
            out.push(App { name, target: format!("shell:AppsFolder\\{id}") });
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out.dedup_by(|a, b| a.target == b.target);
    out
}

/// The name Windows shows for a target (Store apps). Needs COM.
pub fn item_name(target: &str) -> Option<String> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(target), None::<&IBindCtx>).ok()?;
        display_name(&item, SIGDN_NORMALDISPLAY).filter(|n| !n.trim().is_empty())
    }
}

unsafe fn bitmap_rgba(bmp: HBITMAP) -> Option<(usize, usize, Vec<u8>)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(bmp.0), std::mem::size_of::<BITMAP>() as i32, Some((&mut bm as *mut BITMAP).cast())) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 || w > 512 || h > 512 {
            return None;
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let n = GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if n != h {
            return None;
        }
        // The shell hands out premultiplied BGRA; a pixel brighter than its alpha means it
        // isn't, so only un-premultiply when that never happens.
        let premul = px.chunks_exact(4).all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]);
        for p in px.chunks_exact_mut(4) {
            p.swap(0, 2);
            let a = p[3] as u32;
            if premul && a > 0 && a < 255 {
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        Some((w as usize, h as usize, px))
    }
}

/// The icon of a target (path, .lnk, `shell:AppsFolder\…`) at about `size` px, straight RGBA.
/// Needs COM.
pub fn icon(target: &str, size: i32) -> Option<(usize, usize, Vec<u8>)> {
    if target == RUSTTM_TARGET || target == CLAUDE_TARGET || is_url(target) {
        return None;
    }
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(target), None::<&IBindCtx>).ok()?;
        let f: IShellItemImageFactory = windows::core::Interface::cast(&item).ok()?;
        let bmp = f.GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let out = bitmap_rgba(bmp);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        out
    }
}

pub fn is_url(t: &str) -> bool {
    let l = t.trim().to_lowercase();
    l.starts_with("http://") || l.starts_with("https://")
}

/// Ask for a program (.exe / shortcut). Blocks until the dialog closes. Needs COM.
/// Returns (friendly name, path).
pub fn browse_program() -> Option<(String, String)> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filters = [
            COMDLG_FILTERSPEC { pszName: w!("Programs and shortcuts"), pszSpec: w!("*.exe;*.lnk;*.url;*.bat;*.cmd") },
            COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
        ];
        let _ = dlg.SetFileTypes(&filters);
        let _ = dlg.SetTitle(w!("Choose a program for the Dynamic Island"));
        let _ = dlg.SetOptions(FOS_FILEMUSTEXIST);
        dlg.Show(None).ok()?;
        let item = dlg.GetResult().ok()?;
        let path = display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING)?;
        Some((program_name(&path), path))
    }
}

/// "Spotify" for `C:\…\Spotify.exe` (its description when it has one).
pub fn program_name(path: &str) -> String {
    let p = Path::new(path);
    let lower = path.to_lowercase();
    if lower.ends_with(".exe")
        && let Some(d) = crate::sys::fileinfo::version_info(p).description.filter(|d| !d.trim().is_empty() && d.len() < 40)
    {
        return d.trim().to_string();
    }
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string())
}

/// Open a dock item. `claude_override` is the user's custom target for the Claude button.
pub fn launch(target: &str, claude_override: &str) {
    super::launch::allow_foreground();
    let (target, claude) = (target.to_string(), claude_override.to_string());
    // On a thread of its own: Windows can take a second to start something, and the dock would
    // stand still and miss the new window meanwhile.
    let _ = std::thread::Builder::new().name("companion-launch".into()).spawn(move || {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        match target.as_str() {
            RUSTTM_TARGET => super::launch::open_rusttm(),
            CLAUDE_TARGET => super::launch::open_claude(&claude),
            t => crate::sys::winutil::open_target(t.trim().trim_matches('"')),
        }
        if com.is_ok() {
            unsafe { CoUninitialize() };
        }
    });
}
