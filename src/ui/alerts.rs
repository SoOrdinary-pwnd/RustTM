//! Overload alert (idea from RustWTM): when total CPU stays ≥ 90 % or memory
//! stays ≥ 95 % for 10 s, a small non-modal card appears in the top-right
//! corner with the top 3 processes and one-click fixes. It hides by itself
//! once the load recovers; "Dismiss" snoozes it for 5 minutes.
//!
//! State lives in a thread-local here (the UI thread only), so `RustTm`
//! doesn't need a field for it.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use egui::{Align, Align2, Color32, Id, Layout, RichText, Ui, vec2};

use super::RustTm;
use super::util;
use crate::sys::proc_ops;

const CPU_ON: f32 = 90.0;
const CPU_OFF: f32 = 85.0;
const MEM_ON: f32 = 95.0;
const MEM_OFF: f32 = 92.0;
const HOLD: Duration = Duration::from_secs(10);
const SNOOZE: Duration = Duration::from_secs(5 * 60);
const CONFIRM_FOR: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Cpu,
    Mem,
}

#[derive(Default)]
struct Watch {
    since: Option<Instant>,
    active: bool,
}

impl Watch {
    /// Hysteresis: turns on after `HOLD` above `on`, off once below `off`.
    fn update(&mut self, v: f32, on: f32, off: f32, now: Instant) {
        if v >= on {
            let since = *self.since.get_or_insert(now);
            if now.duration_since(since) >= HOLD {
                self.active = true;
            }
        } else {
            self.since = None;
            if v < off {
                self.active = false;
            }
        }
    }
    fn pending(&self) -> bool {
        self.since.is_some() && !self.active
    }
}

#[derive(Default)]
struct State {
    cpu: Watch,
    mem: Watch,
    snooze_until: Option<Instant>,
    confirm: Option<(u32, Instant)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

struct Top {
    pid: u32,
    name: String,
    value: String,
    eco: bool,
}

enum Act {
    Eco(u32, String),
    AskEnd(u32),
    End(u32, String),
    Dismiss,
}

pub fn show(app: &mut RustTm, ctx: &egui::Context) {
    let Some(snap) = app.snap.clone() else { return };
    let now = Instant::now();
    let enabled = app.settings.overload_alerts;

    let (show_cpu, show_mem, pending, confirm) = STATE.with_borrow_mut(|st| {
        if !enabled {
            *st = State::default();
            return (false, false, false, None);
        }
        st.cpu.update(snap.cpu.total, CPU_ON, CPU_OFF, now);
        st.mem.update(snap.mem.percent(), MEM_ON, MEM_OFF, now);
        if st.confirm.is_some_and(|(_, t)| now.duration_since(t) > CONFIRM_FOR) {
            st.confirm = None;
        }
        let snoozed = st.snooze_until.is_some_and(|t| now < t);
        let pending = st.cpu.pending() || st.mem.pending();
        (st.cpu.active && !snoozed, st.mem.active && !snoozed, pending, st.confirm.map(|c| c.0))
    });
    if pending {
        // Make sure the 10 s threshold is noticed even if nothing else repaints.
        ctx.request_repaint_after(Duration::from_secs(1));
    }
    if !show_cpu && !show_mem {
        return;
    }

    let top = |kind: Kind| -> Vec<Top> {
        let mut v: Vec<&crate::model::ProcInfo> =
            snap.procs.iter().filter(|p| !proc_ops::is_protected(p.pid, &p.name)).collect();
        match kind {
            Kind::Cpu => v.sort_by(|a, b| b.cpu.total_cmp(&a.cpu)),
            Kind::Mem => v.sort_by_key(|p| std::cmp::Reverse(p.mem)),
        }
        v.into_iter()
            .take(3)
            .map(|p| Top {
                pid: p.pid,
                name: if p.display.is_empty() { p.name.clone() } else { p.display.clone() },
                value: match kind {
                    Kind::Cpu => format!("{:.0}%", p.cpu),
                    Kind::Mem => util::bytes(p.mem),
                },
                eco: p.eco,
            })
            .collect()
    };
    let mut sections = Vec::new();
    if show_cpu {
        sections.push((
            "High CPU usage",
            format!("CPU has been above {CPU_ON:.0}% for 10 s (now {:.0}%)", snap.cpu.total),
            top(Kind::Cpu),
        ));
    }
    if show_mem {
        sections.push((
            "High memory usage",
            format!("Memory has been above {MEM_ON:.0}% for 10 s (now {:.0}%)", snap.mem.percent()),
            top(Kind::Mem),
        ));
    }

    let mut act: Option<Act> = None;
    egui::Area::new(Id::unique("rusttm_overload_alert"))
        .anchor(Align2::RIGHT_TOP, vec2(-16.0, 12.0))
        .order(egui::Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            let v = ui.visuals().clone();
            egui::Frame::new()
                .fill(v.window_fill)
                .stroke(egui::Stroke::new(1.0, Color32::from_rgb(230, 120, 40)))
                .corner_radius(10.0)
                .inner_margin(12.0)
                .shadow(v.window_shadow)
                .show(ui, |ui| {
                    ui.set_width(400.0);
                    for (i, (title, sub, procs)) in sections.iter().enumerate() {
                        if i > 0 {
                            ui.separator();
                        }
                        ui.label(
                            util::strong(util::itext(util::ic::WARNING, title))
                                .color(Color32::from_rgb(240, 140, 50)),
                        );
                        ui.label(RichText::new(sub).small().weak());
                        ui.add_space(4.0);
                        for p in procs {
                            proc_row(ui, p, confirm, &mut act);
                        }
                        if procs.is_empty() {
                            ui.label(RichText::new("No processes that can be managed.").weak());
                        }
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Hides automatically when the load drops.").small().weak());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Dismiss").on_hover_text("Don't show this again for 5 minutes").clicked() {
                                act = Some(Act::Dismiss);
                            }
                        });
                    });
                });
        });

    if let Some(a) = act {
        match a {
            Act::Eco(pid, name) => app.spawn_action(move || {
                proc_ops::set_efficiency(pid, true).map(|_| format!("Efficiency mode turned on for {name}"))
            }),
            Act::AskEnd(pid) => STATE.with_borrow_mut(|st| st.confirm = Some((pid, now))),
            Act::End(pid, name) => {
                STATE.with_borrow_mut(|st| st.confirm = None);
                app.spawn_action(move || proc_ops::kill(pid).map(|_| format!("Ended {name}")));
            }
            Act::Dismiss => STATE.with_borrow_mut(|st| {
                st.snooze_until = Some(now + SNOOZE);
                st.confirm = None;
            }),
        }
    }
    if confirm.is_some() {
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

fn proc_row(ui: &mut Ui, p: &Top, confirm: Option<u32>, act: &mut Option<Act>) {
    ui.horizontal(|ui| {
        ui.set_min_height(26.0);
        ui.add_sized([140.0, 20.0], egui::Label::new(RichText::new(&p.name)).truncate().selectable(false));
        ui.add_sized([56.0, 20.0], egui::Label::new(util::strong(&p.value)).selectable(false));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if confirm == Some(p.pid) {
                let b = egui::Button::new(RichText::new("Confirm end?").color(Color32::WHITE))
                    .fill(Color32::from_rgb(190, 50, 45));
                if ui.add(b).on_hover_text("Click again to really end it. Unsaved data in it is lost.").clicked() {
                    *act = Some(Act::End(p.pid, p.name.clone()));
                }
            } else if ui.button("End task").on_hover_text("Close this program immediately (asks once more first).").clicked() {
                *act = Some(Act::AskEnd(p.pid));
            }
            let eco = ui
                .add_enabled(!p.eco, egui::Button::new(util::itext(util::ic::LEAF, "Efficiency")))
                .on_hover_text(super::processes::EFFICIENCY_TIP)
                .on_disabled_hover_text("Efficiency mode is already on");
            if eco.clicked() {
                *act = Some(Act::Eco(p.pid, p.name.clone()));
            }
        });
    });
}
