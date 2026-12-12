//! « Ajouter une clé » de settings.json : un panneau qui liste toutes les clés connues, rangées
//! par thème, avec leur description, leur type et leur valeur par défaut. Un champ filtre au fil
//! de la frappe (nom ou description, accents ignorés) ; Tab (ou un clic) restreint à un thème.
//! Entrée ajoute la clé (avec sa valeur par défaut, curseur sur la valeur) ; une clé déjà
//! présente y amène le curseur.
//!
//! Plusieurs présentations, le temps de choisir (variable `TENET_KEYPICKER_STYLE`) : « aurora »
//! (liste et détail côte à côte), « split » (thèmes en colonne), « clean » (onglets textuels),
//! « minimal » (palette de commandes) ; sans variable, la présentation d'origine. La recherche,
//! le score, le clavier et le choix sont communs : seul le dessin change.

use std::sync::OnceLock;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align2, Color32, FontId, Galley, Key, Modifiers, Painter, Pos2, Rect, Response, Sense, Stroke, StrokeKind, pos2, vec2};

use super::*;
use crate::settings_help::{self as help, KeyDoc};

/// Les thèmes, dans l'ordre d'affichage : (nom, nom court, icône, couleur).
const GROUPS: [(&str, &str, Icon, Color32); 7] = [
    ("Apparence", "Apparence", Icon::Sparkle, Color32::from_rgb(0xbb, 0x9a, 0xf7)),
    ("Édition", "Édition", Icon::Edit, Color32::from_rgb(0x7d, 0xcf, 0xff)),
    ("Défilement", "Défilement", Icon::Rows, Color32::from_rgb(0x9e, 0xce, 0x6a)),
    ("Analyse du code", "Analyse", Icon::Problems, Color32::from_rgb(0xf0, 0xa4, 0x5a)),
    ("Recherche", "Recherche", Icon::Magnifier, Color32::from_rgb(0x73, 0xda, 0xca)),
    ("Intelligence artificielle", "IA", Icon::Sparkles, Color32::from_rgb(0xf7, 0x76, 0x8e)),
    ("Divers", "Divers", Icon::Sliders, Color32::from_rgb(0x9b, 0x9d, 0xa6)),
];

/// Le thème d'une clé (indice dans GROUPS).
fn group_of(key: &str) -> usize {
    const LOOK: &[&str] = &["language", "code_font", "ui_font", "code_font_size", "ui_font_size", "terminal_font_size", "line_height", "tab_style", "scrollbar_style", "scrollbar_radius", "selection_style", "syntax_theme", "usage_style", "method_separators", "highlight_current_method", "method_background", "method_border", "breadcrumbs", "diff_framed", "show_frame_time"];
    const EDIT: &[&str] = &["soft_wrap", "surround_selection", "parameter_hints", "hover_docs", "inlay_hints", "highlight_usages", "semantic_marks", "sql_marker", "usage_counts"];
    const SCROLL: &[&str] = &["smooth_scroll", "wheel_lines", "trackpad_speed", "trackpad_inertia"];
    const ANALYSIS: &[&str] = &["inspections", "disabled_inspections", "linters", "lsp", "phpstan_memory", "tools", "test_command"];
    const SEARCH: &[&str] = &["search_ignored", "search_exclude"];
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
fn fold(s: &str) -> String {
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

/// La présentation du panneau.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Style {
    /// Celle d'origine : pastilles colorées.
    Current,
    /// Liste compacte à gauche, détail de la clé à droite.
    Aurora,
    /// Thèmes en colonne à gauche, liste à droite.
    Split,
    /// Un volet, thèmes en onglets textuels.
    Clean,
    /// Palette de commandes : une ligne par clé.
    Minimal,
}

impl Style {
    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "aurora" => Self::Aurora,
            "split" => Self::Split,
            "clean" => Self::Clean,
            "minimal" => Self::Minimal,
            _ => Self::Current,
        }
    }
}

/// La présentation choisie par `TENET_KEYPICKER_STYLE` (lue une fois).
fn style() -> Style {
    static S: OnceLock<Style> = OnceLock::new();
    *S.get_or_init(|| Style::parse(&std::env::var("TENET_KEYPICKER_STYLE").unwrap_or_default()))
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
    let style = style();
    let before = p.group;
    let m = Model::new(p, present);
    let (mut picked, mut close) = keyboard(ctx, p, &m, present);
    // Tab a changé de thème : d'autres clés à montrer.
    let m = if p.group != before { Model::new(p, present) } else { m };

    let screen = ctx.content_rect();
    let want: f32 = match style {
        Style::Current => 620.0,
        Style::Aurora => 780.0,
        Style::Split => 720.0,
        Style::Clean => 640.0,
        Style::Minimal => 580.0,
    };
    let width = want.min(screen.width() - 24.0);
    let room = screen.bottom() - p.anchor.y - 16.0;
    let height = match style {
        Style::Current => 540.0_f32.min(room).max(240.0),
        _ => (screen.height() * 0.7).min(room).max(260.0),
    };
    let pos = pos2((p.anchor.x - width).max(screen.left() + 8.0), p.anchor.y);
    let (radius, shadow) = match style {
        Style::Aurora => (18, egui::Shadow { offset: [0, 28], blur: 72, spread: 0, color: Color32::from_black_alpha(150) }),
        Style::Current => (14, egui::Shadow { offset: [0, 24], blur: 60, spread: 0, color: Color32::from_black_alpha(160) }),
        _ => (14, egui::Shadow { offset: [0, 20], blur: 56, spread: 0, color: Color32::from_black_alpha(140) }),
    };
    let area = egui::Area::new(egui::Id::unique("settings-key-picker")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        Frame::new().fill(theme::SOLID).stroke(Stroke::new(1.0, theme::BORDER_STRONG)).corner_radius(radius).shadow(shadow).show(ui, |ui| {
            ui.set_width(width);
            ui.set_max_height(height);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let clicked = match style {
                Style::Current => current(ui, p, &m, present, width, height),
                Style::Aurora => aurora(ui, p, &m, present, width, height),
                Style::Split => split(ui, p, &m, present, width, height),
                Style::Clean => clean(ui, p, &m, present, width, height),
                Style::Minimal => minimal(ui, p, &m, present, width, height),
            };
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

// ---- pièces communes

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

/// « type · défaut », en un texte discret.
fn meta_text(k: &KeyDoc) -> String {
    format!("{}  ·  {}", k.type_name(), default_text(k))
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
fn search_row(ui: &mut Ui, p: &mut KeyPicker, m: &Model, width: f32, h: f32, token: Option<&str>) -> Rect {
    let (row, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    let pt = ui.painter().clone();
    icons::paint(&pt, Icon::Magnifier, Rect::from_center_size(pos2(row.min.x + 22.0, row.center().y), vec2(15.0, 15.0)), theme::MUTED);
    let count = one_line(&pt, m.count_label(p), FontId::proportional(11.5), theme::FAINT, 160.0);
    let right = row.max.x - 16.0 - count.size().x;
    at(&pt, right, row.center().y, count);
    let mut x = row.min.x + 40.0;
    if let Some(token) = token {
        let g = pt.layout_no_wrap(token.to_string(), widgets::medium(12.0), theme::ACCENT_TEXT);
        let r = Rect::from_min_size(pos2(x, row.center().y - 11.0), vec2(g.size().x + 16.0, 22.0));
        pt.rect_filled(r, 6.0, widgets::alpha(theme::ACCENT, 0.16));
        at(&pt, r.min.x + 8.0, r.center().y, g);
        x = r.max.x + 8.0;
    }
    let hint = if token.is_some() { t("Chercher dans ce thème…") } else { t("Chercher une clé : police, défilement, IA…") };
    search_field(ui, Rect::from_min_max(pos2(x, row.min.y), pos2(right - 12.0, row.max.y)), p, 15.0, hint);
    pt.hline(row.x_range(), row.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
    row
}

/// Le pied : les touches, tant qu'elles tiennent dans la largeur.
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

/// Une rangée d'onglets de thème (Tout, puis chacun) ; le clic choisit, un second clic revient à
/// Tout. `dots` : la pastille de 6 px de chaque thème. Les écarts se resserrent si la place manque.
/// Renvoie les rectangles des onglets.
fn theme_tabs(ui: &mut Ui, p: &mut KeyPicker, row: Rect, pill: bool, dots: bool) {
    let pt = ui.painter().clone();
    let font = widgets::medium(12.0);
    let labels: Vec<(Option<usize>, Arc<Galley>)> = std::iter::once(None)
        .chain((0..GROUPS.len()).map(Some))
        .map(|g| {
            let name = g.map_or(t("Tout"), |g| t(GROUPS[g].1));
            (g, pt.layout_no_wrap(name.to_string(), font.clone(), theme::MUTED))
        })
        .collect();
    let dot_w = |g: &Option<usize>| if dots && g.is_some() { 12.0 } else { 0.0 };
    let text_w: f32 = labels.iter().map(|(g, l)| l.size().x + dot_w(g)).sum();
    let avail = row.width() - 24.0;
    let pad = ((avail - text_w) / labels.len() as f32).clamp(8.0, if pill { 22.0 } else { 26.0 });
    let mut x = row.min.x + 12.0;
    let cy = row.center().y;
    for (g, label) in labels {
        let w = label.size().x + dot_w(&g) + pad;
        let r = Rect::from_min_size(pos2(x, cy - 12.0), vec2(w, 24.0));
        x += w + if pill { 4.0 } else { 0.0 };
        let resp = ui.interact(r, ui.scope_id().with(("kp-tab", g)), Sense::click());
        let on = p.group == g;
        let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
        let color = if on { theme::TEXT } else { theme::mix(theme::MUTED, theme::TEXT, h * 0.6) };
        if pill {
            if on {
                pt.rect(r, 12.0, widgets::alpha(theme::ACCENT, 0.16), Stroke::new(1.0, widgets::alpha(theme::ACCENT, 0.45)), StrokeKind::Inside);
            } else if h > 0.0 {
                pt.rect_filled(r, 12.0, theme::RAISE_2.gamma_multiply(0.7 * h));
            }
        } else if on {
            // Le trait d'accent, posé sur le filet du bas de la rangée.
            pt.rect_filled(Rect::from_min_max(pos2(r.min.x + 4.0, row.max.y - 2.0), pos2(r.max.x - 4.0, row.max.y)), 1.0, theme::ACCENT);
        }
        let mut tx = r.min.x + pad / 2.0;
        if dot_w(&g) > 0.0 && let Some(gi) = g {
            pt.circle_filled(pos2(tx + 3.0, cy), 3.0, GROUPS[gi].3);
            tx += 12.0;
        }
        let g2 = pt.layout_no_wrap(label.text().to_string(), font.clone(), color);
        at(&pt, tx, cy, g2);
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

/// Un titre de thème (petites capitales grises), avec la pastille du thème si `dot`.
fn group_title(ui: &mut Ui, g: usize, width: f32, h: f32, dot: bool) {
    let (r, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    let pt = ui.painter();
    let cy = r.max.y - 11.0;
    let mut x = r.min.x + 22.0;
    if dot {
        pt.circle_filled(pos2(x + 3.0, cy), 3.0, GROUPS[g].3);
        x += 13.0;
    }
    at(pt, x, cy, caps(pt, t(GROUPS[g].0), theme::FAINT));
}

/// Le fond d'une ligne : sélection teintée d'accent, survol discret.
fn row_fill(ui: &Ui, card: Rect, resp: &Response, sel: bool, radius: f32) {
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered() && !sel);
    if sel {
        ui.painter().rect_filled(card, radius, widgets::alpha(theme::ACCENT, 0.16));
    } else if h > 0.0 {
        ui.painter().rect_filled(card, radius, theme::RAISE_2.gamma_multiply(0.6 * h));
    }
}

/// La description entière au survol, si la ligne la coupe.
fn doc_tooltip(resp: &Response, k: &KeyDoc, elided: bool) {
    if resp.hovered() && elided {
        resp.clone().on_hover_text(doc_text(k));
    }
}

// ---- « aurora » : liste compacte et détail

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
    theme_tabs(ui, p, tabs, true, true);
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
                group_title(ui, *g, left_w, if i == 0 { 24.0 } else { 34.0 }, true);
            }
            let sel = i == p.selected;
            let (r, resp) = ui.allocate_exact_size(vec2(left_w, 30.0), Sense::click());
            let card = r.shrink2(vec2(10.0, 1.0));
            row_fill(ui, card, &resp, sel, 8.0);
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
    pt.circle_filled(pos2(r.min.x + 3.0, r.center().y), 3.0, GROUPS[g].3);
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

// ---- « split » : thèmes en colonne, liste à droite

fn split(ui: &mut Ui, p: &mut KeyPicker, m: &Model, present: &[String], width: f32, height: f32) -> Option<Picked> {
    let mut picked = None;
    let head = search_row(ui, p, m, width, 52.0, None);
    let footer_h = 34.0;
    let body_h = (height - head.height() - footer_h).max(160.0);
    let (body, _) = ui.allocate_exact_size(vec2(width, body_h), Sense::hover());
    let side_w = (width * 0.27).clamp(170.0, 200.0);
    let side = Rect::from_min_size(body.min, vec2(side_w, body_h));
    let list_r = Rect::from_min_max(pos2(side.max.x, body.min.y), body.max);
    let pt = ui.painter().clone();
    pt.rect_filled(side, 0.0, widgets::alpha(Color32::BLACK, 0.14));
    pt.vline(side.max.x - 0.5, side.y_range(), Stroke::new(1.0, theme::BORDER));
    // ---- la barre des thèmes
    at(&pt, side.min.x + 18.0, side.min.y + 20.0, caps(&pt, t("Thèmes"), theme::FAINT));
    let mut y = side.min.y + 34.0;
    let total: usize = m.counts.iter().sum();
    for g in std::iter::once(None).chain((0..GROUPS.len()).map(Some)) {
        let r = Rect::from_min_size(pos2(side.min.x + 8.0, y), vec2(side_w - 16.0, 30.0));
        y += 32.0;
        let resp = ui.interact(r, ui.scope_id().with(("kp-side", g)), Sense::click());
        let on = p.group == g;
        let h = widgets::ease(ui.ctx(), resp.id, resp.hovered() && !on);
        if on {
            pt.rect_filled(r, 8.0, widgets::alpha(theme::ACCENT, 0.16));
            pt.rect_filled(Rect::from_min_size(pos2(r.min.x, r.min.y + 8.0), vec2(3.0, r.height() - 16.0)), 1.5, theme::ACCENT);
        } else if h > 0.0 {
            pt.rect_filled(r, 8.0, theme::RAISE_2.gamma_multiply(0.6 * h));
        }
        let n = g.map_or(total, |g| m.counts[g]);
        let cnt = pt.layout_no_wrap(n.to_string(), FontId::proportional(11.5), if on { theme::ACCENT_TEXT } else { theme::FAINT });
        let cx = r.max.x - 10.0 - cnt.size().x;
        at(&pt, cx, r.center().y, cnt);
        let color = if on { theme::TEXT } else if n == 0 { theme::FAINT } else { theme::MUTED };
        let name = g.map_or(t("Tout"), |g| t(GROUPS[g].0));
        at(&pt, r.min.x + 12.0, r.center().y, one_line(&pt, name.to_string(), FontId::proportional(12.5), color, cx - r.min.x - 18.0));
        if resp.clicked() {
            p.set_group(if on && g.is_some() { None } else { g });
        }
    }
    // ---- la liste
    let lw = list_r.width();
    let mut list = ui.new_child(egui::UiBuilder::new().max_rect(list_r).layout(Layout::top_down(Align::Min)));
    egui::ScrollArea::vertical().id_salt("kp-split-list").max_height(body_h).min_scrolled_height(body_h).auto_shrink([false, false]).show(&mut list, |ui| {
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        ui.add_space(6.0);
        if m.shown.is_empty() {
            empty(ui, p, lw);
            return;
        }
        let mut last = usize::MAX;
        for (i, (k, g, _)) in m.shown.iter().enumerate() {
            if m.grouped(p) && *g != last {
                last = *g;
                group_title(ui, *g, lw, if i == 0 { 22.0 } else { 32.0 }, false);
            }
            if let Some(c) = two_line_row(ui, p, m, i, k, present, lw) {
                picked = Some(c);
            }
        }
        ui.add_space(8.0);
    });
    footer(ui, width, footer_h, t("ajouter"));
    picked
}

/// Une ligne sur deux lignes de texte (« split », « clean ») : le nom (et une coche si la clé
/// est là), type et défaut discrets à droite ; la description d'une ligne dessous.
fn two_line_row(ui: &mut Ui, p: &mut KeyPicker, m: &Model, i: usize, k: &'static KeyDoc, present: &[String], w: f32) -> Option<Picked> {
    let mut picked = None;
    let sel = i == p.selected;
    let (r, resp) = ui.allocate_exact_size(vec2(w, 52.0), Sense::click());
    let card = r.shrink2(vec2(10.0, 2.0));
    row_fill(ui, card, &resp, sel, 9.0);
    let pt = ui.painter();
    let x0 = card.min.x + 14.0;
    let y1 = card.min.y + 16.0;
    let meta = one_line(pt, meta_text(k), FontId::proportional(11.5), theme::FAINT, (card.width() * 0.42).min(240.0));
    let mx = card.max.x - 14.0 - meta.size().x;
    at(pt, mx, y1, meta);
    let here = present.contains(&k.key);
    let name = truncated(pt, name_job(k, &m.words, FontId::monospace(13.0), if sel { Color32::WHITE } else { theme::TEXT }), mx - x0 - if here { 34.0 } else { 14.0 });
    let nr = at(pt, x0, y1, name);
    if here {
        icons::paint(pt, Icon::Check, Rect::from_center_size(pos2(nr.max.x + 12.0, y1), vec2(11.0, 11.0)), if sel { theme::ACCENT_TEXT } else { theme::FAINT });
    }
    let doc = one_line(pt, doc_text(k), FontId::proportional(12.0), theme::MUTED, card.width() - 28.0);
    let elided = doc.elided;
    at(pt, x0, card.min.y + 35.0, doc);
    doc_tooltip(&resp, k, elided);
    row_events(ui, p, i, r, &resp, k, present, &mut picked);
    picked
}

// ---- « clean » : un volet, onglets textuels

fn clean(ui: &mut Ui, p: &mut KeyPicker, m: &Model, present: &[String], width: f32, height: f32) -> Option<Picked> {
    let mut picked = None;
    let head = search_row(ui, p, m, width, 52.0, None);
    let (tabs, _) = ui.allocate_exact_size(vec2(width, 38.0), Sense::hover());
    ui.painter().hline(tabs.x_range(), tabs.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
    theme_tabs(ui, p, tabs, false, false);
    let footer_h = 34.0;
    let list_h = (height - head.height() - tabs.height() - footer_h).max(160.0);
    egui::ScrollArea::vertical().id_salt("kp-clean-list").max_height(list_h).min_scrolled_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
        ui.set_width(width);
        ui.add_space(6.0);
        if m.shown.is_empty() {
            empty(ui, p, width);
            return;
        }
        let mut last = usize::MAX;
        for (i, (k, g, _)) in m.shown.iter().enumerate() {
            if m.grouped(p) && *g != last {
                last = *g;
                group_title(ui, *g, width, if i == 0 { 22.0 } else { 32.0 }, false);
            }
            if let Some(c) = two_line_row(ui, p, m, i, k, present, width) {
                picked = Some(c);
            }
        }
        ui.add_space(8.0);
    });
    footer(ui, width, footer_h, t("ajouter"));
    picked
}

// ---- « minimal » : palette de commandes

fn minimal(ui: &mut Ui, p: &mut KeyPicker, m: &Model, present: &[String], width: f32, height: f32) -> Option<Picked> {
    let mut picked = None;
    let token = p.group.map(|g| t(GROUPS[g].1));
    let head = search_row(ui, p, m, width, 52.0, token);
    let footer_h = 34.0;
    let list_h = (height - head.height() - footer_h).max(160.0);
    egui::ScrollArea::vertical().id_salt("kp-minimal-list").max_height(list_h).min_scrolled_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
        ui.set_width(width);
        ui.add_space(6.0);
        if m.shown.is_empty() {
            empty(ui, p, width);
            return;
        }
        for (i, (k, _, _)) in m.shown.iter().enumerate() {
            let sel = i == p.selected;
            // Seule la ligne choisie déplie sa description.
            let doc = sel.then(|| {
                let mut j = LayoutJob::default();
                j.append(&doc_text(k), 0.0, TextFormat { line_height: Some(18.0), ..TextFormat::simple(FontId::proportional(12.5), theme::MUTED) });
                j.wrap.max_width = width - 20.0 - 28.0;
                ui.painter().layout_job(j)
            });
            let h = 32.0 + doc.as_ref().map_or(0.0, |d| d.size().y + 10.0);
            let (r, resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
            let card = r.shrink2(vec2(10.0, 1.0));
            row_fill(ui, card, &resp, sel, 8.0);
            let pt = ui.painter();
            let y1 = card.min.y + 15.0;
            let def = one_line(pt, default_text(k), FontId::monospace(11.5), theme::FAINT, (card.width() * 0.4).min(220.0));
            let dx = card.max.x - 14.0 - def.size().x;
            at(pt, dx, y1, def);
            let here = present.contains(&k.key);
            let name = truncated(pt, name_job(k, &m.words, FontId::monospace(13.0), if sel { Color32::WHITE } else { theme::TEXT }), dx - card.min.x - 14.0 - if here { 34.0 } else { 14.0 });
            let nr = at(pt, card.min.x + 14.0, y1, name);
            if here {
                icons::paint(pt, Icon::Check, Rect::from_center_size(pos2(nr.max.x + 12.0, y1), vec2(11.0, 11.0)), if sel { theme::ACCENT_TEXT } else { theme::FAINT });
            }
            if let Some(d) = doc {
                pt.galley(pos2(card.min.x + 14.0, card.min.y + 30.0), d, theme::MUTED);
            }
            row_events(ui, p, i, r, &resp, k, present, &mut picked);
        }
        ui.add_space(8.0);
    });
    footer(ui, width, footer_h, t("ajouter"));
    picked
}

// ---- la présentation d'origine : pastilles colorées

fn current(ui: &mut Ui, p: &mut KeyPicker, m: &Model, present: &[String], width: f32, height: f32) -> Option<Picked> {
    let mut picked = None;
    let ctx = ui.ctx().clone();
    // ---- recherche
    let (row, _) = ui.allocate_exact_size(vec2(width, 50.0), Sense::hover());
    let pt = ui.painter().clone();
    let badge = Rect::from_center_size(pos2(row.min.x + 26.0, row.center().y), vec2(28.0, 28.0));
    pt.rect_filled(badge, 8.0, widgets::alpha(theme::ACCENT, if p.query.is_empty() { 0.12 } else { 0.22 }));
    icons::paint(&pt, Icon::Settings, Rect::from_center_size(badge.center(), vec2(15.0, 15.0)), theme::ACCENT_TEXT);
    let g = pt.layout_no_wrap(m.count_label(p), FontId::proportional(12.0), theme::FAINT);
    let right = row.max.x - 16.0 - g.size().x;
    pt.galley(pos2(right, row.center().y - g.size().y / 2.0), g, theme::FAINT);
    search_field(ui, Rect::from_min_max(pos2(row.min.x + 50.0, row.min.y), pos2(right - 12.0, row.max.y)), p, 15.5, t("Chercher une clé : police, défilement, IA…"));
    widgets::gradient_rule(&pt, Rect::from_min_size(pos2(row.min.x, row.max.y - 1.0), vec2(row.width(), 1.0)), theme::ACCENT, theme::SQL_SPINE_BOTTOM);
    // ---- pastilles des thèmes
    ui.add_space(8.0);
    // Une marge des deux côtés : une ligne de pastilles qui passe à la ligne reste alignée.
    Frame::new().inner_margin(Margin::symmetric(12, 0)).show(ui, |ui| {
        ui.set_width(width - 24.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            let chip = |ui: &mut egui::Ui, label: &str, icon: Option<Icon>, color: Color32, on: bool| -> bool {
                let g = ui.painter().layout_no_wrap(label.to_string(), widgets::medium(12.0), if on { Color32::WHITE } else { theme::MUTED });
                let iw = if icon.is_some() { 18.0 } else { 0.0 };
                let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 20.0 + iw, 26.0), Sense::click());
                let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
                let pt = ui.painter();
                let fill = if on { widgets::alpha(color, 0.32) } else { theme::mix(theme::RAISE, theme::RAISE_2, h) };
                pt.rect(r, 13.0, fill, Stroke::new(1.0, if on { widgets::alpha(color, 0.8) } else { theme::BORDER }), StrokeKind::Inside);
                if let Some(icon) = icon {
                    icons::paint(pt, icon, Rect::from_center_size(pos2(r.min.x + 16.0, r.center().y), vec2(13.0, 13.0)), if on { Color32::WHITE } else { color });
                }
                pt.galley(pos2(r.min.x + 10.0 + iw, r.center().y - g.size().y / 2.0), g, Color32::WHITE);
                resp.clicked()
            };
            if chip(ui, t("Tout"), None, theme::ACCENT, p.group.is_none()) {
                p.set_group(None);
            }
            for (gi, (name, _, icon, color)) in GROUPS.iter().enumerate() {
                if chip(ui, t(name), Some(*icon), *color, p.group == Some(gi)) {
                    p.set_group(if p.group == Some(gi) { None } else { Some(gi) });
                }
            }
        });
    });
    ui.add_space(8.0);
    ui.painter().hline(ui.max_rect().x_range(), ui.cursor().min.y, Stroke::new(1.0, theme::BORDER));
    // ---- la liste
    let footer_h = 34.0;
    let list_h = (height - ui.min_rect().height() - footer_h).max(120.0);
    egui::ScrollArea::vertical().max_height(list_h).min_scrolled_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
        ui.set_width(width);
        if m.shown.is_empty() {
            let (r, _) = ui.allocate_exact_size(vec2(width, 90.0), Sense::hover());
            ui.painter().text(r.center(), Align2::CENTER_CENTER, tr!("Aucune clé ne correspond à « {} »", p.query.trim()), FontId::proportional(13.0), theme::FAINT);
            return;
        }
        let mut last_group = usize::MAX;
        for (i, (k, g, _)) in m.shown.iter().enumerate() {
            // Titre du thème (liste rangée, sans recherche).
            if m.words.is_empty() && *g != last_group {
                last_group = *g;
                let (name, _, icon, color) = GROUPS[*g];
                let (r, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
                let pt = ui.painter();
                icons::paint(pt, icon, Rect::from_center_size(pos2(r.min.x + 22.0, r.center().y + 3.0), vec2(13.0, 13.0)), color);
                pt.text(pos2(r.min.x + 36.0, r.center().y + 3.0), Align2::LEFT_CENTER, t(name).to_uppercase(), widgets::semibold(11.0), widgets::alpha(color, 0.9));
            }
            let here = present.contains(&k.key);
            let sel = i == p.selected;
            let row_h = 58.0;
            let (r, resp) = ui.allocate_exact_size(vec2(width, row_h), Sense::click());
            let card = r.shrink2(vec2(8.0, 2.0));
            let h = widgets::ease(&ctx, resp.id, resp.hovered() && !sel);
            let pt = ui.painter();
            let color = GROUPS[*g].3;
            if sel {
                pt.rect(card, 9.0, theme::mix(theme::SOLID, theme::ACCENT, 0.16), Stroke::new(1.0, widgets::alpha(theme::ACCENT, 0.55)), StrokeKind::Inside);
                pt.rect_filled(Rect::from_min_size(pos2(card.min.x + 1.0, card.min.y + 10.0), vec2(3.0, card.height() - 20.0)), 1.5, theme::ACCENT);
            } else if h > 0.0 {
                pt.rect_filled(card, 9.0, theme::RAISE_2.gamma_multiply(0.7 * h));
            }
            let x0 = card.min.x + 14.0;
            let y1 = card.min.y + 17.0;
            // Nom (la partie cherchée en évidence), type, et valeur par défaut à droite.
            let name_color = if here { theme::MUTED } else { theme::TEXT };
            let g = pt.layout_job(name_job(k, &m.words, FontId::monospace(13.0), name_color));
            pt.galley(pos2(x0, y1 - g.size().y / 2.0), g.clone(), name_color);
            let mut x = x0 + g.size().x + 10.0;
            let ty = pt.layout_no_wrap(k.type_name().to_string(), FontId::proportional(11.0), widgets::alpha(color, 0.95));
            let tr_ = Rect::from_min_size(pos2(x, y1 - 9.0), vec2(ty.size().x + 14.0, 18.0));
            pt.rect_filled(tr_, 9.0, widgets::alpha(color, 0.13));
            pt.galley(pos2(tr_.min.x + 7.0, y1 - ty.size().y / 2.0), ty, color);
            x = tr_.max.x + 6.0;
            if here {
                let pg = pt.layout_no_wrap(t("déjà présente").to_string(), FontId::proportional(11.0), theme::SUCCESS);
                let pr = Rect::from_min_size(pos2(x, y1 - 9.0), vec2(pg.size().x + 22.0, 18.0));
                pt.rect_filled(pr, 9.0, widgets::alpha(theme::SUCCESS, 0.12));
                icons::paint(pt, Icon::Check, Rect::from_center_size(pos2(pr.min.x + 10.0, y1), vec2(10.0, 10.0)), theme::SUCCESS);
                pt.galley(pos2(pr.min.x + 17.0, y1 - pg.size().y / 2.0), pg, theme::SUCCESS);
                x = pr.max.x + 6.0;
            }
            let dg = one_line(pt, default_text(k), FontId::monospace(11.5), theme::FAINT, (card.max.x - 14.0 - x - 10.0).clamp(0.0, 200.0));
            pt.galley(pos2(card.max.x - 14.0 - dg.size().x, y1 - dg.size().y / 2.0), dg, theme::FAINT);
            // Description, une ligne (entière au survol).
            let dgal = one_line(pt, doc_text(k), FontId::proportional(12.5), theme::MUTED, card.width() - 28.0);
            let elided = dgal.elided;
            pt.galley(pos2(x0, card.min.y + 39.0 - dgal.size().y / 2.0), dgal, theme::MUTED);
            doc_tooltip(&resp, k, elided);
            row_events(ui, p, i, r, &resp, k, present, &mut picked);
        }
    });
    // ---- pied : les touches
    footer(ui, width, footer_h, t("ajouter"));
    picked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_style_comes_from_its_name() {
        assert_eq!(Style::parse("aurora"), Style::Aurora);
        assert_eq!(Style::parse(" Split "), Style::Split);
        assert_eq!(Style::parse("clean"), Style::Clean);
        assert_eq!(Style::parse("minimal"), Style::Minimal);
        assert_eq!(Style::parse(""), Style::Current);
        assert_eq!(Style::parse("autre"), Style::Current);
    }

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
