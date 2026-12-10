//! Split into files (42-split-combine.js): the rows shown, one file per value
//! of a column (per agency, per month…), written in a new folder beside the
//! source — a folder of its own, so no file already there is overwritten.
//! The values are counted in a job, again whenever the column or the match
//! changes; the files are written in another. The source is never touched.

use super::form::{self, b, warn, Alert, Answer, Ask, Btn, PvCell, PvRow, Sty};
use super::{has_table, Cmd, Command, Cx, Tool};
use crate::i18n::{t, tr};
use crate::sheet::job::Job;
use tenet_grid_engine::split::{self, Group, Match, SPLIT_ASK, SPLIT_MAX};
use tenet_grid_engine::{RowId, State};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub fn commands() -> Vec<Command> {
    vec![Command { name: "Split into files…", group: "Transform the file", keys: None, enabled: has_table, run: |cx| { if let Some(t) = SplitFiles::new(cx, None) { cx.out.push(Cmd::Tool(Box::new(t))) } } }]
}

enum Stage {
    Form,
    Picking(Job<Option<PathBuf>>),
    Confirm(PathBuf),
    Writing(Job<split::Split>, String, usize),
    Failed(Alert),
}

/// The column and matching chosen last on each tab (uid; column count), offered again.
static LAST: std::sync::Mutex<Option<std::collections::HashMap<u64, (usize, usize, Match)>>> = std::sync::Mutex::new(None);

struct SplitFiles {
    uid: u64,
    st: State,
    /// `st` without the hidden columns.
    out: State,
    rows: Arc<Vec<RowId>>,
    filtered: bool,
    col: usize,
    how: Match,
    counting: Option<Job<Option<Vec<Group>>>>,
    groups: Option<Arc<Vec<Group>>>,
    stage: Stage,
}

impl SplitFiles {
    fn new(cx: &mut Cx, col: Option<usize>) -> Option<SplitFiles> {
        let st = cx.tab.st()?.clone();
        if st.ncols == 0 { return None; }
        // What the files hold: the columns shown. The split itself may be on a hidden one.
        let out = cx.tab.export_st()?;
        let rows = cx.tab.shown_ids();
        // A column of categories: the first with 2 to 50 values (unless one is asked for).
        let last = LAST.lock().ok().and_then(|m| m.as_ref()?.get(&cx.tab.uid).copied()).filter(|l| l.0 == st.ncols && l.1 < st.ncols);
        let col = col.filter(|&c| c < st.ncols).or(last.map(|l| l.1)).unwrap_or_else(|| split::guess_column(&st, &rows));
        let how = last.map_or(Match::Exact, |l| l.2);
        let mut s = SplitFiles { uid: cx.tab.uid, st, out, rows, filtered: cx.tab.filtered(), col, how, counting: None, groups: None, stage: Stage::Form };
        s.count(cx);
        Some(s)
    }

    fn count(&mut self, cx: &mut Cx) {
        let (st, rows, col, how, name) = (self.st.clone(), self.rows.clone(), self.col, self.how, cx.tab.name.clone());
        self.groups = None;
        self.counting = Some(Job::spawn(cx.ctx, move |cancel, progress| split::groups(&st, &rows, col, how, &name, cancel, Some(progress))));
    }

    fn folder(&self, cx: &Cx) -> String {
        split::folder_name(&cx.tab.name, &self.st.headers()[self.col], self.col)
    }

    fn write(&mut self, parent: PathBuf, cx: &mut Cx) {
        let Some(groups) = self.groups.clone() else { return };
        let (st, folder) = (self.out.clone(), self.folder(cx));
        let total = self.rows.len();
        let job = Job::spawn(cx.ctx, move |cancel, progress| split::write(&st, &groups, &parent, &folder, cancel, Some(progress)));
        self.stage = Stage::Writing(job, self.st.headers()[self.col].clone(), total);
    }

    fn form(&mut self, cx: &mut Cx) -> bool {
        if let Some(r) = self.counting.as_mut().and_then(|j| j.poll()) {
            self.counting = None;
            self.groups = r.map(Arc::new);
        }
        let p = cx.p.clone();
        let heads = self.st.headers();
        let name = cx.tab.name.clone();
        let where_ = if cx.tab.path.is_none() {
            t("Dans un nouveau dossier du dossier que vous choisissez, un fichier par valeur — les lignes affichées, avec la ligne de titres.").to_string()
        } else if self.filtered {
            tr!("Dans un nouveau dossier à côté de {}, un fichier par valeur — les lignes affichées (filtrées), avec la ligne de titres.", name)
        } else {
            tr!("Dans un nouveau dossier à côté de {}, un fichier par valeur — les lignes affichées, avec la ligne de titres.", name)
        };
        let mut changed = false;
        let mut go = false;
        let mut cancel = false;
        let count_share = self.counting.as_ref().map(|j| j.progress.load(Ordering::Relaxed) as f32 / self.rows.len().max(1) as f32);
        let (_, close) = form::modal(cx, "splitf", 560.0, t("Découper en fichiers"), |ui, _| {
            form::label(ui, &p, &where_, 0.0);
            ui.add_space(3.0);
            form::row2(ui, |ui| {
                form::text(ui, t("Un fichier par valeur de"), 12.0, p.txt_mut);
                let w = ui.available_width();
                changed |= form::select(ui, &p, "sf-col", w, 31.0, 14.0, &mut self.col, &heads);
            });
            form::opts(ui, |ui| {
                for (m, l) in [(Match::Exact, t("Valeurs exactes")), (Match::Loose, t("Sans tenir compte de la casse ni des espaces autour")), (Match::Slug, t("En slug"))] {
                    if form::radio(ui, &p, self.how == m, l) && self.how != m { self.how = m; changed = true; }
                }
            });
            let groups = self.groups.clone();
            match (&groups, count_share) {
                (_, Some(s)) => form::stat(ui, &p, &tr!("Décompte des valeurs…{}", if self.rows.len() > 50_000 { format!(" {} %", (s * 100.0).min(100.0) as u32) } else { String::new() })),
                (Some(g), None) => {
                    let n = g.len();
                    form::stat(ui, &p, &if n > SPLIT_MAX {
                        warn(tr!("{} valeurs différentes : plus de {} fichiers. Choisissez une colonne de catégories (une ville, un statut, un mois), pas d'identifiants.", b(form::n(n)), form::n(SPLIT_MAX)))
                    } else {
                        let (k, rows) = (b(form::n(n)), form::n(self.rows.len()));
                        match (n == 1, self.filtered) {
                            (true, false) => tr!("{} fichier à partir de {} lignes", k, rows),
                            (false, false) => tr!("{} fichiers à partir de {} lignes", k, rows),
                            (true, true) => tr!("{} fichier à partir de {} lignes filtrées", k, rows),
                            (false, true) => tr!("{} fichiers à partir de {} lignes filtrées", k, rows),
                        }
                    });
                    let mut rows: Vec<PvRow> = g.iter().take(10).map(|g| PvRow::new(vec![
                        if g.value.is_empty() { PvCell::new(t("vide"), Sty::Faint) } else { PvCell::txt(&g.value) },
                        PvCell::new(form::n(g.rows.len()), Sty::Sub),
                        PvCell::txt(&g.name),
                    ])).collect();
                    if n > 10 { rows.push(PvRow::new(vec![PvCell::new(tr!("…et {} de plus", form::n(n - 10)), Sty::Faint).span(3)])); }
                    form::pv(ui, &p, "sf-pv", &[PvCell::txt(t("Valeur")), PvCell::txt(t("Lignes")), PvCell::txt(t("Fichier"))], &rows, 220.0, 220.0);
                }
                (None, None) => form::stat(ui, &p, ""),
            }
            ui.add_space(16.0);
            let ok = groups.as_ref().is_some_and(|g| !g.is_empty() && g.len() <= SPLIT_MAX);
            match form::actions(ui, &p, &[Btn::outline(t("Ne rien changer")), Btn::primary(t("Écrire les fichiers")).enabled(ok)]) {
                Some(0) => cancel = true,
                Some(_) => go = true,
                None => {}
            }
        });
        if changed { self.count(cx); }
        if go {
            match cx.tab.path.as_ref().and_then(|p| p.parent()) {
                Some(dir) => {
                    let dir = dir.to_path_buf();
                    if self.groups.as_ref().is_some_and(|g| g.len() > SPLIT_ASK) { self.stage = Stage::Confirm(dir) } else { self.write(dir, cx) }
                }
                None => self.stage = Stage::Picking(form::pick_folder(cx.ctx, None)),
            }
        }
        !(cancel || close)
    }
}

impl Tool for SplitFiles {
    fn show(&mut self, cx: &mut Cx) -> bool {
        match std::mem::replace(&mut self.stage, Stage::Form) {
            Stage::Form => return self.form(cx),
            Stage::Picking(mut j) => match j.poll() {
                Some(Some(dir)) => {
                    if self.groups.as_ref().is_some_and(|g| g.len() > SPLIT_ASK) { self.stage = Stage::Confirm(dir) } else { self.write(dir, cx) }
                }
                Some(None) => {}
                None => self.stage = Stage::Picking(j),
            },
            Stage::Confirm(dir) => {
                let n = self.groups.as_ref().map_or(0, |g| g.len());
                let a = Ask {
                    main: &tr!("Écrire {} fichiers ?", form::n(n)),
                    sub: &tr!("Un par valeur de « {} », dans le dossier « {} ».", self.st.headers()[self.col], self.folder(cx)),
                    choices: &[],
                    cancel: Some(t("Ne rien changer")),
                    ok: &tr!("Écrire {} fichiers", form::n(n)),
                    danger: false,
                };
                match form::ask(cx, "sf-confirm", &a) {
                    Some(Answer::Ok) => self.write(dir, cx),
                    Some(_) => {}
                    None => self.stage = Stage::Confirm(dir),
                }
            }
            Stage::Writing(mut j, title, total) => match j.poll() {
                Some(r) => {
                    let n = self.groups.as_ref().map_or(0, |g| g.len());
                    let name = cx.tab.name.clone();
                    let folder = r.folder.as_ref().map(|f| form::file_name(f)).unwrap_or_default();
                    // Every file of the folder, however the split ended.
                    if let Some(sw) = r.switched { cx.toast(format!("{folder} | {}", sw.says())); }
                    match r.error {
                        Some(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                            // Stopped: what is on disk now.
                            let at = if folder.is_empty() || r.written == 0 { String::new() } else { format!(" {}", tr!("dans le dossier « {} »", folder)) };
                            cx.toast(if n == 1 { tr!("{} | Découpage arrêté : {} sur {} fichier écrit{}.", name, form::n(r.written), form::n(n), at) } else { tr!("{} | Découpage arrêté : {} sur {} fichiers écrits{}.", name, form::n(r.written), form::n(n), at) });
                            return false;
                        }
                        Some(e) => {
                            let at = if folder.is_empty() { String::new() } else { format!(" {}", tr!("dans « {} »", folder)) };
                            self.stage = Stage::Failed(Alert::new(tr!("Le découpage s'est arrêté : {}\n\n{} fichiers sur {} ont été écrits{}. {} lui-même est intact.", e, form::n(r.written), form::n(n), at, name)));
                        }
                        None => {
                            cx.toast(tr!("{} | {} fichiers écrits dans le dossier « {} », un par valeur de {}.", name, form::n(r.written), folder, title));
                            return false;
                        }
                    }
                }
                None => {
                    let done = j.progress.load(Ordering::Relaxed);
                    let a = Ask { main: t("Écriture des fichiers…"), sub: &format!("{} %", (done as f32 / total.max(1) as f32 * 100.0).min(100.0) as u32), choices: &[], cancel: None, ok: t("Arrêter"), danger: false };
                    if j.elapsed().as_millis() > 300 && form::ask(cx, "sf-busy", &a).is_some() { j.cancel(); }
                    cx.ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    self.stage = Stage::Writing(j, title, total);
                }
            },
            Stage::Failed(a) => {
                if a.show(cx, "sf-failed") { return false; }
                self.stage = Stage::Failed(a);
            }
        }
        !matches!(self.stage, Stage::Form)
    }
}

impl Drop for SplitFiles {
    fn drop(&mut self) {
        if let Ok(mut m) = LAST.lock() { m.get_or_insert_with(Default::default).insert(self.uid, (self.st.ncols, self.col, self.how)); }
    }
}
