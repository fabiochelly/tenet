//! Comparaison de deux versions d'un fichier, à la manière de biomerge (et d'Araxis Merge) :
//! deux volets côte à côte, chacun ses lignes sans lignes de remplissage, synchronisés par le
//! centre de la vue ; un bloc par différence, encadré, teinté selon son genre (ajout, suppression,
//! modification), relié à son vis-à-vis par un ruban ; le texte changé dans une ligne surligné
//! plus fort ; une flèche pour reprendre le bloc de gauche à droite ; une carte des blocs à
//! droite. Le moteur est celui de biomerge (tenet_core::diff).

use crate::i18n::{t, tr};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use tenet_core::Highlight;
use tenet_core::diff::{BlockKind, DiffOptions, DiffResult, SpanKind, diff_lines};
use tenet_core::wrap::{self, Breaks};
use tenet_core::{Document, Language};
use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{Align2, Color32, CornerRadius, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::editor::Metrics;
use crate::icons;
use crate::textsel::{self, TextSel};
use crate::{theme, widgets};

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Les teintes d'un genre de changement (celles de biomerge, thème Tokyo Night).
#[derive(Clone, Copy)]
struct Tint {
    zone: Color32,
    gutter: Color32,
    text: Color32,
    mark: Color32,
    current: Color32,
}

const INSERT: Tint = Tint { zone: rgb(0x1b2925), gutter: rgb(0x263f37), text: rgb(0x1b3a2c), mark: rgb(0x9ece6a), current: rgb(0x1f3329) };
const DELETE: Tint = Tint { zone: rgb(0x2c221c), gutter: rgb(0x452f20), text: rgb(0x452c18), mark: rgb(0xff9e64), current: rgb(0x38291f) };
const CHANGE: Tint = Tint { zone: rgb(0x211f34), gutter: rgb(0x322d54), text: rgb(0x352b5c), mark: rgb(0xbb9af7), current: rgb(0x2a2645) };

fn tint(kind: BlockKind) -> Tint {
    match kind {
        BlockKind::Insert => INSERT,
        BlockKind::Delete => DELETE,
        BlockKind::Change => CHANGE,
    }
}

struct Side {
    label: String,
    lines: Vec<String>,
    doc: Document,
    /// La ligne → sa rangée dans le résultat.
    row_of: Vec<u32>,
    /// Pour chaque rangée (et une de plus) : le nombre de lignes de ce côté avant elle.
    before: Vec<u32>,
    highlights: HashMap<usize, Vec<(usize, usize, Highlight)>>,
    /// Les lignes coupées (retour à la ligne), avec leurs coupures, dans l'ordre.
    breaks: BTreeMap<usize, Breaks>,
}

impl Side {
    fn new(label: String, text: &str, lang: Language) -> Self {
        let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        Self { label, lines, doc: Document::new(text, lang), row_of: Vec::new(), before: Vec::new(), highlights: HashMap::new(), breaks: BTreeMap::new() }
    }

    /// Une ligne, sans son retour chariot.
    fn line(&self, i: usize) -> Option<&str> {
        self.lines.get(i).map(|l| l.trim_end_matches('\r'))
    }

    fn set_wrap(&mut self, cols: Option<usize>) {
        self.breaks = match cols {
            Some(w) => self.lines.iter().enumerate().map(|(i, l)| (i, wrap::breaks(l.trim_end_matches('\r'), w))).filter(|(_, b)| b.rows() > 1).collect(),
            None => BTreeMap::new(),
        };
    }

    fn highlights(&mut self, from: usize, to: usize) {
        let to = to.min(self.lines.len());
        if (from..to).all(|l| self.highlights.contains_key(&l)) {
            return;
        }
        let (a, b) = (from.saturating_sub(20), (to + 20).min(self.lines.len()));
        // Une ligne démesurée (un fichier minifié) reste sans couleurs : la colorer coûte des
        // centaines de ms, à chaque fois qu'elle revient à l'écran.
        if self.lines[a..b].iter().any(|l| l.len() > HIGHLIGHT_MAX_LINE) {
            for l in a..b {
                self.highlights.entry(l).or_default();
            }
            return;
        }
        for (k, spans) in self.doc.highlight_lines(a..b).into_iter().enumerate() {
            self.highlights.entry(a + k).or_insert(spans);
        }
    }
}

/// Au-delà de cette taille (les deux côtés), la comparaison (analyse des deux textes, diff) se
/// calcule sur un autre fil : 80 000 lignes de PHP, c'est un tiers de seconde.
const ASYNC_BYTES: usize = 256 * 1024;

/// Ce que calcule le fil : les deux côtés analysés et leur différence.
struct Computed {
    left: Side,
    right: Side,
    result: DiffResult,
}

type Pending = std::sync::Arc<std::sync::Mutex<Option<Computed>>>;

fn compute(left: Side, right: Side) -> Computed {
    let result = diff_lines(&left.lines, &right.lines, DiffOptions::default());
    Computed { left, right, result }
}

/// Au-delà (octets), une ligne n'est pas colorée.
const HIGHLIGHT_MAX_LINE: usize = 64 * 1024;
/// Lignes de contexte gardées autour de chaque bloc quand les zones identiques sont repliées.
const CONTEXT: usize = 3;

/// Une correspondance affine par morceaux entre une échelle « réelle » (rangées, lignes) et
/// l'échelle affichée, où chaque zone repliée ne prend plus qu'une ligne.
#[derive(Default)]
struct Squash {
    /// (début, fin) réels et (début, fin) affichés de chaque morceau, dans l'ordre.
    segs: Vec<[f32; 4]>,
}

impl Squash {
    /// `hidden` : les zones repliées ; `tall` : les unités qui prennent plusieurs rangées à
    /// l'écran (lignes coupées), avec leur nombre, dans l'ordre.
    fn new(n: usize, hidden: impl Iterator<Item = std::ops::Range<usize>>, tall: &[(usize, u32)]) -> Self {
        let (mut a, mut b) = (0usize, 0f32);
        let mut segs = Vec::new();
        let mut tall = tall.iter().copied().peekable();
        // La partie visible `a..to`.
        let mut run = |segs: &mut Vec<[f32; 4]>, a: usize, b: &mut f32, to: usize, last: bool| {
            let mut a = a;
            while let Some((u, h)) = tall.next_if(|t| t.0 < to) {
                if u < a {
                    continue;
                }
                if u > a {
                    segs.push([a as f32, u as f32, *b, *b + (u - a) as f32]);
                    *b += (u - a) as f32;
                }
                segs.push([u as f32, (u + 1) as f32, *b, *b + h as f32]);
                *b += h as f32;
                a = u + 1;
            }
            if to > a || last {
                segs.push([a as f32, to as f32, *b, *b + (to - a) as f32]);
                *b += (to - a) as f32;
            }
        };
        for r in hidden {
            run(&mut segs, a, &mut b, r.start, false);
            segs.push([r.start as f32, r.end as f32, b, b + 1.0]);
            b += 1.0;
            a = r.end;
        }
        run(&mut segs, a, &mut b, n.max(a), true);
        Self { segs }
    }

    fn apply(&self, x: f32, from: usize, to: usize) -> f32 {
        let Some(last) = self.segs.last() else { return x };
        if x <= self.segs[0][from] {
            return x - self.segs[0][from] + self.segs[0][to];
        }
        if x >= last[from + 1] {
            return x - last[from + 1] + last[to + 1];
        }
        let i = self.segs.partition_point(|s| s[from + 1] <= x).min(self.segs.len() - 1);
        let s = self.segs[i];
        let w = s[from + 1] - s[from];
        if w <= 0.0 { s[to] } else { s[to] + (x - s[from]) / w * (s[to + 1] - s[to]) }
    }

    /// Réel → affiché.
    fn fwd(&self, x: f32) -> f32 {
        self.apply(x, 0, 2)
    }

    /// Affiché → réel.
    fn inv(&self, y: f32) -> f32 {
        self.apply(y, 2, 0)
    }
}

/// Une zone de rangées identiques qu'on peut replier.
struct Fold {
    rows: std::ops::Range<usize>,
    open: bool,
}

pub struct DiffTab {
    pub title: String,
    /// Le fichier de droite (la copie de travail), absolu.
    pub path: PathBuf,
    left: Side,
    right: Side,
    result: DiffResult,
    /// Rangée (fractionnaire) au centre de la vue, et sa cible pendant une animation.
    pos: f32,
    target: f32,
    hscroll: f32,
    /// Barre horizontale saisie : décalage du pointeur dans le pouce.
    hgrab: Option<f32>,
    current: usize,
    last_frame: Option<f64>,
    /// Bloc à reprendre de gauche à droite, pour l'application (qui écrit le fichier).
    pub take_request: Option<usize>,
    /// Lecture seule (versions passées d'un commit) : pas de flèches pour reprendre un bloc.
    pub read_only: bool,
    /// Le fichier de gauche, s'il est modifiable (comparaison de deux fichiers) : ← y copie
    /// le bloc de droite.
    pub left_path: Option<PathBuf>,
    pub take_left_request: Option<usize>,
    /// Ctrl-molette : crans de zoom demandés à l'application (taille de la police du code).
    pub zoom_request: i32,
    /// Ctrl-molette en cours de cumul (voir `widgets::zoom_steps`).
    zoom_acc: f32,
    /// Largeur du texte le plus long vu dans chaque volet (borne du défilement horizontal).
    text_w: f32,
    /// Zones identiques repliées par défaut (comme IntelliJ et biomerge).
    collapse: bool,
    folds: Vec<Fold>,
    /// Rangées, lignes de gauche, lignes de droite → échelle affichée.
    row_map: Squash,
    side_map: [Squash; 2],
    /// Comparaison en cours de calcul sur un autre fil (gros fichiers) : la vue attend.
    pending: Option<Pending>,
    /// Pas encore placée sur le premier bloc (au premier résultat).
    fresh: bool,
    /// Largeur des volets en colonnes quand les lignes sont coupées.
    wrap_cols: Option<usize>,
    /// La vue est tout en haut.
    at_top: bool,
    /// Le texte choisi, et dans quel volet (0 : gauche).
    sel: TextSel,
    sel_side: usize,
}

/// Les boutons de la barre d'état dont l'application garde l'état.
#[derive(Default)]
pub struct Toggled {
    /// Rubans / cadres.
    pub style: bool,
    /// Lignes coupées / entières.
    pub wrap: bool,
}

impl DiffTab {
    pub fn new(title: String, path: PathBuf, left_label: String, left: &str, right_label: String, right: &str, lang: Language) -> Self {
        let mut tab = Self {
            title,
            path,
            left: Side::new(left_label.clone(), "", lang),
            right: Side::new(right_label.clone(), "", lang),
            result: DiffResult::default(),
            pos: 0.0,
            target: 0.0,
            hscroll: 0.0,
            hgrab: None,
            current: 0,
            last_frame: None,
            take_request: None,
            zoom_request: 0,
            zoom_acc: 0.0,
            read_only: false,
            left_path: None,
            take_left_request: None,
            text_w: 0.0,
            collapse: true,
            folds: Vec::new(),
            row_map: Squash::default(),
            side_map: [Squash::default(), Squash::default()],
            pending: None,
            fresh: true,
            wrap_cols: None,
            at_top: false,
            sel: TextSel::default(),
            sel_side: 0,
        };
        tab.start(left_label, left.to_string(), right_label, right.to_string(), lang);
        tab
    }

    /// Une comparaison dont les textes se lisent sur un autre fil (`load` : étiquette et texte
    /// de gauche, puis de droite ; git, disque…), calculée là-bas aussi.
    pub fn new_loading(title: String, path: PathBuf, lang: Language, load: impl FnOnce() -> (String, String, String, String) + Send + 'static) -> Self {
        let mut tab = Self::new(title, path, String::new(), "", String::new(), "", lang);
        let slot: Pending = Default::default();
        let out = slot.clone();
        std::thread::spawn(move || {
            let (ll, l, rl, r) = load();
            let c = compute(Side::new(ll, &l, lang), Side::new(rl, &r, lang));
            if let Ok(mut s) = out.lock() {
                *s = Some(c);
            }
        });
        tab.pending = Some(slot);
        tab.fresh = true;
        tab
    }

    /// Calcule la comparaison : ici pour de petits textes, sur un autre fil au-delà de
    /// `ASYNC_BYTES` (la vue montre alors « Comparaison… » jusqu'au résultat).
    fn start(&mut self, left_label: String, left: String, right_label: String, right: String, lang: Language) {
        if left.len() + right.len() <= ASYNC_BYTES {
            let c = compute(Side::new(left_label, &left, lang), Side::new(right_label, &right, lang));
            self.install(c);
            return;
        }
        // Les étiquettes restent ; une comparaison déjà là (texte changé) garde sa place.
        if self.result.rows.is_empty() {
            self.left = Side::new(left_label.clone(), "", lang);
            self.right = Side::new(right_label.clone(), "", lang);
            self.index();
        } else {
            self.left.label = left_label.clone();
            self.right.label = right_label.clone();
        }
        let slot: Pending = Default::default();
        let out = slot.clone();
        std::thread::spawn(move || {
            let c = compute(Side::new(left_label, &left, lang), Side::new(right_label, &right, lang));
            if let Ok(mut s) = out.lock() {
                *s = Some(c);
            }
        });
        self.pending = Some(slot);
    }

    /// Le calcul est arrivé : la vue s'y place (sur le premier bloc, la première fois).
    fn install(&mut self, c: Computed) {
        let first = std::mem::take(&mut self.fresh);
        self.left = c.left;
        self.right = c.right;
        self.result = c.result;
        self.index();
        if first && let Some(b) = self.result.blocks.first() {
            self.pos = self.row_map.fwd(b.rows.start as f32);
            self.target = self.pos;
        }
    }

    /// Le calcul en cours, s'il est fini, est installé ; vrai s'il en reste un.
    fn poll(&mut self) -> bool {
        let Some(slot) = &self.pending else { return false };
        let done = slot.lock().ok().and_then(|mut s| s.take());
        match done {
            Some(c) => {
                self.pending = None;
                self.install(c);
                false
            }
            None => true,
        }
    }

    fn recompute(&mut self) {
        self.result = diff_lines(&self.left.lines, &self.right.lines, DiffOptions::default());
        self.index();
    }

    /// Les correspondances lignes ↔ rangées, les zones repliables et les échelles, d'après
    /// `result`.
    fn index(&mut self) {
        // Un autre texte : la sélection ne désigne plus rien.
        self.sel.clear();
        self.left.set_wrap(self.wrap_cols);
        self.right.set_wrap(self.wrap_cols);
        for (side, left) in [(&mut self.left, true), (&mut self.right, false)] {
            side.row_of = vec![0; side.lines.len()];
            side.before = Vec::with_capacity(self.result.rows.len() + 1);
            let mut n = 0u32;
            for (i, r) in self.result.rows.iter().enumerate() {
                side.before.push(n);
                if let Some(l) = if left { r.left } else { r.right } {
                    if let Some(slot) = side.row_of.get_mut(l as usize) {
                        *slot = i as u32;
                    }
                    n += 1;
                }
            }
            side.before.push(n);
        }
        self.current = self.current.min(self.result.blocks.len().saturating_sub(1));
        // Zones identiques : entre deux blocs, moins le contexte de chaque côté.
        let n = self.result.rows.len();
        let mut folds = Vec::new();
        let mut start = 0usize;
        let mut bounds: Vec<(usize, usize)> = self.result.blocks.iter().map(|b| (b.rows.start as usize, b.rows.end as usize)).collect();
        bounds.push((n, n));
        for (k, (bs, be)) in bounds.iter().enumerate() {
            let a = if k == 0 && start == 0 { 0 } else { start + CONTEXT };
            let z = if *bs == n { n } else { bs.saturating_sub(CONTEXT) };
            if z > a && z - a >= 4 {
                folds.push(Fold { rows: a..z, open: !self.collapse });
            }
            start = *be;
        }
        self.folds = folds;
        self.remap();
    }

    /// Recalcule les échelles affichées après un repliage ou un dépliage.
    fn remap(&mut self) {
        let closed: Vec<std::ops::Range<usize>> = self.folds.iter().filter(|f| !f.open).map(|f| f.rows.clone()).collect();
        // Une rangée est haute comme la plus haute de ses deux lignes.
        let mut tall: BTreeMap<usize, u32> = BTreeMap::new();
        for side in [&self.left, &self.right] {
            for (&l, b) in &side.breaks {
                let h = tall.entry(side.row_of[l] as usize).or_default();
                *h = (*h).max(b.rows() as u32);
            }
        }
        let tall: Vec<(usize, u32)> = tall.into_iter().collect();
        self.row_map = Squash::new(self.result.rows.len(), closed.iter().cloned(), &tall);
        for (k, side) in [&self.left, &self.right].into_iter().enumerate() {
            let lines = closed.iter().map(|r| side.before[r.start] as usize..side.before[r.end] as usize);
            let tall: Vec<(usize, u32)> = side.breaks.iter().map(|(&l, b)| (l, b.rows() as u32)).collect();
            self.side_map[k] = Squash::new(side.lines.len(), lines, &tall);
        }
    }

    /// Replie ou déplie des zones sans que la vue saute : la rangée au centre reste au centre.
    fn refold(&mut self, f: impl FnOnce(&mut Vec<Fold>)) {
        let (p, t) = (self.row_map.inv(self.pos), self.row_map.inv(self.target));
        f(&mut self.folds);
        self.remap();
        self.pos = self.row_map.fwd(p);
        self.target = self.row_map.fwd(t);
    }

    /// Coupe les lignes à `cols` colonnes (None : entières), sans que la vue saute.
    fn set_wrap(&mut self, cols: Option<usize>) {
        if cols != self.wrap_cols {
            self.wrap_cols = cols;
            self.hscroll = 0.0;
            self.left.set_wrap(cols);
            self.right.set_wrap(cols);
            self.refold(|_| {});
            // Calée en haut, la vue y reste (la borne du haut la replacera).
            if self.at_top {
                (self.pos, self.target) = (0.0, 0.0);
            }
        }
    }

    fn sel_text(&self) -> &Side {
        if self.sel_side == 0 { &self.left } else { &self.right }
    }

    /// « Copier » et « Tout sélectionner » des menus.
    pub fn copy(&self, ctx: &egui::Context) {
        self.sel.copy(ctx, &|l| self.sel_text().line(l));
    }

    pub fn select_all(&mut self) {
        let mut sel = std::mem::take(&mut self.sel);
        let side = self.sel_text();
        sel.select_all(side.lines.len(), &|l| side.line(l));
        self.sel = sel;
    }

    /// La zone repliée qui contient la ligne `line` d'un côté.
    fn closed_fold(&self, left: bool, line: usize) -> Option<usize> {
        let side = if left { &self.left } else { &self.right };
        self.folds.iter().position(|f| !f.open && (side.before[f.rows.start] as usize..side.before[f.rows.end] as usize).contains(&line))
    }

    /// Le texte de droite a changé (bloc repris, fichier modifié ailleurs).
    pub fn set_right(&mut self, text: &str) {
        let lang = self.right.doc.language;
        let label = std::mem::take(&mut self.right.label);
        if self.pending.is_none() && text.len() + self.left.lines.iter().map(|l| l.len() + 1).sum::<usize>() > ASYNC_BYTES {
            let left = self.left.lines.join("\n");
            let left_label = std::mem::take(&mut self.left.label);
            self.start(left_label, left, label, text.to_string(), lang);
            return;
        }
        self.right = Side::new(label, text, lang);
        self.recompute();
    }

    /// Le texte de gauche a changé (bloc copié vers la gauche).
    pub fn set_left(&mut self, text: &str) {
        let lang = self.left.doc.language;
        let label = std::mem::take(&mut self.left.label);
        if self.pending.is_none() && text.len() + self.right.lines.iter().map(|l| l.len() + 1).sum::<usize>() > ASYNC_BYTES {
            let right = self.right.lines.join("\n");
            let right_label = std::mem::take(&mut self.right.label);
            self.start(label, text.to_string(), right_label, right, lang);
            return;
        }
        self.left = Side::new(label, text, lang);
        self.recompute();
    }

    /// Le texte de gauche une fois le bloc `b` remplacé par celui de droite.
    pub fn taken_left(&self, b: usize) -> Option<String> {
        let block = self.result.blocks.get(b)?;
        let (l, r) = (block.left.start as usize..block.left.end as usize, block.right.start as usize..block.right.end as usize);
        let mut out: Vec<&str> = self.left.lines[..l.start].iter().map(String::as_str).collect();
        out.extend(self.right.lines[r].iter().map(String::as_str));
        out.extend(self.left.lines[l.end..].iter().map(String::as_str));
        Some(out.join("\n"))
    }

    /// Le texte de droite une fois le bloc `b` remplacé par celui de gauche.
    pub fn taken(&self, b: usize) -> Option<String> {
        let block = self.result.blocks.get(b)?;
        let (l, r) = (block.left.start as usize..block.left.end as usize, block.right.start as usize..block.right.end as usize);
        let mut out: Vec<&str> = self.right.lines[..r.start].iter().map(String::as_str).collect();
        out.extend(self.left.lines[l].iter().map(String::as_str));
        out.extend(self.right.lines[r.end..].iter().map(String::as_str));
        Some(out.join("\n"))
    }

    pub fn stats(&self) -> (usize, usize, usize) {
        let mut s = (0, 0, 0);
        for b in &self.result.blocks {
            match b.kind {
                BlockKind::Change => s.0 += 1,
                BlockKind::Insert => s.1 += 1,
                BlockKind::Delete => s.2 += 1,
            }
        }
        s
    }

    /// La position (en lignes, fractionnaire) d'un côté pour la rangée `p` : les blocs
    /// s'étirent ou se resserrent pour que les deux côtés avancent ensemble.
    fn map(&self, left: bool, p: f32) -> f32 {
        let line = self.map_raw(left, self.row_map.inv(p));
        self.side_map[if left { 0 } else { 1 }].fwd(line)
    }

    fn map_raw(&self, left: bool, p: f32) -> f32 {
        let side = if left { &self.left } else { &self.right };
        let n = self.result.rows.len();
        if n == 0 {
            return 0.0;
        }
        let p = p.clamp(0.0, n as f32);
        let i = (p.floor() as usize).min(n - 1);
        let row = &self.result.rows[i];
        if let Some(b) = row.block.and_then(|b| self.result.blocks.get(b as usize)) {
            let (rs, re) = (b.rows.start as usize, b.rows.end as usize);
            let (a, z) = (side.before[rs] as f32, side.before[re] as f32);
            return a + (p - rs as f32) / (re - rs).max(1) as f32 * (z - a);
        }
        let has = if left { row.left.is_some() } else { row.right.is_some() };
        side.before[i] as f32 + if has { p - i as f32 } else { 0.0 }
    }

    /// La plus petite position (au centre) pour laquelle un des volets commence en haut, sans
    /// qu'aucun ne perde ses premières lignes.
    fn top_limit(&self, half: f32, rows: f32) -> f32 {
        // Le volet le plus avancé touche le haut ; l'autre garde son petit décalage plutôt
        // que de perdre ses premières lignes.
        let top = |p: f32| self.map(true, p).max(self.map(false, p));
        if top(0.0) >= half {
            return 0.0;
        }
        if top(rows) < half {
            return rows;
        }
        let (mut a, mut b) = (0.0f32, rows);
        for _ in 0..40 {
            let m = (a + b) / 2.0;
            if top(m) >= half { b = m } else { a = m }
        }
        b
    }

    fn goto_block(&mut self, b: usize) {
        if let Some(block) = self.result.blocks.get(b) {
            self.current = b;
            self.target = self.row_map.fwd((block.rows.start + block.rows.end) as f32 / 2.0);
        }
    }

    /// Dessine la comparaison ; renvoie les réglages que l'utilisateur vient de changer.
    pub fn show(&mut self, ui: &mut Ui, m: &Metrics, smooth: bool, framed: bool, wrap: bool, trackpad_speed: f32) -> Toggled {
        let ctx = ui.ctx().clone();
        let full = ui.available_rect_before_wrap();
        if self.poll() {
            ui.painter().rect_filled(full, 0.0, theme::EDITOR_BG);
            ui.painter().text(full.center(), Align2::CENTER_CENTER, t("Comparaison…"), FontId::proportional(14.0), theme::MUTED);
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
            return Toggled::default();
        }
        // Largeur des volets, d'où les coupures des lignes, d'où les hauteurs.
        let (gap, pad, strip_w) = (52.0, 10.0, 14.0);
        let pane_w = ((full.width() - pad * 2.0 - strip_w - 8.0 - gap) / 2.0).floor();
        let cols = ((pane_w - gutter_w_est(self, m) - 16.0) / m.char_w).floor().max(20.0) as usize;
        self.set_wrap(wrap.then_some(cols));
        let raw_rows = self.result.rows.len().max(1) as f32;
        let rows = self.row_map.fwd(self.result.rows.len() as f32).max(1.0);
        let row_h = m.line_h;

        // Clavier : blocs suivant / précédent, pages.
        // Flèches simples (sauf si un champ de saisie a le clavier) : ↑ ↓ de bloc en bloc,
        // → reprend le bloc courant à droite.
        let free = ctx.memory(|m| m.focused().is_none());
        let (up, down, right, leftk) = if free {
            ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::ArrowRight), i.consume_key(Modifiers::NONE, Key::ArrowLeft)))
        } else {
            (false, false, false, false)
        };
        if right && !self.read_only && !self.result.blocks.is_empty() {
            self.take_request = Some(self.current);
        }
        // ← : le bloc de droite vers la gauche, si la gauche est un fichier modifiable.
        if leftk && self.left_path.is_some() && !self.result.blocks.is_empty() {
            self.take_left_request = Some(self.current);
        }
        let (next, prev, pgdn, pgup, home, end) = ctx.input_mut(|i| {
            (
                down || i.consume_key(Modifiers::NONE, Key::F7) || i.consume_key(Modifiers::ALT, Key::ArrowDown) || i.consume_key(Modifiers::COMMAND | Modifiers::ALT, Key::ArrowDown) || i.consume_key(Modifiers::COMMAND, Key::ArrowDown),
                up || i.consume_key(Modifiers::SHIFT, Key::F7) || i.consume_key(Modifiers::ALT, Key::ArrowUp) || i.consume_key(Modifiers::COMMAND | Modifiers::ALT, Key::ArrowUp) || i.consume_key(Modifiers::COMMAND, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::PageDown),
                i.consume_key(Modifiers::NONE, Key::PageUp),
                i.consume_key(Modifiers::COMMAND, Key::Home),
                i.consume_key(Modifiers::COMMAND, Key::End),
            )
        });
        let n_blocks = self.result.blocks.len();
        // Suivant / précédent : à partir du bloc courant (l'ordre que l'on voit dans la barre).
        if next && n_blocks > 0 {
            self.goto_block((self.current + 1).min(n_blocks - 1));
        }
        if prev && n_blocks > 0 {
            self.goto_block(self.current.saturating_sub(1));
        }

        // En-têtes des deux volets.
        let header_h = 40.0;
        let status_h = 30.0;
        let body = Rect::from_min_max(pos2(full.min.x + pad, full.min.y + pad + header_h + 6.0), pos2(full.max.x - pad - strip_w - 8.0, full.max.y - status_h - 4.0));
        let lpane = Rect::from_min_size(body.min, vec2(pane_w, body.height()));
        let rpane = Rect::from_min_max(pos2(body.max.x - pane_w, body.min.y), body.max);
        let view_rows = body.height() / row_h;
        if pgdn {
            self.target += view_rows * 0.9;
        }
        if pgup {
            self.target -= view_rows * 0.9;
        }
        if home {
            self.target = 0.0;
        }
        if end {
            self.target = rows;
        }

        let response = ui.interact(full, ui.scope_id().with("diff"), Sense::click_and_drag());
        // Molette : événements bruts, comme l'éditeur (Ctrl : zoom ; Maj ou geste latéral :
        // défilement horizontal).
        if ui.rect_contains_pointer(full) {
            let events = ui.input(|i| i.events.clone());
            for e in events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e {
                    if modifiers.command {
                        self.zoom_request += crate::widgets::zoom_steps(&mut self.zoom_acc, unit, delta.y);
                        continue;
                    }
                    let delta = if modifiers.shift { vec2(delta.y, delta.x) } else { delta };
                    let (dx, dy) = match unit {
                        egui::MouseWheelUnit::Line => (delta.x * 8.0 * m.char_w, delta.y * 3.0),
                        // Pavé tactile : la même vitesse que dans l'éditeur, et direct (sans
                        // l'amorti de la molette, qui le rendait lent et mou).
                        egui::MouseWheelUnit::Point => (delta.x * trackpad_speed, delta.y * trackpad_speed / row_h),
                        egui::MouseWheelUnit::Page => (delta.x * pane_w, delta.y * view_rows),
                    };
                    self.hscroll -= dx;
                    self.target -= dy;
                    if !smooth || unit == egui::MouseWheelUnit::Point {
                        self.pos -= dy;
                    }
                }
            }
        }
        let max_h = if wrap { 0.0 } else { (self.text_w - (pane_w - gutter_w_est(self, m)) + 40.0).max(0.0) };
        self.hscroll = self.hscroll.clamp(0.0, max_h);
        // Pas de vide au-dessus du début : la vue ne remonte pas plus haut que le moment où
        // la première ligne des deux volets touche le haut.
        let half = (body.height() / 2.0) / row_h;
        let floor = self.top_limit(half, rows);
        self.target = self.target.clamp(floor, rows.max(floor));
        self.at_top = self.target <= floor + 0.01;
        if self.pos < floor {
            self.pos = floor;
        }
        // Approche exponentielle de la cible, images seulement pendant le mouvement.
        let now = ui.input(|i| i.time);
        let dt = self.last_frame.map_or(1.0 / 60.0, |t| (now - t) as f32).clamp(0.0, 0.1);
        self.last_frame = Some(now);
        if !smooth || (self.target - self.pos).abs() < 0.01 {
            self.pos = self.target;
        } else {
            let k = 1.0 - (-dt / 0.06).exp();
            self.pos += (self.target - self.pos) * k;
            ctx.request_repaint();
        }

        let painter = ui.painter().clone();
        let center_y = body.center().y;
        // Haut de chaque volet, en lignes.
        let top_of = |s: &Self, left: bool| s.map(left, self.pos) - (center_y - body.top()) / row_h;
        let mut tops = [top_of(self, true), top_of(self, false)];
        // Contenu plus court que la vue : on remonte les deux volets ensemble jusqu'à ce que le
        // plus avancé touche le haut.
        let lift = tops[0].max(tops[1]);
        if lift < 0.0 {
            tops = [tops[0] - lift, tops[1] - lift];
        }
        let y_disp = |side: usize, d: f32| body.top() + (d - tops[side]) * row_h;
        let y_of = |side: usize, line: f32| y_disp(side, self.side_map[side].fwd(line));

        // Volets : cartes, en-têtes, lignes.
        let digits = self.left.lines.len().max(self.right.lines.len()).to_string().len().max(3);
        let gutter_w = (digits as f32 + 2.5) * m.char_w;
        for (si, pane) in [lpane, rpane].into_iter().enumerate() {
            let hr = Rect::from_min_size(pos2(pane.min.x, full.min.y + pad), vec2(pane.width(), header_h));
            painter.rect(hr, 8.0, theme::SOLID, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
            let painter = painter.with_clip_rect(hr.shrink(1.0));
            let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            icons::paint_color(&painter, icons::file_icon(&name), Rect::from_min_size(pos2(hr.min.x + 14.0, hr.center().y - 8.0), vec2(16.0, 16.0)));
            let g = painter.layout_no_wrap(name, widgets::medium(13.5), theme::TEXT);
            let gx = hr.min.x + 40.0;
            let gw = g.size().x;
            painter.galley(pos2(gx, widgets::snap(&ctx, hr.center().y - g.size().y / 2.0)), g, theme::TEXT);
            let side = if si == 0 { &self.left } else { &self.right };
            let lg = painter.layout_no_wrap(side.label.clone(), FontId::proportional(11.5), if si == 0 { theme::MUTED } else { theme::ACCENT_TEXT });
            let pill = Rect::from_min_size(pos2(gx + gw + 12.0, hr.center().y - 10.0), vec2(lg.size().x + 16.0, 20.0));
            painter.rect_filled(pill, 10.0, if si == 0 { theme::RAISE_2 } else { theme::mix(theme::SOLID, theme::ACCENT, 0.22) });
            painter.galley(pos2(pill.min.x + 8.0, widgets::snap(&ctx, pill.center().y - lg.size().y / 2.0)), lg, theme::TEXT);

            painter.rect(pane, 8.0, theme::EDITOR_BG, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        }

        let no_breaks = Breaks::default();
        let mut fold_click = None;
        let mut widest = 0.0f32;
        let mut drawn: [Vec<textsel::Drawn>; 2] = Default::default();
        // Zones des blocs, puis lignes, puis cadres.
        let first_vis = |side: usize| tops[side].floor().max(0.0) as usize;
        for si in 0..2 {
            let left = si == 0;
            let pane = if left { lpane } else { rpane };
            let clip = pane.shrink(1.0);
            let sel = (self.sel_side == si).then_some(&self.sel);
            let pt = painter.with_clip_rect(clip);
            let code_x = pane.min.x + gutter_w;
            let side_lines = if left { self.left.lines.len() } else { self.right.lines.len() };
            let d_from = first_vis(si) as f32;
            let d_to = (tops[si] + body.height() / row_h).ceil() + 1.0;
            // Lignes visibles, sans celles des zones repliées (une rangée « ⋯ » à leur place).
            let mut visible: Vec<usize> = Vec::new();
            let mut fold_rows: Vec<(usize, f32, usize)> = Vec::new();
            let mut line = (self.side_map[si].inv(d_from).floor().max(0.0) as usize).min(side_lines);
            while line < side_lines && self.side_map[si].fwd(line as f32) < d_to {
                if let Some(fi) = self.closed_fold(left, line) {
                    let side = if left { &self.left } else { &self.right };
                    let f = &self.folds[fi];
                    let (a, z) = (side.before[f.rows.start] as usize, side.before[f.rows.end] as usize);
                    fold_rows.push((fi, self.side_map[si].fwd(a as f32), z - a));
                    line = z;
                    continue;
                }
                visible.push(line);
                line += 1;
            }
            let mut k = 0;
            while k < visible.len() {
                let mut e = k + 1;
                while e < visible.len() && visible[e] == visible[e - 1] + 1 {
                    e += 1;
                }
                if left {
                    self.left.highlights(visible[k], visible[e - 1] + 1);
                } else {
                    self.right.highlights(visible[k], visible[e - 1] + 1);
                }
                k = e;
            }
            // Zones des blocs visibles.
            for (bi, b) in self.result.blocks.iter().enumerate() {
                let r = if left { &b.left } else { &b.right };
                let (y0, y1) = (y_of(si, r.start as f32), y_of(si, r.end as f32));
                if y1 < pane.top() - row_h || y0 > pane.bottom() + row_h {
                    continue;
                }
                let t = tint(b.kind);
                let cur = bi == self.current;
                let s = edge_stroke(t, cur);
                if framed {
                    // Araxis : un cadre fin autour du bloc, de chaque côté.
                    let fr = Rect::from_min_max(pos2(pane.min.x + 1.5, y0.round() + 0.5), pos2(pane.max.x - 1.5, y1.round() - 0.5));
                    if r.is_empty() {
                        pt.hline(fr.x_range(), y0.round() + 0.5, Stroke::new(1.5, t.mark));
                    } else {
                        pt.rect_filled(fr, 3.0, if cur { t.current } else { t.zone });
                        pt.rect_filled(Rect::from_min_max(pos2(fr.min.x + 1.0, fr.min.y + 1.0), pos2(code_x - 6.0, fr.max.y - 1.0)), CornerRadius { nw: 2, sw: 2, ne: 0, se: 0 }, t.gutter);
                        pt.rect_stroke(fr, 3.0, Stroke::new(s.width, t.mark.gamma_multiply(if cur { 1.0 } else { 0.8 })), StrokeKind::Middle);
                    }
                } else {
                    // Rubans : la zone va jusqu'au bord du volet côté rubans (par-dessus le
                    // cadre du volet), pour que la couleur continue sans couture.
                    let zp = painter.with_clip_rect(pane.expand2(vec2(1.0, 0.0)).intersect(Rect::everything_below(clip.top())).intersect(Rect::everything_above(clip.bottom())));
                    let (x0, x1) = if left { (pane.min.x, pane.max.x + 1.0) } else { (pane.min.x - 1.0, pane.max.x) };
                    if r.is_empty() {
                        zp.hline(x0..=x1, y0.round() + 0.5, Stroke::new(1.5, t.mark));
                    } else {
                        zp.rect_filled(Rect::from_min_max(pos2(x0, y0.round()), pos2(x1, y1.round())), 0.0, if cur { t.current } else { t.zone });
                        zp.rect_filled(Rect::from_min_max(pos2(pane.min.x + 1.0, y0.round()), pos2(code_x - 6.0, y1.round())), 0.0, t.gutter);
                        zp.hline(x0..=x1, y0.round() + 0.5, s);
                        zp.hline(x0..=x1, y1.round() - 0.5, s);
                    }
                }
            }
            // Lignes.
            // Zones repliées : une rangée cliquable qui les déplie.
            for (fi, d, count) in fold_rows {
                let y = y_disp(si, d);
                let r = Rect::from_min_max(pos2(pane.min.x + 1.0, y), pos2(pane.max.x - 1.0, y + row_h));
                let resp = ui.interact(r, ui.scope_id().with(("fold", fi, si)), Sense::click()).on_hover_text(t("Déplier"));
                let h = widgets::ease(&ctx, resp.id, resp.hovered());
                pt.rect_filled(r, 0.0, theme::mix(theme::SOLID, theme::RAISE_2, h));
                let dash = Stroke::new(1.0, theme::BORDER_STRONG);
                for yy in [r.top() + 0.5, r.bottom() - 0.5] {
                    let mut x = r.left();
                    while x < r.right() {
                        pt.hline(x..=(x + 4.0).min(r.right()), yy, dash);
                        x += 8.0;
                    }
                }
                let c = theme::mix(theme::FAINT, theme::TEXT, h);
                let mid = r.center().y;
                // Chevrons haut / bas : la zone se déplie.
                let cx = code_x - 16.0;
                for d in [-1.0f32, 1.0] {
                    let o = pos2(cx, mid + d * 3.0);
                    pt.add(egui::Shape::line(vec![o + vec2(-3.5, -d * 2.0), o + vec2(0.0, d * 1.5), o + vec2(3.5, -d * 2.0)], Stroke::new(1.3, c)));
                }
                pt.text(pos2(code_x + 6.0, mid), Align2::LEFT_CENTER, tr!("{} lignes identiques", count), FontId::proportional(12.0), c);
                if resp.clicked() {
                    fold_click = Some(fi);
                }
            }
            for line in visible {
                let y = y_of(si, line as f32);
                let side = if left { &self.left } else { &self.right };
                let text = &side.lines[line];
                let row_i = side.row_of[line] as usize;
                let row = self.result.rows[row_i];
                let in_block = row.block.and_then(|b| self.result.blocks.get(b as usize));
                let num_c = if in_block.is_some() { theme::MUTED } else { theme::LINE_NUMBER };
                pt.text(pos2(code_x - 14.0, y + row_h / 2.0), Align2::RIGHT_CENTER, (line + 1).to_string(), m.font.clone(), num_c);
                let spans = side.highlights.get(&line).map_or(&[][..], |v| v.as_slice());
                let text = text.trim_end_matches('\r');
                let breaks = side.breaks.get(&line).unwrap_or(&no_breaks);
                let from = (self.hscroll / m.char_w) as usize;
                let d = textsel::lay(ui, m, line, text, spans, breaks, pos2(code_x + 6.0 - self.hscroll, y), from..from + (pane.width() / m.char_w) as usize, (body.top(), body.bottom()));
                widest = widest.max(d.width(m));
                if let Some(b) = in_block {
                    let t = tint(b.kind);
                    let text_pt = pt.with_clip_rect(Rect::from_min_max(pos2(code_x, clip.top()), pos2(pane.max.x - 4.0, clip.bottom())));
                    match row.pair.and_then(|p| self.result.spans.get(p as usize)) {
                        Some(sp) => {
                            // Dans la ligne, comme BioMerge : ce qui est ajouté en vert, ce qui est
                            // supprimé en orange, ce qui est remplacé en violet ; un ajout ou une
                            // suppression de l'autre côté laisse un trait à sa place.
                            for s in if left { &sp.left } else { &sp.right } {
                                let col = |b: usize| text.get(..b.min(text.len())).map_or(0, |t| t.chars().count());
                                let a = col(s.range.start as usize);
                                let z = col(s.range.end as usize).max(a);
                                let kind_tint = match s.kind {
                                    SpanKind::Insert => INSERT,
                                    SpanKind::Delete => DELETE,
                                    SpanKind::Replace => t,
                                };
                                for r in d.rects(a, z) {
                                    if z > a {
                                        let r = r.shrink2(vec2(0.0, 1.0));
                                        text_pt.rect_filled(r, CornerRadius::same(3), theme::mix(t.zone, kind_tint.mark, 0.30));
                                        text_pt.rect_stroke(r, CornerRadius::same(3), Stroke::new(1.0, kind_tint.mark.gamma_multiply(0.55)), StrokeKind::Inside);
                                    } else {
                                        text_pt.rect_filled(Rect::from_center_size(r.center(), vec2(2.0, r.height() - 4.0)), CornerRadius::same(1), kind_tint.mark);
                                    }
                                }
                            }
                        }
                        None if !text.trim().is_empty() => {
                            // Ligne sans vis-à-vis dans un bloc modifié : ajoutée à droite,
                            // supprimée à gauche.
                            let lt = match b.kind {
                                BlockKind::Change if left => DELETE,
                                BlockKind::Change => INSERT,
                                _ => t,
                            };
                            let fill = if b.kind == BlockKind::Change { theme::mix(t.zone, lt.mark, 0.22) } else { lt.text };
                            for r in d.rects(0, usize::MAX) {
                                text_pt.rect_filled(r.expand2(vec2(2.0, -1.0)), CornerRadius::same(3), fill);
                            }
                        }
                        None => {}
                    }
                }
                d.paint(&pt.with_clip_rect(Rect::from_min_max(pos2(code_x, clip.top()), pos2(pane.max.x - 4.0, clip.bottom()))), sel);
                drawn[si].push(d);
            }
        }

        // Sélection : un volet à la fois, celui où l'on appuie.
        if ui.input(|i| i.pointer.any_pressed()) && response.is_pointer_button_down_on() {
            let side = ui.input(|i| i.pointer.interact_pos()).and_then(|p| [lpane, rpane].iter().position(|r| r.contains(p)));
            if let Some(side) = side.filter(|&s| s != self.sel_side) {
                self.sel.clear();
                self.sel_side = side;
            }
        }
        let mut sel = std::mem::take(&mut self.sel);
        let side = self.sel_text();
        let line = |l: usize| side.line(l);
        let push = sel.mouse(ui, &response, [lpane, rpane][self.sel_side], &drawn[self.sel_side], &line);
        sel.keys(&ctx, side.lines.len(), &line);
        sel.menu(&response, side.lines.len(), &line);
        self.sel = sel;
        self.target += push;

        // Rubans entre les volets, et flèches.
        let gx0 = lpane.max.x;
        let gx1 = rpane.min.x;
        let gap_pt = painter.with_clip_rect(Rect::from_min_max(pos2(gx0, body.top()), pos2(gx1, body.bottom())));
        let mut take = None;
        for (bi, b) in self.result.blocks.iter().enumerate() {
            let l = (y_of(0, b.left.start as f32), y_of(0, b.left.end as f32));
            let r = (y_of(1, b.right.start as f32), y_of(1, b.right.end as f32));
            if l.1.max(r.1) < body.top() || l.0.min(r.0) > body.bottom() {
                continue;
            }
            let t = tint(b.kind);
            let cur = bi == self.current;
            let s = edge_stroke(t, cur);
            // Mêmes bords, au demi-pixel près, que les zones des volets.
            let snap = |a: f32, z: f32, empty: bool| if empty { (a.round() + 0.5, a.round() + 0.5) } else { (a.round() + 0.5, z.round() - 0.5) };
            let (le, re) = (snap(l.0, l.1, b.left.is_empty()), snap(r.0, r.1, b.right.is_empty()));
            if framed {
                // Un seul trait fin, de la couleur du cadre, du milieu d'un bloc au milieu de l'autre.
                let (ya, yb) = ((le.0 + le.1) / 2.0, (re.0 + re.1) / 2.0);
                let (xa, xb) = (gx0 - 1.5, gx1 + 1.5);
                let c = Stroke::new(s.width, t.mark.gamma_multiply(if cur { 1.0 } else { 0.8 }));
                let wide = painter.with_clip_rect(Rect::from_min_max(pos2(xa - 1.0, body.top()), pos2(xb + 1.0, body.bottom())));
                if (ya - yb).abs() < 0.5 {
                    wide.hline(xa..=xb, ya, c);
                } else {
                    let mid = (xa + xb) / 2.0;
                    let pts: Vec<Pos2> = (0..=24)
                        .map(|k| {
                            let u = k as f32 / 24.0;
                            let v = 1.0 - u;
                            let x = v * v * v * xa + 3.0 * v * v * u * mid + 3.0 * v * u * u * mid + u * u * u * xb;
                            let y = v * v * v * ya + 3.0 * v * v * u * ya + 3.0 * v * u * u * yb + u * u * u * yb;
                            pos2(x, y)
                        })
                        .collect();
                    wide.add(egui::Shape::line(pts, c));
                }
            } else {
                ribbon(&gap_pt, gx0, gx1, (le.0 - 0.5, le.1 + 0.5), (re.0 - 0.5, re.1 + 0.5), if cur { t.current } else { t.zone }, s, (le, re));
            }
            // Flèche : reprendre le bloc de gauche à droite.
            let ar = Rect::from_center_size(pos2(gx0 + 14.0, (l.0 + 11.0).clamp(body.top() + 11.0, body.bottom() - 11.0)), vec2(22.0, 18.0));
            // ← : du côté droit du ruban, pour copier vers un fichier de gauche modifiable.
            let al = Rect::from_center_size(pos2(gx1 - 14.0, (r.0 + 11.0).clamp(body.top() + 11.0, body.bottom() - 11.0)), vec2(22.0, 18.0));
            if self.left_path.is_some() && al.top() > body.top() - 1.0 && al.bottom() < body.bottom() + 1.0 {
                let resp = ui.interact(al, ui.scope_id().with(("take-left", bi)), Sense::click()).on_hover_text(crate::i18n::t("Copier ce bloc à gauche (←)"));
                let h = widgets::ease(&ctx, resp.id, resp.hovered());
                painter.rect(al, 5.0, theme::mix(theme::SOLID, theme::RAISE_2, h), Stroke::new(1.0, theme::mix(theme::BORDER_STRONG, t.mark, h)), StrokeKind::Inside);
                painter.text(al.center(), Align2::CENTER_CENTER, "←", FontId::proportional(13.0), theme::mix(theme::MUTED, theme::TEXT, h));
                if resp.clicked() {
                    self.take_left_request = Some(bi);
                }
            }
            if !self.read_only && ar.top() > body.top() - 1.0 && ar.bottom() < body.bottom() + 1.0 {
                let resp = ui.interact(ar, ui.scope_id().with(("take", bi)), Sense::click()).on_hover_text(crate::i18n::t("Reprendre ce bloc à droite (annule la modification)"));
                let h = widgets::ease(&ctx, resp.id, resp.hovered());
                painter.rect(ar, 5.0, theme::mix(theme::SOLID, theme::RAISE_2, h), Stroke::new(1.0, theme::mix(theme::BORDER_STRONG, t.mark, h)), StrokeKind::Inside);
                painter.text(ar.center(), Align2::CENTER_CENTER, "→", FontId::proportional(13.0), theme::mix(theme::MUTED, theme::TEXT, h));
                if resp.clicked() {
                    take = Some(bi);
                }
            }
        }
        if take.is_some() {
            self.take_request = take;
        }

        // Carte des blocs, à droite.
        let strip = Rect::from_min_max(pos2(full.max.x - pad - strip_w, body.top()), pos2(full.max.x - pad, body.bottom()));
        painter.rect_filled(strip, 4.0, theme::FIELD);
        let y_strip = |row: f32| strip.top() + row / raw_rows * strip.height();
        for b in &self.result.blocks {
            let (a, z) = (y_strip(b.rows.start as f32), y_strip(b.rows.end as f32));
            painter.rect_filled(Rect::from_min_max(pos2(strip.min.x + 2.0, a), pos2(strip.max.x - 2.0, z.max(a + 3.0))), 1.0, tint(b.kind).mark);
        }
        let half = view_rows / 2.0;
        let vr = Rect::from_min_max(pos2(strip.min.x, y_strip(self.row_map.inv(self.pos - half)).max(strip.top())), pos2(strip.max.x, y_strip(self.row_map.inv(self.pos + half)).min(strip.bottom())));
        painter.rect(vr, 3.0, Color32::from_white_alpha(14), Stroke::new(1.0, Color32::from_white_alpha(60)), StrokeKind::Inside);
        let sresp = ui.interact(strip, ui.scope_id().with("diff-strip"), Sense::click_and_drag());
        if (sresp.clicked() || sresp.dragged())
            && let Some(p) = sresp.interact_pointer_pos()
        {
            self.target = self.row_map.fwd((p.y - strip.top()) / strip.height() * raw_rows).clamp(0.0, rows);
            if sresp.dragged() {
                self.pos = self.target;
            }
        }

        // Barre d'état : compte des blocs, bloc courant.
        let sr = Rect::from_min_max(pos2(full.min.x + pad, full.max.y - status_h), pos2(full.max.x - pad, full.max.y));
        let cy = sr.center().y;
        let (c, i, d) = self.stats();
        let mut x = sr.min.x + 4.0;
        let mut toggle_all = false;
        if !self.folds.is_empty() {
            let all_closed = self.folds.iter().all(|f| !f.open);
            let label = if all_closed { t("Tout déplier") } else { t("Replier les zones identiques") };
            let g = painter.layout_no_wrap(label.to_string(), FontId::proportional(12.0), theme::TEXT);
            let br = Rect::from_min_size(pos2(x, cy - 11.0), vec2(g.size().x + 34.0, 22.0));
            let resp = ui.interact(br, ui.scope_id().with("diff-folds"), Sense::click());
            let h = widgets::ease(&ctx, resp.id, resp.hovered());
            painter.rect(br, 6.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
            let ic = pos2(br.min.x + 13.0, cy);
            let st = Stroke::new(1.3, theme::ACCENT_TEXT);
            // Deux chevrons qui se rapprochent (replier) ou s'écartent (déplier).
            let d = if all_closed { 1.0 } else { -1.0 };
            for s in [-1.0f32, 1.0] {
                let o = ic + vec2(0.0, s * 4.0);
                pt_chevron(&painter, o, s * d, st);
            }
            painter.galley(pos2(br.min.x + 25.0, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::TEXT);
            toggle_all = resp.clicked();
            x = br.max.x + 8.0;
        }
        // Style : rubans ou cadres (Araxis).
        let style_label = if framed { t("Style : cadres") } else { t("Style : rubans") };
        let g = painter.layout_no_wrap(style_label.to_string(), FontId::proportional(12.0), theme::TEXT);
        let br = Rect::from_min_size(pos2(x, cy - 11.0), vec2(g.size().x + 20.0, 22.0));
        let sresp = ui.interact(br, ui.scope_id().with("diff-style"), Sense::click()).on_hover_text(t("Rubans colorés ou blocs encadrés reliés par un trait (Araxis Merge)"));
        let h = widgets::ease(&ctx, sresp.id, sresp.hovered());
        painter.rect(br, 6.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
        painter.galley(pos2(br.min.x + 10.0, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::TEXT);
        x = br.max.x + 8.0;
        // Lignes coupées ou entières.
        let label = if wrap { t("Lignes coupées") } else { t("Lignes entières") };
        let g = painter.layout_no_wrap(label.to_string(), FontId::proportional(12.0), theme::TEXT);
        let br = Rect::from_min_size(pos2(x, cy - 11.0), vec2(g.size().x + 20.0, 22.0));
        let wresp = ui.interact(br, ui.scope_id().with("diff-wrap"), Sense::click()).on_hover_text(t("Couper les lignes longues à la largeur du volet, ou défiler de côté"));
        let h = widgets::ease(&ctx, wresp.id, wresp.hovered());
        painter.rect(br, 6.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
        painter.galley(pos2(br.min.x + 10.0, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::TEXT);
        let toggled = Toggled { style: sresp.clicked(), wrap: wresp.clicked() };
        x = br.max.x + 8.0;
        // Bloc précédent / suivant.
        let mut go: Option<bool> = None;
        if n_blocks > 0 {
            for (down, id, tip) in [(false, "diff-prev", t("Bloc précédent (↑)")), (true, "diff-next", t("Bloc suivant (↓)"))] {
                let r = Rect::from_min_size(pos2(x, cy - 11.0), vec2(26.0, 22.0));
                let resp = ui.interact(r, ui.scope_id().with(id), Sense::click()).on_hover_text(tip);
                let h = widgets::ease(&ctx, resp.id, resp.hovered());
                painter.rect(r, 6.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
                pt_chevron(&painter, r.center(), if down { 1.0 } else { -1.0 }, Stroke::new(1.5, theme::mix(theme::MUTED, theme::TEXT, h)));
                if resp.clicked() {
                    go = Some(down);
                }
                x = r.max.x + 4.0;
            }
            x += 8.0;
        }
        let hint = if n_blocks == 0 { t("Aucune différence").to_string() } else { if self.read_only {
                tr!("Bloc {} sur {}  ·  ↑ ↓ : bloc précédent / suivant", self.current + 1, n_blocks)
            } else if self.left_path.is_some() {
                tr!("Bloc {} sur {}  ·  ↑ ↓ : bloc précédent / suivant  ·  → / ← : copier le bloc à droite / à gauche", self.current + 1, n_blocks)
            } else {
                tr!("Bloc {} sur {}  ·  ↑ ↓ : bloc précédent / suivant  ·  → : reprendre le bloc à droite", self.current + 1, n_blocks)
            } };
        let mut rx = sr.max.x - 4.0;
        for (n, label, t) in [(d, t("supprimés"), DELETE), (i, t("ajoutés"), INSERT), (c, t("modifiés"), CHANGE)] {
            let g = painter.layout_no_wrap(format!("{n} {label}"), FontId::proportional(12.0), theme::TEXT);
            rx -= g.size().x;
            painter.galley(pos2(rx, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::TEXT);
            rx -= 10.0;
            painter.circle_filled(pos2(rx, cy), 4.0, t.mark);
            rx -= 18.0;
        }
        let mut job = egui::text::LayoutJob::simple_singleline(hint, FontId::proportional(12.0), theme::MUTED);
        job.wrap = egui::text::TextWrapping { max_width: (rx - x - 10.0).max(0.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let g = painter.layout_job(job);
        painter.galley(pos2(x, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::MUTED);
        let _ = Pos2::ZERO;

        // Barre horizontale sous chaque volet (même défilement des deux côtés) : pour qui n'a
        // ni molette latérale ni pavé tactile. Glisser le pouce, ou cliquer dans la bande.
        if max_h > 0.0 {
            for (k, pane) in [lpane, rpane].into_iter().enumerate() {
                let lane = Rect::from_min_max(pos2(pane.min.x + gutter_w + 6.0, pane.max.y - 11.0), pos2(pane.max.x - 8.0, pane.max.y - 2.0));
                let r = ui.interact(lane, ui.scope_id().with(("diff-hbar", k)), Sense::click_and_drag());
                let hot = r.hovered() || r.dragged();
                let view_w = lane.width();
                let tw = (lane.width() * view_w / (view_w + max_h)).max(30.0);
                let tx = lane.left() + (lane.width() - tw) * (self.hscroll / max_h).clamp(0.0, 1.0);
                let thumb = Rect::from_min_size(pos2(tx, lane.top() + if hot { 1.0 } else { 3.0 }), vec2(tw, if hot { lane.height() - 2.0 } else { lane.height() - 5.0 }));
                if r.drag_started()
                    && let Some(q) = r.interact_pointer_pos()
                {
                    self.hgrab = Some(if thumb.contains(q) { q.x - thumb.left() } else { tw / 2.0 });
                }
                if let (Some(grab), Some(q)) = (self.hgrab, r.interact_pointer_pos())
                    && (r.dragged() || r.drag_started() || r.clicked())
                {
                    let f = ((q.x - grab - lane.left()) / (lane.width() - tw)).clamp(0.0, 1.0);
                    self.hscroll = f * max_h;
                    ctx.request_repaint();
                }
                if r.drag_stopped() || r.clicked() {
                    self.hgrab = None;
                }
                let alpha = if hot { 70 } else { 34 };
                ui.painter().rect_filled(thumb, 4.0, Color32::from_white_alpha(alpha));
            }
        }

        // Borne du défilement horizontal : la plus longue ligne affichée jusqu'ici.
        self.text_w = self.text_w.max(widest);
        match go {
            Some(true) => self.goto_block((self.current + 1).min(n_blocks.saturating_sub(1))),
            Some(false) => self.goto_block(self.current.saturating_sub(1)),
            None => {}
        }
        if go.is_some() {
            ctx.request_repaint();
        }
        if let Some(fi) = fold_click {
            self.refold(|f| f[fi].open = true);
            ctx.request_repaint();
        }
        if toggle_all {
            let close = self.folds.iter().any(|f| f.open);
            self.collapse = close;
            self.refold(|f| f.iter_mut().for_each(|f| f.open = !close));
            ctx.request_repaint();
        }
        toggled
    }
}

/// Largeur de la marge des numéros (la même formule que dans `show`).
fn gutter_w_est(tab: &DiffTab, m: &Metrics) -> f32 {
    let digits = tab.left.lines.len().max(tab.right.lines.len()).to_string().len().max(3);
    (digits as f32 + 2.5) * m.char_w
}

/// Le trait des bords d'un bloc, identique dans les volets et dans les rubans.
fn edge_stroke(t: Tint, cur: bool) -> Stroke {
    // Même épaisseur pour le bloc courant : seule la couleur, plus vive, le distingue.
    Stroke::new(1.0, if cur { t.mark } else { t.mark.gamma_multiply(0.55) })
}

/// Petit chevron : pointe vers le bas si `dir` > 0, vers le haut sinon.
fn pt_chevron(pt: &egui::Painter, o: Pos2, dir: f32, st: Stroke) {
    pt.add(egui::Shape::line(vec![o + vec2(-3.5, -dir * 1.75), o + vec2(0.0, dir * 1.75), o + vec2(3.5, -dir * 1.75)], st));
}

/// Ruban entre deux volets (celui de biomerge) : bords en courbes cubiques qui partent et
/// arrivent à l'horizontale, contrôles à mi-chemin ; un côté sans ligne le resserre en un point.
fn ribbon(pt: &egui::Painter, x0: f32, x1: f32, left: (f32, f32), right: (f32, f32), fill: Color32, edge: Stroke, edges: ((f32, f32), (f32, f32))) {
    const SAMPLES: usize = 24;
    let middle = (x0 + x1) / 2.0;
    let cubic = |t: f32, a: f32, b: f32, c: f32, d: f32| {
        let u = 1.0 - t;
        u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
    };
    let band: Vec<(Pos2, Pos2)> = (0..SAMPLES)
        .map(|k| {
            let t = k as f32 / (SAMPLES - 1) as f32;
            let x = cubic(t, x0, middle, middle, x1);
            (pos2(x, cubic(t, left.0, left.0, right.0, right.0)), pos2(x, cubic(t, left.1, left.1, right.1, right.1)))
        })
        .collect();
    let curve = |a: f32, b: f32| -> Vec<Pos2> {
        (0..SAMPLES)
            .map(|k| {
                let t = k as f32 / (SAMPLES - 1) as f32;
                pos2(cubic(t, x0, middle, middle, x1), cubic(t, a, a, b, b))
            })
            .collect()
    };
    let mut mesh = Mesh::default();
    for (top, bottom) in &band {
        mesh.vertices.push(Vertex { pos: *top, uv: WHITE_UV, color: fill });
        mesh.vertices.push(Vertex { pos: *bottom, uv: WHITE_UV, color: fill });
    }
    for k in 0..SAMPLES as u32 - 1 {
        let i = k * 2;
        mesh.indices.extend_from_slice(&[i, i + 1, i + 2, i + 1, i + 3, i + 2]);
    }
    pt.add(egui::Shape::mesh(mesh));
    pt.add(egui::Shape::line(curve(edges.0.0, edges.1.0), edge));
    pt.add(egui::Shape::line(curve(edges.0.1, edges.1.1), edge));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn squash_maps_folds_to_one_line() {
        let s = Squash::new(20, [5..15].into_iter(), &[]);
        assert_eq!(s.fwd(3.0), 3.0);
        assert_eq!(s.fwd(5.0), 5.0);
        assert_eq!(s.fwd(15.0), 6.0);
        assert_eq!(s.fwd(20.0), 11.0);
        assert_eq!(s.inv(6.0), 15.0);
        assert_eq!(s.inv(5.5), 10.0);
    }

    /// Une ligne coupée prend ses rangées ; cachée dans une zone repliée, elle ne compte pas.
    #[test]
    fn squash_gives_wrapped_lines_their_height() {
        let s = Squash::new(20, [5..15].into_iter(), &[(2, 3), (7, 9), (15, 2)]);
        assert_eq!(s.fwd(2.0), 2.0);
        assert_eq!(s.fwd(3.0), 5.0);
        assert_eq!(s.fwd(5.0), 7.0);
        assert_eq!(s.fwd(15.0), 8.0);
        assert_eq!(s.fwd(16.0), 10.0);
        assert_eq!(s.fwd(20.0), 14.0);
        for x in [0.0, 2.5, 4.0, 15.5, 19.0] {
            assert!((s.inv(s.fwd(x)) - x).abs() < 1e-4);
        }
    }

    #[test]
    fn folds_keep_context_around_blocks() {
        let left: String = (0..40).map(|i| format!("l{i}\n")).collect();
        let right = left.replace("l20\n", "X\n");
        let tab = DiffTab::new("t".into(), PathBuf::new(), "a".into(), &left, "b".into(), &right, Language::Plain);
        let folds: Vec<_> = tab.folds.iter().map(|f| f.rows.clone()).collect();
        assert_eq!(folds, [0..17, 24..41]);
        assert!(tab.folds.iter().all(|f| !f.open));
    }

    /// Un gros fichier se compare sur un autre fil : le même résultat qu'ici, placé sur le
    /// premier bloc ; un texte changé ensuite garde la vue où elle est.
    #[test]
    fn big_diffs_are_computed_off_thread() {
        let left: String = (0..40_000).map(|i| format!("ligne numéro {i}\n")).collect();
        let right = left.replace("ligne numéro 30000\n", "changée\n");
        let wait = |tab: &mut DiffTab| {
            let t0 = std::time::Instant::now();
            while tab.poll() {
                assert!(t0.elapsed().as_secs() < 30);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let mut tab = DiffTab::new("t".into(), PathBuf::new(), "a".into(), &left, "b".into(), &right, Language::Plain);
        assert!(tab.pending.is_some());
        wait(&mut tab);
        assert_eq!(tab.stats(), (1, 0, 0));
        assert_eq!(tab.pos, tab.row_map.fwd(tab.result.blocks[0].rows.start as f32));
        let (l, r) = (left.clone(), right.clone());
        let mut loaded = DiffTab::new_loading("t".into(), PathBuf::new(), Language::Plain, move || ("a".into(), l, "b".into(), r));
        wait(&mut loaded);
        assert_eq!(loaded.stats(), (1, 0, 0));
        assert_eq!(loaded.result.rows.len(), tab.result.rows.len());
        assert_eq!(loaded.pos, tab.pos);
        let pos = tab.pos;
        tab.set_right(&right.replace("ligne numéro 10\n", "autre\n"));
        wait(&mut tab);
        assert_eq!(tab.stats(), (2, 0, 0));
        assert_eq!(tab.pos, pos);
    }

    /// Lignes coupées : la ligne longue prend plusieurs rangées des deux côtés, la suivante vient
    /// dessous à la même hauteur ; on copie depuis un volet, sans les coupures.
    #[test]
    fn wrapped_text_is_selected_and_copied() {
        let long = "mot ".repeat(80);
        let left = format!("un\n{long}\nancien\nfin");
        let right = format!("un\n{long}\nnouveau\nfin");
        let mut tab = DiffTab::new("t".into(), PathBuf::from("a.txt"), "a".into(), &left, "b".into(), &right, Language::Plain);
        let mut d = crate::textsel::drive::Driver::new(vec2(1200.0, 600.0));
        let mut show = |tab: &mut DiffTab, wrap: bool, a: Pos2, b: Pos2| {
            d.drag_copy(a, b, &mut |ui| {
                let m = Metrics::new(ui, 13.0, 1.5);
                tab.show(ui, &m, false, false, wrap, 1.0);
            })
        };
        // Tout le volet de gauche, puis tout celui de droite.
        assert_eq!(show(&mut tab, true, pos2(12.0, 60.0), pos2(500.0, 550.0)).as_deref(), Some(left.as_str()));
        assert_eq!(show(&mut tab, true, pos2(640.0, 60.0), pos2(1150.0, 550.0)).as_deref(), Some(right.as_str()));
        let rows = tab.left.breaks[&1].rows();
        assert!(rows > 3);
        for side in &tab.side_map {
            assert_eq!(side.fwd(2.0), 1.0 + rows as f32);
        }
        // Lignes entières puis recoupées : la vue calée en haut y reste.
        assert_eq!(show(&mut tab, false, pos2(12.0, 60.0), pos2(500.0, 550.0)).as_deref(), Some(left.as_str()));
        assert_eq!(tab.side_map[0].fwd(2.0), 2.0);
    }
}
