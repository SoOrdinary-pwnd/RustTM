//! Data shared between the companion's worker threads and its two small windows.
//! Plain data only (no Windows calls), so the drawing code can be tested anywhere.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::reminders::{Date, WEEKDAYS};

/// Samples kept for the mini monitor's sparklines (one per second).
pub const HIST_LEN: usize = 60;

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub cpu: f32,
    pub mem_pct: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub gpu: Option<f32>,
    pub gpu_temp: Option<u32>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    /// Of the game in front.
    pub fps: Option<f32>,
    /// Shown (and only then measured) by the mini monitor.
    pub net: Option<super::traffic::Traffic>,
    pub cpu_hist: VecDeque<f32>,
    pub gpu_hist: VecDeque<f32>,
    pub mem_hist: VecDeque<f32>,
    /// Bumped on every sample.
    pub seq: u64,
}

impl Stats {
    pub fn push_hist(&mut self) {
        let push = |q: &mut VecDeque<f32>, v: f32| {
            if q.len() >= HIST_LEN {
                q.pop_front();
            }
            q.push_back(v);
        };
        push(&mut self.cpu_hist, self.cpu);
        push(&mut self.gpu_hist, self.gpu.unwrap_or(0.0));
        push(&mut self.mem_hist, self.mem_pct);
    }

    /// What the small windows actually show, so they only repaint when it changes.
    pub fn visible_key(&self) -> u64 {
        let r = |v: f32| v.round().clamp(0.0, 100.0) as u64;
        r(self.cpu) | r(self.gpu.unwrap_or(0.0)) << 8 | r(self.mem_pct) << 16 | (self.gpu_temp.unwrap_or(0) as u64) << 24 | (self.fps.map_or(0, |f| f.round() as u64 + 1)) << 32
    }
}

/// Album art, straight RGBA.
#[derive(Debug)]
pub struct Art {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    /// Playback position in seconds at `pos_at`.
    pub pos: f64,
    pub pos_at: Instant,
    /// Track length in seconds (0 = unknown).
    pub duration: f64,
    pub art: Option<Arc<Art>>,
    /// Identifies the song (title + artist + album) for lyrics and art caching.
    pub key: u64,
    /// Playback speed (1.0 = normal).
    pub rate: f64,
    /// A Spotify ad ("Listen to music, ad-free." …): no lyrics are looked up.
    pub ad: bool,
}

impl Track {
    /// Current position, extrapolated while playing.
    pub fn position(&self) -> f64 {
        self.position_at(Instant::now())
    }

    /// Position at `t` (e.g. when the frame being drawn will be on screen).
    pub fn position_at(&self, t: Instant) -> f64 {
        let p = if self.playing {
            let d = match t.checked_duration_since(self.pos_at) {
                Some(d) => d.as_secs_f64(),
                None => -self.pos_at.duration_since(t).as_secs_f64(),
            };
            self.pos + d * self.rate.clamp(0.0, 4.0)
        } else {
            self.pos
        };
        if self.duration > 0.0 { p.clamp(0.0, self.duration) } else { p.max(0.0) }
    }
}

/// Spotify (free) ads show up as tracks too; they never have lyrics.
pub fn is_ad(title: &str, artist: &str, album: &str) -> bool {
    let a = artist.trim().to_lowercase();
    let t = title.trim().to_lowercase();
    a == "spotify" || a == "advertisement" || t == "advertisement" || (a.is_empty() && album.trim().is_empty() && t == "spotify")
}

#[derive(Clone, Debug, Default)]
pub enum LyricsState {
    #[default]
    Idle,
    Loading,
    /// (start time in seconds, line) sorted by time.
    Synced(Arc<Vec<(f64, String)>>),
    /// Only plain (unsynced) lyrics exist.
    Unsynced,
    NotFound,
    /// Network problem; will retry on the next song.
    Failed,
}

#[derive(Clone, Debug, Default)]
pub struct Lyrics {
    pub key: u64,
    pub state: LyricsState,
}

/// The line being sung at `t`, the next line, and when the next line starts.
pub fn lyric_at(lines: &[(f64, String)], t: f64) -> (Option<&str>, Option<&str>, Option<f64>) {
    let i = lines.partition_point(|(s, _)| *s <= t);
    let cur = i.checked_sub(1).map(|j| lines[j].1.as_str());
    let next = lines.get(i);
    (cur, next.map(|n| n.1.as_str()), next.map(|n| n.0))
}

#[derive(Clone, Debug)]
pub struct Weather {
    pub temp_c: f32,
    /// WMO weather interpretation code.
    pub code: u8,
    pub is_day: bool,
    pub city: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sky {
    Clear,
    PartlyCloudy,
    Cloudy,
    Fog,
    Drizzle,
    Rain,
    Snow,
    Storm,
}

/// WMO code → icon + short label.
pub fn sky(code: u8) -> (Sky, &'static str) {
    match code {
        0 => (Sky::Clear, "Clear"),
        1 => (Sky::Clear, "Mostly clear"),
        2 => (Sky::PartlyCloudy, "Partly cloudy"),
        3 => (Sky::Cloudy, "Cloudy"),
        45 | 48 => (Sky::Fog, "Fog"),
        51 | 53 | 55 => (Sky::Drizzle, "Drizzle"),
        56 | 57 => (Sky::Drizzle, "Freezing drizzle"),
        61 | 63 => (Sky::Rain, "Rain"),
        65 => (Sky::Rain, "Heavy rain"),
        66 | 67 => (Sky::Rain, "Freezing rain"),
        71 | 73 | 75 | 77 => (Sky::Snow, "Snow"),
        80..=82 => (Sky::Rain, "Showers"),
        85 | 86 => (Sky::Snow, "Snow showers"),
        95 => (Sky::Storm, "Thunderstorm"),
        96 | 99 => (Sky::Storm, "Storm, hail"),
        _ => (Sky::Cloudy, "—"),
    }
}

/// Everything the workers publish. Each part has its own lock; holders never block on I/O.
#[derive(Default)]
pub struct Shared {
    pub stats: Mutex<Stats>,
    pub media: Mutex<Option<Track>>,
    pub lyrics: Mutex<Lyrics>,
    pub weather: Mutex<Option<Weather>>,
}

/// Local wall clock, filled by the host (GetLocalTime) or by tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct Clock {
    pub h: u32,
    pub m: u32,
    pub s: u32,
    /// 0 = Sunday
    pub weekday: u32,
    pub day: u32,
    pub month: u32,
    pub year: i32,
    pub millis: u32,
}

impl Clock {
    pub fn time_text(&self, seconds: bool, h24: bool) -> String {
        let h = if h24 {
            self.h
        } else {
            match self.h % 12 {
                0 => 12,
                x => x,
            }
        };
        match (seconds, h24) {
            (true, true) => format!("{:02}:{:02}:{:02}", h, self.m, self.s),
            (false, true) => format!("{:02}:{:02}", h, self.m),
            (true, false) => format!("{}:{:02}:{:02}", h, self.m, self.s),
            (false, false) => format!("{}:{:02}", h, self.m),
        }
    }

    pub fn ampm(&self) -> &'static str {
        if self.h < 12 { "AM" } else { "PM" }
    }

    pub fn date(&self) -> Date {
        Date { y: self.year, m: self.month.clamp(1, 12) as u8, d: self.day.clamp(1, 31) as u8 }
    }

    /// "Tue, 22/12/2026" (or 12/22/2026).
    pub fn date_text(&self, month_first: bool) -> String {
        format!("{}, {}", WEEKDAYS[self.weekday as usize % 7], self.date().text(month_first))
    }

    /// Seconds until the displayed time changes.
    pub fn until_change(&self, seconds: bool) -> f64 {
        let ms = self.millis as f64 / 1000.0;
        if seconds { (1.0 - ms).max(0.01) } else { (60.0 - self.s as f64 - ms).max(0.01) }
    }
}

pub fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

pub fn fmt_gb(bytes: u64) -> String {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gb >= 100.0 { format!("{gb:.0}") } else { format!("{gb:.1}") }
}

/// Stable song id (FNV-1a of title, artist, album; case-insensitive) — the same across runs,
/// so it can name lyrics cache files.
pub fn track_key(title: &str, artist: &str, album: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [title, artist, album] {
        for b in part.trim().to_lowercase().bytes().chain(std::iter::once(0x1f)) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h.max(1)
}
