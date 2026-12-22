//! Comparaison de deux dossiers (reprise de biomerge, à la manière d'Araxis) : deux colonnes
//! alignées, une rangée par nom, teintée selon son état (identique, différent, seulement à
//! gauche, seulement à droite) ; les dossiers se replient et prennent l'état de leur contenu.
//! Le parcours et la comparaison tournent dans un fil (tenet_core::dirscan) ; l'interface ne
//! redessine que quand un résultat arrive. Double-clic sur une paire de fichiers : la
//! comparaison à deux volets de tenet. Copie d'un côté à l'autre, confirmée si elle remplace.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use egui::{Align2, Color32, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use tenet_core::dirscan::{self, CopyItem, CopyOutcome, Entry, EntryUpdate, ScanEvent, ScanOptions, Status};

use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::platform::{DialogKind, DialogSlot};
use crate::{theme, widgets};

const ROW_H: f32 = 24.0;
const INDENT: f32 = 16.0;
const GUTTER: f32 = 36.0;
const PAD: f32 = 10.0;
const CARD_HEAD: f32 = 24.0;
const SIZE_W: f32 = 78.0;
const DATE_W: f32 = 112.0;
/// Pendant la comparaison, l'arbre (états des dossiers, comptes) est recalculé au plus tous
/// les 80 ms, quel que soit le nombre de lots reçus.
const REFRESH_EVERY: Duration = Duration::from_millis(80);

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Les teintes de la comparaison de fichiers (diffview) : fond de rangée et marque.
#[derive(Clone, Copy)]
struct Tint {
    zone: Color32,
    mark: Color32,
}

const INSERT: Tint = Tint { zone: rgb(0x1b2925), mark: rgb(0x9ece6a) };
const DELETE: Tint = Tint { zone: rgb(0x2c221c), mark: rgb(0xff9e64) };
const CHANGE: Tint = Tint { zone: rgb(0x211f34), mark: rgb(0xbb9af7) };
const ERROR: Tint = Tint { zone: rgb(0x2e1c20), mark: theme::DANGER };

fn tint(status: Status) -> Option<Tint> {
    match status {
        Status::Different => Some(CHANGE),
        Status::TypeMismatch | Status::Error => Some(ERROR),
        Status::LeftOnly => Some(DELETE),
        Status::RightOnly => Some(INSERT),
        Status::Same | Status::Pending => None,
    }
}

#[derive(Clone, Copy, Default)]
struct Counts {
    same: usize,
    different: usize,
    left_only: usize,
    right_only: usize,
    errors: usize,
    pending: usize,
}

/// La copie en cours : une seule à la fois.
enum Op {
    Idle,
    /// Des fichiers seront remplacés : on attend la réponse.
    Confirm { from: usize, items: Vec<CopyItem> },
    Running { cancel: Arc<AtomicBool>, rx: Receiver<(Option<CopyOutcome>, Vec<EntryUpdate>)> },
}

/// Ce que demande un clic dans le menu ou la gouttière.
enum Choice {
    Compare,
    Copy(usize),
    ExpandAll(bool),
    Refresh,
}

pub struct FolderTab {
    paths: [PathBuf; 2],
    inputs: [String; 2],
    entries: Vec<Entry>,
    expanded: Vec<bool>,
    /// Les indices des rangées affichées, dans l'ordre.
    visible: Vec<u32>,
    receiver: Option<Receiver<ScanEvent>>,
    cancel: Arc<AtomicBool>,
    options: ScanOptions,
    differences_only: bool,
    scroll: f32,
    /// Indices d'entrées, triés.
    selected: Vec<u32>,
    anchor: Option<u32>,
    reveal: bool,
    counts: Counts,
    summary: Option<String>,
    error: Option<String>,
    scanning: bool,
    walk_errors: usize,
    /// Le dialogue de choix d'un dossier, et son côté.
    dialog: Option<(usize, DialogSlot)>,
    op: Op,
    /// Une paire de fichiers à comparer dans l'onglet de comparaison de tenet.
    pub open_request: Option<[PathBuf; 2]>,
    /// Un fichier présent d'un seul côté, à ouvrir dans l'éditeur.
    pub open_file: Option<PathBuf>,
    /// Les paires ouvertes : relues au retour sur l'onglet (elles ont pu être modifiées).
    opened: Vec<(u32, PathBuf)>,
    last_frame: u64,
    message: Option<(String, bool)>,
    statuses_changed: bool,
    visible_changed: bool,
    last_refresh: Instant,
}

impl FolderTab {
    /// Un onglet de comparaison ; un dossier manquant est demandé tout de suite.
    pub fn new(ctx: &egui::Context, left: Option<PathBuf>, right: Option<PathBuf>) -> Self {
        let paths = [left.unwrap_or_default(), right.unwrap_or_default()];
        let mut tab = FolderTab {
            inputs: paths.clone().map(|p| p.display().to_string()),
            paths,
            entries: Vec::new(),
            expanded: Vec::new(),
            visible: Vec::new(),
            receiver: None,
            cancel: Arc::new(AtomicBool::new(false)),
            options: ScanOptions::default(),
            differences_only: false,
            scroll: 0.0,
            selected: Vec::new(),
            anchor: None,
            reveal: false,
            counts: Counts::default(),
            summary: None,
            error: None,
            scanning: false,
            walk_errors: 0,
            dialog: None,
            op: Op::Idle,
            open_request: None,
            open_file: None,
            opened: Vec::new(),
            last_frame: 0,
            message: None,
            statuses_changed: false,
            visible_changed: false,
            last_refresh: Instant::now(),
        };
        match tab.paths.iter().position(|p| p.as_os_str().is_empty()) {
            Some(side) => tab.browse(ctx, side),
            None => tab.rescan(ctx),
        }
        tab
    }

    pub fn title(&self) -> String {
        let name = |p: &Path| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
        if self.paths.iter().any(|p| p.as_os_str().is_empty()) {
            return t("Comparer des dossiers").to_string();
        }
        format!("{} ↔ {}", name(&self.paths[0]), name(&self.paths[1]))
    }

    /// Le texte de survol de l'onglet : les deux chemins.
    pub fn tooltip(&self) -> String {
        format!("{}\n{}", self.paths[0].display(), self.paths[1].display())
    }

    fn ready(&self) -> bool {
        self.paths.iter().all(|p| !p.as_os_str().is_empty())
    }

    /// Le dialogue du système pour choisir le dossier d'un côté.
    fn browse(&mut self, ctx: &egui::Context, side: usize) {
        if self.dialog.is_some() {
            return;
        }
        let title = if side == 0 { t("Dossier de gauche") } else { t("Dossier de droite") };
        let start = [&self.paths[side], &self.paths[1 - side]].into_iter().find(|p| p.is_dir()).cloned().or_else(crate::platform::home).unwrap_or_default();
        self.dialog = Some((side, crate::platform::file_dialog(ctx, DialogKind::OpenProject, title, start)));
    }

    fn poll_dialog(&mut self, ctx: &egui::Context) {
        let Some((side, slot)) = &self.dialog else { return };
        let Some(result) = slot.lock().unwrap().take() else { return };
        let side = *side;
        self.dialog = None;
        let Some(path) = result else { return };
        self.set_path(side, path);
        if self.paths[1 - side].as_os_str().is_empty() {
            self.browse(ctx, 1 - side);
        } else {
            self.rescan(ctx);
        }
    }

    fn set_path(&mut self, side: usize, path: PathBuf) {
        self.inputs[side] = path.display().to_string();
        self.paths[side] = path;
    }

    /// Relance tout : parcours des deux arbres, puis comparaison des fichiers, dans un fil.
    pub fn rescan(&mut self, ctx: &egui::Context) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.entries.clear();
        self.expanded.clear();
        self.visible.clear();
        self.selected.clear();
        self.anchor = None;
        self.opened.clear();
        self.scroll = 0.0;
        self.counts = Counts::default();
        self.summary = None;
        self.error = None;
        self.message = None;
        self.walk_errors = 0;
        self.receiver = None;
        self.scanning = false;
        if !self.ready() {
            return;
        }
        self.scanning = true;
        let (sender, receiver) = channel();
        self.receiver = Some(receiver);
        let [left, right] = self.paths.clone();
        let (options, cancel, ctx) = (self.options.clone(), self.cancel.clone(), ctx.clone());
        std::thread::spawn(move || dirscan::scan(left, right, options, cancel, sender, move || ctx.request_repaint()));
    }

    /// Les résultats arrivés du fil de comparaison et de la copie.
    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.receiver {
            while let Ok(event) = rx.try_recv() {
                match event {
                    ScanEvent::Tree { entries, walk_errors, walk_time: _ } => {
                        // Le premier niveau ouvert s'il est seul (un seul dossier en haut).
                        self.expanded = vec![false; entries.len()];
                        if entries.iter().filter(|e| e.parent.is_none()).count() == 1 && !entries.is_empty() {
                            self.expanded[0] = true;
                        }
                        self.entries = entries;
                        self.walk_errors = walk_errors.len();
                        self.statuses_changed = true;
                    }
                    ScanEvent::Progress(batch) => {
                        for (index, status) in batch {
                            if let Some(entry) = self.entries.get_mut(index as usize) {
                                entry.status = status;
                            }
                        }
                        self.statuses_changed = true;
                    }
                    ScanEvent::Done { total_time, bytes_compared } => {
                        self.scanning = false;
                        self.statuses_changed = true;
                        self.summary = Some(tr!("{} éléments comparés en {} ({} lus)", self.entries.len(), format_duration(total_time), format_size(bytes_compared)));
                    }
                    ScanEvent::Failed(root) => {
                        self.scanning = false;
                        self.error = Some(tr!("{} n'est pas un dossier", root));
                    }
                }
            }
        }
        if let Op::Running { rx, .. } = &self.op
            && let Ok((outcome, updates)) = rx.try_recv()
        {
            self.op = Op::Idle;
            let removed = dirscan::apply_updates(&mut self.entries, &updates);
            if !removed.is_empty() {
                let mut keep = (0..self.expanded.len() as u32).map(|i| removed.binary_search(&i).is_err());
                self.expanded.retain(|_| keep.next().unwrap_or(true));
                self.selected.clear();
                self.anchor = None;
            }
            if let Some(o) = outcome {
                self.message = Some(match o.errors.first() {
                    None => (tr!("{} élément(s) copié(s) ({})", o.copied, format_size(o.bytes)), false),
                    Some(first) => (tr!("{} élément(s) copié(s), {} erreur(s) : {}", o.copied, o.errors.len(), first), true),
                });
            }
            self.statuses_changed = true;
        }
        if self.statuses_changed {
            let due = !self.scanning || self.last_refresh.elapsed() >= REFRESH_EVERY;
            if due {
                self.statuses_changed = false;
                self.visible_changed = true;
                self.last_refresh = Instant::now();
                dirscan::aggregate(&mut self.entries);
                self.count();
            } else {
                ctx.request_repaint_after(REFRESH_EVERY);
            }
        }
        if self.visible_changed {
            self.visible_changed = false;
            self.rebuild_visible();
        }
    }

    fn count(&mut self) {
        let mut c = Counts::default();
        for entry in self.entries.iter().filter(|e| !e.is_dir()) {
            match entry.status {
                Status::Same => c.same += 1,
                Status::Different | Status::TypeMismatch => c.different += 1,
                Status::LeftOnly => c.left_only += 1,
                Status::RightOnly => c.right_only += 1,
                Status::Error => c.errors += 1,
                Status::Pending => c.pending += 1,
            }
        }
        self.counts = c;
    }

    fn rebuild_visible(&mut self) {
        self.visible.clear();
        let mut index = 0;
        while index < self.entries.len() {
            let entry = &self.entries[index];
            if self.differences_only && entry.status == Status::Same {
                index = entry.subtree_end as usize;
                continue;
            }
            self.visible.push(index as u32);
            let collapsed = entry.is_dir() && !self.expanded[index];
            index = if collapsed { entry.subtree_end as usize } else { index + 1 };
        }
    }

    fn set_all_expanded(&mut self, on: bool) {
        self.expanded.iter_mut().for_each(|e| *e = on);
        self.visible_changed = true;
    }

    /// Copier et ouvrir : comparaison finie, rien d'autre en cours.
    fn idle(&self) -> bool {
        !self.scanning && self.error.is_none() && matches!(self.op, Op::Idle)
    }

    /// Copie la sélection (et son contenu) depuis le côté `from` ; confirmée si elle remplace.
    fn start_copy(&mut self, ctx: &egui::Context, from: usize) {
        if !self.idle() || self.selected.is_empty() {
            return;
        }
        let items = dirscan::plan_copy(&self.entries, &self.selected, from);
        if items.is_empty() {
            self.message = Some((t("Rien à copier : la sélection est identique des deux côtés").into(), false));
        } else if items.iter().any(|i| i.overwrite) {
            self.op = Op::Confirm { from, items };
        } else {
            self.run_copy(ctx, Some(from), items);
        }
    }

    /// Copie (ou seulement relit, sans `from`) dans un fil, puis relit les entrées touchées.
    fn run_copy(&mut self, ctx: &egui::Context, from: Option<usize>, items: Vec<CopyItem>) {
        let targets = dirscan::recheck_targets(&self.entries, &items);
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (roots, c, ctx) = (self.paths.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let outcome = from.map(|from| dirscan::copy_items(&roots, from, &items, &c));
            let updates = dirscan::recheck(&roots, &targets, &c);
            let _ = tx.send((outcome, updates));
            ctx.request_repaint();
        });
        self.op = Op::Running { cancel, rx };
    }

    /// De retour sur l'onglet : les paires ouvertes entre-temps sont relues.
    fn recheck_opened(&mut self, ctx: &egui::Context) {
        let frame = ctx.cumulative_frame_nr();
        let back = frame > self.last_frame + 1;
        self.last_frame = frame;
        if !back || self.opened.is_empty() || !self.idle() {
            return;
        }
        let items: Vec<CopyItem> = std::mem::take(&mut self.opened)
            .into_iter()
            .filter(|(i, rel)| self.entries.get(*i as usize).is_some_and(|e| &e.rel == rel))
            .map(|(index, rel)| CopyItem { index, rel, kind: dirscan::EntryKind::File, overwrite: false })
            .collect();
        if !items.is_empty() {
            self.run_copy(ctx, None, items);
        }
    }

    /// Double-clic ou Entrée sur une rangée : déplie un dossier, compare une paire de fichiers,
    /// ouvre un fichier présent d'un seul côté.
    fn activate(&mut self, index: u32) {
        let Some(entry) = self.entries.get(index as usize) else { return };
        if entry.is_dir() {
            self.expanded[index as usize] ^= true;
            self.visible_changed = true;
            return;
        }
        match (entry.left, entry.right) {
            (Some(_), Some(_)) => {
                self.open_request = Some([self.paths[0].join(&entry.rel), self.paths[1].join(&entry.rel)]);
                self.opened.push((index, entry.rel.clone()));
            }
            (Some(_), None) => self.open_file = Some(self.paths[0].join(&entry.rel)),
            (None, Some(_)) => self.open_file = Some(self.paths[1].join(&entry.rel)),
            (None, None) => {}
        }
    }

    fn select_one(&mut self, index: u32) {
        self.selected = vec![index];
        self.anchor = Some(index);
    }

    fn select_range(&mut self, from: u32, to: u32) {
        let position = |index: u32| self.visible.iter().position(|&i| i == index);
        let (Some(a), Some(b)) = (position(from), position(to)) else {
            self.select_one(to);
            return;
        };
        self.selected = self.visible[a.min(b)..=a.max(b)].to_vec();
        self.selected.sort_unstable();
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll_dialog(&ctx);
        self.recheck_opened(&ctx);
        self.poll(&ctx);
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let painter = ui.painter_at(full);
        painter.rect_filled(full, 0.0, theme::FIELD);
        let inner = full.shrink(PAD);
        let card_w = ((inner.width() - GUTTER) / 2.0).max(60.0);
        let col_x = [inner.min.x, inner.min.x + card_w + GUTTER];
        let mut choice: Option<Choice> = None;

        // ---- les deux chemins, chacun au-dessus de sa colonne
        let bar_h = 30.0;
        let mut rescan = false;
        for side in 0..2 {
            let r = Rect::from_min_size(pos2(col_x[side], inner.min.y), vec2(card_w, bar_h));
            let field = Rect::from_min_max(r.min, pos2(r.max.x - 34.0, r.max.y));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field));
            let hint = if side == 0 { t("Dossier de gauche") } else { t("Dossier de droite") };
            let resp = child.add(egui::TextEdit::singleline(&mut self.inputs[side]).hint_text(hint).desired_width(field.width()).margin(vec2(8.0, 6.0)));
            if resp.lost_focus() {
                let path = expand_home(&self.inputs[side]);
                if path != self.paths[side] {
                    self.set_path(side, path);
                    rescan = true;
                }
            }
            let browse = Rect::from_center_size(pos2(r.max.x - 15.0, r.center().y), vec2(28.0, 28.0));
            let open = self.dialog.as_ref().is_some_and(|d| d.0 == side);
            if widgets::icon_button(ui, browse, ui.scope_id().with(("folder-browse", side)), Icon::FolderOpen, 16.0, open).on_hover_text(t("Parcourir…")).clicked() {
                self.browse(&ctx, side);
            }
        }
        let swap = Rect::from_center_size(pos2(col_x[1] - GUTTER / 2.0, inner.min.y + bar_h / 2.0), vec2(28.0, 28.0));
        if widgets::icon_button(ui, swap, ui.scope_id().with("folder-swap"), Icon::Compare, 16.0, false).on_hover_text(t("Échanger les deux côtés")).clicked() {
            self.paths.swap(0, 1);
            self.inputs.swap(0, 1);
            rescan = true;
        }
        if rescan {
            self.rescan(&ctx);
        }

        // ---- barre d'outils : filtres, actions, comptes
        let tool = Rect::from_min_size(pos2(inner.min.x, inner.min.y + bar_h + 6.0), vec2(inner.width(), 28.0));
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(tool).layout(egui::Layout::left_to_right(egui::Align::Center)));
        {
            let ui = &mut child;
            let label = |s: &str| RichText::new(s).size(12.0).color(theme::MUTED);
            if crate::widgets::checkbox(ui, &mut self.differences_only, label(t("Seulement les différences"))).changed() {
                self.visible_changed = true;
            }
            if crate::widgets::checkbox(ui, &mut self.options.respect_gitignore, label(t("Respecter .gitignore"))).changed() {
                self.rescan(&ctx);
            }
            if crate::widgets::checkbox(ui, &mut self.options.quick, label(t("Rapide (taille et date)"))).on_hover_text(t("Fichiers de même taille et de même date tenus pour identiques, sans les lire")).changed() {
                self.rescan(&ctx);
            }
            ui.add_space(8.0);
            let small = |s: &str| RichText::new(s).size(12.0);
            let can_copy = self.idle() && !self.selected.is_empty();
            if ui.add_enabled(can_copy, egui::Button::new(small(t("Copier → droite")))).on_hover_text(t("Copier la sélection de gauche à droite")).clicked() {
                choice = Some(Choice::Copy(0));
            }
            if ui.add_enabled(can_copy, egui::Button::new(small(t("← Copier à gauche")))).on_hover_text(t("Copier la sélection de droite à gauche")).clicked() {
                choice = Some(Choice::Copy(1));
            }
        }
        let mut rx = tool.max.x;
        for (icon, tip, c) in [(Icon::IjRefresh, t("Actualiser"), Choice::Refresh), (Icon::IjCollapseAll, t("Tout replier"), Choice::ExpandAll(false)), (Icon::IjExpandAll, t("Tout déplier"), Choice::ExpandAll(true))] {
            let r = Rect::from_center_size(pos2(rx - 13.0, tool.center().y), vec2(26.0, 26.0));
            let id = ui.scope_id().with(("folder-tool", tip));
            if widgets::icon_button(ui, r, id, icon, 15.0, false).on_hover_text(tip).clicked() {
                choice = Some(c);
            }
            rx -= 28.0;
        }
        // Les comptes, de droite à gauche, avant les boutons.
        let mut x = rx - 10.0;
        let c = self.counts;
        let legend: [(usize, Color32, String); 5] = [
            (c.errors, ERROR.mark, tr!("{} erreur(s)", c.errors)),
            (c.right_only, INSERT.mark, tr!("{} à droite seulement", c.right_only)),
            (c.left_only, DELETE.mark, tr!("{} à gauche seulement", c.left_only)),
            (c.different, CHANGE.mark, tr!("{} différent(s)", c.different)),
            (c.same, theme::FAINT, tr!("{} identique(s)", c.same)),
        ];
        for (n, color, text) in legend {
            if n == 0 && color == ERROR.mark {
                continue;
            }
            let g = painter.layout_no_wrap(text, FontId::proportional(12.0), if n == 0 { theme::FAINT } else { theme::MUTED });
            x -= g.size().x;
            let y = widgets::snap(&ctx, tool.center().y - g.size().y / 2.0);
            painter.galley(pos2(x, y), g, theme::MUTED);
            x -= 12.0;
            painter.rect_filled(Rect::from_center_size(pos2(x + 4.0, tool.center().y), vec2(8.0, 8.0)), 2.0, color);
            x -= 12.0;
        }

        // ---- les deux colonnes
        let foot_h = 22.0;
        let body = Rect::from_min_max(pos2(inner.min.x, tool.max.y + 8.0), pos2(inner.max.x, inner.max.y - foot_h));
        let cards = [0, 1].map(|s| Rect::from_min_max(pos2(col_x[s], body.min.y), pos2(col_x[s] + card_w, body.max.y)));
        for (side, card) in cards.iter().enumerate() {
            painter.rect(*card, 8.0, theme::EDITOR_BG, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
            let head = Rect::from_min_size(card.min, vec2(card.width(), CARD_HEAD));
            painter.hline(head.x_range().shrink(1.0), head.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
            let cy = head.center().y;
            let name = self.paths[side].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| if side == 0 { t("Gauche").into() } else { t("Droite").into() });
            painter.with_clip_rect(head.shrink(1.0)).text(pos2(head.min.x + 12.0, cy), Align2::LEFT_CENTER, name, widgets::medium(12.0), theme::MUTED);
            let (show_size, show_date) = columns(card.width());
            let right = head.max.x - 12.0;
            if show_date {
                painter.text(pos2(right, cy), Align2::RIGHT_CENTER, t("Modifié le"), FontId::proportional(11.0), theme::FAINT);
            }
            if show_size {
                let sr = if show_date { right - DATE_W } else { right };
                painter.text(pos2(sr, cy), Align2::RIGHT_CENTER, t("Taille"), FontId::proportional(11.0), theme::FAINT);
            }
        }
        let list = Rect::from_min_max(pos2(body.min.x, body.min.y + CARD_HEAD), pos2(body.max.x, body.max.y - 2.0));
        let lists = cards.map(|c| Rect::from_min_max(pos2(c.min.x + 1.0, list.min.y), pos2(c.max.x - 1.0, list.max.y)));
        let gutter = Rect::from_min_max(pos2(cards[0].max.x, list.min.y), pos2(cards[1].min.x, list.max.y));

        let center_text = |text: String, color: Color32| {
            painter.text(list.center(), Align2::CENTER_CENTER, text, FontId::proportional(13.0), color);
        };
        if !self.ready() {
            center_text(t("Choisissez les deux dossiers à comparer").into(), theme::FAINT);
        } else if let Some(e) = &self.error {
            center_text(e.clone(), theme::DANGER);
        } else if self.entries.is_empty() {
            center_text(if self.scanning { t("Parcours des dossiers…").into() } else { t("Les deux dossiers sont vides").into() }, theme::FAINT);
        } else if self.visible.is_empty() {
            center_text(t("Aucune différence").into(), theme::FAINT);
        }

        // ---- clavier, défilement, clics
        let resp = ui.interact(list, ui.scope_id().with("folder-rows"), Sense::click());
        let n = self.visible.len();
        let view_rows = (list.height() / ROW_H).floor().max(1.0) as usize;
        let modal = !matches!(self.op, Op::Idle | Op::Running { .. });
        if !modal && !ctx.egui_wants_keyboard_input() && n > 0 {
            let (up, down, pgup, pgdn, home, end, left, right, enter) = ctx.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(Modifiers::NONE, Key::PageUp),
                    i.consume_key(Modifiers::NONE, Key::PageDown),
                    i.consume_key(Modifiers::NONE, Key::Home),
                    i.consume_key(Modifiers::NONE, Key::End),
                    i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                    i.consume_key(Modifiers::NONE, Key::ArrowRight),
                    i.consume_key(Modifiers::NONE, Key::Enter),
                )
            });
            let current = self.anchor.and_then(|a| self.visible.iter().position(|&i| i == a));
            let mut target = current;
            let last = n - 1;
            if up {
                target = Some(current.map_or(0, |c| c.saturating_sub(1)));
            }
            if down {
                target = Some(current.map_or(0, |c| (c + 1).min(last)));
            }
            if pgup {
                target = Some(current.unwrap_or(0).saturating_sub(view_rows));
            }
            if pgdn {
                target = Some((current.unwrap_or(0) + view_rows).min(last));
            }
            if home {
                target = Some(0);
            }
            if end {
                target = Some(last);
            }
            if target != current
                && let Some(k) = target
            {
                self.select_one(self.visible[k]);
                self.reveal = true;
            }
            if let Some(a) = self.anchor.filter(|&a| self.entries[a as usize].is_dir()) {
                let open = self.expanded[a as usize];
                if (left && open) || (right && !open) {
                    self.expanded[a as usize] = !open;
                    self.visible_changed = true;
                } else if left && let Some(p) = self.entries[a as usize].parent {
                    self.select_one(p);
                    self.reveal = true;
                }
            }
            if enter && let Some(a) = self.anchor {
                self.activate(a);
            }
        }
        if resp.hovered() {
            let dy = ui.input(|i| i.smooth_scroll_delta.y);
            self.scroll -= dy;
        }
        if self.reveal {
            self.reveal = false;
            if let Some(k) = self.anchor.and_then(|a| self.visible.iter().position(|&i| i == a)) {
                let top = k as f32 * ROW_H;
                if top < self.scroll {
                    self.scroll = top;
                } else if top + ROW_H > self.scroll + list.height() {
                    self.scroll = top + ROW_H - list.height();
                }
            }
        }
        let max_scroll = (n as f32 * ROW_H - list.height()).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max_scroll);
        let row_at = |y: f32, scroll: f32| -> Option<usize> {
            let k = ((y - list.min.y + scroll) / ROW_H).floor();
            (k >= 0.0 && (k as usize) < n).then_some(k as usize)
        };
        let hover = resp.hover_pos().and_then(|p| row_at(p.y, self.scroll).map(|k| (k, p)));
        if !modal && let Some(p) = resp.interact_pointer_pos() {
            let modifiers = ui.input(|i| i.modifiers);
            match row_at(p.y, self.scroll).map(|k| self.visible[k]) {
                Some(index) if gutter.contains(p) && resp.clicked() => {
                    let from = if p.x > gutter.center().x { 0 } else { 1 };
                    if gutter_arrow(&self.entries[index as usize], from) {
                        self.select_one(index);
                        choice = Some(Choice::Copy(from));
                    }
                }
                Some(index) if resp.secondary_clicked() => {
                    if self.selected.binary_search(&index).is_err() {
                        self.select_one(index);
                    }
                }
                Some(index) if resp.double_clicked() => {
                    self.select_one(index);
                    if !self.entries[index as usize].is_dir() {
                        self.activate(index);
                    }
                }
                Some(index) if resp.clicked() => {
                    if modifiers.command {
                        match self.selected.binary_search(&index) {
                            Ok(at) => drop(self.selected.remove(at)),
                            Err(at) => self.selected.insert(at, index),
                        }
                        self.anchor = Some(index);
                    } else if let (true, Some(anchor)) = (modifiers.shift, self.anchor) {
                        self.select_range(anchor, index);
                    } else {
                        self.select_one(index);
                        if self.entries[index as usize].is_dir() {
                            self.activate(index);
                        }
                    }
                }
                None if resp.clicked() => {
                    self.selected.clear();
                    self.anchor = None;
                }
                _ => {}
            }
        }
        let single_pair = matches!(self.selected[..], [i] if { let e = &self.entries[i as usize]; !e.is_dir() && e.left.is_some() && e.right.is_some() });
        let can_copy = self.idle() && !self.selected.is_empty();
        resp.context_menu(|ui| {
            widgets::width(ui, 260.0);
            if widgets::Item::new(t("Comparer les deux fichiers")).icon(Some(Icon::IjVcsDiff)).enabled(single_pair).show(ui).clicked() {
                choice = Some(Choice::Compare);
                ui.close();
            }
            widgets::sep(ui);
            if widgets::Item::new(t("Copier de gauche à droite")).icon(Some(Icon::Copy)).enabled(can_copy).show(ui).clicked() {
                choice = Some(Choice::Copy(0));
                ui.close();
            }
            if widgets::Item::new(t("Copier de droite à gauche")).icon(Some(Icon::Copy)).enabled(can_copy).show(ui).clicked() {
                choice = Some(Choice::Copy(1));
                ui.close();
            }
            widgets::sep(ui);
            if widgets::Item::new(t("Tout déplier")).icon(Some(Icon::Unfold)).show(ui).clicked() {
                choice = Some(Choice::ExpandAll(true));
                ui.close();
            }
            if widgets::Item::new(t("Tout replier")).icon(Some(Icon::Fold)).show(ui).clicked() {
                choice = Some(Choice::ExpandAll(false));
                ui.close();
            }
        });

        // ---- les rangées
        let first = (self.scroll / ROW_H).floor() as usize;
        let clips = lists.map(|l| painter.with_clip_rect(l));
        let gclip = painter.with_clip_rect(gutter);
        for (k, &index) in self.visible.iter().enumerate().skip(first).take(view_rows + 2) {
            let y = list.min.y + k as f32 * ROW_H - self.scroll;
            let entry = &self.entries[index as usize];
            let selected = self.selected.binary_search(&index).is_ok();
            let hovered = hover.is_some_and(|(h, _)| h == k);
            for side in 0..2 {
                let row = Rect::from_min_size(pos2(lists[side].min.x, y), vec2(lists[side].width(), ROW_H));
                paint_row(&clips[side], row, entry, side, self.expanded[index as usize], selected, hovered);
            }
            // Gouttière : la marque de l'état ; au survol, les flèches de copie.
            let row = Rect::from_min_size(pos2(gutter.min.x, y), vec2(gutter.width(), ROW_H));
            if let Some(tn) = tint(entry.status) {
                if hovered && !modal && self.idle() {
                    for (from, glyph, x) in [(1, "←", row.min.x + 9.0), (0, "→", row.max.x - 9.0)] {
                        if gutter_arrow(entry, from) {
                            let hot = hover.is_some_and(|(_, p)| gutter.contains(p) && (p.x > gutter.center().x) == (from == 0));
                            if hot {
                                gclip.rect_filled(Rect::from_center_size(pos2(x, row.center().y), vec2(16.0, 18.0)), 4.0, theme::RAISE_2);
                            }
                            gclip.text(pos2(x, row.center().y), Align2::CENTER_CENTER, glyph, FontId::proportional(13.0), if hot { theme::TEXT } else { tn.mark });
                        }
                    }
                } else {
                    let w = if entry.is_dir() && entry.left.is_some() && entry.right.is_some() { 6.0 } else { 14.0 };
                    gclip.rect_filled(Rect::from_center_size(row.center(), vec2(w, 4.0)), 2.0, tn.mark.gamma_multiply(0.8));
                }
            }
        }
        if hover.is_some_and(|(_, p)| gutter.contains(p)) {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        // Le cadre, par-dessus les rangées.
        for card in cards {
            painter.rect_stroke(card, 8.0, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        }

        // ---- pied : progression, résumé, message
        let foot = Rect::from_min_max(pos2(inner.min.x, inner.max.y - foot_h + 4.0), inner.max);
        let (text, color) = if let Some((m, err)) = &self.message {
            (m.clone(), if *err { theme::DANGER } else { theme::MUTED })
        } else if matches!(self.op, Op::Running { .. }) {
            (t("Copie en cours…").into(), theme::MUTED)
        } else if self.scanning && !self.entries.is_empty() {
            (tr!("Comparaison des fichiers… {} restant(s)", self.counts.pending), theme::MUTED)
        } else {
            (self.summary.clone().unwrap_or_default(), theme::FAINT)
        };
        painter.text(pos2(foot.min.x + 2.0, foot.center().y), Align2::LEFT_CENTER, text, FontId::proportional(12.0), color);
        if self.walk_errors > 0 {
            painter.text(pos2(foot.max.x, foot.center().y), Align2::RIGHT_CENTER, tr!("{} élément(s) illisible(s)", self.walk_errors), FontId::proportional(12.0), theme::WARNING);
        }

        // ---- confirmation
        if let Op::Confirm { from, items } = &self.op {
            match confirm_ui(&ctx, full, *from, items) {
                Some(true) => {
                    let Op::Confirm { from, items } = std::mem::replace(&mut self.op, Op::Idle) else { unreachable!() };
                    self.run_copy(&ctx, Some(from), items);
                }
                Some(false) => self.op = Op::Idle,
                None => {}
            }
        }

        match choice {
            Some(Choice::Compare) => {
                if let [i] = self.selected[..] {
                    self.activate(i);
                }
            }
            Some(Choice::Copy(from)) => self.start_copy(&ctx, from),
            Some(Choice::ExpandAll(on)) => self.set_all_expanded(on),
            Some(Choice::Refresh) => self.rescan(&ctx),
            None => {}
        }
        if self.visible_changed {
            ctx.request_repaint();
        }
    }
}

impl Drop for FolderTab {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Op::Running { cancel, .. } = &self.op {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Une flèche de copie dans la gouttière : il faut une source et une différence copiable.
fn gutter_arrow(entry: &Entry, from: usize) -> bool {
    entry.side(from).is_some() && matches!(entry.status, Status::Different | Status::LeftOnly | Status::RightOnly)
}

/// Les colonnes « Taille » et « Modifié le », selon la largeur de la colonne.
fn columns(width: f32) -> (bool, bool) {
    (width >= 260.0, width >= 420.0)
}

/// La boîte de confirmation d'une copie qui remplace des fichiers : Some(vrai) pour copier.
fn confirm_ui(ctx: &egui::Context, area: Rect, from: usize, items: &[CopyItem]) -> Option<bool> {
    let mut answer = None;
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        return Some(false);
    }
    let width = 460.0f32.min(area.width() - 40.0);
    let pos = pos2(area.center().x - width / 2.0, area.min.y + 90.0);
    egui::Area::new(egui::Id::unique("folder-confirm")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        widgets::menu_frame().inner_margin(16).show(ui, |ui| {
            ui.set_width(width);
            let title = if from == 0 { t("Copier de gauche à droite") } else { t("Copier de droite à gauche") };
            ui.label(RichText::new(title).font(widgets::semibold(14.0)).color(theme::TEXT));
            ui.add_space(6.0);
            let overwritten: Vec<&CopyItem> = items.iter().filter(|i| i.overwrite).collect();
            ui.label(RichText::new(tr!("{} élément(s) à copier, dont {} fichier(s) remplacé(s) :", items.len(), overwritten.len())).size(12.5).color(theme::MUTED));
            ui.add_space(4.0);
            for item in overwritten.iter().take(12) {
                ui.label(RichText::new(item.rel.display().to_string()).monospace().size(12.0).color(DELETE.mark));
            }
            if overwritten.len() > 12 {
                ui.label(RichText::new(tr!("… et {} autre(s)", overwritten.len() - 12)).size(12.0).color(theme::FAINT));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let replace = egui::Button::new(RichText::new(t("Remplacer")).color(Color32::WHITE)).fill(theme::ACCENT_FILL);
                if ui.add(replace).clicked() {
                    answer = Some(true);
                }
                if ui.button(t("Ne rien copier (Échap)")).clicked() {
                    answer = Some(false);
                }
            });
        });
    });
    answer
}

fn paint_row(painter: &egui::Painter, row: Rect, entry: &Entry, side: usize, expanded: bool, selected: bool, hovered: bool) {
    let meta = entry.side(side);
    let is_dir = entry.is_dir();
    let tn = tint(entry.status);
    if selected {
        painter.rect_filled(row, 0.0, theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.24));
    } else if let Some(tn) = tn {
        // Un dossier qui contient seulement des différences reste discret ; le côté absent aussi.
        let soft = meta.is_none() || (is_dir && entry.left.is_some() && entry.right.is_some());
        painter.rect_filled(row, 0.0, if soft { theme::mix(theme::EDITOR_BG, tn.zone, 0.55) } else { tn.zone });
    }
    if hovered && !selected {
        painter.rect_filled(row, 0.0, Color32::from_white_alpha(6));
    }
    let Some(meta) = meta else { return };
    let cy = row.center().y;
    let x = row.min.x + 10.0 + entry.depth.saturating_sub(1) as f32 * INDENT;
    if is_dir {
        let icon = if expanded { Icon::ChevronDown } else { Icon::ChevronRight };
        icons::paint(painter, icon, Rect::from_center_size(pos2(x + 5.0, cy), vec2(12.0, 12.0)), theme::DECOR);
    }
    let icon_x = x + 14.0;
    let name = entry.name().to_string_lossy();
    let icon = match (is_dir, expanded) {
        (true, true) => Icon::IjFolderOpen,
        (true, false) => Icon::IjFolder,
        (false, _) => icons::file_icon(&name),
    };
    icons::paint_color(painter, icon, Rect::from_min_size(pos2(icon_x, cy - 8.0), vec2(16.0, 16.0)));
    let (show_size, show_date) = columns(row.width());
    let right = row.max.x - 12.0;
    let size_right = if show_date { right - DATE_W } else { right };
    let name_right = if show_size { size_right - SIZE_W } else { right };
    let color = match entry.status {
        Status::Pending => theme::FAINT,
        Status::Same => theme::mix(theme::MUTED, theme::TEXT, 0.5),
        _ => theme::TEXT,
    };
    let mut job = egui::text::LayoutJob::simple_singleline(name.into_owned(), FontId::proportional(13.0), color);
    job.wrap = egui::text::TextWrapping { max_width: (name_right - icon_x - 24.0).max(10.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let g = painter.layout_job(job);
    painter.galley(pos2(icon_x + 22.0, widgets::snap(painter.ctx(), cy - g.size().y / 2.0)), g, color);
    let dim = theme::FAINT;
    if show_size && !is_dir {
        painter.text(pos2(size_right, cy), Align2::RIGHT_CENTER, format_size(meta.size), FontId::proportional(11.5), dim);
    }
    if show_date && let Some(ms) = meta.modified.and_then(|m| m.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_millis() as u64) {
        painter.text(pos2(right, cy), Align2::RIGHT_CENTER, crate::history::format_ms(ms, true), FontId::proportional(11.5), dim);
    }
}

/// « ~/x » → le dossier personnel.
fn expand_home(input: &str) -> PathBuf {
    let s = input.trim();
    match s.strip_prefix('~') {
        Some(rest) => PathBuf::from(format!("{}{rest}", crate::platform::home().unwrap_or_default().display())),
        None => PathBuf::from(s),
    }
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["o", "Ko", "Mo", "Go", "To"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} o") } else { format!("{value:.1} {}", UNITS[unit]) }
}

fn format_duration(d: Duration) -> String {
    if d.as_secs() >= 1 { format!("{:.2} s", d.as_secs_f64()) } else { format!("{} ms", d.as_millis()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_home() {
        assert_eq!(format_size(512), "512 o");
        assert_eq!(format_size(1536), "1.5 Ko");
        assert_eq!(expand_home(" /tmp/x "), PathBuf::from("/tmp/x"));
        if let Some(h) = crate::platform::home() {
            assert_eq!(expand_home("~/a"), h.join("a"));
        }
    }
}
