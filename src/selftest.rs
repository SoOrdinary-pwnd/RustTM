//! The real thing, on the real Windows: every action of the app that can be undone, tried on
//! dummies made for it. Opens windows for a moment, so it only runs when asked:
//! `cargo test --bin rusttm selftest -- --ignored --test-threads=1`

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::sys::*;

fn dummy() -> Child {
    let sys = std::env::var("SystemRoot").unwrap();
    Command::new(format!(r"{sys}\System32\ping.exe")).args(["-n", "120", "127.0.0.1"]).creation_flags(winutil::CREATE_NO_WINDOW).stdout(std::process::Stdio::null()).spawn().unwrap()
}

/// Titles of the open Explorer windows.
fn explorers() -> Vec<(isize, String)> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowTextW, IsWindowVisible};
    unsafe extern "system" fn cb(w: HWND, lp: LPARAM) -> windows::core::BOOL {
        unsafe {
            let v = &mut *(lp.0 as *mut Vec<(isize, String)>);
            let mut b = [0u16; 260];
            let n = GetClassNameW(w, &mut b).max(0) as usize;
            if String::from_utf16_lossy(&b[..n]) == "CabinetWClass" && IsWindowVisible(w).as_bool() {
                let n = GetWindowTextW(w, &mut b).max(0) as usize;
                v.push((w.0 as isize, String::from_utf16_lossy(&b[..n])));
            }
        }
        windows::core::BOOL(1)
    }
    let mut v = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn close(w: isize) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    unsafe {
        let _ = PostMessageW(Some(HWND(w as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// What a new Explorer window shows after `open`.
fn opened(open: impl FnOnce()) -> Option<String> {
    let before: Vec<isize> = explorers().into_iter().map(|e| e.0).collect();
    open();
    let t = Instant::now();
    let mut last = None;
    while t.elapsed() < Duration::from_secs(8) {
        std::thread::sleep(Duration::from_millis(250));
        if let Some((w, title)) = explorers().into_iter().find(|e| !before.contains(&e.0)) {
            // The title comes a moment after the window.
            if last.as_ref() == Some(&title) && !title.is_empty() {
                close(w);
                return Some(title);
            }
            last = Some(title);
        }
    }
    None
}

#[test]
#[ignore]
fn file_locations_open_the_right_folder() {
    let pf = std::env::var("ProgramFiles").unwrap();
    let win = std::env::var("SystemRoot").unwrap();
    let odd = std::env::temp_dir().join("RustTM self, test & more");
    std::fs::create_dir_all(&odd).unwrap();
    std::fs::write(odd.join("a file (1).txt"), "x").unwrap();
    for (f, folder) in [
        (PathBuf::from(format!(r"{pf}\Internet Explorer\iexplore.exe")), "Internet Explorer"),
        (PathBuf::from(format!(r"{win}\System32\notepad.exe")), "System32"),
        (odd.join("a file (1).txt"), "RustTM self, test & more"),
        // Gone meanwhile: its folder.
        (odd.join("deleted.exe"), "RustTM self, test & more"),
    ] {
        let t = opened(|| winutil::open_file_location(&f)).unwrap_or_default();
        assert!(t.starts_with(folder), "{} opened {t:?}", f.display());
        println!("ok: {} -> {t}", f.display());
    }
    // The last window is still closing: Windows would only bring that one up.
    std::thread::sleep(Duration::from_secs(2));
    let t = opened(|| winutil::open_target(&odd.display().to_string())).unwrap_or_default();
    assert!(t.starts_with("RustTM self, test & more"), "{t}");
    let _ = std::fs::remove_dir_all(&odd);
}

#[test]
#[ignore]
fn process_actions() {
    use proc_ops::*;
    let mut c = dummy();
    let pid = c.id();
    for p in [Priority::Idle, Priority::BelowNormal, Priority::AboveNormal, Priority::High, Priority::Normal] {
        set_priority(pid, p).unwrap();
        assert_eq!(get_priority(pid), Some(p));
    }
    set_efficiency(pid, true).unwrap();
    assert_eq!((get_efficiency(pid), get_priority(pid)), (Some(true), Some(Priority::Idle)));
    set_efficiency(pid, false).unwrap();
    assert_eq!((get_efficiency(pid), get_priority(pid)), (Some(false), Some(Priority::Normal)));
    let (all, system) = get_affinity(pid).unwrap();
    assert_eq!(all, system);
    set_affinity(pid, 1).unwrap();
    assert_eq!(get_affinity(pid).unwrap().0, 1);
    set_affinity(pid, all).unwrap();
    assert!(set_affinity(pid, 0).is_err());
    suspend(pid).unwrap();
    resume(pid).unwrap();
    assert!(!is_protected(pid, "ping.exe") && is_protected(std::process::id(), "x") && is_protected(999, "LSASS.exe"));
    kill(pid).unwrap();
    assert!(!c.wait().unwrap().success());
    assert!(kill(pid).is_err());
}

#[test]
#[ignore]
fn locked_files_are_found() {
    let dir = std::env::temp_dir().join("RustTM lock test");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("in use.txt");
    // Another program that writes into it.
    let sys = std::env::var("SystemRoot").unwrap();
    let mut c = Command::new(format!(r"{sys}\System32\ping.exe")).args(["-n", "120", "127.0.0.1"]).creation_flags(winutil::CREATE_NO_WINDOW).stdout(std::fs::File::create(&f).unwrap()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    for t in [f.as_path(), dir.as_path()] {
        let r = locks::scan(t).unwrap();
        assert!(r.lockers.iter().any(|l| l.pid == c.id() && l.name.eq_ignore_ascii_case("ping.exe")), "{}: {:?}", t.display(), r.lockers);
    }
    assert!(proc_ops::kill(c.id()).is_ok() && locks::wait_exit(c.id(), Duration::from_secs(3)));
    let _ = c.wait();
    assert!(locks::scan(&f).unwrap().lockers.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore]
fn startup_apps_switch_off_and_on() {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_ALL_ACCESS};
    const NAME: &str = "RustTM self-test";
    let run = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Run", KEY_ALL_ACCESS).unwrap();
    run.set_value(NAME, &r#""C:\Windows\System32\cmd.exe" /c exit"#).unwrap();
    let find = || startup::list().into_iter().find(|i| i.name == NAME);
    let r = std::panic::catch_unwind(|| {
        let mut i = find().expect("listed");
        assert!(i.enabled);
        startup::enrich(&mut i);
        assert!(i.file_path().is_some_and(|p| p.ends_with("cmd.exe")), "{i:?}");
        startup::set_enabled(&i, false).unwrap();
        assert!(!find().unwrap().enabled);
        startup::set_enabled(&i, true).unwrap();
        assert!(find().unwrap().enabled);
    });
    run.delete_value(NAME).unwrap();
    if let Ok(k) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run", KEY_ALL_ACCESS) {
        let _ = k.delete_value(NAME);
    }
    assert!(find().is_none());
    r.unwrap();
    // Everything that starts by itself can be read, and most of it can be shown in its folder.
    let mut all: Vec<_> = startup::list().into_iter().chain(startup::logon_tasks()).collect();
    all.iter_mut().for_each(startup::enrich);
    all.iter().filter(|i| i.file_path().is_none_or(|p| !p.exists())).for_each(|i| println!("no file: {} {}", i.name, i.command));
    let shown = all.iter().filter(|i| i.file_path().is_some_and(|p| p.exists())).count();
    println!("startup entries: {}, with a file: {shown}", all.len());
}

#[test]
#[ignore]
fn services_can_be_read() {
    let l = services::list().unwrap();
    assert!(l.len() > 50 && l.iter().any(|s| s.state == services::SvcState::Running));
    let bad: Vec<_> = l.iter().filter(|s| services::details(&s.name).is_err()).map(|s| s.name.clone()).collect();
    println!("services: {}, without details: {bad:?}", l.len());
    assert!(bad.len() < l.len() / 10);
    assert_eq!(services::statuses().unwrap().len(), l.len());
}

#[test]
#[ignore]
fn power_plans() {
    let l = power::list();
    let now = power::current().expect("a plan is active");
    assert!(l.iter().any(|p| p.guid == now.guid));
    power::set_active(&now.guid).unwrap();
    assert_eq!(power::current().unwrap().guid, now.guid);
}

#[test]
#[ignore]
fn temp_cleanup_keeps_new_and_used_files() {
    let dir = std::env::temp_dir().join("RustTM clean test").join("Temp");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("old folder")).unwrap();
    let used = dir.join("used.txt");
    for f in [&dir.join("a.txt"), &dir.join("old folder").join("b.txt"), &used] {
        std::fs::write(f, "12345").unwrap();
    }
    assert_eq!(tempclean::measure(&dir).files, 3);
    // Everything is younger than a day: nothing goes.
    tempclean::clean(&dir, Duration::from_secs(86_400)).unwrap();
    assert_eq!(tempclean::measure(&dir).files, 3);
    use std::os::windows::fs::OpenOptionsExt;
    let open = std::fs::OpenOptions::new().read(true).share_mode(0).open(&used).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let c = tempclean::clean(&dir, Duration::ZERO).unwrap();
    println!("{}", tempclean::describe(&c));
    assert!(used.exists() && !dir.join("a.txt").exists() && !dir.join("old folder").join("b.txt").exists());
    drop(open);
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

#[test]
#[ignore]
fn programs_have_names_and_icons() {
    let _com = fileinfo::ComGuard::new();
    let explorer = Path::new(r"C:\Windows\explorer.exe");
    assert!(fileinfo::icon_rgba(explorer, true).is_some_and(|i| i.2.iter().any(|b| *b != 0)));
    assert!(exeinfo::file_description(explorer).is_some());
    assert!(fileinfo::show_properties(explorer));
    crate::companion::selftest();
}

#[test]
#[ignore]
fn settings_survive_saving() {
    let s = crate::settings::Settings::default();
    let t = toml::to_string(&s).unwrap();
    let back: crate::settings::Settings = toml::from_str(&t).unwrap();
    assert_eq!(toml::to_string(&back).unwrap(), t);
    let c = crate::companion::config::Config::default();
    let t = toml::to_string(&c).unwrap();
    assert_eq!(toml::from_str::<crate::companion::config::Config>(&t).unwrap(), c);
    // Files from an older version, and an empty one, still load.
    assert_eq!(toml::from_str::<crate::companion::config::Config>("").unwrap(), c);
}

#[test]
#[ignore]
fn dns_flush_answer() {
    dns::selftest();
}

#[test]
#[ignore]
fn graphics_memory_is_the_whole_cards() {
    use sysinfo::Gpus;
    let gpus = Gpus::new_with_refreshed_list().unwrap();
    let names: Vec<String> = gpus.iter().map(|g| g.model().unwrap_or("").to_string()).collect();
    let mut m = crate::sys::gpumem::GpuMem::new(true).unwrap();
    let (cards, pids) = m.read(&names);
    for (n, c) in names.iter().zip(&cards) {
        println!("{n}: {:?} MB in use", c.map(|c| c >> 20));
    }
    println!("{} processes, {} MB together", pids.len(), pids.values().sum::<u64>() >> 20);
    // A desktop alone needs far more than this one process, which draws nothing.
    assert!(names.is_empty() || cards.iter().flatten().any(|c| *c > 100 << 20));
    assert!(names.is_empty() || pids.len() > 3);
}
