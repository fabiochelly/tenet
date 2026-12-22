//! Multibuffer, comme Zed : un onglet qui réunit des extraits de plusieurs fichiers (résultats
//! d'une recherche, usages, problèmes, modifications git), tous modifiables en place.
//!
//! Le choix : chaque extrait a son propre petit `Document` (ses lignes, sans plus) et sa propre
//! `EditorView`, le rendu de l'éditeur tel quel (sélections, curseurs multiples, annulation,
//! complétion des mots, couper-coller). Rendre l'éditeur sur une sous-plage du document du
//! fichier aurait demandé de borner partout le curseur, le défilement, les replis et les
//! sélections, et de partager les curseurs avec l'onglet du fichier. Ici, à chaque image, ce qui
//! a changé dans un extrait (la plus petite modification qui mène de son ancien texte au
//! nouveau) est projeté dans le document du fichier, décalé du début de l'extrait : celui de
//! l'onglet ouvert, sinon un document ouvert en arrière-plan, que l'onglet reprend s'il s'ouvre
//! ensuite. Dans l'autre sens, un fichier changé ailleurs (son onglet, le disque) recale ses
//! extraits et relit leurs lignes. La coloration est celle du fichier entier : un extrait PHP
//! n'a pas son `<?php`, ni un extrait de chaîne son guillemet ouvrant.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use egui::text::{LayoutJob, TextFormat};
use egui::{FontId, Key, Rect, Sense, Stroke, Ui, pos2, vec2};
use tenet_core::diff::LineChange;
use tenet_core::document::reload_edit;
use tenet_core::history::Kind as EditKind;
use tenet_core::selection::Selection;
use tenet_core::{Document, Rope};

use crate::editor::{Diagnostic, EditorView, Metrics, ViewOptions};
use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::theme;
use crate::widgets;

mod cursors;

/// Un endroit à montrer : un fichier, des lignes (0 = la première) et des occurrences à
/// surligner, (ligne, colonnes en caractères).
#[derive(Clone, Debug)]
pub struct Loc {
    pub path: PathBuf,
    pub lines: Range<usize>,
    pub marks: Vec<(usize, Range<usize>)>,
}

/// Un extrait à créer : les lignes du fichier, ses occurrences, et la ligne qu'annonce son
/// en-tête (le premier résultat).
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub path: PathBuf,
    pub lines: Range<usize>,
    pub marks: Vec<(usize, Range<usize>)>,
    pub anchor: usize,
}

/// Où trouver le document d'un fichier : l'onglet ouvert, sinon un document en arrière-plan.
pub trait Sources {
    fn doc(&mut self, path: &Path) -> Option<&mut Document>;

    /// Change quand les documents trouvés par `doc` peuvent être d'autres (onglets ouverts ou
    /// fermés) ; leurs modifications, elles, se voient à `edits_generation`.
    fn stamp(&self) -> u64 {
        0
    }
}

/// Regroupe les endroits par fichier (dans l'ordre de leur première apparition, lignes triées),
/// les élargit de `context` lignes de chaque côté et fusionne ceux qui se chevauchent ou que
/// séparent au plus `gap` lignes. `len_of` : le nombre de lignes du fichier (None : illisible,
/// ses endroits sont écartés).
pub fn group(locs: &[Loc], context: usize, gap: usize, len_of: &mut dyn FnMut(&Path) -> Option<usize>) -> Vec<Span> {
    let mut order: Vec<&Path> = Vec::new();
    let mut by_path: HashMap<&Path, Vec<&Loc>> = HashMap::new();
    for l in locs {
        let e = by_path.entry(l.path.as_path()).or_default();
        if e.is_empty() {
            order.push(l.path.as_path());
        }
        e.push(l);
    }
    let mut out = Vec::new();
    for path in order {
        let Some(len) = len_of(path).filter(|n| *n > 0) else { continue };
        let mut list = by_path.remove(path).unwrap_or_default();
        list.sort_by_key(|l| (l.lines.start, l.lines.end));
        let mut cur: Option<Span> = None;
        for l in list {
            let first = l.lines.start.min(len - 1);
            let last = l.lines.end.max(l.lines.start + 1).min(len).max(first + 1);
            let lines = first.saturating_sub(context)..(last + context).min(len);
            match &mut cur {
                Some(c) if lines.start <= c.lines.end + gap => {
                    c.lines.end = c.lines.end.max(lines.end);
                    c.marks.extend(l.marks.iter().cloned());
                }
                _ => {
                    out.extend(cur.take());
                    cur = Some(Span { path: path.to_path_buf(), lines, marks: l.marks.clone(), anchor: first });
                }
            }
        }
        out.extend(cur);
    }
    out
}

/// Le texte des lignes `lines` de `rope`, sans le saut de la dernière.
pub fn lines_text(rope: &Rope, lines: &Range<usize>) -> String {
    let n = rope.len_lines();
    let (a, b) = (lines.start.min(n), lines.end.min(n));
    if a >= b {
        return String::new();
    }
    let start = rope.line_to_char(a);
    let mut end = rope.line_to_char(b);
    // Le saut de ligne de la dernière ligne (\n ou \r\n) n'est pas de l'extrait ; la dernière
    // ligne du fichier n'en a pas.
    if b < n && end > start && rope.char(end - 1) == '\n' {
        end -= 1;
        if end > start && rope.char(end - 1) == '\r' {
            end -= 1;
        }
    }
    rope.slice(start..end).to_string()
}

/// Les lignes d'un extrait après une modification du fichier faite ailleurs : les anciennes
/// lignes `la..=lb` remplacées, `d` lignes de plus (ou de moins). Avant l'extrait : il glisse ;
/// après : rien ; à cheval : il s'étend aux lignes touchées.
pub fn follow_lines(r: &Range<usize>, la: usize, lb: usize, d: isize, len: usize) -> Range<usize> {
    let shift = |x: usize| (x as isize + d).max(0) as usize;
    let out = if lb < r.start {
        shift(r.start)..shift(r.end)
    } else if la >= r.end {
        r.clone()
    } else {
        let start = r.start.min(la);
        let end = if lb < r.end { shift(r.end) } else { shift(lb) + 1 };
        start..end
    };
    let len = len.max(1);
    let start = out.start.min(len - 1);
    start..out.end.clamp(start + 1, len)
}

/// Décale des occurrences après une modification `range` → `new_len` caractères ; celles qui
/// la touchent disparaissent.
fn shift_marks(marks: &mut Vec<Range<usize>>, range: &Range<usize>, new_len: usize) {
    let d = new_len as isize - range.len() as isize;
    marks.retain_mut(|m| {
        if m.end <= range.start {
            true
        } else if m.start >= range.end {
            *m = (m.start as isize + d) as usize..(m.end as isize + d) as usize;
            true
        } else {
            false
        }
    });
}

pub struct Excerpt {
    pub id: u64,
    pub path: PathBuf,
    /// Les lignes du fichier montrées (0 = la première).
    pub lines: Range<usize>,
    pub doc: Document,
    pub view: EditorView,
    /// Le texte de l'extrait à la dernière projection, et sa version.
    base: Rope,
    synced: u64,
    /// Occurrences à surligner, en caractères dans l'extrait.
    pub marks: Arc<Vec<Range<usize>>>,
    /// Ligne annoncée par l'en-tête (le premier résultat).
    pub anchor: usize,
    /// (version de l'extrait, version du fichier) de la coloration fournie à la vue.
    hl: (u64, u64),
    /// Ses curseurs reçoivent la saisie avec ceux d'autres extraits (voir `cursors`).
    joined: bool,
    /// Change quand l'historique d'annulation repart de zéro.
    epoch: u64,
}

impl Excerpt {
    fn new(id: u64, path: PathBuf, lines: Range<usize>, source: &Document, marks: &[(usize, Range<usize>)], anchor: usize) -> Self {
        let doc = Document::new(&lines_text(&source.rope, &lines), source.language);
        let mut m: Vec<Range<usize>> = marks
            .iter()
            .filter(|(l, _)| lines.contains(l))
            .map(|(l, c)| {
                let line = l - lines.start;
                let len = doc.line_len(line);
                let at = doc.line_start(line);
                at + c.start.min(len)..at + c.end.min(len)
            })
            .filter(|r| !r.is_empty())
            .collect();
        m.sort_by_key(|r| (r.start, r.end));
        m.dedup();
        let anchor = anchor.clamp(lines.start, lines.end.saturating_sub(1));
        Self { id, path, lines, base: doc.rope.clone(), synced: doc.version(), doc, view: EditorView::embedded(), marks: Arc::new(m), anchor, hl: (u64::MAX, u64::MAX), joined: false, epoch: 0 }
    }

    /// Remplace le texte (relu du fichier) : l'historique d'annulation de l'extrait repart de
    /// zéro (ses positions ne vaudraient plus), les curseurs glissent de `shift` caractères.
    fn reset(&mut self, text: &str, shift: isize) {
        for s in &mut self.doc.sels {
            s.anchor = (s.anchor as isize + shift).max(0) as usize;
            s.head = (s.head as isize + shift).max(0) as usize;
        }
        let lang = self.doc.language;
        self.doc.replace_with(Document::new(text, lang));
        self.base = self.doc.rope.clone();
        self.synced = self.doc.version();
        self.hl = (u64::MAX, u64::MAX);
        self.epoch += 1;
        if shift != 0 {
            self.marks = Arc::new(self.marks.iter().map(|m| (m.start as isize + shift).max(0) as usize..(m.end as isize + shift).max(0) as usize).collect());
        }
    }

    /// La ligne du fichier où est le curseur.
    pub fn cursor_line(&self) -> usize {
        self.lines.start + self.doc.line_of(self.doc.primary().head)
    }
}

/// Les extraits et leur lien avec les documents des fichiers.
#[derive(Default)]
pub struct MultiBuffer {
    pub excerpts: Vec<Excerpt>,
    /// Pour chaque fichier, sa version et son texte à la dernière synchronisation.
    known: HashMap<PathBuf, (u64, Rope)>,
    /// Les fichiers modifiés depuis le multibuffer (Ctrl-S les enregistre).
    pub touched: BTreeSet<PathBuf>,
    next_id: u64,
    /// (modifications de tous les documents, sources) au dernier suivi des fichiers (voir
    /// `follow`).
    followed: Option<(u64, u64)>,
    /// Les curseurs réunis de plusieurs extraits.
    shared: cursors::Shared,
}

impl MultiBuffer {
    pub fn new(spans: Vec<Span>, src: &mut dyn Sources) -> Self {
        let mut b = Self::default();
        for s in spans {
            let Some(doc) = src.doc(&s.path) else { continue };
            let len = doc.len_lines().max(1);
            let start = s.lines.start.min(len - 1);
            let lines = start..s.lines.end.clamp(start + 1, len);
            b.known.entry(s.path.clone()).or_insert_with(|| (doc.version(), doc.rope.clone()));
            b.next_id += 1;
            b.excerpts.push(Excerpt::new(b.next_id, s.path, lines, doc, &s.marks, s.anchor));
        }
        b
    }

    /// Les fichiers des extraits, chacun une fois, dans l'ordre. Appelé deux fois par image :
    /// chercher chaque chemin dans la liste déjà faite (des centaines de fichiers pour les
    /// usages d'une méthode courante) coûtait ~2 M d'instructions par appel.
    pub fn paths(&self) -> Vec<PathBuf> {
        let mut seen: std::collections::HashSet<&Path> = std::collections::HashSet::with_capacity(self.excerpts.len());
        let mut out: Vec<PathBuf> = Vec::new();
        for e in &self.excerpts {
            if seen.insert(e.path.as_path()) {
                out.push(e.path.clone());
            }
        }
        out
    }

    /// Les fichiers changés ailleurs d'abord (extraits recalés et relus), puis les extraits
    /// modifiés projetés dans leurs fichiers.
    pub fn sync(&mut self, src: &mut dyn Sources) {
        self.follow(src);
        let dirty: Vec<usize> = (0..self.excerpts.len()).filter(|&i| self.excerpts[i].doc.version() != self.excerpts[i].synced).collect();
        match dirty[..] {
            [] => {}
            [i] => {
                self.project(i, src);
            }
            _ => self.project_many(&dirty, src),
        }
    }

    /// Plusieurs extraits modifiés à la fois (curseurs multiples) : une seule modification par
    /// fichier, donc une seule analyse et une seule étape d'annulation dans son onglet.
    fn project_many(&mut self, dirty: &[usize], src: &mut dyn Sources) {
        let mut by_path: Vec<(PathBuf, Vec<usize>)> = Vec::new();
        let mut index: HashMap<PathBuf, usize> = HashMap::new();
        for &i in dirty {
            let path = &self.excerpts[i].path;
            let k = *index.entry(path.clone()).or_insert_with(|| {
                by_path.push((path.clone(), Vec::new()));
                by_path.len() - 1
            });
            by_path[k].1.push(i);
        }
        for (path, list) in by_path {
            // Un seul extrait, ou un fichier introuvable : le chemin ordinaire.
            if list.len() == 1 || src.doc(&path).is_none() {
                for i in list {
                    self.project(i, src);
                }
                continue;
            }
            let Some(doc) = src.doc(&path) else { continue };
            let mut edits = Vec::new();
            // (ancienne première ligne, lignes de plus) de chaque extrait modifié.
            let mut moves: Vec<(usize, isize)> = Vec::new();
            let mut typing = true;
            for i in list {
                let ex = &mut self.excerpts[i];
                let edit = reload_edit(&ex.base, &ex.doc.rope.to_string());
                let d = ex.doc.len_lines() as isize - ex.base.len_lines() as isize;
                ex.base = ex.doc.rope.clone();
                ex.synced = ex.doc.version();
                let Some((range, text)) = edit else { continue };
                let new_len = text.chars().count();
                typing &= range.is_empty() && new_len <= 2 && !text.contains('\n');
                let mut marks = (*ex.marks).clone();
                shift_marks(&mut marks, &range, new_len);
                ex.marks = Arc::new(marks);
                let at = doc.line_start(ex.lines.start);
                edits.push((at + range.start..at + range.end, text));
                moves.push((ex.lines.start, d));
            }
            if edits.is_empty() {
                continue;
            }
            doc.apply(edits, if typing { EditKind::Typing } else { EditKind::Other });
            self.known.insert(path.clone(), (doc.version(), doc.rope.clone()));
            for o in self.excerpts.iter_mut().filter(|e| e.path == path) {
                let above: isize = moves.iter().filter(|m| m.0 < o.lines.start).map(|m| m.1).sum();
                let own: isize = moves.iter().filter(|m| m.0 == o.lines.start).map(|m| m.1).sum();
                let start = (o.lines.start as isize + above).max(0) as usize;
                let end = (o.lines.end as isize + above + own).max(start as isize + 1) as usize;
                o.lines = start..end;
                o.anchor = (o.anchor as isize + above).max(0) as usize;
            }
            self.touched.insert(path);
        }
    }

    /// Projette dans le fichier ce qui a changé dans l'extrait `i` ; les extraits suivants du
    /// même fichier glissent d'autant de lignes. Vrai si le fichier a changé.
    pub fn project(&mut self, i: usize, src: &mut dyn Sources) -> bool {
        let ex = &mut self.excerpts[i];
        if ex.doc.version() == ex.synced {
            return false;
        }
        let edit = reload_edit(&ex.base, &ex.doc.rope.to_string());
        let old_lines = ex.base.len_lines();
        ex.base = ex.doc.rope.clone();
        ex.synced = ex.doc.version();
        let Some((range, text)) = edit else { return false };
        let new_len = text.chars().count();
        let path = ex.path.clone();
        let Some(doc) = src.doc(&path) else { return false };
        let at = doc.line_start(ex.lines.start);
        let kind = if text.is_empty() {
            EditKind::Deleting
        } else if range.is_empty() && new_len <= 2 && !text.contains('\n') {
            EditKind::Typing
        } else {
            EditKind::Other
        };
        doc.apply(vec![(at + range.start..at + range.end, text)], kind);
        let d = ex.doc.len_lines() as isize - old_lines as isize;
        let old_end = ex.lines.end;
        ex.lines.end = (old_end as isize + d).max(ex.lines.start as isize + 1) as usize;
        let mut marks = (*ex.marks).clone();
        shift_marks(&mut marks, &range, new_len);
        ex.marks = Arc::new(marks);
        self.known.insert(path.clone(), (doc.version(), doc.rope.clone()));
        for (j, o) in self.excerpts.iter_mut().enumerate() {
            if j != i && o.path == path && o.lines.start >= old_end {
                o.lines = (o.lines.start as isize + d) as usize..(o.lines.end as isize + d) as usize;
                o.anchor = (o.anchor as isize + d).max(0) as usize;
            }
        }
        self.touched.insert(path);
        true
    }

    /// Les fichiers changés hors du multibuffer : extraits recalés sur la modification, puis
    /// relus là où leur texte a changé.
    ///
    /// Rien à faire quand aucun document n'a changé depuis le dernier suivi, ni les sources :
    /// chercher chaque fichier dans les onglets coûtait, à chaque image où le multibuffer est
    /// affiché, 0,9 à 1,8 million d'instructions (68 fichiers, une quinzaine d'onglets).
    fn follow(&mut self, src: &mut dyn Sources) {
        let key = (tenet_core::document::edits_generation(), src.stamp());
        if self.followed == Some(key) {
            return;
        }
        self.followed = Some(key);
        let mut changed = false;
        for path in self.paths() {
            let Some(doc) = src.doc(&path) else { continue };
            let (v, rope) = (doc.version(), &doc.rope);
            let old = match self.known.get(&path) {
                Some((kv, r)) if *kv == v && r.len_chars() == rope.len_chars() => continue,
                Some((_, r)) => Some(r.clone()),
                None => None,
            };
            let rope = rope.clone();
            self.known.insert(path.clone(), (v, rope.clone()));
            if let Some(old) = old
                && let Some((r, text)) = reload_edit(&old, &rope.to_string())
            {
                let (la, lb) = (old.char_to_line(r.start), old.char_to_line(r.end));
                let d = text.matches('\n').count() as isize - (lb - la) as isize;
                for ex in self.excerpts.iter_mut().filter(|e| e.path == path) {
                    ex.lines = follow_lines(&ex.lines, la, lb, d, rope.len_lines());
                    if ex.anchor >= ex.lines.end || ex.anchor < ex.lines.start {
                        ex.anchor = ex.lines.start;
                    }
                }
            }
            for ex in self.excerpts.iter_mut().filter(|e| e.path == path) {
                let text = lines_text(&rope, &ex.lines);
                if ex.doc.rope != text.as_str() {
                    ex.reset(&text, 0);
                }
            }
            changed = true;
        }
        if changed {
            self.merge_touching();
        }
    }

    /// Fusionne les extraits voisins d'un même fichier qui se touchent ou se chevauchent.
    fn merge_touching(&mut self) {
        let mut i = 0;
        while i + 1 < self.excerpts.len() {
            let (a, b) = (&self.excerpts[i], &self.excerpts[i + 1]);
            if a.path != b.path || b.lines.start > a.lines.end || b.lines.end < a.lines.start {
                i += 1;
                continue;
            }
            let Some((_, rope)) = self.known.get(&a.path) else {
                i += 1;
                continue;
            };
            let lines = a.lines.start.min(b.lines.start)..a.lines.end.max(b.lines.end);
            let text = lines_text(rope, &lines);
            let off_a = rope.line_to_char(a.lines.start) - rope.line_to_char(lines.start);
            let off_b = rope.line_to_char(b.lines.start) - rope.line_to_char(lines.start);
            let b = self.excerpts.remove(i + 1);
            let a = &mut self.excerpts[i];
            let mut marks: Vec<Range<usize>> = a.marks.iter().map(|m| m.start + off_a..m.end + off_a).chain(b.marks.iter().map(|m| m.start + off_b..m.end + off_b)).collect();
            marks.sort_by_key(|m| (m.start, m.end));
            marks.dedup();
            a.lines = lines;
            a.anchor = a.anchor.min(b.anchor);
            a.reset(&text, off_a as isize);
            a.marks = Arc::new(marks);
            // Les curseurs multiples de l'un et de l'autre.
            if b.joined {
                if !a.joined {
                    a.doc.sels.clear();
                }
                a.joined = true;
                for s in &b.doc.sels {
                    a.doc.sels.push(Selection::new(s.anchor + off_b, s.head + off_b));
                }
                a.doc.primary = tenet_core::selection::normalize(&mut a.doc.sels, 0);
            }
            if self.grouped() {
                let lead = self.lead().unwrap_or(i);
                self.regroup(lead);
            }
        }
    }

    /// Plus de contexte autour de l'extrait `i` : `n` lignes au-dessus (`up`) ou au-dessous.
    pub fn expand(&mut self, i: usize, up: bool, n: usize, src: &mut dyn Sources) {
        self.project(i, src);
        let Some(ex) = self.excerpts.get_mut(i) else { return };
        let Some(doc) = src.doc(&ex.path) else { return };
        let rope = doc.rope.clone();
        let len = rope.len_lines();
        let old = ex.lines.clone();
        ex.lines = if up { old.start.saturating_sub(n)..old.end } else { old.start..(old.end + n).min(len) };
        if ex.lines == old {
            return;
        }
        let shift = rope.line_to_char(old.start) - rope.line_to_char(ex.lines.start);
        let text = lines_text(&rope, &ex.lines);
        ex.reset(&text, shift as isize);
        self.merge_touching();
    }

    /// Le clavier au premier endroit surligné.
    pub fn start_on_mark(&mut self) {
        let i = self.excerpts.iter().position(|e| !e.marks.is_empty()).unwrap_or(0);
        if let Some(e) = self.excerpts.get_mut(i) {
            let at = e.marks.first().map_or(0, |r| r.start);
            e.doc.set_cursor(at, false);
            e.view.focus();
        }
    }

    /// L'extrait qui a le clavier, ou celui du curseur principal si plusieurs le partagent.
    pub fn focused(&self) -> Option<usize> {
        self.lead().or_else(|| self.excerpts.iter().position(|e| e.view.has_focus()))
    }
}

/// D'où vient le multibuffer (icône, titre).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Search,
    Problems,
    Changes,
}

/// Ce que l'onglet demande à l'application.
pub enum Action {
    /// Ouvrir le fichier à (ligne, colonne).
    Open(PathBuf, usize, usize),
    /// Une commande du menu du clic droit (couper, copier, coller…).
    Menu(crate::commands::Cmd),
    /// L'encart (`compact`) : le fermer, ou en faire un onglet.
    Close,
    ToTab,
}

/// Les sources de l'application complétées des documents ouverts en arrière-plan.
struct WithOwn<'a> {
    tabs: &'a mut dyn Sources,
    own: &'a mut HashMap<PathBuf, Document>,
}

impl Sources for WithOwn<'_> {
    fn doc(&mut self, path: &Path) -> Option<&mut Document> {
        if let Some(d) = self.tabs.doc(path) {
            return Some(d);
        }
        if !self.own.contains_key(path) {
            let doc = Document::open(path).ok()?;
            self.own.insert(path.to_path_buf(), doc);
        }
        self.own.get_mut(path)
    }

    fn stamp(&self) -> u64 {
        self.tabs.stamp().wrapping_mul(1_000_003).wrapping_add(self.own.len() as u64)
    }
}

/// L'onglet multibuffer.
pub struct MultiTab {
    pub title: String,
    pub origin: Origin,
    pub buf: MultiBuffer,
    /// Les documents des fichiers qui n'ont pas d'onglet, ouverts en arrière-plan.
    pub own: HashMap<PathBuf, Document>,
    /// Modifications git : le fichier dans HEAD, pour les marques de la gouttière ; et les
    /// blocs modifiés calculés pour une version du fichier.
    pub bases: HashMap<PathBuf, Arc<Vec<String>>>,
    changes: HashMap<PathBuf, (u64, Arc<Vec<LineChange>>)>,
    /// Lignes de contexte ajoutées par les boutons ↑ ↓.
    pub expand_lines: usize,
    /// Un extrait à amener à l'écran (navigation au clavier d'un extrait à l'autre).
    scroll_to: Option<usize>,
    /// Dans un encart de l'éditeur : bandeau mince, avec ses boutons.
    pub compact: bool,
    /// Amener le curseur principal à l'écran.
    pub show_caret: bool,
    /// Endroits écartés (trop de fichiers).
    pub dropped: usize,
}

const HEAD_H: f32 = 30.0;
const SUB_H: f32 = 22.0;
const GAP: f32 = 10.0;
const TOP_H: f32 = 46.0;
const COMPACT_TOP_H: f32 = 30.0;

impl MultiTab {
    pub fn new(title: String, origin: Origin, spans: Vec<Span>, tabs: &mut dyn Sources, own: HashMap<PathBuf, Document>, expand_lines: usize) -> Self {
        let mut own = own;
        let buf = MultiBuffer::new(spans, &mut WithOwn { tabs, own: &mut own });
        // Les documents lus pour rien (fichier sans extrait) ne restent pas.
        let paths = buf.paths();
        own.retain(|p, _| paths.contains(p));
        Self { title, origin, buf, own, bases: HashMap::new(), changes: HashMap::new(), expand_lines: expand_lines.max(1), scroll_to: None, compact: false, show_caret: false, dropped: 0 }
    }

    pub fn sync(&mut self, tabs: &mut dyn Sources) {
        self.buf.sync(&mut WithOwn { tabs, own: &mut self.own });
    }

    pub fn icon(&self) -> Icon {
        Icon::Layers
    }

    /// Un document en arrière-plan à reprendre (le fichier s'ouvre dans un onglet).
    pub fn take_own(&mut self, path: &Path) -> Option<Document> {
        self.own.remove(path)
    }

    pub fn dirty(&self) -> bool {
        self.own.values().any(|d| d.is_dirty())
    }

    fn top_h(&self) -> f32 {
        if self.compact { COMPACT_TOP_H } else { TOP_H }
    }

    /// Le haut de chaque extrait, puis la fin du dernier.
    fn tops(&self, m: &Metrics) -> Vec<f32> {
        let mut tops = Vec::with_capacity(self.buf.excerpts.len() + 1);
        let mut y = 8.0;
        for (i, ex) in self.buf.excerpts.iter().enumerate() {
            tops.push(y);
            let first = i == 0 || self.buf.excerpts[i - 1].path != ex.path;
            y += if first { HEAD_H } else { SUB_H } + Self::code_h(ex, m) + GAP;
        }
        tops.push(y);
        tops
    }

    /// Ce qu'il faut pour tout montrer sans défiler.
    pub fn height(&self, m: &Metrics) -> f32 {
        self.top_h() + self.tops(m).last().copied().unwrap_or(0.0) + 6.0
    }

    /// Hauteur du code d'un extrait.
    fn code_h(ex: &Excerpt, m: &Metrics) -> f32 {
        ex.doc.visible_vrows().max(1) as f32 * m.line_h + 6.0
    }

    /// L'onglet : bandeau, puis les extraits (seuls ceux à l'écran sont dessinés).
    pub fn show(&mut self, ui: &mut Ui, root: &Path, m: &Metrics, opts: &ViewOptions, diags: &dyn Fn(&Path) -> Vec<Diagnostic>, tabs: &mut dyn Sources) -> Vec<Action> {
        let mut actions = Vec::new();
        let mut prof = crate::prof::Frame::new();
        self.sync(tabs);
        let shared_id = ui.scope_id().with("mb-cursors");
        if !opts.blocked && self.buf.keyboard(ui, shared_id) {
            self.sync(tabs);
            self.show_caret = true;
        }
        crate::prof::mark(&mut prof, "multibuffer : suivi des fichiers");
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let painter = ui.painter_at(full);
        painter.rect_filled(full, 0.0, theme::EDITOR_BG);

        // ---- bandeau : titre, nombre d'extraits et de fichiers, fichiers modifiés.
        let top = Rect::from_min_size(full.min, vec2(full.width(), self.top_h()));
        painter.rect_filled(top, 0.0, theme::SOLID);
        painter.hline(top.x_range(), painter.round_to_pixel_center(top.max.y - 0.5), Stroke::new(1.0, theme::BORDER));
        let cy = top.center().y;
        icons::paint(&painter, Icon::Layers, Rect::from_center_size(pos2(top.min.x + 24.0, cy), vec2(16.0, 16.0)), theme::ACCENT_TEXT);
        let files = self.buf.paths().len();
        let mut job = LayoutJob::default();
        job.append(&self.title, 0.0, TextFormat::simple(widgets::semibold(14.0), theme::TEXT));
        job.append(&format!("   {}", tr!("{} extrait(s) dans {} fichier(s)", self.buf.excerpts.len(), files)), 0.0, TextFormat::simple(FontId::proportional(12.0), theme::MUTED));
        if self.dropped > 0 {
            job.append(&format!("  ·  {}", tr!("{} endroit(s) non montré(s)", self.dropped)), 0.0, TextFormat::simple(FontId::proportional(12.0), theme::WARNING));
        }
        let g = painter.layout_job(job);
        painter.galley(pos2(top.min.x + 42.0, cy - g.size().y / 2.0), g, theme::TEXT);
        let unsaved = {
            let mut src = WithOwn { tabs, own: &mut self.own };
            self.buf.touched.iter().filter(|p| src.doc(p).is_some_and(|d| d.is_dirty())).count()
        };
        let (carets, shared) = self.buf.shared_count();
        let hint = if shared > 0 { tr!("{} curseurs dans {} extraits — Échap pour arrêter", carets, shared) } else if unsaved > 0 { tr!("{} fichier(s) modifié(s) — Ctrl-S les enregistre", unsaved) } else { t("Chaque frappe va dans le fichier").to_string() };
        let hint = hint.replace("Ctrl-S", &crate::i18n::shortcut(crate::commands::entry(crate::commands::Cmd::Save).keys()));
        let hg = painter.layout_no_wrap(hint, FontId::proportional(12.0), if shared > 0 { theme::ACCENT_TEXT } else if unsaved > 0 { theme::WARNING } else { theme::FAINT });
        let mut right = top.max.x - 16.0;
        if self.compact {
            let close = Rect::from_center_size(pos2(top.max.x - 20.0, cy), vec2(22.0, 22.0));
            let r = ui.interact(close, ui.scope_id().with("mb-close"), Sense::click()).on_hover_text(crate::i18n::key("Échap"));
            if r.hovered() {
                painter.rect_filled(close, 5.0, theme::RAISE_2);
            }
            widgets::close_cross(&painter, close.center(), 4.5, if r.hovered() { theme::TEXT } else { theme::MUTED });
            if r.clicked() {
                actions.push(Action::Close);
            }
            let tab = close.translate(vec2(-26.0, 0.0));
            if widgets::icon_button(ui, tab, ui.scope_id().with("mb-to-tab"), Icon::Layers, 13.0, false).on_hover_text(t("Ouvrir en multibuffer")).clicked() {
                actions.push(Action::ToTab);
            }
            right = tab.min.x - 8.0;
        }
        // Dans un encart, seulement ce qui est utile : curseurs réunis, fichiers à enregistrer.
        if !self.compact || shared > 0 || unsaved > 0 {
            painter.galley(pos2(right - hg.size().x, cy - hg.size().y / 2.0), hg, theme::TEXT);
        }

        let body = Rect::from_min_max(pos2(full.min.x, top.max.y), full.max);
        if self.buf.excerpts.is_empty() {
            painter.text(body.center(), egui::Align2::CENTER_CENTER, t("Aucun extrait"), FontId::proportional(14.0), theme::FAINT);
            return actions;
        }

        // ---- navigation au clavier d'un extrait à l'autre : ↑ sur la première ligne, ↓ sur
        // la dernière.
        if let Some(i) = self.buf.focused().filter(|_| !self.buf.grouped()) {
            let ex = &self.buf.excerpts[i];
            let line = ex.doc.line_of(ex.doc.primary().head);
            let (_, col) = ex.doc.line_col(ex.doc.primary().head);
            let single = ex.doc.sels.len() == 1 && !ex.view.completion_open();
            let last = ex.doc.len_lines() - 1;
            let n = self.buf.excerpts.len();
            let up = single && line == 0 && i > 0 && ui.input_mut(|inp| inp.consume_key(egui::Modifiers::NONE, Key::ArrowUp));
            let down = !up && single && line == last && i + 1 < n && ui.input_mut(|inp| inp.consume_key(egui::Modifiers::NONE, Key::ArrowDown));
            if up || down {
                let j = if up { i - 1 } else { i + 1 };
                let target = &mut self.buf.excerpts[j];
                let tl = if up { target.doc.len_lines() - 1 } else { 0 };
                let p = target.doc.pos(tl, col);
                target.doc.set_cursor(p, false);
                target.view.focus();
                self.scroll_to = Some(j);
            }
        }

        // ---- les extraits
        let tops = self.tops(m);
        let total = tops[tops.len() - 1] + if self.compact { 0.0 } else { 40.0 };
        let gutter_lines = self.buf.excerpts.iter().map(|e| e.lines.end).max().unwrap_or(1);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body));
        let mut expand: Option<(usize, bool)> = None;
        let scroll_to = self.scroll_to.take();
        let caret = if std::mem::take(&mut self.show_caret) { self.buf.focused() } else { None };
        if caret.is_some() {
            // En largeur, chaque extrait suit son curseur.
            self.buf.excerpts.iter_mut().filter(|e| e.joined).for_each(|e| e.view.reveal());
        }
        let prev = self.buf.focused();
        let mut gained: Option<usize> = None;
        let me = &mut *self;
        egui::ScrollArea::vertical().id_salt("multibuffer").auto_shrink([false, false]).show_viewport(&mut child, |ui, vp| {
            ui.set_min_size(vec2(body.width(), total));
            let origin = ui.min_rect().min;
            let w = body.width() - 16.0;
            if let Some(j) = scroll_to {
                let r = Rect::from_min_max(origin + vec2(0.0, tops[j]), origin + vec2(w, tops[j + 1]));
                ui.scroll_to_rect(r, None);
            }
            if let Some(j) = caret {
                let ex = &me.buf.excerpts[j];
                let first = j == 0 || me.buf.excerpts[j - 1].path != ex.path;
                let row = ex.doc.vrow_of(ex.doc.primary().head).1 + ex.doc.line_to_vrow(ex.doc.line_of(ex.doc.primary().head));
                let y = tops[j] + if first { HEAD_H } else { SUB_H } + 3.0 + row as f32 * m.line_h;
                ui.scroll_to_rect(Rect::from_min_max(origin + vec2(0.0, y - m.line_h * 2.0), origin + vec2(1.0, y + m.line_h * 3.0)), None);
            }
            let start = tops.partition_point(|&t| t < vp.min.y).saturating_sub(1);
            let mut src = WithOwn { tabs, own: &mut me.own };
            for i in start..me.buf.excerpts.len() {
                if tops[i] > vp.max.y {
                    break;
                }
                let first = i == 0 || me.buf.excerpts[i - 1].path != me.buf.excerpts[i].path;
                let head_h = if first { HEAD_H } else { SUB_H };
                let head = Rect::from_min_size(origin + vec2(8.0, tops[i]), vec2(w, head_h));
                // ---- en-tête : fichier (le premier extrait du fichier), ligne, ↑ ↓.
                let ex = &me.buf.excerpts[i];
                let pt = ui.painter();
                let hcy = head.center().y;
                let label_resp = ui.interact(Rect::from_min_max(head.min, pos2(head.max.x - 64.0, head.max.y)), ui.scope_id().with(("mb-head", ex.id)), Sense::click());
                let hot = label_resp.hovered();
                if hot {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let rel = ex.path.strip_prefix(root).unwrap_or(&ex.path);
                let line_label = tr!("ligne {}", ex.anchor + 1);
                if first {
                    let r = head.shrink2(vec2(0.0, 2.0));
                    pt.rect_filled(r, 7.0, if hot { theme::RAISE_2 } else { theme::SOLID });
                    let name = ex.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    icons::paint_color(pt, icons::file_icon(&name), Rect::from_center_size(pos2(r.min.x + 16.0, hcy), vec2(15.0, 15.0)));
                    let mut job = LayoutJob::default();
                    job.append(&name, 0.0, TextFormat::simple(widgets::semibold(13.0), theme::TEXT));
                    if src.doc(&ex.path).is_some_and(|d| d.is_dirty()) {
                        job.append(" ●", 0.0, TextFormat::simple(FontId::proportional(11.0), theme::WARNING));
                    }
                    if let Some(dir) = rel.parent().filter(|d| !d.as_os_str().is_empty()) {
                        job.append(&format!("   {}", dir.display()), 0.0, TextFormat::simple(FontId::proportional(12.0), theme::FAINT));
                    }
                    job.append(&format!("   {line_label}"), 0.0, TextFormat::simple(FontId::proportional(12.0), if hot { theme::ACCENT_TEXT } else { theme::MUTED }));
                    job.wrap = egui::text::TextWrapping { max_width: (r.width() - 110.0).max(40.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                    let g = pt.layout_job(job);
                    pt.galley(pos2(r.min.x + 32.0, hcy - g.size().y / 2.0), g, theme::TEXT);
                } else {
                    // Un autre extrait du même fichier : un filet pointillé et sa ligne.
                    let g = pt.layout_no_wrap(format!("⋯  {line_label}"), FontId::proportional(11.5), if hot { theme::ACCENT_TEXT } else { theme::FAINT });
                    let gx = head.min.x + 10.0;
                    let gw = g.size().x;
                    pt.galley(pos2(gx, hcy - g.size().y / 2.0), g, theme::TEXT);
                    let mut x = gx + gw + 10.0;
                    while x < head.max.x - 70.0 {
                        pt.hline(x..=x + 3.0, pt.round_to_pixel_center(hcy), Stroke::new(1.0, theme::BORDER));
                        x += 7.0;
                    }
                }
                if label_resp.clicked() {
                    actions.push(Action::Open(ex.path.clone(), ex.anchor, 0));
                }
                for (k, (icon, up, tip)) in [(Icon::ChevronUpBold, true, t("Plus de contexte au-dessus")), (Icon::ChevronDownBold, false, t("Plus de contexte au-dessous"))].into_iter().enumerate() {
                    let r = Rect::from_center_size(pos2(head.max.x - 46.0 + 26.0 * k as f32, hcy), vec2(22.0, 20.0));
                    let disabled = if up { ex.lines.start == 0 } else { src.doc(&ex.path).is_some_and(|d| ex.lines.end >= d.len_lines()) };
                    if disabled {
                        continue;
                    }
                    if widgets::icon_button(ui, r, ui.scope_id().with(("mb-expand", ex.id, up)), icon, 12.0, false).on_hover_text(tip).clicked() {
                        expand = Some((i, up));
                    }
                }

                // ---- le code : la vue de l'éditeur sur le petit document de l'extrait.
                // Les hauteurs (`tops`) sont relatives au contenu défilé : `origin` les place à l'écran.
                crate::prof::mark(&mut prof, "multibuffer : en-têtes");
                let code = Rect::from_min_max(pos2(head.min.x, head.max.y), pos2(head.max.x, origin.y + tops[i + 1] - GAP));
                let ex = &mut me.buf.excerpts[i];
                let path = ex.path.clone();
                let Some(source) = src.doc(&path) else { continue };
                let key = (ex.doc.version(), source.version());
                if ex.hl != key {
                    let spans = source.highlight_lines(ex.lines.clone());
                    ex.view.set_highlights(ex.doc.version(), spans.into_iter().enumerate().collect());
                    ex.hl = key;
                }
                crate::prof::mark(&mut prof, "multibuffer : coloration");
                let lines = ex.lines.clone();
                let shown: Vec<Diagnostic> = diags(&path)
                    .into_iter()
                    .filter(|d| d.line >= lines.start && d.line < lines.end)
                    .map(|mut d| {
                        d.line -= lines.start;
                        d.end_line = d.end_line.max(lines.start + d.line).saturating_sub(lines.start).min(lines.len() - 1);
                        d
                    })
                    .collect();
                let git: Vec<LineChange> = match me.bases.contains_key(&path) {
                    true => {
                        let source = src.doc(&path).expect("document du fichier");
                        // (emprunt séparé : `git_changes` lit `bases` et met à jour le cache)
                        let snapshot = (source.version(), source.rope.clone());
                        let changes = {
                            let base = me.bases.get(&path).cloned().unwrap_or_default();
                            match me.changes.get(&path) {
                                Some((v, c)) if *v == snapshot.0 => c.clone(),
                                _ => {
                                    let cur: Vec<String> = snapshot.1.lines().map(|l| l.to_string().trim_end_matches(['\n', '\r']).to_string()).collect();
                                    let c = Arc::new(tenet_core::diff::line_changes(&base, &cur));
                                    me.changes.insert(path.clone(), (snapshot.0, c.clone()));
                                    c
                                }
                            }
                        };
                        changes
                            .iter()
                            .filter(|c| c.lines.start < lines.end && (c.lines.end > lines.start || (c.lines.is_empty() && c.lines.start >= lines.start)))
                            .map(|c| LineChange { kind: c.kind, lines: c.lines.start.max(lines.start) - lines.start..c.lines.end.clamp(lines.start, lines.end) - lines.start, old: c.old.clone() })
                            .collect()
                    }
                    false => Vec::new(),
                };
                let ex = &mut me.buf.excerpts[i];
                ex.view.line_offset = lines.start;
                ex.view.gutter_lines = gutter_lines;
                if !Arc::ptr_eq(&ex.view.find_matches, &ex.marks) {
                    ex.view.find_matches = ex.marks.clone();
                }
                let o = ViewOptions {
                    diagnostics: &shown,
                    git_changes: &git,
                    separators: false,
                    rainbow_brackets: false,
                    current_member: false,
                    semantic_marks: false,
                    sql_marker: false,
                    bookmarks: &[],
                    numbered: &[],
                    run_lines: &[],
                    tests: &[],
                    revert_lines: &[],
                    blame: None,
                    param_names: None,
                    hints_epoch: 0,
                    usage_count: None,
                    inherit: &[],
                    debuggable: false,
                    breakpoints: &[],
                    exec_line: None,
                    inline_values: &[],
                    ..*opts
                };
                crate::prof::mark(&mut prof, "multibuffer : problèmes et git");
                pt_frame(ui, code);
                let before = ex.doc.primary().head;
                let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(code.shrink2(vec2(1.0, 3.0))).id_salt(("mb-code", ex.id)));
                ex.view.show(&mut cui, &mut ex.doc, m, &o);
                crate::prof::mark(&mut prof, "multibuffer : éditeur");
                if ex.view.has_focus() {
                    gained = Some(i);
                }
                if ex.view.has_focus() && ex.doc.primary().head != before {
                    let c = ex.view.caret_screen;
                    ui.scroll_to_rect(Rect::from_min_max(c - vec2(0.0, m.line_h * 2.0), c + vec2(1.0, m.line_h)), None);
                }
                if let Some(cmd) = ex.view.menu_request.take() {
                    actions.push(Action::Menu(cmd));
                }
                if let Some(pos) = ex.view.goto_request.take() {
                    let (l, c) = ex.doc.line_col(pos);
                    actions.push(Action::Open(path.clone(), ex.lines.start + l, c));
                }
                // Ce que l'éditeur demande à l'application pour un fichier entier n'a pas de sens
                // ici (positions de l'extrait) : ignoré.
                ex.view.git_click = None;
                ex.view.diag_click = None;
                ex.view.usages_click = None;
                ex.view.inherit_click = None;
                ex.view.hover_request = None;
                ex.view.lsp_wanted = None;
                ex.view.smart_wanted = None;
                me.buf.project(i, &mut src);
                crate::prof::mark(&mut prof, "multibuffer : projection");
            }
        });
        // ---- un clic dans un extrait : Alt ajoute un curseur aux autres, sinon ils s'arrêtent.
        if let Some(i) = gained {
            let (pressed, alt) = ui.input(|inp| (inp.pointer.any_pressed(), inp.modifiers.alt));
            if pressed && alt && (self.buf.grouped() || prev.is_some_and(|p| p != i)) {
                self.buf.join(i, prev);
            } else if pressed && self.buf.grouped() {
                self.buf.dissolve(Some(i));
            }
            if !self.buf.grouped() {
                for (j, ex) in self.buf.excerpts.iter_mut().enumerate() {
                    if j != i && ex.view.has_focus() {
                        ex.view.blur();
                    }
                }
            }
        }
        if self.buf.grouped() && !opts.blocked && (gained.is_some() || ui.memory(|mem| mem.focused().is_none_or(|f| f == shared_id || self.buf.excerpts.iter().any(|e| e.view.focus_id == Some(f))))) {
            cursors::hold_focus(ui, top, shared_id);
        }
        if let Some((i, up)) = expand {
            let n = self.expand_lines;
            self.buf.expand(i, up, n, &mut WithOwn { tabs, own: &mut self.own });
        }
        if let Some(p) = prof {
            p.finish("  multibuffer");
        }
        actions
    }
}

/// Le cadre du code d'un extrait : un filet discret.
fn pt_frame(ui: &Ui, r: Rect) {
    ui.painter().rect_stroke(r, 6.0, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenet_core::Language;

    /// Des documents en mémoire, comme les onglets de l'application.
    struct Mem(HashMap<PathBuf, Document>);

    impl Sources for Mem {
        fn doc(&mut self, path: &Path) -> Option<&mut Document> {
            self.0.get_mut(path)
        }
    }

    fn mem(files: &[(&str, &str)]) -> Mem {
        Mem(files.iter().map(|(p, t)| (PathBuf::from(p), Document::new(t, Language::Plain))).collect())
    }

    fn numbered(n: usize) -> String {
        (0..n).map(|i| format!("l{i}")).collect::<Vec<_>>().join("\n")
    }

    fn loc(p: &str, line: usize) -> Loc {
        Loc { path: PathBuf::from(p), lines: line..line + 1, marks: vec![(line, 0..2)] }
    }

    fn type_in(b: &mut MultiBuffer, i: usize, line: usize, col: usize, text: &str) {
        let d = &mut b.excerpts[i].doc;
        let p = d.pos(line, col);
        d.set_cursor(p, false);
        d.type_text(text);
    }

    #[test]
    fn close_places_merge_far_ones_stay_apart() {
        let locs = vec![loc("a", 10), loc("b", 3), loc("a", 13), loc("a", 40), loc("a", 0)];
        let spans = group(&locs, 2, 2, &mut |_| Some(100));
        let got: Vec<(&str, Range<usize>)> = spans.iter().map(|s| (s.path.to_str().unwrap(), s.lines.clone())).collect();
        // a : 0 (0..3), 10 et 13 (8..16, fusionnés), 40 (38..43) ; puis b, dans l'ordre d'apparition.
        assert_eq!(got, vec![("a", 0..3), ("a", 8..16), ("a", 38..43), ("b", 1..6)]);
        assert_eq!(spans[1].marks.len(), 2);
        assert_eq!(spans[1].anchor, 10);
        // Séparés de 3 lignes (au-delà de l'écart permis) : deux extraits.
        let spans = group(&[loc("a", 10), loc("a", 18)], 2, 2, &mut |_| Some(100));
        assert_eq!(spans.len(), 2);
        // Bornés au fichier ; un fichier illisible est écarté.
        let spans = group(&[loc("a", 99), loc("x", 1)], 3, 0, &mut |p| (p == Path::new("a")).then_some(100));
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].lines, 96..100);
    }

    #[test]
    fn an_edit_goes_to_the_right_file_and_line() {
        let mut src = mem(&[("a", &numbered(50)), ("b", &numbered(10))]);
        let spans = group(&[loc("a", 5), loc("a", 30), loc("b", 2)], 1, 0, &mut |p| src.doc(p).map(|d| d.len_lines()));
        let mut b = MultiBuffer::new(spans, &mut src);
        assert_eq!(b.excerpts.iter().map(|e| e.lines.clone()).collect::<Vec<_>>(), vec![4..7, 29..32, 1..4]);
        assert_eq!(b.excerpts[1].doc.rope.to_string(), "l29\nl30\nl31");
        // Dans le deuxième extrait de a, ligne 30 : « X » au début.
        type_in(&mut b, 1, 1, 0, "X");
        b.sync(&mut src);
        assert_eq!(src.doc(Path::new("a")).unwrap().line_text(30), "Xl30");
        // Dans b, ligne 2.
        type_in(&mut b, 2, 1, 2, "!");
        b.sync(&mut src);
        assert_eq!(src.doc(Path::new("b")).unwrap().line_text(2), "l2!");
        assert_eq!(src.doc(Path::new("a")).unwrap().line_text(2), "l2");
        assert!(b.touched.contains(Path::new("a")) && b.touched.contains(Path::new("b")));
    }

    #[test]
    fn an_excerpt_above_that_grows_shifts_the_ones_below() {
        let mut src = mem(&[("a", &numbered(50))]);
        let spans = group(&[loc("a", 5), loc("a", 30)], 1, 0, &mut |_| Some(50));
        let mut b = MultiBuffer::new(spans, &mut src);
        // Deux lignes de plus dans le premier extrait.
        type_in(&mut b, 0, 1, 2, "\nnew1\nnew2");
        b.sync(&mut src);
        assert_eq!(b.excerpts[0].lines, 4..9);
        assert_eq!(b.excerpts[1].lines, 31..34);
        // Une frappe dans le second va bien à l'ancienne ligne 30, devenue 32.
        type_in(&mut b, 1, 1, 0, "Y");
        b.sync(&mut src);
        let a = src.doc(Path::new("a")).unwrap();
        assert_eq!(a.line_text(32), "Yl30");
        assert_eq!(a.line_text(6), "new1");
        // Une ligne de moins (jointure) : le second remonte.
        type_in(&mut b, 0, 0, 0, "");
        let d = &mut b.excerpts[0].doc;
        let p = d.line_end(0);
        d.set_cursor(p, false);
        d.delete(false);
        b.sync(&mut src);
        assert_eq!(b.excerpts[1].lines, 30..33);
        assert_eq!(src.doc(Path::new("a")).unwrap().line_text(31), "Yl30");
        // Annuler dans l'extrait annule dans le fichier.
        b.excerpts[0].doc.undo();
        b.sync(&mut src);
        assert_eq!(src.doc(Path::new("a")).unwrap().line_text(4), "l4");
        assert_eq!(b.excerpts[1].lines, 31..34);
    }

    #[test]
    fn a_change_elsewhere_moves_and_rereads_the_excerpts() {
        let mut src = mem(&[("a", &numbered(50))]);
        let spans = group(&[loc("a", 20)], 1, 0, &mut |_| Some(50));
        let mut b = MultiBuffer::new(spans, &mut src);
        // Trois lignes insérées en haut du fichier (dans son onglet) : l'extrait descend.
        let a = src.doc(Path::new("a")).unwrap();
        a.apply(vec![(0..0, "x\ny\nz\n".into())], EditKind::Other);
        b.sync(&mut src);
        assert_eq!(b.excerpts[0].lines, 22..25);
        assert_eq!(b.excerpts[0].doc.rope.to_string(), "l19\nl20\nl21");
        // Une modification dans l'extrait, faite dans l'onglet : relue.
        let a = src.doc(Path::new("a")).unwrap();
        let p = a.line_start(23);
        a.apply(vec![(p..p, "Z".into())], EditKind::Other);
        b.sync(&mut src);
        assert_eq!(b.excerpts[0].doc.line_text(1), "Zl20");
        // Et la frappe suivante dans l'extrait va au bon endroit.
        type_in(&mut b, 0, 2, 3, "?");
        b.sync(&mut src);
        assert_eq!(src.doc(Path::new("a")).unwrap().line_text(24), "l21?");
    }

    #[test]
    fn more_context_and_merging() {
        let mut src = mem(&[("a", &numbered(50))]);
        let spans = group(&[loc("a", 10), loc("a", 20)], 1, 0, &mut |_| Some(50));
        let mut b = MultiBuffer::new(spans, &mut src);
        let d = &mut b.excerpts[0].doc;
        let p = d.pos(1, 1);
        d.set_cursor(p, false);
        b.expand(0, true, 3, &mut src);
        assert_eq!(b.excerpts[0].lines, 6..12);
        // Le curseur reste sur la même ligne du fichier.
        assert_eq!(b.excerpts[0].cursor_line(), 10);
        assert_eq!(b.excerpts[0].marks[0], {
            let d = &b.excerpts[0].doc;
            d.pos(4, 0)..d.pos(4, 2)
        });
        // Vers le bas jusqu'au second : fusionnés.
        b.expand(0, false, 8, &mut src);
        assert_eq!(b.excerpts.len(), 1);
        assert_eq!(b.excerpts[0].lines, 6..22);
        assert_eq!(b.excerpts[0].marks.len(), 2);
        assert_eq!(b.excerpts[0].doc.line_text(0), "l6");
        // Bornes du fichier.
        b.expand(0, false, 100, &mut src);
        assert_eq!(b.excerpts[0].lines.end, 50);
    }

    #[test]
    fn excerpt_text_has_no_trailing_newline() {
        let r = Rope::from_str("a\r\nb\r\nc\n");
        assert_eq!(lines_text(&r, &(0..2)), "a\r\nb");
        assert_eq!(lines_text(&r, &(2..3)), "c");
        assert_eq!(lines_text(&r, &(2..4)), "c\n");
        assert_eq!(follow_lines(&(10..13), 2, 2, 3, 100), 13..16);
        assert_eq!(follow_lines(&(10..13), 20, 21, 3, 100), 10..13);
        assert_eq!(follow_lines(&(10..13), 9, 10, -1, 100), 9..12);
    }
}
