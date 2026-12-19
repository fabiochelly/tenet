//! « Ajouter une clé » de settings.json : un panneau qui liste toutes les clés connues, rangées
//! par thème, avec leur description, leur type et leur valeur par défaut. Un champ filtre au fil
//! de la frappe (nom ou description, accents ignorés) ; Tab (ou un clic) restreint à un thème.
//! Entrée ajoute la clé (avec sa valeur par défaut, curseur sur la valeur) ; une clé déjà
//! présente y amène le curseur.
//!
//! Deux volets : à gauche la liste compacte (une coche pour les clés déjà là), à droite le
//! détail de la clé choisie (type, défaut, valeurs possibles, description entière, bouton).
//! La couleur se limite à l'accent et à une pastille par thème.

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Color32, FontId, Galley, Key, Modifiers, Painter, Pos2, Rect, Response, Sense, Stroke, StrokeKind, pos2, vec2};

use super::*;
use crate::settings_help::{self as help, KeyDoc};

/// Les thèmes, dans l'ordre d'affichage : (nom, nom court, couleur de la pastille).
pub(super) const GROUPS: [(&str, &str, Color32); 7] = [
    ("Apparence", "Apparence", Color32::from_rgb(0xbb, 0x9a, 0xf7)),
    ("Édition", "Édition", Color32::from_rgb(0x7d, 0xcf, 0xff)),
    ("Défilement", "Défilement", Color32::from_rgb(0x9e, 0xce, 0x6a)),
    ("Analyse du code", "Analyse", Color32::from_rgb(0xf0, 0xa4, 0x5a)),
    ("Recherche", "Recherche", Color32::from_rgb(0x73, 0xda, 0xca)),
    ("Intelligence artificielle", "IA", Color32::from_rgb(0xf7, 0x76, 0x8e)),
    ("Divers", "Divers", Color32::from_rgb(0x9b, 0x9d, 0xa6)),
];

/// Le thème d'une clé (indice dans GROUPS).
pub(super) fn group_of(key: &str) -> usize {
    const LOOK: &[&str] = &["language", "code_font", "ui_font", "code_font_size", "ui_font_size", "terminal_font_size", "line_height", "tab_style", "scrollbar_style", "scrollbar_radius", "selection_style", "syntax_theme", "usage_style", "method_separators", "rainbow_brackets", "highlight_current_method", "method_background", "method_border", "breadcrumbs", "diff_framed", "show_frame_time"];
    const EDIT: &[&str] = &["soft_wrap", "surround_selection", "emmet", "emmet_languages", "parameter_hints", "hover_docs", "debug_hover_values", "inlay_hints", "highlight_usages", "semantic_marks", "sql_marker", "usage_counts"];
    const SCROLL: &[&str] = &["smooth_scroll", "wheel_lines", "trackpad_speed", "trackpad_inertia", "sticky_scroll", "sticky_scroll_max_lines", "minimap", "minimap_width", "minimap_render"];
    const ANALYSIS: &[&str] = &["inspections", "disabled_inspections", "diagnostics_level", "inspection_levels", "linters", "html_validate", "lsp", "phpstan_memory", "tools", "test_command", "runtime_errors", "runtime_log", "dependency_advisories"];
    const SEARCH: &[&str] = &["search_ignored", "search_exclude", "stubs_only"];
    if LOOK.contains(&key) {
        0
    } else if EDIT.contains(&key) {
        1
    } else if SCROLL.contains(&key) {
        2
    } else if ANALYSIS.contains(&key) {
        3
    } else if SEARCH.contains(&key) {
        4
    } else if key.starts_with("ai_") || key.starts_with("gemini_") || key.starts_with("claude_") || key.ends_with("_model") {
        5
    } else {
        6
    }
}

/// Minuscules sans accents, pour comparer.
pub(super) fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'â' | 'ä' | 'á' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' | 'í' => 'i',
            'ô' | 'ö' | 'ó' => 'o',
            'ù' | 'û' | 'ü' | 'ú' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            '_' | '-' => ' ',
            c => c,
        })
        .collect()
}

/// Score d'une clé pour la recherche (None : écartée). Chaque mot doit se trouver dans le nom
/// ou la description ; le nom compte davantage, son début plus encore.
fn score(k: &KeyDoc, words: &[String]) -> Option<u32> {
    let (name, doc) = (fold(&k.key), fold(&k.doc));
    let mut total = 0;
    for w in words {
        total += if name.starts_with(w.as_str()) {
            30
        } else if name.contains(w.as_str()) {
            20
        } else if doc.contains(w.as_str()) {
            5
        } else {
            return None;
        };
    }
    Some(total)
}

/// Le panneau ouvert : sa recherche, la clé choisie au clavier, le thème retenu.
#[derive(Default)]
pub(super) struct KeyPicker {
    pub query: String,
    pub selected: usize,
    pub group: Option<usize>,
    /// Le coin haut-droit du panneau (sous le bouton).
    pub anchor: Pos2,
    /// La sélection a bougé au clavier : la faire voir.
    reveal: bool,
    /// Ouvert à cette image : le clic qui l'ouvre ne le referme pas.
    opened_at: u64,
}

/// Ce que l'utilisateur a choisi.
pub(super) enum Picked {
    Add(&'static KeyDoc),
    Goto(&'static KeyDoc),
}

impl KeyPicker {
    pub fn new(anchor: Pos2, frame: u64) -> Self {
        Self { anchor, opened_at: frame, ..Default::default() }
    }

    /// Thème suivant (Tout, puis chacun), au clavier ou au clic.
    fn set_group(&mut self, g: Option<usize>) {
        self.group = g;
        self.selected = 0;
        self.reveal = true;
    }
}

/// Ce que montre le panneau : les mots cherchés, les clés retenues et le compte par thème.
struct Model {
    words: Vec<String>,
    /// (clé, thème, score), par thème puis dans l'ordre du fichier (ou par score si l'on cherche).
    shown: Vec<(&'static KeyDoc, usize, u32)>,
    /// Les clés qui répondent à la recherche, par thème (sans le filtre de thème).
    counts: [usize; GROUPS.len()],
    /// Les clés absentes de settings.json.
    missing: usize,
}

impl Model {
    fn new(p: &KeyPicker, present: &[String]) -> Self {
        let words: Vec<String> = fold(&p.query).split_whitespace().map(str::to_string).collect();
        let mut counts = [0; GROUPS.len()];
        let mut shown = Vec::new();
        for k in help::keys() {
            let g = group_of(&k.key);
            let Some(s) = (if words.is_empty() { Some(0) } else { score(k, &words) }) else { continue };
            counts[g] += 1;
            if p.group.is_none_or(|want| want == g) {
                shown.push((k, g, s));
            }
        }
        if words.is_empty() {
            shown.sort_by_key(|(_, g, _)| *g);
        } else {
            shown.sort_by(|a, b| b.2.cmp(&a.2));
        }
        let missing = help::keys().iter().filter(|k| !present.contains(&k.key)).count();
        Self { words, shown, counts, missing }
    }

    /// Les titres de thème ont un sens : liste rangée, tous thèmes.
    fn grouped(&self, p: &KeyPicker) -> bool {
        self.words.is_empty() && p.group.is_none()
    }

    /// « 57 clés · 12 à ajouter », ou le nombre de résultats.
    fn count_label(&self, p: &KeyPicker) -> String {
        if self.words.is_empty() && p.group.is_none() { tr!("{} clés · {} à ajouter", help::keys().len(), self.missing) } else { tr!("{} résultat(s)", self.shown.len()) }
    }
}

/// Le choix d'une clé : l'ajouter, ou y aller si elle est déjà là.
fn pick(k: &'static KeyDoc, present: &[String]) -> Picked {
    if present.contains(&k.key) { Picked::Goto(k) } else { Picked::Add(k) }
}

/// Le clavier : ↑↓ PgUp/PgDn, Tab, Entrée, Échap. Renvoie (choix, fermer).
fn keyboard(ctx: &egui::Context, p: &mut KeyPicker, m: &Model, present: &[String]) -> (Option<Picked>, bool) {
    let n = m.shown.len();
    let (up, down, enter, esc, pgup, pgdn, tab) = ctx.input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::ArrowUp),
            i.consume_key(Modifiers::NONE, Key::ArrowDown),
            i.consume_key(Modifiers::NONE, Key::Enter),
            i.consume_key(Modifiers::NONE, Key::Escape),
            i.consume_key(Modifiers::NONE, Key::PageUp),
            i.consume_key(Modifiers::NONE, Key::PageDown),
            i.consume_key(Modifiers::NONE, Key::Tab),
        )
    });
    if down {
        p.selected = (p.selected + 1).min(n.saturating_sub(1));
    }
    if up {
        p.selected = p.selected.saturating_sub(1);
    }
    if pgdn {
        p.selected = (p.selected + 8).min(n.saturating_sub(1));
    }
    if pgup {
        p.selected = p.selected.saturating_sub(8);
    }
    if tab {
        p.set_group(match p.group {
            None => Some(0),
            Some(g) if g + 1 < GROUPS.len() => Some(g + 1),
            _ => None,
        });
    }
    p.reveal |= up || down || pgup || pgdn;
    p.selected = p.selected.min(n.saturating_sub(1));
    let picked = if enter { m.shown.get(p.selected).map(|(k, _, _)| pick(k, present)) } else { None };
    (picked, esc)
}

/// Dessine le panneau. Renvoie (choix, fermer).
pub(super) fn show(ctx: &egui::Context, p: &mut KeyPicker, present: &[String]) -> (Option<Picked>, bool) {
    let before = p.group;
    let m = Model::new(p, present);
    let (mut picked, mut close) = keyboard(ctx, p, &m, present);
    // Tab a changé de thème : d'autres clés à montrer.
    let m = if p.group != before { Model::new(p, present) } else { m };

    let screen = ctx.content_rect();
    let width = 780.0_f32.min(screen.width() - 24.0);
    let room = screen.bottom() - p.anchor.y - 16.0;
    let height = (screen.height() * 0.7).min(room).max(260.0);
    let pos = pos2((p.anchor.x - width).max(screen.left() + 8.0), p.anchor.y);
    let shadow = egui::Shadow { offset: [0, 28], blur: 72, spread: 0, color: Color32::from_black_alpha(150) };
    let area = egui::Area::new(egui::Id::unique("settings-key-picker")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        Frame::new().fill(theme::SOLID).stroke(Stroke::new(1.0, theme::BORDER_STRONG)).corner_radius(18).shadow(shadow).show(ui, |ui| {
            ui.set_width(width);
            ui.set_max_height(height);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let clicked = aurora(ui, p, &m, present, width, height);
            if clicked.is_some() {
                picked = clicked;
            }
        });
    });
    // Un clic ailleurs ferme (pas celui qui vient d'ouvrir).
    if ctx.cumulative_frame_nr() > p.opened_at + 1 && ctx.input(|i| i.pointer.any_pressed()) && !area.response.contains_pointer() {
        close = true;
    }
    (picked, close)
}

/// La valeur par défaut, en JSON.
fn default_text(k: &KeyDoc) -> String {
    serde_json::to_string(&k.default).unwrap_or_default()
}

/// La description, traduite.
fn doc_text(k: &KeyDoc) -> String {
    if k.doc.is_empty() { t("Pas de description").to_string() } else { crate::i18n::t_doc(&k.doc) }
}

/// Le nom de la clé, la partie cherchée en évidence.
fn name_job(k: &KeyDoc, words: &[String], font: FontId, color: Color32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let hit = words.iter().filter_map(|w| fold(&k.key).find(w.as_str()).map(|s| s..s + w.len())).next();
    match hit {
        Some(h) if k.key.is_char_boundary(h.start) && k.key.is_char_boundary(h.end) && h.end <= k.key.len() => {
            job.append(&k.key[..h.start], 0.0, TextFormat::simple(font.clone(), color));
            job.append(&k.key[h.clone()], 0.0, TextFormat { background: widgets::alpha(theme::ACCENT, 0.3), ..TextFormat::simple(font.clone(), Color32::WHITE) });
            job.append(&k.key[h.end..], 0.0, TextFormat::simple(font, color));
        }
        _ => job.append(&k.key, 0.0, TextFormat::simple(font, color)),
    }
    job
}

/// Un texte sur une ligne, coupé d'une ellipse au-delà de `max_w`.
fn one_line(pt: &Painter, text: String, font: FontId, color: Color32, max_w: f32) -> Arc<Galley> {
    let mut j = LayoutJob::simple_singleline(text, font, color);
    j.wrap = TextWrapping::truncate_at_width(max_w.max(0.0));
    pt.layout_job(j)
}

/// Un job coupé d'une ellipse au-delà de `max_w`.
fn truncated(pt: &Painter, mut j: LayoutJob, max_w: f32) -> Arc<Galley> {
    j.wrap = TextWrapping::truncate_at_width(max_w.max(0.0));
    pt.layout_job(j)
}

/// Un titre en petites capitales espacées.
fn caps(pt: &Painter, text: &str, color: Color32) -> Arc<Galley> {
    let mut j = LayoutJob::default();
    j.append(&text.to_uppercase(), 0.0, TextFormat { extra_letter_spacing: 0.7, ..TextFormat::simple(widgets::semibold(10.5), color) });
    pt.layout_job(j)
}

/// Dessine un galley centré verticalement sur `cy`.
fn at(pt: &Painter, x: f32, cy: f32, g: Arc<Galley>) -> Rect {
    let r = Rect::from_min_size(pos2(x, cy - g.size().y / 2.0), g.size());
    pt.galley(r.min, g, Color32::WHITE);
    r
}

/// Une ligne de la liste : le survol choisit, le clic ajoute ; la sélection au clavier se montre.
fn row_events(ui: &Ui, p: &mut KeyPicker, i: usize, r: Rect, resp: &Response, k: &'static KeyDoc, present: &[String], picked: &mut Option<Picked>) {
    if i == p.selected && p.reveal {
        ui.scroll_to_rect(r, None);
        p.reveal = false;
    }
    if resp.hovered() && ui.ctx().input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
        p.selected = i;
    }
    if resp.clicked() {
        *picked = Some(pick(k, present));
    }
}

/// Le champ de recherche, dans `field`. Le texte change : retour en tête de liste.
fn search_field(ui: &mut Ui, field: Rect, p: &mut KeyPicker, size: f32, hint: &str) {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field).layout(Layout::left_to_right(Align::Center)));
    let edit = child.add(
        egui::TextEdit::singleline(&mut p.query)
            .font(FontId::proportional(size))
            .text_color(theme::TEXT)
            .frame(Frame::NONE)
            .margin(Margin::ZERO)
            .desired_width(field.width().max(10.0))
            .hint_text(RichText::new(hint).size(size).color(theme::FAINT)),
    );
    keep_focus(&edit);
    if edit.changed() {
        p.selected = 0;
        p.reveal = true;
    }
}

/// Une rangée de recherche sobre : loupe, champ, compte à droite ; un filet dessous.
/// `token` : un mot posé avant le champ (le thème retenu, pour « minimal »).
fn footer(ui: &mut Ui, width: f32, h: f32, enter: &str) {
    let (foot, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    let pt = ui.painter();
    pt.hline(foot.x_range(), foot.min.y + 0.5, Stroke::new(1.0, theme::BORDER));
    let mut x = foot.min.x + 16.0;
    for (keys, label) in [("↑↓", t("choisir")), ("Entrée", enter), ("Tab", t("thème suivant")), ("Échap", t("fermer"))] {
        let w = widgets::key_cap(pt, 0.0, -1000.0, keys).width();
        let g = pt.layout_no_wrap(label.to_string(), FontId::proportional(11.5), theme::FAINT);
        if x + w + 6.0 + g.size().x > foot.max.x - 12.0 {
            break;
        }
        let r = widgets::key_cap(pt, x + w, foot.center().y, keys);
        at(pt, r.max.x + 6.0, foot.center().y, g.clone());
        x = r.max.x + 6.0 + g.size().x + 16.0;
    }
}

/// Les onglets de thème (Tout, puis chacun) : des pilules, une pastille de 6 px par thème. Le
/// clic choisit, un second clic revient à Tout. Les écarts se resserrent si la place manque.
fn theme_tabs(ui: &mut Ui, p: &mut KeyPicker, row: Rect) {
    let pt = ui.painter().clone();
    let font = widgets::medium(12.0);
    let labels: Vec<(Option<usize>, Arc<Galley>)> = std::iter::once(None)
        .chain((0..GROUPS.len()).map(Some))
        .map(|g| {
            let name = g.map_or(t("Tout"), |g| t(GROUPS[g].1));
            (g, pt.layout_no_wrap(name.to_string(), font.clone(), theme::MUTED))
        })
        .collect();
    let dot_w = |g: &Option<usize>| if g.is_some() { 12.0 } else { 0.0 };
    let text_w: f32 = labels.iter().map(|(g, l)| l.size().x + dot_w(g)).sum();
    let avail = row.width() - 24.0;
    let pad = ((avail - text_w) / labels.len() as f32).clamp(8.0, 22.0);
    let mut x = row.min.x + 12.0;
    let cy = row.center().y;
    for (g, label) in labels {
        let w = label.size().x + dot_w(&g) + pad;
        let r = Rect::from_min_size(pos2(x, cy - 12.0), vec2(w, 24.0));
        x += w + 4.0;
        let resp = ui.interact(r, ui.scope_id().with(("kp-tab", g)), Sense::click());
        let on = p.group == g;
        let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
        let color = if on { theme::TEXT } else { theme::mix(theme::MUTED, theme::TEXT, h * 0.6) };
        if on {
            pt.rect(r, 12.0, widgets::alpha(theme::ACCENT, 0.16), Stroke::new(1.0, widgets::alpha(theme::ACCENT, 0.45)), StrokeKind::Inside);
        } else if h > 0.0 {
            pt.rect_filled(r, 12.0, theme::RAISE_2.gamma_multiply(0.7 * h));
        }
        let mut tx = r.min.x + pad / 2.0;
        if let Some(gi) = g {
            pt.circle_filled(pos2(tx + 3.0, cy), 3.0, GROUPS[gi].2);
            tx += 12.0;
        }
        at(&pt, tx, cy, pt.layout_no_wrap(label.text().to_string(), font.clone(), color));
        if resp.clicked() {
            p.set_group(if on { None } else { g });
        }
    }
}

/// Le message quand rien ne répond.
fn empty(ui: &mut Ui, p: &KeyPicker, width: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(width, 90.0), Sense::hover());
    let g = one_line(ui.painter(), tr!("Aucune clé ne correspond à « {} »", p.query.trim()), FontId::proportional(13.0), theme::FAINT, width - 32.0);
    at(ui.painter(), r.center().x - g.size().x / 2.0, r.center().y, g);
}

/// Un titre de thème : la pastille du thème, puis son nom en petites capitales grises.
fn group_title(ui: &mut Ui, g: usize, width: f32, h: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    let pt = ui.painter();
    let cy = r.max.y - 11.0;
    let x = r.min.x + 22.0;
    pt.circle_filled(pos2(x + 3.0, cy), 3.0, GROUPS[g].2);
    at(pt, x + 13.0, cy, caps(pt, t(GROUPS[g].0), theme::FAINT));
}

/// Le fond d'une ligne : sélection teintée d'accent, marquée d'une barre d'accent à gauche (qui
/// grandit en apparaissant) ; survol discret.
fn row_fill(ui: &Ui, card: Rect, resp: &Response, sel: bool) {
    let pt = ui.painter();
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered() && !sel);
    if sel {
        pt.rect_filled(card, 8.0, widgets::alpha(theme::ACCENT, 0.16));
    } else if h > 0.0 {
        pt.rect_filled(card, 8.0, theme::RAISE_2.gamma_multiply(0.6 * h));
    }
    let b = widgets::ease(ui.ctx(), resp.id.with("bar"), sel);
    if b > 0.0 {
        let bar_h = (card.height() - 14.0).max(4.0) * b;
        let bar = Rect::from_center_size(pos2(card.min.x + 3.5, card.center().y), vec2(3.0, bar_h));
        pt.rect_filled(bar, 1.5, theme::ACCENT.gamma_multiply(b));
    }
}

/// Le panneau : recherche dans un en-tête teinté d'accent, onglets de thème, liste compacte à
/// gauche et détail de la clé choisie à droite, touches en pied.
fn aurora(ui: &mut Ui, p: &mut KeyPicker, m: &Model, present: &[String], width: f32, height: f32) -> Option<Picked> {
    let mut picked = None;
    // En-tête : un dégradé d'accent qui s'éteint vers le bas.
    let header_h = 60.0;
    let top = ui.cursor().min;
    widgets::rounded_vgradient(ui.painter(), Rect::from_min_size(top, vec2(width, header_h + 44.0)), 18.0, widgets::alpha(theme::ACCENT, 0.20), widgets::alpha(theme::ACCENT, 0.0));
    let (row, _) = ui.allocate_exact_size(vec2(width, header_h), Sense::hover());
    let pt = ui.painter().clone();
    let badge = Rect::from_center_size(pos2(row.min.x + 30.0, row.center().y), vec2(30.0, 30.0));
    pt.circle_filled(badge.center(), 15.0, widgets::alpha(theme::ACCENT, 0.22));
    icons::paint(&pt, Icon::Magnifier, Rect::from_center_size(badge.center(), vec2(15.0, 15.0)), theme::ACCENT_TEXT);
    let count = one_line(&pt, m.count_label(p), FontId::proportional(11.5), theme::MUTED, 180.0);
    let right = row.max.x - 20.0 - count.size().x;
    at(&pt, right, row.center().y, count);
    search_field(ui, Rect::from_min_max(pos2(row.min.x + 56.0, row.min.y), pos2(right - 12.0, row.max.y)), p, 16.5, t("Chercher une clé : police, défilement, IA…"));
    // Les thèmes : des pilules, une pastille de couleur chacune.
    let (tabs, _) = ui.allocate_exact_size(vec2(width, 40.0), Sense::hover());
    theme_tabs(ui, p, tabs);
    pt.hline(tabs.x_range(), tabs.max.y - 0.5, Stroke::new(1.0, theme::BORDER));

    let footer_h = 36.0;
    let body_h = (height - header_h - 40.0 - footer_h).max(160.0);
    let (body, _) = ui.allocate_exact_size(vec2(width, body_h), Sense::hover());
    let left_w = (width * 0.4).clamp(230.0, 310.0);
    let left = Rect::from_min_size(body.min, vec2(left_w, body_h));
    let right = Rect::from_min_max(pos2(left.max.x, body.min.y), body.max);
    // ---- la liste
    let mut list = ui.new_child(egui::UiBuilder::new().max_rect(left).layout(Layout::top_down(Align::Min)));
    egui::ScrollArea::vertical().id_salt("kp-aurora-list").max_height(body_h).min_scrolled_height(body_h).auto_shrink([false, false]).show(&mut list, |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        ui.add_space(6.0);
        if m.shown.is_empty() {
            empty(ui, p, left_w);
            return;
        }
        let mut last = usize::MAX;
        for (i, (k, g, _)) in m.shown.iter().enumerate() {
            if m.grouped(p) && *g != last {
                last = *g;
                group_title(ui, *g, left_w, if i == 0 { 24.0 } else { 34.0 });
            }
            let sel = i == p.selected;
            let (r, resp) = ui.allocate_exact_size(vec2(left_w, 30.0), Sense::click());
            let card = r.shrink2(vec2(10.0, 1.0));
            row_fill(ui, card, &resp, sel);
            let pt = ui.painter();
            let here = present.contains(&k.key);
            let check_w = if here { 20.0 } else { 0.0 };
            let g = truncated(pt, name_job(k, &m.words, FontId::monospace(12.5), if sel { Color32::WHITE } else { theme::TEXT }), card.width() - 24.0 - check_w);
            at(pt, card.min.x + 12.0, card.center().y, g);
            if here {
                icons::paint(pt, Icon::Check, Rect::from_center_size(pos2(card.max.x - 14.0, card.center().y), vec2(11.0, 11.0)), if sel { theme::ACCENT_TEXT } else { theme::FAINT });
            }
            row_events(ui, p, i, r, &resp, k, present, &mut picked);
        }
        ui.add_space(8.0);
    });
    // ---- le détail : une carte à droite
    let card = right.shrink2(vec2(12.0, 12.0)).translate(vec2(-2.0, 0.0));
    pt.rect(card, 14.0, widgets::alpha(Color32::WHITE, 0.025), Stroke::new(1.0, widgets::alpha(Color32::WHITE, 0.06)), StrokeKind::Inside);
    if let Some((k, g, _)) = m.shown.get(p.selected) {
        let mut detail = ui.new_child(egui::UiBuilder::new().max_rect(card.shrink(1.0)).layout(Layout::top_down(Align::Min)));
        egui::ScrollArea::vertical().id_salt(("kp-aurora-detail", &k.key)).auto_shrink([false, false]).show(&mut detail, |ui| {
            Frame::new().inner_margin(Margin::symmetric(22, 20)).show(ui, |ui| {
                let w = card.width() - 46.0;
                ui.set_width(w);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                if let Some(add) = detail_body(ui, k, *g, present, w) {
                    picked = Some(add);
                }
            });
        });
    }
    footer(ui, width, footer_h, t("ajouter"));
    picked
}

/// Le contenu du détail (« aurora ») : thème, nom, type, défaut, valeurs, description, bouton.
fn detail_body(ui: &mut Ui, k: &'static KeyDoc, g: usize, present: &[String], w: f32) -> Option<Picked> {
    let here = present.contains(&k.key);
    // Thème
    let (r, _) = ui.allocate_exact_size(vec2(w, 16.0), Sense::hover());
    let pt = ui.painter().clone();
    pt.circle_filled(pos2(r.min.x + 3.0, r.center().y), 3.0, GROUPS[g].2);
    at(&pt, r.min.x + 13.0, r.center().y, caps(&pt, t(GROUPS[g].0), theme::FAINT));
    ui.add_space(10.0);
    // Nom, en grand
    let name = pt.layout(k.key.clone(), FontId::monospace(19.0), theme::TEXT, w);
    let (r, _) = ui.allocate_exact_size(name.size(), Sense::hover());
    pt.galley(r.min, name, theme::TEXT);
    ui.add_space(16.0);
    // Type, défaut, valeurs : un libellé gris, puis la valeur.
    let label_w = 86.0;
    let meta = |ui: &mut Ui, label: &str, value: Arc<Galley>| {
        let h = value.size().y.max(16.0);
        let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        let pt = ui.painter();
        pt.galley(pos2(r.min.x, r.min.y + 1.0), pt.layout_no_wrap(label.to_string(), FontId::proportional(12.0), theme::FAINT), theme::FAINT);
        pt.galley(pos2(r.min.x + label_w, r.min.y), value, theme::MUTED);
        ui.add_space(8.0);
    };
    meta(ui, t("Type"), pt.layout(k.type_name().to_string(), FontId::proportional(12.5), theme::MUTED, w - label_w));
    meta(ui, t("Défaut"), pt.layout(default_text(k), FontId::monospace(12.0), theme::MUTED, w - label_w));
    if !k.values.is_empty() {
        let (r, _) = ui.allocate_exact_size(vec2(w, 0.0), Sense::hover());
        pt.galley(pos2(r.min.x, r.min.y + 4.0), pt.layout_no_wrap(t("Valeurs").to_string(), FontId::proportional(12.0), theme::FAINT), theme::FAINT);
        // Les valeurs en petites étiquettes neutres ; celle par défaut cerclée d'accent.
        let default = k.default.as_str().unwrap_or_default();
        let mut x = r.min.x + label_w;
        let mut y = r.min.y;
        for v in &k.values {
            let g = pt.layout_no_wrap(v.clone(), FontId::monospace(11.5), theme::MUTED);
            let cw = g.size().x + 14.0;
            if x + cw > r.min.x + w && x > r.min.x + label_w {
                x = r.min.x + label_w;
                y += 28.0;
            }
            let c = Rect::from_min_size(pos2(x, y), vec2(cw, 22.0));
            let on = v == default;
            pt.rect(c, 6.0, theme::RAISE, Stroke::new(1.0, if on { widgets::alpha(theme::ACCENT, 0.6) } else { theme::BORDER }), StrokeKind::Inside);
            at(&pt, c.min.x + 7.0, c.center().y, if on { pt.layout_no_wrap(v.clone(), FontId::monospace(11.5), theme::ACCENT_TEXT) } else { g });
            x = c.max.x + 6.0;
        }
        ui.allocate_exact_size(vec2(w, y - r.min.y + 22.0), Sense::hover());
        ui.add_space(8.0);
    }
    ui.add_space(8.0);
    let (r, _) = ui.allocate_exact_size(vec2(w, 1.0), Sense::hover());
    pt.hline(r.x_range(), r.center().y, Stroke::new(1.0, theme::BORDER));
    ui.add_space(14.0);
    // La description entière, aérée.
    let mut j = LayoutJob::default();
    j.append(&doc_text(k), 0.0, TextFormat { line_height: Some(20.0), ..TextFormat::simple(FontId::proportional(13.0), theme::MUTED) });
    j.wrap.max_width = w;
    let doc = pt.layout_job(j);
    let (r, _) = ui.allocate_exact_size(doc.size(), Sense::hover());
    pt.galley(r.min, doc, theme::MUTED);
    ui.add_space(20.0);
    // Le bouton : ajouter, ou aller à la clé si elle est déjà là.
    let label = if here { t("Aller à la clé") } else { t("Ajouter") };
    let g = pt.layout_no_wrap(label.to_string(), widgets::semibold(12.5), Color32::WHITE);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 44.0, 32.0), Sense::click());
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
    if here {
        pt.rect(r, 8.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
        icons::paint(&pt, Icon::ChevronRight, Rect::from_center_size(pos2(r.min.x + 16.0, r.center().y), vec2(12.0, 12.0)), theme::MUTED);
    } else {
        pt.rect_filled(r, 8.0, theme::mix(theme::ACCENT_FILL, theme::ACCENT, h));
        icons::paint(&pt, Icon::Plus, Rect::from_center_size(pos2(r.min.x + 16.0, r.center().y), vec2(12.0, 12.0)), Color32::WHITE);
    }
    at(&pt, r.min.x + 28.0, r.center().y, g);
    widgets::key_cap(&pt, r.max.x + 10.0 + widgets::key_cap(&pt, 0.0, -1000.0, "Entrée").width(), r.center().y, "Entrée");
    if here {
        let note = pt.layout_no_wrap(t("déjà présente").to_string(), FontId::proportional(11.5), theme::FAINT);
        let x = r.max.x + 20.0 + widgets::key_cap(&pt, 0.0, -1000.0, "Entrée").width();
        icons::paint(&pt, Icon::Check, Rect::from_center_size(pos2(x + 5.0, r.center().y), vec2(10.0, 10.0)), theme::FAINT);
        at(&pt, x + 14.0, r.center().y, note);
    }
    resp.clicked().then(|| pick(k, present))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_search_ignores_accents_and_filters_by_theme() {
        let mut p = KeyPicker::default();
        p.query = "défilement".into();
        let m = Model::new(&p, &[]);
        assert!(m.shown.iter().any(|(k, _, _)| k.key == "smooth_scroll"));
        let total: usize = m.counts.iter().sum();
        assert_eq!(total, m.shown.len());
        p.query.clear();
        p.group = Some(2);
        let m = Model::new(&p, &["wheel_lines".to_string()]);
        assert!(m.shown.iter().all(|(_, g, _)| *g == 2));
        assert_eq!(m.missing, help::keys().len() - 1);
        assert!(!m.grouped(&p));
    }
}
