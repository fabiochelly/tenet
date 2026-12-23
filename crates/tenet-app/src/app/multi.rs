//! Le multibuffer dans l'application : ouvert depuis les résultats d'une recherche ou des
//! usages, le panneau Problèmes ou les modifications git non commitées ; dessiné ; enregistré.
//! Le modèle et la vue sont dans `crate::multibuffer`.

use super::*;
use crate::multibuffer::{self, Loc, MultiTab, Origin, Sources};

/// Les documents des onglets de l'éditeur, de part et d'autre du multibuffer dessiné.
pub(super) struct TabDocs<'a>(pub [&'a mut [Tab]; 2]);

impl Sources for TabDocs<'_> {
    fn doc(&mut self, path: &Path) -> Option<&mut Document> {
        self.0.iter_mut().flat_map(|p| p.iter_mut()).find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path) => Some(&mut e.doc),
            _ => None,
        })
    }

    /// Les éditeurs ouverts (l'adresse de chacun : un onglet fermé puis un autre ouvert en
    /// changent).
    fn stamp(&self) -> u64 {
        self.0.iter().flat_map(|p| p.iter()).fold(0u64, |h, t| match t {
            Tab::Editor(e) => h.wrapping_mul(31).wrapping_add(&**e as *const _ as usize as u64),
            _ => h,
        })
    }
}

/// Au plus ce nombre de fichiers dans un multibuffer : chacun est ouvert et analysé.
const MAX_FILES: usize = 300;
/// Deux extraits d'un même fichier séparés d'au plus ces lignes n'en font qu'un.
const MERGE_GAP: usize = 2;
/// Un fichier nouveau (pas dans HEAD) : ses premières lignes seulement.
const NEW_FILE_LINES: usize = 400;

/// Un multibuffer en préparation : ses fichiers sans onglet sont lus et analysés sur un autre
/// fil (des dizaines de fichiers : l'interface ne se fige plus en attendant).
pub(super) struct PendingMulti {
    title: String,
    origin: Origin,
    locs: Vec<Loc>,
    bases: HashMap<PathBuf, Arc<Vec<String>>>,
    dropped: usize,
    kept: HashSet<PathBuf>,
    slot: Arc<Mutex<Option<HashMap<PathBuf, Document>>>>,
    wake: Wake,
    /// Un encart plutôt qu'un onglet.
    peek: Option<peek::Plan>,
}

/// Le multibuffer actif dessiné ; ce qu'il demande (ouvrir, commande) revient à l'application.
pub(super) fn frame(tabs: &mut [Tab], active: usize, ui: &mut Ui, root: &Path, m: &crate::editor::Metrics, opts: &ViewOptions, diags: &dyn Fn(&Path) -> Vec<Diagnostic>) -> Vec<multibuffer::Action> {
    let (before, rest) = tabs.split_at_mut(active);
    let Some((Tab::Multi(mt), after)) = rest.split_first_mut() else { return Vec::new() };
    mt.show(ui, root, m, opts, diags, &mut TabDocs([before, after]))
}

/// Une commande qui concerne plusieurs extraits à la fois. None : à l'extrait actif de la faire.
pub(super) fn shared_command(m: &mut MultiTab, ctx: &egui::Context, cmd: Cmd) -> Option<bool> {
    let grouped = m.buf.grouped();
    match cmd {
        Cmd::NextOccurrence | Cmd::AllOccurrences => {
            m.buf.focused()?;
            if cmd == Cmd::NextOccurrence { m.buf.next_occurrence() } else { m.buf.all_occurrences() }
            // Un seul extrait concerné : le clavier lui revient.
            if let Some(i) = m.buf.focused().filter(|_| !m.buf.grouped()) {
                m.buf.excerpts[i].view.focus();
            }
        }
        Cmd::Undo | Cmd::Redo if m.buf.undo_shared(cmd == Cmd::Redo) => {}
        _ if !grouped => return None,
        Cmd::Copy => ctx.copy_text(m.buf.copy_shared()),
        Cmd::Cut => {
            let text = m.buf.cut_shared();
            ctx.copy_text(text);
        }
        Cmd::Paste => {
            if let Some(text) = crate::platform::clipboard_text() {
                m.buf.paste_shared(&text);
            }
        }
        Cmd::Complete | Cmd::EmmetExpand => {}
        _ => {
            let mut known = false;
            m.buf.edit_all(|e| known |= edit_command(ctx, &mut e.doc, &mut e.view, cmd));
            if !known {
                return Some(false);
            }
        }
    }
    m.show_caret = true;
    Some(true)
}

impl App {
    /// Ouvre un onglet multibuffer sur ces endroits. `bases` : le fichier dans HEAD (marques git
    /// de la gouttière).
    pub(super) fn open_multibuffer(&mut self, title: String, origin: Origin, locs: Vec<Loc>, bases: HashMap<PathBuf, Arc<Vec<String>>>) {
        self.multibuffer_at(title, origin, locs, bases, None);
    }

    /// Le multibuffer de ces endroits, dans un onglet ou dans un encart (`peek`).
    pub(super) fn multibuffer_at(&mut self, title: String, origin: Origin, locs: Vec<Loc>, bases: HashMap<PathBuf, Arc<Vec<String>>>, peek: Option<peek::Plan>) {
        if locs.is_empty() {
            self.message = Some((t("Rien à montrer en multibuffer").into(), false));
            return;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for l in &locs {
            if seen.insert(l.path.clone()) {
                files.push(l.path.clone());
            }
        }
        let kept: HashSet<PathBuf> = files.iter().take(MAX_FILES).cloned().collect();
        let dropped = locs.iter().filter(|l| !kept.contains(&l.path)).count();
        let locs: Vec<Loc> = locs.into_iter().filter(|l| kept.contains(&l.path)).collect();
        // Un fichier déjà ouvert en arrière-plan par un autre multibuffer passe dans un onglet :
        // les deux le partagent (deux copies se contrediraient).
        for p in &files {
            if let Some(doc) = self.take_multi_own(p) {
                let mut tab = EditorTab::new(doc);
                tab.view.index = self.indexer.current();
                self.tabs.push(Tab::Editor(Box::new(tab)));
            }
        }
        // Les fichiers sans onglet : lus et analysés en parallèle, sur un autre fil.
        let open: HashSet<PathBuf> = self.tabs.iter().filter_map(|t| if let Tab::Editor(e) = t { e.doc.path.clone() } else { None }).collect();
        let missing: Vec<PathBuf> = files.iter().filter(|p| kept.contains(*p) && !open.contains(*p)).cloned().collect();
        if missing.is_empty() {
            self.finish_multibuffer(title, origin, locs, bases, dropped, kept, HashMap::new(), peek);
            return;
        }
        let slot: Arc<Mutex<Option<HashMap<PathBuf, Document>>>> = Arc::new(Mutex::new(None));
        let wake: Wake = Arc::new(Mutex::new(None));
        let (s, w) = (slot.clone(), wake.clone());
        std::thread::Builder::new()
            .name("tenet-multi-open".into())
            .spawn(move || {
                *s.lock().unwrap() = Some(preload(&missing));
                if let Some(ctx) = w.lock().unwrap().as_ref() {
                    ctx.request_repaint();
                }
            })
            .ok();
        if peek.is_none() {
            self.message = Some((tr!("Ouverture du multibuffer : {} fichiers…", files.len().min(MAX_FILES)), false));
        }
        // Une ouverture plus récente remplace celle qui attend encore.
        self.multi_pending = Some(PendingMulti { title, origin, locs, bases, dropped, kept, slot, wake, peek });
    }

    /// Le multibuffer en préparation, ouvert quand ses fichiers sont prêts.
    pub(super) fn poll_multibuffer(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.multi_pending else { return };
        let ready = p.slot.lock().unwrap().take();
        let Some(mut own) = ready else {
            p.wake.lock().unwrap().get_or_insert_with(|| ctx.clone());
            // Le fil a pu finir avant d'avoir de quoi réveiller l'interface.
            if p.slot.lock().unwrap().is_some() {
                ctx.request_repaint();
            }
            return;
        };
        let Some(p) = self.multi_pending.take() else { return };
        // Un fichier ouvert dans un onglet entre-temps : l'onglet fait foi.
        for t in &self.tabs {
            if let Tab::Editor(e) = t
                && let Some(path) = &e.doc.path
            {
                own.remove(path);
            }
        }
        self.message = None;
        self.finish_multibuffer(p.title, p.origin, p.locs, p.bases, p.dropped, p.kept, own, p.peek);
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_multibuffer(&mut self, title: String, origin: Origin, mut locs: Vec<Loc>, bases: HashMap<PathBuf, Arc<Vec<String>>>, dropped: usize, kept: HashSet<PathBuf>, mut own: HashMap<PathBuf, Document>, peek: Option<peek::Plan>) {
        let mut lens: HashMap<PathBuf, usize> = own.iter().map(|(p, d)| (p.clone(), d.len_lines())).collect();
        for t in &self.tabs {
            if let Tab::Editor(e) = t
                && let Some(p) = &e.doc.path
                && kept.contains(p)
            {
                lens.insert(p.clone(), e.doc.len_lines());
            }
        }
        // Une définition : toute sa fonction, sans contexte autour.
        let mut context = self.settings.multibuffer_context_lines;
        if peek.as_ref().is_some_and(|p| p.whole) {
            context = 0;
            for l in &mut locs {
                let doc = match own.get_mut(&l.path) {
                    Some(d) => Some(d),
                    None => self.tabs.iter_mut().find_map(|t| if let Tab::Editor(e) = t { (e.doc.path.as_ref() == Some(&l.path)).then_some(&mut e.doc) } else { None }),
                };
                if let Some(doc) = doc {
                    l.lines = peek::body_lines(doc, l.lines.start);
                }
            }
        }
        let spans = multibuffer::group(&locs, context, MERGE_GAP, &mut |p| lens.get(p).copied());
        let expand = self.settings.multibuffer_expand_lines;
        let mut tab = MultiTab::new(title, origin, spans, &mut TabDocs([&mut self.tabs[..], &mut []]), own, expand);
        tab.bases = bases;
        tab.dropped = dropped;
        if let Some(plan) = peek {
            self.show_peek(plan, tab);
            return;
        }
        if let Some(e) = tab.buf.excerpts.first_mut() {
            e.view.focus();
        }
        self.tabs.push(Tab::Multi(Box::new(tab)));
        self.active = self.tabs.len() - 1;
    }

    /// Le document qu'un multibuffer a ouvert en arrière-plan pour ce fichier (repris par un
    /// onglet qui s'ouvre).
    pub(super) fn take_multi_own(&mut self, path: &Path) -> Option<Document> {
        if let Some(d) = self.peeks.open.as_mut().and_then(|p| p.multi.take_own(path)) {
            return Some(d);
        }
        self.tabs.iter_mut().find_map(|t| if let Tab::Multi(m) = t { m.take_own(path) } else { None })
    }

    /// « Ouvrir en multibuffer » selon ce qui est affiché : la fenêtre de recherche, les résultats de l'onglet de
    /// recherche (ou d'usages) actif, sinon le panneau Problèmes ou Modifications ouvert,
    /// sinon les problèmes.
    pub(super) fn multibuffer_here(&mut self) {
        if let Overlay::FindFiles(f) = &mut self.overlay {
            f.open_multibuffer();
        } else if matches!(self.tabs.get(self.active), Some(Tab::Search(_))) {
            self.multibuffer_from_search(self.active);
        } else if self.show_tree && self.side_view == SideView::Changes {
            self.multibuffer_from_changes();
        } else {
            self.multibuffer_from_problems();
        }
    }

    /// Les résultats d'une recherche dans le projet ou des usages.
    pub(super) fn multibuffer_from_search(&mut self, index: usize) {
        let Some(Tab::Search(s)) = self.tabs.get(index) else { return };
        let items = s.job.shared.lock().unwrap().items.clone();
        let title = s.title.clone().unwrap_or_else(|| format!("« {} »", s.query));
        self.multibuffer_from_hits(title, &items);
    }

    pub(super) fn hit_locs(&self, items: &[crate::search::Hit]) -> Vec<Loc> {
        items.iter().map(|h| Loc { path: self.root.join(&h.path), lines: h.line..h.line + 1, marks: h.ranges.iter().map(|&(a, b)| (h.line, a..b)).collect() }).collect()
    }

    /// Des résultats de recherche (leurs chemins partent de la racine du projet).
    pub(super) fn multibuffer_from_hits(&mut self, title: String, items: &[crate::search::Hit]) {
        let locs = self.hit_locs(items);
        self.open_multibuffer(title, Origin::Search, locs, HashMap::new());
    }

    /// Les problèmes du panneau Problèmes (ceux que les réglages montrent).
    pub(super) fn multibuffer_from_problems(&mut self) {
        let rules = self.diag_rules();
        let heat = self.heat.current(&self.root);
        let files = self.problem_files(&rules, &heat);
        let mut locs = Vec::new();
        for (path, mut diags) in files {
            diags.sort_by_key(|d| (d.line, d.col));
            for d in diags {
                let end = d.end_line.max(d.line);
                let marks = if end == d.line && d.end_col > d.col { vec![(d.line, d.col..d.end_col)] } else { Vec::new() };
                locs.push(Loc { path: path.clone(), lines: d.line..(end + 1).min(d.line + 12), marks });
            }
        }
        if locs.is_empty() {
            self.message = Some((t("Aucun problème dans les fichiers analysés").into(), false));
            return;
        }
        self.open_multibuffer(t("Problèmes").into(), Origin::Problems, locs, HashMap::new());
    }

    /// Les modifications git non commitées : un extrait par bloc modifié, éditable, avec ses
    /// marques git dans la gouttière.
    pub(super) fn multibuffer_from_changes(&mut self) {
        use rayon::prelude::*;
        let files = self.uncommitted_files();
        if files.is_empty() {
            self.message = Some((t("Aucune modification non commitée").into(), false));
            return;
        }
        // Le texte actuel : celui de l'onglet s'il est ouvert, sinon le disque.
        let current: Vec<(PathBuf, Option<String>)> = files
            .iter()
            .map(|p| {
                let open = self.tabs.iter().find_map(|t| match t {
                    Tab::Editor(e) if e.doc.path.as_deref() == Some(p.as_path()) => Some(e.doc.rope.to_string()),
                    Tab::Multi(m) => m.own.get(p).map(|d| d.rope.to_string()),
                    _ => None,
                });
                (p.clone(), open)
            })
            .collect();
        let found: Vec<(PathBuf, Option<Arc<Vec<String>>>, Vec<Loc>)> = current
            .into_par_iter()
            .filter_map(|(path, text)| {
                let text = text.or_else(|| std::fs::read_to_string(&path).ok())?;
                let (dir, name) = (path.parent()?, path.file_name()?);
                let spec = format!("HEAD:./{}", name.to_string_lossy());
                let out = crate::platform::command("git").arg("-C").arg(dir).args(["show", &spec]).output().ok();
                let base = out.filter(|o| o.status.success()).map(|o| Arc::new(String::from_utf8_lossy(&o.stdout).split('\n').map(str::to_string).collect::<Vec<_>>()));
                let lines: Vec<&str> = text.split('\n').collect();
                let locs = match &base {
                    Some(b) => {
                        tenet_core::diff::line_changes(b, &lines).into_iter().map(|c| Loc { path: path.clone(), lines: c.lines.start..c.lines.end.max(c.lines.start + 1), marks: Vec::new() }).collect()
                    }
                    None => vec![Loc { path: path.clone(), lines: 0..lines.len().min(NEW_FILE_LINES), marks: Vec::new() }],
                };
                Some((path, base, locs))
            })
            .collect();
        let mut bases = HashMap::new();
        let mut locs = Vec::new();
        for (p, b, l) in found {
            if let Some(b) = b {
                bases.insert(p, b);
            }
            locs.extend(l);
        }
        if locs.is_empty() {
            self.message = Some((t("Aucune modification non commitée").into(), false));
            return;
        }
        self.open_multibuffer(t("Modifications non commitées").into(), Origin::Changes, locs, bases);
    }

    /// Ce que demande le multibuffer dessiné.
    pub(super) fn multi_actions(&mut self, ctx: &egui::Context, actions: Vec<multibuffer::Action>) {
        for a in actions {
            match a {
                multibuffer::Action::Open(p, line, col) => self.open(ctx, &p, Some((line, col))),
                multibuffer::Action::Menu(cmd) => self.run(ctx, cmd),
                // Des boutons de l'encart seulement.
                multibuffer::Action::Close | multibuffer::Action::ToTab => {}
            }
        }
    }

    /// Projette ce qui reste à projeter des multibuffers (avant un enregistrement).
    pub(super) fn sync_multis(&mut self) {
        if let Some(p) = &mut self.peeks.open {
            p.multi.sync(&mut TabDocs([&mut self.tabs[..], &mut []]));
        }
        for i in 0..self.tabs.len() {
            let (before, rest) = self.tabs.split_at_mut(i);
            if let Some((Tab::Multi(m), after)) = rest.split_first_mut() {
                m.sync(&mut TabDocs([before, after]));
            }
        }
    }

    /// Enregistre les documents que les multibuffers ont ouverts en arrière-plan et modifiés.
    /// Renvoie le nombre de fichiers enregistrés.
    pub(super) fn save_multi_docs(&mut self, ctx: &egui::Context) -> usize {
        self.sync_multis();
        let mut saved: Vec<(PathBuf, Language, String)> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let multis = self.tabs.iter_mut().filter_map(|t| if let Tab::Multi(m) = t { Some(&mut **m) } else { None });
        for m in multis.chain(self.peeks.open.as_mut().map(|p| &mut *p.multi)) {
            for (p, d) in m.own.iter_mut().filter(|(_, d)| d.is_dirty()) {
                match d.save() {
                    Ok(()) => saved.push((p.clone(), d.language, d.rope.to_string())),
                    Err(e) => errors.push(tr!("Échec de l'enregistrement de {} : {}", p.display(), e)),
                }
            }
        }
        for (path, lang, text) in &saved {
            crate::history::record(path, text.clone());
            self.linter.request(ctx, &self.root, path, *lang, text, Trigger::Save, &self.settings);
            self.magod.text(path, text);
            self.indexer.update_file(&self.root, path);
        }
        if !saved.is_empty() {
            self.git_status = git_status(ctx, &self.root, &self.git_status);
        }
        if let Some(e) = errors.pop() {
            self.message = Some((e, true));
        }
        saved.len()
    }

    /// Ctrl-S dans un multibuffer : tous les fichiers touchés, ouverts ou non.
    pub(super) fn save_multi(&mut self, ctx: &egui::Context) {
        let touched: Vec<PathBuf> = match self.tabs.get(self.active) {
            Some(Tab::Multi(m)) => m.buf.touched.iter().cloned().collect(),
            _ => return,
        };
        let mut n = self.save_multi_docs(ctx);
        for p in touched {
            if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_deref() == Some(p.as_path()) && e.doc.is_dirty())) {
                n += usize::from(self.save_tab(ctx, i));
            }
        }
        if !self.message.as_ref().is_some_and(|m| m.1) {
            self.message = Some((tr!("Enregistré : {} fichier(s)", n), false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::bench::Harness;
    use super::*;
    use egui::{Key, Modifiers};
    use std::time::Duration;

    /// Le multibuffer d'une recherche, piloté comme dans l'application : ouvert depuis l'onglet
    /// de résultats, une frappe au clavier dans un extrait va dans le fichier (non ouvert), une
    /// ligne de plus décale l'extrait suivant, Ctrl-S enregistre, et le fichier ouvert ensuite
    /// reprend le document.
    #[test]
    fn search_results_become_an_editable_multibuffer() {
        let dir = std::env::temp_dir().join(format!("tenet-multibuffer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body = |tag: &str| (0..60).map(|i| if i == 10 || i == 40 { format!("let {tag}_needle_{i} = {i};") } else { format!("// {tag} {i}") }).collect::<Vec<_>>().join("\n") + "\n";
        let (a, b) = (dir.join("a.rs"), dir.join("b.rs"));
        std::fs::write(&a, body("a")).unwrap();
        std::fs::write(&b, body("b")).unwrap();
        let mut h = Harness::new(&dir, None);
        let ctx = h.ctx.clone();
        h.app.start_grep(&ctx, "needle".into(), None, false, None, None);
        h.settle(Duration::from_secs(10));
        let idx = h.app.active;
        assert!(matches!(h.app.tabs.get(idx), Some(Tab::Search(_))));
        h.cmd(Cmd::OpenMultibuffer);
        // Les fichiers sont lus sur un autre fil : l'onglet s'ouvre à leur arrivée.
        let start = std::time::Instant::now();
        while !matches!(h.app.tabs.get(h.app.active), Some(Tab::Multi(_))) && start.elapsed() < Duration::from_secs(10) {
            h.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(5));
        }
        h.settle(Duration::from_secs(2));
        let Some(Tab::Multi(m)) = h.app.tabs.get(h.app.active) else { panic!("pas de multibuffer : {:?}", h.app.message) };
        // Deux fichiers, deux extraits chacun (lignes 10 et 40, loin l'une de l'autre).
        assert_eq!(m.buf.excerpts.len(), 4, "{:?}", m.buf.excerpts.iter().map(|e| (e.path.clone(), e.lines.clone())).collect::<Vec<_>>());
        let ctxl = h.app.settings.multibuffer_context_lines;
        assert_eq!(m.buf.excerpts[0].lines, 10 - ctxl..11 + ctxl);
        assert!(m.own.contains_key(&a) || m.own.contains_key(&b), "fichiers ouverts en arrière-plan");
        let first = m.buf.excerpts[0].path.clone();
        // Le premier extrait a le clavier : on va au bout de sa ligne de résultat et on tape.
        h.frame(Vec::new());
        assert_eq!(h.app.tabs.get(h.app.active).and_then(|t| if let Tab::Multi(m) = t { m.buf.focused() } else { None }), Some(0), "le premier extrait n'a pas le clavier");
        h.keys(Key::ArrowDown, Modifiers::NONE, ctxl);
        h.key(Key::End, Modifiers::NONE);
        h.text(" // ok");
        h.key(Key::Enter, Modifiers::NONE);
        h.text("added();");
        h.frame(Vec::new());
        let Some(Tab::Multi(m)) = h.app.tabs.get_mut(h.app.active) else { panic!() };
        let doc = m.own.get(&first).expect("document en arrière-plan");
        assert_eq!(doc.line_text(10), format!("let {}_needle_10 = 10; // ok", if first == a { "a" } else { "b" }));
        assert_eq!(doc.line_text(11).trim(), "added();");
        // L'extrait suivant du même fichier a glissé d'une ligne.
        assert_eq!(m.buf.excerpts[1].path, first);
        assert_eq!(m.buf.excerpts[1].lines, 41 - ctxl..42 + ctxl);
        // Ctrl-S : sur le disque.
        h.key(Key::S, Modifiers::COMMAND);
        let disk = std::fs::read_to_string(&first).unwrap();
        assert!(disk.contains("needle_10 = 10; // ok\n"), "{disk}");
        // Le fichier ouvert dans un onglet reprend le document du multibuffer.
        h.open(&first);
        let Some(Tab::Multi(m)) = h.app.tabs.iter().find(|t| matches!(t, Tab::Multi(_))) else { panic!() };
        assert!(!m.own.contains_key(&first));
        // Une frappe dans le multibuffer va maintenant dans l'onglet.
        let mi = h.app.tabs.iter().position(|t| matches!(t, Tab::Multi(_))).unwrap();
        h.app.active = mi;
        if let Some(Tab::Multi(m)) = h.app.tabs.get_mut(mi) {
            let e = &mut m.buf.excerpts[1];
            let p = e.doc.pos(e.anchor - e.lines.start, 0);
            e.doc.set_cursor(p, false);
            e.doc.type_text("X");
        }
        h.frame(Vec::new());
        let tab = h.app.tabs.iter().find_map(|t| if let Tab::Editor(e) = t { (e.doc.path.as_deref() == Some(first.as_path())).then_some(e) } else { None }).expect("onglet");
        assert!(tab.doc.line_text(41).starts_with("Xlet "), "{}", tab.doc.line_text(41));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Curseurs multiples d'un fichier à l'autre, au clavier et à la souris ; et défilement
    /// vers la droite d'un extrait trop large.
    #[test]
    fn cursors_across_the_excerpts() {
        let dir = std::env::temp_dir().join(format!("tenet-multibuffer-cursors-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        std::fs::write(&a, format!("needle a {}\n", "long ".repeat(120))).unwrap();
        std::fs::write(&b, "needle b\n").unwrap();
        let mut h = Harness::new(&dir, None);
        let loc = |p: &PathBuf| Loc { path: p.clone(), lines: 0..1, marks: Vec::new() };
        h.app.open_multibuffer("t".into(), Origin::Search, vec![loc(&a), loc(&b)], HashMap::new());
        let start = std::time::Instant::now();
        while !matches!(h.app.tabs.get(h.app.active), Some(Tab::Multi(_))) && start.elapsed() < Duration::from_secs(10) {
            h.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..4 {
            h.frame(Vec::new());
        }
        fn multi(h: &mut Harness) -> &mut MultiTab {
            let i = h.app.active;
            let Some(Tab::Multi(m)) = h.app.tabs.get_mut(i) else { panic!("pas de multibuffer") };
            m
        }
        let texts = |h: &mut Harness| {
            let m = multi(h);
            let t = |p: &PathBuf| m.own[p].line_text(0).chars().take(12).collect::<String>().trim_end().to_string();
            (t(&a), t(&b))
        };
        // F4 deux fois : le mot, puis celui de l'autre fichier ; la saisie va dans les deux.
        h.key(Key::F4, Modifiers::NONE);
        h.key(Key::F4, Modifiers::NONE);
        assert_eq!(multi(&mut h).buf.shared_count(), (2, 2));
        h.text("pin");
        assert_eq!(texts(&mut h), ("pin a long l".into(), "pin b".into()));
        h.key(Key::Backspace, Modifiers::NONE);
        assert_eq!(texts(&mut h), ("pi a long lo".into(), "pi b".into()));
        // Échap : un seul curseur ; la saisie ne va plus que dans son extrait.
        h.key(Key::Escape, Modifiers::NONE);
        h.frame(Vec::new());
        assert!(!multi(&mut h).buf.grouped());
        h.text("!");
        assert_eq!(texts(&mut h), ("pi a long lo".into(), "pi! b".into()));
        h.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(texts(&mut h).1, "pi b");
        // Ctrl-Z ensuite : la saisie commune, partout.
        h.key(Key::Z, Modifiers::COMMAND);
        h.key(Key::Z, Modifiers::COMMAND);
        assert_eq!(texts(&mut h), ("needle a lon".into(), "needle b".into()));
        // Un clic simple arrête ; Alt-clic dans l'autre extrait réunit les deux.
        let spot = |h: &mut Harness, i: usize| multi(h).buf.excerpts[i].view.spots.0;
        let (pa, pb) = (spot(&mut h, 0), spot(&mut h, 1));
        h.click(pa);
        assert!(!multi(&mut h).buf.grouped());
        assert_eq!(multi(&mut h).buf.focused(), Some(0));
        h.move_to(pb);
        h.frame(vec![egui::Event::ModifiersChanged(Modifiers::ALT)]);
        for pressed in [true, false] {
            h.frame(vec![egui::Event::PointerButton { pos: pb, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::ALT }]);
        }
        h.frame(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
        assert_eq!(multi(&mut h).buf.shared_count(), (2, 2));
        h.key(Key::Home, Modifiers::NONE);
        h.text(">");
        assert_eq!(texts(&mut h), (">needle a lo".into(), ">needle b".into()));
        // La palette : toutes les occurrences, puis une commande d'édition, dans les deux.
        h.key(Key::ArrowRight, Modifiers::NONE);
        h.cmd(Cmd::AllOccurrences);
        h.cmd(Cmd::ToggleCase);
        assert_eq!(texts(&mut h), (">NEEDLE a lo".into(), ">NEEDLE b".into()));
        h.click(pb);
        assert!(!multi(&mut h).buf.grouped());
        // Maj-molette sur l'extrait trop large : il défile vers la droite.
        h.move_to(pa);
        assert_eq!(multi(&mut h).buf.excerpts[0].view.scroll_x(), 0.0);
        h.frame(vec![egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, -2.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: Modifiers::SHIFT }]);
        let x = multi(&mut h).buf.excerpts[0].view.scroll_x();
        assert!(x > 0.0, "molette : {x}");
        // La barre fine, sous le cadre : cliquée vers la droite, elle y mène.
        let lane = multi(&mut h).buf.excerpts[0].view.spots.1;
        h.move_to(lane);
        let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        h.frame(vec![press(lane, true)]);
        h.move_to(lane - vec2(20.0, 0.0));
        h.frame(vec![press(lane - vec2(20.0, 0.0), false)]);
        let y = multi(&mut h).buf.excerpts[0].view.scroll_x();
        assert!(y > x, "barre : {y} après {x}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Depuis la fenêtre de recherche, au raccourci et au bouton : le multibuffer s'ouvre avec
    /// tous les résultats, sans onglet de résultats.
    #[test]
    fn the_search_window_opens_a_multibuffer() {
        let dir = std::env::temp_dir().join(format!("tenet-multibuffer-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "one needle\n").unwrap();
        std::fs::write(dir.join("b.txt"), "x\nneedle needle\n").unwrap();
        let mut h = Harness::new(&dir, None);
        for button in [false, true] {
            h.cmd(Cmd::FindInProject);
            h.text("needle");
            if button {
                let start = std::time::Instant::now();
                while !matches!(&h.app.overlay, Overlay::FindFiles(f) if f.done()) && start.elapsed() < Duration::from_secs(10) {
                    h.frame(Vec::new());
                    std::thread::sleep(Duration::from_millis(5));
                }
                h.frame(Vec::new());
                let r = h.ctx.read_response(egui::Id::unique("ff-multi")).expect("bouton").rect;
                h.click(r.center());
            } else {
                // Aussitôt la frappe finie : il attend la fin de la recherche.
                h.key(Key::M, Modifiers::COMMAND | Modifiers::ALT | Modifiers::SHIFT);
            }
            let start = std::time::Instant::now();
            while !matches!(h.app.tabs.get(h.app.active), Some(Tab::Multi(_))) && start.elapsed() < Duration::from_secs(10) {
                h.frame(Vec::new());
                std::thread::sleep(Duration::from_millis(5));
            }
            let Some(Tab::Multi(m)) = h.app.tabs.get(h.app.active) else { panic!("pas de multibuffer (bouton : {button})") };
            assert_eq!(m.buf.excerpts.iter().map(|e| e.marks.len()).collect::<Vec<_>>(), vec![1, 2]);
            assert!(matches!(h.app.overlay, Overlay::None), "la fenêtre reste ouverte");
            assert!(!h.app.tabs.iter().any(|t| matches!(t, Tab::Search(_))));
            h.app.tabs.clear();
            h.app.active = 0;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Les modifications git non commitées : un extrait par bloc, avec la base HEAD pour les
    /// marques de la gouttière.
    #[test]
    fn uncommitted_changes_become_hunks() {
        let dir = std::env::temp_dir().join(format!("tenet-multibuffer-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("c.txt");
        let lines: Vec<String> = (0..60).map(|i| format!("line {i}")).collect();
        std::fs::write(&f, lines.join("\n") + "\n").unwrap();
        let git = |args: &[&str]| crate::platform::command("git").arg("-C").arg(&dir).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).output().unwrap();
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "x"]);
        let mut changed = lines.clone();
        changed[20] = "changed 20".into();
        changed[50] = "changed 50".into();
        std::fs::write(&f, changed.join("\n") + "\n").unwrap();
        let mut h = Harness::new(&dir, None);
        h.settle(Duration::from_secs(5));
        h.cmd(Cmd::MultibufferChanges);
        // Les fichiers sont lus sur un autre fil : l'onglet s'ouvre à leur arrivée.
        let start = std::time::Instant::now();
        while !matches!(h.app.tabs.get(h.app.active), Some(Tab::Multi(_))) && start.elapsed() < Duration::from_secs(10) {
            h.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(5));
        }
        let Some(Tab::Multi(m)) = h.app.tabs.get(h.app.active) else { panic!("pas de multibuffer : {:?}", h.app.message) };
        let c = h.app.settings.multibuffer_context_lines;
        assert_eq!(m.buf.excerpts.iter().map(|e| e.lines.clone()).collect::<Vec<_>>(), vec![20 - c..21 + c, 50 - c..51 + c]);
        assert!(m.bases.contains_key(&f));
        h.frame(Vec::new());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un bloc git de 7 lignes ajoutées au milieu d'un fichier de 158 lignes : l'extrait (11
    /// lignes) est dessiné en entier, le premier a le clavier, et le suivant commence après lui.
    #[test]
    fn a_focused_first_excerpt_draws_all_its_lines() {
        let dir = std::env::temp_dir().join(format!("tenet-multibuffer-draw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (f, g) = (dir.join("Dockerfile"), dir.join("docker-compose.dev.yml"));
        let lines: Vec<String> = (0..151).map(|i| format!("RUN echo {i}")).collect();
        std::fs::write(&f, lines.join("\n") + "\n").unwrap();
        std::fs::write(&g, "services:\n  app:\n    image: x\n").unwrap();
        let git = |args: &[&str]| crate::platform::command("git").arg("-C").arg(&dir).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args).output().unwrap();
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "x"]);
        let mut changed = lines.clone();
        for k in 0..7 {
            changed.insert(131 + k, format!("ENV ADDED_{k}=1"));
        }
        std::fs::write(&f, changed.join("\n") + "\n").unwrap();
        std::fs::write(&g, "services:\n  app:\n    image: y\n").unwrap();
        let mut h = Harness::new(&dir, None);
        h.settle(Duration::from_secs(5));
        h.cmd(Cmd::MultibufferChanges);
        // Les fichiers sont lus sur un autre fil : l'onglet s'ouvre à leur arrivée.
        let start = std::time::Instant::now();
        while !matches!(h.app.tabs.get(h.app.active), Some(Tab::Multi(_))) && start.elapsed() < Duration::from_secs(10) {
            h.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..4 {
            h.frame(Vec::new());
        }
        let Some(Tab::Multi(m)) = h.app.tabs.get(h.app.active) else { panic!("pas de multibuffer : {:?}", h.app.message) };
        let e = &m.buf.excerpts[0];
        assert_eq!(e.path, f);
        assert_eq!(e.lines.len(), 11, "{:?}", e.lines);
        assert_eq!(m.buf.focused(), Some(0));
        assert_eq!(e.view.drawn_lines, 11, "lignes dessinées du premier extrait");
        let e2 = &m.buf.excerpts[1];
        assert_eq!(e2.view.drawn_lines, e2.doc.len_lines(), "lignes dessinées du second extrait");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod message_tests {
    use super::super::bench::Harness;
    use crate::app::Unread;

    /// Un clic sur la bulle du pied de fenêtre ouvre le panneau des messages, qui reste
    /// ouvert (le clic qui l'ouvre n'est pas un « clic ailleurs ») ; un second le referme. Les
    /// messages remplacés restent dans l'historique.
    #[test]
    fn a_click_on_the_footer_message_opens_the_panel() {
        let dir = std::env::temp_dir().join(format!("tenet-msg-panel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = Harness::new(&dir, None);
        // L'indexation finie : ses messages n'arrivent plus au milieu du test.
        h.settle(std::time::Duration::from_secs(10));
        h.app.message = Some(("premier".into(), false));
        h.frame(Vec::new());
        h.app.message = Some(("The following paths are ignored:\nbatches".into(), true));
        h.frame(Vec::new());
        let screen = h.ctx.content_rect();
        assert_eq!(h.app.unread, Unread::Error, "la bulle est allumée");
        let at = h.app.message_hit.center();
        h.click(at);
        for _ in 0..5 {
            h.frame(Vec::new());
        }
        assert!(h.app.message_open, "panneau refermé aussitôt");
        assert_eq!(h.app.unread, Unread::None, "tout est lu");
        assert_eq!(h.app.message_log.iter().map(|m| m.1.as_str()).collect::<Vec<_>>(), vec!["premier", "The following paths are ignored:\nbatches"]);
        h.click(at);
        h.frame(Vec::new());
        assert!(!h.app.message_open);
        // La même erreur qui revient rallume la bulle, sans doublon dans la liste ; un simple
        // message l'allume sans passer pour une erreur, ni cacher celle qui n'est pas lue.
        h.app.message = Some(("The following paths are ignored:\nbatches".into(), true));
        h.frame(Vec::new());
        assert_eq!((h.app.unread, h.app.message_log.len()), (Unread::Error, 2));
        h.app.message = Some(("copié".into(), false));
        h.frame(Vec::new());
        assert_eq!(h.app.unread, Unread::Error);
        h.click(at);
        h.click(at);
        h.app.message = Some(("copié encore".into(), false));
        h.frame(Vec::new());
        assert_eq!(h.app.unread, Unread::Message);
        assert!((h.app.message_hit.center() - at).length() < 1.0, "la bulle ne bouge pas");
        // Ouvert, puis un clic dans l'éditeur le referme.
        h.click(at);
        h.click(egui::pos2(screen.center().x, screen.center().y));
        h.frame(Vec::new());
        assert!(!h.app.message_open);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod project_picker_tests {
    use std::path::PathBuf;

    /// Le sélecteur de projets cherche aussi là où sont les projets récents, dossiers cachés
    /// compris (`devs/.secondary/cream` : `.secondary` et `devs`), jamais tout le dossier
    /// personnel ni les dossiers temporaires ; le chemin tapé montre les dossiers cachés après
    /// les autres.
    #[test]
    fn hidden_project_folders_are_found() {
        let home = crate::platform::home().unwrap();
        let dir = home.join(format!(".cache/tenet-bases-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["devs/.secondary/cream/.git", "devs/.secondary/other/.git", "devs/visible"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let recent = vec![dir.join("devs/.secondary/cream"), home.clone(), std::env::temp_dir().join("x/y")];
        let bases = super::super::project_bases(&recent, &recent[0]);
        assert!(bases.contains(&dir.join("devs")), "{bases:?}");
        assert!(!bases.contains(&dir.join("devs/.secondary")), "{bases:?}");
        assert!(bases.iter().all(|b| !home.starts_with(b) && !b.starts_with(std::env::temp_dir())), "{bases:?}");
        let listed: Vec<PathBuf> = super::super::path_candidates(&format!("{}/", dir.join("devs").display()));
        let names: Vec<String> = listed.iter().skip(1).map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, vec![".secondary", "visible"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod project_browse_tests {
    use super::super::bench::Harness;
    use super::super::Overlay;
    use crate::commands::Cmd;
    use egui::{Key, Modifiers};

    /// Ctrl-O dans le sélecteur de projet : l'arbre des dossiers de Tenet, pas le dialogue du
    /// système. Le champ a le focus : on efface, on tape « .se », Tab complète le dossier
    /// caché, « cr » + Tab, Entrée ouvre le projet.
    #[test]
    fn browse_into_a_hidden_folder_and_open_it() {
        let dir = std::env::temp_dir().join(format!("tenet-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["devs/current", "devs/.secondary/cream", "devs/visible"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let dir = dir.canonicalize().unwrap();
        let mut h = Harness::new(&dir.join("devs/current"), None);
        h.cmd(Cmd::OpenProject);
        h.key(Key::O, Modifiers::COMMAND);
        assert!(matches!(h.app.overlay, Overlay::Folders(_)), "pas l'arbre des dossiers");
        h.frame(Vec::new());
        h.keys(Key::Backspace, Modifiers::NONE, "current/".len());
        h.text(".se");
        h.key(Key::Tab, Modifiers::NONE);
        h.text("cr");
        h.key(Key::Tab, Modifiers::NONE);
        h.key(Key::Enter, Modifiers::NONE);
        for _ in 0..20 {
            h.frame(Vec::new());
        }
        assert_eq!(h.app.root, dir.join("devs/.secondary/cream"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
