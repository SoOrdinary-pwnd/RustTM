//! The volume mixer inside Controls: a slider for each app that plays sound.

use super::*;

pub fn panel(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    round(cx, st, HubAction::MixBack, pos2(r.min.x + 14.0, r.min.y + 15.0), 14.0, G::Left);
    mid(cx.p, r.min.x + 38.0, r.min.y + 15.0, line(cx.p, "Volume of each app", semibold(16.0), fg()));
    let apps = &f.hub.controls.apps;
    let area = Rect::from_min_max(pos2(r.min.x, r.min.y + 38.0), pos2(r.max.x, r.max.y - FOOT_H));
    const H: f32 = 58.0;
    if apps.is_empty() {
        // The list takes a moment.
        let wait = 0.8 - (f.now - st.page_at);
        if wait > 0.0 {
            wake.at(wait);
        } else {
            empty(cx.p, area, "Nothing is playing sound", "Apps show up here once they do");
        }
    }
    let shown = rows(area, apps.len(), H, st, cx.ppp);
    clipped(cx, area, |cx| {
        for (i, row) in shown {
            let a = &apps[i];
            let card = Rect::from_min_max(row.min, pos2(row.max.x, row.max.y - 6.0));
            fill(cx.p, card, 13.0, ink(0.045));
            mid(cx.p, card.min.x + 50.0, card.min.y + 15.0, line_max(cx.p, &a.name, semibold(13.0), fg(), card.width() - 66.0));
            let s = Rect::from_min_max(pos2(card.min.x + 10.0, card.min.y + 20.0), pos2(card.max.x - 12.0, card.max.y));
            let g = if a.muted { G::Muted } else { G::Speaker };
            slider(cx, s, SliderId::App(a.id), a.volume, g, Some(HubAction::AppMute(a.id)), f, st, wake);
        }
    });
    scrollbar(cx.p, area, apps.len(), H, st);
    footer(cx, r, if apps.is_empty() { "" } else { "Click a speaker to mute that app" }, f, r.max.x);
}
