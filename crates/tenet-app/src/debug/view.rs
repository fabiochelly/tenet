//! L'interface du débogueur : barre de contrôle et panneau du bas (pile d'appels, variables en
//! arbre, expressions surveillées, console), menu et édition des points d'arrêt. La session
//! vit sur son fil ([`super::session`]) ; ici, on lit son état et on lui envoie des ordres.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2};

use super::Breakpoint;
use super::launch;
use super::session::{Eval, ExChoice, LineKind, Order, Session, Slot, State, Status, Var};
use crate::i18n::{t, tr};
use crate::{theme, widgets};

/// Ce que le panneau demande à l'application.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Open(PathBuf, usize),
    Restart,
    Close,
    /// Ouvrir la validation du débogage (pour ce langage).
    Check(Option<launch::Lang>),
}

/// Les boutons de la barre de contrôle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Continue,
    Pause,
    StepOver,
    StepInto,
    StepOut,
    Restart,
    Stop,
}

#[derive(Default)]
pub struct Debugger {
    pub session: Option<Session>,
    pub panel: bool,
    pub height: f32,
    /// Expressions surveillées (gardées d'une session à l'autre).
    pub watches: Vec<String>,
    /// Un débogage qui attend l'installation de son adaptateur : (outil, demande).
    pub waiting: Option<(&'static str, launch::Request)>,
    /// Variables dépliées (par référence de la session en cours).
    expanded: HashSet<i64>,
    console_input: String,
    watch_input: String,
    /// Le dernier arrêt déjà montré (ouverture du fichier).
    seen_stops: u64,
    /// Instantané de l'image : lu une fois par image.
    snap: Option<State>,
    /// Édition d'un point d'arrêt (clic droit sur la gouttière).
    pub edit: Option<BpEdit>,
    /// L'échec de la session a déjà ouvert la validation.
    failure_seen: bool,
    /// Filtres d'exception cochés, par adaptateur (gardés avec la session du projet).
    pub exceptions: ExChoice,
    /// Valeur en cours de modification (double-clic) : conteneur, nom, texte.
    editing: Option<(i64, String, String)>,
    /// Valeur au survol de l'éditeur pendant une pause.
    pub hover: Option<HoverCard>,
    /// La fenêtre « Évaluer l'expression » (Alt-F8).
    pub eval: Option<EvalDialog>,
    /// Ajouté à la surveillance depuis l'infobulle ou la fenêtre : un message pour l'application.
    pub note: Option<String>,
}

/// La valeur d'une expression sous la souris : la carte se place sous le mot, en tête de
/// l'infobulle de documentation.
#[derive(Clone, Debug, PartialEq)]
pub struct HoverCard {
    pub path: PathBuf,
    /// L'expression, en caractères du document.
    pub range: std::ops::Range<usize>,
    pub expr: String,
    /// La place occupée à la dernière image (la souris peut y aller sans la fermer).
    pub rect: Rect,
}

/// La fenêtre « Évaluer l'expression ».
#[derive(Clone, Debug, Default)]
pub struct EvalDialog {
    pub input: String,
    /// L'expression envoyée, et l'arrêt où elle l'a été (réévaluée à l'arrêt suivant).
    sent: Option<(String, u64)>,
    focus: bool,
}

/// La fenêtre d'un point d'arrêt.
#[derive(Clone, Debug)]
pub struct BpEdit {
    pub path: PathBuf,
    pub line: usize,
    pub condition: String,
    pub log: String,
    pub disabled: bool,
    pub at: Pos2,
}

impl Debugger {
    pub fn start(&mut self, ctx: &egui::Context, req: launch::Request, breakpoints: Vec<Breakpoint>) {
        self.session = None;
        self.expanded.clear();
        self.seen_stops = 0;
        self.waiting = None;
        self.failure_seen = false;
        self.editing = None;
        self.hover = None;
        self.session = Some(Session::start(ctx, req, breakpoints, self.watches.clone(), self.exceptions.clone()));
        self.panel = true;
    }

    /// Ajoute une expression à la surveillance (sans doublon).
    pub fn add_watch(&mut self, expr: &str) {
        let e = expr.trim();
        if e.is_empty() {
            return;
        }
        if !self.watches.iter().any(|w| w == e) {
            self.watches.push(e.to_string());
            self.set_watches();
        }
        self.panel = true;
        self.note = Some(tr!("« {} » ajoutée à la surveillance", crate::debug::short(e, 60)));
    }

    /// Survol d'une expression pendant une pause : sa valeur est demandée.
    pub fn hover_expr(&mut self, path: &Path, range: std::ops::Range<usize>, expr: String) {
        if !self.paused() || expr.trim().is_empty() {
            return;
        }
        if self.hover.as_ref().is_some_and(|h| h.expr == expr && h.range == range) {
            return;
        }
        self.send(Order::Inspect(Slot::Hover, expr.clone()));
        self.hover = Some(HoverCard { path: path.to_path_buf(), range, expr, rect: Rect::NOTHING });
    }

    /// La valeur à montrer pour la carte du survol : l'évaluation arrivée pour cette expression
    /// (None tant qu'elle n'est pas là, ou si elle a échoué : rien à montrer).
    pub fn hover_value(&self) -> Option<&Var> {
        let h = self.hover.as_ref()?;
        let e = self.snap.as_ref()?.hover.as_ref().filter(|e| e.expr == h.expr)?;
        e.result.as_ref().ok()
    }

    /// Ouvre la fenêtre « Évaluer l'expression », préremplie (Alt-F8).
    pub fn open_eval(&mut self, expr: &str) {
        let mut d = EvalDialog { input: expr.trim().to_string(), sent: None, focus: true };
        if !d.input.is_empty() && self.paused() {
            self.send(Order::Inspect(Slot::Dialog, d.input.clone()));
            d.sent = Some((d.input.clone(), self.snap.as_ref().map_or(0, |s| s.stops)));
        }
        self.eval = Some(d);
    }

    pub fn send(&self, o: Order) {
        if let Some(s) = &self.session {
            s.send(o);
        }
    }

    /// Une session vivante (pas finie).
    pub fn active(&self) -> bool {
        self.snap.as_ref().is_some_and(|s| !s.ended())
    }

    pub fn paused(&self) -> bool {
        self.snap.as_ref().is_some_and(State::paused)
    }

    pub fn listening(&self) -> bool {
        self.snap.as_ref().is_some_and(|s| s.listen && !s.ended())
    }

    /// À chaque image : l'instantané, et ce que l'application doit faire (ouvrir le fichier
    /// de l'arrêt, proposer un outil).
    pub fn poll(&mut self) -> Option<Action> {
        self.snap = self.session.as_ref().map(Session::snapshot);
        if !self.paused() {
            self.hover = None;
            self.editing = None;
        }
        // Une valeur dépliable arrivée pour le survol ou la fenêtre : son arbre s'ouvre.
        if let Some(s) = &self.snap {
            for e in [&s.hover, &s.inspect].into_iter().flatten() {
                if let Ok(v) = &e.result
                    && v.reference != 0
                    && !self.expanded.contains(&-v.reference)
                {
                    self.expanded.insert(v.reference);
                }
            }
        }
        // La fenêtre « Évaluer » : réévaluée à chaque nouvel arrêt.
        if let Some(d) = &mut self.eval
            && let Some(s) = &self.snap
            && s.paused()
            && let Some((expr, at)) = &mut d.sent
            && *at != s.stops
        {
            *at = s.stops;
            let e = expr.clone();
            self.send(Order::Inspect(Slot::Dialog, e));
        }
        let s = self.snap.as_ref()?;
        if let Status::NeedTool(id) = s.status
            && self.waiting.is_none()
            && let Some(sess) = &self.session
        {
            let why = s.adapter.map(|a| a.why()).unwrap_or("Débogage");
            crate::tools::want(id, t(why));
            self.waiting = Some((id, sess.request.clone()));
        }
        if let Status::Ended(Some(e)) = &s.status
            && !e.is_empty()
            && !self.failure_seen
        {
            self.failure_seen = true;
            return Some(Action::Check(s.adapter.map(lang_of_adapter)));
        }
        if s.stops != self.seen_stops {
            self.seen_stops = s.stops;
            if s.paused()
                && let Some(f) = s.current_frame()
                && let Some(p) = &f.path
            {
                return Some(Action::Open(p.clone(), f.line));
            }
        }
        None
    }

    /// La ligne d'exécution dans ce fichier.
    pub fn exec_line(&self, path: &Path) -> Option<usize> {
        let s = self.snap.as_ref().filter(|s| s.paused())?;
        s.current_frame().filter(|f| f.path.as_deref() == Some(path)).map(|f| f.line)
    }

    pub fn inline_values(&self, path: &Path, line_text: impl Fn(usize) -> Option<String>) -> Vec<(usize, String)> {
        match self.snap.as_ref().filter(|s| s.paused()) {
            Some(s) => super::session::inline_values(s, path, 40, line_text),
            None => Vec::new(),
        }
    }

    /// Le refus d'un point d'arrêt par l'adaptateur.
    pub fn rejected(&self, path: &Path, line: usize) -> Option<&str> {
        self.snap.as_ref()?.rejected.get(&(path.to_path_buf(), line)).map(String::as_str)
    }

    /// Pour la barre d'état : texte et couleur.
    pub fn status(&self) -> Option<(String, Color32)> {
        let s = self.snap.as_ref()?;
        Some(match &s.status {
            Status::Starting(m) => (format!("{} · {m}", s.label), theme::MUTED),
            Status::Running if s.listen => (t("Écoute Xdebug").to_string(), theme::SUCCESS),
            Status::Running => (tr!("{} · en cours", s.label), theme::SUCCESS),
            Status::Paused { .. } => (tr!("{} · en pause", s.label), theme::WARNING),
            Status::Ended(Some(_)) => (tr!("{} · échec", s.label), theme::DANGER),
            Status::Ended(None) | Status::NeedTool(_) => return None,
        })
    }

    pub fn control(&mut self, c: Control) -> Option<Action> {
        match c {
            Control::Continue => self.send(Order::Continue),
            Control::Pause => self.send(Order::Pause),
            Control::StepOver => self.send(Order::Next),
            Control::StepInto => self.send(Order::StepIn),
            Control::StepOut => self.send(Order::StepOut),
            Control::Stop => self.send(Order::Stop),
            Control::Restart => return Some(Action::Restart),
        }
        None
    }

    /// Exécuter jusqu'à cette ligne (Alt-F9).
    pub fn run_to_cursor(&mut self, path: &Path, line: usize) {
        self.send(Order::RunToCursor(path.to_path_buf(), line));
    }


    fn set_watches(&mut self) {
        self.send(Order::Watches(self.watches.clone()));
    }

    /// Le panneau du bas.
    pub fn panel_ui(&mut self, ui: &mut Ui) -> Option<Action> {
        let mut action = None;
        let Some(s) = self.snap.clone() else {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(t("DÉBOGAGE")).size(11.5).color(theme::MUTED).strong());
                ui.label(egui::RichText::new(t("Aucune session — Maj-F9 débogue le fichier ou le test sous le curseur ; un clic sur un numéro de ligne pose un point d'arrêt.")).size(12.0).color(theme::FAINT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tool(ui, "close", Glyph::Close, t("Fermer"), true) {
                        action = Some(Action::Close);
                    }
                    if ui.small_button(t("Valider la configuration")).on_hover_text(t("Ce qui manque pour déboguer, et comment le compléter")).clicked() {
                        action = Some(Action::Check(None));
                    }
                });
            });
            return action;
        };
        // ---- en-tête : nom, état, commandes
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.label(egui::RichText::new(t("DÉBOGAGE")).size(11.5).color(theme::MUTED).strong());
            ui.add_space(6.0);
            let live = !s.ended();
            let paused = s.paused();
            let c = if paused { Control::Continue } else { Control::Pause };
            let (g, tip) = if paused { (Glyph::Continue, crate::commands::with_keys(t("Continuer (F9)"), crate::commands::Cmd::DebugResume)) } else { (Glyph::Pause, t("Pause").to_string()) };
            if tool(ui, "cont", g, &tip, live && !s.listen || paused) {
                action = action.take().or(self.control(c));
            }
            for (id, g, label, cmd, ctl) in [
                ("over", Glyph::StepOver, "Pas à pas principal", crate::commands::Cmd::DebugStepOver, Control::StepOver),
                ("into", Glyph::StepInto, "Entrer", crate::commands::Cmd::DebugStepInto, Control::StepInto),
                ("out", Glyph::StepOut, "Sortir", crate::commands::Cmd::DebugStepOut, Control::StepOut),
            ] {
                if tool(ui, id, g, &crate::commands::with_keys(t(label), cmd), paused) {
                    action = action.take().or(self.control(ctl));
                }
            }
            if tool(ui, "restart", Glyph::Restart, &crate::commands::with_keys(t("Redémarrer"), crate::commands::Cmd::DebugRestart), true) {
                action = self.control(Control::Restart);
            }
            if tool(ui, "stop", Glyph::Stop, &crate::commands::with_keys(t("Arrêter"), crate::commands::Cmd::DebugStop), live) {
                self.control(Control::Stop);
            }
            ui.add_space(8.0);
            ui.label(egui::RichText::new(&s.label).size(12.5).color(theme::TEXT));
            let (text, color) = match &s.status {
                Status::Starting(m) => (m.clone(), theme::MUTED),
                Status::Running if s.listen => (t("en attente d'une requête…").to_string(), theme::SUCCESS),
                Status::Running => (t("en cours").to_string(), theme::SUCCESS),
                Status::Paused { reason, description } => (pause_text(reason, description), theme::WARNING),
                Status::Ended(None) => (t("terminé").to_string(), theme::FAINT),
                Status::Ended(Some(_)) => (t("échec").to_string(), theme::DANGER),
                Status::NeedTool(id) => (tr!("adaptateur à installer : {}", id), theme::WARNING),
            };
            ui.label(egui::RichText::new(text).size(12.0).color(color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if tool(ui, "close", Glyph::Close, t("Fermer"), true) {
                    action = Some(Action::Close);
                }
                if ui.small_button(t("Valider la configuration")).on_hover_text(t("Ce qui manque pour déboguer, et comment le compléter")).clicked() {
                    action = Some(Action::Check(s.adapter.map(lang_of_adapter)));
                }
            });
        });
        ui.add_space(4.0);
        if let Status::Ended(Some(err)) = &s.status {
            egui::ScrollArea::vertical().id_salt("dbg-err").max_height(160.0).show(ui, |ui| {
                ui.add(egui::Label::new(egui::RichText::new(err).size(12.5).color(theme::DANGER).monospace()).selectable(true));
            });
            ui.add_space(4.0);
        }
        if let Status::NeedTool(id) = &s.status {
            let name = crate::tools::tool(id).map_or(*id, |t| t.name);
            ui.label(egui::RichText::new(tr!("{} n'est pas encore installé : acceptez la proposition en bas à droite (ou Outils › Outils externes). Le débogage repartira de lui-même.", name)).size(12.5).color(theme::WARNING));
            ui.add_space(4.0);
        }
        // ---- trois colonnes
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let w1 = (full.width() * 0.26).clamp(200.0, 420.0);
        let w3 = (full.width() * 0.34).clamp(240.0, 620.0);
        let c1 = Rect::from_min_size(full.min, vec2(w1, full.height()));
        let c3 = Rect::from_min_max(pos2(full.right() - w3, full.top()), full.max);
        let c2 = Rect::from_min_max(pos2(c1.right() + 10.0, full.top()), pos2(c3.left() - 10.0, full.bottom()));
        for x in [c1.right() + 4.5, c3.left() - 5.5] {
            ui.painter().vline(x, full.y_range(), Stroke::new(1.0, theme::BORDER));
        }
        let mut child = |r: Rect, id: &str| ui.new_child(egui::UiBuilder::new().max_rect(r).id_salt(id).layout(egui::Layout::top_down(egui::Align::Min)));
        // Pile d'appels.
        let mut ui1 = child(c1, "dbg-frames");
        if let Some(a) = self.frames_ui(&mut ui1, &s) {
            action = Some(a);
        }
        // Variables.
        let mut ui2 = child(c2, "dbg-vars");
        self.variables_ui(&mut ui2, &s);
        // Surveillance et console.
        let mut ui3 = child(c3, "dbg-console");
        self.console_ui(&mut ui3, &s);
        action
    }

    fn frames_ui(&mut self, ui: &mut Ui, s: &State) -> Option<Action> {
        let mut action = None;
        heading(ui, t("PILE D'APPELS"));
        if s.threads.len() > 1 {
            let current = s.threads.iter().find(|t| Some(t.0) == s.thread).map(|t| t.1.clone()).unwrap_or_default();
            egui::ComboBox::from_id_salt("dbg-thread").selected_text(current).width(ui.available_width() - 8.0).show_ui(ui, |ui| {
                for (id, name) in &s.threads {
                    if ui.selectable_label(Some(*id) == s.thread, name).clicked() {
                        self.send(Order::Thread(*id));
                    }
                }
            });
        }
        // Les points d'arrêt sur exception, sous la pile (une case par filtre de l'adaptateur).
        let ex_h = if s.exceptions.is_empty() { 0.0 } else { 30.0 + 22.0 * s.exceptions.len() as f32 };
        let max_h = (ui.available_height() - ex_h).max(40.0);
        egui::ScrollArea::vertical().id_salt("dbg-frames-scroll").max_height(max_h).auto_shrink([false, false]).show(ui, |ui| {
            if s.frames.is_empty() {
                let note = if s.paused() { t("aucun cadre") } else { t("visible pendant une pause") };
                ui.label(egui::RichText::new(note).size(12.0).color(theme::FAINT));
            }
            for (k, f) in s.frames.iter().enumerate() {
                let file = f.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let selected = k == s.frame;
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
                let p = ui.painter();
                if selected {
                    p.rect_filled(rect, 4.0, theme::mix(theme::FIELD, theme::ACCENT, 0.22));
                } else if resp.hovered() {
                    p.rect_filled(rect, 4.0, theme::RAISE);
                }
                let color = if f.faint { theme::FAINT } else { theme::TEXT };
                // PHP : « {closure:/chemin/fichier.php:608-630} » répète l'emplacement montré à droite.
                let shown = if f.name.starts_with("{closure:") { "{closure}".to_string() } else { f.name.clone() };
                // Le nom tient sur 60 % de la largeur, coupé par « … » : il ne chevauche plus le fichier.
                let mut job = egui::text::LayoutJob::single_section(shown, egui::TextFormat::simple(FontId::proportional(12.5), color));
                job.wrap = egui::text::TextWrapping { max_width: rect.width() * 0.6, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                let name = p.layout_job(job);
                let nw = name.size().x;
                p.with_clip_rect(rect).galley(pos2(rect.left() + 6.0, rect.center().y - name.size().y / 2.0), name, color);
                if !file.is_empty() {
                    p.with_clip_rect(rect).text(pos2(rect.left() + 14.0 + nw, rect.center().y), Align2::LEFT_CENTER, format!("{file}:{}", f.line + 1), FontId::proportional(11.5), theme::FAINT);
                }
                if resp.clicked() {
                    self.send(Order::Frame(k));
                    self.expanded.clear();
                    if let Some(path) = &f.path {
                        action = Some(Action::Open(path.clone(), f.line));
                    }
                }
            }
        });
        if !s.exceptions.is_empty() {
            ui.add_space(6.0);
            heading(ui, t("ARRÊT SUR EXCEPTION"));
            let mut changed = None;
            for (k, f) in s.exceptions.iter().enumerate() {
                let mut on = f.on;
                let r = crate::widgets::checkbox(ui, &mut on, egui::RichText::new(&f.label).size(12.5));
                let r = if f.description.is_empty() { r } else { r.on_hover_text(&f.description) };
                if r.changed() {
                    changed = Some((k, on));
                }
            }
            if let Some((k, on)) = changed {
                self.toggle_exception(s, k, on);
            }
        }
        action
    }

    /// Coche ou décoche un filtre d'exception : envoyé à la session, retenu pour l'adaptateur.
    fn toggle_exception(&mut self, s: &State, k: usize, on: bool) {
        let list: Vec<String> = s.exceptions.iter().enumerate().filter(|(i, f)| if *i == k { on } else { f.on }).map(|(_, f)| f.filter.clone()).collect();
        if let Some(a) = s.adapter {
            self.exceptions.insert(a.id().to_string(), list.clone());
        }
        self.send(Order::Exceptions(list));
    }

    fn variables_ui(&mut self, ui: &mut Ui, s: &State) {
        heading(ui, t("VARIABLES"));
        egui::ScrollArea::both().id_salt("dbg-vars-scroll").auto_shrink([false, false]).show(ui, |ui| {
            if s.scopes.is_empty() {
                ui.label(egui::RichText::new(t("visible pendant une pause")).size(12.0).color(theme::FAINT));
            }
            for sc in &s.scopes {
                let open = self.expanded.contains(&sc.reference) || s.children.contains_key(&sc.reference) && !self.expanded.contains(&-sc.reference);
                let resp = row(ui, 0, true, open, |p, r| {
                    p.text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, &sc.name, widgets::medium(12.5), theme::MUTED);
                });
                if resp.clicked() {
                    // Le signe distingue « replié exprès » d'une portée chargée d'office.
                    if open {
                        self.expanded.remove(&sc.reference);
                        self.expanded.insert(-sc.reference);
                    } else {
                        self.expanded.remove(&-sc.reference);
                        self.expanded.insert(sc.reference);
                        self.send(Order::Expand(sc.reference));
                    }
                }
                if open {
                    match s.children.get(&sc.reference) {
                        Some(vars) => self.vars_ui(ui, s, vars, 1, sc.reference),
                        None => loading(ui, 1),
                    }
                }
            }
        });
    }

    /// Les variables d'un conteneur (`parent` : sa référence ; 0 : le résultat d'une évaluation,
    /// qu'on ne modifie pas).
    fn vars_ui(&mut self, ui: &mut Ui, s: &State, vars: &[Var], depth: usize, parent: i64) {
        if depth > 12 {
            return;
        }
        for v in vars {
            let open = v.reference != 0 && self.expanded.contains(&v.reference);
            // Double-clic : la valeur devient un champ (setVariable).
            if parent != 0
                && let Some((p, name, text)) = &mut self.editing
                && *p == parent
                && *name == v.name
            {
                let mut done: Option<bool> = None;
                ui.horizontal(|ui| {
                    ui.add_space(18.0 + depth as f32 * 14.0);
                    ui.label(egui::RichText::new(&v.name).monospace().size(12.0).color(theme::ACCENT_TEXT));
                    ui.label(egui::RichText::new("=").monospace().size(12.0).color(theme::FAINT));
                    let r = ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
                    if !r.has_focus() && !r.lost_focus() {
                        r.request_focus();
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        done = Some(false);
                    } else if r.lost_focus() {
                        done = Some(ui.input(|i| i.key_pressed(egui::Key::Enter)));
                    }
                });
                if let Some(apply) = done {
                    if let Some((p, name, text)) = self.editing.take()
                        && apply
                        && text != v.value
                    {
                        self.send(Order::SetVariable(p, name, text));
                    }
                }
                continue;
            }
            let resp = row(ui, depth, v.reference != 0, open, |p, r| {
                let name = p.layout_no_wrap(v.name.clone(), FontId::monospace(12.0), theme::ACCENT_TEXT);
                let nw = name.size().x;
                p.galley(pos2(r.left(), r.center().y - name.size().y / 2.0), name, theme::ACCENT_TEXT);
                let mut x = r.left() + nw + 6.0;
                p.text(pos2(x, r.center().y), Align2::LEFT_CENTER, "=", FontId::monospace(12.0), theme::FAINT);
                x += 14.0;
                let value = v.value.replace('\n', "⏎");
                let vg = p.layout_no_wrap(value, FontId::monospace(12.0), value_color(&v.value));
                let vw = vg.size().x;
                p.galley(pos2(x, r.center().y - vg.size().y / 2.0), vg, value_color(&v.value));
                if !v.ty.is_empty() {
                    p.text(pos2(x + vw + 10.0, r.center().y), Align2::LEFT_CENTER, &v.ty, FontId::proportional(11.0), theme::FAINT);
                }
            });
            let editable = parent != 0 && s.can_set_variable && s.paused();
            let resp = if editable { resp.on_hover_text(format!("{}\n\n{}", clip_tip(&v.value), t("Double-clic : modifier la valeur"))) } else { resp.on_hover_text(clip_tip(&v.value)) };
            if resp.double_clicked() && editable {
                self.editing = Some((parent, v.name.clone(), v.value.clone()));
            } else if resp.clicked() && v.reference != 0 {
                if open {
                    self.expanded.remove(&v.reference);
                    self.expanded.insert(-v.reference);
                } else {
                    self.expanded.remove(&-v.reference);
                    self.expanded.insert(v.reference);
                    self.send(Order::Expand(v.reference));
                }
            }
            resp.context_menu(|ui| {
                crate::widgets::width(ui, 220.0);
                if crate::widgets::Item::new(t("Copier la valeur")).icon(Some(crate::icons::Icon::Copy)).show(ui).clicked() {
                    ui.ctx().copy_text(v.value.clone());
                    ui.close();
                }
                if editable && crate::widgets::Item::new(t("Modifier la valeur")).icon(Some(crate::icons::Icon::Edit)).show(ui).clicked() {
                    self.editing = Some((parent, v.name.clone(), v.value.clone()));
                    ui.close();
                }
                if crate::widgets::Item::new(t("Surveiller")).icon(Some(crate::icons::Icon::Eye)).show(ui).clicked() {
                    self.add_watch(&v.name);
                    ui.close();
                }
            });
            if open {
                match s.children.get(&v.reference) {
                    Some(kids) => self.vars_ui(ui, s, kids, depth + 1, v.reference),
                    None => loading(ui, depth + 1),
                }
            }
        }
    }

    fn console_ui(&mut self, ui: &mut Ui, s: &State) {
        heading(ui, t("SURVEILLANCE"));
        let mut remove = None;
        for (k, (expr, val)) in s.watches.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(egui::RichText::new(expr).monospace().size(12.0).color(theme::ACCENT_TEXT));
                ui.label(egui::RichText::new("=").monospace().size(12.0).color(theme::FAINT));
                match val {
                    Ok(v) => ui.label(egui::RichText::new(v.replace('\n', "⏎")).monospace().size(12.0).color(value_color(v))),
                    Err(e) if e.is_empty() => ui.label(egui::RichText::new("…").size(12.0).color(theme::FAINT)),
                    Err(e) => ui.label(egui::RichText::new(e).size(12.0).color(theme::DANGER)),
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tool(ui, &format!("w{k}"), Glyph::Close, t("Retirer"), true) {
                        remove = Some(k);
                    }
                });
            });
        }
        if s.watches.is_empty() && !self.watches.is_empty() {
            for w in &self.watches {
                ui.label(egui::RichText::new(w).monospace().size(12.0).color(theme::ACCENT_TEXT));
            }
        }
        if let Some(k) = remove {
            if k < self.watches.len() {
                self.watches.remove(k);
            }
            self.set_watches();
        }
        let r = ui.add(egui::TextEdit::singleline(&mut self.watch_input).hint_text(t("Ajouter une expression à surveiller…")).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !self.watch_input.trim().is_empty() {
            self.watches.push(self.watch_input.trim().to_string());
            self.watch_input.clear();
            self.set_watches();
        }
        ui.add_space(6.0);
        heading(ui, t("CONSOLE"));
        let input_h = 26.0;
        let avail = ui.available_height() - input_h - 6.0;
        egui::ScrollArea::vertical().id_salt("dbg-console-scroll").max_height(avail.max(40.0)).auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
            let mut job = egui::text::LayoutJob::default();
            let start = s.console.len().saturating_sub(2000);
            for (kind, text) in &s.console[start..] {
                let color = match kind {
                    LineKind::Out => theme::TEXT,
                    LineKind::Err | LineKind::Error => theme::DANGER,
                    LineKind::Info => theme::MUTED,
                    LineKind::Input => theme::ACCENT_TEXT,
                    LineKind::Result => theme::SUCCESS,
                };
                job.append(text, 0.0, egui::TextFormat { font_id: FontId::monospace(12.0), color, ..Default::default() });
            }
            ui.add(egui::Label::new(job).selectable(true).wrap());
        });
        let hint = if s.paused() { t("Évaluer une expression (Entrée)…") } else { t("Évaluer : pendant une pause") };
        let r = ui.add(egui::TextEdit::singleline(&mut self.console_input).hint_text(hint).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !self.console_input.trim().is_empty() {
            self.send(Order::Evaluate(self.console_input.trim().to_string()));
            self.console_input.clear();
            r.request_focus();
        }
    }

    /// La carte de la valeur au survol, à `at` (sous le mot ; au-dessus de `above` si elle
    /// déborde en bas de `bounds`). Rend sa place (Rect::NOTHING : rien à montrer).
    pub fn hover_ui(&mut self, ctx: &egui::Context, at: Pos2, above: f32, bounds: Rect) -> Rect {
        let (Some(v), Some(s)) = (self.hover_value().cloned(), self.snap.clone()) else {
            if let Some(h) = &mut self.hover {
                h.rect = Rect::NOTHING;
            }
            return Rect::NOTHING;
        };
        let last = self.hover.as_ref().map_or(Rect::NOTHING, |h| h.rect);
        // Déborde en bas : au-dessus du mot (la hauteur de l'image d'avant).
        let pos = if last.is_positive() && at.y + last.height() > bounds.bottom() && above - last.height() - 4.0 > bounds.top() { pos2(at.x, above - last.height() - 4.0) } else { at };
        let pos = pos2(pos.x.min(bounds.right() - 320.0).max(bounds.left()), pos.y);
        let mut watch = false;
        let mut dialog = false;
        let r = egui::Area::new(egui::Id::unique("dbg-hover-card")).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
            widgets::menu_frame().inner_margin(8).show(ui, |ui| {
                ui.set_min_width(300.0);
                ui.set_max_width(560.0);
                egui::ScrollArea::both().id_salt("dbg-hover-scroll").max_height(320.0).auto_shrink([true, true]).show(ui, |ui| {
                    self.vars_ui(ui, &s, std::slice::from_ref(&v), 0, 0);
                });
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if ui.link(egui::RichText::new(t("Ajouter à la surveillance")).size(12.0)).clicked() {
                        watch = true;
                    }
                    let tip = crate::commands::with_keys(t("Évaluer…"), crate::commands::Cmd::DebugEvaluate);
                    if ui.link(egui::RichText::new(tip).size(12.0)).clicked() {
                        dialog = true;
                    }
                });
            });
        });
        if watch {
            self.add_watch(&v.name);
        }
        if dialog {
            self.open_eval(&v.name);
            self.hover = None;
            return Rect::NOTHING;
        }
        let rect = r.response.rect;
        if let Some(h) = &mut self.hover {
            if h.rect != rect {
                ctx.request_repaint();
            }
            h.rect = rect;
        }
        rect
    }

    /// La fenêtre « Évaluer l'expression » (Alt-F8) : un champ sur plusieurs lignes (Entrée
    /// évalue, Maj-Entrée passe à la ligne), le résultat en arbre.
    pub fn eval_ui(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.eval.take() else { return };
        let s = self.snap.clone().unwrap_or_default();
        let mut open = true;
        let mut run = false;
        let mut watch = false;
        egui::Window::new(t("Évaluer l'expression")).id(egui::Id::unique("dbg-eval")).open(&mut open).frame(widgets::menu_frame().inner_margin(12)).default_width(560.0).default_height(380.0).resizable(true).collapsible(false).show(ctx, |ui| {
            let enter = ui.memory(|m| m.has_focus(egui::Id::unique("dbg-eval-input"))) && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
            let r = ui.add(egui::TextEdit::multiline(&mut d.input).id(egui::Id::unique("dbg-eval-input")).hint_text(t("Expression ou instructions (Entrée : évaluer, Maj-Entrée : nouvelle ligne)")).desired_rows(3).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
            if std::mem::take(&mut d.focus) {
                r.request_focus();
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if widgets::action_button(ui, t("Évaluer"), false).clicked() || enter {
                    run = true;
                }
                if ui.button(t("Ajouter à la surveillance")).clicked() {
                    watch = true;
                }
                if !s.paused() {
                    ui.label(egui::RichText::new(t("Évaluer : pendant une pause")).size(12.0).color(theme::FAINT));
                }
            });
            ui.add_space(6.0);
            heading(ui, t("RÉSULTAT"));
            egui::ScrollArea::both().id_salt("dbg-eval-scroll").auto_shrink([false, false]).show(ui, |ui| {
                let shown = s.inspect.as_ref().filter(|e| d.sent.as_ref().is_some_and(|x| x.0 == e.expr));
                match shown {
                    Some(Eval { result: Ok(v), .. }) => {
                        let v = v.clone();
                        self.vars_ui(ui, &s, std::slice::from_ref(&v), 0, 0);
                    }
                    Some(Eval { result: Err(e), .. }) => {
                        ui.add(egui::Label::new(egui::RichText::new(e).size(12.5).color(theme::DANGER).monospace()).selectable(true));
                    }
                    None if d.sent.is_some() && s.paused() => {
                        ui.label(egui::RichText::new("…").size(12.0).color(theme::FAINT));
                    }
                    None => {}
                }
            });
        });
        let expr = d.input.trim().to_string();
        if run && !expr.is_empty() && s.paused() {
            self.send(Order::Inspect(Slot::Dialog, expr.clone()));
            d.sent = Some((expr.clone(), s.stops));
        }
        if watch {
            self.add_watch(&expr);
        }
        if open && !ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.eval = Some(d);
        }
    }

    /// La fenêtre d'édition d'un point d'arrêt (condition, message). Rend le point modifié
    /// (None pour le retirer) quand on valide.
    pub fn edit_ui(&mut self, ctx: &egui::Context) -> Option<(PathBuf, usize, Option<(String, String, bool)>)> {
        let BpEdit { path, line, condition: mut cond, mut log, mut disabled, at } = self.edit.clone()?;
        let mut out = None;
        let mut close = false;
        egui::Area::new(egui::Id::unique("dbg-bp-edit")).order(egui::Order::Foreground).fixed_pos(at + vec2(12.0, 8.0)).show(ctx, |ui| {
            widgets::menu_frame().inner_margin(10).show(ui, |ui| {
                ui.set_width(360.0);
                ui.label(egui::RichText::new(tr!("Point d'arrêt, ligne {}", line + 1)).size(13.0).color(theme::TEXT).strong());
                ui.add_space(6.0);
                ui.label(egui::RichText::new(t("Condition (s'arrête seulement si elle est vraie)")).size(12.0).color(theme::MUTED));
                let r = ui.add(egui::TextEdit::singleline(&mut cond).hint_text("$i > 10").desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
                if !ui.memory(|m| m.focused().is_some()) {
                    r.request_focus();
                }
                ui.add_space(4.0);
                ui.label(egui::RichText::new(t("Message (point de trace : écrit sans s'arrêter, {expression} remplacée)")).size(12.0).color(theme::MUTED));
                ui.add(egui::TextEdit::singleline(&mut log).hint_text("total = {total}").desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
                ui.add_space(4.0);
                crate::widgets::checkbox(ui, &mut disabled, t("Désactivé"));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if widgets::action_button(ui, t("Valider"), false).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        out = Some((path.clone(), line, Some((cond.clone(), log.clone(), disabled))));
                        close = true;
                    }
                    if widgets::action_button(ui, t("Retirer"), true).clicked() {
                        out = Some((path.clone(), line, None));
                        close = true;
                    }
                    if ui.button(t("Annuler")).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                });
            });
        });
        if close {
            self.edit = None;
        } else {
            self.edit = Some(BpEdit { path, line, condition: cond, log, disabled, at });
        }
        out
    }
}

/// Le langage d'un adaptateur.
pub fn lang_of_adapter(a: launch::Adapter) -> launch::Lang {
    match a {
        launch::Adapter::Debugpy => launch::Lang::Python,
        launch::Adapter::JsDebug => launch::Lang::Js,
        launch::Adapter::PhpDebug => launch::Lang::Php,
        launch::Adapter::CodeLldb => launch::Lang::Rust,
    }
}

fn pause_text(reason: &str, description: &str) -> String {
    let r = match reason {
        "breakpoint" | "function breakpoint" | "data breakpoint" => t("point d'arrêt").to_string(),
        "step" => t("pas à pas").to_string(),
        "exception" => t("exception").to_string(),
        "pause" => t("pause").to_string(),
        "entry" => t("début du programme").to_string(),
        "cursor" => t("curseur atteint").to_string(),
        r => r.to_string(),
    };
    if description.is_empty() || reason == "breakpoint" || reason == "step" { tr!("en pause · {}", r) } else { tr!("en pause · {} : {}", r, description) }
}

/// Infobulle d'une valeur : pas plus de quelques lignes.
fn clip_tip(v: &str) -> String {
    let lines: Vec<&str> = v.lines().take(20).collect();
    lines.join("\n")
}

fn heading(ui: &mut Ui, text: &str) {
    ui.label(egui::RichText::new(text).size(10.5).color(theme::FAINT).strong());
    ui.add_space(2.0);
}

fn value_color(v: &str) -> Color32 {
    let v = v.trim();
    if v.starts_with('"') || v.starts_with('\'') {
        theme::rgb(0x9ece6a)
    } else if v.parse::<f64>().is_ok() {
        theme::ORANGE
    } else if matches!(v, "true" | "false" | "True" | "False" | "null" | "None" | "undefined" | "NULL") {
        theme::rgb(0xbb9af7)
    } else {
        theme::TEXT
    }
}

/// Une ligne de l'arbre : flèche si elle a des enfants, puis ce que dessine `paint`.
fn row(ui: &mut Ui, depth: usize, expandable: bool, open: bool, paint: impl FnOnce(&egui::Painter, Rect)) -> egui::Response {
    let w = ui.available_width().max(200.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::click());
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    if resp.hovered() {
        p.rect_filled(rect, 3.0, theme::RAISE);
    }
    let x = rect.left() + 4.0 + depth as f32 * 14.0;
    if expandable {
        let c = pos2(x + 5.0, rect.center().y);
        let pts = if open { vec![pos2(c.x - 4.0, c.y - 2.0), pos2(c.x + 4.0, c.y - 2.0), pos2(c.x, c.y + 3.0)] } else { vec![pos2(c.x - 2.0, c.y - 4.0), pos2(c.x + 3.0, c.y), pos2(c.x - 2.0, c.y + 4.0)] };
        p.add(Shape::convex_polygon(pts, theme::MUTED, Stroke::NONE));
    }
    paint(&p, Rect::from_min_max(pos2(x + 14.0, rect.top()), rect.max));
    resp
}

fn loading(ui: &mut Ui, depth: usize) {
    ui.horizontal(|ui| {
        ui.add_space(18.0 + depth as f32 * 14.0);
        ui.label(egui::RichText::new("…").size(12.0).color(theme::FAINT));
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Continue,
    Pause,
    StepOver,
    StepInto,
    StepOut,
    Restart,
    Stop,
    Close,
}

/// Un bouton de la barre, dessiné (comme ceux des tests).
fn tool(ui: &mut Ui, id: &str, glyph: Glyph, tip: &str, enabled: bool) -> bool {
    let r = ui.allocate_exact_size(vec2(26.0, 22.0), Sense::hover()).0;
    let resp = ui.interact(r, ui.scope_id().with(("dbg-tool", id)), if enabled { Sense::click() } else { Sense::hover() });
    let h = widgets::ease(ui.ctx(), resp.id, enabled && resp.hovered());
    let p = ui.painter();
    if h > 0.0 {
        p.rect_filled(r, 5.0, theme::RAISE.gamma_multiply(h));
    }
    paint_glyph(p, r.center(), glyph, enabled, h);
    resp.on_hover_text(tip).clicked() && enabled
}

pub fn paint_glyph(p: &egui::Painter, c: Pos2, glyph: Glyph, enabled: bool, hot: f32) {
    let base = if !enabled { theme::FAINT.gamma_multiply(0.6) } else { theme::mix(theme::MUTED, theme::TEXT, hot) };
    let st = Stroke::new(1.6, base);
    let tint = |col: Color32| if enabled { col } else { base };
    match glyph {
        Glyph::Continue => {
            p.rect_filled(Rect::from_center_size(c - vec2(5.0, 0.0), vec2(2.2, 10.0)), 0.5, tint(theme::SUCCESS));
            crate::testrun::run_triangle(p, c + vec2(2.0, 0.0), 5.0, tint(theme::SUCCESS));
        }
        Glyph::Pause => {
            for dx in [-2.6, 2.6] {
                p.rect_filled(Rect::from_center_size(c + vec2(dx, 0.0), vec2(2.4, 10.0)), 0.5, tint(theme::WARNING));
            }
        }
        Glyph::StepOver => {
            // Arc au-dessus, puis le point d'arrivée.
            let pts: Vec<Pos2> = (0..=10).map(|k| {
                let a = std::f32::consts::PI * (1.0 - k as f32 / 10.0);
                pos2(c.x + 6.0 * a.cos(), c.y + 1.0 - 5.5 * a.sin())
            }).collect();
            p.add(Shape::line(pts, Stroke::new(1.6, tint(theme::ACCENT_TEXT))));
            p.add(Shape::convex_polygon(vec![pos2(c.x + 3.5, c.y - 1.0), pos2(c.x + 8.5, c.y - 1.0), pos2(c.x + 6.0, c.y + 3.0)], tint(theme::ACCENT_TEXT), Stroke::NONE));
            p.circle_filled(pos2(c.x, c.y + 6.0), 1.8, base);
        }
        Glyph::StepInto | Glyph::StepOut => {
            let down = glyph == Glyph::StepInto;
            let color = tint(theme::ACCENT_TEXT);
            let (a, b) = if down { (c.y - 7.0, c.y + 1.0) } else { (c.y + 3.0, c.y - 5.0) };
            p.line_segment([pos2(c.x, a), pos2(c.x, b)], Stroke::new(1.6, color));
            let s = if down { 1.0 } else { -1.0 };
            p.add(Shape::convex_polygon(vec![pos2(c.x - 3.5, b - s * 0.5), pos2(c.x + 3.5, b - s * 0.5), pos2(c.x, b + s * 4.0)], color, Stroke::NONE));
            p.circle_filled(pos2(c.x, c.y + 7.0), 1.8, base);
        }
        Glyph::Restart => {
            let pts: Vec<Pos2> = (0..=14).map(|k| {
                let a = 0.6 + 5.0 * k as f32 / 14.0;
                pos2(c.x + 5.5 * a.cos(), c.y + 5.5 * a.sin())
            }).collect();
            let end = *pts.last().unwrap_or(&c);
            p.add(Shape::line(pts, Stroke::new(1.6, tint(theme::SUCCESS))));
            p.add(Shape::convex_polygon(vec![end + vec2(-1.0, -4.0), end + vec2(3.5, 0.5), end + vec2(-2.5, 2.5)], tint(theme::SUCCESS), Stroke::NONE));
        }
        Glyph::Stop => {
            p.rect_filled(Rect::from_center_size(c, vec2(9.0, 9.0)), 1.5, tint(theme::DANGER));
        }
        Glyph::Close => {
            let _ = st;
            widgets::close_cross(p, c, 4.0, base)
        }
    }
}
