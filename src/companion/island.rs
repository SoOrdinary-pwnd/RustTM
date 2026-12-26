//! Dynamic Island: a black pill that sits wherever the user put it (top centre by default).
//!
//! Collapsed (horizontal): album art + scrolling title, CPU / GPU, weather and time.
//! Collapsed (vertical, when docked to the left / right edge): a tall slim capsule with art,
//! time, weather and CPU / GPU stacked.
//! Hover to expand: art, title, a smooth progress bar, media buttons, Spotify-style synced
//! lyrics, clock, weather, CPU / GPU / RAM, the user's app shortcuts and a power menu.
//!
//! Everything moves with springs driven by real time (`ui.input().time`, which the host sets to
//! the moment the frame will be on screen), so animations look identical at any refresh rate.
//! Plain egui painting only (no Windows calls), so it can be rendered to PNG in tests.

use egui::{Color32, CursorIcon, Event, Painter, PointerButton, Pos2, Rect, Shape, Stroke, TextureId, Ui, Vec2, pos2, vec2};

use super::anim::{Spring, lerp, smoothstep};
use super::hub::{HubAction, HubView, Page};
use super::icons;
use super::look::*;
use super::pages::{self, PagesUi, SliderId};
use super::raster::{Layer, layer_shape};
use super::shapes::{self, Fill};
use super::state::{Clock, LyricsState, Stats, Track, Weather, fmt_gb, fmt_time, lyric_at, sky};

/// Transparent border kept around the pill inside the window (points).
pub const MARGIN: f32 = 2.0;
/// Album art sizes (points) the host makes textures for, in this order.
pub const ART_SIZES: [f32; 4] = [24.0, 28.0, 56.0, 64.0];
/// App icon size in the dock (points).
pub const DOCK_ICON: f32 = 24.0;

const H_COL: f32 = 36.0;
const W_VCOL: f32 = 46.0;
const W_EXP: f32 = 480.0;
const W_EXP_NARROW: f32 = 336.0;
const R_EXP: f32 = 30.0;
const TILE: f32 = 40.0;
const LYR_LINE: f32 = 24.0; // row height of one wrapped lyric row
const LYR_GAP: f32 = 8.0; // between lyric lines

#[derive(Clone, Copy, Debug, Default)]
pub struct ViewCfg {
    pub seconds: bool,
    pub h24: bool,
    pub fahrenheit: bool,
    pub weather: bool,
    pub lyrics: bool,
    pub stats: bool,
    /// Lyric lines visible at once (3–7).
    pub lyric_lines: u8,
    pub power: bool,
    /// Today's date in the closed island too.
    pub date: bool,
    /// MM/DD/YYYY instead of DD/MM/YYYY.
    pub month_first: bool,
}

#[derive(Clone, Debug)]
pub enum DockIcon {
    RustTm,
    Claude,
    Web,
    Image(TextureId),
    Generic,
}

#[derive(Clone, Debug)]
pub struct DockItem {
    pub name: String,
    pub icon: DockIcon,
}

pub struct View<'a> {
    pub clock: Clock,
    pub cfg: ViewCfg,
    pub stats: &'a Stats,
    pub track: Option<&'a Track>,
    /// Album art at [`ART_SIZES`].
    pub art: Option<[TextureId; 4]>,
    /// Lyrics of `track` (already matched to it).
    pub lyrics: Option<&'a LyricsState>,
    pub weather: Option<&'a Weather>,
    pub dock: &'a [DockItem],
    /// When this frame will be on screen (media position is extrapolated to it).
    pub at: std::time::Instant,
    /// The cursor is over the island (checked by the host against the real screen).
    pub hover: bool,
    /// The user is dragging the island around.
    pub dragging: bool,
    /// Docked to the left / right edge: vertical layout.
    pub vertical: bool,
    /// Point (window coordinates, points) the pill is pinned to, and which point of the
    /// pill that is (0,0 = top-left, 0.5,0 = top centre, 1,0.5 = right middle …).
    pub anchor: Pos2,
    pub anchor_frac: Vec2,
    /// Where the pill may go (window coordinates, inside the work area).
    pub bounds: Rect,
    /// Screen edges it grows out of like a phone's notch: left, top, right, bottom.
    pub flush: [bool; 4],
    /// Height of the work area (points): the open card is made to fit in it.
    pub screen_h: f32,
    /// Leaving (or appearing): 0 = fully here, 1 = gone.
    pub leave: f32,
    /// What the tabs show.
    pub hub: HubView<'a>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PowerAction {
    Lock,
    Sleep,
    Restart,
    ShutDown,
}

impl PowerAction {
    fn label(self) -> &'static str {
        match self {
            PowerAction::Lock => "Lock",
            PowerAction::Sleep => "Sleep",
            PowerAction::Restart => "Restart",
            PowerAction::ShutDown => "Shut down",
        }
    }
    fn needs_confirm(self) -> bool {
        matches!(self, PowerAction::Restart | PowerAction::ShutDown)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    PlayPause,
    Next,
    Prev,
    /// Open dock item `n`.
    Launch(usize),
    /// The "+" tile: add an app to the dock.
    AddShortcut,
    Power(PowerAction),
    /// Something on one of the tabs.
    Hub(HubAction),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Btn {
    Hub(HubAction),
    Slider(SliderId),
    Prev,
    Play,
    Next,
    Dock(usize),
    Add,
    Power,
    PowerItem(PowerAction),
    PowerCancel,
    Confirm(PowerAction),
    ConfirmCancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum PowerMenu {
    #[default]
    Closed,
    Open,
    Confirm(PowerAction),
}

/// The row of app tiles, the power choices and the question glide into each other.
#[derive(Clone, Copy, Debug, Default)]
struct PowerAnim {
    /// App tiles (0) or the power menu (1).
    open: Spring,
    /// In the power menu: its choices (0) or the question (1).
    ask: Spring,
    /// What the question is about (also while it fades away).
    about: Option<PowerAction>,
}

impl PowerAnim {
    fn update(&mut self, menu: PowerMenu, dt: f32) -> bool {
        let shown = self.open.value > 0.0 || self.open.target > 0.0;
        self.open.target = f32::from(u8::from(menu != PowerMenu::Closed));
        match menu {
            PowerMenu::Confirm(a) => {
                self.about = Some(a);
                self.ask.target = 1.0;
                // Straight to the question: there is nothing to come from.
                if !shown {
                    self.ask.snap(1.0);
                }
            }
            PowerMenu::Open => self.ask.target = 0.0,
            // What is there closes as it is, without the choices flashing up again.
            PowerMenu::Closed => self.ask.target = self.ask.target.round(),
        }
        let (resp, damp) = if menu == PowerMenu::Closed { (0.32, 1.0) } else { (0.42, 0.80) };
        let a = self.open.update(dt, resp, damp, 0.002);
        let b = self.ask.update(dt, 0.34, 0.95, 0.002);
        if menu == PowerMenu::Closed && !a {
            self.ask.snap(0.0);
        }
        a || b
    }

    fn snap(&mut self, menu: PowerMenu) {
        self.open.snap(0.0);
        self.ask.snap(0.0);
        self.update(menu, 0.0);
        self.open.snap(self.open.target);
        self.ask.snap(self.ask.target);
    }
}

/// What a frame wants from the host.
pub struct Output {
    pub actions: Vec<Action>,
    /// Something is moving: draw the next frame at the next vblank.
    pub animating: bool,
    /// Otherwise: seconds until the next frame is needed (None = nothing scheduled).
    pub wake: Option<f64>,
    /// The pill right now (window coordinates, points).
    pub pill: Rect,
    /// Window size needed for everything this island may grow to (points).
    pub needed: Vec2,
    /// Expanded (or expanding).
    pub expanded: bool,
    /// The open card can still be seen (it fades out while closing).
    pub card: bool,
    /// Clickable buttons (window coordinates): presses there never start a drag.
    pub hot: Vec<Rect>,
    /// Dock tiles of the user's shortcuts (index into the dock, window coordinates), for
    /// the right-click "Remove" menu.
    pub tiles: Vec<(usize, Rect)>,
    /// Search results on screen, for their right-click menu.
    pub found: Vec<(usize, Rect)>,
    pub cursor: CursorIcon,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            actions: Vec::new(),
            animating: false,
            wake: None,
            pill: Rect::NOTHING,
            needed: Vec2::ZERO,
            expanded: false,
            card: false,
            hot: Vec::new(),
            tiles: Vec::new(),
            found: Vec::new(),
            cursor: CursorIcon::Default,
        }
    }
}

#[derive(Default)]
struct LyricAnim {
    key: u64,
    focus: Spring,
}

#[derive(Default)]
pub struct IslandUi {
    expanded: bool,
    expanded_at: f64,
    /// Last time the clickable layout changed (expand, power menu …): clicks right after
    /// are ignored, so nothing fires because something moved under a resting cursor.
    layout_at: f64,
    hover_since: Option<f64>,
    leave_since: Option<f64>,
    last_t: Option<f64>,
    p: Spring,
    cw: Spring,
    ch: Spring,
    ew: Spring,
    eh: Spring,
    init: bool,
    vertical: bool,
    orient_at: f64,
    press: Option<Btn>,
    power: PowerMenu,
    power_a: PowerAnim,
    marquee_key: u64,
    marquee_t0: f64,
    lyr: LyricAnim,
    /// Optimistic play/pause state right after a click (until the media worker confirms).
    play_override: Option<(bool, f64)>,
    /// The host asked to expand right away (click on the collapsed pill).
    expand_req: bool,
    /// Seconds since the previous frame.
    dt: f32,
    /// Play state shown on the play / pause button.
    shown_playing: bool,
    /// The tabs.
    pub pages: PagesUi,
    collapsed_at: f64,
    /// Stay open this long without the pointer (seconds; set by [`Self::show_page`]).
    hold_req: f64,
    hold_until: f64,
    /// The previous frame was part of an animation.
    was_moving: bool,
    /// How much it has grown together with the screen edge, and with which.
    notch: Spring,
    notch_sides: [bool; 4],
}

impl IslandUi {
    /// Test helper: force the expanded state (no animation).
    #[allow(dead_code)]
    pub fn set_expanded(&mut self, e: bool) {
        self.expanded = e;
        self.p.snap(if e { 1.0 } else { 0.0 });
    }

    /// Expand now (the collapsed pill was clicked).
    pub fn request_expand(&mut self) {
        self.expand_req = true;
    }

    /// Collapse now, e.g. on session lock or display change.
    pub fn collapse_now(&mut self) {
        self.expanded = false;
        self.power = PowerMenu::Closed;
        self.power_a.snap(self.power);
        self.press = None;
        self.hover_since = None;
        self.leave_since = None;
        self.hold_until = 0.0;
        self.p.snap(0.0);
    }

    /// Close with the usual animation (also when the pointer is still on the island).
    pub fn close(&mut self) {
        let now = self.last_t.unwrap_or(0.0);
        self.collapse(now);
        self.hover_since = None;
        self.leave_since = None;
        self.hold_until = 0.0;
        self.expand_req = false;
    }

    /// Open the island on `page` right away (keyboard shortcut).
    pub fn open_page(&mut self, page: Page) {
        self.pages.go(page, self.last_t.unwrap_or(0.0));
        self.expand_req = true;
    }

    /// Open on `page` for a moment to show a result, without the pointer on the island.
    pub fn show_page(&mut self, page: Page) {
        self.open_page(page);
        self.hold_req = 2.5;
    }

    pub fn page(&self) -> Page {
        self.pages.page
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    /// Show the power menu straight away (tests).
    #[allow(dead_code)]
    pub fn open_power(&mut self, confirm: bool) {
        self.power = if confirm { PowerMenu::Confirm(PowerAction::ShutDown) } else { PowerMenu::Open };
        self.power_a.snap(self.power);
    }

    fn expand(&mut self, now: f64) {
        if !self.expanded {
            // Back on Home unless it was closed only a moment ago.
            if !self.expand_req && now - self.collapsed_at > 6.0 {
                self.pages.go(Page::Home, now);
            }
            self.expanded = true;
            self.power_a.snap(self.power);
            self.expanded_at = now;
            self.layout_at = now;
        }
    }

    fn collapse(&mut self, now: f64) {
        if self.expanded {
            self.expanded = false;
            self.power = PowerMenu::Closed;
            self.press = None;
            self.layout_at = now;
            self.collapsed_at = now;
            self.pages.slider = None;
            self.pages.armed = None;
        }
    }
}

/// Earliest of the repaint deadlines (seconds from now).
pub struct Wake(f64);
impl Wake {
    pub fn at(&mut self, secs: f64) {
        if secs.is_finite() && secs >= 0.0 {
            self.0 = self.0.min(secs);
        }
    }
}

pub fn snap(x: f32, ppp: f32) -> f32 {
    (x * ppp).round() / ppp
}

// ------------------------------------------------------------------------------------------
// sizes

fn time_text(v: &View) -> String {
    v.clock.time_text(v.cfg.seconds, v.cfg.h24)
}

fn has_weather(v: &View) -> bool {
    v.cfg.weather && v.weather.is_some()
}

const ART_C: f32 = 24.0;
const GAP: f32 = 12.0;
const TITLE_MAX: f32 = 200.0;

fn stat_chip_width(p: &Painter, label: &str, value: f32) -> f32 {
    let l = line(p, label, semibold(10.5), faint());
    let v = line(p, &pct(value), semibold(12.5), fg());
    l.size().x + 4.0 + v.size().x
}

/// "FPS 144" in the closed island, and its width.
fn fps_chip(p: &Painter, fps: f32) -> ([std::sync::Arc<egui::Galley>; 2], f32) {
    let g = [line(p, "FPS", semibold(10.5), faint()), line(p, &format!("{fps:.0}"), semibold(12.5), fg())];
    let w = g[0].size().x + 4.0 + g[1].size().x;
    (g, w)
}

fn right_cluster_width(p: &Painter, v: &View) -> f32 {
    let mut w = 0.0;
    let mut parts = 0;
    if v.cfg.stats {
        w += stat_chip_width(p, "CPU", v.stats.cpu) + 10.0 + stat_chip_width(p, "GPU", v.stats.gpu.unwrap_or(0.0));
        if let Some(f) = v.stats.fps {
            w += 10.0 + fps_chip(p, f).1;
        }
        parts += 1;
    }
    if let Some(wx) = v.weather.filter(|_| v.cfg.weather) {
        let tx = line(p, &temp(wx.temp_c, v.cfg.fahrenheit), semibold(13.0), fg());
        w += 18.0 + 5.0 + tx.size().x;
        parts += 1;
    }
    if v.cfg.date {
        w += line(p, &v.clock.date().text(v.cfg.month_first), semibold(13.0), dim()).size().x;
        parts += 1;
    }
    let time = line(p, &time_text(v), semibold(13.0), fg());
    w += time.size().x;
    parts += 1;
    w + (parts - 1) as f32 * (GAP * 2.0 + 1.0)
}

fn title_galley(p: &Painter, tr: &Track) -> std::sync::Arc<egui::Galley> {
    two_part(p, &tr.title, semibold(13.0), fg(), &tr.artist, regular(12.5), dim())
}

fn collapsed_size(p: &Painter, v: &View) -> Vec2 {
    if v.vertical {
        return vec2(W_VCOL, vertical_collapsed_height(v));
    }
    let right = right_cluster_width(p, v);
    let w = match v.track {
        Some(tr) => {
            let tw = title_galley(p, tr).size().x.clamp(72.0, TITLE_MAX);
            6.0 + ART_C + 10.0 + tw + 18.0 + right + 18.0
        }
        None => right + 36.0,
    };
    vec2(w.ceil(), H_COL)
}

// ---- vertical (docked to a side) collapsed capsule: blocks stacked top to bottom ----

#[derive(Clone, Copy, Debug, PartialEq)]
enum VBlock {
    Art,
    Time,
    Date,
    Divider,
    Weather,
    Fps,
    Gauge(usize),
    Gap(f32),
}

const VC_PAD: f32 = 10.0;
const VC_ART: f32 = 30.0;
const VC_GAUGE: f32 = 28.0;

fn vblock_height(b: VBlock, v: &View) -> f32 {
    match b {
        VBlock::Art => VC_ART,
        VBlock::Time => 36.0 + if v.cfg.h24 { 0.0 } else { 11.0 },
        VBlock::Date => 18.0,
        VBlock::Divider => 17.0,
        VBlock::Weather => 34.0,
        VBlock::Fps => 27.0,
        VBlock::Gauge(_) => VC_GAUGE + 13.0,
        VBlock::Gap(h) => h,
    }
}

/// What the slim vertical capsule shows, in order (measured and drawn from the same list,
/// so the capsule is always exactly as tall as its content).
fn vertical_blocks(v: &View) -> Vec<VBlock> {
    let mut b = Vec::new();
    if v.track.is_some() {
        b.push(VBlock::Art);
        b.push(VBlock::Gap(10.0));
    }
    b.push(VBlock::Time);
    if v.cfg.date {
        b.push(VBlock::Date);
    }
    if has_weather(v) {
        b.push(VBlock::Divider);
        b.push(VBlock::Weather);
    }
    if v.cfg.stats {
        b.push(VBlock::Divider);
        b.push(VBlock::Gauge(0));
        b.push(VBlock::Gap(6.0));
        b.push(VBlock::Gauge(1));
        if v.stats.fps.is_some() {
            b.push(VBlock::Gap(6.0));
            b.push(VBlock::Fps);
        }
    }
    b
}

fn vertical_collapsed_height(v: &View) -> f32 {
    VC_PAD * 2.0 + vertical_blocks(v).iter().map(|b| vblock_height(*b, v)).sum::<f32>()
}

/// Vertical positions of the expanded card's sections (relative to its top).
struct Lay {
    w: f32,
    pad: f32,
    narrow: bool,
    prog_y: f32,
    ctrl_y: f32,
    lyr: Option<(f32, f32)>,
    div_y: Option<f32>,
    info_y: f32,
    info_h: f32,
    dock_y: f32,
    h: f32,
}

const PROG_H: f32 = 22.0;
const CTRL_H: f32 = 44.0;
/// Narrow card: one stat / weather row.
const ROW_H: f32 = 24.0;
/// Narrow card: the clock row under the divider (only while music plays; otherwise the big
/// clock is at the top and isn't repeated).
const CLOCK_ROW_H: f32 = 28.0;
/// Narrow card: space between the clock / stats / weather groups.
const GROUP_GAP: f32 = 8.0;
/// Big clock when nothing plays (wide, narrow).
const BIG_CLOCK: [f32; 2] = [44.0, 40.0];

fn lyrics_height(v: &View, lines: u8) -> Option<f32> {
    if !v.cfg.lyrics || v.track.is_none() || lines == 0 {
        return None;
    }
    Some(match v.lyrics {
        Some(LyricsState::Synced(_)) => lines.clamp(3, 7) as f32 * (LYR_LINE + LYR_GAP) + 4.0,
        _ => 40.0,
    })
}

/// Groups of the info section in the narrow card: (clock row, stat rows, weather row).
fn narrow_info(v: &View) -> (bool, usize, bool) {
    (v.track.is_some(), if v.cfg.stats { 3 } else { 0 }, has_weather(v))
}

fn info_height(v: &View, narrow: bool) -> f32 {
    if narrow {
        let (clock, stats, weather) = narrow_info(v);
        let mut parts = Vec::new();
        if clock {
            parts.push(CLOCK_ROW_H);
        }
        if stats > 0 {
            parts.push(stats as f32 * ROW_H);
        }
        if weather {
            parts.push(ROW_H);
        }
        parts.iter().sum::<f32>() + parts.len().saturating_sub(1) as f32 * GROUP_GAP
    } else if v.cfg.stats || (has_weather(v) && v.track.is_some()) {
        24.0
    } else {
        0.0
    }
}

/// Tiles in the dock: the shortcuts, the "+" tile (always there) and the power button.
fn dock_count(v: &View) -> usize {
    v.dock.len() + 1 + usize::from(v.cfg.power)
}

fn tiles_per_row(w: f32) -> usize {
    (((w + 8.0) / (TILE + 8.0)).floor() as usize).max(1)
}

fn dock_height(v: &View, st: &IslandUi, w: f32, narrow: bool) -> f32 {
    match st.power {
        PowerMenu::Open => {
            if narrow { 36.0 * 3.0 + 8.0 * 2.0 } else { 40.0 }
        }
        PowerMenu::Confirm(_) => {
            if narrow { 40.0 + 10.0 + 36.0 } else { 40.0 }
        }
        PowerMenu::Closed => {
            let rows = dock_count(v).div_ceil(tiles_per_row(w));
            rows as f32 * TILE + (rows.saturating_sub(1)) as f32 * 8.0
        }
    }
}

/// Height of the big clock + date block shown when nothing plays.
fn big_clock_height(p: &Painter, v: &View, narrow: bool) -> f32 {
    let tg = line(p, &time_text(v), display(BIG_CLOCK[usize::from(narrow)]), fg());
    let dg = line(p, &v.clock.date_text(v.cfg.month_first), regular(14.0), dim());
    // The display font has generous line spacing: the glyphs sit 8 pt below the top and the
    // date tucks 4 pt into the line box.
    (tg.size().y - 8.0 - 4.0 + dg.size().y).ceil()
}

fn layout_with(p: &Painter, v: &View, st: &IslandUi, lyric_lines: u8) -> Lay {
    let narrow = v.vertical;
    let w = if narrow { W_EXP_NARROW } else { W_EXP };
    let pad = if narrow { 18.0 } else { 20.0 };
    let cw = w - pad * 2.0;
    let mut y = pad;
    let header_h = if v.track.is_some() {
        if narrow { 56.0 } else { 64.0 }
    } else if narrow {
        big_clock_height(p, v, true)
    } else {
        64.0
    };
    y += header_h;
    let (mut prog_y, mut ctrl_y) = (y, y);
    if v.track.is_some() {
        y += 16.0;
        prog_y = y;
        y += PROG_H + 4.0;
        ctrl_y = y;
        y += CTRL_H;
    }
    let lyr = lyrics_height(v, lyric_lines).map(|h| {
        y += 10.0;
        let r = (y, h);
        y += h;
        r
    });
    let info_h = info_height(v, narrow);
    let dock_h = dock_height(v, st, cw, narrow);
    let div_y = (info_h > 0.0 || dock_h > 0.0).then(|| {
        y += 14.0;
        let d = y;
        y += 1.0 + 14.0;
        d
    });
    let info_y = y;
    y += info_h;
    if info_h > 0.0 && dock_h > 0.0 {
        y += if narrow { 16.0 } else { 14.0 };
    }
    let dock_y = y;
    y += dock_h;
    y += if div_y.is_some() { pad - 2.0 } else { pad };
    Lay { w, pad, narrow, prog_y, ctrl_y, lyr, div_y, info_y, info_h, dock_y, h: y.ceil() }
}

/// Padding above the tab bar.
const TABS_PAD: f32 = 12.0;

/// Height the tab bar adds to the card.
fn tabs_chrome(_v: &View) -> f32 {
    TABS_PAD + pages::TABS_H
}

/// The tab bar sits on the side the island is pinned to, so it stays put when pages of
/// different heights are opened.
fn tabs_below(v: &View) -> bool {
    v.anchor_frac.y > 0.75
}

/// Lay the card out, then make it fit the screen: fewer lyric lines first, then none.
fn layout(p: &Painter, v: &View, st: &IslandUi) -> Lay {
    let chrome = tabs_chrome(v);
    if st.pages.page != Page::Home {
        let mut lay = layout_with(p, v, st, 0);
        lay.h = pages::page_height(lay.narrow, v.screen_h, chrome + lay.pad) + lay.pad;
        return lay;
    }
    let max_h = v.screen_h - 2.0 - chrome;
    let mut n = v.cfg.lyric_lines.clamp(3, 7);
    loop {
        let lay = layout_with(p, v, st, n);
        if lay.h <= max_h || lay.lyr.is_none() {
            return lay;
        }
        n = if n > 3 { n - 1 } else { 0 };
    }
}

/// Pill rect of `size`, pinned at the anchor and kept inside the bounds.
fn place(v: &View, size: Vec2) -> Rect {
    let min = v.anchor - vec2(v.anchor_frac.x * size.x, v.anchor_frac.y * size.y);
    let mut r = Rect::from_min_size(min, size);
    let b = v.bounds;
    let dx = if r.width() > b.width() {
        b.center().x - r.center().x
    } else if r.min.x < b.min.x {
        b.min.x - r.min.x
    } else if r.max.x > b.max.x {
        b.max.x - r.max.x
    } else {
        0.0
    };
    let dy = if r.height() > b.height() || r.min.y < b.min.y {
        b.min.y - r.min.y
    } else if r.max.y > b.max.y {
        b.max.y - r.max.y
    } else {
        0.0
    };
    r = r.translate(vec2(dx, dy));
    r
}

/// Where the island curves out into the screen edge: the corner, and the way the curve goes
/// (away from the island along the edge, and away from the edge).
fn ears(r: Rect, sides: [bool; 4]) -> Vec<(Pos2, Vec2)> {
    let [l, t, ri, b] = sides;
    let mut v = Vec::new();
    for (on, y, down) in [(t, r.min.y, 1.0), (b, r.max.y, -1.0)] {
        if on && !l {
            v.push((pos2(r.min.x, y), vec2(-1.0, down)));
        }
        if on && !ri {
            v.push((pos2(r.max.x, y), vec2(1.0, down)));
        }
    }
    for (on, x, out) in [(l, r.min.x, 1.0), (ri, r.max.x, -1.0)] {
        if on && !t {
            v.push((pos2(x, r.min.y), vec2(out, -1.0)));
        }
        if on && !b {
            v.push((pos2(x, r.max.y), vec2(out, 1.0)));
        }
    }
    v
}

// ------------------------------------------------------------------------------------------
// the frame

pub fn ui(ui: &mut Ui, st: &mut IslandUi, v: &View) -> Output {
    let mut out = Output::default();
    let now = ui.input(|i| i.time);
    let dt = st.last_t.map(|t| (now - t) as f32).unwrap_or(0.0).clamp(0.0, 0.1);
    // After a rest the last frame is long gone: start new motion from its beginning instead
    // of skipping the first tenth of a second (that made clicks look abrupt).
    let dt = if st.was_moving { dt } else { dt.min(1.0 / 120.0) };
    st.last_t = Some(now);
    st.dt = dt;
    let base = ui.painter().clone();
    let ppp = base.pixels_per_point();
    let mut wake = Wake(f64::INFINITY);
    // Theme cross-fade (~300 ms after the main app's theme changed).
    let mut moving = begin_frame();

    if let Some((_, at)) = st.play_override
        && now - at > 2.5
    {
        st.play_override = None;
    }
    if !st.init {
        st.vertical = v.vertical;
        st.orient_at = -10.0;
    }
    if st.vertical != v.vertical {
        st.vertical = v.vertical;
        st.orient_at = now;
        st.layout_at = now;
    }

    // ---- hover → expand / collapse (small delays so passing over doesn't flicker) ----
    if v.dragging || v.leave > 0.0 {
        st.collapse(now);
        st.hover_since = None;
        st.leave_since = None;
        st.expand_req = false;
    } else if st.expand_req {
        st.expand(now);
        st.hold_until = now + std::mem::take(&mut st.hold_req);
        st.expand_req = false;
    } else if v.hover || (v.hub.typing && st.expanded) || st.pages.slider.is_some() || now < st.hold_until {
        if now < st.hold_until {
            wake.at(st.hold_until - now + 0.01);
        }
        st.leave_since = None;
        let since = *st.hover_since.get_or_insert(now);
        if !st.expanded {
            if now - since >= 0.12 {
                st.expand(now);
            } else {
                wake.at(0.12 - (now - since));
            }
        }
    } else {
        st.hover_since = None;
        if st.expanded {
            let since = *st.leave_since.get_or_insert(now);
            if now - since >= 0.3 {
                st.collapse(now);
            } else {
                wake.at(0.3 - (now - since));
            }
        }
    }

    // ---- sizes & springs ----
    let col = collapsed_size(&base, v);
    let lay = layout(&base, v, st);
    let exp = vec2(lay.w, lay.h + tabs_chrome(v));
    if !st.init {
        st.init = true;
        st.cw.snap(col.x);
        st.ch.snap(col.y);
        st.ew.snap(exp.x);
        st.eh.snap(exp.y);
    }
    st.p.target = if st.expanded { 1.0 } else { 0.0 };
    let (resp, damp) = if st.expanded { (0.48, 0.78) } else { (0.40, 0.92) };
    moving |= st.p.update(dt, resp, damp, 0.0008);
    st.cw.target = col.x;
    st.ch.target = col.y;
    st.ew.target = exp.x;
    st.eh.target = exp.y;
    for s in [&mut st.cw, &mut st.ch, &mut st.ew, &mut st.eh] {
        moving |= s.update(dt, 0.42, 0.86, 0.05);
    }
    let t = st.p.value;
    let size = vec2(lerp(st.cw.value, st.ew.value, t), lerp(st.ch.value, st.eh.value, t)).max(vec2(8.0, 8.0));
    // Leaving: the pill draws itself in towards its edge of the screen.
    let gone = v.leave.clamp(0.0, 1.0);
    let size = vec2(size.x * (1.0 - 0.55 * gone), size.y * (1.0 - 0.35 * gone)).max(vec2(8.0, 8.0));
    if v.leave > 0.0 {
        moving = true;
    }
    let pill = place(v, size);
    // Corner roundness follows the main app's setting (a full capsule at the default).
    let rk = round_k();
    let col_radius = size.min_elem().min(st.cw.value.min(st.ch.value)) / 2.0 * rk.clamp(0.45, 1.0);
    let radius = lerp(col_radius, R_EXP * rk, t.clamp(0.0, 1.0)).min(size.min_elem() / 2.0);
    let flush = v.flush.contains(&true);
    if flush {
        if st.notch_sides != v.flush {
            st.notch.snap(0.0);
        }
        st.notch_sides = v.flush;
    }
    st.notch.target = if flush { 1.0 } else { 0.0 };
    moving |= st.notch.update(dt, 0.36, 0.9, 0.004);
    let notch = st.notch.value.max(0.0);
    let ear = lerp(8.0, 15.0, t.clamp(0.0, 1.0)) * rk.clamp(0.6, 1.2) * notch;
    out.pill = pill;
    out.expanded = st.expanded;
    // Room for the largest shape plus a spring overshoot.
    let big = col.max(exp).max(vec2(st.ew.value, st.eh.value));
    out.needed = (big * 1.04 + Vec2::splat(MARGIN * 2.0 + 2.0 + if flush { 40.0 } else { 0.0 })).ceil();

    // ---- background ----
    // Grown out of the edge: the body carries on past it, so that side has no corners.
    let mut body = pill;
    let past = (radius * 1.6 + 2.0) * notch;
    let [l, tp, r, b] = st.notch_sides.map(|s| if s { past } else { 0.0 });
    body.min -= vec2(l, tp);
    body.max += vec2(r, b);
    let pts = shapes::squircle(body, radius, ppp);
    let open = t;
    let mut bg = shapes::fill_convex(&pts, Fill::Color(island_bg()), ppp);
    // Same gradient as the main window; the anti-aliasing feather keeps its transparency.
    for v in &mut bg.vertices {
        if v.color.a() > 0 {
            let t = (v.pos - pill.min) / pill.size().max(egui::vec2(1.0, 1.0));
            v.color = island_bg_at(t.x, t.y, open);
        }
    }
    base.add(Shape::mesh(bg));
    // The outline stops where the curve into the edge begins.
    let mut lined = base.clip_rect().intersect(body.expand(2.0));
    let [l, tp, r, b] = st.notch_sides.map(|s| if s && notch > 0.0 { ear } else { f32::NEG_INFINITY });
    lined.min = lined.min.max(pill.min + vec2(l, tp));
    lined.max = lined.max.min(pill.max - vec2(r, b));
    base.with_clip_rect(lined).add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / ppp, ink(0.11), ppp)));
    if ear > 0.5 {
        for (c, dir) in ears(pill, st.notch_sides) {
            let at = (c - pill.min) / pill.size().max(vec2(1.0, 1.0));
            base.add(Shape::mesh(shapes::fillet(c, dir, ear, island_bg_at(at.x, at.y, open), ppp)));
        }
    }

    let painter = base.with_clip_rect(pill.shrink(0.5).intersect(base.clip_rect()));
    let orient_fade = smoothstep(0.08, 0.3, (now - st.orient_at) as f32);
    if (now - st.orient_at) < 0.3 {
        moving = true;
    }

    // ---- collapsed content ----
    let a_col = (1.0 - smoothstep(0.0, 0.35, t)) * orient_fade * (1.0 - smoothstep(0.0, 0.6, gone));
    if a_col > 0.004 {
        let mut p = painter.clone();
        p.set_opacity(a_col);
        let crect = place(v, col);
        if v.vertical {
            draw_collapsed_vertical(&p, crect, v);
        } else {
            draw_collapsed(&p, crect, v, st, now, &mut wake, &mut moving);
        }
    }

    // ---- expanded content ----
    let a_exp = smoothstep(0.45, 0.95, t) * orient_fade * (1.0 - smoothstep(0.0, 0.6, gone));
    out.card = st.expanded || a_exp > 0.004;
    let ready = st.expanded && t > 0.9 && now - st.expanded_at > 0.25 && now - st.layout_at > 0.25 && !v.dragging;
    let pointer = ui.input(|i| i.pointer.hover_pos()).filter(|_| v.hover && !v.dragging);
    let mut hits: Vec<(Btn, Rect)> = Vec::new();
    if a_exp > 0.004 {
        let mut p = painter.clone();
        p.set_opacity(a_exp);
        let erect = place(v, exp);
        let mut cx = Cx { p: &p, ppp, pointer: pointer.filter(|_| ready), press: st.press, hits: &mut hits };
        let below = tabs_below(v);
        let mut content = erect;
        let tabs_y = if below {
            content.max.y -= tabs_chrome(v);
            erect.max.y - TABS_PAD - pages::TABS_H
        } else {
            content.min.y += tabs_chrome(v);
            erect.min.y + TABS_PAD
        };
        let tabs = Rect::from_min_size(pos2(erect.min.x + TABS_PAD, tabs_y), vec2(erect.width() - 2.0 * TABS_PAD, pages::TABS_H));
        moving |= pages::draw_tabs(&mut cx, tabs, &mut st.pages, now, dt);
        if st.pages.page == Page::Home {
            draw_expanded(&mut cx, content, &lay, v, st, &mut wake, &mut moving);
        } else {
            sync_lyrics_focus(v, st, 0.0, true);
            let (top, bottom) = if below { (lay.pad, 0.0) } else { (pages::TABS_GAP, lay.pad - 4.0) };
            let area = Rect::from_min_max(
                pos2(snap(content.min.x + lay.pad, ppp), snap(content.min.y + top, ppp)),
                pos2(snap(content.max.x - lay.pad, ppp), snap(content.max.y - bottom, ppp)),
            );
            let f = pages::Frame { hub: &v.hub, stats: v.stats, narrow: lay.narrow, now, dt, h24: v.cfg.h24, month_first: v.cfg.month_first };
            pages::draw_page(&mut cx, area, &f, &mut st.pages, &mut wake, &mut moving);
        }
    } else {
        // Lyrics keep following the song while collapsed, so they're right when you look.
        sync_lyrics_focus(v, st, 0.0, true);
    }

    // ---- clicks: press and release on the same button, only once the layout is settled ----
    let hit = |q: Pos2| hits.iter().rev().find(|(_, r)| r.contains(q)).map(|(b, _)| *b);
    let events = ui.input(|i| i.events.clone());
    for e in &events {
        // Sliders follow the pointer while pressed.
        let (q, up) = match e {
            Event::PointerMoved(q) => (Some(*q), false),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } => {
                if *pressed && ready && let Some(Btn::Slider(id)) = hit(*pos) {
                    st.pages.slider = Some(id);
                }
                (Some(*pos), !*pressed)
            }
            _ => (None, false),
        };
        if let (Some(id), Some(q)) = (st.pages.slider, q) {
            if let Some(val) = st.pages.slider_value(id, q) {
                st.pages.held = Some((id, val, now));
                let pc = (val * 100.0).round() as u8;
                let a = Action::Hub(match id {
                    SliderId::Volume => HubAction::Volume(pc),
                    SliderId::Brightness => HubAction::Brightness(pc),
                    SliderId::App(app) => HubAction::AppVolume(app, pc),
                });
                if out.actions.last() != Some(&a) {
                    out.actions.push(a);
                }
                moving = true;
            }
            if up {
                st.pages.slider = None;
            }
        }
        if let Event::PointerButton { pos, button: PointerButton::Primary, pressed, .. } = e {
            if *pressed {
                st.press = if ready { hit(*pos) } else { None };
            } else if let Some(b) = st.press.take()
                && ready
                && hit(*pos) == Some(b)
            {
                st.pages.tapped(b, now);
                click(st, b, now, &mut out.actions);
                moving = true;
            }
        }
    }
    if events.iter().any(|e| matches!(e, Event::PointerGone)) {
        st.press = None;
        st.pages.slider = None;
    }
    out.hot = hits.iter().map(|(_, r)| *r).collect();
    out.found = hits.iter().filter_map(|(b, r)| if let Btn::Hub(HubAction::SearchOpen(i)) = b { Some((*i, *r)) } else { None }).collect();
    out.tiles = hits.iter().filter_map(|(b, r)| if let Btn::Dock(i) = b { Some((*i, *r)) } else { None }).collect();
    if ready && pointer.is_some_and(|q| hit(q).is_some()) {
        out.cursor = CursorIcon::PointingHand;
    }
    if !ready && st.expanded && t > 0.5 {
        // The guard ends soon: repaint then, so hover highlights appear.
        wake.at((0.26 - (now - st.expanded_at).min(now - st.layout_at)).max(0.0));
    }

    // ---- when to paint next ----
    wake.at(v.clock.until_change(v.cfg.seconds));
    out.animating = moving;
    st.was_moving = moving;
    if wake.0.is_finite() {
        out.wake = Some(wake.0);
    }
    out
}

fn click(st: &mut IslandUi, b: Btn, now: f64, actions: &mut Vec<Action>) {
    match b {
        Btn::Prev => actions.push(Action::Prev),
        Btn::Next => actions.push(Action::Next),
        Btn::Play => {
            actions.push(Action::PlayPause);
            st.play_override = Some((!st.shown_playing, now));
        }
        Btn::Slider(_) => {}
        Btn::Hub(a) => {
            if a.needs_confirm() && st.pages.armed.map(|x| x.0) != Some(a) {
                st.pages.armed = Some((a, now));
                return;
            }
            st.pages.armed = None;
            if let HubAction::EndTask(id) = a {
                st.pages.leaving.ask(id, now);
            }
            if let HubAction::Page(pg) = a
                && pg != st.pages.page
            {
                st.pages.go(pg, now);
                // Shorter guard than for expanding: tabs are often clicked in a row.
                st.layout_at = now - 0.12;
            }
            actions.push(Action::Hub(a));
        }
        Btn::Dock(i) => actions.push(Action::Launch(i)),
        Btn::Add => actions.push(Action::AddShortcut),
        Btn::Power => {
            st.power = PowerMenu::Open;
            st.layout_at = now;
        }
        Btn::PowerItem(a) => {
            if a.needs_confirm() {
                st.power = PowerMenu::Confirm(a);
                st.layout_at = now + 0.15; // a little longer before "confirm" can be clicked
            } else {
                st.power = PowerMenu::Closed;
                st.layout_at = now;
                actions.push(Action::Power(a));
            }
        }
        Btn::PowerCancel | Btn::ConfirmCancel => {
            st.power = PowerMenu::Closed;
            st.layout_at = now;
        }
        Btn::Confirm(a) => {
            st.power = PowerMenu::Closed;
            st.layout_at = now;
            actions.push(Action::Power(a));
        }
    }
}

/// Painting context for the expanded card's buttons.
pub struct Cx<'a> {
    pub p: &'a Painter,
    pub ppp: f32,
    /// Pointer, only while clicks are allowed.
    pub pointer: Option<Pos2>,
    pub press: Option<Btn>,
    pub hits: &'a mut Vec<(Btn, Rect)>,
}

impl Cx<'_> {
    /// Register a button; returns (hovered, pressed).
    pub fn button(&mut self, b: Btn, r: Rect) -> (bool, bool) {
        self.hits.push((b, r));
        let hov = self.pointer.is_some_and(|q| r.contains(q));
        (hov, hov && self.press == Some(b))
    }
}

// ------------------------------------------------------------------------------------------
// collapsed

fn draw_collapsed(p: &Painter, r: Rect, v: &View, st: &mut IslandUi, now: f64, wake: &mut Wake, moving: &mut bool) {
    let ppp = p.pixels_per_point();
    let cy = r.center().y;
    let mut x = r.min.x;
    if let Some(tr) = v.track {
        let art = Rect::from_min_size(pos2(snap(x + 6.0, ppp), snap(cy - ART_C / 2.0, ppp)), vec2(ART_C, ART_C));
        draw_art(p, art, v.art.map(|a| a[0]), 7.0);
        x = art.max.x + 10.0;
        let g = title_galley(p, tr);
        let tw = g.size().x.clamp(72.0, TITLE_MAX);
        let area = Rect::from_min_max(pos2(x, r.min.y + 4.0), pos2(x + tw, r.max.y - 4.0));
        marquee(p, area, g, tr.key, st, now, wake, moving);
        x = area.max.x + 18.0;
    } else {
        x += 18.0;
    }
    draw_right_cluster(p, x, cy, v);
}

/// Title that scrolls slowly (sub-pixel smooth, faded ends) when it doesn't fit.
#[allow(clippy::too_many_arguments)]
fn marquee(p: &Painter, area: Rect, g: std::sync::Arc<egui::Galley>, key: u64, st: &mut IslandUi, now: f64, wake: &mut Wake, moving: &mut bool) {
    let ppp = p.pixels_per_point();
    let gy = area.center().y - g.size().y / 2.0;
    let over = g.size().x - area.width();
    if over <= 0.5 {
        p.galley(pos2(area.min.x, gy), g, fg());
        return;
    }
    if st.marquee_key != key {
        st.marquee_key = key;
        st.marquee_t0 = now;
    }
    const PAUSE: f64 = 2.5;
    const SPEED: f64 = 28.0; // points per second
    let gap = 36.0;
    let travel = (g.size().x + gap) as f64;
    let cycle = PAUSE + travel / SPEED;
    let ph = (now - st.marquee_t0).rem_euclid(cycle);
    let off = if ph < PAUSE {
        wake.at(PAUSE - ph);
        0.0
    } else {
        *moving = true;
        ((ph - PAUSE) * SPEED) as f32
    };
    // Whole pixels go to egui; the fraction is applied when the layer is composited.
    let px = (area.min.x - off) * ppp;
    let ix = px.floor();
    let frac = px - ix;
    let x = ix / ppp;
    let fade_l = (off / 10.0).clamp(0.0, 1.0) * 12.0;
    let layer = area.expand2(vec2(0.0, 2.0));
    p.add(layer_shape(layer, Layer::Begin));
    let lp = p.with_clip_rect(layer.intersect(p.clip_rect()));
    lp.galley(pos2(x, gy), g.clone(), fg());
    lp.galley(pos2(x + (travel as f32), gy), g, fg());
    p.add(layer_shape(layer, Layer::End { fade: [fade_l, 14.0, 0.0, 0.0], shift: [frac, 0.0], opacity: p.opacity() }));
}

fn separator(p: &Painter, x: f32, cy: f32) {
    let ppp = p.pixels_per_point();
    let x = snap(x, ppp) + 0.5 / ppp;
    p.line_segment([pos2(x, cy - 7.0), pos2(x, cy + 7.0)], Stroke::new(1.0 / ppp, ink(0.16)));
}

fn draw_right_cluster(p: &Painter, mut x: f32, cy: f32, v: &View) {
    let mut first = true;
    let sep = |p: &Painter, x: &mut f32, first: &mut bool| {
        if !*first {
            *x += GAP;
            separator(p, *x, cy);
            *x += 1.0 + GAP;
        }
        *first = false;
    };
    if v.cfg.stats {
        sep(p, &mut x, &mut first);
        for (i, (label, val)) in [("CPU", v.stats.cpu), ("GPU", v.stats.gpu.unwrap_or(0.0))].into_iter().enumerate() {
            if i > 0 {
                x += 10.0;
            }
            let l = line(p, label, semibold(10.5), faint());
            let vg = line(p, &pct(val), semibold(12.5), fg());
            p.galley(pos2(x, cy - l.size().y / 2.0 + 0.5), l.clone(), fg());
            x += l.size().x + 4.0;
            p.galley(pos2(x, cy - vg.size().y / 2.0), vg.clone(), fg());
            x += vg.size().x;
        }
        if let Some(f) = v.stats.fps {
            let ([l, n], w) = fps_chip(p, f);
            x += 10.0;
            p.galley(pos2(x, cy - l.size().y / 2.0 + 0.5), l, fg());
            p.galley(pos2(x + w - n.size().x, cy - n.size().y / 2.0), n, fg());
            x += w;
        }
    }
    if let Some(wx) = v.weather.filter(|_| v.cfg.weather) {
        sep(p, &mut x, &mut first);
        let (s, _) = sky(wx.code);
        icons::weather(p, pos2(x + 9.0, cy), 18.0, s, wx.is_day);
        x += 23.0;
        let tg = line(p, &temp(wx.temp_c, v.cfg.fahrenheit), semibold(13.0), fg());
        p.galley(pos2(x, cy - tg.size().y / 2.0), tg.clone(), fg());
        x += tg.size().x;
    }
    if v.cfg.date {
        sep(p, &mut x, &mut first);
        let d = line(p, &v.clock.date().text(v.cfg.month_first), semibold(13.0), dim());
        p.galley(pos2(x, cy - d.size().y / 2.0), d.clone(), fg());
        x += d.size().x;
    }
    sep(p, &mut x, &mut first);
    let time = line(p, &time_text(v), semibold(13.0), fg());
    p.galley(pos2(x, cy - time.size().y / 2.0), time, fg());
}

fn draw_collapsed_vertical(p: &Painter, r: Rect, v: &View) {
    let ppp = p.pixels_per_point();
    let cx = r.center().x;
    let centred = |g: std::sync::Arc<egui::Galley>, y: f32| {
        p.galley(pos2(snap(cx - g.size().x / 2.0, ppp), snap(y, ppp)), g, fg());
    };
    let mut y = r.min.y + VC_PAD;
    for b in vertical_blocks(v) {
        let h = vblock_height(b, v);
        match b {
            VBlock::Art => {
                let art = Rect::from_min_size(pos2(snap(cx - VC_ART / 2.0, ppp), snap(y, ppp)), vec2(VC_ART, VC_ART));
                draw_art(p, art, v.art.map(|a| a[1]), 8.5 * round_k().min(1.0));
            }
            VBlock::Date => {
                let (a, b) = if v.cfg.month_first { (v.clock.month, v.clock.day) } else { (v.clock.day, v.clock.month) };
                centred(line(p, &format!("{a:02}/{b:02}"), semibold(11.0), dim()), y + 2.0);
            }
            VBlock::Time => {
                let hh = if v.cfg.h24 {
                    v.clock.h
                } else {
                    match v.clock.h % 12 {
                        0 => 12,
                        x => x,
                    }
                };
                let hs = if v.cfg.h24 { format!("{hh:02}") } else { hh.to_string() };
                centred(line(p, &hs, display(17.0), fg()), y - 3.0);
                centred(line(p, &format!("{:02}", v.clock.m), display(17.0), fg()), y + 15.0);
                if !v.cfg.h24 {
                    centred(line(p, v.clock.ampm(), semibold(9.0), dim()), y + 35.0);
                }
            }
            VBlock::Divider => {
                let yy = snap(y + h / 2.0, ppp) + 0.5 / ppp;
                p.line_segment([pos2(cx - 9.0, yy), pos2(cx + 9.0, yy)], Stroke::new(1.0 / ppp, ink(0.16)));
            }
            VBlock::Weather => {
                if let Some(wx) = v.weather.filter(|_| v.cfg.weather) {
                    let (s, _) = sky(wx.code);
                    icons::weather(p, pos2(cx, y + 9.0), 18.0, s, wx.is_day);
                    centred(line(p, &temp(wx.temp_c, v.cfg.fahrenheit), semibold(11.5), fg()), y + 19.0);
                }
            }
            VBlock::Gauge(i) => {
                let (label, val, color) = if i == 0 { ("CPU", Some(v.stats.cpu), cpu()) } else { ("GPU", v.stats.gpu, gpu()) };
                let c = pos2(cx, y + VC_GAUGE / 2.0);
                gauge(p, c, VC_GAUGE / 2.0 - 1.5, val, color);
                let num = val.map(|x| format!("{:.0}", x.clamp(0.0, 100.0))).unwrap_or_else(|| "–".into());
                let ng = line(p, &num, semibold(if num.len() > 2 { 9.5 } else { 11.0 }), fg());
                p.galley(pos2(snap(c.x - ng.size().x / 2.0, ppp), snap(c.y - ng.size().y / 2.0, ppp)), ng, fg());
                centred(line(p, label, semibold(9.0), faint()), y + VC_GAUGE + 1.0);
            }
            VBlock::Fps => {
                if let Some(f) = v.stats.fps {
                    centred(line(p, &format!("{f:.0}"), semibold(13.0), fg()), y - 2.0);
                    centred(line(p, "FPS", semibold(9.0), faint()), y + 14.0);
                }
            }
            VBlock::Gap(_) => {}
        }
        y += h;
    }
}

/// Ring gauge: a faint full circle with the value as an arc from 12 o'clock, clockwise.
fn gauge(p: &Painter, c: Pos2, r: f32, value: Option<f32>, color: Color32) {
    let w = 2.6;
    p.circle_stroke(c, r, Stroke::new(w, ink(0.13)));
    let Some(v) = value else { return };
    let f = (v / 100.0).clamp(0.0, 1.0);
    if f <= 0.005 {
        return;
    }
    let n = ((f * 64.0).ceil() as usize).max(2);
    let pts: Vec<Pos2> = (0..=n)
        .map(|k| {
            let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * f * k as f32 / n as f32;
            c + vec2(a.cos(), a.sin()) * r
        })
        .collect();
    // Round ends, like the Apple Watch rings.
    p.circle_filled(pts[0], w / 2.0, color);
    p.circle_filled(pts[n], w / 2.0, color);
    p.add(Shape::line(pts, Stroke::new(w, color)));
}

fn draw_art(p: &Painter, r: Rect, tex: Option<TextureId>, radius: f32) {
    match tex {
        Some(id) => {
            shapes::squircle_fill(p, r, radius, Fill::Texture(id, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE));
            let ppp = p.pixels_per_point();
            p.add(Shape::mesh(shapes::inner_ring(&shapes::squircle(r, radius, ppp), 1.0 / ppp, ink(0.08), ppp)));
        }
        None => {
            shapes::squircle_fill(p, r, radius, Fill::Color(ink(0.12)));
            let c = r.center();
            let s = r.width();
            let col = ink(0.55);
            p.circle_filled(pos2(c.x - s * 0.1, c.y + s * 0.16), s * 0.11, col);
            p.line_segment([pos2(c.x, c.y + s * 0.16), pos2(c.x, c.y - s * 0.24)], Stroke::new(s * 0.06, col));
            p.line_segment([pos2(c.x, c.y - s * 0.24), pos2(c.x + s * 0.16, c.y - s * 0.14)], Stroke::new(s * 0.06, col));
        }
    }
}

// ------------------------------------------------------------------------------------------
// expanded

#[allow(clippy::too_many_arguments)]
fn draw_expanded(cx: &mut Cx, r: Rect, lay: &Lay, v: &View, st: &mut IslandUi, wake: &mut Wake, moving: &mut bool) {
    let p = cx.p;
    let ppp = cx.ppp;
    let x0 = r.min.x + lay.pad;
    let x1 = r.max.x - lay.pad;
    let top = r.min.y;
    let time = time_text(v);

    if let Some(tr) = v.track {
        // ---- header: art, title / artist, clock ----
        let a = if lay.narrow { 56.0 } else { 64.0 };
        let art = Rect::from_min_size(pos2(snap(x0, ppp), snap(top + lay.pad, ppp)), vec2(a, a));
        draw_art(p, art, v.art.map(|t| if lay.narrow { t[2] } else { t[3] }), if lay.narrow { 13.0 } else { 15.0 });
        let tx = art.max.x + 14.0;
        let mut text_right = x1;
        if !lay.narrow {
            let tg = line(p, &time, display(30.0), fg());
            let dg = line(p, &v.clock.date_text(v.cfg.month_first), regular(13.0), dim());
            let cw = tg.size().x.max(dg.size().x);
            let ty = top + lay.pad + 2.0;
            p.galley(pos2(x1 - tg.size().x, ty - 4.0), tg.clone(), fg());
            if !v.cfg.h24 {
                let ap = line(p, v.clock.ampm(), semibold(11.0), dim());
                p.galley(pos2(x1 - tg.size().x - ap.size().x - 4.0, ty - 4.0 + tg.size().y - ap.size().y - 7.0), ap, fg());
            }
            p.galley(pos2(x1 - dg.size().x, ty + tg.size().y - 4.0), dg, fg());
            text_right = x1 - cw - 30.0;
        }
        let max_w = (text_right - tx).max(40.0);
        let tg = line_max(p, &tr.title, semibold(if lay.narrow { 15.0 } else { 17.0 }), fg(), max_w);
        let ag = line_max(p, &tr.artist, regular(if lay.narrow { 13.0 } else { 14.0 }), dim(), max_w);
        let block = tg.size().y + 2.0 + ag.size().y;
        let ty = art.center().y - block / 2.0;
        p.galley(pos2(tx, ty), tg.clone(), fg());
        p.galley(pos2(tx, ty + tg.size().y + 2.0), ag, fg());

        // ---- progress: interpolated every frame from the last timeline update ----
        let pos = tr.position_at(v.at);
        let py = top + lay.prog_y;
        let bar = Rect::from_min_max(pos2(x0, py + 2.0), pos2(x1, py + 6.0));
        shapes::capsule(p, bar, ink(0.16));
        if tr.duration > 0.0 {
            let f = (pos / tr.duration).clamp(0.0, 1.0) as f32;
            let fill_w = bar.width() * f;
            if fill_w > 0.05 {
                let fill = Rect::from_min_max(bar.min, pos2(bar.min.x + fill_w.max(bar.height()), bar.max.y));
                let mut fp = p.with_clip_rect(Rect::from_min_max(bar.min, pos2(bar.min.x + fill_w, bar.max.y)).intersect(p.clip_rect()));
                fp.set_opacity(p.opacity());
                shapes::capsule(&fp, fill, accent());
            }
            if tr.playing {
                // Next frame when the bar's end has moved 1/8 of a pixel, or the seconds tick.
                let px_per_s = bar.width() as f64 * ppp as f64 / tr.duration * tr.rate.max(0.1);
                wake.at((0.125 / px_per_s).clamp(1.0 / 480.0, 0.5));
                wake.at(1.0 - pos.fract());
            }
        }
        let el = line(p, &fmt_time(pos), semibold(12.0), faint());
        let rem = if tr.duration > 0.0 { format!("-{}", fmt_time((tr.duration - pos).max(0.0))) } else { "--:--".into() };
        let tot = line(p, &rem, semibold(12.0), faint());
        p.galley(pos2(x0, py + 11.0), el, fg());
        p.galley(pos2(x1 - tot.size().x, py + 11.0), tot, fg());

        // ---- media buttons ----
        let cyc = top + lay.ctrl_y + CTRL_H / 2.0;
        let mid = r.center().x;
        let playing = st.play_override.map(|(p, _)| p).unwrap_or(tr.playing);
        st.shown_playing = playing;
        for (b, c, d) in [(Btn::Prev, mid - 68.0, 36.0), (Btn::Play, mid, 44.0), (Btn::Next, mid + 68.0, 36.0)] {
            let br = Rect::from_center_size(pos2(c, cyc), vec2(d, d));
            let (hov, down) = cx.button(b, br);
            if hov {
                shapes::circle(p, br.center(), d / 2.0, ink(if down { 0.2 } else { 0.1 }));
            }
            let col = if down { ink(0.7) } else { fg() };
            match b {
                Btn::Prev => icons::skip(p, br.center(), 15.0, col, -1.0),
                Btn::Next => icons::skip(p, br.center(), 15.0, col, 1.0),
                _ => {
                    if playing {
                        icons::pause(p, br.center(), 19.0, col)
                    } else {
                        icons::play(p, br.center() + vec2(1.5, 0.0), 19.0, col)
                    }
                }
            }
        }

        // ---- lyrics ----
        if let Some((ly, lh)) = lay.lyr {
            let area = Rect::from_min_max(pos2(x0, top + ly), pos2(x1, top + ly + lh));
            draw_lyrics(p, area, v, st, pos, tr, wake, moving);
        }
    } else {
        // ---- no music: big clock, weather ----
        let ty = top + lay.pad;
        let big = BIG_CLOCK[usize::from(lay.narrow)];
        let tg = line(p, &time, display(big), fg());
        p.galley(pos2(x0 - 1.0, ty - 8.0), tg.clone(), fg());
        if !v.cfg.h24 {
            let ap = line(p, v.clock.ampm(), semibold(13.0), dim());
            p.galley(pos2(x0 + tg.size().x + 5.0, ty - 8.0 + tg.size().y - ap.size().y - 10.0), ap, fg());
        }
        let dg = line(p, &v.clock.date_text(v.cfg.month_first), regular(14.0), dim());
        p.galley(pos2(x0, ty - 8.0 + tg.size().y - 4.0), dg, fg());
        if let Some(wx) = v.weather.filter(|_| v.cfg.weather)
            && !lay.narrow
        {
            let (s, label) = sky(wx.code);
            let tg = line(p, &temp(wx.temp_c, v.cfg.fahrenheit), display(30.0), fg());
            let lg = line_max(p, label, regular(13.0), dim(), 170.0);
            let cg = line_max(p, &wx.city, regular(13.0), faint(), 170.0);
            p.galley(pos2(x1 - tg.size().x, ty - 6.0), tg.clone(), fg());
            icons::weather(p, pos2(x1 - tg.size().x - 24.0, ty + 14.0), 34.0, s, wx.is_day);
            p.galley(pos2(x1 - lg.size().x, ty + 30.0), lg, fg());
            p.galley(pos2(x1 - cg.size().x, ty + 46.0), cg, fg());
        }
    }

    // ---- divider ----
    if let Some(dy) = lay.div_y {
        let y = snap(top + dy, ppp) + 0.5 / ppp;
        p.line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(1.0 / ppp, ink(0.09)));
    }

    // ---- info: clock (narrow, only while music plays), stats, weather ----
    let mut iy = top + lay.info_y;
    if lay.narrow {
        let (clock, stats, weather) = narrow_info(v);
        let mut first = true;
        let mut group = |iy: &mut f32| {
            if !first {
                *iy += GROUP_GAP;
            }
            first = false;
        };
        if clock {
            group(&mut iy);
            draw_clock_row(p, x0, x1, iy + CLOCK_ROW_H / 2.0, v);
            iy += CLOCK_ROW_H;
        }
        if stats > 0 {
            group(&mut iy);
            draw_stat_rows(p, x0, x1, iy, v.stats);
            iy += stats as f32 * ROW_H;
        }
        if weather && let Some(wx) = v.weather {
            group(&mut iy);
            draw_weather_line(p, x0, x1, iy + ROW_H / 2.0, wx, v.cfg.fahrenheit, false);
        }
    } else if lay.info_h > 0.0 {
        let cy = iy + lay.info_h / 2.0;
        let mut sx = x0;
        if v.cfg.stats {
            sx = draw_stats(p, x0, cy, v.stats);
        }
        if v.track.is_some()
            && let Some(wx) = v.weather.filter(|_| v.cfg.weather)
        {
            draw_weather_line(p, sx + 16.0, x1, cy, wx, v.cfg.fahrenheit, true);
        }
    }

    // ---- dock / power menu ----
    let dy = top + lay.dock_y;
    *moving |= st.power_a.update(st.power, st.dt);
    let (open, ask) = (st.power_a.open.value, st.power_a.ask.value);
    if open == 0.0 {
        draw_dock(cx, x0, x1, dy, v, true);
        return;
    }
    // Several of them at once while it changes; only the one that stays can be clicked.
    let mut layer = |alpha: f32, dx: f32, live: bool, draw: &mut dyn FnMut(&mut Cx, f32)| {
        if alpha <= 0.004 {
            return;
        }
        let mut p = cx.p.clone();
        p.multiply_opacity(alpha.min(1.0));
        let mut none = Vec::new();
        let mut c = Cx {
            p: &p,
            ppp: cx.ppp,
            pointer: cx.pointer.filter(|_| live),
            press: cx.press.filter(|_| live),
            hits: if live { &mut *cx.hits } else { &mut none },
        };
        draw(&mut c, dx);
    };
    let from = power_tile(x0, x1, dy, v, ppp);
    let closed = st.power == PowerMenu::Closed;
    layer(1.0 - smoothstep(0.0, 0.5, open), -14.0 * open.min(1.0), closed, &mut |c, dx| draw_dock(c, x0 + dx, x1 + dx, dy, v, false));
    let menu = 1.0 - smoothstep(0.0, 0.6, ask);
    layer(menu, -12.0 * ask, st.power == PowerMenu::Open, &mut |c, dx| draw_power_menu(c, x0, x1, dy, lay.narrow, from, open, dx));
    // The power button turns into the X (and back). With a question it isn't there.
    let button = if lay.narrow { 1.0 - smoothstep(0.0, 0.5, open) } else { 1.0 - smoothstep(0.0, 0.6, ask) * smoothstep(0.0, 0.9, open) };
    layer(button, 0.0, st.power == PowerMenu::Open && !lay.narrow || closed, &mut |c, _| draw_power_button(c, x1, dy, from, open, closed));
    if let Some(a) = st.power_a.about {
        layer(smoothstep(0.25, 1.0, ask) * smoothstep(0.3, 0.9, open), 16.0 * (1.0 - ask), matches!(st.power, PowerMenu::Confirm(_)), &mut |c, dx| {
            draw_confirm(c, x0, x1, dy, lay.narrow, a, dx)
        });
    }
}

/// Narrow card, while music plays: "21:07" on the left, "Mon, 21 Dec" on the right.
fn draw_clock_row(p: &Painter, x0: f32, x1: f32, cy: f32, v: &View) {
    let tg = line(p, &time_text(v), display(22.0), fg());
    // Display font: the digits' visual centre sits a little below the line box's centre.
    let ty = cy - tg.size().y / 2.0 + 1.0;
    p.galley(pos2(x0, ty), tg.clone(), fg());
    let base = ty + tg.size().y; // bottom of the clock's line box
    if !v.cfg.h24 {
        let ap = line(p, v.clock.ampm(), semibold(11.0), dim());
        p.galley(pos2(x0 + tg.size().x + 4.0, base - ap.size().y - 5.0), ap, fg());
    }
    let dg = line(p, &v.clock.date_text(v.cfg.month_first), regular(13.0), dim());
    p.galley(pos2(x1 - dg.size().x, cy - dg.size().y / 2.0), dg, fg());
}

/// Narrow card: CPU, GPU and RAM, one per row — label on the left, a thin usage bar, the
/// detail (temperature / GB) and the value right-aligned in a fixed-width column, so nothing
/// jumps when the numbers change.
fn draw_stat_rows(p: &Painter, x0: f32, x1: f32, y: f32, s: &Stats) {
    let gpu_extra = match (s.gpu_temp, s.vram_used, s.vram_total) {
        (Some(t), _, _) => format!("{t}°C"),
        (None, Some(u), Some(t)) if t > 0 => format!("{} / {} GB", fmt_gb(u), fmt_gb(t)),
        _ => String::new(),
    };
    let rows: [(&str, Option<f32>, String, Color32); 3] = [
        ("CPU", Some(s.cpu), String::new(), cpu()),
        ("GPU", s.gpu, gpu_extra, gpu()),
        ("RAM", Some(s.mem_pct), format!("{} / {} GB", fmt_gb(s.mem_used), fmt_gb(s.mem_total)), ram()),
    ];
    let vfont = semibold(13.0);
    let efont = regular(11.5);
    let value_w = line(p, "100%", vfont.clone(), fg()).size().x;
    let extras: Vec<_> = rows.iter().map(|r| (!r.2.is_empty()).then(|| line(p, &r.2, efont.clone(), dim()))).collect();
    let extra_w = extras.iter().flatten().map(|g| g.size().x).fold(0.0f32, f32::max);
    let label_w = 44.0;
    let bar_x0 = x0 + label_w;
    let bar_x1 = (x1 - value_w - 12.0 - if extra_w > 0.0 { extra_w + 12.0 } else { 0.0 }).max(bar_x0 + 24.0);
    for (i, ((label, value, _, color), extra)) in rows.iter().zip(extras).enumerate() {
        let cy = y + i as f32 * ROW_H + ROW_H / 2.0;
        shapes::circle(p, pos2(x0 + 3.0, cy), 3.0, *color);
        let lg = line(p, label, semibold(11.0), dim());
        p.galley(pos2(x0 + 11.0, cy - lg.size().y / 2.0), lg, fg());
        let bar = Rect::from_min_max(pos2(bar_x0, cy - 2.0), pos2(bar_x1, cy + 2.0));
        shapes::capsule(p, bar, ink(0.1));
        if let Some(v) = value {
            let f = (v / 100.0).clamp(0.0, 1.0);
            if f > 0.0 {
                let w = (bar.width() * f).max(bar.height());
                shapes::capsule(p, Rect::from_min_size(bar.min, vec2(w, bar.height())), *color);
            }
        }
        let vg = line(p, &value.map(pct).unwrap_or_else(|| "–".into()), vfont.clone(), fg());
        p.galley(pos2(x1 - vg.size().x, cy - vg.size().y / 2.0), vg, fg());
        if let Some(eg) = extra {
            p.galley(pos2(x1 - value_w - 12.0 - eg.size().x, cy - eg.size().y / 2.0 + 0.5), eg, fg());
        }
    }
}

/// "● CPU 12%  ● GPU 7% 46°C  ● RAM 38%"; returns the x after it.
fn draw_stats(p: &Painter, mut x: f32, cy: f32, s: &Stats) -> f32 {
    let chip = |label: &str, value: String, extra: Option<String>, color: Color32, x: &mut f32| {
        shapes::circle(p, pos2(*x + 3.0, cy), 3.0, color);
        *x += 10.0;
        let l = line(p, label, semibold(10.0), faint());
        p.galley(pos2(*x, cy - l.size().y / 2.0 + 0.5), l.clone(), fg());
        *x += l.size().x + 4.0;
        let vg = line(p, &value, semibold(13.0), fg());
        p.galley(pos2(*x, cy - vg.size().y / 2.0), vg.clone(), fg());
        *x += vg.size().x;
        if let Some(e) = extra {
            let eg = line(p, &e, regular(12.0), dim());
            p.galley(pos2(*x + 5.0, cy - eg.size().y / 2.0 + 0.5), eg.clone(), fg());
            *x += 5.0 + eg.size().x;
        }
        *x += 16.0;
    };
    chip("CPU", pct(s.cpu), None, cpu(), &mut x);
    chip("GPU", s.gpu.map(pct).unwrap_or_else(|| "–".into()), s.gpu_temp.map(|t| format!("{t}°")), gpu(), &mut x);
    chip("RAM", pct(s.mem_pct), None, ram(), &mut x);
    x - 16.0
}

/// Weather icon, temperature and "Clear · London", right-aligned to `x1` (or left at `x0`).
/// Drops the city, then the condition, when there isn't room.
fn draw_weather_line(p: &Painter, x0: f32, x1: f32, cy: f32, wx: &Weather, f: bool, right: bool) {
    let (s, label) = sky(wx.code);
    let tg = line(p, &temp(wx.temp_c, f), semibold(13.0), fg());
    let avail = x1 - x0 - 22.0 - tg.size().x;
    let mut rest = None;
    for cand in [if wx.city.is_empty() { label.to_string() } else { format!("{label} · {}", wx.city) }, label.to_string()] {
        let g = line(p, &cand, regular(12.0), dim());
        if g.size().x + 6.0 <= avail {
            rest = Some(g);
            break;
        }
    }
    if avail < 0.0 {
        return;
    }
    let rw = rest.as_ref().map(|g| g.size().x + 6.0).unwrap_or(0.0);
    let total = 22.0 + tg.size().x + rw;
    let mut x = if right { x1 - total } else { x0 };
    icons::weather(p, pos2(x + 9.0, cy), 18.0, s, wx.is_day);
    x += 22.0;
    p.galley(pos2(x, cy - tg.size().y / 2.0), tg.clone(), fg());
    x += tg.size().x + 6.0;
    if let Some(rg) = rest {
        p.galley(pos2(x, cy - rg.size().y / 2.0 + 0.5), rg, fg());
    }
}

fn tile(cx: &mut Cx, b: Btn, r: Rect, danger: bool) -> (bool, bool) {
    let (hov, down) = cx.button(b, r);
    let bg = if danger && hov {
        RED.gamma_multiply(if down { 0.45 } else { 0.32 })
    } else {
        ink(if down { 0.2 } else if hov { 0.14 } else { 0.07 })
    };
    let rad = r.height() * 0.28 * round_k().min(1.15);
    shapes::squircle_fill(cx.p, r, rad, Fill::Color(bg));
    if hov && !danger {
        // Focus ring in the theme's accent.
        let pts = shapes::squircle(r, rad, cx.ppp);
        cx.p.add(Shape::mesh(shapes::inner_ring(&pts, 1.5, accent_a(0.75), cx.ppp)));
    }
    (hov, down)
}

/// Power sits at the far right of the last row of app tiles.
fn power_tile(x0: f32, x1: f32, y: f32, v: &View, ppp: f32) -> Rect {
    let rows = dock_count(v).div_ceil(tiles_per_row(x1 - x0));
    Rect::from_min_size(pos2(snap(x1 - TILE, ppp), snap(y + (rows - 1) as f32 * (TILE + 8.0), ppp)), vec2(TILE, TILE))
}

/// Between the power button (`open` 0) and the X that closes its menu (1).
fn draw_power_button(cx: &mut Cx, x1: f32, y: f32, from: Rect, open: f32, closed: bool) {
    let p = cx.p;
    let to = Rect::from_min_size(pos2(snap(x1 - TILE, cx.ppp), snap(y, cx.ppp)), vec2(TILE, TILE));
    let r = between(from, to, open);
    let (hov, _) = tile(cx, if closed { Btn::Power } else { Btn::PowerCancel }, r, closed);
    let t = open.clamp(0.0, 1.0);
    // The red it had under the pointer cools down.
    if !closed {
        shapes::squircle_fill(p, r, r.height() * 0.28 * round_k().min(1.15), Fill::Color(RED.gamma_multiply(0.32 * (1.0 - t))));
    }
    let mark = |a: f32| {
        let mut q = p.clone();
        q.multiply_opacity(a);
        q
    };
    let c = r.center();
    let old = 1.0 - smoothstep(0.0, 0.55, t);
    if old > 0.004 {
        icons::power(&mark(old), c, 18.0 * lerp(0.55, 1.0, old), if closed && !hov { fg() } else { RED });
    }
    let new = smoothstep(0.3, 0.95, t);
    if new > 0.004 {
        icons::close_turned(&mark(new), c, 11.0 * lerp(0.4, 1.0, new), if hov { fg() } else { dim() }, (1.0 - open) * -1.6);
    }
}

fn between(a: Rect, b: Rect, t: f32) -> Rect {
    Rect::from_center_size(a.center() + (b.center() - a.center()) * t, a.size() + (b.size() - a.size()) * t.min(1.0))
}

/// App tiles in a wrapping grid: the user's shortcuts, the "+" tile (always last, can't be
/// removed), and the power button at the far right of the last row.
fn draw_dock(cx: &mut Cx, x0: f32, x1: f32, y: f32, v: &View, power: bool) {
    let p = cx.p;
    let ppp = cx.ppp;
    let per_row = tiles_per_row(x1 - x0);
    let pos_of = |i: usize| {
        let (row, colm) = (i / per_row, i % per_row);
        pos2(snap(x0 + colm as f32 * (TILE + 8.0), ppp), snap(y + row as f32 * (TILE + 8.0), ppp))
    };
    let mut hint: Option<(String, Rect)> = None;
    for (i, item) in v.dock.iter().enumerate() {
        let r = Rect::from_min_size(pos_of(i), vec2(TILE, TILE));
        let (hov, _) = tile(cx, Btn::Dock(i), r, false);
        let c = r.center();
        let ir = Rect::from_center_size(pos2(snap(c.x, ppp), snap(c.y, ppp)), vec2(DOCK_ICON, DOCK_ICON));
        let ir = Rect::from_min_size(pos2(snap(ir.min.x, ppp), snap(ir.min.y, ppp)), ir.size());
        match &item.icon {
            DockIcon::RustTm => icons::rusttm_logo(p, ir.shrink(1.0)),
            DockIcon::Claude => icons::claude_logo(p, c, 10.0, icons::CLAUDE),
            DockIcon::Web => icons::globe(p, c, 20.0, fg()),
            DockIcon::Generic => icons::app(p, c, 20.0, dim()),
            DockIcon::Image(id) => {
                p.image(*id, ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
        }
        if hov {
            hint = Some((format!("Open {}", item.name), r));
        }
    }
    // "+": add an app. Always there, right after the shortcuts.
    {
        let r = Rect::from_min_size(pos_of(v.dock.len()), vec2(TILE, TILE));
        let (hov, down) = tile(cx, Btn::Add, r, false);
        let c = pos2(snap(r.center().x, ppp), snap(r.center().y, ppp));
        let col = if down { ink(0.6) } else if hov { fg() } else { dim() };
        let (d, w) = (7.0, 1.8);
        p.line_segment([pos2(c.x - d, c.y), pos2(c.x + d, c.y)], Stroke::new(w, col));
        p.line_segment([pos2(c.x, c.y - d), pos2(c.x, c.y + d)], Stroke::new(w, col));
        if hov {
            hint = Some(("Add an app".into(), r));
        }
    }
    if v.cfg.power && power {
        let r = power_tile(x0, x1, y, v, ppp);
        let (hov, _) = tile(cx, Btn::Power, r, true);
        icons::power(p, r.center(), 18.0, if hov { RED } else { fg() });
        if hov {
            hint = Some(("Power".into(), r));
        }
    }
    // Name of the hovered button, in a small capsule above it.
    if let Some((text, r)) = hint {
        let g = line(p, &text, semibold(12.0), fg());
        let w = g.size().x + 20.0;
        let mut bx = r.center().x - w / 2.0;
        bx = bx.clamp(x0 - 8.0, x1 + 8.0 - w);
        let br = Rect::from_min_size(pos2(snap(bx, ppp), snap(r.min.y - 30.0, ppp)), vec2(w, 24.0));
        shapes::squircle_fill(p, br, 12.0, Fill::Color(raised()));
        let pts = shapes::squircle(br, 12.0, ppp);
        p.add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / ppp, ink(0.12), ppp)));
        p.galley(pos2(br.min.x + 10.0, br.center().y - g.size().y / 2.0), g, fg());
    }
}

fn pill_button(cx: &mut Cx, b: Btn, r: Rect, label: &str, icon: Option<PowerAction>, style: u8) {
    pill_moving(cx, b, r, r, 1.0, label, icon, style);
}

/// A pill on its way to `to`, now at `r`. `text`: how much of its label can be seen.
#[allow(clippy::too_many_arguments)]
fn pill_moving(cx: &mut Cx, b: Btn, to: Rect, r: Rect, text: f32, label: &str, icon: Option<PowerAction>, style: u8) {
    // style: 0 normal, 1 destructive (red fill)
    let p = cx.p;
    let (hov, down) = cx.button(b, to);
    let bg = match style {
        1 => RED.gamma_multiply(if down { 0.75 } else if hov { 1.0 } else { 0.88 }),
        _ => ink(if down { 0.2 } else if hov { 0.14 } else { 0.08 }),
    };
    shapes::squircle_fill(p, r, r.height() / 2.0, Fill::Color(bg));
    if text <= 0.004 {
        return;
    }
    let mut p = p.clone();
    p.multiply_opacity(text);
    let p = &p;
    let g = line(p, label, semibold(13.0), fg());
    let iw = if icon.is_some() { 22.0 } else { 0.0 };
    let total = iw + g.size().x;
    let mut x = r.center().x - total / 2.0;
    if let Some(a) = icon {
        let c = pos2(x + 8.0, r.center().y);
        match a {
            PowerAction::Lock => icons::lock(p, c, 15.0, fg()),
            PowerAction::Sleep => icons::sleep(p, c, 15.0, fg()),
            PowerAction::Restart => icons::restart(p, c, 15.0, fg()),
            PowerAction::ShutDown => icons::power(p, c, 15.0, fg()),
        }
        x += iw;
    }
    p.galley(pos2(x, r.center().y - g.size().y / 2.0), g, fg());
}

const POWER_ITEMS: [PowerAction; 4] = [PowerAction::Lock, PowerAction::Sleep, PowerAction::Restart, PowerAction::ShutDown];

/// The choices come out of the power button one after another, the nearest first, and go back
/// into it. `open`: 0 = all in the button, 1 = all in place.
#[allow(clippy::too_many_arguments)]
fn draw_power_menu(cx: &mut Cx, x0: f32, x1: f32, y: f32, narrow: bool, from: Rect, open: f32, dx: f32) {
    let ppp = cx.ppp;
    let last = POWER_ITEMS.len() - 1;
    const LATER: f32 = 0.08;
    // How far number `n` (0 = the first to leave) has come.
    let part = |n: usize| (open * (1.0 + last as f32 * LATER) - n as f32 * LATER).clamp(0.0, open.max(1.0));
    let mut item = |to: Rect, n: usize, b: Btn, label: &str, icon: Option<PowerAction>| {
        let t = part(n);
        if t <= 0.0 && open < 1.0 {
            cx.button(b, to);
            return;
        }
        let r = if t == 1.0 { to } else { between(from, to, t) }.translate(vec2(dx, 0.0));
        let mut p = cx.p.clone();
        p.multiply_opacity(smoothstep(0.0, 0.6, t));
        let mut c = Cx { p: &p, ppp, pointer: cx.pointer, press: cx.press, hits: &mut *cx.hits };
        pill_moving(&mut c, b, to, r, smoothstep(0.80, 0.99, t), label, icon, 0);
    };
    if narrow {
        let w = ((x1 - x0) - 8.0) / 2.0;
        for (i, a) in POWER_ITEMS.into_iter().enumerate() {
            let r = Rect::from_min_size(
                pos2(snap(x0 + (i % 2) as f32 * (w + 8.0), ppp), snap(y + (i / 2) as f32 * 44.0, ppp)),
                vec2(w, 36.0),
            );
            item(r, last - i, Btn::PowerItem(a), a.label(), Some(a));
        }
        let r = Rect::from_min_size(pos2(x0, snap(y + 88.0, ppp)), vec2(x1 - x0, 36.0));
        item(r, 0, Btn::PowerCancel, "Cancel", None);
        return;
    }
    let w = ((snap(x1 - TILE, ppp) - 10.0 - x0) - 3.0 * 8.0) / 4.0;
    for (i, a) in POWER_ITEMS.into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(snap(x0 + i as f32 * (w + 8.0), ppp), snap(y, ppp)), vec2(w, TILE));
        item(r, last - i, Btn::PowerItem(a), a.label(), Some(a));
    }
}

/// `dx`: still this far to the right (it glides in).
#[allow(clippy::too_many_arguments)]
fn draw_confirm(cx: &mut Cx, x0: f32, x1: f32, y: f32, narrow: bool, a: PowerAction, dx: f32) {
    let (x0, x1) = (x0 + dx, x1 + dx);
    let p = cx.p;
    let ppp = cx.ppp;
    let q = match a {
        PowerAction::Restart => "Restart now?",
        _ => "Shut down now?",
    };
    let qg = line(p, q, semibold(15.0), fg());
    let sg = line(p, "Unsaved work may be lost", regular(12.0), dim());
    let verb = a.label();
    if narrow {
        p.galley(pos2(x0, y), qg.clone(), fg());
        p.galley(pos2(x0, y + qg.size().y + 1.0), sg, fg());
        let by = snap(y + 50.0, ppp);
        let w = ((x1 - x0) - 8.0) / 2.0;
        pill_button(cx, Btn::Confirm(a), Rect::from_min_size(pos2(x0, by), vec2(w, 36.0)), verb, None, 1);
        pill_button(cx, Btn::ConfirmCancel, Rect::from_min_size(pos2(x0 + w + 8.0, by), vec2(w, 36.0)), "Cancel", None, 0);
        return;
    }
    let ty = y + TILE / 2.0 - (qg.size().y + sg.size().y) / 2.0;
    p.galley(pos2(x0, ty), qg.clone(), fg());
    p.galley(pos2(x0, ty + qg.size().y), sg, fg());
    // Cancel on the right, where "Shut down" was: a double click can't confirm by accident.
    let cancel = Rect::from_min_size(pos2(snap(x1 - 96.0, ppp), snap(y + 2.0, ppp)), vec2(96.0, 36.0));
    let ok = Rect::from_min_size(pos2(snap(cancel.min.x - 8.0 - 112.0, ppp), snap(y + 2.0, ppp)), vec2(112.0, 36.0));
    pill_button(cx, Btn::Confirm(a), ok, verb, None, 1);
    pill_button(cx, Btn::ConfirmCancel, cancel, "Cancel", None, 0);
}

// ------------------------------------------------------------------------------------------
// lyrics

/// Keep the lyrics focus (fractional line index, animated by a spring) on the line being
/// sung. `snap_now` jumps there without animating (e.g. while the island is collapsed).
fn sync_lyrics_focus(v: &View, st: &mut IslandUi, dt: f32, snap_now: bool) -> (Option<usize>, bool) {
    let Some(tr) = v.track else { return (None, false) };
    let Some(LyricsState::Synced(lines)) = v.lyrics else { return (None, false) };
    let pos = tr.position_at(v.at);
    let i = lines.partition_point(|(s, _)| *s <= pos);
    let cur = i.checked_sub(1);
    let target = cur.unwrap_or(0) as f32;
    if st.lyr.key != tr.key {
        st.lyr.key = tr.key;
        st.lyr.focus.snap(target);
    }
    st.lyr.focus.target = target;
    if snap_now || (st.lyr.focus.value - target).abs() > 6.0 {
        st.lyr.focus.snap(target);
        return (cur, false);
    }
    let moving = st.lyr.focus.update(dt, 0.5, 1.0, 0.002);
    (cur, moving)
}

/// Words of `text` in rows no wider than `max_w` (logical order; each row is laid out with
/// bidi reordering on its own, so Arabic lyrics wrap correctly too).
fn wrap_rows(p: &Painter, text: &str, font: &egui::FontId, max_w: f32) -> Vec<String> {
    let mut rows = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let cand = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
        if cur.is_empty() || line(p, &cand, font.clone(), fg()).size().x <= max_w {
            cur = cand;
        } else {
            rows.push(std::mem::take(&mut cur));
            cur = word.to_string();
        }
        if rows.len() >= 3 {
            break;
        }
    }
    if !cur.is_empty() && rows.len() < 4 {
        rows.push(cur);
    }
    rows
}

pub fn is_rtl_text(s: &str) -> bool {
    super::text::visual_runs(s).is_some()
        && s.chars().find(|c| c.is_alphabetic()).is_some_and(|c| matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF))
}

#[allow(clippy::too_many_arguments)]
fn draw_lyrics(p: &Painter, area: Rect, v: &View, st: &mut IslandUi, pos: f64, tr: &Track, wake: &mut Wake, moving: &mut bool) {
    let ppp = p.pixels_per_point();
    let lines = match v.lyrics {
        Some(LyricsState::Synced(lines)) if !lines.is_empty() => lines.clone(),
        other => {
            let msg = match other {
                Some(LyricsState::Loading) => "Looking for lyrics…",
                Some(LyricsState::Failed) => "Couldn't load lyrics (offline?)",
                _ => "No lyrics found",
            };
            let g = line(p, msg, semibold(14.0), ink(0.38));
            p.galley(pos2(snap(area.center().x - g.size().x / 2.0, ppp), snap(area.center().y - g.size().y / 2.0, ppp)), g, fg());
            return;
        }
    };
    let (cur, anim) = sync_lyrics_focus(v, st, st.dt, false);
    *moving |= anim;
    if let (_, _, Some(next)) = lyric_at(&lines, pos)
        && tr.playing
    {
        wake.at((next - pos) / tr.rate.max(0.1));
    }
    let focus = st.lyr.focus.value;
    let font = semibold(if area.width() < 320.0 { 16.0 } else { 18.0 });
    let row_px = (LYR_LINE * ppp).round();
    let gap_px = (LYR_GAP * ppp).round();
    // Lines around the focus, with heights in whole pixels (only the scroll is fractional).
    let f0 = focus.floor().max(0.0) as usize;
    let lo = f0.saturating_sub(3);
    let hi = (f0 + v.cfg.lyric_lines.clamp(3, 7) as usize + 3).min(lines.len());
    let mut rows: Vec<(usize, Vec<String>)> = Vec::new();
    for (i, (_, text)) in lines.iter().enumerate().take(hi).skip(lo) {
        let t = text.trim();
        let r = if t.is_empty() { vec!["• • •".to_string()] } else { wrap_rows(p, t, &font, area.width()) };
        rows.push((i, r));
    }
    let h_of = |i: usize| -> f32 {
        rows.iter().find(|(k, _)| *k == i).map(|(_, r)| r.len() as f32 * row_px + gap_px).unwrap_or(row_px + gap_px)
    };
    // y (px, relative) of each line's top, with the focus line at 0.
    let mut y_of = std::collections::HashMap::new();
    let mut y = 0.0;
    for i in f0..hi {
        y_of.insert(i, y);
        y += h_of(i);
    }
    let mut y = 0.0;
    for i in (lo..f0).rev() {
        y -= h_of(i);
        y_of.insert(i, y);
    }
    let frac = focus - f0 as f32;
    let scroll_px = frac * h_of(f0);
    // The current line sits a third of the way down.
    let anchor_px = (area.min.y * ppp).round() + (area.height() * ppp * 0.3).round();
    let total = anchor_px - scroll_px;
    let base = total.floor();
    let shift = total - base;
    let x = snap(area.min.x, ppp);
    let layer = area;
    p.add(layer_shape(layer, Layer::Begin));
    let lp = p.with_clip_rect(layer.expand(1.0).intersect(p.clip_rect()));
    for (i, r) in &rows {
        let Some(&ly) = y_of.get(i) else { continue };
        // brightness: current line white, others dim; cross-fades with the scroll
        let d = (*i as f32 - focus).abs();
        let active = cur.is_some();
        let k = if active { (1.0 - d).clamp(0.0, 1.0) } else { 0.0 };
        let base_a = if (*i as f32) < focus { 0.34 } else { 0.42 };
        // The line being sung lights up in the theme's accent.
        let color = ink(base_a).lerp_to_gamma(accent(), k);
        for (j, row) in r.iter().enumerate() {
            let g = line(p, row, font.clone(), color);
            let yy = (base + ly + j as f32 * row_px) / ppp;
            if yy > area.max.y + 4.0 || yy + LYR_LINE < area.min.y - 4.0 {
                continue;
            }
            let gx = if is_rtl_text(row) { snap(area.max.x - g.size().x, ppp) } else { x };
            lp.galley(pos2(gx, yy + (LYR_LINE - g.size().y) / 2.0), g, fg());
        }
    }
    p.add(layer_shape(layer, Layer::End { fade: [0.0, 0.0, 18.0, 26.0], shift: [0.0, shift], opacity: p.opacity() }));
}
