//! Git avancé dans l'application : rebase interactif, cherry-pick, revert (depuis le journal ou
//! la fenêtre git), le bandeau d'une opération arrêtée (« Continuer », « Passer »,
//! « Abandonner »), la mise de côté (shelve) et le choix des blocs à valider.

use super::*;
use crate::gitops::{Base, Next, Op, OpState};
use crate::logview::LogRequest;
use crate::rebaseview::{Outcome, RebaseDialog};
use crate::shelfview::{HunkPicker, ListOutcome, PickDialog, PickMode, PickOutcome, ShelfList};

impl App {
    /// Les fichiers modifiés (hors conflits) et ceux cochés pour le commit.
    fn changed_files(&self) -> (PathBuf, Vec<(String, PathBuf)>, HashSet<PathBuf>) {
        let st = self.git_status.lock().unwrap().clone();
        let (top, files) = st.map(|s| (s.top, s.files)).unwrap_or_default();
        let top = if top.as_os_str().is_empty() { self.git_top() } else { top };
        let files: Vec<(String, PathBuf)> = files.into_iter().filter(|(c, _)| !is_conflict(c)).collect();
        let on = files.iter().filter(|(c, r)| self.commit_checked(c, r)).map(|(_, r)| r.clone()).collect();
        (top, files, on)
    }

    /// « Mettre de côté » : les fichiers cochés pour le commit (et leurs blocs), ou ce fichier.
    pub(super) fn open_shelve(&mut self, ctx: &egui::Context, only: Option<PathBuf>) {
        let (top, files, mut on) = self.changed_files();
        if files.is_empty() {
            self.message = Some((t("Aucune modification à mettre de côté").into(), true));
            return;
        }
        let mut open = HashSet::new();
        if let Some(p) = only {
            on = [p.clone()].into_iter().collect();
            open.insert(p);
        }
        self.save_all(ctx);
        let picker = HunkPicker::new(ctx, &top, files, on, self.commit_hunks.clone(), open);
        self.overlay = Overlay::HunkPick(Box::new(PickDialog::new(PickMode::Shelve, picker)));
    }

    /// Les blocs à valider : ce fichier déplié, les autres comme dans la zone de validation.
    pub(super) fn open_commit_hunks(&mut self, ctx: &egui::Context, rel: &Path) {
        let (top, files, mut on) = self.changed_files();
        on.insert(rel.to_path_buf());
        self.save_all(ctx);
        let picker = HunkPicker::new(ctx, &top, files, on, self.commit_hunks.clone(), [rel.to_path_buf()].into_iter().collect());
        self.overlay = Overlay::HunkPick(Box::new(PickDialog::new(PickMode::Commit, picker)));
    }

    pub(super) fn open_shelf_list(&mut self, ctx: &egui::Context) {
        let top = self.git_top();
        self.overlay = Overlay::Shelf(Box::new(ShelfList::new(ctx, &top)));
    }

    /// Les fenêtres git avancées ; vrai si l'une est ouverte (elle a pris l'image).
    pub(super) fn git_overlay(&mut self, ctx: &egui::Context) -> bool {
        match &mut self.overlay {
            Overlay::Rebase(d) => match d.show(ctx) {
                Outcome::Start => {
                    let (top, base, items) = (d.top.clone(), d.base.clone(), d.items.clone());
                    self.overlay = Overlay::None;
                    self.save_all(ctx);
                    self.start_git(crate::gitops::rebase(ctx, &top, base, items));
                }
                Outcome::Cancel => self.overlay = Overlay::None,
                Outcome::None => {}
            },
            Overlay::HunkPick(d) => match d.show(ctx) {
                PickOutcome::Done => {
                    let Overlay::HunkPick(d) = std::mem::replace(&mut self.overlay, Overlay::None) else { return true };
                    match d.mode {
                        PickMode::Shelve => {
                            let top = self.git_top();
                            let sels = d.picker.sels();
                            // Ce qui part de côté ne reste pas coché pour le commit.
                            for s in &sels {
                                self.commit_hunks.remove(&s.path);
                            }
                            self.start_git(crate::shelf::shelve(ctx, &top, d.name.clone(), sels));
                        }
                        PickMode::Commit => self.keep_hunk_choice(&d.picker),
                    }
                }
                PickOutcome::Cancel => self.overlay = Overlay::None,
                PickOutcome::None => {}
            },
            Overlay::Shelf(l) => {
                let top = l.top.clone();
                match l.show(ctx) {
                    ListOutcome::None => {}
                    ListOutcome::Close => self.overlay = Overlay::None,
                    ListOutcome::Unshelve { id, only } => {
                        self.save_all(ctx);
                        let remove = self.settings.shelf_remove_applied;
                        self.start_git(crate::shelf::unshelve(ctx, &top, id, only, remove));
                    }
                    ListOutcome::Delete(id) => {
                        match crate::shelf::delete_now(&top, &id) {
                            Ok(m) => self.message = Some((m, false)),
                            Err(e) => self.message = Some((e, true)),
                        }
                        l.reload(ctx);
                    }
                    ListOutcome::StashApply(id, pop) => {
                        self.save_all(ctx);
                        self.start_git(crate::git::stash_apply(ctx, &top, id, pop));
                    }
                    ListOutcome::StashDrop(id) => self.start_git(crate::shelf::stash_drop(ctx, &top, id)),
                }
            }
            _ => return false,
        }
        true
    }

    /// Le choix de la fenêtre des blocs devient celui de la zone de validation.
    pub(super) fn keep_hunk_choice(&mut self, p: &HunkPicker) {
        let files = self.git_status.lock().unwrap().as_ref().map(|s| s.files.clone()).unwrap_or_default();
        for f in &p.diffs {
            let state = p.state(f);
            let code = files.iter().find(|(_, r)| *r == f.path).map_or(String::new(), |(c, _)| c.clone());
            self.set_commit_checked(&code, &f.path, state != Some(false));
            match p.exclude.get(&f.path) {
                Some(x) if state.is_none() => {
                    self.commit_hunks.insert(f.path.clone(), x.clone());
                }
                _ => {
                    self.commit_hunks.remove(&f.path);
                }
            }
        }
    }

    /// Une opération git est finie : conflits à résoudre, journal et mises de côté à relire.
    pub(super) fn git_job_done(&mut self, ctx: &egui::Context, kind: crate::git::JobKind) {
        use crate::git::JobKind;
        if !matches!(kind, JobKind::Sequence | JobKind::Shelve | JobKind::Stash) {
            return;
        }
        let top = self.git_top();
        for tab in &mut self.tabs {
            if let Tab::Log(l) = tab {
                l.reload(ctx);
            }
        }
        if let Overlay::Shelf(l) = &mut self.overlay {
            l.reload(ctx);
        }
        // Conflits : la vue des modifications, et la fusion du premier fichier.
        let conflicts = crate::gitops::conflicts(&top);
        if let Some(first) = conflicts.first() {
            if let Overlay::Shelf(_) = self.overlay {
                self.overlay = Overlay::None;
            }
            if self.side_view != SideView::Changes || !self.show_tree {
                self.set_side_view(ctx, SideView::Changes);
            }
            self.open_merge(&top.join(first));
        }
    }

    /// Le menu d'un commit du journal.
    pub(super) fn log_git_request(&mut self, ctx: &egui::Context, top: &Path, r: LogRequest) {
        match r {
            LogRequest::Rebase(h) => self.overlay = Overlay::Rebase(Box::new(RebaseDialog::new(ctx, top, Base::From(h)))),
            LogRequest::CherryPick(v) => {
                self.save_all(ctx);
                self.start_git(crate::gitops::cherry_pick(ctx, top, v));
            }
            LogRequest::Revert(h) => {
                self.save_all(ctx);
                self.start_git(crate::gitops::revert(ctx, top, h));
            }
        }
    }

    /// Continuer, passer ou abandonner l'opération arrêtée.
    pub(super) fn git_next(&mut self, ctx: &egui::Context, n: Next) {
        let top = self.git_top();
        if crate::gitops::op_state(&top).is_none() {
            self.message = Some((t("Aucun rebase ni cherry-pick en cours").into(), true));
            return;
        }
        self.save_all(ctx);
        self.start_git(crate::gitops::next(ctx, &top, n));
    }

    /// Le bandeau d'une opération arrêtée, en haut de la vue des modifications.
    pub(super) fn op_banner(&mut self, ctx: &egui::Context, ui: &mut Ui, op: &OpState, conflicts: usize) {
        let kind = op.op.unwrap_or(Op::Rebase);
        let color = if conflicts > 0 { theme::DANGER } else { theme::WARNING };
        let mut next = None;
        ui.add_space(4.0);
        egui::Frame::new().fill(theme::mix(theme::SOLID, color, 0.12)).stroke(Stroke::new(1.0, color.gamma_multiply(0.5))).corner_radius(7).inner_margin(egui::Margin::symmetric(10, 8)).outer_margin(egui::Margin::symmetric(8, 0)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut title = kind.label().to_string();
            if op.total > 0 {
                title.push_str(&format!(" ({}/{})", op.step, op.total));
            }
            ui.label(RichText::new(title).font(widgets::semibold(12.5)).color(color));
            let detail = if conflicts > 0 {
                tr!("{} fichier(s) en conflit : clic pour résoudre, puis « Continuer »", conflicts)
            } else if op.editing {
                tr!("Arrêté sur {} : modifiez le commit (« Modifier le dernier commit »), puis « Continuer »", op.at)
            } else {
                t("Conflits résolus : « Continuer » termine l'opération").to_string()
            };
            ui.label(RichText::new(detail).size(11.5).color(theme::MUTED));
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let busy = self.git_job.is_some();
                let b = |text: &str, main: bool| egui::Button::new(RichText::new(text).size(12.0).color(if main { Color32::WHITE } else { theme::TEXT })).fill(if main { theme::ACCENT } else { theme::RAISE }).corner_radius(5.0);
                if ui.add_enabled(!busy && conflicts == 0, b(t("Continuer"), true)).on_hover_text(commands::with_keys(t("Continuer le rebase ou le cherry-pick"), Cmd::GitContinue)).clicked() {
                    next = Some(Next::Continue);
                }
                if kind != Op::Merge && ui.add_enabled(!busy, b(t("Passer ce commit"), false)).clicked() {
                    next = Some(Next::Skip);
                }
                if ui.add_enabled(!busy, b(t("Abandonner"), false)).on_hover_text(commands::with_keys(t("Abandonner le rebase ou le cherry-pick"), Cmd::GitAbort)).clicked() {
                    next = Some(Next::Abort);
                }
            });
        });
        ui.add_space(4.0);
        if let Some(n) = next {
            self.git_next(ctx, n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::bench::Harness;
    use super::*;
    use crate::git::run;
    use std::time::Duration;

    fn wait_job(h: &mut Harness) {
        for _ in 0..500 {
            h.frame(Vec::new());
            if h.app.git_job.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("opération git sans fin");
    }

    fn settle_status(h: &mut Harness) {
        h.app.refresh_git(&h.ctx.clone());
        for _ in 0..300 {
            h.frame(Vec::new());
            if h.app.git_status.lock().unwrap().as_ref().is_some_and(|s| !s.top.as_os_str().is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Le journal demande un rebase : la fenêtre s'ouvre avec les commits ; réordonnés,
    /// un squash, « Lancer » : le dépôt suit le plan. Puis un cherry-pick en conflit : le
    /// bandeau, la vue de fusion, et « Abandonner ».
    #[test]
    fn rebase_window_and_conflict_banner() {
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        let d = crate::gitops::tests::repo("ui");
        crate::gitops::tests::commit(&d, "a.txt", "a\n", "init");
        crate::gitops::tests::commit(&d, "b.txt", "b\n", "B");
        crate::gitops::tests::commit(&d, "c.txt", "c\n", "C");
        let mut h = Harness::new(&d, None);
        let ctx = h.ctx.clone();
        h.cmd(Cmd::GitLog);
        h.settle(Duration::from_secs(5));
        let b = run(&d, &["rev-parse", "HEAD~1"]).unwrap().trim().to_string();
        let top = d.clone();
        h.app.log_git_request(&ctx, &top, LogRequest::Rebase(b));
        for _ in 0..300 {
            h.frame(Vec::new());
            if matches!(&h.app.overlay, Overlay::Rebase(r) if r.items.len() == 2) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let Overlay::Rebase(r) = &mut h.app.overlay else { panic!("pas de fenêtre de rebase") };
        assert_eq!(r.items.iter().map(|i| i.subject.as_str()).collect::<Vec<_>>(), ["B", "C"]);
        // Alt-↓ sur B : C passe devant ; puis « s » sur B (second) : fondu dans C.
        h.key(Key::ArrowDown, Modifiers::ALT);
        h.key(Key::S, Modifiers::NONE);
        let Overlay::Rebase(r) = &h.app.overlay else { panic!("fenêtre fermée") };
        assert_eq!(r.items.iter().map(|i| (i.subject.as_str(), i.action)).collect::<Vec<_>>(), [("C", crate::gitops::Action::Pick), ("B", crate::gitops::Action::Squash)]);
        assert_eq!(r.items[1].message, "C\n\nB");
        h.key(Key::Enter, Modifiers::COMMAND);
        assert!(matches!(h.app.overlay, Overlay::None));
        wait_job(&mut h);
        assert_eq!(run(&d, &["log", "--format=%s"]).unwrap(), "C\ninit\n");
        assert_eq!(run(&d, &["log", "-1", "--format=%B"]).unwrap().trim(), "C\n\nB");
        // Cherry-pick en conflit.
        run(&d, &["switch", "-qc", "topic", "HEAD~1"]).unwrap();
        crate::gitops::tests::commit(&d, "a.txt", "topic\n", "T");
        let t_hash = run(&d, &["rev-parse", "HEAD"]).unwrap().trim().to_string();
        run(&d, &["switch", "-q", "main"]).unwrap();
        crate::gitops::tests::commit(&d, "a.txt", "main\n", "M");
        h.app.log_git_request(&ctx, &top, LogRequest::CherryPick(vec![t_hash]));
        wait_job(&mut h);
        assert!(h.app.message.as_ref().is_some_and(|m| m.1), "un échec annoncé");
        assert!(matches!(h.app.tabs.get(h.app.active), Some(Tab::Merge(_))), "la vue de fusion s'ouvre");
        settle_status(&mut h);
        for _ in 0..300 {
            h.frame(Vec::new());
            if h.app.git_status.lock().unwrap().as_ref().is_some_and(|s| s.op.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(h.app.git_status.lock().unwrap().as_ref().and_then(|s| s.op.clone()).and_then(|o| o.op), Some(Op::CherryPick));
        h.cmd(Cmd::GitAbort);
        wait_job(&mut h);
        assert!(crate::gitops::op_state(&d).is_none());
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "main\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Mettre de côté un bloc depuis la fenêtre, puis le réappliquer depuis la liste ; et
    /// choisir les blocs à valider.
    #[test]
    fn shelve_window_then_shelf_list() {
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        let d = crate::gitops::tests::repo("ui-shelf");
        let text: String = (1..=40).map(|i| format!("ligne {i}\n")).collect();
        crate::gitops::tests::commit(&d, "f.txt", &text, "init");
        let edited = text.replace("ligne 3\n", "trois\n").replace("ligne 35\n", "trente-cinq\n");
        std::fs::write(d.join("f.txt"), &edited).unwrap();
        let mut h = Harness::new(&d, None);
        let ctx = h.ctx.clone();
        settle_status(&mut h);
        h.cmd(Cmd::GitShelve);
        let Overlay::HunkPick(p) = &mut h.app.overlay else { panic!("pas de fenêtre de mise de côté") };
        assert_eq!(p.mode, PickMode::Shelve);
        for _ in 0..300 {
            h.frame(Vec::new());
            if matches!(&h.app.overlay, Overlay::HunkPick(p) if p.picker.loaded()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let Overlay::HunkPick(p) = &mut h.app.overlay else { panic!("fenêtre fermée") };
        assert_eq!(p.picker.diffs.len(), 1);
        let first = p.picker.diffs[0].hunks[0].id();
        p.picker.toggle_hunk(Path::new("f.txt"), first);
        p.name = "second bloc".into();
        h.key(Key::Enter, Modifiers::COMMAND);
        wait_job(&mut h);
        assert_eq!(std::fs::read_to_string(d.join("f.txt")).unwrap(), text.replace("ligne 3\n", "trois\n"));
        // La liste : la mise de côté, réappliquée.
        h.cmd(Cmd::GitShelf);
        h.frame(Vec::new());
        let Overlay::Shelf(l) = &h.app.overlay else { panic!("pas de liste") };
        assert_eq!(l.shelves.len(), 1);
        assert_eq!(l.shelves[0].name, "second bloc");
        let id = l.shelves[0].id.clone();
        let top = d.clone();
        h.app.start_git(crate::shelf::unshelve(&ctx, &top, id, None, true));
        wait_job(&mut h);
        assert_eq!(std::fs::read_to_string(d.join("f.txt")).unwrap(), edited);
        let Overlay::Shelf(l) = &h.app.overlay else { panic!("liste fermée") };
        assert!(l.shelves.is_empty(), "relue après la réapplication");
        h.app.overlay = Overlay::None;
        // Blocs à valider : le second écarté, le fichier coché en partie.
        settle_status(&mut h);
        h.app.open_commit_hunks(&ctx, Path::new("f.txt"));
        for _ in 0..300 {
            h.frame(Vec::new());
            if matches!(&h.app.overlay, Overlay::HunkPick(p) if p.picker.loaded()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let Overlay::HunkPick(p) = &mut h.app.overlay else { panic!("pas de fenêtre des blocs") };
        let second = p.picker.diffs[0].hunks[1].id();
        p.picker.toggle_hunk(Path::new("f.txt"), second);
        h.key(Key::Enter, Modifiers::COMMAND);
        assert_eq!(h.app.commit_hunks.get(Path::new("f.txt")).map(|x| x.len()), Some(1));
        let _ = std::fs::remove_dir_all(&d);
    }
}
