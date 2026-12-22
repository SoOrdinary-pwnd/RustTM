//! Updates from RustTM's own GitHub releases. Nothing here runs unless the user turned
//! "Update RustTM automatically" on (it is off at first) or pressed "Check now".
//!
//! Only `RustTM-Setup.exe` of the newest release of this one repository is accepted, only when
//! its SHA-256 is the one GitHub lists for it, and it is started as the normal user (it asks for
//! administrator permission itself, like when it is started by hand).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

const API: &str = "https://api.github.com/repos/SoOrdinary-pwnd/RustTM/releases/latest";
const FROM: &str = "https://github.com/SoOrdinary-pwnd/RustTM/releases/download/";
pub const RELEASES: &str = "https://github.com/SoOrdinary-pwnd/RustTM/releases/latest";
const ASSET: &str = "RustTM-Setup.exe";
const LARGEST: u64 = 200 << 20;
const EVERY: Duration = Duration::from_secs(24 * 3600);
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    url: String,
    size: u64,
    sha256: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum State {
    #[default]
    Idle,
    Checking,
    /// This is the newest version.
    Newest,
    Available(Release),
    Downloading(String, f32),
    /// Checked and waiting to be installed.
    Ready(String),
    Failed(String),
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static BUSY: AtomicBool = AtomicBool::new(false);
/// An automatic download has just finished: tell the user once.
static NEWS: AtomicBool = AtomicBool::new(false);
static LOOKED: Mutex<Option<Instant>> = Mutex::new(None);

pub fn state() -> State {
    STATE.lock().map(|s| s.clone()).unwrap_or_default()
}

fn set(s: State) {
    if let Ok(mut g) = STATE.lock() {
        *g = s;
    }
}

fn numbers(v: &str) -> Option<[u32; 3]> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let mut n = [0; 3];
    let mut parts = v.split('.');
    for x in &mut n {
        match parts.next() {
            Some(p) => *x = p.parse().ok()?,
            None => break,
        }
    }
    parts.next().is_none().then_some(n)
}

/// Is `a` a later version than `b`? Anything that isn't a plain version number is not.
fn newer(a: &str, b: &str) -> bool {
    matches!((numbers(a), numbers(b)), (Some(a), Some(b)) if a > b)
}

/// Read GitHub's answer. Everything has to be as expected.
fn parse(v: &serde_json::Value) -> Result<Release, String> {
    let text = |v: &serde_json::Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let version = text(v, "tag_name").trim_start_matches(['v', 'V']).to_string();
    if numbers(&version).is_none() || v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return Err("The newest release has no usable version number.".into());
    }
    let assets = v["assets"].as_array().map(Vec::as_slice).unwrap_or_default();
    let a = assets.iter().find(|a| a["name"].as_str() == Some(ASSET)).ok_or_else(|| format!("Release {version} has no {ASSET}."))?;
    let (url, digest, size) = (text(a, "browser_download_url"), text(a, "digest"), a["size"].as_u64().unwrap_or(0));
    let sha256 = digest.strip_prefix("sha256:").unwrap_or_default().to_ascii_lowercase();
    if !url.starts_with(FROM) || url.contains("..") {
        return Err("The download isn't from RustTM's own releases.".into());
    }
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("GitHub lists no checksum for version {version}, so it can't be checked. Download it yourself from the releases page."));
    }
    if size == 0 || size > LARGEST {
        return Err("The download has an unexpected size.".into());
    }
    Ok(Release { version, url, size, sha256 })
}

fn agent(limit: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .timeout_global(Some(limit))
        .user_agent(format!("RustTM/{CURRENT}"))
        .http_status_as_error(false)
        .build()
        .into()
}

/// The newest release on GitHub.
fn latest() -> Result<Release, String> {
    let mut r = agent(Duration::from_secs(20)).get(API).header("Accept", "application/vnd.github+json").call().map_err(|_| "Couldn't reach GitHub.".to_string())?;
    match r.status().as_u16() {
        200 => {}
        404 => return Err("There is no release on GitHub yet.".into()),
        403 | 429 => return Err("GitHub is busy. Try again in an hour.".into()),
        s => return Err(format!("GitHub answered with error {s}.")),
    }
    parse(&r.body_mut().with_config().limit(4 << 20).read_json().map_err(|_| "GitHub's answer couldn't be read.".to_string())?)
}

pub fn folder() -> Option<PathBuf> {
    std::env::var("LOCALAPPDATA").ok().map(|a| PathBuf::from(a).join("RustTM").join("update"))
}

fn sha256(p: &Path) -> std::io::Result<String> {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    };
    let bad = || std::io::Error::other("checksum");
    let mut f = std::fs::File::open(p)?;
    let mut h = BCRYPT_HASH_HANDLE::default();
    let mut out = [0u8; 32];
    let mut buf = vec![0u8; 1 << 16];
    unsafe {
        BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut h, None, None, 0).ok().map_err(|_| bad())?;
        let r = (|| {
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                BCryptHashData(h, &buf[..n], 0).ok().map_err(|_| bad())?;
            }
            BCryptFinishHash(h, &mut out, 0).ok().map_err(|_| bad())
        })();
        let _ = BCryptDestroyHash(h);
        r?;
    }
    Ok(out.iter().map(|b| format!("{b:02x}")).collect())
}

fn download(r: &Release, mut progress: impl FnMut(f32)) -> Result<PathBuf, String> {
    use std::io::Write;
    let dir = folder().ok_or("No folder for the download.")?;
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(ASSET);
    let part = dir.join("download.part");
    let mut resp = agent(Duration::from_secs(900)).get(&r.url).call().map_err(|_| "The download failed.".to_string())?;
    if resp.status().as_u16() != 200 {
        return Err(format!("The download failed (error {}).", resp.status().as_u16()));
    }
    let mut from = resp.body_mut().with_config().limit(r.size + 1).reader();
    let mut to = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 1 << 16];
    let mut done = 0u64;
    loop {
        let n = from.read(&mut buf).map_err(|_| "The download was interrupted.".to_string())?;
        if n == 0 {
            break;
        }
        to.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        done += n as u64;
        progress(done as f32 / r.size as f32);
    }
    drop(to);
    if done != r.size || sha256(&part).ok().as_deref() != Some(r.sha256.as_str()) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err("The download is damaged or isn't the real file. It was deleted.".into());
    }
    std::fs::rename(&part, &file).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("ready"), format!("{}\n{}", r.version, r.sha256)).map_err(|e| e.to_string())?;
    Ok(file)
}

/// A checked download that is newer than this RustTM: its version and file.
fn ready() -> Option<(String, PathBuf)> {
    let dir = folder()?;
    let note = std::fs::read_to_string(dir.join("ready")).ok()?;
    let mut l = note.lines();
    let (version, sum) = (l.next()?.to_string(), l.next()?.to_string());
    let file = dir.join(ASSET);
    if !newer(&version, CURRENT) {
        // That is what is running now.
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    (sha256(&file).ok()? == sum).then_some((version, file))
}

/// Look for a new version in the background. `fetch`: download it too.
fn work(ctx: &egui::Context, fetch: bool, auto: bool) {
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Ok(mut l) = LOOKED.lock() {
        *l = Some(Instant::now());
    }
    let known = match state() {
        State::Available(r) => Some(r),
        _ => None,
    };
    set(State::Checking);
    let ctx = ctx.clone();
    let _ = std::thread::Builder::new().name("update".into()).spawn(move || {
        let s = (|| {
            if let Some((v, _)) = ready() {
                return Ok(State::Ready(v));
            }
            let r = match known {
                Some(r) => r,
                None => latest()?,
            };
            stamp();
            if !newer(&r.version, CURRENT) {
                return Ok(State::Newest);
            }
            if !fetch {
                return Ok(State::Available(r));
            }
            set(State::Downloading(r.version.clone(), 0.0));
            download(&r, |p| {
                set(State::Downloading(r.version.clone(), p.clamp(0.0, 1.0)));
                ctx.request_repaint_after(Duration::from_millis(100));
            })?;
            Ok(State::Ready(r.version))
        })();
        if auto && matches!(s, Ok(State::Ready(_))) {
            NEWS.store(true, Ordering::Release);
        }
        set(s.unwrap_or_else(State::Failed));
        BUSY.store(false, Ordering::Release);
        ctx.request_repaint();
    });
}

/// "Check now".
pub fn check(ctx: &egui::Context) {
    work(ctx, false, false);
}

/// "Update now": get what was found.
pub fn fetch(ctx: &egui::Context) {
    work(ctx, true, false);
}

fn stamp_file() -> Option<PathBuf> {
    crate::settings::dir().map(|d| d.join("update-checked"))
}

fn stamp() {
    if let Some(f) = stamp_file() {
        let _ = std::fs::write(f, "");
    }
}

/// Called often while the window is there. With `auto`, looks once a day.
/// Returns the version that has just been downloaded, once.
pub fn tick(ctx: &egui::Context, auto: bool) -> Option<String> {
    if !auto {
        return None;
    }
    let due = LOOKED.lock().is_ok_and(|l| match *l {
        Some(t) => t.elapsed() >= EVERY,
        None => {
            let last = stamp_file().and_then(|f| f.metadata().ok()).and_then(|m| m.modified().ok());
            last.is_none_or(|t| SystemTime::now().duration_since(t).unwrap_or_default() >= EVERY) || folder().is_some_and(|d| d.join("ready").exists())
        }
    });
    if due {
        work(ctx, true, true);
    }
    match state() {
        State::Ready(v) if NEWS.swap(false, Ordering::AcqRel) => Some(v),
        _ => None,
    }
}

/// Start the installer that was downloaded; RustTM has to close right after. It opens RustTM
/// again when it is done. False = there is nothing (good) to install.
pub fn install() -> bool {
    let Some((_, file)) = ready() else { return false };
    // Once only: if it doesn't work out, RustTM still opens the next time.
    if let Some(d) = folder() {
        let _ = std::fs::remove_file(d.join("ready"));
    }
    super::winutil::run_as_user(&file, "--update")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions() {
        assert!(newer("0.6.0", "0.5.0") && newer("v1.0", "0.9.9") && newer("0.10.0", "0.9.0"));
        assert!(!newer("0.5.0", "0.5.0") && !newer("0.4.9", "0.5.0") && !newer("latest", "0.5.0") && !newer("1.2.3.4", "0.5.0") && !newer("0.6.0-beta", "0.5.0"));
        assert!(numbers(CURRENT).is_some());
    }

    #[test]
    fn only_the_real_thing_is_accepted() {
        let good = json!({"tag_name": "v9.1.0", "assets": [
            {"name": "other.zip"},
            {"name": "RustTM-Setup.exe", "size": 1000, "digest": format!("sha256:{}", "AB".repeat(32)),
             "browser_download_url": "https://github.com/SoOrdinary-pwnd/RustTM/releases/download/v9.1.0/RustTM-Setup.exe"}]});
        let r = parse(&good).unwrap();
        assert_eq!((r.version.as_str(), r.size, r.sha256), ("9.1.0", 1000, "ab".repeat(32)));
        let with = |k: &str, v: serde_json::Value| {
            let mut g = good.clone();
            g["assets"][1][k] = v;
            parse(&g)
        };
        assert!(with("browser_download_url", json!("https://github.com/someone/RustTM/releases/download/v9.1.0/RustTM-Setup.exe")).is_err());
        assert!(with("browser_download_url", json!("http://github.com/SoOrdinary-pwnd/RustTM/releases/download/x")).is_err());
        assert!(with("digest", json!(null)).is_err() && with("digest", json!("sha256:12")).is_err() && with("digest", json!("md5:00")).is_err());
        assert!(with("size", json!(0)).is_err() && with("size", json!(1u64 << 40)).is_err() && with("name", json!("x.exe")).is_err());
        let mut g = good.clone();
        g["prerelease"] = json!(true);
        assert!(parse(&g).is_err() && parse(&json!({})).is_err() && parse(&json!([])).is_err());
    }

    #[test]
    fn checksums() {
        let f = std::env::temp_dir().join("rusttm-sha-test");
        std::fs::write(&f, "abc").unwrap();
        assert_eq!(sha256(&f).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let _ = std::fs::remove_file(&f);
    }

    /// Asks GitHub for real, and downloads what it lists.
    #[test]
    #[ignore]
    fn selftest_github() {
        match latest() {
            Ok(r) => {
                println!("newest on GitHub: {} ({} MB)", r.version, r.size >> 20);
                let f = download(&r, |_| {}).unwrap();
                assert_eq!(f.metadata().unwrap().len(), r.size);
                println!("downloaded and checked");
                let _ = std::fs::remove_dir_all(folder().unwrap());
            }
            Err(e) => println!("GitHub: {e}"),
        }
    }
}
