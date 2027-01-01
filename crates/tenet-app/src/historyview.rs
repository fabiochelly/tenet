//! Historique local d'un fichier, dans son onglet : une frise chronologique en bas de l'éditeur
//! (Ctrl-H). La molette sur la frise (ou ← →) remonte le temps : le texte de l'éditeur laisse la
//! place à la version choisie, la vue se place sur ce qui a changé à cet enregistrement,
//! surligné ; la marge dit en quoi chaque ligne diffère du fichier actuel. « Restaurer » remet la
//! version dans l'éditeur (annulable), « Comparer » ouvre la comparaison côte à côte.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tenet_core::diff::{ChangeKind, LineChange, line_changes};
use tenet_core::{Document, Highlight, Language};
use egui::{Align2, Color32, FontId, Key, Modifiers, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::editor::Metrics;
use crate::i18n::{t, tr};
use crate::icons;
use crate::textsel::{self, TextSel};
use crate::{theme, widgets};

type Spans = Vec<(usize, usize, Highlight)>;

struct Entry {
    /// Date de l'enregistrement ; `None` pour la version actuelle (le tampon de l'éditeur).
    ms: Option<u64>,
    lines: Arc<Vec<String>>,
    bytes: usize,
}

/// Ce qu'il faut pour dessiner une version : couleurs, différences avec l'actuel et avec la
/// version suivante (ce que cet enregistrement a changé).
struct Rendered {
    doc: Document,
    spans: HashMap<usize, Spans>,
    /// Par ligne : différente de l'actuelle (Modified), absente de l'actuel (Added).
    vs_now: Vec<Option<ChangeKind>>,
    /// Lignes de l'actuel absentes ici : un triangle avant la ligne donnée.
    gone_before: Vec<usize>,
    /// Lignes changées par cet enregistrement (par rapport à la version plus récente).
    step: Vec<bool>,
    first_step: Option<usize>,
    added: usize,
    removed: usize,
}

/// Hauteur de la frise.
pub const STRIP_H: f32 = 78.0;

pub struct HistoryTab {
    pub path: PathBuf,
    lang: Language,
    entries: Vec<Entry>,
    /// Version affichée : 0 = actuelle, puis de la plus récente à la plus ancienne.
    selected: usize,
    cache: HashMap<usize, Rendered>,
    /// Défilement du texte (en lignes) et sa cible ; horizontal en points.
    scroll: f32,
    target: f32,
    hscroll: f32,
    last_frame: Option<f64>,
    /// Version de l'éditeur reflétée par l'entrée 0.
    pub live_version: u64,
    /// Demandes à l'application.
    pub restore_request: Option<String>,
    pub compare_request: Option<(String, String)>,
    pub zoom_request: i32,
    /// Ctrl-molette en cours de cumul (voir `widgets::zoom_steps`).
    zoom_acc: f32,
    /// Défilement de la frise (en points) quand les versions ne tiennent pas.
    strip_offset: f32,
    dragging: bool,
    /// Pavé tactile sur la frise : points accumulés avant de changer de version.
    wheel_acc: f32,
    /// Les versions enregistrées, lues sur un autre fil (200 copies de 2 Mo au plus).
    loading: Option<Slot<Vec<Entry>>>,
    /// Nombre de versions sur le disque (connu avant leur lecture).
    listed: usize,
    /// Versions en cours de préparation sur un autre fil (gros fichiers).
    jobs: HashMap<usize, Slot<Rendered>>,
    /// La vue attend la version choisie pour se placer sur ses changements (sautant ou non).
    focus_pending: Option<bool>,
    /// Relire les versions à cette heure (un enregistrement vient d'en ajouter une).
    reload_at: Option<std::time::Instant>,
    /// La frise demande à être fermée.
    pub close_request: bool,
    /// Ligne en haut de l'éditeur : la version passée s'ouvre au même endroit.
    pub anchor: f32,
    /// Le texte choisi dans la version affichée.
    sel: TextSel,
}

type Slot<T> = Arc<std::sync::Mutex<Option<T>>>;

/// Au-delà de cette taille (les textes comparés), une version se prépare sur un autre fil.
const ASYNC_BYTES: usize = 256 * 1024;

fn lines_of(text: &str) -> Vec<String> {
    text.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect()
}

/// « il y a 5 min », « il y a 3 h », « il y a 2 j ».
pub fn ago(ms: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let s = now.saturating_sub(ms) / 1000;
    match s {
        0..60 => t("à l'instant").to_string(),
        60..3600 => tr!("il y a {} min", s / 60),
        3600..86_400 => tr!("il y a {} h", s / 3600),
        _ => tr!("il y a {} j", s / 86_400),
    }
}

impl HistoryTab {
    pub fn new(path: PathBuf, current: &str, live_version: u64) -> Self {
        let entries = vec![Entry { ms: None, bytes: current.len(), lines: Arc::new(lines_of(current)) }];
        // Les copies se lisent sur un autre fil : la vue s'ouvre tout de suite.
        let list = crate::history::versions(&path);
        let listed = list.len();
        let loading = (listed > 0).then(|| {
            let slot: Slot<Vec<Entry>> = Default::default();
            let out = slot.clone();
            let mut last = current.to_string();
            std::thread::spawn(move || {
                let mut entries = Vec::new();
                for v in list {
                    let Ok(text) = std::fs::read_to_string(&v.file) else { continue };
                    // Une version identique à la plus récente n'apporte rien.
                    if text == last {
                        continue;
                    }
                    entries.push(Entry { ms: Some(v.ms), bytes: text.len(), lines: Arc::new(lines_of(&text)) });
                    last = text;
                }
                if let Ok(mut s) = out.lock() {
                    *s = Some(entries);
                }
            });
            slot
        });
        let selected = 0;
        let tab = Self {
            lang: Language::from_path(&path),
            path,
            entries,
            selected,
            cache: HashMap::new(),
            scroll: 0.0,
            target: 0.0,
            hscroll: 0.0,
            last_frame: None,
            live_version,
            restore_request: None,
            compare_request: None,
            zoom_request: 0,
            zoom_acc: 0.0,
            strip_offset: f32::MAX,
            dragging: false,
            wheel_acc: 0.0,
            loading,
            listed,
            jobs: HashMap::new(),
            focus_pending: None,
            reload_at: None,
            close_request: false,
            anchor: 0.0,
            sel: TextSel::default(),
        };
        tab
    }

    pub fn versions(&self) -> usize {
        if self.loading.is_some() { self.listed } else { self.entries.len() - 1 }
    }

    /// Ce qui est arrivé des autres fils : les versions lues, des versions préparées. Vrai si
    /// un travail est encore en cours.
    fn poll(&mut self) -> bool {
        if let Some(slot) = &self.loading
            && let Some(more) = slot.lock().ok().and_then(|mut s| s.take())
        {
            self.loading = None;
            // Une relecture (après un enregistrement) remplace les versions déjà là.
            let keep = self.entries[self.selected].ms;
            self.entries.truncate(1);
            self.entries.extend(more);
            self.cache.clear();
            self.jobs.clear();
            self.selected = keep.and_then(|ms| self.entries.iter().position(|e| e.ms == Some(ms))).unwrap_or(0);
        }
        let done: Vec<usize> = self.jobs.iter().filter(|(_, s)| s.lock().is_ok_and(|s| s.is_some())).map(|(i, _)| *i).collect();
        for i in done {
            if let Some(r) = self.jobs.remove(&i).and_then(|s| s.lock().ok().and_then(|mut s| s.take())) {
                self.evict();
                self.cache.insert(i, r);
                if i == self.selected
                    && let Some(jump) = self.focus_pending.take()
                {
                    self.focus_step(jump);
                }
            }
        }
        self.loading.is_some() || !self.jobs.is_empty()
    }

    /// Au plus 9 versions préparées : la plus éloignée de la version choisie part.
    fn evict(&mut self) {
        if self.cache.len() > 8 {
            let far = *self.cache.keys().max_by_key(|k| k.abs_diff(self.selected)).unwrap();
            self.cache.remove(&far);
        }
    }

    /// Le texte de l'éditeur a changé : l'entrée « actuelle » suit.
    pub fn set_current(&mut self, text: &str, version: u64) {
        self.live_version = version;
        self.entries[0] = Entry { ms: None, bytes: text.len(), lines: Arc::new(lines_of(text)) };
        self.cache.clear();
        self.jobs.clear();
    }

    /// Prépare la version `i` : ici pour un petit fichier, sur un autre fil sinon (deux
    /// comparaisons et une analyse du texte : des dizaines de ms pour 2 Mo).
    fn render(&mut self, i: usize) {
        if self.cache.contains_key(&i) || self.jobs.contains_key(&i) {
            return;
        }
        let lines = self.entries[i].lines.clone();
        let now = self.entries[0].lines.clone();
        let newer = (i > 0).then(|| self.entries[i - 1].lines.clone());
        let lang = self.lang;
        let bytes = self.entries[i].bytes + self.entries[0].bytes + newer.as_ref().map_or(0, |_| self.entries[i - 1].bytes);
        if bytes <= ASYNC_BYTES {
            self.evict();
            self.cache.insert(i, rendered(i, lines, now, newer, lang));
            return;
        }
        let slot: Slot<Rendered> = Default::default();
        let out = slot.clone();
        std::thread::spawn(move || {
            let r = rendered(i, lines, now, newer, lang);
            if let Ok(mut s) = out.lock() {
                *s = Some(r);
            }
        });
        self.jobs.insert(i, slot);
    }

    /// Place la vue sur ce que la version affichée a changé.
    fn focus_step(&mut self, jump: bool) {
        let i = self.selected;
        self.render(i);
        // Préparée sur un autre fil : la vue se placera à son arrivée.
        self.focus_pending = (!self.cache.contains_key(&i)).then_some(jump);
        if let Some(first) = self.cache.get(&i).and_then(|r| r.first_step) {
            self.target = (first as f32 - 6.0).max(0.0);
            if jump {
                self.scroll = self.target;
            }
        }
    }

    fn select(&mut self, i: usize) {
        let i = i.min(self.entries.len() - 1);
        if i != self.selected {
            // Depuis l'éditeur : la version passée part de l'endroit où on était.
            if self.selected == 0 {
                self.scroll = self.anchor;
                self.target = self.anchor;
            }
            self.selected = i;
            self.sel.clear();
            if i > 0 {
                self.focus_step(false);
            }
        }
    }

    fn label(&self, i: usize) -> String {
        match self.entries[i].ms {
            None => t("Maintenant").to_string(),
            Some(ms) => crate::history::format_ms(ms, true),
        }
    }

    /// Une version autre que l'actuelle est affichée (le texte de l'éditeur est remplacé par
    /// elle, en lecture seule).
    pub fn past(&self) -> bool {
        self.selected > 0
    }

    /// « Copier » et « Tout sélectionner » des menus, sur la version affichée.
    pub fn copy(&self, ctx: &egui::Context) {
        let lines = &self.entries[self.selected].lines;
        self.sel.copy(ctx, &|l| lines.get(l).map(String::as_str));
    }

    pub fn select_all(&mut self) {
        let lines = &self.entries[self.selected].lines;
        self.sel.select_all(lines.len(), &|l| lines.get(l).map(String::as_str));
    }

    /// Le fichier vient d'être enregistré : la frise relit ses versions (la copie s'écrit sur un
    /// autre fil, d'où le délai).
    pub fn saved(&mut self) {
        self.reload_at = Some(std::time::Instant::now() + std::time::Duration::from_millis(400));
    }

    /// Revient à la version actuelle.
    pub fn back_to_now(&mut self) {
        self.sel.clear();
        self.selected = 0;
    }

    fn reload(&mut self) {
        let list = crate::history::versions(&self.path);
        self.listed = list.len();
        let slot: Slot<Vec<Entry>> = Default::default();
        let out = slot.clone();
        let mut last = self.entries[0].lines.join("\n");
        std::thread::spawn(move || {
            let mut entries = Vec::new();
            for v in list {
                let Ok(text) = std::fs::read_to_string(&v.file) else { continue };
                let text = text.replace("\r\n", "\n");
                if text == last {
                    continue;
                }
                entries.push(Entry { ms: Some(v.ms), bytes: text.len(), lines: Arc::new(lines_of(&text)) });
                last = text;
            }
            if let Ok(mut s) = out.lock() {
                *s = Some(entries);
            }
        });
        self.loading = Some(slot);
    }

    /// La frise, en bas de l'éditeur : la version affichée, les actions, et les versions du plus
    /// ancien (à gauche) à « Maintenant » (à droite). Molette, clic ou glisser : remonter le temps.
    pub fn strip(&mut self, ui: &mut Ui, strip: Rect) {
        let ctx = ui.ctx().clone();
        if let Some(at) = self.reload_at
            && std::time::Instant::now() >= at
        {
            self.reload_at = None;
            self.reload();
        }
        if self.reload_at.is_some() || self.poll() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        let n = self.entries.len();
        let painter = ui.painter().clone();
        painter.rect_filled(strip, 0.0, theme::mix(theme::EDITOR_BG, theme::SOLID, 0.7));
        painter.hline(strip.x_range(), strip.top() + 0.5, Stroke::new(1.0, theme::BORDER));

        // Molette sur la frise : une version par cran, vers le haut on remonte le temps.
        if ui.rect_contains_pointer(strip) {
            let events = ui.input(|i| i.events.clone());
            let mut steps = 0i32;
            for e in events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e {
                    if modifiers.command {
                        continue;
                    }
                    let d = if delta.y != 0.0 { delta.y } else { delta.x };
                    match unit {
                        egui::MouseWheelUnit::Point => {
                            self.wheel_acc += d;
                            while self.wheel_acc >= 40.0 {
                                steps += 1;
                                self.wheel_acc -= 40.0;
                            }
                            while self.wheel_acc <= -40.0 {
                                steps -= 1;
                                self.wheel_acc += 40.0;
                            }
                        }
                        _ if d != 0.0 => steps += (d.abs().round().max(1.0) * d.signum()) as i32,
                        _ => {}
                    }
                }
            }
            if steps != 0 {
                let to = (self.selected as i32 + steps).clamp(0, n as i32 - 1) as usize;
                self.select(to);
            }
        }

        // ---- ligne du haut : la version affichée et son écart, les actions
        let cy = strip.top() + 15.0;
        let i = self.selected;
        let mut job = egui::text::LayoutJob::default();
        let small = FontId::proportional(11.5);
        let fmt = |c: Color32| egui::TextFormat::simple(small.clone(), c);
        let semi = |c: Color32| egui::TextFormat::simple(widgets::semibold(11.5), c);
        icons::paint(&painter, icons::Icon::History, Rect::from_center_size(pos2(strip.min.x + 18.0, cy), vec2(13.0, 13.0)), if i > 0 { theme::ACCENT_TEXT } else { theme::MUTED });
        match self.entries[i].ms {
            None => {
                job.append(t("Maintenant"), 0.0, semi(theme::TEXT));
                let count = if self.loading.is_some() { self.listed } else { n - 1 };
                let hint = if count == 0 { t("aucune version enregistrée : chaque enregistrement en garde une, pendant 3 mois").to_string() } else { tr!("{} versions sur 3 mois  ·  molette, clic ou glisser sur la frise : remonter le temps", count) };
                job.append(&format!("   {hint}"), 0.0, fmt(theme::FAINT));
            }
            Some(ms) => {
                job.append(&crate::history::format_ms(ms, true), 0.0, semi(theme::TEXT));
                job.append(&format!("  ·  {}", ago(ms)), 0.0, fmt(theme::MUTED));
                if let Some(r) = self.cache.get(&i) {
                    if r.added == 0 && r.removed == 0 {
                        job.append(&format!("  ·  {}", t("identique à la version actuelle")), 0.0, fmt(theme::FAINT));
                    } else {
                        job.append("  ·  ", 0.0, fmt(theme::FAINT));
                        job.append(&format!("−{} ", r.removed), 0.0, semi(theme::DANGER));
                        job.append(&format!("+{}", r.added), 0.0, semi(theme::SUCCESS));
                        job.append(&format!(" {}", t("par rapport à l'actuel")), 0.0, fmt(theme::FAINT));
                    }
                }
                job.append(&format!("   {}", t("← → versions  ·  Entrée : restaurer  ·  Échap : revenir")), 0.0, fmt(theme::FAINT));
            }
        }
        let g = painter.layout_job(job);
        painter.with_clip_rect(Rect::from_min_max(strip.min, pos2(strip.max.x - 250.0, strip.max.y))).galley(pos2(strip.min.x + 32.0, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::TEXT);

        // Boutons à droite.
        let mut rx = strip.max.x - 8.0;
        let mut button = |label: &str, primary: bool, id: &str| -> bool {
            let g = painter.layout_no_wrap(label.to_string(), widgets::semibold(11.5), theme::TEXT);
            let w = if label.chars().count() == 1 { 22.0 } else { g.size().x + 18.0 };
            let r = Rect::from_min_max(pos2(rx - w, cy - 11.0), pos2(rx, cy + 11.0));
            let resp = ui.interact(r, ui.scope_id().with(id), Sense::click());
            let h = widgets::ease(&ctx, resp.id, resp.hovered());
            let fill = if primary { theme::mix(theme::ACCENT, theme::ACCENT_TEXT, h * 0.25) } else { theme::mix(theme::SOLID, theme::RAISE_2, h) };
            painter.rect(r, 6.0, fill, Stroke::new(1.0, if primary { theme::ACCENT } else { theme::mix(theme::BORDER, theme::BORDER_STRONG, h) }), StrokeKind::Inside);
            let c = if primary { Color32::WHITE } else { theme::mix(theme::MUTED, theme::TEXT, h) };
            painter.galley(pos2(r.center().x - g.size().x / 2.0, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, c);
            rx = r.min.x - 6.0;
            resp.clicked()
        };
        if button("×", false, "tl-close") {
            self.close_request = true;
        }
        if i > 0 {
            if button(t("Restaurer"), true, "tl-restore") {
                self.restore_request = Some(self.entries[i].lines.join("\n"));
            }
            if button(t("Comparer"), false, "tl-compare") {
                self.compare_request = Some((self.label(i), self.entries[i].lines.join("\n")));
            }
            if button(t("Maintenant"), false, "tl-now") {
                self.select(0);
            }
        }

        // ---- la frise
        let band = Rect::from_min_max(pos2(strip.min.x, strip.top() + 28.0), strip.max);
        self.timeline(ui, band);
    }

    /// Le texte d'une version passée, à la place de l'éditeur (`selected > 0`).
    pub fn body(&mut self, ui: &mut Ui, m: &Metrics, smooth: bool, body: Rect) {
        let ctx = ui.ctx().clone();
        let row_h = m.line_h;
        let view_rows = (body.height() - 8.0) / row_h;

        // Clavier : ← plus ancien, → plus récent ; ↑ ↓ Pages : le texte ; Entrée restaure ;
        // Échap revient à maintenant. L'éditeur n'est pas affiché : ces touches sont à la frise.
        let (older, newer, up, down, pgup, pgdn, restore, escape) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                i.consume_key(Modifiers::NONE, Key::ArrowRight),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::PageUp),
                i.consume_key(Modifiers::NONE, Key::PageDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if older {
            self.select(self.selected + 1);
        }
        if newer {
            self.select(self.selected - 1);
        }
        if escape {
            // D'abord la sélection, puis la version.
            if self.sel.range().is_some() { self.sel.clear() } else { self.select(0) }
        }
        if up {
            self.target -= 3.0;
        }
        if down {
            self.target += 3.0;
        }
        if pgup {
            self.target -= view_rows * 0.9;
        }
        if pgdn {
            self.target += view_rows * 0.9;
        }
        if restore && self.selected > 0 {
            self.restore_request = Some(self.entries[self.selected].lines.join("\n"));
        }
        if self.selected == 0 {
            return;
        }

        // Molette : le texte défile ; Ctrl-molette : zoom.
        if ui.rect_contains_pointer(body) {
            let events = ui.input(|i| i.events.clone());
            for e in events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e {
                    if modifiers.command {
                        self.zoom_request += crate::widgets::zoom_steps(&mut self.zoom_acc, unit, delta.y);
                        continue;
                    }
                    let delta = if modifiers.shift { vec2(delta.y, delta.x) } else { delta };
                    let (dx, dy) = match unit {
                        egui::MouseWheelUnit::Line => (delta.x * 8.0 * m.char_w, delta.y * 3.0),
                        egui::MouseWheelUnit::Point => (delta.x, delta.y / row_h),
                        egui::MouseWheelUnit::Page => (delta.x * body.width(), delta.y * view_rows),
                    };
                    self.hscroll = (self.hscroll - dx).max(0.0);
                    self.target -= dy;
                    if !smooth {
                        self.scroll = self.target;
                    }
                }
            }
        }

        let i = self.selected;
        self.render(i);
        let total = self.entries[i].lines.len();
        self.target = self.target.clamp(0.0, (total as f32 - 3.0).max(0.0));
        let now_t = ui.input(|i| i.time);
        let dt = self.last_frame.map_or(1.0 / 60.0, |t| (now_t - t) as f32).clamp(0.0, 0.1);
        self.last_frame = Some(now_t);
        if !smooth || (self.target - self.scroll).abs() < 0.01 {
            self.scroll = self.target;
        } else {
            self.scroll += (self.target - self.scroll) * (1.0 - (-dt / 0.07).exp());
            ctx.request_repaint();
        }

        let painter = ui.painter().clone();
        // Un voile d'accent sur le fond : on regarde le passé.
        painter.rect_filled(body, 0.0, theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.035));
        let clip = body;
        let pt = painter.with_clip_rect(clip);
        let digits = total.to_string().len().max(3);
        let gutter_w = (digits as f32 + 3.0) * m.char_w;
        let code_x = body.min.x + gutter_w;
        let first = self.scroll.floor().max(0.0) as usize;
        let last = ((self.scroll + view_rows).ceil() as usize + 1).min(total);
        let frac = self.scroll - first as f32;
        // Couleurs pour les lignes visibles (calculées à la demande).
        if let Some(r) = self.cache.get_mut(&i)
            && (first..last).any(|l| !r.spans.contains_key(&l))
        {
            let (a, z) = (first.saturating_sub(30), (last + 30).min(total));
            for (k, s) in r.doc.highlight_lines(a..z).into_iter().enumerate() {
                r.spans.entry(a + k).or_insert(s);
            }
        }
        let Some(r) = self.cache.get(&i) else {
            // Préparée sur un autre fil : bientôt là.
            painter.text(body.center(), Align2::CENTER_CENTER, t("Chargement…"), FontId::proportional(13.0), theme::FAINT);
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
            return;
        };
        let lines = self.entries[i].lines.clone();
        let resp = ui.interact(body, ui.scope_id().with("history-text"), Sense::click_and_drag());
        let no_breaks = tenet_core::wrap::Breaks::default();
        let mut drawn = Vec::new();
        let step_fill = theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.13);
        for line in first..last {
            let y = body.top() + 4.0 + (line as f32 - first as f32 - frac) * row_h;
            let lr = Rect::from_min_max(pos2(body.min.x, y), pos2(body.max.x, y + row_h));
            if r.step.get(line).copied().unwrap_or(false) {
                pt.rect_filled(lr, 0.0, step_fill);
                pt.rect_filled(Rect::from_min_size(lr.min, vec2(2.0, row_h)), 0.0, theme::ACCENT);
            }
            // Marge : en quoi la ligne diffère du fichier actuel.
            let bar = match r.vs_now.get(line).copied().flatten() {
                Some(ChangeKind::Added) => Some(theme::GIT_ADDED),
                Some(ChangeKind::Modified) => Some(theme::GIT_MODIFIED),
                _ => None,
            };
            if let Some(c) = bar {
                pt.rect_filled(Rect::from_min_size(pos2(code_x - 10.0, y + 1.0), vec2(3.0, row_h - 2.0)), 1.0, c);
            }
            if r.gone_before.binary_search(&line).is_ok() {
                pt.add(egui::Shape::convex_polygon(vec![pos2(code_x - 11.0, y - 4.0), pos2(code_x - 5.0, y), pos2(code_x - 11.0, y + 4.0)], theme::GIT_DELETED, Stroke::NONE));
            }
            pt.text(pos2(code_x - 16.0, y + row_h / 2.0), Align2::RIGHT_CENTER, (line + 1).to_string(), m.font.clone(), if r.step.get(line).copied().unwrap_or(false) { theme::MUTED } else { theme::LINE_NUMBER });
            let spans = r.spans.get(&line).map_or(&[][..], |v| v.as_slice());
            let from = (self.hscroll / m.char_w) as usize;
            let d = textsel::lay(ui, m, line, &lines[line], spans, &no_breaks, pos2(code_x + 8.0 - self.hscroll, y), from..from + (body.width() / m.char_w) as usize, (body.top(), body.bottom()));
            d.paint(&pt.with_clip_rect(Rect::from_min_max(pos2(code_x, clip.top()), clip.max)), Some(&self.sel));
            drawn.push(d);
        }
        let line = |l: usize| lines.get(l).map(String::as_str);
        self.target += self.sel.mouse(ui, &resp, body, &drawn, &line);
        self.sel.keys(&ctx, total, &line);
        self.sel.menu(&resp, total, &line);
        if total > 0 && r.gone_before.binary_search(&total).is_ok() {
            let y = body.top() + 4.0 + (total as f32 - first as f32 - frac) * row_h;
            pt.add(egui::Shape::convex_polygon(vec![pos2(code_x - 11.0, y - 4.0), pos2(code_x - 5.0, y), pos2(code_x - 11.0, y + 4.0)], theme::GIT_DELETED, Stroke::NONE));
        }
        // Repères à droite : lignes changées par cet enregistrement.
        if total > 0 {
            let lane = Rect::from_min_max(pos2(body.max.x - 8.0, body.top() + 4.0), pos2(body.max.x - 3.0, body.bottom() - 4.0));
            // Un repère par pixel au plus (27 000 lignes changées : pas 27 000 rectangles).
            let mut drawn = f32::NEG_INFINITY;
            for (l, s) in r.step.iter().enumerate() {
                if *s {
                    let y = (lane.top() + lane.height() * l as f32 / total as f32).floor();
                    if y > drawn {
                        pt.rect_filled(Rect::from_min_max(pos2(lane.min.x, y), pos2(lane.max.x, y + 2.0)), 1.0, theme::ACCENT);
                        drawn = y;
                    }
                }
            }
            let a = lane.top() + lane.height() * self.scroll / total as f32;
            let b = lane.top() + lane.height() * ((self.scroll + view_rows) / total as f32).min(1.0);
            pt.rect_filled(Rect::from_min_max(pos2(lane.min.x - 1.0, a), pos2(lane.max.x + 1.0, b.max(a + 6.0))), 2.0, Color32::from_white_alpha(22));
        }
        // Un liseré d'accent : ce n'est pas le fichier actuel, et il n'est pas modifiable.
        painter.rect_stroke(body.shrink(0.5), 0.0, Stroke::new(1.0, theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.45)), StrokeKind::Inside);
    }

    fn timeline(&mut self, ui: &mut Ui, strip: Rect) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter().clone();
        let n = self.entries.len();
        let inner = strip.shrink2(vec2(28.0, 0.0));
        // Du plus ancien (à gauche) au plus récent (« Maintenant », à droite), à pas réguliers.
        let gap = (inner.width() / (n.max(2) - 1) as f32).clamp(22.0, 90.0);
        let span = gap * (n.max(1) - 1) as f32;
        let track_y = strip.top() + 26.0;
        // Défilement : la version choisie reste visible.
        let max_off = (span - inner.width()).max(0.0);
        let x_raw = |k: usize| span - k as f32 * gap;
        if self.strip_offset == f32::MAX {
            self.strip_offset = max_off;
        }
        let sel_x = x_raw(self.selected);
        if sel_x - self.strip_offset < 40.0 {
            self.strip_offset = sel_x - 40.0;
        }
        if sel_x - self.strip_offset > inner.width() - 40.0 {
            self.strip_offset = sel_x - inner.width() + 40.0;
        }
        self.strip_offset = self.strip_offset.clamp(0.0, max_off);
        let off = self.strip_offset;
        let x_of = |k: usize| inner.min.x + x_raw(k) - off + if span < inner.width() { inner.width() - span } else { 0.0 };
        let pt = painter.with_clip_rect(strip.shrink(1.0));
        pt.hline(inner.min.x - 16.0..=inner.max.x + 16.0, track_y, Stroke::new(2.0, theme::BORDER_STRONG));
        // Partie « remontée » : de la version choisie jusqu'à maintenant.
        pt.hline(x_of(self.selected)..=x_of(0), track_y, Stroke::new(2.0, theme::mix(theme::BORDER_STRONG, theme::ACCENT, 0.6)));

        let resp = ui.interact(strip, ui.scope_id().with("hist-strip"), Sense::click_and_drag());
        let pointer = resp.hover_pos();
        let nearest = |p: egui::Pos2| (0..n).min_by(|a, b| (x_of(*a) - p.x).abs().total_cmp(&(x_of(*b) - p.x).abs()));
        if (resp.clicked() || resp.dragged())
            && let Some(p) = resp.interact_pointer_pos()
            && let Some(k) = nearest(p)
        {
            self.select(k);
        }
        self.dragging = resp.dragged();
        let hovered = pointer.and_then(nearest).filter(|k| pointer.is_some_and(|p| (x_of(*k) - p.x).abs() < gap / 2.0));

        let mut last_day = String::new();
        for k in (0..n).rev() {
            let x = x_of(k);
            if x < strip.left() - 40.0 || x > strip.right() + 40.0 {
                if let Some(ms) = self.entries[k].ms {
                    last_day = crate::history::format_ms(ms, false);
                }
                continue;
            }
            let sel = k == self.selected;
            let hot = hovered == Some(k);
            // Jour : une étiquette quand il change.
            if let Some(ms) = self.entries[k].ms {
                let day = crate::history::format_ms(ms, false);
                if day != last_day {
                    pt.vline(x - gap / 2.0, (track_y + 9.0)..=(strip.bottom() - 4.0), Stroke::new(1.0, theme::BORDER));
                    pt.text(pos2(x - gap / 2.0 + 5.0, strip.bottom() - 9.0), Align2::LEFT_CENTER, &day, FontId::proportional(11.0), theme::FAINT);
                    last_day = day;
                }
            }
            let r = if sel { 7.0 } else if hot { 5.5 } else { 4.0 };
            let (fill, ring) = if k == 0 {
                (if sel { theme::ACCENT } else { theme::SOLID }, theme::ACCENT)
            } else if sel {
                (theme::ACCENT, theme::ACCENT_TEXT)
            } else {
                (theme::mix(theme::RAISE_2, theme::MUTED, if hot { 0.6 } else { 0.25 }), theme::BORDER_STRONG)
            };
            pt.circle(pos2(x, track_y), r, fill, Stroke::new(1.5, ring));
            if sel || hot || k == 0 {
                let text = match self.entries[k].ms {
                    None => t("Maintenant").to_string(),
                    Some(ms) => crate::history::format_ms(ms, true).split(' ').nth(1).unwrap_or("").to_string(),
                };
                let c = if sel { theme::TEXT } else { theme::MUTED };
                let font = if sel { widgets::semibold(12.0) } else { FontId::proportional(11.5) };
                pt.text(pos2(x, track_y - 14.0), Align2::CENTER_CENTER, text, font, c);
            }
            if hot && let Some(ms) = self.entries[k].ms {
                let tip = format!("{}  ·  {}  ·  {:.1} Ko", crate::history::format_ms(ms, true), ago(ms), self.entries[k].bytes as f64 / 1024.0);
                egui::Tooltip::always_open(ctx.clone(), ui.layer_id(), ui.scope_id().with("hist-tip"), egui::PopupAnchor::Pointer).show(|ui| {
                    ui.label(tip);
                });
            }
        }
        if resp.hovered() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
    }
}

/// Ce qu'il faut pour dessiner la version `i` (`lines`) : comparée à l'actuelle (`now`) et à la
/// plus récente qu'elle (`newer`).
fn rendered(i: usize, lines: Arc<Vec<String>>, now: Arc<Vec<String>>, newer: Option<Arc<Vec<String>>>, lang: Language) -> Rendered {
    let mut vs_now = vec![None; lines.len()];
    let mut gone_before = Vec::new();
    let (mut added, mut removed) = (0, 0);
    if i > 0 {
        // Ce qui différencie cette version de l'actuelle, vu depuis cette version.
        for c in line_changes(&now, &lines) {
            match c.kind {
                ChangeKind::Deleted => gone_before.push(c.lines.start),
                k => {
                    for l in c.lines.clone() {
                        if let Some(s) = vs_now.get_mut(l) {
                            *s = Some(k);
                        }
                    }
                }
            }
            added += c.lines.len();
            removed += c.old.len();
        }
    }
    // Cherchées par dichotomie au dessin.
    gone_before.sort_unstable();
    // Ce que cet enregistrement a changé : comparaison avec la version plus récente.
    let mut step = vec![false; lines.len()];
    let mut first_step = None;
    if i > 0 {
        let newer = newer.unwrap_or_default();
        let changes: Vec<LineChange> = line_changes(&lines, &newer);
        // `changes` décrit la plus récente par rapport à celle-ci : ses `old` sont ici.
        for c in &changes {
            let r = if c.old.is_empty() { c.old.start..(c.old.start + 1).min(lines.len()) } else { c.old.clone() };
            for l in r {
                if let Some(s) = step.get_mut(l) {
                    *s = true;
                }
            }
            first_step = first_step.or(Some(c.old.start));
        }
    }
    let doc = Document::new(&lines.join("\n"), lang);
    Rendered { doc, spans: HashMap::new(), vs_now, gone_before, step, first_step, added, removed }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_marks_lines_changed_by_a_save() {
        let mut tab = HistoryTab {
            path: PathBuf::from("x.txt"),
            lang: Language::Plain,
            entries: vec![
                Entry { ms: None, bytes: 0, lines: Arc::new(lines_of("a\nb\nc\nd")) },
                Entry { ms: Some(2), bytes: 0, lines: Arc::new(lines_of("a\nB\nc\nd")) },
                Entry { ms: Some(1), bytes: 0, lines: Arc::new(lines_of("a\nB\nc")) },
            ],
            selected: 2,
            cache: HashMap::new(),
            scroll: 0.0,
            target: 0.0,
            hscroll: 0.0,
            last_frame: None,
            live_version: 0,
            restore_request: None,
            compare_request: None,
            zoom_request: 0,
            zoom_acc: 0.0,
            strip_offset: 0.0,
            dragging: false,
            wheel_acc: 0.0,
            loading: None,
            listed: 2,
            jobs: HashMap::new(),
            focus_pending: None,
            reload_at: None,
            close_request: false,
            anchor: 0.0,
            sel: TextSel::default(),
        };
        tab.render(1);
        tab.render(2);
        let r1 = &tab.cache[&1];
        // Version 1 : la ligne 2 diffère de l'actuel, et c'est ce que l'enregistrement suivant a changé.
        assert_eq!(r1.vs_now[1], Some(ChangeKind::Modified));
        assert_eq!(r1.step, [false, true, false, false]);
        let r2 = &tab.cache[&2];
        // Version 2 : « d » manquait, ajouté ensuite (triangle en fin de fichier).
        assert_eq!(r2.gone_before, [3]);
        assert_eq!(r2.first_step, Some(3));
    }

    /// Une grosse version se prépare sur un autre fil, puis arrive dans le cache ; la vue s'y
    /// place alors.
    #[test]
    fn big_versions_render_off_thread() {
        let now: String = (0..60_000).map(|i| format!("ligne {i}\n")).collect();
        let old = now.replace("ligne 50000\n", "autrefois\n");
        let mut tab = HistoryTab::new(PathBuf::from("/nulle/part/x.txt"), &now, 0);
        assert_eq!(tab.versions(), 0);
        tab.entries.push(Entry { ms: Some(1), bytes: old.len(), lines: Arc::new(lines_of(&old)) });
        tab.selected = 1;
        tab.focus_step(true);
        assert!(tab.jobs.contains_key(&1) && tab.focus_pending == Some(true));
        let t0 = std::time::Instant::now();
        while tab.poll() {
            assert!(t0.elapsed().as_secs() < 30);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let r = &tab.cache[&1];
        assert_eq!((r.added, r.removed, r.first_step), (1, 1, Some(50_000)));
        assert_eq!(tab.scroll, 50_000.0 - 6.0);
    }

    #[test]
    fn text_of_a_past_version_is_copied() {
        let mut tab = HistoryTab::new(PathBuf::from("/nulle/part/x.txt"), "un\nDEUX\ntrois", 0);
        tab.entries.push(Entry { ms: Some(1), bytes: 13, lines: Arc::new(lines_of("un\ndeux\ntrois")) });
        tab.select(1);
        let mut d = crate::textsel::drive::Driver::new(vec2(800.0, 400.0));
        let mut view = |ui: &mut Ui| {
            let m = Metrics::new(ui, 13.0, 1.5);
            tab.target = 0.0;
            tab.body(ui, &m, false, Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 400.0)));
        };
        assert_eq!(d.drag_copy(pos2(2.0, 10.0), pos2(700.0, 34.0), &mut view).as_deref(), Some("un\ndeux"));
        // Ctrl-A prend toute la version.
        let all = egui::Event::Key { key: Key::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND };
        d.frame(vec![all], &mut view);
        assert_eq!(d.frame(vec![egui::Event::Copy], &mut view).as_deref(), Some("un\ndeux\ntrois"));
    }
}
