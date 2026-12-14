//! L'étoile de l'IA locale : une grande étoile à quatre branches et une petite, en dégradé
//! bleu → violet → rose (les couleurs qu'on associe à l'IA). Dessinée en maillage, avec un
//! liseré transparent pour adoucir les bords.

use egui::{Color32, Mesh, Painter, Pos2, Rect, vec2};

/// Les couleurs du dégradé, du coin haut-gauche au coin bas-droit.
pub const STOPS: [Color32; 3] = [Color32::from_rgb(0x5b, 0x9d, 0xff), Color32::from_rgb(0xa7, 0x7b, 0xff), Color32::from_rgb(0xff, 0x7a, 0xb8)];

/// La couleur du dégradé en `f` (0 → 1).
pub fn at(f: f32) -> Color32 {
    let f = f.clamp(0.0, 1.0) * (STOPS.len() - 1) as f32;
    let i = (f.floor() as usize).min(STOPS.len() - 2);
    crate::theme::mix(STOPS[i], STOPS[i + 1], f - i as f32)
}

/// L'étoile dans `rect`, d'opacité `alpha`. `turn` : une rotation en radians (chargement).
pub fn paint(painter: &Painter, rect: Rect, alpha: f32, turn: f32) {
    let s = rect.width().min(rect.height());
    let feather = 1.0 / painter.ctx().pixels_per_point();
    let color = |p: Pos2| {
        let f = ((p.x - rect.min.x) + (p.y - rect.min.y)) / (2.0 * s);
        at(f).gamma_multiply(alpha)
    };
    // La grande, un peu en bas à gauche ; la petite en haut à droite.
    star(painter, rect.min + vec2(s * 0.42, s * 0.58), s * 0.42, turn, feather, &color);
    star(painter, rect.min + vec2(s * 0.82, s * 0.2), s * 0.17, -turn * 1.6, feather, &color);
}

fn star(painter: &Painter, c: Pos2, r: f32, turn: f32, feather: f32, color: &dyn Fn(Pos2) -> Color32) {
    // Huit sommets : les pointes (rayon r) et les creux (rayon 0.3 r), en alternance.
    let pts: Vec<(Pos2, Pos2)> = (0..8)
        .map(|k| {
            let a = turn - std::f32::consts::FRAC_PI_2 + k as f32 * std::f32::consts::FRAC_PI_4;
            let rad = if k % 2 == 0 { r } else { r * 0.3 };
            let d = vec2(a.cos(), a.sin());
            (c + d * rad, c + d * (rad + feather * if k % 2 == 0 { 1.6 } else { 0.9 }))
        })
        .collect();
    let mut mesh = Mesh::default();
    mesh.colored_vertex(c, color(c));
    for (p, out) in &pts {
        mesh.colored_vertex(*p, color(*p));
        mesh.colored_vertex(*out, Color32::TRANSPARENT);
    }
    let n = pts.len() as u32;
    for k in 0..n {
        let (i, j) = (1 + 2 * k, 1 + 2 * ((k + 1) % n));
        mesh.add_triangle(0, i, j);
        // Le liseré : du bord plein au bord transparent.
        mesh.add_triangle(i, i + 1, j);
        mesh.add_triangle(j, i + 1, j + 1);
    }
    painter.add(mesh);
}

/// Un anneau tournant autour de `rect` (l'agent travaille), aux couleurs du dégradé.
pub fn spinner(painter: &Painter, rect: Rect, t: f32) {
    let c = rect.center();
    let r = rect.width().max(rect.height()) / 2.0;
    let n = 28;
    for k in 0..n {
        let f = k as f32 / n as f32;
        let a0 = t * 4.0 + f * std::f32::consts::TAU * 0.75;
        let a1 = a0 + std::f32::consts::TAU * 0.75 / n as f32;
        let p0 = c + vec2(a0.cos(), a0.sin()) * r;
        let p1 = c + vec2(a1.cos(), a1.sin()) * r;
        painter.line_segment([p0, p1], egui::Stroke::new(1.6, at(f).gamma_multiply(0.25 + 0.75 * f)));
    }
}
