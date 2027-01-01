//! Le formulaire des réglages, à droite de settings.json (et de `.tenet/inspections.json`) :
//! toutes les clés, rangées par thème, chacune avec sa description, sa valeur par défaut, un
//! contrôle déduit de son type (interrupteur, choix, nombre, texte, liste, objet) et de quoi la
//! remettre par défaut. Le JSON reste la référence : chaque changement le réécrit aussitôt
//! (jsonedit : le reste du texte, commentaires compris, ne bouge pas), et une saisie à la main
//! dans le JSON se voit dans le formulaire à l'image suivante.
//!
//! La clé sous le curseur du JSON est mise en valeur (le formulaire défile jusqu'à elle) ; un
//! clic sur un champ amène le curseur du JSON sur sa clé.
//!
//! `inspection_levels` a son éditeur : la liste des inspections connues (inspectlist.rs), une
//! gravité à cocher pour chacune, pour tous les projets ou pour celui-ci.

use std::collections::BTreeMap;

use egui::{Color32, FontId, Rect, RichText, Sense, Stroke, Ui, vec2};
use serde_json::Value;

use super::*;
use crate::inspectlist;
use crate::jsonedit;
use crate::settings_help::{self as help, KeyDoc};

/// Ce que le formulaire édite.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Target {
    /// settings.json : toutes les clés.
    Settings,
    /// `.tenet/inspections.json` du projet : les clés d'inspection.
    Project(PathBuf),
}

/// Une retouche demandée par le formulaire : où (settings.json ou le fichier du projet), le
/// chemin de la clé, la nouvelle valeur (JSON écrit) ou None pour la retirer.
#[derive(Clone, Debug)]
pub(super) enum Change {
    Set { project: bool, path: Vec<String>, value: Option<String> },
    Unlist { project: bool, key: String, item: String },
}

#[derive(Default)]
pub(super) struct Form {
    pub search: String,
    /// Portée de l'éditeur d'inspections : ce projet plutôt que tous.
    pub project_scope: bool,
    pub only_changed: bool,
    pub inspect_filter: String,
    /// Texte en cours de saisie dans un champ (clé → texte), tant qu'il a le focus.
    editing: Option<(String, String)>,
    /// La clé sous le curseur du JSON à l'image précédente ; celle vers laquelle défiler.
    pub cursor_key: Option<String>,
    scroll_to: Option<String>,
    /// La liste complète demandée alors que le curseur est sur une clé (« ← Tous les réglages »).
    pub show_all: bool,
    /// La dernière valeur lisible du JSON (le formulaire la montre quand le texte est invalide).
    last_good: Option<Value>,
    /// Aperçus survolés (onglets, barre de défilement, palette).
    pub hover_tab_style: Option<String>,
    pub hover_scrollbar_style: Option<String>,
    pub hover_palette: Option<String>,
    /// Nombre de diagnostics des fichiers ouverts montrés à chaque cran du curseur global.
    pub level_counts: [usize; 5],
    /// Une action groupée qui attend confirmation (plus de 20 inspections) : les retouches, le
    /// nombre d'inspections touchées.
    pending: Option<(Vec<Change>, usize)>,
    /// Le raccourci par gravité : de laquelle, vers laquelle.
    bulk_from: Option<String>,
    bulk_to: Option<String>,
    /// Un « Parcourir » en cours : chemin de la clé et réponse du dialogue.
    browse: Option<(Vec<String>, crate::platform::DialogSlot)>,
    /// Les zones cliquables de l'image (« field:clé », « level:code:gravité ») : pour les tests.
    pub hits: Vec<(String, Rect)>,
}

/// Une clé qui garde un secret : jamais montrée en clair.
pub(super) fn secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.ends_with("_key") || k.contains("token") || k.contains("secret") || k.contains("password")
}

/// Une valeur `#rrggbb` ou `#rrggbbaa`.
fn color_of(s: &str) -> Option<Color32> {
    let h = s.strip_prefix('#')?;
    let n = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => Some(Color32::from_rgb(n(0)?, n(2)?, n(4)?)),
        8 => Some(Color32::from_rgba_unmultiplied(n(0)?, n(2)?, n(4)?, n(6)?)),
        _ => None,
    }
}

/// Bornes et pas d'un nombre : (min, max, pas), d'après la clé.
fn bounds(key: &str, float: bool) -> (f64, f64, f64) {
    match key {
        "scrollbar_radius" => (0.0, 11.0, 1.0),
        "code_font_size" | "ui_font_size" | "terminal_font_size" => (6.0, 40.0, 0.5),
        "line_height" => (1.0, 3.0, 0.05),
        "wheel_lines" => (1.0, 20.0, 1.0),
        _ if float => (0.0, 100.0, 0.05),
        _ => (0.0, 1_000_000.0, 1.0),
    }
}

/// Les codes signalés dans les fichiers ouverts : code (minuscules) → (analyseur, nombre).
fn seen_codes(raw: &HashMap<PathBuf, BTreeMap<&'static str, Vec<Diagnostic>>>) -> BTreeMap<String, (String, usize)> {
    let mut out: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for m in raw.values() {
        for (source, list) in m {
            for d in list {
                if let Some(c) = crate::suppress::code_of(d) {
                    let e = out.entry(c.to_lowercase()).or_insert_with(|| (source.to_string(), 0));
                    e.1 += 1;
                }
            }
        }
    }
    out
}

/// Le texte du fichier d'inspections du projet (vide : `{}`).
fn project_text(root: &Path) -> String {
    std::fs::read_to_string(crate::diagfilter::project_file(root)).ok().filter(|t| jsonedit::root(t).is_some()).unwrap_or_else(|| "{}\n".into())
}

/// Applique une retouche à un texte JSON.
pub(super) fn apply_change(text: &str, c: &Change) -> Option<String> {
    match c {
        Change::Set { path, value, .. } => {
            let p: Vec<&str> = path.iter().map(String::as_str).collect();
            jsonedit::set(text, &p, value.as_deref())
        }
        Change::Unlist { key, item, .. } => Some(jsonedit::remove_from_list(text, key, &Value::from(item.as_str())).unwrap_or_else(|| text.to_string())),
    }
}

/// Choisir la gravité `level` pour `code` : retire la clé si c'est le défaut, et sort le code
/// de `disabled_inspections`.
pub(super) fn level_changes(project: bool, code: &str, level: &str, default: &str, disabled: &[String]) -> Vec<Change> {
    let mut out = Vec::new();
    for d in disabled.iter().filter(|d| d.eq_ignore_ascii_case(code)) {
        out.push(Change::Unlist { project, key: "disabled_inspections".into(), item: d.clone() });
    }
    let value = (level != default).then(|| Value::from(level).to_string());
    out.push(Change::Set { project, path: vec!["inspection_levels".into(), code.into()], value });
    out
}

/// Au-delà, une action groupée demande confirmation.
pub(super) const CONFIRM_ABOVE: usize = 20;

/// Mettre toutes ces lignes à `level` (None : leur défaut) : les retouches, et le nombre
/// d'inspections qui changent vraiment.
pub(super) fn bulk_changes(rows: &[inspectlist::Row], level: Option<&str>, project: bool, disabled: &[String]) -> (Vec<Change>, usize) {
    let mut out = Vec::new();
    let mut n = 0;
    for r in rows {
        let cur = r.current.clone().unwrap_or_else(|| r.default.to_string());
        let target = level.unwrap_or(r.default);
        // Au défaut, mais écrit explicitement : la clé part aussi.
        if cur == target && (level.is_some() || r.current.is_none()) {
            continue;
        }
        n += 1;
        out.extend(level_changes(project, &r.code, target, r.default, disabled));
    }
    (out, n)
}

/// Un curseur à crans (du plus laxiste au plus sévère) : `steps` (valeur, libellé), la valeur
/// en cours, celle par défaut (marquée d'un point), et sous chaque cran une ligne facultative
/// (`notes`). Renvoie le cran choisi (clic ou glissé). Zones de test : « id:valeur ».
pub(super) fn notches(ui: &mut Ui, id: &str, steps: &[(String, String)], current: &str, default: &str, notes: Option<&[String]>, compact: bool, hits: &mut Vec<(String, Rect)>) -> Option<String> {
    let n = steps.len().max(1);
    let width = if compact { ui.available_width().min(70.0 * n as f32) } else { ui.available_width() };
    let label_h = if compact { 13.0 } else { 15.0 };
    let note_h = if notes.is_some() { 14.0 } else { 0.0 };
    let (r, resp) = ui.allocate_exact_size(vec2(width, 16.0 + label_h + note_h + 2.0), Sense::click_and_drag());
    let pad = if compact { 22.0 } else { 30.0 };
    let x_of = |i: usize| if n == 1 { r.center().x } else { egui::lerp(r.left() + pad..=r.right() - pad, i as f32 / (n - 1) as f32) };
    let cy = r.top() + 8.0;
    let cur = steps.iter().position(|(v, _)| v == current);
    let pt = ui.painter();
    pt.line_segment([egui::pos2(x_of(0), cy), egui::pos2(x_of(n - 1), cy)], Stroke::new(3.0, theme::BORDER_STRONG));
    if let Some(c) = cur {
        pt.line_segment([egui::pos2(x_of(0), cy), egui::pos2(x_of(c), cy)], Stroke::new(3.0, theme::ACCENT_FILL));
    }
    let font = FontId::proportional(if compact { 10.5 } else { 11.5 });
    for (i, (v, label)) in steps.iter().enumerate() {
        let x = x_of(i);
        let on = cur == Some(i);
        let reached = cur.is_some_and(|c| i <= c);
        pt.circle_filled(egui::pos2(x, cy), 4.0, if reached { theme::ACCENT } else { theme::BORDER_STRONG });
        pt.text(egui::pos2(x, cy + 9.0), egui::Align2::CENTER_TOP, label, font.clone(), if on { theme::ACCENT_TEXT } else { theme::MUTED });
        // Le cran par défaut : un point sous le libellé.
        if v == default {
            pt.circle_filled(egui::pos2(x, cy + 9.0 + label_h + 1.0), 2.0, theme::FAINT);
        }
        if let Some(notes) = notes
            && let Some(note) = notes.get(i)
        {
            pt.text(egui::pos2(x, cy + 9.0 + label_h + 4.0), egui::Align2::CENTER_TOP, note, FontId::proportional(10.5), theme::FAINT);
        }
        let half = if n == 1 { r.width() / 2.0 } else { (x_of(1) - x_of(0)) / 2.0 };
        hits.push((format!("{id}:{v}"), Rect::from_center_size(egui::pos2(x, cy), vec2(half.max(8.0), 14.0))));
    }
    if let Some(c) = cur {
        pt.circle_filled(egui::pos2(x_of(c), cy), 7.0, Color32::WHITE);
        pt.circle_stroke(egui::pos2(x_of(c), cy), 7.0, Stroke::new(2.0, theme::ACCENT));
    }
    hits.push((id.to_string(), r));
    if (resp.clicked() || resp.dragged())
        && let Some(p) = resp.interact_pointer_pos()
    {
        let i = (0..n).min_by(|a, b| (x_of(*a) - p.x).abs().total_cmp(&(x_of(*b) - p.x).abs())).unwrap_or(0);
        if steps.get(i).is_some_and(|(v, _)| v != current) {
            return steps.get(i).map(|(v, _)| v.clone());
        }
    }
    None
}

/// Le nom d'un niveau d'affichage (cran des curseurs globaux et par analyseur).
fn level_name(l: crate::diagfilter::Level) -> &'static str {
    use crate::diagfilter::Level;
    match l {
        Level::None => t("Aucun"),
        Level::Errors => t("Erreurs"),
        Level::Warnings => t("Avertissements"),
        Level::Weak => t("Faibles"),
        Level::All => t("Infos"),
    }
}

/// Le seuil d'un analyseur : un curseur sur les crans qu'il produit (plus « aucun »), un
/// interrupteur s'il n'en produit qu'un. Écrit `diagnostics_level_by_source.<clé>` ; le cran le
/// plus sévère retire l'entrée.
fn group_slider(ui: &mut Ui, form: &mut Form, key: &str, by_source: &serde_json::Map<String, Value>, project: bool, changes: &mut Vec<Change>) {
    use crate::diagfilter::Level;
    let levels = inspectlist::group_levels(key);
    let steps: Vec<(String, String)> = std::iter::once(Level::None).chain(levels.iter().map(|l| Level::up_to(l))).map(|l| (l.key().to_string(), level_name(l).to_string())).collect();
    let top = steps.last().map(|s| s.0.clone()).unwrap_or_default();
    let set = by_source.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).and_then(|(_, v)| v.as_str()).map(|v| Level::parse(v));
    // Un seuil plus sévère que ce que produit l'analyseur : son cran le plus haut.
    let cur = set.map_or(top.clone(), |l| steps.iter().find(|(v, _)| Level::parse(v) >= l).map_or(top.clone(), |s| s.0.clone()));
    let path = vec!["diagnostics_level_by_source".to_string(), key.to_string()];
    let pick = if steps.len() == 2 {
        let on = cur != "none";
        let resp = toggle(ui, on);
        form.hits.push((format!("source:{key}"), resp.rect));
        resp.clicked().then(|| if on { "none".to_string() } else { top.clone() })
    } else {
        notches(ui, &format!("source:{key}"), &steps, &cur, &top, None, true, &mut form.hits)
    };
    if let Some(v) = pick {
        changes.push(Change::Set { project, path, value: (v != top).then(|| Value::from(v).to_string()) });
    }
}

/// Un interrupteur./// Un interrupteur.
fn toggle(ui: &mut Ui, on: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(34.0, 18.0), Sense::click());
    let k = ui.ctx().animate_bool(resp.id, on);
    let pt = ui.painter();
    pt.rect(r, 9.0, theme::mix(theme::RAISE_2, theme::ACCENT_FILL, k), Stroke::new(1.0, theme::mix(theme::BORDER_STRONG, theme::ACCENT, k)), egui::StrokeKind::Inside);
    let x = egui::lerp(r.min.x + 9.0..=r.max.x - 9.0, k);
    pt.circle_filled(egui::pos2(x, r.center().y), 6.0, Color32::WHITE);
    resp
}

/// Des boutons segmentés ; renvoie celui cliqué et celui survolé.
/// Un champ de recherche : une loupe à gauche, sans texte d'invite.
fn search_field(ui: &mut Ui, text: &mut String, width: f32) -> egui::Response {
    Frame::new()
        .fill(theme::RAISE)
        .stroke(Stroke::new(1.0, theme::BORDER))
        .corner_radius(6.0)
        .inner_margin(Margin { left: 26, right: 6, top: 3, bottom: 3 })
        .show(ui, |ui| {
            let resp = ui.add(egui::TextEdit::singleline(text).frame(egui::Frame::NONE).desired_width((width - 34.0).max(40.0)));
            let r = resp.rect;
            crate::icons::paint(ui.painter(), crate::icons::Icon::IjSearch, Rect::from_center_size(egui::pos2(r.left() - 13.0, r.center().y), vec2(14.0, 14.0)), theme::MUTED);
            resp
        })
        .inner
}

fn segmented(ui: &mut Ui, id: &str, items: &[(String, String)], current: &str, default: &str, hits: &mut Vec<(String, Rect)>) -> (Option<String>, Option<String>) {
    let mut clicked = None;
    let mut hovered = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        // Les boutons ne grossissent pas au survol (egui les « gonfle » d'un pixel).
        let w = &mut ui.visuals_mut().widgets;
        w.hovered.expansion = 0.0;
        w.active.expansion = 0.0;
        for (value, label) in items {
            let on = value == current;
            let text = RichText::new(label).size(11.5).color(if on { Color32::WHITE } else if value == default { theme::TEXT } else { theme::MUTED });
            let b = egui::Button::new(text).fill(if on { theme::ACCENT_FILL } else { theme::RAISE }).stroke(Stroke::new(1.0, if on { theme::ACCENT } else { theme::BORDER })).corner_radius(5.0).min_size(vec2(0.0, 20.0));
            let resp = ui.add(b);
            hits.push((format!("{id}:{value}"), resp.rect));
            let resp = if value == default { resp.on_hover_text(t("Valeur par défaut")) } else { resp };
            if resp.hovered() {
                hovered = Some(value.clone());
            }
            if resp.clicked() {
                clicked = Some(value.clone());
            }
        }
    });
    (clicked, hovered)
}

impl App {
    /// Ce que montre le formulaire pour l'onglet actif, s'il y a lieu.
    pub(super) fn form_target(&self) -> Option<Target> {
        let Some(Tab::Editor(tab)) = self.tabs.get(self.active) else { return None };
        let path = tab.doc.path.as_deref()?;
        if crate::settings::path().as_deref() == Some(path) {
            return Some(Target::Settings);
        }
        (path == crate::diagfilter::project_file(&self.root)).then(|| Target::Project(path.to_path_buf()))
    }

    /// Le panneau de droite (avant l'éditeur : il prend sa place à droite).
    pub(super) fn settings_form_panel(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let Some(target) = self.form_target() else {
            self.form.hover_tab_style = None;
            self.form.hover_scrollbar_style = None;
            self.form.hover_palette = None;
            return;
        };
        if self.state.settings_form_hidden {
            Panel::right("settings-form-folded").frame(Frame::new().fill(theme::FIELD)).resizable(false).exact_size(30.0).show(ui, |ui| {
                let r = Rect::from_min_size(ui.max_rect().min + vec2(3.0, 6.0), vec2(24.0, 24.0));
                let resp = ui.interact(r, ui.scope_id().with("unfold"), Sense::click()).on_hover_text(t("Afficher le formulaire des réglages"));
                self.form.hits.clear();
                self.form.hits.push(("unfold".into(), r));
                ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, "«", widgets::semibold(15.0), if resp.hovered() { theme::TEXT } else { theme::MUTED });
                if resp.clicked() {
                    self.state.settings_form_hidden = false;
                    self.state.save();
                }
            });
            return;
        }
        let width = (ui.available_width() * 0.42).clamp(340.0, 560.0);
        Panel::right("settings-form").frame(Frame::new().fill(theme::FIELD).inner_margin(Margin::symmetric(12, 10))).resizable(true).default_size(width).size_range(280.0..=1000.0).show(ui, |ui| self.settings_form(ctx, ui, &target));
    }

    fn settings_form(&mut self, ctx: &egui::Context, ui: &mut Ui, target: &Target) {
        ui.set_max_width(ui.available_width());
        self.form.hits.clear();
        self.form.hover_tab_style = None;
        self.form.hover_scrollbar_style = None;
        self.form.hover_palette = None;
        let Some(Tab::Editor(tab)) = self.tabs.get(self.active) else { return };
        let text = tab.doc.rope.to_string();
        let head = tab.doc.primary().head;
        let head_byte = tab.doc.rope.char_to_byte(head.min(tab.doc.rope.len_chars()));
        // La clé sous le curseur : mise en valeur, et le formulaire y défile quand elle change.
        // Texte illisible (une clé en cours de frappe) : la vue ne change pas, pour ne pas
        // clignoter.
        let cursor_key = if jsonedit::root(&text).is_some() { jsonedit::key_at(&text, head_byte) } else { self.form.cursor_key.clone() };
        if cursor_key != self.form.cursor_key {
            self.form.scroll_to = cursor_key.clone();
            self.form.cursor_key = cursor_key.clone();
            self.form.show_all = false;
        }
        let project_file = matches!(target, Target::Project(_));
        // La clé seule à montrer : celle du curseur (les clés d'inspection : leur éditeur).
        let single: Option<&'static KeyDoc> = if project_file || self.form.show_all {
            None
        } else {
            cursor_key.as_deref().map(|k| if k == "disabled_inspections" { "inspection_levels" } else { k }).and_then(help::get)
        };
        let parsed: Option<Value> = serde_json::from_str(&text).ok().filter(Value::is_object);
        let valid = parsed.is_some();
        if let Some(v) = &parsed {
            self.form.last_good = Some(v.clone());
        }
        let current = parsed.or_else(|| self.form.last_good.clone()).unwrap_or_else(|| Value::Object(Default::default()));

        // En-tête : titre, repli, recherche.
        let mut changes: Vec<Change> = Vec::new();
        let mut goto: Option<String> = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new(if project_file { t("Inspections du projet") } else { t("Réglages") }).font(widgets::semibold(14.0)).color(theme::TEXT));
            // À droite, sans disposition de droite à gauche (qui élargirait le panneau).
            ui.add_space((ui.available_width() - 22.0).max(0.0));
            {
                let resp = ui.add(egui::Button::new(RichText::new("»").size(14.0).color(theme::MUTED)).frame(false)).on_hover_text(t("Replier le formulaire"));
                self.form.hits.push(("fold".into(), resp.rect));
                if resp.clicked() {
                    self.state.settings_form_hidden = true;
                    self.state.save();
                }
            }
        });
        ui.add_space(6.0);
        if single.is_some() {
            let resp = ui.add(egui::Button::new(RichText::new(t("← Tous les réglages")).size(11.5).color(theme::ACCENT_TEXT)).frame(false));
            self.form.hits.push(("all".into(), resp.rect));
            if resp.clicked() {
                self.form.show_all = true;
            }
            ui.add_space(4.0);
        } else if !project_file {
            search_field(ui, &mut self.form.search, ui.available_width());
            ui.add_space(4.0);
        }
        if !valid {
            Frame::new().fill(widgets::alpha(theme::DANGER, 0.14)).corner_radius(6.0).inner_margin(Margin::same(8)).show(ui, |ui| {
                ui.label(RichText::new(t("Le JSON est invalide : le formulaire montre les dernières valeurs lisibles et attend que le texte soit corrigé.")).size(12.0).color(theme::DANGER));
            });
            ui.add_space(4.0);
        }
        ui.separator();

        let seen = seen_codes(&self.raw_diags);
        // Pour le curseur global : combien de diagnostics des fichiers ouverts à chaque cran.
        {
            let all: Vec<&Diagnostic> = self.tool_diags.values().flat_map(|m| m.values().flatten()).collect();
            for (i, l) in crate::diagfilter::Level::ALL.iter().enumerate() {
                self.form.level_counts[i] = all.iter().filter(|d| l.admits(d)).count();
            }
        }
        let root = self.root.clone();
        let theme_names: Vec<String> = theme::PALETTES.iter().map(|p| p.name.to_string()).collect();
        let mut browse_req: Option<Vec<String>> = None;
        let form = &mut self.form;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_max_width(ui.available_width());
            ui.add_enabled_ui(valid, |ui| {
                if let Some(k) = single {
                    let obj = current.as_object().cloned().unwrap_or_default();
                    field(ui, form, k, &obj, false, Some(k.key.as_str()), &seen, &root, &theme_names, &mut changes, &mut goto, &mut browse_req);
                    return;
                }
                if project_file {
                    let obj = current.as_object().cloned().unwrap_or_default();
                    for key in ["diagnostics_level", "inspection_levels"] {
                        let Some(k) = help::get(key) else { continue };
                        field(ui, form, k, &obj, true, cursor_key.as_deref(), &seen, &root, &theme_names, &mut changes, &mut goto, &mut browse_req);
                    }
                    return;
                }
                let obj = current.as_object().cloned().unwrap_or_default();
                let words: Vec<String> = settingskeys::fold(&form.search).split_whitespace().map(String::from).collect();
                for (g, (name, _, color)) in settingskeys::GROUPS.iter().enumerate() {
                    let keys: Vec<&KeyDoc> = help::keys()
                        .iter()
                        .filter(|k| settingskeys::group_of(&k.key) == g)
                        .filter(|k| {
                            let hay = settingskeys::fold(&format!("{} {} {}", k.key, k.doc, crate::i18n::t_doc(&k.doc)));
                            words.iter().all(|w| hay.contains(w.as_str()))
                        })
                        .collect();
                    if keys.is_empty() {
                        continue;
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.0, *color);
                        ui.label(RichText::new(t(name).to_uppercase()).font(widgets::semibold(11.0)).color(theme::MUTED));
                    });
                    ui.add_space(2.0);
                    for k in keys {
                        field(ui, form, k, &obj, false, cursor_key.as_deref(), &seen, &root, &theme_names, &mut changes, &mut goto, &mut browse_req);
                    }
                }
            });
        });

        // « Parcourir » : le dialogue, puis sa réponse.
        if let Some(path) = browse_req {
            let start = self.root.clone();
            self.form.browse = Some((path, crate::platform::file_dialog(ctx, crate::platform::DialogKind::OpenFile, t("Choisir un fichier"), start)));
        }
        let picked = self.form.browse.as_ref().and_then(|(path, slot)| slot.lock().ok().and_then(|mut s| s.take()).map(|r| (path.clone(), r)));
        if let Some((path, r)) = picked {
            self.form.browse = None;
            if let Some(p) = r {
                changes.push(Change::Set { project: false, path, value: Some(Value::from(p.to_string_lossy().into_owned()).to_string()) });
            }
        }
        if project_file {
            for c in &mut changes {
                match c {
                    Change::Set { project, .. } | Change::Unlist { project, .. } => *project = false,
                }
            }
        }
        self.apply_form_changes(changes);
        // Depuis la liste seulement : dans la vue d'une clé, le curseur y est déjà (et une clé
        // remise par défaut ne doit pas revenir).
        if let Some(key) = goto
            && single.is_none()
        {
            self.form_goto(&key);
        }
    }

    /// Écrit les retouches : dans le JSON de l'onglet actif, ou dans le fichier du projet.
    pub(super) fn apply_form_changes(&mut self, changes: Vec<Change>) {
        if changes.is_empty() {
            return;
        }
        let (doc_changes, project_changes): (Vec<Change>, Vec<Change>) = changes.into_iter().partition(|c| !matches!(c, Change::Set { project: true, .. } | Change::Unlist { project: true, .. }));
        if !doc_changes.is_empty()
            && let Some(Tab::Editor(tab)) = self.tabs.get_mut(self.active)
        {
            let old = tab.doc.rope.to_string();
            let mut new = old.clone();
            for c in &doc_changes {
                if let Some(t) = apply_change(&new, c) {
                    new = t;
                }
            }
            if new != old {
                let (a, b, with) = jsonedit::char_diff(&old, &new);
                tab.doc.seal_history();
                tab.doc.apply(vec![(a..b, with)], Kind::Other);
                tab.doc.seal_history();
                // Le fichier du projet ouvert : enregistré tout de suite (il est lu sur le disque).
                if tab.doc.path.as_deref() == Some(crate::diagfilter::project_file(&self.root).as_path()) {
                    let _ = tab.doc.save();
                    self.reset_diag_rules();
                    self.refilter_all();
                }
            }
        }
        if !project_changes.is_empty() {
            let file = crate::diagfilter::project_file(&self.root);
            let old = project_text(&self.root);
            let mut new = old.clone();
            for c in &project_changes {
                if let Some(t) = apply_change(&new, c) {
                    new = t;
                }
            }
            if new != old {
                if let Some(dir) = file.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Err(e) = std::fs::write(&file, &new) {
                    self.message = Some((tr!("Réglages : {}", e), true));
                }
                // Ouvert dans un onglet : remis à jour.
                for tab in &mut self.tabs {
                    if let Tab::Editor(t) = tab
                        && t.doc.path.as_deref() == Some(file.as_path())
                    {
                        t.doc.reload_from(&new);
                    }
                }
                self.reset_diag_rules();
                self.refilter_all();
            }
        }
    }

    /// Met le curseur du JSON sur la valeur de `key`.
    pub(super) fn form_goto(&mut self, key: &str) {
        let Some(Tab::Editor(tab)) = self.tabs.get_mut(self.active) else { return };
        let mut text = tab.doc.rope.to_string();
        // Absente : ajoutée avec sa valeur par défaut.
        if jsonedit::value_offset(&text, key).is_none()
            && let Some(k) = help::get(key)
            && let Some(new) = jsonedit::set(&text, &[key], Some(&k.default.to_string()))
        {
            let (a, b, with) = jsonedit::char_diff(&text, &new);
            tab.doc.seal_history();
            tab.doc.apply(vec![(a..b, with)], Kind::Other);
            tab.doc.seal_history();
            text = new;
        }
        self.form.show_all = false;
        let Some(off) = jsonedit::value_offset(&text, key) else { return };
        let c = tab.doc.rope.byte_to_char(off);
        tab.doc.set_cursor(c, false);
        tab.doc.reveal_cursors();
        tab.view.reveal();
        // Pas de défilement du formulaire : il est déjà sur la clé.
        self.form.cursor_key = Some(key.to_string());
        self.form.scroll_to = None;
    }
}

/// Un champ du formulaire.
#[allow(clippy::too_many_arguments)]
fn field(
    ui: &mut Ui,
    form: &mut Form,
    k: &KeyDoc,
    obj: &serde_json::Map<String, Value>,
    in_project_file: bool,
    cursor_key: Option<&str>,
    seen: &BTreeMap<String, (String, usize)>,
    root: &Path,
    theme_names: &[String],
    changes: &mut Vec<Change>,
    goto: &mut Option<String>,
    browse: &mut Option<Vec<String>>,
) {
    let key = k.key.as_str();
    let present = obj.contains_key(key);
    let value = obj.get(key).cloned().unwrap_or_else(|| k.default.clone());
    let here = cursor_key == Some(key);
    let set = |v: Option<String>| Change::Set { project: false, path: vec![key.to_string()], value: v };
    let frame = Frame::new()
        .fill(if here { widgets::alpha(theme::ACCENT, 0.10) } else { theme::SOLID })
        .stroke(Stroke::new(1.0, if here { widgets::alpha(theme::ACCENT, 0.7) } else { theme::BORDER }))
        .corner_radius(8.0)
        .inner_margin(Margin::symmetric(10, 8));
    let out = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(key).font(FontId::monospace(12.5)).color(if here { theme::ACCENT_TEXT } else { theme::TEXT }));
            if present {
                ui.label(RichText::new(t("modifié")).size(10.5).color(theme::ORANGE)).on_hover_text(t("Écrit dans le fichier : diffère peut-être du défaut"));
            }
            if present && !in_project_file {
                ui.add_space((ui.available_width() - 96.0).max(0.0));
                {
                    let resp = ui.add(egui::Button::new(RichText::new(t("Défaut")).size(11.0).color(theme::MUTED)).fill(theme::RAISE).corner_radius(5.0)).on_hover_text(t("Remettre par défaut : retire la clé du fichier"));
                    form.hits.push((format!("reset:{key}"), resp.rect));
                    if resp.clicked() {
                        changes.push(set(None));
                    }
                }
            }
        });
        let doc = if k.doc.is_empty() { t("Pas de description").to_string() } else { crate::i18n::t_doc(&k.doc) };
        ui.label(RichText::new(doc).size(11.5).color(theme::MUTED));
        ui.add_space(4.0);
        control(ui, form, k, &value, obj, in_project_file, seen, root, theme_names, changes, browse);
        if !secret(key) && !matches!(k.default, Value::Object(_)) {
            let d = serde_json::to_string(&k.default).unwrap_or_default();
            let d: String = d.chars().take(60).collect();
            ui.label(RichText::new(tr!("défaut : {}", d)).size(10.5).color(theme::FAINT));
        }
    });
    let r = out.response.rect;
    form.hits.push((format!("field:{key}"), r));
    if form.scroll_to.as_deref() == Some(key) {
        ui.scroll_to_rect(r, Some(Align::Min));
        form.scroll_to = None;
    }
    // Un clic dans le champ (au relâché, après celui du contrôle) : le curseur du JSON sur
    // la clé.
    if ui.input(|i| i.pointer.primary_clicked()) && ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| r.contains(p)) && ui.is_rect_visible(r) {
        *goto = Some(key.to_string());
    }
    ui.add_space(6.0);
}

/// Le contrôle d'une valeur, d'après son type.
#[allow(clippy::too_many_arguments)]
fn control(
    ui: &mut Ui,
    form: &mut Form,
    k: &KeyDoc,
    value: &Value,
    obj: &serde_json::Map<String, Value>,
    in_project_file: bool,
    seen: &BTreeMap<String, (String, usize)>,
    root: &Path,
    theme_names: &[String],
    changes: &mut Vec<Change>,
    browse: &mut Option<Vec<String>>,
) {
    let key = k.key.as_str();
    let set = |v: Option<String>| Change::Set { project: false, path: vec![key.to_string()], value: v };
    // Retire la clé quand la valeur revient au défaut.
    let put = |v: Value| if v == k.default { set(None) } else { set(Some(v.to_string())) };
    match key {
        "inspection_levels" => return inspections(ui, form, obj, in_project_file, seen, root, changes),
        "diagnostics_level" => {
            use crate::diagfilter::Level;
            let cur = Level::parse(value.as_str().unwrap_or("all"));
            let steps: Vec<(String, String)> = Level::ALL.iter().map(|l| (l.key().to_string(), level_name(*l).to_string())).collect();
            let notes: Vec<String> = form.level_counts.iter().map(|n| tr!("{} diag.", n)).collect();
            if let Some(v) = notches(ui, "diagnostics_level", &steps, cur.key(), "all", Some(&notes), false, &mut form.hits) {
                changes.push(put(Value::from(v)));
            }
            // Ce que montre le cran choisi.
            let desc = match cur {
                Level::None => t("Plus aucun diagnostic, sauf les erreurs de syntaxe."),
                Level::Errors => t("Le code ne montre que ce qui casse : erreurs de syntaxe, noms inconnus, mauvais appels."),
                Level::Warnings => t("Rien d'autre : ni faibles, ni informations, ni pointillés."),
                Level::Weak => t("Erreurs et avertissements ; les avertissements faibles en pointillé discret, hors de la gouttière."),
                Level::All => t("Chaque diagnostic avec son style, jusqu'aux informations."),
            };
            ui.add_space(4.0);
            ui.label(RichText::new(desc).size(11.5).color(theme::TEXT));
            if cur != Level::Warnings {
                ui.label(RichText::new(tr!("« {} » : {}", level_name(Level::Warnings), t("le plus simple pour ne plus voir les faibles"))).size(10.5).color(theme::SUCCESS));
            }
            return;
        }
        "diagnostics_level_by_source" => {
            let by = value.as_object().cloned().unwrap_or_default();
            for (tool, key) in [("Tenet · PHP", "tenet"), ("Tenet · SQL", "sql"), ("Mago", "mago"), ("PHPStan", "phpstan"), ("intelephense", "intelephense"), ("ty", "ty"), ("basedpyright", "basedpyright"), ("ruff", "ruff"), ("oxlint", "oxlint")] {
                ui.horizontal(|ui| {
                    ui.add_sized(vec2(90.0, 18.0), egui::Label::new(RichText::new(tool).size(11.5).color(theme::TEXT)));
                    group_slider(ui, form, key, &by, false, changes);
                });
            }
            return;
        }
        _ => {}
    }
    match &k.default {        _ => {}
    }
    match &k.default {
        Value::Bool(_) => {
            let on = value.as_bool().unwrap_or(false);
            let resp = toggle(ui, on);
            form.hits.push((format!("toggle:{key}"), resp.rect));
            if resp.clicked() {
                changes.push(put(Value::Bool(!on)));
            }
        }
        _ if !k.values.is_empty() || key == "syntax_theme" => {
            let cur = value.as_str().unwrap_or_default().to_string();
            let values: Vec<String> = if key == "syntax_theme" && k.values.is_empty() { theme_names.to_vec() } else { k.values.clone() };
            let short = values.len() <= 5 && values.iter().map(|v| v.chars().count()).sum::<usize>() < 40;
            let default = k.default.as_str().unwrap_or_default();
            if short {
                let items: Vec<(String, String)> = values.iter().map(|v| (v.clone(), v.clone())).collect();
                let (clicked, hovered) = segmented(ui, key, &items, &cur, default, &mut form.hits);
                if let Some(v) = clicked {
                    changes.push(put(Value::from(v)));
                }
                hover_preview(form, key, hovered);
            } else {
                let mut hovered = None;
                egui::ComboBox::from_id_salt(("form-combo", key)).selected_text(if cur.is_empty() { t("(défaut)").to_string() } else { cur.clone() }).width(ui.available_width().min(320.0)).icon(widgets::combo_chevron).show_ui(ui, |ui| {
                    for v in &values {
                        let label = if v == default { format!("{v}  · {}", t("défaut")) } else { v.clone() };
                        let resp = ui.selectable_label(*v == cur, label);
                        if resp.hovered() {
                            hovered = Some(v.clone());
                        }
                        if resp.clicked() {
                            changes.push(put(Value::from(v.as_str())));
                        }
                    }
                });
                hover_preview(form, key, hovered);
                // Valeurs ouvertes (modèles) : un nom libre aussi.
                if k.default.is_string() && help_open(key) {
                    text_field(ui, form, k, value, changes, browse);
                }
            }
        }
        Value::Number(n) => {
            let float = n.is_f64();
            let (lo, hi, step) = bounds(key, float);
            let mut v = value.as_f64().unwrap_or(0.0);
            let before = v;
            let resp = if key == "scrollbar_radius" || (hi - lo) <= 40.0 && !float {
                ui.add(egui::Slider::new(&mut v, lo..=hi).step_by(step).integer())
            } else {
                ui.add(egui::DragValue::new(&mut v).range(lo..=hi).speed(step).max_decimals(if float { 2 } else { 0 }))
            };
            form.hits.push((format!("number:{key}"), resp.rect));
            if v != before {
                let nv = if float { serde_json::Number::from_f64((v * 100.0).round() / 100.0).map(Value::Number).unwrap_or(Value::Null) } else { Value::from(v.round() as i64) };
                changes.push(put(nv));
            }
        }
        Value::Null if k.numeric => {
            let mut auto = value.is_null();
            ui.horizontal(|ui| {
                if crate::widgets::checkbox(ui, &mut auto, t("automatique")).changed() {
                    changes.push(if auto { set(None) } else { set(Some("14".into())) });
                }
                if let Some(mut v) = value.as_f64() {
                    let before = v;
                    ui.add(egui::DragValue::new(&mut v).range(4.0..=60.0).speed(0.5));
                    if v != before {
                        changes.push(set(Some(v.to_string())));
                    }
                }
            });
        }
        Value::String(_) | Value::Null => text_field(ui, form, k, value, changes, browse),
        Value::Array(_) => {
            let items: Vec<String> = value.as_array().map(|a| a.iter().map(|v| v.as_str().map_or_else(|| v.to_string(), String::from)).collect()).unwrap_or_default();
            let mut new_items = items.clone();
            let mut remove = None;
            for (i, it) in items.iter().enumerate() {
                ui.horizontal(|ui| {
                    let id = format!("{key}[{i}]");
                    let mut s = match &form.editing {
                        Some((e, s)) if *e == id => s.clone(),
                        _ => it.clone(),
                    };
                    let resp = ui.add(egui::TextEdit::singleline(&mut s).desired_width((ui.available_width() - 44.0).max(40.0)).font(FontId::monospace(12.0)));
                    track(form, &id, &s, &resp);
                    if resp.changed() {
                        new_items[i] = s;
                    }
                    if ui.small_button("×").on_hover_text(t("Retirer")).clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                new_items.remove(i);
            }
            if ui.small_button(t("+ Ajouter")).clicked() {
                new_items.push(String::new());
            }
            if new_items != items {
                changes.push(put(Value::from(new_items)));
            }
        }
        Value::Object(_) => {
            // Objet : une ligne par entrée (nom, valeur) ; une valeur non textuelle s'écrit en JSON.
            let map = value.as_object().cloned().unwrap_or_default();
            let mut rename: Option<(String, String)> = None;
            for (name, v) in &map {
                ui.horizontal(|ui| {
                    let id = format!("{key}.{name}#name");
                    let mut n = match &form.editing {
                        Some((e, s)) if *e == id => s.clone(),
                        _ => name.clone(),
                    };
                    let resp = ui.add(egui::TextEdit::singleline(&mut n).desired_width(110.0).font(FontId::monospace(12.0)));
                    track(form, &id, &n, &resp);
                    if resp.lost_focus() && n != *name && !n.is_empty() {
                        rename = Some((name.clone(), n));
                    }
                    let vid = format!("{key}.{name}");
                    let shown = v.as_str().map_or_else(|| v.to_string(), String::from);
                    let mut s = match &form.editing {
                        Some((e, s)) if *e == vid => s.clone(),
                        _ => shown,
                    };
                    let resp = ui.add(egui::TextEdit::singleline(&mut s).desired_width((ui.available_width() - 84.0).max(40.0)).font(FontId::monospace(12.0)));
                    track(form, &vid, &s, &resp);
                    if resp.changed() {
                        let nv = if v.is_string() { Value::from(s.as_str()) } else { serde_json::from_str(&s).unwrap_or(Value::Null) };
                        if !nv.is_null() {
                            changes.push(Change::Set { project: false, path: vec![key.into(), name.clone()], value: Some(nv.to_string()) });
                        }
                    }
                    if key == "tools" && ui.small_button("…").on_hover_text(t("Parcourir")).clicked() {
                        *browse = Some(vec![key.into(), name.clone()]);
                    }
                    if ui.small_button("×").on_hover_text(t("Retirer")).clicked() {
                        changes.push(Change::Set { project: false, path: vec![key.into(), name.clone()], value: None });
                    }
                });
            }
            if let Some((old, new)) = rename
                && let Some(v) = map.get(&old)
            {
                changes.push(Change::Set { project: false, path: vec![key.into(), old], value: None });
                changes.push(Change::Set { project: false, path: vec![key.into(), new], value: Some(v.to_string()) });
            }
            if ui.small_button(t("+ Ajouter")).clicked() {
                let sample = map.values().next().map_or(Value::from(""), |v| if v.is_array() { Value::Array(Vec::new()) } else { Value::from("") });
                let mut n = 1;
                let mut name = t("nouveau").to_string();
                while map.contains_key(&name) {
                    n += 1;
                    name = format!("{}{n}", t("nouveau"));
                }
                changes.push(Change::Set { project: false, path: vec![key.into(), name], value: Some(sample.to_string()) });
            }
        }
    }
}

fn help_open(key: &str) -> bool {
    key.ends_with("_model")
}

/// Garde le texte d'un champ tant qu'il a le focus (la valeur du JSON l'emporte ensuite).
fn track(form: &mut Form, id: &str, s: &str, resp: &egui::Response) {
    if resp.has_focus() {
        form.editing = Some((id.to_string(), s.to_string()));
    } else if form.editing.as_ref().is_some_and(|(e, _)| e == id) {
        form.editing = None;
    }
}

fn hover_preview(form: &mut Form, key: &str, hovered: Option<String>) {
    match key {
        "tab_style" if hovered.is_some() => form.hover_tab_style = hovered,
        "scrollbar_style" if hovered.is_some() => form.hover_scrollbar_style = hovered,
        "syntax_theme" if hovered.is_some() => form.hover_palette = hovered,
        _ => {}
    }
}

/// Un champ de texte (masqué pour un secret ; « Parcourir » et pastille pour les chemins et
/// couleurs). Écrit à chaque frappe ; vide remet null pour une clé qui l'accepte.
fn text_field(ui: &mut Ui, form: &mut Form, k: &KeyDoc, value: &Value, changes: &mut Vec<Change>, browse: &mut Option<Vec<String>>) {
    let key = k.key.as_str();
    let cur = value.as_str().unwrap_or_default().to_string();
    ui.horizontal(|ui| {
        if let Some(c) = color_of(&cur) {
            let mut c = c;
            if ui.color_edit_button_srgba(&mut c).changed() {
                let [r, g, b, a] = c.to_srgba_unmultiplied();
                let hex = if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") };
                changes.push(Change::Set { project: false, path: vec![key.into()], value: Some(Value::from(hex).to_string()) });
            }
        }
        let mut s = match &form.editing {
            Some((e, s)) if e == key => s.clone(),
            _ => cur.clone(),
        };
        let pathish = key.ends_with("_path") || key.ends_with("_dir") || key.ends_with("_file");
        let w = ui.available_width() - if pathish { 48.0 } else { 0.0 };
        let mut edit = egui::TextEdit::singleline(&mut s).desired_width(w).font(FontId::monospace(12.0));
        if secret(key) {
            edit = edit.password(true).hint_text(t("secret, masqué"));
        } else if k.nullable {
            edit = edit.hint_text(t("(défaut)"));
        }
        let resp = ui.add(edit);
        form.hits.push((format!("text:{key}"), resp.rect));
        track(form, key, &s, &resp);
        if resp.changed() {
            let v = if s.is_empty() && k.nullable { Value::Null } else { Value::from(s.as_str()) };
            let v = if v == k.default { None } else { Some(v.to_string()) };
            changes.push(Change::Set { project: false, path: vec![key.into()], value: v });
        }
        if pathish && ui.small_button("…").on_hover_text(t("Parcourir")).clicked() {
            *browse = Some(vec![key.into()]);
        }
    });
}

/// L'éditeur de `inspection_levels` : une gravité à cocher par inspection.
fn inspections(ui: &mut Ui, form: &mut Form, obj: &serde_json::Map<String, Value>, in_project_file: bool, seen: &BTreeMap<String, (String, usize)>, root: &Path, changes: &mut Vec<Change>) {
    // Portée : settings.json, ou le fichier du projet.
    let project = in_project_file || form.project_scope;
    if !in_project_file {
        let items = vec![("all".to_string(), t("Tous les projets").to_string()), ("project".to_string(), t("Ce projet").to_string())];
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Portée :")).size(11.5).color(theme::MUTED));
            let (c, _) = segmented(ui, "scope", &items, if form.project_scope { "project" } else { "all" }, "all", &mut form.hits);
            if let Some(c) = c {
                form.project_scope = c == "project";
            }
        });
    }
    let source: serde_json::Map<String, Value> = if project && !in_project_file {
        serde_json::from_str::<Value>(&project_text(root)).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default()
    } else {
        obj.clone()
    };
    let levels: BTreeMap<String, String> = source.get("inspection_levels").and_then(|v| v.as_object()).map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default();
    let disabled: Vec<String> = source.get("disabled_inspections").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        search_field(ui, &mut form.inspect_filter, (ui.available_width() - 200.0).max(80.0));
        crate::widgets::checkbox(ui, &mut form.only_changed, t("seulement les modifiées"));
    });
    ui.add_space(4.0);
    let rows = inspectlist::rows(&levels, &disabled, seen, &form.inspect_filter, form.only_changed);
    // Une action groupée : une seule réécriture du JSON ; au-delà de 20 inspections, confirmée.
    let mut bulk: Option<(Vec<Change>, usize)> = None;
    if let Some((cs, n)) = form.pending.clone() {
        Frame::new().fill(widgets::alpha(theme::WARNING, 0.14)).corner_radius(6.0).inner_margin(Margin::same(8)).show(ui, |ui| {
            ui.label(RichText::new(tr!("Changer la gravité de {} inspections ?", n)).size(12.0).color(theme::TEXT));
            ui.horizontal(|ui| {
                let ok = ui.button(t("Confirmer"));
                form.hits.push(("bulk:confirm".into(), ok.rect));
                if ok.clicked() {
                    changes.extend(cs.clone());
                    form.pending = None;
                }
                if ui.button(t("Annuler")).clicked() {
                    form.pending = None;
                }
            });
        });
        ui.add_space(4.0);
    }
    // Par gravité actuelle : « Toutes les faibles → Désactivé ».
    {
        let all = inspectlist::rows(&levels, &disabled, seen, "", false);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("Toutes les")).size(11.0).color(theme::MUTED));
            let from = form.bulk_from.get_or_insert_with(|| "weak".into());
            egui::ComboBox::from_id_salt("bulk-from").selected_text(inspectlist::level_label(from)).width(110.0).icon(widgets::combo_chevron).show_ui(ui, |ui| {
                for l in inspectlist::LEVELS {
                    ui.selectable_value(from, l.to_string(), inspectlist::level_label(l));
                }
            });
            ui.label("→");
            let to = form.bulk_to.get_or_insert_with(|| "off".into());
            egui::ComboBox::from_id_salt("bulk-to").selected_text(if to.is_empty() { t("Défaut") } else { inspectlist::level_label(to) }).width(110.0).icon(widgets::combo_chevron).show_ui(ui, |ui| {
                for l in inspectlist::LEVELS {
                    ui.selectable_value(to, l.to_string(), inspectlist::level_label(l));
                }
                ui.selectable_value(to, String::new(), t("Défaut"));
            });
            let from = form.bulk_from.clone().unwrap_or_default();
            let to = form.bulk_to.clone().unwrap_or_default();
            let targets: Vec<inspectlist::Row> = all.into_iter().filter(|r| r.current.as_deref().unwrap_or(r.default) == from).collect();
            let resp = ui.add_enabled(!targets.is_empty(), egui::Button::new(tr!("Appliquer ({})", targets.len())));
            form.hits.push(("bulk-by-level".into(), resp.rect));
            if resp.clicked() {
                bulk = Some(bulk_changes(&targets, (!to.is_empty()).then_some(to.as_str()), project, &disabled));
            }
        });
    }
    ui.add_space(4.0);
    if rows.is_empty() {
        ui.label(RichText::new(t("Aucune inspection")).size(11.5).color(theme::FAINT));
    }
    let mut last_tool = String::new();
    let mut seen_header = false;
    let by_source = source.get("diagnostics_level_by_source").and_then(|v| v.as_object()).cloned().unwrap_or_default();
    for r in rows {
        // En tête, celles qui sont signalées ; puis par analyseur.
        if r.count > 0 && !seen_header {
            seen_header = true;
            ui.label(RichText::new(t("Signalées dans les fichiers ouverts")).font(widgets::semibold(11.0)).color(theme::ORANGE));
        } else if r.count == 0 && r.tool != last_tool {
            last_tool = r.tool.clone();
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_sized(vec2(90.0, 18.0), egui::Label::new(RichText::new(&r.tool).font(widgets::semibold(11.0)).color(theme::MUTED)));
                // Le seuil de tout l'analyseur.
                group_slider(ui, form, &inspectlist::group_key(&r.tool), &by_source, project, changes);
            });
        }
        let cur = r.current.clone().unwrap_or_else(|| r.default.to_string());
        Frame::new().fill(if r.current.is_some() { widgets::alpha(theme::ACCENT, 0.06) } else { Color32::TRANSPARENT }).corner_radius(5.0).inner_margin(Margin::symmetric(4, 3)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if r.count > 0 {
                    ui.label(RichText::new(r.count.to_string()).size(10.5).color(Color32::WHITE).background_color(theme::ORANGE));
                }
                ui.label(RichText::new(&r.code).font(FontId::monospace(12.0)).color(theme::TEXT));
                if r.count > 0 {
                    ui.label(RichText::new(&r.tool).size(10.5).color(theme::FAINT));
                }
                ui.label(RichText::new(tr!("défaut : {}", inspectlist::level_label(r.default))).size(10.5).color(theme::FAINT));
            });
            if !r.doc.is_empty() {
                ui.label(RichText::new(&r.doc).size(11.0).color(theme::MUTED));
            }
            // Les seules gravités qui ont un sens pour ce code (plus celle choisie à la main).
            let mut allowed = inspectlist::allowed_levels(&r.code);
            if !allowed.contains(&cur.as_str()) {
                allowed.push(inspectlist::LEVELS.iter().copied().find(|l| *l == cur).unwrap_or("warning"));
            }
            let items: Vec<(String, String)> = allowed.iter().map(|l| (l.to_string(), if *l == "off" { t("Aucun").to_string() } else { inspectlist::level_label(l).to_string() })).collect();
            let clicked = notches(ui, &format!("level:{}", r.code), &items, &cur, r.default, None, true, &mut form.hits);
            if let Some(l) = clicked
                && l != cur
            {
                changes.extend(level_changes(project, &r.code, &l, r.default, &disabled));
            }
        });
    }
    if let Some((cs, n)) = bulk
        && n > 0
    {
        if n > CONFIRM_ABOVE {
            form.pending = Some((cs, n));
        } else {
            changes.extend(cs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choosing_a_level_rewrites_the_json() {
        let src = "{\n  // garder\n  \"inspection_levels\": {\n    \"unknown-class\": \"weak\"\n  },\n  \"disabled_inspections\": [\"unreachable\"]\n}\n";
        let run = |cs: Vec<Change>| cs.iter().fold(src.to_string(), |t, c| apply_change(&t, c).unwrap());
        let disabled = vec!["unreachable".to_string()];
        // Ajout.
        let t = run(level_changes(false, "sql-no-where", "error", "warning", &disabled));
        assert!(t.contains("\"unknown-class\": \"weak\",\n    \"sql-no-where\": \"error\"\n  },"), "{t}");
        assert!(t.contains("// garder"));
        // Modification.
        let t = run(level_changes(false, "unknown-class", "off", "warning", &disabled));
        assert!(t.contains("\"unknown-class\": \"off\""));
        // Retour au défaut : l'entrée part.
        let t = run(level_changes(false, "unknown-class", "warning", "warning", &disabled));
        assert!(!t.contains("unknown-class") && !t.contains("inspection_levels") && t.contains("\"disabled_inspections\": [\"unreachable\"]"), "{t}");
        // Une désactivée qu'on réactive sort de la liste.
        let t = run(level_changes(false, "unreachable", "warning", "warning", &disabled));
        assert!(t.contains("\"disabled_inspections\": []"), "{t}");
        serde_json::from_str::<Value>(&t.replace("// garder", "")).unwrap();
    }

    #[test]
    fn bulk_actions_write_once_and_go_back_to_default() {
        let mut levels = BTreeMap::new();
        levels.insert("unknown-class".to_string(), "error".to_string());
        let disabled = vec!["unreachable".to_string()];
        let rows = inspectlist::rows(&levels, &disabled, &BTreeMap::new(), "", false);
        // Toutes les faibles (par défaut) → Désactivé.
        let weak: Vec<_> = rows.iter().filter(|r| r.current.as_deref().unwrap_or(r.default) == "weak").cloned().collect();
        let (cs, n) = bulk_changes(&weak, Some("off"), false, &disabled);
        assert_eq!(n, weak.len());
        assert!(n > 10);
        // Tout en « Info » : assez pour demander confirmation.
        assert!(bulk_changes(&rows, Some("info"), false, &disabled).1 > CONFIRM_ABOVE);
        let src = "{\n  \"inspection_levels\": {\n    \"unknown-class\": \"error\"\n  },\n  \"disabled_inspections\": [\"unreachable\"]\n}\n";
        let t = cs.iter().fold(src.to_string(), |t, c| apply_change(&t, c).unwrap());
        let v: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(v["inspection_levels"]["possibly-null-array-access"], "off");
        assert_eq!(v["inspection_levels"]["unknown-class"], "error");
        // Tout au défaut : inspection_levels et la désactivée partent.
        let (cs, n) = bulk_changes(&rows, None, false, &disabled);
        assert_eq!(n, 2);
        let t = cs.iter().fold(src.to_string(), |t, c| apply_change(&t, c).unwrap());
        assert_eq!(t, "{\n  \"disabled_inspections\": []\n}\n");
    }

    #[test]
    fn secrets_are_recognized() {
        assert!(secret("gemini_key") && secret("api_token") && !secret("tab_style") && !secret("keymap"));
        assert_eq!(color_of("#ff0000"), Some(Color32::from_rgb(255, 0, 0)));
        assert_eq!(color_of("glass"), None);
    }

    /// Le curseur du JSON met son champ en valeur ; un clic sur un champ réécrit le JSON et
    /// amène le curseur sur la clé ; une gravité cochée s'écrit dans inspection_levels.
    #[test]
    fn the_form_and_the_json_follow_each_other() {
        use super::super::bench::Harness;
        use std::time::Duration;
        let path = crate::settings::path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Le fichier de réglages des tests est partagé ; « fr » : la langue des autres tests.
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::write(&path, "{\n  \"breadcrumbs\": false,\n  \"tab_style\": \"pill\",\n  \"language\": \"fr\"\n}\n").unwrap();
        let dir = std::env::temp_dir().join(format!("tenet-form-ui-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut h = Harness::new(&dir, Some(&path));
        h.open(&path);
        h.settle(Duration::from_secs(5));
        let hit = |h: &Harness, id: &str| h.app.form.hits.iter().find(|(k, _)| k == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("pas de {id}"));
        let text = |h: &mut Harness| h.app.editor().unwrap().doc.rope.to_string();
        let ids = |h: &Harness| h.app.form.hits.iter().filter(|(k, _)| k.starts_with("field:")).map(|(k, _)| k.clone()).collect::<Vec<_>>();
        // Curseur hors de toute clé : la liste complète.
        h.frame(Vec::new());
        assert!(ids(&h).len() > 10, "{:?}", ids(&h));
        // Curseur sur tab_style : cette clé seule.
        let at = text(&mut h).find("\"tab_style\"").unwrap();
        h.app.editor().unwrap().doc.set_cursor(at, false);
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(h.app.form.cursor_key.as_deref(), Some("tab_style"));
        assert_eq!(ids(&h), vec!["field:tab_style".to_string()]);
        // Sur l'accolade fermante : la liste revient.
        let end = text(&mut h).rfind('}').unwrap();
        h.app.editor().unwrap().doc.set_cursor(end, false);
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert!(ids(&h).len() > 10);
        // De retour sur tab_style, puis « ← Tous les réglages ».
        h.app.editor().unwrap().doc.set_cursor(at, false);
        h.frame(Vec::new());
        h.frame(Vec::new());
        let r = hit(&h, "all");
        h.click(r.center());
        h.frame(Vec::new());
        assert!(ids(&h).len() > 10);
        h.app.form.search = "breadcrumbs".into();
        h.frame(Vec::new());
        h.frame(Vec::new());
        // L'interrupteur de breadcrumbs : le JSON réécrit, le curseur sur la clé.
        let r = hit(&h, "toggle:breadcrumbs");
        h.click(r.center());
        h.frame(Vec::new());
        let t = text(&mut h);
        assert!(t.contains("{\n  \"breadcrumbs\": true,"), "{t}");
        let head = h.app.editor().unwrap().doc.primary().head;
        let byte = h.app.editor().unwrap().doc.rope.char_to_byte(head);
        assert_eq!(jsonedit::key_at(&t, byte).as_deref(), Some("breadcrumbs"));
        assert!(h.app.settings.breadcrumbs, "pas appliqué en direct");
        // Le clic dans la liste ramène à la vue de cette clé seule.
        h.frame(Vec::new());
        assert_eq!(ids(&h), vec!["field:breadcrumbs".to_string()]);
        // Une clé absente cliquée dans la liste : ajoutée, puis seule.
        let r = hit(&h, "all");
        h.click(r.center());
        h.app.form.search = "usage_counts".into();
        h.frame(Vec::new());
        h.frame(Vec::new());
        let r = hit(&h, "field:usage_counts");
        h.click(r.left_top() + vec2(4.0, 4.0));
        h.frame(Vec::new());
        assert!(text(&mut h).contains("\"usage_counts\":"));
        assert_eq!(ids(&h), vec!["field:usage_counts".to_string()]);
        // L'éditeur des inspections : depuis la liste complète.
        let r = hit(&h, "all");
        h.click(r.center());
        // L'éditeur des inspections : « Désactivé » pour unreachable.
        h.app.form.search = "inspection_levels".into();
        h.frame(Vec::new());
        h.frame(Vec::new());
        h.app.form.inspect_filter = "unreachable".into();
        h.frame(Vec::new());
        h.frame(Vec::new());
        let r = hit(&h, "level:unreachable:off");
        h.click(r.center());
        h.frame(Vec::new());
        h.frame(Vec::new());
        h.frame(Vec::new());
        let t = text(&mut h);
        assert!(t.contains("\"inspection_levels\": {\n    \"unreachable\": \"off\"\n  }"), "{t}");
        // Retour au défaut : l'entrée part.
        let r = hit(&h, "level:unreachable:warning");
        h.click(r.center());
        h.frame(Vec::new());
        assert!(!text(&mut h).contains("inspection_levels"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
