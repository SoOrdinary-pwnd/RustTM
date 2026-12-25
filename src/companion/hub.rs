//! Plain data and commands for the open island's tabs (search, tasks, clipboard, tools,
//! controls). No Windows calls: the host fills this in, `pages.rs` draws it.

use egui::{TextureId, Vec2};

use super::reminders::{Calendar, Field, TextBox};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Page {
    #[default]
    Home,
    Search,
    Tasks,
    Clipboard,
    Calendar,
    Tools,
    Controls,
}

impl Page {
    pub const ALL: [Page; 7] = [Page::Home, Page::Search, Page::Tasks, Page::Clipboard, Page::Calendar, Page::Tools, Page::Controls];

    pub fn label(self) -> &'static str {
        match self {
            Page::Home => "Home",
            Page::Search => "Search",
            Page::Tasks => "Tasks",
            Page::Clipboard => "Clipboard",
            Page::Calendar => "Calendar",
            Page::Tools => "Tools",
            Page::Controls => "Controls",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Screenshot,
    Record,
    PickColor,
    Unlock,
    CleanTemp,
    EmptyBin,
    RestartExplorer,
    FlushDns,
}

impl Tool {
    pub const ALL: [Tool; 8] = [
        Tool::Screenshot,
        Tool::Record,
        Tool::PickColor,
        Tool::Unlock,
        Tool::CleanTemp,
        Tool::EmptyBin,
        Tool::RestartExplorer,
        Tool::FlushDns,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tool::Screenshot => "Screenshot",
            Tool::Record => "Record",
            Tool::PickColor => "Pick colour",
            Tool::Unlock => "File unlocker",
            Tool::CleanTemp => "Clean temp",
            Tool::EmptyBin => "Empty bin",
            Tool::RestartExplorer => "Fix taskbar",
            Tool::FlushDns => "Flush DNS",
        }
    }

    /// Asks for a second click first.
    pub fn needs_confirm(self) -> bool {
        matches!(self, Tool::EmptyBin | Tool::RestartExplorer)
    }
}

/// Everything a click on one of the tabs can ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HubAction {
    Page(Page),
    /// End every process of the task row with this id.
    EndTask(u64),
    SortByMemory(bool),
    OpenRustTm,
    ClipCopy(u64),
    ClipPaste(u64),
    ClipPin(u64),
    ClipDelete(u64),
    ClipClear,
    Tool(Tool),
    /// Start a countdown (minutes); 0 cancels it.
    Timer(u32),
    Volume(u8),
    Mute,
    MicMute,
    /// Louder or quieter by this much (the wheel over the dock).
    VolumeBy(i8),
    NextOutput,
    /// The volume of each app.
    MixOpen,
    MixBack,
    AppVolume(u64, u8),
    AppMute(u64),
    Brightness(u8),
    Wifi,
    /// Windows' settings for the cable.
    Ethernet,
    Bluetooth,
    DarkMode,
    KeepAwake,
    PowerMode,
    SearchOpen(usize),
    /// Months forward (or back).
    CalMonth(i8),
    CalToday,
    /// Choose this day of the month shown.
    CalDay(u8),
    CalNew,
    CalEdit(u64),
    CalField(Field),
    /// Move the draft's time by this many minutes.
    CalTime(i16),
    CalSave,
    CalCancel,
    CalDelete(u64),
    /// The Wi-Fi panel (inside Controls). Networks go by the id of their name.
    WifiOpen,
    WifiBack,
    WifiScan,
    /// A click on a network: join it, ask for its password, or show its details.
    WifiPick(u64),
    WifiInfo(u64),
    WifiDrop,
    WifiForget(u64),
    /// Join by itself when in range, or not.
    WifiAuto(u64),
    WifiShare(u64),
    WifiHidden,
    WifiField(WifiField),
    WifiShow,
    WifiKeep,
    WifiJoin,
    WifiCopyKey,
    /// Copy one line of the details.
    WifiCopy(u8),
    WifiHotspot,
    WifiShareHotspot,
    WifiSettings,
    WifiLocation,
}

impl HubAction {
    /// Destructive: the first click arms it, the second one (within 3 s) does it.
    pub fn needs_confirm(self) -> bool {
        match self {
            HubAction::EndTask(_) | HubAction::ClipClear | HubAction::CalDelete(_) | HubAction::WifiForget(_) => true,
            HubAction::Tool(t) => t.needs_confirm(),
            _ => false,
        }
    }
}

/// All processes of one program.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskRow {
    /// Stable id of the program (hash of its file name).
    pub id: u64,
    pub name: String,
    /// Path for the icon (may be empty).
    pub exe: String,
    /// (pid, start time) of each process: a recycled pid is never ended by mistake.
    pub pids: Vec<(u32, u64)>,
    /// Percent of the whole processor.
    pub cpu: f32,
    pub mem: u64,
    pub can_end: bool,
    pub tex: Option<TextureId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKind {
    Text,
    Link,
    Color([u8; 3]),
    Image,
    Files(usize),
}

#[derive(Clone, Debug)]
pub struct ClipRow {
    pub id: u64,
    pub kind: ClipKind,
    pub preview: String,
    pub pinned: bool,
    pub age_secs: u64,
    pub tex: Option<(TextureId, Vec2)>,
}

/// What the PC is connected with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Link {
    /// Not looked yet.
    #[default]
    Unknown,
    Nothing,
    Cable,
    /// Strength, 1..=4.
    Wifi(u8),
    /// Mobile data and the like.
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Net {
    pub link: Link,
    /// The internet can be reached.
    pub online: bool,
}

impl Net {
    pub fn text(self) -> &'static str {
        match (self.link, self.online) {
            (Link::Unknown, _) => "",
            (Link::Nothing, _) => "Not connected",
            (Link::Cable, true) => "Ethernet connected",
            (Link::Cable, false) => "Ethernet, no internet",
            (Link::Wifi(_), true) => "Wi-Fi connected",
            (Link::Wifi(_), false) => "Wi-Fi, no internet",
            (Link::Other, true) => "Connected",
            (Link::Other, false) => "No internet",
        }
    }
}

/// An app that plays sound (or could at any moment).
#[derive(Clone, Debug, PartialEq)]
pub struct AppSound {
    pub id: u64,
    pub name: String,
    pub volume: f32,
    pub muted: bool,
}

/// Quick controls. `None` = this PC doesn't have it (or it isn't known yet).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Controls {
    pub volume: Option<f32>,
    pub muted: bool,
    pub output: String,
    pub outputs: usize,
    pub mic_muted: Option<bool>,
    pub brightness: Option<f32>,
    pub wifi: Option<bool>,
    /// The network it is connected to (may be empty).
    pub wifi_name: String,
    pub net: Net,
    /// Read while the volume mixer is open.
    pub apps: Vec<AppSound>,
    pub bluetooth: Option<bool>,
    pub dark: bool,
    pub power_mode: String,
}

// ---------------- Wi-Fi ----------------

/// How a network is protected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sec {
    #[default]
    Open,
    /// Open, but encrypted (OWE).
    Owe,
    Wep,
    Wpa,
    Wpa2,
    Wpa3,
    /// Signs in with an account: only Windows' own dialog can do that.
    Work,
}

impl Sec {
    pub fn label(self) -> &'static str {
        match self {
            Sec::Open => "Open, not encrypted",
            Sec::Owe => "Open, encrypted",
            Sec::Wep => "WEP (outdated)",
            Sec::Wpa => "WPA (outdated)",
            Sec::Wpa2 => "WPA2",
            Sec::Wpa3 => "WPA3",
            Sec::Work => "Work or school account",
        }
    }

    pub fn needs_key(self) -> bool {
        matches!(self, Sec::Wep | Sec::Wpa | Sec::Wpa2 | Sec::Wpa3)
    }

    /// Can this be a password of such a network?
    pub fn key_ok(self, k: &str) -> bool {
        let hex = |n: usize| k.len() == n && k.bytes().all(|b| b.is_ascii_hexdigit());
        match self {
            Sec::Wep => matches!(k.len(), 5 | 13) || hex(10) || hex(26),
            Sec::Wpa3 => (1..=63).contains(&k.len()),
            _ => (8..=63).contains(&k.len()) && k.bytes().all(|b| (32..127).contains(&b)) || hex(64),
        }
    }
}

pub const GHZ_2: u8 = 1;
pub const GHZ_5: u8 = 2;
pub const GHZ_6: u8 = 4;

/// "2.4 / 5 GHz"
pub fn bands_text(b: u8) -> String {
    let v: Vec<&str> = [(GHZ_2, "2.4"), (GHZ_5, "5"), (GHZ_6, "6")].iter().filter(|x| b & x.0 != 0).map(|x| x.1).collect();
    if v.is_empty() { String::new() } else { format!("{} GHz", v.join(" / ")) }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WifiNet {
    pub id: u64,
    pub name: String,
    /// 0..=100
    pub signal: u8,
    pub sec: Sec,
    pub saved: bool,
    /// Joins by itself when in range.
    pub auto: bool,
    pub connected: bool,
    pub in_range: bool,
    pub bands: u8,
    /// Why the last try to join it failed.
    pub error: String,
}

/// The connection in use.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WifiLink {
    pub ip: String,
    pub gateway: String,
    pub dns: String,
    pub mac: String,
    /// Mbps the card and the router have agreed on.
    pub down: u32,
    pub up: u32,
    /// "Wi-Fi 6"
    pub standard: String,
    pub band: u8,
    pub channel: u32,
}

impl WifiLink {
    /// (what, value) for the details, in order; unknown ones are left out.
    pub fn lines(&self) -> Vec<(&'static str, String)> {
        let speed = match (self.down, self.up) {
            (0, 0) => String::new(),
            (d, u) if d == u => format!("{d} Mbps"),
            (d, u) => format!("{d} Mbps down, {u} up"),
        };
        let band = bands_text(self.band);
        let band = if self.channel > 0 { format!("{band}, channel {}", self.channel) } else { band };
        let all = [
            ("IP address", self.ip.clone()),
            ("Router", self.gateway.clone()),
            ("DNS", self.dns.clone()),
            ("Link speed", speed),
            ("Band", band),
            ("Standard", self.standard.clone()),
            ("MAC address", self.mac.clone()),
        ];
        all.into_iter().filter(|l| !l.1.is_empty()).collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hotspot {
    pub on: bool,
    pub busy: bool,
    pub name: String,
    pub clients: u32,
}

/// Name, password and QR code of a network, while they are on screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Share {
    pub name: String,
    /// `None`: Windows only gives it to an administrator.
    pub key: Option<String>,
    pub open: bool,
    /// Side in modules, and which ones are dark.
    pub qr: Option<(usize, Vec<bool>)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wifi {
    /// Read at least once.
    pub ready: bool,
    pub adapter: bool,
    pub on: bool,
    /// Windows hides networks from apps that may not know the location.
    pub denied: bool,
    /// Windows is asking the user about that right now.
    pub asking: bool,
    pub scanning: bool,
    /// The network being joined.
    pub busy: Option<u64>,
    pub nets: Vec<WifiNet>,
    pub link: Option<WifiLink>,
    pub hotspot: Option<Hotspot>,
    pub share: Option<Share>,
}

impl Wifi {
    pub fn net(&self, id: u64) -> Option<&WifiNet> {
        self.nets.iter().find(|n| n.id == id)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WifiView {
    #[default]
    Closed,
    List,
    /// Asks for the password.
    Key(u64),
    Hidden,
    Info(u64),
    Share,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WifiField {
    Name,
    #[default]
    Key,
}

/// What is being typed or shown in the panel.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WifiForm {
    pub view: WifiView,
    pub name: TextBox,
    pub key: TextBox,
    pub field: WifiField,
    /// Password readable.
    pub show: bool,
    pub auto: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoundKind {
    App,
    Window,
    Setting,
    Folder,
    File,
    Calc,
    Web,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub kind: FoundKind,
    pub title: String,
    pub sub: String,
    /// What opening it uses: a path / URL / shell target, a window handle, or text to copy.
    pub target: String,
    pub score: f32,
    pub tex: Option<TextureId>,
}

/// What the tabs show this frame.
#[derive(Clone, Copy)]
pub struct HubView<'a> {
    pub tasks: &'a [TaskRow],
    pub by_memory: bool,
    pub clips: &'a [ClipRow],
    pub clip_on: bool,
    pub controls: &'a Controls,
    pub awake: bool,
    /// Seconds left on the countdown.
    pub timer: Option<u64>,
    pub query: &'a str,
    /// The search box has the keyboard: the island stays open without the pointer on it.
    pub typing: bool,
    pub found: &'a [Found],
    pub selected: usize,
    pub indexing: bool,
    pub calendar: Option<&'a Calendar>,
    /// The volume mixer is open (inside Controls).
    pub mixer: bool,
    pub wifi: &'a Wifi,
    pub wifi_form: &'a WifiForm,
    /// Short result message ("Copied", "Freed 120 MB" …).
    pub note: Option<&'a str>,
}

impl Default for HubView<'_> {
    fn default() -> Self {
        static NONE: std::sync::LazyLock<(Controls, Wifi, WifiForm)> = std::sync::LazyLock::new(Default::default);
        HubView {
            tasks: &[],
            by_memory: false,
            clips: &[],
            clip_on: true,
            controls: &NONE.0,
            awake: false,
            timer: None,
            query: "",
            typing: false,
            found: &[],
            selected: 0,
            indexing: false,
            calendar: None,
            mixer: false,
            wifi: &NONE.1,
            wifi_form: &NONE.2,
            note: None,
        }
    }
}

pub fn fmt_age(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

pub fn fmt_mem(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{mb:.0} MB") }
}

pub fn fmt_left(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}
