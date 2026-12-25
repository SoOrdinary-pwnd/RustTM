//! Command-line requests (`--page`, `--locks`, `--mini`, `--island`, `--clean-temp`, `--minimized`) and the
//! inbox for requests forwarded from a second launch (jump list tasks, Explorer's
//! "What's locking this?", drag-and-drop from another instance).
//!
//! The primary instance reads `startup_requests()` once and then `take()`s whatever the
//! single-instance listener (instance.rs) posts while it runs.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

pub const PAGE_FLAG: &str = "--page";
pub const LOCKS_FLAG: &str = "--locks";
pub const MINI_FLAG: &str = "--mini";
pub const ISLAND_FLAG: &str = "--island";
pub const CLEAN_TEMP_FLAG: &str = "--clean-temp";
/// Start with the window minimized and without taking the focus (used at sign-in).
pub const MINIMIZED_FLAG: &str = "--minimized";

/// Did this launch ask for a minimized window?
pub fn start_minimized() -> bool {
    std::env::args().skip(1).any(|a| a.eq_ignore_ascii_case(MINIMIZED_FLAG))
}

/// Page names accepted by `--page`.
pub const PAGES: &[&str] = &["processes", "performance", "services", "startup", "gaming", "tools", "settings", "island", "dock"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Switch to a page (lower-case name from `PAGES`).
    Page(String),
    /// Open Tools and scan this file / folder for locks.
    Locks(PathBuf),
}

/// Turn a lower-case page name into the UI's page.
pub fn page_from_name(name: &str) -> Option<crate::ui::Page> {
    use crate::ui::Page;
    Some(match name {
        "processes" => Page::Processes,
        "performance" => Page::Performance,
        "services" => Page::Services,
        "startup" => Page::Startup,
        "gaming" => Page::Gaming,
        "tools" => Page::Tools,
        // "island" is the Dynamic Island card of the Settings page.
        "settings" | "island" | "dock" => Page::Settings,
        _ => return None,
    })
}

/// Clean up a path that came through a command line: stray quotes from a `"C:\"` style
/// argument, and a drive letter that lost its backslash.
pub fn clean_path(raw: &str) -> Option<PathBuf> {
    let mut s = raw.trim().trim_matches('"').trim().to_string();
    if s.is_empty() {
        return None;
    }
    if s.len() == 2 && s.ends_with(':') {
        s.push('\\');
    }
    Some(PathBuf::from(s))
}

fn parse(args: &[String]) -> Vec<Request> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a.eq_ignore_ascii_case(PAGE_FLAG) {
            if let Some(name) = args.get(i + 1).map(|s| s.trim().to_ascii_lowercase())
                && PAGES.contains(&name.as_str())
            {
                out.push(Request::Page(name));
            }
            i += 2;
            continue;
        }
        if a.eq_ignore_ascii_case(LOCKS_FLAG) {
            if let Some(p) = args.get(i + 1).and_then(|s| clean_path(s)) {
                out.push(Request::Locks(p));
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

fn parsed() -> &'static Vec<Request> {
    static P: OnceLock<Vec<Request>> = OnceLock::new();
    P.get_or_init(|| {
        let args: Vec<String> = std::env::args().skip(1).collect();
        parse(&args)
    })
}

/// What this launch's command line asks for.
pub fn startup_requests() -> Vec<Request> {
    parsed().clone()
}

static STARTUP_TAKEN: AtomicBool = AtomicBool::new(false);

/// The startup requests, handed out exactly once (to the UI's first frame).
pub fn take_startup() -> Vec<Request> {
    if STARTUP_TAKEN.swap(true, Ordering::AcqRel) { Vec::new() } else { startup_requests() }
}

// ---------------- forwarding between instances ----------------

/// Text form used for WM_COPYDATA: one request per line.
pub fn encode(reqs: &[Request]) -> String {
    let mut s = String::new();
    for r in reqs {
        match r {
            Request::Page(n) => s.push_str(&format!("page={n}\n")),
            Request::Locks(p) => s.push_str(&format!("locks={}\n", p.display())),
        }
    }
    s
}

/// Parse what `encode` produced. Unknown lines are ignored.
pub fn decode(s: &str) -> Vec<Request> {
    s.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            match k {
                "page" => {
                    let n = v.trim().to_ascii_lowercase();
                    PAGES.contains(&n.as_str()).then_some(Request::Page(n))
                }
                "locks" => clean_path(v).map(Request::Locks),
                _ => None,
            }
        })
        .take(8)
        .collect()
}

static INBOX: Mutex<Vec<Request>> = Mutex::new(Vec::new());
static WAKER: OnceLock<egui::Context> = OnceLock::new();

/// Let the listener wake the UI when something arrives.
pub fn set_waker(ctx: &egui::Context) {
    let _ = WAKER.set(ctx.clone());
}

/// Called by the single-instance listener thread.
pub fn post(reqs: Vec<Request>) {
    if reqs.is_empty() {
        return;
    }
    INBOX.lock().unwrap_or_else(|e| e.into_inner()).extend(reqs);
    if let Some(ctx) = WAKER.get() {
        ctx.request_repaint();
    }
}

/// Requests that arrived since the last call.
pub fn take() -> Vec<Request> {
    std::mem::take(&mut *INBOX.lock().unwrap_or_else(|e| e.into_inner()))
}

// ---------------- one-shot command-line jobs ----------------

/// Called early in `main`. Handles launches that do one job and exit without opening the
/// window: `--mini`, `--island` (forwarded to the background companion) and the elevated
/// `--clean-temp windows` helper. Returns the process exit code.
pub fn run_cli() -> Option<i32> {
    use crate::sys::companion::{self, Cmd};
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a.eq_ignore_ascii_case(MINI_FLAG)) {
        return Some(if companion::send(Cmd::ShowMini) { 0 } else { 1 });
    }
    if args.iter().any(|a| a.eq_ignore_ascii_case(ISLAND_FLAG)) {
        return Some(if companion::send(Cmd::ShowIsland) { 0 } else { 1 });
    }
    if let Some(i) = args.iter().position(|a| a.eq_ignore_ascii_case(CLEAN_TEMP_FLAG)) {
        return Some(crate::sys::tempclean::run_cli(args.get(i + 1).map(String::as_str)));
    }
    if args.iter().any(|a| a == crate::sys::dns::FLUSH_FLAG) {
        return Some(crate::sys::dns::run_cli());
    }
    if args.iter().any(|a| a == crate::sys::fps::FLAG) {
        return Some(crate::sys::fps::run_cli());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let r = vec![Request::Page("performance".into()), Request::Locks(PathBuf::from(r"C:\a b\c.txt"))];
        assert_eq!(decode(&encode(&r)), r);
    }

    #[test]
    fn parse_args() {
        let a: Vec<String> = ["--locks", "C:\"", "--page", "Tools", "--page", "nope"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse(&a), vec![Request::Locks(PathBuf::from("C:\\")), Request::Page("tools".into())]);
    }
}
