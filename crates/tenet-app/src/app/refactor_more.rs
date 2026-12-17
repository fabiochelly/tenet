//! Suppression sûre (Alt-Suppr), intégrer une méthode, monter / descendre des membres,
//! extraire une interface : les fenêtres, la recherche des usages en arrière-plan (celle
//! d'Alt-F7), l'aperçu des changements fichier par fichier et leur application (annulable
//! par Ctrl-Z dans les onglets ouverts, historique local pour les autres). La logique est
//! dans `tenet_core::refactor::{safedelete, inline, members}`.

use super::refactor::{centered, name_field, write_file};
use super::*;
use tenet_core::hierarchy::{Family, Rel};
use tenet_core::intentions::Intention;
use tenet_core::refactor as rf;
use tenet_core::usages::{MemberFilter, Want};
use rf::inline::InlineSource;
use rf::members::{self as mem, ClassInfo};
use rf::safedelete::{DeleteKind, DeleteTarget};

/// Un fichier que la refactorisation change.
#[derive(Clone, Debug)]
pub(super) struct Change {
    pub path: PathBuf,
    /// Le texte d'origine (vide pour un fichier créé).
    pub original: String,
    /// La version de l'onglet ouvert au moment du calcul.
    pub version: Option<u64>,
    /// Le nouveau texte ; None : le fichier part à la corbeille.
    pub new: Option<String>,
    pub create: bool,
}

/// Ce qu'une refactorisation va faire : les fichiers, ce qu'il faut savoir, le message final.
#[derive(Clone, Debug, Default)]
pub(super) struct Plan {
    pub title: String,
    pub changes: Vec<Change>,
    pub warnings: Vec<String>,
    pub done: String,
}

/// Une ligne de l'aperçu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Line {
    Context,
    Removed,
    Added,
    Gap,
}

pub(super) struct FileView {
    label: String,
    tag: &'static str,
    lines: Vec<(Line, String)>,
}

/// Après un calcul en arrière-plan.
pub(super) enum Next {
    /// Encore utilisé : les usages, et la suppression si on y tient.
    Usages(String, Vec<Hit>, Box<Plan>),
    Plan(Box<Plan>),
    Fail(String),
}

type Slot = Arc<Mutex<Option<Next>>>;

pub(super) struct InlineDialog {
    source: InlineSource,
    decl_path: PathBuf,
    /// L'appel sous le curseur : (fichier, octet du nom).
    here: Option<(PathBuf, usize)>,
    all: bool,
    delete: bool,
}

pub(super) struct MembersDialog {
    up: bool,
    path: PathBuf,
    text: String,
    version: Option<u64>,
    info: ClassInfo,
    /// Les classes cibles : (fichier, texte, version, classe).
    targets: Vec<(PathBuf, String, Option<u64>, ClassInfo)>,
    checked: Vec<bool>,
}

pub(super) struct InterfaceDialog {
    path: PathBuf,
    text: String,
    version: Option<u64>,
    info: ClassInfo,
    candidates: Vec<usize>,
    checked: Vec<bool>,
    name: String,
    abstract_class: bool,
    target: String,
    /// Le chemin suit le nom tant qu'on ne l'a pas changé.
    auto_target: bool,
    composer: Option<String>,
    fresh: bool,
}

pub(super) enum Dialog {
    Busy { label: String, slot: Slot },
    Usages { title: String, hits: Vec<Hit>, plan: Box<Plan> },
    Preview { plan: Box<Plan>, files: Vec<FileView> },
    Inline(Box<InlineDialog>),
    Members(Box<MembersDialog>),
    Interface(Box<InterfaceDialog>),
}

pub(super) enum Done {
    Close,
    Next(Next),
    Preview(Box<Plan>),
    Apply(Box<Plan>),
    Open(PathBuf, usize),
    Inline(Box<InlineDialog>),
    Members(Box<MembersDialog>),
    Interface(Box<InterfaceDialog>),
}

/// Le texte d'un avertissement du cœur, traduit.
fn warning_text(w: &mem::Warning) -> String {
    let args: Vec<&dyn std::fmt::Display> = w.args.iter().map(|a| a as &dyn std::fmt::Display).collect();
    crate::i18n::fill(t(w.key), &args)
}

/// Les lignes de l'aperçu d'un fichier : les blocs changés, une ligne de contexte autour.
fn file_view(root: &Path, c: &Change) -> FileView {
    let label = c.path.strip_prefix(root).unwrap_or(&c.path).display().to_string();
    let Some(new) = &c.new else {
        return FileView { label, tag: "supprimé", lines: Vec::new() };
    };
    let old: Vec<&str> = if c.create { Vec::new() } else { c.original.split('\n').collect() };
    let cur: Vec<&str> = new.split('\n').collect();
    let mut lines = Vec::new();
    let changes = tenet_core::diff::line_changes(&old, &cur);
    let mut shown_until = 0usize;
    for ch in changes.iter().take(60) {
        let from = ch.old.start.saturating_sub(1);
        if from > shown_until || shown_until == 0 && from > 0 {
            if !lines.is_empty() {
                lines.push((Line::Gap, String::new()));
            }
        }
        for l in from.max(shown_until)..ch.old.start {
            lines.push((Line::Context, old[l].to_string()));
        }
        for l in ch.old.clone() {
            lines.push((Line::Removed, old[l].to_string()));
        }
        for l in ch.lines.clone() {
            lines.push((Line::Added, cur[l].to_string()));
        }
        let after = ch.old.end;
        if after < old.len() {
            lines.push((Line::Context, old[after].to_string()));
        }
        shown_until = after + 1;
    }
    FileView { label, tag: if c.create { "nouveau" } else { "" }, lines }
}

fn byte_of(text: &str, line: usize, col: usize) -> Option<usize> {
    let start = if line == 0 { 0 } else { text.match_indices('\n').nth(line - 1)?.0 + 1 };
    let rest = &text[start..];
    Some(start + rest.char_indices().nth(col).map_or(rest.len(), |(i, _)| i))
}

impl App {
    /// Le texte d'un fichier : celui de son onglet s'il est ouvert (et sa version), sinon le disque.
    fn file_text(&self, path: &Path) -> Option<(String, Option<u64>)> {
        let open = self.tabs.iter().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path) => Some((e.doc.rope.to_string(), Some(e.doc.version()))),
            _ => None,
        });
        open.or_else(|| std::fs::read_to_string(path).ok().map(|t| (t, None)))
    }

    /// Les onglets modifiés (chemins relatifs) : la recherche des usages lit leur texte.
    fn dirty_texts(&self) -> HashMap<PathBuf, String> {
        self.tabs
            .iter()
            .filter_map(|t| match t {
                Tab::Editor(e) if e.doc.is_dirty() => Some((e.doc.path.as_ref()?.strip_prefix(&self.root).ok()?.to_path_buf(), e.doc.rope.to_string())),
                _ => None,
            })
            .collect()
    }

    /// Lance un calcul en arrière-plan ; sa suite ouvre la fenêtre des usages ou l'aperçu.
    fn more_busy(&mut self, ctx: &egui::Context, label: String, job: impl FnOnce() -> Next + Send + 'static) {
        let slot: Slot = Default::default();
        let (out, ctx2) = (slot.clone(), ctx.clone());
        std::thread::spawn(move || {
            crate::platform::background_thread();
            let next = job();
            *out.lock().unwrap() = Some(next);
            ctx2.request_repaint();
        });
        self.overlay = Overlay::Refactor(Box::new(super::refactor::Dialog::More(Dialog::Busy { label, slot })));
    }

    fn more_open(&mut self, d: Dialog) {
        self.overlay = Overlay::Refactor(Box::new(super::refactor::Dialog::More(d)));
    }

    /// L'aperçu d'un plan (ou son application directe, réglage `refactor_preview` à false).
    fn more_preview(&mut self, ctx: &egui::Context, plan: Plan) {
        if plan.changes.is_empty() {
            return self.refuse(ctx, if plan.warnings.is_empty() { t("Rien à changer").to_string() } else { plan.warnings.join("\n") });
        }
        if !self.settings.refactor_preview {
            return self.apply_plan(ctx, plan);
        }
        let files = plan.changes.iter().map(|c| file_view(&self.root, c)).collect();
        self.more_open(Dialog::Preview { plan: Box::new(plan), files });
    }

    /// La suite d'une fenêtre.
    pub(super) fn more_done(&mut self, ctx: &egui::Context, done: Done) {
        match done {
            Done::Open(path, line) => self.open(ctx, &path, Some((line, 0))),
            Done::Close => {
                if let Some(t) = self.editor() {
                    t.view.focus();
                }
            }
            Done::Next(Next::Fail(why)) => self.refuse(ctx, why),
            Done::Next(Next::Plan(p)) | Done::Preview(p) => self.more_preview(ctx, *p),
            Done::Next(Next::Usages(title, hits, plan)) => self.more_open(Dialog::Usages { title, hits, plan }),
            Done::Apply(p) => self.apply_plan(ctx, *p),
            Done::Inline(d) => self.run_inline(ctx, *d),
            Done::Members(d) => match members_plan(&d) {
                Ok(p) => self.more_preview(ctx, p),
                Err(e) => self.refuse(ctx, t(e).into()),
            },
            Done::Interface(d) => match self.interface_plan(&d) {
                Ok(p) => self.more_preview(ctx, p),
                Err(e) => self.refuse(ctx, e),
            },
        }
    }

    /// Applique un plan : dans les onglets ouverts (Ctrl-Z), sinon sur le disque.
    pub(super) fn apply_plan(&mut self, ctx: &egui::Context, plan: Plan) {
        let mut stale = Vec::new();
        let mut trash = Vec::new();
        for c in &plan.changes {
            let rel = c.path.strip_prefix(&self.root).unwrap_or(&c.path).display().to_string();
            let Some(new) = &c.new else {
                trash.push(c.path.clone());
                continue;
            };
            if c.create {
                let ok = !c.path.exists() && c.path.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&c.path, new).is_ok();
                if ok {
                    self.indexer.update_file(&self.root, &c.path);
                } else {
                    stale.push(rel);
                }
                continue;
            }
            let Some(edit) = mem::minimal_edit(&c.original, new) else { continue };
            let it = Intention { title: "Refactoriser", edits: vec![edit], caret: None };
            let tab = self.tabs.iter_mut().find_map(|t| match t {
                Tab::Editor(e) if e.doc.path.as_deref() == Some(&c.path) => Some(e),
                _ => None,
            });
            let ok = match tab {
                Some(e) => {
                    let same = c.version == Some(e.doc.version()) || e.doc.rope == c.original.as_str();
                    if same {
                        e.doc.apply_intention(&it);
                    }
                    same
                }
                None => {
                    let same = std::fs::read_to_string(&c.path).is_ok_and(|t| t == c.original);
                    let ok = same && write_file(&c.path, new);
                    if ok {
                        crate::history::record(&c.path, c.original.clone());
                        self.indexer.update_file(&self.root, &c.path);
                    }
                    ok
                }
            };
            if !ok {
                stale.push(rel);
            }
        }
        if !trash.is_empty() {
            self.delete_files(ctx, trash);
        }
        let mut msg = plan.done.clone();
        if !stale.is_empty() {
            msg.push_str(&tr!(" ; fichiers modifiés entre-temps, non changés : {}", stale.join(", ")));
        }
        self.message = Some((msg, !stale.is_empty()));
        if let Some(t) = self.editor() {
            t.view.focus();
        }
    }

    // ------------------------------------------------------------------ suppression sûre

    /// Alt-Suppr : la déclaration sous le curseur (ou le fichier), ses usages, puis l'aperçu.
    pub(super) fn start_safe_delete(&mut self, ctx: &egui::Context, lang: Language, tree: &rf::Tree, src: &str, pos: usize) {
        let Some(path) = self.editor().and_then(|t| t.doc.path.clone()) else {
            return self.refuse(ctx, t("Enregistrez d'abord le fichier").into());
        };
        let Some(index) = self.indexer.current() else {
            return self.refuse(ctx, t("Indexation en cours…").into());
        };
        let version = self.editor().map(|t| t.doc.version());
        let family = Family::of(lang);
        let rel = path.strip_prefix(&self.root).unwrap_or(&path).to_path_buf();
        let (cache, root, dirty) = (self.ref_cache.clone(), self.root.clone(), self.dirty_texts());
        let target = rf::safedelete::delete_target(lang, tree.root_node(), src.as_bytes(), pos);
        let Some(family) = family else {
            return self.refuse(ctx, t("Refactorisations : PHP, JavaScript, TypeScript et Python").into());
        };
        let src = src.to_string();
        match target {
            None => self.safe_delete_file(ctx, family, path, src, version),
            Some(tg) if tg.kind == DeleteKind::Parameter => self.safe_delete_parameter(ctx, lang, path, src, version, tg),
            Some(tg) => {
                let h = index.hierarchy.clone();
                let want = match tg.kind {
                    DeleteKind::Class => Want::Class { name: tg.name.clone() },
                    DeleteKind::Function => Want::Function { name: tg.name.clone() },
                    _ => {
                        let class = tg.class.clone();
                        let id = class.as_deref().and_then(|c| h.find_one(family, c, Some(&rel)));
                        let decl = if tg.kind == DeleteKind::Method { id.and_then(|id| h.resolve_method(id, &tg.name)) } else { None };
                        Want::Member { name: tg.name.clone(), decl, class }
                    }
                };
                let filter = match &want {
                    Want::Member { name, decl, class } => Some(MemberFilter::new(&h, family, name, *decl, class.as_deref())),
                    _ => None,
                };
                let what = format!("{} « {} »", t(tg.kind.label()), if tg.kind == DeleteKind::Property { format!("${}", tg.name) } else { tg.name.clone() });
                let label = tr!("Recherche des usages de {}…", what);
                self.more_busy(ctx, label, move || {
                    let target = crate::usagesearch::Target { want, family, filter };
                    let hits: Vec<Hit> = crate::usagesearch::search(index, cache, root.clone(), target, dirty, &[], &std::sync::atomic::AtomicBool::new(false)).into_iter().filter(|h| !(h.path == rel && tg.lines.contains(&h.line))).collect();
                    let full = root.join(&rel);
                    let change = if tg.whole_file { Change { path: full, original: src, version, new: None, create: false } } else { Change { path: full, new: Some(rf::apply(&src, &tg.edits)), original: src, version, create: false } };
                    let plan = Plan { title: tr!("Supprimer {}", what), changes: vec![change], warnings: Vec::new(), done: tr!("Supprimé : {}", what) };
                    if hits.is_empty() { Next::Plan(Box::new(plan)) } else { Next::Usages(tr!("Encore utilisé : {} ({} usage(s))", what, hits.len()), hits, Box::new(plan)) }
                });
            }
        }
    }

    /// Suppression sûre d'un fichier depuis l'explorateur : ouvert, puis comme Alt-Suppr hors
    /// de toute déclaration.
    pub(super) fn safe_delete_path(&mut self, ctx: &egui::Context, path: &Path) {
        self.open(ctx, path, None);
        let Some(family) = Family::of(Language::from_path(path)) else { return };
        let Some((text, version)) = self.file_text(path) else { return };
        let version = version.or_else(|| self.editor().map(|t| t.doc.version()));
        self.safe_delete_file(ctx, family, path.to_path_buf(), text, version);
    }

    /// Le fichier entier : les usages de ses classes et fonctions de premier niveau.
    fn safe_delete_file(&mut self, ctx: &egui::Context, family: Family, path: PathBuf, src: String, version: Option<u64>) {
        let Some(index) = self.indexer.current() else {
            return self.refuse(ctx, t("Indexation en cours…").into());
        };
        let rel = path.strip_prefix(&self.root).unwrap_or(&path).to_path_buf();
        let (cache, root, dirty) = (self.ref_cache.clone(), self.root.clone(), self.dirty_texts());
        let names: Vec<(SymbolKind, String)> = index.files.get(&rel).map(|f| f.symbols.iter().filter(|s| s.container.is_none() && matches!(s.kind, SymbolKind::Class | SymbolKind::Function)).map(|s| (s.kind, s.name.clone())).collect()).unwrap_or_default();
        let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let label = tr!("Recherche des usages de « {} »…", file);
        self.more_busy(ctx, label, move || {
            let mut hits = Vec::new();
            for (kind, name) in names {
                let want = if kind == SymbolKind::Class { Want::Class { name } } else { Want::Function { name } };
                let target = crate::usagesearch::Target { want, family, filter: None };
                hits.extend(crate::usagesearch::search(index.clone(), cache.clone(), root.clone(), target, dirty.clone(), &[], &std::sync::atomic::AtomicBool::new(false)).into_iter().filter(|h| h.path != rel));
            }
            let plan = Plan { title: tr!("Supprimer le fichier « {} »", file), changes: vec![Change { path: root.join(&rel), original: src, version, new: None, create: false }], warnings: Vec::new(), done: tr!("Fichier « {} » mis à la corbeille", file) };
            if hits.is_empty() { Next::Plan(Box::new(plan)) } else { Next::Usages(tr!("« {} » est encore utilisé : {} usage(s)", file, hits.len()), hits, Box::new(plan)) }
        });
    }

    /// Un paramètre : ses usages dans le corps ; les appels du projet perdent l'argument.
    fn safe_delete_parameter(&mut self, ctx: &egui::Context, lang: Language, path: PathBuf, src: String, version: Option<u64>, t: DeleteTarget) {
        let Some(index) = self.indexer.current() else {
            return self.refuse(ctx, crate::i18n::t("Indexation en cours…").into());
        };
        let root = self.root.clone();
        let mut files: Vec<PathBuf> = index.files.keys().map(|p| root.join(p)).filter(|p| Family::of(Language::from_path(p)) == Family::of(lang)).collect();
        if !files.contains(&path) {
            files.push(path.clone());
        }
        let open: HashMap<PathBuf, (String, u64)> = self
            .tabs
            .iter()
            .filter_map(|tab| match tab {
                Tab::Editor(e) => e.doc.path.clone().filter(|p| files.contains(p) && *p != path).map(|p| (p, (e.doc.rope.to_string(), e.doc.version()))),
                _ => None,
            })
            .collect();
        let rel = path.strip_prefix(&root).unwrap_or(&path).to_path_buf();
        let line_of = |b: usize| src[..b.min(src.len())].matches('\n').count();
        let local: Vec<Hit> = t
            .local_uses
            .iter()
            .map(|r| {
                let line = line_of(r.start);
                let ls = src[..r.start].rfind('\n').map_or(0, |i| i + 1);
                let le = src[r.start..].find('\n').map_or(src.len(), |i| r.start + i);
                let col = src[ls..r.start].chars().count();
                Hit { path: rel.clone(), line, col, text: src[ls..le].to_string(), ranges: vec![(col, col + src[r.clone()].chars().count())], repl: Vec::new(), group: Some("Lectures") }
            })
            .collect();
        let what = format!("{} « {} »", crate::i18n::t(t.kind.label()), t.name);
        let label = tr!("Recherche des appels de « {} » dans le projet…", t.class.clone().unwrap_or_default());
        self.more_busy(ctx, label, move || {
            let needle = t.signature.as_ref().map_or(String::new(), |s| s.name.to_ascii_lowercase());
            let mut changes = Vec::new();
            let (mut calls, mut skipped) = (0, 0);
            for p in files {
                let (text, v) = if p == path {
                    (src.clone(), version)
                } else {
                    match open.get(&p) {
                        Some((x, v)) => (x.clone(), Some(*v)),
                        None => match std::fs::read_to_string(&p) {
                            Ok(x) => (x, None),
                            Err(_) => continue,
                        },
                    }
                };
                if p != path && !text.to_ascii_lowercase().contains(&needle) {
                    continue;
                }
                let l = Language::from_path(&p);
                let Some(tree) = rf::parse(l, &text) else { continue };
                let (mut edits, n, s) = rf::safedelete::drop_argument_calls(l, tree.root_node(), text.as_bytes(), &t);
                calls += n;
                skipped += s;
                if p == path {
                    edits.retain(|(r, _)| !t.edits.iter().any(|(d, _)| d.start < r.end && r.start < d.end));
                    edits.extend(t.edits.iter().cloned());
                }
                if !edits.is_empty() {
                    let new = rf::apply(&text, &edits);
                    changes.push(Change { path: p, original: text, version: v, new: Some(new), create: false });
                }
            }
            let mut warnings = Vec::new();
            if skipped > 0 {
                warnings.push(tr!("{} appel(s) laissé(s) tels quels (arguments dépliés)", skipped));
            }
            let plan = Plan { title: tr!("Supprimer {}", what), changes, warnings, done: tr!("Supprimé : {} ; {} appel(s) modifié(s)", what, calls) };
            if local.is_empty() { Next::Plan(Box::new(plan)) } else { Next::Usages(tr!("Encore utilisé : {} ({} usage(s))", what, local.len()), local, Box::new(plan)) }
        });
    }

    // ------------------------------------------------------------------ intégrer une méthode

    /// La méthode à intégrer : sous le curseur, ou celle de l'appel (trouvée par l'index).
    pub(super) fn start_inline_method(&mut self, ctx: &egui::Context, lang: Language, tree: &rf::Tree, src: &str, pos: usize) {
        let here_path = self.editor().and_then(|t| t.doc.path.clone()).unwrap_or_default();
        let root = tree.root_node();
        if let Ok(s) = rf::inline::inline_source(lang, root, src.as_bytes(), pos) {
            return self.more_open(Dialog::Inline(Box::new(InlineDialog { source: s, decl_path: here_path, here: None, all: true, delete: true })));
        }
        let Some(name) = rf::called_name_at(lang, root, src.as_bytes(), pos) else {
            return match rf::inline::inline_source(lang, root, src.as_bytes(), pos) {
                Err(e) if e != "Placez le curseur sur une méthode ou sur un appel" => self.refuse(ctx, t(e).into()),
                _ => self.refuse(ctx, t("Placez le curseur sur une méthode ou sur un appel").into()),
            };
        };
        // Le début du nom appelé : la position que l'intégration attend.
        let call_at = {
            let b = src.as_bytes();
            let mut a = pos.min(b.len());
            while a > 0 && (b[a - 1].is_ascii_alphanumeric() || b[a - 1] == b'_' || b[a - 1] >= 0x80) {
                a -= 1;
            }
            a
        };
        let decls: Vec<(PathBuf, usize)> = self.indexer.current().map(|i| i.lookup(&name).into_iter().filter(|s| matches!(s.kind, SymbolKind::Method | SymbolKind::Function)).map(|s| (self.root.join(&s.path), s.line)).collect()).unwrap_or_default();
        let mut last_err = "Déclaration introuvable";
        for (path, line) in &decls {
            let Some((text, _)) = self.file_text(path) else { continue };
            let l = Language::from_path(path);
            let Some(t2) = rf::parse(l, &text) else { continue };
            match rf::inline::inline_source_on_line(l, t2.root_node(), text.as_bytes(), *line, &name) {
                Ok(s) => {
                    if decls.len() > 1 {
                        self.message = Some((tr!("{} déclarations de « {} » : la première est intégrée", decls.len(), name), false));
                    }
                    return self.more_open(Dialog::Inline(Box::new(InlineDialog { source: s, decl_path: path.clone(), here: Some((here_path, call_at)), all: false, delete: true })));
                }
                Err(e) => last_err = e,
            }
        }
        self.refuse(ctx, t(last_err).into());
    }

    /// Calcule l'intégration (tous les appels du projet, ou celui du curseur) en arrière-plan.
    fn run_inline(&mut self, ctx: &egui::Context, d: InlineDialog) {
        let Some(index) = self.indexer.current() else {
            return self.refuse(ctx, t("Indexation en cours…").into());
        };
        let lang = d.source.lang;
        let Some(family) = Family::of(lang) else { return };
        let (cache, root, dirty) = (self.ref_cache.clone(), self.root.clone(), self.dirty_texts());
        let h = index.hierarchy.clone();
        let s = d.source.clone();
        let decl_rel = d.decl_path.strip_prefix(&root).unwrap_or(&d.decl_path).to_path_buf();
        let want = match (&s.class, s.is_method) {
            (Some(c), true) => {
                let id = h.find_one(family, c, Some(&decl_rel));
                let decl = id.and_then(|id| h.resolve_method(id, &s.name));
                Want::Member { name: s.name.clone(), decl, class: Some(c.clone()) }
            }
            _ => Want::Function { name: s.name.clone() },
        };
        let filter = match &want {
            Want::Member { name, decl, class } => Some(MemberFilter::new(&h, family, name, *decl, class.as_deref())),
            _ => None,
        };
        // Les textes des onglets ouverts (avec leur version).
        let open: HashMap<PathBuf, (String, u64)> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                Tab::Editor(e) => e.doc.path.clone().map(|p| (p, (e.doc.rope.to_string(), e.doc.version()))),
                _ => None,
            })
            .collect();
        let name = s.name.clone();
        self.more_busy(ctx, tr!("Recherche des appels de « {} » dans le projet…", name), move || {
            let target = crate::usagesearch::Target { want, family, filter };
            let hits = crate::usagesearch::search(index, cache, root.clone(), target, dirty, &[], &std::sync::atomic::AtomicBool::new(false));
            let read = |p: &Path| -> Option<(String, Option<u64>)> {
                match open.get(p) {
                    Some((t, v)) => Some((t.clone(), Some(*v))),
                    None => std::fs::read_to_string(p).ok().map(|t| (t, None)),
                }
            };
            // Les appels sûrs à intégrer, par fichier ; les autres usages restent.
            let mut by_file: BTreeMap<PathBuf, Vec<(usize, usize)>> = BTreeMap::new();
            let mut remaining: Vec<String> = Vec::new();
            for hit in &hits {
                let full = root.join(&hit.path);
                if full == d.decl_path && s.lines.contains(&hit.line) {
                    continue;
                }
                for &(col, _) in &hit.ranges {
                    if hit.group == Some("Appels") {
                        by_file.entry(full.clone()).or_default().push((hit.line, col));
                    } else {
                        remaining.push(format!("{}:{}", hit.path.display(), hit.line + 1));
                    }
                }
            }
            let mut changes = Vec::new();
            let mut warnings = Vec::new();
            let mut inlined = 0;
            let mut left = remaining.len();
            let mut files: Vec<PathBuf> = by_file.keys().cloned().collect();
            if let Some((p, _)) = &d.here
                && !files.contains(p)
            {
                files.push(p.clone());
            }
            if !files.contains(&d.decl_path) {
                files.push(d.decl_path.clone());
            }
            for path in files {
                let Some((text, version)) = read(&path) else { continue };
                let l = Language::from_path(&path);
                let mut positions: Vec<usize> = by_file.get(&path).into_iter().flatten().filter_map(|&(line, col)| byte_of(&text, line, col)).collect();
                if let Some((p, at)) = &d.here
                    && *p == path
                    && !positions.contains(at)
                {
                    positions.push(*at);
                }
                let chosen: Vec<usize> = match &d.here {
                    Some((p, at)) if !d.all => {
                        let mine: Vec<usize> = if *p == path { vec![*at] } else { Vec::new() };
                        left += positions.iter().filter(|q| !mine.contains(q)).count();
                        mine
                    }
                    _ => positions,
                };
                let (new, n, refused) = if chosen.is_empty() { (text.clone(), 0, Vec::new()) } else { rf::inline::inline_all(l, &text, &s, &chosen) };
                inlined += n;
                left += refused.len();
                for (at, why) in &refused {
                    let line = text[..(*at).min(text.len())].matches('\n').count();
                    let rel = path.strip_prefix(&root).unwrap_or(&path).display().to_string();
                    warnings.push(tr!("Appel laissé ({}:{}) : {}", rel, line + 1, t(why)));
                }
                changes.push(Change { path, original: text, version, new: Some(new), create: false });
            }
            // La déclaration ne part que si plus rien ne l'utilise.
            let mut delete_ok = d.delete && left == 0;
            if delete_ok {
                let removed = changes.iter().find(|c| c.path == d.decl_path).and_then(|c| rf::inline::remove_declaration(lang, c.new.as_deref()?, &s));
                match (removed, changes.iter_mut().find(|c| c.path == d.decl_path)) {
                    (Some(r), Some(c)) => c.new = Some(r),
                    _ => delete_ok = false,
                }
            }
            changes.retain(|c| c.new.as_deref() != Some(c.original.as_str()));
            if d.delete && left > 0 {
                warnings.push(tr!("La méthode est gardée : {} usage(s) restent", left));
            }
            for r in remaining.iter().take(5) {
                warnings.push(tr!("Usage laissé : {}", r));
            }
            if inlined == 0 && changes.is_empty() {
                return Next::Fail(warnings.first().cloned().unwrap_or_else(|| tr!("Aucun appel de « {} » à intégrer", name)));
            }
            let done = if delete_ok { tr!("« {} » intégrée : {} appel(s), déclaration supprimée", name, inlined) } else { tr!("« {} » intégrée : {} appel(s)", name, inlined) };
            Next::Plan(Box::new(Plan { title: tr!("Intégrer la méthode « {} »", name), changes, warnings, done }))
        });
    }

    // ------------------------------------------------------------------ monter, descendre

    /// La classe sous le curseur et ses cibles (parente, ou filles), puis la liste à cocher.
    pub(super) fn start_members(&mut self, ctx: &egui::Context, up: bool, lang: Language, tree: &rf::Tree, src: &str, pos: usize) {
        if lang != Language::Php {
            return self.refuse(ctx, t("Monter, descendre des membres, extraire une interface : PHP seulement").into());
        }
        let Some(path) = self.editor().and_then(|t| t.doc.path.clone()) else {
            return self.refuse(ctx, t("Enregistrez d'abord le fichier").into());
        };
        let Some(info) = mem::class_at(lang, tree.root_node(), src.as_bytes(), pos).filter(|c| c.kind == "class") else {
            return self.refuse(ctx, t("Placez le curseur dans une classe").into());
        };
        if info.members.is_empty() {
            return self.refuse(ctx, t("La classe n'a aucun membre").into());
        }
        let Some(index) = self.indexer.current() else {
            return self.refuse(ctx, t("Indexation en cours…").into());
        };
        let h = index.hierarchy.clone();
        let rel = path.strip_prefix(&self.root).unwrap_or(&path).to_path_buf();
        let version = self.editor().map(|t| t.doc.version());
        let mut targets = Vec::new();
        let load = |app: &Self, rel_path: &Path, name: &str| -> Option<(PathBuf, String, Option<u64>, ClassInfo)> {
            let full = app.root.join(rel_path);
            let (text, v) = if full == path { (src.to_string(), version) } else { app.file_text(&full)? };
            let tree = rf::parse(Language::Php, &text)?;
            let c = mem::class_named(Language::Php, tree.root_node(), text.as_bytes(), name)?;
            Some((full, text, v, c))
        };
        if up {
            let Some(parent) = info.parent.clone() else {
                return self.refuse(ctx, t("La classe n'a pas de classe parente").into());
            };
            let found = h.find_one(Family::Php, &parent, Some(&rel)).and_then(|id| load(self, &h.types[id].path, &h.types[id].decl.name));
            match found {
                Some(t) => targets.push(t),
                None => return self.refuse(ctx, tr!("Classe parente « {} » introuvable dans le projet", parent)),
            }
        } else {
            let id = h.find_one(Family::Php, &info.name, Some(&rel));
            for (sub, r) in id.map(|id| h.subs(id)).unwrap_or_default() {
                if r != Rel::Extends {
                    continue;
                }
                if let Some(t) = load(self, &h.types[sub].path, &h.types[sub].decl.name) {
                    targets.push(t);
                }
            }
            if targets.is_empty() {
                return self.refuse(ctx, t("La classe n'a pas de classe fille").into());
            }
        }
        let at = mem::member_at(&info, pos);
        let checked = (0..info.members.len()).map(|i| Some(i) == at).collect();
        self.more_open(Dialog::Members(Box::new(MembersDialog { up, path, text: src.to_string(), version, info, targets, checked })));
    }

    // ------------------------------------------------------------------ extraire une interface

    pub(super) fn start_extract_interface(&mut self, ctx: &egui::Context, lang: Language, tree: &rf::Tree, src: &str, pos: usize) {
        if lang != Language::Php {
            return self.refuse(ctx, t("Monter, descendre des membres, extraire une interface : PHP seulement").into());
        }
        let Some(path) = self.editor().and_then(|t| t.doc.path.clone()) else {
            return self.refuse(ctx, t("Enregistrez d'abord le fichier").into());
        };
        let Some(info) = mem::class_at(lang, tree.root_node(), src.as_bytes(), pos).filter(|c| c.kind == "class") else {
            return self.refuse(ctx, t("Placez le curseur dans une classe").into());
        };
        let candidates = mem::interface_candidates(&info);
        if candidates.is_empty() {
            return self.refuse(ctx, t("Aucune méthode publique à extraire").into());
        }
        let version = self.editor().map(|t| t.doc.version());
        let composer = std::fs::read_to_string(self.root.join("composer.json")).ok();
        let name = format!("{}Interface", info.name);
        let mut d = InterfaceDialog { checked: vec![true; candidates.len()], candidates, path, text: src.to_string(), version, info, name, abstract_class: false, target: String::new(), auto_target: true, composer, fresh: true };
        d.target = interface_target(&self.root, &d);
        self.more_open(Dialog::Interface(Box::new(d)));
    }

    fn interface_plan(&self, d: &InterfaceDialog) -> Result<Plan, String> {
        let picks: Vec<usize> = d.candidates.iter().zip(&d.checked).filter(|(_, c)| **c).map(|(i, _)| *i).collect();
        let (file, edits) = mem::extract_interface(d.text.as_bytes(), &d.info, &picks, &d.name, d.abstract_class).map_err(|e| t(e).to_string())?;
        let target = PathBuf::from(d.target.trim());
        let target = if target.is_absolute() { target } else { self.root.join(target) };
        if d.target.trim().is_empty() || target.exists() {
            return Err(tr!("Le fichier {} existe déjà : choisissez un autre chemin", d.target.trim()));
        }
        let kind = if d.abstract_class { t("la classe abstraite") } else { t("l'interface") };
        let name = d.name.trim().to_string();
        Ok(Plan {
            title: tr!("Extraire {} « {} » de « {} »", kind, name, d.info.name),
            changes: vec![Change { path: d.path.clone(), new: Some(rf::apply(&d.text, &edits)), original: d.text.clone(), version: d.version, create: false }, Change { path: target, original: String::new(), version: None, new: Some(file), create: true }],
            warnings: Vec::new(),
            done: tr!("{} « {} » extraite dans {}", kind, name, d.target.trim()),
        })
    }
}

/// Le fichier d'une interface extraite : selon l'autoload PSR-4 de composer.json, sinon à
/// côté de la classe.
fn interface_target(root: &Path, d: &InterfaceDialog) -> String {
    let name = d.name.trim();
    let fqn = if d.info.namespace.is_empty() { name.to_string() } else { format!("{}\\{name}", d.info.namespace) };
    if let Some(p) = d.composer.as_deref().and_then(|c| mem::psr4_path(c, &fqn)) {
        return p;
    }
    let dir = d.path.parent().unwrap_or(root);
    let p = dir.join(format!("{name}.php"));
    p.strip_prefix(root).unwrap_or(&p).display().to_string()
}

/// Les changements de « monter » ou « descendre » des membres cochés.
fn members_plan(d: &MembersDialog) -> Result<Plan, &'static str> {
    let picks: Vec<usize> = d.checked.iter().enumerate().filter(|(_, c)| **c).map(|(i, _)| i).collect();
    if picks.is_empty() {
        return Err("Aucun membre à déplacer");
    }
    // Les remplacements par fichier (la classe et ses cibles peuvent partager un fichier).
    let mut files: Vec<(PathBuf, String, Option<u64>, rf::Edits)> = vec![(d.path.clone(), d.text.clone(), d.version, Vec::new())];
    let mut add = |path: &PathBuf, text: &str, v: Option<u64>, edits: rf::Edits| match files.iter_mut().find(|f| f.0 == *path) {
        Some(f) => f.3.extend(edits),
        None => files.push((path.clone(), text.to_string(), v, edits)),
    };
    let mut warnings: Vec<mem::Warning> = Vec::new();
    let names: Vec<String>;
    if d.up {
        let (tp, tt, tv, to) = &d.targets[0];
        warnings.extend(mem::dependency_warnings(&d.info, &picks, true, Some(to)));
        let (e_src, e_tgt) = mem::pull_up(d.text.as_bytes(), &d.info, &picks, tt.as_bytes(), to)?;
        add(&d.path, &d.text, d.version, e_src);
        add(tp, tt, *tv, e_tgt);
        names = vec![to.name.clone()];
    } else {
        warnings.extend(mem::dependency_warnings(&d.info, &picks, false, None));
        add(&d.path, &d.text, d.version, mem::push_down(d.text.as_bytes(), &d.info, &picks)?);
        for (tp, tt, tv, to) in &d.targets {
            warnings.extend(mem::push_conflicts(&d.info, &picks, to));
            add(tp, tt, *tv, mem::push_into(tt.as_bytes(), &d.info, &picks, to));
        }
        names = d.targets.iter().map(|t| t.3.name.clone()).collect();
    }
    let classes: Vec<String> = picks.iter().flat_map(|&i| d.info.members[i].classes.clone()).collect();
    let imports = mem::needed_imports(&d.text, &classes);
    let changes = files
        .into_iter()
        .filter(|f| !f.3.is_empty())
        .map(|(path, text, version, edits)| {
            let mut new = rf::apply(&text, &edits);
            if path != d.path {
                new = mem::add_php_uses(&new, &imports);
            }
            Change { path, original: text, version, new: Some(new), create: false }
        })
        .collect();
    let shown: Vec<String> = picks.iter().map(|&i| d.info.members[i].display()).collect();
    let title = if d.up { tr!("Monter {} de « {} » vers « {} »", shown.join(", "), d.info.name, names.join(", ")) } else { tr!("Descendre {} de « {} » vers « {} »", shown.join(", "), d.info.name, names.join("», «")) };
    let done = if d.up { tr!("{} membre(s) montés vers « {} »", picks.len(), names.join(", ")) } else { tr!("{} membre(s) descendus vers {} classe(s)", picks.len(), names.len()) };
    Ok(Plan { title, changes, warnings: warnings.iter().map(warning_text).collect(), done })
}

// ------------------------------------------------------------------ fenêtres

fn title_label(ui: &mut Ui, s: &str) {
    ui.label(RichText::new(s).font(widgets::medium(14.0)).color(theme::TEXT));
}

fn hint(ui: &mut Ui, s: &str) {
    ui.label(RichText::new(s).size(11.5).color(theme::FAINT));
}

fn warnings_ui(ui: &mut Ui, warnings: &[String]) {
    for w in warnings {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("⚠").color(theme::WARNING));
            ui.label(RichText::new(w).size(12.5).color(theme::WARNING));
        });
    }
}

/// Dessine la fenêtre ; renvoie la suite quand l'utilisateur valide.
pub(super) fn show(ctx: &egui::Context, root: &Path, dialog: &mut Dialog, _at: Option<egui::Pos2>) -> Option<Done> {
    match dialog {
        Dialog::Busy { label, slot } => {
            if let Some(next) = slot.lock().unwrap().take() {
                return Some(Done::Next(next));
            }
            centered(ctx, "refactor-more-busy", 460.0, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(label.as_str());
                });
            });
            None
        }
        Dialog::Usages { title, hits, plan } => {
            let mut out = None;
            centered(ctx, "refactor-more-usages", 720.0, |ui| {
                title_label(ui, title);
                hint(ui, t("Clic : aller à l'usage. Supprimer quand même casse ces usages."));
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    let mut group = None;
                    for h in hits.iter() {
                        if h.group != group {
                            group = h.group;
                            if let Some(g) = group {
                                ui.label(RichText::new(t(g)).size(11.5).color(theme::MUTED));
                            }
                        }
                        let label = format!("{}:{}  {}", h.path.display(), h.line + 1, h.text.trim());
                        if ui.add(egui::Label::new(RichText::new(label).monospace().size(12.5)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            out = Some(Done::Open(root.join(&h.path), h.line));
                        }
                    }
                });
                ui.add_space(8.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::action_button(ui, t("Supprimer quand même"), true).clicked() {
                        out = Some(Done::Preview(plan.clone()));
                    }
                    if widgets::action_button(ui, t("Annuler"), false).clicked() {
                        out = Some(Done::Close);
                    }
                });
            });
            out
        }
        Dialog::Preview { plan, files } => {
            let enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter) || i.consume_key(Modifiers::COMMAND, Key::Enter));
            let mut out = enter.then(|| Done::Apply(plan.clone()));
            centered(ctx, "refactor-more-preview", 860.0, |ui| {
                title_label(ui, &plan.title);
                hint(ui, &tr!("Aperçu : {} fichier(s) changé(s)", files.len()));
                warnings_ui(ui, &plan.warnings);
                ui.add_space(4.0);
                let mono = FontId::monospace(12.5);
                egui::ScrollArea::vertical().max_height(ctx.content_rect().height() * 0.55).show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    for f in files.iter() {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&f.label).font(widgets::medium(13.0)).color(theme::ACCENT_TEXT));
                            if !f.tag.is_empty() {
                                ui.add_space(8.0);
                                let c = if f.tag == "supprimé" { theme::DANGER } else { theme::SUCCESS };
                                ui.label(RichText::new(t(f.tag)).size(11.5).color(c));
                            }
                        });
                        ui.add_space(2.0);
                        for (kind, text) in &f.lines {
                            let (mark, fg, bg) = match kind {
                                Line::Context => ("  ", theme::MUTED, Color32::TRANSPARENT),
                                Line::Removed => ("- ", theme::TEXT, theme::mix(theme::SOLID, theme::DANGER, 0.2)),
                                Line::Added => ("+ ", theme::TEXT, theme::mix(theme::SOLID, theme::SUCCESS, 0.18)),
                                Line::Gap => ("⋯", theme::FAINT, Color32::TRANSPARENT),
                            };
                            let g = ui.painter().layout_no_wrap(format!("{mark}{}", text.replace('\t', "    ")), mono.clone(), fg);
                            let w = ui.available_width().max(g.size().x);
                            let (r, _) = ui.allocate_exact_size(vec2(w, g.size().y + 2.0), Sense::hover());
                            if bg != Color32::TRANSPARENT {
                                ui.painter().rect_filled(r, 0.0, bg);
                            }
                            ui.painter().galley(r.min + vec2(4.0, 1.0), g, fg);
                        }
                    }
                });
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::action_button(ui, t("Appliquer"), false).clicked() {
                        out = Some(Done::Apply(plan.clone()));
                    }
                    hint(ui, t("Entrée : appliquer — Échap : annuler"));
                });
            });
            out
        }
        Dialog::Inline(d) => {
            let enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            let mut go = enter;
            centered(ctx, "refactor-more-inline", 520.0, |ui| {
                title_label(ui, &tr!("Intégrer la méthode « {} »", d.source.name));
                ui.add_space(4.0);
                if d.here.is_some() {
                    ui.radio_value(&mut d.all, true, t("Tous les appels du projet"));
                    ui.radio_value(&mut d.all, false, t("Seulement l'appel sous le curseur"));
                } else {
                    hint(ui, t("Tous les appels du projet"));
                }
                crate::widgets::checkbox(ui, &mut d.delete, t("Supprimer la déclaration s'il ne reste aucun appel"));
                ui.add_space(6.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::action_button(ui, t("Aperçu…"), false).clicked() {
                        go = true;
                    }
                    hint(ui, t("Entrée : continuer — Échap : annuler"));
                });
            });
            go.then(|| Done::Inline(Box::new(InlineDialog { source: d.source.clone(), decl_path: d.decl_path.clone(), here: d.here.clone(), all: d.all, delete: d.delete })))
        }
        Dialog::Members(d) => members_ui(ctx, d),
        Dialog::Interface(d) => interface_ui(ctx, root, d),
    }
}

fn members_ui(ctx: &egui::Context, d: &mut MembersDialog) -> Option<Done> {
    let enter = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Enter));
    let mut go = enter;
    let picks: Vec<usize> = d.checked.iter().enumerate().filter(|(_, c)| **c).map(|(i, _)| i).collect();
    let mut warnings: Vec<String> = mem::dependency_warnings(&d.info, &picks, d.up, d.targets.first().map(|t| &t.3).filter(|_| d.up)).iter().map(warning_text).collect();
    if !d.up {
        for t in &d.targets {
            warnings.extend(mem::push_conflicts(&d.info, &picks, &t.3).iter().map(warning_text));
        }
    }
    let names: Vec<&str> = d.targets.iter().map(|t| t.3.name.as_str()).collect();
    centered(ctx, "refactor-more-members", 640.0, |ui| {
        let title = if d.up { tr!("Monter des membres de « {} » vers « {} »", d.info.name, names.join(", ")) } else { tr!("Descendre des membres de « {} » vers « {} »", d.info.name, names.join("», «")) };
        title_label(ui, &title);
        ui.add_space(4.0);
        egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
            for (i, m) in d.info.members.iter().enumerate() {
                let label = RichText::new(&m.label).monospace().size(12.5);
                crate::widgets::checkbox(ui, &mut d.checked[i], label);
            }
        });
        ui.add_space(4.0);
        warnings_ui(ui, &warnings);
        if d.up {
            hint(ui, t("Les membres privés deviennent protégés dans la classe parente."));
        }
        ui.add_space(6.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::action_button(ui, t("Aperçu…"), false).clicked() {
                go = true;
            }
            hint(ui, t("Entrée : continuer — Échap : annuler"));
        });
    });
    if go && !picks.is_empty() {
        return Some(Done::Members(Box::new(MembersDialog { up: d.up, path: d.path.clone(), text: d.text.clone(), version: d.version, info: d.info.clone(), targets: d.targets.clone(), checked: d.checked.clone() })));
    }
    None
}

fn interface_ui(ctx: &egui::Context, root: &Path, d: &mut InterfaceDialog) -> Option<Done> {
    let enter = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter) || i.consume_key(Modifiers::NONE, Key::Enter));
    let mut go = enter;
    centered(ctx, "refactor-more-interface", 640.0, |ui| {
        title_label(ui, &tr!("Extraire une interface de « {} »", d.info.name));
        ui.add_space(4.0);
        let before = d.name.clone();
        name_field(ui, "refactor-more-interface-name", &mut d.name, &mut d.fresh, t("Nom"));
        if d.name != before && d.auto_target {
            d.target = interface_target(root, d);
        }
        crate::widgets::checkbox(ui, &mut d.abstract_class, t("Classe abstraite (au lieu d'une interface)"));
        ui.add_space(4.0);
        hint(ui, t("Méthodes publiques reprises :"));
        egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
            for (k, &i) in d.candidates.iter().enumerate() {
                crate::widgets::checkbox(ui, &mut d.checked[k], RichText::new(&d.info.members[i].label).monospace().size(12.5));
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(t("Fichier"));
            let r = ui.add(egui::TextEdit::singleline(&mut d.target).desired_width(f32::INFINITY).font(FontId::monospace(13.0)));
            if r.changed() {
                d.auto_target = false;
            }
        });
        ui.add_space(6.0);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if widgets::action_button(ui, t("Aperçu…"), false).clicked() {
                go = true;
            }
            hint(ui, t("Entrée : continuer — Échap : annuler"));
        });
    });
    go.then(|| {
        Done::Interface(Box::new(InterfaceDialog {
            path: d.path.clone(),
            text: d.text.clone(),
            version: d.version,
            info: d.info.clone(),
            candidates: d.candidates.clone(),
            checked: d.checked.clone(),
            name: d.name.clone(),
            abstract_class: d.abstract_class,
            target: d.target.clone(),
            auto_target: d.auto_target,
            composer: d.composer.clone(),
            fresh: false,
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::super::bench::Harness;
    use super::*;
    use egui::{Key, Modifiers};
    use std::time::Duration;

    /// Un projet de quelques fichiers, ouvert sur le premier.
    fn project(name: &str, files: &[(&str, &str)]) -> (PathBuf, Harness) {
        let dir = std::env::temp_dir().join(format!("tenet-refmore-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (p, text) in files {
            let f = dir.join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(&f, text).unwrap();
        }
        let first = dir.join(files[0].0);
        let mut h = Harness::new(&dir, Some(&first));
        h.open(&first);
        h.settle(Duration::from_secs(10));
        (dir, h)
    }

    /// Le curseur sur `needle` (+ `off` caractères) dans l'onglet actif.
    fn caret(h: &mut Harness, needle: &str, off: usize) {
        let t = h.app.editor().unwrap();
        let text = t.doc.rope.to_string();
        let b = text.find(needle).unwrap_or_else(|| panic!("{needle}")) + off;
        let c = t.doc.rope.byte_to_char(b);
        t.doc.set_cursor(c, false);
        h.frame(Vec::new());
    }

    fn more(h: &Harness) -> Option<&Dialog> {
        match &h.app.overlay {
            Overlay::Refactor(d) => match &**d {
                super::super::refactor::Dialog::More(m) => Some(m),
                _ => None,
            },
            _ => None,
        }
    }

    /// Des images jusqu'à ce que le calcul de fond rende sa fenêtre.
    fn wait(h: &mut Harness) {
        for _ in 0..400 {
            if !matches!(more(h), Some(Dialog::Busy { .. })) {
                break;
            }
            h.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(10));
        }
        h.frame(Vec::new());
    }

    fn text(h: &mut Harness) -> String {
        h.app.editor().unwrap().doc.rope.to_string()
    }

    const CART: &str = "<?php\nclass Cart\n{\n    public function used()\n    {\n        return 1;\n    }\n\n    public function unused()\n    {\n        return 2;\n    }\n}\n";
    const USER: &str = "<?php\nfunction run(Cart $c)\n{\n    return $c->used();\n}\n";

    /// Alt-Suppr sur une méthode inutilisée : l'aperçu, puis Entrée la supprime ; sur une
    /// méthode utilisée : la liste des usages.
    #[test]
    fn safe_delete_previews_then_deletes_or_lists_usages() {
        let (dir, mut h) = project("delete", &[("Cart.php", CART), ("run.php", USER)]);
        caret(&mut h, "unused", 2);
        h.key(Key::Delete, Modifiers::ALT);
        wait(&mut h);
        match more(&h) {
            Some(Dialog::Preview { plan, files }) => {
                assert_eq!(plan.changes.len(), 1);
                assert!(files[0].lines.iter().any(|(k, l)| *k == Line::Removed && l.contains("function unused")), "{:?}", files[0].lines);
            }
            _ => panic!("pas d'aperçu ; message : {:?}", h.app.message),
        }
        h.key(Key::Enter, Modifiers::NONE);
        assert!(matches!(h.app.overlay, Overlay::None));
        let after = text(&mut h);
        assert!(!after.contains("unused") && after.contains("function used()\n    {\n        return 1;\n    }\n}\n"), "{after}");
        // Ctrl-Z rend la méthode.
        h.key(Key::Z, Modifiers::COMMAND);
        assert!(text(&mut h).contains("unused"));
        caret(&mut h, "used()", 1);
        h.cmd(Cmd::SafeDelete);
        wait(&mut h);
        match more(&h) {
            Some(Dialog::Usages { hits, .. }) => {
                assert_eq!(hits.len(), 1, "{hits:?}");
                assert_eq!(hits[0].path, PathBuf::from("run.php"));
            }
            _ => panic!("pas de liste d'usages ; message : {:?}", h.app.message),
        }
        h.key(Key::Escape, Modifiers::NONE);
        assert!(text(&mut h).contains("function used()"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Intégrer depuis un appel : la fenêtre d'options, l'aperçu, puis l'appel remplacé et la
    /// déclaration supprimée (plus aucun appel).
    #[test]
    fn inline_method_from_a_call() {
        let src = "<?php\nfunction twice($v)\n{\n    return $v * 2;\n}\n\n$a = twice(3);\n";
        let (dir, mut h) = project("inline", &[("calc.php", src)]);
        caret(&mut h, "twice(3)", 1);
        h.cmd(Cmd::InlineMethod);
        assert!(matches!(more(&h), Some(Dialog::Inline(_))), "pas de fenêtre ; message : {:?}", h.app.message);
        if let Some(Dialog::Inline(d)) = more(&h) {
            assert!(d.here.is_some() && !d.all && d.delete);
        }
        h.key(Key::Enter, Modifiers::NONE);
        wait(&mut h);
        assert!(matches!(more(&h), Some(Dialog::Preview { .. })), "pas d'aperçu ; message : {:?}", h.app.message);
        h.key(Key::Enter, Modifiers::NONE);
        assert_eq!(text(&mut h), "<?php\n$a = 3 * 2;\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Monter un membre : il est coché d'office, l'aperçu montre les deux classes.
    #[test]
    fn pull_members_up_window() {
        let src = "<?php\nclass Animal\n{\n}\n\nclass Dog extends Animal\n{\n    public function bark()\n    {\n        return 'wouf';\n    }\n}\n";
        let (dir, mut h) = project("pullup", &[("zoo.php", src)]);
        caret(&mut h, "bark", 1);
        h.cmd(Cmd::PullMembersUp);
        match more(&h) {
            Some(Dialog::Members(d)) => {
                assert!(d.up);
                assert_eq!(d.checked, [true]);
                assert_eq!(d.targets[0].3.name, "Animal");
            }
            _ => panic!("pas de fenêtre ; message : {:?}", h.app.message),
        }
        h.key(Key::Enter, Modifiers::NONE);
        assert!(matches!(more(&h), Some(Dialog::Preview { .. })), "pas d'aperçu ; message : {:?}", h.app.message);
        h.key(Key::Enter, Modifiers::NONE);
        assert_eq!(text(&mut h), "<?php\nclass Animal\n{\n    public function bark()\n    {\n        return 'wouf';\n    }\n}\n\nclass Dog extends Animal\n{\n}\n");
        // Descendre : la classe parente n'a qu'une fille.
        caret(&mut h, "bark", 1);
        h.cmd(Cmd::PushMembersDown);
        match more(&h) {
            Some(Dialog::Members(d)) => assert!(!d.up && d.targets.len() == 1),
            _ => panic!("pas de fenêtre ; message : {:?}", h.app.message),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Extraire une interface : le fichier PSR-4 proposé, créé à l'application ; la classe
    /// reçoit `implements`.
    #[test]
    fn extract_interface_window() {
        let src = "<?php\nnamespace App\\Shop;\n\nclass Cart\n{\n    public function total(): int\n    {\n        return 0;\n    }\n}\n";
        let composer = r#"{"autoload": {"psr-4": {"App\\": "src/"}}}"#;
        let (dir, mut h) = project("iface", &[("src/Shop/Cart.php", src), ("composer.json", composer)]);
        caret(&mut h, "Cart\n", 1);
        h.cmd(Cmd::ExtractInterface);
        match more(&h) {
            Some(Dialog::Interface(d)) => {
                assert_eq!(d.name, "CartInterface");
                assert_eq!(d.target, "src/Shop/CartInterface.php");
            }
            _ => panic!("pas de fenêtre ; message : {:?}", h.app.message),
        }
        h.key(Key::Enter, Modifiers::NONE);
        assert!(matches!(more(&h), Some(Dialog::Preview { .. })), "pas d'aperçu ; message : {:?}", h.app.message);
        h.key(Key::Enter, Modifiers::NONE);
        assert!(text(&mut h).contains("class Cart implements CartInterface\n"));
        let created = std::fs::read_to_string(dir.join("src/Shop/CartInterface.php")).unwrap();
        assert_eq!(created, "<?php\n\nnamespace App\\Shop;\n\ninterface CartInterface\n{\n    public function total(): int;\n}\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
