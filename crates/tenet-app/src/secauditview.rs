//! La fenêtre de l'audit de sécurité (palette : « Audit de sécurité du projet ») : à gauche
//! les outils à cocher, leur état pendant l'analyse ; à droite les constats, groupés par outil
//! puis par gravité ; un clic ouvre la ligne. Les constats restent jusqu'à l'analyse
//! suivante (la fenêtre rouverte les montre) ; ceux d'un fichier du projet vont aussi dans le
//! panneau des problèmes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use egui::{Align2, Color32, CornerRadius, FontId, Id, Rect, Sense, Stroke, pos2, vec2};

use crate::i18n::{t, tr};
use crate::sarif::{Finding, Level};
use crate::secaudit::{self, ALL, Audit, Step, Which};
use crate::tools::{self, Status};
use crate::{theme, widgets};

pub enum Action {
    Open(PathBuf, usize, usize),
    Url(String),
}

#[derive(Clone, Copy)]
enum Row {
    Tool(usize),
    Level(usize, Level),
    Item(usize),
}

#[derive(Default)]
pub struct SecAuditView {
    pub open: bool,
    root: PathBuf,
    checked: Vec<(Which, bool)>,
    /// Présence de chaque outil (texte, et vrai s'il faudra le télécharger).
    presence: Vec<String>,
    zap_target: String,
    zap_confirmed: bool,
    pub audit: Option<Arc<Audit>>,
    /// Génération de l'audit déjà reprise (constats copiés, problèmes publiés).
    seen: Option<usize>,
    publish: bool,
    findings: Vec<Finding>,
    collapsed: HashSet<(usize, Option<Level>)>,
    rows: Vec<Row>,
    error: Option<String>,
}

fn level_color(l: Level) -> Color32 {
    match l {
        Level::High => theme::DANGER,
        Level::Medium => theme::WARNING,
        Level::Low => theme::ACCENT_TEXT,
        Level::Info => theme::FAINT,
    }
}

fn button(ui: &mut egui::Ui, r: Rect, id: Id, text: &str, primary: bool, enabled: bool) -> egui::Response {
    let resp = ui.interact(r, id, if enabled { Sense::click() } else { Sense::hover() });
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered() && enabled);
    let (fill, stroke, color) = if !enabled {
        (theme::RAISE, theme::BORDER, theme::FAINT)
    } else if primary {
        (theme::mix(theme::ACCENT_FILL, theme::ACCENT, 0.4 * h), theme::ACCENT_FILL, Color32::WHITE)
    } else {
        (theme::mix(theme::RAISE, theme::RAISE_2, h), theme::BORDER_STRONG, theme::TEXT)
    };
    ui.painter().rect_filled(r, 7.0, fill);
    ui.painter().rect_stroke(r, 7.0, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, text, widgets::medium(12.5), color);
    resp
}

fn check(ui: &mut egui::Ui, r: Rect, id: Id, on: bool) -> bool {
    let hit = ui.interact(r.expand(4.0), id, Sense::click());
    let fill = if on { theme::ACCENT } else if hit.hovered() { theme::RAISE_2 } else { theme::FIELD };
    let pt = ui.painter();
    pt.rect(r, 3.0, fill, Stroke::new(1.0, if on { theme::ACCENT } else { theme::BORDER_STRONG }), egui::StrokeKind::Inside);
    if on {
        let c = r.center();
        pt.add(egui::Shape::line(vec![c + vec2(-3.5, 0.0), c + vec2(-1.0, 2.5), c + vec2(3.5, -2.5)], Stroke::new(1.6, Color32::WHITE)));
    }
    hit.clicked()
}

/// Un texte coupé par « … » à `width`.
fn elide(ui: &egui::Ui, text: &str, font: FontId, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping { max_width: width.max(10.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    ui.fonts_mut(|f| f.layout_job(job))
}

impl SecAuditView {
    /// Ouvre la fenêtre (outils cochés selon le projet, la première fois).
    pub fn show_audit(&mut self, root: &Path) {
        self.open = true;
        if self.root != root || self.checked.is_empty() {
            self.root = root.to_path_buf();
            self.checked = ALL.iter().map(|w| (*w, w.applies(root))).collect();
            self.zap_target = secaudit::zap_default_target(root).unwrap_or_else(|| "http://localhost:8080".into());
            self.zap_confirmed = false;
        }
        self.presence = ALL
            .iter()
            .map(|w| match w.tool_id().and_then(tools::tool) {
                Some(tool) => match tools::status(tool) {
                    Status::Tenet(_) => tr!("installé par Tenet ({})", tool.version),
                    Status::System(p) => tr!("trouvé : {}", p.display()),
                    Status::Missing => tr!("téléchargé au lancement ({} Mo)", tool.asset().map_or(0, |a| a.size / 1_048_576)),
                },
                None => t("Docker, image zaproxy/zap-stable").to_string(),
            })
            .collect();
    }

    fn running(&self) -> bool {
        self.audit.as_ref().is_some_and(|a| !a.finished())
    }

    fn start(&mut self, ctx: &egui::Context) {
        let which: Vec<Which> = self.checked.iter().filter(|(_, on)| *on).map(|(w, _)| *w).collect();
        if which.is_empty() {
            return;
        }
        let zap = if which.contains(&Which::Zap) {
            if !self.zap_confirmed {
                self.error = Some(t("ZAP : confirmer l'adresse à analyser").to_string());
                return;
            }
            match secaudit::check_zap_target(&self.zap_target) {
                Ok(u) => Some(u),
                Err(e) => {
                    self.error = Some(e);
                    return;
                }
            }
        } else {
            None
        };
        self.error = None;
        self.findings.clear();
        self.rows.clear();
        self.audit = Some(secaudit::start(ctx, &self.root, &which, zap));
        // Les problèmes de l'analyse précédente partent tout de suite.
        self.seen = None;
        self.publish = true;
    }

    /// Les constats à (re)mettre dans les problèmes, quand un outil vient de finir.
    pub fn take_publish(&mut self) -> Option<Vec<Finding>> {
        self.sync();
        std::mem::take(&mut self.publish).then(|| self.findings.iter().filter(|f| f.in_problems).cloned().collect())
    }

    /// Reprend les constats de l'audit quand un outil a fini.
    fn sync(&mut self) {
        let Some(a) = &self.audit else { return };
        let generation = a.generation.load(Ordering::Relaxed);
        if self.seen == Some(generation) {
            return;
        }
        self.seen = Some(generation);
        self.publish = true;
        let mut f = a.findings.lock().map(|f| f.clone()).unwrap_or_default();
        let order = |w: &str| ALL.iter().position(|x| x.name() == w).unwrap_or(9);
        f.sort_by(|a, b| (order(a.tool), std::cmp::Reverse(a.level), &a.path, a.line, &a.url).cmp(&(order(b.tool), std::cmp::Reverse(b.level), &b.path, b.line, &b.url)));
        self.findings = f;
        self.rebuild();
    }

    fn rebuild(&mut self) {
        self.rows.clear();
        let mut i = 0;
        while i < self.findings.len() {
            let tool = self.findings[i].tool;
            let ti = ALL.iter().position(|w| w.name() == tool).unwrap_or(0);
            let end = self.findings[i..].iter().position(|f| f.tool != tool).map_or(self.findings.len(), |n| i + n);
            self.rows.push(Row::Tool(i));
            if !self.collapsed.contains(&(ti, None)) {
                let mut j = i;
                while j < end {
                    let lvl = self.findings[j].level;
                    let lend = self.findings[j..end].iter().position(|f| f.level != lvl).map_or(end, |n| j + n);
                    self.rows.push(Row::Level(j, lvl));
                    if !self.collapsed.contains(&(ti, Some(lvl))) {
                        self.rows.extend((j..lend).map(Row::Item));
                    }
                    j = lend;
                }
            }
            i = end;
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Vec<Action> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }
        self.sync();
        let screen = ctx.content_rect();
        let size = vec2(1000.0f32.min(screen.width() - 40.0), 680.0f32.min(screen.height() - 40.0));
        let rect = Rect::from_center_size(screen.center(), size);
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        egui::Area::new(Id::unique("secaudit-window")).order(egui::Order::Foreground).fixed_pos(rect.min).show(ctx, |ui| {
            crate::widgets::capture_input(ui);
            ui.ctx().layer_painter(ui.layer_id()).rect_filled(screen, 0.0, Color32::from_black_alpha(120));
            egui::Frame::new()
                .fill(theme::SOLID)
                .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
                .corner_radius(CornerRadius::same(14))
                .shadow(egui::Shadow { offset: [0, 18], blur: 48, spread: 0, color: Color32::from_black_alpha(200) })
                .show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.set_max_size(size);
                    let r = ui.max_rect();
                    let p = ui.painter().clone();
                    p.text(pos2(r.left() + 24.0, r.top() + 28.0), Align2::LEFT_CENTER, t("Audit de sécurité du projet"), widgets::semibold(17.0), theme::TEXT);
                    let close_r = Rect::from_center_size(pos2(r.right() - 24.0, r.top() + 26.0), vec2(26.0, 26.0));
                    let cr = ui.interact(close_r, Id::unique("secaudit-close"), Sense::click());
                    if cr.hovered() {
                        p.rect_filled(close_r, 6.0, theme::RAISE);
                    }
                    widgets::close_cross(&p, close_r.center(), 5.0, if cr.hovered() { theme::TEXT } else { theme::MUTED });
                    close |= cr.clicked();
                    let left = Rect::from_min_max(pos2(r.left() + 16.0, r.top() + 56.0), pos2(r.left() + 340.0, r.bottom() - 16.0));
                    let right = Rect::from_min_max(pos2(left.right() + 16.0, left.top()), pos2(r.right() - 16.0, r.bottom() - 16.0));
                    p.vline(left.right() + 8.0, left.y_range(), Stroke::new(1.0, theme::BORDER));
                    self.tools_pane(ui, ctx, left);
                    if let Some(a) = self.results_pane(ui, right) {
                        actions.push(a);
                        close = true;
                    }
                });
        });
        if close {
            self.open = false;
        }
        actions
    }

    fn tools_pane(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, area: Rect) {
        let p = ui.painter().clone();
        let running = self.running();
        let steps = self.audit.as_ref().and_then(|a| a.steps.lock().ok().map(|s| s.clone())).unwrap_or_default();
        let mut y = area.top();
        for i in 0..self.checked.len() {
            let (w, on) = self.checked[i];
            let row = Rect::from_min_size(pos2(area.left(), y), vec2(area.width(), 62.0));
            let box_r = Rect::from_center_size(pos2(row.left() + 12.0, row.top() + 14.0), vec2(14.0, 14.0));
            if !running && check(ui, box_r, Id::unique(("secaudit-check", i)), on) {
                self.checked[i].1 = !on;
            } else if running {
                check(ui, box_r, Id::unique(("secaudit-check", i)), on);
            }
            p.text(pos2(row.left() + 30.0, row.top() + 14.0), Align2::LEFT_CENTER, w.name(), widgets::semibold(13.5), theme::TEXT);
            let g = elide(ui, t(w.purpose()), FontId::proportional(11.5), theme::MUTED, row.width() - 34.0);
            p.galley(pos2(row.left() + 30.0, row.top() + 26.0), g, theme::MUTED);
            // L'état : pendant l'analyse celui de l'outil, sinon sa présence.
            let (text, color) = match steps.iter().find(|s| s.0 == w) {
                Some((_, Step::Waiting, ..)) => (t("en attente").to_string(), theme::FAINT),
                Some((_, Step::Installing(s), ..)) => (s.clone(), theme::ACCENT_TEXT),
                Some((_, Step::Running, Some(t0), _)) => (tr!("analyse… {} s", t0.elapsed().as_secs()), theme::ACCENT_TEXT),
                Some((_, Step::Running, ..)) => (t("analyse…").to_string(), theme::ACCENT_TEXT),
                Some((_, Step::Done(n), _, d)) => (tr!("{} constat(s) en {} s", n, d.map_or(0, |d| d.as_secs())), theme::SUCCESS),
                Some((_, Step::Failed(e), ..)) => (e.lines().last().unwrap_or("").to_string(), theme::DANGER),
                Some((_, Step::Cancelled, ..)) => (t("annulé").to_string(), theme::FAINT),
                None => (self.presence.get(i).cloned().unwrap_or_default(), theme::FAINT),
            };
            let g = elide(ui, &text, FontId::proportional(11.5), color, row.width() - 34.0);
            let state_r = Rect::from_min_size(pos2(row.left() + 30.0, row.top() + 40.0), g.size());
            p.galley(state_r.min, g, color);
            if let Some((_, Step::Failed(e), ..)) = steps.iter().find(|s| s.0 == w) {
                ui.interact(state_r, Id::unique(("secaudit-err", i)), Sense::hover()).on_hover_text(e);
            }
            y += 64.0;
            if w == Which::Zap && self.checked[i].1 {
                let field = Rect::from_min_size(pos2(row.left() + 30.0, y), vec2(row.width() - 34.0, 24.0));
                ui.put(field, egui::TextEdit::singleline(&mut self.zap_target).font(FontId::monospace(12.0)).interactive(!running));
                y += 30.0;
                let cb = Rect::from_center_size(pos2(row.left() + 37.0, y + 8.0), vec2(14.0, 14.0));
                if check(ui, cb, Id::unique("secaudit-zap-ok"), self.zap_confirmed) && !running {
                    self.zap_confirmed = !self.zap_confirmed;
                }
                let g = elide(ui, t("J'autorise une analyse passive de cette adresse locale"), FontId::proportional(11.5), theme::MUTED, row.width() - 56.0);
                p.galley(pos2(cb.right() + 8.0, y + 1.0), g, theme::MUTED);
                y += 26.0;
            }
        }
        if let Some(e) = &self.error {
            let g = ui.fonts_mut(|f| f.layout(e.clone(), FontId::proportional(11.5), theme::DANGER, area.width()));
            p.galley(pos2(area.left(), y + 4.0), g, theme::DANGER);
        }
        let b = Rect::from_min_size(pos2(area.left(), area.bottom() - 34.0), vec2(area.width(), 34.0));
        if running {
            if button(ui, b, Id::unique("secaudit-stop"), t("Arrêter"), false, true).clicked()
                && let Some(a) = &self.audit
            {
                a.cancel.store(true, Ordering::Relaxed);
            }
            // Le chronomètre des outils en cours avance une fois par seconde.
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        } else {
            let any = self.checked.iter().any(|(_, on)| *on);
            if button(ui, b, Id::unique("secaudit-run"), t("Lancer l'audit"), true, any).clicked() {
                self.start(ctx);
            }
        }
        let note = t("Les outils manquants sont téléchargés (versions épinglées, empreinte vérifiée). Rien n'est envoyé ailleurs.");
        let g = ui.fonts_mut(|f| f.layout(note.to_string(), FontId::proportional(10.5), theme::FAINT, area.width()));
        p.galley(pos2(area.left(), b.top() - 8.0 - g.size().y), g, theme::FAINT);
    }

    fn results_pane(&mut self, ui: &mut egui::Ui, area: Rect) -> Option<Action> {
        let p = ui.painter().clone();
        let counts = [Level::High, Level::Medium, Level::Low].map(|l| self.findings.iter().filter(|f| f.level == l).count());
        let head = if self.findings.is_empty() {
            if self.running() {
                t("Les constats arrivent outil par outil.").to_string()
            } else if self.audit.is_some() {
                t("Aucun constat.").to_string()
            } else {
                t("Cocher les outils, puis lancer l'audit. Les constats restent jusqu'à l'analyse suivante.").to_string()
            }
        } else {
            tr!("{} constat(s) : {} haute(s), {} moyenne(s), {} basse(s)", self.findings.len(), counts[0], counts[1], counts[2])
        };
        p.text(pos2(area.left(), area.top() + 8.0), Align2::LEFT_CENTER, head, FontId::proportional(12.5), theme::MUTED);
        let list = Rect::from_min_max(pos2(area.left(), area.top() + 24.0), area.max);
        let mut action = None;
        let mut toggle = None;
        let row_h = 24.0;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list));
        egui::ScrollArea::vertical().id_salt("secaudit-results").auto_shrink([false, false]).show_rows(&mut child, row_h, self.rows.len(), |ui, range| {
            for ri in range {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                let pt = ui.painter();
                if resp.hovered() {
                    pt.rect_filled(r, 5.0, theme::RAISE);
                }
                match self.rows[ri] {
                    Row::Tool(i) => {
                        let tool = self.findings[i].tool;
                        let ti = ALL.iter().position(|w| w.name() == tool).unwrap_or(0);
                        let n = self.findings.iter().filter(|f| f.tool == tool).count();
                        let open = !self.collapsed.contains(&(ti, None));
                        pt.text(pos2(r.left() + 6.0, r.center().y), Align2::LEFT_CENTER, if open { "▾" } else { "▸" }, FontId::proportional(12.0), theme::MUTED);
                        pt.text(pos2(r.left() + 22.0, r.center().y), Align2::LEFT_CENTER, format!("{tool}  ·  {n}"), widgets::semibold(13.0), theme::TEXT);
                        if resp.clicked() {
                            toggle = Some((ti, None));
                        }
                    }
                    Row::Level(i, lvl) => {
                        let tool = self.findings[i].tool;
                        let ti = ALL.iter().position(|w| w.name() == tool).unwrap_or(0);
                        let n = self.findings.iter().filter(|f| f.tool == tool && f.level == lvl).count();
                        let open = !self.collapsed.contains(&(ti, Some(lvl)));
                        pt.text(pos2(r.left() + 22.0, r.center().y), Align2::LEFT_CENTER, if open { "▾" } else { "▸" }, FontId::proportional(12.0), theme::MUTED);
                        pt.circle_filled(pos2(r.left() + 40.0, r.center().y), 4.0, level_color(lvl));
                        pt.text(pos2(r.left() + 52.0, r.center().y), Align2::LEFT_CENTER, format!("{}  ·  {n}", t(lvl.label())), widgets::medium(12.5), theme::TEXT);
                        if resp.clicked() {
                            toggle = Some((ti, Some(lvl)));
                        }
                    }
                    Row::Item(i) => {
                        let f = &self.findings[i];
                        let place = match (&f.path, &f.url) {
                            (Some(path), _) => format!("{}:{}", path.strip_prefix(&self.root).unwrap_or(path).display(), f.line + 1),
                            (None, Some(u)) => u.clone(),
                            _ => String::new(),
                        };
                        let x0 = r.left() + 52.0;
                        let place_w = 260.0f32.min(r.width() * 0.38);
                        let g = elide(ui, &place, FontId::monospace(11.5), theme::MUTED, place_w);
                        pt.galley(pos2(x0, r.center().y - g.size().y / 2.0), g, theme::MUTED);
                        let rule = elide(ui, &f.rule, FontId::proportional(11.0), theme::FAINT, 150.0);
                        let rule_x = r.right() - rule.size().x - 8.0;
                        pt.galley(pos2(rule_x, r.center().y - rule.size().y / 2.0), rule, theme::FAINT);
                        let msg_x = x0 + place_w + 12.0;
                        let g = elide(ui, &f.message, FontId::proportional(12.0), theme::TEXT, rule_x - msg_x - 10.0);
                        pt.galley(pos2(msg_x, r.center().y - g.size().y / 2.0), g, theme::TEXT);
                        let mut tip = format!("{}\n[{}]", f.message, f.rule);
                        if let Some(d) = &f.detail {
                            tip.push_str(&format!("\n→ {d}"));
                        }
                        if let Some(h) = &f.help {
                            tip.push_str(&format!("\n{h}"));
                        }
                        if f.tool == "Gitleaks" {
                            tip.push_str(&format!("\n{}", t("Valeur masquée : Tenet ne lit ni ne garde le secret.")));
                        }
                        let resp = resp.on_hover_text(tip);
                        if resp.clicked() {
                            action = match (&f.path, &f.url) {
                                (Some(path), _) if path.is_file() => Some(Action::Open(path.clone(), f.line, f.col)),
                                (None, Some(u)) => Some(Action::Url(u.clone())),
                                _ => None,
                            };
                        }
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                    }
                }
            }
        });
        if let Some(k) = toggle {
            if !self.collapsed.remove(&k) {
                self.collapsed.insert(k);
            }
            self.rebuild();
        }
        action
    }
}
