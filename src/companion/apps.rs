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
use windows::Win32::Storage::EnhancedStorage::{PKEY_Link_Arguments, PKEY_Link_TargetParsingPath};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IBindCtx,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOS_FILEMUSTEXIST, FOS_NODEREFERENCELINKS, IShellItem2, FileOpenDialog, IEnumShellItems, IFileOpenDialog, IShellItem, IShellItemImageFactory,
    SHCreateItemFromParsingName, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::core::{HSTRING, w};

pub use crate::sys::fileinfo::ComGuard;

use super::config::{CLAUDE_TARGET, RUSTTM_TARGET, Shortcut};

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

/// The program behind an app from Start, with its arguments. `None` for Store apps. Needs COM.
pub fn program_of(target: &str) -> Option<(std::path::PathBuf, String)> {
    linked(target).filter(|(p, _)| p.to_string_lossy().to_lowercase().ends_with(".exe"))
}

/// What an app from Start leads to, with its arguments. `None` for Store apps. Needs COM.
fn linked(target: &str) -> Option<(std::path::PathBuf, String)> {
    if !target.to_lowercase().starts_with("shell:appsfolder\\") {
        return None;
    }
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(target), None::<&IBindCtx>).ok()?;
        let text = |k| {
            let p = item.GetString(k).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const c_void));
            s
        };
        let exe = text(&PKEY_Link_TargetParsingPath).filter(|p| !p.is_empty())?;
        Some((exe.into(), text(&PKEY_Link_Arguments).unwrap_or_default()))
    }
}

/// `%APPDATA%\\RustTM\\pins`: copies of shortcuts that were dragged onto the dock, so they keep
/// working when the one on the desktop is deleted.
fn pins_dir() -> Option<std::path::PathBuf> {
    crate::settings::dir().map(|d| d.join("pins"))
}

/// What to pin for a dragged or chosen file, folder or web address.
pub fn shortcut_for(path: &str) -> Option<Shortcut> {
    let path = path.trim();
    if is_url(path) {
        let host = path.split("//").nth(1)?.split(['/', '?', '#']).next()?.trim_start_matches("www.");
        return (!host.is_empty()).then(|| Shortcut { name: host.to_string(), target: path.to_string() });
    }
    let p = Path::new(path);
    if !p.exists() {
        return None;
    }
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let part = |o: Option<&std::ffi::OsStr>| o.map(|s| s.to_string_lossy().into_owned()).filter(|s| !s.is_empty());
    let name = if p.is_file() && ext == "exe" {
        program_name(path)
    } else if p.is_file() && matches!(ext.as_str(), "lnk" | "url") {
        part(p.file_stem())?
    } else {
        // A whole drive has no name of its own.
        part(p.file_name()).unwrap_or_else(|| path.to_string())
    };
    let target = if matches!(ext.as_str(), "lnk" | "url") { keep(p, &name, &ext).unwrap_or_else(|| path.to_string()) } else { path.to_string() };
    Some(Shortcut { name, target })
}

/// Copy a shortcut into our own folder. The same one twice stays one.
fn keep(p: &Path, name: &str, ext: &str) -> Option<String> {
    let dir = pins_dir()?;
    if p.starts_with(&dir) || p.to_string_lossy().contains("\\User Pinned\\") {
        return None;
    }
    let data = std::fs::read(p).ok().filter(|d| d.len() < 1 << 20)?;
    std::fs::create_dir_all(&dir).ok()?;
    for n in 1..50 {
        let to = dir.join(if n == 1 { format!("{name}.{ext}") } else { format!("{name} ({n}).{ext}") });
        match std::fs::read(&to) {
            Ok(old) if old == data => return Some(to.display().to_string()),
            Ok(_) => {}
            Err(_) => {
                std::fs::write(&to, &data).ok()?;
                return Some(to.display().to_string());
            }
        }
    }
    None
}

/// Something is no longer pinned anywhere: its copy can go.
pub fn forget(target: &str) {
    if let Some(d) = pins_dir()
        && Path::new(target).parent() == Some(d.as_path())
    {
        let _ = std::fs::remove_file(target);
    }
}

/// Opens in some other program instead of being one itself.
pub fn is_document(target: &str) -> bool {
    let t = target.to_lowercase();
    !(t == RUSTTM_TARGET || t == CLAUDE_TARGET || t.starts_with("shell:") || [".exe", ".lnk", ".bat", ".cmd", ".msc", ".appref-ms"].iter().any(|e| t.ends_with(e)))
}

/// Ask for a file to put into the dock. Blocks until the dialog closes. Needs COM.
pub fn browse_file() -> Option<String> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = dlg.SetTitle(w!("Add to the dock"));
        // A shortcut itself, not what it leads to.
        let _ = dlg.SetOptions(FOS_FILEMUSTEXIST | FOS_NODEREFERENCELINKS);
        dlg.Show(None).ok()?;
        display_name(&dlg.GetResult().ok()?, SIGDN_DESKTOPABSOLUTEPARSING)
    }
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

/// Files Windows can start as administrator.
fn admin_file(p: &Path) -> bool {
    p.extension().is_some_and(|e| ["exe", "bat", "cmd", "msc"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// A Store app that is a normal desktop program inside (Terminal, PowerShell 7 …), as its
/// manifest says. The others can't run as administrator.
fn full_trust(manifest: &str) -> bool {
    let m = manifest.to_lowercase();
    m.contains("windows.fulltrustapplication") || m.contains("mediumil")
}

/// Can this be started as administrator? Needs COM.
pub fn can_admin(target: &str) -> bool {
    let t = target.trim().trim_matches('"');
    let lower = t.to_lowercase();
    if let Some(id) = lower.starts_with("shell:appsfolder\\").then(|| &t["shell:AppsFolder\\".len()..]) {
        if let Some((p, _)) = linked(t) {
            return admin_file(&p);
        }
        let manifest = windows::ApplicationModel::AppInfo::GetFromAppUserModelId(&HSTRING::from(id))
            .and_then(|a| a.Package())
            .and_then(|p| p.InstalledPath())
            .ok()
            .and_then(|d| std::fs::read_to_string(Path::new(&d.to_string()).join("AppxManifest.xml")).ok());
        return manifest.is_some_and(|m| full_trust(&m));
    }
    let p = Path::new(t);
    if lower.ends_with(".lnk") {
        return crate::sys::fileinfo::resolve_shortcut(p).is_some_and(|(p, _)| admin_file(&p));
    }
    p.is_absolute() && admin_file(p) && p.exists()
}

/// Open a dock item as administrator. `owner` is our window that has the keyboard; when the
/// question is answered with "No" it goes back to `prev`.
pub fn launch_admin(target: &str, owner: isize, prev: isize) {
    super::launch::allow_foreground();
    let target = target.trim().trim_matches('"').to_string();
    let _ = std::thread::Builder::new().name("companion-admin".into()).spawn(move || {
        let _com = ComGuard::new();
        if !crate::sys::winutil::open_as_admin(&target, linked(&target), owner) {
            super::host::return_from(owner, prev);
        }
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_administrator() {
        let _com = ComGuard::new();
        assert!(can_admin(r"C:\Windows\System32\cmd.exe"));
        assert!(can_admin(r"C:\Windows\System32\services.msc"));
        assert!(!can_admin(r"C:\Windows\win.ini"));
        assert!(!can_admin(r"C:\no such folder\x.exe"));
        assert!(!can_admin("https://example.com/a.exe"));
        assert!(!can_admin("ms-settings:") && !can_admin(RUSTTM_TARGET) && !can_admin(CLAUDE_TARGET));
        // Windows PowerShell, as Start lists it.
        assert!(can_admin(r"shell:AppsFolder\{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe"));
        assert!(full_trust(r#"<Application EntryPoint="Windows.FullTrustApplication">"#));
        assert!(!full_trust(r#"<Application EntryPoint="Calculator.App">"#));
    }
}
