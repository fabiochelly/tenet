//! keymap.json dans Tenet : le fichier complet (toutes les commandes, une par ligne) réécrit à
//! l'ouverture par la commande « Raccourcis clavier » et au changement de langue, jamais
//! pendant qu'il a des modifications non enregistrées ; ↺ dans la marge devant chaque ligne
//! changée ; au-dessus, comme `settings_bar` pour settings.json, l'aide de la commande sous le
//! curseur et « Tout rétablir ». La vérification suit la frappe (dans les problèmes) ; le
//! fichier s'applique à l'enregistrement (`App::reload_keymap`).

use super::*;
use crate::commands::{ENTRIES, Scope};
use crate::keymap;
use crate::settings_help as help;

impl App {
    /// L'onglet de keymap.json, s'il est ouvert.
    fn keymap_tab(&mut self) -> Option<&mut EditorTab> {
        let path = keymap::path()?;
        self.tabs.iter_mut().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()) => Some(&mut **e),
            _ => None,
        })
    }

    /// Commande « Raccourcis clavier » : le fichier à jour, puis ouvert.
    pub(super) fn open_keymap(&mut self, ctx: &egui::Context) {
        let Some(path) = keymap::path() else { return };
        self.refresh_keymap_file(true);
        self.open(ctx, &path, None);
    }

    /// Réécrit keymap.json (changements gardés ; libellés, valeurs par défaut et nouvelles
    /// commandes à jour). Rien si l'onglet a des modifications non enregistrées, ou si
    /// `create` est faux et que le fichier n'existe pas.
    pub(super) fn refresh_keymap_file(&mut self, create: bool) {
        if !create && !keymap::path().is_some_and(|p| p.exists()) {
            return;
        }
        if self.keymap_tab().is_some_and(|t| t.doc.is_dirty()) {
            return;
        }
        match keymap::write_file() {
            Ok((text, dropped)) => {
                if let Some(t) = self.keymap_tab() {
                    t.doc.reload_from(&text);
                    t.disk = None;
                }
                self.keymap_checked = u64::MAX;
                if !dropped.is_empty() {
                    self.message = Some((tr!("keymap.json : commande(s) inconnue(s) retirée(s) : {}", dropped.join(", ")), true));
                }
            }
            Err(p) => self.message = Some((tr!("keymap.json : {}", p.message), true)),
        }
    }

    /// Les lignes changées de keymap.json, s'il est l'onglet actif (recalculées à chaque
    /// version du texte).
    pub(super) fn keymap_marks(&mut self) -> Vec<usize> {
        let Some(path) = keymap::path() else { return Vec::new() };
        let Some(Tab::Editor(tab)) = self.tabs.get(self.active) else { return Vec::new() };
        if tab.doc.path.as_deref() != Some(path.as_path()) {
            return Vec::new();
        }
        let v = tab.doc.version();
        if self.keymap_marks.0 != v {
            self.keymap_marks = (v, keymap::changed_lines(&tab.doc.rope.to_string(), &keymap::load_snapshot()));
        }
        self.keymap_marks.1.iter().map(|m| m.0).collect()
    }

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
            let (_, problems) = keymap::Keymap::from_text(&text, &keymap::load_snapshot());
            self.tool_diags.entry(path.clone()).or_default().insert("keymap.json", keymap::diagnostics(&text, &problems));
        }
        let line = tab.doc.line_of(tab.doc.primary().head);
        let line_text = tab.doc.line_text(line).into_owned();
        let on_key = help::key_on_line(&line_text);
        let entry = on_key.as_deref().and_then(|k| ENTRIES.iter().find(|e| e.id == k));
        let changed: Vec<(usize, &'static str)> = if self.keymap_marks.0 == version { self.keymap_marks.1.clone() } else { Vec::new() };

        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::hover());
        let pt = ui.painter().clone();
        pt.rect_filled(bar, 0.0, theme::FIELD);
        pt.hline(bar.x_range(), bar.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        icons::paint(&pt, Icon::Command, Rect::from_center_size(pos2(bar.min.x + 18.0, bar.min.y + 17.0), vec2(15.0, 15.0)), theme::ACCENT_TEXT);
        let y1 = bar.min.y + 17.0;
        let y2 = bar.min.y + 38.0;
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        let rx = bar.max.x - 10.0;

        // « Tout rétablir » : chaque ligne changée remise à son défaut (une seule annulation).
        if !changed.is_empty() {
            let label = tr!("↺ Tout rétablir ({})", changed.len());
            let g = pt.layout_no_wrap(label, widgets::semibold(12.0), theme::TEXT);
            let r = Rect::from_min_max(pos2(rx - g.size().x - 20.0, y1 - 12.0), pos2(rx, y1 + 12.0));
            let resp = ui.interact(r, ui.scope_id().with("keymap-revert-all"), Sense::click()).on_hover_text(t("Remet toutes les lignes changées à leur raccourci par défaut (à enregistrer ensuite)"));
            let h = widgets::ease(ctx, resp.id, resp.hovered());
            pt.rect(r, 6.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
            pt.galley(pos2(r.min.x + 10.0, y1 - g.size().y / 2.0), g, theme::TEXT);
            if resp.clicked()
                && let Some(Tab::Editor(tab)) = self.tabs.get(self.active)
            {
                for &(l, id) in &changed {
                    let old = tab.doc.line_text(l);
                    if let Some(new) = keymap::reverted_line(&old, id) {
                        let start = tab.doc.line_start(l);
                        edits.push((start..start + old.chars().count(), new));
                    }
                }
            }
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
                } else if changed.iter().any(|c| c.0 == line) {
                    chip(&pt, x, t("changé : ↺ dans la marge remet le défaut").to_string(), theme::ACCENT_TEXT);
                }
                let line2 = tr!("Par défaut : {}   ·   en vigueur : {}   ·   {} ou null retire le raccourci ; une liste {} en donne plusieurs", shown(e.default_keys), shown(e.keys()), r#""""#, r#"["…", "…"]"#);
                (None, theme::TEXT, line2)
            }
            (None, Some(k)) if !k.starts_with('$') => (Some(k.to_string()), theme::DANGER, t("Commande inconnue : elle est ignorée, et retirée quand Tenet réécrit le fichier").to_string()),
            _ => (
                Some(t("Raccourcis clavier").to_string()),
                theme::TEXT,
                tr!("{} commandes, une par ligne · Ctrl-F cherche un nom ou un raccourci · changez une valeur puis enregistrez · ↺ dans la marge remet le défaut", ENTRIES.len()),
            ),
        };
        if let Some(title) = title {
            let g = pt.layout_no_wrap(title, widgets::medium(12.5), title_color);
            pt.galley(pos2(bar.min.x + 34.0, y1 - g.size().y / 2.0), g, title_color);
        }
        let mut job = egui::text::LayoutJob::simple_singleline(line2, FontId::proportional(12.0), theme::MUTED);
        job.wrap = egui::text::TextWrapping { max_width: (bar.max.x - bar.min.x - 44.0).max(50.0), max_rows: 1, break_anywhere: false, overflow_character: Some('…') };
        let g = pt.layout_job(job);
        pt.galley(pos2(bar.min.x + 34.0, y2 - g.size().y / 2.0), g, theme::MUTED);

        if !edits.is_empty()
            && let Some(Tab::Editor(tab)) = self.tabs.get_mut(self.active)
        {
            tab.doc.seal_history();
            tab.doc.apply(edits, Kind::Other);
            tab.doc.seal_history();
        }
    }
}
