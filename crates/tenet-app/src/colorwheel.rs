//! Le sélecteur de couleur des pastilles de l'éditeur : un anneau des teintes, le carré
//! saturation × luminosité à l'intérieur, une barre d'opacité, l'ancienne et la nouvelle couleur
//! côte à côte, et le code hexadécimal à taper.
//!
//! Tout est peint en quelques maillages, seulement pendant qu'il est ouvert.

use egui::ecolor::HsvaGamma;
use egui::{Color32, Mesh, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};

use crate::theme;

/// Largeur du sélecteur (sans le cadre).
pub const WIDTH: f32 = 196.0;
/// Hauteur du sélecteur (sans le cadre).
/// (avec les écarts entre les éléments).
pub const HEIGHT: f32 = WIDTH + 14.0 + 12.0 + 10.0 + 26.0 + 16.0;

const RING: f32 = 15.0;

/// L'état du sélecteur entre deux images.
pub struct Wheel {
    pub hsva: HsvaGamma,
    pub original: Color32,
    hex: String,
    /// Ce qu'on fait glisser : 0 rien, 1 l'anneau, 2 le carré, 3 l'opacité.
    drag: u8,
}

impl Wheel {
    pub fn new(color: Color32) -> Self {
        Self { hsva: HsvaGamma::from(color), original: color, hex: hex(color), drag: 0 }
    }

    pub fn color(&self) -> Color32 {
        Color32::from(self.hsva)
    }

    /// Dessine le sélecteur ; `true` si la couleur a changé.
    pub fn show(&mut self, ui: &mut Ui) -> bool {
        let before = self.color();
        let (r, resp) = ui.allocate_exact_size(vec2(WIDTH, WIDTH), Sense::click_and_drag());
        let pt = ui.painter().clone();
        let c = r.center();
        let outer = WIDTH / 2.0;
        let inner = outer - RING;
        let side = (inner - 6.0) * std::f32::consts::SQRT_2;
        let square = Rect::from_center_size(c, vec2(side, side));

        // L'anneau des teintes. Un maillage n'est pas lissé : chaque bord a un liseré d'un
        // pixel qui passe au transparent (l'antialiasing fait à la main).
        let n = 128;
        let f = 1.0 / ui.ctx().pixels_per_point();
        let mut mesh = Mesh::default();
        for k in 0..=n {
            let a = k as f32 / n as f32 * std::f32::consts::TAU;
            let col = Color32::from(HsvaGamma { h: k as f32 / n as f32, s: 1.0, v: 1.0, a: 1.0 });
            let d = vec2(a.cos(), a.sin());
            mesh.colored_vertex(c + d * (inner - f * 0.5), Color32::TRANSPARENT);
            mesh.colored_vertex(c + d * (inner + f * 0.5), col);
            mesh.colored_vertex(c + d * (outer - f * 0.5), col);
            mesh.colored_vertex(c + d * (outer + f * 0.5), Color32::TRANSPARENT);
        }
        for k in 0..n as u32 {
            let (i, j) = (4 * k, 4 * (k + 1));
            for b in 0..3 {
                mesh.add_triangle(i + b, i + b + 1, j + b);
                mesh.add_triangle(i + b + 1, j + b + 1, j + b);
            }
        }
        pt.add(mesh);
        // Le carré : blanc → teinte de gauche à droite, assombri vers le bas.
        let g = 10;
        let mut mesh = Mesh::default();
        for y in 0..=g {
            for x in 0..=g {
                let (s, v) = (x as f32 / g as f32, 1.0 - y as f32 / g as f32);
                let col = Color32::from(HsvaGamma { h: self.hsva.h, s, v, a: 1.0 });
                mesh.colored_vertex(pos2(square.min.x + s * side, square.min.y + (1.0 - v) * side), col);
            }
        }
        let w = g as u32 + 1;
        for y in 0..g as u32 {
            for x in 0..g as u32 {
                let i = y * w + x;
                mesh.add_triangle(i, i + 1, i + w);
                mesh.add_triangle(i + 1, i + w + 1, i + w);
            }
        }
        pt.add(mesh);

        // Les repères : la teinte sur l'anneau, la couleur dans le carré.
        let a = self.hsva.h * std::f32::consts::TAU;
        let hp = c + vec2(a.cos(), a.sin()) * (inner + RING / 2.0);
        knob(&pt, hp, RING / 2.0 + 1.0, Color32::from(HsvaGamma { h: self.hsva.h, s: 1.0, v: 1.0, a: 1.0 }));
        let sp = pos2(square.min.x + self.hsva.s * side, square.min.y + (1.0 - self.hsva.v) * side);
        knob(&pt, sp, 6.0, Color32::from(HsvaGamma { a: 1.0, ..self.hsva }));

        // Glisser : ce qu'on a saisi au départ garde la main jusqu'au relâchement.
        if let Some(p) = resp.interact_pointer_pos() {
            if resp.drag_started() || resp.clicked() || self.drag == 0 {
                let d = p.distance(c);
                self.drag = if square.expand(4.0).contains(p) { 2 } else if d >= inner - 4.0 && d <= outer + 6.0 { 1 } else { 0 };
            }
            match self.drag {
                1 => {
                    let v = p - c;
                    self.hsva.h = (v.y.atan2(v.x) / std::f32::consts::TAU).rem_euclid(1.0);
                }
                2 => {
                    self.hsva.s = ((p.x - square.min.x) / side).clamp(0.0, 1.0);
                    self.hsva.v = (1.0 - (p.y - square.min.y) / side).clamp(0.0, 1.0);
                }
                _ => {}
            }
        }
        if !resp.dragged() && !resp.clicked() && !resp.drag_started() {
            self.drag = 0;
        }

        // L'opacité : un damier sous un dégradé de la couleur, du transparent au plein.
        ui.add_space(14.0);
        let (ar, aresp) = ui.allocate_exact_size(vec2(WIDTH, 12.0), Sense::click_and_drag());
        checker(&pt, ar, 4.0);
        let opaque = Color32::from(HsvaGamma { a: 1.0, ..self.hsva });
        rounded_hgradient(&pt, ar, 4.0, Color32::TRANSPARENT, opaque);
        pt.rect_stroke(ar, 4.0, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
        if let Some(p) = aresp.interact_pointer_pos() {
            self.hsva.a = ((p.x - ar.min.x) / ar.width()).clamp(0.0, 1.0);
        }
        let ax = ar.min.x + self.hsva.a * ar.width();
        pt.rect_filled(Rect::from_center_size(pos2(ax, ar.center().y), vec2(4.0, 16.0)), 2.0, theme::TEXT);
        pt.rect_stroke(Rect::from_center_size(pos2(ax, ar.center().y), vec2(4.0, 16.0)), 2.0, Stroke::new(1.0, Color32::from_black_alpha(160)), egui::StrokeKind::Outside);

        // L'ancienne et la nouvelle couleur, et le code à taper.
        ui.add_space(10.0);
        let changed_by_text = ui
            .horizontal(|ui| {
                let (sr, _) = ui.allocate_exact_size(vec2(52.0, 24.0), Sense::hover());
                let half = sr.width() / 2.0;
                let (l, rr) = (Rect::from_min_size(sr.min, vec2(half, sr.height())), Rect::from_min_max(pos2(sr.min.x + half, sr.min.y), sr.max));
                checker(&pt, sr, 5.0);
                pt.rect_filled(l, egui::CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 }, self.original);
                pt.rect_filled(rr, egui::CornerRadius { nw: 0, sw: 0, ne: 5, se: 5 }, self.color());
                pt.rect_stroke(sr, 5.0, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
                ui.add_space(8.0);
                let te = egui::TextEdit::singleline(&mut self.hex).desired_width(WIDTH - 60.0 - 8.0).font(egui::FontId::monospace(13.0)).margin(vec2(6.0, 4.0));
                let r = ui.add(te);
                if r.changed()
                    && let Some(&(_, len, col)) = crate::editor::color_spans(self.hex.trim()).first()
                    && len == self.hex.trim().chars().count()
                {
                    self.hsva = HsvaGamma::from(col);
                    return true;
                }
                false
            })
            .inner;
        let now = self.color();
        if now != before && !changed_by_text {
            self.hex = hex(now);
        }
        now != before
    }
}

fn hex(c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
}

fn knob(pt: &egui::Painter, p: Pos2, r: f32, fill: Color32) {
    pt.circle_filled(p, r + 1.5, Color32::from_black_alpha(120));
    pt.circle(p, r, fill, Stroke::new(2.0, Color32::WHITE));
}

/// Un dégradé horizontal dans un rectangle arrondi (un éventail depuis le centre : la couleur,
/// linéaire en x, y est exacte).
fn rounded_hgradient(pt: &egui::Painter, r: Rect, radius: f32, left: Color32, right: Color32) {
    let mut pts = Vec::new();
    egui::epaint::tessellator::path::rounded_rectangle(&mut pts, egui::epaint::RoundedRect::new(r, radius));
    if pts.len() < 3 {
        return;
    }
    let color = |x: f32| left.lerp_to_gamma(right, ((x - r.min.x) / r.width().max(1.0)).clamp(0.0, 1.0));
    let mut mesh = Mesh::default();
    mesh.colored_vertex(r.center(), color(r.center().x));
    for p in &pts {
        mesh.colored_vertex(*p, color(p.x));
    }
    let n = pts.len() as u32;
    for k in 0..n {
        mesh.add_triangle(0, 1 + k, 1 + (k + 1) % n);
    }
    pt.add(mesh);
}

/// Un damier aux coins arrondis, pour voir la transparence : les cases des coins prennent
/// l'arrondi (lissé par egui), rien ne dépasse du contour.
fn checker(pt: &egui::Painter, r: Rect, radius: f32) {
    pt.rect_filled(r, radius, Color32::from_gray(150));
    let s = 6.0;
    let (nx, ny) = ((r.width() / s).ceil() as i32, (r.height() / s).ceil() as i32);
    let rad = radius.round() as u8;
    for y in 0..ny {
        for x in 0..nx {
            if (x + y) % 2 != 0 {
                continue;
            }
            let cell = Rect::from_min_size(pos2(r.min.x + x as f32 * s, r.min.y + y as f32 * s), vec2(s, s)).intersect(r);
            let (l, t, rt, b) = (x == 0, y == 0, x == nx - 1, y == ny - 1);
            let cr = egui::CornerRadius { nw: if l && t { rad } else { 0 }, ne: if rt && t { rad } else { 0 }, sw: if l && b { rad } else { 0 }, se: if rt && b { rad } else { 0 } };
            pt.rect_filled(cell, cr, Color32::from_gray(95));
        }
    }
}
