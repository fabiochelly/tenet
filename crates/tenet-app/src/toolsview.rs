//! La fenêtre des outils externes (palette : « Outils externes… ») : chaque outil, trouvé ou
//! non, sa version, et son installation en un clic, avec la progression du téléchargement.
//! Quand une fonction a besoin d'un outil absent (analyse Python, LSP, autocomplétion), une
//! carte propose de l'installer, une fois par session.
//!
//! Rien n'est redessiné en continu : seulement à chaque progrès d'un téléchargement (au plus
//! toutes les 100 ms), à la fin d'une installation et à l'arrivée des versions.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use egui::{Align2, Color32, CornerRadius, FontId, Id, Rect, Sense, Stroke, pos2, vec2};

use crate::i18n::{t, tr};
use crate::tools::{self, Job, Kind, Phase, Status, TOOLS, Tool};
use crate::{theme, widgets};

#[derive(Default)]
pub struct ToolsView {
    pub open: bool,
    /// État de chaque outil de [`TOOLS`] (même ordre), relu à l'ouverture et après une
    /// installation.
    statuses: Vec<Status>,
    /// Versions trouvées (`--version`), arrivées d'un fil.
    versions: Arc<Mutex<HashMap<&'static str, String>>>,
    jobs: HashMap<&'static str, Arc<Job>>,
    /// Dernier résultat par outil : (texte, erreur).
    results: HashMap<&'static str, (String, bool)>,
    /// Outils demandés par une fonction, à proposer (carte en bas à droite).
    offers: Vec<(&'static str, String)>,
    offered: HashSet<&'static str>,
    /// Outil mis en avant à l'ouverture (venu d'une proposition).
    highlight: Option<&'static str>,
    /// Installés depuis la dernière image : l'application relance ce qui en dépend.
    installed: Vec<&'static str>,
}

/// « 12,3 Mo », « 1,6 Go ».
fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    let s = if mb >= 1024.0 { format!("{:.1} {}", mb / 1024.0, t("Go")) } else { format!("{:.1} {}", mb, t("Mo")) };
    if crate::i18n::lang() == crate::i18n::Lang::Fr { s.replace('.', ",") } else { s }
}

fn button(ui: &mut egui::Ui, r: Rect, id: Id, text: &str, primary: bool) -> egui::Response {
    let resp = ui.interact(r, id, Sense::click());
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
    let (fill, stroke, color) = if primary {
        (theme::mix(theme::ACCENT_FILL, theme::ACCENT, 0.4 * h), theme::ACCENT_FILL, Color32::WHITE)
    } else {
        (theme::mix(theme::RAISE, theme::RAISE_2, h), theme::BORDER_STRONG, theme::TEXT)
    };
    ui.painter().rect_filled(r, 7.0, fill);
    ui.painter().rect_stroke(r, 7.0, Stroke::new(1.0, stroke), egui::StrokeKind::Inside);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, text, widgets::medium(12.5), color);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

impl ToolsView {
    /// Ouvre la fenêtre (états relus, versions cherchées en arrière-plan).
    pub fn show_tools(&mut self, ctx: &egui::Context, highlight: Option<&'static str>) {
        self.open = true;
        self.highlight = highlight;
        self.refresh(ctx);
    }

    /// Installe un outil (et ouvre la fenêtre pour suivre).
    pub fn install(&mut self, ctx: &egui::Context, id: &str) {
        let Some(tool) = tools::tool(id) else { return };
        if !self.open {
            self.show_tools(ctx, Some(tool.id));
        }
        if !self.jobs.contains_key(tool.id) {
            self.results.remove(tool.id);
            self.jobs.insert(tool.id, tools::install(ctx, tool));
        }
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        tools::refresh();
        self.statuses = TOOLS.iter().map(tools::status).collect();
        // Versions : celles des programmes du système (`--version`) ; celles que Tenet a
        // installées sont connues.
        let probes: Vec<(&'static str, std::path::PathBuf)> = TOOLS
            .iter()
            .zip(&self.statuses)
            .filter_map(|(t, s)| match (t.kind, s) {
                (Kind::Program { .. } | Kind::Guide { .. }, Status::System(p)) => Some((t.id, p.clone())),
                _ => None,
            })
            .collect();
        let (versions, ctx) = (self.versions.clone(), ctx.clone());
        std::thread::Builder::new()
            .name("tenet-tool-versions".into())
            .spawn(move || {
                let mut found = HashMap::new();
                for (id, exe) in probes {
                    if let Some(v) = tools::probe_version(&exe) {
                        found.insert(id, v);
                    }
                }
                if let Some(v) = tools::npm_version("typescript-language-server") {
                    found.insert("lsp-servers", format!("typescript-language-server {v}"));
                }
                if let Ok(mut m) = versions.lock() {
                    *m = found;
                }
                ctx.request_repaint();
            })
            .ok();
    }

    /// Ce qui vient d'être installé (l'application relance l'autocomplétion, les serveurs…).
    pub fn take_installed(&mut self) -> Vec<&'static str> {
        std::mem::take(&mut self.installed)
    }

    /// Fenêtre et propositions ; à appeler à chaque image.
    pub fn show(&mut self, ctx: &egui::Context) {
        self.poll(ctx);
        self.collect_offers();
        if self.open {
            self.window(ctx);
        } else {
            self.offer_card(ctx);
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let done: Vec<&'static str> = self.jobs.iter().filter(|(_, j)| j.finished()).map(|(id, _)| *id).collect();
        if done.is_empty() {
            return;
        }
        for id in done {
            let Some(job) = self.jobs.remove(id) else { continue };
            let result = match job.phase() {
                Phase::Done => {
                    self.installed.push(id);
                    let fonts = tools::tool(id).is_some_and(|t| matches!(t.kind, Kind::Font { .. }));
                    (if fonts { t("Installé : redémarrez Tenet pour utiliser la police").to_string() } else { t("Installé").to_string() }, false)
                }
                Phase::Cancelled => (t("Annulé").to_string(), false),
                Phase::Failed(e) => (e, true),
                _ => continue,
            };
            self.results.insert(id, result);
        }
        self.refresh(ctx);
    }

    fn collect_offers(&mut self) {
        let wanted = tools::take_wanted();
        if wanted.is_empty() {
            return;
        }
        let ignored = tools::ignored();
        for (id, why) in wanted {
            let Some(tool) = tools::tool(id) else { continue };
            if self.offered.contains(id) || ignored.iter().any(|i| i == id) || self.jobs.contains_key(id) || tools::status(tool).present() {
                continue;
            }
            self.offered.insert(id);
            self.offers.push((id, why));
        }
    }

    /// La proposition en bas à droite : « ruff manque — Analyse du code ».
    fn offer_card(&mut self, ctx: &egui::Context) {
        let Some((id, why)) = self.offers.first().cloned() else { return };
        let Some(tool) = tools::tool(id) else {
            self.offers.remove(0);
            return;
        };
        let screen = ctx.content_rect();
        let size = vec2(420.0, 132.0);
        let rect = Rect::from_min_size(screen.max - size - vec2(18.0, 44.0), size);
        let mut action = None;
        egui::Area::new(Id::unique("tools-offer")).order(egui::Order::Foreground).fixed_pos(rect.min).show(ctx, |ui| {
            egui::Frame::new()
                .fill(theme::SOLID)
                .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
                .corner_radius(CornerRadius::same(12))
                .shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(160) })
                .show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.set_max_size(size);
                    let r = ui.max_rect();
                    let p = ui.painter().clone();
                    // Une ligne chacun, coupée par « … » si elle dépasse la carte.
                    let line = |y: f32, text: String, font: FontId, color: Color32| {
                        let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
                        job.wrap = egui::text::TextWrapping { max_width: r.width() - 36.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                        let g = p.layout_job(job);
                        p.galley(pos2(r.left() + 18.0, y - g.size().y / 2.0), g, color);
                    };
                    line(r.top() + 22.0, tr!("À installer : {}", tool.name), widgets::semibold(14.0), theme::TEXT);
                    line(r.top() + 46.0, why.to_string(), FontId::proportional(12.5), theme::MUTED);
                    let size_note = tool.asset().filter(|a| a.size > 0).map(|a| format!(" · {}", size_text(a.size))).unwrap_or_default();
                    line(r.top() + 66.0, format!("{}{size_note}", t(tool.purpose)), FontId::proportional(12.0), theme::FAINT);
                    let y = r.bottom() - 46.0;
                    let install_label = if matches!(tool.kind, Kind::Guide { .. }) { t("Où le trouver") } else { t("Installer") };
                    let b1 = Rect::from_min_size(pos2(r.right() - 18.0 - 110.0, y), vec2(110.0, 30.0));
                    let b2 = Rect::from_min_size(pos2(b1.left() - 8.0 - 92.0, y), vec2(92.0, 30.0));
                    let b3 = Rect::from_min_size(pos2(b2.left() - 8.0 - 130.0, y), vec2(130.0, 30.0));
                    if button(ui, b1, Id::unique(("tools-offer-yes", id)), install_label, true).clicked() {
                        action = Some(0);
                    }
                    if button(ui, b2, Id::unique(("tools-offer-later", id)), t("Plus tard"), false).clicked() {
                        action = Some(1);
                    }
                    if button(ui, b3, Id::unique(("tools-offer-never", id)), t("Ne plus proposer"), false).clicked() {
                        action = Some(2);
                    }
                });
        });
        match action {
            Some(0) => {
                self.offers.remove(0);
                if let Kind::Guide { url, .. } = tool.kind {
                    let _ = crate::platform::open_url(url);
                } else {
                    self.install(ctx, id);
                }
            }
            Some(1) => {
                self.offers.remove(0);
            }
            Some(2) => {
                self.offers.remove(0);
                tools::ignore(id);
            }
            _ => {}
        }
    }

    fn window(&mut self, ctx: &egui::Context) {
        if self.statuses.len() != TOOLS.len() {
            self.refresh(ctx);
        }
        let screen = ctx.content_rect();
        let size = vec2(820.0f32.min(screen.width() - 40.0), 720.0f32.min(screen.height() - 40.0));
        let rect = Rect::from_center_size(screen.center(), size);
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut start: Option<&'static str> = None;
        let mut cancel: Option<&'static str> = None;
        let mut visit: Option<&'static str> = None;
        let versions = self.versions.lock().map(|m| m.clone()).unwrap_or_default();
        egui::Area::new(Id::unique("tools-window")).order(egui::Order::Foreground).fixed_pos(rect.min).show(ctx, |ui| {
            widgets::capture_input(ui);
            // Voile derrière la fenêtre, dans son calque : toujours dessous, jamais par-dessus.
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
                    crate::guide::anchor(ctx, || "tools:window".into(), r);
                    let p = ui.painter().clone();
                    p.text(pos2(r.left() + 28.0, r.top() + 30.0), Align2::LEFT_CENTER, t("Outils externes"), widgets::semibold(20.0), theme::TEXT);
                    p.text(
                        pos2(r.left() + 28.0, r.top() + 56.0),
                        Align2::LEFT_CENTER,
                        tr!("Téléchargés depuis leurs versions officielles dans {}, préférés à ceux du PATH", tools::tools_dir().display()),
                        FontId::proportional(12.0),
                        theme::MUTED,
                    );
                    let close_r = Rect::from_center_size(pos2(r.right() - 24.0, r.top() + 24.0), vec2(26.0, 26.0));
                    let cr = ui.interact(close_r, Id::unique("tools-close"), Sense::click());
                    if cr.hovered() {
                        p.rect_filled(close_r, 6.0, theme::RAISE);
                    }
                    widgets::close_cross(&p, close_r.center(), 5.0, if cr.hovered() { theme::TEXT } else { theme::MUTED });
                    if cr.clicked() {
                        close = true;
                    }
                    let list = Rect::from_min_max(pos2(r.left() + 12.0, r.top() + 80.0), pos2(r.right() - 12.0, r.bottom() - 12.0));
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list));
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut child, |ui| {
                        let mut group = "";
                        for (i, tool) in TOOLS.iter().enumerate() {
                            if tool.group != group {
                                group = tool.group;
                                ui.add_space(10.0);
                                let (gr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
                                ui.painter().text(pos2(gr.left() + 16.0, gr.center().y), Align2::LEFT_CENTER, t(group).to_uppercase(), FontId::proportional(11.0), theme::ACCENT_TEXT);
                            }
                            let status = self.statuses.get(i).cloned().unwrap_or(Status::Missing);
                            let job = self.jobs.get(tool.id).cloned();
                            let result = self.results.get(tool.id).cloned();
                            match row(ui, tool, &status, versions.get(tool.id), job.as_deref(), result.as_ref(), self.highlight == Some(tool.id)) {
                                Some(RowAction::Install) => start = Some(tool.id),
                                Some(RowAction::Cancel) => cancel = Some(tool.id),
                                Some(RowAction::Visit) => visit = Some(tool.id),
                                None => {}
                            }
                        }
                        ui.add_space(8.0);
                    });
                });
        });
        if let Some(id) = start {
            self.install(ctx, id);
        }
        if let Some(job) = cancel.and_then(|id| self.jobs.get(id)) {
            job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(tool) = visit.and_then(tools::tool) {
            let url = if let Kind::Guide { url, .. } = tool.kind { url } else { tool.homepage };
            let _ = crate::platform::open_url(url);
        }
        if close {
            self.open = false;
            self.highlight = None;
        }
    }
}

enum RowAction {
    Install,
    Cancel,
    Visit,
}

/// Une ligne : nom, rôle, état (version, chemin) ; bouton à droite ; progression dessous.
fn row(ui: &mut egui::Ui, tool: &Tool, status: &Status, version: Option<&String>, job: Option<&Job>, result: Option<&(String, bool)>, highlight: bool) -> Option<RowAction> {
    let h = if job.is_some() || result.is_some() { 84.0 } else { 62.0 };
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let p = ui.painter().clone();
    if highlight {
        p.rect_filled(r.shrink2(vec2(4.0, 2.0)), 8.0, widgets::alpha(theme::ACCENT, 0.08));
    }
    let x0 = r.left() + 16.0;
    let right = r.right() - 16.0;
    // État : pastille et texte.
    let (dot, state) = match status {
        Status::Tenet(_) => (theme::SUCCESS, if tool.version.is_empty() || tool.version == "npm" { t("Installé par Tenet").to_string() } else { tr!("Installé par Tenet · {}", tool.version) }),
        Status::System(path) => {
            let v = version.cloned().unwrap_or_default();
            let place = if path.as_os_str().is_empty() { t("sur le système").to_string() } else { path.display().to_string() };
            (theme::SUCCESS, if v.is_empty() { place } else { format!("{v} · {place}") })
        }
        Status::Missing => (theme::FAINT, t("Absent").to_string()),
    };
    let top = r.top() + 20.0;
    let name = p.layout_no_wrap(tool.name.to_string(), widgets::medium(13.5), theme::TEXT);
    let name_w = name.size().x;
    p.galley(pos2(x0, top - name.size().y / 2.0), name, theme::TEXT);
    if !tool.version.is_empty() && tool.version != "npm" {
        p.text(pos2(x0 + name_w + 8.0, top), Align2::LEFT_CENTER, tool.version, FontId::monospace(11.0), theme::FAINT);
    }
    p.text(pos2(x0, top + 20.0), Align2::LEFT_CENTER, t(tool.purpose), FontId::proportional(12.0), theme::MUTED);
    // À droite : bouton, puis l'état à sa gauche.
    let mut action = None;
    let bw = 112.0;
    let b = Rect::from_min_size(pos2(right - bw, r.top() + 15.0), vec2(bw, 30.0));
    let asset = tool.asset();
    let id = Id::unique(("tool-row", tool.id));
    match (job, tool.kind) {
        (Some(_), _) => {
            if button(ui, b, id, t("Annuler"), false).clicked() {
                action = Some(RowAction::Cancel);
            }
        }
        (None, Kind::Guide { .. }) => {
            if button(ui, b, id, if status.present() { t("Site") } else { t("Où le trouver") }, !status.present()).clicked() {
                action = Some(RowAction::Visit);
            }
        }
        (None, Kind::Npm { .. }) => {
            let label = if matches!(status, Status::Tenet(_)) { t("Mettre à jour") } else { t("Installer") };
            if button(ui, b, id, label, !status.present()).clicked() {
                action = Some(RowAction::Install);
            }
        }
        (None, _) if asset.is_none() => {
            p.text(pos2(right, r.top() + 30.0), Align2::RIGHT_CENTER, tr!("pas de version pour {}", tools::current_platform()), FontId::proportional(11.5), theme::FAINT);
        }
        (None, _) => {
            let tenet_has_it = matches!(status, Status::Tenet(_)) && tools::manifest(tool.id).is_none_or(|m| m.version == tool.version);
            if tenet_has_it {
                if button(ui, b, id, t("Réinstaller"), false).clicked() {
                    action = Some(RowAction::Install);
                }
            } else {
                let label = if matches!(status, Status::Tenet(_)) { t("Mettre à jour") } else { t("Installer") };
                if button(ui, b, id, label, !status.present()).clicked() {
                    action = Some(RowAction::Install);
                }
            }
        }
    }
    let state_right = b.left() - 14.0;
    let size_note = asset.filter(|a| a.size > 0 && !status.present()).map(|a| size_text(a.size));
    let state_text = match size_note {
        Some(s) => format!("{state} · {s}"),
        None => state,
    };
    // Sur la ligne du nom, à droite (le rôle, dessous, a toute la largeur).
    let max_w = (state_right - x0 - name_w - 90.0).max(80.0);
    let mut job_text = egui::text::LayoutJob::simple_singleline(state_text, FontId::proportional(12.0), if status.present() { theme::TEXT } else { theme::MUTED });
    job_text.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let g = p.layout_job(job_text);
    let gw = g.size().x;
    p.galley(pos2(state_right - gw, top - g.size().y / 2.0), g, theme::TEXT);
    p.circle_filled(pos2(state_right - gw - 10.0, top), 3.5, dot);
    // Progression, ou résultat.
    let line_y = r.top() + 66.0;
    if let Some(job) = job {
        let bar = Rect::from_min_max(pos2(x0, line_y - 2.0), pos2(right - 220.0, line_y + 2.0));
        p.rect_filled(bar, 2.0, theme::RAISE_2);
        let (frac, text) = match job.phase() {
            Phase::Download { got, total } if total > 0 => ((got as f32 / total as f32).min(1.0), format!("{} / {}", size_text(got), size_text(total))),
            Phase::Download { got, .. } => (0.0, size_text(got)),
            Phase::Verify => (1.0, t("Vérification (SHA-256)…").to_string()),
            Phase::Unpack => (1.0, t("Installation…").to_string()),
            Phase::Npm => (0.0, t("npm install… (quelques minutes)").to_string()),
            _ => (1.0, String::new()),
        };
        if frac > 0.0 {
            p.rect_filled(Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * frac, bar.max.y)), 2.0, theme::ACCENT);
        }
        p.text(pos2(right, line_y), Align2::RIGHT_CENTER, text, FontId::proportional(11.5), theme::MUTED);
    } else if let Some((text, error)) = result {
        let mut lj = egui::text::LayoutJob::simple_singleline(text.clone(), FontId::proportional(11.5), if *error { theme::DANGER } else { theme::SUCCESS });
        lj.wrap = egui::text::TextWrapping::truncate_at_width(right - x0);
        let g = p.layout_job(lj);
        p.galley(pos2(x0, line_y - g.size().y / 2.0), g, theme::TEXT);
    }
    p.hline((r.left() + 12.0)..=(r.right() - 12.0), r.bottom() - 0.5, Stroke::new(1.0, theme::BORDER));
    action
}
