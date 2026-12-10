//! The SQL of the grid's changes, shown before they are applied in one transaction; on a
//! production connection, a box to tick first.

use egui::{Align, Key, Layout, RichText, Sense, vec2};

use super::App;
use crate::edit::Editable;
use crate::icons::{self, Icon};
use crate::theme;
use crate::widgets::{accent_button, dialog_frame, icon_button, plain_button, semibold};

pub struct EditsDialog {
    statements: Vec<String>,
    production: bool,
    confirmed: bool,
    name: String,
}

impl App {
    /// The statements of the shown result's changes, or why there are none.
    fn edit_statements(&self) -> Result<Vec<String>, String> {
        let s = self.sessions.get(self.active).ok_or("aucune connexion")?;
        if s.conn.read_only {
            return Err(format!("« {} » est en lecture seule.", s.conn.name));
        }
        let set = s.results.get(s.shown).ok_or("aucun résultat")?;
        let Editable::Yes(t) = &set.editable else { return Err("ce résultat n'est pas modifiable".into()) };
        let edits = set.edits.as_ref().ok_or("aucune modification")?;
        crate::edit::statements(t, &set.columns, &set.cells, edits)
    }

    /// From the grid: preview, or apply at once (production asks first).
    pub(super) fn edits_action(&mut self, preview: bool) {
        let statements = match self.edit_statements() {
            Ok(st) if st.is_empty() => return,
            Ok(st) => st,
            Err(e) => return self.error(e),
        };
        let s = &self.sessions[self.active];
        let production = s.conn.production && self.config.settings.confirm_production_writes;
        if preview || production {
            self.edits_dialog = Some(EditsDialog { statements, production, confirmed: false, name: s.conn.name.clone() });
        } else {
            self.sessions[self.active].apply(statements);
        }
    }

    pub(super) fn edits_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.edits_dialog else { return };
        let mut close = false;
        let mut apply = false;
        egui::Modal::new(egui::Id::unique("edits-preview")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(720.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                icons::paint(ui.painter(), Icon::FileText, r, theme::ACCENT);
                ui.label(RichText::new("Aperçu SQL des modifications").font(semibold(18.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, Icon::Cross, "Fermer (Échap)", true, None).clicked() {
                        close = true;
                    }
                });
            });
            let n = d.statements.len();
            ui.label(RichText::new(format!("{n} requête{} sur « {} », dans une transaction : tout ou rien.", if n > 1 { "s" } else { "" }, d.name)).color(theme::TEXT_DIM));
            ui.add_space(8.0);
            let text = d.statements.join("\n");
            egui::Frame::new().fill(theme::INPUT).corner_radius(8).stroke(egui::Stroke::new(1.0, theme::BORDER)).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::both().max_height(360.0).show(ui, |ui| {
                    ui.label(crate::editor::highlight(&text, 12.5));
                });
            });
            if d.production {
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                    icons::paint(ui.painter(), Icon::Warning, r, theme::ERROR);
                    ui.label(RichText::new(format!("« {} » est une connexion de PRODUCTION.", d.name)).color(theme::ERROR));
                });
                crate::widgets::checkbox(ui, &mut d.confirmed, format!("Je confirme l'écriture de {n} modification{} en production", if n > 1 { "s" } else { "" }));
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if plain_button(ui, Icon::Copy, "Copier le SQL", true).clicked() {
                    ui.ctx().copy_text(text.clone());
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if accent_button(ui, Icon::Check, "Appliquer", !d.production || d.confirmed).clicked() {
                        apply = true;
                    }
                    if plain_button(ui, Icon::Cross, "Fermer", true).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        close = true;
                    }
                });
            });
        });
        if apply {
            let d = self.edits_dialog.take().unwrap();
            if let Some(s) = self.sessions.get_mut(self.active) {
                s.apply(d.statements);
            }
        } else if close {
            self.edits_dialog = None;
        }
    }
}
