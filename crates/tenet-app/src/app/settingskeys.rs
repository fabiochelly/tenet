//! « Ajouter une clé » de settings.json : un panneau qui liste toutes les clés connues, rangées
//! par thème, avec leur description, leur type et leur valeur par défaut. Un champ filtre au fil
//! de la frappe (nom ou description, accents ignorés) ; des pastilles restreignent à un thème.
//! Entrée ajoute la clé (avec sa valeur par défaut, curseur sur la valeur) ; une clé déjà
//! présente y amène le curseur.

use egui::{Align2, Color32, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, pos2, vec2};

use super::*;
use crate::settings_help::{self as help, KeyDoc};

/// Les thèmes, dans l'ordre d'affichage : (nom, icône, couleur).
const GROUPS: [(&str, Icon, Color32); 7] = [
    ("Apparence", Icon::Sparkle, Color32::from_rgb(0xbb, 0x9a, 0xf7)),
    ("Édition", Icon::Edit, Color32::from_rgb(0x7d, 0xcf, 0xff)),
    ("Défilement", Icon::Rows, Color32::from_rgb(0x9e, 0xce, 0x6a)),
    ("Analyse du code", Icon::Problems, Color32::from_rgb(0xf0, 0xa4, 0x5a)),
    ("Recherche", Icon::Magnifier, Color32::from_rgb(0x73, 0xda, 0xca)),
    ("Intelligence artificielle", Icon::Sparkles, Color32::from_rgb(0xf7, 0x76, 0x8e)),
    ("Divers", Icon::Sliders, Color32::from_rgb(0x9b, 0x9d, 0xa6)),
];

/// Le thème d'une clé (indice dans GROUPS).
fn group_of(key: &str) -> usize {
    const LOOK: &[&str] = &["language", "code_font", "ui_font", "code_font_size", "ui_font_size", "terminal_font_size", "line_height", "tab_style", "scrollbar_style", "scrollbar_radius", "selection_style", "syntax_theme", "usage_style", "method_separators", "highlight_current_method", "method_background", "method_border", "breadcrumbs", "diff_framed", "show_frame_time"];
    const EDIT: &[&str] = &["soft_wrap", "surround_selection", "parameter_hints", "hover_docs", "inlay_hints", "highlight_usages", "semantic_marks", "sql_marker", "usage_counts"];
    const SCROLL: &[&str] = &["smooth_scroll", "wheel_lines", "trackpad_speed", "trackpad_inertia"];
    const ANALYSIS: &[&str] = &["inspections", "disabled_inspections", "diagnostics_level", "inspection_levels", "linters", "lsp", "phpstan_memory", "tools", "test_command"];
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
}

/// Dessine le panneau. Renvoie (choix, fermer).
pub(super) fn show(ctx: &egui::Context, p: &mut KeyPicker, present: &[String]) -> (Option<Picked>, bool) {
    let words: Vec<String> = fold(&p.query).split_whitespace().map(str::to_string).collect();
    // Les clés retenues, par thème puis dans l'ordre du fichier (ou par score si l'on cherche).
    let mut shown: Vec<(&'static KeyDoc, usize, u32)> = help::keys()
        .iter()
        .filter_map(|k| {
            let g = group_of(&k.key);
            if p.group.is_some_and(|want| want != g) {
                return None;
            }
            Some((k, g, if words.is_empty() { 0 } else { score(k, &words)? }))
        })
        .collect();
    if words.is_empty() {
        shown.sort_by_key(|(_, g, _)| *g);
    } else {
        shown.sort_by(|a, b| b.2.cmp(&a.2));
    }
    let n = shown.len();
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
    // Tab : thème suivant (Tout, puis chacun).
    if tab {
        p.group = match p.group {
            None => Some(0),
            Some(g) if g + 1 < GROUPS.len() => Some(g + 1),
            _ => None,
        };
        p.selected = 0;
    }
    p.reveal |= up || down || pgup || pgdn;
    p.selected = p.selected.min(n.saturating_sub(1));
    let mut picked = None;
    if enter && let Some((k, _, _)) = shown.get(p.selected) {
        picked = Some(if present.contains(&k.key) { Picked::Goto(k) } else { Picked::Add(k) });
    }

    let screen = ctx.content_rect();
    let width = 620.0_f32.min(screen.width() - 24.0);
    let height = 540.0_f32.min(screen.bottom() - p.anchor.y - 16.0).max(240.0);
    let pos = pos2((p.anchor.x - width).max(screen.left() + 8.0), p.anchor.y);
    let mut close = esc;
    let missing = help::keys().iter().filter(|k| !present.contains(&k.key)).count();
    let area = egui::Area::new(egui::Id::unique("settings-key-picker")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        Frame::new()
            .fill(theme::SOLID)
            .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
            .corner_radius(14)
            .shadow(egui::Shadow { offset: [0, 24], blur: 60, spread: 0, color: Color32::from_black_alpha(160) })
            .show(ui, |ui| {
                ui.set_width(width);
                ui.set_max_height(height);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                // ---- recherche
                let (row, _) = ui.allocate_exact_size(vec2(width, 50.0), Sense::hover());
                let pt = ui.painter().clone();
                let badge = Rect::from_center_size(pos2(row.min.x + 26.0, row.center().y), vec2(28.0, 28.0));
                pt.rect_filled(badge, 8.0, widgets::alpha(theme::ACCENT, if p.query.is_empty() { 0.12 } else { 0.22 }));
                icons::paint(&pt, Icon::Settings, Rect::from_center_size(badge.center(), vec2(15.0, 15.0)), theme::ACCENT_TEXT);
                let count = if words.is_empty() && p.group.is_none() { tr!("{} clés · {} à ajouter", help::keys().len(), missing) } else { tr!("{} résultat(s)", n) };
                let g = pt.layout_no_wrap(count, FontId::proportional(12.0), theme::FAINT);
                let right = row.max.x - 16.0 - g.size().x;
                pt.galley(pos2(right, row.center().y - g.size().y / 2.0), g, theme::FAINT);
                let field = Rect::from_min_max(pos2(row.min.x + 50.0, row.min.y), pos2(right - 12.0, row.max.y));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field).layout(Layout::left_to_right(Align::Center)));
                let edit = child.add(
                    egui::TextEdit::singleline(&mut p.query)
                        .font(FontId::proportional(15.5))
                        .text_color(theme::TEXT)
                        .frame(Frame::NONE)
                        .margin(Margin::ZERO)
                        .desired_width(field.width())
                        .hint_text(RichText::new(t("Chercher une clé : police, défilement, IA…")).size(15.5).color(theme::FAINT)),
                );
                keep_focus(&edit);
                if edit.changed() {
                    p.selected = 0;
                    p.reveal = true;
                }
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
                        pt.rect(r, 13.0, fill, Stroke::new(1.0, if on { widgets::alpha(color, 0.8) } else { theme::BORDER }), egui::StrokeKind::Inside);
                        if let Some(icon) = icon {
                            icons::paint(pt, icon, Rect::from_center_size(pos2(r.min.x + 16.0, r.center().y), vec2(13.0, 13.0)), if on { Color32::WHITE } else { color });
                        }
                        pt.galley(pos2(r.min.x + 10.0 + iw, r.center().y - g.size().y / 2.0), g, Color32::WHITE);
                        resp.clicked()
                    };
                    if chip(ui, t("Tout"), None, theme::ACCENT, p.group.is_none()) {
                        p.group = None;
                        p.selected = 0;
                    }
                    for (gi, (name, icon, color)) in GROUPS.iter().enumerate() {
                        if chip(ui, t(name), Some(*icon), *color, p.group == Some(gi)) {
                            p.group = if p.group == Some(gi) { None } else { Some(gi) };
                            p.selected = 0;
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
                    if shown.is_empty() {
                        let (r, _) = ui.allocate_exact_size(vec2(width, 90.0), Sense::hover());
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, tr!("Aucune clé ne correspond à « {} »", p.query.trim()), FontId::proportional(13.0), theme::FAINT);
                        return;
                    }
                    let mut last_group = usize::MAX;
                    for (i, (k, g, _)) in shown.iter().enumerate() {
                        // Titre du thème (liste rangée, sans recherche).
                        if words.is_empty() && *g != last_group {
                            last_group = *g;
                            let (name, icon, color) = GROUPS[*g];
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
                        let h = widgets::ease(ctx, resp.id, resp.hovered() && !sel);
                        let pt = ui.painter();
                        let color = GROUPS[*g].2;
                        if sel {
                            pt.rect(card, 9.0, theme::mix(theme::SOLID, theme::ACCENT, 0.16), Stroke::new(1.0, widgets::alpha(theme::ACCENT, 0.55)), egui::StrokeKind::Inside);
                            pt.rect_filled(Rect::from_min_size(pos2(card.min.x + 1.0, card.min.y + 10.0), vec2(3.0, card.height() - 20.0)), 1.5, theme::ACCENT);
                            if p.reveal {
                                ui.scroll_to_rect(r, None);
                                p.reveal = false;
                            }
                        } else if h > 0.0 {
                            pt.rect_filled(card, 9.0, theme::RAISE_2.gamma_multiply(0.7 * h));
                        }
                        let x0 = card.min.x + 14.0;
                        let y1 = card.min.y + 17.0;
                        // Nom (la partie cherchée en évidence), type, et valeur par défaut à droite.
                        let mut job = egui::text::LayoutJob::default();
                        let mono = FontId::monospace(13.0);
                        let name_color = if here { theme::MUTED } else { theme::TEXT };
                        let hit = words.iter().filter_map(|w| fold(&k.key).find(w.as_str()).map(|s| s..s + w.len())).next();
                        match hit {
                            Some(h) if k.key.is_char_boundary(h.start) && k.key.is_char_boundary(h.end) => {
                                job.append(&k.key[..h.start], 0.0, egui::TextFormat::simple(mono.clone(), name_color));
                                job.append(&k.key[h.clone()], 0.0, egui::TextFormat { background: widgets::alpha(theme::ACCENT, 0.3), ..egui::TextFormat::simple(mono.clone(), Color32::WHITE) });
                                job.append(&k.key[h.end..], 0.0, egui::TextFormat::simple(mono.clone(), name_color));
                            }
                            _ => job.append(&k.key, 0.0, egui::TextFormat::simple(mono.clone(), name_color)),
                        }
                        let g = pt.layout_job(job);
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
                        let default = serde_json::to_string(&k.default).unwrap_or_default();
                        let mut dj = egui::text::LayoutJob::simple_singleline(default, FontId::monospace(11.5), theme::FAINT);
                        dj.wrap = egui::text::TextWrapping::truncate_at_width((card.max.x - 14.0 - x - 10.0).clamp(0.0, 200.0));
                        let dg = pt.layout_job(dj);
                        pt.galley(pos2(card.max.x - 14.0 - dg.size().x, y1 - dg.size().y / 2.0), dg, theme::FAINT);
                        // Description, une ligne (entière au survol).
                        let doc = if k.doc.is_empty() { t("Pas de description").to_string() } else { crate::i18n::t_doc(&k.doc) };
                        let mut j = egui::text::LayoutJob::simple_singleline(doc, FontId::proportional(12.5), theme::MUTED);
                        j.wrap = egui::text::TextWrapping::truncate_at_width(card.width() - 28.0);
                        let dgal = pt.layout_job(j);
                        let elided = dgal.elided;
                        pt.galley(pos2(x0, card.min.y + 39.0 - dgal.size().y / 2.0), dgal, theme::MUTED);
                        if resp.hovered() && elided {
                            resp.clone().on_hover_text(crate::i18n::t_doc(&k.doc));
                        }
                        if resp.hovered() && ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO) {
                            p.selected = i;
                        }
                        if resp.clicked() {
                            picked = Some(if here { Picked::Goto(k) } else { Picked::Add(k) });
                        }
                    }
                });
                // ---- pied : les touches
                ui.painter().hline(ui.max_rect().x_range(), ui.cursor().min.y, Stroke::new(1.0, theme::BORDER));
                let (foot, _) = ui.allocate_exact_size(vec2(width, footer_h), Sense::hover());
                let pt = ui.painter();
                let mut x = foot.min.x + 16.0;
                for (keys, label) in [("↑↓", t("choisir")), ("Entrée", t("ajouter")), ("Tab", t("thème suivant")), ("Échap", t("fermer"))] {
                    let cap = widgets::key_cap(pt, 0.0, -1000.0, keys);
                    let w = cap.width();
                    let r = widgets::key_cap(pt, x + w, foot.center().y, keys);
                    let g = pt.layout_no_wrap(label.to_string(), FontId::proportional(11.5), theme::FAINT);
                    pt.galley(pos2(r.max.x + 6.0, foot.center().y - g.size().y / 2.0), g.clone(), theme::FAINT);
                    x = r.max.x + 6.0 + g.size().x + 16.0;
                }
            });
    });
    // Un clic ailleurs ferme (pas celui qui vient d'ouvrir).
    if ctx.cumulative_frame_nr() > p.opened_at + 1 && ctx.input(|i| i.pointer.any_pressed()) && !area.response.contains_pointer() {
        close = true;
    }
    (picked, close)
}
