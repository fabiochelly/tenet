//! Le sélecteur de couleur des pastilles de l'éditeur : un anneau des teintes, le carré
//! saturation × luminosité à l'intérieur, une barre d'opacité, l'ancienne et la nouvelle couleur
//! côte à côte, et le code hexadécimal à taper.
//!
//! Tout est peint en quelques maillages, seulement pendant qu'il est ouvert.

use egui::ecolor::HsvaGamma;
use egui::{Color32, Mesh, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};

use crate::theme;

/// Largeur du sélecteur (sans le cadre).
pub const WIDTH: f32 = 204.0;
/// Hauteur du sélecteur (sans le cadre).
/// (avec les écarts entre les éléments).
pub const HEIGHT: f32 = WIDTH + 16.0 + 12.0 + 14.0 + 28.0 + 16.0;

const RING: f32 = 14.0;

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
        // Le carré : blanc → teinte de gauche à droite, assombri vers le bas ; coins arrondis.
        let h = self.hsva.h;
        fill(&pt, square, egui::CornerRadius::same(8), 12, &|q: Pos2| {
            let s = ((q.x - square.min.x) / side).clamp(0.0, 1.0);
            let v = (1.0 - (q.y - square.min.y) / side).clamp(0.0, 1.0);
            Color32::from(HsvaGamma { h, s, v, a: 1.0 })
        });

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

        // L'opacité : une pilule, un damier sous un dégradé de la couleur, sans contour.
        ui.add_space(16.0);
        let (ar, aresp) = ui.allocate_exact_size(vec2(WIDTH, 12.0), Sense::click_and_drag());
        let opaque = Color32::from(HsvaGamma { a: 1.0, ..self.hsva });
        // Le damier un pixel en retrait : son bord lissé ne dépasse pas sous celui du dégradé.
        checker(&pt, ar.shrink(1.0), 5.0);
        fill(&pt, ar, egui::CornerRadius::same(6), 1, &|q: Pos2| Color32::TRANSPARENT.lerp_to_gamma(opaque, ((q.x - ar.min.x) / ar.width()).clamp(0.0, 1.0)));
        if let Some(p) = aresp.interact_pointer_pos() {
            self.hsva.a = ((p.x - ar.min.x - 6.0) / (ar.width() - 12.0)).clamp(0.0, 1.0);
        }
        let ax = ar.min.x + 6.0 + self.hsva.a * (ar.width() - 12.0);
        knob(&pt, pos2(ax, ar.center().y), 7.0, opaque);
        if aresp.hovered() || aresp.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        // L'ancienne et la nouvelle couleur (un clic sur l'ancienne y revient), et le code.
        ui.add_space(14.0);
        let mut back = false;
        let changed_by_text = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (sr, sresp) = ui.allocate_exact_size(vec2(58.0, 28.0), Sense::click());
                let half = sr.width() / 2.0;
                let (l, rr) = (Rect::from_min_size(sr.min, vec2(half, sr.height())), Rect::from_min_max(pos2(sr.min.x + half, sr.min.y), sr.max));
                let now = self.color();
                if self.original.a() < 255 || now.a() < 255 {
                    checker(&pt, sr.shrink(1.0), 13.0);
                }
                let (old, new) = (self.original, now);
                fill(&pt, l, egui::CornerRadius { nw: 14, sw: 14, ne: 0, se: 0 }, 1, &|_| old);
                fill(&pt, rr, egui::CornerRadius { nw: 0, sw: 0, ne: 14, se: 14 }, 1, &|_| new);
                if sresp.hovered() && sresp.hover_pos().is_some_and(|q| q.x < sr.min.x + half) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let on_old = sresp.interact_pointer_pos().is_some_and(|q| q.x < sr.min.x + half);
                if sresp.on_hover_text(crate::i18n::t("À gauche : la couleur d'origine (un clic y revient) ; à droite : la nouvelle")).clicked() && on_old {
                    back = true;
                }
                // Le code : un champ sans cadre sur un fond arrondi.
                let (fr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
                pt.rect_filled(fr, 8.0, theme::mix(theme::FIELD, theme::RAISE, 0.35));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(fr.shrink2(vec2(10.0, 5.0))));
                let te = egui::TextEdit::singleline(&mut self.hex).frame(egui::Frame::NONE).desired_width(fr.width() - 20.0).font(egui::FontId::monospace(13.0)).text_color(theme::TEXT);
                let r = child.add(te);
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
        if back {
            self.hsva = HsvaGamma::from(self.original);
        }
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

/// Un repère : la couleur dans un anneau blanc, sur une ombre douce.
fn knob(pt: &egui::Painter, p: Pos2, r: f32, color: Color32) {
    pt.circle_filled(p + vec2(0.0, 1.0), r + 2.5, Color32::from_black_alpha(40));
    pt.circle_filled(p + vec2(0.0, 0.5), r + 1.5, Color32::from_black_alpha(90));
    pt.circle(p, r, color, Stroke::new(2.5, Color32::WHITE));
}

/// Remplit un rectangle arrondi d'une couleur qui varie (`color`, au point), lissé sur son
/// bord : un éventail depuis le centre en `rings` anneaux (assez pour un dégradé à deux
/// dimensions), puis un liseré d'un pixel qui passe au transparent.
fn fill(pt: &egui::Painter, r: Rect, cr: egui::CornerRadius, rings: usize, color: &dyn Fn(Pos2) -> Color32) {
    let f = 1.0 / pt.ctx().pixels_per_point();
    let mut pts = Vec::new();
    egui::epaint::tessellator::path::rounded_rectangle(&mut pts, egui::epaint::RoundedRect::new(r.shrink(f * 0.5), cr));
    let n = pts.len();
    if n < 3 {
        return;
    }
    let c = r.center();
    let mut mesh = Mesh::default();
    mesh.colored_vertex(c, color(c));
    for t in 1..=rings {
        let k = t as f32 / rings as f32;
        for p in &pts {
            let q = c + (*p - c) * k;
            mesh.colored_vertex(q, color(q));
        }
    }
    for (i, p) in pts.iter().enumerate() {
        let e = pts[(i + 1) % n] - pts[(i + n - 1) % n];
        let mut nrm = vec2(e.y, -e.x).normalized();
        if nrm.dot(*p - c) < 0.0 {
            nrm = -nrm;
        }
        mesh.colored_vertex(*p + nrm * f, Color32::TRANSPARENT);
    }
    let n = n as u32;
    for k in 0..n {
        mesh.add_triangle(0, 1 + k, 1 + (k + 1) % n);
    }
    // Les anneaux suivants, puis le liseré (le dernier « anneau »).
    for ring in 0..rings as u32 {
        let (a, b) = (1 + ring * n, 1 + (ring + 1) * n);
        for k in 0..n {
            let k2 = (k + 1) % n;
            mesh.add_triangle(a + k, b + k, a + k2);
            mesh.add_triangle(a + k2, b + k, b + k2);
        }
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
