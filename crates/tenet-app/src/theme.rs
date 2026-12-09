//! L'habillage Graphite de crmchelly (gris neutres très sombres, un seul accent indigo, angles
//! serrés, aucun halo) et les couleurs de code de Tokyo Night.

use tenet_core::Highlight;
use egui::epaint::FontColorTransferFunction;
use egui::{Color32, CornerRadius, Stroke, TextStyle};

pub const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

// ---- Graphite, mode sombre (crmchelly/assets/themes/graphite.css)
pub const BG: Color32 = rgb(0x111217);
pub const SOLID: Color32 = rgb(0x181a21);
pub const RAISE: Color32 = rgb(0x1f2129);
pub const RAISE_2: Color32 = rgb(0x292c36);
pub const FIELD: Color32 = rgb(0x131419);
pub const BORDER: Color32 = rgb(0x272a33);
pub const BORDER_STRONG: Color32 = rgb(0x383c48);
pub const TEXT: Color32 = rgb(0xededf0);
pub const MUTED: Color32 = rgb(0x9b9da6);
pub const FAINT: Color32 = rgb(0x62656e);
pub const ACCENT: Color32 = rgb(0x7480ee);
pub const ACCENT_TEXT: Color32 = rgb(0xa3abff);
pub const ACCENT_FILL: Color32 = rgb(0x5e6ad2);
pub const ORANGE: Color32 = rgb(0xf0a45a);
pub const SUCCESS: Color32 = rgb(0x4cc38a);
pub const DANGER: Color32 = rgb(0xf06a6f);
pub const WARNING: Color32 = rgb(0xefb44c);
pub const RADIUS: u8 = 7;
pub const RADIUS_SM: u8 = 5;

// ---- Éditeur
pub const EDITOR_BG: Color32 = rgb(0x14161d);
/// Ligne du curseur : plus sombre que le fond.
pub const CURRENT_LINE: Color32 = rgb(0x07080a);
pub const GUIDE: Color32 = rgb(0x1f222a);
pub const GUIDE_ACTIVE: Color32 = rgb(0x4a5175);
/// Couple d'accolades, de parenthèses ou de guillemets sous le curseur.
pub const PAIR_FILL: Color32 = rgb(0x262b45);
pub const PAIR_STROKE: Color32 = rgb(0x5a63a8);
pub const SEPARATOR: Color32 = rgb(0x282b34);
/// Méthode du curseur (réglage « method_background ») : « glass », une carte vitrée au-dessus
/// du code ; « raised », une carte pleine un rien plus claire ; « dark », « tint », « none ».
/// Fond de l'éditeur 14161d (entre Graphite et le Tokyo Night de biodb), ligne du curseur 07080a.
pub fn member_bg(style: &str) -> Option<crate::editor::MemberBg> {
    use crate::editor::MemberBg::{Glass, Solid};
    match style {
        "none" => None,
        "raised" => Some(Solid(rgb(0x181a22))),
        "dark" => Some(Solid(rgb(0x0c0d11))),
        "tint" => Some(Solid(rgb(0x161826))),
        _ => Some(Glass),
    }
}
/// Verre de la méthode du curseur : opacité (sur 255) du voile partout, du reflet au coin haut
/// gauche, et du filet de lumière de l'arête haute.
pub const GLASS_BASE: f32 = 2.5;
pub const GLASS_SHEEN: f32 = 9.0;
pub const GLASS_GLINT: f32 = 40.0;
/// Ligne du curseur dans la carte : assombrie en transparence.
pub const MEMBER_CURRENT_LINE: Color32 = Color32::from_black_alpha(70);
/// Contour du verre (à peine visible) et filet sombre du bas.
pub const MEMBER_RIM: Color32 = Color32::from_rgba_premultiplied(6, 7, 8, 8);
pub const MEMBER_RIM_BOTTOM: Color32 = Color32::from_black_alpha(60);

// ---- marques sémantiques
/// Opacité du code atténué (variables inutilisées, code inatteignable).
pub const FADE: f32 = 0.42;
/// Indications en ligne (noms des paramètres) : texte discret sur une pastille.
pub const INLAY_TEXT: Color32 = rgb(0x6b7299);
pub const INLAY_BG: Color32 = Color32::from_rgba_premultiplied(18, 20, 32, 120);
/// Occurrences du nom sous le curseur : lecture (bleu), écriture (ambre).
pub const USAGE_READ: Color32 = Color32::from_rgba_premultiplied(26, 34, 58, 58);
pub const USAGE_WRITE: Color32 = Color32::from_rgba_premultiplied(48, 36, 18, 58);
/// Trait des requêtes SQL sur plusieurs lignes : du violet des mots-clés au cyan.
pub const SQL_SPINE_TOP: Color32 = rgb(0xbb9af7);
pub const SQL_SPINE_BOTTOM: Color32 = rgb(0x7dcfff);
/// Opacité du texte proposé par l'IA (en couleurs, atténué).
pub const GHOST: f32 = 0.45;
/// Opacité du soulignement des variables réaffectées.
pub const REASSIGNED: f32 = 0.55;

/// Marques git de la gouttière et couleurs de l'explorateur.
pub const GIT_ADDED: Color32 = rgb(0x4f9e6c);
pub const GIT_MODIFIED: Color32 = rgb(0x5583c9);
pub const GIT_DELETED: Color32 = rgb(0x8b909c);
pub const GIT_UNTRACKED: Color32 = rgb(0xd0835a);

pub const LINE_NUMBER: Color32 = rgb(0x40434e);
pub const LINE_NUMBER_ACTIVE: Color32 = MUTED;
pub const CODE_TEXT: Color32 = rgb(0xc0caf5);

pub fn selection() -> Color32 {
    mix(BG, ACCENT, 0.32)
}

/// Le bleu néon de la recherche : fond des occurrences, coins de l'occurrence courante.
pub const NEON: Color32 = Color32::from_rgb(0x1f, 0xc8, 0xff);

pub fn find_match() -> Color32 {
    mix(BG, NEON, 0.24)
}

pub fn mix(base: Color32, over: Color32, amount: f32) -> Color32 {
    let lerp = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
    Color32::from_rgba_premultiplied(lerp(base.r(), over.r()), lerp(base.g(), over.g()), lerp(base.b(), over.b()), lerp(base.a(), over.a()))
}

/// Couleur et italique d'une catégorie de syntaxe : Tokyo Night (VS Code, enkia), vif et
/// contrasté, sans son rouge sur `<?php` et `self::`.
pub fn syntax(hl: Highlight) -> (Color32, bool) {
    match hl {
        Highlight::Comment => (rgb(0x565f89), true),
        Highlight::Keyword => (rgb(0xbb9af7), false),
        Highlight::Modifier => (rgb(0xbb9af7), true),
        Highlight::String => (rgb(0x9ece6a), false),
        Highlight::Escape => (rgb(0x89ddff), false),
        Highlight::Number | Highlight::Constant | Highlight::ConstantBuiltin => (rgb(0xff9e64), false),
        Highlight::Variable => (CODE_TEXT, false),
        // Variables PHP : cyan clair, en entier, `$` compris.
        Highlight::PhpVariable => (rgb(0x7dcfff), false),
        // self::, static::, $this, self (Python) : orange en italique, au lieu du rouge.
        Highlight::VariableBuiltin => (rgb(0xff9e64), true),
        Highlight::Parameter => (rgb(0xe0af68), true),
        Highlight::Property => (rgb(0x73daca), false),
        Highlight::Function | Highlight::Method => (rgb(0x7aa2f7), false),
        Highlight::FunctionBuiltin => (rgb(0x2ac3de), false),
        Highlight::Decorator => (rgb(0xe0af68), false),
        Highlight::Type | Highlight::Namespace => (rgb(0x2ac3de), false),
        Highlight::TypeBuiltin => (rgb(0x2ac3de), true),
        Highlight::Operator => (rgb(0x89ddff), false),
        // « ; » et « , » : présents partout, ils s'effacent pour laisser le code ressortir.
        Highlight::Punctuation => (rgb(0x5d6a92), false),
        Highlight::Bracket => (rgb(0x9abdf5), false),
        Highlight::Tag => (rgb(0x7aa2f7), false),
        Highlight::Attribute => (rgb(0xbb9af7), true),
        // <?php : discret, sans rouge.
        Highlight::PhpTag => (rgb(0x9aa5ce), false),
        // Requête SQL dans une chaîne : lue comme du code, pas comme une chaîne. Les noms
        // (tables, colonnes) en clair, les littéraux en vert.
        Highlight::SqlKeyword => (rgb(0xbb9af7), false),
        Highlight::SqlString => (rgb(0xc0caf5), false),
        Highlight::SqlFunction => (rgb(0x7aa2f7), false),
        Highlight::SqlType => (rgb(0x2ac3de), false),
        Highlight::SqlLiteral => (rgb(0x9ece6a), false),
        Highlight::SqlNumber => (rgb(0xff9e64), false),
        Highlight::SqlQuoted => (rgb(0x73daca), false),
        Highlight::SqlParam => (rgb(0xe0af68), true),
        Highlight::SqlComment => (rgb(0x565f89), true),
        Highlight::SqlPunct => (rgb(0x89ddff), false),
    }
}

pub fn apply_style(ctx: &egui::Context, ui_size: f32, code_size: f32) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        let mut visuals = egui::Visuals::dark();
        // Écran HiDPI : pas de hinting (il déforme les lettres), positionnement au sous-pixel.
        visuals.text_options.font_hinting = false;
        visuals.text_options.subpixel_binning = true;
        visuals.text_options.color_transfer_function = FontColorTransferFunction::Gamma(1.0 / 2.2);
        visuals.panel_fill = FIELD;
        visuals.window_fill = SOLID;
        visuals.window_stroke = Stroke::new(1.0, BORDER_STRONG);
        visuals.window_corner_radius = CornerRadius::same(RADIUS + 3);
        visuals.menu_corner_radius = CornerRadius::same(RADIUS);
        visuals.window_shadow = egui::Shadow { offset: [0, 16], blur: 40, spread: 0, color: Color32::from_black_alpha(190) };
        visuals.popup_shadow = egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: Color32::from_black_alpha(170) };
        visuals.extreme_bg_color = BG;
        visuals.faint_bg_color = SOLID;
        visuals.text_edit_bg_color = Some(BG);
        visuals.weak_text_color = Some(MUTED);
        visuals.override_text_color = Some(TEXT);
        visuals.selection.bg_fill = selection();
        visuals.selection.stroke = Stroke::new(1.0, ACCENT_TEXT);
        visuals.text_cursor.stroke = Stroke::new(2.0, ACCENT);
        // Curseur fixe : un clignotement redessine la fenêtre deux fois par seconde pour rien.
        visuals.text_cursor.blink = false;
        visuals.error_fg_color = DANGER;
        visuals.warn_fg_color = WARNING;
        visuals.hyperlink_color = ACCENT_TEXT;
        let widgets = &mut visuals.widgets;
        widgets.noninteractive.bg_fill = SOLID;
        widgets.noninteractive.weak_bg_fill = SOLID;
        widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
        widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        for state in [&mut widgets.inactive, &mut widgets.hovered, &mut widgets.active, &mut widgets.open] {
            state.corner_radius = CornerRadius::same(RADIUS_SM);
            state.expansion = 0.0;
            state.bg_fill = RAISE;
            state.weak_bg_fill = RAISE;
            state.bg_stroke = Stroke::new(1.0, BORDER);
            state.fg_stroke = Stroke::new(1.0, TEXT);
        }
        widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        widgets.inactive.bg_stroke = Stroke::NONE;
        widgets.hovered.weak_bg_fill = RAISE;
        widgets.hovered.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
        widgets.active.weak_bg_fill = RAISE_2;
        widgets.active.fg_stroke = Stroke::new(1.0, ACCENT_TEXT);
        style.visuals = visuals;
        style.animation_time = 0.06;
        style.interaction.show_tooltips_only_when_still = true;
        let spacing = &mut style.spacing;
        spacing.item_spacing = egui::vec2(8.0, 4.0);
        spacing.button_padding = egui::vec2(10.0, 4.0);
        spacing.interact_size = egui::vec2(22.0, 24.0);
        spacing.menu_margin = egui::Margin::same(6);
        spacing.window_margin = egui::Margin::same(14);
        spacing.scroll.bar_width = 8.0;
        spacing.scroll.floating = true;
        for (text_style, size) in [(TextStyle::Small, ui_size - 2.0), (TextStyle::Body, ui_size), (TextStyle::Button, ui_size), (TextStyle::Heading, ui_size + 4.0), (TextStyle::Monospace, code_size)]
        {
            if let Some(font) = style.text_styles.get_mut(&text_style) {
                font.size = size;
            }
        }
    });
}
