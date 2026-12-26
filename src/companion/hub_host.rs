//! Host side of the island's tabs: owns the workers (tasks, clipboard, controls, search),
//! the search box's text and the countdown, and turns clicks into work for them.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;

use super::clips::{self, ClipCmd, Clips};
use super::controls::{self, CtlCmd};
use super::hub::*;
use super::reminders::{Calendar, Date, Field, MAX_NOTE, MAX_TITLE, Reminder, TextBox};
use super::search::{self, SearchCmd, SearchOut};
use super::tasks::{self, TaskCmd};
use super::wifi::{self, WifiCmd};
use super::{text, tools};

/// How long a short result message stays.
const NOTE: Duration = Duration::from_millis(3500);

/// What the host window has to do after an action (outside the app borrow).
pub enum Next {
    None,
    /// Give the search box the keyboard.
    Focus,
    /// Give the keyboard back to the app that had it.
    Unfocus,
    /// The same, but the island may stay open (a reminder was saved or cancelled).
    Release,
    OpenRustTm,
    PickColor,
    /// Close the island (something else wants the screen).
    Collapse,
    /// Open a search result.
    Open(Box<Found>, How),
}

/// The way a search result is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Normal,
    /// Show it in its folder.
    Folder,
    Admin,
}

type Note = Arc<Mutex<Option<(String, Instant)>>>;

pub struct Hub {
    host: HWND,
    tasks: Arc<Mutex<Vec<TaskRow>>>,
    tasks_tx: Sender<TaskCmd>,
    clips: Clips,
    clip_tx: Sender<ClipCmd>,
    clip_on: bool,
    controls: Arc<Mutex<Controls>>,
    ctl_tx: Sender<CtlCmd>,
    wifi: Arc<Mutex<Wifi>>,
    wifi_tx: Sender<WifiCmd>,
    form: WifiForm,
    mixer: bool,
    out: Arc<Mutex<SearchOut>>,
    search_tx: Sender<SearchCmd>,
    note: Note,
    /// The tab on screen (`None` = the island is closed).
    active: Option<Page>,
    by_memory: bool,
    awake: bool,
    pub timer: Option<Instant>,
    query: String,
    /// First half of a character outside the BMP.
    high: Option<u16>,
    selected: usize,
    pub typing: bool,
    /// Enter was pressed before the results for the text were in (true = with Ctrl).
    enter: Option<How>,
    cal: Arc<Calendar>,
    /// Local date and minutes after midnight, as of the last second.
    now: (Date, u16),
}

/// One frame's copy of what the open tab shows.
#[derive(Default)]
pub struct Snap {
    pub tasks: Vec<TaskRow>,
    pub clips: Vec<(ClipRow, Option<Arc<Vec<u8>>>)>,
    pub clip_rows: Vec<ClipRow>,
    pub controls: Controls,
    wifi: Wifi,
    form: WifiForm,
    mixer: bool,
    pub found: Vec<Found>,
    pub query: String,
    calendar: Option<Arc<Calendar>>,
    pub note: Option<String>,
    pub note_until: Option<Instant>,
    indexing: bool,
    by_memory: bool,
    clip_on: bool,
    awake: bool,
    timer: Option<u64>,
    typing: bool,
    selected: usize,
}

impl Snap {
    pub fn view(&self) -> HubView<'_> {
        HubView {
            tasks: &self.tasks,
            by_memory: self.by_memory,
            clips: &self.clip_rows,
            clip_on: self.clip_on,
            controls: &self.controls,
            awake: self.awake,
            timer: self.timer,
            query: &self.query,
            typing: self.typing,
            found: &self.found,
            selected: self.selected,
            indexing: self.indexing,
            calendar: self.calendar.as_deref(),
            mixer: self.mixer,
            wifi: &self.wifi,
            wifi_form: &self.form,
            note: self.note.as_deref(),
        }
    }

    pub fn needs_cjk(&self) -> bool {
        text::needs_cjk(&self.query)
            || self.tasks.iter().any(|t| text::needs_cjk(&t.name))
            || self.found.iter().any(|f| text::needs_cjk(&f.title) || text::needs_cjk(&f.sub))
            || self.clips.iter().any(|c| text::needs_cjk(&c.0.preview))
            || text::needs_cjk(&self.controls.output)
            || text::needs_cjk(&self.controls.wifi_name)
            || self.controls.apps.iter().any(|a| text::needs_cjk(&a.name))
            || text::needs_cjk(&self.form.name.text)
            || self.wifi.nets.iter().any(|n| text::needs_cjk(&n.name))
            || self.calendar.as_ref().is_some_and(|c| {
                c.on(c.day).any(|r| text::needs_cjk(&r.title) || text::needs_cjk(&r.note))
                    || c.draft.as_ref().is_some_and(|d| text::needs_cjk(&d.title.text) || text::needs_cjk(&d.note.text))
            })
    }
}

impl Hub {
    /// `notify` asks the host for a redraw; it is called from the worker threads.
    pub fn new(host: HWND, clip_on: bool, notify: impl Fn() + Clone + Send + Sync + 'static) -> Self {
        let note: Note = Arc::default();
        let noter = || {
            let (n, f) = (note.clone(), notify.clone());
            move |t: String| {
                if let Ok(mut g) = n.lock() {
                    *g = Some((t, Instant::now()));
                }
                f();
            }
        };
        let tasks: Arc<Mutex<Vec<TaskRow>>> = Arc::default();
        let clips: Clips = Arc::default();
        let controls: Arc<Mutex<Controls>> = Arc::default();
        let wifi: Arc<Mutex<Wifi>> = Arc::default();
        let out: Arc<Mutex<SearchOut>> = Arc::default();
        Self {
            host,
            tasks_tx: tasks::spawn(tasks.clone(), notify.clone(), noter()),
            tasks,
            clip_tx: clips::spawn(host.0 as isize, clip_on, clips.clone(), notify.clone(), noter()),
            clips,
            clip_on,
            ctl_tx: controls::spawn(controls.clone(), notify.clone(), noter()),
            controls,
            wifi_tx: wifi::spawn(wifi.clone(), notify.clone(), noter()),
            wifi,
            form: WifiForm::default(),
            mixer: false,
            search_tx: search::spawn(out.clone(), notify.clone()),
            out,
            note,
            active: None,
            by_memory: false,
            awake: false,
            timer: None,
            query: String::new(),
            high: None,
            selected: 0,
            typing: false,
            enter: None,
            cal: Arc::new(Calendar::load()),
            now: Default::default(),
        }
    }

    pub fn say(&self, t: &str) {
        if let Ok(mut g) = self.note.lock() {
            *g = Some((t.to_string(), Instant::now()));
        }
    }

    pub fn active(&self) -> Option<Page> {
        self.active
    }

    /// The tab on screen changed: only its worker keeps running.
    pub fn set_active(&mut self, page: Option<Page>) -> bool {
        if page == self.active {
            return false;
        }
        let old = std::mem::replace(&mut self.active, page);
        for (p, on) in [(old, false), (page, true)] {
            match p {
                Some(Page::Tasks) => {
                    let _ = self.tasks_tx.send(TaskCmd::Watch(on));
                }
                Some(Page::Controls) => {
                    let _ = self.ctl_tx.send(CtlCmd::Watch(on));
                    if !on {
                        self.mixer = false;
                        self.close_wifi();
                    }
                }
                Some(Page::Search) if on => {
                    let _ = self.search_tx.send(SearchCmd::Open);
                }
                Some(Page::Calendar) => self.typing = false,
                Some(Page::Search) => {
                    self.set_query(String::new());
                    self.typing = false;
                }
                _ => {}
            }
        }
        true
    }

    pub fn clipboard_changed(&self) {
        if self.clip_on {
            let _ = self.clip_tx.send(ClipCmd::Changed);
        }
    }

    pub fn set_clip_on(&mut self, on: bool) {
        if on != self.clip_on {
            self.clip_on = on;
            let _ = self.clip_tx.send(ClipCmd::Enable(on));
        }
    }

    pub fn copy_text(&self, t: String) {
        self.say(&format!("Copied {t}"));
        let _ = self.clip_tx.send(ClipCmd::SetText(t));
    }

    pub fn act(&mut self, a: HubAction) -> Next {
        let clip = |c| {
            let _ = self.clip_tx.send(c);
            Next::None
        };
        match a {
            HubAction::Page(Page::Search) => return Next::Focus,
            HubAction::Page(Page::Calendar) if self.cal.draft.is_some() => return Next::Focus,
            HubAction::Page(Page::Controls) if self.mixer => self.show_mixer(false),
            // The open tab clicked again: from the Wi-Fi panel back to the switches.
            HubAction::Page(Page::Controls) if self.form.view != WifiView::Closed => {
                let typing = self.typing;
                self.close_wifi();
                return if typing { Next::Release } else { Next::None };
            }
            HubAction::Page(_) => return if self.typing { Next::Unfocus } else { Next::None },
            HubAction::EndTask(id) => {
                if let Some(t) = self.tasks.lock().ok().and_then(|t| t.iter().find(|t| t.id == id).cloned())
                    && t.can_end
                {
                    let _ = self.tasks_tx.send(TaskCmd::End(t.pids, t.name));
                }
            }
            HubAction::SortByMemory(m) => self.by_memory = m,
            HubAction::OpenRustTm => return Next::OpenRustTm,
            HubAction::ClipCopy(id) => return clip(ClipCmd::Copy(id)),
            HubAction::ClipPaste(id) => return clip(ClipCmd::Paste(id)),
            HubAction::ClipPin(id) => return clip(ClipCmd::Pin(id)),
            HubAction::ClipDelete(id) => return clip(ClipCmd::Delete(id)),
            HubAction::ClipClear => return clip(ClipCmd::Clear),
            HubAction::Tool(Tool::PickColor) => return Next::PickColor,
            HubAction::Tool(t) => {
                let (n, h) = (self.note.clone(), self.host.0 as isize);
                tools::run(t, move |s| {
                    if let Ok(mut g) = n.lock() {
                        *g = Some((s, Instant::now()));
                    }
                    super::host::hub_changed(h);
                });
                if matches!(t, Tool::Screenshot | Tool::Record | Tool::Unlock) {
                    return Next::Collapse;
                }
            }
            HubAction::Timer(0) => self.timer = None,
            HubAction::Timer(m) => self.timer = Some(Instant::now() + Duration::from_secs(m as u64 * 60)),
            HubAction::KeepAwake => {
                self.awake = !self.awake;
                tools::keep_awake(self.awake);
            }
            HubAction::CalMonth(n) => {
                let c = Arc::make_mut(&mut self.cal);
                c.day = c.day.add_months(n as i32);
            }
            HubAction::CalToday => {
                let c = Arc::make_mut(&mut self.cal);
                c.day = c.today;
            }
            HubAction::CalDay(d) => Arc::make_mut(&mut self.cal).day.d = d,
            HubAction::CalNew => {
                Arc::make_mut(&mut self.cal).begin(self.now.1);
                return Next::Focus;
            }
            HubAction::CalEdit(id) => {
                Arc::make_mut(&mut self.cal).edit(id);
                return Next::Focus;
            }
            HubAction::CalField(x) => {
                if let Some(d) = Arc::make_mut(&mut self.cal).draft.as_mut() {
                    d.field = x;
                }
                return Next::Focus;
            }
            HubAction::CalTime(by) => {
                if let Some(d) = Arc::make_mut(&mut self.cal).draft.as_mut() {
                    d.time = (d.time as i32 + by as i32).rem_euclid(1440) as u16;
                }
            }
            HubAction::CalSave => return self.save_draft(),
            HubAction::CalCancel => {
                Arc::make_mut(&mut self.cal).draft = None;
                return Next::Release;
            }
            HubAction::CalDelete(id) => {
                Arc::make_mut(&mut self.cal).delete(id);
                self.store("Reminder deleted");
                return Next::Release;
            }
            HubAction::SearchOpen(i) => return self.open(i, if super::host::ctrl_shift() { How::Admin } else { How::Normal }),
            HubAction::MixOpen => self.show_mixer(true),
            HubAction::MixBack => self.show_mixer(false),
            HubAction::Ethernet => crate::sys::winutil::open_url("ms-settings:network-ethernet"),
            HubAction::WifiOpen
            | HubAction::WifiBack
            | HubAction::WifiScan
            | HubAction::WifiPick(_)
            | HubAction::WifiInfo(_)
            | HubAction::WifiDrop
            | HubAction::WifiForget(_)
            | HubAction::WifiAuto(_)
            | HubAction::WifiShare(_)
            | HubAction::WifiHidden
            | HubAction::WifiField(_)
            | HubAction::WifiShow
            | HubAction::WifiKeep
            | HubAction::WifiJoin
            | HubAction::WifiCopyKey
            | HubAction::WifiCopy(_)
            | HubAction::WifiHotspot
            | HubAction::WifiShareHotspot
            | HubAction::WifiSettings
            | HubAction::WifiLocation => return self.wifi_act(a),
            _ => {
                let _ = self.ctl_tx.send(CtlCmd::Do(a));
            }
        }
        Next::None
    }

    fn show_mixer(&mut self, on: bool) {
        self.mixer = on;
        let _ = self.ctl_tx.send(CtlCmd::Mixer(on));
    }

    /// The volume as last read or set, and whether it is muted.
    pub fn volume(&self) -> Option<(u8, bool)> {
        let c = self.controls.lock().ok()?;
        Some(((c.volume? * 100.0).round() as u8, c.muted))
    }

    // ---------------- Wi-Fi ----------------

    fn close_wifi(&mut self) {
        if self.form.view != WifiView::Closed {
            self.form = WifiForm::default();
            self.typing = false;
            let _ = self.wifi_tx.send(WifiCmd::Watch(false));
        }
    }

    /// Show another part of the panel; what was typed is forgotten.
    fn wifi_view(&mut self, view: WifiView) {
        if self.form.view == WifiView::Share {
            let _ = self.wifi_tx.send(WifiCmd::Unshare);
        }
        self.form = WifiForm { view, auto: true, ..Default::default() };
    }

    fn wifi_act(&mut self, a: HubAction) -> Next {
        let send = |c| {
            let _ = self.wifi_tx.send(c);
        };
        let form = matches!(self.form.view, WifiView::Key(_) | WifiView::Hidden);
        match a {
            HubAction::WifiOpen => {
                send(WifiCmd::Watch(true));
                self.wifi_view(WifiView::List);
            }
            HubAction::WifiBack => {
                if self.form.view == WifiView::List {
                    self.close_wifi();
                } else {
                    self.wifi_view(WifiView::List);
                }
                if form {
                    return Next::Release;
                }
            }
            HubAction::WifiScan => send(WifiCmd::Scan),
            HubAction::WifiPick(id) => {
                let Some((n, busy)) = self.wifi.lock().ok().and_then(|w| w.net(id).cloned().map(|n| (n, w.busy.is_some()))) else { return Next::None };
                if n.connected || !n.in_range {
                    self.wifi_view(WifiView::Info(id));
                } else if busy {
                    self.say("Still connecting to another network");
                } else if n.saved && !n.error.starts_with("Wrong") || !n.sec.needs_key() && n.sec != Sec::Work {
                    // Strangers' open networks are only joined when asked to.
                    send(WifiCmd::Join { id, key: None, auto: false });
                    self.wifi_view(WifiView::List);
                } else if n.sec == Sec::Work {
                    self.say("This one signs in with an account: use Windows' list");
                    crate::sys::winutil::open_url("ms-availablenetworks:");
                } else {
                    self.wifi_view(WifiView::Key(id));
                    return Next::Focus;
                }
            }
            HubAction::WifiInfo(id) => self.wifi_view(WifiView::Info(id)),
            HubAction::WifiDrop => {
                send(WifiCmd::Drop);
                self.wifi_view(WifiView::List);
            }
            HubAction::WifiForget(id) => {
                send(WifiCmd::Forget(id));
                self.wifi_view(WifiView::List);
            }
            HubAction::WifiAuto(id) => send(WifiCmd::Auto(id)),
            HubAction::WifiShare(id) => {
                self.wifi_view(WifiView::Share);
                let _ = self.wifi_tx.send(WifiCmd::Share(id));
            }
            HubAction::WifiShareHotspot => {
                self.wifi_view(WifiView::Share);
                let _ = self.wifi_tx.send(WifiCmd::ShareHotspot);
            }
            HubAction::WifiHidden => {
                self.wifi_view(WifiView::Hidden);
                self.form.field = WifiField::Name;
                return Next::Focus;
            }
            HubAction::WifiField(f) => {
                self.form.field = f;
                return Next::Focus;
            }
            HubAction::WifiShow => {
                self.form.show = !self.form.show;
                return if form { Next::Focus } else { Next::None };
            }
            HubAction::WifiKeep => {
                self.form.auto = !self.form.auto;
                return Next::Focus;
            }
            HubAction::WifiJoin => return self.join(),
            HubAction::WifiCopyKey => {
                if let Some(k) = self.wifi.lock().ok().and_then(|w| w.share.as_ref().and_then(|s| s.key.clone())) {
                    let _ = self.clip_tx.send(ClipCmd::SetSecret(k));
                    self.say("Password copied, not kept in the history");
                }
            }
            HubAction::WifiCopy(i) => {
                if let Some((_, v)) = self.wifi.lock().ok().and_then(|w| w.link.as_ref().and_then(|l| l.lines().into_iter().nth(i as usize))) {
                    self.copy_text(v);
                }
            }
            HubAction::WifiHotspot => send(WifiCmd::Hotspot),
            HubAction::WifiSettings => crate::sys::winutil::open_url("ms-settings:network-wifi"),
            HubAction::WifiLocation => crate::sys::winutil::open_url("ms-settings:privacy-location"),
            _ => {}
        }
        Next::None
    }

    /// Enter, or the Join button.
    fn join(&mut self) -> Next {
        let key = std::mem::take(&mut self.form.key.text);
        self.form.key.caret = 0;
        let (cmd, sec) = match self.form.view {
            WifiView::Key(id) => {
                let sec = self.wifi.lock().ok().and_then(|w| w.net(id).map(|n| n.sec)).unwrap_or(Sec::Wpa2);
                (WifiCmd::Join { id, key: Some(key.clone()), auto: self.form.auto }, sec)
            }
            WifiView::Hidden => {
                let name = self.form.name.text.trim().to_string();
                if name.is_empty() || name.len() > 32 {
                    self.say(if name.is_empty() { "Type the network's name" } else { "That name is too long for Wi-Fi" });
                    self.form.key = TextBox::new(&key);
                    self.form.field = WifiField::Name;
                    return Next::Focus;
                }
                let sec = if key.is_empty() { Sec::Open } else { Sec::Wpa2 };
                (WifiCmd::JoinHidden { name, key: key.clone(), auto: self.form.auto }, sec)
            }
            _ => return Next::None,
        };
        if sec.needs_key() && !sec.key_ok(&key) {
            self.say(match sec {
                Sec::Wep => "A WEP key has 5 or 13 characters (or 10 or 26 digits)",
                Sec::Wpa3 => "Type the password",
                _ => "The password has at least 8 characters",
            });
            self.form.key = TextBox::new(&key);
            self.form.field = WifiField::Key;
            return Next::Focus;
        }
        let _ = self.wifi_tx.send(cmd);
        self.wifi_view(WifiView::List);
        Next::Release
    }

    fn wifi_char(&mut self, unit: u16) {
        let paste = (unit == 0x16).then(|| clips::paste_text(self.host)).flatten();
        let typed = self.decode(unit);
        if !matches!(self.form.view, WifiView::Key(_) | WifiView::Hidden) {
            return;
        }
        let (b, max) = if self.form.field == WifiField::Name { (&mut self.form.name, 32) } else { (&mut self.form.key, 64) };
        match unit {
            0x08 => b.backspace(),
            0x7F => b.delete_word(),
            0x16 => {
                if let Some(t) = paste {
                    let t: String = t.trim_matches(['\r', '\n']).chars().filter(|c| !c.is_control()).collect();
                    b.insert(&t, max);
                }
            }
            _ => {
                if let Some(s) = typed {
                    b.insert(&s, max);
                }
            }
        }
    }

    fn wifi_key(&mut self, vk: u16) -> Next {
        let hidden = self.form.view == WifiView::Hidden;
        let b = if self.form.field == WifiField::Name { &mut self.form.name } else { &mut self.form.key };
        match vk {
            0x25 => b.left(),
            0x27 => b.right(),
            0x24 => b.home(),
            0x23 => b.end(),
            0x2E => b.delete(),
            0x09 if hidden => self.form.field = if self.form.field == WifiField::Name { WifiField::Key } else { WifiField::Name },
            0x0D if hidden && self.form.field == WifiField::Name => self.form.field = WifiField::Key,
            0x0D => return self.join(),
            0x1B => return self.wifi_act(HubAction::WifiBack),
            _ => {}
        }
        Next::None
    }

    // ---------------- calendar ----------------

    fn store(&self, done: &str) {
        self.say(if self.cal.save() { done } else { "Couldn't save the reminders file" });
    }

    fn save_draft(&mut self) -> Next {
        match Arc::make_mut(&mut self.cal).commit(self.now) {
            Ok(()) => {
                self.store("Reminder saved");
                Next::Release
            }
            Err(e) => {
                self.say(e);
                Next::None
            }
        }
    }

    /// Called every second with the local date and time: reminders that are due now.
    pub fn clock(&mut self, now: (Date, u16)) -> Vec<Reminder> {
        if self.now == now {
            return Vec::new();
        }
        self.now = now;
        Arc::make_mut(&mut self.cal).set_today(now.0);
        let due = Arc::make_mut(&mut self.cal).due(now);
        if let Some(r) = due.first() {
            if self.cal.draft.is_none() {
                Arc::make_mut(&mut self.cal).day = r.date;
            }
            let _ = self.cal.save();
            self.say(&format!("Reminder: {}", r.title));
        }
        due
    }

    fn cal_char(&mut self, unit: u16) {
        let paste = (unit == 0x16).then(|| clips::paste_text(self.host)).flatten();
        let typed = self.decode(unit);
        let Some(d) = Arc::make_mut(&mut self.cal).draft.as_mut() else { return };
        let (b, max, multi) = match d.field {
            Field::Title => (&mut d.title, MAX_TITLE, false),
            Field::Note => (&mut d.note, MAX_NOTE, true),
        };
        match unit {
            0x08 => b.backspace(),
            0x7F => b.delete_word(),
            0x16 => {
                if let Some(t) = paste {
                    let t: String = t.replace("\r\n", "\n").chars().map(|c| if c.is_control() && !(multi && c == '\n') { ' ' } else { c }).collect();
                    b.insert(&t, max);
                }
            }
            _ => {
                if let Some(s) = typed {
                    b.insert(&s, max);
                }
            }
        }
    }

    fn cal_key(&mut self, vk: u16, ctrl: bool) -> Next {
        let Some(d) = Arc::make_mut(&mut self.cal).draft.as_mut() else { return Next::None };
        let b = if d.field == Field::Title { &mut d.title } else { &mut d.note };
        match vk {
            0x25 => b.left(),
            0x27 => b.right(),
            0x24 => b.home(),
            0x23 => b.end(),
            0x2E => b.delete(),
            0x09 => d.field = if d.field == Field::Title { Field::Note } else { Field::Title },
            0x0D if ctrl || d.field == Field::Title => return self.save_draft(),
            0x0D => b.insert("\n", MAX_NOTE),
            0x1B => {
                Arc::make_mut(&mut self.cal).draft = None;
                return Next::Release;
            }
            _ => {}
        }
        Next::None
    }

    /// A typed character; `None` for control keys and the first half of a pair.
    fn decode(&mut self, unit: u16) -> Option<String> {
        match unit {
            0..0x20 | 0x7F => None,
            0xD800..=0xDBFF => {
                self.high = Some(unit);
                None
            }
            _ => {
                let units = [self.high.take().unwrap_or(0), unit];
                let from = usize::from(units[0] == 0);
                Some(String::from_utf16_lossy(&units[from..]))
            }
        }
    }

    // ---------------- search box ----------------

    fn set_query(&mut self, q: String) {
        if q != self.query {
            self.query = q;
            self.selected = 0;
            self.enter = None;
            let _ = self.search_tx.send(SearchCmd::Query(self.query.clone()));
        }
    }

    /// The search result in this row.
    pub fn found(&self, i: usize) -> Option<Found> {
        self.out.lock().ok().and_then(|o| o.found.get(i).cloned())
    }

    fn open(&mut self, i: usize, how: How) -> Next {
        let Some(f) = self.found(i) else { return Next::None };
        if matches!(f.kind, FoundKind::App | FoundKind::Setting | FoundKind::File | FoundKind::Folder) {
            let _ = self.search_tx.send(SearchCmd::Used(self.query.clone(), f.clone()));
        }
        Next::Open(Box::new(f), how)
    }

    /// New results are in (or the file list was just read).
    pub fn results(&mut self) -> Next {
        let Some((q, n)) = self.out.lock().ok().map(|o| (o.query.clone(), o.found.len())) else { return Next::None };
        self.selected = self.selected.min(n.saturating_sub(1));
        if q == self.query
            && self.typing
            && let Some(how) = self.enter.take()
        {
            return self.open(self.selected, how);
        }
        Next::None
    }

    pub fn char(&mut self, unit: u16) {
        if self.active == Some(Page::Controls) {
            return self.wifi_char(unit);
        }
        if self.active == Some(Page::Calendar) {
            return self.cal_char(unit);
        }
        match unit {
            0x08 => {
                let mut q = self.query.clone();
                q.pop();
                self.set_query(q);
            }
            // Ctrl+Backspace: the last word.
            0x7F => {
                let t = self.query.trim_end();
                let cut = t.rfind(char::is_whitespace).map_or(0, |i| i + t[i..].chars().next().map_or(1, char::len_utf8));
                self.set_query(self.query[..cut].to_string());
            }
            // Ctrl+V
            0x16 => {
                if let Some(t) = clips::paste_text(self.host) {
                    let one: String = t.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect();
                    self.set_query(format!("{}{}", self.query, one.trim()));
                }
            }
            _ => {
                if let Some(s) = self.decode(unit)
                    && self.query.chars().count() < 200
                {
                    self.set_query(format!("{}{s}", self.query));
                }
            }
        }
    }

    /// Arrow keys, Enter and Esc in the search box.
    pub fn key(&mut self, vk: u16, ctrl: bool) -> Next {
        if self.active == Some(Page::Controls) {
            return self.wifi_key(vk);
        }
        if self.active == Some(Page::Calendar) {
            return self.cal_key(vk, ctrl);
        }
        let n = self.out.lock().map_or(0, |o| o.found.len());
        let last = n.saturating_sub(1);
        match vk {
            0x26 => self.selected = if self.selected == 0 { last } else { self.selected - 1 }, // up
            0x28 | 0x09 => self.selected = if self.selected >= last { 0 } else { self.selected + 1 }, // down, Tab
            0x21 => self.selected = self.selected.saturating_sub(5),                           // page up
            0x22 => self.selected = (self.selected + 5).min(last),                             // page down
            0x0D => {
                let how = match ctrl {
                    true if super::host::ctrl_shift() => How::Admin,
                    true => How::Folder,
                    false => How::Normal,
                };
                if self.out.lock().is_ok_and(|o| o.query == self.query) {
                    return self.open(self.selected, how);
                }
                self.enter = Some(how);
            }
            0x1B => {
                if self.query.is_empty() {
                    return Next::Unfocus;
                }
                self.set_query(String::new());
            }
            _ => {}
        }
        Next::None
    }

    // ---------------- frame ----------------

    /// The countdown ran out? (Ends it.)
    pub fn timer_done(&mut self) -> bool {
        let done = self.timer.is_some_and(|t| t <= Instant::now());
        if done {
            self.timer = None;
        }
        done
    }

    pub fn snap(&self) -> Snap {
        let mut s = Snap {
            by_memory: self.by_memory,
            clip_on: self.clip_on,
            awake: self.awake,
            typing: self.typing,
            selected: self.selected,
            timer: self.timer.map(|t| t.saturating_duration_since(Instant::now()).as_secs_f64().ceil() as u64),
            ..Default::default()
        };
        if let Ok(g) = self.note.lock()
            && let Some((t, at)) = g.as_ref()
            && at.elapsed() < NOTE
        {
            s.note = Some(t.clone());
            s.note_until = Some(*at + NOTE);
        }
        match self.active {
            Some(Page::Tasks) => {
                s.tasks = self.tasks.lock().map(|g| g.clone()).unwrap_or_default();
                if self.by_memory {
                    s.tasks.sort_by(|a, b| b.mem.cmp(&a.mem).then(a.id.cmp(&b.id)));
                } else {
                    s.tasks.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.mem.cmp(&a.mem)).then(a.id.cmp(&b.id)));
                }
            }
            Some(Page::Clipboard) => {
                if let Ok(c) = self.clips.lock() {
                    s.clips = c
                        .iter()
                        .map(|c| {
                            let row = ClipRow {
                                id: c.id,
                                kind: c.kind,
                                preview: c.preview.clone(),
                                pinned: c.pinned,
                                age_secs: c.at.elapsed().as_secs(),
                                tex: None,
                            };
                            (row, c.thumb.clone())
                        })
                        .collect();
                }
            }
            Some(Page::Calendar) => s.calendar = Some(self.cal.clone()),
            Some(Page::Controls) => {
                s.controls = self.controls.lock().map(|g| g.clone()).unwrap_or_default();
                s.mixer = self.mixer;
                if self.form.view != WifiView::Closed {
                    s.wifi = self.wifi.lock().map(|g| g.clone()).unwrap_or_default();
                    s.form = self.form.clone();
                }
            }
            Some(Page::Search) => {
                s.query = self.query.clone();
                if let Ok(o) = self.out.lock() {
                    s.found = o.found.clone();
                    s.indexing = o.indexing;
                }
            }
            _ => {}
        }
        s
    }
}
