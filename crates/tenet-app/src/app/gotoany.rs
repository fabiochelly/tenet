//! « Aller à n'importe quoi » dans la palette (Ctrl-P), comme Sublime Text : `fichier@symbole`,
//! `fichier:120[:5]`, `fichier#mot`, et pour le fichier courant `@symbole`, `#mot`, `:120`.
//! `>` force les commandes ; le reste cherche commandes, onglets et projets, comme avant.
//!
//! La ligne choisie dans la liste est montrée tout de suite dans l'éditeur (le fichier ouvert
//! au besoin) ; Échap revient où l'on était, Entrée y reste.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use egui::Color32;
use tenet_core::outline::ItemKind;
use tenet_core::{Document, Language, Selection};

use super::{App, Overlay, PickRow, Tab};
use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::search::{self, Job};

/// Où aller dans le fichier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `@nom` : une méthode, une fonction, une classe.
    Symbol(String),
    /// `:ligne:colonne`, comptées à partir de 1 ; vides pendant la frappe.
    Line(Option<usize>, Option<usize>),
    /// `#mot` : ses occurrences.
    Word(String),
}

/// Ce que demande le texte de la palette.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Parsed {
    /// Commandes, onglets, projets (`>` en tête : les commandes, sans rien d'autre).
    Palette(String),
    /// Aller à : dans un fichier cherché en flou (sinon le fichier courant).
    Goto { file: Option<String>, target: Option<Target> },
}

/// `120`, `120:5`, `120:`, vide.
fn line_spec(s: &str) -> Option<(Option<usize>, Option<usize>)> {
    let (l, c) = s.split_once(':').unwrap_or((s, ""));
    let num = |x: &str| -> Option<Option<usize>> {
        if x.is_empty() {
            Some(None)
        } else if x.bytes().all(|b| b.is_ascii_digit()) {
            x.parse().ok().map(Some)
        } else {
            None
        }
    };
    let line = num(l)?;
    let col = num(c)?;
    (line.is_some() || col.is_none()).then_some((line, col))
}

fn target(sigil: char, rest: &str) -> Option<Target> {
    match sigil {
        '@' => Some(Target::Symbol(rest.trim().to_string())),
        '#' => Some(Target::Word(rest.to_string())),
        _ => line_spec(rest.trim()).map(|(l, c)| Target::Line(l, c)),
    }
}

/// Analyse le texte de la palette.
pub fn parse(q: &str) -> Parsed {
    let q = q.trim_start();
    if let Some(rest) = q.strip_prefix('>') {
        return Parsed::Palette(rest.trim().to_string());
    }
    if let Some(c) = q.chars().next()
        && matches!(c, '@' | '#' | ':')
    {
        return match target(c, &q[1..]) {
            Some(t) => Parsed::Goto { file: None, target: Some(t) },
            None => Parsed::Palette(q.trim().to_string()),
        };
    }
    // `fichier@…`, `fichier#…`, `fichier:120` : le nom du fichier sans espace (une commande
    // en a presque toujours).
    if let Some(i) = q.find(['@', '#', ':']) {
        let file = &q[..i];
        let sigil = q[i..].chars().next().unwrap_or(' ');
        if !file.is_empty()
            && !file.contains(char::is_whitespace)
            && let Some(t) = target(sigil, &q[i + 1..])
        {
            return Parsed::Goto { file: Some(file.to_string()), target: Some(t) };
        }
    }
    Parsed::Palette(q.trim().to_string())
}

/// Une destination : fichier (aucun : le fichier courant), ligne et colonne (à partir de 0), et
/// longueur à sélectionner (le mot trouvé).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Jump {
    pub path: Option<PathBuf>,
    pub line: usize,
    pub col: usize,
    pub len: usize,
}

/// Une ligne de la liste.
#[derive(Clone, Debug)]
pub struct Row {
    pub main: String,
    pub detail: String,
    pub right: String,
    pub icon: Icon,
    pub indent: usize,
    pub jump: Jump,
}

/// Les symboles d'un fichier (sorte, nom, ligne, profondeur), filtrés en flou.
pub fn symbol_rows(items: &[(ItemKind, String, usize, usize)], q: &str, path: Option<&Path>) -> Vec<Row> {
    let q = q.trim();
    let mut scored: Vec<(i64, usize)> = items.iter().enumerate().filter_map(|(i, it)| search::fuzzy_score(&it.1, q).map(|s| (s, i))).collect();
    if !q.is_empty() {
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    }
    scored
        .into_iter()
        .map(|(_, i)| {
            let (kind, name, line, depth) = &items[i];
            Row {
                main: name.clone(),
                detail: String::new(),
                right: format!("{}", line + 1),
                icon: item_icon(*kind),
                indent: if q.is_empty() { *depth } else { 0 },
                jump: Jump { path: path.map(Path::to_path_buf), line: *line, col: 0, len: 0 },
            }
        })
        .collect()
}

fn item_icon(kind: ItemKind) -> Icon {
    match kind {
        ItemKind::Class => Icon::IjClass,
        ItemKind::Method => Icon::IjMethod,
        ItemKind::Function => Icon::IjFunction,
        ItemKind::Selector => Icon::IjCss,
        ItemKind::AtRule => Icon::IjModule,
    }
}

/// Les occurrences d'un mot (sans la casse) : au plus 500.
pub fn word_rows(doc: &Document, word: &str, path: Option<&Path>) -> Vec<Row> {
    if word.is_empty() {
        return Vec::new();
    }
    let Ok(re) = regex::RegexBuilder::new(&regex::escape(word)).case_insensitive(true).build() else { return Vec::new() };
    doc.find_all(&re, 500)
        .into_iter()
        .map(|r| {
            let (line, col) = doc.line_col(r.start);
            let text: String = doc.line_text(line).trim().chars().take(200).collect();
            Row { main: text, detail: String::new(), right: format!("{}:{}", line + 1, col + 1), icon: Icon::IjFind, indent: 0, jump: Jump { path: path.map(Path::to_path_buf), line, col, len: r.len() } }
        })
        .collect()
}

/// La ligne demandée (bornée au fichier), en une ligne de liste.
pub fn line_row(doc: &Document, line: Option<usize>, col: Option<usize>, path: Option<&Path>) -> Vec<Row> {
    let Some(line) = line else { return Vec::new() };
    let last = doc.len_lines().saturating_sub(1);
    let l = line.saturating_sub(1).min(last);
    let c = col.unwrap_or(1).saturating_sub(1).min(doc.line_len(l));
    let text: String = doc.line_text(l).trim().chars().take(200).collect();
    let main = match col {
        Some(c) => tr!("Ligne {}, colonne {}", l + 1, c),
        None => tr!("Ligne {}", l + 1),
    };
    vec![Row { main, detail: text, right: String::new(), icon: Icon::GotoLine, indent: 0, jump: Jump { path: path.map(Path::to_path_buf), line: l, col: c, len: 0 } }]
}

/// Où l'on était avant l'aperçu.
pub struct Origin {
    path: Option<PathBuf>,
    active: usize,
    sels: Option<(Vec<Selection>, usize, f32)>,
}

/// L'état de la palette pour « aller à ».
#[derive(Default)]
pub struct State {
    /// Fichiers du projet, listés au premier `fichier@`.
    files: Option<Job<String>>,
    /// Requête de fichier, fichiers déjà notés, meilleurs (note, chemin relatif).
    rank: (String, usize, Vec<(i64, String)>),
    /// Fichiers lus pour leurs symboles et leurs mots (pas ouverts).
    docs: HashMap<PathBuf, Document>,
    /// Clé des lignes calculées, et ces lignes, et le titre (fichier visé).
    key: String,
    rows: Vec<Row>,
    title: String,
    /// La destination montrée dans l'éditeur.
    shown: Option<Jump>,
    origin: Option<Origin>,
    /// L'onglet ouvert pour l'aperçu (refermé si on n'y reste pas).
    preview_tab: Option<PathBuf>,
    /// La palette (hors « aller à ») : l'empreinte de sa requête et de ses lignes (onglets,
    /// projets, langue), et le classement qui en découle (rangs : commandes, onglets, projets).
    pub(super) palette: (Option<u64>, Vec<usize>),
}

impl State {
    /// L'aperçu a déplacé l'éditeur.
    pub fn moved(&self) -> bool {
        self.origin.is_some()
    }
}

/// Un fichier à lire pour ses symboles : pas trop gros, du texte.
fn load(path: &Path) -> Option<Document> {
    if std::fs::metadata(path).ok()?.len() > 8 << 20 {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let mut d = Document::new(&text, Language::from_path(path));
    d.path = Some(path.to_path_buf());
    Some(d)
}

fn outline_items(doc: &mut Document) -> Vec<(ItemKind, String, usize, usize)> {
    doc.outline_sync().iter().map(|i| (i.kind, i.name.clone(), i.line, i.depth)).collect()
}

/// Ce que l'action de la palette demande à l'application.
pub enum Ask {
    Preview(Jump),
    Go(Jump),
}

impl App {
    /// Une image de la palette en « aller à » : la liste, l'aperçu de la ligne choisie, Entrée.
    pub(super) fn goto_palette(&mut self, ctx: &egui::Context, file: Option<String>, target: Option<Target>) {
        let Overlay::Palette { mut query, mut selected, mut goto } = std::mem::replace(&mut self.overlay, Overlay::None) else { return };
        self.goto_rows(ctx, file.as_deref(), target.as_ref(), &mut goto);
        let rows = Self::goto_pick_rows(&goto);
        let title = Self::goto_title(&goto).to_string();
        let hint = match (&file, &target) {
            (_, Some(Target::Symbol(_))) => t("Méthode, fonction, classe…"),
            (_, Some(Target::Word(_))) => t("Mot à chercher dans le fichier…"),
            (Some(_), _) => t("Fichier…"),
            (None, _) => t("Ligne[:colonne]"),
        };
        let before = query.clone();
        let chosen = Self::picker(ctx, &title, hint, &mut query, &rows, &mut selected, help(), 760.0);
        if let Some((i, _)) = chosen
            && let Some(j) = goto.rows.get(i).map(|r| r.jump.clone())
        {
            self.goto_apply(ctx, &mut goto, Ask::Go(j));
            return;
        }
        // La ligne choisie se montre dans l'éditeur (pas pendant la frappe : la liste va changer).
        if before == query
            && let Some(j) = Self::goto_wanted(&goto, selected)
        {
            self.goto_apply(ctx, &mut goto, Ask::Preview(j));
        }
        self.overlay = Overlay::Palette { query, selected, goto };
    }

    /// La palette en mode « aller à » : les lignes, l'aperçu, le choix.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn goto_rows(&mut self, ctx: &egui::Context, file: Option<&str>, target: Option<&Target>, st: &mut State) {
        let root = self.root.clone();
        // Le fichier visé : le meilleur de la recherche floue, sinon le fichier courant.
        let current: Option<PathBuf> = match self.tabs.get(self.active) {
            Some(Tab::Editor(e)) => e.doc.path.clone(),
            _ => None,
        };
        let mut files_shown: Vec<String> = Vec::new();
        let mut more = false;
        if let Some(fq) = file {
            let job = st.files.get_or_insert_with(|| search::list_files(ctx, &root, &self.settings, &self.excluded));
            let s = job.shared.lock().unwrap_or_else(|e| e.into_inner());
            if st.rank.0 != fq || st.rank.1 != s.items.len() {
                const PER_FRAME: usize = 16_000;
                let from = if st.rank.0 == fq { st.rank.1.min(s.items.len()) } else { 0 };
                let to = (from + PER_FRAME).min(s.items.len());
                let recent: Vec<String> = self.recent_files.iter().take(20).filter_map(|p| p.strip_prefix(&root).ok()).map(|p| p.to_string_lossy().into_owned()).collect();
                let mut scored: Vec<(i64, String)> = if from == 0 { Vec::new() } else { std::mem::take(&mut st.rank.2) };
                // Les 50 meilleurs nouveaux seulement, notés par leur rang (score décroissant,
                // puis ordre d'arrivée : celui du tri stable de tous), puis copiés : trier et
                // copier les milliers de chemins retenus d'une première lettre coûtait des
                // dizaines de ms par image.
                let mut fresh: Vec<(i64, usize)> = s.items[from..to]
                    .iter()
                    .enumerate()
                    .filter_map(|(k, p)| {
                        let sc = search::fuzzy_score(p, fq)?;
                        let bonus = recent.iter().position(|r| r == p).map_or(0, |k| 600 - 30 * k as i64);
                        Some((sc + bonus, k))
                    })
                    .collect();
                let order = |a: &(i64, usize), b: &(i64, usize)| b.0.cmp(&a.0).then(a.1.cmp(&b.1));
                if fresh.len() > 50 {
                    fresh.select_nth_unstable_by(49, order);
                    fresh.truncate(50);
                }
                fresh.sort_unstable_by(order);
                scored.extend(fresh.into_iter().map(|(sc, k)| (sc, s.items[from + k].clone())));
                scored.sort_by(|a, b| b.0.cmp(&a.0));
                scored.truncate(50);
                st.rank = (fq.to_string(), to, scored);
                more = to < s.items.len() || !s.done;
            }
            files_shown = st.rank.2.iter().map(|(_, p)| p.clone()).collect();
        }
        if more {
            ctx.request_repaint();
        }
        let best: Option<PathBuf> = match file {
            Some(_) => files_shown.first().map(|p| root.join(p)),
            None => current.clone(),
        };
        let version = match self.tabs.get(self.active) {
            Some(Tab::Editor(e)) => e.doc.version(),
            _ => 0,
        };
        let key = format!("{file:?}\u{1}{target:?}\u{1}{}\u{1}{best:?}\u{1}{version}\u{1}{}", files_shown.len(), self.active);
        if st.key == key {
            return;
        }
        st.key = key;
        st.title = best.as_ref().map(|p| p.strip_prefix(&root).unwrap_or(p).display().to_string()).unwrap_or_default();
        // `fichier:120` (ou `fichier` seul pendant la frappe) : un fichier par ligne.
        if file.is_some() && matches!(target, None | Some(Target::Line(..))) {
            let (line, col) = match target {
                Some(Target::Line(l, c)) => (l.unwrap_or(1).saturating_sub(1), c.unwrap_or(1).saturating_sub(1)),
                _ => (0, 0),
            };
            st.rows = files_shown
                .iter()
                .map(|p| {
                    let (dir, name) = p.rsplit_once('/').unwrap_or(("", p));
                    let right = match target {
                        Some(Target::Line(Some(l), _)) => format!(":{l}"),
                        _ => String::new(),
                    };
                    Row { main: name.to_string(), detail: dir.to_string(), right, icon: icons::file_icon(name), indent: 0, jump: Jump { path: Some(root.join(p)), line, col, len: 0 } }
                })
                .collect();
            return;
        }
        let Some(path) = best else {
            st.rows = Vec::new();
            return;
        };
        // Le document visé : l'onglet s'il est ouvert, sinon le fichier lu.
        let open = self.tabs.iter_mut().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()) => Some(&mut e.doc),
            _ => None,
        });
        let doc: &mut Document = match open {
            Some(d) => d,
            None => {
                if !st.docs.contains_key(&path) {
                    if st.docs.len() > 8 {
                        st.docs.clear();
                    }
                    match load(&path) {
                        Some(d) => {
                            st.docs.insert(path.clone(), d);
                        }
                        None => {
                            st.rows = Vec::new();
                            return;
                        }
                    }
                }
                let Some(d) = st.docs.get_mut(&path) else { return };
                d
            }
        };
        let p = Some(path.as_path());
        st.rows = match target {
            Some(Target::Symbol(q)) => symbol_rows(&outline_items(doc), q, p),
            Some(Target::Word(w)) => word_rows(doc, w, p),
            Some(Target::Line(l, c)) => line_row(doc, *l, *c, p),
            None => Vec::new(),
        };
    }

    /// Les lignes de la liste, pour le sélecteur.
    pub(super) fn goto_pick_rows(st: &State) -> Vec<PickRow> {
        st.rows
            .iter()
            .map(|r| PickRow {
                main: r.main.clone(),
                detail: r.detail.clone(),
                right: r.right.clone(),
                indent: r.indent,
                icon: Some((r.icon, if r.icon.colored() { Color32::WHITE } else { crate::theme::ACCENT_TEXT })),
                ..Default::default()
            })
            .collect()
    }

    pub(super) fn goto_title(st: &State) -> &str {
        &st.title
    }

    /// La destination de la ligne choisie, si elle n'est pas déjà montrée.
    pub(super) fn goto_wanted(st: &State, selected: usize) -> Option<Jump> {
        let j = st.rows.get(selected)?.jump.clone();
        (st.shown.as_ref() != Some(&j)).then_some(j)
    }

    /// Montre une destination (aperçu) ou y va (Entrée).
    pub(super) fn goto_apply(&mut self, ctx: &egui::Context, st: &mut State, ask: Ask) {
        match ask {
            Ask::Preview(j) => {
                self.goto_jump(ctx, st, &j);
                st.shown = Some(j);
            }
            Ask::Go(j) => {
                self.goto_jump(ctx, st, &j);
                st.preview_tab = None;
                st.origin = None;
                if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
                    t.view.focus();
                }
            }
        }
    }

    fn goto_jump(&mut self, ctx: &egui::Context, st: &mut State, j: &Jump) {
        if st.origin.is_none() {
            let sels = match self.tabs.get(self.active) {
                Some(Tab::Editor(e)) => Some((e.doc.sels.clone(), e.doc.primary, e.view.scroll_y())),
                _ => None,
            };
            let path = match self.tabs.get(self.active) {
                Some(Tab::Editor(e)) => e.doc.path.clone(),
                _ => None,
            };
            st.origin = Some(Origin { path, active: self.active, sels });
        }
        if let Some(target) = &j.path {
            let here = matches!(self.tabs.get(self.active), Some(Tab::Editor(e)) if e.doc.path.as_deref() == Some(target.as_path()));
            if !here {
                // L'onglet de l'aperçu précédent se referme (s'il n'a pas été modifié).
                if let Some(prev) = st.preview_tab.take()
                    && prev != *target
                {
                    self.goto_close_preview(ctx, &prev);
                }
                match self.tabs.iter().position(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_deref() == Some(target.as_path()))) {
                    Some(i) => self.active = i,
                    None => {
                        let quiet = std::mem::replace(&mut self.quiet_open, true);
                        self.open(ctx, target, None);
                        self.quiet_open = quiet;
                        if matches!(self.tabs.get(self.active), Some(Tab::Editor(e)) if e.doc.path.as_deref() == Some(target.as_path())) {
                            st.preview_tab = Some(target.clone());
                        }
                    }
                }
            }
        }
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
            let line = j.line.min(t.doc.len_lines().saturating_sub(1));
            let at = t.doc.pos(line, j.col.min(t.doc.line_len(line)));
            let end = (at + j.len).min(t.doc.rope.len_chars());
            t.doc.sels = vec![Selection::new(at, end)];
            t.doc.primary = 0;
            t.doc.reveal_cursors();
            t.view.reveal();
        }
    }

    fn goto_close_preview(&mut self, ctx: &egui::Context, path: &Path) {
        if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_deref() == Some(path) && !e.doc.is_dirty())) {
            let active_path = match self.tabs.get(self.active) {
                Some(Tab::Editor(e)) => e.doc.path.clone(),
                _ => None,
            };
            self.close(ctx, i);
            if let Some(p) = active_path
                && let Some(k) = self.tabs.iter().position(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_ref() == Some(&p)))
            {
                self.active = k;
            }
        }
    }

    /// Échap : retour où l'on était (onglet, curseurs, défilement), l'onglet d'aperçu refermé.
    pub(super) fn goto_restore(&mut self, ctx: &egui::Context, st: &mut State) {
        st.shown = None;
        let Some(o) = st.origin.take() else { return };
        if let Some(prev) = st.preview_tab.take() {
            self.goto_close_preview(ctx, &prev);
        }
        let back = match &o.path {
            Some(p) => self.tabs.iter().position(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_ref() == Some(p))),
            None => (o.active < self.tabs.len()).then_some(o.active),
        };
        if let Some(i) = back {
            self.active = i;
        }
        if let (Some((sels, primary, y)), Some(Tab::Editor(t))) = (o.sels, self.tabs.get_mut(self.active)) {
            let n = t.doc.rope.len_chars();
            t.doc.sels = sels.into_iter().map(|s| Selection::new(s.anchor.min(n), s.head.min(n))).collect();
            t.doc.primary = primary.min(t.doc.sels.len().saturating_sub(1));
            t.view.restore_scroll(y);
            t.view.focus();
        }
    }
}

/// L'aide de la palette.
pub fn help() -> &'static str {
    t("@ symbole · # mot · : ligne · fichier@symbole · fichier:ligne · > commandes")
}

#[cfg(test)]
mod tests {
    use super::super::bench::Harness;
    use super::*;
    use crate::commands::Cmd;
    use egui::{Key, Modifiers};
    use std::time::Duration;

    fn head(h: &mut Harness) -> (Option<PathBuf>, usize, usize) {
        let t = h.app.editor().expect("un éditeur");
        let (l, c) = t.doc.line_col(t.doc.primary().head);
        (t.doc.path.clone(), l, c)
    }

    fn palette(h: &mut Harness, q: &str) {
        h.cmd(Cmd::Palette);
        h.text(q);
        for _ in 0..4 {
            h.frame(Vec::new());
        }
    }

    /// `fichier@symbole` montre le symbole dans l'éditeur (le fichier ouvert pour l'aperçu),
    /// Échap revient au fichier et à la ligne d'avant, l'onglet d'aperçu refermé ; `:3` puis
    /// Entrée y reste ; `#mot` sélectionne le mot ; Emmet se déploie avec Tab.
    #[test]
    fn goto_anything_previews_and_escape_returns() {
        let dir = std::env::temp_dir().join(format!("tenet-goto-any-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("main.php");
        let b = dir.join("users.php");
        std::fs::write(&a, "<?php\n$a = 1;\n$b = 2;\n$c = 3;\necho $a;\n").unwrap();
        std::fs::write(&b, "<?php\nclass Users\n{\n    public function load()\n    {\n    }\n\n    public function save()\n    {\n    }\n}\n").unwrap();
        let mut h = Harness::new(&dir, Some(&a));
        h.open(&a);
        h.settle(Duration::from_secs(5));
        let tabs = h.app.tabs.len();
        assert_eq!(head(&mut h).1, 0);

        palette(&mut h, "users@sav");
        // La liste des fichiers du projet vient d'une tâche de fond : l'attendre.
        for _ in 0..500 {
            if matches!(&h.app.overlay, Overlay::Palette { goto, .. } if !goto.rows.is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            h.frame(Vec::new());
        }
        for _ in 0..4 {
            h.frame(Vec::new());
        }
        assert!(matches!(&h.app.overlay, Overlay::Palette { goto, .. } if goto.rows.first().is_some_and(|r| r.main == "save")), "pas de symbole « save »");
        let (p, line, _) = head(&mut h);
        assert_eq!((p.as_deref(), line), (Some(b.as_path()), 7), "l'aperçu ne montre pas save()");
        assert_eq!(h.app.tabs.len(), tabs + 1);
        h.key(Key::Escape, Modifiers::NONE);
        assert!(matches!(h.app.overlay, Overlay::None));
        assert_eq!(head(&mut h), (Some(a.clone()), 0, 0), "Échap ne revient pas");
        assert_eq!(h.app.tabs.len(), tabs, "l'onglet d'aperçu est resté");

        palette(&mut h, ":4:3");
        assert_eq!(head(&mut h), (Some(a.clone()), 3, 2));
        h.key(Key::Enter, Modifiers::NONE);
        assert!(matches!(h.app.overlay, Overlay::None));
        assert_eq!(head(&mut h), (Some(a.clone()), 3, 2), "Entrée n'y reste pas");

        palette(&mut h, "#echo");
        h.key(Key::Enter, Modifiers::NONE);
        let t = h.app.editor().unwrap();
        let s = t.doc.primary();
        assert_eq!(t.doc.rope.slice(s.start()..s.end()).to_string(), "echo");

        // `>` : les commandes, comme avant.
        palette(&mut h, ">sav");
        assert!(matches!(&h.app.overlay, Overlay::Palette { goto, .. } if goto.rows.is_empty()));
        h.key(Key::Escape, Modifiers::NONE);

        // Emmet : Tab déploie, Tab passe au champ suivant.
        let html = dir.join("page.html");
        std::fs::write(&html, "<body>\n</body>\n").unwrap();
        h.open(&html);
        h.settle(Duration::from_secs(2));
        let t = h.app.editor().unwrap();
        let at = t.doc.line_end(0);
        t.doc.set_cursor(at, false);
        h.text("ul>li.item$*2>a");
        h.key(Key::Tab, Modifiers::NONE);
        let t = h.app.editor().unwrap();
        assert_eq!(t.doc.rope.to_string(), "<body>ul>li.item$*2>a\n</body>\n".replace("ul>li.item$*2>a", "<ul>\n\t<li class=\"item1\"><a href=\"\"></a></li>\n\t<li class=\"item2\"><a href=\"\"></a></li>\n</ul>").replace('\t', &tenet_core::generate::indent_unit("")));
        let first = t.doc.primary().head;
        h.key(Key::Tab, Modifiers::NONE);
        assert!(h.app.editor().unwrap().doc.primary().head > first, "Tab ne passe pas au champ suivant");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn goto(file: Option<&str>, target: Option<Target>) -> Parsed {
        Parsed::Goto { file: file.map(str::to_string), target }
    }

    #[test]
    fn queries() {
        assert_eq!(parse("save"), Parsed::Palette("save".into()));
        assert_eq!(parse("> save"), Parsed::Palette("save".into()));
        assert_eq!(parse("Git : pousser"), Parsed::Palette("Git : pousser".into()));
        assert_eq!(parse("@run"), goto(None, Some(Target::Symbol("run".into()))));
        assert_eq!(parse("@"), goto(None, Some(Target::Symbol(String::new()))));
        assert_eq!(parse("#todo"), goto(None, Some(Target::Word("todo".into()))));
        assert_eq!(parse(":120"), goto(None, Some(Target::Line(Some(120), None))));
        assert_eq!(parse(":120:5"), goto(None, Some(Target::Line(Some(120), Some(5)))));
        assert_eq!(parse(":"), goto(None, Some(Target::Line(None, None))));
        assert_eq!(parse(":abc"), Parsed::Palette(":abc".into()));
        assert_eq!(parse("app.rs@open"), goto(Some("app.rs"), Some(Target::Symbol("open".into()))));
        assert_eq!(parse("app@"), goto(Some("app"), Some(Target::Symbol(String::new()))));
        assert_eq!(parse("app.rs:120"), goto(Some("app.rs"), Some(Target::Line(Some(120), None))));
        assert_eq!(parse("app.rs:120:5"), goto(Some("app.rs"), Some(Target::Line(Some(120), Some(5)))));
        assert_eq!(parse("app.rs:"), goto(Some("app.rs"), Some(Target::Line(None, None))));
        assert_eq!(parse("edit#fn main"), goto(Some("edit"), Some(Target::Word("fn main".into()))));
        assert_eq!(parse("app.rs:x"), Parsed::Palette("app.rs:x".into()));
    }

    #[test]
    fn rows() {
        let mut doc = Document::new("<?php\nclass User {\n    public function save() {}\n    public function load() {}\n}\nfunction helper() {}\n", Language::Php);
        let items = outline_items(&mut doc);
        let all = symbol_rows(&items, "", None);
        assert_eq!(all.iter().map(|r| r.main.as_str()).collect::<Vec<_>>(), ["User", "save", "load", "helper"]);
        assert!(all[1].indent > all[0].indent);
        let l = symbol_rows(&items, "lo", None);
        assert_eq!(l[0].main, "load");
        assert_eq!(l[0].jump.line, 3);
        let w = word_rows(&doc, "FUNCTION", None);
        assert_eq!(w.len(), 3);
        assert_eq!((w[0].jump.line, w[0].jump.col, w[0].jump.len), (2, 11, 8));
        let r = line_row(&doc, Some(3), Some(5), None);
        assert_eq!((r[0].jump.line, r[0].jump.col), (2, 4));
        // Au-delà de la fin : la dernière ligne.
        assert_eq!(line_row(&doc, Some(999), None, None)[0].jump.line, doc.len_lines() - 1);
        assert!(line_row(&doc, None, None, None).is_empty());
    }

    /// Le texte sélectionné pré-remplit Ctrl-N, Ctrl-Maj-N, Ctrl-F et Ctrl-Maj-F ; une
    /// sélection sur plusieurs lignes, non.
    #[test]
    fn selection_fills_the_first_field() {
        let dir = std::env::temp_dir().join(format!("tenet-sel-fill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.php");
        std::fs::write(&file, "<?php\nfunction load_clients() {}\nload_clients();\n").unwrap();
        let mut h = Harness::new(&dir, Some(&file));
        let select = |h: &mut Harness, from: usize, to: usize| {
            let Some(Tab::Editor(t)) = h.app.tabs.get_mut(h.app.active) else { panic!("pas d'éditeur") };
            t.doc.set_cursor(from, false);
            t.doc.set_cursor(to, true);
        };
        let at = "<?php\nfunction ".len();
        select(&mut h, at, at + "load_clients".len());
        h.cmd(Cmd::GotoFile);
        assert!(matches!(&h.app.overlay, Overlay::Files { query, .. } if query == "load_clients"));
        h.app.overlay = Overlay::None;
        h.cmd(Cmd::GotoSymbol);
        assert!(matches!(&h.app.overlay, Overlay::Symbols { query, .. } if query == "load_clients"));
        h.app.overlay = Overlay::None;
        h.cmd(Cmd::Find);
        assert_eq!(h.app.find.query, "load_clients");
        select(&mut h, 0, at + 3);
        h.cmd(Cmd::GotoSymbol);
        assert!(matches!(&h.app.overlay, Overlay::Symbols { query, .. } if query.is_empty()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ctrl-N : les 200 premiers symboles, lettre après lettre (requête prolongée, raccourcie,
    /// changée), sont ceux d'un classement complet de tous les symboles (tri stable).
    #[test]
    fn symbol_picker_same_as_full_ranking() {
        let dir = std::env::temp_dir().join(format!("tenet-ctrl-n-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let words = ["get", "set", "load", "Client", "user", "Name", "php", "cache", "List", "id", "Été"];
        for f in 0..30 {
            let mut src = String::from("<?php\n");
            for k in 0..80 {
                let n = f * 80 + k;
                let name = format!("{}{}{}{}", words[n % 11], words[(n / 11) % 11], if n % 3 == 0 { "_" } else { "" }, words[(n / 121) % 11]);
                src.push_str(&format!("function {name}{}() {{}}\n", n % 7));
            }
            std::fs::write(dir.join(format!("f{f}.php")), src).unwrap();
        }
        let first = dir.join("f0.php");
        let mut h = Harness::new(&dir, Some(&first));
        for _ in 0..600 {
            if h.app.indexer.current().is_some_and(|i| i.symbols.len() >= 2400) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            h.frame(Vec::new());
        }
        let index = h.app.indexer.current().expect("index");
        assert!(index.symbols.len() >= 2400);
        let root = h.app.root.clone();
        let reference = |h: &Harness, q: &str| -> Vec<usize> {
            let q = q.trim();
            if q.is_empty() {
                return Vec::new();
            }
            let recent: Vec<&Path> = h.app.recent_files.iter().take(20).filter_map(|p| p.strip_prefix(&root).ok()).collect();
            let mut v: Vec<(i64, usize)> = index
                .symbols
                .iter()
                .enumerate()
                .filter_map(|(i, s)| Some((search::symbol_score(&s.name, q)? + recent.iter().position(|p| *p == s.path.as_path()).map_or(0, |k| 600 - 30 * k as i64), i)))
                .collect();
            v.sort_by(|a, b| b.0.cmp(&a.0));
            v.into_iter().take(200).map(|(_, i)| i).collect()
        };
        h.cmd(Cmd::GotoSymbol);
        let mut typed = String::new();
        let steps: &[&str] = &["g", "e", "t", "u", "BACK", "BACK", "c", "BACK", "BACK", "BACK", "l", "c", "BACK", "o", "a", "d", "BACK", "BACK", "BACK", "BACK", "É", "t", "BACK", "BACK", " ", "n", "a"];
        for step in steps {
            if *step == "BACK" {
                h.key(Key::Backspace, Modifiers::NONE);
                typed.pop();
            } else {
                h.text(step);
                typed.push_str(step);
            }
            h.frame(Vec::new());
            let got = match &h.app.overlay {
                Overlay::Symbols { query, cache, .. } => {
                    assert_eq!(query, &typed);
                    cache.1.clone()
                }
                _ => panic!("Ctrl-N fermé"),
            };
            assert_eq!(got, reference(&h, &typed), "« {typed} »");
            if typed == "g" {
                assert_eq!(got.len(), 200, "des centaines de symboles à classer");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
