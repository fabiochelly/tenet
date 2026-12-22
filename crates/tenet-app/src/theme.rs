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
/// Texte de troisième rang : encore lisible (4,5:1 au moins sur BG, FIELD, SOLID et l'éditeur).
pub const FAINT: Color32 = rgb(0x7f828c);
/// Décor sans texte : chevrons, séparateurs, icônes au repos (3:1 sur les mêmes fonds).
pub const DECOR: Color32 = rgb(0x656871);
pub const ACCENT: Color32 = rgb(0x7480ee);
pub const ACCENT_TEXT: Color32 = rgb(0xa3abff);
pub const ACCENT_FILL: Color32 = rgb(0x5e6ad2);
pub const ORANGE: Color32 = rgb(0xf0a45a);
pub const SUCCESS: Color32 = rgb(0x4cc38a);
pub const DANGER: Color32 = rgb(0xf06a6f);
pub const WARNING: Color32 = rgb(0xe49435);
pub const RADIUS: u8 = 7;
pub const RADIUS_SM: u8 = 5;

// ---- Éditeur
pub const EDITOR_BG: Color32 = rgb(0x14161d);
/// Ligne du curseur : plus sombre que le fond.
pub const CURRENT_LINE: Color32 = rgb(0x07080a);
pub const GUIDE: Color32 = rgb(0x1f222a);
pub const GUIDE_ACTIVE: Color32 = rgb(0x4a5175);
/// Ce que le curseur allume : coins et soulignés des occurrences du nom.
pub const GOLD: Color32 = rgb(0xe0af68);
/// Le curseur de texte : un jaune franc, plus clair que le doré des occurrences.
pub const CARET: Color32 = rgb(0xf7d046);
/// Couple d'accolades, de parenthèses ou de guillemets sous le curseur.
pub const PAIR_FILL: Color32 = rgb(0x262b45);
pub const PAIR_STROKE: Color32 = rgb(0x5a63a8);
pub const SEPARATOR: Color32 = rgb(0x282b34);
/// Défilement collant : le fond des lignes figées (un rien plus clair que l'éditeur), au
/// survol, et le filet sous elles.
pub const STICKY_BG: Color32 = rgb(0x1a1c24);
pub const STICKY_HOVER: Color32 = rgb(0x22252f);
pub const STICKY_RULE: Color32 = rgb(0x262933);
/// Méthode du curseur (réglage « method_background ») : « glass », une carte vitrée au-dessus
/// du code ; « raised », une carte pleine un rien plus claire ; « dark », « tint », « none ».
/// Fond de l'éditeur 14161d (entre Graphite et le Tokyo Night du module base de données), ligne du curseur 07080a.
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
pub const INLAY_TEXT: Color32 = rgb(0x7a81aa);
pub const INLAY_BG: Color32 = Color32::from_rgba_premultiplied(18, 20, 32, 120);
/// Occurrences du nom sous le curseur : lecture (bleu), écriture (ambre).
pub const USAGE_READ: Color32 = Color32::from_rgba_premultiplied(26, 34, 58, 58);
pub const USAGE_WRITE: Color32 = Color32::from_rgba_premultiplied(48, 36, 18, 58);
/// Trait des requêtes SQL sur plusieurs lignes : du violet des mots-clés au cyan.
pub const SQL_SPINE_TOP: Color32 = rgb(0xbb9af7);
pub const SQL_SPINE_BOTTOM: Color32 = rgb(0x7dcfff);
/// Opacité du texte proposé par l'IA (en couleurs, atténué).
pub const GHOST: f32 = 0.45;

/// Marques git de la gouttière et couleurs de l'explorateur.
pub const GIT_ADDED: Color32 = rgb(0x4f9e6c);
pub const GIT_MODIFIED: Color32 = rgb(0x5583c9);
pub const GIT_DELETED: Color32 = rgb(0x8b909c);
pub const GIT_UNTRACKED: Color32 = rgb(0xd0835a);

pub const LINE_NUMBER: Color32 = rgb(0x656871);
pub const LINE_NUMBER_ACTIVE: Color32 = MUTED;
pub const CODE_TEXT: Color32 = rgb(0xc0caf5);

pub fn selection() -> Color32 {
    mix(BG, ACCENT, 0.32)
}

/// Les apparences de la sélection de texte de l'éditeur (réglage « selection_style »).
pub const SELECTION_STYLES: [&str; 7] = ["classic", "soft", "outline", "glow", "violet", "cyan", "graphite"];

/// L'apparence de sélection en cours (indice dans `SELECTION_STYLES`) : l'éditeur la pose à
/// chaque image, le tableur la lit pour peindre ses cellules choisies de la même couleur.
static SELECTION_STYLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);

/// Pose l'apparence de sélection en cours (un nom inconnu : la classique).
pub fn set_selection_style(name: &str) {
    let i = SELECTION_STYLES.iter().position(|s| *s == name).unwrap_or(0);
    SELECTION_STYLE.store(i as u8, std::sync::atomic::Ordering::Relaxed);
}

/// L'indice de l'apparence de sélection en cours.
pub fn selection_style() -> usize {
    SELECTION_STYLE.load(std::sync::atomic::Ordering::Relaxed) as usize
}

/// La sélection de l'éditeur pour l'apparence `name` : (fond opaque sur `EDITOR_BG`, contour,
/// halo). La classique n'a pas de contour (transparent).
pub fn selection_colors(name: &str) -> (Color32, Color32, bool) {
    let tint = |c: Color32, fill: f32, stroke: f32, glow: bool| (mix(EDITOR_BG, c, fill), c.gamma_multiply(stroke), glow);
    match name {
        "soft" => tint(rgb(0x7aa2f7), 0.20, 0.0, false),
        "outline" => tint(rgb(0x7aa2f7), 0.17, 0.65, false),
        "glow" => tint(rgb(0x7aa2f7), 0.19, 0.80, true),
        "violet" => tint(rgb(0xbb9af7), 0.18, 0.60, false),
        "cyan" => tint(rgb(0x7dcfff), 0.14, 0.55, false),
        "graphite" => tint(rgb(0xc0caf5), 0.11, 0.35, false),
        _ => (selection(), Color32::TRANSPARENT, false),
    }
}

/// Le contour de la sélection de l'éditeur, opaque (posé sur `EDITOR_BG`) ; sans contour (la
/// classique, « soft ») : une version plus vive de son fond.
pub fn selection_stroke(name: &str) -> Color32 {
    let (fill, stroke, _) = selection_colors(name);
    if stroke.a() < 40 {
        return mix(fill, ACCENT, 0.6);
    }
    let a = stroke.a() as f32 / 255.0;
    let opaque = Color32::from_rgb((stroke.r() as f32 / a).min(255.0) as u8, (stroke.g() as f32 / a).min(255.0) as u8, (stroke.b() as f32 / a).min(255.0) as u8);
    mix(EDITOR_BG, opaque, a)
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
/// Une palette de coloration du code : une couleur par rôle.
pub struct Palette {
    pub name: &'static str,
    pub text: u32,
    pub comment: u32,
    pub keyword: u32,
    /// Mots-clés en italique (`public`, `function`, `return`…).
    pub keyword_italic: bool,
    pub string: u32,
    pub escape: u32,
    pub number: u32,
    pub php_var: u32,
    pub this: u32,
    pub param: u32,
    pub property: u32,
    pub function: u32,
    pub builtin: u32,
    pub ty: u32,
    /// Types natifs et conversions : `string`, `int`, `(int)`…
    pub ty_builtin: u32,
    /// Conversions : `(int)`, `(string)`.
    pub cast: u32,
    pub operator: u32,
    pub punct: u32,
    pub bracket: u32,
    pub tag: u32,
    pub php_tag: u32,
    /// HTML : noms d'attributs (en italique), leurs valeurs, chevrons `<` `>` `=`.
    pub html_attr: u32,
    pub html_value: u32,
    pub html_punct: u32,
    /// Rainbow brackets : une couleur par niveau d'imbrication, en cycle. Or, violet, gris clair
    /// et vert d'eau, accordés au thème, pour que deux niveaux voisins se distinguent au premier
    /// coup d'œil ; pas de bleu, déjà pris par les chaînes ou les fonctions.
    pub rainbow: [u32; 4],
}

pub const PALETTES: &[Palette] = &[
    // Graphite, comme l'interface (crmchelly/assets/themes/graphite.css) : gris neutres, un indigo
    // pour la structure ; rose, jaune doux et bleu ciel (chaînes) posés avec parcimonie.
    Palette { name: "graphite", text: 0xd8d9de, comment: 0x62656e, keyword: 0x8f98f2, keyword_italic: true, string: 0x74a2fa, escape: 0xe8d07e, number: 0xe8d07e, php_var: 0xededf0, this: 0xe8d07e, param: 0xdcc890, property: 0xb6bcf6, function: 0xa3abff, builtin: 0xf27ab8, ty: 0xf5a65f, ty_builtin: 0x7fc4c8, cast: 0xc08af5, operator: 0x9b9da6, punct: 0x5a5d66, bracket: 0x9b9da6, tag: 0x74a2fa, php_tag: 0x62656e, html_attr: 0xe8d07e, html_value: 0xa5d6ff, html_punct: 0xc9d1d9, rainbow: [0xe8d07e, 0xc08af5, 0xc8cad2, 0x7fc4c8] },
    // Tokyo Night, la palette d'origine.
    Palette { name: "tokyo", text: 0xc0caf5, comment: 0x565f89, keyword: 0xbb9af7, keyword_italic: false, string: 0x9ece6a, escape: 0x89ddff, number: 0xff9e64, php_var: 0x7dcfff, this: 0xff9e64, param: 0xe0af68, property: 0x73daca, function: 0x7aa2f7, builtin: 0x2ac3de, ty: 0x2ac3de, ty_builtin: 0x2ac3de, cast: 0x2ac3de, operator: 0x89ddff, punct: 0x5d6a92, bracket: 0x9abdf5, tag: 0x7aa2f7, php_tag: 0x9aa5ce, html_attr: 0xbb9af7, html_value: 0x9ece6a, html_punct: 0x9abdf5, rainbow: [0xe0af68, 0xbb9af7, 0xa9b1d6, 0x73daca] },
    // Darcula modernisé : les repères d'IntelliJ (mots-clés orange, chaînes vertes, variables violettes), plus lumineux.
    Palette { name: "darcula", text: 0xbcc6d3, comment: 0x7a7e85, keyword: 0xe08b4f, keyword_italic: false, string: 0x7fb069, escape: 0xd19a66, number: 0x6aa8e0, php_var: 0xb18ad6, this: 0xe08b4f, param: 0xc9b8e8, property: 0xb18ad6, function: 0xf0c674, builtin: 0x56b6c2, ty: 0x6fb3d2, ty_builtin: 0x6fb3d2, cast: 0x6fb3d2, operator: 0xbcc6d3, punct: 0x7f8794, bracket: 0xa9b4c2, tag: 0xe8bf6a, php_tag: 0xe08b4f, html_attr: 0xe08b4f, html_value: 0x7fb069, html_punct: 0xa9b4c2, rainbow: [0xf0c674, 0xb18ad6, 0xc4c9d1, 0x7fb069] },
    // Catppuccin Mocha : pastels doux, très lisibles.
    Palette { name: "catppuccin", text: 0xcdd6f4, comment: 0x6c7086, keyword: 0xcba6f7, keyword_italic: false, string: 0xa6e3a1, escape: 0xf5c2e7, number: 0xfab387, php_var: 0xb4befe, this: 0xf38ba8, param: 0xeba0ac, property: 0x94e2d5, function: 0x89b4fa, builtin: 0x89dceb, ty: 0xf9e2af, ty_builtin: 0xf9e2af, cast: 0xf9e2af, operator: 0x89dceb, punct: 0x7f849c, bracket: 0x9399b2, tag: 0x89b4fa, php_tag: 0xa6adc8, html_attr: 0xcba6f7, html_value: 0xa6e3a1, html_punct: 0x9399b2, rainbow: [0xf9e2af, 0xcba6f7, 0xbac2de, 0x94e2d5] },
    // Rosé Pine Moon : feutré, rose et or.
    Palette { name: "rosepine", text: 0xe0def4, comment: 0x6e6a86, keyword: 0x3e8fb0, keyword_italic: false, string: 0xf6c177, escape: 0xea9a97, number: 0xea9a97, php_var: 0xc4a7e7, this: 0xeb6f92, param: 0xc4a7e7, property: 0x9ccfd8, function: 0xea9a97, builtin: 0x9ccfd8, ty: 0x9ccfd8, ty_builtin: 0x9ccfd8, cast: 0x9ccfd8, operator: 0x908caa, punct: 0x6e6a86, bracket: 0x908caa, tag: 0x3e8fb0, php_tag: 0x908caa, html_attr: 0x3e8fb0, html_value: 0xf6c177, html_punct: 0x908caa, rainbow: [0xf6c177, 0xc4a7e7, 0xc6c3dc, 0xea9a97] },
    // Kanagawa : l'estampe japonaise, tons chauds et sourds.
    Palette { name: "kanagawa", text: 0xdcd7ba, comment: 0x727169, keyword: 0x957fb8, keyword_italic: false, string: 0x98bb6c, escape: 0xe6c384, number: 0xd27e99, php_var: 0xe6c384, this: 0xffa066, param: 0xb8b4d0, property: 0xe6c384, function: 0x7e9cd8, builtin: 0x7fb4ca, ty: 0x7aa89f, ty_builtin: 0x7aa89f, cast: 0x7aa89f, operator: 0xc0a36e, punct: 0x9cabca, bracket: 0x9cabca, tag: 0x7e9cd8, php_tag: 0x957fb8, html_attr: 0x957fb8, html_value: 0x98bb6c, html_punct: 0x9cabca, rainbow: [0xe6c384, 0x957fb8, 0xc8c093, 0x7aa89f] },
    // Néon : synthwave maîtrisé, rose, menthe et cyan.
    Palette { name: "neon", text: 0xe2e4ff, comment: 0x7a7fb3, keyword: 0xff7edb, keyword_italic: false, string: 0x72f1b8, escape: 0xfede5d, number: 0xf97e72, php_var: 0x36f9f6, this: 0xfe4450, param: 0xfede5d, property: 0x72f1b8, function: 0x36c5f9, builtin: 0xfede5d, ty: 0xfede5d, ty_builtin: 0xfede5d, cast: 0xfede5d, operator: 0xff7edb, punct: 0x6d72a8, bracket: 0xb6b1f2, tag: 0x72f1b8, php_tag: 0xff7edb, html_attr: 0xff7edb, html_value: 0x72f1b8, html_punct: 0xb6b1f2, rainbow: [0xfede5d, 0xff7edb, 0xc6c8e8, 0x72f1b8] },
    // VS Code (Dark Modern), sur le fond très foncé de Tenet.
    Palette { name: "vscode", text: 0xd4d4d4, comment: 0x6a9955, keyword: 0x569cd6, keyword_italic: false, string: 0xce9178, escape: 0xd7ba7d, number: 0xb5cea8, php_var: 0x9cdcfe, this: 0x569cd6, param: 0x9cdcfe, property: 0x9cdcfe, function: 0xdcdcaa, builtin: 0xdcdcaa, ty: 0x4ec9b0, ty_builtin: 0x4ec9b0, cast: 0x4ec9b0, operator: 0xd4d4d4, punct: 0x808080, bracket: 0xffd700, tag: 0x569cd6, php_tag: 0x569cd6, html_attr: 0x569cd6, html_value: 0xce9178, html_punct: 0xffd700, rainbow: [0xffd700, 0xda70d6, 0xc8c8c8, 0x4ec9b0] },
    // One Dark Pro (Atom, puis VS Code) : violet, vert, rouge corail, bleu et or.
    Palette { name: "onedark", text: 0xabb2bf, comment: 0x7f848e, keyword: 0xc678dd, keyword_italic: false, string: 0x98c379, escape: 0x56b6c2, number: 0xd19a66, php_var: 0xe06c75, this: 0xe5c07b, param: 0xd19a66, property: 0xe06c75, function: 0x61afef, builtin: 0x56b6c2, ty: 0xe5c07b, ty_builtin: 0xe5c07b, cast: 0xe5c07b, operator: 0x56b6c2, punct: 0x7d8590, bracket: 0xabb2bf, tag: 0xe06c75, php_tag: 0xbe5046, html_attr: 0xc678dd, html_value: 0x98c379, html_punct: 0xabb2bf, rainbow: [0xe5c07b, 0xc678dd, 0xc8ccd4, 0x56b6c2] },
    // Dracula : rose, vert néon, jaune paille et violet, le classique des thèmes sombres.
    Palette { name: "dracula", text: 0xf8f8f2, comment: 0x6272a4, keyword: 0xff79c6, keyword_italic: false, string: 0xf1fa8c, escape: 0xff79c6, number: 0xbd93f9, php_var: 0xf8f8f2, this: 0xbd93f9, param: 0xffb86c, property: 0xf8f8f2, function: 0x50fa7b, builtin: 0x8be9fd, ty: 0x8be9fd, ty_builtin: 0x8be9fd, cast: 0x8be9fd, operator: 0xff79c6, punct: 0x9ea8c7, bracket: 0xf8f8f2, tag: 0xff79c6, php_tag: 0xff79c6, html_attr: 0xff79c6, html_value: 0xf1fa8c, html_punct: 0xf8f8f2, rainbow: [0xf1fa8c, 0xff79c6, 0xd0d4e4, 0x50fa7b] },
    // Alabaster : presque monochrome, seuls chaînes, constantes, définitions et commentaires colorés.
    Palette { name: "alabaster", text: 0xcecece, comment: 0xdfdf8e, keyword: 0xcecece, keyword_italic: false, string: 0x95cb82, escape: 0x95cb82, number: 0xcc8bc9, php_var: 0xcecece, this: 0xcecece, param: 0xcecece, property: 0xcecece, function: 0x71ade7, builtin: 0xcecece, ty: 0xcecece, ty_builtin: 0xcecece, cast: 0xcecece, operator: 0xcecece, punct: 0x708b8d, bracket: 0x9aa6a8, tag: 0x71ade7, php_tag: 0x708b8d, html_attr: 0xcecece, html_value: 0x95cb82, html_punct: 0x9aa6a8, rainbow: [0xe0c97f, 0xcc8bc9, 0xbfbfbf, 0x95cb82] },
];

static PALETTE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Choisit la palette (nom inconnu : la première).
pub fn set_palette(name: &str) {
    let i = PALETTES.iter().position(|p| p.name == name).unwrap_or(0);
    PALETTE.store(i, std::sync::atomic::Ordering::Relaxed);
}

pub fn palette() -> &'static Palette {
    &PALETTES[PALETTE.load(std::sync::atomic::Ordering::Relaxed)]
}

/// La couleur du texte ordinaire du code.
pub fn code_text() -> Color32 {
    rgb(palette().text)
}

pub fn syntax(hl: Highlight) -> (Color32, bool) {
    let p = palette();
    let c = |v: u32| rgb(v);
    match hl {
        Highlight::Comment => (c(p.comment), true),
        Highlight::Keyword => (c(p.keyword), p.keyword_italic),
        Highlight::Modifier => (c(p.keyword), true),
        Highlight::String => (c(p.string), false),
        Highlight::Escape => (c(p.escape), false),
        Highlight::Number | Highlight::Constant | Highlight::ConstantBuiltin => (c(p.number), false),
        Highlight::Variable => (c(p.text), false),
        // Variables PHP, en entier, `$` compris.
        Highlight::PhpVariable => (c(p.php_var), false),
        // self::, static::, $this, self (Python) : en italique.
        Highlight::VariableBuiltin => (c(p.this), true),
        Highlight::Parameter => (c(p.param), true),
        Highlight::Property => (c(p.property), false),
        Highlight::Function | Highlight::Method => (c(p.function), false),
        Highlight::FunctionBuiltin => (c(p.builtin), false),
        Highlight::Decorator => (c(p.param), false),
        Highlight::Type | Highlight::Namespace => (c(p.ty), false),
        Highlight::TypeBuiltin => (c(p.ty_builtin), true),
        Highlight::TypeCast => (c(p.cast), true),
        Highlight::Operator => (c(p.operator), false),
        // « ; » et « , » : présents partout, ils s'effacent pour laisser le code ressortir.
        Highlight::Punctuation => (c(p.punct), false),
        Highlight::Bracket => (c(p.bracket), false),
        Highlight::Bracket1 => (c(p.rainbow[0]), false),
        Highlight::Bracket2 => (c(p.rainbow[1]), false),
        Highlight::Bracket3 => (c(p.rainbow[2]), false),
        Highlight::Bracket4 => (c(p.rainbow[3]), false),
        Highlight::Tag => (c(p.tag), false),
        Highlight::Attribute => (c(p.keyword), true),
        Highlight::HtmlAttribute => (c(p.html_attr), false),
        Highlight::HtmlValue => (c(p.html_value), false),
        Highlight::HtmlDelimiter => (c(p.html_punct), false),
        Highlight::PhpTag => (c(p.php_tag), false),
        // Requête SQL dans une chaîne : lue comme du code, pas comme une chaîne.
        // Mots-clés SQL droits, même dans un thème aux mots-clés en italique (Graphite).
        Highlight::SqlKeyword => (c(p.keyword), false),
        Highlight::SqlString => (c(p.text), false),
        Highlight::SqlFunction => (c(p.function), false),
        Highlight::SqlType => (c(p.ty), false),
        Highlight::SqlLiteral => (c(p.string), false),
        Highlight::SqlNumber => (c(p.number), false),
        Highlight::SqlQuoted => (c(p.property), false),
        Highlight::SqlParam => (c(p.param), true),
        Highlight::SqlComment => (c(p.comment), true),
        Highlight::SqlPunct => (c(p.operator), false),
    }
}

/// Taille de référence du texte de l'interface : `ui_font_size` à 14 laisse l'interface telle
/// qu'elle est dessinée ; au-delà ou en deçà, toute l'interface (texte, icônes, marges) est mise
/// à l'échelle.
pub const UI_BASE: f32 = 14.0;
static UI_ZOOM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3f80_0000);

/// L'échelle de l'interface (ui_font_size / 14).
pub fn ui_zoom() -> f32 {
    f32::from_bits(UI_ZOOM.load(std::sync::atomic::Ordering::Relaxed))
}

/// Une taille de code (code_font_size, en points) ramenée à l'échelle de l'interface : le code
/// garde sa taille quelle que soit celle de l'interface.
pub fn code_size(size: f32) -> f32 {
    size / ui_zoom()
}

/// Écran HiDPI : pas de hinting (il déforme les lettres, et chaque glyphe neuf coûte 7 fois
/// plus à dessiner) ; à l'échelle 1 (écran externe ordinaire d'un Mac), sans lui le texte est
/// flou.
pub fn hinting_at(pixels_per_point: f32) -> bool {
    pixels_per_point < 1.5
}

pub fn apply_style(ctx: &egui::Context, ui_size: f32, code_size: f32) {
    let zoom = if ui_size.is_finite() { (ui_size / UI_BASE).clamp(0.6, 2.5) } else { 1.0 };
    UI_ZOOM.store(zoom.to_bits(), std::sync::atomic::Ordering::Relaxed);
    if (ctx.zoom_factor() - zoom).abs() > f32::EPSILON {
        ctx.set_zoom_factor(zoom);
    }
    // Ctrl-+ et Ctrl-moins agrandissent le code (commandes de Tenet), pas toute l'interface.
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    let code_size = code_size / zoom;
    let _ = &PALETTES;
    ctx.set_theme(egui::Theme::Dark);
    let hinting = hinting_at(ctx.pixels_per_point());
    ctx.all_styles_mut(|style| {
        let mut visuals = egui::Visuals::dark();
        visuals.text_options.font_hinting = hinting;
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
        for (text_style, size) in [(TextStyle::Small, UI_BASE - 2.0), (TextStyle::Body, UI_BASE), (TextStyle::Button, UI_BASE), (TextStyle::Heading, UI_BASE + 4.0), (TextStyle::Monospace, code_size)]
        {
            if let Some(font) = style.text_styles.get_mut(&text_style) {
                font.size = size;
            }
        }
    });
}

#[cfg(test)]
mod contrast {
    use super::*;

    fn ratio(a: Color32, b: Color32) -> f32 {
        let lum = |c: Color32| {
            let l = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * l(c.r()) + 0.7152 * l(c.g()) + 0.0722 * l(c.b())
        };
        let (a, b) = (lum(a), lum(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// WCAG AA : 4,5:1 pour le texte, 3:1 pour les numéros de ligne et le décor.
    #[test]
    fn text_is_readable_on_every_ground() {
        for bg in [BG, FIELD, SOLID, EDITOR_BG] {
            for fg in [TEXT, MUTED, FAINT, ACCENT_TEXT, INLAY_TEXT] {
                assert!(ratio(fg, bg) >= 4.5, "{fg:?} sur {bg:?} : {:.2}", ratio(fg, bg));
            }
            assert!(ratio(DECOR, bg) >= 3.0, "décor sur {bg:?} : {:.2}", ratio(DECOR, bg));
        }
        assert!(ratio(LINE_NUMBER, EDITOR_BG) >= 3.0);
        assert!(ratio(MUTED, RAISE_2) >= 4.5);
        assert!(ratio(Color32::WHITE, ACCENT_FILL) >= 4.5);
    }
}
