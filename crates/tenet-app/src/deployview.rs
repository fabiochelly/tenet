//! La fenêtre des déploiements : la liste (commune à tous les projets) à gauche, la fiche
//! choisie à droite (connexion SSH, correspondances, usage par le projet ouvert).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tenet_db::config::SshAuth;
use egui::{Align2, Color32, CornerRadius, FontId, Id, Margin, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};

use crate::deploy::{Config, Deployment, Mapping, SshHost};
use crate::folderpick::{FolderPick, Outcome};
use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::{theme, widgets};

/// Ce que la fenêtre demande à l'application.
pub enum Request {
    Test(Deployment),
    /// Lister un dossier distant (vide : le dossier de connexion).
    Browse(Deployment, String),
    /// La configuration a été enregistrée (l'app relit la sienne).
    Saved,
    /// Choisir un dossier local, à partir de celui-ci (l'app rend le dialogue : `pick_from`).
    PickFolder(PathBuf),
    /// Les favoris du dialogue de dossier ont changé.
    Bookmarks(Vec<PathBuf>),
}

#[derive(Default)]
pub struct DeployWindow {
    pub open: bool,
    config: Config,
    selected: usize,
    /// Secrets saisis, pas encore scellés : identifiant → mot de passe ou phrase de passe.
    secrets: HashMap<String, String>,
    hosts: Option<Vec<SshHost>>,
    /// Résultat du dernier test, par déploiement.
    pub tests: HashMap<String, Option<Result<String, String>>>,
    /// Un test vient d'être lancé : le formulaire défile jusqu'à son statut, jusqu'au résultat.
    reveal_test: bool,
    message: Option<(String, bool)>,
    /// Suppression demandée : un second clic confirme.
    confirm_delete: bool,
    dirty: bool,
    /// Le parcours du serveur ouvert sous une correspondance.
    browse: Option<Browse>,
    /// Où le parcours s'est dessiné (image précédente) : la molette au-dessus ne fait défiler
    /// que lui, pas la fiche.
    browse_rect: Option<Rect>,
    /// La correspondance (déploiement, rang) dont on choisit le dossier local, et le dialogue.
    picking: Option<(String, usize)>,
    pick: Option<Box<FolderPick>>,
}

/// Parcours des dossiers distants, pour le chemin d'une correspondance.
struct Browse {
    /// Déploiement et rang de la correspondance.
    id: String,
    mapping: usize,
    /// Le dossier demandé, en attente de réponse.
    pending: Option<String>,
    /// La demande en attente change la racine de l'arbre (sinon elle ouvre un nœud).
    rooting: bool,
    /// La racine de l'arbre (absolue) ; vide avant la première réponse.
    dir: String,
    /// Les sous-dossiers déjà lus, par dossier absolu.
    children: HashMap<String, Vec<String>>,
    /// Les nœuds ouverts.
    expanded: HashSet<String>,
    /// Le dossier choisi (« Choisir ce dossier »).
    selected: String,
    error: Option<String>,
    /// Le chemin saisi n'existe pas : repartir du dossier de connexion.
    retry_home: bool,
    /// Amener le parcours entier dans la vue (à l'ouverture, une fois chargé).
    reveal: bool,
    /// Le nœud qu'on vient d'ouvrir : ses sous-dossiers sont amenés dans la vue.
    reveal_node: Option<String>,
}

impl Browse {
    fn new(id: &str, mapping: usize) -> Self {
        Browse {
            id: id.to_string(),
            mapping,
            pending: None,
            rooting: true,
            dir: String::new(),
            children: HashMap::new(),
            expanded: HashSet::new(),
            selected: String::new(),
            error: None,
            retry_home: false,
            reveal: true,
            reveal_node: None,
        }
    }
}

impl DeployWindow {
    pub fn open(&mut self, root: &Path) {
        self.config = Config::load();
        self.secrets.clear();
        self.message = None;
        self.confirm_delete = false;
        self.dirty = false;
        self.open = true;
        // Le premier déploiement du projet, sinon le premier.
        let ids = self.config.projects.get(root).cloned().unwrap_or_default();
        self.selected = self.config.deployments.iter().position(|d| ids.contains(&d.id)).unwrap_or(0);
    }

    fn close(&mut self) {
        self.open = false;
        self.secrets.clear();
        self.browse = None;
        self.picking = None;
        self.pick = None;
        self.dirty = false;
        self.confirm_delete = false;
    }

    /// Le dialogue demandé par `Request::PickFolder`.
    pub fn pick_from(&mut self, pick: FolderPick) {
        self.pick = self.picking.is_some().then(|| Box::new(pick));
    }

    /// Le dialogue du dossier local, au-dessus de la fenêtre ; son choix va à la correspondance.
    fn show_pick(&mut self, ctx: &egui::Context, out: &mut Vec<Request>) {
        let Some(pick) = &mut self.pick else { return };
        let mut outcome = pick.show(ctx, crate::app::overlay_frame());
        if std::mem::take(&mut pick.dirty) {
            out.push(Request::Bookmarks(pick.bookmarks.clone()));
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            outcome = Some(Outcome::Cancel);
        }
        let Some(outcome) = outcome else { return };
        self.pick = None;
        let target = self.picking.take();
        if let (Outcome::Open(path, _), Some((id, i))) = (outcome, target)
            && let Some(m) = self.config.deployments.iter_mut().find(|d| d.id == id).and_then(|d| d.mappings.get_mut(i))
        {
            m.local = clean_local(&path);
            self.dirty = true;
        }
        ctx.request_repaint();
    }

    /// La réponse du serveur à un parcours.
    pub fn listed(&mut self, id: &str, asked: &str, result: Result<(String, Vec<String>), String>) {
        let Some(b) = self.browse.as_mut().filter(|b| b.id == id && b.pending.as_deref() == Some(asked)) else { return };
        b.pending = None;
        match result {
            Ok((dir, dirs)) => {
                b.children.insert(dir.clone(), dirs);
                b.error = None;
                if b.rooting {
                    // Remonter d'un cran garde l'ancienne racine ouverte sous la nouvelle.
                    if !b.dir.is_empty() {
                        b.expanded.insert(b.dir.clone());
                    }
                    if b.selected.is_empty() {
                        b.selected = dir.clone();
                    }
                    b.expanded.insert(dir.clone());
                    b.dir = dir;
                } else {
                    b.expanded.insert(dir.clone());
                    b.reveal_node = Some(dir);
                }
            }
            // Le chemin saisi est introuvable : le dossier de connexion, avec l'erreur affichée.
            Err(e) => {
                b.retry_home = b.dir.is_empty() && !asked.is_empty();
                b.error = Some(e);
            }
        }
    }

    /// La fiche telle qu'à l'écran, avec les secrets saisis (pas encore enregistrés) scellés :
    /// pour se connecter sans attendre l'enregistrement.
    fn with_secrets(&self, d: &Deployment) -> Result<Deployment, String> {
        let mut out = d.clone();
        if let Some(plain) = self.secrets.get(&d.id).filter(|s| !s.is_empty()) {
            let s = crate::deploy::seal(plain)?;
            match &mut out.ssh.auth {
                SshAuth::Password { password } => *password = Some(s),
                SshAuth::Key { passphrase, .. } => *passphrase = Some(s),
                SshAuth::Agent => {}
            }
        }
        Ok(out)
    }

    /// Scelle les secrets saisis et enregistre.
    fn save(&mut self) -> Result<(), String> {
        for (id, plain) in std::mem::take(&mut self.secrets) {
            let Some(d) = self.config.deployments.iter_mut().find(|d| d.id == id) else { continue };
            let sealed = if plain.is_empty() { None } else { Some(crate::deploy::seal(&plain)?) };
            match &mut d.ssh.auth {
                SshAuth::Password { password } => *password = sealed,
                SshAuth::Key { passphrase, .. } => *passphrase = sealed,
                SshAuth::Agent => {}
            }
        }
        for m in self.config.deployments.iter_mut().flat_map(|d| &mut d.mappings) {
            m.local = clean_local(&m.local);
        }
        self.config.save()?;
        self.dirty = false;
        Ok(())
    }

    pub fn show(&mut self, ctx: &egui::Context, root: &Path) -> Vec<Request> {
        let mut out = Vec::new();
        if !self.open {
            return out;
        }
        let screen = ctx.content_rect();
        let size = vec2(980.0f32.min(screen.width() - 40.0), 640.0f32.min(screen.height() - 40.0));
        let rect = Rect::from_center_size(screen.center(), size);
        // Échap et la croix annulent, comme le bouton Annuler (sauf Échap qui ferme d'abord le
        // parcours du serveur).
        let picking = self.pick.is_some();
        let mut close = !picking && ctx.input(|i| i.key_pressed(egui::Key::Escape));
        if close && self.browse.is_some() {
            self.browse = None;
            close = false;
        }
        let mut ok = false;
        egui::Area::new(Id::unique("deploy-window")).order(egui::Order::Foreground).fixed_pos(rect.min).show(ctx, |ui| {
            widgets::capture_input(ui);
            // Voile derrière la fenêtre, dans son calque : toujours dessous, jamais par-dessus.
            ui.ctx().layer_painter(ui.layer_id()).rect_filled(screen, 0.0, Color32::from_black_alpha(120));
            egui::Frame::new()
                .fill(theme::SOLID)
                .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
                .corner_radius(CornerRadius::same(12))
                .shadow(egui::Shadow { offset: [0, 18], blur: 48, spread: 0, color: Color32::from_black_alpha(200) })
                .show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.set_max_size(size);
                    let r = ui.max_rect();
                    // En-tête.
                    let head = Rect::from_min_size(r.min, vec2(r.width(), 64.0));
                    let p = ui.painter();
                    p.text(pos2(head.left() + 24.0, head.top() + 22.0), Align2::LEFT_CENTER, t("Déploiements"), widgets::semibold(18.0), theme::TEXT);
                    p.text(pos2(head.left() + 24.0, head.top() + 44.0), Align2::LEFT_CENTER, t("SSH (SFTP) · une liste pour tous les projets · envois à la demande"), FontId::proportional(12.5), theme::MUTED);
                    let close_r = Rect::from_center_size(pos2(head.right() - 26.0, head.top() + 30.0), vec2(26.0, 26.0));
                    let cr = ui.interact(close_r, Id::unique("deploy-close"), Sense::click());
                    if cr.hovered() {
                        ui.painter().rect_filled(close_r, 6.0, theme::RAISE);
                    }
                    widgets::close_cross(ui.painter(), close_r.center(), 5.0, if cr.hovered() { theme::TEXT } else { theme::MUTED });
                    if cr.clicked() {
                        close = true;
                    }
                    let import_r = Rect::from_min_size(pos2(close_r.left() - 190.0, head.top() + 17.0), vec2(176.0, 28.0));
                    if button(ui, import_r, "deploy-import", &t("Importer d'IntelliJ"), Some(Icon::Pull), false).clicked() {
                        match crate::deploy::import_intellij(&mut self.config, root) {
                            Ok(rep) => {
                                let mut msg = tr!("{} ajouté(s), {} mis à jour", rep.added.len(), rep.updated.len());
                                if !rep.incomplete.is_empty() {
                                    msg.push_str(&tr!(" — chemin distant à compléter : {}", rep.incomplete.join(", ")));
                                }
                                self.message = Some((msg, false));
                                self.dirty = true;
                            }
                            Err(e) => self.message = Some((e, true)),
                        }
                    }
                    ui.painter().hline(r.x_range(), head.bottom(), Stroke::new(1.0, theme::BORDER));
                    // Liste.
                    let list = Rect::from_min_max(pos2(r.left(), head.bottom()), pos2(r.left() + 280.0, r.bottom() - 56.0));
                    ui.painter().vline(list.right(), list.y_range(), Stroke::new(1.0, theme::BORDER));
                    self.list(ui, list, root);
                    // Fiche.
                    let form = Rect::from_min_max(pos2(list.right() + 1.0, head.bottom()), pos2(r.right(), r.bottom() - 56.0));
                    if let Some(req) = self.form(ui, form, root) {
                        out.push(req);
                    }
                    // Pied : message et enregistrement.
                    let foot = Rect::from_min_max(pos2(r.left(), r.bottom() - 56.0), r.max);
                    ui.painter().hline(r.x_range(), foot.top(), Stroke::new(1.0, theme::BORDER));
                    if let Some((m, err)) = &self.message {
                        let mut job = egui::text::LayoutJob::simple_singleline(m.clone(), FontId::proportional(12.5), if *err { theme::DANGER } else { theme::MUTED });
                        job.wrap = egui::text::TextWrapping { max_width: foot.width() - 300.0, max_rows: 2, break_anywhere: false, overflow_character: Some('…') };
                        let g = ui.painter().layout_job(job);
                        ui.painter().galley(pos2(foot.left() + 24.0, foot.center().y - g.size().y / 2.0), g, theme::MUTED);
                    }
                    // OK enregistre et ferme ; Annuler rend les déploiements tels qu'à l'ouverture.
                    let ok_r = Rect::from_min_size(pos2(foot.right() - 124.0, foot.center().y - 15.0), vec2(104.0, 30.0));
                    let cancel_r = Rect::from_min_size(pos2(ok_r.left() - 114.0, ok_r.top()), vec2(104.0, 30.0));
                    if button(ui, ok_r, "deploy-ok", &t("OK"), Some(Icon::Check), true).clicked() {
                        ok = true;
                    }
                    if button(ui, cancel_r, "deploy-cancel", &t("Annuler"), None, false).clicked() {
                        close = true;
                    }
                    if self.dirty && !picking && ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::S)) {
                        match self.save() {
                            Ok(()) => {
                                self.message = Some((t("Déploiements enregistrés").to_string(), false));
                                out.push(Request::Saved);
                            }
                            Err(e) => self.message = Some((e, true)),
                        }
                    }
                    if self.dirty {
                        ui.painter().text(pos2(cancel_r.left() - 12.0, cancel_r.center().y), Align2::RIGHT_CENTER, t("modifications non enregistrées"), FontId::proportional(12.0), theme::WARNING);
                    }
                });
        });
        self.show_pick(ctx, &mut out);
        if ok {
            if self.dirty {
                match self.save() {
                    Ok(()) => out.push(Request::Saved),
                    Err(e) => {
                        self.message = Some((e, true));
                        return out;
                    }
                }
            }
            self.close();
        } else if close {
            // Annuler : la configuration enregistrée (celle de l'ouverture, ou du dernier
            // Ctrl-S) est relue ; les modifications et secrets saisis sont oubliés.
            self.config = Config::load();
            self.close();
        }
        out
    }

    fn list(&mut self, ui: &mut Ui, rect: Rect, root: &Path) {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(10.0, 10.0))));
        // Dupliquer et supprimer : deux icônes sur la fiche survolée (la corbeille rougit et
        // attend un second clic pour supprimer).
        let mut duplicate = None;
        let mut delete = None;
        let hover_list = child.rect_contains_pointer(rect);
        egui::ScrollArea::vertical().id_salt("deploy-list").auto_shrink([false, false]).max_height(rect.height() - 60.0).show(&mut child, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
            for (i, d) in self.config.deployments.iter().enumerate() {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
                let confirming = self.confirm_delete && i == self.selected;
                let row_hover = hover_list && ui.rect_contains_pointer(r);
                let h = widgets::ease(ui.ctx(), resp.id, row_hover);
                let sel = i == self.selected;
                if sel {
                    ui.painter().rect_filled(r, 8.0, theme::mix(theme::FIELD, theme::ACCENT, 0.18));
                } else if h > 0.0 {
                    ui.painter().rect_filled(r, 8.0, theme::RAISE.gamma_multiply(h));
                }
                let used = self.config.uses(root, &d.id);
                let dot = if used { theme::SUCCESS } else { theme::FAINT };
                ui.painter().circle_filled(pos2(r.left() + 16.0, r.top() + 18.0), 3.5, dot);
                let name = if d.name.is_empty() { t("(sans nom)").to_string() } else { d.name.clone() };
                let addr = if d.ssh.host.is_empty() { t("hôte à renseigner").to_string() } else { d.address() };
                // Nom et adresse s'arrêtent avant les icônes (ou la pastille) : « … » au-delà.
                let icons_shown = row_hover || confirming;
                let pill_w = if used && !icons_shown { ui.painter().layout_no_wrap(t("ce projet").to_string(), FontId::proportional(10.5), theme::SUCCESS).size().x + 14.0 + 18.0 } else { 0.0 };
                let right: f32 = if icons_shown { 76.0 } else { 10.0 };
                let room = |extra: f32| (r.width() - 30.0 - right.max(extra)).max(20.0);
                for (text, font, color, y, room) in [(name, widgets::medium(13.5), theme::TEXT, 18.0, room(pill_w)), (addr, FontId::proportional(12.0), theme::MUTED, 36.0, room(0.0))] {
                    let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
                    job.wrap = egui::text::TextWrapping { max_width: room, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                    let g = ui.painter().layout_job(job);
                    ui.painter().galley(pos2(r.left() + 30.0, widgets::snap(ui.ctx(), r.top() + y - g.size().y / 2.0)), g, color);
                }
                let mut on_icon = false;
                if row_hover || confirming {
                    let trash = Rect::from_center_size(pos2(r.right() - 20.0, r.center().y), vec2(26.0, 26.0));
                    let copy = Rect::from_center_size(pos2(trash.center().x - 30.0, r.center().y), vec2(26.0, 26.0));
                    let cresp = widgets::icon_button(ui, copy, Id::unique(("deploy-dup", i)), Icon::Copy, 14.0, false).on_hover_text(t("Dupliquer"));
                    if cresp.clicked() {
                        duplicate = Some(i);
                    }
                    let tid = Id::unique(("deploy-del", i));
                    let tresp = if confirming {
                        let tr_ = ui.interact(trash, tid, Sense::click());
                        ui.painter().rect_filled(trash, 6.0, theme::DANGER.gamma_multiply(if tr_.hovered() { 0.35 } else { 0.22 }));
                        icons::paint(ui.painter(), Icon::Trash, Rect::from_center_size(trash.center(), vec2(14.0, 14.0)), theme::DANGER);
                        tr_.on_hover_text(t("Confirmer la suppression"))
                    } else {
                        widgets::icon_button(ui, trash, tid, Icon::Trash, 14.0, false).on_hover_text(t("Supprimer"))
                    };
                    if tresp.clicked() {
                        delete = Some(i);
                    }
                    on_icon = cresp.hovered() || tresp.hovered();
                } else if used {
                    pill(ui.painter(), pos2(r.right() - 10.0, r.top() + 18.0), &t("ce projet"), theme::SUCCESS);
                }
                if resp.clicked() && !on_icon {
                    self.selected = i;
                    self.confirm_delete = false;
                }
            }
            if self.config.deployments.is_empty() {
                ui.add_space(16.0);
                ui.label(egui::RichText::new(t("Aucun déploiement. Créez-en un, ou importez ceux d'IntelliJ.")).color(theme::MUTED).size(12.5));
            }
        });
        if let Some(i) = delete {
            if self.confirm_delete && self.selected == i {
                let id = self.config.deployments[i].id.clone();
                self.config.remove(&id);
                self.selected = self.selected.min(self.config.deployments.len().saturating_sub(1));
                self.browse = None;
                self.confirm_delete = false;
                self.dirty = true;
            } else {
                self.selected = i;
                self.confirm_delete = true;
            }
        }
        if let Some(i) = duplicate {
            self.duplicate(i, root);
        }
        let add = Rect::from_min_size(pos2(rect.left() + 10.0, rect.bottom() - 44.0), vec2(rect.width() - 20.0, 32.0));
        if button(ui, add, "deploy-new", &t("Nouveau déploiement"), Some(Icon::Plus), false).clicked() {
            let mut d = Deployment::new(&t("Nouveau déploiement"));
            d.mappings.push(Mapping { local: root.to_path_buf(), remote: String::new() });
            let id = d.id.clone();
            self.config.deployments.push(d);
            self.config.set_used(root, &id, true);
            self.selected = self.config.deployments.len() - 1;
            self.dirty = true;
        }
    }

    /// Copie la fiche `i` (telle qu'à l'écran : la fiche suit chaque frappe) sous un nouvel
    /// identifiant, juste après l'originale ; le secret saisi (pas encore scellé) la suit, le
    /// scellé est copié avec elle.
    fn duplicate(&mut self, i: usize, root: &Path) {
        let Some(d) = self.config.deployments.get(i).cloned() else { return };
        let mut copy = d.clone();
        copy.id = Deployment::new("").id;
        copy.name = tr!("{} (copie)", if d.name.is_empty() { t("(sans nom)").to_string() } else { d.name.clone() });
        copy.origin.clear();
        if let Some(plain) = self.secrets.get(&d.id).cloned() {
            self.secrets.insert(copy.id.clone(), plain);
        }
        if self.config.uses(root, &d.id) {
            self.config.set_used(root, &copy.id, true);
        }
        self.selected = i + 1;
        self.config.deployments.insert(self.selected, copy);
        self.browse = None;
        self.confirm_delete = false;
        self.dirty = true;
    }

    fn form(&mut self, ui: &mut Ui, rect: Rect, root: &Path) -> Option<Request> {
        let mut req = None;
        let mut req_browse: Option<Request> = None;
        let Some(d) = self.config.deployments.get(self.selected).cloned() else {
            ui.painter().text(rect.center(), Align2::CENTER_CENTER, t("Choisissez ou créez un déploiement"), FontId::proportional(13.0), theme::FAINT);
            return None;
        };
        let mut d2 = d.clone();
        let mut used = self.config.uses(root, &d.id);
        let used_before = used;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(24.0, 16.0))));
        let over_browser = self.browse.is_some() && self.browse_rect.zip(ui.ctx().pointer_hover_pos()).is_some_and(|(r, p)| r.contains(p));
        let wheel = egui::containers::scroll_area::ScrollSource { mouse_wheel: !over_browser, ..egui::containers::scroll_area::ScrollSource::ALL };
        let browse_max = rect.height() * 0.7;
        egui::ScrollArea::vertical().id_salt(("deploy-form", d.id.clone())).scroll_source(wheel).auto_shrink([false, false]).show(&mut child, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            let w = ui.available_width();
            label(ui, &t("Nom"));
            field(ui, &mut d2.name, "", w);
            ui.add_space(10.0);
            section(ui, &t("Connexion SSH"));
            // Préremplissage depuis ~/.ssh/config et IntelliJ.
            let hosts = self.hosts.get_or_insert_with(crate::deploy::system_hosts).clone();
            if !hosts.is_empty() {
                egui::ComboBox::from_id_salt(("deploy-hosts", d.id.clone()))
                    .icon(widgets::combo_chevron)
                    .width(w.min(420.0))
                    .selected_text(egui::RichText::new(t("Reprendre une connexion du système…")).color(theme::MUTED))
                    .show_ui(ui, |ui| {
                        for h in &hosts {
                            let addr = format!("{}  ·  {}@{}{}", h.alias, h.ssh.user, h.ssh.host, if h.ssh.port == 22 { String::new() } else { format!(":{}", h.ssh.port) });
                            if ui.selectable_label(false, addr).clicked() {
                                d2.ssh = h.ssh.clone();
                                if d2.name.is_empty() || d2.name == t("Nouveau déploiement") {
                                    d2.name = h.alias.trim_end_matches(" (IntelliJ)").to_string();
                                }
                            }
                        }
                    });
            }
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    label(ui, &t("Hôte"));
                    field(ui, &mut d2.ssh.host, "serveur.exemple.fr", (w - 260.0).max(180.0));
                });
                ui.vertical(|ui| {
                    label(ui, &t("Port"));
                    let mut port = d2.ssh.port.to_string();
                    field(ui, &mut port, "22", 70.0);
                    d2.ssh.port = port.trim().parse().unwrap_or(d2.ssh.port);
                });
                ui.vertical(|ui| {
                    label(ui, &t("Utilisateur"));
                    field(ui, &mut d2.ssh.user, "www-data", 160.0);
                });
            });
            label(ui, &t("Authentification"));
            let kind = match d2.ssh.auth {
                SshAuth::Agent => 0,
                SshAuth::Key { .. } => 1,
                SshAuth::Password { .. } => 2,
            };
            let mut new_kind = kind;
            segmented(ui, &[&t("Agent SSH"), &t("Clé privée"), &t("Mot de passe")], &mut new_kind);
            if new_kind != kind {
                d2.ssh.auth = match new_kind {
                    0 => SshAuth::Agent,
                    1 => SshAuth::Key { path: dirs_ssh_key(), passphrase: None },
                    _ => SshAuth::Password { password: None },
                };
                self.secrets.remove(&d.id);
            }
            match &mut d2.ssh.auth {
                SshAuth::Agent => {
                    ui.label(egui::RichText::new(t("Les clés chargées dans l'agent SSH (ssh-add) sont essayées.")).color(theme::FAINT).size(12.0));
                }
                SshAuth::Key { path, passphrase } => {
                    label(ui, &t("Fichier de la clé"));
                    field(ui, path, "~/.ssh/id_ed25519", w);
                    label(ui, &t("Phrase de passe (si la clé en a une)"));
                    let had = passphrase.as_ref().is_some_and(|p| !p.is_empty());
                    secret(ui, self.secrets.entry(d.id.clone()).or_default(), if had { t("inchangée") } else { t("aucune") }, w);
                }
                SshAuth::Password { password } => {
                    label(ui, &t("Mot de passe"));
                    let had = password.as_ref().is_some_and(|p| !p.is_empty());
                    secret(ui, self.secrets.entry(d.id.clone()).or_default(), if had { t("inchangé (enregistré, chiffré)") } else { t("à saisir") }, w);
                }
            }
            if self.secrets.get(&d.id).is_some_and(String::is_empty) {
                self.secrets.remove(&d.id);
            } else if self.secrets.contains_key(&d.id) {
                self.dirty = true;
            }
            ui.add_space(10.0);
            section(ui, &t("Correspondances"));
            ui.label(egui::RichText::new(t("Un fichier ou un dossier local, et son chemin sur le serveur. Le plus précis l'emporte.")).color(theme::FAINT).size(12.0));
            let mut remove = None;
            // (correspondance, dossier, change la racine)
            let mut browse_at: Option<(usize, String, bool)> = None;
            let mut browse_close = false;
            for (i, m) in d2.mappings.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    let half = (w - 140.0) / 2.0;
                    let mut local = m.local.to_string_lossy().into_owned();
                    field(ui, &mut local, &root.to_string_lossy(), half);
                    // Tel que tapé, « / » et espace de fin compris : nettoyé à l'enregistrement.
                    m.local = PathBuf::from(local);
                    let dots = |ui: &mut Ui, open: bool| ui.add(egui::Button::new(egui::RichText::new("…").color(theme::TEXT)).min_size(vec2(28.0, 24.0)).corner_radius(6.0).selected(open));
                    // « … » : choisir un dossier local, depuis le chemin saisi.
                    if dots(ui, false).on_hover_text(t("Choisir un dossier local")).clicked() {
                        self.picking = Some((d.id.clone(), i));
                        ui.ctx().request_repaint();
                        req_browse = Some(Request::PickFolder(local_start(&m.local, root)));
                    }
                    ui.label(egui::RichText::new("→").color(theme::MUTED).size(14.0));
                    let incomplete = m.remote.trim().is_empty();
                    let resp = field(ui, &mut m.remote, "/var/www/site", half);
                    if incomplete {
                        ui.painter().rect_stroke(resp.rect.expand(1.0), 6.0, Stroke::new(1.0, theme::WARNING.gamma_multiply(0.7)), egui::StrokeKind::Outside);
                    }
                    // « … » : parcourir le serveur, depuis le chemin saisi ou le dossier de connexion.
                    let open_here = self.browse.as_ref().is_some_and(|b| b.id == d.id && b.mapping == i);
                    if dots(ui, open_here).on_hover_text(t("Parcourir le serveur")).clicked() {
                        if open_here {
                            browse_close = true;
                        } else {
                            browse_at = Some((i, m.remote.trim().to_string(), true));
                        }
                    }
                    let (xr, xresp) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                    widgets::close_cross(ui.painter(), xr.center(), 4.0, if xresp.hovered() { theme::DANGER } else { theme::FAINT });
                    if xresp.clicked() {
                        remove = Some(i);
                    }
                });
                if !m.local.as_os_str().is_empty() && !clean_local(&m.local).exists() {
                    ui.label(egui::RichText::new(tr!("introuvable en local : {}", m.local.display())).color(theme::WARNING).size(11.5));
                }
                if let Some(b) = self.browse.as_mut().filter(|b| b.id == d.id && b.mapping == i) {
                    let (action, r) = browser(ui, b, w, browse_max);
                    self.browse_rect = Some(r);
                    match action {
                        Some(BrowseAction::Go(dir)) => browse_at = Some((i, dir, true)),
                        Some(BrowseAction::Expand(dir)) => browse_at = Some((i, dir, false)),
                        Some(BrowseAction::Choose(dir)) => {
                            m.remote = dir;
                            browse_close = true;
                        }
                        Some(BrowseAction::Close) => browse_close = true,
                        None => {}
                    }
                }
            }
            if let Some(b) = self.browse.as_mut().filter(|b| b.id == d.id && b.retry_home) {
                b.retry_home = false;
                browse_at = Some((b.mapping, String::new(), true));
            }
            if browse_close || remove.is_some() {
                self.browse = None;
                self.browse_rect = None;
            }
            if let Some((i, dir, rooting)) = browse_at {
                match self.with_secrets(&d2) {
                    Ok(conn) => {
                        let b = self.browse.get_or_insert_with(|| Browse::new(&d.id, i));
                        if b.id != d.id || b.mapping != i {
                            *b = Browse::new(&d.id, i);
                        }
                        b.pending = Some(dir.clone());
                        b.rooting = rooting;
                        if !dir.is_empty() {
                            b.error = None;
                        }
                        req_browse = Some(Request::Browse(conn, dir));
                    }
                    Err(e) => self.message = Some((e, true)),
                }
            }
            if let Some(i) = remove {
                d2.mappings.remove(i);
            }
            if ui.add(egui::Button::new(egui::RichText::new(format!("+  {}", t("Ajouter une correspondance"))).color(theme::ACCENT_TEXT)).frame(false)).clicked() {
                d2.mappings.push(Mapping { local: root.to_path_buf(), remote: String::new() });
            }
            ui.add_space(10.0);
            section(ui, &t("Projet"));
            let pname = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            crate::widgets::checkbox(ui, &mut used, tr!("Utilisé par le projet {}", pname));
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(egui::RichText::new(t("Tester la connexion")).color(theme::TEXT)).min_size(vec2(150.0, 28.0)).corner_radius(6.0)).clicked() {
                    req = Some(());
                }
            });
            let status = match self.tests.get(&d.id) {
                Some(None) => Some(ui.label(egui::RichText::new(t("Connexion en cours…")).color(theme::MUTED).size(12.5))),
                Some(Some(Ok(m))) => Some(ui.label(egui::RichText::new(format!("✓ {m}")).color(theme::SUCCESS).size(12.5))),
                Some(Some(Err(e))) => Some(ui.label(egui::RichText::new(format!("✕ {e}")).color(theme::DANGER).size(12.5))),
                None => None,
            };
            // Le statut du test, sous les boutons, est souvent hors de vue : on l'y amène.
            if self.reveal_test
                && let Some(r) = status
            {
                ui.add_space(8.0);
                r.scroll_to_me(Some(egui::Align::Max));
                if matches!(self.tests.get(&d.id), Some(Some(_))) {
                    self.reveal_test = false;
                }
            }
        });
        if d2 != d {
            self.config.deployments[self.selected] = d2.clone();
            self.dirty = true;
        }
        if used != used_before {
            self.config.set_used(root, &d.id, used);
            self.dirty = true;
        }
        if req.is_some() {
            // Les secrets saisis servent au test sans attendre l'enregistrement.
            let test = match self.with_secrets(&d2) {
                Ok(t) => t,
                Err(e) => {
                    self.message = Some((e, true));
                    return None;
                }
            };
            self.tests.insert(d.id.clone(), None);
            self.reveal_test = true;
            return Some(Request::Test(test));
        }
        req_browse
    }
}

enum BrowseAction {
    /// Prendre ce dossier comme racine de l'arbre.
    Go(String),
    /// Lire les sous-dossiers de ce nœud (il s'ouvre à la réponse).
    Expand(String),
    /// Prendre ce dossier comme chemin distant.
    Choose(String),
    Close,
}

/// Le chemin local tel qu'enregistré : `~` développé, sans espace autour ni « / » de fin.
fn clean_local(p: &Path) -> PathBuf {
    let text = p.to_string_lossy();
    if text.trim().is_empty() {
        return PathBuf::new();
    }
    crate::folderpick::expand(text.trim()).components().collect()
}

/// D'où part le choix d'un dossier local : le chemin saisi, sinon son premier parent qui
/// existe, sinon le projet.
fn local_start(typed: &Path, root: &Path) -> PathBuf {
    clean_local(typed).ancestors().find(|a| a.is_absolute() && a.is_dir()).unwrap_or(root).to_path_buf()
}

/// Le dossier parent d'un chemin distant absolu (« / » reste « / »).
fn remote_parent(dir: &str) -> String {
    let d = dir.trim_end_matches('/');
    match d.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => d[..i].to_string(),
    }
}

fn remote_join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// Le parcours des dossiers distants, sous la correspondance : un arbre (+ / − ouvre un
/// dossier, ses sous-dossiers indentés dessous ; un clic sur le nom le choisit), le dossier
/// parent de la racine, et « Choisir ce dossier ». Haut au plus de `max_h`. Rend aussi sa place.
fn browser(ui: &mut Ui, b: &mut Browse, w: f32, max_h: f32) -> (Option<BrowseAction>, Rect) {
    let mut action = None;
    let frame = egui::Frame::new().fill(theme::FIELD).stroke(Stroke::new(1.0, theme::BORDER)).corner_radius(8.0).inner_margin(Margin::same(8)).show(ui, |ui| {
        ui.set_width(w - 18.0);
        ui.horizontal(|ui| {
            let up = ui.add_enabled(!b.dir.is_empty() && b.dir != "/" && b.pending.is_none(), egui::Button::new("↑").min_size(vec2(26.0, 22.0)).corner_radius(5.0));
            if up.on_hover_text(t("Dossier parent")).clicked() {
                action = Some(BrowseAction::Go(remote_parent(&b.dir)));
            }
            let shown = if b.dir.is_empty() { t("Connexion…").to_string() } else { b.selected.clone() };
            ui.label(egui::RichText::new(shown).monospace().color(theme::TEXT));
        });
        if let Some(e) = &b.error {
            ui.label(egui::RichText::new(format!("✕ {e}")).color(theme::DANGER).size(12.0));
        }
        if b.pending.is_some() && b.dir.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(egui::RichText::new(t("Connexion au serveur…")).color(theme::MUTED).size(12.5));
            });
        } else if !b.dir.is_empty() {
            // L'en-tête et les boutons prennent environ 80 points. Au moins 10 lignes, même
            // quand l'arbre s'ouvre en bas de la fiche (la place restante y est petite : la
            // fiche défile pour le montrer).
            const MIN_H: f32 = 10.0 * 24.0;
            let tree_h = (max_h - 80.0).max(MIN_H);
            egui::ScrollArea::vertical().id_salt(("deploy-browse", b.id.as_str(), b.mapping)).max_height(tree_h).min_scrolled_height(MIN_H).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let root = b.dir.clone();
                tree_row(ui, b, &root, &root, 0, w - 40.0, &mut action);
            });
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let choose = ui.add_enabled(!b.selected.is_empty() && b.pending.is_none(), egui::Button::new(egui::RichText::new(t("Choisir ce dossier")).color(theme::ACCENT_TEXT)).min_size(vec2(140.0, 26.0)).corner_radius(6.0));
            if choose.clicked() {
                action = Some(BrowseAction::Choose(b.selected.clone()));
            }
            if ui.add(egui::Button::new(t("Annuler")).min_size(vec2(80.0, 26.0)).corner_radius(6.0)).clicked() {
                action = Some(BrowseAction::Close);
            }
        });
    });
    let r = frame.response.rect;
    // À l'ouverture : le parcours entier dans la vue, une fois l'arbre chargé.
    if b.reveal {
        ui.scroll_to_rect(r, None);
        if !b.dir.is_empty() && b.pending.is_none() {
            b.reveal = false;
        }
    }
    (action, r)
}

/// Une ligne de l'arbre (+ / −, dossier, nom), puis ses sous-dossiers s'il est ouvert.
fn tree_row(ui: &mut Ui, b: &mut Browse, path: &str, name: &str, depth: usize, w: f32, action: &mut Option<BrowseAction>) {
    const ROW: f32 = 24.0;
    let (r, resp) = ui.allocate_exact_size(vec2(w, ROW), Sense::click());
    let open = b.expanded.contains(path);
    let kids = b.children.get(path).cloned();
    let loading = b.pending.as_deref() == Some(path);
    let leaf = kids.as_ref().is_some_and(|k| k.is_empty());
    let sel = b.selected == path;
    let p = ui.painter();
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
    if sel {
        p.rect_filled(r, 5.0, theme::mix(theme::FIELD, theme::ACCENT, 0.22));
    } else if h > 0.0 {
        p.rect_filled(r, 5.0, theme::RAISE_2.gamma_multiply(0.7 * h));
    }
    let x = r.min.x + 4.0 + depth as f32 * 18.0;
    let cy = r.center().y;
    // La case + / − (absente pour un dossier sans sous-dossier).
    let bx = Rect::from_center_size(pos2(x + 6.0, cy), vec2(11.0, 11.0));
    let box_hit = Rect::from_center_size(bx.center(), vec2(20.0, ROW));
    if !leaf {
        let c = if ui.rect_contains_pointer(box_hit) { theme::TEXT } else { theme::MUTED };
        p.rect_stroke(bx, 2.0, Stroke::new(1.0, c), egui::StrokeKind::Inside);
        p.hline(bx.min.x + 2.5..=bx.max.x - 2.5, cy, Stroke::new(1.2, c));
        if !open {
            p.vline(bx.center().x, bx.min.y + 2.5..=bx.max.y - 2.5, Stroke::new(1.2, c));
        }
    }
    icons::paint(p, Icon::Folder, Rect::from_min_size(pos2(x + 18.0, cy - 7.0), vec2(14.0, 14.0)), if name.starts_with('.') { theme::DECOR } else { theme::ACCENT_TEXT });
    let color = if name.starts_with('.') { theme::MUTED } else { theme::TEXT };
    let g = p.layout_no_wrap(name.to_string(), FontId::proportional(13.0), color);
    let gw = g.size().x;
    p.galley(pos2(x + 38.0, cy - g.size().y / 2.0), g, color);
    if loading {
        let s = Rect::from_center_size(pos2(x + 38.0 + gw + 14.0, cy), vec2(12.0, 12.0));
        ui.put(s, egui::Spinner::new().size(12.0));
    }
    let on_box = resp.interact_pointer_pos().is_some_and(|q| box_hit.contains(q));
    if (resp.clicked() && on_box && !leaf) || resp.double_clicked() {
        if open {
            b.expanded.remove(path);
        } else if kids.is_some() {
            b.expanded.insert(path.to_string());
            b.reveal_node = Some(path.to_string());
        } else if b.pending.is_none() {
            *action = Some(BrowseAction::Expand(path.to_string()));
        }
    } else if resp.clicked() {
        b.selected = path.to_string();
    }
    if !open {
        return;
    }
    let Some(kids) = kids else { return };
    let top = r;
    let mut last = r;
    for k in &kids {
        let child = remote_join(path, k);
        tree_row(ui, b, &child, k, depth + 1, w, action);
        last = ui.min_rect().intersect(Rect::from_min_max(pos2(r.min.x, top.min.y), pos2(r.max.x, f32::INFINITY)));
    }
    // Un nœud qu'on vient d'ouvrir : lui et ses sous-dossiers dans la vue (le nœud en haut si
    // tout ne tient pas).
    if b.reveal_node.as_deref() == Some(path) {
        b.reveal_node = None;
        let all = top.union(last);
        let view = ui.clip_rect();
        if all.height() > view.height() {
            ui.scroll_to_rect(top, Some(egui::Align::Min));
        } else {
            ui.scroll_to_rect(all, None);
        }
    }
}

/// La première clé privée de ~/.ssh, pour préremplir.
fn dirs_ssh_key() -> String {
    for k in ["id_ed25519", "id_ecdsa", "id_rsa"] {
        if crate::platform::home().is_some_and(|h| h.join(".ssh").join(k).is_file()) {
            return format!("~/.ssh/{k}");
        }
    }
    "~/.ssh/id_ed25519".into()
}

fn label(ui: &mut Ui, text: &str) {
    ui.label(egui::RichText::new(text).color(theme::MUTED).size(12.0));
}

fn section(ui: &mut Ui, text: &str) {
    ui.add_space(2.0);
    ui.label(egui::RichText::new(text.to_uppercase()).color(theme::ACCENT_TEXT).size(11.0).strong());
    let r = ui.available_rect_before_wrap();
    ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, theme::BORDER));
    ui.add_space(4.0);
}

fn field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> egui::Response {
    ui.add(egui::TextEdit::singleline(text).hint_text(egui::RichText::new(hint).color(theme::FAINT)).desired_width(width).margin(vec2(8.0, 6.0)).font(FontId::proportional(13.5)))
}

fn secret(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> egui::Response {
    ui.add(egui::TextEdit::singleline(text).password(true).hint_text(egui::RichText::new(hint).color(theme::FAINT)).desired_width(width).margin(vec2(8.0, 6.0)))
}

fn segmented(ui: &mut Ui, labels: &[&str], value: &mut usize) {
    let w = 130.0;
    let (r, _) = ui.allocate_exact_size(vec2(w * labels.len() as f32, 30.0), Sense::hover());
    ui.painter().rect_filled(r, 7.0, theme::FIELD);
    ui.painter().rect_stroke(r, 7.0, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
    for (i, l) in labels.iter().enumerate() {
        let cell = Rect::from_min_size(pos2(r.left() + i as f32 * w, r.top()), vec2(w, 30.0)).shrink(3.0);
        let resp = ui.interact(cell, ui.scope_id().with(("seg", i)), Sense::click());
        let on = *value == i;
        if on {
            ui.painter().rect_filled(cell, 5.0, theme::mix(theme::RAISE_2, theme::ACCENT, 0.25));
        } else if resp.hovered() {
            ui.painter().rect_filled(cell, 5.0, theme::RAISE);
        }
        ui.painter().text(cell.center(), Align2::CENTER_CENTER, *l, FontId::proportional(12.5), if on { theme::TEXT } else { theme::MUTED });
        if resp.clicked() {
            *value = i;
        }
    }
}

fn pill(p: &egui::Painter, right_center: Pos2, text: &str, color: Color32) {
    let g = p.layout_no_wrap(text.to_string(), FontId::proportional(10.5), color);
    let r = Rect::from_min_size(pos2(right_center.x - g.size().x - 14.0, right_center.y - 9.0), vec2(g.size().x + 14.0, 18.0));
    p.rect_filled(r, 9.0, widgets::alpha(color, 0.14));
    p.galley(pos2(r.left() + 7.0, r.center().y - g.size().y / 2.0), g, color);
}

fn button(ui: &mut Ui, r: Rect, id: &str, text: &str, icon: Option<Icon>, primary: bool) -> egui::Response {
    let resp = ui.interact(r, Id::unique(id), Sense::click());
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
    let fill = if primary { theme::mix(theme::ACCENT_FILL, theme::ACCENT, 0.4 * h) } else { theme::mix(theme::RAISE, theme::RAISE_2, h) };
    ui.painter().rect_filled(r, 7.0, fill);
    if !primary {
        ui.painter().rect_stroke(r, 7.0, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
    }
    let g = ui.painter().layout_no_wrap(text.to_string(), widgets::medium(13.0), theme::TEXT);
    let iw = if icon.is_some() { 20.0 } else { 0.0 };
    let x = r.center().x - (g.size().x + iw) / 2.0;
    if let Some(i) = icon {
        icons::paint(ui.painter(), i, Rect::from_center_size(pos2(x + 7.0, r.center().y), vec2(14.0, 14.0)), theme::TEXT);
    }
    ui.painter().galley(pos2(x + iw, r.center().y - g.size().y / 2.0), g, theme::TEXT);
    let _ = Margin::ZERO;
    resp
}

#[cfg(test)]
mod browse_tests {
    use super::*;

    /// La fiche dessinée pour de vrai : le « / » et l'espace tapés à la fin du dossier local
    /// restent, et le bouton « … » à sa droite ouvre le dialogue de dossier de Tenet.
    #[test]
    fn local_folder_typed_and_chosen() {
        let dir = std::env::temp_dir().join(format!("tenet-deploy-local-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("site/.caché")).unwrap();
        let start = dir.to_string_lossy().into_owned();
        let mut d = Deployment::new("essai");
        d.mappings.push(Mapping { local: dir.clone(), remote: "/srv".into() });
        let config = Config { deployments: vec![d], ..Default::default() };
        let mut win = DeployWindow { open: true, config, hosts: Some(Vec::new()), ..Default::default() };
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, None, None);
        let mut time = 0.0;
        // Une image ; rend les textes dessinés et leur place.
        let mut frame = |win: &mut DeployWindow, events: Vec<egui::Event>| -> Vec<(String, Rect)> {
            time += 0.4;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 900.0))), time: Some(time), max_texture_side: Some(16384), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                for r in win.show(ui.ctx(), &dir) {
                    let Request::PickFolder(start) = r else { panic!("rien à demander au serveur") };
                    win.pick_from(FolderPick::to_choose(&start, &[], Vec::new()));
                }
            });
            out.textures_delta.clear();
            fn texts(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
                match s {
                    egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                    egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                    _ => {}
                }
            }
            let mut v = Vec::new();
            out.shapes.iter().for_each(|s| texts(&s.shape, &mut v));
            v
        };
        let click = |p: Pos2, pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let mut press = |win: &mut DeployWindow, p: Pos2| {
            for e in [vec![egui::Event::PointerMoved(p)], vec![click(p, true)], vec![click(p, false)], vec![], vec![]] {
                frame(win, e);
            }
            frame(win, Vec::new())
        };
        let local = |win: &DeployWindow| win.config.deployments[0].mappings[0].local.to_string_lossy().into_owned();
        let place = |v: &[(String, Rect)], s: &str| v.iter().find(|(t, _)| t == s).unwrap_or_else(|| panic!("« {s} » absent")).1;

        press(&mut win, pos2(5.0, 5.0));
        let shown = press(&mut win, pos2(5.0, 5.0));
        let field = place(&shown, &start);
        press(&mut win, field.center());
        let key = egui::Event::Key { key: egui::Key::End, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        let type_text = |s: &str| egui::Event::Text(s.to_string());
        frame(&mut win, vec![key]);
        frame(&mut win, vec![type_text("/")]);
        assert_eq!(local(&win), format!("{start}/"), "le « / » est refusé");
        frame(&mut win, vec![type_text("a")]);
        frame(&mut win, vec![type_text(" ")]);
        frame(&mut win, vec![type_text("b")]);
        assert_eq!(local(&win), format!("{start}/a b"));
        assert!(win.dirty);

        // Le premier « … » : sous le premier parent qui existe, le dossier `site`.
        let mut press = |win: &mut DeployWindow, p: Pos2| {
            for e in [vec![egui::Event::PointerMoved(p)], vec![click(p, true)], vec![click(p, false)], vec![], vec![]] {
                frame(win, e);
            }
            frame(win, Vec::new())
        };
        let shown = press(&mut win, pos2(5.0, 5.0));
        let dots: Vec<Rect> = shown.iter().filter(|(t, _)| t == "…").map(|t| t.1).collect();
        assert_eq!(dots.len(), 2, "un « … » par côté");
        // Échap ferme le dialogue seul.
        press(&mut win, dots[0].center());
        assert!(win.pick.is_some());
        let esc = egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
        frame(&mut win, vec![esc]);
        assert!(win.pick.is_none() && win.open);
        assert_eq!(local(&win), format!("{start}/a b"));
        let mut press = |win: &mut DeployWindow, p: Pos2| {
            for e in [vec![egui::Event::PointerMoved(p)], vec![click(p, true)], vec![click(p, false)], vec![], vec![]] {
                frame(win, e);
            }
            frame(win, Vec::new())
        };
        let shown = press(&mut win, dots[0].center());
        let shown = press(&mut win, place(&shown, "site").center());
        press(&mut win, place(&shown, &t("Choisir ce dossier")).center());
        assert_eq!(local(&win), format!("{start}/site"));
        assert!(win.pick.is_none() && win.open);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_paths_cleaned() {
        assert_eq!(clean_local(Path::new(" /srv/a b/ ")).as_os_str(), "/srv/a b");
        assert_eq!(clean_local(Path::new("/")).as_os_str(), "/");
        assert_eq!(clean_local(Path::new("")).as_os_str(), "");
        assert_eq!(local_start(Path::new("/n'existe/pas"), Path::new("/p")), Path::new("/"));
        assert_eq!(local_start(Path::new(""), Path::new("/p")), Path::new("/p"));
    }

    #[test]
    fn remote_parents_and_joins() {
        assert_eq!(super::remote_parent("/var/www/site"), "/var/www");
        assert_eq!(super::remote_parent("/var/"), "/");
        assert_eq!(super::remote_parent("/"), "/");
        assert_eq!(super::remote_join("/", "home"), "/home");
        assert_eq!(super::remote_join("/home/u/", "www"), "/home/u/www");
    }
}
