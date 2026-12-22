//! Settings stored in %APPDATA%\RustTM\settings.toml
//!
//! Every struct is `#[serde(default)]`, so settings files from older versions keep loading
//! and missing fields get their defaults.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Appearance preset. The first four names are kept from v0.1 so old settings files load.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ThemeChoice {
    /// Follows Windows light / dark mode (Dark ↔ Light).
    #[default]
    System,
    Light,
    Dark,
    Black,
    Midnight,
    Aurora,
    Sunset,
    Ocean,
    Forest,
    Nord,
    Rose,
    Cyberpunk,
    Frost,
    Sand,
    Mica,
}

impl ThemeChoice {
    pub const ALL: [ThemeChoice; 15] = [
        ThemeChoice::System,
        ThemeChoice::Dark,
        ThemeChoice::Light,
        ThemeChoice::Mica,
        ThemeChoice::Midnight,
        ThemeChoice::Aurora,
        ThemeChoice::Sunset,
        ThemeChoice::Ocean,
        ThemeChoice::Forest,
        ThemeChoice::Nord,
        ThemeChoice::Rose,
        ThemeChoice::Cyberpunk,
        ThemeChoice::Frost,
        ThemeChoice::Sand,
        ThemeChoice::Black,
    ];
    pub fn label(self) -> &'static str {
        match self {
            ThemeChoice::System => "System",
            ThemeChoice::Light => "Light",
            ThemeChoice::Dark => "Graphite",
            ThemeChoice::Black => "Pure Black",
            ThemeChoice::Midnight => "Midnight",
            ThemeChoice::Aurora => "Aurora",
            ThemeChoice::Sunset => "Sunset",
            ThemeChoice::Ocean => "Ocean",
            ThemeChoice::Forest => "Forest",
            ThemeChoice::Nord => "Nord",
            ThemeChoice::Rose => "Rosé",
            ThemeChoice::Cyberpunk => "Cyberpunk",
            ThemeChoice::Frost => "Light Frost",
            ThemeChoice::Sand => "Light Sand",
            ThemeChoice::Mica => "Windows Mica",
        }
    }
}

/// Which apps may switch Gaming Mode on by themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AutoScope {
    /// Only exe names in "My games".
    MyList,
    /// My games + RustTM's built-in list of popular games.
    #[default]
    KnownGames,
    /// The above + any app that is fullscreen (or borderless fullscreen) and focused.
    AnyFullscreen,
}

impl AutoScope {
    pub const ALL: [AutoScope; 3] = [AutoScope::MyList, AutoScope::KnownGames, AutoScope::AnyFullscreen];
    pub fn label(self) -> &'static str {
        match self {
            AutoScope::MyList => "My games only",
            AutoScope::KnownGames => "My games + popular games",
            AutoScope::AnyFullscreen => "Any fullscreen app",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Corner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];
    pub fn label(self) -> &'static str {
        match self {
            Corner::TopLeft => "Top left",
            Corner::TopRight => "Top right",
            Corner::BottomLeft => "Bottom left",
            Corner::BottomRight => "Bottom right",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlaySettings {
    pub corner: Corner,
    /// 0.3 ..= 1.0
    pub opacity: f32,
    /// One line instead of a small table.
    pub compact: bool,
    /// Mouse clicks go through the overlay to the game.
    pub click_through: bool,
    pub show_cpu: bool,
    pub show_gpu: bool,
    pub show_gpu_temp: bool,
    pub show_vram: bool,
    pub show_ram: bool,
    pub show_game: bool,
    pub show_clock: bool,
}

impl Default for OverlaySettings {
    fn default() -> Self {
        Self {
            corner: Corner::TopLeft,
            opacity: 1.0,
            compact: false,
            click_through: true,
            show_cpu: true,
            show_gpu: true,
            show_gpu_temp: true,
            show_vram: true,
            show_ram: true,
            show_game: true,
            show_clock: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct GamingSettings {
    /// Games (exe names) that switch Gaming Mode on automatically when focused.
    pub games: Vec<String>,
    /// Put these into efficiency mode while gaming.
    pub throttle: Vec<String>,
    /// Suspend these completely while gaming (resumed afterwards).
    pub suspend: Vec<String>,
    /// Never start Gaming Mode automatically for these.
    pub never_auto: Vec<String>,
    pub auto_detect: bool,
    pub auto_scope: AutoScope,
    pub switch_power_plan: bool,
    /// GUID of the plan to use while gaming; empty = best available (Ultimate → High performance).
    pub power_plan: String,
    pub show_overlay: bool,
    pub overlay: OverlaySettings,
    pub game_priority_high: bool,
    /// Turn efficiency mode (EcoQoS) off for the game itself.
    pub disable_game_efficiency: bool,
    pub hotkey_enabled: bool,
    /// e.g. "Ctrl+Shift+G"
    pub hotkey: String,
}

impl Default for GamingSettings {
    fn default() -> Self {
        Self {
            games: Vec::new(),
            throttle: [
                "OneDrive.exe",
                "msedge.exe",
                "SearchHost.exe",
                "PhoneExperienceHost.exe",
                "Widgets.exe",
                "WidgetService.exe",
                "ms-teams.exe",
                "CrossDeviceService.exe",
            ]
            .map(String::from)
            .to_vec(),
            suspend: Vec::new(),
            never_auto: Vec::new(),
            auto_detect: true,
            auto_scope: AutoScope::KnownGames,
            switch_power_plan: true,
            power_plan: String::new(),
            show_overlay: true,
            overlay: OverlaySettings::default(),
            game_priority_high: true,
            disable_game_efficiency: true,
            hotkey_enabled: true,
            hotkey: "Ctrl+Shift+G".into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// Use the Windows accent colour instead of the theme's own.
    pub use_accent: bool,
    /// Custom accent colour (used when `use_accent` is off). None = theme default.
    pub custom_accent: Option<[u8; 3]>,
    /// Corner roundness in points (0 ..= 14).
    pub corner_radius: f32,
    /// How much of the theme background shows through panels (0 = solid, 1 = most glassy).
    pub transparency: f32,
    /// UI zoom (0.8 ..= 1.6).
    pub ui_scale: f32,
    /// Body text size in points.
    pub font_size: f32,
    /// Slowly moving background colours (repaints ~30×/s while visible).
    pub animated_background: bool,
    /// Smaller rows and spacing.
    pub compact: bool,
    pub refresh_ms: u64,
    pub confirm_end_task: bool,
    /// Smooth chart scrolling / animations (costs a little GPU while visible).
    /// Shown inverted in the UI as "Reduce motion".
    pub smooth_animations: bool,
    /// Hide VirtualBox / Hyper-V / VPN style virtual network adapters.
    pub hide_virtual_adapters: bool,
    pub always_on_top: bool,
    /// Page shown at launch: "processes", "performance", "services", "startup", "gaming", "settings".
    pub start_page: String,
    /// Pop up a warning when CPU or memory stays overloaded.
    pub overload_alerts: bool,
    /// Start elevated through the `\RustTM\RustTM (Administrator)` scheduled task (no UAC
    /// prompt each time). Only honoured while that task exists.
    pub always_admin: bool,
    /// Look for a new version on GitHub once a day and install it. Only the user turns this on.
    pub auto_update: bool,
    pub gaming: GamingSettings,
    /// Settings-file layout version (1 = Windows 11 type ramp, 14 pt body text).
    /// Missing in older files, so it reads as 0 there (field default, not `Settings::default`).
    #[serde(default)]
    pub version: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::System,
            use_accent: false,
            custom_accent: None,
            corner_radius: 8.0,
            transparency: 0.35,
            ui_scale: 1.0,
            font_size: 14.0,
            animated_background: false,
            compact: false,
            refresh_ms: 1000,
            confirm_end_task: true,
            smooth_animations: true,
            hide_virtual_adapters: true,
            always_on_top: false,
            start_page: "processes".into(),
            overload_alerts: true,
            always_admin: false,
            auto_update: false,
            gaming: GamingSettings::default(),
            version: 1,
        }
    }
}

/// The theme as the background companion's Dynamic Island and mini monitor use it
/// (built by `Settings::island_theme` in `ui::theme`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IslandTheme {
    /// Light frosted island with dark text.
    pub light: bool,
    /// Glass tint (average of `grad`).
    pub bg: [u8; 3],
    /// The main window's background at its four corners (top-left, top-right, bottom-left,
    /// bottom-right): the island paints the same gradient and colour glows.
    pub grad: [[u8; 3]; 4],
    /// Glass opacity (0..1).
    pub alpha: f32,
    pub text: [u8; 3],
    pub accent: [u8; 3],
    /// Corner roundness (0 ..= 14 px).
    pub round: f32,
}

/// %APPDATA%\RustTM
pub fn dir() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("RustTM"))
}

/// %APPDATA%\RustTM\settings.toml (the companion watches it for theme changes).
pub fn path() -> Option<PathBuf> {
    dir().map(|d| d.join("settings.toml"))
}

impl Settings {
    pub fn load() -> Self {
        let mut s: Settings = path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();
        s.sanitize();
        s
    }

    /// Clamp values edited by hand in settings.toml into sane ranges.
    pub fn sanitize(&mut self) {
        let fix = |v: &mut f32, lo: f32, hi: f32, d: f32| {
            *v = if v.is_finite() { v.clamp(lo, hi) } else { d };
        };
        fix(&mut self.corner_radius, 0.0, 14.0, 8.0);
        fix(&mut self.transparency, 0.0, 1.0, 0.35);
        fix(&mut self.ui_scale, 0.8, 1.6, 1.0);
        fix(&mut self.font_size, 11.0, 17.0, 14.0);
        if self.version < 1 {
            // v0.2 defaulted to 13 pt; Windows 11 body text is 14. Move untouched defaults along.
            if (self.font_size - 13.0).abs() < 0.01 {
                self.font_size = 14.0;
            }
            self.version = 1;
        }
        fix(&mut self.gaming.overlay.opacity, 0.3, 1.0, 1.0);
        self.refresh_ms = self.refresh_ms.clamp(250, 5000);
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = toml::to_string_pretty(self) {
            // write + rename, so the background companion never reads a half-written file
            let tmp = p.with_extension("toml.tmp");
            if std::fs::write(&tmp, &s).is_err() || std::fs::rename(&tmp, &p).is_err() {
                let _ = std::fs::remove_file(&tmp);
                let _ = std::fs::write(&p, &s);
            }
        }
        // The island / mini monitor follow the theme: tell a running companion right away.
        crate::sys::companion::notify(crate::sys::companion::Cmd::Theme);
    }
}
