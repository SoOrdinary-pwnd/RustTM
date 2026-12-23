//! Startup apps: registry Run keys, Startup folders and (non-Microsoft)
//! scheduled tasks that run at logon.
//!
//! Registry / folder items are enabled/disabled exactly the way Task Manager
//! does it, so both tools agree: a REG_BINARY value under
//! `HKxx\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\{Run|Run32|StartupFolder}`
//! whose first byte is 0x02 (enabled) or 0x03 (disabled) followed by the
//! FILETIME of when it was disabled. Scheduled tasks use `schtasks /change`.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use winreg::RegKey;
use winreg::RegValue;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, RegType};

use super::fileinfo;
use super::winutil::CREATE_NO_WINDOW;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    User,
    Machine,
}

#[derive(Clone, Debug)]
pub enum Source {
    Registry {
        hive: Hive,
        wow64: bool,
    },
    Folder {
        hive: Hive,
        path: PathBuf,
    },
    /// Task Scheduler task with a logon trigger; `path` like `\Vendor\Task`.
    Task {
        path: String,
    },
}

#[derive(Clone, Debug)]
pub struct StartupItem {
    /// Registry value name / shortcut file name (no .lnk) / task name.
    pub name: String,
    pub command: String,
    /// Full location: registry key, folder path or task path.
    pub location: String,
    pub enabled: bool,
    pub source: Source,
    /// Friendly name (FileDescription), falls back to `name`.
    pub display: String,
    /// CompanyName from the version resource.
    pub publisher: String,
    /// Resolved executable (shortcut target, command's exe…).
    pub target: Option<PathBuf>,
}

impl StartupItem {
    /// Stable identity for selection / updates.
    pub fn key(&self) -> String {
        format!("{}|{}", self.location, self.name)
    }

    /// Short "Startup type" text like Task Manager's optional column.
    pub fn kind_label(&self) -> &'static str {
        match &self.source {
            Source::Registry { hive: Hive::User, .. } => "Registry (user)",
            Source::Registry { hive: Hive::Machine, .. } => "Registry (all users)",
            Source::Folder { hive: Hive::User, .. } => "Startup folder (user)",
            Source::Folder { hive: Hive::Machine, .. } => "Startup folder (all users)",
            Source::Task { .. } => "Scheduled task",
        }
    }

    /// A machine-wide (all users) registry / folder entry: changing it needs
    /// administrator rights. (Scheduled tasks may or may not; we just try.)
    pub fn machine_wide(&self) -> bool {
        matches!(self.source, Source::Registry { hive: Hive::Machine, .. } | Source::Folder { hive: Hive::Machine, .. })
    }

    /// Best file to show in Explorer / Properties: the target exe if it exists,
    /// else the shortcut itself.
    pub fn file_path(&self) -> Option<PathBuf> {
        if let Some(t) = &self.target
            && t.exists()
        {
            return Some(t.clone());
        }
        match &self.source {
            Source::Folder { path, .. } => Some(path.clone()),
            _ => None,
        }
    }

    /// True if the executable this entry starts can't be found.
    pub fn missing(&self) -> bool {
        matches!(&self.target, Some(t) if t.is_absolute() && !t.exists())
    }
}

fn root(h: Hive) -> RegKey {
    RegKey::predef(match h {
        Hive::User => HKEY_CURRENT_USER,
        Hive::Machine => HKEY_LOCAL_MACHINE,
    })
}

fn approved_sub(src: &Source) -> &'static str {
    match src {
        Source::Registry { wow64: false, .. } => "Run",
        Source::Registry { wow64: true, .. } => "Run32",
        Source::Folder { .. } | Source::Task { .. } => "StartupFolder",
    }
}

fn hive_of(src: &Source) -> Hive {
    match src {
        Source::Registry { hive, .. } | Source::Folder { hive, .. } => *hive,
        Source::Task { .. } => Hive::Machine,
    }
}

fn is_enabled(src: &Source, name: &str) -> bool {
    let key = format!(r"{APPROVED}\{}", approved_sub(src));
    match root(hive_of(src)).open_subkey(&key).and_then(|k| k.get_raw_value(name)) {
        // Even first byte (0x02 / 0x06) = enabled, odd (0x03 / 0x07) = disabled.
        Ok(v) => v.bytes.first().map(|b| b % 2 == 0).unwrap_or(true),
        Err(_) => true,
    }
}

fn hive_prefix(h: Hive) -> &'static str {
    match h {
        Hive::User => "HKCU",
        Hive::Machine => "HKLM",
    }
}

/// Registry + Startup folder entries (fast, no file access beyond the folders).
pub fn list() -> Vec<StartupItem> {
    let mut out = Vec::new();
    for (hive, path, wow64) in [(Hive::User, RUN, false), (Hive::Machine, RUN, false), (Hive::Machine, RUN32, true)] {
        let Ok(k) = root(hive).open_subkey_with_flags(path, KEY_READ) else { continue };
        for (name, _) in k.enum_values().flatten() {
            if name.is_empty() {
                continue; // "(Default)"
            }
            let command: String = k.get_value(&name).unwrap_or_default();
            let source = Source::Registry { hive, wow64 };
            let enabled = is_enabled(&source, &name);
            out.push(StartupItem {
                display: name.clone(),
                name,
                command,
                location: format!(r"{}\{path}", hive_prefix(hive)),
                enabled,
                source,
                publisher: String::new(),
                target: None,
            });
        }
    }
    let folders = [
        (
            Hive::User,
            std::env::var("APPDATA")
                .ok()
                .map(|a| PathBuf::from(a).join(r"Microsoft\Windows\Start Menu\Programs\Startup")),
        ),
        (
            Hive::Machine,
            std::env::var("ProgramData")
                .ok()
                .map(|a| PathBuf::from(a).join(r"Microsoft\Windows\Start Menu\Programs\StartUp")),
        ),
    ];
    for (hive, dir) in folders {
        let Some(dir) = dir else { continue };
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let file = e.file_name().to_string_lossy().to_string();
            if file.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            let source = Source::Folder { hive, path: e.path() };
            let enabled = is_enabled(&source, &file);
            let name = match file.rsplit_once('.') {
                Some((stem, ext)) if ext.eq_ignore_ascii_case("lnk") => stem.to_string(),
                _ => file.clone(),
            };
            out.push(StartupItem {
                display: name.clone(),
                name,
                command: e.path().display().to_string(),
                location: dir.display().to_string(),
                enabled,
                source,
                publisher: String::new(),
                target: None,
            });
        }
    }
    out
}

/// Resolves the executable and reads its version info (friendly name, publisher).
/// Needs COM on the calling thread for shortcuts (hold a `fileinfo::ComGuard`).
pub fn enrich(item: &mut StartupItem) {
    let target = match &item.source {
        Source::Folder { path, .. } => {
            let is_lnk = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
            if is_lnk {
                match fileinfo::resolve_shortcut(path) {
                    Some((t, args)) => {
                        item.command = if args.is_empty() {
                            format!("\"{}\"", t.display())
                        } else {
                            format!("\"{}\" {args}", t.display())
                        };
                        Some(t)
                    }
                    None => None,
                }
            } else {
                Some(path.clone())
            }
        }
        Source::Registry { .. } | Source::Task { .. } => fileinfo::exe_from_command(&item.command),
    };
    if let Some(t) = &target
        && t.is_file()
    {
        let vi = fileinfo::version_info(t);
        if let Some(d) = vi.description {
            item.display = d;
        }
        if let Some(c) = vi.company {
            item.publisher = c;
        }
    }
    item.target = target;
}

pub fn set_enabled(item: &StartupItem, enabled: bool) -> Result<(), String> {
    if let Source::Task { path } = &item.source {
        return set_task_enabled(path, enabled);
    }
    let key = format!(r"{APPROVED}\{}", approved_sub(&item.source));
    let value_name = match &item.source {
        Source::Folder { path, .. } => path.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default(),
        _ => item.name.clone(),
    };
    let r = root(hive_of(&item.source));
    let (_, _) = r.create_subkey(&key).map_err(map_err)?;
    let k = r.open_subkey_with_flags(&key, KEY_WRITE).map_err(map_err)?;
    let mut bytes = vec![0u8; 12];
    if enabled {
        bytes[0] = 0x02;
    } else {
        bytes[0] = 0x03;
        // FILETIME of when it was disabled (100ns since 1601).
        let ft = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64 / 100 + 116_444_736_000_000_000)
            .unwrap_or(0);
        bytes[4..12].copy_from_slice(&ft.to_le_bytes());
    }
    k.set_raw_value(&value_name, &RegValue { bytes: bytes.into(), vtype: RegType::REG_BINARY }).map_err(map_err)
}

fn map_err(e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        "Access denied. Restart RustTM as administrator (Settings → System → Restart as administrator) to change startup items for all users.".into()
    } else {
        e.to_string()
    }
}

/// Task Manager's "Last BIOS time" in seconds (firmware POST time).
pub fn last_bios_time() -> Option<f32> {
    let ms: u32 = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Control\Session Manager\Power")
        .and_then(|k| k.get_value("FwPOSTTime"))
        .ok()?;
    (ms > 0).then_some(ms as f32 / 1000.0)
}

// ---------- scheduled tasks ----------

fn decode_output(bytes: &[u8]) -> String {
    let zeros_at_odd = bytes.iter().skip(1).step_by(2).take(400).filter(|&&b| b == 0).count();
    let sample = bytes.len().min(800) / 2;
    if bytes.len() >= 2 && (bytes.starts_with(&[0xFF, 0xFE]) || (sample > 0 && zeros_at_odd * 2 > sample)) {
        let start = if bytes.starts_with(&[0xFF, 0xFE]) { 2 } else { 0 };
        let u: Vec<u16> = bytes[start..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&u)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .trim()
        .to_string()
}

fn tag<'a>(body: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let s = body.find(&open)? + open.len();
    let e = body[s..].find(&close)? + s;
    Some(&body[s..e])
}

/// Non-Microsoft scheduled tasks with a logon trigger and an Exec action.
/// Runs `schtasks` hidden; takes ~1 s.
pub fn logon_tasks() -> Vec<StartupItem> {
    let Ok(out) =
        Command::new("schtasks.exe").args(["/query", "/xml", "ONE"]).creation_flags(CREATE_NO_WINDOW).output()
    else {
        return Vec::new();
    };
    let text = decode_output(&out.stdout);
    let mut items = Vec::new();
    for chunk in text.split("<!-- ").skip(1) {
        let Some((path, body)) = chunk.split_once(" -->") else { continue };
        let path = path.trim().to_string();
        // RustTM's own task does what its "RustTM Background" entry says: one switch is enough.
        if path.is_empty() || path.to_ascii_lowercase().starts_with(r"\microsoft\") || path == super::signin_task::TASK_NAME {
            continue;
        }
        let body = body.split("</Task>").next().unwrap_or(body);
        if !body.contains("<LogonTrigger") {
            continue;
        }
        let Some(exec) = tag(body, "Exec") else { continue };
        let Some(cmd) = tag(exec, "Command").map(xml_unescape) else { continue };
        let args = tag(exec, "Arguments").map(xml_unescape).unwrap_or_default();
        let enabled = tag(body, "Settings")
            .and_then(|s| tag(s, "Enabled"))
            .map(|v| !v.trim().eq_ignore_ascii_case("false"))
            .unwrap_or(true);
        let cmd_q = if cmd.starts_with('"') || !cmd.contains(' ') { cmd.clone() } else { format!("\"{cmd}\"") };
        let command = if args.is_empty() { cmd_q } else { format!("{cmd_q} {args}") };
        let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
        let author = tag(body, "Author").map(xml_unescape).unwrap_or_default();
        items.push(StartupItem {
            display: name.clone(),
            name,
            command,
            location: format!("Task Scheduler: {path}"),
            enabled,
            source: Source::Task { path },
            // Replaced by the exe's CompanyName in `enrich` when available.
            publisher: if author.starts_with('$') || author.contains('\\') { String::new() } else { author },
            target: None,
        });
    }
    items
}

fn set_task_enabled(path: &str, enabled: bool) -> Result<(), String> {
    let out = Command::new("schtasks.exe")
        .args(["/change", "/tn", path, if enabled { "/enable" } else { "/disable" }])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(());
    }
    let err = decode_output(&out.stderr).trim().to_string();
    if err.to_lowercase().contains("access is denied") || err.is_empty() {
        Err("Access denied. Restart RustTM as administrator to change this scheduled task.".into())
    } else {
        Err(err.trim_start_matches("ERROR:").trim().to_string())
    }
}
