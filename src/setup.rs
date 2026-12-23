//! Install-time jobs of rusttm.exe. RustTM-Setup.exe copies the exe to
//! `%LOCALAPPDATA%\Programs\RustTM` and then lets the installed exe do the Windows integration
//! with the same code the Tools / Settings pages use:
//!
//! * `--setup key=0|1,…` (normal user): start with Windows, background helper, shortcuts,
//!   right-click menus, the Windows 11 menu package. Prints `ok <key>` / `fail <key> <reason>`
//!   lines to stdout (read by the installer); exit code = number of failures.
//! * `--setup-admin job,…` (elevated helper, one UAC prompt): trust / untrust the menu
//!   package certificate, Task Manager replacement on / off. Exit code = bit mask of failures.
//! * `--uninstall [--quiet]`: what "Settings → Apps → RustTM → Uninstall" runs. With
//!   `--confirmed <pid>` (RustTM's own Settings page already asked) it waits for that window to
//!   close instead of asking; `--delete-data` removes the settings and reminders as well.
//!
//! Also: `after_window_created`, which gives the main window its icons and handles
//! `--minimized` (start minimized at sign-in without taking the focus).

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IDOK, IDYES, IsIconic, IsWindowVisible, MB_DEFBUTTON2,
    MB_ICONINFORMATION, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_OKCANCEL, MB_SETFOREGROUND, MB_YESNO,
    MESSAGEBOX_STYLE, MessageBoxW, PostMessageW, SW_SHOWMINNOACTIVE, ShowWindowAsync, WM_CLOSE,
};
use windows::core::{BOOL, HSTRING, PWSTR};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, KEY_ALL_ACCESS};

use crate::sys::shell_integration as shell;
use crate::sys::taskmgr_hook::{self, Action, Hook};

pub const SETUP_FLAG: &str = "--setup";
pub const SETUP_ADMIN_FLAG: &str = "--setup-admin";
pub const UNINSTALL_FLAG: &str = "--uninstall";
pub const QUIET_FLAG: &str = "--quiet";
const CONFIRMED_FLAG: &str = "--confirmed";
const DELETE_DATA_FLAG: &str = "--delete-data";

/// Written by RustTM-Setup.exe, removed by `--uninstall`.
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RustTM";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
/// The companion's own sign-in entry (companion/config.rs).
const COMPANION_RUN_VALUE: &str = "RustTM Background";

// `--setup-admin` failure bits.
const ADMIN_TRUST_FAILED: i32 = 1;
const ADMIN_UNTRUST_FAILED: i32 = 2;
const ADMIN_TASKMGR_FAILED: i32 = 4;
const ADMIN_TASKMGR_OFF_FAILED: i32 = 8;
const ADMIN_TASK_FAILED: i32 = 16;
const ADMIN_TASK_OFF_FAILED: i32 = 32;
const ADMIN_NOT_ELEVATED: i32 = 64;
const ADMIN_SIGN_IN_FAILED: i32 = 128;
const ADMIN_SIGN_IN_OFF_FAILED: i32 = 256;

/// Called first thing in `main`. Returns the exit code if this launch was one of the jobs above.
pub fn run_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().position(|a| a.eq_ignore_ascii_case(f));
    if let Some(i) = flag(SETUP_ADMIN_FLAG) {
        return Some(setup_admin(args.get(i + 1).map(String::as_str).unwrap_or("")));
    }
    if let Some(i) = flag(SETUP_FLAG) {
        return Some(setup(args.get(i + 1).map(String::as_str).unwrap_or("")));
    }
    if flag(UNINSTALL_FLAG).is_some() {
        return Some(uninstall(&uninstall_opts(&args)));
    }
    None
}

// ---------------- --setup ----------------

/// `key=1,key=0,…` → (key, on). A bare key means on.
fn parse_opts(s: &str) -> Vec<(String, bool)> {
    s.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), !matches!(v.trim(), "0" | "false" | "off" | "no")),
            None => (p.to_ascii_lowercase(), true),
        })
        .collect()
}

fn setup(opts: &str) -> i32 {
    use std::io::Write;
    let mut failures = 0;
    let mut out = std::io::stdout();
    for (key, on) in parse_opts(opts) {
        let r: Result<(), String> = match key.as_str() {
            "companion" => set_companion(on),
            "startup" => shell::set_run_at_login(on),
            // Only after `--setup-admin admin-task` succeeded (the installer checks).
            "always-admin" => {
                let mut st = crate::settings::Settings::load();
                st.always_admin = on && crate::sys::admin_task::exists();
                st.save();
                Ok(())
            }
            "start-menu" => if on { shell::create_shortcut().map(|_| ()) } else { shell::remove_shortcut() },
            "desktop-shortcut" => {
                if on { shell::create_desktop_shortcut().map(|_| ()) } else { shell::remove_desktop_shortcut() }
            }
            "desktop-menu" => shell::set_desktop_menu(on),
            "locks" => shell::set_locks_menu(on),
            "modern-menu" => {
                if on {
                    shell::register_modern_menu(false).map(|_| ())
                } else if shell::modern_menu_registered() || shell::modern_files().is_some() {
                    // Remove-AppxPackage is harmless when the package isn't there.
                    shell::unregister_modern_menu().map(|_| ())
                } else {
                    Ok(())
                }
            }
            "jump-list" => shell::refresh_jump_list(),
            // Query for the installer: is the menu package's certificate trusted yet?
            "cert-trusted" => match std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(shell::CERT_FILE))) {
                Some(c) if shell::cert_trusted(&c) => Ok(()),
                _ => Err("not trusted".into()),
            },
            _ => Err("unknown option".into()),
        };
        match r {
            Ok(()) => {
                let _ = writeln!(out, "ok {key}");
            }
            Err(e) => {
                failures += 1;
                let _ = writeln!(out, "fail {key} {}", e.replace(['\r', '\n'], " "));
            }
        }
    }
    let _ = out.flush();
    failures
}

/// Turn the background helper (tray icon + Dynamic Island) on or off in companion.toml.
/// Only these two keys are touched, so the companion's other settings stay as they are.
fn set_companion(on: bool) -> Result<(), String> {
    let dir = crate::settings::dir().ok_or("%APPDATA% isn't set.")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("companion.toml");
    let mut table: toml::Table =
        std::fs::read_to_string(&path).ok().and_then(|s| s.parse().ok()).unwrap_or_default();
    table.insert("background".into(), toml::Value::Boolean(on));
    table.insert("island".into(), toml::Value::Boolean(on));
    let text = toml::to_string_pretty(&table).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    if on {
        shell::clear_startup_disabled(COMPANION_RUN_VALUE);
    } else {
        delete_run_value(COMPANION_RUN_VALUE);
    }
    Ok(())
}

fn delete_run_value(name: &str) {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for key in [RUN_KEY, STARTUP_APPROVED_KEY] {
        if let Ok(k) = hkcu.open_subkey_with_flags(key, KEY_ALL_ACCESS) {
            let _ = k.delete_value(name);
        }
    }
}

// ---------------- --setup-admin ----------------

fn setup_admin(jobs: &str) -> i32 {
    if !crate::sys::winutil::is_admin() {
        return ADMIN_NOT_ELEVATED;
    }
    let cert = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(shell::CERT_FILE)));
    let mut code = 0;
    for (job, _) in parse_opts(jobs) {
        match job.as_str() {
            // A RustTM that runs as administrator: the installer itself may not close it.
            "close-app" => unsafe {
                let _ = EnumWindows(Some(close_main_windows), LPARAM(0));
            },
            "trust-cert" => {
                if cert.as_deref().is_none_or(|c| shell::trust_cert(c).is_err()) {
                    code |= ADMIN_TRUST_FAILED;
                }
            }
            "untrust-cert" => {
                if let Some(c) = cert.as_deref()
                    && c.is_file()
                    && shell::untrust_cert(c).is_err()
                {
                    code |= ADMIN_UNTRUST_FAILED;
                }
            }
            "taskmgr" => {
                if taskmgr_hook::request(Action::Install).is_err() {
                    code |= ADMIN_TASKMGR_FAILED;
                }
            }
            "admin-task" => {
                if crate::sys::admin_task::create().is_err() {
                    code |= ADMIN_TASK_FAILED;
                }
            }
            "admin-task-off" => {
                if crate::sys::admin_task::delete().is_err() {
                    code |= ADMIN_TASK_OFF_FAILED;
                }
            }
            "sign-in-task" => {
                if crate::sys::signin_task::create().is_err() {
                    code |= ADMIN_SIGN_IN_FAILED;
                }
            }
            "sign-in-task-off" => {
                if crate::sys::signin_task::delete().is_err() {
                    code |= ADMIN_SIGN_IN_OFF_FAILED;
                }
            }
            "taskmgr-off" => {
                let st = taskmgr_hook::status();
                if (matches!(st.hook, Hook::Ours(_)) || st.installed)
                    && taskmgr_hook::request(Action::Uninstall).is_err()
                {
                    code |= ADMIN_TASKMGR_OFF_FAILED;
                }
            }
            _ => {}
        }
    }
    code
}

// ---------------- --uninstall ----------------

fn message(text: &str, style: MESSAGEBOX_STYLE) -> i32 {
    unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from("Uninstall RustTM"), style | MB_SETFOREGROUND).0 }
}

#[derive(Debug, Default, PartialEq)]
struct Uninstall {
    /// No messages at all.
    quiet: bool,
    /// The RustTM window (process id) in which this was confirmed.
    confirmed: Option<u32>,
    delete_data: bool,
}

/// Anything that isn't exactly what `remove_app` passes means: ask.
fn uninstall_opts(args: &[String]) -> Uninstall {
    let at = |f: &str| args.iter().position(|a| a.eq_ignore_ascii_case(f));
    let confirmed = at(CONFIRMED_FLAG).and_then(|i| args.get(i + 1)?.parse().ok());
    Uninstall { quiet: at(QUIET_FLAG).is_some(), confirmed, delete_data: confirmed.is_some() && at(DELETE_DATA_FLAG).is_some() }
}

/// From the Settings page, after its confirmation: start the uninstaller as the normal user (it
/// asks for administrator rights itself where it needs them). The caller then closes the window.
pub fn remove_app(delete_data: bool) -> Result<(), String> {
    // The installed copy can remove its own folder; a copy in another place only cleans up.
    let exe = match shell::user_installed_exe().filter(|e| e.is_file()) {
        Some(e) => e,
        None => std::env::current_exe().map_err(|e| e.to_string())?,
    };
    let mut args = format!("{UNINSTALL_FLAG} {CONFIRMED_FLAG} {}", std::process::id());
    if delete_data {
        args.push(' ');
        args.push_str(DELETE_DATA_FLAG);
    }
    if crate::sys::winutil::run_as_user(&exe, &args) {
        Ok(())
    } else {
        Err("Couldn't start the uninstaller. Try Windows Settings → Apps → RustTM → Uninstall.".into())
    }
}

fn uninstall(o: &Uninstall) -> i32 {
    let quiet = o.quiet;
    let mut delete_settings = o.delete_data;
    if let Some(pid) = o.confirmed {
        // It saves its settings on the way out: only after that can they go.
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(10) && process_image(pid).as_deref().is_some_and(is_rusttm_exe) {
            std::thread::sleep(Duration::from_millis(100));
        }
    } else if !quiet {
        let ok = message(
            "Remove RustTM from this PC?\n\nThis removes the app, its shortcuts, its right-click menu entries, \
             the Dynamic Island and start with Windows. If RustTM replaces Task Manager, Windows Task Manager \
             comes back (Windows asks for administrator permission for that).",
            MB_OKCANCEL | MB_ICONQUESTION,
        );
        if ok != IDOK.0 {
            return 1;
        }
        delete_settings = message(
            "Also delete your RustTM settings, reminders, pinned clips and 7-day usage history?\n\n(%APPDATA%\\RustTM)\n\nChoose No to keep \
             them for a later reinstall.",
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        ) == IDYES.0;
    }

    close_other_instances();

    let mut problems: Vec<String> = Vec::new();
    let mut step = |what: &str, r: Result<(), String>| {
        if let Err(e) = r {
            problems.push(format!("{what}: {e}"));
        }
    };
    step("Start with Windows", shell::set_run_at_login(false));
    delete_run_value(shell::RUN_VALUE);
    delete_run_value(COMPANION_RUN_VALUE);
    step("Start menu shortcut", shell::remove_shortcut());
    step("Desktop shortcut", shell::remove_desktop_shortcut());
    let _ = shell::delete_jump_list();
    step("Desktop right-click menu", shell::set_desktop_menu(false));
    step("“What's locking this?” menu", shell::set_locks_menu(false));
    // The "classic right-click menu" switch is offered by RustTM (Tools page): put the
    // Windows 11 menu back if it's on.
    if shell::classic_menu() {
        step("Classic right-click menu switch", shell::set_classic_menu(false));
    }
    // Leftover "startup approved" flags Windows keeps for our Run entries.
    if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(
        STARTUP_APPROVED_KEY,
        winreg::enums::KEY_SET_VALUE,
    ) {
        let _ = k.delete_value(shell::RUN_VALUE);
        let _ = k.delete_value(COMPANION_RUN_VALUE);
    }
    // Crash logs and a downloaded update.
    if let Some(d) = crate::sys::update::folder()
        && d.is_dir()
    {
        let _ = std::fs::remove_dir_all(&d);
        // Only goes when nothing else is in it.
        let _ = d.parent().map(std::fs::remove_dir);
    }
    let _ = std::fs::remove_file(std::env::temp_dir().join("RustTM-crash.log"));
    if shell::modern_menu_registered() || shell::modern_files().is_some() {
        step("Windows 11 right-click menu", shell::unregister_modern_menu().map(|_| ()));
    }

    // Machine-wide parts (need admin, one UAC prompt): the menu certificate and the
    // Task Manager replacement.
    let mut admin_jobs = Vec::new();
    let cert = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(shell::CERT_FILE)));
    if cert.as_deref().is_some_and(|c| c.is_file() && shell::cert_trusted(c)) {
        admin_jobs.push("untrust-cert");
    }
    let tm = taskmgr_hook::status();
    if matches!(tm.hook, Hook::Ours(_)) || tm.installed {
        admin_jobs.push("taskmgr-off");
    }
    if crate::sys::admin_task::exists() {
        admin_jobs.push("admin-task-off");
    }
    if crate::sys::signin_task::exists() {
        admin_jobs.push("sign-in-task-off");
    }
    if !admin_jobs.is_empty() {
        let args = format!("{SETUP_ADMIN_FLAG} {}", admin_jobs.join(","));
        let r = if crate::sys::winutil::is_admin() {
            Ok(setup_admin(&admin_jobs.join(",")))
        } else {
            shell::run_elevated_and_wait(&args, Duration::from_secs(120))
        };
        match r {
            Ok(0) => {}
            Ok(code) => {
                if code & ADMIN_TASKMGR_OFF_FAILED != 0 {
                    problems.push("Couldn't restore Windows Task Manager (Settings → System → Task Manager replacement).".into());
                }
                if code & ADMIN_UNTRUST_FAILED != 0 {
                    problems.push("Couldn't remove RustTM's certificate from Trusted People.".into());
                }
                if code & ADMIN_SIGN_IN_OFF_FAILED != 0 {
                    problems.push("Couldn't remove the “RustTM (Sign-in)” task. Delete it in Task Scheduler → RustTM.".into());
                }
                if code & ADMIN_TASK_OFF_FAILED != 0 {
                    problems.push(
                        "Couldn't remove the “RustTM (Administrator)” task. Delete it in Task Scheduler → RustTM.".into(),
                    );
                }
            }
            Err(e) => problems.push(format!("Administrator parts skipped: {e}")),
        }
    }

    match RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(UNINSTALL_KEY) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => problems.push(format!("Apps list entry: {e}")),
        _ => {}
    }
    if delete_settings
        && let Some(dir) = crate::settings::dir()
        && dir.is_dir()
        && let Err(e) = std::fs::remove_dir_all(&dir)
    {
        problems.push(format!("Settings folder {}: {e}", dir.display()));
    }

    let removing_folder = schedule_self_delete();
    if !quiet {
        let mut text = String::from("RustTM was removed.");
        if !removing_folder && let Ok(exe) = std::env::current_exe() {
            text.push_str(&format!(
                "\n\nThis copy ({}) wasn't installed by RustTM Setup, so its file was left in place.",
                exe.display()
            ));
        }
        if problems.is_empty() {
            message(&text, MB_OK | MB_ICONINFORMATION);
        } else {
            text.push_str("\n\nSome parts couldn't be removed:\n• ");
            text.push_str(&problems.join("\n• "));
            message(&text, MB_OK | MB_ICONWARNING);
        }
    }
    if problems.is_empty() { 0 } else { 2 }
}

fn process_image(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// Also the copy an update moved aside ("rusttm.exe.old-123" and the like).
fn is_rusttm_exe(p: &Path) -> bool {
    let n = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    n == "rusttm.exe" || n.starts_with("rusttm.old-") || n.starts_with("rusttm.exe.old-")
}

unsafe extern "system" fn close_main_windows(hwnd: HWND, _: LPARAM) -> BOOL {
    let mut title = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut title) };
    let n = (n.max(0) as usize).min(title.len());
    if n > 0 && String::from_utf16_lossy(&title[..n]) == crate::TITLE {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid != std::process::id() && process_image(pid).as_deref().is_some_and(is_rusttm_exe) {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
    BOOL(1)
}

/// Ask the companion and any open RustTM window to close; end copies from this folder that
/// are still running after a few seconds (their files must be deletable).
fn close_other_instances() {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let _ = crate::sys::companion::send(crate::sys::companion::Cmd::Exit);
    unsafe {
        let _ = EnumWindows(Some(close_main_windows), LPARAM(0));
    }
    let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) else { return };
    let me = std::process::id();
    let Ok(mut sys) = System::new() else { return };
    let start = Instant::now();
    loop {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
        );
        let ours: Vec<&sysinfo::Process> = sys
            .processes()
            .values()
            .filter(|p| p.pid().as_u32() != me)
            .filter(|p| p.exe().is_some_and(|e| is_rusttm_exe(e) && e.parent().is_some_and(|d| d.as_os_str().eq_ignore_ascii_case(dir.as_os_str()))))
            .collect();
        if ours.is_empty() {
            return;
        }
        if start.elapsed() > Duration::from_secs(4) {
            for p in ours {
                p.kill();
            }
            std::thread::sleep(Duration::from_millis(300));
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Delete the install folder once this process has exited. Only for the folder RustTM-Setup
/// installed to (never a build or download folder). True if scheduled.
fn schedule_self_delete() -> bool {
    use std::os::windows::process::CommandExt;
    if !shell::running_installed_copy() {
        return false;
    }
    let Some(dir) = shell::user_install_dir() else { return false };
    if !dir.ends_with("RustTM") || dir.as_os_str().to_string_lossy().contains('"') {
        return false;
    }
    let d = dir.display();
    // cmd waits a moment (this process exits first), then removes the folder; tries twice in
    // case the Windows 11 menu's COM host still had the DLL open.
    let cmdline = format!(
        r#"/d /s /c "ping -n 3 127.0.0.1 >nul & rmdir /s /q "{d}" & ping -n 6 127.0.0.1 >nul & rmdir /s /q "{d}"""#
    );
    let windir = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    std::process::Command::new(Path::new(&windir).join(r"System32\cmd.exe"))
        .raw_arg(cmdline)
        .current_dir(std::env::temp_dir())
        .creation_flags(crate::sys::winutil::CREATE_NO_WINDOW)
        .spawn()
        .is_ok()
}

// ---------------- main window ----------------

/// Called once the main window exists (still hidden): RustTM's icon at every size the
/// taskbar / Alt+Tab use, and `--minimized`.
pub fn after_window_created(cc: &eframe::CreationContext<'_>, minimized: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = cc.window_handle() else { return };
    let RawWindowHandle::Win32(w) = handle.as_raw() else { return };
    let hwnd = w.hwnd.get();
    shell::apply_window_identity(hwnd);
    if minimized {
        start_minimized(hwnd);
    }
}

fn cloak(hwnd: isize, on: bool) {
    let v = BOOL::from(on);
    unsafe {
        let _ = DwmSetWindowAttribute(
            HWND(hwnd as *mut c_void),
            DWMWA_CLOAK,
            &v as *const BOOL as *const c_void,
            std::mem::size_of::<BOOL>() as u32,
        );
    }
}

/// eframe shows the window after its first frame (without activating it, see main.rs). Keep it
/// cloaked (invisible, no taskbar flash) until then, minimize it without activation, then
/// uncloak: at sign-in RustTM just appears as a taskbar button and never takes the focus.
fn start_minimized(hwnd: isize) {
    cloak(hwnd, true);
    let spawned = std::thread::Builder::new()
        .name("start-minimized".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let h = HWND(hwnd as *mut c_void);
            let wait = |limit: Duration, done: &dyn Fn() -> bool| {
                let t = Instant::now();
                while !done() && t.elapsed() < limit {
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            unsafe {
                wait(Duration::from_secs(15), &|| IsWindowVisible(h).as_bool());
                let _ = ShowWindowAsync(h, SW_SHOWMINNOACTIVE);
                wait(Duration::from_secs(3), &|| IsIconic(h).as_bool());
            }
            std::thread::sleep(Duration::from_millis(60));
            cloak(hwnd, false);
        });
    if spawned.is_err() {
        cloak(hwnd, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstall_asks_unless_confirmed() {
        let o = |s: &str| uninstall_opts(&s.split_whitespace().map(String::from).collect::<Vec<_>>());
        assert_eq!(o("--uninstall"), Uninstall::default());
        assert_eq!(o("--uninstall --quiet"), Uninstall { quiet: true, ..Default::default() });
        assert_eq!(o("--uninstall --confirmed 42 --delete-data"), Uninstall { quiet: false, confirmed: Some(42), delete_data: true });
        assert_eq!(o("--uninstall --confirmed 42"), Uninstall { confirmed: Some(42), ..Default::default() });
        // Half a confirmation is none.
        assert_eq!(o("--uninstall --confirmed --delete-data"), Uninstall::default());
        assert_eq!(o("--uninstall --delete-data"), Uninstall::default());
    }

    #[test]
    fn opts() {
        assert_eq!(
            parse_opts("startup=1, desktop-menu=0,locks"),
            vec![("startup".into(), true), ("desktop-menu".into(), false), ("locks".into(), true)]
        );
    }
}
