//! Combine files (42-split-combine.js): this tab, the other open tabs and the files added, one
//! after the other in one new file, columns matched by their title (in any
//! order; case, accents and punctuation ignored by default), whatever each
//! file's delimiter or encoding. The first (this tab) leads: its columns come
//! first, its delimiter and line breaks are the result's. Each file added is
//! read in a job; the result is written in another, then opened as a tab.
//! Nothing read is touched.

use super::form::{self, b, muted, warn, Alert, Btn, PvCell, PvRow, Sty};
use super::{has_table, Cmd, Command, Cx, Tool};
use crate::i18n::{t, tr};
use crate::sheet::job::Job;
use tenet_grid_engine::combine::{self, OutCol, Source};
use tenet_grid_engine::save::Switch;
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

pub fn commands() -> Vec<Command> {
    vec![Command { name: "Combine files…", group: "Transform the file", keys: None, enabled: has_table, run: |cx| { if let Some(t) = Combine::new(cx) { cx.out.push(Cmd::Tool(Box::new(t))) } } }]
}

enum Read {
    Reading(Job<std::io::Result<Source>>),
    Ok(Source),
    Err(String),
}

struct Entry {
    name: String,
    on: bool,
    read: Read,
}

enum Stage {
    Form,
    Picking(Job<Option<PathBuf>>),
    Writing(Job<std::io::Result<Option<Switch>>>, PathBuf, usize, usize),
    Failed(Alert),
}

/// (loose titles, common columns only, a source column) as last chosen.
static LAST: std::sync::Mutex<Option<(bool, bool, bool)>> = std::sync::Mutex::new(None);

struct Combine {
    /// This tab first, then the files added.
    entries: Vec<Entry>,
    adding: Option<Job<Vec<PathBuf>>>,
    loose: bool,
    common: bool,
    source_col: bool,
    stage: Stage,
}

fn delim_name(d: u8) -> String {
    match d {
        b'\t' => t("tabulation").into(),
        b';' => t("point-virgule").into(),
        b',' => t("virgule").into(),
        b'|' => t("barre verticale").into(),
        d => format!("“{}”", d as char),
    }
}

impl Combine {
    fn new(cx: &mut Cx) -> Option<Combine> {
        let st = cx.tab.export_st()?;
        // A filtered tab gives its rows shown, a tab hiding columns the others.
        let rows = cx.tab.filtered().then(|| cx.tab.shown_ids());
        let first = Entry { name: cx.tab.name.clone(), on: true, read: Read::Ok(Source { name: cx.tab.name.clone(), st, rows }) };
        // The other open tabs, ticked (as 42-split-combine.js: "open tabs into one new file").
        let uid = cx.tab.uid;
        let mut entries = vec![first];
        // Each with its rows shown when it is filtered, as this one.
        entries.extend(super::lookup::open_tabs().into_iter().filter(|t| t.0 != uid && combine::combinable(&t.2)).map(|(id, name, st)| Entry { name: name.clone(), on: true, read: Read::Ok(Source { name, st: super::lookup::without_hidden(id, st), rows: super::lookup::shown_rows(id) }) }));
        // The options chosen last (as the web's kept them).
        let (loose, common, source_col) = LAST.lock().ok().and_then(|l| *l).unwrap_or((true, false, false));
        Some(Combine { entries, adding: None, loose, common, source_col, stage: Stage::Form })
    }

    /// The sources ticked and read, this tab first.
    fn sources(&self) -> Vec<Source> {
        self.entries.iter().filter(|e| e.on).filter_map(|e| if let Read::Ok(s) = &e.read { combine::combinable(&s.st).then(|| s.clone()) } else { None }).collect()
    }

    fn poll(&mut self, cx: &mut Cx) {
        if let Some(files) = self.adding.as_mut().and_then(|j| j.poll()) {
            self.adding = None;
            for f in files {
                // Opened as tabs too, as the web's "Open files…" (behind this one).
                cx.out.push(Cmd::OpenBehind(f.clone()));
                let name = form::file_name(&f);
                let job = Job::spawn(cx.ctx, move |_, _| Source::open(&f));
                self.entries.push(Entry { name, on: true, read: Read::Reading(job) });
            }
        }
        for e in &mut self.entries {
            if let Read::Reading(j) = &mut e.read {
                if let Some(r) = j.poll() {
                    e.read = match r {
                        Ok(s) if !combine::combinable(&s.st) => Read::Err(t("texte brut : pas de colonnes à faire correspondre").into()),
                        Ok(s) => Read::Ok(s),
                        Err(_) => Read::Err(t("illisible").into()),
                    };
                }
            }
        }
    }

    fn write(&mut self, dest: PathBuf, cx: &mut Cx) {
        let sources = self.sources();
        let cols = combine::columns(&sources, self.loose, self.common);
        let f = combine::format(&sources);
        let total: usize = sources.iter().map(|s| s.len()).sum();
        let (n, d, source_col) = (sources.len(), dest.clone(), self.source_col);
        let job = Job::spawn(cx.ctx, move |cancel, progress| {
            let sw = combine::switch(&sources, &f);
            combine::write(&sources, &cols, source_col, &f, &d, cancel, Some(progress)).map(|_| sw)
        });
        self.stage = Stage::Writing(job, dest, total, n);
    }

    fn form(&mut self, cx: &mut Cx) -> bool {
        self.poll(cx);
        let p = cx.p.clone();
        let sources = self.sources();
        let cols: Vec<OutCol> = if sources.len() >= 2 { combine::columns(&sources, self.loose, self.common) } else { Vec::new() };
        let mut go = false;
        let mut cancel = false;
        let mut add = false;
        let ctx = cx.ctx.clone();
        let (_, close) = form::modal(cx, "combine", 640.0, t("Combiner des fichiers"), |ui, _| {
            form::label(ui, &p, t("Cet onglet, les autres onglets ouverts et les fichiers ajoutés, l'un après l'autre dans un nouveau fichier. Les colonnes sont associées par leur titre, dans n'importe quel ordre ; un fichier sans une colonne la laisse vide. Chaque fichier garde jusque-là son propre séparateur et son encodage."), 0.0);
            // The files: a tick, the name, what it gives.
            ui.add_space(5.0);
            egui::Frame::new().stroke(egui::Stroke::new(1.0, p.brd)).corner_radius(6).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 0.0);
                let lead = self.entries.iter().position(|e| e.on);
                for (k, e) in self.entries.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.set_min_height(26.0);
                        let label = e.name.clone();
                        // Each can be left out, this tab too (as the web's); the first ticked leads.
                        form::check(ui, &p, &mut e.on, &label);
                        if Some(k) == lead { form::text(ui, t("(premier : sa disposition l'emporte)"), 12.0, p.txt_faint); }
                        if e.on {
                            let what = match &e.read {
                                Read::Reading(_) => muted(t("lecture…")),
                                Read::Err(m) => warn(m),
                                Read::Ok(s) => {
                                    let n = s.len();
                                    let rows = match (n == 1, s.rows.is_some()) {
                                        (true, false) => tr!("{} ligne", form::n(n)),
                                        (false, false) => tr!("{} lignes", form::n(n)),
                                        (true, true) => tr!("{} ligne affichée (filtrée)", form::n(n)),
                                        (false, true) => tr!("{} lignes affichées (filtrées)", form::n(n)),
                                    };
                                    tr!("{} · {} colonnes · {} · {}", rows, form::n(s.st.ncols), delim_name(s.st.base.dialect.delim), s.st.base.enc.label())
                                }
                            };
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let job = form::rich(&p, &what, 12.0, p.txt, f32::INFINITY);
                                ui.label(job);
                            });
                        }
                    });
                }
            });
            ui.add_space(8.0);
            if form::row_buttons(ui, &p, &[Btn::outline(t("Ajouter des fichiers…"))], |_| {}).is_some() { add = true; }
            form::opts(ui, |ui| {
                if form::radio(ui, &p, self.loose, t("Titres associés sans tenir compte de la casse, des accents ni de la ponctuation")) { self.loose = true; }
                if form::radio(ui, &p, !self.loose, t("Titres associés à l'identique")) { self.loose = false; }
            });
            form::opts(ui, |ui| {
                form::check(ui, &p, &mut self.common, t("Seulement les colonnes présentes dans tous les fichiers"));
                form::check(ui, &p, &mut self.source_col, t("Ajouter une colonne avec le nom du fichier de chaque ligne"));
            });
            if sources.len() < 2 {
                form::stat(ui, &p, t("Ajoutez au moins un fichier à combiner avec cet onglet (Ajouter des fichiers…) : ses colonnes sont associées à celles de cet onglet par leur titre."));
            } else {
                let f = combine::format(&sources);
                let rows: usize = sources.iter().map(|s| s.len()).sum();
                form::stat(ui, &p, &tr!(
                    "{} lignes de {} fichiers → {} colonnes, écrites en {} · {}{}",
                    b(form::n(rows)), form::n(sources.len()), b(form::n(cols.len() + self.source_col as usize)), delim_name(f.delim), f.enc.label(),
                    if !sources[0].st.header { format!(" · {}", muted(t("pas de ligne de titres dans le premier fichier : colonnes associées par position"))) } else { String::new() }
                ));
                let heads: Vec<Vec<String>> = sources.iter().map(|s| s.st.headers()).collect();
                let mut rows: Vec<PvRow> = cols.iter().map(|o| {
                    let miss: Vec<&str> = sources.iter().zip(&o.from).filter(|(_, f)| f.is_none()).map(|(s, _)| s.name.as_str()).collect();
                    let mut names: Vec<&str> = o.from.iter().enumerate().filter_map(|(k, f)| f.map(|c| heads[k][c].as_str())).filter(|h| *h != o.name).collect();
                    names.dedup();
                    let mut c1 = PvCell::txt(&o.name);
                    if !names.is_empty() { c1 = c1.and(format!(" = {}", names.join(", ")), Sty::Faint); }
                    let c2 = if miss.is_empty() {
                        PvCell::txt(tr!("les {}", form::n(sources.len())))
                    } else {
                        PvCell::new(tr!("{} sur {}", form::n(sources.len() - miss.len()), form::n(sources.len())), Sty::Warn).and(tr!(" — vide pour {}", miss.join(", ")), Sty::Faint)
                    };
                    PvRow::new(vec![c1, c2])
                }).collect();
                if self.source_col { rows.push(PvRow::new(vec![PvCell::new(t("fichier source"), Sty::Empty), PvCell::new(t("le nom du fichier d'où vient chaque ligne"), Sty::Faint)])); }
                form::pv(ui, &p, "cb-pv", &[PvCell::txt(t("Colonne")), PvCell::txt(t("Présente dans"))], &rows, 220.0, 320.0);
            }
            ui.add_space(16.0);
            match form::actions(ui, &p, &[Btn::outline(t("Ne rien changer")), Btn::primary(t("Écrire le fichier combiné")).enabled(sources.len() >= 2 && !cols.is_empty())]) {
                Some(0) => cancel = true,
                Some(_) => go = true,
                None => {}
            }
        });
        if add && self.adding.is_none() {
            let dir = cx.tab.path.as_ref().and_then(|p| p.parent()).map(|d| d.to_path_buf());
            self.adding = Some(form::pick_files(&ctx, dir));
        }
        if go {
            match &cx.tab.path {
                Some(path) => match combine::dest_path(path) {
                    Some(d) => self.write(d, cx),
                    None => self.stage = Stage::Failed(Alert::new(t("Aucun nom de fichier libre trouvé à côté du premier fichier."))),
                },
                None => {
                    let name = &cx.tab.name;
                    let suggested = format!("{} - combined{}", tenet_grid_engine::split::stem_of(name), tenet_grid_engine::split::csv_ext(name));
                    self.stage = Stage::Picking(form::pick_save(cx.ctx, &suggested, None));
                }
            }
        }
        !(cancel || close)
    }
}

impl Tool for Combine {
    fn show(&mut self, cx: &mut Cx) -> bool {
        match std::mem::replace(&mut self.stage, Stage::Form) {
            Stage::Form => return self.form(cx),
            Stage::Picking(mut j) => match j.poll() {
                Some(Some(d)) => self.write(d, cx),
                Some(None) => {}
                None => self.stage = Stage::Picking(j),
            },
            Stage::Writing(mut j, dest, total, n) => match j.poll() {
                Some(Ok(sw)) => {
                    cx.toast(tr!("{} | {} lignes de {} fichiers combinées dans {}.", cx.tab.name, form::n(total), form::n(n), form::file_name(&dest)));
                    if let Some(sw) = sw { cx.toast(format!("{} | {}", form::file_name(&dest), sw.says())); }
                    cx.out.push(Cmd::Open(dest));
                    return false;
                }
                Some(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => return false,
                Some(Err(e)) => self.stage = Stage::Failed(Alert::new(tr!("Impossible d'écrire le fichier combiné :\n{}\n\nLes fichiers combinés ne sont pas modifiés.", e))),
                None => {
                    let done = j.progress.load(Ordering::Relaxed);
                    let a = form::Ask { main: &tr!("Combinaison de {} fichiers…", form::n(n)), sub: &format!("{} %", (done as f32 / total.max(1) as f32 * 100.0).min(100.0) as u32), choices: &[], cancel: None, ok: t("Arrêter"), danger: false };
                    if j.elapsed().as_millis() > 300 && form::ask(cx, "cb-busy", &a).is_some() { j.cancel(); }
                    cx.ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    self.stage = Stage::Writing(j, dest, total, n);
                }
            },
            Stage::Failed(a) => {
                if a.show(cx, "cb-failed") { return false; }
                self.stage = Stage::Failed(a);
            }
        }
        !matches!(self.stage, Stage::Form)
    }
}

impl Drop for Combine {
    fn drop(&mut self) {
        if let Ok(mut l) = LAST.lock() { *l = Some((self.loose, self.common, self.source_col)); }
    }
}
