//! Small Win32 helpers: window enumeration, elevation, shell actions.

use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use std::ffi::c_void;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SW_SHOWNORMAL, WINDOW_EX_STYLE, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Window classes that are never "apps" (shell surfaces, overlays, IME hosts).
const NOT_APP_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Windows.UI.Core.CoreWindow",
    "Internet Explorer_Hidden",
    "ForegroundStaging",
    "MultitaskingViewFrame",
    "XamlExplorerHostIslandWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "Shell_InputSwitchTopLevelWindow",
    "NotifyIconOverflowWindow",
    "ThumbnailDeviceHelperWnd",
    "EdgeUiInputTopWndClass",
    "EdgeUiInputWndClass",
    "ApplicationManager_DesktopShellWindow",
    "CEF-OSC-WIDGET",
    "NVOpenGLPbuffer",
    "IME",
    "MSCTFIME UI",
    "tooltips_class32",
];

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    let r = unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, std::mem::size_of::<u32>() as u32)
    };
    r.is_ok() && cloaked != 0
}

/// Would this top-level window show up as an app in Task Manager / the taskbar?
fn is_app_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || is_cloaked(hwnd) {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let app_window = ex.contains(WS_EX_APPWINDOW);
        if !app_window {
            if ex.contains(WS_EX_TOOLWINDOW) || ex.contains(WS_EX_NOACTIVATE) {
                return false;
            }
            if GetWindow(hwnd, GW_OWNER).map(|h| !h.is_invalid()).unwrap_or(false) {
                return false;
            }
        }
        // Click-through layered windows are overlays (game/GPU overlays, notifications).
        if ex.contains(WS_EX_TRANSPARENT) && ex.contains(WS_EX_LAYERED) {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return false;
        }
        if !IsIconic(hwnd).as_bool() && (r.right - r.left < 2 || r.bottom - r.top < 2) {
            return false;
        }
        if GetWindowTextLengthW(hwnd) <= 0 {
            return false;
        }
    }
    let class = class_name(hwnd);
    !NOT_APP_CLASSES.iter().any(|c| c.eq_ignore_ascii_case(&class))
}

fn window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..(n.max(0) as usize).min(buf.len())]).trim().to_string()
    }
}

/// For a UWP frame window (ApplicationFrameHost), the PID of the hosted app.
fn uwp_hosted_pid(frame: HWND, frame_pid: u32) -> Option<u32> {
    struct Find {
        frame_pid: u32,
        found: u32,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let f = &mut *(lparam.0 as *mut Find);
            let pid = window_pid(hwnd);
            if pid != 0 && pid != f.frame_pid && class_name(hwnd) == "Windows.UI.Core.CoreWindow" {
                f.found = pid;
                return BOOL(0);
            }
            BOOL(1)
        }
    }
    let mut f = Find { frame_pid, found: 0 };
    unsafe {
        let _ = EnumChildWindows(Some(frame), Some(cb), LPARAM(&mut f as *mut _ as isize));
    }
    (f.found != 0).then_some(f.found)
}

/// PIDs that own a real app window -> window title.
/// Same rules as Task Manager's "Apps": visible, not cloaked, not a tool window,
/// unowned (or WS_EX_APPWINDOW), non-zero size and a title.
pub fn app_windows() -> HashMap<u32, String> {
    let mut map: HashMap<u32, String> = HashMap::new();
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            let map = &mut *(lparam.0 as *mut HashMap<u32, String>);
            if !is_app_window(hwnd) {
                return BOOL(1);
            }
            let mut pid = window_pid(hwnd);
            if pid == 0 {
                return BOOL(1);
            }
            if class_name(hwnd) == "ApplicationFrameWindow"
                && let Some(p) = uwp_hosted_pid(hwnd, pid)
            {
                pid = p;
            }
            let title = window_title(hwnd);
            if !title.is_empty() {
                map.entry(pid).or_insert(title);
            }
            BOOL(1)
        }
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut map as *mut _ as isize));
    }
    map
}

#[repr(C)]
#[allow(non_snake_case)]
struct PerformanceInformation {
    cb: u32,
    CommitTotal: usize,
    CommitLimit: usize,
    CommitPeak: usize,
    PhysicalTotal: usize,
    PhysicalAvailable: usize,
    SystemCache: usize,
    KernelTotal: usize,
    KernelPaged: usize,
    KernelNonpaged: usize,
    PageSize: usize,
    HandleCount: u32,
    ProcessCount: u32,
    ThreadCount: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FileTime {
    lo: u32,
    hi: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetPerformanceInfo(info: *mut PerformanceInformation, cb: u32) -> i32;
    fn GetSystemTimeAsFileTime(ft: *mut FileTime);
    fn FileTimeToLocalFileTime(ft: *const FileTime, local: *mut FileTime) -> i32;
}

/// Threads, handles, commit charge, cache and pools (GetPerformanceInfo).
pub fn perf_info() -> Option<crate::model::SysPerf> {
    let mut p: PerformanceInformation = unsafe { std::mem::zeroed() };
    p.cb = std::mem::size_of::<PerformanceInformation>() as u32;
    if unsafe { K32GetPerformanceInfo(&mut p, p.cb) } == 0 {
        return None;
    }
    let page = p.PageSize as u64;
    Some(crate::model::SysPerf {
        threads: p.ThreadCount,
        handles: p.HandleCount,
        commit_total: p.CommitTotal as u64 * page,
        commit_limit: p.CommitLimit as u64 * page,
        cached: p.SystemCache as u64 * page,
        paged_pool: p.KernelPaged as u64 * page,
        nonpaged_pool: p.KernelNonpaged as u64 * page,
    })
}

/// Local time zone offset from UTC in seconds (positive east of UTC).
pub fn local_offset_secs() -> i64 {
    unsafe {
        let mut utc = FileTime::default();
        let mut local = FileTime::default();
        GetSystemTimeAsFileTime(&mut utc);
        if FileTimeToLocalFileTime(&utc, &mut local) == 0 {
            return 0;
        }
        let u = ((utc.hi as i64) << 32) | utc.lo as i64;
        let l = ((local.hi as i64) << 32) | local.lo as i64;
        // 100 ns units, rounded to whole minutes.
        ((l - u) / 10_000_000 / 60) * 60
    }
}

/// Network adapter alias ("Ethernet 2") -> driver description ("TAP-Windows Adapter V9").
pub fn net_adapter_descriptions() -> HashMap<String, String> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};
    const CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e972-e325-11ce-bfc1-08002be10318}";
    const NET: &str = r"SYSTEM\CurrentControlSet\Control\Network\{4D36E972-E325-11CE-BFC1-08002BE10318}";
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let mut by_guid: HashMap<String, String> = HashMap::new();
    if let Ok(class) = hklm.open_subkey_with_flags(CLASS, KEY_READ) {
        for sub in class.enum_keys().flatten() {
            if let Ok(k) = class.open_subkey_with_flags(&sub, KEY_READ) {
                let guid: Result<String, _> = k.get_value("NetCfgInstanceId");
                let desc: Result<String, _> = k.get_value("DriverDesc");
                if let (Ok(g), Ok(d)) = (guid, desc) {
                    by_guid.insert(g.to_lowercase(), d);
                }
            }
        }
    }
    let mut out = HashMap::new();
    if let Ok(net) = hklm.open_subkey_with_flags(NET, KEY_READ) {
        for guid in net.enum_keys().flatten() {
            let name: Result<String, _> =
                net.open_subkey_with_flags(format!("{guid}\\Connection"), KEY_READ).and_then(|k| k.get_value("Name"));
            if let (Ok(name), Some(desc)) = (name, by_guid.get(&guid.to_lowercase())) {
                out.insert(name, desc.clone());
            }
        }
    }
    out
}

/// Virtual / VPN / hypervisor adapters (by alias, description or MAC vendor prefix).
pub fn is_virtual_adapter(alias: &str, desc: &str, mac: &str) -> bool {
    const WORDS: &[&str] = &[
        "virtual", "virtualbox", "hyper-v", "vethernet", "vmware", "vpn", "tap-", "tap ", "tun", "wireguard",
        "wintun", "npcap", "loopback", "isatap", "teredo", "6to4", "wan miniport", "pseudo", "tailscale",
        "zerotier", "openvpn", "nordlynx", "hamachi", "radmin", "wi-fi direct", "kernel debug", "bluetooth",
        "parallels", "docker", "wsl",
    ];
    let a = alias.to_lowercase();
    let d = desc.to_lowercase();
    if WORDS.iter().any(|w| a.contains(w) || d.contains(w)) {
        return true;
    }
    let m = mac.to_lowercase().replace('-', ":");
    const OUI: &[&str] = &[
        "00:15:5d", "08:00:27", "0a:00:27", "00:50:56", "00:0c:29", "00:05:69", "00:1c:14", "00:1c:42", "00:ff:",
        "02:50:41", "00:03:ff",
    ];
    OUI.iter().any(|o| m.starts_with(o))
}

pub fn foreground_pid() -> Option<u32> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid != 0).then_some(pid)
    }
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

/// Relaunch this exe elevated (UAC prompt). Returns true if the prompt was accepted.
pub fn relaunch_as_admin() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = HSTRING::from(exe.as_os_str());
    let r = unsafe {
        ShellExecuteW(None, w!("runas"), &exe, w!("--elevated"), PCWSTR::null(), SW_SHOWNORMAL)
    };
    r.0 as isize > 32
}

fn explorer_exe() -> std::path::PathBuf {
    std::env::var_os("SystemRoot").map_or_else(|| r"C:\Windows".into(), std::path::PathBuf::from).join("explorer.exe")
}

/// `/select,"C:\Program Files\…"`
fn select_arg(path: &Path) -> String {
    format!("/select,\"{}\"", path.display())
}

pub fn open_file_location(path: &Path) {
    // Explorer reads its command line in its own way: only the path may be in quotes. With the
    // quotes Rust puts around an argument with spaces, it opens Documents instead.
    if path.exists() {
        let _ = Command::new(explorer_exe()).raw_arg(select_arg(path)).spawn();
    } else if let Some(dir) = path.ancestors().skip(1).find(|d| d.is_dir()) {
        // The file is gone: at least its folder.
        open_target(&dir.display().to_string());
    }
}

pub fn open_url(url: &str) {
    // Never as administrator, even when RustTM is: the browser would then run with those rights.
    if is_admin() {
        let u = url.to_string();
        if std::thread::spawn(move || shell_execute_as_user(&u, "", "").is_ok()).join().unwrap_or(false) {
            return;
        }
    }
    let url = HSTRING::from(url);
    unsafe {
        ShellExecuteW(None, w!("open"), &url, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

pub fn open_target(target: &str) {
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    let t = HSTRING::from(target);
    let mut i = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // Finished when it returns: the calling thread may end right after.
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(t.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut i);
    }
}

/// Start something as administrator: Windows asks first, in front of `owner`, which must be the
/// window with the keyboard (otherwise the question only flashes in the taskbar). `program` is
/// what to start when `target` itself can't be started that way. False when it was declined or
/// didn't work.
pub fn open_as_admin(target: &str, program: Option<(std::path::PathBuf, String)>, owner: isize) -> bool {
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    let start = |file: &str, args: &str, quiet: bool| {
        let (file, args) = (HSTRING::from(file), HSTRING::from(args));
        let mut i = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: if quiet { SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI } else { SEE_MASK_NOASYNC },
            hwnd: HWND(owner as *mut _),
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: if args.is_empty() { PCWSTR::null() } else { PCWSTR(args.as_ptr()) },
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe { ShellExecuteExW(&mut i) }
    };
    match start(target, "", true) {
        Ok(()) => true,
        // "No" is an answer: don't ask a second time.
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => false,
        // This time Windows says what is wrong.
        Err(_) => match program {
            Some((exe, args)) => start(&exe.display().to_string(), &args, false).is_ok(),
            None => start(target, "", false).is_ok(),
        },
    }
}

pub fn search_online(term: &str) {
    let q: String = term
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    open_url(&format!("https://www.bing.com/search?q={q}"));
}

/// Run a console command with no window flash; returns stdout.
pub fn run_hidden(program: &str, args: &[&str]) -> std::io::Result<String> {
    let out = Command::new(program).args(args).creation_flags(CREATE_NO_WINDOW).output()?;
    if !out.status.success() {
        // Some of Windows' own tools explain themselves on stdout.
        let why = [&out.stderr, &out.stdout].map(|b| String::from_utf8_lossy(b).trim().to_string());
        return Err(std::io::Error::other(why.into_iter().find(|w| !w.is_empty()).unwrap_or_default()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Windows dark/light preference and accent color from the registry.
pub fn system_prefers_light() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
        .map(|v| v != 0)
        .unwrap_or(false)
}

/// Accent color as (r, g, b).
pub fn accent_color() -> Option<(u8, u8, u8)> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let v = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\DWM")
        .and_then(|k| k.get_value::<u32, _>("AccentColor"))
        .ok()?;
    // Stored as 0xAABBGGRR
    Some(((v & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, ((v >> 16) & 0xFF) as u8))
}

/// Start `exe args` as the normal (non-elevated) user, even from an elevated RustTM: asks
/// Explorer's desktop to run it (Explorer runs un-elevated), so programs opened from the
/// Dynamic Island don't inherit administrator rights. Falls back to a plain start.
pub fn spawn_unelevated(exe: &Path, args: &str) -> bool {
    if !is_admin() {
        return Command::new(exe).args(args.split_whitespace()).spawn().is_ok();
    }
    let exe_s = exe.display().to_string();
    let dir = exe.parent().map(|d| d.display().to_string()).unwrap_or_default();
    let args_s = args.to_string();
    let via_shell = std::thread::spawn(move || shell_execute_as_user(&exe_s, &args_s, &dir).is_ok())
        .join()
        .unwrap_or(false);
    via_shell || Command::new(exe).args(args.split_whitespace()).spawn().is_ok()
}

/// Start a program as the signed-in user, also when RustTM runs as administrator (never with its
/// rights: false when that isn't possible).
pub fn run_as_user(exe: &Path, args: &str) -> bool {
    if !is_admin() {
        return Command::new(exe).args(args.split_whitespace()).spawn().is_ok();
    }
    let (exe, args) = (exe.display().to_string(), args.to_string());
    std::thread::spawn(move || shell_execute_as_user(&exe, &args, "").is_ok()).join().unwrap_or(false)
}

fn shell_execute_as_user(file: &str, args: &str, dir: &str) -> windows::core::Result<()> {
    use windows::Win32::System::Com::{
        CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IDispatch,
        IServiceProvider,
    };
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::{
        IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellView, IShellWindows, SID_STopLevelBrowser,
        SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
    };
    use windows::core::{BSTR, Interface};
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let r = (|| {
            let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
            let empty = VARIANT::default();
            let mut hwnd = 0i32;
            let disp = windows.FindWindowSW(&empty, &empty, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)?;
            let sp: IServiceProvider = disp.cast()?;
            let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser)?;
            let view: IShellView = browser.QueryActiveShellView()?;
            let bg: IDispatch = view.GetItemObject(SVGIO_BACKGROUND)?;
            let folder_view: IShellFolderViewDual = bg.cast()?;
            let shell: IShellDispatch2 = folder_view.Application()?.cast()?;
            shell.ShellExecute(
                &BSTR::from(file),
                &VARIANT::from(BSTR::from(args)),
                &VARIANT::from(BSTR::from(dir)),
                &VARIANT::from(BSTR::from("open")),
                &VARIANT::from(1i32), // SW_SHOWNORMAL (the companion shows its own windows)
            )
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        r
    }
}

/// Windows 11 (build 22000) or later.
pub fn is_windows_11() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_LOCAL_MACHINE;
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .and_then(|k| k.get_value::<String, _>("CurrentBuildNumber"))
        .is_ok_and(|b| b.parse::<u32>().is_ok_and(|b| b >= 22000))
}

/// Give physical memory that isn't needed right now back to Windows. Call it only when
/// something big has just been let go of and the program goes quiet.
pub fn trim_memory() {
    use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation, SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx};
    let info = [1u32, 0]; // HEAP_OPTIMIZE_RESOURCES_INFORMATION { Version: 1, Flags: 0 }
    unsafe {
        let _ = HeapSetInformation(None, HeapOptimizeResources, Some(info.as_ptr().cast()), 8);
        let me = windows::Win32::System::Threading::GetCurrentProcess();
        let _ = SetProcessWorkingSetSizeEx(me, usize::MAX, usize::MAX, SETPROCESSWORKINGSETSIZEEX_FLAGS(0));
    }
}

/// A file as memory, without a copy of its own: all programs that use it share one (fonts).
/// Stays for the life of the process. Only for files nobody changes, like Windows' own.
pub fn map_file(path: &std::path::Path) -> Option<&'static [u8]> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY};
    let f = std::fs::File::open(path).ok()?;
    let len = usize::try_from(f.metadata().ok()?.len()).ok().filter(|n| *n > 0)?;
    unsafe {
        let m = CreateFileMappingW(HANDLE(f.as_raw_handle()), None, PAGE_READONLY, 0, 0, PCWSTR::null()).ok()?;
        let v = MapViewOfFile(m, FILE_MAP_READ, 0, 0, 0);
        let _ = CloseHandle(m);
        (!v.Value.is_null()).then(|| std::slice::from_raw_parts(v.Value as *const u8, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With a space in the path, Explorer used to open Documents.
    #[test]
    fn explorer_gets_the_path_it_understands() {
        assert_eq!(select_arg(Path::new(r"C:\Program Files\My App\a, b.exe")), r#"/select,"C:\Program Files\My App\a, b.exe""#);
        assert!(explorer_exe().is_file());
    }
}
