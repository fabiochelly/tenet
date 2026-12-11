//! Historique local d'un fichier : le texte d'une version, et en bas une frise chronologique.
//! La molette sur la frise (ou ← →) remonte le temps : le texte change de version, la vue se
//! place sur ce qui a changé à cet enregistrement, surligné ; la marge dit en quoi chaque ligne
//! diffère du fichier actuel. « Restaurer » remet la version dans l'éditeur (annulable),
//! « Comparer » ouvre la comparaison côte à côte.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tenet_core::diff::{ChangeKind, LineChange, line_changes};
use tenet_core::{Document, Highlight, Language};
use egui::{Align2, Color32, FontId, Key, Modifiers, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::editor::{Metrics, layout_line};
use crate::i18n::{t, tr};
use crate::icons;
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

pub struct HistoryTab {
    pub title: String,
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
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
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
        let mut tab = Self {
            title: tr!("{} — historique", name),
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
        };
        tab.focus_step(true);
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
            self.entries.extend(more);
            // Ouverte sur la version la plus récente, comme avant la lecture en arrière-plan.
            if self.selected == 0 && self.entries.len() > 1 {
                self.selected = 1;
                self.focus_step(true);
            }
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
            self.selected = i;
            self.focus_step(false);
        }
    }

    fn label(&self, i: usize) -> String {
        match self.entries[i].ms {
            None => t("Maintenant").to_string(),
            Some(ms) => crate::history::format_ms(ms, true),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, m: &Metrics, smooth: bool) {
        let ctx = ui.ctx().clone();
        if self.poll() {
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        let full = ui.available_rect_before_wrap();
        let n = self.entries.len();
        let pad = 10.0;
        let header_h = 52.0;
        let strip_h = 86.0;
        let body = Rect::from_min_max(pos2(full.min.x + pad, full.min.y + pad + header_h + 6.0), pos2(full.max.x - pad, full.max.y - strip_h - pad - 6.0));
        let strip = Rect::from_min_max(pos2(full.min.x + pad, full.max.y - strip_h - pad), pos2(full.max.x - pad, full.max.y - pad));
        let row_h = m.line_h;
        let view_rows = body.height() / row_h;

        // Clavier : ← plus ancien, → plus récent ; Début / Fin ; ↑ ↓ Pages : le texte.
        let free = ctx.memory(|mm| mm.focused().is_none());
        if free {
            let (older, newer, first, last, up, down, pgup, pgdn, restore) = ctx.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                    i.consume_key(Modifiers::NONE, Key::ArrowRight),
                    i.consume_key(Modifiers::NONE, Key::Home),
                    i.consume_key(Modifiers::NONE, Key::End),
                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(Modifiers::NONE, Key::PageUp),
                    i.consume_key(Modifiers::NONE, Key::PageDown),
                    i.consume_key(Modifiers::NONE, Key::Enter),
                )
            });
            if older {
                self.select(self.selected + 1);
            }
            if newer && self.selected > 0 {
                self.select(self.selected - 1);
            }
            if first {
                self.select(n - 1);
            }
            if last {
                self.select(0);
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
        }

        // Molette : sur la frise, on change de version ; sur le texte, on le fait défiler.
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let on_strip = pointer.is_some_and(|p| strip.contains(p));
        if ui.rect_contains_pointer(full) {
            let events = ui.input(|i| i.events.clone());
            let mut steps = 0i32;
            for e in events {
                if let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e {
                    if modifiers.command {
                        self.zoom_request += crate::widgets::zoom_steps(&mut self.zoom_acc, unit, delta.y);
                        continue;
                    }
                    if on_strip {
                        // Vers le haut : on remonte le temps, une version par cran.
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
            if steps != 0 {
                let to = (self.selected as i32 + steps).clamp(0, n as i32 - 1) as usize;
                self.select(to);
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

        // ---- en-tête : fichier, version, écart avec l'actuel, actions
        let hr = Rect::from_min_size(pos2(full.min.x + pad, full.min.y + pad), vec2(full.width() - 2.0 * pad, header_h));
        painter.rect(hr, 8.0, theme::SOLID, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let cy = hr.center().y;
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        icons::paint_color(&painter, icons::file_icon(&name), Rect::from_min_size(pos2(hr.min.x + 14.0, cy - 8.0), vec2(16.0, 16.0)));
        let g = painter.layout_no_wrap(name, widgets::medium(14.0), theme::TEXT);
        let mut x = hr.min.x + 40.0;
        let gw = g.size().x;
        painter.galley(pos2(x, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::TEXT);
        x += gw + 12.0;
        let (pill_text, pill_fill, pill_color) = match self.entries[i].ms {
            None => (t("version actuelle").to_string(), theme::mix(theme::SOLID, theme::ACCENT, 0.22), theme::ACCENT_TEXT),
            Some(ms) => (format!("{}  ·  {}", crate::history::format_ms(ms, true), ago(ms)), theme::RAISE_2, theme::TEXT),
        };
        let lg = painter.layout_no_wrap(pill_text, FontId::proportional(12.0), pill_color);
        let pill = Rect::from_min_size(pos2(x, cy - 11.0), vec2(lg.size().x + 18.0, 22.0));
        painter.rect_filled(pill, 11.0, pill_fill);
        painter.galley(pos2(pill.min.x + 9.0, widgets::snap(&ctx, cy - lg.size().y / 2.0)), lg, pill_color);
        x = pill.max.x + 14.0;
        if let Some(r) = self.cache.get(&i)
            && i > 0
        {
            let mut job = egui::text::LayoutJob::default();
            if r.added == 0 && r.removed == 0 {
                job.append(t("identique à la version actuelle"), 0.0, egui::TextFormat::simple(FontId::proportional(12.0), theme::FAINT));
            } else {
                job.append(t("par rapport à l'actuel : "), 0.0, egui::TextFormat::simple(FontId::proportional(12.0), theme::FAINT));
                job.append(&format!("−{} ", r.removed), 0.0, egui::TextFormat::simple(widgets::semibold(12.0), theme::DANGER));
                job.append(&format!("+{}", r.added), 0.0, egui::TextFormat::simple(widgets::semibold(12.0), theme::SUCCESS));
            }
            let g = painter.layout_job(job);
            painter.galley(pos2(x, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::FAINT);
        }
        // Boutons à droite.
        let mut rx = hr.max.x - 10.0;
        let mut button = |label: &str, primary: bool, enabled: bool, id: &str| -> bool {
            let g = painter.layout_no_wrap(label.to_string(), widgets::semibold(12.0), if enabled { theme::TEXT } else { theme::FAINT });
            let r = Rect::from_min_max(pos2(rx - g.size().x - 24.0, cy - 14.0), pos2(rx, cy + 14.0));
            let resp = ui.interact(r, ui.scope_id().with(id), if enabled { Sense::click() } else { Sense::hover() });
            let h = widgets::ease(&ctx, resp.id, resp.hovered() && enabled);
            let fill = if primary && enabled { theme::mix(theme::ACCENT, theme::ACCENT_TEXT, h * 0.25) } else { theme::mix(theme::RAISE, theme::RAISE_2, h) };
            painter.rect(r, 7.0, fill, Stroke::new(1.0, if primary && enabled { theme::ACCENT } else { theme::BORDER_STRONG }), StrokeKind::Inside);
            painter.galley(pos2(r.min.x + 12.0, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, if primary && enabled { Color32::WHITE } else if enabled { theme::TEXT } else { theme::FAINT });
            rx = r.min.x - 8.0;
            enabled && resp.clicked()
        };
        if button(t("Restaurer cette version"), true, i > 0, "hist-restore") {
            self.restore_request = Some(self.entries[i].lines.join("\n"));
        }
        if button(t("Comparer avec l'actuel"), false, i > 0, "hist-compare") {
            self.compare_request = Some((self.label(i), self.entries[i].lines.join("\n")));
        }

        // ---- texte de la version
        painter.rect(body, 8.0, theme::EDITOR_BG, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let clip = body.shrink(1.0);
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
            self.timeline(ui, strip);
            return;
        };
        let lines = self.entries[i].lines.clone();
        let step_fill = theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.13);
        for line in first..last {
            let y = body.top() + 4.0 + (line as f32 - first as f32 - frac) * row_h;
            let lr = Rect::from_min_max(pos2(body.min.x + 1.0, y), pos2(body.max.x - 1.0, y + row_h));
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
                let ty = y;
                pt.add(egui::Shape::convex_polygon(vec![pos2(code_x - 11.0, ty - 4.0), pos2(code_x - 5.0, ty), pos2(code_x - 11.0, ty + 4.0)], theme::GIT_DELETED, Stroke::NONE));
            }
            pt.text(pos2(code_x - 16.0, y + row_h / 2.0), Align2::RIGHT_CENTER, (line + 1).to_string(), m.font.clone(), if r.step.get(line).copied().unwrap_or(false) { theme::MUTED } else { theme::LINE_NUMBER });
            let spans = r.spans.get(&line).map_or(&[][..], |v| v.as_slice());
            let laid = layout_line(ui, m, &lines[line], spans);
            let origin = pos2(code_x + 8.0 - self.hscroll, y + (row_h - laid.galley.size().y) / 2.0);
            pt.with_clip_rect(Rect::from_min_max(pos2(code_x, clip.top()), clip.max)).galley(origin, laid.galley, theme::CODE_TEXT);
        }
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
        if n == 1 {
            painter.text(body.center(), Align2::CENTER_CENTER, t("Pas encore de version enregistrée : chaque enregistrement en ajoute une"), FontId::proportional(13.0), theme::FAINT);
        }

        // ---- frise chronologique
        self.timeline(ui, strip);
    }

    fn timeline(&mut self, ui: &mut Ui, strip: Rect) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter().clone();
        let n = self.entries.len();
        painter.rect(strip, 8.0, theme::SOLID, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let inner = strip.shrink2(vec2(28.0, 0.0));
        // Du plus ancien (à gauche) au plus récent (« Maintenant », à droite), à pas réguliers.
        let gap = (inner.width() / (n.max(2) - 1) as f32).clamp(22.0, 90.0);
        let span = gap * (n.max(1) - 1) as f32;
        let track_y = strip.top() + 46.0;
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
                    pt.vline(x - gap / 2.0, (track_y + 10.0)..=(strip.bottom() - 8.0), Stroke::new(1.0, theme::BORDER));
                    pt.text(pos2(x - gap / 2.0 + 5.0, strip.bottom() - 14.0), Align2::LEFT_CENTER, &day, FontId::proportional(11.0), theme::FAINT);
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
                pt.text(pos2(x, track_y - 18.0), Align2::CENTER_CENTER, text, font, c);
            }
            if hot && let Some(ms) = self.entries[k].ms {
                let tip = format!("{}  ·  {}  ·  {:.1} Ko", crate::history::format_ms(ms, true), ago(ms), self.entries[k].bytes as f64 / 1024.0);
                egui::Tooltip::always_open(ctx.clone(), ui.layer_id(), ui.scope_id().with("hist-tip"), egui::PopupAnchor::Pointer).show(|ui| {
                    ui.label(tip);
                });
            }
        }
        // Aide, à gauche.
        let hint = tr!("{} versions  ·  molette sur la frise ou ← → : remonter le temps  ·  Entrée : restaurer", n - 1);
        let g = painter.layout_no_wrap(hint, FontId::proportional(11.0), theme::FAINT);
        pt.galley(pos2(strip.min.x + 14.0, strip.top() + 7.0), g, theme::FAINT);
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
            title: String::new(),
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
}
