//! Synced lyrics from LRCLIB (lrclib.net, free, no key). One request per new song, cached in
//! memory and in `%APPDATA%\RustTM\lyrics\` so replays need no network at all.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, SystemTime};

use super::net::{Got, enc, get_json};
use super::state::{Lyrics, LyricsState, Shared};

pub struct LyricsReq {
    pub key: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Seconds (0 = unknown).
    pub duration: f64,
}

pub fn spawn(shared: Arc<Shared>, notify: impl Fn() + Send + 'static) -> Sender<LyricsReq> {
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("companion-lyrics".into())
        .spawn(move || run(shared, notify, rx));
    tx
}

fn cache_dir() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("RustTM").join("lyrics"))
}

/// Parse LRC: "[mm:ss.xx] line", several time tags per line allowed, metadata tags skipped.
pub fn parse_lrc(text: &str) -> Vec<(f64, String)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            let tag = &stripped[..end];
            let mut parts = tag.splitn(2, ':');
            let (Some(m), Some(sec)) = (parts.next(), parts.next()) else { break };
            let (Ok(m), Ok(sec)) = (m.trim().parse::<f64>(), sec.trim().replace(':', ".").parse::<f64>()) else {
                break; // [ar:Artist] etc.
            };
            times.push(m * 60.0 + sec);
            rest = stripped[end + 1..].trim_start();
        }
        for t in times {
            out.push((t, rest.trim().to_string()));
        }
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// "Song - Remastered 2011", "Song (feat. X)" → "Song", for the fallback search.
fn clean_title(t: &str) -> String {
    let mut s = t.to_string();
    for sep in [" - ", " – "] {
        if let Some(i) = s.find(sep) {
            let tail = s[i + sep.len()..].to_lowercase();
            if ["remaster", "live", "version", "edit", "mix", "mono", "stereo", "from", "feat"].iter().any(|w| tail.contains(w)) {
                s.truncate(i);
            }
        }
    }
    for open in ['(', '['] {
        if let Some(i) = s.find(open) {
            let tail = s[i..].to_lowercase();
            if tail.contains("feat") || tail.contains("with ") || tail.contains("remaster") {
                s.truncate(i);
            }
        }
    }
    s.trim().to_string()
}

fn first_artist(a: &str) -> &str {
    a.split([',', '&']).next().unwrap_or(a).trim()
}

enum Found {
    Synced(String),
    Plain,
    None,
}

fn from_item(v: &serde_json::Value) -> Found {
    if let Some(s) = v.get("syncedLyrics").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()) {
        return Found::Synced(s.to_string());
    }
    if v.get("plainLyrics").and_then(|x| x.as_str()).is_some_and(|s| !s.trim().is_empty()) {
        return Found::Plain;
    }
    Found::None
}

fn fetch(r: &LyricsReq) -> Result<Found, ()> {
    if r.duration > 0.0 && !r.album.is_empty() {
        let url = format!(
            "https://lrclib.net/api/get?track_name={}&artist_name={}&album_name={}&duration={}",
            enc(&r.title),
            enc(&r.artist),
            enc(&r.album),
            r.duration.round() as u64
        );
        match get_json(&url) {
            Got::Json(v) => {
                if let f @ (Found::Synced(_) | Found::Plain) = from_item(&v) {
                    return Ok(f);
                }
            }
            Got::NotFound | Got::Failed => {}
        }
    }
    // Fallback: search, prefer synced lyrics with a matching length.
    let url = format!(
        "https://lrclib.net/api/search?track_name={}&artist_name={}",
        enc(&clean_title(&r.title)),
        enc(first_artist(&r.artist))
    );
    match get_json(&url) {
        Got::Json(serde_json::Value::Array(items)) => {
            let dur_ok = |v: &serde_json::Value| {
                r.duration <= 0.0 || v.get("duration").and_then(|d| d.as_f64()).is_none_or(|d| (d - r.duration).abs() <= 4.0)
            };
            let synced = |v: &&serde_json::Value| matches!(from_item(v), Found::Synced(_));
            let pick = items
                .iter()
                .filter(|v| dur_ok(v))
                .find(synced)
                .or_else(|| items.iter().find(synced))
                .or_else(|| items.iter().find(|v| matches!(from_item(v), Found::Plain)));
            Ok(pick.map(from_item).unwrap_or(Found::None))
        }
        Got::Json(_) | Got::NotFound => Ok(Found::None),
        Got::Failed => Err(()),
    }
}

fn to_state(f: &Found) -> LyricsState {
    match f {
        Found::Synced(text) => {
            let lines = parse_lrc(text);
            if lines.is_empty() { LyricsState::Unsynced } else { LyricsState::Synced(Arc::new(lines)) }
        }
        Found::Plain => LyricsState::Unsynced,
        Found::None => LyricsState::NotFound,
    }
}

fn disk_get(key: u64) -> Option<Found> {
    let d = cache_dir()?;
    if let Ok(t) = std::fs::read_to_string(d.join(format!("{key:016x}.lrc"))) {
        return Some(Found::Synced(t));
    }
    if d.join(format!("{key:016x}.plain")).exists() {
        return Some(Found::Plain);
    }
    let none = d.join(format!("{key:016x}.none"));
    // "Not found" is re-checked after 3 days (lyrics get added to LRCLIB all the time).
    let fresh = std::fs::metadata(&none)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < Duration::from_secs(3 * 86_400));
    fresh.then_some(Found::None)
}

fn disk_put(key: u64, f: &Found) {
    let Some(d) = cache_dir() else { return };
    let _ = std::fs::create_dir_all(&d);
    let _ = match f {
        Found::Synced(t) => std::fs::write(d.join(format!("{key:016x}.lrc")), t),
        Found::Plain => std::fs::write(d.join(format!("{key:016x}.plain")), b""),
        Found::None => std::fs::write(d.join(format!("{key:016x}.none")), b""),
    };
}

fn run(shared: Arc<Shared>, notify: impl Fn(), rx: Receiver<LyricsReq>) {
    let mut mem: HashMap<u64, LyricsState> = HashMap::new();
    while let Ok(mut req) = rx.recv() {
        // Skipping through songs: only the newest request matters.
        while let Ok(newer) = rx.try_recv() {
            req = newer;
        }
        let state = if let Some(s) = mem.get(&req.key) {
            s.clone()
        } else if let Some(f) = disk_get(req.key) {
            to_state(&f)
        } else {
            if let Ok(mut l) = shared.lyrics.lock() {
                *l = Lyrics { key: req.key, state: LyricsState::Loading };
            }
            notify();
            match fetch(&req) {
                Ok(f) => {
                    disk_put(req.key, &f);
                    to_state(&f)
                }
                Err(()) => LyricsState::Failed,
            }
        };
        if !matches!(state, LyricsState::Failed) {
            if mem.len() > 40 {
                mem.clear();
            }
            mem.insert(req.key, state.clone());
        }
        if let Ok(mut l) = shared.lyrics.lock() {
            *l = Lyrics { key: req.key, state };
        }
        notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc() {
        let l = parse_lrc("[ar:x]\n[00:01.50] a\n[00:03.00][01:00.00]b\n");
        assert_eq!(l.len(), 3);
        assert_eq!(l[0], (1.5, "a".to_string()));
        assert_eq!(l[2].0, 60.0);
    }

    #[test]
    fn titles() {
        assert_eq!(clean_title("Song - Remastered 2011"), "Song");
        assert_eq!(clean_title("Song (feat. X)"), "Song");
        assert_eq!(clean_title("Hey - You"), "Hey - You");
    }
}
