//! Au-dessus de keymap.json, comme `settings_bar` pour settings.json : l'aide de la commande
//! sous le curseur (libellé, groupe, raccourci par défaut et en vigueur), « Ajouter un
//! raccourci » qui liste toutes les commandes, et la vérification du fichier à chaque frappe
//! (dans les problèmes). Le fichier s'applique à l'enregistrement (`App::reload_keymap`).

use super::*;
use crate::commands::{ENTRIES, Scope};
use crate::keymap;
use crate::settings_help as help;

/// La valeur à écrire pour les raccourcis par défaut d'une commande.
fn default_value(e: &commands::Entry) -> String {
    let keys: Vec<String> = keymap::defaults(e).0.iter().map(|c| format!("\"{}\"", c.written())).collect();
    match keys.len() {
        0 => "\"\"".into(),
        1 => keys[0].clone(),
        _ => format!("[{}]", keys.join(", ")),
    }
}

impl App {
    pub(super) fn keymap_bar(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let Some(path) = keymap::path() else { return };
        let Some(Tab::Editor(tab)) = self.tabs.get(self.active) else { return };
        if tab.doc.path.as_deref() != Some(path.as_path()) {
            return;
        }
        let version = tab.doc.version();
        let text = tab.doc.rope.to_string();
        if self.keymap_checked != version {
            self.keymap_checked = version;
            let (_, problems) = keymap::Keymap::from_text(&text);
            self.tool_diags.entry(path.clone()).or_default().insert("keymap.json", keymap::diagnostics(&text, &problems));
        }
        let line = tab.doc.line_of(tab.doc.primary().head);
        let line_text = tab.doc.line_text(line).into_owned();
        let on_key = help::key_on_line(&line_text);
        let entry = on_key.as_deref().and_then(|k| ENTRIES.iter().find(|e| e.id == k));
        let present: Vec<String> = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| v.as_object().map(|o| o.keys().cloned().collect())).unwrap_or_default();

        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::hover());
        let pt = ui.painter().clone();
        pt.rect_filled(bar, 0.0, theme::FIELD);
        pt.hline(bar.x_range(), bar.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        icons::paint(&pt, Icon::Command, Rect::from_center_size(pos2(bar.min.x + 18.0, bar.min.y + 17.0), vec2(15.0, 15.0)), theme::ACCENT_TEXT);
        let y1 = bar.min.y + 17.0;
        let y2 = bar.min.y + 38.0;
        let mut edit: Option<(std::ops::Range<usize>, String)> = None;
        let mut rx = bar.max.x - 10.0;

        // « Ajouter un raccourci » : les commandes personnalisables absentes du fichier, avec
        // leur libellé et leur raccourci par défaut.
        let missing: Vec<&commands::Entry> = ENTRIES.iter().filter(|e| e.scope != Scope::Fixed && !present.iter().any(|p| p == e.id)).collect();
        if !missing.is_empty() {
            let label = tr!("Ajouter un raccourci ({})", missing.len());
            let g = pt.layout_no_wrap(label, widgets::semibold(12.0), theme::TEXT);
            let r = Rect::from_min_max(pos2(rx - g.size().x - 34.0, y1 - 12.0), pos2(rx, y1 + 12.0));
            let resp = ui.interact(r, ui.scope_id().with("keymap-add"), Sense::click());
            let h = widgets::ease(ctx, resp.id, resp.hovered());
            pt.rect(r, 6.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
            pt.galley(pos2(r.min.x + 10.0, y1 - g.size().y / 2.0), g, theme::TEXT);
            icons::paint(&pt, Icon::ChevronDown, Rect::from_center_size(pos2(r.max.x - 13.0, y1), vec2(13.0, 13.0)), theme::MUTED);
            rx = r.min.x - 10.0;
            egui::Popup::menu(&resp).frame(widgets::menu_frame()).show(|ui| {
                widgets::width(ui, 520.0);
                egui::ScrollArea::vertical().max_height(460.0).show(ui, |ui| {
                    for e in &missing {
                        let row = format!("{}  —  {}", e.id, e.label());
                        if widgets::Item::new(&row).icon(commands::icon(e.cmd)).keys(e.default_keys).show(ui).clicked() {
                            // Juste après « { », avec ses raccourcis par défaut, à changer.
                            let at = text.find('{').map_or(0, |b| text[..=b].chars().count());
                            let comma = if present.is_empty() { "" } else { "," };
                            edit = Some((at..at, format!("\n  \"{}\": {}{}", e.id, default_value(e), comma)));
                            ui.close();
                        }
                    }
                });
            });
        }

        let chip = |pt: &egui::Painter, x: f32, text: String, color: Color32| -> f32 {
            let g = pt.layout_no_wrap(text, FontId::proportional(11.5), color);
            let r = Rect::from_min_size(pos2(x, y1 - 9.0), vec2(g.size().x + 14.0, 18.0));
            pt.rect_filled(r, 9.0, color.gamma_multiply(0.14));
            pt.galley(pos2(r.min.x + 7.0, y1 - g.size().y / 2.0), g, color);
            r.max.x + 6.0
        };
        let none = || t("aucun").to_string();
        let shown = |k: &str| if k.is_empty() { none() } else { crate::i18n::shortcut(k) };
        let (title, title_color, line2) = match (entry, on_key.as_deref()) {
            (Some(e), _) => {
                let mut x = bar.min.x + 34.0;
                let g = pt.layout_no_wrap(e.id.to_string(), FontId::monospace(12.5), theme::ACCENT_TEXT);
                pt.galley(pos2(x, y1 - g.size().y / 2.0), g.clone(), theme::ACCENT_TEXT);
                x += g.size().x + 10.0;
                x = chip(&pt, x, e.label().to_string(), theme::TEXT);
                let group = commands::group(e.cmd);
                if !group.is_empty() {
                    x = chip(&pt, x, group.to_string(), commands::tint(e.cmd));
                }
                if e.scope == Scope::Fixed {
                    chip(&pt, x, t("fixe, pas personnalisable").to_string(), theme::FAINT);
                }
                let line2 = tr!("Par défaut : {}   ·   en vigueur : {}   ·   {} ou null retire le raccourci ; une liste {} en donne plusieurs", shown(e.default_keys), shown(e.keys()), r#""""#, r#"["…", "…"]"#);
                (None, theme::TEXT, line2)
            }
            (None, Some(k)) if !k.starts_with('$') => (Some(k.to_string()), theme::DANGER, t("Commande inconnue : elle est ignorée (voir « Ajouter un raccourci » pour les ids)").to_string()),
            _ => (
                Some(t("Raccourcis clavier").to_string()),
                theme::TEXT,
                tr!("Placez le curseur sur un id pour son aide · {} commandes · appliqué à l'enregistrement · ex. {}", ENTRIES.len(), format!("\"duplicate_line\": \"{}\"", keymap::example())),
            ),
        };
        if let Some(title) = title {
            let g = pt.layout_no_wrap(title, widgets::medium(12.5), title_color);
            pt.galley(pos2(bar.min.x + 34.0, y1 - g.size().y / 2.0), g, title_color);
        }
        let mut job = egui::text::LayoutJob::simple_singleline(line2, FontId::proportional(12.0), theme::MUTED);
        job.wrap = egui::text::TextWrapping { max_width: (rx.max(bar.max.x - 10.0) - bar.min.x - 44.0).max(50.0), max_rows: 1, break_anywhere: false, overflow_character: Some('…') };
        let g = pt.layout_job(job);
        pt.galley(pos2(bar.min.x + 34.0, y2 - g.size().y / 2.0), g, theme::MUTED);

        if let Some((range, text)) = edit
            && let Some(Tab::Editor(tab)) = self.tabs.get_mut(self.active)
        {
            tab.doc.seal_history();
            tab.doc.apply(vec![(range, text)], Kind::Other);
            tab.doc.seal_history();
        }
    }
}
