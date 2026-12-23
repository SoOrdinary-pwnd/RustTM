//! What the Install button does. Runs on a worker thread and reports progress over a channel.
//!
//! Setup itself only copies files and writes the "Installed apps" entry. Everything else is
//! done by the freshly installed rusttm.exe (`--setup …`, `--setup-admin …`), with the same
//! code RustTM's Tools / Settings pages use, so install, the in-app switches and uninstall
//! always agree.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime};

use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};

use crate::payload;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RustTM";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
pub struct Options {
    /// Start RustTM (minimized) when Windows starts.
    pub startup: bool,
    /// Dynamic Island + tray helper.
    pub companion: bool,
    pub desktop_shortcut: bool,
    /// Classic "RustTM" entry on the desktop's right-click menu.
    pub desktop_menu: bool,
    /// Explorer "What's locking this?".
    pub locks: bool,
    /// RustTM in the Windows 11 right-click menu (signed sparse package; admin once).
    pub modern_menu: bool,
    /// Ctrl+Shift+Esc / taskbar → Task Manager opens RustTM (admin).
    pub taskmgr: bool,
    /// Always start elevated, through a "highest privileges" scheduled task (admin once).
    pub always_admin: bool,
}

/// What's on the PC already.
#[derive(Clone, Debug, Default)]
pub struct Existing {
    /// Installed by RustTM Setup before (so the options start as they are now).
    pub installed: bool,
    pub version: Option<String>,
    pub startup: bool,
    pub companion: bool,
    pub desktop_shortcut: bool,
    pub desktop_menu: bool,
    pub locks: bool,
    pub modern_menu: bool,
    /// RustTM replaces Task Manager right now.
    pub taskmgr: bool,
    /// The "always run as administrator" task exists.
    pub always_admin: bool,
}

/// RustTM's "always run as administrator" task (src/sys/admin_task.rs).
const ADMIN_TASK: &str = r"\RustTM\RustTM (Administrator)";

fn admin_task_exists() -> bool {
    let windir = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    std::process::Command::new(windir.join(r"System32\schtasks.exe"))
        .args(["/query", "/tn", ADMIN_TASK])
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// The Windows 11 menu package needs Windows 11 (build 22000+).
pub fn is_windows_11() -> bool {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", KEY_READ | KEY_WOW64_64KEY)
        .and_then(|k| k.get_value::<String, _>("CurrentBuildNumber"))
        .ok()
        .and_then(|b| b.trim().parse::<u32>().ok())
        .is_some_and(|b| b >= 22000)
}

/// This Setup can add RustTM to the Windows 11 menu on this PC.
pub fn modern_available() -> bool {
    payload::has_modern_menu() && is_windows_11()
}

pub fn install_dir() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(r"AppData\Local"));
    local.join("Programs").join("RustTM")
}

fn hkcu_has(key: &str) -> bool {
    RegKey::predef(HKEY_CURRENT_USER).open_subkey(key).is_ok()
}

fn desktop_dir() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const std::ffi::c_void));
        s.map(PathBuf::from)
    }
}

/// The Windows 11 menu package is registered for this user (AppX repository in the registry).
fn modern_registered() -> bool {
    const REPO: &str =
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(REPO)
        .map(|k| k.enum_keys().flatten().any(|n| n.to_ascii_lowercase().starts_with("rusttm.contextmenu_")))
        .unwrap_or(false)
}

pub fn taskmgr_hook_is_ours() -> bool {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe",
            KEY_READ | KEY_WOW64_64KEY,
        )
        .and_then(|k| k.get_value::<String, _>("Debugger"))
        .is_ok_and(|v| v.to_ascii_lowercase().contains("rusttm"))
}

fn companion_enabled() -> bool {
    let Some(appdata) = std::env::var_os("APPDATA") else { return true };
    let Ok(text) = std::fs::read_to_string(PathBuf::from(appdata).join(r"RustTM\companion.toml")) else { return true };
    !text.lines().any(|l| {
        let l = l.replace(' ', "");
        l == "background=false"
    })
}

pub fn detect() -> Existing {
    let uninstall = RegKey::predef(HKEY_CURRENT_USER).open_subkey(UNINSTALL_KEY).ok();
    Existing {
        installed: uninstall.is_some() && install_dir().join(payload::EXE_NAME).is_file(),
        version: uninstall.and_then(|k| k.get_value::<String, _>("DisplayVersion").ok()),
        startup: RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(RUN_KEY)
            .and_then(|k| k.get_value::<String, _>("RustTM"))
            .is_ok(),
        companion: companion_enabled(),
        desktop_shortcut: desktop_dir().is_some_and(|d| d.join("RustTM.lnk").is_file()),
        desktop_menu: hkcu_has(r"Software\Classes\DesktopBackground\Shell\RustTM\command"),
        locks: hkcu_has(r"Software\Classes\*\shell\RustTM.Locks\command"),
        modern_menu: modern_registered(),
        taskmgr: taskmgr_hook_is_ours(),
        always_admin: admin_task_exists(),
    }
}

/// Defaults: a fresh install gets everything except the Task Manager replacement; an update
/// keeps what the user has now.
pub fn default_options(e: &Existing) -> Options {
    if e.installed {
        Options {
            startup: e.startup,
            companion: e.companion,
            desktop_shortcut: e.desktop_shortcut,
            desktop_menu: e.desktop_menu,
            locks: e.locks,
            modern_menu: modern_available() && (e.modern_menu || e.desktop_menu),
            taskmgr: e.taskmgr,
            always_admin: e.always_admin,
        }
    } else {
        Options {
            startup: true,
            companion: true,
            desktop_shortcut: true,
            desktop_menu: true,
            locks: true,
            modern_menu: modern_available(),
            taskmgr: e.taskmgr,
            always_admin: true,
        }
    }
}

pub enum Progress {
    Step(String, f32),
    /// Something optional didn't work (shown on the Done page).
    Warning(String),
    Done { exe: PathBuf },
    Failed(String),
}

/// The whole install. `hwnd` = Setup's window, so the UAC prompt opens in front of it.
pub fn run(opts: Options, existing: Existing, hwnd: isize, tx: Sender<Progress>) {
    let step = |t: &str, f: f32| {
        let _ = tx.send(Progress::Step(t.to_string(), f));
    };
    let warn = |w: String| {
        let _ = tx.send(Progress::Warning(w));
    };
    let dir = install_dir();
    let exe = dir.join(payload::EXE_NAME);

    step("Closing RustTM…", 0.05);
    let stuck = crate::procs::close_running(&dir);

    step("Copying files…", 0.15);
    if let Err(e) = copy_files(&dir, stuck > 0) {
        let _ = tx.send(Progress::Failed(e));
        return;
    }

    step("Adding RustTM to Installed apps…", 0.40);
    if let Err(e) = write_uninstall_entry(&dir) {
        warn(format!("Couldn't add RustTM to Settings → Apps ({e}). Uninstall: run rusttm.exe --uninstall."));
    }

    // Admin part (one UAC prompt): trust the menu package's certificate, Task Manager replacement.
    let want_modern = opts.modern_menu && modern_available();
    let mut cert_ok = want_modern && run_setup(&exe, "cert-trusted=1").map(|(f, _)| f.is_empty()).unwrap_or(false);
    let mut admin_jobs: Vec<&str> = Vec::new();
    if want_modern && !cert_ok {
        admin_jobs.push("trust-cert");
    }
    if opts.taskmgr {
        admin_jobs.push("taskmgr"); // also updates the copy in Program Files
    } else if existing.taskmgr {
        admin_jobs.push("taskmgr-off");
    }
    if opts.always_admin {
        admin_jobs.push("admin-task"); // (re)created for this install's rusttm.exe
    } else if existing.always_admin {
        admin_jobs.push("admin-task-off");
    }
    // An open window that runs as administrator (from Program Files) would go on showing the
    // old version.
    if !admin_jobs.is_empty() {
        // Only makes the island and dock appear sooner: not worth a permission prompt of its own.
        if opts.companion {
            admin_jobs.push("sign-in-task");
        }
        admin_jobs.insert(0, "close-app");
    }
    let mut admin_ok = false;
    if !admin_jobs.is_empty() {
        step("Waiting for administrator permission…", 0.50);
        match run_elevated(&exe, &format!("--setup-admin {}", admin_jobs.join(",")), hwnd) {
            Ok(code) => {
                admin_ok = opts.always_admin && code & 16 == 0;
                if opts.always_admin && !admin_ok {
                    warn("Couldn't set RustTM to always open as administrator. Try again in RustTM → Settings.".into());
                }
                if code & 128 != 0 {
                    warn("Couldn't add the sign-in task, so the island and dock appear a little later after you sign in.".into());
                }
                if code & 32 != 0 {
                    warn("Couldn't remove the “RustTM (Administrator)” task. Delete it in Task Scheduler → RustTM.".into());
                }
                if admin_jobs.contains(&"trust-cert") {
                    cert_ok = code & 1 == 0;
                    if !cert_ok {
                        warn("Couldn't trust RustTM's certificate, so the Windows 11 menu entry was skipped.".into());
                    }
                }
                if code & 4 != 0 {
                    warn(
                        "Task Manager replacement didn't work (another program may already replace Task Manager). \
                         Try again in RustTM → Settings."
                            .into(),
                    );
                }
                if code & 8 != 0 {
                    warn("Couldn't restore Windows Task Manager. Turn it off in RustTM → Settings.".into());
                }
            }
            Err(e) => {
                cert_ok = false;
                if want_modern {
                    warn(format!(
                        "Windows 11 menu skipped: {e} RustTM is still under “Show more options”; you can turn it on \
                         later in RustTM → Tools."
                    ));
                }
                if opts.taskmgr {
                    warn(format!("Task Manager replacement skipped: {e}"));
                }
                if opts.always_admin {
                    warn(format!("“Always open as administrator” skipped: {e} You can turn it on in RustTM → Settings."));
                }
            }
        }
    }

    step("Setting up shortcuts and menus…", 0.65);
    let b = |v: bool| if v { "1" } else { "0" };
    let mut keys = vec![
        format!("companion={}", b(opts.companion)),
        format!("startup={}", b(opts.startup)),
        format!("always-admin={}", b(admin_ok)),
        "start-menu=1".to_string(),
        format!("desktop-shortcut={}", b(opts.desktop_shortcut)),
        format!("desktop-menu={}", b(opts.desktop_menu)),
        format!("locks={}", b(opts.locks)),
        "jump-list=1".to_string(),
    ];
    if want_modern && cert_ok {
        step("Adding RustTM to the Windows 11 right-click menu…", 0.75);
        keys.push("modern-menu=1".into());
    } else if !opts.modern_menu && payload::has_modern_menu() {
        keys.push("modern-menu=0".into());
    }
    match run_setup(&exe, &keys.join(",")) {
        Ok((fails, _)) => {
            for (key, why) in fails {
                warn(format!("{}: {why}", friendly(&key)));
            }
        }
        Err(e) => warn(format!("Couldn't finish the Windows integration: {e}")),
    }

    if opts.companion {
        step("Starting the Dynamic Island…", 0.95);
        let _ = std::process::Command::new(&exe).arg("--background").current_dir(&dir).spawn();
    }
    let _ = tx.send(Progress::Done { exe });
}

fn friendly(key: &str) -> &str {
    match key {
        "companion" => "Dynamic Island",
        "startup" => "Start with Windows",
        "start-menu" => "Start menu shortcut",
        "desktop-shortcut" => "Desktop shortcut",
        "desktop-menu" => "Desktop right-click menu",
        "locks" => "“What's locking this?”",
        "modern-menu" => "Windows 11 right-click menu",
        "jump-list" => "Taskbar jump list",
        other => other,
    }
}

/// Write the payload into `dir`. A file that is in use (RustTM still running elevated, the
/// menu DLL loaded by Windows) is renamed aside first — Windows allows renaming those.
fn copy_files(dir: &Path, expect_locked: bool) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
    // Leftovers from earlier updates.
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            if n.contains(".old-") || n.ends_with(".new") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    for (name, packed) in payload::files() {
        let bytes = payload::unpack(packed)?;
        let dst = dir.join(name);
        let tmp = dir.join(format!("{name}.new"));
        std::fs::write(&tmp, &bytes).map_err(|e| format!("Can't write {}: {e}", tmp.display()))?;
        if std::fs::rename(&tmp, &dst).is_ok() {
            continue;
        }
        let aside = dir.join(format!("{name}.old-{stamp}"));
        if let Err(e) = std::fs::rename(&dst, &aside) {
            let _ = std::fs::remove_file(&tmp);
            return Err(if expect_locked {
                format!("{name} is in use by a RustTM running as administrator. Close it and try again. ({e})")
            } else {
                format!("Can't replace {name}: {e}")
            });
        }
        std::fs::rename(&tmp, &dst).map_err(|e| {
            let _ = std::fs::rename(&aside, &dst);
            format!("Can't replace {name}: {e}")
        })?;
    }
    Ok(())
}

fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

/// Settings → Apps → Installed apps entry (per user).
fn write_uninstall_entry(dir: &Path) -> Result<(), String> {
    let exe = dir.join(payload::EXE_NAME);
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(UNINSTALL_KEY).map_err(|e| e.to_string())?;
    let set = |name: &str, v: &str| k.set_value(name, &v.to_string()).map_err(|e| e.to_string());
    set("DisplayName", "RustTM")?;
    set("DisplayVersion", VERSION)?;
    set("Publisher", "RustTM")?;
    set("Comments", "Fast task manager for Windows")?;
    set("DisplayIcon", &format!("{},0", exe.display()))?;
    set("InstallLocation", &dir.display().to_string())?;
    set("UninstallString", &format!("\"{}\" --uninstall", exe.display()))?;
    set("QuietUninstallString", &format!("\"{}\" --uninstall --quiet", exe.display()))?;
    let kb = (dir_size(dir) / 1024).min(u32::MAX as u64) as u32;
    k.set_value("EstimatedSize", &kb).map_err(|e| e.to_string())?;
    k.set_value("NoModify", &1u32).map_err(|e| e.to_string())?;
    k.set_value("NoRepair", &1u32).map_err(|e| e.to_string())?;
    Ok(())
}

/// Run `rusttm.exe --setup <keys>` and collect its `fail <key> <reason>` lines.
fn run_setup(exe: &Path, keys: &str) -> Result<(Vec<(String, String)>, i32), String> {
    let out = std::process::Command::new(exe)
        .args(["--setup", keys])
        .current_dir(exe.parent().unwrap_or(Path::new(".")))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("couldn't start RustTM ({e})"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let fails = text
        .lines()
        .filter_map(|l| l.strip_prefix("fail "))
        .map(|l| match l.split_once(' ') {
            Some((k, why)) => (k.to_string(), why.trim().to_string()),
            None => (l.to_string(), String::new()),
        })
        .collect();
    Ok((fails, out.status.code().unwrap_or(-1)))
}

/// Start `exe args` elevated (UAC prompt in front of Setup's window) and wait for its exit code.
fn run_elevated(exe: &Path, args: &str, hwnd: isize) -> Result<i32, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HWND, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let file = wide(exe.as_os_str());
    let params = wide(std::ffi::OsStr::new(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        hwnd: HWND(hwnd as *mut std::ffi::c_void),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
        return Err(if e.code() == ERROR_CANCELLED.to_hresult() {
            "administrator permission wasn't given.".to_string()
        } else {
            format!("the administrator step didn't start ({}).", e.message())
        });
    }
    if info.hProcess.is_invalid() {
        return Err("the administrator step didn't start.".into());
    }
    unsafe {
        let waited = WaitForSingleObject(info.hProcess, Duration::from_secs(180).as_millis() as u32);
        let mut code = 1u32;
        let ok = GetExitCodeProcess(info.hProcess, &mut code).is_ok();
        let _ = CloseHandle(info.hProcess);
        if waited != WAIT_OBJECT_0 || !ok {
            return Err("the administrator step didn't finish in time.".into());
        }
        Ok(code as i32)
    }
}
