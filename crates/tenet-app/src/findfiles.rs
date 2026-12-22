//! Rechercher / remplacer dans les fichiers (Ctrl-Maj-F, Ctrl-Maj-R) : une fenêtre comme celle
//! d'IntelliJ, mais vivante. Les résultats arrivent pendant la frappe, groupés par fichier,
//! colorés comme dans l'éditeur ; dessous, l'aperçu du résultat choisi dans son contexte. En
//! mode remplacement, chaque occurrence montre ce qu'elle deviendra ($1… développés).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use egui::{Align2, Color32, FontId, Frame, Id, Key, Margin, Modifiers, Rect, Sense, Stroke, Ui, pos2, vec2};

use crate::findui::{self, Glyph};
use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::search::{self, Hit, Job, Query};
use crate::searchview::{FileCache, Files, Galleys, Mark, code_job, layout_code, line_key};
use crate::settings::Settings;
use crate::theme;
use crate::widgets;

/// Où chercher.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    Project,
    /// Un dossier (celui du fichier courant, ou choisi dans l'explorateur).
    Dir(PathBuf),
}

pub struct FindFiles {
    pub q: Query,
    pub replace: Option<String>,
    pub scope: Scope,
    /// Le dossier du fichier courant, proposé comme portée.
    pub here: Option<PathBuf>,
    job: Option<Job<Hit>>,
    /// La recherche en cours (pour ne relancer que si elle change) et la dernière frappe.
    running: Option<(Query, Option<String>, Scope)>,
    edited: Instant,
    /// Résultats triés, emportés de la recherche à leur arrivée (sans copie).
    rows: Vec<Hit>,
    /// Ce qui se tire des résultats pour l'affichage, refait seulement quand ils changent.
    lay: Lay,
    /// Tous les résultats de la recherche lancée sont dans `rows`.
    complete: bool,
    /// Dernière reprise des résultats arrivés.
    taken_at: Instant,
    /// Recherche relancée : les résultats montrés sont encore ceux de la précédente, et ceux de
    /// la nouvelle s'amassent ici, échangés d'un coup quand elle finit (ou après [`HOLD`]) ; la
    /// liste ne se vide pas à chaque frappe pour se remplir des mêmes résultats.
    fresh: Option<(Instant, Vec<Hit>)>,
    /// Le compte montré (occurrences, fichiers) : celui de la dernière recherche finie, remplacé
    /// seulement quand la suivante finit (rien d'autre ne s'affiche à sa place entre-temps).
    shown: Option<(usize, usize)>,
    selected: usize,
    reveal: bool,
    help: Option<bool>,
    focus: bool,
    files: Files,
    /// Lignes de code mises en page, gardées d'une image à l'autre tant que ce qui les fait ne
    /// change pas : celles de la liste (par résultat) et celles de l'aperçu (par ligne).
    list_galleys: Galleys,
    preview_galleys: Galleys,
    /// Multibuffer demandé : il s'ouvre dès que la recherche est finie.
    multi: bool,
}

/// La liste mise à plat : (en-tête de fichier ?, indice du résultat), le haut de chaque ligne,
/// la hauteur totale, et les comptes de l'en-tête (fichiers, occurrences).
#[derive(Default)]
struct Lay {
    rows: Vec<(bool, usize)>,
    tops: Vec<f32>,
    total: f32,
    files: usize,
    matches: usize,
}

impl Lay {
    fn new(hits: &[Hit]) -> Self {
        let mut lay = Lay { rows: Vec::with_capacity(hits.len() + 64), tops: Vec::with_capacity(hits.len() + 64), ..Default::default() };
        let mut y = 0.0;
        for (i, h) in hits.iter().enumerate() {
            // Les octets des chemins, pas leurs composants (`Path::eq`, bien plus lent) : les
            // chemins des résultats sont tous écrits de la même façon, et triés par octets.
            if i == 0 || hits[i - 1].path.as_os_str() != h.path.as_os_str() {
                lay.rows.push((true, i));
                lay.tops.push(y);
                y += FILE_ROW;
                lay.files += 1;
            }
            lay.rows.push((false, i));
            lay.tops.push(y);
            y += ROW;
            lay.matches += h.ranges.len();
        }
        lay.total = y;
        lay
    }

    /// La ligne du résultat `i`.
    fn row_of(&self, i: usize) -> usize {
        self.rows.partition_point(|&(file, k)| k < i || (k == i && file))
    }
}

pub enum Outcome {
    None,
    Close,
    /// Ouvrir ce résultat (chemin absolu, ligne, colonne).
    Open(PathBuf, usize, usize),
    /// Tout montrer dans un onglet ; `apply` : remplacer aussitôt.
    Tab { q: Query, replace: Option<String>, scope: Option<PathBuf>, apply: bool },
    /// Tous les résultats dans un multibuffer : le texte cherché, les résultats.
    Multibuffer(String, Vec<Hit>),
}

/// La pause de frappe avant de lancer la recherche : la durée de la précédente, entre ces deux.
const PAUSE_MIN: Duration = Duration::from_millis(40);
const PAUSE_MAX: Duration = Duration::from_millis(140);
/// La durée de la dernière recherche finie (en ms), d'une ouverture de la fenêtre à l'autre :
/// la pause de frappe attendue avant d'en lancer une autre en dépend.
static LAST_TOOK_MS: AtomicU64 = AtomicU64::new(140);

/// Pendant la recherche, les résultats arrivés sont repris au plus à cette cadence.
const TAKE_EVERY: Duration = Duration::from_millis(40);
/// Recherche relancée pendant la frappe : les anciens résultats restent montrés jusqu'à la fin
/// de la nouvelle, au plus ce temps (une recherche lente montre ensuite les siens au fil de l'eau).
const HOLD: Duration = Duration::from_millis(250);

const ROW: f32 = 24.0;
const FILE_ROW: f32 = 28.0;

impl FindFiles {
    pub fn new(text: String, replace: bool, here: Option<PathBuf>, last: Option<&Query>) -> Self {
        let mut q = last.cloned().unwrap_or_default();
        if !text.is_empty() || last.is_none() {
            q.text = text;
        }
        Self {
            q,
            replace: replace.then(String::new),
            scope: Scope::Project,
            here,
            job: None,
            running: None,
            edited: Instant::now() - Duration::from_secs(1),
            rows: Vec::new(),
            lay: Lay::default(),
            complete: false,
            taken_at: Instant::now(),
            fresh: None,
            shown: None,
            selected: 0,
            reveal: false,
            help: None,
            focus: true,
            files: Files::default(),
            list_galleys: Galleys::default(),
            preview_galleys: Galleys::default(),
            multi: false,
        }
    }

    /// Le nombre de résultats montrés.
    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.rows.len()
    }

    /// La recherche voulue est lancée et finie.
    #[cfg(test)]
    pub fn done(&self) -> bool {
        self.running.as_ref() == Some(&(self.q.clone(), self.replace.clone(), self.scope.clone())) && self.job.is_some() && self.complete
    }

    /// La recherche lancée est celle du texte et des options affichés.
    #[cfg(test)]
    pub fn current(&self) -> bool {
        self.running.as_ref() == Some(&(self.q.clone(), self.replace.clone(), self.scope.clone()))
    }

    /// Les résultats dans un multibuffer, sans passer par un onglet de résultats.
    pub fn open_multibuffer(&mut self) {
        self.multi = true;
    }

    pub fn help_open(&self) -> bool {
        self.help.is_some()
    }

    fn scope_path(&self) -> Option<PathBuf> {
        match &self.scope {
            Scope::Project => None,
            Scope::Dir(d) => Some(d.clone()),
        }
    }

    /// Relance la recherche quand le texte ou une option a changé (après une courte pause de
    /// frappe), et reprend les résultats arrivés.
    fn update(&mut self, ctx: &egui::Context, root: &Path, settings: &Settings, excluded: &[PathBuf]) {
        let want = (self.q.clone(), self.replace.clone(), self.scope.clone());
        if self.running.as_ref() != Some(&want) {
            if self.q.text.is_empty() {
                self.job = None;
                self.clear_rows();
                self.shown = None;
                self.running = Some(want);
                return;
            }
            // La pause de frappe attendue : celle d'une recherche rapide (petit projet, fichiers
            // en cache) est courte, une recherche remplacée à la touche suivante ne coûtant
            // presque rien ; celle d'une recherche lente, 140 ms, comme avant.
            let pause = Duration::from_millis(LAST_TOOK_MS.load(Ordering::Relaxed)).clamp(PAUSE_MIN, PAUSE_MAX);
            let wait = pause.saturating_sub(self.edited.elapsed());
            if !wait.is_zero() {
                ctx.request_repaint_after(wait);
                return;
            }
            self.job = Some(search::grep_query(ctx, root, &self.q, self.replace.as_deref(), self.scope_path().as_deref(), settings, excluded));
            self.running = Some(want);
            self.complete = false;
            if self.rows.is_empty() {
                self.fresh = None;
                self.selected = 0;
            } else {
                self.fresh = Some((Instant::now(), Vec::new()));
            }
        }
        if let Some(job) = &self.job
            && let Some((since, fresh)) = &mut self.fresh
        {
            let (new, done) = job.take_new();
            search::merge_hits(fresh, new);
            if !done && since.elapsed() < HOLD {
                ctx.request_repaint_after(Duration::from_millis(15));
                return;
            }
            // L'échange : la ligne choisie reste choisie si elle est encore trouvée.
            let (_, fresh) = self.fresh.take().unwrap();
            let was = self.rows.get(self.selected).map(|h| (h.path.clone(), h.line));
            let old = std::mem::replace(&mut self.rows, fresh);
            if old.len() > 1000 {
                crate::sheet::app::drop_later(old);
            }
            self.selected = was.and_then(|(p, l)| self.rows.iter().position(|h| h.path == p && h.line == l)).unwrap_or(0);
            self.complete = done;
            if done && let Some(took) = job.shared.lock().unwrap().took {
                LAST_TOOK_MS.store(took.as_millis() as u64, Ordering::Relaxed);
            }
            self.lay = Lay::new(&self.rows);
            self.taken_at = Instant::now();
            return;
        }
        if let Some(job) = &self.job
            && !self.complete
        {
            // Pendant la recherche, les résultats sont repris au plus toutes les 40 ms (sauf les
            // premiers) : chaque reprise refusionne toute la liste, et la frappe dans le champ
            // fait des images bien plus souvent que ça.
            let since = self.taken_at.elapsed();
            if !self.rows.is_empty() && since < TAKE_EVERY {
                ctx.request_repaint_after(TAKE_EVERY - since);
                return;
            }
            self.taken_at = Instant::now();
            // Les résultats arrivés depuis l'image précédente sont emportés, pas copiés (copier
            // 20 000 résultats, leurs chemins et leurs textes, coûtait des ms par image), puis
            // glissés parmi les autres fichier par fichier ([`search::merge_hits`]). Même ordre
            // que celui de la recherche finie (fichier, puis ligne : une ligne n'a qu'un résultat).
            let (new, done) = job.take_new();
            if !new.is_empty() || done != self.complete {
                search::merge_hits(&mut self.rows, new);
                self.complete = done;
                if done && let Some(took) = job.shared.lock().unwrap().took {
                    LAST_TOOK_MS.store(took.as_millis() as u64, Ordering::Relaxed);
                }
                self.selected = self.selected.min(self.rows.len().saturating_sub(1));
                self.lay = Lay::new(&self.rows);
            }
        }
    }

    /// Oublie les résultats montrés ; des milliers se libèrent sur un autre fil (des dizaines
    /// de milliers d'allocations : des ms sur le fil de l'interface, à la frappe).
    fn clear_rows(&mut self) {
        let rows = std::mem::take(&mut self.rows);
        if rows.len() > 1000 {
            crate::sheet::app::drop_later(rows);
        }
        self.lay = Lay::default();
        self.complete = false;
        self.fresh = None;
    }

    fn file(&mut self, ctx: &egui::Context, root: &Path, rel: &Path, line: usize) -> Option<&mut FileCache> {
        self.files.get(ctx, root, rel, line)
    }
}

/// La fenêtre. `root` : racine du projet.
pub fn show(ctx: &egui::Context, root: &Path, settings: &Settings, excluded: &[PathBuf], st: &mut FindFiles) -> Outcome {
    let mut prof = crate::prof::Frame::new();
    st.update(ctx, root, settings, excluded);
    crate::prof::mark(&mut prof, "résultats repris");
    let qid = Id::unique("ff-query");
    let rid = Id::unique("ff-replace");
    let mid = Id::unique("ff-mask");
    let (up, down, enter, ctrl_enter, esc, pgup, pgdn) = ctx.input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::ArrowUp),
            i.consume_key(Modifiers::NONE, Key::ArrowDown),
            i.consume_key(Modifiers::NONE, Key::Enter),
            i.consume_key(Modifiers::COMMAND, Key::Enter),
            i.key_pressed(Key::Escape),
            i.consume_key(Modifiers::NONE, Key::PageUp),
            i.consume_key(Modifiers::NONE, Key::PageDown),
        )
    });
    let n = st.rows.len();
    if n > 0 {
        let step = |d: isize, s: usize| (s as isize + d).clamp(0, n as isize - 1) as usize;
        if down {
            st.selected = step(1, st.selected);
            st.reveal = true;
        }
        if up {
            st.selected = step(-1, st.selected);
            st.reveal = true;
        }
        if pgdn {
            st.selected = step(10, st.selected);
            st.reveal = true;
        }
        if pgup {
            st.selected = step(-10, st.selected);
            st.reveal = true;
        }
    }
    let mut out = Outcome::None;
    let screen = ctx.content_rect();
    let width = (screen.width() - 80.0).clamp(560.0, 1040.0);
    let height = (screen.height() - 120.0).clamp(420.0, 760.0);
    let (files_n, matches) = (st.lay.files, st.lay.matches);
    if st.complete {
        st.shown = Some((matches, files_n));
    }
    let (done, error) = st.job.as_ref().map_or((true, None), |j| {
        let s = j.shared.lock().unwrap();
        (s.done, s.error.clone())
    });
    let pending = st.running.as_ref() != Some(&(st.q.clone(), st.replace.clone(), st.scope.clone()));
    let mut help_at = None;
    let resp = egui::Area::new(Id::unique("find-files")).fixed_pos(pos2(screen.center().x - width / 2.0, screen.top() + 48.0)).order(egui::Order::Foreground).show(ctx, |ui| {
        Frame::new()
            .fill(theme::SOLID)
            .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
            .corner_radius(14)
            .shadow(egui::Shadow { offset: [0, 28], blur: 70, spread: 0, color: Color32::from_black_alpha(150) })
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(width - 28.0);
                ui.set_height(height - 28.0);
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                let w = ui.available_width();
                // En-tête : titre, résumé, portée.
                ui.horizontal(|ui| {
                    let title = if st.replace.is_some() { t("Remplacer dans les fichiers") } else { t("Rechercher dans les fichiers") };
                    let (icon, tint) = if st.replace.is_some() { (Icon::Edit, findui::REPLACE_TINT) } else { (Icon::Magnifier, findui::FIND_TINT) };
                    let (b, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                    ui.painter().rect(b, 8.0, widgets::alpha(tint, 0.18), Stroke::new(1.0, widgets::alpha(tint, 0.45)), egui::StrokeKind::Inside);
                    icons::paint(ui.painter(), icon, b.shrink(6.0), tint);
                    ui.label(egui::RichText::new(title).font(widgets::medium(15.0)).color(theme::TEXT));
                    let summary = if let Some((msg, _)) = st.q.regex.then(|| findui::regex_problem(&st.q.text)).flatten() {
                        (format!("{} : {msg}", t("Regex invalide")), theme::DANGER)
                    } else if let Some(e) = &error {
                        (e.clone(), theme::DANGER)
                    } else if st.q.text.is_empty() {
                        (String::new(), theme::FAINT)
                    } else {
                        match st.shown {
                            Some((0, _)) => (t("Aucun résultat").to_string(), theme::DANGER),
                            Some((m, f)) => (tr!("{} occurrence(s) dans {} fichier(s)", m, f), theme::MUTED),
                            None => (String::new(), theme::FAINT),
                        }
                    };
                    if !summary.0.is_empty() {
                        let tint = if summary.1 == theme::MUTED { findui::FIND_TINT } else { summary.1 };
                        let g = ui.painter().layout_no_wrap(summary.0, FontId::proportional(12.0), tint);
                        let (r, _) = ui.allocate_exact_size(vec2(g.size().x + 20.0, 24.0), Sense::hover());
                        ui.painter().rect(r, 12.0, widgets::alpha(tint, 0.14), Stroke::new(1.0, widgets::alpha(tint, 0.40)), egui::StrokeKind::Inside);
                        ui.painter().galley(pos2(r.left() + 10.0, r.center().y - g.size().y / 2.0), g, tint);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Portée : segments « Projet » / « Dossier ».
                        let seg = |ui: &mut Ui, label: String, on: bool, salt: &str| -> bool {
                            let g = ui.painter().layout_no_wrap(label, FontId::proportional(12.5), theme::TEXT);
                            let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 20.0, 26.0), Sense::click());
                            let _ = salt;
                            let hv = widgets::ease(ui.ctx(), resp.id, resp.hovered());
                            if on {
                                ui.painter().rect_filled(r, 6.0, theme::mix(theme::RAISE_2, theme::ACCENT, 0.25));
                            } else if hv > 0.0 {
                                ui.painter().rect_filled(r, 6.0, theme::RAISE.gamma_multiply(hv));
                            }
                            ui.painter().galley_with_override_text_color(pos2(r.center().x - g.size().x / 2.0, r.center().y - g.size().y / 2.0), g, if on { theme::TEXT } else { theme::MUTED });
                            resp.clicked()
                        };
                        if let Some(here) = st.here.clone() {
                            let name = here.strip_prefix(root).unwrap_or(&here).display().to_string();
                            let name = if name.is_empty() { ".".into() } else { name };
                            let on = st.scope == Scope::Dir(here.clone());
                            if seg(ui, tr!("Dossier {}", name), on, "dir") {
                                st.scope = Scope::Dir(here);
                                st.edited = Instant::now() - Duration::from_secs(1);
                            }
                        } else if let Scope::Dir(d) = st.scope.clone() {
                            let name = d.strip_prefix(root).unwrap_or(&d).display().to_string();
                            seg(ui, tr!("Dossier {}", name), true, "dir");
                        }
                        if seg(ui, t("Projet").to_string(), st.scope == Scope::Project, "proj") {
                            st.scope = Scope::Project;
                            st.edited = Instant::now() - Duration::from_secs(1);
                        }
                    });
                });
                // Champs.
                let fw = w;
                let bad = error.is_some() && st.q.regex;
                let syntax = if st.q.regex { findui::Syntax::Regex } else { findui::Syntax::Plain };
                let f = findui::field_ex(ui, qid, &mut st.q.text, t("Texte à chercher"), Icon::Magnifier, fw, bad, Some(findui::Opts { case: &mut st.q.case, word: &mut st.q.word, regex: &mut st.q.regex }), syntax);
                if f.resp.changed() || f.toggled {
                    st.edited = Instant::now();
                }
                if f.help {
                    help_at = Some((false, f.resp.rect.left_bottom()));
                }
                if std::mem::take(&mut st.focus) {
                    // La sélection de l'éditeur reprise : toute sélectionnée, la frappe la remplace.
                    findui::select_all(ui.ctx(), f.resp.id, &st.q.text);
                    f.resp.request_focus();
                }
                let regex = st.q.regex;
                if let Some(r) = &mut st.replace {
                    let hint = if regex { t("Remplacer par ($1, ${nom}…)") } else { t("Remplacer par") };
                    let syntax = if regex { findui::Syntax::Replace } else { findui::Syntax::Plain };
                    let f = findui::field_ex(ui, rid, r, hint, Icon::Edit, fw, false, None, syntax);
                    if f.resp.changed() {
                        st.edited = Instant::now();
                    }
                }
                ui.horizontal(|ui| {
                    let mw = (fw * 0.5).max(260.0);
                    let f = findui::field(ui, mid, &mut st.q.mask, t("Filtre de fichiers : *.php, !vendor/"), Icon::Files, mw, false, None);
                    if f.resp.changed() {
                        st.edited = Instant::now();
                    }
                    if regex && findui::tool(ui, Id::unique("ff-help"), Glyph::Icon(Icon::Help), t("Aide des expressions régulières"), true) {
                        help_at = Some((st.replace.is_some(), ui.min_rect().left_bottom()));
                    }
                });
                // Résultats et aperçu.
                let list_h = ((ui.available_height() - 44.0) * 0.5).max(120.0);
                let (list, _) = ui.allocate_exact_size(vec2(w, list_h), Sense::hover());
                ui.painter().rect(list, 8.0, theme::EDITOR_BG, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list.shrink(4.0)));
                crate::prof::mark(&mut prof, "en-tête et champs");
                if let Some(o) = results(&mut child, root, st) {
                    out = o;
                }
                crate::prof::mark(&mut prof, "liste");
                let prev_h = ui.available_height() - 40.0;
                let (prev, _) = ui.allocate_exact_size(vec2(w, prev_h.max(60.0)), Sense::hover());
                preview(ui, root, st, prev);
                crate::prof::mark(&mut prof, "aperçu");
                // Pied : touches, bouton.
                ui.horizontal(|ui| {
                    // Les touches utiles, en pastilles.
                    for (keys, what) in [("↑↓".to_string(), t("choisir")), (crate::i18n::key("Entrée").to_string(), t("ouvrir")), (format!("Ctrl-{}", crate::i18n::key("Entrée")), t("tout dans un onglet")), (crate::i18n::key("Échap").to_string(), t("fermer"))] {
                        let g = ui.painter().layout_no_wrap(keys.to_string(), FontId::proportional(11.0), theme::MUTED);
                        let (cap, _) = ui.allocate_exact_size(vec2(g.size().x + 12.0, 20.0), Sense::hover());
                        ui.painter().rect(cap, 4.0, theme::RAISE, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
                        ui.painter().galley(pos2(cap.center().x - g.size().x / 2.0, cap.center().y - g.size().y / 2.0), g, theme::MUTED);
                        ui.label(egui::RichText::new(what).size(12.0).color(theme::FAINT));
                        ui.add_space(8.0);
                    }
                    ui.allocate_exact_size(vec2(10.0, 32.0), Sense::hover());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if st.replace.is_some() {
                            let label = tr!("Tout remplacer ({})", matches);
                            if findui::text_button(ui, Id::unique("ff-replace-all"), &label, t("Remplace dans tous les fichiers trouvés (Ctrl-Z dans les onglets ouverts, historique local pour les autres)"), true, matches > 0 && done && !pending) {
                                out = Outcome::Tab { q: st.q.clone(), replace: st.replace.clone(), scope: st.scope_path(), apply: true };
                            }
                        }
                        if findui::text_button(ui, Id::unique("ff-tab"), t("Ouvrir dans un onglet"), "Ctrl-Entrée", st.replace.is_none(), n > 0) {
                            out = Outcome::Tab { q: st.q.clone(), replace: st.replace.clone(), scope: st.scope_path(), apply: false };
                        }
                        let tip = crate::commands::with_keys(t("Chaque résultat dans un extrait modifiable en place"), crate::commands::Cmd::OpenMultibuffer);
                        if findui::text_button(ui, Id::unique("ff-multi"), "Multibuffer", &tip, false, n > 0) {
                            st.multi = true;
                        }
                    });
                });
            });
    });
    if let Some(p) = prof {
        p.finish("  fenêtre de recherche");
    }
    if let Some((replace, at)) = help_at {
        st.help = if st.help.is_some() { None } else { Some(replace) };
        if st.help.is_some() {
            ctx.data_mut(|d| d.insert_temp(Id::unique("ff-help-at"), at));
        }
    }
    let mut help_open = false;
    if let Some(replace) = st.help {
        help_open = true;
        let at = ctx.data(|d| d.get_temp::<egui::Pos2>(Id::unique("ff-help-at"))).unwrap_or(screen.center());
        let (insert, close) = findui::regex_help(ctx, at, replace);
        if let Some(tok) = insert {
            let target = if replace { st.replace.as_mut().unwrap_or(&mut st.q.text) } else { &mut st.q.text };
            findui::insert_token(target, tok);
            st.edited = Instant::now();
            ctx.memory_mut(|m| m.request_focus(if replace { rid } else { qid }));
        }
        if close && help_at.is_none() {
            st.help = None;
        }
    }
    if !matches!(out, Outcome::None) {
        return out;
    }
    if esc && !help_open {
        return Outcome::Close;
    }
    // Pas pendant la recherche : il manquerait des résultats, ou ce seraient ceux d'avant.
    if st.multi && !pending && (st.complete || st.job.is_none()) {
        st.multi = false;
        if !st.rows.is_empty() {
            return Outcome::Multibuffer(st.q.text.clone(), std::mem::take(&mut st.rows));
        }
    }
    if ctrl_enter && n > 0 {
        return Outcome::Tab { q: st.q.clone(), replace: st.replace.clone(), scope: st.scope_path(), apply: false };
    }
    let in_mask = ctx.memory(|m| m.has_focus(mid));
    if enter && !in_mask && let Some(h) = st.rows.get(st.selected) {
        return Outcome::Open(root.join(&h.path), h.line, h.col);
    }
    let outside = ctx.input(|i| i.pointer.any_pressed()) && !resp.response.contains_pointer() && !help_open;
    if outside { Outcome::Close } else { Outcome::None }
}

/// La liste : un en-tête par fichier, puis ses lignes. Double-clic : ouvrir.
fn results(ui: &mut Ui, root: &Path, st: &mut FindFiles) -> Option<Outcome> {
    let mut out = None;
    if st.rows.is_empty() {
        let r = ui.max_rect();
        let msg = if st.q.text.is_empty() { t("Tapez le texte à chercher") } else { "" };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, msg, FontId::proportional(13.0), theme::FAINT);
        return None;
    }
    let lay = std::mem::take(&mut st.lay);
    let (rows, tops) = (&lay.rows, &lay.tops);
    let height = |k: usize| if rows[k].0 { FILE_ROW } else { ROW };
    let total = lay.total;
    let sel_row = lay.row_of(st.selected).min(rows.len().saturating_sub(1));
    let mut area = egui::ScrollArea::vertical().id_salt("ff-results").auto_shrink([false, false]);
    if std::mem::take(&mut st.reveal) {
        let view_h = ui.available_height();
        let y = tops[sel_row];
        let off = ui.ctx().data(|d| d.get_temp::<f32>(Id::unique("ff-offset"))).unwrap_or(0.0);
        if y < off {
            area = area.vertical_scroll_offset((y - FILE_ROW).max(0.0));
        } else if y + ROW > off + view_h {
            area = area.vertical_scroll_offset(y + ROW - view_h);
        }
    }
    let o = area.show_viewport(ui, |ui, vp| {
        ui.set_height(total);
        let w = ui.available_width();
        let origin = ui.min_rect().top();
        let first = tops.partition_point(|&t| t + 30.0 < vp.min.y);
        for k in first..rows.len() {
            if tops[k] > vp.max.y {
                break;
            }
            let (is_file, i) = rows[k];
            let r = Rect::from_min_size(pos2(ui.min_rect().left(), origin + tops[k]), vec2(w, height(k)));
            let hit = st.rows[i].clone();
            if is_file {
                let name = hit.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let dir = hit.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                icons::paint_color(ui.painter(), icons::file_icon(&name), Rect::from_min_size(pos2(r.left() + 8.0, r.center().y - 8.0), vec2(16.0, 16.0)));
                let g = ui.painter().layout_no_wrap(name, widgets::medium(12.5), theme::TEXT);
                let x = r.left() + 30.0;
                let gw = g.size().x;
                ui.painter().galley(pos2(x, r.center().y - g.size().y / 2.0), g, theme::TEXT);
                ui.painter().text(pos2(x + gw + 8.0, r.center().y), Align2::LEFT_CENTER, dir, FontId::proportional(11.5), theme::FAINT);
                let count: usize = st.rows.iter().skip(i).take_while(|h| h.path == hit.path).map(|h| h.ranges.len()).sum();
                let g = ui.painter().layout_no_wrap(count.to_string(), FontId::proportional(11.0), findui::FIND_TINT);
                let pill = Rect::from_min_max(pos2(r.right() - 14.0 - g.size().x - 12.0, r.center().y - 9.0), pos2(r.right() - 10.0, r.center().y + 9.0));
                ui.painter().rect_filled(pill, 9.0, widgets::alpha(findui::FIND_TINT, 0.16));
                ui.painter().galley(pos2(pill.center().x - g.size().x / 2.0, pill.center().y - g.size().y / 2.0), g, findui::FIND_TINT);
                continue;
            }
            let resp = ui.interact(r, Id::unique(("ff-row", i)), Sense::click());
            let sel = i == st.selected;
            if sel {
                ui.painter().rect_filled(r.shrink2(vec2(2.0, 0.0)), 5.0, theme::mix(theme::EDITOR_BG, findui::FIND_TINT, 0.18));
                ui.painter().rect_filled(Rect::from_min_size(pos2(r.left() + 2.0, r.top() + 4.0), vec2(3.0, r.height() - 8.0)), 1.5, findui::FIND_TINT);
            } else if resp.hovered() {
                ui.painter().rect_filled(r.shrink2(vec2(2.0, 0.0)), 5.0, theme::RAISE.gamma_multiply(0.6));
            }
            ui.painter().text(pos2(r.left() + 56.0, r.center().y), Align2::RIGHT_CENTER, (hit.line + 1).to_string(), FontId::monospace(11.0), if sel { theme::ACCENT_TEXT } else { theme::FAINT });
            let spans = st.file(ui.ctx(), root, &hit.path, hit.line).map(|f| f.spans(hit.line).to_vec()).unwrap_or_default();
            let indent = hit.text.chars().take_while(|c| c.is_whitespace()).count();
            let mark = if st.replace.is_some() { Mark::Replace("") } else { Mark::Find };
            let avail = r.width() - 72.0;
            let col0 = hit.ranges.first().map_or(0, |r| r.0);
            let fits = (avail / 7.5) as usize;
            let (from, cut) = if col0 > indent + fits * 2 / 3 { (col0.saturating_sub(16), true) } else { (indent, false) };
            let key = line_key(&hit.text, &spans, &hit.ranges, &hit.repl, from, mark, cut, avail, ui.ctx().pixels_per_point());
            let g = st.list_galleys.get(key, || {
                let mut job = code_job(&hit.text, &spans, &hit.ranges, &hit.repl, from, mark, cut, avail);
                job.wrap = egui::text::TextWrapping { max_width: avail, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                layout_code(ui.painter(), job)
            });
            ui.painter().with_clip_rect(r).galley(pos2(r.left() + 66.0, r.center().y - g.size().y / 2.0), g, theme::CODE_TEXT);
            if resp.clicked() {
                st.selected = i;
            }
            if resp.double_clicked() {
                out = Some(Outcome::Open(root.join(&hit.path), hit.line, hit.col));
            }
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(Id::unique("ff-offset"), o.state.clamped_offset().y));
    st.lay = lay;
    out
}

/// Le retrait que ces lignes ont toutes, les vides à part : une seule ligne sans retrait
/// (`namespace`, `class`) l'annule.
fn common_indent<'a>(lines: impl Iterator<Item = &'a str>) -> usize {
    lines.filter(|l| !l.trim().is_empty()).map(|l| l.chars().take_while(|c| c.is_whitespace()).count()).min().unwrap_or(0)
}

/// L'aperçu du résultat choisi : quelques lignes autour, colorées, l'occurrence marquée.
fn preview(ui: &mut Ui, root: &Path, st: &mut FindFiles, rect: Rect) {
    ui.painter().rect(rect, 8.0, theme::EDITOR_BG, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
    let Some(hit) = st.rows.get(st.selected).cloned() else { return };
    let replace = st.replace.is_some();
    // Les résultats du même fichier se suivent (triés par chemin) : autour de la sélection.
    let sel = st.selected;
    let first_same = sel - st.rows[..sel].iter().rev().take_while(|h| h.path == hit.path).count();
    let last_same = sel + st.rows[sel..].iter().take_while(|h| h.path == hit.path).count();
    let same: Vec<&Hit> = st.rows[first_same..last_same].iter().collect();
    let galleys = &mut st.preview_galleys;
    let Some(file) = st.files.get(ui.ctx(), root, &hit.path, hit.line) else { return };
    let line_h = 19.0;
    let n = ((rect.height() - 34.0) / line_h).floor().max(1.0) as usize;
    let first = hit.line.saturating_sub(n / 2);
    let last = (first + n).min(file.lines.len());
    // Titre : chemin et ligne.
    let pt = ui.painter().with_clip_rect(rect);
    pt.text(pos2(rect.left() + 12.0, rect.top() + 15.0), Align2::LEFT_CENTER, format!("{}:{}", hit.path.display(), hit.line + 1), FontId::proportional(11.5), theme::MUTED);
    pt.hline((rect.left() + 1.0)..=(rect.right() - 1.0), rect.top() + 29.5, Stroke::new(1.0, theme::BORDER));
    let common = common_indent((first..last).map(|l| file.lines[l].as_ref()));
    for (k, l) in (first..last).enumerate() {
        let y = rect.top() + 34.0 + k as f32 * line_h;
        let row = Rect::from_min_size(pos2(rect.left() + 1.0, y), vec2(rect.width() - 2.0, line_h));
        if l == hit.line {
            pt.rect_filled(row, 0.0, theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.12));
            pt.rect_filled(Rect::from_min_size(row.min, vec2(2.5, line_h)), 0.0, theme::ACCENT);
        }
        pt.text(pos2(rect.left() + 46.0, row.center().y), Align2::RIGHT_CENTER, (l + 1).to_string(), FontId::monospace(11.0), if l == hit.line { theme::ACCENT_TEXT } else { theme::FAINT });
        let (text, spans) = file.line(l).unwrap_or(("", &[]));
        let h = same.iter().find(|h| h.line == l);
        let ranges: &[(usize, usize)] = h.map_or(&[], |h| h.ranges.as_slice());
        let repl: &[String] = h.map_or(&[], |h| h.repl.as_slice());
        let mark = if replace { Mark::Replace("") } else { Mark::Find };
        let width = rect.width() - 70.0;
        let key = line_key(text, spans, ranges, repl, common, mark, false, width, ui.ctx().pixels_per_point());
        let g = galleys.get(key, || {
            let mut job = code_job(text, spans, ranges, repl, common, mark, false, width);
            job.wrap = egui::text::TextWrapping { max_width: width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            layout_code(&pt, job)
        });
        pt.galley(pos2(rect.left() + 58.0, row.center().y - g.size().y / 2.0), g, theme::CODE_TEXT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(path: &str, line: usize, n: usize) -> Hit {
        Hit { path: PathBuf::from(path), line, col: 0, text: String::new(), ranges: vec![(0, 1); n], repl: Vec::new(), group: None }
    }

    /// L'aperçu ne retire que le retrait commun à toutes les lignes : « namespace » reste entier.
    #[test]
    fn preview_never_cuts_unindented_lines() {
        assert_eq!(common_indent(["namespace A;", "", "    public function f()"].into_iter()), 0);
        assert_eq!(common_indent(["    if (x) {", "  ", "        y();", "    }"].into_iter()), 4);
        assert_eq!(common_indent(["", "  "].into_iter()), 0);
    }

    #[test]
    fn flat_list_headers_tops_and_counts() {
        let hits = [hit("a.php", 1, 2), hit("a.php", 5, 1), hit("b.php", 0, 3)];
        let lay = Lay::new(&hits);
        assert_eq!(lay.rows, vec![(true, 0), (false, 0), (false, 1), (true, 2), (false, 2)]);
        assert_eq!(lay.tops, vec![0.0, FILE_ROW, FILE_ROW + ROW, FILE_ROW + 2.0 * ROW, 2.0 * FILE_ROW + 2.0 * ROW]);
        assert_eq!(lay.total, 2.0 * FILE_ROW + 3.0 * ROW);
        assert_eq!((lay.files, lay.matches), (2, 6));
        assert_eq!(lay.row_of(0), 1);
        assert_eq!(lay.row_of(1), 2);
        assert_eq!(lay.row_of(2), 4);
    }

    /// Les résultats arrivent par lots pendant la recherche : la fenêtre emporte les nouveaux,
    /// et finit avec la même liste triée que la recherche.
    #[test]
    fn rows_follow_the_search_incrementally() {
        let ctx = egui::Context::default();
        let mut st = FindFiles::new("x".into(), false, None, None);
        let job = search::job_all(&ctx, |_| Vec::new());
        // Une recherche « en cours » simulée : des lots versés à la main.
        while !job.shared.lock().unwrap().done {
            std::thread::sleep(Duration::from_millis(1));
        }
        {
            let mut s = job.shared.lock().unwrap();
            s.done = false;
            s.items = vec![hit("b.php", 3, 1), hit("a.php", 1, 1)];
        }
        st.running = Some((st.q.clone(), st.replace.clone(), st.scope.clone()));
        st.job = Some(job);
        let root = Path::new("/");
        st.taken_at = Instant::now() - Duration::from_secs(1);
        st.update(&ctx, root, &Settings::default(), &[]);
        assert_eq!(st.rows.iter().map(|h| h.path.to_str().unwrap()).collect::<Vec<_>>(), ["a.php", "b.php"]);
        assert!(!st.done());
        let job = st.job.as_ref().unwrap();
        job.shared.lock().unwrap().items.push(hit("a.php", 0, 1));
        // Reprise trop tôt après la précédente : rien de nouveau pour l'instant.
        st.taken_at = Instant::now();
        st.update(&ctx, root, &Settings::default(), &[]);
        assert_eq!(st.rows.len(), 2);
        st.taken_at = Instant::now() - Duration::from_secs(1);
        st.update(&ctx, root, &Settings::default(), &[]);
        assert_eq!(st.rows.iter().map(|h| (h.path.to_str().unwrap(), h.line)).collect::<Vec<_>>(), [("a.php", 0), ("a.php", 1), ("b.php", 3)]);
        assert_eq!(st.lay.rows.len(), 5);
        // Finie : les derniers arrivent avec la fin.
        {
            let mut s = st.job.as_ref().unwrap().shared.lock().unwrap();
            s.items.push(hit("a.php", 7, 1));
            s.done = true;
        }
        st.taken_at = Instant::now() - Duration::from_secs(1);
        st.update(&ctx, root, &Settings::default(), &[]);
        assert_eq!(st.rows.iter().map(|h| (h.path.to_str().unwrap(), h.line)).collect::<Vec<_>>(), [("a.php", 0), ("a.php", 1), ("a.php", 7), ("b.php", 3)]);
        assert!(st.done());
    }

    /// Recherche relancée à la frappe : la liste et le compte de la précédente restent montrés
    /// jusqu'à la fin de la nouvelle, puis sont remplacés d'un coup (la ligne choisie suivie).
    #[test]
    fn relaunched_search_swaps_results_at_the_end() {
        let ctx = egui::Context::default();
        let root = Path::new("/");
        let mut st = FindFiles::new("x".into(), false, None, None);
        st.rows = vec![hit("a.php", 1, 1), hit("b.php", 3, 1)];
        st.lay = Lay::new(&st.rows);
        st.complete = true;
        st.selected = 1;
        st.shown = Some((2, 2));
        let job = search::job_all(&ctx, |_| Vec::new());
        while !job.shared.lock().unwrap().done {
            std::thread::sleep(Duration::from_millis(1));
        }
        {
            let mut s = job.shared.lock().unwrap();
            s.done = false;
            s.items = vec![hit("b.php", 3, 1)];
        }
        st.running = Some((st.q.clone(), st.replace.clone(), st.scope.clone()));
        st.job = Some(job);
        st.complete = false;
        st.fresh = Some((Instant::now(), Vec::new()));
        st.update(&ctx, root, &Settings::default(), &[]);
        assert_eq!(st.rows.len(), 2, "la liste précédente reste montrée");
        assert_eq!(st.shown, Some((2, 2)));
        {
            let mut s = st.job.as_ref().unwrap().shared.lock().unwrap();
            s.items.push(hit("c.php", 0, 2));
            s.done = true;
        }
        st.update(&ctx, root, &Settings::default(), &[]);
        assert_eq!(st.rows.iter().map(|h| (h.path.to_str().unwrap(), h.line)).collect::<Vec<_>>(), [("b.php", 3), ("c.php", 0)]);
        assert_eq!(st.selected, 0, "la ligne choisie (b.php:3) reste choisie");
        assert!(st.done());
    }
}

