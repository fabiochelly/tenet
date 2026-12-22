//! Les fenêtres de la mise de côté (shelf) et du choix des blocs :
//! - `PickDialog` : les fichiers modifiés et leurs blocs, à cocher, pour les mettre de côté
//!   sous un nom, ou pour choisir les blocs à valider (commit partiel) ;
//! - `ShelfList` : les mises de côté de Tenet et celles de git (stash), leur diff, et de quoi
//!   les réappliquer (en entier ou certains fichiers) ou les supprimer.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Align2, Color32, FontId, Key, Layout, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::rebaseview::frame;
use crate::shelf::{FileDiff, Sel, Shelf};
use crate::{theme, widgets};

/// Un diff unifié en couleurs (au plus `max` lignes).
pub fn diff_job(text: &str, max: usize, width: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = width;
    let font = FontId::monospace(12.0);
    for (k, l) in text.lines().enumerate() {
        if k >= max {
            job.append(&tr!("… {} ligne(s) de plus", text.lines().count() - max), 0.0, TextFormat::simple(FontId::proportional(11.5), theme::FAINT));
            break;
        }
        let (color, bg) = if l.starts_with("+++") || l.starts_with("---") || l.starts_with("diff ") || l.starts_with("index ") {
            (theme::FAINT, Color32::TRANSPARENT)
        } else if l.starts_with('+') {
            (theme::TEXT, theme::GIT_ADDED.gamma_multiply(0.22))
        } else if l.starts_with('-') {
            (theme::TEXT, theme::DANGER.gamma_multiply(0.18))
        } else if l.starts_with("@@") {
            (theme::ACCENT_TEXT, Color32::TRANSPARENT)
        } else {
            (theme::MUTED, Color32::TRANSPARENT)
        };
        let mut f = TextFormat::simple(font.clone(), color);
        f.background = bg;
        job.append(&format!("{l}\n"), 0.0, f);
    }
    job
}

/// Une case à cocher dessinée (cochée, vide, ou en partie : None).
fn check(ui: &mut Ui, state: Option<bool>, id: egui::Id) -> bool {
    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
    let r = Rect::from_center_size(r.center(), vec2(14.0, 14.0));
    let hit = ui.interact(r.expand(3.0), id, Sense::click());
    let pt = ui.painter();
    let on = state != Some(false);
    let fill = if on { theme::ACCENT } else if hit.hovered() { theme::RAISE_2 } else { theme::FIELD };
    pt.rect(r, 3.0, fill, Stroke::new(1.0, if on { theme::ACCENT } else { theme::BORDER_STRONG }), StrokeKind::Inside);
    let c = r.center();
    match state {
        Some(true) => {
            pt.add(egui::Shape::line(vec![c + vec2(-3.5, 0.0), c + vec2(-1.0, 2.5), c + vec2(3.5, -2.5)], Stroke::new(1.6, Color32::WHITE)));
        }
        None => {
            pt.hline((c.x - 3.5)..=(c.x + 3.5), c.y, Stroke::new(1.6, Color32::WHITE));
        }
        Some(false) => {}
    }
    hit.clicked()
}

type DiffSlot = Arc<Mutex<Option<Vec<FileDiff>>>>;

/// Les fichiers modifiés et leurs blocs, à cocher.
pub struct HunkPicker {
    loading: Option<DiffSlot>,
    pub diffs: Vec<FileDiff>,
    untracked: HashSet<PathBuf>,
    /// Fichiers cochés.
    pub on: HashSet<PathBuf>,
    /// Blocs écartés, par fichier.
    pub exclude: HashMap<PathBuf, HashSet<u64>>,
    /// Fichiers dépliés (leurs blocs visibles).
    pub open: HashSet<PathBuf>,
}

impl HunkPicker {
    /// `files` : (code porcelain, chemin relatif) ; `on` et `exclude` : le choix de départ.
    pub fn new(ctx: &egui::Context, top: &Path, files: Vec<(String, PathBuf)>, on: HashSet<PathBuf>, exclude: HashMap<PathBuf, HashSet<u64>>, open: HashSet<PathBuf>) -> Self {
        let untracked = files.iter().filter(|(c, _)| c.trim() == "??").map(|(_, p)| p.clone()).collect();
        let slot: DiffSlot = Default::default();
        let (s, c, top) = (slot.clone(), ctx.clone(), top.to_path_buf());
        std::thread::spawn(move || {
            let d = crate::shelf::diffs(&top, &files);
            *s.lock().unwrap() = Some(d);
            c.request_repaint();
        });
        Self { loading: Some(slot), diffs: Vec::new(), untracked, on, exclude, open }
    }

    /// Déjà lu (tests).
    pub fn ready(diffs: Vec<FileDiff>, untracked: HashSet<PathBuf>, on: HashSet<PathBuf>) -> Self {
        Self { loading: None, diffs, untracked, on, exclude: HashMap::new(), open: HashSet::new() }
    }

    pub fn loaded(&self) -> bool {
        self.loading.is_none()
    }

    fn poll(&mut self) {
        if let Some(s) = &self.loading {
            let r = s.lock().unwrap().take();
            if let Some(d) = r {
                self.diffs = d;
                self.loading = None;
                // Les blocs écartés qui n'existent plus sont oubliés.
                for f in &self.diffs {
                    if let Some(x) = self.exclude.get_mut(&f.path) {
                        let ids: HashSet<u64> = f.hunks.iter().map(|h| h.id()).collect();
                        x.retain(|i| ids.contains(i));
                    }
                }
                self.exclude.retain(|_, x| !x.is_empty());
            }
        }
    }

    /// L'état de la case d'un fichier : tout, rien, ou une partie des blocs.
    pub fn state(&self, f: &FileDiff) -> Option<bool> {
        if !self.on.contains(&f.path) {
            return Some(false);
        }
        let ex = self.exclude.get(&f.path).map_or(0, |x| f.hunks.iter().filter(|h| x.contains(&h.id())).count());
        if ex == 0 {
            Some(true)
        } else if ex >= f.hunks.len() {
            Some(false)
        } else {
            None
        }
    }

    pub fn toggle_hunk(&mut self, path: &Path, id: u64) {
        let x = self.exclude.entry(path.to_path_buf()).or_default();
        if !x.remove(&id) {
            x.insert(id);
        }
        self.on.insert(path.to_path_buf());
    }

    /// Ce qui est choisi, pour `shelf`.
    pub fn sels(&self) -> Vec<Sel> {
        self.diffs
            .iter()
            .filter(|f| self.state(f) != Some(false))
            .map(|f| Sel { path: f.path.clone(), untracked: self.untracked.contains(&f.path), exclude: self.exclude.get(&f.path).cloned().unwrap_or_default() })
            .collect()
    }

    pub fn ui(&mut self, ui: &mut Ui, max_h: f32) {
        self.poll();
        if self.loading.is_some() {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0));
                ui.label(RichText::new(t("Lecture des modifications…")).color(theme::MUTED));
            });
            return;
        }
        if self.diffs.is_empty() {
            ui.label(RichText::new(t("Aucune modification")).color(theme::FAINT));
            return;
        }
        let width = ui.available_width();
        let mut toggle_file = None;
        let mut toggle_open = None;
        let mut toggle_hunk = None;
        egui::ScrollArea::vertical().id_salt("hunk-picker").max_height(max_h).auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for f in &self.diffs {
                let state = self.state(f);
                let open = self.open.contains(&f.path);
                ui.horizontal(|ui| {
                    if check(ui, state, egui::Id::unique(("hp-file", &f.path))) {
                        toggle_file = Some((f.path.clone(), state != Some(true)));
                    }
                    let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let (r, resp) = ui.allocate_exact_size(vec2(width - 30.0, 22.0), Sense::click());
                    let pt = ui.painter();
                    if resp.hovered() {
                        pt.rect_filled(r, 4.0, theme::RAISE);
                    }
                    if !f.whole_only {
                        icons::paint(pt, if open { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::from_center_size(pos2(r.min.x + 8.0, r.center().y), vec2(12.0, 12.0)), theme::MUTED);
                    }
                    icons::paint_color(pt, icons::file_icon(&name), Rect::from_center_size(pos2(r.min.x + 26.0, r.center().y), vec2(15.0, 15.0)));
                    let dir = f.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                    let mut job = LayoutJob::default();
                    job.append(&name, 0.0, TextFormat::simple(FontId::proportional(13.0), theme::TEXT));
                    if !dir.is_empty() {
                        job.append(&format!("   {dir}"), 0.0, TextFormat::simple(FontId::proportional(11.5), theme::FAINT));
                    }
                    let detail = match f.kind {
                        'A' => t("nouveau").to_string(),
                        'D' => t("supprimé").to_string(),
                        _ if f.whole_only => t("en entier").to_string(),
                        _ => tr!("{} bloc(s)", f.hunks.len()),
                    };
                    job.append(&format!("   {detail}"), 0.0, TextFormat::simple(FontId::proportional(11.5), theme::MUTED));
                    let g = pt.layout_job(job);
                    pt.galley(pos2(r.min.x + 40.0, r.center().y - g.size().y / 2.0), g, theme::TEXT);
                    if resp.clicked() && !f.whole_only {
                        toggle_open = Some(f.path.clone());
                    }
                });
                if !open || f.whole_only {
                    continue;
                }
                for h in &f.hunks {
                    let on = state != Some(false) && !self.exclude.get(&f.path).is_some_and(|x| x.contains(&h.id()));
                    ui.horizontal(|ui| {
                        ui.add_space(22.0);
                        if check(ui, Some(on), egui::Id::unique(("hp-hunk", &f.path, h.id()))) {
                            toggle_hunk = Some((f.path.clone(), h.id()));
                        }
                        let mut text = format!("@@ -{},{} +{},{} @@{}\n", h.old_start, h.old_len, h.new_start, h.new_len, h.context);
                        for l in &h.lines {
                            text.push_str(l);
                            text.push('\n');
                        }
                        let job = diff_job(&text, 10, width - 60.0);
                        let g = ui.painter().layout_job(job);
                        let (r, resp) = ui.allocate_exact_size(vec2(width - 60.0, g.size().y + 8.0), Sense::click());
                        ui.painter().rect(r, 5.0, if on { theme::EDITOR_BG } else { theme::FIELD }, Stroke::new(1.0, if on { theme::BORDER_STRONG } else { theme::BORDER }), StrokeKind::Inside);
                        ui.painter().galley(pos2(r.min.x + 6.0, r.min.y + 4.0), g, theme::TEXT);
                        if !on {
                            ui.painter().rect_filled(r, 5.0, theme::SOLID.gamma_multiply(0.55));
                        }
                        if resp.clicked() {
                            toggle_hunk = Some((f.path.clone(), h.id()));
                        }
                    });
                }
                ui.add_space(4.0);
            }
        });
        if let Some((p, on)) = toggle_file {
            self.exclude.remove(&p);
            if on {
                self.on.insert(p);
            } else {
                self.on.remove(&p);
            }
        }
        if let Some(p) = toggle_open
            && !self.open.remove(&p)
        {
            self.open.insert(p);
        }
        if let Some((p, id)) = toggle_hunk {
            if !self.on.contains(&p) {
                // Fichier décoché : cocher un bloc ne garde que lui.
                self.on.insert(p.clone());
                let all: HashSet<u64> = self.diffs.iter().find(|f| f.path == p).map(|f| f.hunks.iter().map(|h| h.id()).filter(|&i| i != id).collect()).unwrap_or_default();
                self.exclude.insert(p, all);
            } else {
                self.toggle_hunk(&p, id);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PickMode {
    /// Mettre de côté, sous un nom.
    Shelve,
    /// Choisir les blocs à valider.
    Commit,
}

pub struct PickDialog {
    pub mode: PickMode,
    pub picker: HunkPicker,
    pub name: String,
    focus: bool,
}

pub enum PickOutcome {
    None,
    Cancel,
    Done,
}

impl PickDialog {
    pub fn new(mode: PickMode, picker: HunkPicker) -> Self {
        Self { mode, picker, name: String::new(), focus: true }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> PickOutcome {
        let mut out = PickOutcome::None;
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter)) {
            out = PickOutcome::Done;
        }
        let screen = ctx.content_rect();
        let width = 760.0f32.min(screen.width() - 40.0);
        egui::Area::new(egui::Id::unique("tenet-hunk-pick")).anchor(Align2::CENTER_TOP, vec2(0.0, screen.height() * 0.08)).order(egui::Order::Foreground).show(ctx, |ui| {
            crate::widgets::capture_input(ui);
            frame().show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    icons::paint(ui.painter(), if self.mode == PickMode::Shelve { Icon::Stash } else { Icon::IjCommit }, r, theme::ACCENT_TEXT);
                    let title = if self.mode == PickMode::Shelve { t("Mettre de côté (shelve)") } else { t("Blocs à valider") };
                    ui.label(RichText::new(title).font(widgets::medium(15.0)).color(theme::TEXT));
                    ui.label(RichText::new(t("cochez des fichiers, ou dépliez-les pour choisir des blocs")).size(12.0).color(theme::FAINT));
                });
                if self.mode == PickMode::Shelve {
                    let te = egui::TextEdit::singleline(&mut self.name).id(egui::Id::unique("tenet-shelf-name")).hint_text(t("Nom de la mise de côté")).desired_width(width).margin(vec2(8.0, 6.0));
                    let r = ui.add(te);
                    if std::mem::take(&mut self.focus) {
                        r.request_focus();
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        out = PickOutcome::Done;
                    }
                }
                ui.add_space(2.0);
                self.picker.ui(ui, (screen.height() * 0.6).max(200.0));
                ui.add_space(6.0);
                let n = self.picker.sels().len();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(tr!("{} fichier(s) choisi(s)  ·  Ctrl-Entrée : valider", n)).size(11.5).color(theme::FAINT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let label = if self.mode == PickMode::Shelve { t("Mettre de côté") } else { t("Garder ce choix") };
                        let ok = self.picker.loaded() && (n > 0 || self.mode == PickMode::Commit);
                        if ui.add_enabled_ui(ok, |ui| widgets::action_button(ui, label, false)).inner.clicked() {
                            out = PickOutcome::Done;
                        }
                        if widgets::action_button(ui, t("Annuler"), false).clicked() {
                            out = PickOutcome::Cancel;
                        }
                    });
                });
            });
        });
        if matches!(out, PickOutcome::Done) && !self.picker.loaded() {
            return PickOutcome::None;
        }
        out
    }
}

/// Ce qu'on regarde dans la liste.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entry {
    Shelf(usize),
    Stash(usize),
}

pub struct ShelfList {
    pub top: PathBuf,
    pub shelves: Vec<Shelf>,
    stashes: crate::git::RefsSlot,
    pub selected: Option<Entry>,
    /// Les fichiers cochés de la mise de côté choisie (réapplication partielle).
    pub files_on: HashSet<PathBuf>,
    /// Le fichier dont le diff est montré.
    pub focus: usize,
    preview: (String, String),
}

pub enum ListOutcome {
    None,
    Close,
    Unshelve { id: String, only: Option<Vec<PathBuf>> },
    Delete(String),
    StashApply(String, bool),
    StashDrop(String),
}

impl ShelfList {
    pub fn new(ctx: &egui::Context, top: &Path) -> Self {
        let shelves = crate::shelf::list(top);
        let mut s = Self { top: top.to_path_buf(), selected: None, files_on: HashSet::new(), focus: 0, preview: Default::default(), stashes: crate::git::refs(ctx, top), shelves };
        if !s.shelves.is_empty() {
            s.select(Entry::Shelf(0));
        }
        s
    }

    pub fn reload(&mut self, ctx: &egui::Context) {
        self.shelves = crate::shelf::list(&self.top);
        self.stashes = crate::git::refs(ctx, &self.top);
        self.selected = (!self.shelves.is_empty()).then_some(Entry::Shelf(0));
        if let Some(e) = self.selected {
            self.select(e);
        }
    }

    pub fn select(&mut self, e: Entry) {
        self.selected = Some(e);
        self.focus = 0;
        self.files_on = match e {
            Entry::Shelf(i) => self.shelves.get(i).map(|s| s.files.iter().map(|f| f.path.clone()).collect()).unwrap_or_default(),
            Entry::Stash(_) => HashSet::new(),
        };
    }

    fn stash_list(&self) -> Vec<(String, String, String)> {
        self.stashes.lock().unwrap().as_ref().map(|r| r.stashes.clone()).unwrap_or_default()
    }

    /// Le diff montré : celui du fichier choisi, ou de toute la mise de côté git.
    fn preview(&mut self) -> String {
        let key = match self.selected {
            Some(Entry::Shelf(i)) => format!("shelf{i}:{}", self.focus),
            Some(Entry::Stash(i)) => format!("stash{i}"),
            None => String::new(),
        };
        if self.preview.0 != key {
            let text = match self.selected {
                Some(Entry::Shelf(i)) => self.shelves.get(i).and_then(|s| s.files.get(self.focus).map(|f| crate::shelf::patch_text(&self.top, s, f))).unwrap_or_default(),
                Some(Entry::Stash(i)) => self.stash_list().get(i).map(|s| crate::shelf::stash_diff(&self.top, &s.0)).unwrap_or_default(),
                None => String::new(),
            };
            self.preview = (key, text);
        }
        self.preview.1.clone()
    }

    pub fn show(&mut self, ctx: &egui::Context) -> ListOutcome {
        let mut out = ListOutcome::None;
        let stashes = self.stash_list();
        let screen = ctx.content_rect();
        let width = 980.0f32.min(screen.width() - 40.0);
        let height = 560.0f32.min(screen.height() - 80.0);
        let (up, down) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown)));
        let all: Vec<Entry> = (0..self.shelves.len()).map(Entry::Shelf).chain((0..stashes.len()).map(Entry::Stash)).collect();
        if (up || down) && !all.is_empty() {
            let k = self.selected.and_then(|s| all.iter().position(|e| *e == s)).unwrap_or(0);
            let k = if up { k.saturating_sub(1) } else { (k + 1).min(all.len() - 1) };
            self.select(all[k]);
        }
        let preview = self.preview();
        egui::Area::new(egui::Id::unique("tenet-shelf-list")).anchor(Align2::CENTER_TOP, vec2(0.0, screen.height() * 0.06)).order(egui::Order::Foreground).show(ctx, |ui| {
            crate::widgets::capture_input(ui);
            frame().show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    icons::paint(ui.painter(), Icon::Stash, r, theme::WARNING);
                    ui.label(RichText::new(t("Mises de côté")).font(widgets::medium(15.0)).color(theme::TEXT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                        widgets::close_cross(ui.painter(), r.center(), 5.0, if resp.hovered() { theme::TEXT } else { theme::MUTED });
                        if resp.clicked() {
                            out = ListOutcome::Close;
                        }
                    });
                });
                let left_w = 300.0;
                ui.horizontal_top(|ui| {
                    // ---- à gauche : les mises de côté
                    ui.allocate_ui(vec2(left_w, height), |ui| {
                        ui.set_min_size(vec2(left_w, height));
                        egui::ScrollArea::vertical().id_salt("shelf-entries").auto_shrink([false, false]).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(RichText::new(t("Tenet (shelf)")).size(11.5).color(theme::FAINT));
                            if self.shelves.is_empty() {
                                ui.label(RichText::new(t("   aucune")).size(12.0).color(theme::FAINT));
                            }
                            let mut pick = None;
                            for (i, s) in self.shelves.iter().enumerate() {
                                let when = crate::history::format_ms(s.time * 1000, true);
                                let detail = if s.branch.is_empty() { tr!("{} fichier(s)  ·  {}", s.files.len(), when) } else { tr!("{} fichier(s)  ·  {}  ·  {}", s.files.len(), s.branch, when) };
                                if entry_row(ui, &s.name, &detail, Icon::Stash, self.selected == Some(Entry::Shelf(i))).clicked() {
                                    pick = Some(Entry::Shelf(i));
                                }
                            }
                            ui.add_space(8.0);
                            ui.label(RichText::new(t("git (stash)")).size(11.5).color(theme::FAINT));
                            if stashes.is_empty() {
                                ui.label(RichText::new(t("   aucune")).size(12.0).color(theme::FAINT));
                            }
                            for (i, (id, msg, when)) in stashes.iter().enumerate() {
                                if entry_row(ui, msg, &format!("{id}  ·  {when}"), Icon::Stash, self.selected == Some(Entry::Stash(i))).clicked() {
                                    pick = Some(Entry::Stash(i));
                                }
                            }
                            if let Some(e) = pick {
                                self.select(e);
                            }
                        });
                    });
                    // ---- à droite : les fichiers, le diff, les boutons
                    let right_w = ui.available_width();
                    ui.allocate_ui(vec2(right_w, height), |ui| {
                        ui.set_min_size(vec2(right_w, height));
                        ui.vertical(|ui| {
                            match self.selected {
                                Some(Entry::Shelf(i)) if i < self.shelves.len() => {
                                    let files = self.shelves[i].files.clone();
                                    let mut focus = None;
                                    let mut flip = None;
                                    egui::ScrollArea::vertical().id_salt("shelf-files").max_height(150.0).auto_shrink([false, true]).show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.y = 1.0;
                                        for (k, f) in files.iter().enumerate() {
                                            ui.horizontal(|ui| {
                                                if check(ui, Some(self.files_on.contains(&f.path)), egui::Id::unique(("shelf-file", i, k))) {
                                                    flip = Some(f.path.clone());
                                                }
                                                let kind = match f.kind {
                                                    'A' => t("nouveau"),
                                                    'D' => t("supprimé"),
                                                    _ if f.partial => t("en partie"),
                                                    _ => t("modifié"),
                                                };
                                                let label = format!("{}   {kind}", f.path.display());
                                                if ui.selectable_label(self.focus == k, RichText::new(label).size(12.5)).clicked() {
                                                    focus = Some(k);
                                                }
                                            });
                                        }
                                    });
                                    if let Some(k) = focus {
                                        self.focus = k;
                                    }
                                    if let Some(p) = flip
                                        && !self.files_on.remove(&p)
                                    {
                                        self.files_on.insert(p);
                                    }
                                }
                                Some(Entry::Stash(i)) if i < stashes.len() => {
                                    ui.label(RichText::new(&stashes[i].1).size(13.0).color(theme::TEXT));
                                }
                                _ => {
                                    ui.label(RichText::new(t("Choisissez une mise de côté à gauche.")).color(theme::FAINT));
                                }
                            }
                            ui.add_space(4.0);
                            let job = diff_job(&preview, 1500, right_w - 20.0);
                            let avail = (ui.available_height() - 44.0).max(80.0);
                            egui::Frame::new().fill(theme::EDITOR_BG).stroke(Stroke::new(1.0, theme::BORDER)).corner_radius(6).inner_margin(6).show(ui, |ui| {
                                egui::ScrollArea::both().id_salt("shelf-preview").max_height(avail - 12.0).min_scrolled_height(avail - 12.0).auto_shrink([false, false]).show(ui, |ui| {
                                    ui.label(job);
                                });
                            });
                            ui.add_space(4.0);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| match self.selected {
                                Some(Entry::Shelf(i)) if i < self.shelves.len() => {
                                    let s = &self.shelves[i];
                                    let all = self.files_on.len() == s.files.len();
                                    let label = if all { t("Réappliquer") } else { t("Réappliquer les fichiers cochés") };
                                    if ui.add_enabled_ui(!self.files_on.is_empty(), |ui| widgets::action_button(ui, label, false)).inner.clicked() {
                                        let only = (!all).then(|| s.files.iter().filter(|f| self.files_on.contains(&f.path)).map(|f| f.path.clone()).collect());
                                        out = ListOutcome::Unshelve { id: s.id.clone(), only };
                                    }
                                    if widgets::action_button(ui, t("Supprimer"), true).clicked() {
                                        out = ListOutcome::Delete(s.id.clone());
                                    }
                                }
                                Some(Entry::Stash(i)) if i < stashes.len() => {
                                    let id = stashes[i].0.clone();
                                    if widgets::action_button(ui, t("Appliquer et retirer (pop)"), false).clicked() {
                                        out = ListOutcome::StashApply(id.clone(), true);
                                    }
                                    if widgets::action_button(ui, t("Appliquer"), false).clicked() {
                                        out = ListOutcome::StashApply(id.clone(), false);
                                    }
                                    if widgets::action_button(ui, t("Supprimer"), true).clicked() {
                                        out = ListOutcome::StashDrop(id);
                                    }
                                }
                                _ => {}
                            });
                        });
                    });
                });
            });
        });
        out
    }
}

fn entry_row(ui: &mut Ui, main: &str, detail: &str, icon: Icon, selected: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
    let pt = ui.painter();
    if selected {
        pt.rect_filled(r, 6.0, theme::mix(theme::SOLID, theme::ACCENT, 0.2));
    } else if resp.hovered() {
        pt.rect_filled(r, 6.0, theme::RAISE);
    }
    icons::paint(pt, icon, Rect::from_center_size(pos2(r.min.x + 16.0, r.center().y), vec2(15.0, 15.0)), theme::WARNING);
    let clip = |s: &str, size: f32, color: Color32| {
        let mut job = LayoutJob::simple_singleline(s.to_string(), FontId::proportional(size), color);
        job.wrap = egui::text::TextWrapping { max_width: r.width() - 40.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        pt.layout_job(job)
    };
    let g = clip(main, 13.0, theme::TEXT);
    pt.galley(pos2(r.min.x + 32.0, r.min.y + 4.0), g, theme::TEXT);
    let g = clip(detail, 11.0, theme::FAINT);
    pt.galley(pos2(r.min.x + 32.0, r.min.y + 22.0), g, theme::FAINT);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_states_follow_hunks() {
        let text = "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n-a\n+b\n c\n@@ -10,2 +10,2 @@\n-x\n+y\n z\n";
        let f = FileDiff::parse(Path::new("f"), text).unwrap();
        let ids: Vec<u64> = f.hunks.iter().map(|h| h.id()).collect();
        let mut p = HunkPicker::ready(vec![f], HashSet::new(), HashSet::new());
        assert_eq!(p.state(&p.diffs[0]), Some(false));
        assert!(p.sels().is_empty());
        p.toggle_hunk(Path::new("f"), ids[0]);
        // Coché, premier bloc écarté : en partie.
        assert_eq!(p.state(&p.diffs[0]), None);
        assert_eq!(p.sels()[0].exclude, [ids[0]].into_iter().collect());
        p.toggle_hunk(Path::new("f"), ids[1]);
        assert_eq!(p.state(&p.diffs[0]), Some(false), "tous les blocs écartés");
        assert!(p.sels().is_empty());
    }
}
