//! Plain data and commands for the open island's tabs (search, tasks, clipboard, tools,
//! controls). No Windows calls: the host fills this in, `pages.rs` draws it.

use egui::{TextureId, Vec2};

use super::reminders::{Calendar, Field};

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
    NextOutput,
    Brightness(u8),
    Wifi,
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
}

impl HubAction {
    /// Destructive: the first click arms it, the second one (within 3 s) does it.
    pub fn needs_confirm(self) -> bool {
        match self {
            HubAction::EndTask(_) | HubAction::ClipClear | HubAction::CalDelete(_) => true,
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
    pub bluetooth: Option<bool>,
    pub dark: bool,
    pub power_mode: String,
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
    /// Short result message ("Copied", "Freed 120 MB" …).
    pub note: Option<&'a str>,
}

impl Default for HubView<'_> {
    fn default() -> Self {
        static NONE: Controls = Controls {
            volume: None,
            muted: false,
            output: String::new(),
            outputs: 0,
            mic_muted: None,
            brightness: None,
            wifi: None,
            bluetooth: None,
            dark: false,
            power_mode: String::new(),
        };
        HubView {
            tasks: &[],
            by_memory: false,
            clips: &[],
            clip_on: true,
            controls: &NONE,
            awake: false,
            timer: None,
            query: "",
            typing: false,
            found: &[],
            selected: 0,
            indexing: false,
            calendar: None,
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
