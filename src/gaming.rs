//! Gaming Mode: boost the game, quiet the background, restore everything after.
//!
//! Safety rules:
//! - Every touched process is remembered with its creation time, so a later process that
//!   reuses the PID is never "restored" by mistake.
//! - The game itself, processes with the game's exe name, its child processes, Windows
//!   essentials and anti-cheat services are never throttled or suspended.
//! - What was changed is written to a small journal file; if RustTM is killed while Gaming
//!   Mode is on, the next start undoes it.

use std::collections::HashSet;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::model::{ProcKind, Snapshot};
use crate::settings::{AutoScope, GamingSettings};
use crate::sys::gamewin;
use crate::sys::power::{self, PowerPlan};
use crate::sys::proc_ops::{self, Priority};

/// Popular games detected out of the box (exe names, case-insensitive).
pub const KNOWN_GAMES: &[&str] = &[
    "TekkenGame-Win64-Shipping.exe",
    "VALORANT-Win64-Shipping.exe",
    "cs2.exe",
    "csgo.exe",
    "FortniteClient-Win64-Shipping.exe",
    "r5apex.exe",
    "r5apex_dx12.exe",
    "Overwatch.exe",
    "cod.exe",
    "ModernWarfare.exe",
    "BlackOpsColdWar.exe",
    "GTA5.exe",
    "GTA5_Enhanced.exe",
    "RDR2.exe",
    "RocketLeague.exe",
    "League of Legends.exe",
    "dota2.exe",
    "eldenring.exe",
    "Cyberpunk2077.exe",
    "Minecraft.Windows.exe",
    "RainbowSix.exe",
    "RainbowSix_Vulkan.exe",
    "TslGame.exe",
    "destiny2.exe",
    "bf2042.exe",
    "Marvel-Win64-Shipping.exe",
    "StreetFighter6.exe",
    "Palworld-Win64-Shipping.exe",
    "helldivers2.exe",
    "DeadByDaylight-Win64-Shipping.exe",
    "EscapeFromTarkov.exe",
    "RustClient.exe",
    "Warframe.x64.exe",
    "RobloxPlayerBeta.exe",
    "GenshinImpact.exe",
    "StarRail.exe",
    "ZenlessZoneZero.exe",
    "Diablo IV.exe",
    "Wow.exe",
    "FC25.exe",
    "FC26.exe",
];

/// Never auto-start Gaming Mode for these, even when fullscreen.
const NEVER_AUTO: &[&str] = &[
    "explorer.exe",
    "rusttm.exe",
    "taskmgr.exe",
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "opera.exe",
    "brave.exe",
    "vivaldi.exe",
    "arc.exe",
    "zen.exe",
    "librewolf.exe",
    "iexplore.exe",
    "vlc.exe",
    "mpv.exe",
    "mpc-hc.exe",
    "mpc-hc64.exe",
    "mpc-be64.exe",
    "potplayermini.exe",
    "potplayermini64.exe",
    "wmplayer.exe",
    "video.ui.exe",
    "microsoft.media.player.exe",
    "applicationframehost.exe",
    "powerpnt.exe",
    "mstsc.exe",
    "vmware.exe",
    "vmconnect.exe",
    "virtualboxvm.exe",
    "zoom.exe",
    "ms-teams.exe",
    "teams.exe",
    "obs64.exe",
    "discord.exe",
    "spotify.exe",
    "steam.exe",
    "steamwebhelper.exe",
    "epicgameslauncher.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
    "searchhost.exe",
    "textinputhost.exe",
    "lockapp.exe",
    "screenclippinghost.exe",
    "snippingtool.exe",
    "magnify.exe",
    "code.exe",
    "devenv.exe",
    "windowsterminal.exe",
];

/// Never throttle or suspend these: Windows essentials, GPU/audio drivers, anti-cheat.
const NEVER_TOUCH: &[&str] = &[
    "explorer.exe",
    "dwm.exe",
    "svchost.exe",
    "audiodg.exe",
    "sihost.exe",
    "ctfmon.exe",
    "conhost.exe",
    "taskhostw.exe",
    "runtimebroker.exe",
    "nvcontainer.exe",
    "nvdisplay.container.exe",
    "amdrsserv.exe",
    "atieclxx.exe",
    "rusttm.exe",
];
const NEVER_TOUCH_PREFIX: &[&str] = &["easyanticheat", "beservice", "battleye", "vgc", "vgtray", "faceit", "eaanticheat"];

/// Suspending these would break games that need them running (DRM, launchers).
const NEVER_SUSPEND: &[&str] = &[
    "steam.exe",
    "steamservice.exe",
    "epicgameslauncher.exe",
    "battle.net.exe",
    "riotclientservices.exe",
    "eadesktop.exe",
    "ubisoftconnect.exe",
    "upc.exe",
];

fn in_list(list: &[String], name: &str) -> bool {
    list.iter().any(|n| n.eq_ignore_ascii_case(name))
}

pub fn is_known_game(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    KNOWN_GAMES.iter().any(|g| g.eq_ignore_ascii_case(name)) || (l.starts_with("fivem") && l.ends_with(".exe"))
}

fn never_auto(name: &str) -> bool {
    NEVER_AUTO.contains(&name.to_ascii_lowercase().as_str())
}

/// Is this program (its path, lower case) where games are installed?
pub fn in_game_folder(path: &str) -> bool {
    ["\\steamapps\\common\\", "\\riot games\\", "\\epic games\\", "\\xboxgames\\", "\\call of duty", "\\fivem", "\\redm", "\\rockstar games\\"].iter().any(|g| path.contains(g))
}

/// Not games, however busy they keep the graphics card (some are even sold on Steam).
const TOOLS: &[&str] = &[
    "blender.exe", "photoshop.exe", "illustrator.exe", "afterfx.exe", "adobe premiere pro.exe", "resolve.exe", "capcut.exe", "unity.exe", "unrealeditor.exe", "ue4editor.exe",
    "godot.exe", "maya.exe", "3dsmax.exe", "acad.exe", "sldworks.exe", "krita.exe", "aseprite.exe", "streamlabs obs.exe", "wallpaper32.exe", "wallpaper64.exe", "claude.exe",
    "cursor.exe", "slack.exe", "telegram.exe", "whatsapp.exe", "whatsapp.root.exe", "stremio.exe", "netflix.exe", "parsecd.exe", "anydesk.exe", "teamviewer.exe", "soundpad.exe",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Game,
    /// Only if it also behaves like one (full screen, and working the PC hard).
    Perhaps,
    Never,
}

/// Is this program a game? For things that should only show up in games, like the FPS.
pub fn verdict(path: &str, mine: &[String], never: &[String]) -> Verdict {
    let path = path.to_lowercase();
    let name = path.rsplit('\\').next().unwrap_or("");
    if name.is_empty() || in_list(never, name) {
        return Verdict::Never;
    }
    if in_list(mine, name) {
        return Verdict::Game;
    }
    let helper = ["launcher", "riotclient", "leagueclient", "crash", "setup", "install"].iter().any(|h| name.contains(h));
    if helper || never_auto(name) || TOOLS.contains(&name) || path.contains("\\windows\\") {
        return Verdict::Never;
    }
    if is_known_game(name) || in_game_folder(&path) { Verdict::Game } else { Verdict::Perhaps }
}

/// Throttling/suspending this process is off-limits.
pub fn never_touch(pid: u32, name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    proc_ops::is_protected(pid, name) || NEVER_TOUCH.contains(&l.as_str()) || NEVER_TOUCH_PREFIX.iter().any(|p| l.starts_with(p))
}

fn never_suspend(name: &str) -> bool {
    NEVER_SUSPEND.contains(&name.to_ascii_lowercase().as_str())
}

/// Background processes that Gaming Mode would act on for this game right now:
/// (to throttle, to suspend), each grouped as (name, count).
/// (exe name, how many running)
pub type NameCounts = Vec<(String, usize)>;

pub fn planned(snap: &Snapshot, cfg: &GamingSettings, game_pid: u32, game_name: &str) -> (NameCounts, NameCounts) {
    let mut thr: NameCounts = Vec::new();
    let mut sus: NameCounts = Vec::new();
    let add = |v: &mut NameCounts, n: &str| match v.iter_mut().find(|(x, _)| x.eq_ignore_ascii_case(n)) {
        Some(e) => e.1 += 1,
        None => v.push((n.to_string(), 1)),
    };
    for p in &snap.procs {
        if skip_for_game(p.pid, &p.name, p.parent, game_pid, game_name) {
            continue;
        }
        if in_list(&cfg.suspend, &p.name) && !never_suspend(&p.name) {
            add(&mut sus, &p.name);
        } else if in_list(&cfg.throttle, &p.name) {
            add(&mut thr, &p.name);
        }
    }
    (thr, sus)
}

fn skip_for_game(pid: u32, name: &str, parent: Option<u32>, game_pid: u32, game_name: &str) -> bool {
    pid == game_pid || parent == Some(game_pid) || name.eq_ignore_ascii_case(game_name) || never_touch(pid, name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Manual,
    Hotkey,
    Auto(&'static str),
}

impl Trigger {
    pub fn label(self) -> String {
        match self {
            Trigger::Manual => "started manually".into(),
            Trigger::Hotkey => "started with the hotkey".into(),
            Trigger::Auto(why) => format!("auto-started ({why})"),
        }
    }
}

/// A process Gaming Mode changed.
#[derive(Clone, Debug)]
pub struct Touched {
    pub pid: u32,
    pub name: String,
    created: Option<u64>,
    old_priority: Option<Priority>,
}

impl Touched {
    fn new(pid: u32, name: &str, old_priority: Option<Priority>) -> Self {
        Self { pid, name: name.to_string(), created: gamewin::process_created(pid), old_priority }
    }
    /// Still the same process (not exited, PID not reused)?
    fn alive(&self) -> bool {
        match self.created {
            Some(c) => gamewin::process_created(self.pid) == Some(c),
            None => false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PowerChange {
    pub from: PowerPlan,
    pub to: PowerPlan,
}

pub struct Active {
    pub pid: u32,
    pub name: String,
    pub since: Instant,
    pub trigger: Trigger,
    created: Option<u64>,
    pub priority_before: Option<Priority>,
    /// We raised the game to High.
    pub priority_set: bool,
    /// The game was in efficiency mode and we turned that off.
    pub eco_was_on: bool,
    pub throttled: Vec<Touched>,
    pub suspended: Vec<Touched>,
    pub power: Option<PowerChange>,
    /// PIDs we tried and couldn't change (don't retry / don't spam the log).
    failed: HashSet<u32>,
}

impl Active {
    /// Throttle / suspend matching background processes not handled yet.
    /// Returns (newly throttled names, newly suspended names, errors).
    fn sweep(&mut self, snap: &Snapshot, cfg: &GamingSettings) -> (Vec<String>, Vec<String>, Vec<String>) {
        let (mut thr, mut sus, mut errs) = (Vec::new(), Vec::new(), Vec::new());
        for p in &snap.procs {
            if skip_for_game(p.pid, &p.name, p.parent, self.pid, &self.name)
                || self.failed.contains(&p.pid)
                || self.throttled.iter().any(|t| t.pid == p.pid)
                || self.suspended.iter().any(|t| t.pid == p.pid)
            {
                continue;
            }
            if in_list(&cfg.suspend, &p.name) && !never_suspend(&p.name) {
                match proc_ops::suspend(p.pid) {
                    Ok(()) => {
                        self.suspended.push(Touched::new(p.pid, &p.name, None));
                        sus.push(p.name.clone());
                    }
                    Err(e) => {
                        self.failed.insert(p.pid);
                        errs.push(e);
                    }
                }
            } else if in_list(&cfg.throttle, &p.name) {
                if proc_ops::get_efficiency(p.pid) == Some(true) {
                    self.failed.insert(p.pid); // already in efficiency mode: leave it alone
                    continue;
                }
                let old = proc_ops::get_priority(p.pid);
                match proc_ops::set_efficiency(p.pid, true) {
                    Ok(()) => {
                        self.throttled.push(Touched::new(p.pid, &p.name, old));
                        thr.push(p.name.clone());
                    }
                    Err(e) => {
                        self.failed.insert(p.pid);
                        errs.push(e);
                    }
                }
            }
        }
        (thr, sus, errs)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogKind {
    Info,
    Good,
    Warn,
    On,
    Off,
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub time: String,
    pub text: String,
    pub kind: LogKind,
}

#[derive(Default)]
pub struct GamingMode {
    pub active: Option<Active>,
    pub log: Vec<LogEntry>,
    /// PIDs the user switched off manually; don't auto-reactivate for them.
    dismissed: HashSet<u32>,
    /// Fullscreen app seen on the previous tick (auto-start needs two ticks in a row).
    fs_candidate: Option<u32>,
    recovered: bool,
    /// Name of the last game that was auto-started and then stopped by the user.
    pub last_dismissed_auto: Option<String>,
}

/// "msedge.exe ×3, OneDrive.exe"
pub fn group_names<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let mut v: Vec<(String, usize)> = Vec::new();
    for n in names {
        match v.iter_mut().find(|(x, _)| x.eq_ignore_ascii_case(n)) {
            Some(e) => e.1 += 1,
            None => v.push((n.to_string(), 1)),
        }
    }
    v.iter().map(|(n, c)| if *c > 1 { format!("{n} ×{c}") } else { n.clone() }).collect::<Vec<_>>().join(", ")
}

impl GamingMode {
    fn note(&mut self, kind: LogKind, s: impl Into<String>) {
        self.log.push(LogEntry { time: gamewin::local_hms(), text: s.into(), kind });
        if self.log.len() > 300 {
            self.log.remove(0);
        }
    }

    /// Start for `pid` (used by the Processes page). See `activate_with`.
    pub fn activate(&mut self, pid: u32, snap: &Snapshot, cfg: &GamingSettings) {
        self.activate_with(pid, snap, cfg, Trigger::Manual);
    }

    pub fn activate_with(&mut self, pid: u32, snap: &Snapshot, cfg: &GamingSettings, trigger: Trigger) {
        if self.active.as_ref().is_some_and(|a| a.pid == pid) {
            return;
        }
        let name = snap.procs.iter().find(|p| p.pid == pid).map(|p| p.name.clone()).unwrap_or_default();
        if name.is_empty() {
            self.note(LogKind::Warn, format!("PID {pid} is no longer running"));
            return;
        }
        if never_touch(pid, &name) || never_auto(&name) && trigger != Trigger::Manual {
            self.note(LogKind::Warn, format!("{name} can't be used as a game"));
            return;
        }
        if self.active.is_some() {
            self.deactivate();
        }
        self.dismissed.remove(&pid);
        self.note(LogKind::On, format!("Gaming Mode ON for {name} (PID {pid}) — {}", trigger.label()));

        let mut a = Active {
            pid,
            name: name.clone(),
            since: Instant::now(),
            trigger,
            created: gamewin::process_created(pid),
            priority_before: proc_ops::get_priority(pid),
            priority_set: false,
            eco_was_on: false,
            throttled: Vec::new(),
            suspended: Vec::new(),
            power: None,
            failed: HashSet::new(),
        };

        if cfg.disable_game_efficiency && proc_ops::get_efficiency(pid) == Some(true) {
            match proc_ops::set_efficiency(pid, false) {
                Ok(()) => {
                    a.eco_was_on = true;
                    self.note(LogKind::Good, format!("{name}: efficiency mode turned off"));
                }
                Err(e) => self.note(LogKind::Warn, e),
            }
        }
        if cfg.game_priority_high {
            let before = a.priority_before;
            if matches!(before, Some(Priority::High | Priority::Realtime)) {
                self.note(LogKind::Info, format!("{name} already has {} priority", before.map(|p| p.label()).unwrap_or("?")));
            } else {
                match proc_ops::set_priority(pid, Priority::High) {
                    Ok(()) => {
                        a.priority_set = true;
                        let from = before.map(|p| p.label()).unwrap_or("unknown");
                        self.note(LogKind::Good, format!("{name}: priority {from} → High"));
                    }
                    Err(e) => self.note(LogKind::Warn, e),
                }
            }
        }

        let (thr, sus, errs) = a.sweep(snap, cfg);
        if !thr.is_empty() {
            self.note(LogKind::Good, format!("Efficiency mode: {}", group_names(thr.iter().map(String::as_str))));
        }
        if !sus.is_empty() {
            self.note(LogKind::Good, format!("Suspended: {}", group_names(sus.iter().map(String::as_str))));
        }
        for e in errs.into_iter().take(3) {
            self.note(LogKind::Warn, e);
        }

        if cfg.switch_power_plan {
            let plans = power::list();
            match (power::active(&plans).cloned(), power::gaming_target(&plans, &cfg.power_plan).cloned()) {
                (Some(from), Some(to)) if from.guid != to.guid => match power::set_active(&to.guid) {
                    Ok(()) => {
                        self.note(LogKind::Good, format!("Power plan: {} → {}", from.name, to.name));
                        a.power = Some(PowerChange { from, to });
                    }
                    Err(e) => self.note(LogKind::Warn, format!("Power plan: {e}")),
                },
                (Some(from), Some(_)) => self.note(LogKind::Info, format!("Power plan already {}", from.name)),
                (_, None) => self.note(
                    LogKind::Warn,
                    "No High performance plan on this PC — power plan unchanged (add Ultimate Performance on the Gaming page)",
                ),
                (None, _) => self.note(LogKind::Warn, "Couldn't read the active power plan — left unchanged"),
            }
        }

        self.active = Some(a);
        self.save_journal();
    }

    pub fn deactivate(&mut self) {
        let Some(a) = self.active.take() else { return };
        let mins = a.since.elapsed().as_secs() / 60;
        let game_alive = a.created.is_some() && gamewin::process_created(a.pid) == a.created;
        if game_alive {
            if a.eco_was_on {
                let _ = proc_ops::set_efficiency(a.pid, true);
            } else if a.priority_set
                && proc_ops::get_priority(a.pid) == Some(Priority::High)
                && let Some(p) = a.priority_before
            {
                let _ = proc_ops::set_priority(a.pid, p);
            }
        }
        let (mut restored, mut gone) = (0usize, 0usize);
        for t in &a.throttled {
            if t.alive() && proc_ops::set_efficiency(t.pid, false).is_ok() {
                if let Some(p) = t.old_priority
                    && p != Priority::Normal
                {
                    let _ = proc_ops::set_priority(t.pid, p);
                }
                restored += 1;
            } else {
                gone += 1;
            }
        }
        for t in &a.suspended {
            if t.alive() && proc_ops::resume(t.pid).is_ok() {
                restored += 1;
            } else {
                gone += 1;
            }
        }
        let mut power_note = String::new();
        if let Some(pc) = &a.power {
            match power::current() {
                Some(cur) if cur.guid == pc.to.guid => match power::set_active(&pc.from.guid) {
                    Ok(()) => power_note = format!(", power plan back to {}", pc.from.name),
                    Err(e) => power_note = format!(", power plan not restored: {e}"),
                },
                Some(cur) => power_note = format!(", power plan left on {} (changed meanwhile)", cur.name),
                None => {}
            }
        }
        self.note(LogKind::Off, format!("Gaming Mode OFF — {} ({mins} min)", a.name));
        let mut msg = format!("Restored {restored} process{}", if restored == 1 { "" } else { "es" });
        if gone > 0 {
            msg.push_str(&format!(" ({gone} had already exited)"));
        }
        msg.push_str(&power_note);
        self.note(LogKind::Info, msg);
        remove_journal();
    }

    pub fn stop_by_user(&mut self) {
        if let Some(a) = &self.active {
            self.dismissed.insert(a.pid);
            if matches!(a.trigger, Trigger::Auto(_)) {
                self.last_dismissed_auto = Some(a.name.clone());
            }
        }
        self.deactivate();
    }

    /// Called on every new snapshot: auto-start, auto-stop when the game exits, and catch
    /// background processes that started after activation.
    pub fn tick(&mut self, snap: &Snapshot, cfg: &GamingSettings) {
        if !self.recovered {
            self.recovered = true;
            self.recover();
        }
        if !self.dismissed.is_empty() {
            let alive: HashSet<u32> = snap.procs.iter().map(|p| p.pid).collect();
            self.dismissed.retain(|p| alive.contains(p));
        }
        if let Some(a) = &mut self.active {
            if !snap.procs.iter().any(|p| p.pid == a.pid) {
                let n = a.name.clone();
                self.note(LogKind::Info, format!("{n} exited"));
                self.deactivate();
                return;
            }
            let (thr, sus, _) = a.sweep(snap, cfg);
            if !thr.is_empty() || !sus.is_empty() {
                if !thr.is_empty() {
                    self.note(LogKind::Good, format!("Efficiency mode (new): {}", group_names(thr.iter().map(String::as_str))));
                }
                if !sus.is_empty() {
                    self.note(LogKind::Good, format!("Suspended (new): {}", group_names(sus.iter().map(String::as_str))));
                }
                self.save_journal();
            }
            return;
        }
        if !cfg.auto_detect {
            self.fs_candidate = None;
            return;
        }
        let fs_now = if cfg.auto_scope == AutoScope::AnyFullscreen { gamewin::fullscreen_foreground() } else { None };
        let fs_prev = std::mem::replace(&mut self.fs_candidate, fs_now);
        let Some(fg) = snap.foreground_pid else { return };
        if fg == std::process::id() || self.dismissed.contains(&fg) {
            return;
        }
        let Some(p) = snap.procs.iter().find(|p| p.pid == fg) else { return };
        if in_list(&cfg.never_auto, &p.name) {
            return;
        }
        let reason = if in_list(&cfg.games, &p.name) {
            Some("in My games")
        } else if never_auto(&p.name) || p.kind == ProcKind::Windows {
            None
        } else if cfg.auto_scope != AutoScope::MyList && is_known_game(&p.name) {
            Some("popular game")
        } else if fs_now == Some(fg) && fs_prev == Some(fg) {
            Some("fullscreen app")
        } else {
            None
        };
        if let Some(why) = reason {
            self.activate_with(fg, snap, cfg, Trigger::Auto(why));
        }
    }

    // ---------- crash safety ----------

    fn save_journal(&self) {
        let Some(a) = &self.active else { return };
        let j = Journal {
            game: JTouched { pid: a.pid, created: a.created.unwrap_or(0), priority: a.priority_before.map(|p| p.label().to_string()) },
            game_priority_set: a.priority_set,
            game_eco_was_on: a.eco_was_on,
            throttled: a
                .throttled
                .iter()
                .map(|t| JTouched { pid: t.pid, created: t.created.unwrap_or(0), priority: t.old_priority.map(|p| p.label().to_string()) })
                .collect(),
            suspended: a.suspended.iter().map(|t| JTouched { pid: t.pid, created: t.created.unwrap_or(0), priority: None }).collect(),
            power_from: a.power.as_ref().map(|p| p.from.guid.clone()),
            power_to: a.power.as_ref().map(|p| p.to.guid.clone()),
        };
        if let (Some(path), Ok(s)) = (journal_path(), toml::to_string(&j)) {
            if let Some(d) = path.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(path, s);
        }
    }

    /// Undo what a previous RustTM run left behind (it was killed while Gaming Mode was on).
    fn recover(&mut self) {
        let Some(path) = journal_path() else { return };
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        remove_journal();
        let Ok(j) = toml::from_str::<Journal>(&text) else { return };
        let same = |t: &JTouched| t.created != 0 && gamewin::process_created(t.pid) == Some(t.created);
        let prio = |s: &Option<String>| s.as_deref().and_then(|l| Priority::ALL.into_iter().find(|p| p.label() == l));
        let mut n = 0;
        for t in j.suspended.iter().filter(|t| same(t)) {
            if proc_ops::resume(t.pid).is_ok() {
                n += 1;
            }
        }
        for t in j.throttled.iter().filter(|t| same(t)) {
            if proc_ops::set_efficiency(t.pid, false).is_ok() {
                if let Some(p) = prio(&t.priority)
                    && p != Priority::Normal
                {
                    let _ = proc_ops::set_priority(t.pid, p);
                }
                n += 1;
            }
        }
        if same(&j.game) {
            if j.game_eco_was_on {
                let _ = proc_ops::set_efficiency(j.game.pid, true);
            } else if j.game_priority_set
                && let Some(p) = prio(&j.game.priority)
            {
                let _ = proc_ops::set_priority(j.game.pid, p);
            }
        }
        let mut power_note = "";
        if let (Some(from), Some(to)) = (&j.power_from, &j.power_to)
            && power::current().is_some_and(|c| &c.guid == to)
            && power::set_active(from).is_ok()
        {
            power_note = " and the power plan";
        }
        self.note(
            LogKind::Info,
            format!("RustTM didn't close cleanly last time — restored {n} process{}{power_note}", if n == 1 { "" } else { "es" }),
        );
    }
}

impl Drop for GamingMode {
    fn drop(&mut self) {
        // Never leave processes suspended or the power plan switched when RustTM closes.
        self.deactivate();
    }
}

#[derive(Serialize, Deserialize)]
struct JTouched {
    pid: u32,
    created: u64,
    priority: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Journal {
    game: JTouched,
    game_priority_set: bool,
    game_eco_was_on: bool,
    throttled: Vec<JTouched>,
    suspended: Vec<JTouched>,
    power_from: Option<String>,
    power_to: Option<String>,
}

fn journal_path() -> Option<std::path::PathBuf> {
    crate::settings::dir().map(|d| d.join("gaming_restore.toml"))
}

fn remove_journal() {
    if let Some(p) = journal_path() {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_is_for_games() {
        let v = |p: &str| verdict(p, &["MyEmulator.exe".into()], &["boring.exe".into()]);
        for g in [r"D:\SteamLibrary\steamapps\common\TEKKEN 8\Polaris\Binaries\Win64\Polaris-Win64-Shipping.exe", r"C:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe", r"C:\x\cs2.exe", r"C:\x\myemulator.exe"] {
            assert_eq!(v(g), Verdict::Game, "{g}");
        }
        for a in [r"C:\Program Files\Google\Chrome\Application\chrome.exe", r"C:\x\Discord.exe", r"D:\SteamLibrary\steamapps\common\Blender\blender.exe", r"C:\Riot Games\Riot Client\RiotClientServices.exe", r"C:\Windows\System32\notepad.exe", r"C:\x\boring.exe", ""] {
            assert_eq!(v(a), Verdict::Never, "{a}");
        }
        assert_eq!(v(r"C:\Emulators\xenia.exe"), Verdict::Perhaps);
    }
}
