//! Les icônes de la grille : celles de Tenet (`crate::icons`), et les fonctions de dessin
//! qu'appellent la grille et ses barres. Les largeurs de trait passées sont ignorées (elles
//! sont dans les SVG), sauf celle de la loupe, qui dit laquelle des deux est voulue.

use egui::{Color32, Painter, Rect};

pub use crate::icons::{Icon, paint};

pub fn chevron_down(p: &Painter, r: Rect, _w: f32, c: Color32) {
    paint(p, Icon::ChevronDown, r, c);
}

pub fn arrow(p: &Painter, r: Rect, up: bool, _w: f32, c: Color32) {
    if up {
        paint(p, Icon::ArrowUp, r, c);
    } else {
        crate::icons::paint_turned(p, Icon::ArrowUp, r, c);
    }
}

/// Celle de la recherche (trait 2), ou celle de la ligne des filtres (`w` ≥ 2,25).
pub fn magnifier(p: &Painter, r: Rect, w: f32, c: Color32) {
    paint(p, if w >= 2.25 { Icon::MagnifierFilter } else { Icon::Magnifier }, r, c);
}

pub fn funnel(p: &Painter, r: Rect, filled: bool, c: Color32) {
    paint(p, if filled { Icon::FunnelFilled } else { Icon::Funnel }, r, c);
}

pub fn sliders(p: &Painter, r: Rect, c: Color32) {
    paint(p, Icon::Sliders, r, c);
}

pub fn calendar(p: &Painter, r: Rect, _w: f32, c: Color32) {
    paint(p, Icon::Calendar, r, c);
}

pub fn sigma(p: &Painter, r: Rect, c: Color32) {
    paint(p, Icon::Sigma, r, c);
}

pub fn cross(p: &Painter, r: Rect, _w: f32, c: Color32) {
    paint(p, Icon::Cross, r, c);
}

pub fn hamburger(p: &Painter, r: Rect, c: Color32) {
    paint(p, Icon::Hamburger, r, c);
}

pub fn fx(p: &Painter, r: Rect, _w: f32, c: Color32) {
    paint(p, Icon::Fx, r, c);
}

pub fn not_equal(p: &Painter, r: Rect, _w: f32, c: Color32) {
    paint(p, Icon::NotEqual, r, c);
}

pub fn regex(p: &Painter, r: Rect, _w: f32, c: Color32) {
    paint(p, Icon::Regex, r, c);
}

/// Le é de l'option « accents » : la lettre en `c`, son accent en `accent`.
pub fn accent_e(p: &Painter, r: Rect, c: Color32, accent: Color32) {
    paint(p, Icon::AccentE, r, c);
    paint(p, Icon::AccentMark, r, accent);
}

pub fn plus(p: &Painter, r: Rect, _w: f32, c: Color32) {
    paint(p, Icon::Plus, r, c);
}
