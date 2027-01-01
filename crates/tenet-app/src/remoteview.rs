//! La vue « Serveur distant » : l'explorateur des fichiers d'un déploiement (panneau de gauche),
//! le menu de l'icône du pied de page (choisir un déploiement, s'y connecter), et l'édition
//! directe : un fichier ouvert est téléchargé dans le cache, édité, et renvoyé à
//! l'enregistrement (voir remote.rs).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use egui::{Align, Key, Layout, Modifiers, Rect, RichText, Sense, Ui, pos2, vec2};
use tenet_db::config::SshAuth;

use crate::deploy::{Config, Deployment};
use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::remote::{self, Entry, Event, Op, PutOutcome, Stat};
use crate::{theme, widgets};

/// L'état de connexion d'un déploiement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Connecting,
    /// Connecté ; le dossier de départ (absolu).
    Connected(String),
    Failed(String),
}

/// Un fichier du cache ouvert dans l'éditeur, et d'où il vient.
#[derive(Clone, Debug)]
pub struct Link {
    pub id: String,
    pub remote: String,
    /// La version distante téléchargée (ou la dernière envoyée) : la référence des conflits.
    pub stat: Stat,
    /// `hôte:chemin`, pour l'infobulle de l'onglet.
    pub label: String,
}

/// Ce que l'application doit faire.
pub enum Action {
    Open(PathBuf),
    Diff { title: String, path: PathBuf, left_label: String, left: String, right_label: String, right: String },
    Message(String, bool),
    Manage,
    /// Déconnecté par le bouton de l'en-tête : retour à l'explorateur local.
    Local,
}

/// Pourquoi un texte distant a été lu.
enum Fetch {
    /// Comparer avec le fichier local correspondant.
    Local(PathBuf),
    /// Conflit : comparer la version du serveur avec celle de l'éditeur (le cache).
    Conflict(PathBuf),
}

struct Conflict {
    id: String,
    remote: String,
    local: PathBuf,
    now: Option<Stat>,
}

#[derive(Default)]
pub struct Remote {
    worker: Option<remote::Worker>,
    pub status: HashMap<String, Status>,
    /// Le déploiement affiché dans le panneau.
    pub current: Option<String>,
    /// Dossiers lus (chemin absolu → entrées), du déploiement affiché.
    dirs: HashMap<String, Vec<Entry>>,
    expanded: HashSet<String>,
    loading: HashSet<String>,
    errors: HashMap<String, String>,
    selected: Option<(String, bool)>,
    /// Le panneau a la main (clic dedans) : F2 et Suppr sont pour lui.
    focus: bool,
    rename: Option<(String, String)>,
    /// (dossier, dossier ?, nom saisi).
    create: Option<(String, bool, String)>,
    delete: Option<(String, bool)>,
    /// Mot de passe demandé : (déploiement, saisie, erreur).
    password: Option<(String, String, String)>,
    conflict: Option<Conflict>,
    fetches: HashMap<(String, String), Fetch>,
    /// Les fichiers du cache ouverts, par chemin local.
    pub links: HashMap<PathBuf, Link>,
    upload: Option<(String, crate::platform::DialogSlot)>,
}

impl Remote {
    fn worker(&mut self, ctx: &egui::Context) -> &mut remote::Worker {
        self.worker.get_or_insert_with(|| remote::Worker::new(ctx))
    }

    pub fn any_connected(&self) -> bool {
        self.status.values().any(|s| matches!(s, Status::Connected(_)))
    }

    fn deploy<'a>(deploys: &'a Config, id: &str) -> Option<&'a Deployment> {
        deploys.deployments.iter().find(|d| d.id == id)
    }

    /// Se connecte (un mot de passe manquant est d'abord demandé) et affiche le déploiement.
    pub fn connect(&mut self, ctx: &egui::Context, d: &Deployment) {
        if self.current.as_deref() != Some(&d.id) {
            self.current = Some(d.id.clone());
            self.dirs.clear();
            self.expanded.clear();
            self.errors.clear();
            self.selected = None;
        }
        if matches!(&d.ssh.auth, SshAuth::Password { password } if password.as_ref().is_none_or(|p| p.is_empty())) {
            self.password = Some((d.id.clone(), String::new(), String::new()));
            return;
        }
        self.status.insert(d.id.clone(), Status::Connecting);
        self.worker(ctx).start(d, Op::Connect);
    }

    /// Se déconnecte ; si c'est le serveur affiché, le panneau revient à la liste des déploiements.
    pub fn disconnect(&mut self, ctx: &egui::Context, d: &Deployment) {
        self.status.remove(&d.id);
        if self.current.as_deref() == Some(&d.id) {
            self.current = None;
            self.dirs.clear();
            self.expanded.clear();
            self.errors.clear();
            self.loading.clear();
            self.selected = None;
            self.rename = None;
            self.create = None;
            self.delete = None;
        }
        if self.password.as_ref().is_some_and(|(id, ..)| *id == d.id) {
            self.password = None;
        }
        self.worker(ctx).start(d, Op::Disconnect);
    }

    fn list(&mut self, ctx: &egui::Context, d: &Deployment, dir: &str) {
        if self.loading.insert(dir.to_string()) {
            self.worker(ctx).start(d, Op::List(dir.to_string()));
        }
    }

    /// Ouvre un fichier distant : téléchargé dans le cache, puis ouvert dans l'éditeur.
    pub fn open(&mut self, ctx: &egui::Context, d: &Deployment, path: &str) {
        let cache = remote::cache_path(&remote::cache_root(), &d.name, path);
        self.worker(ctx).start(d, Op::Open { remote: path.to_string(), cache });
    }

    /// L'éditeur vient d'enregistrer `path` : s'il vient d'un serveur, il y repart. Vrai si
    /// c'est un fichier distant.
    pub fn saved(&mut self, ctx: &egui::Context, deploys: &Config, path: &Path) -> bool {
        let Some(link) = self.links.get(path).cloned() else { return false };
        let Some(d) = Self::deploy(deploys, &link.id).cloned() else { return true };
        self.worker(ctx).start(&d, Op::Put { remote: link.remote, local: path.to_path_buf(), expected: Some(link.stat), force: false });
        true
    }

    /// `hôte:chemin` d'un fichier du cache ouvert.
    pub fn label_of(&self, path: &Path) -> Option<&str> {
        self.links.get(path).map(|l| l.label.as_str())
    }

    /// Les événements du fil réseau.
    pub fn poll(&mut self, ctx: &egui::Context, deploys: &Config) -> Vec<Action> {
        let mut out = Vec::new();
        let picked = self.upload.as_ref().and_then(|(dir, slot)| {
            let r = slot.lock().unwrap().take();
            r.map(|r| (dir.clone(), r))
        });
        if let Some((dir, result)) = picked {
            self.upload = None;
            if let (Some(local), Some(d)) = (result, self.current.as_deref().and_then(|id| Self::deploy(deploys, id)).cloned()) {
                self.upload_file(ctx, &d, &local, &dir);
            }
        }
        let events = match self.worker.as_mut() {
            Some(w) => w.poll(),
            None => return out,
        };
        for e in events {
            match e {
                // Arrêté pendant la connexion : la connexion arrivée après coup est refermée.
                Event::Connected { id, .. } if self.status.get(&id) != Some(&Status::Connecting) => {
                    if let Some(d) = Self::deploy(deploys, &id).cloned() {
                        self.worker(ctx).start(&d, Op::Disconnect);
                    }
                }
                Event::Connected { id, result } => match result {
                    Ok(root) => {
                        self.status.insert(id.clone(), Status::Connected(root.clone()));
                        if self.current.as_deref() == Some(&id)
                            && let Some(d) = Self::deploy(deploys, &id).cloned()
                        {
                            self.expanded.insert(root.clone());
                            self.list(ctx, &d, &root);
                            out.push(Action::Message(tr!("Connecté à {} ({})", d.name, d.address()), false));
                        }
                    }
                    Err(e) => {
                        let password = Self::deploy(deploys, &id).is_some_and(|d| matches!(d.ssh.auth, SshAuth::Password { .. }));
                        if password {
                            self.password = Some((id.clone(), String::new(), e.clone()));
                        }
                        out.push(Action::Message(tr!("Connexion impossible : {}", e), true));
                        self.status.insert(id, Status::Failed(e));
                    }
                },
                Event::Listed { id, dir, result } => {
                    self.loading.remove(&dir);
                    if self.current.as_deref() != Some(&id) {
                        continue;
                    }
                    match result {
                        Ok(v) => {
                            self.errors.remove(&dir);
                            self.dirs.insert(dir, v);
                        }
                        Err(e) => {
                            self.errors.insert(dir, e);
                        }
                    }
                }
                Event::Opened { id, remote, cache, result } => match result {
                    Ok(stat) => {
                        let host = Self::deploy(deploys, &id).map(|d| d.address()).unwrap_or_default();
                        self.links.insert(cache.clone(), Link { id, label: format!("{host}:{remote}"), remote, stat });
                        out.push(Action::Open(cache));
                    }
                    Err(e) => out.push(Action::Message(tr!("Téléchargement impossible : {}", e), true)),
                },
                Event::Put { id, remote, local, result, ms } => match result {
                    Ok(PutOutcome::Sent(stat)) => {
                        if let Some(l) = self.links.get_mut(&local) {
                            l.stat = stat;
                        }
                        let host = Self::deploy(deploys, &id).map(|d| d.name.clone()).unwrap_or_default();
                        out.push(Action::Message(tr!("Envoyé sur {} : {} ({} ms)", host, remote, ms), false));
                        self.refresh_dir(ctx, deploys, &remote::parent(&remote));
                    }
                    Ok(PutOutcome::Conflict(now)) => {
                        self.conflict = Some(Conflict { id, remote, local, now });
                    }
                    Err(e) => out.push(Action::Message(tr!("Échec de l'envoi sur le serveur : {}", e), true)),
                },
                Event::Fetched { id, remote, result } => {
                    let Some(why) = self.fetches.remove(&(id.clone(), remote.clone())) else { continue };
                    let name = Self::deploy(deploys, &id).map(|d| d.name.clone()).unwrap_or_default();
                    match (result, why) {
                        (Err(e), _) => out.push(Action::Message(tr!("Lecture impossible : {}", e), true)),
                        (Ok(text), Fetch::Local(local)) => {
                            let mine = std::fs::read_to_string(&local).unwrap_or_default();
                            let file = remote::name(&remote).to_string();
                            out.push(Action::Diff { title: format!("{file} ↔ {name}"), path: local, left_label: format!("{name} : {remote}"), left: text, right_label: t("version locale").to_string(), right: mine });
                        }
                        (Ok(text), Fetch::Conflict(cache)) => {
                            let mine = std::fs::read_to_string(&cache).unwrap_or_default();
                            let file = remote::name(&remote).to_string();
                            out.push(Action::Diff { title: format!("{file} ↔ {name}"), path: cache, left_label: tr!("{} (serveur, modifié)", remote), left: text, right_label: t("votre version").to_string(), right: mine });
                        }
                    }
                }
                Event::Done { id, message, result, refresh } => {
                    match result {
                        Ok(()) => out.push(Action::Message(message, false)),
                        Err(e) => out.push(Action::Message(e, true)),
                    }
                    if self.current.as_deref() == Some(&id) {
                        for dir in refresh {
                            self.refresh_dir(ctx, deploys, &dir);
                        }
                    }
                }
            }
        }
        out
    }

    fn refresh_dir(&mut self, ctx: &egui::Context, deploys: &Config, dir: &str) {
        if !self.dirs.contains_key(dir) {
            return;
        }
        if let Some(d) = self.current.as_deref().and_then(|id| Self::deploy(deploys, id)).cloned() {
            self.list(ctx, &d, dir);
        }
    }

    fn upload_file(&mut self, ctx: &egui::Context, d: &Deployment, local: &Path, dir: &str) {
        let Some(n) = local.file_name().map(|n| n.to_string_lossy().into_owned()) else { return };
        if !local.is_file() {
            return;
        }
        self.worker(ctx).start(d, Op::Upload { local: local.to_path_buf(), remote: remote::join(dir, &n) });
    }

    // ---- Pied de page ----

    /// L'icône du pied de page : visible si le projet a des déploiements ; un clic ouvre la
    /// liste (état de connexion, se connecter, se déconnecter, gérer).
    /// La pastille de l'onglet « Serveur » : verte si connecté, orange pendant la connexion.
    pub fn dot(&self) -> Option<egui::Color32> {
        if self.any_connected() {
            Some(theme::SUCCESS)
        } else if self.status.values().any(|s| *s == Status::Connecting) {
            Some(theme::ORANGE)
        } else {
            None
        }
    }

    // ---- Panneau ----

    pub fn panel(&mut self, ctx: &egui::Context, ui: &mut Ui, deploys: &Config, root: &Path) -> Vec<Action> {
        let mut out = Vec::new();
        // Captures d'écran (TENET_TEST_SIDE=remote) : le premier déploiement du projet, non connecté.
        if self.current.is_none() && std::env::var("TENET_TEST_SIDE").is_ok_and(|v| v == "remote") {
            self.current = deploys.of_project(root).first().map(|d| d.id.clone());
        }
        let Some(d) = self.current.as_deref().and_then(|id| Self::deploy(deploys, id)).cloned() else {
            // Aucun serveur choisi : la liste des déploiements du projet, un clic connecte ; en
            // dessous, à part, la gestion des déploiements.
            let mine: Vec<Deployment> = deploys.of_project(root).into_iter().cloned().collect();
            ui.add_space(6.0);
            if mine.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(12.0);
                    ui.label(RichText::new(t("Aucun déploiement pour ce projet : ajoutez-en un pour parcourir le serveur.")).color(theme::FAINT));
                });
            }
            for d in &mine {
                let status = self.status.get(&d.id).cloned();
                let resp = remote_card(ctx, ui, &d.name, &d.address(), status.as_ref(), true);
                if resp.on_hover_text(tr!("Se connecter à {}", d.name)).clicked() {
                    self.connect(ctx, d);
                }
            }
            ui.add_space(10.0);
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().hline((line.min.x + 12.0)..=(line.max.x - 12.0), line.center().y, egui::Stroke::new(1.0, theme::BORDER));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                if widgets::action_button(ui, t("Gérer les déploiements…"), false).clicked() {
                    out.push(Action::Manage);
                }
            });
            return out;
        };
        let status = self.status.get(&d.id).cloned();
        let root_dir = match &status {
            Some(Status::Connected(r)) => Some(r.clone()),
            _ => None,
        };
        // En-tête : rafraîchir, se déconnecter ; puis le bandeau du serveur.
        let head = crate::app::side_head_public(ctx, ui, t("Serveur distant"), &[(Icon::IjRefresh, t("Rafraîchir")), (Icon::Stop, t("Se déconnecter"))]);
        remote_banner(ctx, ui, &d.name, &d.address(), status.as_ref());
        match head {
            Some(0) => {
                if root_dir.is_some() {
                    let open: Vec<String> = self.dirs.keys().cloned().collect();
                    for dir in open {
                        self.list(ctx, &d, &dir);
                    }
                } else {
                    self.connect(ctx, &d);
                }
            }
            Some(1) => {
                self.disconnect(ctx, &d);
                out.push(Action::Local);
            }
            _ => {}
        }
        let Some(root_dir) = root_dir else {
            ui.add_space(10.0);
            let (msg, color) = match &status {
                Some(Status::Connecting) => (tr!("Connexion à {}…", d.address()), theme::MUTED),
                Some(Status::Failed(e)) => (e.clone(), theme::DANGER),
                _ => (t("Déconnecté").to_string(), theme::FAINT),
            };
            ui.horizontal_wrapped(|ui| {
                ui.add_space(12.0);
                ui.label(RichText::new(msg).color(color));
            });
            ui.add_space(8.0);
            if !matches!(status, Some(Status::Connecting)) {
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    if widgets::action_button(ui, t("Se connecter"), false).clicked() {
                        self.connect(ctx, &d);
                    }
                });
            }
            return out;
        };
        if !self.dirs.contains_key(&root_dir) && !self.errors.contains_key(&root_dir) {
            self.expanded.insert(root_dir.clone());
            self.list(ctx, &d, &root_dir);
        }
        // Les rangées à plat : (chemin, profondeur, entrée).
        let mut rows: Vec<(String, usize, Entry)> = Vec::new();
        let root_entry = Entry { name: root_dir.clone(), stat: Stat { dir: true, ..Default::default() } };
        rows.push((root_dir.clone(), 0, root_entry));
        self.flatten(&root_dir, 1, &mut rows);
        let panel_rect = ui.available_rect_before_wrap();
        let width = panel_rect.width();
        let cols = width > 330.0;
        let mut act: Option<(RowAct, String, bool)> = None;
        // Les dossiers distants des correspondances enregistrées : eux et tout leur contenu sur fond vert.
        let mapped: Vec<String> = d.mappings.iter().map(|m| m.remote.trim()).filter(|r| !r.is_empty()).map(|r| if r == "/" { r.to_string() } else { r.trim_end_matches('/').to_string() }).collect();
        egui::ScrollArea::vertical().id_salt("side-remote").auto_shrink([false, false]).show_rows(ui, 24.0, rows.len(), |ui, range| {
            for (path, depth, e) in &rows[range] {
                let is_dir = e.stat.dir;
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
                let sel = self.selected.as_ref().is_some_and(|(p, _)| p == path);
                let h = widgets::ease(ctx, resp.id, resp.hovered());
                let fr = rect.shrink2(vec2(4.0, 0.0));
                if mapped.iter().any(|m| is_under(path, m)) {
                    // Sans arrondi et sur l'interligne : un seul bloc pour toute l'arborescence.
                    let gap = ui.spacing().item_spacing.y / 2.0;
                    ui.painter().rect_filled(rect.expand2(vec2(0.0, gap)), 0.0, theme::SUCCESS.gamma_multiply(0.12));
                }
                if sel {
                    ui.painter().rect_filled(fr, 6.0, theme::mix(theme::FIELD, theme::ACCENT, 0.2));
                } else if h > 0.0 {
                    ui.painter().rect_filled(fr, 6.0, theme::RAISE.gamma_multiply(h));
                }
                let cy = rect.center().y;
                let x = rect.min.x + 10.0 + *depth as f32 * 14.0;
                if is_dir {
                    let open = self.expanded.contains(path);
                    icons::paint(ui.painter(), if open { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::from_center_size(pos2(x + 5.0, cy), vec2(11.0, 11.0)), theme::DECOR);
                    icons::paint_color(ui.painter(), if open { Icon::IjFolderOpen } else { Icon::IjFolder }, Rect::from_center_size(pos2(x + 20.0, cy), vec2(15.0, 15.0)));
                } else {
                    let icon = icons::file_icon(&e.name);
                    if icon.colored() {
                        icons::paint_color(ui.painter(), icon, Rect::from_center_size(pos2(x + 20.0, cy), vec2(15.0, 15.0)));
                    } else {
                        icons::paint(ui.painter(), icon, Rect::from_center_size(pos2(x + 20.0, cy), vec2(15.0, 15.0)), theme::MUTED);
                    }
                }
                let name_x = x + 32.0;
                let right_cols = if cols && *depth > 0 { 230.0 } else if *depth > 0 { 64.0 } else { 0.0 };
                let name_w = (rect.right() - 8.0 - right_cols - name_x).max(20.0);
                let color = if e.name.starts_with('.') { theme::MUTED } else { theme::TEXT };
                let mut job = egui::text::LayoutJob::simple_singleline(e.name.clone(), egui::FontId::proportional(13.0), color);
                job.wrap = egui::text::TextWrapping { max_width: name_w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                let g = ui.painter().layout_job(job);
                ui.painter().galley(pos2(name_x, cy - g.size().y / 2.0), g, color);
                if *depth > 0 {
                    let small = egui::FontId::proportional(11.5);
                    let mut rx = rect.right() - 10.0;
                    if !is_dir {
                        ui.painter().text(pos2(rx, cy), egui::Align2::RIGHT_CENTER, remote::size_string(e.stat.size), small.clone(), theme::FAINT);
                    }
                    rx -= 62.0;
                    if cols {
                        ui.painter().text(pos2(rx, cy), egui::Align2::RIGHT_CENTER, remote::date_string(e.stat.mtime), small.clone(), theme::FAINT);
                        rx -= 102.0;
                        ui.painter().text(pos2(rx, cy), egui::Align2::RIGHT_CENTER, remote::perms_string(&e.stat), egui::FontId::monospace(11.0), theme::FAINT);
                    }
                }
                if let Some(err) = self.errors.get(path) {
                    ui.painter().circle_filled(pos2(rect.right() - 8.0, cy), 3.0, theme::DANGER);
                    resp.clone().on_hover_text(err);
                }
                let resp = resp.on_hover_text(format!("{}\n{}  {}  {}", path, remote::perms_string(&e.stat), remote::size_string(e.stat.size), remote::date_string(e.stat.mtime)));
                if resp.clicked() {
                    self.selected = Some((path.clone(), is_dir));
                    self.focus = true;
                    if is_dir {
                        act = Some((RowAct::Toggle, path.clone(), true));
                    }
                }
                if resp.double_clicked() && !is_dir {
                    act = Some((RowAct::Open, path.clone(), false));
                }
                if resp.secondary_clicked() {
                    self.selected = Some((path.clone(), is_dir));
                    self.focus = true;
                }
                resp.context_menu(|ui| {
                    widgets::width(ui, 280.0);
                    let mut item = |ui: &mut Ui, label: &str, icon: Icon, keys: &str, a: RowAct| {
                        if widgets::Item::new(label).icon(Some(icon)).keys(keys).show(ui).clicked() {
                            act = Some((a, path.clone(), is_dir));
                            ui.close();
                        }
                    };
                    let row = *depth > 0;
                    if is_dir {
                        item(ui, t("Nouveau fichier…"), Icon::FilePlus, "", RowAct::NewFile);
                        item(ui, t("Nouveau dossier…"), Icon::Plus, "", RowAct::NewDir);
                        widgets::sep(ui);
                        item(ui, t("Envoyer un fichier local ici…"), Icon::Push, "", RowAct::Upload);
                        item(ui, t("Rafraîchir"), Icon::RotateCw, "", RowAct::Refresh);
                    } else {
                        item(ui, t("Ouvrir"), Icon::File, "", RowAct::Open);
                        item(ui, t("Comparer avec le fichier local"), Icon::Compare, "", RowAct::Compare);
                        widgets::sep(ui);
                        item(ui, t("Télécharger"), Icon::Pull, "", RowAct::Download);
                        item(ui, t("Rafraîchir"), Icon::RotateCw, "", RowAct::Refresh);
                    }
                    widgets::sep(ui);
                    item(ui, t("Copier le chemin"), Icon::Copy, "", RowAct::CopyPath);
                    if row {
                        item(ui, t("Copier le chemin relatif"), Icon::Copy, "", RowAct::CopyRelPath);
                        widgets::sep(ui);
                        item(ui, t("Renommer…"), Icon::Edit, "F2", RowAct::Rename);
                        item(ui, t("Supprimer…"), Icon::Trash, &crate::i18n::key("Suppr"), RowAct::Delete);
                    }
                });
            }
        });
        // Clic ailleurs : le panneau perd la main.
        if ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !panel_rect.contains(p))) {
            self.focus = false;
        }
        // Fichiers déposés depuis le gestionnaire de fichiers : envoyés dans le dossier choisi.
        let dropped: Vec<PathBuf> = ctx.input(|i| if i.pointer.hover_pos().is_some_and(|p| panel_rect.contains(p)) { i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect() } else { Vec::new() });
        if !dropped.is_empty() {
            let dir = match &self.selected {
                Some((p, true)) => p.clone(),
                Some((p, false)) => remote::parent(p),
                None => root_dir.clone(),
            };
            for f in dropped {
                self.upload_file(ctx, &d, &f, &dir);
            }
        }
        // Glisser-déposer depuis l'explorateur du projet : envoyé dans le dossier choisi.
        if let Some(p) = egui::DragAndDrop::payload::<PathBuf>(ctx)
            && ctx.input(|i| i.pointer.any_released() && i.pointer.interact_pos().is_some_and(|q| panel_rect.contains(q)))
        {
            let dir = match &self.selected {
                Some((s, true)) => s.clone(),
                Some((s, false)) => remote::parent(s),
                None => root_dir.clone(),
            };
            self.upload_file(ctx, &d, &p, &dir);
            egui::DragAndDrop::clear_payload(ctx);
        }
        // F2 et Suppr sur la sélection.
        if self.focus && self.rename.is_none() && self.create.is_none() && self.delete.is_none()
            && let Some((p, dir)) = self.selected.clone()
            && p != root_dir
        {
            let (f2, del) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::F2), i.consume_key(Modifiers::NONE, Key::Delete)));
            if f2 {
                act = Some((RowAct::Rename, p.clone(), dir));
            } else if del {
                act = Some((RowAct::Delete, p, dir));
            }
        }
        if let Some((a, path, is_dir)) = act {
            match a {
                RowAct::Toggle => {
                    if !self.expanded.remove(&path) {
                        self.expanded.insert(path.clone());
                        if !self.dirs.contains_key(&path) {
                            self.list(ctx, &d, &path);
                        }
                    }
                }
                RowAct::Open => self.open(ctx, &d, &path),
                RowAct::Rename => self.rename = Some((path.clone(), remote::name(&path).to_string())),
                RowAct::Delete => self.delete = Some((path, is_dir)),
                RowAct::NewFile => self.create = Some((path, false, String::new())),
                RowAct::NewDir => self.create = Some((path, true, String::new())),
                RowAct::Upload => self.upload = Some((path, crate::platform::file_dialog(ctx, crate::platform::DialogKind::OpenFile, t("Envoyer un fichier sur le serveur"), root.to_path_buf()))),
                RowAct::Download => {
                    let local = remote::local_of(&d, &path).unwrap_or_else(|| crate::platform::home().unwrap_or_default().join("Downloads").join(remote::name(&path)));
                    self.worker(ctx).start(&d, Op::Download { remote: path, local });
                }
                RowAct::Compare => match remote::local_of(&d, &path) {
                    Some(local) if local.is_file() => {
                        self.fetches.insert((d.id.clone(), path.clone()), Fetch::Local(local));
                        self.worker(ctx).start(&d, Op::Fetch(path));
                    }
                    _ => out.push(Action::Message(t("Aucun fichier local ne correspond à ce fichier distant").to_string(), true)),
                },
                RowAct::CopyPath => {
                    ctx.copy_text(path.clone());
                    out.push(Action::Message(tr!("Copié : {}", path), false));
                }
                RowAct::CopyRelPath => {
                    // Depuis le dossier racine du déploiement sur le serveur.
                    let rel = path.strip_prefix(root_dir.as_str()).unwrap_or(&path).trim_start_matches('/').to_string();
                    ctx.copy_text(rel.clone());
                    out.push(Action::Message(tr!("Copié : {}", rel), false));
                }
                RowAct::Refresh => {
                    let dir = if is_dir { path } else { remote::parent(&path) };
                    self.list(ctx, &d, &dir);
                }
            }
        }
        out
    }

    fn flatten(&self, dir: &str, depth: usize, rows: &mut Vec<(String, usize, Entry)>) {
        if !self.expanded.contains(dir) {
            return;
        }
        let Some(entries) = self.dirs.get(dir) else { return };
        for e in entries {
            let p = remote::join(dir, &e.name);
            rows.push((p.clone(), depth, e.clone()));
            if e.stat.dir {
                self.flatten(&p, depth + 1, rows);
            }
        }
    }

    // ---- Fenêtres ----

    /// Renommer, créer, supprimer, mot de passe, conflit. `deploys` : le mot de passe saisi y
    /// est scellé (trousseau) et enregistré.
    pub fn dialogs(&mut self, ctx: &egui::Context, deploys: &mut Config) -> Vec<Action> {
        let mut out = Vec::new();
        let current = self.current.as_deref().and_then(|id| Self::deploy(deploys, id)).cloned();
        let free = widgets::enter_is_free(ctx);
        let (enter, esc) = ctx.input(|i| (free && i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
        if let Some((path, mut buf)) = self.rename.take() {
            let mut keep = true;
            let mut go = false;
            dialog(ctx, "remote-rename", &tr!("Renommer {}", remote::name(&path)), |ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut buf).desired_width(f32::INFINITY));
                r.request_focus();
                buttons(ui, t("Renommer"), false, &mut go, &mut keep);
            });
            go |= enter;
            if esc {
                keep = false;
            }
            if go && remote::valid_name(buf.trim()) && let Some(d) = &current {
                let to = remote::join(&remote::parent(&path), buf.trim());
                if to != path {
                    self.worker(ctx).start(d, Op::Rename { from: path.clone(), to });
                }
                keep = false;
            }
            if keep {
                self.rename = Some((path, buf));
            }
        }
        if let Some((dir, is_dir, mut buf)) = self.create.take() {
            let mut keep = true;
            let mut go = false;
            let title = if is_dir { t("Nouveau dossier") } else { t("Nouveau fichier") };
            dialog(ctx, "remote-create", &format!("{title} — {dir}"), |ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut buf).desired_width(f32::INFINITY).hint_text(t("nom")));
                r.request_focus();
                buttons(ui, t("Créer"), false, &mut go, &mut keep);
            });
            go |= enter;
            if esc {
                keep = false;
            }
            if go && remote::valid_name(buf.trim()) && let Some(d) = &current {
                let path = remote::join(&dir, buf.trim());
                self.expanded.insert(dir.clone());
                self.worker(ctx).start(d, if is_dir { Op::NewDir(path) } else { Op::NewFile(path) });
                keep = false;
            }
            if keep {
                self.create = Some((dir, is_dir, buf));
            }
        }
        if let Some((path, is_dir)) = self.delete.take() {
            let mut keep = true;
            let mut go = false;
            let text = if is_dir { tr!("Supprimer le dossier {} et tout son contenu, sur le serveur ? C'est définitif.", path) } else { tr!("Supprimer {} sur le serveur ? C'est définitif.", path) };
            dialog(ctx, "remote-delete", t("Supprimer sur le serveur ?"), |ui| {
                ui.label(RichText::new(text).size(13.0).color(theme::MUTED));
                buttons(ui, t("Supprimer"), true, &mut go, &mut keep);
            });
            go |= enter;
            if esc {
                keep = false;
            }
            if go && let Some(d) = &current {
                self.worker(ctx).start(d, Op::Delete(path.clone()));
                if self.selected.as_ref().is_some_and(|(p, _)| *p == path) {
                    self.selected = None;
                }
                keep = false;
            }
            if keep {
                self.delete = Some((path, is_dir));
            }
        }
        if let Some((id, mut buf, err)) = self.password.take() {
            let mut keep = true;
            let mut go = false;
            let d = Self::deploy(deploys, &id).cloned();
            let title = d.as_ref().map(|d| tr!("Mot de passe de {}", d.address())).unwrap_or_default();
            dialog(ctx, "remote-password", &title, |ui| {
                if !err.is_empty() {
                    ui.label(RichText::new(&err).size(12.5).color(theme::DANGER));
                }
                ui.label(RichText::new(t("Gardé chiffré dans le trousseau, comme ceux des bases de données.")).size(12.0).color(theme::FAINT));
                let r = ui.add(egui::TextEdit::singleline(&mut buf).password(true).desired_width(f32::INFINITY));
                r.request_focus();
                buttons(ui, t("Se connecter"), false, &mut go, &mut keep);
            });
            go |= enter;
            if esc {
                keep = false;
            }
            if go && !buf.is_empty() && let Some(mut d) = d {
                match crate::deploy::seal(&buf) {
                    Ok(sealed) => {
                        if let SshAuth::Password { password } = &mut d.ssh.auth {
                            *password = Some(sealed);
                        }
                        if let Some(slot) = deploys.deployments.iter_mut().find(|x| x.id == d.id) {
                            *slot = d.clone();
                        }
                        if let Err(e) = deploys.save() {
                            out.push(Action::Message(e, true));
                        }
                        self.status.insert(d.id.clone(), Status::Connecting);
                        self.worker(ctx).start(&d, Op::Connect);
                    }
                    Err(e) => out.push(Action::Message(e, true)),
                }
                keep = false;
            }
            if keep {
                self.password = Some((id, buf, err));
            }
        }
        if let Some(c) = self.conflict.take() {
            let mut choice = None;
            dialog(ctx, "remote-conflict", t("Le fichier a changé sur le serveur"), |ui| {
                let what = match &c.now {
                    Some(s) => tr!("{} a été modifié sur le serveur depuis son ouverture ({}, {}).", c.remote, remote::date_string(s.mtime), remote::size_string(s.size)),
                    None => tr!("{} a disparu du serveur depuis son ouverture.", c.remote),
                };
                ui.label(RichText::new(what).size(13.0).color(theme::MUTED));
                ui.label(RichText::new(t("Votre version est enregistrée localement, dans le cache.")).size(12.0).color(theme::FAINT));
                ui.add_space(6.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if widgets::action_button(ui, t("Écraser"), true).clicked() {
                        choice = Some(1);
                    }
                    if widgets::action_button(ui, t("Comparer"), false).clicked() {
                        choice = Some(0);
                    }
                    if widgets::action_button(ui, t("Annuler"), false).clicked() {
                        choice = Some(2);
                    }
                });
            });
            if esc {
                choice = Some(2);
            }
            let d = Self::deploy(deploys, &c.id).cloned();
            match (choice, d) {
                (Some(0), Some(d)) => {
                    self.fetches.insert((d.id.clone(), c.remote.clone()), Fetch::Conflict(c.local.clone()));
                    self.worker(ctx).start(&d, Op::Fetch(c.remote.clone()));
                    out.push(Action::Message(t("Envoi annulé : comparez, puis enregistrez de nouveau pour écraser").to_string(), false));
                    // Après comparaison, le prochain enregistrement écrase : la version vue devient la référence.
                    if let (Some(l), Some(now)) = (self.links.get_mut(&c.local), c.now) {
                        l.stat = now;
                    }
                }
                (Some(1), Some(d)) => {
                    self.worker(ctx).start(&d, Op::Put { remote: c.remote, local: c.local, expected: None, force: true });
                }
                (Some(_), _) => out.push(Action::Message(t("Envoi annulé : le fichier du serveur n'a pas été modifié").to_string(), false)),
                (None, _) => self.conflict = Some(c),
            }
        }
        out
    }
}

#[derive(Clone, Copy)]
enum RowAct {
    Toggle,
    Open,
    Rename,
    Delete,
    NewFile,
    NewDir,
    Upload,
    Download,
    Compare,
    CopyPath,
    CopyRelPath,
    Refresh,
}

fn dialog(ctx: &egui::Context, id: &str, title: &str, body: impl FnOnce(&mut Ui)) {
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique(id)).anchor(egui::Align2::CENTER_TOP, vec2(0.0, screen.height() * 0.2)).order(egui::Order::Foreground).show(ctx, |ui| {
        widgets::capture_input(ui);
        widgets::menu_frame().inner_margin(16).show(ui, |ui| {
            ui.set_width(460.0);
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Server, r, theme::ACCENT_TEXT);
                ui.label(RichText::new(title).font(widgets::medium(15.0)).color(theme::TEXT));
            });
            ui.add_space(4.0);
            body(ui);
        });
    });
}

fn buttons(ui: &mut Ui, ok: &str, danger: bool, go: &mut bool, keep: &mut bool) {
    ui.add_space(6.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if widgets::action_button(ui, ok, danger).clicked() {
            *go = true;
        }
        if widgets::action_button(ui, t("Annuler"), false).clicked() {
            *keep = false;
        }
    });
}


/// Le bandeau du panneau distant : qu'on parcourt un serveur, lequel, et dans quel état, se
/// voit d'un coup d'œil (bord et icône orange, nom, adresse, pastille de l'état).
fn remote_banner(ctx: &egui::Context, ui: &mut egui::Ui, name: &str, address: &str, status: Option<&Status>) {
    remote_card(ctx, ui, name, address, status, false);
}

/// La carte d'un serveur : nom, adresse, état. `click` : une carte de la liste, qui s'éclaire
/// au survol (le bandeau du serveur ouvert, lui, ne se clique pas).
fn remote_card(ctx: &egui::Context, ui: &mut egui::Ui, name: &str, address: &str, status: Option<&Status>, click: bool) -> egui::Response {
    use egui::{pos2, vec2, Rect, Sense};
    let (dot, state) = match status {
        Some(Status::Connected(_)) => (theme::SUCCESS, t("connecté")),
        Some(Status::Connecting) => (theme::ORANGE, t("connexion…")),
        Some(Status::Failed(_)) => (theme::DANGER, t("échec")),
        None => (theme::FAINT, t("déconnecté")),
    };
    let width = ui.available_width();
    let (outer, resp) = ui.allocate_exact_size(vec2(width, 52.0), if click { Sense::click() } else { Sense::hover() });
    let r = Rect::from_min_max(pos2(outer.min.x + 8.0, outer.min.y + 2.0), pos2(outer.max.x - 8.0, outer.max.y - 6.0));
    let h = if click { widgets::ease(ctx, resp.id, resp.hovered()) } else { 0.0 };
    let p = ui.painter();
    p.rect_filled(r, 7.0, theme::ORANGE.gamma_multiply(0.10 + 0.08 * h));
    p.rect_stroke(r, 7.0, egui::Stroke::new(1.0, theme::ORANGE.gamma_multiply(0.45 + 0.4 * h)), egui::StrokeKind::Inside);
    p.rect_filled(Rect::from_min_max(r.min, pos2(r.min.x + 3.0, r.max.y)), egui::CornerRadius { nw: 7, sw: 7, ne: 0, se: 0 }, theme::ORANGE);
    crate::icons::paint(p, Icon::Server, Rect::from_center_size(pos2(r.min.x + 20.0, r.center().y), vec2(16.0, 16.0)), theme::ORANGE);
    // L'état à droite : pastille et mot.
    let sg = p.layout_no_wrap(state.to_string(), egui::FontId::proportional(11.0), theme::MUTED);
    let sx = r.max.x - 10.0 - sg.size().x;
    p.galley(pos2(sx, widgets::snap(ctx, r.center().y - sg.size().y / 2.0)), sg, theme::MUTED);
    p.circle_filled(pos2(sx - 8.0, r.center().y), 3.5, dot);
    // Nom et adresse, coupés avant l'état.
    let x = r.min.x + 34.0;
    let room = (sx - 16.0 - x).max(20.0);
    let line = |text: &str, font: egui::FontId, color| {
        let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
        job.wrap = egui::text::TextWrapping { max_width: room, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        p.layout_job(job)
    };
    let ng = line(name, widgets::semibold(13.0), theme::TEXT);
    let ag = line(address, egui::FontId::proportional(11.0), theme::MUTED);
    let top = r.center().y - (ng.size().y + ag.size().y + 1.0) / 2.0;
    let nh = ng.size().y;
    p.galley(pos2(x, widgets::snap(ctx, top)), ng, theme::TEXT);
    p.galley(pos2(x, widgets::snap(ctx, top + nh + 1.0)), ag, theme::MUTED);
    if click {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// `path` est le dossier distant `dir` ou se trouve dessous.
fn is_under(path: &str, dir: &str) -> bool {
    dir == "/" || path == dir || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::is_under;

    #[test]
    fn mapped_subtree() {
        assert!(is_under("/var/www/site", "/var/www/site"));
        assert!(is_under("/var/www/site/a/b.php", "/var/www/site"));
        assert!(!is_under("/var/www/site2", "/var/www/site"));
        assert!(!is_under("/var/www", "/var/www/site"));
        assert!(is_under("/etc", "/"));
    }
}
