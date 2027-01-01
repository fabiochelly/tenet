//! Graphite, as the rest of Tenet: the interface colours, egui's style, and the SQL colours
//! (Tokyo Night, as the code editor's).

use egui::epaint::FontColorTransferFunction;
use egui::{Color32, CornerRadius, Stroke, TextStyle};

use tenet_db::sql::lexer::Kind;

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// Graphite : les valeurs de `tenet-app/src/theme.rs`, à garder égales (ce module ne dépend pas
// de l'application).
pub const BG: Color32 = rgb(0x14161d);
pub const PANEL: Color32 = rgb(0x131419);
pub const RAISED: Color32 = rgb(0x181a21);
pub const INPUT: Color32 = rgb(0x111217);
pub const HOVER: Color32 = rgb(0x292c36);
pub const BORDER: Color32 = rgb(0x272a33);
pub const BORDER_STRONG: Color32 = rgb(0x383c48);
pub const TEXT: Color32 = rgb(0xededf0);
pub const TEXT_DIM: Color32 = rgb(0x9b9da6);
pub const FAINT: Color32 = rgb(0x7f828c);
pub const ACCENT: Color32 = rgb(0x7480ee);
pub const ACCENT_TEXT: Color32 = rgb(0xa3abff);
/// Fond du bouton principal, sous un texte blanc.
pub const ACCENT_FILL: Color32 = rgb(0x5e6ad2);
pub const GREEN: Color32 = rgb(0x4cc38a);
pub const ORANGE: Color32 = rgb(0xf0a45a);
/// What tells a production connection; red is kept for errors and warnings.
pub const PROD: Color32 = GREEN;
pub const ERROR: Color32 = rgb(0xf06a6f);
pub const SELECTION: Color32 = rgb(0x31355c);
pub const CURRENT_LINE: Color32 = rgb(0x07080a);
// Teintes des types de données et des étiquettes.
pub const CYAN: Color32 = rgb(0x7dcfff);
pub const MYSQL: Color32 = rgb(0x5fa8dc);
pub const TEAL: Color32 = rgb(0x2ac3de);
pub const PURPLE: Color32 = rgb(0xbb9af7);
pub const YELLOW: Color32 = rgb(0xe0af68);
pub const PINK: Color32 = rgb(0xff007c);

// Le code SQL garde Tokyo Night, comme le code de l'éditeur.
const CODE_TEXT: Color32 = rgb(0xc0caf5);
const CODE_FUNCTION: Color32 = rgb(0x7aa2f7);
const CODE_STRING: Color32 = rgb(0x9ece6a);
const CODE_NUMBER: Color32 = rgb(0xff9e64);
const CODE_OPERATOR: Color32 = rgb(0x89ddff);
const CODE_PUNCT: Color32 = rgb(0x8089b3);
const CODE_COMMENT: Color32 = rgb(0x565f89);

pub fn mix(base: Color32, over: Color32, amount: f32) -> Color32 {
    let lerp = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color32::from_rgba_premultiplied(lerp(base.r(), over.r()), lerp(base.g(), over.g()), lerp(base.b(), over.b()), lerp(base.a(), over.a()))
}

/// The colours of the connections: twelve hues, light then deep. No red nor orange, which read as
/// errors, nor the green of `PROD`. The order is part of what makes a connection keep its colour.
const CONNECTIONS: [Color32; 24] = [
    rgb(0xe8c365), rgb(0xb78f0f), rgb(0xd1cc6b), rgb(0xa19a04), rgb(0xb7d57b), rgb(0x82a429),
    rgb(0x58e1d1), rgb(0x01ac9f), rgb(0x51dded), rgb(0x04a9b7), rgb(0x73d6fd), rgb(0x10a4d0),
    rgb(0x99cdfe), rgb(0x369beb), rgb(0xafc6ff), rgb(0x6d8ff1), rgb(0xc4bffe), rgb(0x9284eb),
    rgb(0xdcb4fd), rgb(0xb079db), rgb(0xf3abed), rgb(0xc770c1), rgb(0xffa9d2), rgb(0xd76aa2),
];

/// The colour of a connection (or a group), drawn from what never changes in it: the same at
/// every start and on every machine (FNV-1a, not std's hasher, which promises no such thing).
pub fn stable(key: &str) -> Color32 {
    let mut h = key.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
    // Mixed once more: the last bytes alone would decide of the remainder.
    h = (h ^ (h >> 16)).wrapping_mul(0x85eb_ca6b);
    CONNECTIONS[((h ^ (h >> 13)) % CONNECTIONS.len() as u32) as usize]
}

/// The colour and slant of a SQL token.
pub fn syntax(kind: Kind) -> (Color32, bool) {
    match kind {
        Kind::Keyword => (PURPLE, false),
        Kind::Type => (TEAL, false),
        Kind::Function => (CODE_FUNCTION, false),
        Kind::String => (CODE_STRING, false),
        Kind::Number => (CODE_NUMBER, false),
        Kind::Comment => (CODE_COMMENT, true),
        Kind::QuotedIdent => (CYAN, false),
        Kind::Variable => (YELLOW, false),
        Kind::Placeholder => (CODE_NUMBER, false),
        Kind::Operator => (CODE_OPERATOR, false),
        Kind::Punct => (CODE_PUNCT, false),
        Kind::Ident | Kind::Space => (CODE_TEXT, false),
    }
}

pub fn apply_style(ctx: &egui::Context, font_size: f32) {
    ctx.set_theme(egui::Theme::Dark);
    let radius = 10;
    ctx.all_styles_mut(|style| {
        let mut visuals = egui::Visuals::dark();
        visuals.text_options.font_hinting = false;
        visuals.text_options.subpixel_binning = true;
        visuals.text_options.color_transfer_function = FontColorTransferFunction::Gamma(1.0 / 2.2);
        visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
        visuals.panel_fill = PANEL;
        visuals.window_fill = RAISED;
        visuals.window_stroke = Stroke::new(1.0, BORDER);
        visuals.window_corner_radius = CornerRadius::same(radius);
        visuals.menu_corner_radius = CornerRadius::same(radius - 1);
        visuals.window_shadow = egui::Shadow { offset: [0, 18], blur: 50, spread: 0, color: Color32::from_black_alpha(100) };
        visuals.popup_shadow = egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(100) };
        visuals.extreme_bg_color = INPUT;
        visuals.faint_bg_color = mix(BG, RAISED, 0.55);
        visuals.text_edit_bg_color = Some(INPUT);
        visuals.weak_text_color = Some(TEXT_DIM);
        visuals.selection.bg_fill = SELECTION;
        visuals.selection.stroke = Stroke::new(1.0, ACCENT);
        visuals.text_cursor.stroke = Stroke::new(2.0, ACCENT);
        visuals.error_fg_color = ERROR;
        visuals.warn_fg_color = YELLOW;
        visuals.hyperlink_color = ACCENT;
        let widgets = &mut visuals.widgets;
        widgets.noninteractive.bg_fill = RAISED;
        widgets.noninteractive.weak_bg_fill = RAISED;
        widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        for state in [&mut widgets.inactive, &mut widgets.hovered, &mut widgets.active, &mut widgets.open] {
            state.corner_radius = CornerRadius::same(6);
            state.expansion = 0.0;
            state.bg_fill = HOVER;
            state.weak_bg_fill = HOVER;
            state.bg_stroke = Stroke::new(1.0, BORDER);
            state.fg_stroke = Stroke::new(1.0, TEXT);
        }
        widgets.inactive.weak_bg_fill = RAISED;
        widgets.hovered.bg_stroke = Stroke::new(1.0, mix(BORDER, ACCENT, 0.5));
        widgets.active.fg_stroke = Stroke::new(1.0, ACCENT);
        style.visuals = visuals;
        style.animation_time = 0.08;
        style.interaction.show_tooltips_only_when_still = true;
        let spacing = &mut style.spacing;
        spacing.item_spacing = egui::vec2(8.0, 6.0);
        spacing.button_padding = egui::vec2(12.0, 5.0);
        spacing.interact_size = egui::vec2(24.0, 28.0);
        spacing.menu_margin = egui::Margin::same(6);
        spacing.window_margin = egui::Margin::same(20);
        spacing.icon_width = 16.0;
        spacing.icon_spacing = 8.0;
        spacing.scroll.bar_width = 8.0;
        spacing.scroll.floating = true;
        let ui = (font_size - 1.0).max(11.0);
        for (text_style, size) in [
            (TextStyle::Small, ui - 2.0),
            (TextStyle::Body, ui),
            (TextStyle::Button, ui),
            (TextStyle::Heading, ui + 4.0),
            (TextStyle::Monospace, font_size),
        ] {
            if let Some(font) = style.text_styles.get_mut(&text_style) {
                font.size = size;
            }
        }
    });
}

#[cfg(test)]
mod stable_tests {
    use super::*;

    #[test]
    fn a_connection_keeps_its_colour() {
        let index = |k: &str| CONNECTIONS.iter().position(|c| *c == stable(k)).unwrap();
        // Written down: a change here would give every connection another colour.
        assert_eq!([index("root@127.0.0.1:3306"), index("crm@db.example.com:3306"), index("Boutique")], [18, 16, 21]);
        // Spread: a hundred hosts reach nearly all the colours.
        let used: std::collections::HashSet<usize> = (0..100).map(|i| index(&format!("crm@db{i}.example.com:3306"))).collect();
        assert!(used.len() >= 21, "{}", used.len());
    }
}
