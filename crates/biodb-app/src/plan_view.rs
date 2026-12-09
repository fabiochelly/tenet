//! The execution plan of the statement under the cursor (Ctrl+Alt+E), as a tree: per table, the
//! access type (a full scan in red), the index used, the rows estimated, the share kept, the
//! cost, the filesorts and temporary tables in orange, then advice in plain words. EXPLAIN
//! ANALYZE runs the statement for real: a box to tick first.

use biodb_core::explain::{Node, Severity};
use biodb_core::sql::classify::{Effect, classify};
use egui::{Align, Color32, FontId, Layout, RichText, Sense, Ui, vec2};

use super::{App, Side};
use crate::icons::{self, Icon};
use crate::theme;
use crate::widgets::{plain_button, semibold};

fn severity_color(s: Severity) -> Color32 {
    match s {
        Severity::Bad => theme::ERROR,
        Severity::Warn => theme::ORANGE,
        Severity::Good => theme::GREEN,
        Severity::Neutral => theme::TEXT_DIM,
    }
}

fn number(n: f64) -> String {
    if n >= 1000.0 || n.fract() == 0.0 { biodb_core::sql::complete::group_digits(n.round() as u64) } else { format!("{n:.2}").replace('.', ",") }
}

fn badge(ui: &mut Ui, text: &str, color: Color32) {
    let g = ui.painter().layout_no_wrap(text.to_string(), crate::widgets::semibold(11.0), color);
    let (r, _) = ui.allocate_exact_size(vec2(g.size().x + 14.0, 20.0), Sense::hover());
    ui.painter().rect(r, 10.0, color.gamma_multiply(0.14), egui::Stroke::new(1.0, color.gamma_multiply(0.4)), egui::StrokeKind::Inside);
    ui.painter().galley(egui::pos2(r.min.x + 7.0, r.center().y - g.size().y / 2.0), g, color);
}

fn node_row(ui: &mut Ui, n: &Node, analyze: bool) {
    ui.horizontal(|ui| {
        ui.add_space(14.0 + n.depth as f32 * 22.0);
        let sev = n.severity();
        let (r, _) = ui.allocate_exact_size(vec2(18.0, 22.0), Sense::hover());
        icons::paint(ui.painter(), if n.table.is_some() { Icon::Table } else { Icon::Plan }, icons::square(r.center(), 15.0), if n.table.is_some() { severity_color(sev) } else { theme::PURPLE });
        let name_font = if n.table.is_some() { semibold(13.5) } else { FontId::proportional(13.0) };
        ui.label(RichText::new(&n.label).font(name_font).color(if n.table.is_some() { theme::TEXT } else { theme::TEXT_DIM }));
        if let Some(a) = n.access_text() {
            badge(ui, &a, severity_color(sev));
        } else if n.table.is_some() && sev == Severity::Bad {
            badge(ui, "parcours complet", theme::ERROR);
        }
        if n.table.is_some() {
            match &n.key {
                Some(k) => {
                    ui.label(RichText::new(format!("index {k}")).font(FontId::monospace(12.0)).color(theme::CYAN));
                }
                None if n.access.is_some() => {
                    ui.label(RichText::new("aucun index").size(12.0).color(theme::ERROR));
                }
                None => {}
            }
        }
        let mut facts = Vec::new();
        if let Some(r) = n.rows {
            facts.push(format!("~{} ligne{} estimée{}", number(r), if r > 1.0 { "s" } else { "" }, if r > 1.0 { "s" } else { "" }));
        }
        if let Some(f) = n.filtered.filter(|f| *f < 100.0) {
            facts.push(format!("{f:.0} % gardées"));
        }
        if let Some(c) = n.cost {
            facts.push(format!("coût {}", number(c)));
        }
        if !facts.is_empty() {
            ui.label(RichText::new(facts.join(" · ")).size(12.0).color(theme::TEXT_DIM));
        }
        if analyze && (n.actual_rows.is_some() || n.actual_ms.is_some()) {
            let mut real = Vec::new();
            if let Some(t) = n.actual_ms {
                real.push(format!("{} ms", number(t)));
            }
            if let Some(r) = n.actual_rows {
                real.push(format!("{} ligne{} réelle{}", number(r), if r > 1.0 { "s" } else { "" }, if r > 1.0 { "s" } else { "" }));
            }
            if let Some(l) = n.loops.filter(|l| *l > 1.0) {
                real.push(format!("× {} boucles", number(l)));
            }
            ui.label(RichText::new(real.join(" · ")).size(12.0).color(theme::YELLOW));
        }
        for f in &n.flags {
            let bad = f.contains("filesort") || f.contains("temporary");
            badge(ui, f, if bad { theme::ORANGE } else { theme::TEAL });
        }
    });
    if let Some(c) = n.condition.as_ref().filter(|_| n.table.is_some()) {
        ui.horizontal(|ui| {
            ui.add_space(14.0 + n.depth as f32 * 22.0 + 26.0);
            let shown: String = c.chars().take(300).collect();
            ui.add(egui::Label::new(RichText::new(format!("filtre : {shown}")).font(FontId::monospace(11.5)).color(theme::FAINT)).truncate());
        });
    }
}

impl App {
    /// EXPLAIN of the statement under the cursor (or the selection).
    pub(super) fn explain_current(&mut self, analyze: bool) {
        let Some(s) = self.sessions.get_mut(self.active) else { return };
        if s.state != crate::session::State::Ready {
            return;
        }
        let Some((_, sql)) = s.editor.target() else {
            self.error("Placez le curseur sur une requête à expliquer.");
            return;
        };
        if sql.trim().is_empty() {
            return;
        }
        if analyze && !matches!(classify(&sql), Effect::Read) {
            self.error("EXPLAIN ANALYZE exécute la requête : il n'est proposé que pour les lectures (SELECT).");
            return;
        }
        s.explain(sql, analyze);
        self.side = Side::Plan;
        self.show_multi = false;
    }

    pub(super) fn plan_view(&mut self, ui: &mut Ui) {
        let Some(s) = self.sessions.get(self.active) else { return };
        let Some(p) = &s.plan else {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| ui.label(RichText::new("Ctrl+Alt+E : plan d'exécution de la requête sous le curseur.").color(theme::FAINT)));
            return;
        };
        let mut again = None;
        let is_read = matches!(classify(&p.sql), Effect::Read);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin { left: 14, right: 14, top: 12, bottom: 6 }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    icons::paint(ui.painter(), Icon::Plan, r, theme::PURPLE);
                    ui.label(RichText::new(if p.analyze { "EXPLAIN ANALYZE" } else { "Plan d'exécution" }).font(semibold(16.0)));
                    if let Some(Ok(plan)) = &p.result
                        && let Some(c) = plan.cost
                    {
                        ui.label(RichText::new(format!("coût estimé {}", number(c))).size(12.5).color(theme::TEXT_DIM));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if is_read {
                            let tick = &mut self.analyze_ok;
                            if plain_button(ui, Icon::Play, "EXPLAIN ANALYZE", *tick).on_hover_text("Exécute réellement la requête et mesure chaque étape").clicked() {
                                again = Some(true);
                            }
                            crate::widgets::checkbox(ui, tick, RichText::new("exécuter réellement").size(12.0).color(theme::YELLOW)).on_hover_text("EXPLAIN ANALYZE lance la requête pour de bon : elle peut être longue.");
                        }
                        if plain_button(ui, Icon::Reload, "Expliquer", true).on_hover_text("Ctrl+Alt+E").clicked() {
                            again = Some(false);
                        }
                    });
                });
                let shown: String = p.sql.chars().take(400).collect();
                ui.add(egui::Label::new(RichText::new(shown.split_whitespace().collect::<Vec<_>>().join(" ")).font(FontId::monospace(12.0)).color(theme::TEXT_DIM)).truncate());
            });
            match &p.result {
                None => {
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        ui.spinner();
                        ui.label(RichText::new(if p.analyze { "Exécution et mesure…" } else { "EXPLAIN…" }).color(theme::TEXT_DIM));
                    });
                }
                Some(Err(e)) => {
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        ui.add(egui::Label::new(RichText::new(e).color(theme::ERROR)).wrap());
                    });
                }
                Some(Ok(plan)) => {
                    ui.add_space(4.0);
                    for n in &plan.nodes {
                        node_row(ui, n, p.analyze);
                    }
                    ui.add_space(12.0);
                    egui::Frame::new().outer_margin(egui::Margin::symmetric(14, 0)).fill(theme::RAISED).stroke(egui::Stroke::new(1.0, theme::BORDER)).corner_radius(10).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new("Conseils").font(semibold(13.0)).color(theme::TEXT));
                        for (sev, text) in &plan.advice {
                            ui.horizontal(|ui| {
                                let (r, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                                let icon = match sev {
                                    Severity::Good => Icon::Check,
                                    Severity::Bad => Icon::Warning,
                                    _ => Icon::Info,
                                };
                                icons::paint(ui.painter(), icon, icons::square(r.center(), 14.0), severity_color(*sev));
                                ui.add(egui::Label::new(RichText::new(text).color(theme::TEXT)).wrap());
                            });
                        }
                    });
                    if !plan.raw.is_empty() {
                        ui.add_space(10.0);
                        egui::CollapsingHeader::new("Arbre brut du serveur").id_salt("plan-raw").icon(|ui, openness, resp| crate::icons::paint(ui.painter(), if openness > 0.5 { crate::icons::Icon::ChevronDown } else { crate::icons::Icon::ChevronRight }, crate::icons::square(resp.rect.center(), 13.0), crate::theme::TEXT_DIM)).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(&plan.raw).font(FontId::monospace(11.5)).color(theme::TEXT_DIM)));
                        });
                    }
                }
            }
            ui.add_space(14.0);
        });
        if let Some(analyze) = again {
            let sql = p.sql.clone();
            if let Some(s) = self.sessions.get_mut(self.active) {
                s.explain(sql, analyze);
            }
        }
    }
}
