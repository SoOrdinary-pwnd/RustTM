//! Where the island sits: docked to an edge or corner of a monitor's work area, or free.
//! Pure geometry (physical pixels), so it is easy to test.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Dock {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Free,
}

/// A saved position: the dock, plus the position along the edge / on the screen as a
/// fraction of the work area (so it survives resolution changes).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub dock: Dock,
    pub fx: f32,
    pub fy: f32,
}

impl Default for Placement {
    fn default() -> Self {
        Placement { dock: Dock::Top, fx: 0.5, fy: 0.0 }
    }
}

/// Work area in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Area {
    fn w(&self) -> f32 {
        (self.right - self.left) as f32
    }
    fn h(&self) -> f32 {
        (self.bottom - self.top) as f32
    }
}

/// Gap between the island and the screen edge (points).
pub const EDGE_GAP: f32 = 8.0;

impl Placement {
    /// Docked to the left / right edge (vertical layout when that option is on).
    pub fn side(&self) -> bool {
        matches!(self.dock, Dock::Left | Dock::Right)
    }

    /// Which point of the pill is pinned (0,0 top-left … 1,1 bottom-right).
    pub fn frac(&self) -> (f32, f32) {
        match self.dock {
            Dock::Top => (0.5, 0.0),
            Dock::Bottom => (0.5, 1.0),
            Dock::Left => (0.0, 0.5),
            Dock::Right => (1.0, 0.5),
            Dock::TopLeft => (0.0, 0.0),
            Dock::TopRight => (1.0, 0.0),
            Dock::BottomLeft => (0.0, 1.0),
            Dock::BottomRight => (1.0, 1.0),
            Dock::Free => (0.5, if self.fy < 0.5 { 0.0 } else { 1.0 }),
        }
    }

    /// Sides it is docked to: left, top, right, bottom.
    pub fn sides(&self) -> [bool; 4] {
        let (x, y) = self.frac();
        let free = self.dock == Dock::Free;
        [!free && x == 0.0, !free && y == 0.0, !free && x == 1.0, !free && y == 1.0]
    }

    /// The pinned point on screen (physical pixels). `flush`: sides (left, top, right, bottom)
    /// it touches; the others keep their gap.
    pub fn point(&self, wa: Area, scale: f32, flush: [bool; 4]) -> (i32, i32) {
        let g = flush.map(|f| if f { 0.0 } else { EDGE_GAP * scale });
        let x = wa.left as f32 + self.fx.clamp(0.0, 1.0) * wa.w();
        let y = wa.top as f32 + self.fy.clamp(0.0, 1.0) * wa.h();
        let (l, t, r, b) = (wa.left as f32 + g[0], wa.top as f32 + g[1], wa.right as f32 - g[2], wa.bottom as f32 - g[3]);
        let (px, py) = match self.dock {
            Dock::Top => (x, t),
            Dock::Bottom => (x, b),
            Dock::Left => (l, y),
            Dock::Right => (r, y),
            Dock::TopLeft => (l, t),
            Dock::TopRight => (r, t),
            Dock::BottomLeft => (l, b),
            Dock::BottomRight => (r, b),
            Dock::Free => (x, y),
        };
        (px.round() as i32, py.round() as i32)
    }

    /// Where a drag ends: snapped to an edge / corner when the cursor is near one.
    /// `cursor` decides edges; `pill` (the pinned-point candidate for free placement:
    /// the pill's top or bottom centre) gives the free position.
    pub fn snap(cursor: (i32, i32), pill_center: (i32, i32), wa: Area, scale: f32) -> Placement {
        let (cx, cy) = (cursor.0 as f32, cursor.1 as f32);
        let near = 64.0 * scale;
        let nl = cx - (wa.left as f32) < near;
        let nr = (wa.right as f32) - cx < near;
        let nt = cy - (wa.top as f32) < near;
        let nb = (wa.bottom as f32) - cy < near;
        let fx = ((pill_center.0 - wa.left) as f32 / wa.w()).clamp(0.0, 1.0);
        let fy = ((pill_center.1 - wa.top) as f32 / wa.h()).clamp(0.0, 1.0);
        // Magnetic centre of the top / bottom edge.
        let centre = |f: f32, len: f32| if ((f - 0.5) * len).abs() < 96.0 * scale { 0.5 } else { f };
        let dock = match (nl, nr, nt, nb) {
            (true, _, true, _) => Dock::TopLeft,
            (_, true, true, _) => Dock::TopRight,
            (true, _, _, true) => Dock::BottomLeft,
            (_, true, _, true) => Dock::BottomRight,
            (_, _, true, _) => Dock::Top,
            (_, _, _, true) => Dock::Bottom,
            (true, _, _, _) => Dock::Left,
            (_, true, _, _) => Dock::Right,
            _ => Dock::Free,
        };
        let (fx, fy) = match dock {
            Dock::Top | Dock::Bottom => (centre(fx, wa.w()), fy),
            Dock::Left | Dock::Right => (fx, centre(((cy - wa.top as f32) / wa.h()).clamp(0.0, 1.0), wa.h())),
            _ => (fx, fy),
        };
        Placement { dock, fx, fy }
    }

    /// Like [`Placement::snap`] but only tells which way it would face (live drag preview).
    pub fn preview_side(cursor: (i32, i32), wa: Area, scale: f32) -> bool {
        let p = Self::snap(cursor, cursor, wa, scale);
        p.side()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapping() {
        let wa = Area { left: 0, top: 0, right: 2560, bottom: 1400 };
        let p = Placement::snap((1300, 10), (1290, 30), wa, 1.0);
        assert_eq!(p.dock, Dock::Top);
        assert_eq!(p.fx, 0.5);
        assert_eq!(p.point(wa, 1.0, [false; 4]), (1280, 8));
        assert_eq!(p.sides(), [false, true, false, false]);
        assert_eq!(p.point(wa, 1.0, p.sides()), (1280, 0));
        let p = Placement::snap((5, 700), (100, 700), wa, 1.0);
        assert_eq!(p.dock, Dock::Left);
        assert!(p.side());
        let p = Placement::snap((2555, 1395), (2400, 1380), wa, 1.0);
        assert_eq!(p.dock, Dock::BottomRight);
        assert_eq!(p.sides(), [false, false, true, true]);
        let p = Placement::snap((900, 800), (900, 800), wa, 1.0);
        assert_eq!(p.dock, Dock::Free);
        assert_eq!(p.frac(), (0.5, 1.0));
        assert_eq!(p.sides(), [false; 4]);
    }
}
