//! The cards above a dock icon, one for each window of the app: title, close button, and the
//! place where Windows draws the live picture (see `preview.rs`). Painting only.

use egui::{Color32, Rect, Shape, TextureId, pos2, vec2};

use super::anim::Spring;
use super::glyphs::{self, G};
use super::look::*;
use super::shapes::{self, Fill};

/// Around the cards, and between them.
const PAD: f32 = 8.0;
const GAP: f32 = 4.0;
/// Inside a card, around the picture.
const IN: f32 = 8.0;
const HEAD: f32 = 26.0;
const PIC_H: f32 = 118.0;
const PIC_MIN: f32 = 130.0;
const PIC_MAX: f32 = 222.0;
/// Room for the pointer's way down to the icon is below the panel, not in it.
pub const HEIGHT: f32 = PAD * 2.0 + HEAD + PIC_H + IN;

pub struct Card {
    pub hwnd: isize,
    pub title: String,
    /// Width / height of the window; `None` = no picture of it (minimised, or a game).
    pub shape: Option<f32>,
    pub tex: Option<TextureId>,
    pub note: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Open(isize),
    Close(isize),
}

#[derive(Default)]
pub struct Out {
    /// Where each window's picture goes (points).
    pub pictures: Vec<(isize, Rect)>,
    pub radius: f32,
    pub click: Option<Hit>,
    pub animating: bool,
    pub opacity: f32,
    pub hidden: bool,
}

#[derive(Default)]
pub struct PreviewUi {
    pub fade: Spring,
    press: Option<Hit>,
    last: Option<f64>,
}

fn width(c: &Card) -> f32 {
    (PIC_H * c.shape.unwrap_or(1.5)).clamp(PIC_MIN, PIC_MAX) + IN * 2.0
}

/// Width of the panel, and how many cards fit in `max`.
pub fn measure(cards: &[Card], max: f32) -> (f32, usize) {
    let mut w = PAD * 2.0;
    for (i, c) in cards.iter().enumerate() {
        let more = width(c) + if i > 0 { GAP } else { 0.0 };
        if i > 0 && w + more > max {
            return (w, i);
        }
        w += more;
    }
    (w, cards.len())
}

pub fn ui(ui: &mut egui::Ui, st: &mut PreviewUi, cards: &[Card], shown: bool, blurred: bool) -> Out {
    let mut out = Out::default();
    let p = ui.painter().clone();
    let full = ui.max_rect();
    let ppp = p.pixels_per_point();
    let (now, pointer, pressed, released) = ui.input(|i| (i.time, i.pointer.hover_pos(), i.pointer.primary_pressed(), i.pointer.primary_released()));
    let dt = st.last.map_or(1.0 / 60.0, |l| (now - l) as f32).clamp(0.0, 0.05);
    st.last = Some(now);
    let mut moving = begin_frame();
    st.fade.target = f32::from(u8::from(shown));
    moving |= st.fade.update(dt, if shown { 0.18 } else { 0.13 }, 1.0, 0.01);
    out.opacity = st.fade.value.clamp(0.0, 1.0);
    out.hidden = !shown && out.opacity < 0.02;

    let radius = 16.0 * round_k().min(1.2);
    out.radius = radius;
    let pts = shapes::squircle(full.shrink(0.5), radius, ppp);
    p.add(Shape::mesh(shapes::fill_convex(&pts, Fill::Color(island_bg().to_opaque().gamma_multiply(if blurred { 0.72 } else { 0.95 })), ppp)));
    p.add(Shape::mesh(shapes::inner_ring(&pts, 1.0 / ppp, ink(0.18), ppp)));

    let mut x = full.min.x + PAD;
    let mut hover = None;
    let (_, fits) = measure(cards, full.width() + 1.0);
    for c in &cards[..fits] {
        let r = Rect::from_min_size(pos2(x, full.min.y + PAD), vec2(width(c), full.height() - PAD * 2.0));
        x = r.max.x + GAP;
        let on = shown && pointer.is_some_and(|q| r.contains(q));
        if on {
            shapes::squircle_fill(&p, r, 10.0 * round_k().min(1.2), Fill::Color(ink(0.11)));
        }
        let cy = r.min.y + HEAD / 2.0 + 1.0;
        let mut right = r.max.x - IN;
        if on {
            let b = Rect::from_center_size(pos2(r.max.x - 14.0, cy), vec2(22.0, 22.0));
            let hot = pointer.is_some_and(|q| b.contains(q));
            hover = Some(if hot { Hit::Close(c.hwnd) } else { Hit::Open(c.hwnd) });
            if hot {
                shapes::circle(&p, b.center(), 10.0, Color32::from_rgb(232, 60, 52));
            }
            glyphs::draw(&p, b.center(), 12.0, if hot { Color32::WHITE } else { dim() }, G::Close);
            right = b.min.x - 2.0;
        }
        let g = line_max(&p, &c.title, regular(12.5), fg(), right - r.min.x - IN);
        p.galley(pos2(r.min.x + IN, cy - g.size().y / 2.0), g, fg());

        let room = Rect::from_min_max(pos2(r.min.x + IN, r.min.y + HEAD), pos2(r.max.x - IN, r.max.y - IN));
        match c.shape {
            Some(a) => {
                // The whole window, as large as it fits.
                let s = if a > room.width() / room.height() { vec2(room.width(), room.width() / a) } else { vec2(room.height() * a, room.height()) };
                out.pictures.push((c.hwnd, Rect::from_center_size(room.center(), s)));
            }
            None => {
                shapes::squircle_fill(&p, room, 6.0, Fill::Color(ink(0.06)));
                let side = 40.0;
                let m = pos2(((room.center().x - side / 2.0) * ppp).round() / ppp, ((room.center().y - 9.0 - side / 2.0) * ppp).round() / ppp);
                let ir = Rect::from_min_size(m, vec2(side, side));
                match c.tex {
                    Some(t) => {
                        p.image(t, ir, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    None => glyphs::draw(&p, ir.center(), 28.0, dim(), G::Window),
                }
                let n = line(&p, c.note, regular(11.5), dim());
                p.galley(pos2(room.center().x - n.size().x / 2.0, room.max.y - n.size().y - 9.0), n, dim());
            }
        }
    }
    if pressed {
        st.press = hover;
    }
    if released {
        out.click = st.press.take().filter(|h| Some(*h) == hover);
    }
    out.animating = moving;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_as_many_as_fit() {
        let c = |s| Card { hwnd: 1, title: String::new(), shape: s, tex: None, note: "" };
        let many: Vec<Card> = (0..20).map(|_| c(Some(16.0 / 9.0))).collect();
        let (w, n) = measure(&many, 1366.0);
        assert!(w <= 1366.0 && (3..20).contains(&n), "{w} {n}");
        // Very wide and very tall windows keep to a sensible size.
        assert_eq!(width(&c(Some(8.0))), PIC_MAX + IN * 2.0);
        assert_eq!(width(&c(Some(0.2))), PIC_MIN + IN * 2.0);
        // One is always shown.
        assert_eq!(measure(&many[..1], 10.0).1, 1);
    }
}
