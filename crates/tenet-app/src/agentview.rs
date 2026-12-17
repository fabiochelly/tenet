//! La carte de l'agent local, en haut à droite : la demande (texte libre, à partir de la
//! fonction du curseur ou non), puis le déroulé (plan, critique, application, contrôles,
//! relecture), les constats et les modifications prévues avec l'avis de la critique, et enfin
//! la proposition : un fichier par ligne, à comparer, puis à appliquer ou rejeter.
//!
//! Rien n'est modifié tant qu'on n'applique pas : l'agent travaille sur une copie en mémoire.

use std::time::Duration;

use egui::{Color32, RichText, Sense, Stroke, pos2, vec2};

use crate::agent::{Cursor, End, Item, Job, Phase};
use crate::i18n::{t, tr};
use crate::theme;
use crate::widgets;

pub struct AgentPanel {
    pub prompt: String,
    /// Partir de la fonction du curseur.
    pub use_cursor: bool,
    pub cursor: Option<Cursor>,
    pub job: Option<Job>,
    /// Fichiers de la proposition déjà appliqués.
    pub applied: Vec<bool>,
    pub error: Option<String>,
    pub focus_prompt: bool,
    /// Le nom du modèle qui sera utilisé (avant la demande).
    pub model_name: String,
    drawn: u64,
}

pub enum AgentAction {
    None,
    Close,
    Start,
    /// Comparer la proposition d'un fichier avec son texte actuel.
    Compare(usize),
    ApplyAll,
    /// Aller à un fichier (chemin relatif) et une ligne (à partir de 0).
    Goto(String, usize),
}

impl AgentPanel {
    pub fn new(cursor: Option<Cursor>, model_name: String) -> Self {
        Self { prompt: String::new(), use_cursor: cursor.is_some(), cursor, job: None, applied: Vec::new(), error: None, focus_prompt: true, model_name, drawn: 0 }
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
                    end: s.end.clone(),
                    files: s.proposals.iter().map(|p| (p.rel.clone(), p.added, p.removed)).collect(),
                    summary: s.summary.clone(),
                    missed: s.missed.clone(),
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

    /// La demande : texte libre, point de départ, lancement.
    fn compose(&mut self, ui: &mut egui::Ui, action: &mut AgentAction) {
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
            ui.label(RichText::new(tr!("Modèle : {}", self.model_name)).size(11.0).color(theme::FAINT));
        });
    }

    fn progress(&mut self, ui: &mut egui::Ui, s: &Snap, action: &mut AgentAction) {
        let running = s.end.is_none();
        // La demande, en rappel.
        ui.add(egui::Label::new(RichText::new(&self.prompt).size(12.5).color(theme::MUTED).italics()).wrap());
        // Les étapes.
        let steps = [(Phase::Plan, t("Plan")), (Phase::Critique, t("Critique")), (Phase::Apply, t("Application")), (Phase::Checks, t("Contrôles")), (Phase::Review, t("Relecture"))];
        let order = |p: Phase| match p {
            Phase::Waiting | Phase::Loading => 0,
            Phase::Plan => 1,
            Phase::Critique => 2,
            Phase::Apply => 3,
            Phase::Checks => 4,
            Phase::Review => 5,
            Phase::Done => 6,
        };
        let now = order(s.phase);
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
        if !s.findings.is_empty() {
            section(ui, t("Constats"));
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
            ui.add(egui::Label::new(RichText::new(tr!("La critique signale aussi, non traité : {}", s.missed)).size(12.0).color(theme::WARNING)).wrap());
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
                    ui.label(RichText::new(t("Remarques de la relecture :")).size(11.5).color(theme::FAINT));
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
                    self.applied.clear();
                    self.focus_prompt = true;
                }
                let total = self.job.as_ref().map_or(0, |j| j.started.elapsed().as_secs());
                let load = if s.load_ms > 1000 { tr!("chargement {} s, ", s.load_ms / 1000) } else { String::new() };
                let model = self.job.as_ref().map(|j| j.model.clone()).unwrap_or_default();
                ui.label(RichText::new(tr!("{} : {}{} s, {} jetons écrits", model, load, total, s.tokens)).size(11.0).color(theme::FAINT));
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
    end: Option<End>,
    files: Vec<(String, usize, usize)>,
    summary: String,
    missed: String,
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
}
