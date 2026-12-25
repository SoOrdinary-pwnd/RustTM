//! The companion's options, shown on the tabs of RustTM's Settings page. Saved to
//! `%APPDATA%\RustTM\companion.toml`; a running companion is told to reload at once.

use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use egui::{Align, Color32, Layout, RichText, Sense, TextureHandle, Ui, vec2};

use super::apps;
use super::config::{self, Config, MAX_SHORTCUTS, MiniCorner, Shortcut};
use crate::sys::companion::{self, Cmd};
use crate::ui::{settings_card as card, settings_row as row, settings_row_text as row_text, settings_sep as sep, settings_toggle as check, util};

const ADD: &str = "\u{E710}";
const DOWN: &str = "\u{E74B}";

type Rgba = Option<Arc<(usize, usize, Vec<u8>)>>;

/// Background work for the shortcut editor (needs COM; never blocks the UI).
#[derive(Default)]
struct Shared {
    apps: Option<Vec<apps::App>>,
    icons: HashMap<String, Rgba>,
    browsed: Option<(String, String)>,
}

enum Job {
    ListApps,
    Icon(String),
    Browse,
}

struct Worker {
    tx: Sender<Job>,
    shared: Arc<Mutex<Shared>>,
    asked: std::collections::HashSet<String>,
    listing: bool,
}

impl Worker {
    fn new(ctx: egui::Context) -> Self {
        let shared: Arc<Mutex<Shared>> = Arc::default();
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let sh = shared.clone();
        let _ = std::thread::Builder::new().name("island-apps".into()).spawn(move || {
            let _com = apps::ComGuard::new();
            while let Ok(job) = rx.recv() {
                match job {
                    Job::ListApps => {
                        let list = apps::installed_apps();
                        if let Ok(mut s) = sh.lock() {
                            s.apps = Some(list);
                        }
                    }
                    Job::Icon(t) => {
                        let icon = apps::icon(&t, 48).map(Arc::new);
                        if let Ok(mut s) = sh.lock() {
                            s.icons.insert(t, icon);
                        }
                    }
                    Job::Browse => {
                        let got = apps::browse_program();
                        if let Ok(mut s) = sh.lock() {
                            s.browsed = got;
                        }
                    }
                }
                ctx.request_repaint();
            }
        });
        Worker { tx, shared, asked: Default::default(), listing: false }
    }

    fn icon(&mut self, target: &str) {
        if self.asked.insert(target.to_string()) {
            let _ = self.tx.send(Job::Icon(target.to_string()));
        }
    }
}

struct Cached {
    cfg: Config,
    mtime: Option<SystemTime>,
    checked: Instant,
    startup: bool,
    city_edit: String,
    claude_edit: String,
    web_edit: String,
    picker_open: bool,
    search: String,
    worker: Option<Worker>,
    textures: HashMap<String, TextureHandle>,
}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

fn file_mtime() -> Option<SystemTime> {
    let p = std::env::var("APPDATA").ok()?;
    std::fs::metadata(std::path::Path::new(&p).join("RustTM").join("companion.toml")).ok()?.modified().ok()
}

// ---------------- the page ----------------

/// What a tab of the Settings page asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Rows for the "Startup & background" card.
    Startup,
    Island,
    Dock,
    Mini,
}

/// Was the picker asked for by the island's "+"? Then its card has to be shown.
pub fn wants_picker() -> bool {
    if !config::take_add_request() {
        return false;
    }
    PICKER.store(true, std::sync::atomic::Ordering::Release);
    true
}

static PICKER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn ui(ui: &mut Ui, part: Part) {
    let Ok(mut guard) = CACHE.lock() else { return };
    // Pick up changes the companion made itself (tray menu, dragging the island / mini monitor).
    let stale = guard.as_ref().is_none_or(|c| c.checked.elapsed() > Duration::from_secs(1) && c.mtime != file_mtime());
    if stale {
        let cfg = Config::load();
        let old = guard.take();
        let (worker, textures) = old.map(|o| (o.worker, o.textures)).unwrap_or_default();
        *guard = Some(Cached {
            city_edit: cfg.city.clone(),
            claude_edit: cfg.claude_target.clone(),
            web_edit: String::new(),
            picker_open: false,
            search: String::new(),
            cfg,
            mtime: file_mtime(),
            checked: Instant::now(),
            startup: config::start_with_windows(),
            worker,
            textures,
        });
    } else if let Some(c) = guard.as_mut()
        && c.checked.elapsed() > Duration::from_secs(1)
    {
        c.checked = Instant::now();
    }
    let Some(c) = guard.as_mut() else { return };
    let before = c.cfg.clone();
    let running = companion::is_running();
    match part {
        Part::Startup => startup(ui, c, running),
        Part::Island => island(ui, c),
        Part::Dock => dock(ui, &mut c.cfg.dock),
        Part::Mini => mini(ui, &mut c.cfg),
    }
    if c.cfg != before {
        c.cfg.save();
        c.mtime = file_mtime();
        if !c.cfg.background && before.background {
            companion::send(Cmd::Exit);
        } else if running {
            companion::send(Cmd::Reload);
        } else if c.cfg.background || c.cfg.mini {
            companion::start();
        }
    }
}

fn startup(ui: &mut Ui, c: &mut Cached, running: bool) {
    let mut bg = c.cfg.background;
    if check(
        ui,
        "Keep running in the background",
        if running { "Running now: island, dock, mini monitor and tray icon stay when RustTM is closed." } else { "Not running right now." },
        "RustTM's small companion (tray icon next to the clock, Dynamic Island, dock, mini monitor) keeps running after you close the main window. It uses no GPU and little memory; closing the main window frees everything the full app used.",
        &mut bg,
    ) {
        c.cfg.background = bg;
        if !bg && c.startup {
            config::set_start_with_windows(false);
            c.startup = false;
        }
    }
    sep(ui);
    ui.add_enabled_ui(c.cfg.background, |ui| {
        let mut st = c.startup;
        if check(
            ui,
            "Start the island and dock with Windows",
            "Dynamic Island, dock, mini monitor and tray icon, when you sign in.",
            "Adds \"RustTM Background\" to your sign-in apps (HKCU Run), so what you turned on is there when you sign in, without the RustTM window. RustTM Setup also adds a task that does this sooner than Windows gets to those apps; it follows this switch. You can also turn it off on the Startup apps page.",
            &mut st,
        ) && config::set_start_with_windows(st)
        {
            c.startup = st;
        }
    });
}

// ---------------- island ----------------

fn island(ui: &mut Ui, c: &mut Cached) {
    if c.worker.is_none() {
        c.worker = Some(Worker::new(ui.ctx().clone()));
    }
    if PICKER.swap(false, std::sync::atomic::Ordering::AcqRel) {
        open_picker(c);
    }
    let on = c.cfg.island;
    card(ui, "Dynamic Island", "A black pill on your screen with the song playing, synced lyrics, time, weather, CPU / GPU, your apps and a power menu. Hover it to open it.", |ui| {
        check(
            ui,
            "Show the Dynamic Island",
            "Hover it to expand; click empty space to open it.",
            "Turns the island on or off (remembered across restarts). It shows the song playing in Spotify (or any app that uses Windows media controls), the time, the weather and CPU / GPU usage.",
            &mut c.cfg.island,
        );
        ui.add_enabled_ui(c.cfg.island, |ui| {
            sep(ui);
            row(
                ui,
                "Position",
                "Drag the island anywhere. It snaps to edges and corners.",
                "Press and hold the island (or drag it) to move it to any spot on any monitor. Near an edge or corner it snaps into place; its spot is remembered for each monitor. Right-click the island or use the tray menu to put it back.",
                |ui| {
                    if ui.button(util::itext(util::ic::REFRESH, "Reset position")).on_hover_text("Back to the top centre of the main display").clicked() {
                        c.cfg.reset_island_position();
                    }
                },
            );
            sep(ui);
            check(
                ui,
                "Attach to the screen edge",
                "Grows out of the edge like a phone's notch.",
                "At an edge or corner of the screen the island touches the edge and curves into it. Off: it floats a little away from the edge.",
                &mut c.cfg.notch,
            );
            sep(ui);
            check(
                ui,
                "Vertical when docked to a side",
                "On the left or right edge, the island turns into a tall slim capsule.",
                "When you drop the island at the left or right edge of the screen it switches to a vertical layout (art, time, weather and stats stacked), and opens as a vertical card. Turn off to keep it horizontal everywhere.",
                &mut c.cfg.island_vertical,
            );
            sep(ui);
            check(
                ui,
                "Show CPU / GPU usage",
                "Live CPU and GPU usage in the pill.",
                "CPU and GPU usage in the slim island; CPU, GPU (with temperature) and RAM when it's open.",
                &mut c.cfg.island_stats,
            );
            sep(ui);
            check(
                ui,
                "Show the power button",
                "Lock, Sleep, Restart and Shut down from the island.",
                "Adds a power button next to your app shortcuts. Click it, then pick Lock, Sleep, Restart or Shut down. Restart and Shut down always ask \"are you sure?\" first, and Windows still lets apps with unsaved work stop it. Nothing happens on hover.",
                &mut c.cfg.power_button,
            );
        });
    });
    if !on {
        ui.add_space(4.0);
        ui.label(RichText::new("The island is off. Turn it on to use the greyed-out options.").small().weak());
    }

    card(ui, "Games & full screen", "What the island does while something covers the whole screen.", |ui| {
        check(
            ui,
            "Show FPS in games",
            "In the island and the mini monitor, while a game is in front.",
            "Only for games: known ones, those in your list on the Gaming Mode page, those from Steam, Epic, Riot and Xbox folders, and full-screen programs that behave like one. Never for browsers, video players or other apps. Windows counts the frames itself; nothing is loaded into the game. Needs \"Always open with administrator permission\".",
            &mut c.cfg.fps,
        );
        sep(ui);
        ui.add_enabled_ui(c.cfg.island, |ui| {
            check(
                ui,
                "Hide over fullscreen apps",
                "Gets out of the way of fullscreen videos and presentations.",
                "While the app in front covers the whole screen (fullscreen videos, presentations), the island hides itself and comes back afterwards. Games are covered by the option below.",
                &mut c.cfg.island_hide_fullscreen,
            );
        });
        sep(ui);
        ui.add_enabled_ui(c.cfg.island || c.cfg.mini, |ui| {
            check(
                ui,
                "Stay on top of games",
                "Fullscreen and borderless games keep the island and mini monitor on top.",
                "When the fullscreen app is a game (it keeps the GPU or CPU busy), the island stays over it instead of hiding. While you play (mouse pointer hidden) clicks go straight through to the game, so it never takes a shot or turns the camera; in the game's menus you can use it as usual. Games in true exclusive fullscreen draw over every window: set them to borderless (or Windows' default fullscreen) to see the island.",
                &mut c.cfg.stay_over_games,
            );
        });
    });

    card(ui, "Time & date", "For the island, its calendar and the dock.", |ui| {
        row(
            ui,
            "Clock format",
            "12-hour (2:05 PM) or 24-hour (14:05).",
            "\"Windows\" follows your Windows time format (Windows Settings → Time & language → Language & region).",
            |ui| {
                for (label, v, tip) in [("24-hour", Some(true), "14:05"), ("12-hour", Some(false), "2:05 PM"), ("Windows", None, "Same as the Windows clock")] {
                    if ui.selectable_label(c.cfg.clock_24h == v, label).on_hover_text(tip).clicked() {
                        c.cfg.clock_24h = v;
                    }
                }
            },
        );
        sep(ui);
        row(ui, "Date format", "How the island, its calendar and the dock write dates.", "Day first (22/12/2026) or month first (12/22/2026).", |ui| {
            for (label, v) in [("MM/DD/YYYY", true), ("DD/MM/YYYY", false)] {
                if ui.selectable_label(c.cfg.month_first == v, label).clicked() {
                    c.cfg.month_first = v;
                }
            }
        });
        ui.add_enabled_ui(c.cfg.island, |ui| {
            sep(ui);
            check(
                ui,
                "Show the date",
                "Today's date next to the island's clock.",
                "Shows today's date in the closed island. The open island always shows it.",
                &mut c.cfg.show_date,
            );
            sep(ui);
            check(
                ui,
                "Show seconds",
                "Seconds in the island's clock.",
                "Adds seconds to the island's clock. The island then redraws once per second instead of once per minute — still tiny, but off is the lightest.",
                &mut c.cfg.show_seconds,
            );
        });
    });

    card(ui, "Weather", "Current weather in the island.", |ui| {
        ui.add_enabled_ui(c.cfg.island, |ui| {
            check(
                ui,
                "Show weather",
                "Temperature and conditions in the island.",
                "Current weather from Open-Meteo (open-meteo.com, free, no account), refreshed every 15 minutes.",
                &mut c.cfg.show_weather,
            );
            ui.add_enabled_ui(c.cfg.show_weather, |ui| {
                sep(ui);
                row(
                    ui,
                    "City",
                    "Leave empty to detect it from your internet connection.",
                    "Type a city (e.g. \"London\") and press Enter. When empty, the approximate location of your internet connection is looked up once per start (ipapi.co / ipwho.is).",
                    |ui| {
                        let r = ui.add(egui::TextEdit::singleline(&mut c.city_edit).hint_text("Automatic").desired_width(170.0));
                        if r.lost_focus() && c.city_edit.trim() != c.cfg.city {
                            c.cfg.city = c.city_edit.trim().to_string();
                        }
                    },
                );
                sep(ui);
                row(ui, "Units", "Temperature unit.", "Celsius (°C) or Fahrenheit (°F).", |ui| {
                    if ui.selectable_label(c.cfg.fahrenheit, "°F").on_hover_text("Fahrenheit").clicked() {
                        c.cfg.fahrenheit = true;
                    }
                    if ui.selectable_label(!c.cfg.fahrenheit, "°C").on_hover_text("Celsius").clicked() {
                        c.cfg.fahrenheit = false;
                    }
                });
            });
        });
    });

    card(ui, "Music & lyrics", "The song playing shows in the island by itself.", |ui| {
        ui.add_enabled_ui(c.cfg.island, |ui| {
            check(
                ui,
                "Show lyrics",
                "Synced lyrics in the open island, like Spotify.",
                "When you open the island, the lyrics scroll along with the song: the line being sung is bright, the others dimmed. Songs without lyrics just say \"No lyrics found\" (nothing is ever skipped). Lyrics come from LRCLIB (lrclib.net, free, no account) and are cached in %APPDATA%\\RustTM\\lyrics, so a song is only looked up once.",
                &mut c.cfg.show_lyrics,
            );
            ui.add_enabled_ui(c.cfg.show_lyrics, |ui| {
                sep(ui);
                row(ui, "Lines shown", "How many lyric lines are visible at once.", "More lines make the open island taller.", |ui| {
                    let mut n = c.cfg.lyric_lines.clamp(3, 7) as u32;
                    if ui.add(egui::Slider::new(&mut n, 3..=7).show_value(true)).changed() {
                        c.cfg.lyric_lines = n as u8;
                    }
                });
            });
        });
    });

    card(ui, "Search & clipboard", "The Search and Clipboard tabs of the open island.", |ui| {
        ui.add_enabled_ui(c.cfg.island, |ui| {
            row(
                ui,
                "Search shortcut",
                "Opens the island's search from anywhere.",
                "Finds apps, open windows, settings and files, and works out sums. If another app already uses the shortcut, Win+Alt+Space is used instead. File names are only read into memory while you use search.",
                |ui| {
                    const KEYS: [(&str, &str); 4] = [("alt", "Alt+Space"), ("ctrl", "Ctrl+Space"), ("win+alt", "Win+Alt+Space"), ("off", "Off")];
                    let now = KEYS.iter().find(|k| k.0 == c.cfg.search_key).map_or("Off", |k| k.1);
                    egui::ComboBox::from_id_salt("search-key").selected_text(now).show_ui(ui, |ui| {
                        for (key, label) in KEYS {
                            ui.selectable_value(&mut c.cfg.search_key, key.to_string(), label);
                        }
                    });
                },
            );
            sep(ui);
            check(
                ui,
                "Clipboard history",
                "Keeps the last things you copied in the Clipboard tab.",
                "Kept in memory only and gone when RustTM's background app closes, except text you pin, which is stored encrypted for your Windows account. Items that password managers mark as private are never kept.",
                &mut c.cfg.clipboard_history,
            );
        });
    });

    card(
        ui,
        "App shortcuts",
        "App buttons at the bottom of the open island. Pick any app from your Start menu, a program file, or a website. The island's + tile (always there) opens this picker too; right-click a tile on the island to remove it.",
        |ui| shortcuts_editor(ui, c),
    );
}

// ---------------- mini monitor ----------------

fn mini(ui: &mut Ui, cfg: &mut Config) {
    card(ui, "Mini monitor", "A small card with CPU, GPU and RAM that stays on top of other windows.", |ui| {
        check(
            ui,
            "Show the mini monitor",
            "Small always-on-top card with CPU, GPU and RAM.",
            "A small glass card that stays on top of other windows with CPU, GPU (and temperature) and RAM usage and 60-second graphs. Drag it anywhere; right-click it for corner positions.",
            &mut cfg.mini,
        );
        ui.add_enabled_ui(cfg.mini, |ui| {
            sep(ui);
            row(
                ui,
                "Position",
                if cfg.mini_corner == MiniCorner::Custom { "Custom spot (dragged). Pick a corner to reset." } else { "Corner of the main screen." },
                "Where the mini monitor sits. You can also drag it anywhere; it snaps to a corner when you drop it close to one.",
                |ui| {
                    egui::ComboBox::from_id_salt("companion-mini-corner").selected_text(cfg.mini_corner.label()).show_ui(ui, |ui| {
                        for corner in [MiniCorner::TopRight, MiniCorner::TopLeft, MiniCorner::BottomRight, MiniCorner::BottomLeft] {
                            ui.selectable_value(&mut cfg.mini_corner, corner, corner.label());
                        }
                    });
                },
            );
            sep(ui);
            check(
                ui,
                "Hide over fullscreen apps",
                "Off = stays visible as an overlay in borderless games.",
                "Leave this off to use the mini monitor as an in-game overlay (works with borderless / windowed fullscreen; exclusive fullscreen games draw over everything). Turn it on to hide it while something is fullscreen.",
                &mut cfg.mini_hide_fullscreen,
            );
            sep(ui);
            check(
                ui,
                "Network speed and ping",
                "Download, upload, and how fast the internet answers.",
                "The ping is measured to Cloudflare's public address 1.1.1.1 every two seconds, only while the mini monitor is on screen. Your game's own server can be nearer or farther.",
                &mut cfg.mini_net,
            );
        });
    });
}

// ---------------- dock ----------------

fn dock(ui: &mut Ui, d: &mut config::DockCfg) {
    let on = d.on;
    card(ui, "Dock", "A glass bar with your apps at the bottom of the main screen, in place of the Windows taskbar.", |ui| {
        check(
            ui,
            "Use the dock instead of the taskbar",
            "Hides the Windows taskbar while the dock is on.",
            "The taskbar comes back when you turn this off or RustTM closes, even if it crashes. Pins start as a copy of your taskbar. Right-click an app in the dock to pin, move or close it.",
            &mut d.on,
        );
        ui.add_enabled_ui(d.on, |ui| {
            sep(ui);
            check(ui, "Hide the dock automatically", "Slides away until you touch the bottom of the screen.", "Off: the dock stays, and maximised windows end above it. Windows then rearranges the desktop icons to fit; it puts them back when you turn this on again or turn the dock off.", &mut d.auto_hide);
            sep(ui);
            row(ui, "Icon size", "Icons shrink by themselves when they wouldn't fit.", "Smaller screens and laptops may look better with smaller icons.", |ui| {
                // Rebuilding the dock for every step of a drag would flicker: apply on release.
                let id = egui::Id::unique("dock-size");
                let mut n = ui.data(|x| x.get_temp::<u8>(id)).unwrap_or(d.size);
                let r = ui.add(egui::Slider::new(&mut n, config::DOCK_MIN..=config::DOCK_MAX));
                if r.dragged() || (r.changed() && r.has_focus()) {
                    ui.data_mut(|x| x.insert_temp(id, n));
                }
                if (r.drag_stopped() || r.changed()) && !r.dragged() {
                    d.size = n.clamp(config::DOCK_MIN, config::DOCK_MAX);
                    ui.data_mut(|x| x.remove::<u8>(id));
                }
            });
        });
    });
    if !on {
        ui.add_space(4.0);
        ui.label(RichText::new("The dock is off. Turn it on to use the greyed-out options.").small().weak());
    }

    card(ui, "Apps & buttons", "What stands in the dock. Everything here can also be removed by right-clicking it in the dock.", |ui| {
        ui.add_enabled_ui(d.on, |ui| {
            row_text(ui, "Show in the dock", "Tick what you want to see.", "Everything here can also be removed by right-clicking it in the dock.");
            ui.add_space(6.0);
            egui::Grid::new("dock-parts").num_columns(4).spacing(vec2(28.0, 8.0)).show(ui, |ui| {
                let parts = [
                    ("Start", &mut d.start),
                    ("Search", &mut d.search),
                    ("Background apps", &mut d.background),
                    ("Quick controls", &mut d.status),
                    ("Language", &mut d.language),
                    ("Time", &mut d.time),
                    ("Date", &mut d.date),
                    ("Show desktop", &mut d.desktop),
                    ("Add button", &mut d.add),
                ];
                for (i, (label, v)) in parts.into_iter().enumerate() {
                    ui.checkbox(v, label);
                    if i % 4 == 3 {
                        ui.end_row();
                    }
                }
            });
            ui.add_space(4.0);
            sep(ui);
            row(ui, "Pinned apps", "Start again with what is pinned to the Windows taskbar.", "Replaces the dock's pins with a copy of your taskbar's.", |ui| {
                if ui.button(util::itext(util::ic::REFRESH, "Copy from the taskbar")).clicked() {
                    d.pins = None;
                }
            });
        });
    });

    card(ui, "Start menu", "RustTM's own Start menu, opened from the dock.", |ui| {
        ui.add_enabled_ui(d.on, |ui| {
            check(ui, "RustTM's Start menu", "Pinned and recent apps, search, your account and power.", "Opens from the dock's Start button. Windows' own Start menu stays one right-click on the button away. Recent apps come from the list Windows keeps; nothing leaves this PC.", &mut d.own_start);
            ui.add_enabled_ui(d.own_start, |ui| {
                sep(ui);
                check(ui, "The Windows key opens it", "Win with another key works as always.", "Only a tap of the Windows key on its own is taken over.", &mut d.win_key);
                ui.add_enabled_ui(d.win_key, |ui| {
                    sep(ui);
                    check(ui, "In full-screen games too", "Also over full-screen videos.", "Press the Windows key again, or Esc, to go back to the game. Turn this off to get Windows' own Start menu while something covers the whole screen.", &mut d.win_key_full);
                });
            });
        });
    });

    card(ui, "Dock animations", "How the dock moves.", |ui| {
        ui.add_enabled_ui(d.on, |ui| {
            check(ui, "Window previews", "Point at an app to see its open windows.", "Live pictures of the app's windows, drawn by Windows itself, the same way its taskbar does it. Click one to go to it, or its X to close it. Games are never pictured.", &mut d.previews);
            sep(ui);
            check(ui, "Magnify icons", "Icons grow under the pointer.", "The icons next to the pointer swell a little, so small ones are easier to hit.", &mut d.magnify);
            sep(ui);
            check(ui, "Genie animation", "Windows pour out of their icon and back into it.", "Plays when you open, restore or minimise a window from the dock. It uses the graphics card for that half second only, and stays off when animations are turned off in Windows.", &mut d.genie);
        });
    });
}

// ---------------- shortcuts ----------------

/// Texture for an icon from the worker (or None while loading / when there is none).
fn icon_tex(ui: &Ui, c: &mut Cached, target: &str) -> Option<egui::TextureId> {
    if let Some(t) = c.textures.get(target) {
        return Some(t.id());
    }
    let w = c.worker.as_mut()?;
    w.icon(target);
    let img = w.shared.lock().ok()?.icons.get(target).cloned()??;
    let (iw, ih, rgba) = &*img;
    let tex = ui.ctx().load_texture(format!("app-{target}"), egui::ColorImage::from_rgba_unmultiplied([*iw, *ih], rgba), egui::TextureOptions::LINEAR);
    let id = tex.id();
    c.textures.insert(target.to_string(), tex);
    Some(id)
}

fn shortcut_icon(ui: &mut Ui, c: &mut Cached, target: &str, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let p = ui.painter();
    match target {
        config::RUSTTM_TARGET => super::icons::rusttm_logo(p, rect),
        config::CLAUDE_TARGET => super::icons::claude_logo(p, rect.center(), size * 0.42, super::icons::CLAUDE),
        t if apps::is_url(t) => {
            let col = ui.visuals().text_color();
            super::icons::globe(p, rect.center(), size * 0.85, col);
        }
        t => match icon_tex(ui, c, t) {
            Some(id) => {
                ui.painter().image(id, rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            }
            None => {
                let col = ui.visuals().weak_text_color();
                super::icons::app(ui.painter(), rect.center(), size * 0.8, col);
            }
        },
    }
}

fn describe(target: &str) -> String {
    match target {
        config::RUSTTM_TARGET => "Opens RustTM".into(),
        config::CLAUDE_TARGET => "Opens the Claude app (or claude.ai)".into(),
        t if t.starts_with("shell:AppsFolder\\") => "Start menu app".into(),
        t => t.to_string(),
    }
}

fn shortcuts_editor(ui: &mut Ui, c: &mut Cached) {
    let n = c.cfg.shortcuts.len();
    let mut swap: Option<(usize, usize)> = None;
    let mut remove: Option<usize> = None;
    if n == 0 {
        ui.label(RichText::new("No shortcuts. Add an app below.").weak());
    }
    for i in 0..n {
        let sc = c.cfg.shortcuts[i].clone();
        egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    shortcut_icon(ui, c, &sc.target, 24.0);
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.label(&sc.name);
                        ui.label(RichText::new(describe(&sc.target)).small().weak()).on_hover_text(&sc.target);
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if util::icon_button(ui, util::ic::DELETE, "Remove from the island").clicked() {
                            remove = Some(i);
                        }
                        ui.add_enabled_ui(i + 1 < n, |ui| {
                            if util::icon_button(ui, DOWN, "Move right (later in the dock)").clicked() {
                                swap = Some((i, i + 1));
                            }
                        });
                        ui.add_enabled_ui(i > 0, |ui| {
                            if util::icon_button(ui, util::ic::UP, "Move left (earlier in the dock)").clicked() {
                                swap = Some((i - 1, i));
                            }
                        });
                    });
                });
            });
        ui.add_space(4.0);
    }
    if let Some((a, b)) = swap {
        c.cfg.shortcuts.swap(a, b);
    }
    if let Some(i) = remove {
        c.cfg.shortcuts.remove(i);
    }

    let full = c.cfg.shortcuts.len() >= MAX_SHORTCUTS;
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(!full, |ui| {
            if ui
                .button(util::itext(ADD, "Add app…"))
                .on_hover_text("Pick from the apps in your Start menu (Store apps too)")
                .clicked()
            {
                open_picker(c);
            }
            if ui.button(util::itext(util::ic::FOLDER, "Browse for a program…")).on_hover_text("Choose an .exe or a shortcut file").clicked()
                && let Some(w) = c.worker.as_mut()
            {
                let _ = w.tx.send(Job::Browse);
            }
        });
        if ui.button("Restore defaults").on_hover_text("RustTM and Claude").clicked() {
            c.cfg.shortcuts = config::default_shortcuts();
        }
    });
    ui.add_enabled_ui(!full, |ui| {
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut c.web_edit).hint_text("Website, e.g. youtube.com").desired_width(220.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button(util::itext(util::ic::WORLD, "Add website")).clicked() || enter) && !c.web_edit.trim().is_empty() {
                let mut url = c.web_edit.trim().to_string();
                if !apps::is_url(&url) {
                    url = format!("https://{url}");
                }
                let name = url.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.");
                let name = name.split('/').next().unwrap_or(name).to_string();
                add_shortcut(&mut c.cfg, Shortcut { name, target: url });
                c.web_edit.clear();
            }
        });
    });
    if full {
        ui.label(RichText::new(format!("The island has room for {MAX_SHORTCUTS} apps. Remove one to add another.")).small().weak());
    }
    // A program picked in the Browse dialog.
    let browsed = c.worker.as_ref().and_then(|w| w.shared.lock().ok().and_then(|mut s| s.browsed.take()));
    if let Some((name, path)) = browsed {
        add_shortcut(&mut c.cfg, Shortcut { name, target: path });
        c.picker_open = false;
    }
    if c.cfg.shortcuts.iter().any(|s| s.target == config::CLAUDE_TARGET) {
        ui.add_space(4.0);
        sep(ui);
        row(
            ui,
            "Claude button opens",
            "Empty = the Claude app if installed, otherwise claude.ai.",
            "What the Claude button opens. Leave empty to use the Claude desktop app (or claude.ai in your browser when it isn't installed), or enter a program path or web address. Press Enter to save.",
            |ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut c.claude_edit).hint_text("Automatic").desired_width(170.0));
                if r.lost_focus() && c.claude_edit.trim() != c.cfg.claude_target {
                    c.cfg.claude_target = c.claude_edit.trim().to_string();
                }
            },
        );
    }
    if c.picker_open {
        picker(ui, c);
    }
}

fn open_picker(c: &mut Cached) {
    c.picker_open = true;
    c.search.clear();
    if let Some(w) = c.worker.as_mut()
        && !w.listing
    {
        w.listing = true;
        let _ = w.tx.send(Job::ListApps);
    }
}

fn add_shortcut(cfg: &mut Config, sc: Shortcut) {
    if cfg.shortcuts.len() < MAX_SHORTCUTS && !cfg.shortcuts.iter().any(|s| s.target == sc.target) {
        cfg.shortcuts.push(sc);
    }
}

/// "Add app" window: every Start menu app with its icon, and a search box.
fn picker(ui: &mut Ui, c: &mut Cached) {
    let ctx = ui.ctx().clone();
    let mut open = true;
    let mut chosen: Option<apps::App> = None;
    egui::Window::new("Add an app to the island")
        .open(&mut open)
        .collapsible(false)
        .resizable(true)
        .default_size(vec2(420.0, 480.0))
        .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .show(&ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(util::ic::SEARCH).family(util::icons()));
                ui.add(egui::TextEdit::singleline(&mut c.search).hint_text("Search apps").desired_width(f32::INFINITY))
                    .request_focus();
            });
            ui.horizontal(|ui| {
                if ui.button(util::itext(util::ic::FOLDER, "Browse for a program…")).on_hover_text("Choose an .exe or a shortcut file").clicked()
                    && let Some(w) = c.worker.as_mut()
                {
                    let _ = w.tx.send(Job::Browse);
                }
                ui.label(RichText::new("Websites: use \"Add website\" under App shortcuts.").small().weak());
            });
            if c.cfg.shortcuts.len() >= MAX_SHORTCUTS {
                ui.label(
                    RichText::new(format!("The island has room for {MAX_SHORTCUTS} apps. Remove one (under App shortcuts) to add another."))
                        .color(ui.visuals().warn_fg_color),
                );
            }
            ui.add_space(6.0);
            let list = c.worker.as_ref().and_then(|w| w.shared.lock().ok().and_then(|s| s.apps.clone()));
            let Some(list) = list else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading your Start menu…");
                });
                return;
            };
            let q = c.search.trim().to_lowercase();
            let matches: Vec<&apps::App> = list.iter().filter(|a| q.is_empty() || a.name.to_lowercase().contains(&q)).collect();
            if matches.is_empty() {
                ui.label(RichText::new("No apps match. Try \"Browse for a program…\" instead.").weak());
            }
            let row_h = 34.0;
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, row_h, matches.len(), |ui, range| {
                for a in &matches[range] {
                    let added = c.cfg.shortcuts.iter().any(|s| s.target == a.target);
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.hovered() {
                        ui.painter().rect_filled(rect, 6.0, ui.visuals().widgets.hovered.weak_bg_fill);
                    }
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 5.0))).layout(Layout::left_to_right(Align::Center)));
                    shortcut_icon(&mut child, c, &a.target, 24.0);
                    child.add_space(8.0);
                    child.label(&a.name);
                    if added {
                        child.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new("Added").small().weak());
                        });
                    }
                    if resp.clicked() && !added {
                        chosen = Some((*a).clone());
                    }
                }
            });
        });
    if let Some(a) = chosen {
        add_shortcut(&mut c.cfg, Shortcut { name: a.name, target: a.target });
        open = false;
    }
    if !open {
        c.picker_open = false;
    }
}
