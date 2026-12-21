//! Crash reporting: a crash (panic or Windows exception) is written to
//! `<exe folder>\RustTM-crash.log` (or %TEMP% if that isn't writable) and shown
//! in a message box, instead of the app silently disappearing.

use std::io::Write;
use std::path::PathBuf;

use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::HSTRING;

static mut APP: &str = "RustTM";

fn log_path() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        v.push(dir.join("RustTM-crash.log"));
    }
    v.push(std::env::temp_dir().join("RustTM-crash.log"));
    v
}

fn write(report: &str) -> Option<PathBuf> {
    for p in log_path() {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "==== {} crash (unix time {now}) ====\n{report}\n", unsafe { APP });
            return Some(p);
        }
    }
    None
}

fn show(report: &str, path: Option<PathBuf>) {
    let where_ = path.map(|p| format!("\n\nSaved to:\n{}", p.display())).unwrap_or_default();
    let text = HSTRING::from(format!("{} hit an error and has to close.\n\n{report}{where_}", unsafe { APP }));
    let title = HSTRING::from(format!("{} error", unsafe { APP }));
    unsafe {
        MessageBoxW(None, &text, &title, MB_OK | MB_ICONERROR);
    }
}

/// Log `report` and tell the user (for fatal errors that are not panics).
pub fn fatal(report: &str) {
    let p = write(report);
    show(report, p);
}

unsafe extern "system" fn on_exception(info: *const EXCEPTION_POINTERS) -> i32 {
    let report = unsafe {
        info.as_ref()
            .and_then(|i| i.ExceptionRecord.as_ref())
            .map(|r| format!("Windows exception 0x{:08X} at address {:p}", r.ExceptionCode.0 as u32, r.ExceptionAddress))
            .unwrap_or_else(|| "Unknown Windows exception".into())
    };
    let p = write(&report);
    show(&report, p);
    1 // EXCEPTION_EXECUTE_HANDLER: end the process
}

/// Call first thing in main().
pub fn install(app: &'static str) {
    unsafe {
        APP = app;
    }
    std::panic::set_hook(Box::new(|info| {
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".into());
        let loc = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        let report = format!("Panic in thread '{thread}' at {loc}:\n{msg}");
        let p = write(&report);
        show(&report, p);
    }));
    unsafe {
        SetUnhandledExceptionFilter(Some(on_exception));
    }
}
