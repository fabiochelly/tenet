//! La carte de l'agent local, en haut à droite : un formulaire (corriger un bug, ajouter,
//! renommer, sécurité, performance), qui mène à une liste à cocher, ou la demande (texte
//! libre, à partir de la fonction du curseur ou non), puis le déroulé (plan, critique, application, contrôles,
//! relecture), les constats et les modifications prévues avec l'avis de la critique, et enfin
//! la proposition : un fichier par ligne, à comparer, puis à appliquer ou rejeter.
//!
//! Rien n'est modifié tant qu'on n'applique pas : l'agent travaille sur une copie en mémoire.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Color32, RichText, Sense, Stroke, pos2, vec2};

use crate::agent::forms::{Form, Kind, checks, fields};
use crate::agent::{Cursor, End, Item, Job, Memory, Phase};
use crate::i18n::{t, tr};
use crate::theme;
use crate::widgets;

pub struct AgentPanel {
    pub prompt: String,
    /// Partir de la fonction du curseur.
    pub use_cursor: bool,
    pub cursor: Option<Cursor>,
    pub job: Option<Job>,
    pub form: Form,
    /// Le diagnostic, gardé pendant la correction pour y revenir.
    pub diagnosis: Option<Job>,
    /// Les défauts cochés, et les copies du fichier à corriger aussi.
    picked: Vec<bool>,
    copies: Vec<bool>,
    /// Fichiers de la proposition déjà appliqués.
    pub applied: Vec<bool>,
    pub error: Option<String>,
    pub focus_prompt: bool,
    /// Le modèle qui sera utilisé (avant la demande), et ceux qu'on peut choisir, avec leur taille.
    pub model: Option<PathBuf>,
    pub models: Vec<(PathBuf, u64)>,
    /// La place en mémoire pour ce modèle, relue toutes les deux secondes.
    memory: Option<(Instant, Memory)>,
    drawn: u64,
}

pub enum AgentAction {
    None,
    Close,
    Start,
    /// Faire ce qui est coché, dans les copies cochées aussi.
    Fix(Vec<Item>, Vec<String>),
    /// Comparer la proposition d'un fichier avec son texte actuel.
    Compare(usize),
    ApplyAll,
    /// Utiliser ce modèle, maintenant et les prochaines fois.
    Model(PathBuf),
    /// Aller à un fichier (chemin relatif) et une ligne (à partir de 0).
    Goto(String, usize),
}

impl AgentPanel {
    pub fn new(cursor: Option<Cursor>, model: Option<PathBuf>, models: Vec<(PathBuf, u64)>) -> Self {
        Self { prompt: String::new(), use_cursor: cursor.is_some(), form: Form::new(if cursor.is_some() { Kind::Bug } else { Kind::Free }), diagnosis: None, picked: Vec::new(), copies: Vec::new(), cursor, job: None, applied: Vec::new(), error: None, focus_prompt: true, model, models, memory: None, drawn: 0 }
    }

    pub fn running(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.done())
    }

    pub fn show(&mut self, ctx: &egui::Context) -> AgentAction {
        let mut action = AgentAction::None;
        let screen = ctx.content_rect();
        let width = 540.0_f32.min(screen.width() - 40.0);
        let pos = pos2(screen.right() - width - 18.0, screen.top() + 56.0);
        // Ce que montre l'état partagé, copié pour ne pas garder le verrou pendant le dessin.
        let st = self.job.as_ref().map(|j| {
            let s = j.shared.lock();
            match s {
                Ok(s) => Snap {
                    phase: s.phase,
                    activity: s.activity.iter().rev().take(4).rev().cloned().collect(),
                    thinking: s.thinking,
                    findings: s.findings.clone(),
                    changes: s.changes.clone(),
                    problems: s.problems.clone(),
                    retried: s.retried,
                    doubts: s.doubts,
                    end: s.end.clone(),
                    files: s.proposals.iter().map(|p| (p.rel.clone(), p.added, p.removed)).collect(),
                    summary: s.summary.clone(),
                    missed: s.missed.clone(),
                    copies: s.copies.clone(),
                    tokens: s.gen_tokens,
                    load_ms: s.load_ms,
                },
                Err(_) => Snap::default(),
            }
        });
        let drawn = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            if let Some(s) = &st {
                (s.phase as u8, s.findings.len(), s.changes.len(), s.problems.len(), s.end.is_some(), s.files.len(), s.activity.len()).hash(&mut h);
            }
            self.error.is_some().hash(&mut h);
            self.applied.iter().filter(|a| **a).count().hash(&mut h);
            h.finish()
        };
        if drawn != self.drawn {
            self.drawn = drawn;
            ctx.request_repaint();
        }
        let resp = egui::Area::new(egui::Id::unique("agent-panel")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::new()
                .fill(theme::SOLID)
                .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
                .corner_radius(12)
                .shadow(egui::Shadow { offset: [0, 16], blur: 40, spread: 0, color: Color32::from_black_alpha(170) })
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    // ---- en-tête
                    let (bar, _) = ui.allocate_exact_size(vec2(width, 40.0), Sense::hover());
                    let pt = ui.painter().clone();
                    let cy = bar.center().y;
                    let ir = egui::Rect::from_center_size(pos2(bar.min.x + 20.0, cy), vec2(16.0, 16.0));
                    crate::icons::paint(&pt, crate::icons::Icon::Sparkle, ir, theme::ACCENT_TEXT);
                    let title = pt.layout_no_wrap(t("Agent local").to_string(), widgets::semibold(13.0), theme::TEXT);
                    pt.galley(pos2(bar.min.x + 34.0, cy - title.size().y / 2.0), title, theme::TEXT);
                    let close = egui::Rect::from_center_size(pos2(bar.max.x - 20.0, cy), vec2(24.0, 24.0));
                    let c = ui.interact(close, egui::Id::unique("agent-panel-close"), Sense::click()).on_hover_text(t("Fermer (Échap)"));
                    if c.hovered() {
                        pt.rect_filled(close, 6.0, theme::RAISE_2);
                    }
                    let s = Stroke::new(1.4, if c.hovered() { theme::TEXT } else { theme::FAINT });
                    pt.line_segment([close.center() + vec2(-4.0, -4.0), close.center() + vec2(4.0, 4.0)], s);
                    pt.line_segment([close.center() + vec2(-4.0, 4.0), close.center() + vec2(4.0, -4.0)], s);
                    if c.clicked() {
                        action = AgentAction::Close;
                    }
                    pt.hline(bar.x_range(), pt.round_to_pixel_center(bar.max.y - 0.5), Stroke::new(1.0, theme::BORDER));
                    egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
                        ui.set_max_height(screen.height() * 0.8);
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        match &st {
                            None => self.compose(ui, &mut action),
                            Some(s) => {
                                egui::ScrollArea::vertical().max_height(screen.height() * 0.72).auto_shrink([false, true]).show(ui, |ui| {
                                    self.progress(ui, s, &mut action);
                                });
                            }
                        }
                    });
                });
        });
        if resp.response.contains_pointer() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            action = AgentAction::Close;
        }
        if self.running() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        action
    }

    /// Le choix du formulaire, puis ses champs.
    fn compose(&mut self, ui: &mut egui::Ui, action: &mut AgentAction) {
        const KINDS: [(Kind, &str); 6] = [(Kind::Bug, "Corriger un bug"), (Kind::Add, "Ajouter"), (Kind::Rename, "Renommer"), (Kind::Security, "Sécurité"), (Kind::Performance, "Performance"), (Kind::Free, "Libre")];
        let labels = KINDS.map(|(_, l)| t(l));
        let now = KINDS.iter().position(|(k, _)| *k == self.form.kind).unwrap_or(0);
        if let Some(i) = widgets::segments(ui, egui::Id::unique("agent-mode"), &labels, now) {
            self.form.kind = KINDS[i].0;
            self.focus_prompt = true;
            self.error = None;
        }
        ui.add_space(4.0);
        if self.form.kind == Kind::Free { self.compose_free(ui, action) } else { self.compose_form(ui, action) }
    }

    /// Un formulaire : l'endroit, les champs, les cases « À vérifier ».
    fn compose_form(&mut self, ui: &mut egui::Ui, action: &mut AgentAction) {
        let kind = self.form.kind;
        match (&self.cursor, &self.form.at) {
            // Le nom est cherché dans tout le projet.
            _ if kind == Kind::Rename => {}
            (Some(c), _) => {
                let name = c.rel.rsplit('/').next().unwrap_or(&c.rel);
                let first = c.text.lines().next().unwrap_or("").trim().trim_end_matches('{').trim_end();
                ui.add(egui::Label::new(RichText::new(first).size(12.5).color(theme::TEXT).monospace()).truncate());
                let label = if c.selection { tr!("Sélection : {} · lignes {}–{}", name, c.start, c.end) } else { tr!("Fonction du curseur : {} · lignes {}–{}", name, c.start, c.end) };
                ui.label(RichText::new(label).size(11.5).color(theme::FAINT));
            }
            (None, Some((rel, line))) if kind == Kind::Add => {
                ui.label(RichText::new(tr!("Près du curseur : {} · ligne {}", rel, line)).size(11.5).color(theme::FAINT));
            }
            _ => {
                let what = if kind == Kind::Add { t("Ouvrez le fichier où ajouter, puis rouvrez cette carte.") } else { t("Placez le curseur dans une fonction (400 lignes au plus), puis rouvrez cette carte.") };
                ui.add(egui::Label::new(RichText::new(what).size(12.5).color(theme::WARNING)).wrap());
            }
        }
        let mut go_key = false;
        let focus = std::mem::take(&mut self.focus_prompt);
        // Renommer : le nom actuel est souvent déjà rempli, on commence par le nouveau.
        let first = usize::from(kind == Kind::Rename && !self.form.text(0).is_empty());
        for (i, ((label, hint), value)) in fields(kind).iter().zip(self.form.texts[kind as usize].iter_mut()).enumerate() {
            ui.add_space(2.0);
            ui.label(RichText::new(t(label)).size(12.0).color(theme::MUTED));
            let id = egui::Id::unique(("agent-form", kind as u8, i));
            let font = if kind == Kind::Rename { egui::FontId::monospace(13.0) } else { egui::FontId::proportional(13.0) };
            let r = if kind == Kind::Add && i == 0 {
                ui.add(egui::TextEdit::multiline(value).id(id).hint_text(t(hint)).desired_rows(2).desired_width(f32::INFINITY).font(font).margin(vec2(8.0, 6.0)))
            } else {
                ui.add(egui::TextEdit::singleline(value).id(id).hint_text(t(hint)).desired_width(f32::INFINITY).font(font).margin(vec2(8.0, 6.0)))
            };
            if i == first && focus {
                r.request_focus();
            }
            go_key |= r.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
        }
        if !checks(kind).is_empty() {
            ui.label(RichText::new(t("À vérifier")).size(12.0).color(theme::MUTED));
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                for (c, on) in checks(kind).iter().zip(self.form.checks[kind as usize].iter_mut()) {
                    widgets::checkbox(ui, on, RichText::new(t(c.name)).size(12.5).color(theme::TEXT));
                }
            });
        }
        let how = match kind {
            Kind::Add => t("L'agent prépare un plan court ; vous cochez les étapes à appliquer."),
            Kind::Rename => t("Cherche dans tout le projet, sans modèle : les endroits sûrs sont cochés, les autres sont à vérifier."),
            _ => t("Une question à la fois, posée deux fois : seuls les défauts trouvés les deux fois vous sont proposés, et vous choisissez ceux à corriger."),
        };
        ui.label(RichText::new(how).size(11.5).color(theme::FAINT));
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).size(12.5).color(theme::DANGER));
        }
        ui.horizontal(|ui| {
            let ok = self.form.ready(self.cursor.is_some());
            let label = if kind == Kind::Add { t("Préparer (Ctrl-Entrée)") } else { t("Chercher (Ctrl-Entrée)") };
            if (ui.add_enabled_ui(ok, |ui| widgets::action_button(ui, label, false)).inner.clicked() || go_key) && ok {
                *action = AgentAction::Start;
            }
            if kind != Kind::Rename {
                self.model_choice(ui, action);
            }
        });
        if kind != Kind::Rename {
            self.memory_note(ui);
        }
    }

    /// Les défauts, les étapes ou les endroits trouvés, à cocher, et les copies du fichier à corriger aussi.
    fn choose(&mut self, ui: &mut egui::Ui, s: &Snap, action: &mut AgentAction) {
        if self.picked.len() != s.findings.len() {
            self.picked = s.findings.iter().map(|f| f.verdict.unwrap_or(s.findings.len() == 1)).collect();
            self.copies = vec![true; s.copies.len()];
        }
        let kind = self.form.kind;
        section(ui, match kind {
            Kind::Add => t("Quelles étapes appliquer ?"),
            Kind::Rename => t("Où renommer ?"),
            _ => t("Que faut-il corriger ?"),
        });
        for (f, on) in s.findings.iter().zip(self.picked.iter_mut()) {
            ui.horizontal_top(|ui| {
                widgets::checkbox(ui, on, "");
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    // Une ligne de code (endroit incertain) ou une phrase.
                    let code = kind == Kind::Rename && f.verdict == Some(false);
                    let text = if code { RichText::new(&f.text).size(12.0).monospace() } else { RichText::new(&f.text).size(13.0) };
                    // Le texte se coche aussi : une cible plus large que la case.
                    if ui.add(egui::Label::new(text.color(theme::TEXT)).wrap().sense(Sense::click())).clicked() {
                        *on = !*on;
                    }
                    if !f.detail.is_empty() {
                        ui.add(egui::Label::new(RichText::new(&f.detail).size(11.5).color(theme::MUTED)).wrap());
                    }
                    ui.horizontal_wrapped(|ui| {
                        if let Some((file, line)) = place(&f.place) {
                            let l = ui.add(egui::Label::new(RichText::new(&f.place).size(11.5).color(theme::ACCENT_TEXT)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
                            if l.clicked() {
                                *action = AgentAction::Goto(file, line);
                            }
                        }
                        ui.label(RichText::new(&f.reason).size(11.5).color(theme::FAINT));
                    });
                });
            });
            ui.add_space(4.0);
        }
        if !s.copies.is_empty() {
            ui.label(RichText::new(t("La même fonction existe ailleurs, corriger aussi :")).size(12.0).color(theme::MUTED));
            for (f, on) in s.copies.iter().zip(self.copies.iter_mut()) {
                widgets::checkbox(ui, on, RichText::new(f).size(12.5).color(theme::TEXT));
            }
        }
        let n = self.picked.iter().filter(|p| **p).count();
        let label = match kind {
            Kind::Add => tr!("Appliquer ({})", n),
            Kind::Rename => tr!("Renommer ({})", s.findings.iter().zip(&self.picked).filter(|(_, p)| **p).map(|(f, _)| f.spots.len()).sum::<usize>()),
            _ => tr!("Corriger ({})", n),
        };
        if ui.add_enabled_ui(n > 0, |ui| widgets::action_button(ui, &label, false)).inner.clicked() {
            let chosen = s.findings.iter().zip(&self.picked).filter(|(_, p)| **p).map(|(f, _)| f.clone()).collect();
            let copies = s.copies.iter().zip(&self.copies).filter(|(_, p)| **p).map(|(f, _)| f.clone()).collect();
            *action = AgentAction::Fix(chosen, copies);
        }
    }

    /// La demande : texte libre, point de départ, lancement.
    fn compose_free(&mut self, ui: &mut egui::Ui, action: &mut AgentAction) {
        ui.label(RichText::new(t("Que doit faire l'agent ?")).size(13.0).color(theme::TEXT));
        let te = egui::TextEdit::multiline(&mut self.prompt)
            .id(egui::Id::unique("agent-prompt"))
            .hint_text(t("Ex. : le cache de get_distances ne sert jamais, trouve pourquoi et corrige."))
            .desired_rows(4)
            .desired_width(f32::INFINITY)
            .font(egui::FontId::proportional(13.0))
            .margin(vec2(8.0, 6.0));
        let r = ui.add(te);
        if self.focus_prompt {
            r.request_focus();
            self.focus_prompt = false;
        }
        let go_key = r.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter));
        if let Some(c) = &self.cursor {
            let name = c.rel.rsplit('/').next().unwrap_or(&c.rel);
            let label = if c.selection { tr!("Partir de la sélection : {} · lignes {}–{}", name, c.start, c.end) } else { tr!("Partir de la fonction du curseur : {} · lignes {}–{}", name, c.start, c.end) };
            crate::widgets::checkbox(ui, &mut self.use_cursor, RichText::new(label).size(12.5).color(theme::MUTED));
        }
        ui.label(
            RichText::new(t("Il planifie, fait critiquer son plan, modifie une copie en mémoire, se fait contrôler et relire. Rien ne change dans vos fichiers sans votre accord."))
                .size(11.5)
                .color(theme::FAINT),
        );
        if let Some(e) = &self.error {
            ui.label(RichText::new(e).size(12.5).color(theme::DANGER));
        }
        ui.horizontal(|ui| {
            let ok = !self.prompt.trim().is_empty();
            if (ui.add_enabled(ok, egui::Button::new(RichText::new(t("Lancer (Ctrl-Entrée)")).size(12.5))).clicked() || go_key) && ok {
                *action = AgentAction::Start;
            }
            self.model_choice(ui, action);
        });
        self.memory_note(ui);
    }

    /// Le modèle ; un clic en propose un autre, s'il y en a plusieurs.
    fn model_choice(&mut self, ui: &mut egui::Ui, action: &mut AgentAction) {
        let name = |p: &PathBuf| p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let current = self.model.as_ref().map_or_else(|| t("aucun modèle installé").to_string(), name);
        let several = self.models.iter().any(|(p, _)| Some(p) != self.model.as_ref());
        let text = RichText::new(tr!("Modèle : {}", current)).size(11.0).color(if several { theme::ACCENT_TEXT } else { theme::FAINT });
        let resp = ui.add(egui::Label::new(text).truncate().sense(if several { Sense::click() } else { Sense::hover() }));
        if !several {
            return;
        }
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t("Choisir un autre modèle"));
        let mut pick = None;
        egui::Popup::menu(&resp).frame(widgets::menu_frame()).show(|ui| {
            widgets::width(ui, 400.0);
            for (p, size) in &self.models {
                let label = format!("{} · {:.1} Go", name(p), *size as f64 / 1e9);
                if widgets::Item::new(&label).checked(Some(Some(p) == self.model.as_ref())).show(ui).clicked() {
                    pick = Some(p.clone());
                    ui.close();
                }
            }
        });
        if let Some(p) = pick {
            self.model = Some(p.clone());
            self.memory = None;
            *action = AgentAction::Model(p);
        }
    }

    /// Prévient, avant de lancer, quand la mémoire est trop juste pour charger le modèle.
    fn memory_note(&mut self, ui: &mut egui::Ui) {
        let Some(model) = &self.model else { return };
        let state = match self.memory {
            Some((at, m)) if at.elapsed() < Duration::from_secs(2) => m,
            _ => {
                let m = crate::agent::memory(std::fs::metadata(model).map_or(0, |m| m.len()));
                self.memory = Some((Instant::now(), m));
                m
            }
        };
        let (text, color) = match state {
            Memory::Enough => return,
            Memory::Tight(free, wish) => (tr!("Mémoire juste : {} Go libres, {} conseillés. Fermez des applications et évitez de compiler pendant la demande.", free, wish), theme::WARNING),
            Memory::Short(free, need) => (tr!("Mémoire insuffisante : {} Go libres, il en faut environ {}. Fermez des applications.", free, need), theme::DANGER),
        };
        ui.add(egui::Label::new(RichText::new(text).size(11.5).color(color)).wrap());
        // La ligne disparaît d'elle-même quand la mémoire revient.
        ui.ctx().request_repaint_after(Duration::from_secs(3));
    }

    fn progress(&mut self, ui: &mut egui::Ui, s: &Snap, action: &mut AgentAction) {
        let running = s.end.is_none();
        // La demande, en rappel.
        let kind = self.form.kind;
        let form = kind != Kind::Free;
        let recall = if form { [self.form.text(0), self.form.text(1)].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" → ") } else { self.prompt.clone() };
        if !recall.is_empty() {
            ui.add(egui::Label::new(RichText::new(recall).size(12.5).color(theme::MUTED).italics()).wrap());
        }
        // Les étapes.
        let all = [(Phase::Questions, t("Questions")), (Phase::Plan, t("Plan")), (Phase::Critique, t("Critique")), (Phase::Apply, t("Application")), (Phase::Checks, t("Contrôles")), (Phase::Review, t("Relecture"))];
        // Un formulaire : la recherche (ou un plan court), votre choix, puis l'application.
        let steps: Vec<_> = all.into_iter().filter(|(p, _)| match kind {
            Kind::Rename => false,
            Kind::Add => !matches!(p, Phase::Questions | Phase::Critique),
            Kind::Free => *p != Phase::Questions,
            _ => !matches!(p, Phase::Plan | Phase::Critique),
        }).collect();
        let order = |p: Phase| match p {
            Phase::Waiting | Phase::Loading => 0,
            Phase::Questions | Phase::Plan => 1,
            Phase::Critique => 2,
            Phase::Apply => 3,
            Phase::Checks => 4,
            Phase::Review => 5,
            Phase::Done => 6,
        };
        let now = if matches!(s.end, Some(End::Choose)) { 2 } else { order(s.phase) };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (i, (p, label)) in steps.iter().enumerate() {
                let k = order(*p);
                let color = if k < now || (!running && k <= now) {
                    theme::SUCCESS
                } else if k == now {
                    theme::ACCENT_TEXT
                } else {
                    theme::FAINT
                };
                ui.label(RichText::new(*label).size(12.0).color(color).strong());
                if i + 1 < steps.len() {
                    ui.label(RichText::new("›").size(12.0).color(theme::FAINT));
                }
            }
        });
        if running {
            let secs = self.job.as_ref().map_or(0, |j| j.started.elapsed().as_secs());
            let what = match s.phase {
                Phase::Waiting => t("en attente…").to_string(),
                Phase::Loading => t("chargement du modèle (environ une minute)…").to_string(),
                Phase::Questions => t("cherche les défauts, une question à la fois…").to_string(),
                Phase::Plan => t("étudie le code et prépare un plan…").to_string(),
                Phase::Critique => t("critique le plan…").to_string(),
                Phase::Apply => t("applique les modifications acceptées…").to_string(),
                Phase::Checks => t("contrôle les modifications…").to_string(),
                Phase::Review => t("relit le diff…").to_string(),
                Phase::Done => String::new(),
            };
            ui.horizontal(|ui| {
                let think = if s.thinking > 0 { tr!(" · réfléchit ({} car.)", s.thinking) } else { String::new() };
                ui.label(RichText::new(format!("{what}  {} s{think}", secs)).size(12.5).color(theme::MUTED));
                ui.add_space(8.0);
                if widgets::action_button(ui, t("Annuler"), false).clicked()
                    && let Some(j) = &self.job
                {
                    j.cancel();
                }
            });
            for a in &s.activity {
                ui.label(RichText::new(format!("· {a}")).size(11.5).color(theme::FAINT));
            }
        }
        // Constats.
        if !s.findings.is_empty() && !matches!(s.end, Some(End::Choose)) && kind != Kind::Rename {
            section(ui, if kind == Kind::Add { t("Étapes") } else { t("Constats") });
            for f in &s.findings {
                let color = match f.severity.as_str() {
                    "high" => theme::DANGER,
                    "medium" => theme::WARNING,
                    _ => theme::ACCENT_TEXT,
                };
                ui.horizontal_top(|ui| {
                    let (dot, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 3.5, color);
                    if let Some((file, line)) = place(&f.place) {
                        let l = ui.add(egui::Label::new(RichText::new(&f.place).size(12.0).color(theme::ACCENT_TEXT)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if l.clicked() {
                            *action = AgentAction::Goto(file, line);
                        }
                    } else if !f.place.is_empty() {
                        ui.label(RichText::new(&f.place).size(12.0).color(theme::FAINT));
                    }
                });
                ui.add(egui::Label::new(RichText::new(&f.text).size(13.0).color(theme::TEXT)).wrap());
                if !f.detail.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&f.detail).size(11.5).color(theme::FAINT)).wrap());
                }
            }
        }
        // Modifications prévues, avec l'avis de la critique.
        if !s.changes.is_empty() {
            section(ui, t("Modifications prévues"));
            for c in &s.changes {
                item_with_verdict(ui, c);
            }
        }
        if !s.missed.is_empty() {
            let text = if form { s.missed.clone() } else { tr!("La critique signale aussi, non traité : {}", s.missed) };
            ui.add(egui::Label::new(RichText::new(text).size(12.0).color(theme::WARNING)).wrap());
        }
        if !s.problems.is_empty() && !matches!(s.end, Some(End::Proposed)) {
            section(ui, if s.retried { t("Contrôles et relecture : à corriger") } else { t("Contrôles") });
            for p in &s.problems {
                ui.add(egui::Label::new(RichText::new(format!("· {p}")).size(12.0).color(theme::WARNING)).wrap());
            }
        }
        // Fin.
        match &s.end {
            None => {}
            Some(End::Choose) => self.choose(ui, s, action),
            Some(End::Proposed) => {
                section(ui, t("Proposition"));
                if !s.summary.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&s.summary).size(12.5).color(theme::TEXT)).wrap());
                }
                if self.applied.len() != s.files.len() {
                    self.applied = vec![false; s.files.len()];
                }
                for (i, (rel, add, rem)) in s.files.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(rel).size(12.5).color(theme::TEXT));
                        ui.label(RichText::new(format!("+{add}")).size(12.0).color(theme::SUCCESS));
                        ui.label(RichText::new(format!("−{rem}")).size(12.0).color(theme::DANGER));
                        if self.applied[i] {
                            ui.label(RichText::new(t("appliqué")).size(12.0).color(theme::SUCCESS));
                        } else if ui.add(egui::Button::new(RichText::new(t("Comparer")).size(12.0)).small()).on_hover_text(t("La proposition à gauche, le fichier actuel à droite : les flèches reprennent un bloc à la fois")).clicked() {
                            *action = AgentAction::Compare(i);
                        }
                    });
                }
                if !s.problems.is_empty() {
                    if s.doubts {
                        ui.add(egui::Label::new(RichText::new(t("La relecture a des doutes : comparez avant d'appliquer.")).size(12.5).color(theme::WARNING)).wrap());
                    } else {
                        ui.label(RichText::new(t("Remarques de la relecture :")).size(11.5).color(theme::FAINT));
                    }
                    for p in &s.problems {
                        ui.add(egui::Label::new(RichText::new(format!("· {p}")).size(11.5).color(theme::MUTED)).wrap());
                    }
                }
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    let all_done = self.applied.iter().all(|a| *a);
                    if ui.add_enabled(!all_done, egui::Button::new(RichText::new(t("Tout appliquer")).size(12.5))).on_hover_text(t("Dans les onglets des fichiers, sans enregistrer (Ctrl-Z possible)")).clicked() {
                        *action = AgentAction::ApplyAll;
                    }
                    if ui.add(egui::Button::new(RichText::new(if all_done { t("Fermer") } else { t("Rejeter") }).size(12.5))).clicked() {
                        *action = AgentAction::Close;
                    }
                });
            }
            Some(End::NoChange(why)) => {
                section(ui, t("Résultat"));
                ui.add(egui::Label::new(RichText::new(why).size(13.0).color(theme::TEXT)).wrap());
            }
            Some(End::Refused) => {
                section(ui, t("Résultat"));
                ui.add(egui::Label::new(RichText::new(t("La critique a rejeté toutes les modifications prévues : rien n'a été changé.")).size(13.0).color(theme::WARNING)).wrap());
            }
            Some(End::Abandoned) => {
                section(ui, t("Résultat"));
                ui.add(egui::Label::new(RichText::new(t("Contrôles toujours en échec après une correction : la modification est abandonnée, rien n'a été changé.")).size(13.0).color(theme::WARNING)).wrap());
            }
            Some(End::Error(e)) => {
                ui.add(egui::Label::new(RichText::new(e).size(13.0).color(theme::DANGER)).wrap());
            }
        }
        if !running {
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new(t("Nouvelle demande")).size(12.0)).small()).clicked() {
                    self.job = None;
                    self.diagnosis = None;
                    self.picked.clear();
                    self.applied.clear();
                    self.focus_prompt = true;
                }
                // Rien d'appliqué : les lignes de la liste sont encore justes.
                if self.diagnosis.is_some() && !self.applied.contains(&true) && ui.add(egui::Button::new(RichText::new(t("Revenir à la liste")).size(12.0)).small()).clicked() {
                    self.job = self.diagnosis.take();
                    self.applied.clear();
                }
                let total = self.job.as_ref().map_or(0, |j| j.started.elapsed().as_secs());
                let load = if s.load_ms > 1000 { tr!("chargement {} s, ", s.load_ms / 1000) } else { String::new() };
                let model = self.job.as_ref().map(|j| j.model.clone()).unwrap_or_default();
                if !model.is_empty() {
                    ui.label(RichText::new(tr!("{} : {}{} s, {} jetons écrits", model, load, total, s.tokens)).size(11.0).color(theme::FAINT));
                }
            });
        }
    }
}

#[derive(Default)]
struct Snap {
    phase: Phase,
    activity: Vec<String>,
    thinking: usize,
    findings: Vec<Item>,
    changes: Vec<Item>,
    problems: Vec<String>,
    retried: bool,
    doubts: bool,
    end: Option<End>,
    files: Vec<(String, usize, usize)>,
    summary: String,
    missed: String,
    copies: Vec<String>,
    tokens: u64,
    load_ms: u64,
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0, theme::BORDER));
    ui.label(RichText::new(title).size(12.0).color(theme::FAINT).strong());
}

fn item_with_verdict(ui: &mut egui::Ui, c: &Item) {
    let (mark, color) = match c.verdict {
        Some(true) => ("✓", theme::SUCCESS),
        Some(false) => ("✗", theme::DANGER),
        None => ("•", theme::FAINT),
    };
    ui.horizontal_top(|ui| {
        ui.label(RichText::new(mark).size(13.0).color(color));
        ui.add(egui::Label::new(RichText::new(&c.text).size(13.0).color(if c.verdict == Some(false) { theme::MUTED } else { theme::TEXT })).wrap());
    });
    if !c.place.is_empty() {
        ui.label(RichText::new(&c.place).size(11.5).color(theme::FAINT));
    }
    if !c.reason.is_empty() {
        ui.add(egui::Label::new(RichText::new(tr!("Critique : {}", c.reason)).size(11.5).color(theme::MUTED)).wrap());
    }
}

/// « classes/db.php:12-30 » → (classes/db.php, 11).
fn place(s: &str) -> Option<(String, usize)> {
    let re = regex::Regex::new(r"^\s*([\w./-]+\.\w+)(?::\s*L?(\d+))?").ok()?;
    let c = re.captures(s)?;
    let line = c.get(2).and_then(|m| m.as_str().parse::<usize>().ok()).unwrap_or(1).max(1) - 1;
    Some((c[1].to_string(), line))
}

#[cfg(test)]
mod tests {
    #[test]
    fn places() {
        assert_eq!(super::place("classes/vigie.php:187-189"), Some(("classes/vigie.php".into(), 186)));
        assert_eq!(super::place("assets/src/main.js"), Some(("assets/src/main.js".into(), 0)));
        assert_eq!(super::place("partout"), None);
    }

    /// La carte en images, sans fenêtre ni carte graphique : `TENET_AGENT_PNG=<dossier> cargo
    /// test agent_card_images -- --ignored`.
    #[test]
    #[ignore]
    fn agent_card_images() {
        use super::*;
        use crate::agent::State;
        use std::sync::{Arc, atomic::AtomicBool};
        let dir = std::path::PathBuf::from(std::env::var("TENET_AGENT_PNG").expect("TENET_AGENT_PNG"));
        let cursor = Cursor { selection: false, rel: "assets/src/main.js".into(), start: 2150, end: 2196, text: "function do_send() {\n}".into() };
        let job = |end: Option<End>| {
            let mut s = State { phase: Phase::Questions, end, copies: vec!["en/assets/src/main.js".into()], ..Default::default() };
            s.activity.push("Question 2/3 : Échecs".into());
            s.findings = vec![
                Item { id: 1, text: "La variable `docs` n'est pas déclarée : l'affectation écrase la fonction globale docs(id).".into(), detail: "Dès le premier envoi : ensuite, ouvrir les documents d'un client échoue.".into(), place: "assets/src/main.js:2165".into(), reason: "signalé par oxlint · Variables".into(), ..Default::default() },
                Item { id: 2, text: "La requête n'a pas de traitement d'erreur.".into(), detail: "Si le serveur ne répond pas, le bouton reste bloqué.".into(), place: "assets/src/main.js:2181".into(), reason: "trouvé deux fois : Échecs".into(), ..Default::default() },
            ];
            Job::fake(s, Arc::new(AtomicBool::new(false)))
        };
        let forms = [("formulaire", Kind::Bug), ("questions", Kind::Bug), ("choix", Kind::Bug), ("ajouter", Kind::Add), ("renommer", Kind::Rename), ("renommer-choix", Kind::Rename), ("securite", Kind::Security), ("performance", Kind::Performance)];
        for (name, kind) in forms {
            let mut p = AgentPanel::new(Some(cursor.clone()), Some("gemma-4-26B-A4B-it-qat-UD-Q4_K_XL.gguf".into()), vec![("gemma-4-26B-A4B-it-qat-UD-Q4_K_XL.gguf".into(), 14_249_047_104), ("Ornith-1.5-35B-A3B-APEX-I-Mini.gguf".into(), 13_467_210_976)]);
            p.memory = Some((Instant::now() + Duration::from_secs(60), if kind == Kind::Add { Memory::Tight(19, 22) } else { Memory::Enough }));
            p.focus_prompt = false;
            p.form.kind = kind;
            match name {
                "questions" => p.job = Some(job(None)),
                "choix" => p.job = Some(job(Some(End::Choose))),
                "renommer-choix" => {
                    p.form.texts[kind as usize] = ["is_my_meeting".into(), "is_own_meeting".into(), String::new(), String::new()];
                    let findings = vec![
                        Item { text: "classes/clients.php : 10 usage(s)".into(), detail: "lignes 120, 480, 512".into(), place: "classes/clients.php:120".into(), reason: "sûr".into(), verdict: Some(true), spots: vec![(1, 1); 10], ..Default::default() },
                        Item { text: "// voir is_my_meeting()".into(), place: "classes/agenda.php:77".into(), reason: "dans un texte ou un commentaire".into(), verdict: Some(false), spots: vec![(1, 1)], ..Default::default() },
                    ];
                    p.job = Some(Job::fake(State { phase: Phase::Done, end: Some(End::Choose), findings, ..Default::default() }, Arc::new(AtomicBool::new(false))));
                }
                _ => {}
            }
            let ctx = egui::Context::default();
            crate::fonts::install(&ctx, None, None);
            crate::theme::apply_style(&ctx, 13.0, 13.0);
            paint(&ctx, [600, 640], |ctx| {
                p.show(ctx);
            })
            .save(dir.join(format!("{name}.png")))
            .unwrap();
        }
    }

    /// Dessine quelques images d'egui, et rend la dernière : triangles remplis un à un.
    fn paint(ctx: &egui::Context, size: [usize; 2], mut ui: impl FnMut(&egui::Context)) -> image::RgbaImage {
        use egui::epaint::{ImageData, Primitive};
        let mut atlas: std::collections::HashMap<egui::TextureId, egui::ColorImage> = Default::default();
        let mut px = vec![[24.0f32, 25.0, 28.0]; size[0] * size[1]];
        for k in 0..6 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size[0] as f32, size[1] as f32))), time: Some(k as f64 * 0.3), max_texture_side: Some(16384), ..Default::default() };
            let mut out = ctx.run_ui(input, |u| ui(u.ctx()));
            for (id, deltas) in std::mem::take(&mut out.textures_delta.set) {
                for d in deltas {
                    let ImageData::Color(img) = &d.image;
                    match d.pos {
                        None => {
                            atlas.insert(id, (**img).clone());
                        }
                        Some([x, y]) => {
                            let a = atlas.get_mut(&id).unwrap();
                            for r in 0..img.size()[1] {
                                for c in 0..img.size()[0] {
                                    let w = a.size()[0];
                                    a.pixels_mut()[(y + r) * w + x + c] = img.pixels()[r * img.size()[0] + c];
                                }
                            }
                        }
                    }
                }
            }
            out.textures_delta.clear();
            let shapes = ctx.tessellate(out.shapes, out.pixels_per_point);
            if k < 5 {
                continue;
            }
            for sh in shapes {
                let Primitive::Mesh(m) = sh.primitive else { continue };
                let tex = &atlas[&m.texture_id];
                for t in m.indices.chunks(3) {
                    let v = [m.vertices[t[0] as usize], m.vertices[t[1] as usize], m.vertices[t[2] as usize]];
                    let area = (v[1].pos - v[0].pos).x * (v[2].pos - v[0].pos).y - (v[1].pos - v[0].pos).y * (v[2].pos - v[0].pos).x;
                    if area.abs() < 1e-6 {
                        continue;
                    }
                    let b = egui::Rect::from_points(&[v[0].pos, v[1].pos, v[2].pos]).intersect(sh.clip_rect);
                    for y in b.top().max(0.0).floor() as usize..(b.bottom().max(0.0).ceil() as usize).min(size[1]) {
                        for x in b.left().max(0.0).floor() as usize..(b.right().max(0.0).ceil() as usize).min(size[0]) {
                            let q = egui::pos2(x as f32 + 0.5, y as f32 + 0.5);
                            if !sh.clip_rect.contains(q) {
                                continue;
                            }
                            let e = |i: usize, j: usize| ((v[j].pos - v[i].pos).x * (q - v[i].pos).y - (v[j].pos - v[i].pos).y * (q - v[i].pos).x) / area;
                            let w = [e(1, 2), e(2, 0), e(0, 1)];
                            // Un bord partagé ne compte qu'une fois, ou presque.
                            if w.iter().any(|w| *w < 0.0) {
                                continue;
                            }
                            let mix = |f: &dyn Fn(usize) -> f32| (0..3).map(|i| w[i] * f(i)).sum::<f32>();
                            let (u, vv) = (mix(&|i| v[i].uv.x), mix(&|i| v[i].uv.y));
                            let tx = ((u * tex.size()[0] as f32) as usize).min(tex.size()[0] - 1);
                            let ty = ((vv * tex.size()[1] as f32) as usize).min(tex.size()[1] - 1);
                            let s = tex.pixels()[ty * tex.size()[0] + tx].to_array();
                            let c: Vec<f32> = (0..4).map(|n| mix(&|i| f32::from(v[i].color.to_array()[n])) * f32::from(s[n]) / 255.0).collect();
                            let p = &mut px[y * size[0] + x];
                            for n in 0..3 {
                                p[n] = c[n] + p[n] * (1.0 - c[3] / 255.0);
                            }
                        }
                    }
                }
            }
        }
        image::RgbaImage::from_fn(size[0] as u32, size[1] as u32, |x, y| {
            let p = px[y as usize * size[0] + x as usize];
            image::Rgba([p[0] as u8, p[1] as u8, p[2] as u8, 255])
        })
    }
}
