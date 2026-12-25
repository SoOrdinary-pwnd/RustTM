//! "Always run as administrator" without a UAC prompt every time.
//!
//! Windows only skips the prompt for programs started by the Task Scheduler with "Run with
//! highest privileges". Turning the option on (once, with administrator permission) creates
//! the task `\RustTM\RustTM (Administrator)`, which starts `rusttm.exe --from-admin-task`.
//! From then on every ordinary launch (Start menu, desktop, sign-in, island, jump list) that
//! finds `always_admin` set asks the Task Scheduler to start that task and steps aside. The
//! arguments of the launch (e.g. `--minimized`, `--page settings`) travel in a small file,
//! because a task can't be given arguments when it is started.
//!
//! Security: an elevated task that needs no prompt must only ever run a file that normal
//! programs can't replace, or any program could swap it and get administrator rights for
//! free. So the task runs the copy in `C:\Program Files\RustTM` (writable by administrators
//! only, the same copy the Task Manager replacement uses), refreshed each time the task is
//! created. And only a few harmless arguments are taken from the (user-writable) hand-off
//! file: `--minimized`, `--elevated`, `--page <name>`, `--locks <path>`, `--flush-dns` and
//! `--fps` (counts the frames of the game in front, see `fps.rs`).
//!
//! If anything fails (task deleted, Task Scheduler off) RustTM simply opens normally.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const TASK_NAME: &str = r"\RustTM\RustTM (Administrator)";
/// Argument the task starts RustTM with.
pub const FROM_TASK_FLAG: &str = "--from-admin-task";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Arguments file older than this is ignored (a launch that never got picked up).
const ARGS_MAX_AGE: Duration = Duration::from_secs(30);

fn schtasks() -> Command {
    let windir = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let mut c = Command::new(windir.join(r"System32\schtasks.exe"));
    c.creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    c
}

fn run(c: &mut Command) -> Result<(), String> {
    let out = c.output().map_err(|e| format!("Couldn't start schtasks: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if msg.is_empty() { format!("schtasks failed ({})", out.status) } else { msg })
    }
}

/// Is the task there? (Anyone can query it.)
pub fn exists() -> bool {
    task_exists(TASK_NAME)
}

pub(super) fn task_exists(name: &str) -> bool {
    run(schtasks().args(["/query", "/tn", name])).is_ok()
}

pub(super) fn delete_task(name: &str) -> Result<(), String> {
    run(schtasks().args(["/delete", "/tn", name, "/f"]))
}

/// The signed-in user as the Task Scheduler wants it.
pub(super) fn user() -> Result<String, String> {
    match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
        (Ok(d), Ok(u)) if !d.is_empty() => Ok(format!("{d}\\{u}")),
        (_, Ok(u)) => Ok(u),
        _ => Err("Couldn't tell which user is signed in.".into()),
    }
}

/// Create the task, or replace the one with that name.
pub(super) fn register(name: &str, xml: &str) -> Result<(), String> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    // schtasks wants the XML as UTF-16 with a byte-order mark.
    let path = std::env::temp_dir().join(format!("RustTM-task-{}-{}.xml", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    let r = run(schtasks().args(["/create", "/tn", name, "/f", "/xml"]).arg(&path));
    let _ = std::fs::remove_file(&path);
    r
}

pub(super) fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Create (or update) the task. Needs administrator rights. Copies this exe to Program Files
/// first and points the task there.
pub fn create() -> Result<(), String> {
    super::taskmgr_hook::copy_self()?;
    let exe = super::taskmgr_hook::installed_exe();
    let dir = exe.parent().map(|d| d.display().to_string()).unwrap_or_default();
    let user = user()?;
    // No trigger: it only runs when RustTM asks for it. Interactive token = the signed-in
    // user's own desktop, elevated ("HighestAvailable"), no password stored.
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Starts RustTM with administrator rights without asking every time. Created by RustTM (Settings → System); removed when you turn that off or uninstall RustTM.</Description>
  </RegistrationInfo>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>5</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>"{exe}"</Command>
      <Arguments>{flag}</Arguments>
      <WorkingDirectory>{dir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        user = xml_escape(&user),
        exe = xml_escape(&exe.display().to_string()),
        flag = FROM_TASK_FLAG,
        dir = xml_escape(&dir),
    );
    register(TASK_NAME, &xml)
}

/// Remove the task. Needs administrator rights. Fine if it isn't there.
pub fn delete() -> Result<(), String> {
    if exists() {
        delete_task(TASK_NAME)?;
    }
    // The Program Files copy stays while the Task Manager replacement uses it.
    if super::taskmgr_hook::hook() == super::taskmgr_hook::Hook::NotSet {
        let _ = std::fs::remove_file(super::taskmgr_hook::installed_exe());
        let _ = std::fs::remove_dir(super::taskmgr_hook::install_dir());
    }
    Ok(())
}

/// Keep only the arguments an ordinary launch may hand to the elevated copy.
fn allowed_args(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = raw.into_iter();
    while let Some(a) = it.next() {
        let lower = a.to_ascii_lowercase();
        match lower.as_str() {
            "--minimized" | "--elevated" | super::dns::FLUSH_FLAG | super::fps::FLAG => out.push(a),
            "--page" => {
                if let Some(p) = it.next()
                    && super::launch_args::PAGES.contains(&p.to_ascii_lowercase().as_str())
                {
                    out.push(a);
                    out.push(p);
                }
            }
            l if l == super::launch_args::LOCKS_FLAG.to_ascii_lowercase() => {
                // Only shows which programs lock a file (read-only).
                if let Some(p) = it.next() {
                    out.push(a);
                    out.push(p);
                }
            }
            _ => {}
        }
    }
    out
}

fn args_file() -> Option<PathBuf> {
    crate::settings::dir().map(|d| d.join("admin-launch.args"))
}

/// Ask the Task Scheduler to start RustTM elevated with these arguments. True if it did.
pub fn launch(args: &[String]) -> bool {
    // Let the elevated window come to the front (we were just clicked).
    crate::companion::launch::allow_foreground();
    launch_quietly(args)
}

/// The same for a job without a window.
pub fn launch_quietly(args: &[String]) -> bool {
    if let Some(p) = args_file() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if std::fs::write(&p, args.join("\n")).is_err() {
            return false;
        }
    }
    let ok = run(schtasks().args(["/run", "/tn", TASK_NAME])).is_ok();
    if !ok && let Some(p) = args_file() {
        let _ = std::fs::remove_file(p);
    }
    ok
}

/// In the process the task started: the arguments of the launch that asked for it.
pub fn take_args() -> Vec<String> {
    let Some(p) = args_file() else { return Vec::new() };
    let fresh = std::fs::metadata(&p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < ARGS_MAX_AGE);
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    let _ = std::fs::remove_file(&p);
    if !fresh {
        return Vec::new();
    }
    allowed_args(text.lines().map(str::to_string).filter(|a| !a.is_empty()).collect())
}

/// Called from main() before anything else that opens a window.
///
/// * Started by the task: re-run this exe with the original arguments (it inherits the
///   elevation, no prompt) and exit, so every argument is handled by the usual code.
/// * Ordinary launch with "always run as administrator" on: hand over to the task and exit.
///
/// Returns Some(exit code) when this process should end now.
pub fn handle_launch(always_admin: bool) -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a.eq_ignore_ascii_case(FROM_TASK_FLAG)) {
        let exe = std::env::current_exe().ok()?;
        let original = take_args();
        return Some(if Command::new(exe).args(&original).spawn().is_ok() { 0 } else { 1 });
    }
    if !always_admin || super::winutil::is_admin() {
        return None;
    }
    // A RustTM window already open: let the normal single-instance code focus it.
    if super::instance::running() {
        return None;
    }
    launch(&args).then_some(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_harmless_args_pass() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(allowed_args(v(&["--minimized", "--setup-admin", "taskmgr"])), v(&["--minimized"]));
        assert_eq!(allowed_args(v(&["--page", "settings", "--page", "evil"])), v(&["--page", "settings"]));
        assert_eq!(allowed_args(v(&["--fps", "--setup"])), v(&["--fps"]));
        assert_eq!(allowed_args(v(&["--uninstall", "--quiet"])), Vec::<String>::new());
        assert_eq!(allowed_args(v(&["--flush-dns", "--clean-temp", "windows"])), v(&["--flush-dns"]));
    }

    #[test]
    fn escapes_xml() {
        assert_eq!(xml_escape(r#"C:\A&B\<x>"q""#), r"C:\A&amp;B\&lt;x&gt;&quot;q&quot;");
    }
}
