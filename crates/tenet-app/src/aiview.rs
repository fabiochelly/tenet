//! La carte des demandes à l'IA locale, en haut à droite de la fenêtre : l'attente (étape,
//! secondes, « Annuler »), puis l'explication ou la liste des failles. Un clic sur une ligne
//! citée y mène ; « Corriger » sur une faille demande sa correction (aperçu à accepter).
//!
//! Elle reste ouverte tant qu'on ne la ferme pas (croix ou Échap quand elle a la souris).

use std::path::PathBuf;
use std::time::Duration;

use egui::{Color32, Rect, Sense, Stroke, pos2, vec2};

use crate::aiask::{Finding, Job, Region};
use crate::i18n::{t, tr};
use crate::theme;
use crate::widgets;

pub enum Purpose {
    /// Corriger un problème (diagnostic ou faille) : ligne, texte du problème.
    Fix { problem: String },
    /// Corriger les bugs de la sélection.
    FixSelection,
    Explain,
    Security { truncated: bool },
}

pub enum Outcome {
    Waiting,
    Text(String),
    Findings(Vec<Finding>),
    Error(String),
    /// Une correction : son aperçu est ouvert à part.
    Proposed,
}

pub struct Panel {
    pub title: String,
    pub file: Option<PathBuf>,
    pub purpose: Purpose,
    pub region: Region,
    /// Version du document au moment de la demande.
    pub version: u64,
    pub job: Option<Job>,
    pub outcome: Outcome,
    /// Résultats sûrs des inspections de tenet, ajoutés à ceux du modèle (sécurité).
    pub tenet: Vec<Finding>,
    /// Durées de la dernière réponse (chargement, génération), en ms.
    pub timing: (u64, u64),
    /// Empreinte du contenu affiché à l'image précédente (voir `show`).
    pub drawn: u64,
}

pub enum PanelAction {
    None,
    Close,
    Goto(usize),
    Fix(usize, String),
}

/// « ligne 12 », « line 12 », « líneas 4-6 » : la première ligne citée.
fn cited_line(s: &str) -> Option<usize> {
    let re = regex::Regex::new(r"(?i)\b(?:lignes?|lines?|l[ií]neas?|L)\s*(\d+)").ok()?;
    re.captures(s).and_then(|c| c[1].parse::<usize>().ok()).filter(|n| *n > 0).map(|n| n - 1)
}

impl Panel {
    pub fn show(&mut self, ctx: &egui::Context) -> PanelAction {
        let mut action = PanelAction::None;
        let screen = ctx.content_rect();
        let width = 470.0_f32.min(screen.width() - 40.0);
        let pos = pos2(screen.right() - width - 18.0, screen.top() + 56.0);
        let running = self.job.as_ref().is_some_and(|j| !j.done());
        // Une zone défilante se dimensionne d'après le contenu de l'image précédente : quand
        // le contenu change, une seconde image le montre en entier (une seule, pas en boucle).
        let drawn = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            running.hash(&mut h);
            std::mem::discriminant(&self.outcome).hash(&mut h);
            match &self.outcome {
                Outcome::Text(t) | Outcome::Error(t) => t.len().hash(&mut h),
                Outcome::Findings(f) => f.len().hash(&mut h),
                _ => {}
            }
            self.tenet.len().hash(&mut h);
            h.finish()
        };
        if drawn != self.drawn {
            self.drawn = drawn;
            ctx.request_repaint();
        }
        let resp = egui::Area::new(egui::Id::unique("ai-panel")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
            egui::Frame::new()
                .fill(theme::SOLID)
                .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
                .corner_radius(12)
                .inner_margin(0)
                .shadow(egui::Shadow { offset: [0, 16], blur: 40, spread: 0, color: Color32::from_black_alpha(170) })
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    // ---- en-tête
                    let (bar, _) = ui.allocate_exact_size(vec2(width, 40.0), Sense::hover());
                    let pt = ui.painter().clone();
                    let cy = bar.center().y;
                    pt.circle_filled(pos2(bar.min.x + 18.0, cy), 4.0, theme::ACCENT_TEXT);
                    let title = pt.layout_no_wrap(self.title.clone(), widgets::semibold(13.0), theme::TEXT);
                    pt.galley(pos2(bar.min.x + 30.0, cy - title.size().y / 2.0), title, theme::TEXT);
                    let close = Rect::from_center_size(pos2(bar.max.x - 20.0, cy), vec2(24.0, 24.0));
                    let c = ui.interact(close, egui::Id::unique("ai-panel-close"), Sense::click()).on_hover_text(t("Fermer (Échap)"));
                    if c.hovered() {
                        pt.rect_filled(close, 6.0, theme::RAISE_2);
                    }
                    let s = Stroke::new(1.4, if c.hovered() { theme::TEXT } else { theme::FAINT });
                    pt.line_segment([close.center() + vec2(-4.0, -4.0), close.center() + vec2(4.0, 4.0)], s);
                    pt.line_segment([close.center() + vec2(-4.0, 4.0), close.center() + vec2(4.0, -4.0)], s);
                    if c.clicked() {
                        action = PanelAction::Close;
                    }
                    pt.hline(bar.x_range(), pt.round_to_pixel_center(bar.max.y - 0.5), Stroke::new(1.0, theme::BORDER));
                    let region = tr!("lignes {}–{}", self.region.start + 1, self.region.end);
                    let file = self.file.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    egui::Frame::new().inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
                        // Une zone (Area) borne son contenu à sa taille de l'image précédente :
                        // sans cela, la liste resterait aussi basse que le message d'attente.
                        ui.set_max_height(screen.height() * 0.75);
                        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                        ui.label(egui::RichText::new(format!("{file} · {region}")).size(11.5).color(theme::FAINT));
                        if running {
                            let (phase, secs) = {
                                let j = self.job.as_ref().unwrap();
                                let p = j.shared.lock().map(|s| s.phase.clone()).unwrap_or_default();
                                (p, j.started.elapsed().as_secs())
                            };
                            ui.horizontal(|ui| {
                                // Qui rédige : son logo et son nom.
                                let (icon, who) = crate::textai::writer(crate::textai::Use::Doc);
                                let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
                                crate::icons::paint_color(ui.painter(), icon, r);
                                ui.label(egui::RichText::new(format!("{who} · {phase}  {secs} s")).size(13.0).color(theme::MUTED));
                                ui.add_space(12.0);
                                if widgets::action_button(ui, t("Annuler"), false).clicked()
                                    && let Some(j) = &self.job
                                {
                                    j.cancel();
                                }
                            });
                            // Les secondes avancent : une image par seconde, pas plus.
                            ctx.request_repaint_after(Duration::from_secs(1));
                            return;
                        }
                        match &self.outcome {
                            Outcome::Waiting => {}
                            Outcome::Error(e) => {
                                ui.label(egui::RichText::new(e).size(13.0).color(theme::DANGER));
                            }
                            Outcome::Proposed => {
                                ui.label(egui::RichText::new(t("Correction proposée : acceptez-la ou rejetez-la dans l'aperçu.")).size(13.0).color(theme::MUTED));
                            }
                            Outcome::Text(text) => {
                                egui::ScrollArea::vertical().max_height(screen.height() * 0.6).auto_shrink([false, true]).show(ui, |ui| {
                                    for para in text.lines() {
                                        if para.trim().is_empty() {
                                            ui.add_space(4.0);
                                            continue;
                                        }
                                        let line = cited_line(para);
                                        let color = if line.is_some() { theme::ACCENT_TEXT } else { theme::TEXT };
                                        let r = ui.add(egui::Label::new(egui::RichText::new(para).size(13.0).color(color)).wrap().sense(if line.is_some() { Sense::click() } else { Sense::hover() }));
                                        if let Some(l) = line {
                                            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
                                            if r.clicked() {
                                                action = PanelAction::Goto(l);
                                            }
                                        }
                                    }
                                });
                            }
                            Outcome::Findings(list) => {
                                // Les constats sûrs de tenet d'abord ; ceux du modèle sur les mêmes lignes en double.
                                let all: Vec<&Finding> = self.tenet.iter().chain(list.iter().filter(|f| !self.tenet.iter().any(|t| t.line == f.line))).collect();
                                if all.is_empty() {
                                    ui.label(egui::RichText::new(t("Aucune faille trouvée.")).size(13.0).color(theme::SUCCESS));
                                }
                                egui::ScrollArea::vertical().max_height(screen.height() * 0.6).auto_shrink([false, true]).show(ui, |ui| {
                                    for (i, f) in all.iter().enumerate() {
                                        let color = match f.level {
                                            2 => theme::DANGER,
                                            1 => theme::WARNING,
                                            _ => theme::ACCENT_TEXT,
                                        };
                                        ui.horizontal_top(|ui| {
                                            let (dot, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
                                            ui.painter().circle_filled(dot.center(), 3.5, color);
                                            let l = ui.add(egui::Label::new(egui::RichText::new(tr!("ligne {}", f.line + 1)).size(12.5).color(theme::ACCENT_TEXT)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand);
                                            if l.clicked() {
                                                action = PanelAction::Goto(f.line);
                                            }
                                            if f.tenet {
                                                ui.label(egui::RichText::new("tenet").size(11.0).color(theme::SUCCESS)).on_hover_text(t("Trouvé par les inspections de tenet (sûr), pas par le modèle"));
                                            } else {
                                                ui.label(egui::RichText::new(t("IA, à vérifier")).size(11.0).color(theme::WARNING)).on_hover_text(t("Proposé par le modèle local : il peut se tromper"));
                                            }
                                        });
                                        ui.add(egui::Label::new(egui::RichText::new(&f.problem).size(13.0).color(theme::TEXT)).wrap());
                                        if !f.fix.is_empty() {
                                            ui.add(egui::Label::new(egui::RichText::new(format!("→ {}", f.fix)).size(12.0).color(theme::MUTED)).wrap());
                                        }
                                        if ui.add(egui::Button::new(egui::RichText::new(t("Corriger avec l'IA")).size(12.0)).small()).clicked() {
                                            let p = if f.fix.is_empty() { f.problem.clone() } else { format!("{} ({})", f.problem, f.fix) };
                                            action = PanelAction::Fix(f.line, p);
                                        }
                                        if i + 1 < all.len() {
                                            ui.add_space(4.0);
                                            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                                            ui.painter().hline(r.x_range(), r.center().y, Stroke::new(1.0, theme::BORDER));
                                            ui.add_space(2.0);
                                        }
                                    }
                                });
                                if matches!(self.purpose, Purpose::Security { truncated: true }) {
                                    ui.label(egui::RichText::new(t("Fichier long : seule la fonction du curseur a été examinée (sélectionnez une zone pour en choisir une autre).")).size(11.5).color(theme::FAINT));
                                }
                            }
                        }
                        if self.timing.1 > 0 {
                            let load = if self.timing.0 > 300 { tr!("chargement {} s, ", self.timing.0 / 1000) } else { String::new() };
                            ui.label(egui::RichText::new(tr!("Modèle local : {}réponse en {} s", load, (self.timing.1 + 500) / 1000)).size(11.0).color(theme::FAINT));
                        }
                    });
                });
        });
        if resp.response.contains_pointer() && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            action = PanelAction::Close;
        }
        action
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_cited_lines() {
        assert_eq!(super::cited_line("À la ligne 12, $x peut être null"), Some(11));
        assert_eq!(super::cited_line("- line 3: missing check"), Some(2));
        assert_eq!(super::cited_line("Rien ici"), None);
    }
}
