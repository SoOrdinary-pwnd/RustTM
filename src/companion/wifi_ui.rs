//! The Wi-Fi panel inside Controls: networks, password form, details, QR code and hotspot.

use super::*;

/// Head of every part: back, title, and what stands at the right. Returns the space below.
fn head(cx: &mut Cx, r: Rect, st: &mut PagesUi, title: &str, right: f32) -> Rect {
    round(cx, st, HubAction::WifiBack, pos2(r.min.x + 14.0, r.min.y + 15.0), 14.0, G::Left);
    mid(cx.p, r.min.x + 38.0, r.min.y + 15.0, line_max(cx.p, title, semibold(16.0), fg(), right - r.min.x - 46.0));
    Rect::from_min_max(pos2(r.min.x, r.min.y + 38.0), r.max)
}

/// A switch whose right edge is at `right`; returns its left edge.
fn toggle(cx: &mut Cx, st: &mut PagesUi, a: HubAction, right: f32, cy: f32, on: bool, enabled: bool) -> f32 {
    let r = Rect::from_min_max(pos2(right - 38.0, cy - 11.0), pos2(right, cy + 11.0));
    let hit = if enabled { cx.button(Btn::Hub(a), r.expand(4.0)) } else { (false, false) };
    let t = st.touch(Btn::Hub(a), hit, on);
    let dim_ = if enabled { 1.0 } else { 0.5 };
    shapes::capsule(cx.p, r, mix(ink(0.14 + 0.06 * t.hover), accent(), t.on).gamma_multiply(dim_));
    let x = r.min.x + 11.0 + 16.0 * t.on;
    shapes::circle(cx.p, pos2(x, cy + 0.6), 8.6, Color32::from_black_alpha(40));
    shapes::circle(cx.p, pos2(x, cy), 8.0 + 0.8 * t.hover - 0.8 * t.down.max(0.0), Color32::WHITE.gamma_multiply(dim_));
    r.min.x
}

/// Small icon button of a list row; moves `right` along.
fn small(cx: &mut Cx, a: HubAction, right: &mut f32, cy: f32, g: G) {
    let b = Rect::from_center_size(pos2(*right - 14.0, cy), vec2(28.0, 28.0));
    let (h, d) = cx.button(Btn::Hub(a), b);
    shapes::circle(cx.p, b.center(), 14.0, ink(if d { 0.2 } else if h { 0.14 } else { 0.0 }));
    glyphs::draw(cx.p, b.center(), 16.0, if h { fg() } else { dim() }, g);
    *right -= 30.0;
}

fn bars(signal: u8) -> u8 {
    match signal {
        0..=9 => 0,
        10..=34 => 1,
        35..=54 => 2,
        55..=77 => 3,
        _ => 4,
    }
}

/// Something to say, and no room for it beside the buttons: they step aside for a moment.
fn talking(f: &Frame) -> bool {
    f.narrow && f.hub.note.is_some()
}

pub fn panel(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    match f.hub.wifi_form.view {
        WifiView::Closed => {}
        WifiView::List => networks(cx, r, f, st, wake),
        WifiView::Key(id) => form(cx, r, f, st, wake, Some(id)),
        WifiView::Hidden => form(cx, r, f, st, wake, None),
        WifiView::Info(id) => info(cx, r, f, st, id),
        WifiView::Share => share(cx, r, f, st),
    }
}

fn networks(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    let w = f.hub.wifi;
    let on = w.ready && st.switch(HubAction::Wifi, w.on);
    let cy = r.min.y + 15.0;
    let mut x = r.max.x;
    if w.adapter {
        x = toggle(cx, st, HubAction::Wifi, x, cy, on, true) - 12.0;
        if on {
            let a = HubAction::WifiScan;
            let c = pos2(x - 14.0, cy);
            let hit = cx.button(Btn::Hub(a), Rect::from_center_size(c, vec2(28.0, 28.0)));
            let t = st.touch(Btn::Hub(a), hit, w.scanning);
            shapes::circle(cx.p, c, 14.0, ink(0.07 + 0.08 * t.hover + 0.08 * t.down.max(0.0)));
            if w.scanning {
                // Three dots that take turns: the search is running.
                for i in 0..3 {
                    let ph = (f.now * 1.6 - i as f64 * 0.18).rem_euclid(1.0) as f32;
                    let k = (1.0 - (ph * 2.0 - 1.0).abs()).powi(2);
                    shapes::circle(cx.p, pos2(c.x + (i as f32 - 1.0) * 6.0, cy), 1.7 + 0.7 * k, mix(dim(), accent(), k));
                }
                wake.at(1.0 / 30.0);
            } else {
                glyphs::draw(cx.p, c, t.icon(16.0), fg(), G::Refresh);
            }
            x -= 34.0;
        }
    }
    let body = head(cx, r, st, "Wi-Fi", x);

    // ---- hotspot, below the list ----
    let mut bottom = r.max.y - FOOT_H;
    if let Some(h) = &w.hotspot {
        let card = Rect::from_min_max(pos2(r.min.x, bottom - 46.0), pos2(r.max.x, bottom - 2.0));
        fill(cx.p, card, 13.0, ink(0.045));
        let cy = card.center().y;
        let mut right = toggle(cx, st, HubAction::WifiHotspot, card.max.x - 10.0, cy, h.on != h.busy, !h.busy) - 8.0;
        if h.on && !h.busy {
            small(cx, HubAction::WifiShareHotspot, &mut right, cy, G::Qr);
        }
        glyphs::draw(cx.p, pos2(card.min.x + 21.0, cy), 18.0, if h.on { accent() } else { dim() }, G::Hotspot);
        let tx = card.min.x + 42.0;
        let state = match (h.busy, h.on) {
            (true, _) => "One moment…".to_string(),
            (_, false) if f.narrow => "Share this PC's internet".into(),
            (_, false) => "Share this PC's internet with your phone".into(),
            (_, true) => format!("{} · {}", h.name, match h.clients { 0 => "nobody connected".into(), 1 => "1 device".into(), n => format!("{n} devices") }),
        };
        mid(cx.p, tx, cy - 9.0, line_max(cx.p, "Mobile hotspot", semibold(13.5), fg(), right - tx));
        mid(cx.p, tx, cy + 9.0, line_max(cx.p, &state, regular(12.5), dim(), right - tx));
        bottom = card.min.y - 6.0;
    }

    // ---- networks ----
    const H: f32 = 46.0;
    let area = Rect::from_min_max(body.min, pos2(r.max.x, bottom));
    let nets: &[WifiNet] = if on { &w.nets } else { &[] };
    // The first time, Windows 11 asks whether RustTM may use the location. Usually it knows, and
    // the networks are there in a moment.
    let wait = if w.ready && !w.asking { 0.0 } else { 1.2 - (f.now - st.page_at) };
    let hidden = w.asking || w.denied && !nets.iter().any(|n| n.in_range);
    if !w.ready || w.adapter && on && w.asking && wait > 0.0 {
        if wait > 0.0 {
            wake.at(wait);
        }
        empty(cx.p, area, "One moment…", "Reading the networks");
    } else if !w.adapter {
        empty(cx.p, area, "No Wi-Fi adapter found", if f.narrow { "Or it is off in Device Manager" } else { "This PC has none, or it is turned off in Device Manager" });
    } else if !on {
        empty(cx.p, area, "Wi-Fi is off", "Turn it on with the switch above");
    } else if hidden {
        let c = area.center();
        let (title, one, two) = match (w.asking, f.narrow) {
            (true, false) => ("Windows is asking for permission", "Choose Yes in its question about your location: only then", "does it show the networks. Missed it? Allow it here:"),
            (true, true) => ("Windows is asking for permission", "Choose Yes in its location question.", "Missed it? Allow it here:"),
            (false, false) => ("Windows hides the networks", "It only shows them to apps that may use your location.", "Allow \u{201c}desktop apps\u{201d} there, then come back."),
            (false, true) => ("Windows hides the networks", "It shows them once location is allowed.", "Allow \u{201c}desktop apps\u{201d} there, then come back."),
        };
        centred(cx.p, pos2(c.x, c.y - 34.0), line(cx.p, title, semibold(14.5), fg()));
        centred(cx.p, pos2(c.x, c.y - 14.0), line_max(cx.p, one, regular(13.0), dim(), area.width()));
        centred(cx.p, pos2(c.x, c.y + 3.0), line_max(cx.p, two, regular(13.0), dim(), area.width()));
        let g = line(cx.p, "Open location settings", semibold(12.5), fg()).size().x + 20.0;
        text_button(cx, st, HubAction::WifiLocation, c.x + g / 2.0, c.y + 30.0, "Open location settings", false);
    } else if nets.is_empty() {
        empty(cx.p, area, if w.scanning { "Looking for networks…" } else { "No networks in range" }, "");
    }
    let n = if hidden { 0 } else { nets.len() };
    let vis = rows(area, n, H, st, cx.ppp);
    clipped(cx, area, |cx| {
        for (i, rr) in vis {
            row(cx, rr, &nets[i], w, f, st, wake);
        }
    });
    scrollbar(cx.p, area, n, H, st);

    // ---- foot ----
    let by = r.max.y - 11.0;
    let mut left = r.max.x;
    if !talking(f) {
        left = text_button(cx, st, HubAction::WifiSettings, left, by, "Settings", false);
    }
    if on && !talking(f) {
        left = text_button(cx, st, HubAction::WifiHidden, left - 6.0, by, "Hidden network", false);
    }
    let near = nets.iter().filter(|n| n.in_range).count();
    let text = match near {
        _ if !on || hidden => String::new(),
        n if f.narrow => format!("{n} in range"),
        1 => "1 network in range".into(),
        n => format!("{n} networks in range"),
    };
    footer(cx, r, &text, f, left);
}

fn row(cx: &mut Cx, rr: Rect, n: &WifiNet, w: &Wifi, f: &Frame, st: &mut PagesUi, wake: &mut Wake) {
    let p = cx.p;
    let b = Btn::Hub(HubAction::WifiPick(n.id));
    let body = rr.shrink2(vec2(0.0, 1.5));
    let over = cx.pointer.is_some_and(|q| rr.contains(q));
    let joining = w.busy == Some(n.id);
    let cy = rr.center().y;
    // The buttons at the right come first in line for a click.
    let mut right = rr.max.x - 8.0;
    let from = cx.hits.len();
    let (_, down) = cx.button(b, body);
    let t = st.touch(b, (over, down), false);
    if n.connected {
        fill(p, body, 12.0, accent_a(0.14 + 0.05 * t.hover));
    } else {
        fill(p, body, 12.0, ink(0.065 * t.hover + 0.05 * t.down.max(0.0)));
    }
    if n.connected || over && n.saved {
        small(cx, HubAction::WifiInfo(n.id), &mut right, cy, G::Info);
        if n.saved && n.sec != Sec::Work {
            small(cx, HubAction::WifiShare(n.id), &mut right, cy, G::Qr);
        }
    }
    if n.connected && over && !f.narrow {
        right = text_button(cx, st, HubAction::WifiDrop, right - 4.0, cy, "Disconnect", false) - 4.0;
    } else if n.sec.needs_key() && !n.connected {
        glyphs::draw(p, pos2(right - 12.0, cy), 14.0, faint(), G::Lock);
        right -= 26.0;
    }
    // Later buttons lie on top: keep the row itself below them.
    let row = cx.hits.remove(from);
    cx.hits.insert(from, row);

    let c = pos2(rr.min.x + 21.0, cy);
    let lit = if n.connected { accent() } else if n.in_range { fg() } else { faint() };
    if joining {
        let ph = (f.now * 2.2).rem_euclid(4.0) as u8 + 1;
        glyphs::wifi(p, c, 20.0, ph, accent(), ink(0.2));
        wake.at(0.12);
    } else {
        glyphs::wifi(p, c, 20.0, if n.in_range { bars(n.signal) } else { 0 }, lit, ink(0.22));
    }
    let x = rr.min.x + 42.0;
    let band = bands_text(n.bands);
    let join = |parts: &[&str]| parts.iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ");
    let (sub, col) = if joining {
        ("Connecting…".to_string(), accent())
    } else if n.connected {
        let l = w.link.as_ref();
        let std = l.map_or("", |l| l.standard.as_str());
        let band = l.map(|l| bands_text(l.band)).filter(|b| !b.is_empty()).unwrap_or(band);
        (join(&["Connected", &band, std]), dim())
    } else if !n.error.is_empty() {
        (n.error.clone(), RED)
    } else if !n.in_range {
        ("Saved · not in range".into(), faint())
    } else {
        (join(&[if n.saved { "Saved" } else { "" }, n.sec.label(), &band]), faint())
    };
    mid(p, x, cy - 9.0, line_max(p, &n.name, semibold(14.0), if n.in_range { fg() } else { dim() }, right - x - 6.0));
    mid(p, x, cy + 9.5, line_max(p, &sub, regular(12.5), col, right - x - 6.0));
}

/// Dots instead of the letters.
fn masked(b: &TextBox) -> TextBox {
    let dot = '•';
    TextBox { text: b.text.chars().map(|_| dot).collect(), caret: b.text[..b.caret].chars().count() * dot.len_utf8() }
}

/// Password of a network, or name and password of a hidden one.
fn form(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, wake: &mut Wake, id: Option<u64>) {
    let d = f.hub.wifi_form;
    let net = id.and_then(|i| f.hub.wifi.net(i));
    let title = match (id, net) {
        (None, _) => "Join a hidden network",
        (_, Some(n)) => n.name.as_str(),
        _ => "Join",
    };
    let body = head(cx, r, st, title, r.max.x);
    let p = cx.p;
    let mut y = body.min.y + 4.0;
    if id.is_none() {
        let b = Rect::from_min_size(pos2(r.min.x, y), vec2(r.width(), 40.0));
        text_box(cx, b, &d.name, "Name of the network", HubAction::WifiField(WifiField::Name), d.field == WifiField::Name, f, st, wake, false);
        y = b.max.y + 10.0;
    } else if let Some(n) = net {
        let sub = [n.sec.label().to_string(), bands_text(n.bands), format!("signal {}%", n.signal)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        mid(p, r.min.x + 2.0, y + 6.0, line_max(p, &sub, regular(13.0), dim(), r.width()));
        y += 24.0;
    }
    let b = Rect::from_min_size(pos2(r.min.x, y), vec2(r.width() - 64.0, 40.0));
    let hint = if id.is_none() { "Password (empty for an open network)" } else { "Password" };
    let shown;
    let key = if d.show {
        &d.key
    } else {
        shown = masked(&d.key);
        &shown
    };
    text_box(cx, b, key, hint, HubAction::WifiField(WifiField::Key), d.field == WifiField::Key, f, st, wake, false);
    text_button(cx, st, HubAction::WifiShow, r.max.x, b.center().y, if d.show { "Hide" } else { "Show" }, false);
    y = b.max.y + 24.0;
    mid(p, r.min.x + 2.0, y, line(p, "Connect automatically", regular(14.0), fg()));
    toggle(cx, st, HubAction::WifiKeep, r.max.x, y, d.auto, true);
    let error = net.map(|n| n.error.as_str()).filter(|e| !e.is_empty()).map(|e| (e, RED));
    if let Some((t, c)) = f.hub.note.map(|n| (n, accent())).or(error) {
        for (i, (a, b)) in wrap(p, t, &regular(13.0), r.width() - 4.0).into_iter().take(3).enumerate() {
            mid(p, r.min.x + 2.0, y + 30.0 + 18.0 * i as f32, line(p, &t[a..b], regular(13.0), c));
        }
    }
    let by = r.max.y - 13.0;
    let x = text_button(cx, st, HubAction::WifiJoin, r.max.x, by, "Connect", false);
    let x = text_button(cx, st, HubAction::WifiBack, x - 8.0, by, "Cancel", false);
    if !f.narrow {
        let w = x - r.min.x - 10.0;
        mid(cx.p, r.min.x, by, line_max(cx.p, "Enter connects · Esc goes back", regular(12.5), faint(), w));
    }
}

fn info(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi, id: u64) {
    let w = f.hub.wifi;
    let Some(n) = w.net(id) else {
        let body = head(cx, r, st, "Wi-Fi", r.max.x);
        empty(cx.p, body, "This network is gone", "");
        return;
    };
    let body = head(cx, r, st, &n.name, r.max.x);
    let p = cx.p;
    // ---- facts; a click copies ----
    let mut lines: Vec<(&str, String, Option<u8>)> = Vec::new();
    let state = match (n.connected, n.in_range) {
        (true, _) if n.signal > 0 => format!("Connected, signal {}%", n.signal),
        (true, _) => "Connected".into(),
        (_, true) => format!("In range, signal {}%", n.signal),
        _ => "Not in range".into(),
    };
    lines.push(("Status", state, None));
    lines.push(("Security", n.sec.label().into(), None));
    if let Some(l) = w.link.as_ref().filter(|_| n.connected) {
        lines.extend(l.lines().into_iter().enumerate().map(|(i, (k, v))| (k, v, Some(i as u8))));
    } else if n.bands != 0 {
        lines.push(("Band", bands_text(n.bands), None));
    }
    let foot = r.max.y - FOOT_H - 4.0;
    let auto_h = if n.saved { 40.0 } else { 0.0 };
    let card = Rect::from_min_max(pos2(r.min.x, body.min.y), pos2(r.max.x, foot - auto_h));
    let h = ((card.height() - 8.0) / lines.len() as f32).min(28.0);
    let card = Rect::from_min_size(card.min, vec2(card.width(), h * lines.len() as f32 + 8.0).min(card.size()));
    fill(p, card, 14.0, ink(0.045));
    for (i, (k, v, copy)) in lines.iter().enumerate() {
        let rr = Rect::from_min_size(pos2(card.min.x + 4.0, card.min.y + 4.0 + i as f32 * h), vec2(card.width() - 8.0, h));
        let hov = copy.is_some_and(|c| cx.button(Btn::Hub(HubAction::WifiCopy(c)), rr).0);
        if hov {
            fill(p, rr, 10.0, ink(0.07));
        }
        let cy = rr.center().y;
        mid(p, rr.min.x + 9.0, cy, line(p, k, regular(13.0), dim()));
        let g = line_max(p, v, semibold(13.0), fg(), rr.width() - 120.0);
        mid(p, rr.max.x - 9.0 - g.size().x, cy, g);
    }
    if n.saved {
        let cy = foot - 18.0;
        mid(p, r.min.x + 4.0, cy, line(p, "Connect automatically", regular(14.0), fg()));
        let auto = st.switch(HubAction::WifiAuto(id), n.auto);
        toggle(cx, st, HubAction::WifiAuto(id), r.max.x - 2.0, cy, auto, true);
    }
    // ---- buttons ----
    let by = r.max.y - 11.0;
    let mut x = r.max.x + 8.0;
    if talking(f) {
        return footer(cx, r, "", f, r.max.x);
    }
    if n.connected {
        x = text_button(cx, st, HubAction::WifiDrop, x - 8.0, by, "Disconnect", false);
    } else if n.in_range {
        x = text_button(cx, st, HubAction::WifiPick(id), x - 8.0, by, "Connect", false);
    }
    if n.saved && n.sec != Sec::Work {
        x = text_button(cx, st, HubAction::WifiShare(id), x - 8.0, by, "Share", false);
    }
    if n.saved {
        let a = HubAction::WifiForget(id);
        let armed = st.armed.is_some_and(|x| x.0 == a);
        x = text_button(cx, st, a, x - 8.0, by, if armed { "Forget it?" } else { "Forget" }, armed);
    }
    footer(cx, r, if n.connected && !f.narrow { "Click a line to copy" } else { "" }, f, x);
}

fn share(cx: &mut Cx, r: Rect, f: &Frame, st: &mut PagesUi) {
    let Some(s) = &f.hub.wifi.share else {
        let body = head(cx, r, st, "Share", r.max.x);
        empty(cx.p, body, "One moment…", "");
        return;
    };
    let body = head(cx, r, st, &s.name, r.max.x);
    let p = cx.p;
    let side = if f.narrow { (body.width() - 40.0).min(200.0) } else { (body.height() - FOOT_H - 12.0).min(210.0) };
    let q = if f.narrow { Rect::from_min_size(pos2(body.center().x - side / 2.0, body.min.y), vec2(side, side)) } else { Rect::from_min_size(body.min, vec2(side, side)) };
    if let Some((n, m)) = &s.qr {
        shapes::squircle_fill(p, q, 14.0, Fill::Color(Color32::WHITE));
        // Whole pixels, or phones have a hard time.
        let px = ((side - 24.0) * cx.ppp / *n as f32).floor().max(1.0) / cx.ppp;
        let o = pos2(snap(q.center().x - px * *n as f32 / 2.0, cx.ppp), snap(q.center().y - px * *n as f32 / 2.0, cx.ppp));
        for y in 0..*n {
            let mut x = 0;
            while x < *n {
                let len = (x..*n).take_while(|i| m[y * n + i]).count();
                if len > 0 {
                    let a = pos2(o.x + x as f32 * px, o.y + y as f32 * px);
                    p.rect_filled(Rect::from_min_size(a, vec2(len as f32 * px, px)), 0.0, Color32::BLACK);
                }
                x += len.max(1);
            }
        }
    } else {
        fill(p, q, 14.0, ink(0.06));
        glyphs::draw(p, q.center(), 40.0, faint(), G::Lock);
    }
    let (x, mut y, w) = if f.narrow { (r.min.x, q.max.y + 16.0, r.width()) } else { (q.max.x + 18.0, body.min.y + 12.0, r.max.x - q.max.x - 18.0) };
    let text = |y: &mut f32, t: &str, font, c| {
        for (a, b) in wrap(p, t, &font, w) {
            mid(p, x, *y, line(p, &t[a..b], font.clone(), c));
            *y += 18.0;
        }
    };
    if s.qr.is_some() {
        text(&mut y, "Scan with a phone's camera to join.", regular(13.5), fg());
        y += 10.0;
    }
    match &s.key {
        Some(k) => {
            mid(p, x, y, line(p, "Password", semibold(12.5), faint()));
            y += 20.0;
            let show = f.hub.wifi_form.show;
            let t = if show { k.clone() } else { "•".repeat(k.chars().count().min(16)) };
            text(&mut y, &t, semibold(15.0), fg());
            y += 12.0;
            let label = if show { "Hide" } else { "Show" };
            let bw = line(p, label, semibold(12.5), fg()).size().x + 20.0;
            text_button(cx, st, HubAction::WifiShow, x + bw, y, label, false);
            let cw = line(p, "Copy", semibold(12.5), fg()).size().x + 20.0;
            text_button(cx, st, HubAction::WifiCopyKey, x + bw + 6.0 + cw, y, "Copy", false);
        }
        None if s.open => text(&mut y, "An open network: it has no password.", regular(13.0), dim()),
        None => text(&mut y, "Windows only gives the password of this network to an administrator, so there is no code for it.", regular(13.0), dim()),
    }
    footer(cx, r, if s.qr.is_some() { "Anyone who sees this can join" } else { "" }, f, r.max.x);
}
