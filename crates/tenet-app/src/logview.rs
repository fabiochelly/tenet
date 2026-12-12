//! Journal git (Alt-9) et historique d'un fichier : les commits avec leur graphe de branches,
//! les étiquettes (branches, tags), l'auteur et la date ; à droite, le commit choisi : message
//! complet et fichiers changés, un clic ouvre la comparaison avant / après.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use egui::{Align2, Color32, FontId, Key, Modifiers, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::i18n::{t, tr};
use crate::{icons, theme, widgets};

#[derive(Clone, Debug)]
pub struct Commit {
    pub hash: String,
    pub parents: Vec<String>,
    pub author: String,
    pub time: u64,
    pub refs: Vec<String>,
    pub subject: String,
}

/// Une rangée du graphe : la colonne du commit, les voies en haut et en bas (identifiant du
/// commit attendu dans chaque colonne).
#[derive(Clone, Debug, Default)]
pub struct GraphRow {
    pub col: usize,
    pub top: Vec<Option<u32>>,
    pub bottom: Vec<Option<u32>>,
}

/// Les voies du graphe, de haut en bas (commits dans l'ordre de `git log`).
pub fn graph(commits: &[Commit]) -> Vec<GraphRow> {
    let mut ids: HashMap<&str, u32> = HashMap::new();
    for (i, c) in commits.iter().enumerate() {
        ids.insert(c.hash.as_str(), i as u32);
    }
    let mut next = commits.len() as u32;
    let mut id_of = |h: &str, ids: &mut HashMap<&str, u32>| -> u32 {
        if let Some(&i) = ids.get(h) {
            i
        } else {
            next += 1;
            next
        }
    };
    let mut lanes: Vec<Option<u32>> = Vec::new();
    let mut rows = Vec::with_capacity(commits.len());
    for (i, c) in commits.iter().enumerate() {
        let me = i as u32;
        let top = lanes.clone();
        let col = match lanes.iter().position(|l| *l == Some(me)) {
            Some(p) => p,
            None => match lanes.iter().position(Option::is_none) {
                Some(p) => p,
                None => {
                    lanes.push(None);
                    lanes.len() - 1
                }
            },
        };
        // Les autres voies qui attendaient ce commit s'y rejoignent.
        for l in lanes.iter_mut() {
            if *l == Some(me) {
                *l = None;
            }
        }
        let parents: Vec<u32> = c.parents.iter().map(|p| id_of(p, &mut ids)).collect();
        if let Some(&first) = parents.first() {
            // Le premier parent continue la voie, sauf s'il est déjà attendu ailleurs.
            if lanes.contains(&Some(first)) {
                lanes[col] = None;
            } else {
                lanes[col] = Some(first);
            }
        }
        for &p in parents.iter().skip(1) {
            if !lanes.contains(&Some(p)) {
                match lanes.iter().position(Option::is_none) {
                    Some(f) => lanes[f] = Some(p),
                    None => lanes.push(Some(p)),
                }
            }
        }
        while lanes.last() == Some(&None) {
            lanes.pop();
        }
        rows.push(GraphRow { col, top, bottom: lanes.clone() });
    }
    rows
}

fn git(top: &Path) -> Command {
    let mut c = crate::platform::command("git");
    c.arg("-C").arg(top).env("GIT_TERMINAL_PROMPT", "0").env("LC_ALL", "C");
    c
}

/// `git log` lu dans un fil : tout le dépôt (avec le graphe), ou l'historique d'un fichier.
pub fn load(ctx: &egui::Context, top: &Path, file: Option<PathBuf>) -> Arc<Mutex<Option<Result<Vec<Commit>, String>>>> {
    let slot: Arc<Mutex<Option<Result<Vec<Commit>, String>>>> = Default::default();
    let (s, ctx, top) = (slot.clone(), ctx.clone(), top.to_path_buf());
    std::thread::spawn(move || {
        let mut cmd = git(&top);
        cmd.args(["log", "-n", "5000", "--format=%H%x1f%P%x1f%an%x1f%at%x1f%D%x1f%s%x1e"]);
        match &file {
            Some(f) => {
                // --follow (renommages) ne vaut que pour un fichier, pas pour un dossier.
                if top.join(f).is_file() {
                    cmd.arg("--follow");
                }
                cmd.arg("--").arg(f);
            }
            None => {
                // Branches, étiquettes et HEAD ; pas les commits internes des mises de côté.
                cmd.args(["--branches", "--remotes", "--tags", "HEAD", "--date-order"]);
            }
        }
        let r = match cmd.output() {
            Ok(o) if o.status.success() => Ok(parse(&String::from_utf8_lossy(&o.stdout))),
            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("git log").to_string()),
            Err(e) => Err(e.to_string()),
        };
        *s.lock().unwrap() = Some(r);
        ctx.request_repaint();
    });
    slot
}

pub fn parse(out: &str) -> Vec<Commit> {
    out.split('\x1e')
        .filter_map(|rec| {
            let f: Vec<&str> = rec.trim_start_matches('\n').split('\x1f').collect();
            if f.len() < 6 {
                return None;
            }
            Some(Commit {
                hash: f[0].to_string(),
                parents: f[1].split_whitespace().map(str::to_string).collect(),
                author: f[2].to_string(),
                time: f[3].parse().unwrap_or(0),
                refs: f[4].split(", ").filter(|r| !r.is_empty()).map(str::to_string).collect(),
                subject: f[5].to_string(),
            })
        })
        .collect()
}

/// Le détail d'un commit : message complet et fichiers (état, chemin).
#[derive(Clone, Default)]
pub struct Details {
    pub body: String,
    pub files: Vec<(String, String)>,
}

type DetailSlot = Arc<Mutex<Option<Details>>>;

fn details(ctx: &egui::Context, top: &Path, hash: &str) -> DetailSlot {
    let slot: DetailSlot = Default::default();
    let (s, ctx, top, hash) = (slot.clone(), ctx.clone(), top.to_path_buf(), hash.to_string());
    std::thread::spawn(move || {
        let body = git(&top).args(["show", "-s", "--format=%B", &hash]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim_end().to_string()).unwrap_or_default();
        // Commit de fusion : les fichiers par rapport au premier parent.
        let files = git(&top)
            .args(["diff-tree", "--no-commit-id", "-r", "--name-status", "-m", "--first-parent", "--root", &hash])
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .filter_map(|l| {
                        let mut it = l.split('\t');
                        let st = it.next()?.to_string();
                        let path = it.last()?.to_string();
                        Some((st.chars().next().unwrap_or('M').to_string(), path))
                    })
                    .collect()
            })
            .unwrap_or_default();
        *s.lock().unwrap() = Some(Details { body, files });
        ctx.request_repaint();
    });
    slot
}

/// Le contenu d'un fichier dans un commit (vide s'il n'y existe pas).
pub fn show_file(top: &Path, rev: &str, path: &str) -> Option<String> {
    let o = git(top).arg("show").arg(format!("{rev}:{path}")).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

pub struct LogTab {
    pub title: String,
    pub top: PathBuf,
    /// Historique d'un fichier (chemin relatif au dépôt), ou tout le dépôt.
    pub file: Option<PathBuf>,
    loading: Arc<Mutex<Option<Result<Vec<Commit>, String>>>>,
    commits: Vec<Commit>,
    rows: Vec<GraphRow>,
    error: Option<String>,
    filter: String,
    shown: Vec<usize>,
    filter_key: String,
    selected: usize,
    scroll: f32,
    details: HashMap<String, DetailSlot>,
    /// Demande à l'application : comparer un fichier entre un commit et son parent.
    pub diff_request: Option<(String, String, String)>,
    /// Demande à l'application : rebase, cherry-pick ou revert (menu du clic droit).
    pub git_request: Option<LogRequest>,
    /// Les autres commits choisis (Ctrl-clic, Maj-clic), en plus de `selected` : rangs dans
    /// `shown`.
    pub marked: std::collections::BTreeSet<usize>,
    reveal: bool,
}

/// Ce que le menu d'un commit demande.
#[derive(Clone, Debug, PartialEq)]
pub enum LogRequest {
    /// Rebase interactif depuis ce commit (compris).
    Rebase(String),
    /// Ces commits, du plus ancien au plus récent.
    CherryPick(Vec<String>),
    Revert(String),
}

impl LogTab {
    pub fn new(ctx: &egui::Context, top: &Path, file: Option<PathBuf>) -> Self {
        let title = match &file {
            Some(f) => tr!("Historique : {}", f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            None => t("Journal git").to_string(),
        };
        Self {
            title,
            top: top.to_path_buf(),
            loading: load(ctx, top, file.clone()),
            file,
            commits: Vec::new(),
            rows: Vec::new(),
            error: None,
            filter: String::new(),
            shown: Vec::new(),
            filter_key: "\u{1}".into(),
            selected: 0,
            scroll: 0.0,
            details: HashMap::new(),
            diff_request: None,
            git_request: None,
            marked: Default::default(),
            reveal: false,
        }
    }

    pub fn reload(&mut self, ctx: &egui::Context) {
        self.loading = load(ctx, &self.top, self.file.clone());
    }

    fn refilter(&mut self) {
        if self.filter_key == self.filter {
            return;
        }
        self.filter_key = self.filter.clone();
        let q = self.filter.trim().to_lowercase();
        self.shown = (0..self.commits.len())
            .filter(|&i| {
                let c = &self.commits[i];
                q.is_empty() || q.split_whitespace().all(|w| c.subject.to_lowercase().contains(w) || c.author.to_lowercase().contains(w) || c.hash.starts_with(w) || c.refs.iter().any(|r| r.to_lowercase().contains(w)))
            })
            .collect();
        self.selected = self.selected.min(self.shown.len().saturating_sub(1));
        self.marked.clear();
    }

    /// Les commits choisis (`selected` et les autres marqués), du plus ancien au plus récent.
    pub fn chosen(&self) -> Vec<String> {
        let mut rows: Vec<usize> = self.marked.iter().copied().chain(std::iter::once(self.selected)).collect();
        rows.sort_unstable();
        rows.dedup();
        rows.iter().rev().filter_map(|&k| self.shown.get(k).map(|&ci| self.commits[ci].hash.clone())).collect()
    }

    /// Le menu du clic droit sur un commit.
    fn commit_menu(&mut self, ui: &mut Ui) {
        let chosen = self.chosen();
        let Some(&ci) = self.shown.get(self.selected) else { return };
        let hash = self.commits[ci].hash.clone();
        widgets::width(ui, 300.0);
        if widgets::Item::new(t("Rebase interactif à partir d'ici…")).icon(Some(icons::Icon::GitBranch)).show(ui).clicked() {
            self.git_request = Some(LogRequest::Rebase(hash.clone()));
            ui.close();
        }
        let pick = if chosen.len() > 1 { tr!("Cherry-pick ({} commits)", chosen.len()) } else { t("Cherry-pick").to_string() };
        if widgets::Item::new(&pick).icon(Some(icons::Icon::Duplicates)).show(ui).clicked() {
            self.git_request = Some(LogRequest::CherryPick(chosen.clone()));
            ui.close();
        }
        if widgets::Item::new(t("Annuler ce commit (revert)")).icon(Some(icons::Icon::Revert)).enabled(chosen.len() <= 1).show(ui).clicked() {
            self.git_request = Some(LogRequest::Revert(hash.clone()));
            ui.close();
        }
        widgets::sep(ui);
        if widgets::Item::new(t("Copier le hash")).icon(Some(icons::Icon::Copy)).show(ui).clicked() {
            ui.ctx().copy_text(chosen.join(" "));
            ui.close();
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        if let Some(r) = self.loading.lock().unwrap().take() {
            match r {
                Ok(c) => {
                    self.rows = graph(&c);
                    self.commits = c;
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
            self.filter_key = "\u{1}".into();
        }
        self.refilter();
        let full = ui.available_rect_before_wrap();
        let pad = 10.0;
        let row_h = 26.0;

        // ---- barre : filtre, nombre de commits
        let bar = Rect::from_min_size(pos2(full.min.x + pad, full.min.y + pad), vec2(full.width() - 2.0 * pad, 34.0));
        let fr = Rect::from_min_size(bar.min, vec2(320.0f32.min(bar.width() * 0.4), 30.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(fr));
        let te = egui::TextEdit::singleline(&mut self.filter).hint_text(t("Filtrer : message, auteur, hash, branche…")).desired_width(fr.width()).margin(vec2(8.0, 6.0));
        let fresp = child.add(te);
        let count = if self.commits.is_empty() && self.error.is_none() { t("Lecture du journal…").to_string() } else { tr!("{} commit(s)", self.shown.len()) };
        ui.painter().text(pos2(fr.max.x + 14.0, fr.center().y), Align2::LEFT_CENTER, count, FontId::proportional(12.0), theme::FAINT);

        let body = Rect::from_min_max(pos2(full.min.x + pad, bar.max.y + 8.0), pos2(full.max.x - pad, full.max.y - pad));
        let split = body.min.x + (body.width() * 0.6).max(360.0).min(body.width() - 260.0);
        let list = Rect::from_min_max(body.min, pos2(split - 5.0, body.max.y));
        let side = Rect::from_min_max(pos2(split + 5.0, body.min.y), body.max);
        let painter = ui.painter().clone();
        painter.rect(list, 8.0, theme::EDITOR_BG, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        painter.rect(side, 8.0, theme::SOLID, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        if let Some(e) = &self.error {
            painter.text(list.center(), Align2::CENTER_CENTER, e, FontId::proportional(13.0), theme::DANGER);
            return;
        }

        // ---- clavier
        let n = self.shown.len();
        let view_rows = ((list.height() - 8.0) / row_h).floor().max(1.0) as usize;
        let typing = fresp.has_focus();
        let (up, down, pgup, pgdn, home, end) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::PageUp),
                i.consume_key(Modifiers::NONE, Key::PageDown),
                !typing && i.consume_key(Modifiers::NONE, Key::Home),
                !typing && i.consume_key(Modifiers::NONE, Key::End),
            )
        });
        let before = self.selected;
        if up {
            self.selected = self.selected.saturating_sub(1);
        }
        if down && n > 0 {
            self.selected = (self.selected + 1).min(n - 1);
        }
        if pgup {
            self.selected = self.selected.saturating_sub(view_rows);
        }
        if pgdn && n > 0 {
            self.selected = (self.selected + view_rows).min(n - 1);
        }
        if home {
            self.selected = 0;
        }
        if end && n > 0 {
            self.selected = n - 1;
        }
        if self.selected != before {
            self.reveal = true;
        }

        // ---- liste
        let resp = ui.interact(list, ui.scope_id().with("log-list"), Sense::click());
        let mods = ui.input(|i| i.modifiers);
        if resp.hovered() {
            let dy = ui.input(|i| i.smooth_scroll_delta.y);
            self.scroll -= dy / row_h;
        }
        let max_scroll = (n as f32 - view_rows as f32 + 1.0).max(0.0);
        if self.reveal {
            let s = self.selected as f32;
            if s < self.scroll {
                self.scroll = s;
            }
            if s > self.scroll + view_rows as f32 - 1.0 {
                self.scroll = s - view_rows as f32 + 1.0;
            }
            self.reveal = false;
        }
        self.scroll = self.scroll.clamp(0.0, max_scroll);
        if (resp.clicked() || resp.secondary_clicked())
            && let Some(p) = resp.interact_pointer_pos()
        {
            let k = self.scroll.floor() as usize + ((p.y - list.top() - 4.0) / row_h).floor().max(0.0) as usize;
            if k < n {
                if resp.secondary_clicked() {
                    // Clic droit hors de la sélection : il la remplace.
                    if k != self.selected && !self.marked.contains(&k) {
                        self.marked.clear();
                        self.selected = k;
                    }
                } else if mods.command {
                    // Ctrl-clic : ajoute ou retire ce commit.
                    if k == self.selected {
                        if let Some(&m) = self.marked.iter().next() {
                            self.marked.remove(&m);
                            self.selected = m;
                        }
                    } else if !self.marked.remove(&k) {
                        self.marked.insert(self.selected);
                        self.selected = k;
                    }
                } else if mods.shift {
                    let (a, b) = (self.selected.min(k), self.selected.max(k));
                    self.marked.extend(a..=b);
                    self.marked.remove(&k);
                    self.selected = k;
                } else {
                    self.marked.clear();
                    self.selected = k;
                }
            }
        }
        if self.selected != before && !mods.command && !mods.shift && !resp.secondary_clicked() && (up || down || pgup || pgdn || home || end) {
            self.marked.clear();
        }
        resp.context_menu(|ui| self.commit_menu(ui));
        let pt = painter.with_clip_rect(list.shrink(1.0));
        let first = self.scroll.floor() as usize;
        let lane_w = 14.0;
        let graph_on = self.file.is_none() && self.filter.trim().is_empty();
        let max_lanes = if graph_on { self.rows.iter().skip(first).take(view_rows + 1).map(|r| r.top.len().max(r.bottom.len()).max(r.col + 1)).max().unwrap_or(1) } else { 0 };
        let graph_w = if graph_on { (max_lanes as f32 * lane_w + 10.0).min(list.width() * 0.35) } else { 6.0 };
        let palette = [theme::ACCENT, theme::GIT_ADDED, theme::WARNING, Color32::from_rgb(0xbb, 0x9a, 0xf7), Color32::from_rgb(0x2a, 0xc3, 0xde), theme::DANGER, Color32::from_rgb(0xe0, 0xaf, 0x68)];
        let lane_color = |l: usize| palette[l % palette.len()];
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        for (k, &ci) in self.shown.iter().enumerate().skip(first).take(view_rows + 1) {
            let y = list.top() + 4.0 + (k - first) as f32 * row_h;
            let r = Rect::from_min_size(pos2(list.min.x + 1.0, y), vec2(list.width() - 2.0, row_h));
            let c = &self.commits[ci];
            if k == self.selected || self.marked.contains(&k) {
                pt.rect_filled(r, 0.0, theme::mix(theme::EDITOR_BG, theme::ACCENT, if k == self.selected { 0.2 } else { 0.13 }));
            } else if resp.hover_pos().is_some_and(|p| r.contains(p)) {
                pt.rect_filled(r, 0.0, theme::mix(theme::EDITOR_BG, theme::RAISE_2, 0.6));
            }
            // Graphe.
            let gx = |l: usize| list.min.x + 10.0 + l as f32 * lane_w;
            if graph_on && let Some(g) = self.rows.get(ci) {
                let (yt, ym, yb) = (y, y + row_h / 2.0, y + row_h);
                for (l, v) in g.top.iter().enumerate() {
                    let Some(v) = v else { continue };
                    if *v == ci as u32 {
                        pt.line_segment([pos2(gx(l), yt), pos2(gx(g.col), ym)], Stroke::new(1.6, lane_color(l)));
                    } else if let Some(j) = g.bottom.iter().position(|b| b == &Some(*v)) {
                        pt.line_segment([pos2(gx(l), yt), pos2(gx(j), yb)], Stroke::new(1.6, lane_color(j)));
                    }
                }
                let parents: Vec<Option<usize>> = c.parents.iter().map(|p| self.commits.iter().position(|x| &x.hash == p)).collect();
                for (pi, p) in parents.iter().enumerate() {
                    let j = match p {
                        Some(pidx) => g.bottom.iter().position(|b| *b == Some(*pidx as u32)),
                        None => if pi == 0 { Some(g.col).filter(|&c| g.bottom.get(c).is_some_and(Option::is_some)) } else { None },
                    };
                    if let Some(j) = j {
                        pt.line_segment([pos2(gx(g.col), ym), pos2(gx(j), yb)], Stroke::new(1.6, lane_color(j)));
                    }
                }
                let merge = c.parents.len() > 1;
                pt.circle(pos2(gx(g.col), ym), if merge { 3.5 } else { 4.5 }, if merge { theme::EDITOR_BG } else { lane_color(g.col) }, Stroke::new(1.6, lane_color(g.col)));
            }
            // Étiquettes, message, auteur, date.
            let mut x = list.min.x + graph_w + 8.0;
            for rf in &c.refs {
                let (label, color) = if let Some(b) = rf.strip_prefix("HEAD -> ") {
                    (b.to_string(), theme::SUCCESS)
                } else if let Some(tg) = rf.strip_prefix("tag: ") {
                    (tg.to_string(), theme::WARNING)
                } else if rf == "HEAD" {
                    ("HEAD".to_string(), theme::SUCCESS)
                } else if rf.contains('/') {
                    (rf.clone(), theme::MUTED)
                } else {
                    (rf.clone(), theme::ACCENT_TEXT)
                };
                let g = pt.layout_no_wrap(label, widgets::semibold(10.5), color);
                let pill = Rect::from_min_size(pos2(x, y + 5.0), vec2(g.size().x + 12.0, row_h - 10.0));
                pt.rect(pill, 4.0, color.gamma_multiply(0.14), Stroke::new(1.0, color.gamma_multiply(0.5)), StrokeKind::Inside);
                pt.galley(pos2(pill.min.x + 6.0, pill.center().y - g.size().y / 2.0), g, color);
                x = pill.max.x + 5.0;
            }
            let right_w = 230.0f32.min(list.width() * 0.32);
            let mut job = egui::text::LayoutJob::simple_singleline(c.subject.clone(), FontId::proportional(13.0), theme::TEXT);
            job.wrap = egui::text::TextWrapping { max_width: (list.max.x - right_w - x - 8.0).max(20.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            let g = pt.layout_job(job);
            pt.galley(pos2(x + 2.0, y + (row_h - g.size().y) / 2.0), g, theme::TEXT);
            let when = crate::historyview::ago(c.time * 1000);
            let when = if now.saturating_sub(c.time) > 30 * 86_400 { crate::history::format_ms(c.time * 1000, false) } else { when };
            pt.text(pos2(list.max.x - 12.0, y + row_h / 2.0), Align2::RIGHT_CENTER, &when, FontId::proportional(12.0), theme::FAINT);
            let mut aj = egui::text::LayoutJob::simple_singleline(c.author.clone(), FontId::proportional(12.0), theme::MUTED);
            aj.wrap = egui::text::TextWrapping { max_width: right_w - 100.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            let ag = pt.layout_job(aj);
            pt.galley(pos2(list.max.x - right_w, y + (row_h - ag.size().y) / 2.0), ag, theme::MUTED);
        }

        // ---- détail du commit choisi
        let Some(&ci) = self.shown.get(self.selected) else { return };
        let c = self.commits[ci].clone();
        let slot = self.details.entry(c.hash.clone()).or_insert_with(|| details(&ctx, &self.top, &c.hash)).clone();
        let d = slot.lock().unwrap().clone();
        let sp = painter.with_clip_rect(side.shrink(1.0));
        let mut y = side.top() + 14.0;
        let x0 = side.min.x + 16.0;
        let wrap_w = side.width() - 32.0;
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = wrap_w;
        job.append(&c.subject, 0.0, egui::TextFormat::simple(widgets::semibold(14.0), theme::TEXT));
        let g = sp.layout_job(job);
        let h = g.size().y;
        sp.galley(pos2(x0, y), g, theme::TEXT);
        y += h + 8.0;
        let meta = format!("{}  ·  {}  ·  {}", &c.hash[..c.hash.len().min(10)], c.author, crate::history::format_ms(c.time * 1000, true));
        sp.text(pos2(x0, y), Align2::LEFT_TOP, meta, FontId::monospace(11.5), theme::FAINT);
        let hr = Rect::from_min_size(pos2(side.max.x - 98.0, y - 3.0), vec2(82.0, 20.0));
        let cresp = ui.interact(hr, ui.scope_id().with("copy-hash"), Sense::click());
        let hh = widgets::ease(&ctx, cresp.id, cresp.hovered());
        sp.rect(hr, 5.0, theme::mix(theme::RAISE, theme::RAISE_2, hh), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
        sp.text(hr.center(), Align2::CENTER_CENTER, t("Copier le hash"), FontId::proportional(11.0), theme::MUTED);
        if cresp.clicked() {
            ctx.copy_text(c.hash.clone());
        }
        y += 24.0;
        let Some(d) = d else {
            sp.text(pos2(x0, y + 10.0), Align2::LEFT_TOP, t("Lecture…"), FontId::proportional(12.0), theme::FAINT);
            return;
        };
        // Corps du message (sans la première ligne, déjà en titre).
        let rest = d.body.split_once('\n').map(|(_, r)| r.trim()).unwrap_or("");
        if !rest.is_empty() {
            let mut job = egui::text::LayoutJob::default();
            job.wrap.max_width = wrap_w;
            job.wrap.max_rows = 12;
            job.append(rest, 0.0, egui::TextFormat::simple(FontId::proportional(12.5), theme::MUTED));
            let g = sp.layout_job(job);
            let h = g.size().y;
            sp.galley(pos2(x0, y), g, theme::MUTED);
            y += h + 10.0;
        }
        sp.hline(side.min.x + 1.0..=side.max.x - 1.0, y, Stroke::new(1.0, theme::BORDER));
        y += 8.0;
        sp.text(pos2(x0, y), Align2::LEFT_TOP, tr!("{} fichier(s) changé(s)  ·  clic : comparer avec le parent", d.files.len()), FontId::proportional(11.5), theme::FAINT);
        y += 22.0;
        let parent = c.parents.first().cloned();
        for (st, path) in &d.files {
            if y > side.bottom() - 24.0 {
                sp.text(pos2(x0, y), Align2::LEFT_TOP, "…", FontId::proportional(12.0), theme::FAINT);
                break;
            }
            let r = Rect::from_min_size(pos2(side.min.x + 6.0, y - 2.0), vec2(side.width() - 12.0, 24.0));
            let fresp = ui.interact(r, ui.scope_id().with(("log-file", path)), Sense::click());
            if fresp.hovered() {
                sp.rect_filled(r, 5.0, theme::RAISE_2);
            }
            let (letter, color) = match st.as_str() {
                "A" => ("A", theme::SUCCESS),
                "D" => ("D", theme::FAINT),
                "R" => ("R", theme::ACCENT_TEXT),
                _ => ("M", theme::GIT_MODIFIED),
            };
            let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            icons::paint_color(&sp, icons::file_icon(&name), Rect::from_min_size(pos2(x0, y + 2.0), vec2(16.0, 16.0)));
            let mut job = egui::text::LayoutJob::default();
            job.wrap = egui::text::TextWrapping { max_width: wrap_w - 50.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            job.append(&name, 0.0, egui::TextFormat::simple(FontId::proportional(12.5), theme::TEXT));
            let dir = Path::new(path).parent().map(|p| p.display().to_string()).unwrap_or_default();
            if !dir.is_empty() {
                job.append(&format!("   {dir}"), 0.0, egui::TextFormat::simple(FontId::proportional(11.5), theme::FAINT));
            }
            let g = sp.layout_job(job);
            sp.galley(pos2(x0 + 24.0, y + 10.0 - g.size().y / 2.0), g, theme::TEXT);
            sp.text(pos2(side.max.x - 18.0, y + 10.0), Align2::RIGHT_CENTER, letter, widgets::semibold(11.5), color);
            if fresp.clicked() {
                self.diff_request = Some((parent.clone().unwrap_or_default(), c.hash.clone(), path.clone()));
            }
            y += 26.0;
        }
        if ctx.input(|i| i.key_pressed(Key::Enter)) && !typing && let Some((_, path)) = d.files.first() {
            self.diff_request = Some((parent.unwrap_or_default(), c.hash.clone(), path.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(h: &str, p: &[&str]) -> Commit {
        Commit { hash: h.into(), parents: p.iter().map(|s| s.to_string()).collect(), author: String::new(), time: 0, refs: Vec::new(), subject: String::new() }
    }

    #[test]
    fn graph_of_a_merge() {
        // m fusionne b (branche) dans a ; a et b descendent de r.
        let commits = [c("m", &["a", "b"]), c("b", &["r"]), c("a", &["r"]), c("r", &[])];
        let g = graph(&commits);
        assert_eq!(g[0].col, 0);
        assert_eq!(g[0].bottom, [Some(2), Some(1)]);
        assert_eq!(g[1].col, 1);
        assert_eq!(g[2].col, 0);
        // a laisse r à la voie de b : r est sur la seconde voie, puis tout se ferme.
        assert_eq!(g[3].col, 1);
        assert!(g[3].bottom.is_empty());
    }

    #[test]
    fn parses_log_records() {
        let out = "h1\x1fp1 p2\x1fAnn\x1f100\x1fHEAD -> main, origin/main\x1fFix\x1e\nh2\x1f\x1fBob\x1f50\x1f\x1fInit\x1e\n";
        let v = parse(out);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].parents, ["p1", "p2"]);
        assert_eq!(v[0].refs, ["HEAD -> main", "origin/main"]);
        assert!(v[1].parents.is_empty());
    }
}
