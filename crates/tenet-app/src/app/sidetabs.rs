//! Les onglets de l'explorateur (Local, Remote) et les deux groupes d'icônes du pied de page :
//! l'explorateur et git, puis les services (bases, Docker, terminal).
//!
//! Chaque icône du pied de page a sa couleur, pâle au repos, pleine quand sa vue est ouverte :
//! seule l'icône s'allume, sans fond. Les positions ne changent pas d'un projet à l'autre.

use super::*;

/// Hauteur d'un groupe d'icônes du pied de page (de l'air au-dessus et en dessous).
const GROUP_H: f32 = 24.0;

/// Largeur d'une icône d'un groupe, et marge du groupe de chaque côté.
const CELL: f32 = 30.0;
const PAD: f32 = 4.0;

/// Hauteur de la rangée des onglets.
pub(super) const HEIGHT: f32 = 38.0;

/// Opacité d'une icône du pied de page : au repos, survolée (ouverte : pleine).
const IDLE: f32 = 0.42;
const HOVER: f32 = 0.75;

/// Les couleurs des icônes du pied de page.
const C_EXPLORER: Color32 = theme::ACCENT_TEXT;
/// Allumés : l'explorateur en mauve vif, les modifications git en orange vif (saturés et
/// lumineux ; leurs couleurs de repos éclaircies paraissaient éteintes).
const C_EXPLORER_ON: Color32 = Color32::from_rgb(0xc0, 0x6b, 0xff);
const C_GIT_ON: Color32 = Color32::from_rgb(0xff, 0x8a, 0x1f);
/// Git : gris sans modification, orange quand il y en a.
const C_GIT_CLEAN: Color32 = theme::TEXT;
const C_GIT: Color32 = theme::ORANGE;
const C_DB: Color32 = theme::SQL_SPINE_TOP;
const C_DOCKER: Color32 = theme::NEON;
const C_TERMINAL: Color32 = theme::SUCCESS;

/// Une icône d'un groupe : son ancre (guide), son icône, sa couleur, ouverte ou non, l'info-bulle,
/// et une pastille d'état.
struct Foot {
    anchor: &'static str,
    icon: Icon,
    color: Color32,
    on: bool,
    tip: String,
    dot: Option<Color32>,
}

impl App {
    /// Les onglets Local / Remote, en haut de l'explorateur.
    pub(super) fn side_tabs(&mut self, ctx: &egui::Context, ui: &mut Ui, strip: Rect) {
        let tabs = [
            (SideView::Project, Icon::IjProject, t("Local"), "side:project", Cmd::ToggleTree, t("Les fichiers du projet"), None),
            (SideView::Remote, Icon::Server, t("Remote"), "side:remote", Cmd::ShowRemote, t("Les fichiers du serveur distant (déploiements)"), self.remote.dot()),
        ];
        let inner = strip.shrink2(vec2(8.0, 6.0));
        let gap = 4.0;
        let w = (inner.width() - gap * (tabs.len() - 1) as f32) / tabs.len() as f32;
        let pt = ui.painter().clone();
        // Le fond commun, comme un sélecteur segmenté.
        pt.rect_filled(inner.expand(2.0), 8.0, theme::mix(theme::FIELD, theme::RAISE, 0.5));
        for (i, (view, icon, label, anchor, cmd, tip, dot)) in tabs.into_iter().enumerate() {
            let r = Rect::from_min_size(pos2(inner.min.x + i as f32 * (w + gap), inner.min.y), vec2(w, inner.height()));
            crate::guide::anchor(ctx, || anchor.into(), r);
            let resp = ui.interact(r, egui::Id::unique(("side-tab", anchor)), Sense::click());
            let on = self.side_view == view;
            let h = widgets::ease(ctx, resp.id, resp.hovered());
            if on {
                pt.rect_filled(r, 6.0, theme::mix(theme::FIELD, theme::ACCENT, 0.26));
            } else if h > 0.0 {
                pt.rect_filled(r, 6.0, theme::RAISE_2.gamma_multiply(h));
            }
            let color = if on { theme::ACCENT_TEXT } else { theme::mix(theme::MUTED, theme::TEXT, h) };
            let g = pt.layout_no_wrap(label.to_string(), if on { widgets::semibold(12.5) } else { widgets::medium(12.5) }, color);
            let total = 15.0 + 6.0 + g.size().x;
            let x0 = (r.center().x - total / 2.0).max(r.min.x + 4.0);
            let ir = Rect::from_min_size(pos2(x0, r.center().y - 7.5), vec2(15.0, 15.0));
            icons::paint(&pt, icon, ir, color);
            pt.galley(pos2(ir.max.x + 6.0, widgets::snap(ctx, r.center().y - g.size().y / 2.0)), g, color);
            if let Some(c) = dot {
                let p = pos2(ir.max.x - 1.0, ir.min.y + 1.0);
                pt.circle_filled(p, 3.8, theme::SOLID);
                pt.circle_filled(p, 2.8, c);
            }
            if resp.on_hover_text(commands::with_keys(tip, cmd)).clicked() && !on {
                self.side_view = view;
            }
        }
    }

    /// Les deux groupes d'icônes du pied de page.
    pub(super) fn footer_groups(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll_docker_hint(&ctx);
        let explorer = matches!(self.side_view, SideView::Project | SideView::Remote);
        // Des fichiers modifiés (pas seulement nouveaux) : relevé une fois par lecture de git,
        // pas à chaque image (des dizaines de milliers de fichiers non suivis à parcourir).
        let dirty = {
            let st = self.git_status.lock().unwrap();
            let read = st.as_ref().map(|g| g.read);
            if self.git_dirty.0 != read {
                self.git_dirty = (read, st.as_ref().is_some_and(|g| g.files.iter().any(|(c, _)| c.trim() != "??")));
            }
            self.git_dirty.1
        };
        let code = !self.db_mode;
        let docker_on = code && matches!(self.tabs.get(self.active), Some(Tab::Docker(_)));
        let running = self.docker_hint.as_ref().is_some_and(|h| h.running);
        let files = [
            Foot { anchor: "side:tree", icon: Icon::IjProject, color: C_EXPLORER, on: code && self.show_tree && explorer, tip: commands::with_keys(t("Explorateur"), Cmd::ToggleTree), dot: None },
            Foot { anchor: "side:changes", icon: Icon::IjGit, color: if dirty { C_GIT } else { C_GIT_CLEAN }, on: code && self.show_tree && self.side_view == SideView::Changes, tip: commands::with_keys(t("Fichiers modifiés, git"), Cmd::ShowChanges), dot: None },
        ];
        let services = [
            Foot { anchor: "side:db", icon: Icon::Database, color: C_DB, on: self.db_mode, tip: commands::with_keys(if self.db_mode { t("Retour au code") } else { t("Bases de données") }, Cmd::Databases), dot: None },
            Foot { anchor: "side:docker", icon: Icon::Docker, color: C_DOCKER, on: docker_on, tip: commands::with_keys(t("Docker"), Cmd::Docker), dot: running.then_some(theme::SUCCESS) },
            Foot { anchor: "side:terminal", icon: Icon::Terminal, color: C_TERMINAL, on: self.show_terminal, tip: commands::with_keys(t("Terminal"), Cmd::Terminal), dot: None },
        ];
        ui.spacing_mut().item_spacing.x = 8.0;
        match foot_group(ui, &files) {
            Some(0) => {
                // L'explorateur : le montrer (en quittant les bases), ou le cacher s'il est là.
                if self.db_mode || !self.show_tree || !explorer {
                    self.db_mode = false;
                    self.show_tree = true;
                    if !explorer {
                        self.side_view = SideView::Project;
                    }
                } else {
                    self.show_tree = false;
                }
            }
            Some(_) => {
                if self.db_mode {
                    self.db_mode = false;
                    self.side_view = SideView::Changes;
                    self.show_tree = true;
                    self.refresh_git(&ctx);
                } else {
                    self.run(&ctx, Cmd::ShowChanges);
                }
            }
            None => {}
        }
        match foot_group(ui, &services) {
            Some(0) => self.run(&ctx, Cmd::Databases),
            Some(1) => match self.docker_back.filter(|&b| docker_on && b < self.tabs.len() && b != self.active) {
                Some(b) => self.active = b,
                None => self.run(&ctx, Cmd::Docker),
            },
            Some(_) => self.run(&ctx, Cmd::Terminal),
            None => {}
        }
        self.footer_ai(ui);
    }

    /// L'étoile de l'IA locale, seule dans son groupe : l'état du modèle (pâle déchargé,
    /// tournante en chargement, pleine prêt, un anneau pendant que l'agent travaille) et, au
    /// clic, le menu des fonctions d'IA.
    fn footer_ai(&mut self, ui: &mut Ui) {
        use crate::agent::ModelState;
        let ctx = ui.ctx().clone();
        let state = crate::agent::model_state();
        let running = self.agent.as_ref().is_some_and(|p| p.running());
        let (r, _) = ui.allocate_exact_size(vec2(CELL + PAD * 2.0, GROUP_H), Sense::hover());
        let bg = theme::mix(theme::FIELD, theme::RAISE, 0.7);
        ui.painter().rect_filled(r, 7.0, bg);
        let c = Rect::from_center_size(r.center(), vec2(CELL, GROUP_H));
        crate::guide::anchor(&ctx, || "side:ai".into(), c);
        let resp = ui.interact(c, egui::Id::unique("foot-ai"), Sense::click());
        let h = widgets::ease(&ctx, resp.id, resp.hovered());
        let open = egui::Popup::is_id_open(&ctx, egui::Id::unique("foot-ai-menu"));
        let lit = open || self.agent.is_some() || running || state != ModelState::Off;
        let alpha = if lit { 1.0 } else { IDLE + 0.15 + (HOVER - IDLE) * h };
        let now = ctx.input(|i| i.time) as f32;
        let turn = if state == ModelState::Loading { now * 2.2 } else { 0.0 };
        crate::aiglyph::paint(ui.painter(), Rect::from_center_size(c.center(), vec2(14.0, 14.0)), alpha, turn);
        if running || state == ModelState::Loading {
            crate::aiglyph::spinner(ui.painter(), Rect::from_center_size(c.center(), vec2(17.0, 17.0)), now);
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        } else if state == ModelState::Ready {
            let p = pos2(c.right() - 7.0, c.top() + 5.0);
            ui.painter().circle_filled(p, 3.4, bg);
            ui.painter().circle_filled(p, 2.4, theme::SUCCESS);
        }
        let status = match (state, running) {
            (_, true) => t("l'agent travaille…"),
            (ModelState::Loading, _) => t("chargement du modèle…"),
            (ModelState::Ready, _) => t("modèle chargé"),
            (ModelState::Off, _) => t("modèle déchargé"),
        };
        let resp = resp.on_hover_text(format!("{} — {}", t("IA locale"), status));
        let mut pick = None;
        egui::Popup::menu(&resp).id(egui::Id::unique("foot-ai-menu")).align(egui::RectAlign::TOP_START).gap(6.0).frame(widgets::menu_frame()).show(|ui| {
            widgets::width(ui, 280.0);
            ui.label(RichText::new(t("IA locale")).size(11.5).color(theme::FAINT));
            ui.add_space(2.0);
            let items = [
                (Cmd::AgentAsk, t("Agent local…"), Icon::Sparkle),
                (Cmd::AiExplain, t("Expliquer ce code"), Icon::Info),
                (Cmd::AiFixSelection, t("Corriger la sélection"), Icon::Bolt),
                (Cmd::AiSecurity, t("Chercher des failles de sécurité"), Icon::Warning),
            ];
            for (k, (cmd, label, icon)) in items.into_iter().enumerate() {
                if k == 1 {
                    widgets::sep(ui);
                }
                if widgets::Item::new(label).icon(Some(icon)).tone(commands::tone(cmd)).show(ui).clicked() {
                    pick = Some(cmd);
                    ui.close();
                }
            }
            widgets::sep(ui);
            // Le modèle installé, cherché seulement menu ouvert (une lecture de dossier).
            let model = crate::agent::model(&self.settings.agent_model).and_then(|p| p.file_stem().map(|n| n.to_string_lossy().into_owned()));
            let name = model.unwrap_or_else(|| t("aucun modèle installé").to_string());
            ui.label(RichText::new(format!("{name} · {status}")).size(11.5).color(theme::MUTED));
            ui.add_space(2.0);
            let can = state == ModelState::Ready && !running;
            if widgets::Item::new(t("Décharger le modèle (libère la mémoire)")).icon(Some(Icon::Trash)).tone(widgets::Tone::Plain).enabled(can).show(ui).clicked() {
                crate::agent::unload();
                ui.close();
            }
        });
        if let Some(cmd) = pick {
            self.run(&ctx, cmd);
        }
    }
}

/// Un groupe d'icônes sur un fond arrondi commun ; l'indice de celle qu'on a cliquée.
fn foot_group(ui: &mut Ui, items: &[Foot]) -> Option<usize> {
    let ctx = ui.ctx().clone();
    let (cell, pad) = (CELL, PAD);
    let (r, _) = ui.allocate_exact_size(vec2(cell * items.len() as f32 + pad * 2.0, GROUP_H), Sense::hover());
    let bg = theme::mix(theme::FIELD, theme::RAISE, 0.7);
    ui.painter().rect_filled(r, 7.0, bg);
    let mut hit = None;
    for (i, f) in items.iter().enumerate() {
        let c = Rect::from_min_size(pos2(r.min.x + pad + i as f32 * cell, r.min.y), vec2(cell, GROUP_H));
        crate::guide::anchor(&ctx, || f.anchor.into(), c);
        let resp = ui.interact(c, egui::Id::unique(("foot", f.anchor)), Sense::click());
        let h = widgets::ease(&ctx, resp.id, resp.hovered());
        let alpha = if f.on { 1.0 } else { IDLE + (HOVER - IDLE) * h };
        let ir = Rect::from_center_size(c.center(), vec2(14.0, 14.0));
        // Active : seule l'icône s'allume, plus vive, sans fond. L'explorateur et git ont leur
        // couleur vive ; les autres sont un peu éclaircies.
        let color = match (f.on, f.anchor) {
            (true, "side:tree") => C_EXPLORER_ON,
            (true, "side:changes") => C_GIT_ON,
            (true, _) => theme::mix(f.color, Color32::WHITE, 0.25),
            _ => f.color.gamma_multiply(alpha),
        };
        icons::paint(ui.painter(), f.icon, ir, color);
        if let Some(d) = f.dot {
            let p = pos2(c.right() - 7.0, c.top() + 5.0);
            ui.painter().circle_filled(p, 3.4, bg);
            ui.painter().circle_filled(p, 2.4, d);
        }
        if resp.on_hover_text(&f.tip).clicked() {
            hit = Some(i);
        }
    }
    hit
}
