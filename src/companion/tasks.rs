//! Process list for the island's Tasks tab. Samples only while that tab is open; otherwise
//! the thread sleeps and holds no process data.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::hub::TaskRow;
use super::state::track_key;
use crate::sys::{fileinfo, proc_ops};

pub enum TaskCmd {
    /// The tab was opened (true) or closed.
    Watch(bool),
    /// End these processes: (pid, start time), and the program's name for the message.
    End(Vec<(u32, u64)>, String),
}

const EVERY: Duration = Duration::from_millis(1500);

pub fn spawn(rows: Arc<Mutex<Vec<TaskRow>>>, notify: impl Fn() + Send + 'static, note: impl Fn(String) + Send + 'static) -> Sender<TaskCmd> {
    let (tx, rx) = channel::<TaskCmd>();
    let _ = std::thread::Builder::new().name("companion-tasks".into()).spawn(move || {
        let mut sys: Option<System> = None;
        let mut names: HashMap<PathBuf, String> = HashMap::new();
        let mut wait = EVERY;
        loop {
            let cmd = if sys.is_some() { rx.recv_timeout(wait) } else { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) };
            match cmd {
                Ok(TaskCmd::Watch(true)) if sys.is_none() => {
                    let Ok(mut s) = System::new() else { continue };
                    s.refresh_cpu_usage();
                    sample(&mut s, &mut names, &rows);
                    sys = Some(s);
                    notify();
                    // CPU needs two samples: the second one comes quickly.
                    wait = Duration::from_millis(450);
                    continue;
                }
                Ok(TaskCmd::Watch(true)) => continue,
                Ok(TaskCmd::Watch(false)) => {
                    sys = None;
                    names.clear();
                    if let Ok(mut r) = rows.lock() {
                        r.clear();
                        r.shrink_to_fit();
                    }
                    continue;
                }
                Ok(TaskCmd::End(pids, name)) => {
                    note(end(&pids, &name));
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if let Some(s) = sys.as_mut() {
                sample(s, &mut names, &rows);
                notify();
            }
            wait = EVERY;
        }
    });
    tx
}

fn sample(sys: &mut System, names: &mut HashMap<PathBuf, String>, rows: &Mutex<Vec<TaskRow>>) {
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cpu().with_memory().with_exe(UpdateKind::OnlyIfNotSet),
    );
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f32;
    let mut per: HashMap<String, TaskRow> = HashMap::new();
    for (pid, p) in sys.processes() {
        let pid = pid.as_u32();
        if pid == 0 {
            continue;
        }
        let file = p.name().to_string_lossy();
        let key = file.to_lowercase();
        let row = per.entry(key.clone()).or_insert_with(|| TaskRow {
            id: track_key(&key, "", ""),
            name: file.trim_end_matches(".exe").to_string(),
            // Ending Explorer takes the taskbar away; Tools → Fix taskbar restarts it properly.
            // And this is RustTM itself: "Exit background" in its menu does it properly.
            can_end: key != "explorer.exe" && key != "rusttm.exe",
            ..Default::default()
        });
        // Programs that run as administrator only tell where they are when asked this way.
        let exe = p.exe().map(Path::to_path_buf).or_else(|| row.exe.is_empty().then(|| super::wins::exe_of(pid).map(PathBuf::from)).flatten());
        if row.exe.is_empty()
            && let Some(exe) = exe.as_deref()
        {
            row.exe = exe.display().to_string();
            if key != "svchost.exe" {
                row.name = names
                    .entry(exe.to_path_buf())
                    .or_insert_with(|| {
                        let d = fileinfo::version_info(exe).description.map(|d| d.trim().trim_end_matches(".exe").to_string());
                        d.filter(|d| !d.is_empty() && d.chars().count() < 48).unwrap_or_else(|| row.name.clone())
                    })
                    .clone();
            } else {
                row.name = "Windows services".into();
            }
        }
        row.can_end &= !proc_ops::is_protected(pid, &file) && key != "svchost.exe" && key != "dwm.exe";
        row.pids.push((pid, p.start_time()));
        row.cpu += (p.cpu_usage() / cores).clamp(0.0, 100.0);
        row.mem += p.memory();
    }
    if let Ok(mut r) = rows.lock() {
        *r = per.into_values().collect();
    }
}

fn end(pids: &[(u32, u64)], name: &str) -> String {
    let Ok(mut sys) = System::new() else { return format!("Couldn't end {name}") };
    let list: Vec<Pid> = pids.iter().map(|(p, _)| Pid::from_u32(*p)).collect();
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&list), true, ProcessRefreshKind::nothing());
    let (mut done, mut denied) = (0, 0);
    for (pid, start) in pids {
        // Same process as in the list (not another one that got its number meanwhile).
        if sys.process(Pid::from_u32(*pid)).is_none_or(|p| p.start_time() != *start) {
            continue;
        }
        match proc_ops::kill(*pid) {
            Ok(()) => done += 1,
            Err(e) if e.contains("Access denied") => denied += 1,
            Err(_) => {} // its parent already took it down
        }
    }
    if denied > 0 && done == 0 {
        format!("{name} needs administrator rights: end it in RustTM")
    } else {
        format!("Ended {name}")
    }
}
