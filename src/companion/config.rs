//! Companion settings: `%APPDATA%\RustTM\companion.toml` (separate from the main app's
//! settings, so both processes can change their own file without stepping on each other).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::place::Placement;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MiniCorner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
    /// Wherever the user dragged it (`mini_x`, `mini_y`).
    Custom,
}

impl MiniCorner {
    pub fn label(self) -> &'static str {
        match self {
            MiniCorner::TopLeft => "Top left",
            MiniCorner::TopRight => "Top right",
            MiniCorner::BottomLeft => "Bottom left",
            MiniCorner::BottomRight => "Bottom right",
            MiniCorner::Custom => "Where I dragged it",
        }
    }
}

/// An app button in the expanded island. `target` is a program / shortcut path, a URL,
/// `shell:AppsFolder\<app id>` (Start menu apps, including Store apps), or one of the
/// built-ins `rusttm:` and `claude:`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shortcut {
    pub name: String,
    pub target: String,
}

pub const RUSTTM_TARGET: &str = "rusttm:";
pub const CLAUDE_TARGET: &str = "claude:";
pub const MAX_SHORTCUTS: usize = 6;

pub fn default_shortcuts() -> Vec<Shortcut> {
    vec![
        Shortcut { name: "RustTM".into(), target: RUSTTM_TARGET.into() },
        Shortcut { name: "Claude".into(), target: CLAUDE_TARGET.into() },
    ]
}

/// Saved island position on one monitor (`monitor` = device name like `\\.\DISPLAY1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IslandSpot {
    pub monitor: String,
    pub place: Placement,
}

/// The glass dock. Off until switched on: it takes the Windows taskbar's place.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockCfg {
    pub on: bool,
    /// Icon size in points ([`DOCK_MIN`]..=[`DOCK_MAX`]); smaller when they wouldn't fit.
    pub size: u8,
    pub start: bool,
    pub search: bool,
    /// The up arrow: apps running in the background.
    pub background: bool,
    /// Quick controls, with the battery on laptops.
    pub status: bool,
    /// The keyboard language (with more than one).
    pub language: bool,
    pub time: bool,
    pub date: bool,
    pub desktop: bool,
    /// The plus: add apps and files.
    pub add: bool,
    /// Live pictures of an app's windows above its icon.
    pub previews: bool,
    /// Icons grow under the pointer.
    pub magnify: bool,
    /// Windows pour out of their icon and back into it.
    pub genie: bool,
    /// Slide away until the pointer touches the bottom of the screen.
    pub auto_hide: bool,
    /// RustTM's own Start menu instead of Windows' one.
    pub own_start: bool,
    /// The Windows key opens it.
    pub win_key: bool,
    /// …also over full-screen games and videos.
    pub win_key_full: bool,
    /// Apps pinned in it; `None` = not set up yet.
    pub start_pins: Option<Vec<Shortcut>>,
    /// RustTM was given its place in the dock (once: it can be unpinned like any other app).
    pub rusttm_added: bool,
    /// `None` = not set up yet: starts with what is pinned to the Windows taskbar.
    pub pins: Option<Vec<Shortcut>>,
}

pub const DOCK_MIN: u8 = 32;
pub const DOCK_MAX: u8 = 72;
pub const MAX_PINS: usize = 40;

impl Default for DockCfg {
    fn default() -> Self {
        Self {
            on: false,
            size: 46,
            start: true,
            search: true,
            background: true,
            status: true,
            language: true,
            time: true,
            date: true,
            desktop: true,
            add: true,
            previews: true,
            magnify: true,
            genie: true,
            auto_hide: false,
            own_start: true,
            win_key: true,
            win_key_full: true,
            start_pins: None,
            rusttm_added: false,
            pins: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Keep the companion (tray icon, island, mini monitor) running when RustTM is closed.
    pub background: bool,
    pub island: bool,
    pub island_hide_fullscreen: bool,
    /// …except over games (fullscreen app using a lot of GPU / CPU): stay on top of those.
    pub stay_over_games: bool,
    pub island_stats: bool,
    pub show_lyrics: bool,
    pub show_weather: bool,
    /// Empty = detect from the internet connection.
    pub city: String,
    pub fahrenheit: bool,
    pub show_seconds: bool,
    /// `None` = follow the Windows time format.
    pub clock_24h: Option<bool>,
    pub mini: bool,
    pub mini_corner: MiniCorner,
    /// Screen position (physical pixels) when `mini_corner` is `Custom`.
    pub mini_x: i32,
    pub mini_y: i32,
    pub mini_hide_fullscreen: bool,
    /// Network speed and ping in the mini monitor.
    pub mini_net: bool,
    /// Frames per second while a game is in front (island and mini monitor).
    pub fps: bool,
    /// Optional path / URL used by the island's Claude button.
    pub claude_target: String,
    /// App buttons in the expanded island (in order, at most [`MAX_SHORTCUTS`]).
    pub shortcuts: Vec<Shortcut>,
    /// Power button (lock / sleep / restart / shut down) in the expanded island.
    pub power_button: bool,
    /// Use a tall, vertical island when it is docked to the left or right edge.
    pub island_vertical: bool,
    /// Lyric lines visible at once in the expanded island (3–7).
    pub lyric_lines: u8,
    /// Monitor the island is on (device name; empty = main display).
    pub island_monitor: String,
    /// Where the island sits on each monitor it has been on.
    pub island_spots: Vec<IslandSpot>,
    /// Remember what is copied (the island's Clipboard tab).
    pub clipboard_history: bool,
    /// Shortcut that opens search: `alt`, `ctrl` or `win+alt` (each with Space), or `off`.
    pub search_key: String,
    /// Today's date in the closed island.
    pub show_date: bool,
    /// Dates as MM/DD/YYYY instead of DD/MM/YYYY.
    pub month_first: bool,
    /// At a screen edge the island grows out of the edge, like a phone's notch.
    pub notch: bool,
    pub dock: DockCfg,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            background: true,
            island: true,
            island_hide_fullscreen: true,
            stay_over_games: true,
            island_stats: true,
            show_lyrics: true,
            show_weather: true,
            city: String::new(),
            fahrenheit: false,
            show_seconds: false,
            clock_24h: None,
            mini: false,
            mini_corner: MiniCorner::TopRight,
            mini_x: 0,
            mini_y: 0,
            mini_hide_fullscreen: false,
            mini_net: true,
            fps: true,
            claude_target: String::new(),
            shortcuts: default_shortcuts(),
            power_button: true,
            island_vertical: true,
            lyric_lines: 4,
            island_monitor: String::new(),
            island_spots: Vec::new(),
            clipboard_history: true,
            search_key: "alt".into(),
            show_date: true,
            month_first: false,
            notch: true,
            dock: DockCfg::default(),
        }
    }
}

impl Config {
    /// Saved position on `monitor` (default: top centre).
    pub fn spot(&self, monitor: &str) -> Placement {
        self.island_spots.iter().find(|s| s.monitor == monitor).map(|s| s.place).unwrap_or_default()
    }

    pub fn set_spot(&mut self, monitor: &str, place: Placement) {
        self.island_monitor = monitor.to_string();
        match self.island_spots.iter_mut().find(|s| s.monitor == monitor) {
            Some(s) => s.place = place,
            None => self.island_spots.push(IslandSpot { monitor: monitor.to_string(), place }),
        }
    }

    /// Back to the top centre of the main display.
    pub fn reset_island_position(&mut self) {
        self.island_monitor.clear();
        self.island_spots.clear();
    }
}

fn path() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("RustTM").join("companion.toml"))
}

impl Config {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(s) = toml::to_string_pretty(self) {
            // write + rename so the other process never reads a half-written file
            let tmp = p.with_extension("toml.tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }
}

// ---------------- "+" tile → app picker in RustTM's Settings ----------------

fn add_request_path() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("RustTM").join("island-add-app.request"))
}

/// The island's "+" tile was clicked: leave a note for RustTM's Settings page to open the
/// "Add an app" picker (the page is opened right after with `--page settings`).
pub fn request_add_shortcut() {
    if let Some(p) = add_request_path() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, b"1");
    }
}

/// Settings page: was the picker asked for (in the last two minutes)? Consumes the note.
pub fn take_add_request() -> bool {
    let Some(p) = add_request_path() else { return false };
    let Ok(meta) = std::fs::metadata(&p) else { return false };
    let fresh = meta.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() < 120);
    let _ = std::fs::remove_file(&p);
    fresh
}

/// Does the Windows short time format use a 24-hour clock ("HH:mm")?
pub fn windows_uses_24h() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Control Panel\International")
        .and_then(|k| k.get_value::<String, _>("sShortTime"))
        .map(|f| f.contains('H'))
        .unwrap_or(false)
}

// ---------------- start with Windows (HKCU Run) ----------------

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "RustTM Background";

pub fn start_with_windows() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(RUN_KEY)
        .and_then(|k| k.get_value::<String, _>(RUN_VALUE))
        .is_ok()
}

/// Turned off on the Startup apps page (RustTM's, or Task Manager's)? Windows keeps that apart
/// from the entry itself: an odd first byte means off.
pub fn startup_disabled() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run")
        .and_then(|k| k.get_raw_value(RUN_VALUE))
        .is_ok_and(|v| v.bytes.first().is_some_and(|b| b % 2 == 1))
}

pub fn set_start_with_windows(on: bool) -> bool {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE) else {
        return false;
    };
    if on {
        let Ok(exe) = std::env::current_exe() else { return false };
        key.set_value(RUN_VALUE, &format!("\"{}\" --background", exe.display())).is_ok()
    } else {
        key.delete_value(RUN_VALUE).is_ok() || !start_with_windows()
    }
}
