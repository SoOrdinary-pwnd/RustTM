//! Temporary folders: measure and clean `%TEMP%` and `C:\Windows\Temp`.
//!
//! Cleaning only deletes files (and then empty folders) that are older than 24 hours — by both
//! creation and modification time, so freshly extracted installer files with old dates stay —
//! and silently skips anything in use. Reparse points (junctions, symlinks, cloud placeholders)
//! are never followed or deleted.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
/// Files newer than this are kept.
pub const MIN_AGE: Duration = Duration::from_secs(24 * 3600);
const MAX_ENTRIES: u64 = 2_000_000;
const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Which {
    /// `%TEMP%` of the signed-in user.
    User,
    /// `C:\Windows\Temp` (needs administrator).
    Windows,
}

impl Which {
    pub fn dir(self) -> PathBuf {
        match self {
            Which::User => std::env::temp_dir(),
            Which::Windows => {
                PathBuf::from(std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into())).join("Temp")
            }
        }
    }
}

/// Refuse anything that doesn't look like a temp folder (a broken %TEMP% pointing at C:\ or a
/// profile folder must never be "cleaned").
pub fn looks_like_temp(dir: &Path) -> bool {
    let name = dir
        .components()
        .next_back()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    (name == "temp" || name == "tmp") && dir.components().count() >= 3
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub bytes: u64,
    pub files: u64,
    /// Folders we couldn't list (e.g. Windows temp without admin).
    pub denied: u64,
    /// The top folder itself couldn't be read.
    pub root_denied: bool,
}

fn is_reparse(m: &std::fs::Metadata) -> bool {
    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Size and file count. Blocking.
pub fn measure(dir: &Path) -> Usage {
    let mut u = Usage::default();
    let mut stack = vec![dir.to_path_buf()];
    let mut seen = 0u64;
    while let Some(d) = stack.pop() {
        let rd = match std::fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(_) => {
                if d == dir {
                    u.root_denied = true;
                } else {
                    u.denied += 1;
                }
                continue;
            }
        };
        for e in rd.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                return u;
            }
            let Ok(m) = e.metadata() else { continue };
            if is_reparse(&m) {
                continue;
            }
            if m.is_dir() {
                stack.push(e.path());
            } else {
                u.files += 1;
                u.bytes += m.len();
            }
        }
    }
    u
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Cleaned {
    pub freed: u64,
    pub deleted: u64,
    /// Old enough but couldn't be deleted (in use / no permission).
    pub skipped: u64,
}

fn old_enough(m: &std::fs::Metadata, now: SystemTime, min_age: Duration) -> bool {
    let age = |t: std::io::Result<SystemTime>| t.ok().and_then(|t| now.duration_since(t).ok());
    match (age(m.created()), age(m.modified())) {
        (Some(c), Some(w)) => c >= min_age && w >= min_age,
        _ => false,
    }
}

fn clean_dir(dir: &Path, depth: usize, now: SystemTime, min_age: Duration, out: &mut Cleaned) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if is_reparse(&m) {
            continue;
        }
        let p = e.path();
        if m.is_dir() {
            clean_dir(&p, depth + 1, now, min_age, out);
            // Only removes it if it's empty now.
            if old_enough(&m, now, min_age) && std::fs::remove_dir(&p).is_ok() {
                out.deleted += 1;
            }
        } else if old_enough(&m, now, min_age) {
            if m.file_attributes() & FILE_ATTRIBUTE_READONLY != 0 {
                out.skipped += 1;
                continue;
            }
            match std::fs::remove_file(&p) {
                Ok(()) => {
                    out.freed += m.len();
                    out.deleted += 1;
                }
                Err(_) => out.skipped += 1,
            }
        }
    }
}

/// Delete old, unused files in `dir`. Blocking.
pub fn clean(dir: &Path, min_age: Duration) -> Result<Cleaned, String> {
    if !looks_like_temp(dir) {
        return Err(format!("{} doesn't look like a temp folder, so nothing was deleted.", dir.display()));
    }
    if std::fs::read_dir(dir).is_err() {
        return Err(format!("Can't open {}. Administrator permission may be needed.", dir.display()));
    }
    let mut out = Cleaned::default();
    clean_dir(dir, 0, SystemTime::now(), min_age, &mut out);
    Ok(out)
}

pub fn describe(c: &Cleaned) -> String {
    let mb = c.freed as f64 / 1_048_576.0;
    let freed = if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{mb:.0} MB") };
    if c.deleted == 0 {
        "Nothing old enough to delete — the temp folder is already clean.".into()
    } else if c.skipped > 0 {
        format!("Freed {freed} ({} items deleted, {} in use were kept).", c.deleted, c.skipped)
    } else {
        format!("Freed {freed} ({} items deleted).", c.deleted)
    }
}

// ---------------- elevated helper for C:\Windows\Temp ----------------

const EXIT_BAD_ARGS: i32 = -2;
const EXIT_FAILED: i32 = -1;

/// `rusttm.exe --clean-temp windows`: clean Windows temp and exit with the freed MiB.
pub fn run_cli(arg: Option<&str>) -> i32 {
    let which = match arg {
        Some(a) if a.eq_ignore_ascii_case("windows") => Which::Windows,
        Some(a) if a.eq_ignore_ascii_case("user") => Which::User,
        _ => return EXIT_BAD_ARGS,
    };
    match clean(&which.dir(), MIN_AGE) {
        Ok(c) => (c.freed / 1_048_576).min(i32::MAX as u64) as i32,
        Err(_) => EXIT_FAILED,
    }
}

/// Clean `which`, elevating through UAC for Windows temp when needed. Blocking.
pub fn request_clean(which: Which) -> Result<String, String> {
    if which == Which::User || super::winutil::is_admin() {
        return clean(&which.dir(), MIN_AGE).map(|c| describe(&c));
    }
    let args = format!("{} windows", super::launch_args::CLEAN_TEMP_FLAG);
    match super::shell_integration::run_elevated_and_wait(&args, Duration::from_secs(600))? {
        code if code >= 0 => Ok(if code == 0 {
            "Windows temp cleaned (less than 1 MB freed).".into()
        } else {
            format!("Windows temp cleaned — freed about {code} MB.")
        }),
        _ => Err("Couldn't clean Windows temp.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_guard() {
        assert!(looks_like_temp(Path::new(r"C:\Users\a\AppData\Local\Temp")));
        assert!(looks_like_temp(Path::new(r"C:\Windows\Temp")));
        assert!(!looks_like_temp(Path::new(r"C:\")));
        assert!(!looks_like_temp(Path::new(r"C:\Users\a")));
    }
}
