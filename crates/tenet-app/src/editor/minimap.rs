//! Minimap, comme Sublime Text : une colonne à droite de l'éditeur (avant la barre de
//! défilement) qui montre le fichier en miniature, sans texte : chaque caractère visible est
//! un petit bloc de la couleur de son jeton (« blocks » : les blocs d'un mot se touchent ;
//! « characters » : un pavé par caractère, plus grand).
//!
//! Rendu en cache : le fichier est découpé en morceaux de `CHUNK` rangées, chacun dessiné une
//! fois dans une texture ; une image ne pose que les deux ou trois textures visibles. Le texte
//! change : les morceaux deviennent périmés et sont redessinés un par image, les plus proches
//! de l'écran d'abord (les autres restent affichés en attendant). Le coût ne dépend pas de la
//! taille du fichier : seuls les morceaux visibles sont calculés ; au-delà de `GIANT` lignes,
//! la coloration est abandonnée (blocs d'une seule couleur), et une ligne n'est lue que sur
//! les colonnes que la colonne peut montrer.
//!
//! Correspondance avec le défilement, comme VS Code : la minimap défile proportionnellement à
//! l'éditeur quand le fichier ne tient pas dans sa hauteur ; la zone visible (le curseur) y
//! glisse comme le pouce d'une barre de défilement.

use std::collections::HashMap;

use egui::{Color32, ColorImage, Context, Rect, Sense, TextureHandle, TextureOptions, Ui, pos2, vec2};
use tenet_core::Highlight;
use tenet_core::document::{Document, LONG_LINE, TAB};

use crate::theme;

/// Rangées par texture.
const CHUNK: usize = 128;
/// Au-delà (lignes), pas de coloration : la miniature reste juste et bon marché.
const GIANT: usize = 200_000;

/// L'apparence : « blocks » ou « characters ».
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Render {
    Blocks,
    Characters,
}

impl Render {
    pub fn parse(s: &str) -> Self {
        if s == "characters" { Self::Characters } else { Self::Blocks }
    }

    /// Texels par colonne (dont remplis), par rangée (dont remplis), et taille d'un texel en
    /// points.
    fn scale(self) -> (usize, usize, usize, usize, f32) {
        match self {
            Self::Blocks => (1, 1, 2, 1, 1.0),
            Self::Characters => (3, 2, 6, 4, 0.5),
        }
    }

    /// Largeur d'une colonne, en points.
    pub fn col_w(self) -> f32 {
        let (c, _, _, _, t) = self.scale();
        c as f32 * t
    }

    /// Hauteur d'une rangée, en points.
    pub fn row_h(self) -> f32 {
        let (_, _, r, _, t) = self.scale();
        r as f32 * t
    }
}

/// La géométrie de la minimap pour une image : rangées du document (replis et coupures
/// comptés), hauteur d'une rangée dans la minimap et dans l'éditeur, hauteurs de la minimap et
/// de la zone d'édition, défilement maximal de l'éditeur.
#[derive(Clone, Copy, Debug)]
pub struct Geom {
    pub row_h: f32,
    pub rows: usize,
    pub view_h: f32,
    pub line_h: f32,
    pub page_h: f32,
    pub max_y: f32,
}

impl Geom {
    /// Hauteur de la zone visible (l'écran de l'éditeur à l'échelle).
    pub fn slider_h(&self) -> f32 {
        self.page_h / self.line_h * self.row_h
    }

    /// Hauteur du contenu : toutes les rangées, plus la demi-page que l'éditeur laisse défiler
    /// après la dernière ligne.
    fn total(&self) -> f32 {
        self.rows as f32 * self.row_h + self.slider_h() / 2.0
    }

    fn fits(&self) -> bool {
        self.total() <= self.view_h || self.max_y <= 0.0
    }

    /// Décalage du contenu de la minimap pour ce défilement de l'éditeur : nul si tout tient,
    /// sinon proportionnel, du haut au bas du fichier.
    pub fn offset(&self, scroll: f32) -> f32 {
        if self.fits() { 0.0 } else { (scroll / self.max_y).clamp(0.0, 1.0) * (self.total() - self.view_h) }
    }

    /// Haut de la zone visible, depuis le haut de la minimap.
    pub fn slider_top(&self, scroll: f32) -> f32 {
        scroll / self.line_h * self.row_h - self.offset(scroll)
    }

    /// Le haut de la zone visible avance de `coef` points par point de défilement de l'éditeur.
    fn coef(&self) -> f32 {
        if self.fits() { self.row_h / self.line_h } else { ((self.view_h - self.slider_h()) / self.max_y).max(1e-4) }
    }

    /// Le défilement de l'éditeur qui met le haut de la zone visible à `top`.
    pub fn scroll_for_top(&self, top: f32) -> f32 {
        (top / self.coef()).clamp(0.0, self.max_y.max(0.0))
    }

    /// La rangée sous l'ordonnée `y` (depuis le haut de la minimap).
    pub fn row_at(&self, y: f32, scroll: f32) -> usize {
        (((y + self.offset(scroll)) / self.row_h).floor().max(0.0) as usize).min(self.rows.saturating_sub(1))
    }

    /// Haut d'une rangée, depuis le haut de la minimap.
    pub fn y_of_row(&self, row: usize, scroll: f32) -> f32 {
        row as f32 * self.row_h - self.offset(scroll)
    }
}

/// Ce qui rend un morceau périmé : texte, rangées (replis), largeur de coupure.
type Stamp = (u64, usize, Option<usize>, usize);

struct Chunk {
    tex: TextureHandle,
    /// None : dessiné sans couleurs (en attendant), à refaire.
    stamp: Option<Stamp>,
}

#[derive(Default)]
pub struct Minimap {
    /// (apparence, colonnes, palette) : un changement vide le cache.
    key: Option<(Render, usize, usize)>,
    chunks: HashMap<usize, Chunk>,
    /// Glisser de la zone visible : distance entre le pointeur et son haut.
    grab: Option<f32>,
    /// Morceaux redessinés depuis la création (le banc et les tests les comptent).
    pub built: usize,
    /// Leur temps total (µs).
    pub build_us: u64,
}

impl Minimap {
    /// Le pointeur sur la minimap : un clic centre l'écran sur l'endroit cliqué, glisser la
    /// zone visible fait défiler. Renvoie le défilement voulu et s'il faut l'animer.
    pub fn input(&mut self, ui: &Ui, area: Rect, geom: &Geom, scroll: f32) -> (egui::Response, Option<(f32, bool)>) {
        let r = ui.interact(area, ui.scope_id().with("minimap"), Sense::click_and_drag());
        let slider_top = area.top() + geom.slider_top(scroll);
        let slider_h = geom.slider_h();
        let mut want = None;
        if r.drag_started()
            && let Some(q) = r.interact_pointer_pos()
        {
            let inside = q.y >= slider_top && q.y <= slider_top + slider_h;
            self.grab = Some(if inside { q.y - slider_top } else { slider_h / 2.0 });
        }
        if let (Some(grab), Some(q)) = (self.grab, r.interact_pointer_pos())
            && (r.dragged() || r.drag_started())
        {
            want = Some((geom.scroll_for_top(q.y - area.top() - grab), false));
        }
        if r.clicked()
            && let Some(q) = r.interact_pointer_pos()
        {
            want = Some((geom.scroll_for_top(q.y - area.top() - slider_h / 2.0), true));
        }
        if r.drag_stopped() || !ui.input(|i| i.pointer.primary_down()) {
            self.grab = None;
        }
        (r, want)
    }

    /// Dessine la miniature dans `area` ; renvoie vrai s'il reste des morceaux périmés à
    /// l'écran (une autre image les redessinera).
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&mut self, ctx: &Context, painter: &egui::Painter, area: Rect, doc: &Document, geom: &Geom, scroll: f32, render: Render) -> bool {
        let cols = ((area.width() - 6.0) / render.col_w()).floor().max(1.0) as usize;
        let key = (render, cols, std::ptr::from_ref(theme::palette()) as usize);
        if self.key != Some(key) {
            self.key = Some(key);
            self.chunks.clear();
        }
        let stamp: Stamp = (doc.version(), geom.rows, doc.wrap_width(), doc.folds.len());
        let offset = geom.offset(scroll);
        if geom.rows == 0 {
            return false;
        }
        let r0 = (offset / geom.row_h).floor().max(0.0) as usize;
        let r1 = (((offset + geom.view_h) / geom.row_h).ceil() as usize).min(geom.rows).max(r0 + 1);
        let (c0, c1) = (r0 / CHUNK, (r1 - 1) / CHUNK);
        // Un seul morceau coloré par image (~1 ms), le plus proche de l'écran de l'éditeur
        // d'abord ; les morceaux absents sont dessinés tout de suite sans couleurs (pas de trou,
        // presque rien à calculer) et colorés aux images suivantes, comme les périmés.
        let focus = ((scroll / geom.line_h) as usize / CHUNK).clamp(c0, c1);
        let mut order: Vec<usize> = (c0..=c1).collect();
        order.sort_by_key(|&c| c.abs_diff(focus));
        // Un morceau absent : l'écran saute (glisser, aller à) ; rien n'est coloré à cette
        // image, les couleurs viendront quand il s'arrêtera.
        let jumping = order.iter().any(|c| !self.chunks.contains_key(c));
        let mut budget = if jumping { 0 } else { 1 };
        let mut pending = false;
        for c in order {
            let missing = !self.chunks.contains_key(&c);
            let stale = self.chunks.get(&c).is_some_and(|k| k.stamp != Some(stamp));
            if missing || (stale && budget > 0) {
                let colored = budget > 0;
                if colored {
                    budget -= 1;
                } else {
                    pending = true;
                }
                let t = std::time::Instant::now();
                let image = build(doc, c, cols, render, colored);
                self.built += 1;
                self.build_us += t.elapsed().as_micros() as u64;
                match self.chunks.get_mut(&c) {
                    Some(k) => {
                        k.tex.set(image, TextureOptions::NEAREST);
                        k.stamp = colored.then_some(stamp);
                    }
                    None => {
                        let tex = ctx.load_texture(format!("minimap-{c}"), image, TextureOptions::NEAREST);
                        self.chunks.insert(c, Chunk { tex, stamp: colored.then_some(stamp) });
                    }
                }
            } else if stale {
                pending = true;
            }
        }
        // Les morceaux loin de l'écran sont oubliés (la mémoire d'un fichier énorme).
        if self.chunks.len() > 64 {
            self.chunks.retain(|&c, _| c + 8 >= c0 && c <= c1 + 8);
        }
        let (col_tx, _, row_tx, _, texel) = render.scale();
        for c in c0..=c1 {
            let Some(k) = self.chunks.get(&c) else { continue };
            let top = area.top() + geom.y_of_row(c * CHUNK, scroll);
            let size = vec2((cols * col_tx) as f32 * texel, (CHUNK * row_tx) as f32 * texel);
            let r = Rect::from_min_size(pos2(area.left() + 4.0, top), size);
            painter.image(k.tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        pending
    }

    /// Haut et bas d'une ligne dans la minimap (à l'écran), si elle y est visible.
    pub fn line_band(area: Rect, geom: &Geom, scroll: f32, doc: &Document, line: usize) -> Option<(f32, f32)> {
        let line = line.min(doc.len_lines().saturating_sub(1));
        let row = doc.line_to_vrow(line);
        let top = area.top() + geom.y_of_row(row, scroll);
        let bottom = top + doc.line_rows(line) as f32 * geom.row_h;
        (bottom >= area.top() && top <= area.bottom()).then_some((top, bottom))
    }
}

/// La couleur d'un jeton dans la minimap : celle du code, un peu effacée.
fn color_of(hl: Option<Highlight>) -> Color32 {
    let c = hl.map_or_else(theme::code_text, |h| theme::syntax(h).0);
    c.gamma_multiply(0.78)
}

/// L'image d'un morceau : les rangées `c * CHUNK…`, un pavé par caractère visible ; sans
/// `colored`, d'une seule couleur (bien plus rapide : pas d'analyse).
fn build(doc: &Document, c: usize, cols: usize, render: Render, colored: bool) -> ColorImage {
    let (col_tx, col_fill, row_tx, row_fill, _) = render.scale();
    let (w, h) = (cols * col_tx, CHUNK * row_tx);
    let mut px = vec![Color32::TRANSPARENT; w * h];
    let rows = doc.visible_vrows();
    let first = c * CHUNK;
    let last = ((c + 1) * CHUNK).min(rows);
    if first >= last {
        return ColorImage::new([w, h], px);
    }
    // Les rangées du morceau : (ligne, rangée dans la ligne).
    let vrows: Vec<(usize, usize)> = (first..last).map(|r| doc.vrow_to_line(r)).collect();
    // La coloration, par suites de lignes consécutives (un repli en saute) ; une ligne très
    // longue seulement sur ce que la colonne peut montrer.
    let colored = colored && doc.len_lines() <= GIANT;
    let mut spans: HashMap<usize, Vec<(usize, usize, Highlight)>> = HashMap::new();
    if colored {
        let mut lines: Vec<usize> = vrows.iter().map(|v| v.0).filter(|&l| doc.line_len(l) <= LONG_LINE).collect();
        lines.dedup();
        let mut i = 0;
        while i < lines.len() {
            let mut j = i + 1;
            while j < lines.len() && lines[j] == lines[j - 1] + 1 {
                j += 1;
            }
            for (k, s) in doc.highlight_lines(lines[i]..lines[j - 1] + 1).into_iter().enumerate() {
                spans.insert(lines[i] + k, s);
            }
            i = j;
        }
    }
    let wrapping = doc.wrap_width().is_some();
    for (r, &(line, k)) in vrows.iter().enumerate() {
        // Les colonnes de la ligne affichées sur cette rangée, et le retrait des suivantes.
        let (from, to, indent) = if wrapping {
            let b = doc.wrap_breaks(line);
            let to = if k + 1 < b.rows() { b.row_start(k + 1) } else { usize::MAX };
            (b.row_start(k), to, if k > 0 { b.indent } else { 0 })
        } else {
            (0, usize::MAX, 0)
        };
        let len = doc.line_len(line);
        let to = to.min(len).min(from + cols);
        if from >= to {
            continue;
        }
        let text = doc.line_slice(line, from..to);
        let long_spans;
        let line_spans: &[(usize, usize, Highlight)] = match spans.get(&line) {
            Some(s) => s,
            None if colored && len > LONG_LINE => {
                long_spans = doc.highlight_cols(line, from..to);
                &long_spans
            }
            None => &[],
        };
        let mut si = 0;
        let mut vcol = indent;
        for (i, ch) in text.chars().enumerate() {
            let col = from + i;
            if ch == '\t' {
                vcol = (vcol / TAB + 1) * TAB;
                continue;
            }
            if vcol >= cols {
                break;
            }
            if !ch.is_whitespace() {
                while si < line_spans.len() && line_spans[si].1 <= col {
                    si += 1;
                }
                let hl = line_spans.get(si).filter(|s| s.0 <= col).map(|s| s.2);
                let color = color_of(hl);
                for dy in 0..row_fill {
                    let y = r * row_tx + dy;
                    let base = y * w + vcol * col_tx;
                    for dx in 0..col_fill {
                        px[base + dx] = color;
                    }
                }
            }
            vcol += 1;
        }
    }
    ColorImage::new([w, h], px)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geom(rows: usize) -> Geom {
        // 20 points par ligne dans l'éditeur, 2 dans la minimap ; 400 points d'éditeur, 800
        // de minimap.
        let (line_h, page_h) = (20.0, 400.0);
        Geom { row_h: 2.0, rows, view_h: 800.0, line_h, page_h, max_y: (rows as f32 * line_h - page_h * 0.5).max(0.0) }
    }

    #[test]
    fn a_short_file_is_drawn_whole_at_scale() {
        let g = geom(100);
        assert_eq!(g.offset(500.0), 0.0);
        // Défilement de 10 lignes : la zone visible commence à la rangée 10 (20 points).
        assert_eq!(g.slider_top(200.0), 20.0);
        assert_eq!(g.slider_h(), 40.0);
        assert_eq!(g.row_at(20.0, 200.0), 10);
        assert_eq!(g.row_at(21.9, 200.0), 10);
        // Aller-retour : pixels → défilement → pixels.
        assert_eq!(g.scroll_for_top(20.0), 200.0);
        assert_eq!(g.y_of_row(10, 200.0), 20.0);
        // Au-delà du bas : borné.
        assert_eq!(g.scroll_for_top(10_000.0), g.max_y);
        assert_eq!(g.row_at(10_000.0, 0.0), 99);
    }

    #[test]
    fn a_long_file_scrolls_the_minimap_proportionally() {
        let g = geom(10_000);
        // En haut : pas de décalage ; en bas : la zone visible touche le bas de la minimap.
        assert_eq!(g.offset(0.0), 0.0);
        assert_eq!(g.slider_top(0.0), 0.0);
        let bottom = g.slider_top(g.max_y);
        assert!((bottom - (g.view_h - g.slider_h())).abs() < 0.01, "{bottom}");
        // Au milieu : la rangée sous le haut de la zone visible est la première ligne de
        // l'écran de l'éditeur.
        let s = g.max_y / 2.0;
        let top = g.slider_top(s);
        assert_eq!(g.row_at(top + 0.01, s), (s / g.line_h) as usize);
        // Glisser la zone visible : le défilement suit linéairement, et revient au même point.
        let back = g.scroll_for_top(top);
        assert!((back - s).abs() < 1.0, "{back} {s}");
        assert!(g.scroll_for_top(top + 10.0) > s);
    }

    #[test]
    fn blocks_follow_tokens_and_indentation() {
        let doc = Document::new("<?php\n\tif ($a) {}\n", tenet_core::Language::Php);
        let img = build(&doc, 0, 40, Render::Blocks, true);
        assert_eq!([img.width(), img.height()], [40, CHUNK * 2]);
        let at = |x: usize, row: usize| img.pixels()[row * 2 * 40 + x];
        // Ligne 0 : `<?php`, cinq blocs ; la rangée de séparation sous elle reste vide.
        assert!((0..5).all(|x| at(x, 0).a() > 0));
        assert_eq!(at(5, 0).a(), 0);
        assert_eq!(img.pixels()[40].a(), 0);
        // Ligne 1 : la tabulation pousse `if` en colonne 4 ; l'espace après `if` est vide.
        assert_eq!(at(3, 1).a(), 0);
        assert!(at(4, 1).a() > 0 && at(5, 1).a() > 0);
        assert_eq!(at(6, 1).a(), 0);
        // Le mot-clé a la couleur des mots-clés, pas celle du texte.
        assert_ne!(at(4, 1), color_of(None));
        // Characters : un pavé par caractère, séparé du suivant.
        let img = build(&doc, 0, 40, Render::Characters, true);
        assert_eq!([img.width(), img.height()], [120, CHUNK * 6]);
        assert!(img.pixels()[0].a() > 0 && img.pixels()[1].a() > 0);
        assert_eq!(img.pixels()[2].a(), 0);
    }
}
