//! Pièces communes à la recherche dans le fichier et dans le projet : le champ de saisie avec
//! ses options intégrées (casse, mot entier, expression régulière), et l'aide des expressions
//! régulières, dont chaque ligne s'insère d'un clic.

use egui::{Align2, Color32, FontId, Frame, Id, Margin, Rect, Response, Sense, Stroke, TextEdit, Ui, pos2, vec2};

use crate::i18n::t;
use crate::icons::{self, Icon};
use crate::theme;
use crate::widgets;

/// Les options d'une recherche, qui s'affichent dans le champ.
pub struct Opts<'a> {
    pub case: &'a mut bool,
    pub word: &'a mut bool,
    pub regex: &'a mut bool,
}

pub struct Field {
    pub resp: Response,
    /// Le bouton « ? » de l'aide des expressions régulières a été cliqué.
    pub help: bool,
    /// Une option a changé.
    pub toggled: bool,
}

/// Le champ : icône, texte en police de code, options à droite ; bordure d'accent quand il a
/// le focus, rouge quand le motif est invalide.
#[allow(clippy::too_many_arguments)]
/// Les teintes des champs : recherche (bleu), remplacement (vert), filtre (violet).
pub const FIND_TINT: Color32 = Color32::from_rgb(0x7a, 0xa2, 0xf7);
pub const REPLACE_TINT: Color32 = Color32::from_rgb(0x9e, 0xce, 0x6a);
pub const MASK_TINT: Color32 = Color32::from_rgb(0xbb, 0x9a, 0xf7);
const CASE_TINT: Color32 = Color32::from_rgb(0xff, 0x9e, 0x64);
const WORD_TINT: Color32 = Color32::from_rgb(0x7d, 0xcf, 0xff);
const REGEX_TINT: Color32 = Color32::from_rgb(0xbb, 0x9a, 0xf7);

/// Coloration du texte d'un champ.
#[derive(Clone, Copy, PartialEq)]
pub enum Syntax {
    Plain,
    /// Une expression régulière : échappements, classes, groupes, quantificateurs, ancres.
    Regex,
    /// Un remplacement de regex : $1, ${nom}, $$, \n.
    Replace,
}

pub fn field(ui: &mut Ui, id: Id, text: &mut String, hint: &str, icon: Icon, width: f32, error: bool, opts: Option<Opts>) -> Field {
    field_ex(ui, id, text, hint, icon, width, error, opts, Syntax::Plain)
}

/// L'erreur d'une expression régulière : son message et l'endroit fautif (octets).
pub fn regex_problem(pattern: &str) -> Option<(String, std::ops::Range<usize>)> {
    if pattern.is_empty() {
        return None;
    }
    // Le dernier motif vérifié et sa réponse : la fenêtre le demande à chaque image (titre et
    // champ), et compiler un motif avec \w prend des centaines de µs.
    thread_local! {
        static LAST: std::cell::RefCell<Option<(String, Option<(String, std::ops::Range<usize>)>)>> = const { std::cell::RefCell::new(None) };
    }
    if let Some(hit) = LAST.with(|l| l.borrow().as_ref().filter(|(p, _)| p == pattern).map(|(_, r)| r.clone())) {
        return hit;
    }
    let r = regex_problem_uncached(pattern);
    LAST.with(|l| *l.borrow_mut() = Some((pattern.to_string(), r.clone())));
    r
}

fn regex_problem_uncached(pattern: &str) -> Option<(String, std::ops::Range<usize>)> {
    match regex_syntax::ast::parse::Parser::new().parse(pattern) {
        Err(e) => {
            let sp = e.span();
            Some((e.kind().to_string(), sp.start.offset..sp.end.offset.max(sp.start.offset + 1).min(pattern.len().max(1))))
        }
        Ok(_) => regex::Regex::new(pattern).err().map(|e| (crate::search::regex_error(&e), 0..pattern.len())),
    }
}

const RE_ESCAPE: Color32 = Color32::from_rgb(0x7d, 0xcf, 0xff);
const RE_CLASS: Color32 = Color32::from_rgb(0xff, 0x9e, 0x64);
const RE_GROUP: Color32 = Color32::from_rgb(0xbb, 0x9a, 0xf7);
const RE_QUANT: Color32 = Color32::from_rgb(0xe0, 0xaf, 0x68);
const RE_ANCHOR: Color32 = Color32::from_rgb(0xf7, 0x76, 0x8e);

/// Les couleurs d'un motif, caractère par caractère (octets de début, couleur).
fn regex_colors(p: &str) -> Vec<(usize, usize, Color32)> {
    let mut out = Vec::new();
    let b: Vec<(usize, char)> = p.char_indices().collect();
    let end_of = |k: usize| b.get(k).map_or(p.len(), |x| x.0);
    let mut k = 0;
    let mut in_class = false;
    while k < b.len() {
        let (i, c) = b[k];
        let (len, color) = match c {
            '\\' => {
                // \p{…} et \x{…} : jusqu'à l'accolade fermante.
                let mut n = 2;
                if matches!(b.get(k + 1).map(|x| x.1), Some('p' | 'P' | 'x' | 'u')) && b.get(k + 2).map(|x| x.1) == Some('{') {
                    while k + n < b.len() && b[k + n - 1].1 != '}' {
                        n += 1;
                    }
                }
                (n.min(b.len() - k), if in_class { RE_CLASS } else { RE_ESCAPE })
            }
            '[' if !in_class => {
                in_class = true;
                (1, RE_CLASS)
            }
            ']' if in_class => {
                in_class = false;
                (1, RE_CLASS)
            }
            _ if in_class => (1, theme::mix(RE_CLASS, theme::TEXT, 0.45)),
            '(' => {
                // (?: (?<nom> (?P<nom> (?i) : l'en-tête du groupe entier.
                let mut n = 1;
                if b.get(k + 1).map(|x| x.1) == Some('?') {
                    n = 2;
                    if matches!(b.get(k + 2).map(|x| x.1), Some('<' | 'P')) {
                        while k + n < b.len() && b[k + n - 1].1 != '>' {
                            n += 1;
                        }
                    } else {
                        while k + n < b.len() && !matches!(b[k + n - 1].1, ':' | ')') {
                            n += 1;
                        }
                    }
                }
                (n.min(b.len() - k), RE_GROUP)
            }
            ')' => (1, RE_GROUP),
            '*' | '+' | '?' => (1, RE_QUANT),
            '{' => {
                let mut n = 1;
                while k + n < b.len() && b[k + n - 1].1 != '}' {
                    n += 1;
                }
                (n, RE_QUANT)
            }
            '^' | '$' | '|' => (1, RE_ANCHOR),
            '.' => (1, RE_ESCAPE),
            _ => (1, theme::TEXT),
        };
        out.push((i, end_of(k + len), color));
        k += len;
    }
    out
}

/// Les couleurs d'un remplacement : $1, ${nom}, $$, \n, \t.
fn replace_colors(p: &str) -> Vec<(usize, usize, Color32)> {
    let mut out = Vec::new();
    let b: Vec<(usize, char)> = p.char_indices().collect();
    let end_of = |k: usize| b.get(k).map_or(p.len(), |x| x.0);
    let mut k = 0;
    while k < b.len() {
        let (i, c) = b[k];
        let next = b.get(k + 1).map(|x| x.1);
        let (len, color) = match (c, next) {
            ('$', Some('$')) => (2, RE_ESCAPE),
            ('$', Some('{')) => {
                let mut n = 2;
                while k + n < b.len() && b[k + n - 1].1 != '}' {
                    n += 1;
                }
                (n, RE_GROUP)
            }
            ('$', Some(d)) if d.is_ascii_alphanumeric() || d == '_' => {
                let mut n = 1;
                while k + n < b.len() && (b[k + n].1.is_ascii_alphanumeric() || b[k + n].1 == '_') {
                    n += 1;
                }
                (n, RE_GROUP)
            }
            ('\\', Some('n' | 't' | '\\')) => (2, RE_ESCAPE),
            _ => (1, theme::TEXT),
        };
        out.push((i, end_of(k + len), color));
        k += len;
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn field_ex(ui: &mut Ui, id: Id, text: &mut String, hint: &str, icon: Icon, width: f32, error: bool, opts: Option<Opts>, syntax: Syntax) -> Field {
    let tint = match icon {
        Icon::Edit => REPLACE_TINT,
        Icon::Files => MASK_TINT,
        _ => FIND_TINT,
    };
    let h = 32.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
    let focused = ui.memory(|m| m.has_focus(id));
    let border = if error {
        theme::DANGER
    } else if focused {
        widgets::alpha(tint, 0.85)
    } else {
        theme::BORDER_STRONG
    };
    let fill = if focused { theme::mix(theme::FIELD, tint, 0.05) } else { theme::FIELD };
    ui.painter().rect(rect, 8.0, fill, Stroke::new(1.0, border), egui::StrokeKind::Inside);
    if focused && !error {
        ui.painter().rect_stroke(rect.expand(2.0), 10.0, Stroke::new(2.0, widgets::alpha(tint, 0.20)), egui::StrokeKind::Inside);
    }
    // L'icône dans une pastille de la teinte du champ.
    let badge = Rect::from_center_size(pos2(rect.left() + 17.0, rect.center().y), vec2(22.0, 22.0));
    let on = focused || !text.is_empty();
    ui.painter().rect_filled(badge, 6.0, widgets::alpha(if error { theme::DANGER } else { tint }, if on { 0.22 } else { 0.10 }));
    icons::paint(ui.painter(), icon, badge.shrink(4.0), if error { theme::DANGER } else if on { tint } else { theme::mix(theme::FAINT, tint, 0.5) });
    // Les options, de droite à gauche.
    let mut help = false;
    let mut toggled = false;
    let mut right = rect.right() - 5.0;
    if let Some(o) = opts {
        let chip = |ui: &mut Ui, right: &mut f32, label: &str, tip: &str, on: &mut bool, salt: &str, tint: Color32| -> bool {
            let r = Rect::from_min_size(pos2(*right - 26.0, rect.center().y - 11.0), vec2(26.0, 22.0));
            *right -= 28.0;
            let resp = ui.interact(r, id.with(salt), Sense::click()).on_hover_text(tip);
            let hv = widgets::ease(ui.ctx(), resp.id, resp.hovered());
            if *on {
                ui.painter().rect(r, 5.0, widgets::alpha(tint, 0.20), Stroke::new(1.0, widgets::alpha(tint, 0.75)), egui::StrokeKind::Inside);
            } else if hv > 0.0 {
                ui.painter().rect_filled(r, 5.0, theme::RAISE_2.gamma_multiply(hv));
            }
            let color = if *on { tint } else { theme::mix(theme::FAINT, theme::TEXT, hv) };
            ui.painter().text(r.center(), Align2::CENTER_CENTER, label, FontId::monospace(12.0), color);
            if resp.clicked() {
                *on = !*on;
                return true;
            }
            false
        };
        if *o.regex {
            let r = Rect::from_min_size(pos2(right - 22.0, rect.center().y - 11.0), vec2(22.0, 22.0));
            right -= 26.0;
            let resp = ui.interact(r, id.with("help"), Sense::click()).on_hover_text(t("Aide des expressions régulières"));
            let hv = widgets::ease(ui.ctx(), resp.id, resp.hovered());
            ui.painter().circle_stroke(r.center(), 7.5, Stroke::new(1.0, theme::mix(theme::FAINT, theme::ACCENT_TEXT, hv)));
            ui.painter().text(r.center(), Align2::CENTER_CENTER, "?", FontId::proportional(11.0), theme::mix(theme::MUTED, theme::ACCENT_TEXT, hv));
            help = resp.clicked();
            // Séparation entre l'aide et les options.
            ui.painter().vline(right + 1.0, (rect.center().y - 8.0)..=(rect.center().y + 8.0), Stroke::new(1.0, theme::BORDER));
            right -= 4.0;
        }
        toggled |= chip(ui, &mut right, ".*", t("Expression régulière (Alt-X)"), o.regex, "re", REGEX_TINT);
        toggled |= chip(ui, &mut right, "W", t("Mot entier (Alt-O)"), o.word, "word", WORD_TINT);
        toggled |= chip(ui, &mut right, "Aa", t("Respecter la casse (Alt-C)"), o.case, "case", CASE_TINT);
        // Raccourcis des options, quand le champ a le focus.
        if focused {
            let (c, w, r) = ui.input_mut(|i| (i.consume_key(egui::Modifiers::ALT, egui::Key::C), i.consume_key(egui::Modifiers::ALT, egui::Key::O), i.consume_key(egui::Modifiers::ALT, egui::Key::X)));
            if c {
                *o.case = !*o.case;
            }
            if w {
                *o.word = !*o.word;
            }
            if r {
                *o.regex = !*o.regex;
            }
            toggled |= c || w || r;
        }
    }
    let inner = Rect::from_min_max(pos2(rect.left() + 36.0, rect.top()), pos2(right - 4.0, rect.bottom()));
    // Le texte d'aide, dessiné ici pour être centré (celui de TextEdit suit la ligne de base
    // de la police à chasse fixe et paraît trop haut).
    if text.is_empty() {
        ui.painter().with_clip_rect(inner).text(pos2(inner.left() + 1.0, inner.center().y), Align2::LEFT_CENTER, hint, FontId::proportional(13.0), theme::FAINT);
    }
    // Le texte saisi centré sur la hauteur du champ : une bande de la hauteur d'une ligne de la
    // police, au milieu (la mise en page « centrée » d'egui le laissait trop haut).
    let font = FontId::monospace(13.5);
    let row_h = ui.fonts_mut(|f| f.row_height(&font));
    let band = Rect::from_min_size(pos2(inner.left(), (inner.center().y - row_h / 2.0 + 1.0).round()), vec2(inner.width(), row_h));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(band).layout(egui::Layout::left_to_right(egui::Align::Min)));
    // Coloration du motif, et l'endroit fautif souligné de rouge.
    let problem = if syntax == Syntax::Regex { regex_problem(text) } else { None };
    let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
        let s = buf.as_str();
        let spans = match syntax {
            Syntax::Regex => regex_colors(s),
            Syntax::Replace => replace_colors(s),
            Syntax::Plain => vec![(0, s.len(), theme::TEXT)],
        };
        let mut job = egui::text::LayoutJob::default();
        for (a, b, c) in spans {
            let bad = problem.as_ref().is_some_and(|(_, r)| a < r.end && b > r.start);
            let fmt = egui::TextFormat {
                font_id: FontId::monospace(13.5),
                color: if bad { theme::DANGER } else { c },
                underline: if bad { Stroke::new(1.5, theme::DANGER) } else { Stroke::NONE },
                ..Default::default()
            };
            job.append(&s[a..b], 0.0, fmt);
        }
        job.wrap.max_width = wrap;
        ui.fonts_mut(|f| f.layout_job(job))
    };
    let colored = syntax != Syntax::Plain;
    let edit = TextEdit::singleline(text).id(id);
    let edit = if colored { edit.layouter(&mut layouter) } else { edit };
    let resp = child.add(
        edit
            .font(font)
            .text_color(theme::TEXT)
            .frame(Frame::NONE)
            .margin(Margin::ZERO)
            .desired_width(inner.width()),
    );
    Field { resp, help, toggled }
}

/// Une ligne de l'aide : ce qu'on insère, ce que ça veut dire (clé de traduction).
const FIND_HELP: &[(&str, &str)] = &[
    (".", "n'importe quel caractère"),
    ("\\d", "un chiffre"),
    ("\\w", "une lettre, un chiffre ou _"),
    ("\\s", "un espace, une tabulation…"),
    ("\\b", "limite de mot"),
    ("^", "début de ligne"),
    ("$", "fin de ligne"),
    ("[abc]", "un caractère parmi a, b, c"),
    ("[^abc]", "un caractère sauf a, b, c"),
    ("a|b", "a ou b"),
    ("(…)", "groupe, repris par $1, $2…"),
    ("(?<nom>…)", "groupe nommé, repris par ${nom}"),
    ("(?:…)", "groupe sans capture"),
    ("*", "zéro fois ou plus"),
    ("+", "une fois ou plus"),
    ("?", "facultatif"),
    ("{2,5}", "de 2 à 5 fois"),
    ("*?", "le moins possible"),
    ("\\.", "un point (caractère spécial échappé)"),
];

const REPLACE_HELP: &[(&str, &str)] = &[
    ("$0", "l'occurrence entière"),
    ("$1", "le groupe 1"),
    ("${nom}", "le groupe nommé"),
    ("\\n", "retour à la ligne"),
    ("\\t", "tabulation"),
    ("$$", "un $"),
];

/// L'aide des expressions régulières sous `anchor` : renvoie le texte à insérer, et si elle
/// doit se fermer (clic ailleurs, Échap).
pub fn regex_help(ctx: &egui::Context, anchor: egui::Pos2, replace: bool) -> (Option<&'static str>, bool) {
    let mut insert = None;
    let screen = ctx.content_rect();
    let w = 430.0;
    let pos = pos2(anchor.x.min(screen.right() - w - 8.0).max(screen.left() + 8.0), anchor.y + 4.0);
    let resp = egui::Area::new(Id::unique("regex-help")).fixed_pos(pos).order(egui::Order::Tooltip).show(ctx, |ui| {
        Frame::new()
            .fill(theme::SOLID)
            .stroke(Stroke::new(1.0, theme::BORDER_STRONG))
            .corner_radius(10)
            .inner_margin(Margin::same(10))
            .shadow(egui::Shadow { offset: [0, 12], blur: 30, spread: 0, color: Color32::from_black_alpha(120) })
            .show(ui, |ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing = vec2(0.0, 1.0);
                let section = |ui: &mut Ui, title: &str, rows: &[(&'static str, &'static str)], insert: &mut Option<&'static str>| {
                    ui.add_space(2.0);
                    ui.label(egui::RichText::new(title).size(11.5).color(theme::FAINT));
                    ui.add_space(4.0);
                    for &(token, what) in rows {
                        let (r, resp) = ui.allocate_exact_size(vec2(w, 24.0), Sense::click());
                        let hv = widgets::ease(ui.ctx(), resp.id, resp.hovered());
                        if hv > 0.0 {
                            ui.painter().rect_filled(r, 5.0, theme::mix(theme::SOLID, theme::ACCENT, 0.16 * hv));
                        }
                        let g = ui.painter().layout_no_wrap(token.to_string(), FontId::monospace(12.5), theme::ACCENT_TEXT);
                        let chip = Rect::from_min_size(pos2(r.left() + 6.0, r.center().y - 9.0), vec2(g.size().x + 12.0, 18.0));
                        ui.painter().rect_filled(chip, 4.0, theme::RAISE);
                        ui.painter().galley(pos2(chip.left() + 6.0, chip.center().y - g.size().y / 2.0), g, theme::ACCENT_TEXT);
                        ui.painter().text(pos2(r.left() + 120.0, r.center().y), Align2::LEFT_CENTER, t(what), FontId::proportional(12.5), theme::mix(theme::MUTED, theme::TEXT, hv));
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if resp.clicked() {
                            *insert = Some(token);
                        }
                    }
                };
                if replace {
                    section(ui, t("Dans le remplacement"), REPLACE_HELP, &mut insert);
                    ui.add_space(6.0);
                }
                section(ui, t("Dans la recherche"), FIND_HELP, &mut insert);
                ui.add_space(6.0);
                ui.label(egui::RichText::new(t("Un clic insère l'élément à la fin du champ.")).size(11.0).color(theme::FAINT));
            });
    });
    let close = ctx.input(|i| i.key_pressed(egui::Key::Escape)) || ctx.input(|i| i.pointer.any_pressed()) && !resp.response.contains_pointer() && insert.is_none();
    (insert, close)
}

/// L'élément d'aide inséré dans le champ : « (…) » devient « () ».
pub fn insert_token(text: &mut String, token: &str) {
    text.push_str(&token.replace('…', ""));
}

/// Le « avant → après » d'un remplacement, en pastilles : barré en rouge, puis vert.
pub fn replace_preview(ui: &mut Ui, before: &str, after: &str, max_w: f32) {
    let short = |s: &str| -> String {
        let s = s.replace('\n', "⏎").replace('\t', "→");
        if s.chars().count() > 40 { format!("{}…", s.chars().take(40).collect::<String>()) } else { s }
    };
    let font = FontId::monospace(12.5);
    let a = ui.painter().layout_no_wrap(short(before), font.clone(), theme::DANGER);
    let b = ui.painter().layout_no_wrap(if after.is_empty() { t("(rien)").to_string() } else { short(after) }, font, if after.is_empty() { theme::FAINT } else { theme::SUCCESS });
    let w = (a.size().x + b.size().x + 52.0).min(max_w);
    let (r, _) = ui.allocate_exact_size(vec2(w, 24.0), Sense::hover());
    let pt = ui.painter().with_clip_rect(r);
    let ra = Rect::from_min_size(pos2(r.left(), r.center().y - 10.0), vec2(a.size().x + 12.0, 20.0));
    pt.rect_filled(ra, 4.0, widgets::alpha(theme::DANGER, 0.14));
    let ya = ra.center().y;
    pt.galley(pos2(ra.left() + 6.0, ya - a.size().y / 2.0), a.clone(), theme::DANGER);
    pt.hline((ra.left() + 5.0)..=(ra.right() - 5.0), ya, Stroke::new(1.0, widgets::alpha(theme::DANGER, 0.8)));
    pt.text(pos2(ra.right() + 14.0, ya), Align2::CENTER_CENTER, "→", FontId::proportional(13.0), theme::FAINT);
    let rb = Rect::from_min_size(pos2(ra.right() + 28.0, r.center().y - 10.0), vec2(b.size().x + 12.0, 20.0));
    pt.rect_filled(rb, 4.0, widgets::alpha(theme::SUCCESS, 0.14));
    pt.galley(pos2(rb.left() + 6.0, rb.center().y - b.size().y / 2.0), b, theme::SUCCESS);
}

/// Petit bouton carré de la barre : flèche haut/bas (dessinée) ou icône.
pub enum Glyph {
    Up,
    Down,
    Icon(Icon),
}

pub fn tool(ui: &mut Ui, id: Id, glyph: Glyph, tip: &str, enabled: bool) -> bool {
    let (r, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
    let resp = ui.interact(r, id, if enabled { Sense::click() } else { Sense::hover() }).on_hover_text(tip);
    let hv = widgets::ease(ui.ctx(), resp.id, resp.hovered() && enabled);
    if hv > 0.0 {
        ui.painter().rect_filled(r.shrink(2.0), 6.0, theme::RAISE_2.gamma_multiply(hv));
    }
    let color = if enabled { theme::mix(theme::MUTED, theme::TEXT, hv) } else { theme::mix(theme::FAINT, theme::SOLID, 0.4) };
    let c = r.center();
    let s = Stroke::new(1.6, color);
    match glyph {
        Glyph::Up => {
            ui.painter().line_segment([pos2(c.x - 4.5, c.y + 2.5), pos2(c.x, c.y - 2.5)], s);
            ui.painter().line_segment([pos2(c.x, c.y - 2.5), pos2(c.x + 4.5, c.y + 2.5)], s);
        }
        Glyph::Down => {
            ui.painter().line_segment([pos2(c.x - 4.5, c.y - 2.5), pos2(c.x, c.y + 2.5)], s);
            ui.painter().line_segment([pos2(c.x, c.y + 2.5), pos2(c.x + 4.5, c.y - 2.5)], s);
        }
        Glyph::Icon(i) => icons::paint(ui.painter(), i, Rect::from_center_size(c, vec2(14.0, 14.0)), color),
    }
    resp.clicked() && enabled
}

/// Bouton de texte de la barre (« Remplacer », « Tout remplacer ») : discret ou d'accent.
pub fn text_button(ui: &mut Ui, id: Id, text: &str, tip: &str, primary: bool, enabled: bool) -> bool {
    let g = ui.painter().layout_no_wrap(text.to_string(), widgets::medium(12.5), theme::TEXT);
    let (r, _) = ui.allocate_exact_size(vec2(g.size().x + 22.0, 28.0), Sense::hover());
    let resp = ui.interact(r, id, if enabled { Sense::click() } else { Sense::hover() }).on_hover_text(tip);
    let hv = widgets::ease(ui.ctx(), resp.id, resp.hovered() && enabled);
    let (fill, color) = match (primary, enabled) {
        (_, false) => (theme::RAISE, theme::FAINT),
        (true, true) => (theme::mix(theme::ACCENT_FILL, theme::ACCENT, 0.4 * hv), Color32::WHITE),
        (false, true) => (theme::mix(theme::RAISE, theme::RAISE_2, hv), theme::TEXT),
    };
    ui.painter().rect_filled(r, 6.0, fill);
    if !primary {
        ui.painter().rect_stroke(r, 6.0, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
    }
    ui.painter().galley_with_override_text_color(pos2(r.center().x - g.size().x / 2.0, r.center().y - g.size().y / 2.0), g, color);
    resp.clicked() && enabled
}


/// Le texte d'un champ tout sélectionné (un texte pré-rempli, que la frappe remplace).
pub fn select_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(text.chars().count()))));
    state.store(ctx, id);
}
