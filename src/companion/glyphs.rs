//! Line icons for the island's tabs, drawn on a 24 × 24 grid.

use std::f32::consts::PI;

use egui::{Color32, Painter, Pos2, Shape, Stroke, pos2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum G {
    Home,
    Search,
    Tasks,
    Clipboard,
    Tools,
    Sliders,
    Speaker,
    Muted,
    Mic,
    MicOff,
    Sun,
    Moon,
    Wifi,
    Ethernet,
    Bluetooth,
    Cup,
    Bolt,
    Camera,
    Record,
    Dropper,
    Unlock,
    Broom,
    Bin,
    Refresh,
    Globe,
    Doc,
    Folder,
    Pin,
    Paste,
    Window,
    Equals,
    Gear,
    Link,
    Image,
    Text,
    Close,
    Calendar,
    Left,
    Right,
    Plus,
    Minus,
    Up,
    Lock,
    Qr,
    Info,
    Hotspot,
    Shield,
}

struct Pen<'a> {
    p: &'a Painter,
    o: Pos2,
    k: f32,
    s: Stroke,
    /// Straight lines are laid on whole pixels (all icons then look equally sharp): pixels per
    /// point, and where in a pixel a line's middle belongs. `None` while an icon changes size.
    grid: Option<(f32, f32)>,
}

impl Pen<'_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        let q = pos2(self.o.x + x * self.k, self.o.y + y * self.k);
        match self.grid {
            Some((ppp, mid)) => {
                let f = |v: f32| ((v * ppp - mid).round() + mid) / ppp;
                pos2(f(q.x), f(q.y))
            }
            None => q,
        }
    }
    /// Round shapes keep their exact place: snapping their points would make them bumpy.
    fn exact(&self) -> Self {
        Pen { grid: None, ..*self }
    }
    fn line(&self, pts: &[(f32, f32)]) {
        self.p.add(Shape::line(pts.iter().map(|&(x, y)| self.at(x, y)).collect(), self.s));
    }
    fn closed(&self, pts: &[(f32, f32)]) {
        self.p.add(Shape::closed_line(pts.iter().map(|&(x, y)| self.at(x, y)).collect(), self.s));
    }
    fn ring(&self, x: f32, y: f32, r: f32) {
        self.p.circle_stroke(self.at(x, y), r * self.k, self.s);
    }
    fn dot(&self, x: f32, y: f32, r: f32) {
        self.p.circle_filled(self.at(x, y), r * self.k, self.s.color);
    }
    /// Arc from `a0` to `a1` (degrees, clockwise from the right).
    fn arc(&self, x: f32, y: f32, r: f32, a0: f32, a1: f32) {
        let c = self.at(x, y);
        let pts: Vec<Pos2> = (0..=14)
            .map(|i| {
                let a = (a0 + (a1 - a0) * i as f32 / 14.0) * PI / 180.0;
                pos2(c.x + r * self.k * a.cos(), c.y + r * self.k * a.sin())
            })
            .collect();
        self.p.add(Shape::line(pts, self.s));
    }
    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) {
        self.p.rect_stroke(
            egui::Rect::from_min_max(self.at(x0, y0), self.at(x1, y1)),
            r * self.k,
            self.s,
            egui::StrokeKind::Middle,
        );
    }
}

/// The Wi-Fi icon with its arcs lit up to `level` (0..=4); the rest is drawn in `rest`.
pub fn wifi(p: &Painter, c: Pos2, size: f32, level: u8, col: Color32, rest: Color32) {
    let k = size / 24.0;
    let pen = |c2: Color32| Pen { p, o: pos2(c.x - 12.0 * k, c.y - 12.0 * k), k, s: Stroke::new((1.9 * k).max(1.2), c2), grid: None };
    for (i, r) in [5.0, 9.5, 14.0].into_iter().enumerate() {
        pen(if level > i as u8 + 1 { col } else { rest }).arc(12.0, 19.0, r, -135.0, -45.0);
    }
    pen(if level > 0 { col } else { rest }).dot(12.0, 18.5, 1.6);
}

/// Draw `g` centred on `c`, `size` points wide.
pub fn draw(p: &Painter, c: Pos2, size: f32, col: Color32, g: G) {
    let k = size / 24.0;
    let w = (1.9 * k).max(1.2);
    let ppp = p.pixels_per_point();
    // Resting sizes are round numbers; anything else is an icon being pressed.
    let still = (size * 4.0 - (size * 4.0).round()).abs() < 0.01;
    let mid = if ((w * ppp).round() as i32).max(1) % 2 == 1 { 0.5 } else { 0.0 };
    let d = Pen { p, o: pos2(c.x - 12.0 * k, c.y - 12.0 * k), k, s: Stroke::new(w, col), grid: still.then_some((ppp, mid)) };
    let e = d.exact();
    match g {
        G::Home => {
            d.line(&[(3.0, 11.5), (12.0, 4.0), (21.0, 11.5)]);
            d.line(&[(5.5, 10.0), (5.5, 20.0), (18.5, 20.0), (18.5, 10.0)]);
        }
        G::Shield => {
            d.line(&[
                (12.0, 3.0), (19.5, 5.8), (19.5, 11.5), (18.3, 15.2), (15.8, 18.4), (12.0, 21.0), (8.2, 18.4), (5.7, 15.2), (4.5, 11.5), (4.5, 5.8), (12.0, 3.0),
            ]);
            d.line(&[(8.8, 12.0), (11.2, 14.4), (15.4, 9.6)]);
        }
        G::Search => {
            d.ring(10.5, 10.5, 6.5);
            d.line(&[(15.3, 15.3), (20.5, 20.5)]);
        }
        G::Tasks => {
            d.line(&[(2.5, 13.0), (7.0, 13.0), (10.0, 5.0), (14.0, 19.5), (17.0, 13.0), (21.5, 13.0)]);
        }
        G::Clipboard | G::Paste => {
            d.rect(5.0, 5.0, 19.0, 21.0, 2.5);
            d.rect(9.0, 3.0, 15.0, 7.0, 1.5);
            if g == G::Paste {
                d.line(&[(8.7, 12.5), (12.0, 16.0), (15.3, 12.5)]);
            } else {
                d.line(&[(8.5, 12.0), (15.5, 12.0)]);
                d.line(&[(8.5, 16.0), (13.5, 16.0)]);
            }
        }
        G::Tools => {
            for (x, y) in [(4.0, 4.0), (13.5, 4.0), (4.0, 13.5), (13.5, 13.5)] {
                d.rect(x, y, x + 6.5, y + 6.5, 1.8);
            }
        }
        G::Sliders => {
            // Two tracks with solid knobs: small rings would run into each other.
            for (y, x) in [(7.5, 15.5), (16.5, 8.5)] {
                d.line(&[(3.0, y), (21.0, y)]);
                let c = d.at(x, y);
                d.p.circle_filled(c, 3.3 * d.k, d.s.color);
            }
        }
        G::Speaker | G::Muted => {
            d.closed(&[(3.0, 9.5), (6.5, 9.5), (11.5, 5.0), (11.5, 19.0), (6.5, 14.5), (3.0, 14.5)]);
            if g == G::Speaker {
                d.arc(12.0, 12.0, 4.0, -45.0, 45.0);
                d.arc(12.0, 12.0, 8.0, -45.0, 45.0);
            } else {
                d.line(&[(15.5, 9.5), (20.5, 14.5)]);
                d.line(&[(20.5, 9.5), (15.5, 14.5)]);
            }
        }
        G::Mic | G::MicOff => {
            d.rect(9.0, 3.0, 15.0, 14.0, 3.0);
            d.arc(12.0, 11.0, 6.5, 0.0, 180.0);
            d.line(&[(12.0, 17.5), (12.0, 21.0)]);
            if g == G::MicOff {
                d.line(&[(4.0, 4.0), (20.0, 20.0)]);
            }
        }
        G::Sun => {
            d.ring(12.0, 12.0, 4.0);
            for i in 0..8 {
                let a = i as f32 * PI / 4.0;
                e.line(&[(12.0 + 7.0 * a.cos(), 12.0 + 7.0 * a.sin()), (12.0 + 9.5 * a.cos(), 12.0 + 9.5 * a.sin())]);
            }
        }
        G::Moon => {
            // Two open arcs that end in the same two points. (As one closed line the sharp
            // horns could shoot off as spikes.)
            let on = |x: f32, y: f32, r: f32, a: f32| {
                let a = a * PI / 180.0;
                (x + r * a.cos(), y + r * a.sin())
            };
            e.line(&(0..=40).map(|i| on(12.0, 12.0, 8.6, 5.0 + 260.0 * i as f32 / 40.0)).collect::<Vec<_>>());
            e.line(&(0..=24).map(|i| on(16.6, 7.4, 6.67, 216.5 - 163.0 * i as f32 / 24.0)).collect::<Vec<_>>());
        }
        G::Wifi => {
            for r in [5.0, 9.5, 14.0] {
                d.arc(12.0, 19.0, r, -135.0, -45.0);
            }
            d.dot(12.0, 18.5, 1.6);
        }
        G::Ethernet => {
            // A screen with a cable running up beside it to its plug.
            d.line(&[(15.5, 4.5), (2.5, 4.5), (2.5, 15.5), (15.5, 15.5)]);
            d.line(&[(9.0, 15.5), (9.0, 20.0)]);
            d.line(&[(5.5, 20.0), (19.5, 20.0), (19.5, 11.5)]);
            d.rect(16.5, 4.5, 22.5, 11.5, 1.2);
        }
        G::Bluetooth => d.line(&[(6.5, 7.5), (17.0, 16.5), (12.0, 21.0), (12.0, 3.0), (17.0, 7.5), (6.5, 16.5)]),
        G::Cup => {
            d.line(&[(4.0, 9.0), (4.0, 15.0), (6.5, 19.0), (13.5, 19.0), (16.0, 15.0), (16.0, 9.0), (4.0, 9.0)]);
            d.arc(16.0, 12.5, 3.5, -85.0, 85.0);
            d.line(&[(8.0, 3.5), (8.0, 6.0)]);
            d.line(&[(12.0, 3.5), (12.0, 6.0)]);
        }
        G::Bolt => d.closed(&[(13.0, 3.0), (5.0, 13.5), (11.5, 13.5), (10.5, 21.0), (19.0, 10.0), (12.5, 10.0)]),
        G::Camera => {
            for (x, y, sx, sy) in [(4.0, 4.0, 1.0, 1.0), (20.0, 4.0, -1.0, 1.0), (4.0, 20.0, 1.0, -1.0), (20.0, 20.0, -1.0, -1.0)] {
                d.line(&[(x + 5.0 * sx, y), (x, y), (x, y + 5.0 * sy)]);
            }
            d.ring(12.0, 12.0, 3.2);
        }
        G::Record => {
            d.ring(12.0, 12.0, 8.5);
            d.dot(12.0, 12.0, 4.0);
        }
        G::Dropper => {
            d.line(&[(13.0, 7.0), (4.5, 15.5), (4.0, 20.0), (8.5, 19.5), (17.0, 11.0)]);
            d.line(&[(11.5, 5.5), (18.5, 12.5)]);
            d.line(&[(15.0, 9.0), (18.5, 5.5)]);
        }
        G::Unlock => {
            d.rect(5.0, 11.0, 19.0, 21.0, 2.0);
            d.line(&[(8.0, 11.0), (8.0, 7.0)]);
            d.arc(12.0, 7.0, 4.0, -180.0, -20.0);
            d.dot(12.0, 16.0, 1.5);
        }
        G::Broom => {
            d.line(&[(19.5, 3.5), (12.5, 11.0)]);
            e.closed(&[(9.5, 9.0), (15.0, 14.5), (10.0, 21.0), (3.0, 14.0)]);
        }
        G::Bin => {
            d.line(&[(4.0, 7.0), (20.0, 7.0)]);
            d.line(&[(9.0, 7.0), (9.0, 4.0), (15.0, 4.0), (15.0, 7.0)]);
            d.line(&[(6.0, 7.0), (7.0, 20.5), (17.0, 20.5), (18.0, 7.0)]);
            d.line(&[(12.0, 11.0), (12.0, 16.5)]);
        }
        G::Refresh => super::icons::restart(p, c, size * 0.8, col),
        G::Globe | G::Link => {
            e.ring(12.0, 12.0, 8.5);
            e.line(&[(3.5, 12.0), (20.5, 12.0)]);
            e.arc(4.5, 12.0, 11.35, -48.5, 48.5);
            e.arc(19.5, 12.0, 11.35, 131.5, 228.5);
        }
        G::Doc => {
            d.closed(&[(5.5, 3.0), (14.0, 3.0), (18.5, 7.5), (18.5, 21.0), (5.5, 21.0)]);
            d.line(&[(9.0, 12.0), (15.0, 12.0)]);
            d.line(&[(9.0, 16.0), (15.0, 16.0)]);
        }
        G::Folder => d.closed(&[(3.0, 5.5), (9.5, 5.5), (12.0, 8.0), (21.0, 8.0), (21.0, 19.0), (3.0, 19.0)]),
        G::Pin => {
            d.closed(&[(8.0, 3.5), (16.0, 3.5), (15.0, 10.0), (18.0, 14.0), (6.0, 14.0), (9.0, 10.0)]);
            d.line(&[(12.0, 14.0), (12.0, 21.0)]);
        }
        G::Window => {
            d.rect(3.0, 4.5, 21.0, 19.5, 2.5);
            d.line(&[(3.0, 9.0), (21.0, 9.0)]);
        }
        G::Equals => {
            d.line(&[(5.0, 9.0), (19.0, 9.0)]);
            d.line(&[(5.0, 15.0), (19.0, 15.0)]);
        }
        G::Gear => {
            d.dot(12.0, 12.0, 2.3);
            d.ring(12.0, 12.0, 6.4);
            for i in 0..8 {
                let a = i as f32 * PI / 4.0;
                e.line(&[(12.0 + 6.4 * a.cos(), 12.0 + 6.4 * a.sin()), (12.0 + 9.8 * a.cos(), 12.0 + 9.8 * a.sin())]);
            }
        }
        G::Image => {
            d.rect(3.0, 4.5, 21.0, 19.5, 2.5);
            d.line(&[(4.0, 17.5), (9.5, 11.5), (13.5, 16.0), (16.0, 13.5), (20.0, 17.5)]);
            d.dot(15.5, 9.0, 1.5);
        }
        G::Text => {
            d.line(&[(5.0, 8.0), (5.0, 5.0), (19.0, 5.0), (19.0, 8.0)]);
            d.line(&[(12.0, 5.0), (12.0, 19.5)]);
            d.line(&[(9.0, 19.5), (15.0, 19.5)]);
        }
        G::Calendar => {
            d.rect(3.5, 5.0, 20.5, 20.5, 2.8);
            d.line(&[(3.5, 10.0), (20.5, 10.0)]);
            d.line(&[(8.0, 3.0), (8.0, 6.5)]);
            d.line(&[(16.0, 3.0), (16.0, 6.5)]);
            d.dot(8.3, 14.8, 1.4);
            d.dot(12.5, 14.8, 1.4);
        }
        G::Left => d.line(&[(14.5, 6.0), (8.5, 12.0), (14.5, 18.0)]),
        G::Right => d.line(&[(9.5, 6.0), (15.5, 12.0), (9.5, 18.0)]),
        G::Up => d.line(&[(5.5, 15.0), (12.0, 8.5), (18.5, 15.0)]),
        G::Plus | G::Minus => {
            d.line(&[(5.5, 12.0), (18.5, 12.0)]);
            if g == G::Plus {
                d.line(&[(12.0, 5.5), (12.0, 18.5)]);
            }
        }
        G::Lock => {
            d.rect(5.0, 11.0, 19.0, 21.0, 2.0);
            d.line(&[(8.0, 11.0), (8.0, 7.0)]);
            d.line(&[(16.0, 11.0), (16.0, 7.0)]);
            d.arc(12.0, 7.0, 4.0, -180.0, 0.0);
        }
        G::Qr => {
            for (x, y) in [(4.0, 4.0), (14.0, 4.0), (4.0, 14.0)] {
                d.rect(x, y, x + 6.0, y + 6.0, 0.8);
            }
            d.line(&[(14.0, 14.0), (14.0, 20.0)]);
            d.line(&[(20.0, 14.0), (17.5, 14.0), (17.5, 17.5), (20.0, 17.5), (20.0, 20.0)]);
        }
        G::Info => {
            e.ring(12.0, 12.0, 8.5);
            d.line(&[(12.0, 11.5), (12.0, 16.5)]);
            d.dot(12.0, 8.0, 1.3);
        }
        G::Hotspot => {
            d.dot(12.0, 12.0, 2.0);
            for (a, b) in [(-50.0, 50.0), (130.0, 230.0)] {
                d.arc(12.0, 12.0, 5.2, a, b);
                d.arc(12.0, 12.0, 9.2, a, b);
            }
        }
        G::Close => {
            d.line(&[(6.0, 6.0), (18.0, 18.0)]);
            d.line(&[(18.0, 6.0), (6.0, 18.0)]);
        }
    }
}
