//! Le composant d'édition. Contrairement au TextEdit d'egui (qui recolore et remet en page tout
//! le texte à chaque frappe), il ne colore et ne met en page que les lignes visibles : le coût
//! d'une frappe ne dépend pas de la longueur du fichier.
//!
//! Il dessine aussi : guides d'indentation, séparateurs de méthodes, couples de délimiteurs,
//! régions repliées, diagnostics (soulignés, marge, bulle), et ses propres barres de défilement
//! avec leurs repères (erreurs, occurrences, curseurs, méthodes), le défilement collant (les
//! en-têtes des blocs englobants figés en haut, voir `sticky`) et la minimap (voir `minimap`).

use crate::i18n::tr;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tenet_core::document::{Document, Move};
use tenet_core::history::Kind;
use tenet_core::{Highlight, Selection};
use egui::text::{CCursor, LayoutJob, TextFormat};
use egui::{Color32, CornerRadius, Event, EventFilter, FontFamily, FontId, Galley, Key, Modifiers, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, pos2, vec2};

use crate::fonts::CODE_ITALIC;
use crate::theme;

pub(crate) mod minimap;
pub(crate) mod sticky;

/// Au-delà de cette taille, les marques sémantiques sont calculées sur un autre fil.
const ASYNC_MARKS_BYTES: usize = 32 * 1024;

type MarksSlot = Arc<std::sync::Mutex<Option<tenet_core::locals::LocalMarks>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    /// Avertissement faible (« weak warning » d'IntelliJ) : style, doute, conséquence probable du
    /// code dynamique. Souligné d'un pointillé gris, sans pastille ni marque dans la barre.
    Weak,
    Warning,
    Error,
}

/// La source des déclarations jamais utilisées (voir `Diagnostic::fades`).
pub const UNUSED_SOURCE: &str = "inutilisé";

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub line: usize,
    pub col: usize,
    pub end_line: usize,
    pub end_col: usize,
    pub severity: Severity,
    pub message: String,
    pub source: &'static str,
    /// Les étapes qui expliquent le problème (d'où vient la valeur, par où elle passe, la
    /// déclaration en cause), dans l'ordre où le code les traverse.
    pub related: Vec<Related>,
}

/// Une étape d'un diagnostic, ailleurs dans le fichier ou dans un autre.
#[derive(Clone, Debug, PartialEq)]
pub struct Related {
    /// Le fichier de l'étape ; `None` : celui du diagnostic.
    pub path: Option<std::path::PathBuf>,
    /// Ligne et colonne (caractères), depuis 0 ; `col == end_col` sur la même ligne : la ligne
    /// entière.
    pub line: usize,
    pub col: usize,
    pub end_line: usize,
    pub end_col: usize,
    /// Ce qu'est l'étape, en une phrase courte (noms en `code`).
    pub label: String,
}

impl Related {
    /// Le fichier de l'étape, celui du diagnostic (`file`) par défaut.
    pub fn file<'a>(&'a self, file: &'a std::path::Path) -> &'a std::path::Path {
        self.path.as_deref().unwrap_or(file)
    }

    /// Dans le fichier du diagnostic ?
    pub fn is_in(&self, file: &std::path::Path) -> bool {
        self.path.as_deref().is_none_or(|p| p == file)
    }
}

impl Diagnostic {
    /// Déclaration jamais utilisée (méthode, fonction) : son nom est grisé, comme dans IntelliJ,
    /// au lieu d'être souligné.
    pub fn fades(&self) -> bool {
        self.source == UNUSED_SOURCE
    }

    /// Erreur de syntaxe : le fichier ne peut pas être chargé du tout.
    /// Le fichier ne se charge pas du tout : syntaxe, ou erreur fatale de PHP dès l'inclusion
    /// (redéfinition incompatible, méthode abstraite non écrite, membre en double…). Une erreur
    /// qui ne survient qu'à l'appel d'une fonction ne casse que la fonction.
    pub fn breaks_loading(&self) -> bool {
        self.breaks_syntax()
            || (self.severity == Severity::Error && crate::suppress::code_of(self).is_some_and(|c| crate::diagfilter::load_fatal(&c.to_ascii_lowercase(), self.message.lines().next().unwrap_or(""))))
    }

    pub fn breaks_syntax(&self) -> bool {
        self.severity == Severity::Error
            // PHPStan ne classe en erreur que la syntaxe ; ruff la signale `invalid-syntax`
            // (sans code dans ses anciennes versions).
            && (self.source == "PHPStan" || ["[]", "[syntax]", "[parse]", "[invalid-syntax]", "[syntax-error]", "[E999]", "[phpstan.parse]"].iter().any(|c| self.message.lines().next().is_some_and(|l| l.ends_with(c))))
    }
}

/// L'état de la validation des requêtes par la base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlState {
    Loading,
    Ready,
    Failed,
}

impl Severity {
    pub fn color(self) -> Color32 {
        match self {
            Severity::Error => theme::DANGER,
            Severity::Warning => theme::WARNING,
            Severity::Info => theme::ACCENT_TEXT,
            Severity::Weak => theme::MUTED,
        }
    }
}

/// Ce que l'application fournit à l'éditeur pour une image.
#[derive(Clone, Copy)]
pub struct ViewOptions<'a> {
    pub separators: bool,
    /// Rainbow brackets : parenthèses, crochets et accolades colorés selon leur profondeur.
    pub rainbow_brackets: bool,
    pub diagnostics: &'a [Diagnostic],
    /// Avertissements faibles et informations au même rang que les autres (niveau « all ») :
    /// pastille dans la gouttière, marque dans la barre de défilement. Sinon, un pointillé
    /// discret sous le code, rien d'autre.
    pub loud_weak: bool,
    pub smooth_scroll: bool,
    pub wheel_lines: f32,
    /// Met en valeur la méthode du curseur, entre ses deux séparateurs : fond (None : aucun)
    /// et liseré gauche.
    pub current_member: bool,
    pub member_bg: Option<MemberBg>,
    pub member_bar: MemberBar,
    /// Documentation au survol de la souris.
    pub hover_docs: bool,
    /// Pavé tactile : multiplicateur des déplacements, et élan au lâcher.
    pub trackpad_speed: f32,
    pub trackpad_inertia: bool,
    /// Pastilles sur les occurrences du nom sous le curseur (lecture / écriture).
    pub usages: bool,
    /// Leur style : « fill » (pastilles), « frame », « underline », « halo », « brackets ».
    pub usage_style: &'a str,
    /// Barre de défilement : « frame », « frame-white », « pill », « line ».
    pub scrollbar_style: &'a str,
    /// Rayon des coins du pouce, en pixels (déjà borné par `scrollbar_radius`).
    pub scrollbar_radius: f32,
    /// Apparence des sélections : « classic », « soft », « outline », « glow », « violet »…
    pub selection_style: &'a str,
    /// Variables inutilisées et code mort atténués.
    pub semantic_marks: bool,
    /// Requêtes SQL sur plusieurs lignes : trait lumineux à gauche et étiquette.
    pub sql_marker: bool,
    /// La base qui valide les requêtes (étiquette des requêtes), et son état.
    pub sql_db: Option<(&'a str, SqlState)>,
    /// Lignes marquées d'un signet (F11).
    pub bookmarks: &'a [usize],
    /// Signets numérotés : (ligne, chiffre).
    pub numbered: &'a [(usize, u8)],
    /// Fichiers .http : lignes des requêtes, marquées ▶ dans la gouttière (clic : `http_run`).
    pub run_lines: &'a [usize],
    /// Classes et méthodes de test : ▶, ✓ ou ✗ dans la gouttière (clic : `test_click`).
    pub tests: &'a [(usize, crate::testrun::TestState)],
    /// keymap.json : lignes changées, marquées ↺ dans la gouttière (clic : `revert_click`).
    pub revert_lines: &'a [usize],
    /// Une fenêtre est ouverte par-dessus : l'éditeur ignore le survol et les clics.
    pub blocked: bool,
    /// Lignes modifiées par rapport à git HEAD : barres et triangles dans la gouttière.
    pub git_changes: &'a [tenet_core::diff::LineChange],
    /// Annotations git blame (une par ligne), affichées dans la gouttière.
    pub blame: Option<&'a [String]>,
    /// Noms des paramètres devant les valeurs littérales : l'application les trouve.
    pub param_names: Option<&'a dyn Fn(&tenet_core::signature::CallArgs) -> Option<Vec<String>>>,
    /// Change quand les noms des paramètres peuvent changer sans que le texte change (index du
    /// projet relu, signatures chargées) : les indications sont recalculées.
    pub hints_epoch: u64,
    /// Compteurs d'usages en fin de ligne des déclarations : références au nom dans le projet.
    /// (ligne, nom) → nombre d'usages.
    pub usage_count: Option<&'a dyn Fn(usize, &str) -> u32>,
    /// Marques d'héritage de la gouttière (méthodes redéfinies, classes héritées).
    pub inherit: &'a [GutterMark],
    /// Débogueur : le fichier accepte des points d'arrêt (clic sur les numéros de ligne).
    pub debuggable: bool,
    /// Points d'arrêt du fichier : (ligne, apparence).
    pub breakpoints: &'a [(usize, BreakMark)],
    /// La ligne où l'exécution est arrêtée (surlignée, flèche dans la gouttière).
    pub exec_line: Option<usize>,
    /// Pendant une pause : les valeurs des variables, en fin de ligne (comme IntelliJ).
    pub inline_values: &'a [(usize, String)],
    /// Une session de débogage vit : le menu du clic droit propose ses commandes.
    pub debugging: bool,
    /// Pendant une pause : le survol demande la valeur sous la souris (même sans la
    /// documentation au survol).
    pub debug_hover: bool,
    /// La carte de la valeur au survol (dessinée par l'application) : la souris peut y aller
    /// sans fermer le survol, et la documentation se place sous elle.
    pub debug_card: Rect,
    /// Défilement collant : nombre maximal de lignes d'en-tête figées en haut (0 : aucune).
    pub sticky_lines: usize,
    /// Minimap : largeur (points) et apparence ; None : pas de minimap.
    pub minimap: Option<(f32, minimap::Render)>,
}

/// L'apparence d'un point d'arrêt dans la gouttière.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakMark {
    Normal,
    /// Avec une condition ou un message (point de trace).
    Conditional,
    Disabled,
    /// Refusé par l'adaptateur (ligne vide, fichier non chargé…).
    Rejected,
}

/// Rouge des points d'arrêt (celui d'IntelliJ, un peu adouci).
pub const BREAKPOINT: Color32 = Color32::from_rgb(0xe5, 0x53, 0x5b);
/// Fond de la ligne d'exécution.
pub const EXEC_LINE_BG: Color32 = Color32::from_rgba_premultiplied(40, 52, 92, 150);

/// Un point d'arrêt : disque rouge (losange orange s'il est conditionnel), anneau s'il est
/// désactivé, gris barré s'il est refusé.
pub fn paint_breakpoint(p: &egui::Painter, c: Pos2, r: f32, mark: BreakMark) {
    match mark {
        BreakMark::Normal => {
            p.circle_filled(c, r, BREAKPOINT);
        }
        BreakMark::Conditional => {
            p.circle_filled(c, r, BREAKPOINT);
            p.circle_filled(c, r * 0.38, Color32::from_rgb(0xff, 0xd8, 0x8a));
        }
        BreakMark::Disabled => {
            p.circle_stroke(c, r - 0.7, Stroke::new(1.4, BREAKPOINT));
        }
        BreakMark::Rejected => {
            p.circle_filled(c, r, theme::FAINT);
            let d = r * 0.5;
            p.line_segment([pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)], Stroke::new(1.4, theme::EDITOR_BG));
        }
    }
}

/// La flèche de la ligne d'exécution.
pub fn paint_exec_arrow(p: &egui::Painter, c: Pos2, h: f32) {
    let w = h * 1.1;
    let pts = vec![pos2(c.x - w * 0.55, c.y - h * 0.32), pos2(c.x + w * 0.05, c.y - h * 0.32), pos2(c.x + w * 0.05, c.y - h * 0.58), pos2(c.x + w * 0.6, c.y), pos2(c.x + w * 0.05, c.y + h * 0.58), pos2(c.x + w * 0.05, c.y + h * 0.32), pos2(c.x - w * 0.55, c.y + h * 0.32)];
    // Non convexe : deux morceaux convexes (la tige, puis la pointe).
    p.add(Shape::convex_polygon(vec![pts[0], pts[1], pts[5], pts[6]], theme::CARET, Stroke::NONE));
    p.add(Shape::convex_polygon(vec![pts[2], pts[3], pts[4]], theme::CARET, Stroke::NONE));
}

/// Une marque d'héritage : en haut (redéfinit / implémente un parent) et en bas (redéfinie /
/// implémentée plus bas). Le booléen : implémentation (vert) plutôt que redéfinition (bleu) ;
/// le texte : la bulle d'aide.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GutterMark {
    pub line: usize,
    pub up: Option<(bool, String)>,
    pub down: Option<(bool, String)>,
}

/// Une flèche d'héritage dans la gouttière, façon IntelliJ : pastille teintée, flèche pleine.
fn inherit_icon(p: &egui::Painter, c: Pos2, up: bool, implement: bool, hot: bool, h: f32) {
    let color = if implement { theme::SUCCESS } else { theme::ACCENT_TEXT };
    let r = (h * 0.30).clamp(5.0, 8.0);
    p.circle_filled(c, r, crate::widgets::alpha(color, if hot { 0.34 } else { 0.16 }));
    let s = if up { -1.0 } else { 1.0 };
    let (w, len) = (r * 0.62, r * 1.25);
    let tip = pos2(c.x, c.y + s * len * 0.5);
    let base = c.y + s * (len * 0.5 - w);
    p.add(Shape::convex_polygon(vec![tip, pos2(c.x + w, base), pos2(c.x - w, base)], color, Stroke::NONE));
    let stem_end = c.y - s * len * 0.5;
    p.line_segment([pos2(c.x, base), pos2(c.x, stem_end)], Stroke::new((r * 0.36).max(1.4), color));
}

/// Une occurrence du nom sous le curseur, sur une ligne : colonnes, et si on y écrit.
type Usage = (usize, usize, bool);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MemberBg {
    Solid(egui::Color32),
    /// Voile translucide, plus lumineux en haut (reflet), sur le fond du code.
    Glass,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MemberBar {
    None,
    Thin,
    Dotted,
}

#[derive(Default)]
struct Completion {
    prefix_chars: usize,
    items: Vec<CompItem>,
    selected: usize,
    /// Type inféré du receveur (`->`, `::`), affiché sous la liste.
    receiver: String,
    /// Documentation de la ligne choisie (son rang), cherchée quand le choix change.
    doc: Option<(usize, Option<crate::comppop::Doc>)>,
    /// Largeur et côté (au-dessus ?) de la fenêtre aux images précédentes : la liste rechargée
    /// pendant la frappe ne rétrécit pas et ne change pas de côté.
    width: f32,
    above: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompItem {
    pub label: String,
    pub insert: String,
    /// Type, signature ou origine (serveur de langage).
    pub detail: String,
    /// Couleur de syntaxe selon le genre LSP (méthode, variable, classe…).
    pub highlight: Option<tenet_core::Highlight>,
    /// Paramètres d'une méthode, affichés atténués après le nom.
    pub params: String,
    /// Le curseur recule d'autant après l'insertion (entre les parenthèses).
    pub back: usize,
    /// Import à ajouter avec l'insertion.
    pub import: Option<crate::smart::Import>,
    pub deprecated: bool,
    /// Classement : 0 = membre du type même, plus = hérité ou moins sûr.
    pub depth: u32,
    /// Usages dans le projet.
    pub freq: u32,
    /// Vient de l'analyse du code (pas des mots du fichier ni du serveur).
    pub smart: bool,
    /// Modèle de code à déployer à la place du préfixe.
    pub template: Option<Box<tenet_core::templates::Template>>,
    /// Postfixe (rang dans `templates::postfixes`) et début de l'expression (caractère).
    pub postfix: Option<(usize, usize)>,
    /// Abréviation Emmet (le modèle est dans `template`) : son début (caractère).
    pub emmet: Option<usize>,
    /// Sorte (fonction intégrée, méthode, classe…) et origine (ce fichier, un autre, le
    /// langage), pour le badge et le pied de la liste.
    pub kind: crate::comppop::Kind,
    pub scope: crate::comppop::Scope,
    /// Origine en bref : fichier (nom court), classe d'un membre, « PHP ».
    pub origin: String,
    /// Origine en entier : chemin relatif du fichier, espace de noms.
    pub place: String,
    /// Documentation, quand la source la donne (membres d'une classe).
    pub doc: String,
    /// Légale mais rare ici (méthode d'instance après `self::`, statique après `->`) : en fin
    /// de liste, atténuée.
    pub faded: bool,
}

impl CompItem {
    fn word(w: &str) -> Self {
        Self { label: w.to_string(), insert: w.to_string(), depth: 5, ..Default::default() }
    }

    /// Un mot du fichier ou un nom du projet, avec sa sorte et son origine.
    fn named(w: &str, lang: tenet_core::Language, family: Option<crate::comppop::Family>, index: Option<&crate::project::ProjectIndex>, current: Option<&std::path::Path>) -> Self {
        let mut it = Self::word(w);
        crate::comppop::classify(&mut it, lang, family, index, current);
        it
    }
}

/// Le dernier résultat de l'analyse : il sert tant que le début du mot ne bouge pas.
struct SmartCache {
    anchor: usize,
    /// Le texte juste avant l'ancre (vérifie qu'elle désigne encore le même endroit).
    before: String,
    items: Vec<CompItem>,
    exclusive: bool,
    receiver: String,
}

/// Un modèle déployé : ses champs (rangs dans `doc.tracked`, groupés par champ) et le champ
/// où l'on est. Tab passe au suivant, Maj-Tab revient, Échap arrête.
struct Snippet {
    groups: Vec<Vec<usize>>,
    end: Option<usize>,
    current: usize,
}

/// Les propositions qui gardent un préfixe, classées : casse exacte, type exact, récentes,
/// fréquentes, courtes.
fn rank_items(items: &[CompItem], prefix: &str) -> Vec<CompItem> {
    let bare = prefix.trim_start_matches('$');
    let lower = bare.to_lowercase();
    let mut out: Vec<(bool, bool, u32, u32, std::cmp::Reverse<u32>, usize, CompItem)> = items
        .iter()
        .filter(|it| {
            let l = it.label.trim_start_matches('$');
            lower.is_empty() || l.to_lowercase().starts_with(&lower) || camel_match(l, bare)
        })
        .filter(|it| it.insert != prefix)
        .map(|it| {
            let l = it.label.trim_start_matches('$');
            (it.faded, !l.starts_with(bare), it.depth, crate::smart::recency(&it.label), std::cmp::Reverse(it.freq), l.len(), it.clone())
        })
        .collect();
    out.sort_by(|a, b| (a.0, a.1, a.2, a.3, a.4, a.5).cmp(&(b.0, b.1, b.2, b.3, b.4, b.5)).then_with(|| a.6.label.cmp(&b.6.label)));
    out.into_iter().map(|x| x.6).take(300).collect()
}

/// Les propositions du serveur de langage qui gardent un préfixe, les plus courtes d'abord à
/// préfixe égal, comme les mots (60 au plus).
fn lsp_rank(items: Vec<CompItem>, prefix: &str) -> Vec<CompItem> {
    let bare = prefix.trim_start_matches('$');
    let lower = bare.to_lowercase();
    let mut out: Vec<CompItem> = items
        .into_iter()
        .filter(|it| {
            let l = it.label.to_lowercase();
            lower.is_empty() || l.trim_start_matches('$').starts_with(&lower) || it.insert.to_lowercase().trim_start_matches('$').starts_with(&lower)
        })
        .filter(|it| it.insert != prefix)
        .collect();
    out.sort_by_key(|it| (!it.label.trim_start_matches('$').starts_with(bare), it.label.len()));
    out.truncate(60);
    out
}

/// `gV` trouve `getValue` : chaque lettre tapée commence un mot (bosses du chameau, `_`).
fn camel_match(label: &str, typed: &str) -> bool {
    if typed.chars().count() < 2 {
        return false;
    }
    let humps: Vec<char> = label
        .char_indices()
        .filter(|&(i, c)| i == 0 || c.is_uppercase() || label[..i].ends_with('_'))
        .map(|(_, c)| c.to_ascii_lowercase())
        .collect();
    let mut it = humps.iter();
    typed.chars().all(|t| it.any(|h| *h == t.to_ascii_lowercase()))
}

const SCROLLBAR_W: f32 = 23.0;
/// Vitesse minimale de l'animation du défilement (points par seconde), vers sa fin.
const SCROLL_MIN_SPEED: f32 = 600.0;
/// Les looks du pouce de la barre verticale (réglage `scrollbar_style`), « frame » en tête.
pub const SCROLLBAR_STYLES: [&str; 4] = ["frame", "frame-white", "pill", "line"];
/// Le rayon des coins du pouce au plus : la moitié de la largeur de la bande.
pub const SCROLLBAR_RADIUS_MAX: u32 = (SCROLLBAR_W as u32) / 2;

/// Le look de la barre ; un nom inconnu (ancien style « spotlight » ou « neon », faute de
/// frappe) retombe sur « frame », sans erreur.
pub fn scrollbar_style(name: &str) -> &'static str {
    let name = name.trim().to_ascii_lowercase();
    SCROLLBAR_STYLES.iter().copied().find(|s| *s == name).unwrap_or("line")
}

/// Le rayon réglé, borné de 0 à la moitié de la largeur de la bande.
pub fn scrollbar_radius(px: u32) -> f32 {
    px.min(SCROLLBAR_RADIUS_MAX) as f32
}
/// Rayon des coins du cadre de la méthode du curseur.
const MEMBER_RADIUS: f32 = 6.0;
/// La carte de la méthode déborde d'autant sur la gouttière.
const MEMBER_OVERHANG: f32 = 6.0;

/// Teinte du verre : blanc légèrement bleuté, d'opacité `a` (sur 255), prémultiplié.
fn glass_tint(a: f32) -> Color32 {
    let a = a.clamp(0.0, 255.0);
    Color32::from_rgba_premultiplied((a * 0.78) as u8, (a * 0.86) as u8, a as u8, a as u8)
}

/// Le voile d'une carte vitrée : une grille qui suit les coins arrondis ; presque transparent,
/// avec un reflet diagonal qui part du coin haut gauche et s'éteint vite.
fn glass_mesh(r: Rect, radius: f32) -> egui::Shape {
    let radius = radius.min(r.height() / 2.0).min(r.width() / 2.0);
    let (reach_x, reach_y) = (r.width() * 0.55, (r.height() * 0.6).min(140.0));
    let alpha = |x: f32, y: f32| {
        let dx = ((x - r.left()) / reach_x).clamp(0.0, 1.0);
        let dy = ((y - r.top()) / reach_y).clamp(0.0, 1.0);
        let d = (dx * 0.55 + dy * 0.45).min(1.0);
        theme::GLASS_BASE + theme::GLASS_SHEEN * (1.0 - d) * (1.0 - d)
    };
    let inset = |dy: f32| radius - (radius * radius - dy * dy).max(0.0).sqrt();
    let mut rows: Vec<(f32, f32, f32)> = Vec::with_capacity(32);
    for k in 0..=6 {
        let dy = radius * (1.0 - k as f32 / 6.0);
        rows.push((r.top() + radius - dy, r.left() + inset(dy), r.right() - inset(dy)));
    }
    for k in 1..=6 {
        let y = r.top() + reach_y * k as f32 / 6.0;
        if y > r.top() + radius && y < r.bottom() - radius {
            rows.push((y, r.left(), r.right()));
        }
    }
    for k in 0..=6 {
        let dy = radius * k as f32 / 6.0;
        rows.push((r.bottom() - radius + dy, r.left() + inset(dy), r.right() - inset(dy)));
    }
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    const COLS: u32 = 8;
    let mut mesh = egui::Mesh::default();
    for (y, l, rr) in &rows {
        for j in 0..=COLS {
            let x = l + (rr - l) * j as f32 / COLS as f32;
            mesh.colored_vertex(pos2(x, *y), glass_tint(alpha(x, *y)));
        }
    }
    let w = COLS + 1;
    for i in 0..rows.len() as u32 - 1 {
        for j in 0..COLS {
            let (a, b, c, d) = (i * w + j, i * w + j + 1, (i + 1) * w + j, (i + 1) * w + j + 1);
            mesh.add_triangle(a, b, c);
            mesh.add_triangle(b, d, c);
        }
    }
    egui::Shape::mesh(mesh)
}

/// Un filet horizontal de 1 px dont l'éclat culmine à `peak_at` (fraction de la largeur) et
/// s'éteint vers les deux bouts : l'arête éclairée du verre.
fn glint(y: f32, left: f32, right: f32, peak_at: f32, peak: f32) -> egui::Shape {
    let mut mesh = egui::Mesh::default();
    let xs = [0.0, peak_at * 0.5, peak_at, peak_at + (1.0 - peak_at) * 0.5, 1.0];
    let level = [0.0, 0.7, 1.0, 0.35, 0.0];
    for (k, (&f, &l)) in xs.iter().zip(level.iter()).enumerate() {
        let x = left + (right - left) * f;
        let c = glass_tint(peak * l);
        mesh.colored_vertex(pos2(x, y - 0.5), c);
        mesh.colored_vertex(pos2(x, y + 0.5), c);
        if k > 0 {
            let i = 2 * k as u32;
            mesh.add_triangle(i - 2, i - 1, i);
            mesh.add_triangle(i - 1, i + 1, i);
        }
    }
    egui::Shape::mesh(mesh)
}

/// Le contour d'un rectangle aux coins arrondis, fermé, partant du coin haut gauche : les
/// pointillés tracés dessus suivent le défilement.
fn rounded_path(r: Rect, radius: f32) -> Vec<egui::Pos2> {
    let radius = radius.min(r.height() / 2.0).min(r.width() / 2.0);
    let corners = [
        (pos2(r.left() + radius, r.top() + radius), std::f32::consts::PI),
        (pos2(r.right() - radius, r.top() + radius), std::f32::consts::PI * 1.5),
        (pos2(r.right() - radius, r.bottom() - radius), 0.0),
        (pos2(r.left() + radius, r.bottom() - radius), std::f32::consts::PI * 0.5),
    ];
    let mut pts = Vec::with_capacity(40);
    for (c, start) in corners {
        for k in 0..=8 {
            let a = start + std::f32::consts::FRAC_PI_2 * k as f32 / 8.0;
            pts.push(pos2(c.x + radius * a.cos(), c.y + radius * a.sin()));
        }
    }
    pts.push(pts[0]);
    pts
}

pub struct EditorView {
    /// Défilement affiché, et sa cible (l'animation rapproche l'un de l'autre).
    pub scroll: Vec2,
    target: Vec2,
    /// Le défilement avec lequel les lignes de la dernière image ont été dessinées, et la bande
    /// de la barre verticale : le banc y mesure le retard entre un geste et l'image.
    pub(crate) painted: Vec2,
    pub(crate) vbar: Rect,
    max_width: f32,
    highlights: (u64, HashMap<usize, Vec<(usize, usize, Highlight)>>),
    /// Rainbow brackets dans `highlights` : la coloration est refaite quand l'option change.
    rainbow: bool,
    /// Coloration des parties affichées des lignes très longues : (ligne, colonnes).
    long_highlights: (u64, HashMap<(usize, usize, usize), Vec<(usize, usize, Highlight)>>),
    /// (version, structure : voir Document::outline_stamp), lignes.
    /// (version, structure), lignes examinées, lignes qui ont un séparateur.
    separators: ((u64, u64), Range<usize>, HashSet<usize>),
    fold_marks: (u64, HashMap<usize, bool>),
    /// Lignes visibles où commence un `return` : (version, première, dernière ligne, lignes).
    return_marks: (u64, usize, usize, HashSet<usize>),
    /// Bloc du curseur (guide mis en évidence) : (version, ligne, résultat), recalculé quand l'un
    /// des deux change.
    block: (u64, usize, Option<(usize, usize, usize)>),
    /// Déclarations (classes, fonctions, méthodes) : ligne → (nom, colonne du nom).
    decls: ((u64, u64, usize, usize), HashMap<usize, (String, usize)>),
    /// Clic sur un compteur d'usages : la position du nom, pour rechercher ses usages.
    pub usages_click: Option<usize>,
    /// Clic sur une marque d'héritage : (ligne, marque du haut ?, position à l'écran).
    pub inherit_click: Option<(usize, bool, Pos2)>,
    drag_anchor: Option<usize>,
    /// Glisser-déposer du texte sélectionné : la sélection saisie, la position du clic et
    /// l'endroit où le texte tomberait (None tant que la souris n'a pas bougé).
    text_drag: Option<TextDrag>,
    thumb_grab: Option<f32>,
    hthumb_grab: Option<f32>,
    reveal_cursor: bool,
    /// Prendre le focus à la prochaine image (fichier ouvert, superposition fermée). Une seule
    /// fois : redemander le focus à chaque image réinitialise la méthode de saisie.
    want_focus: bool,
    /// Version du document après la dernière frappe au clavier qui y a ajouté du texte
    /// (caractère, Entrée, Tab sans Ctrl ni Alt) : l'autocomplétion par l'IA ne part qu'après
    /// une telle frappe ; ni après une suppression, un collage, une commande ou une génération.
    pub typed_version: Option<u64>,
    /// Échap pressé : la demande d'autocomplétion en cours ou prévue est abandonnée.
    pub ai_stop: bool,
    /// Une IA rédige pour cette ligne (PHPDoc…) : son logo et « Claude rédige… » au bout.
    pub writing: Option<(usize, crate::icons::Icon, String)>,
    /// Occurrences de la recherche en cours (positions en caractères, triées).
    pub find_matches: Arc<Vec<Range<usize>>>,
    /// Remplacement en vue : l'occurrence visée et son nouveau texte, montré dessous.
    pub replace_preview: Option<(Range<usize>, String)>,
    /// La bulle d'un diagnostic était affichée à l'image précédente.
    diag_card_shown: bool,
    /// L'éditeur avait le focus à l'image précédente.
    had_focus: bool,
    /// Où cliquer dans le texte, et au bout de la barre horizontale.
    #[cfg(test)]
    pub spots: (Pos2, Pos2),
    #[cfg(test)]
    line_h: f32,
    /// Hauteur de l'encart ouvert sous la ligne de `Document::pin` ; sa place à l'écran à la
    /// dernière image ; l'amener à l'écran.
    pub inset: Option<f32>,
    pub inset_rect: Rect,
    pub reveal_inset: bool,
    gap: Gap,
    /// L'identifiant egui qui reçoit le clavier.
    pub focus_id: Option<egui::Id>,
    /// Ses curseurs sont actifs sans qu'elle ait le clavier (curseurs multiples d'un
    /// multibuffer).
    pub shared_caret: bool,
    /// Temps passé dans l'éditeur à la dernière image (saisie + coloration + mise en page), en µs.
    pub frame_us: u64,
    pub page_lines: usize,
    completion: Option<Completion>,
    words: (Option<Instant>, Arc<Vec<String>>),
    /// Noms des symboles du projet, pour la complétion.
    pub symbols: Arc<crate::project::Names>,
    /// L'index du projet : sorte, fichier et signature des noms proposés.
    pub index: Option<Arc<crate::project::ProjectIndex>>,
    /// Ctrl-clic : position dont il faut chercher la déclaration.
    pub goto_request: Option<usize>,
    /// Ctrl-Maj-clic : la même, à montrer sur place (jamais depuis un extrait).
    pub peek_request: Option<usize>,
    /// Ctrl-molette : pas de zoom demandé (+1 / -1).
    pub zoom_request: i32,
    /// Ctrl-molette en cours de cumul (voir `widgets::zoom_steps`).
    zoom_acc: f32,
    /// Aide aux paramètres (pendant la saisie) et documentation (Ctrl-Q, survol).
    pub param_popup: Option<crate::docpop::Popup>,
    pub doc_popup: Option<crate::docpop::Popup>,
    /// Complétion à demander au serveur de langage : position, caractère déclencheur.
    pub lsp_wanted: Option<(usize, Option<char>)>,
    /// Complétion à demander à l'analyse du code (fil à part) : position, Ctrl-Espace.
    pub smart_wanted: Option<(usize, bool)>,
    smart_cache: Option<SmartCache>,
    snippet: Option<Snippet>,
    /// Coin bas-gauche du curseur principal à l'écran (menus contextuels).
    pub caret_screen: Pos2,
    /// Clic sur une marque git de la gouttière : (indice du bloc, position à l'écran).
    pub git_click: Option<(usize, Pos2)>,
    /// Requête HTTP à exécuter (ligne) : clic sur ▶ ou Ctrl-Entrée dans un fichier .http.
    pub http_run: Option<usize>,
    /// Clic sur la marque d'un test dans la gouttière : (ligne, position à l'écran du menu).
    pub test_click: Option<(usize, Pos2)>,
    /// Clic sur ↺ dans la gouttière de keymap.json : la ligne à remettre par défaut.
    pub revert_click: Option<usize>,
    /// Clic sur un numéro de ligne d'un fichier débogable : point d'arrêt à poser / retirer.
    pub breakpoint_click: Option<usize>,
    /// Clic droit sur un numéro de ligne : menu du point d'arrêt (ligne, position à l'écran).
    pub breakpoint_menu: Option<(usize, Pos2)>,
    /// Clic sur la pastille d'un diagnostic dans la marge : (ligne, position à l'écran) pour
    /// ouvrir le menu Alt-Entrée (ignorer…).
    pub diag_click: Option<(usize, Pos2)>,
    /// Parenthèse dont l'aide a été fermée par Échap : elle ne revient pas pour cet appel.
    pub param_dismissed: Option<usize>,
    /// Survol : position sous la souris, depuis quand, déjà demandée.
    hover: Option<(usize, Instant, bool)>,
    /// Position survolée assez longtemps : l'application cherche sa documentation ; `true` :
    /// Ctrl enfoncé, la forme courte.
    pub hover_request: Option<(usize, bool)>,
    /// Ctrl + survol : le mot sous la souris, souligné comme un lien.
    link_word: Option<Range<usize>>,
    /// Commande choisie dans le menu du clic droit, pour l'application.
    pub menu_request: Option<crate::commands::Cmd>,
    /// Clic sur l'étoile de l'IA posée à côté de la sélection : ouvrir l'agent sur elle.
    pub agent_request: bool,
    /// La sélection suivie pour l'étoile de l'IA, et depuis quand elle n'a pas bougé.
    spark_sel: (usize, usize, f64),
    /// Où l'étoile de l'IA est dessinée (pour que l'appui sur elle ne touche pas au texte).
    spark_rect: Option<Rect>,
    /// Les pastilles de couleur dessinées à cette image : (zone, ligne, colonne de la couleur).
    color_hits: Vec<(Rect, usize, usize)>,
    /// Le sélecteur de couleur ouvert par un clic sur une pastille.
    color_pick: Option<ColorPick>,
    /// Place occupée par la bulle de documentation (la souris peut y aller sans la fermer).
    doc_rect: Rect,
    /// Le lien de la bulle de documentation vers le manuel (rectangle, adresse).
    doc_link: Option<(Rect, String)>,
    /// Défilement des bulles trop hautes (documentation, aide aux paramètres) : (bulle à
    /// laquelle il s'applique, décalage, maximum) ; repart de zéro pour une autre bulle.
    doc_scroll: (usize, f32, f32),
    param_scroll: (usize, f32, f32),
    param_rect: Rect,
    /// Clic droit dans le texte : la position cliquée (« Ajouter à la surveillance »…).
    pub menu_pos: Option<usize>,
    /// Débogueur : la valeur au survol s'accroche à ce caractère ; l'éditeur rend où, à l'écran
    /// (`debug_card_at` : sous le mot ; et le haut du mot, pour se placer au-dessus).
    pub debug_anchor: Option<usize>,
    pub debug_card_at: Option<(Pos2, f32)>,
    /// Pavé tactile : vitesse du geste en cours (points par seconde, lissée), heure du dernier
    /// déplacement, et élan après le lâcher.
    pad_velocity: Vec2,
    pad_last: Option<Instant>,
    pad_coast: Vec2,
    /// Indications en ligne par ligne, pour (version, première, dernière ligne de la bande
    /// calculée) ; la bande déborde d'un écran de chaque côté des lignes visibles.
    inlays: (u64, usize, usize, HashMap<usize, Vec<(usize, String)>>),
    inlays_epoch: u64,
    /// Variables inutilisées, réaffectées, code mort, par version.
    /// Clic sur un repère de la barre : la ligne et la colonne du problème à montrer.
    magnet_hit: Option<(usize, usize)>,
    marks: (u64, Arc<tenet_core::locals::LocalMarks>),
    /// Leur calcul en cours sur un autre fil (gros fichiers) : version, résultat.
    marks_job: Option<(u64, MarksSlot)>,
    /// Étendre la sélection (Alt-Maj-→) : les sélections d'avant chaque extension, pour la réduire.
    pub sel_stack: Vec<Vec<Selection>>,
    /// Proposition de l'IA en attente (texte fantôme), et ses couleurs (par texte).
    pub ghost: Option<Ghost>,
    ghost_colors: (String, Vec<Vec<(String, Color32)>>),
    /// Aperçu Markdown de l'onglet (mode, mise en page, images).
    pub md: crate::mdview::Preview,
    /// Retour à la ligne automatique dans cet onglet.
    pub soft_wrap: bool,
    /// Mode sélection en colonne (Alt-Maj-Inser) : Maj-flèches et le glisser font des rectangles.
    pub column_mode: bool,
    /// Glisser en colonne en cours (Alt ou bouton du milieu) : ligne et colonne visuelle de
    /// l'ancre.
    col_drag: Option<(usize, usize)>,
    /// La souris s'est vraiment éloignée du clic : c'est un glissement.
    col_moved: bool,
    /// Sélection en colonne au clavier : ancre et tête (ligne, colonne visuelle), et les
    /// sélections produites (si elles ont changé depuis, on repart du curseur).
    column: Option<((usize, usize), (usize, usize), Vec<Selection>)>,
    /// Extrait d'un multibuffer : ni défilement vertical (la vue qui le contient défile), ni
    /// barres de défilement ; la hauteur donnée est celle de toutes ses lignes.
    pub embedded: bool,
    /// Lignes dessinées à la dernière image (tests).
    pub(crate) drawn_lines: usize,
    /// Cette vue a déjà dit au document les lignes qu'elle montre (voir `show`).
    told_view: bool,
    /// Extrait : numéro (à partir de 0) de sa première ligne dans le fichier, pour la gouttière.
    pub line_offset: usize,
    /// Largeur de la gouttière calculée pour au moins ce nombre de lignes : les extraits d'un
    /// multibuffer s'alignent.
    pub gutter_lines: usize,
    /// La coloration vient d'ailleurs (`set_highlights` : celle du fichier entier, pour un
    /// extrait) ; une modification ne l'efface pas, la suivante la remplace.
    pub external_highlights: bool,
    /// Défilement collant : les lignes figées (gardées tant que la première rangée ne change
    /// pas), et leurs bandes à l'écran à la dernière image (rectangle, ligne, position) pour
    /// le clic.
    sticky: sticky::Cache,
    pub(crate) sticky_hits: Vec<(Rect, usize, usize)>,
    /// La minimap (textures par morceaux), et sa place à la dernière image.
    pub(crate) minimap: minimap::Minimap,
    pub(crate) minimap_rect: Rect,
}

/// Une proposition de l'IA, à insérer à `pos` ; valable tant que le document est à `version`.
#[derive(Clone, Debug)]
pub struct Ghost {
    pub pos: usize,
    pub text: String,
    pub version: u64,
}

/// Fermetures (`)`, `]`, `}`) du texte sans ouverture avant elles, hors chaînes : celles qui
/// ferment ce qui était ouvert avant le texte.
pub(crate) fn unmatched_closers(text: &str) -> usize {
    let (mut depth, mut lowest, mut quote) = (0i32, 0i32, None::<char>);
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == '\\' {
                    chars.next();
                } else if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' | '`' => quote = Some(c),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => {
                    depth -= 1;
                    lowest = lowest.min(depth);
                }
                _ => {}
            },
        }
    }
    (-lowest) as usize
}

impl Default for EditorView {
    fn default() -> Self {
        Self {
            scroll: Vec2::ZERO,
            target: Vec2::ZERO,
            param_popup: None,
            doc_popup: None,
            lsp_wanted: None,
            smart_wanted: None,
            smart_cache: None,
            snippet: None,
            caret_screen: Pos2::ZERO,
            git_click: None,
            http_run: None,
            breakpoint_click: None,
            breakpoint_menu: None,
            test_click: None,
            revert_click: None,
            diag_click: None,
            param_dismissed: None,
            hover: None,
            hover_request: None,
            link_word: None,
            menu_request: None,
            agent_request: false,
            spark_sel: (0, 0, 0.0),
            spark_rect: None,
            color_hits: Vec::new(),
            color_pick: None,
            doc_rect: Rect::NOTHING,
            doc_link: None,
            doc_scroll: (usize::MAX, 0.0, 0.0),
            param_scroll: (usize::MAX, 0.0, 0.0),
            param_rect: Rect::NOTHING,
            menu_pos: None,
            debug_anchor: None,
            debug_card_at: None,
            pad_velocity: Vec2::ZERO,
            pad_last: None,
            pad_coast: Vec2::ZERO,
            painted: Vec2::ZERO,
            vbar: Rect::NOTHING,
            inlays: (u64::MAX, 0, 0, HashMap::new()),
            inlays_epoch: 0,
            magnet_hit: None,
            marks: (u64::MAX, Default::default()),
            marks_job: None,
            sel_stack: Vec::new(),
            ghost: None,
            ghost_colors: (String::new(), Vec::new()),
            md: Default::default(),
            soft_wrap: false,
            column_mode: false,
            col_drag: None,
            col_moved: false,
            column: None,
            sticky: Default::default(),
            sticky_hits: Vec::new(),
            minimap: Default::default(),
            minimap_rect: Rect::NOTHING,
            max_width: 0.0,
            highlights: (u64::MAX, HashMap::new()),
            rainbow: false,
            long_highlights: (u64::MAX, HashMap::new()),
            separators: ((u64::MAX, 0), 0..0, HashSet::new()),
            fold_marks: (u64::MAX, HashMap::new()),
            return_marks: (u64::MAX, 0, 0, HashSet::new()),
            block: (u64::MAX, 0, None),
            decls: ((u64::MAX, 0, 0, 0), HashMap::new()),
            usages_click: None,
            inherit_click: None,
            drag_anchor: None,
            text_drag: None,
            thumb_grab: None,
            hthumb_grab: None,
            reveal_cursor: true,
            want_focus: true,
            typed_version: None,
            ai_stop: false,
            writing: None,
            find_matches: Arc::new(Vec::new()),
            replace_preview: None,
            diag_card_shown: false,
            had_focus: false,
            #[cfg(test)]
            spots: (Pos2::ZERO, Pos2::ZERO),
            #[cfg(test)]
            line_h: 0.0,
            inset: None,
            inset_rect: Rect::NOTHING,
            reveal_inset: false,
            gap: Gap::default(),
            focus_id: None,
            shared_caret: false,
            frame_us: 0,
            page_lines: 30,
            completion: None,
            words: (None, Arc::new(Vec::new())),
            symbols: Default::default(),
            index: None,
            goto_request: None,
            peek_request: None,
            zoom_request: 0,
            zoom_acc: 0.0,
            embedded: false,
            drawn_lines: 0,
            told_view: false,
            line_offset: 0,
            gutter_lines: 0,
            external_highlights: false,
        }
    }
}

pub struct Metrics {
    pub font: FontId,
    pub italic: FontId,
    pub line_h: f32,
    pub char_w: f32,
}

impl Metrics {
    pub fn new(ui: &Ui, size: f32, line_height: f32) -> Self {
        let font = FontId::monospace(size);
        let italic = FontId::new(size, FontFamily::Name(CODE_ITALIC.into()));
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, 'M'));
        Self { font, italic, line_h: (size * line_height).round(), char_w }
    }
}

/// Au-delà (caractères), une ligne n'est mise en page, colorée et parcourue que sur sa partie
/// visible (fichiers minifiés, lignes de plusieurs Mo) : le coût d'une image ne dépend plus de
/// la longueur de la ligne.
pub(crate) use tenet_core::document::LONG_LINE;
/// Pas des fenêtres horizontales (colonnes) : la fenêtre ne bouge pas à chaque pixel (une
/// mise en page identique est reprise du cache d'egui), et marge de chaque côté.
const WIN_STEP: usize = 32;

/// La partie mise en page d'une ligne très longue : colonnes `c0..c1`, et rangée (retour à la
/// ligne) où commence `c0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub c0: usize,
    pub c1: usize,
    pub k0: usize,
}

impl Window {
    /// Colonne de la ligne ramenée dans la fenêtre, relative à son début.
    fn local(&self, col: usize) -> usize {
        col.clamp(self.c0, self.c1) - self.c0
    }
}

/// La fenêtre d'une ligne de `len` caractères dont on voit les colonnes `cols` (sans retour à
/// la ligne) ou les rangées `rows` (coupée) ; None : la ligne est assez courte pour être prise
/// entière.
pub(crate) fn line_window(len: usize, breaks: &tenet_core::wrap::Breaks, cols: Range<usize>, rows: Range<usize>) -> Option<Window> {
    if len <= LONG_LINE {
        return None;
    }
    if !breaks.starts.is_empty() {
        // Rangées arrondies à ROW_STEP : en défilant, la même fenêtre (déjà mise en page et
        // colorée) sert plusieurs images.
        const ROW_STEP: usize = 4;
        let n = breaks.rows();
        let k0 = (rows.start.saturating_sub(ROW_STEP) / ROW_STEP * ROW_STEP).min(n - 1);
        let k1 = ((rows.end + ROW_STEP) / ROW_STEP * ROW_STEP + ROW_STEP).clamp(k0 + 1, n);
        return Some(Window { c0: breaks.row_start(k0), c1: breaks.row_end(k1 - 1, len), k0 });
    }
    let c0 = (cols.start.saturating_sub(WIN_STEP) / WIN_STEP * WIN_STEP).min(len);
    let c1 = ((cols.end + WIN_STEP) / WIN_STEP * WIN_STEP + WIN_STEP).clamp(c0, len);
    Some(Window { c0, c1, k0: 0 })
}

/// Tranches (colonnes de la ligne) ramenées à la fenêtre, relatives à son début.
fn clip_spans<T: Copy>(spans: &[(usize, usize, T)], w: &Window) -> Vec<(usize, usize, T)> {
    spans.iter().filter(|s| s.1 > w.c0 && s.0 < w.c1).map(|s| (w.local(s.0), w.local(s.1), s.2)).collect()
}

/// Texte affiché d'une ligne (tabulations développées) et correspondance colonne → affichage.
fn display_line(text: &str) -> (String, Option<Vec<usize>>) {
    if !text.contains('\t') {
        return (text.to_string(), None);
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut map = Vec::with_capacity(text.len() + 1);
    let mut v = 0;
    for c in text.chars() {
        map.push(v);
        if c == '\t' {
            let n = tenet_core::document::TAB - v % tenet_core::document::TAB;
            out.extend(std::iter::repeat_n(' ', n));
            v += n;
        } else {
            out.push(c);
            v += 1;
        }
    }
    map.push(v);
    (out, Some(map))
}

pub(crate) fn to_display(map: &Option<Vec<usize>>, col: usize) -> usize {
    match map {
        Some(m) => m.get(col).copied().unwrap_or_else(|| *m.last().unwrap_or(&0)),
        None => col,
    }
}

fn from_display(map: &Option<Vec<usize>>, dcol: usize) -> usize {
    match map {
        Some(m) => m.iter().rposition(|&d| d <= dcol).unwrap_or(0),
        None => dcol,
    }
}

pub(crate) struct LaidLine {
    pub galley: Arc<Galley>,
    pub map: Option<Vec<usize>>,
    /// Indications insérées (noms de paramètres) : plages en colonnes affichées.
    pub inlays: Vec<(usize, usize)>,
    /// Emoji à peindre en couleur : (colonne affichée, caractère). Leur glyphe est transparent.
    pub emoji: Vec<(usize, char)>,
    /// Ligne coupée (retour à la ligne) : indices affichés (début, fin) de chaque rangée ; vide
    /// pour une ligne d'une seule rangée.
    pub rows: Vec<(usize, usize)>,
}

/// Ce qu'on ajoute à une ligne en plus de sa coloration.
#[derive(Default)]
pub(crate) struct LineExtras<'a> {
    /// (colonne, texte) : indications affichées avant le caractère de cette colonne.
    pub inlays: &'a [(usize, String)],
    /// Plages (colonnes) atténuées : variables inutilisées, code inatteignable.
    pub fade: &'a [(usize, usize)],
    /// Proposition de l'IA : (colonne, morceaux colorés de sa première ligne), affichée après
    /// le curseur.
    pub ghost: Option<(usize, &'a [(String, Color32)])>,
    /// Retour à la ligne : colonnes où commencent les rangées suivantes, leur retrait (colonnes)
    /// et la hauteur d'une rangée.
    pub wrap: Option<(&'a [usize], usize, f32)>,
    /// Retrait (points) de la première rangée : fenêtre d'une ligne coupée qui commence sur
    /// une rangée suivante.
    pub lead: f32,
}

pub(crate) fn layout_line(ui: &Ui, m: &Metrics, text: &str, spans: &[(usize, usize, Highlight)]) -> LaidLine {
    layout_line_ex(ui, m, text, spans, &LineExtras::default())
}

pub(crate) fn layout_line_ex(ui: &Ui, m: &Metrics, text: &str, spans: &[(usize, usize, Highlight)], extras: &LineExtras) -> LaidLine {
    layout_line_with(m, text, spans, extras, |job| crate::codelayout::layout(ui.ctx(), job, &mut |j| ui.fonts_mut(|f| f.layout_job(j))))
}

/// Comme [`layout_line_ex`], la mise en page confiée à `lay` (le cache des lignes de la vue).
fn layout_line_with(m: &Metrics, text: &str, spans: &[(usize, usize, Highlight)], extras: &LineExtras, lay: impl FnOnce(LayoutJob) -> Arc<Galley>) -> LaidLine {
    let mut ghost_ranges: Vec<(usize, usize, Color32)> = Vec::new();
    let wrap = extras.wrap.filter(|w| !w.0.is_empty());
    let mut rows: Vec<(usize, usize)> = Vec::new();
    let (shown, map, ends, inlay_ranges) = if extras.inlays.is_empty() && extras.ghost.is_none() && wrap.is_none() {
        let (shown, map) = display_line(text);
        (shown, map, None, Vec::new())
    } else {
        // Tabulations développées sans compter les indications ; `map` donne la colonne
        // affichée après l'indication (le curseur se place devant la valeur), `ends` avant.
        let mut out = String::with_capacity(text.len() + 32);
        let (mut map, mut ends, mut ranges) = (Vec::with_capacity(text.len() + 1), Vec::with_capacity(text.len() + 1), Vec::new());
        let (mut d, mut v) = (0, 0);
        let mut next = extras.inlays.iter().peekable();
        let mut cuts = wrap.map_or(&[][..], |w| w.0).iter().peekable();
        let mut row_start = 0;
        for (col, c) in text.chars().chain(std::iter::once('\n')).enumerate() {
            ends.push(d);
            // Coupure : la rangée suivante commence ici, après le retrait.
            if let Some((_, indent, _)) = wrap
                && cuts.next_if(|&&b| b <= col).is_some()
            {
                rows.push((row_start, d));
                out.push('\n');
                out.extend(std::iter::repeat_n(' ', indent));
                d += 1 + indent;
                row_start = d;
            }
            while let Some((at, label)) = next.next_if(|(at, _)| *at <= col) {
                let _ = at;
                let n = label.chars().count();
                out.push_str(label);
                ranges.push((d, d + n));
                d += n;
            }
            map.push(d);
            // La proposition vient après le curseur : le curseur reste devant elle.
            if let Some((at, parts)) = extras.ghost
                && at == col
            {
                for (piece, color) in parts {
                    let n = piece.chars().count();
                    out.push_str(piece);
                    ghost_ranges.push((d, d + n, *color));
                    d += n;
                }
            }
            if c == '\n' {
                if !rows.is_empty() {
                    rows.push((row_start, d));
                }
                break;
            }
            if c == '\t' {
                let n = tenet_core::document::TAB - v % tenet_core::document::TAB;
                out.extend(std::iter::repeat_n(' ', n));
                v += n;
                d += n;
            } else {
                out.push(c);
                v += 1;
                d += 1;
            }
        }
        (out, Some(map), Some(ends), ranges)
    };
    let mut job = LayoutJob { wrap: egui::text::TextWrapping::no_max_width(), break_on_newline: wrap.is_some(), ..Default::default() };
    // Ligne coupée : chaque rangée prend la hauteur d'une ligne de l'éditeur.
    let line_height = wrap.map(|w| w.2);
    job.text = shown;
    let total = job.text.chars().count();
    let end_of = |col: usize| match &ends {
        Some(e) => e.get(col).copied().unwrap_or(total),
        None => to_display(&map, col),
    };
    // Format de chaque colonne affichée (indice dans `formats`), puis atténuation.
    let mut formats = vec![TextFormat { font_id: m.font.clone(), color: theme::code_text(), ..Default::default() }];
    let mut of = vec![0u16; total];
    for &(s, e, hl) in spans {
        let (ds, de) = (to_display(&map, s), end_of(e).min(total));
        if ds >= de {
            continue;
        }
        let (color, italic) = theme::syntax(hl);
        let font_id = if italic { m.italic.clone() } else { m.font.clone() };
        // Même apparence qu'un format déjà là (couleur et police) : le même, pour que des
        // tranches voisines semblables ne fassent qu'une section (une ligne minifiée en a des
        // centaines, et chaque section coûte à la mise en page).
        let k = match formats.iter().position(|f| f.color == color && f.font_id == font_id) {
            Some(k) => k as u16,
            None => {
                formats.push(TextFormat { font_id, color, ..Default::default() });
                (formats.len() - 1) as u16
            }
        };
        of[ds..de].fill(k);
    }
    if !inlay_ranges.is_empty() {
        formats.push(TextFormat {
            font_id: FontId::new(m.font.size * 0.8, m.font.family.clone()),
            color: theme::INLAY_TEXT,
            valign: egui::Align::Center,
            ..Default::default()
        });
        let k = (formats.len() - 1) as u16;
        for &(a, b) in &inlay_ranges {
            of[a..b.min(total)].fill(k);
        }
    }
    for &(a, b, color) in &ghost_ranges {
        formats.push(TextFormat { font_id: m.font.clone(), color, ..Default::default() });
        let k = (formats.len() - 1) as u16;
        of[a..b.min(total)].fill(k);
    }
    let mut faded = vec![false; total];
    for &(s, e) in extras.fade {
        let (ds, de) = (to_display(&map, s), end_of(e).min(total));
        if ds < de {
            faded[ds..de].fill(true);
        }
    }
    // Emoji en couleur : glyphe invisible (il garde sa place), l'image est peinte par-dessus.
    let mut emoji = Vec::new();
    if !job.text.is_ascii() {
        let chars: Vec<char> = job.text.chars().collect();
        let mut clear = None;
        for (i, &c) in chars.iter().enumerate() {
            if !c.is_ascii() && crate::emoji::wanted(c, chars.get(i + 1).copied()) {
                let k = *clear.get_or_insert_with(|| {
                    formats.push(TextFormat { font_id: m.font.clone(), color: Color32::TRANSPARENT, ..Default::default() });
                    (formats.len() - 1) as u16
                });
                of[i] = k;
                emoji.push((i, c));
            } else if matches!(c, '\u{FE0E}' | '\u{FE0F}' | '\u{200D}') {
                // Sélecteurs de variante et liant : invisibles et presque sans largeur.
                formats.push(TextFormat { font_id: FontId::new(0.5, m.font.family.clone()), color: Color32::TRANSPARENT, ..Default::default() });
                of[i] = (formats.len() - 1) as u16;
            }
        }
    }
    let byte_of: Vec<usize> = job.text.char_indices().map(|(b, _)| b).chain(std::iter::once(job.text.len())).collect();
    let mut i = 0;
    while i < total {
        let (k, f) = (of[i], faded[i]);
        let mut j = i + 1;
        while j < total && of[j] == k && faded[j] == f {
            j += 1;
        }
        let mut format = formats[k as usize].clone();
        if f {
            format.color = format.color.gamma_multiply(theme::FADE);
        }
        format.line_height = line_height;
        let leading_space = if job.sections.is_empty() { extras.lead } else { 0.0 };
        job.sections.push(egui::text::LayoutSection { leading_space, wrap_indent: 0.0, byte_range: egui::text::ByteIndex(byte_of[i])..egui::text::ByteIndex(byte_of[j]), format });
        i = j;
    }
    if job.sections.is_empty() {
        job.sections.push(egui::text::LayoutSection {
            leading_space: extras.lead,
            wrap_indent: 0.0,
            byte_range: egui::text::ByteIndex(0)..egui::text::ByteIndex(0),
            format: TextFormat { font_id: m.font.clone(), ..Default::default() },
        });
    }
    let galley = lay(job);
    LaidLine { galley, map, inlays: inlay_ranges, emoji, rows }
}

/// Les mises en page des lignes des éditeurs, gardées d'une image à l'autre (une réserve pour
/// toutes les vues). Celles d'egui ne vivent qu'une image : une ligne qui revient à l'écran
/// (défilement en arrière, Page précédente) était remise en page, et la mise en forme d'une
/// ligne colorée coûte cher (plus d'un million d'instructions pour une ligne de 60 caractères en
/// cinq couleurs : chaque couleur est mise en forme à part). Les mêmes galeries qu'egui (même
/// travail, même clé) : le rendu ne change pas.
#[derive(Default)]
pub(crate) struct LineGalleys {
    /// Clé de la mise en page → (dernière image où elle a servi, galerie).
    map: HashMap<u64, (u32, Arc<Galley>)>,
    frame: u32,
    /// Une galerie qu'egui garde tant qu'on la redemande à chaque image : une autre à sa place
    /// dit que ses mises en page ont été jetées (atlas des glyphes vidé ou refait, polices ou
    /// échelle changées), et les nôtres, qui pointent dans l'atlas, avec.
    sentinel: Option<Arc<Galley>>,
}

impl LineGalleys {
    /// Au plus tant de lignes gardées (quelques Mo ; une quinzaine d'écrans).
    const CAP: usize = 600;

    /// La réserve commune (l'interface n'a qu'un fil).
    fn with<R>(f: impl FnOnce(&mut LineGalleys) -> R) -> R {
        thread_local! {
            static GALLEYS: std::cell::RefCell<LineGalleys> = std::cell::RefCell::new(LineGalleys::default());
        }
        GALLEYS.with(|g| f(&mut g.borrow_mut()))
    }

    /// Début d'une image de la vue.
    fn begin(&mut self, ui: &Ui, font: &FontId) {
        self.frame = self.frame.wrapping_add(1);
        let sentinel = ui.fonts_mut(|f| f.layout_no_wrap("Tenet {}".into(), font.clone(), Color32::WHITE));
        if !self.sentinel.as_ref().is_some_and(|s| Arc::ptr_eq(s, &sentinel)) {
            self.map.clear();
        }
        self.sentinel = Some(sentinel);
        if self.map.len() > Self::CAP {
            // Les plus anciennes s'en vont : il en reste la moitié.
            let mut ages: Vec<u32> = self.map.values().map(|e| self.frame.wrapping_sub(e.0)).collect();
            let keep = Self::CAP / 2;
            let (_, &mut limit, _) = ages.select_nth_unstable(keep);
            let frame = self.frame;
            self.map.retain(|_, e| frame.wrapping_sub(e.0) < limit);
        }
    }

    /// La galerie de `job`, gardée ou mise en page par egui.
    fn layout(&mut self, ui: &Ui, job: LayoutJob) -> Arc<Galley> {
        let key = egui::epaint::util::hash((&job, ui.ctx().pixels_per_point().to_bits()));
        if let Some(e) = self.map.get_mut(&key) {
            e.0 = self.frame;
            return e.1.clone();
        }
        // Façonnée en un passage par suite de sections qui ne diffèrent que par la couleur
        // (une ligne de PHP a une section par mot coloré), puis recolorée : même dessin.
        let galley = crate::codelayout::layout(ui.ctx(), job, &mut |j| ui.fonts_mut(|f| f.layout_job(j)));
        self.map.insert(key, (self.frame, galley.clone()));
        galley
    }
}

/// Longueur (octets) du prochain « mot » d'une proposition : espaces de tête (saut de ligne
/// et indentation compris), puis un mot, ou un signe.
fn next_word_len(text: &str) -> usize {
    let mut it = text.char_indices().peekable();
    let mut end = 0;
    while let Some(&(i, c)) = it.peek() {
        if !c.is_whitespace() {
            break;
        }
        end = i + c.len_utf8();
        it.next();
    }
    match it.next() {
        Some((i, c)) if is_word_char(c) => {
            end = i + c.len_utf8();
            for (j, c) in it {
                if !is_word_char(c) {
                    break;
                }
                end = j + c.len_utf8();
            }
        }
        Some((i, c)) => end = i + c.len_utf8(),
        None => {}
    }
    end
}

/// Les lignes d'une proposition en morceaux colorés : on colore la ligne du curseur suivie
/// de la proposition comme un petit fichier, puis on atténue.
pub(crate) fn ghost_segments(lang: tenet_core::Language, before: &str, ghost: &str) -> Vec<Vec<(String, Color32)>> {
    let head = if lang == tenet_core::Language::Php { "<?php\n" } else { "" };
    let snippet = format!("{head}{before}{ghost}");
    let doc = Document::new(&snippet, lang);
    let first = head.matches('\n').count();
    let n = ghost.matches('\n').count() + 1;
    let spans = doc.highlight_lines(first..first + n);
    let skip = before.chars().count();
    ghost
        .split('\n')
        .enumerate()
        .map(|(k, text)| {
            let start = if k == 0 { skip } else { 0 };
            let line_spans = spans.get(k).map_or(&[][..], |v| v.as_slice());
            let mut parts: Vec<(String, Color32)> = Vec::new();
            for (i, c) in text.chars().enumerate() {
                let col = start + i;
                let hl = line_spans.iter().find(|s| s.0 <= col && col < s.1).map(|s| s.2);
                let color = hl.map_or(theme::code_text(), |h| theme::syntax(h).0).gamma_multiply(theme::GHOST);
                let piece = if c == '\t' { " ".repeat(tenet_core::document::TAB) } else { c.to_string() };
                match parts.last_mut() {
                    Some((s, cl)) if *cl == color => s.push_str(&piece),
                    _ => parts.push((piece, color)),
                }
            }
            parts
        })
        .collect()
}

/// Les parties d'une ligne écrites en SQL (colonnes) : mots-clés et texte des chaînes SQL
/// qui se touchent, variables interpolées comprises ; une concaténation les sépare.
/// Un texte sélectionné qu'on fait glisser à la souris.
#[derive(Clone, Debug)]
struct TextDrag {
    range: std::ops::Range<usize>,
    press: usize,
    drop: Option<usize>,
}

/// Le déplacement (ou la copie) du texte `range` vers `drop`, en une modification : les
/// remplacements à appliquer, et la place du texte après coup. Rien si `drop` tombe dans le
/// texte déplacé (ou à ses bords : il ne bougerait pas).
fn drop_edits(doc: &Document, range: std::ops::Range<usize>, drop: usize, copy: bool) -> Option<(Vec<(std::ops::Range<usize>, String)>, std::ops::Range<usize>)> {
    if range.is_empty() || (range.start <= drop && drop <= range.end) && !(copy && (drop == range.start || drop == range.end)) {
        return None;
    }
    let text: String = doc.rope.slice(range.clone()).into();
    let len = range.end - range.start;
    if copy {
        return Some((vec![(drop..drop, text)], drop..drop + len));
    }
    let start = if drop > range.end { drop - len } else { drop };
    let mut edits = vec![(range, String::new()), (drop..drop, text)];
    edits.sort_by_key(|(r, _)| r.start);
    Some((edits, start..start + len))
}

/// Rangée affichée et colonne d'écran (retrait des rangées coupées compris) d'une position.
fn screen_of(doc: &Document, pos: usize) -> (usize, usize) {
    let (line, k) = doc.vrow_of(pos);
    (doc.line_to_vrow(line) + k, doc.screen_col(pos))
}

/// Colonnes de la gouttière, en abscisses depuis son bord gauche. De gauche à droite : blame,
/// lancement (requête, test), pastille de diagnostic, signet, numéros de ligne (alignés à
/// droite), marques d'héritage, barre git, repliage. Le signet a sa propre colonne, toujours
/// réservée : la largeur ne saute pas quand on en pose un, et sa pastille ne mord ni sur les
/// numéros (même à 4 ou 5 chiffres) ni sur le bord de l'éditeur.
#[derive(Clone, Copy, Debug)]
struct GutterLayout {
    width: f32,
    /// Centre de la pastille de diagnostic.
    diag_x: f32,
    /// La colonne du signet (pastille numérotée ou ruban) : `bookmark.0..bookmark.1`.
    bookmark: (f32, f32),
    /// Taille de la pastille d'un signet numéroté ; police de son chiffre.
    badge: Vec2,
    badge_font: f32,
    /// Bord droit des numéros de ligne.
    num_right: f32,
    /// Bord gauche des marques d'héritage, puis de la zone de repliage.
    mark_left: f32,
    fold_left: f32,
}

impl GutterLayout {
    /// `lines` : nombre de lignes du document ; les largeurs `blame_w`, `run_w` et `mark_w`
    /// sont celles des colonnes facultatives (0 si absentes).
    fn new(lines: usize, char_w: f32, font_size: f32, line_h: f32, blame_w: f32, run_w: f32, mark_w: f32) -> Self {
        // Au moins 3 chiffres : la largeur ne bouge pas pour les petits fichiers.
        let digits = lines.max(1).to_string().len().max(3) as f32;
        let diag_w = (char_w * 1.2).max(9.0);
        // Le chiffre (police à 80 %) et un peu d'air de chaque côté, jamais plus haut que la ligne.
        let badge_font = (font_size * 0.8).max(7.0);
        let badge_w = (char_w * 1.3).max(badge_font * 0.6 + 4.0).round();
        let badge_h = (line_h * 0.8).max(badge_w).min(line_h).round();
        let bm_left = blame_w + run_w + diag_w;
        let bm_right = bm_left + badge_w;
        let num_left = bm_right + (char_w * 0.3).max(2.0);
        let num_right = num_left + digits * char_w;
        let mark_left = num_right + char_w * 0.6;
        let fold_left = mark_left + if mark_w > 0.0 { mark_w + 5.0 } else { 0.0 };
        let width = fold_left + char_w * 1.8;
        Self { width, diag_x: blame_w + run_w + diag_w / 2.0, bookmark: (bm_left, bm_right), badge: vec2(badge_w, badge_h), badge_font, num_right, mark_left, fold_left }
    }
}

/// Abscisse des marques git : entre les numéros de ligne et la zone de repliage.
fn git_bar_x(fold_zone: Rect) -> f32 {
    fold_zone.left() - 3.0
}

/// Le bloc git sous la souris (barre ou triangle de la gouttière), s'il y en a un.
/// L'espace ouvert entre deux lignes pour un encart : `at`, sa place dans le contenu sans lui
/// (points), et sa hauteur.
#[derive(Clone, Copy, Debug, Default)]
struct Gap {
    at: f32,
    h: f32,
}

impl Gap {
    /// Le haut d'une rangée : `y` sans l'encart → avec.
    fn top(self, y: f32) -> f32 {
        if self.h > 0.0 && y > self.at - 0.5 { y + self.h } else { y }
    }

    /// Le bas d'une rangée : celle juste au-dessus de l'encart ne bouge pas.
    fn bottom(self, y: f32) -> f32 {
        if self.h > 0.0 && y > self.at + 0.5 { y + self.h } else { y }
    }

    /// L'inverse : dans l'encart, la rangée du dessus.
    fn flat(self, y: f32) -> f32 {
        if self.h <= 0.0 || y < self.at { y } else { (y - self.h).max(self.at - 0.5) }
    }
}

fn git_change_at(doc: &Document, changes: &[tenet_core::diff::LineChange], p: Pos2, rect: Rect, fold_zone: Rect, line_h: f32, scroll_y: f32, gap: Gap) -> Option<usize> {
    let x = git_bar_x(fold_zone);
    if changes.is_empty() || p.x < x - 4.0 || p.x > x + 8.0 || p.y < rect.top() || p.y > rect.bottom() {
        return None;
    }
    let fy = gap.flat(p.y - rect.top() + scroll_y) / line_h;
    let row = fy.floor().max(0.0) as usize;
    let line = doc.vrow_to_line(row.min(doc.visible_vrows().saturating_sub(1))).0;
    // Les blocs pleins d'abord, puis un triangle proche de la frontière de lignes.
    if let Some(i) = changes.iter().position(|c| c.kind != tenet_core::diff::ChangeKind::Deleted && c.lines.contains(&line)) {
        return Some(i);
    }
    let boundary = fy.round() as usize;
    if (fy - fy.round()).abs() < 0.35 {
        let (bl, sub) = doc.vrow_to_line(boundary.min(doc.visible_vrows()));
        if sub != 0 && boundary < doc.visible_vrows() {
            return None;
        }
        let bl = if boundary >= doc.visible_vrows() { doc.len_lines() } else { bl };
        return changes.iter().position(|c| c.kind == tenet_core::diff::ChangeKind::Deleted && c.lines.start == bl);
    }
    None
}

/// Les requêtes SQL sur plusieurs lignes parmi les lignes affichées. Une ligne continue la précédente quand la chaîne SQL va jusqu'au bout de l'une et
/// reprend au début de l'autre.
struct SqlBlock {
    /// La ligne qui ouvre la chaîne (porte l'étiquette), si elle est affichée.
    open: Option<usize>,
    /// Premier et dernier indices (dans `lines`) longés par le trait.
    first: usize,
    last: usize,
    /// Colonne visuelle du texte le plus à gauche.
    col: usize,
}

fn sql_blocks(doc: &Document, lines: &[usize], spans_of: &dyn Fn(usize) -> Option<Vec<(usize, usize, Highlight)>>) -> Vec<SqlBlock> {
    let continues = |a: usize, b: usize| -> Option<bool> {
        let sa = spans_of(a)?;
        let sb = spans_of(b)?;
        let end_sql = sa.last().is_some_and(|s| s.2.is_sql() && s.1 >= doc.line_len(a));
        let start_sql = sb.first().is_some_and(|s| s.2.is_sql() && s.0 == 0);
        Some(end_sql && start_sql)
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let mut j = i;
        while j + 1 < lines.len() && lines[j + 1] == lines[j] + 1 && continues(lines[j], lines[j + 1]) == Some(true) {
            j += 1;
        }
        // Commencée plus haut, hors de l'écran ?
        let started_above = i == 0 && lines[0] > 0 && continues(lines[0] - 1, lines[0]) == Some(true);
        if j > i || started_above {
            // Le trait longe la requête elle-même : ni la ligne qui ouvre la chaîne (`$sql = "`),
            // ni celle qui ne fait que la fermer (`";`, `SQL;`).
            let first = if started_above { i } else { i + 1 };
            let closing = |l: usize| {
                let t = doc.line_text(l);
                let t = t.trim();
                t.len() <= 12 && t.trim_start_matches(|c: char| c.is_ascii_uppercase() || c == '_').chars().all(|c| matches!(c, '"' | '\'' | '`' | ';' | ')' | ',' | ' '))
            };
            let last = if j > first && closing(lines[j]) { j - 1 } else { j };
            if last >= first {
                let col = (first..=last)
                    .filter_map(|k| {
                        let t = doc.line_text(lines[k]);
                        let c = t.chars().take_while(|c| c.is_whitespace()).count();
                        (c < t.trim_end_matches(['\n', '\r']).chars().count()).then(|| doc.visual_col(lines[k], c))
                    })
                    .min()
                    .unwrap_or(0);
                out.push(SqlBlock { open: (!started_above).then_some(i), first, last, col });
            }
        }
        i = j + 1;
    }
    out
}

/// Dégradé vertical dans `r`.
fn vgradient(p: &egui::Painter, r: Rect, top: Color32, bottom: Color32) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(r.left_top(), top);
    mesh.colored_vertex(r.right_top(), top);
    mesh.colored_vertex(r.left_bottom(), bottom);
    mesh.colored_vertex(r.right_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    p.add(mesh);
}

/// Ligne ondulée sous un diagnostic.
/// Le soulignement discret des avertissements faibles : des points espacés, sans ondulation.
pub(crate) fn dotted(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    let color = crate::widgets::alpha(color, 0.75);
    let mut x = x0 + 0.5;
    while x < x1 {
        painter.rect_filled(Rect::from_min_size(pos2(x, y - 0.5), vec2(1.0, 1.0)), CornerRadius::ZERO, color);
        x += 3.0;
    }
}

pub(crate) fn wavy(painter: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    if x1 <= x0 {
        return;
    }
    let step = 2.0;
    let mut pts = Vec::with_capacity(((x1 - x0) / step) as usize + 2);
    let mut x = x0;
    let mut up = true;
    while x <= x1 {
        pts.push(pos2(x, if up { y - 1.2 } else { y + 1.2 }));
        x += step;
        up = !up;
    }
    painter.add(Shape::line(pts, Stroke::new(1.0, color)));
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

impl EditorView {
    /// La vue d'un extrait de multibuffer (voir `embedded`) : elle ne prend pas le clavier
    /// d'elle-même.
    pub fn embedded() -> Self {
        Self { embedded: true, want_focus: false, external_highlights: true, ..Default::default() }
    }

    /// Coloration fournie pour la version `version` du document (ligne → tranches).
    pub fn set_highlights(&mut self, version: u64, lines: HashMap<usize, Vec<(usize, usize, Highlight)>>) {
        self.highlights = (version, lines);
    }

    pub fn reveal(&mut self) {
        self.reveal_cursor = true;
    }

    /// L'espace de l'encart, sous la ligne où `Document::pin` se trouve maintenant.
    fn place_gap(&mut self, doc: &Document, m: &Metrics) -> Gap {
        self.gap = match (self.inset, doc.pin) {
            (Some(h), Some(p)) => {
                let line = doc.line_of(p.min(doc.rope.len_chars()));
                Gap { at: (doc.line_to_vrow(line) + doc.line_rows(line)) as f32 * m.line_h, h }
            }
            _ => Gap::default(),
        };
        self.gap
    }

    /// Défilement retrouvé (session) : sans animation, sans ramener le curseur.
    pub fn restore_scroll(&mut self, y: f32) {
        self.scroll.y = y.max(0.0);
        self.target.y = y.max(0.0);
        self.reveal_cursor = false;
    }

    #[cfg(test)]
    pub fn line_height(&self) -> f32 {
        self.line_h
    }

    #[cfg(test)]
    pub fn scroll_x(&self) -> f32 {
        self.target.x
    }

    pub fn scroll_y(&self) -> f32 {
        self.target.y
    }

    /// Échap n'a rien à faire dans l'éditeur (pas de complétion, de bulle, de suggestion ni de
    /// curseurs multiples) : il peut fermer la barre de recherche.
    pub fn escape_is_free(&self, doc: &Document) -> bool {
        self.had_focus && self.completion.is_none() && self.ghost.is_none() && self.doc_popup.is_none() && self.param_popup.is_none() && doc.sels.len() == 1
    }

    /// Une entrée clavier reçue en commun avec d'autres extraits (curseurs multiples d'un
    /// multibuffer) : ni complétion ni modèles, qui n'ont de sens que pour un seul curseur.
    /// Vrai si l'entrée a servi.
    pub fn shared_event(&mut self, ui: &Ui, doc: &mut Document, event: &Event) -> bool {
        use crate::commands::Cmd;
        if let Event::Key { key, pressed: true, modifiers, .. } = event {
            match crate::keymap::current().editor_command(*key, *modifiers) {
                Some(Cmd::Complete | Cmd::EmmetExpand | Cmd::HttpRun) => return true,
                None if *key == Key::Tab => {
                    doc.indent(modifiers.shift);
                    return true;
                }
                _ => {}
            }
        }
        let used = self.handle_event(ui, doc, event).0;
        self.close_popups();
        used
    }

    pub fn close_popups(&mut self) {
        self.completion = None;
        self.ghost = None;
    }

    /// Le clavier est parti ailleurs, sans que cette vue ait été dessinée depuis.
    pub fn blur(&mut self) {
        self.had_focus = false;
        self.want_focus = false;
    }

    /// L'éditeur avait le clavier à la dernière image.
    pub fn has_focus(&self) -> bool {
        self.had_focus
    }

    pub fn focus(&mut self) {
        self.want_focus = true;
    }

    /// Coloration des lignes demandées, gardée tant que le document ne change pas. Les lignes
    /// manquantes sont colorées par séries contiguës, avec de la marge pour le défilement.
    fn ensure_highlights(&mut self, doc: &Document, lines: &[usize]) {
        // Après une modification, seules les lignes affichées sont colorées (comme Zed, qui ne
        // colore que les rangées visibles) : la marge de 30 lignes de part et d'autre, utile au
        // défilement, doublait le coût de chaque frappe. Elle revient au premier défilement.
        let mut margin = 30;
        if self.highlights.0 != doc.version() {
            if self.external_highlights {
                // Gardée jusqu'à la prochaine fournie (l'image suivante) : pas de clignotement.
                self.highlights.0 = doc.version();
            } else {
                self.highlights = (doc.version(), HashMap::new());
            }
            margin = 0;
        }
        let missing: Vec<usize> = lines.iter().copied().filter(|l| !self.highlights.1.contains_key(l)).collect();
        let mut i = 0;
        while i < missing.len() {
            let start = missing[i];
            let mut end = start;
            while i + 1 < missing.len() && missing[i + 1] == end + 1 {
                i += 1;
                end = missing[i];
            }
            i += 1;
            let from = start.saturating_sub(margin);
            let to = (end + 1 + margin).min(doc.len_lines());
            // Les lignes très longues sont colorées à part, partie visible seulement
            // (long_spans) : les séries s'arrêtent à elles.
            let mut a = from;
            while a < to {
                let mut b = a;
                while b < to && doc.line_len(b) <= LONG_LINE {
                    b += 1;
                }
                if b > a {
                    let mut lines = doc.highlight_lines(a..b);
                    if self.rainbow {
                        doc.rainbow_brackets(a..b, &mut lines);
                    }
                    for (k, spans) in lines.into_iter().enumerate() {
                        self.highlights.1.entry(a + k).or_insert(spans);
                    }
                }
                a = b + 1;
            }
        }
    }

    /// Coloration de la fenêtre affichée d'une ligne très longue (colonnes de la ligne).
    fn long_spans(&mut self, doc: &Document, line: usize, w: &Window) -> &[(usize, usize, Highlight)] {
        if self.long_highlights.0 != doc.version() || self.long_highlights.1.len() > 256 {
            self.long_highlights = (doc.version(), HashMap::new());
        }
        self.long_highlights.1.entry((line, w.c0, w.c1)).or_insert_with(|| doc.highlight_cols(line, w.c0..w.c1))
    }

    /// Les occurrences visibles du nom sous le curseur (au moins deux), hors chaînes et
    /// commentaires ; une occurrence est une écriture si une affectation la suit.
    /// `wins` : la fenêtre de chaque ligne très longue (seule sa partie visible est parcourue).
    fn usages(&self, doc: &Document, lines: &[usize], wins: &[Option<Window>]) -> HashMap<usize, Vec<Usage>> {
        let mut out = HashMap::new();
        let sel = doc.primary();
        if !sel.is_empty() || doc.sels.len() > 1 {
            return out;
        }
        let Some(w) = doc.word_at_most(sel.head, 80) else { return out };
        if w.end <= w.start {
            return out;
        }
        let word: Vec<char> = doc.rope.slice(w.clone()).chars().collect();
        // Une seule lettre compte aussi (`d`, `i` d'une boucle) ; un `$` seul, non.
        if word[..] == ['$'] || !(word[0].is_alphabetic() || word[0] == '_' || word[0] == '$') {
            return out;
        }
        let skip = |line: usize, col: usize| {
            self.highlights.1.get(&line).and_then(|sp| sp.iter().find(|s| s.0 <= col && col < s.1)).is_some_and(|s| {
                matches!(s.2, Highlight::String | Highlight::Comment | Highlight::Keyword | Highlight::Number | Highlight::SqlString | Highlight::SqlKeyword | Highlight::Tag | Highlight::HtmlAttribute | Highlight::HtmlValue)
            })
        };
        let (cl, cc) = doc.line_col(w.start);
        if skip(cl, cc) {
            return out;
        }
        // Une variable PHP n'existe que dans sa fonction : les homonymes ailleurs sont d'autres
        // variables.
        let scope = (word[0] == '$' && word[..] != ['$', 't', 'h', 'i', 's'])
            .then(|| doc.outline_cached())
            .flatten()
            .and_then(|items| items.iter().filter(|i| i.kind != tenet_core::outline::ItemKind::Class && i.top_line <= cl && cl <= i.end_line).max_by_key(|i| i.top_line).map(|i| (i.top_line, i.end_line)));
        let mut count = 0;
        for (i, &line) in lines.iter().enumerate() {
            if scope.is_some_and(|(a, b)| line < a || line > b) {
                continue;
            }
            // Ligne très longue : sa fenêtre seulement (colonnes décalées de `c0`).
            let c0 = wins.get(i).copied().flatten().map_or(0, |w| w.c0);
            let text: Vec<char> = match wins.get(i).copied().flatten() {
                Some(w) => doc.line_slice(line, w.c0..w.c1).chars().collect(),
                None => doc.line_text(line).chars().collect(),
            };
            let mut found = Vec::new();
            let mut k = 0;
            while k + word.len() <= text.len() {
                if text[k..k + word.len()] == word[..]
                    && (k == 0 || !is_word_char(text[k - 1]) || word[0] == '$' && text[k - 1] != '$')
                    && text.get(k + word.len()).is_none_or(|&c| !is_word_char(c))
                    && !skip(line, c0 + k)
                {
                    // Ce qui suit (après les espaces) et ce qui précède (avant les espaces) :
                    // quelques caractères suffisent aux tests ci-dessous.
                    let mut j = k + word.len();
                    while j < text.len() && text[j].is_whitespace() {
                        j += 1;
                    }
                    let after: String = text[j..(j + 4).min(text.len())].iter().collect();
                    let after = after.as_str();
                    let mut j = k;
                    while j > 0 && text[j - 1].is_whitespace() {
                        j -= 1;
                    }
                    let before: String = text[j.saturating_sub(8)..j].iter().collect();
                    let before = before.as_str();
                    let write = (after.starts_with('=') && !after.starts_with("==") && !after.starts_with("=>"))
                        || ["+=", "-=", "*=", "/=", ".=", "%=", "??=", "||=", "&&=", "|=", "&=", "^=", "<<=", ">>=", "**=", "++", "--"].iter().any(|op| after.starts_with(op))
                        || before.ends_with("++")
                        || before.ends_with("--")
                        || before.ends_with(" as")
                        || ["let", "const", "var"].iter().any(|kw| before.ends_with(kw) && before[..before.len() - kw.len()].chars().last().is_none_or(|c| !is_word_char(c)));
                    found.push((c0 + k, c0 + k + word.len(), write));
                    k += word.len();
                } else {
                    k += 1;
                }
            }
            if !found.is_empty() {
                count += found.len();
                out.insert(line, found);
            }
        }
        if count < 2 {
            out.clear();
        }
        out
    }

    /// Indications (noms de paramètres) d'une ligne. Avec le retour à la ligne, une ligne
    /// qu'elles feraient déborder n'en a pas : les coupures ne comptent que le texte.
    fn line_inlays(&self, doc: &Document, line: usize, text: &str) -> Vec<(usize, String)> {
        let list = self.inlays.3.get(&line).map_or(&[][..], |v| v.as_slice());
        // Pastilles des couleurs CSS : une place réservée devant chaque couleur.
        let spans = self.highlights.1.get(&line).map_or(&[][..], |v| v.as_slice());
        let colors = css_colors(doc.language, text, spans);
        let mut list: Vec<(usize, String)> = list.to_vec();
        if !colors.is_empty() {
            list.extend(colors.into_iter().map(|(col, _)| (col, COLOR_INLAY.to_string())));
            list.sort_by_key(|x| x.0);
        }
        if let Some(width) = doc.wrap_width()
            && !list.is_empty()
        {
            let extra: usize = list.iter().map(|(_, l)| l.chars().count()).sum();
            if doc.line_rows(line) > 1 || doc.visual_col(line, doc.line_len(line)) + extra > width {
                return Vec::new();
            }
        }
        list
    }

    /// Ligne et rangée affichée (dans la ligne) sous une ordonnée de l'écran.
    fn line_at_y(&self, doc: &Document, m: &Metrics, top: f32, y: f32) -> (usize, usize) {
        let mut row = (self.gap.flat(y - top + self.scroll.y) / m.line_h).floor().max(0.0) as usize;
        // Les lignes de la proposition de l'IA décalent celles qui suivent.
        if let Some(g) = &self.ghost {
            let gl = doc.line_of(g.pos);
            let (gr, n) = (doc.line_to_vrow(gl) + doc.line_rows(gl) - 1, g.text.matches('\n').count());
            if row > gr {
                row = if row <= gr + n { gr } else { row - n };
            }
        }
        doc.vrow_to_line(row.min(doc.visible_vrows().saturating_sub(1)))
    }

    /// Ligne et position (caractère) sous un point de l'écran.
    fn pos_at(&self, ui: &Ui, doc: &Document, m: &Metrics, text_rect: Rect, p: Pos2) -> usize {
        let (line, k) = self.line_at_y(doc, m, text_rect.top(), p.y);
        let breaks = doc.wrap_breaks(line);
        let x = p.x - text_rect.left() - m.char_w * 0.5 + self.scroll.x;
        let len = doc.line_len(line);
        // Ligne très longue : la fenêtre autour du point seulement (comme au dessin).
        let col_guess = (x.max(0.0) / m.char_w) as usize;
        if let Some(w) = line_window(len, &breaks, col_guess..col_guess + 1, k..k + 1) {
            let text = doc.line_slice(line, w.c0..w.c1);
            let (x, k) = if breaks.starts.is_empty() { (x - w.c0 as f32 * m.char_w, 0) } else { (x, k - w.k0) };
            let local: Vec<usize> = breaks.starts.iter().filter(|&&b| b > w.c0 && b < w.c1).map(|&b| b - w.c0).collect();
            let wrap = (!local.is_empty()).then_some((local.as_slice(), breaks.indent, m.line_h));
            let lead = if w.k0 > 0 { breaks.indent as f32 * m.char_w } else { 0.0 };
            let laid = layout_line_ex(ui, m, &text, &[], &LineExtras { wrap, lead, ..Default::default() });
            let mut dcol = laid.galley.cursor_from_pos(vec2(x.max(0.0), (k as f32 + 0.5) * m.line_h)).index.0;
            if let Some(&(start, _)) = laid.rows.get(k) {
                dcol = dcol.max(start);
            }
            return doc.line_start(line) + (w.c0 + from_display(&laid.map, dcol)).min(len);
        }
        let text = doc.line_text(line);
        let inlays = self.line_inlays(doc, line, &text);
        let inlays = &inlays[..];
        let wrap = (!breaks.starts.is_empty()).then_some((breaks.starts.as_slice(), breaks.indent, m.line_h));
        let laid = layout_line_ex(ui, m, &text, &[], &LineExtras { inlays, wrap, ..Default::default() });
        let mut dcol = laid.galley.cursor_from_pos(vec2(x.max(0.0), (k as f32 + 0.5) * m.line_h)).index.0;
        // Dans le retrait d'une rangée suivante : son premier caractère.
        if let Some(&(start, _)) = laid.rows.get(k) {
            dcol = dcol.max(start);
        }
        doc.line_start(line) + from_display(&laid.map, dcol).min(len)
    }

    /// Ligne et colonne visuelle sous un point, au-delà de la fin de la ligne comprise (pour la
    /// sélection en colonne).
    fn column_at(&self, ui: &Ui, doc: &Document, m: &Metrics, text_rect: Rect, p: Pos2) -> (usize, usize) {
        let pos = self.pos_at(ui, doc, m, text_rect, p);
        let (line, col) = doc.line_col(pos);
        let vcol = doc.visual_col(line, col);
        if col < doc.line_len(line) || doc.line_rows(line) > 1 {
            return (line, vcol);
        }
        // Après la fin : autant de colonnes que la souris en est loin.
        let end_x = text_rect.left() + m.char_w * 0.5 - self.scroll.x + vcol as f32 * m.char_w;
        let extra = ((p.x - end_x) / m.char_w).round().max(0.0) as usize;
        (line, vcol + extra)
    }

    /// La cible du défilement (le banc attend que l'animation l'atteigne).
    #[cfg(test)]
    pub(crate) fn scroll_target(&self) -> Vec2 {
        self.target
    }

    fn scroll_to(&mut self, y: f32, animate: bool) {
        self.target.y = y;
        if !animate {
            self.scroll.y = y;
        }
    }

    /// Marques sémantiques de la version affichée. Un petit fichier est analysé tout de suite ;
    /// un gros (des dizaines de ms : tout l'arbre est parcouru) sur un autre fil, les marques
    /// précédentes restant affichées en attendant : la frappe et l'ouverture n'attendent pas.
    fn update_marks(&mut self, ctx: &egui::Context, doc: &mut Document) {
        if doc.rope.len_bytes() < ASYNC_MARKS_BYTES {
            self.marks = (doc.version(), Arc::new(doc.local_marks().clone()));
            self.marks_job = None;
            return;
        }
        if let Some((v, slot)) = &self.marks_job {
            let Some(marks) = slot.lock().unwrap().take() else { return };
            if *v == doc.version() {
                self.marks = (*v, Arc::new(marks));
            }
            self.marks_job = None;
            if self.marks.0 == doc.version() {
                return;
            }
        }
        let slot: MarksSlot = Default::default();
        let (out, ctx, snap) = (slot.clone(), ctx.clone(), doc.snapshot());
        std::thread::spawn(move || {
            let marks = snap.local_marks();
            *out.lock().unwrap() = Some(marks);
            // Adoptées dans `show`, avant le dessin du texte : une image suffit.
            crate::platform::wake_once(&ctx);
        });
        self.marks_job = Some((doc.version(), slot));
    }

    pub fn show(&mut self, ui: &mut Ui, doc: &mut Document, m: &Metrics, opts: &ViewOptions) {
        let started = Instant::now();
        let mut sp = crate::prof::Frame::new();
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let blame_w = if opts.blame.is_some() { (16.0 * m.char_w * 0.82).round() + 10.0 } else { 0.0 };
        let run_w = if opts.run_lines.is_empty() && opts.tests.is_empty() && opts.revert_lines.is_empty() { 0.0 } else { (m.char_w * 2.2).round() };
        let mark_w = if opts.inherit.is_empty() { 0.0 } else { (m.char_w * 2.6).round().max(22.0) };
        let gl = GutterLayout::new(doc.len_lines().max(self.gutter_lines), m.char_w, m.font.size, m.line_h, blame_w, run_w, mark_w);
        let gutter_w = gl.width;
        let content_w = (self.max_width + m.char_w * 8.0).max(0.0);
        // Retour à la ligne : pas de défilement horizontal ; les lignes se coupent au bord
        // (les rangées ne sont calculées qu'au changement de largeur ou de texte).
        // Mode simplifié (fichier minifié…) : toujours coupé, à 120 colonnes au plus, comme un
        // affichage d'octets ; l'affichage seul, le texte n'est pas touché.
        let wrapping = self.soft_wrap || doc.simplified.is_some();
        // Minimap : entre le texte et la barre de défilement (jamais plus du tiers de la place).
        let mm_w = opts.minimap.filter(|_| !self.embedded).map_or(0.0, |(w, _)| w.clamp(40.0, 400.0).min((full.width() - gutter_w) / 3.0).max(0.0).round());
        let side_w = SCROLLBAR_W + mm_w;
        let hbar = !self.embedded && !wrapping && content_w > full.width() - gutter_w - side_w;
        let wrap_cols = ((full.width() - gutter_w - side_w - m.char_w * 2.5) / m.char_w).floor().max(0.0) as usize;
        let wrap_cols = if doc.simplified.is_some() { wrap_cols.clamp(20, 120) } else { wrap_cols };
        doc.set_wrap(wrapping.then_some(wrap_cols.max(20)));
        if wrapping {
            self.scroll.x = 0.0;
            self.target.x = 0.0;
        }
        let rect = Rect::from_min_max(full.min, pos2(full.right() - side_w, full.bottom() - if hbar { SCROLLBAR_W * 0.7 } else { 0.0 }));
        let mm_rect = Rect::from_min_max(pos2(rect.right(), full.top()), pos2(full.right() - SCROLLBAR_W, rect.bottom()));
        self.minimap_rect = if mm_w > 0.0 { mm_rect } else { Rect::NOTHING };
        let response = ui.interact(rect, ui.scope_id().with("editor"), Sense::click_and_drag());
        let id = response.id;
        // Débogueur : la colonne des signets et les numéros de ligne reçoivent les points
        // d'arrêt (clic : poser / retirer ; clic droit : leur menu).
        let bp_zone = Rect::from_min_max(pos2(rect.left() + gl.bookmark.0 - 2.0, rect.top()), pos2(rect.left() + gl.num_right + 3.0, rect.bottom()));
        let scroll_y = self.scroll.y;
        let gap = self.place_gap(doc, m);
        let line_at = |doc: &Document, y: f32| doc.vrow_to_line(((gap.flat(y - rect.top() + scroll_y) / m.line_h).floor().max(0.0) as usize).min(doc.visible_vrows().saturating_sub(1))).0;
        let bp_right_click = opts.debuggable && !opts.blocked && response.secondary_clicked() && response.interact_pointer_pos().is_some_and(|p| bp_zone.contains(p));
        if bp_right_click && let Some(p) = response.interact_pointer_pos() {
            self.breakpoint_menu = Some((line_at(doc, p.y), p));
        }
        // Clic droit : édition, actions et demandes à l'IA locale.
        if !opts.blocked && !bp_right_click {
            if response.secondary_clicked()
                && let Some(p) = response.interact_pointer_pos()
            {
                let text_left = rect.left() + gl.width;
                self.menu_pos = (p.x >= text_left).then(|| self.pos_at(ui, doc, m, Rect::from_min_max(pos2(text_left, rect.top()), rect.max), p));
            }
            response.context_menu(|ui| {
                use crate::commands::{Cmd, entry};
                ui.set_min_width(240.0);
                let debug: &[Option<Cmd>] = if opts.debugging { &[None, Some(Cmd::DebugRunToCursor), Some(Cmd::DebugEvaluate), Some(Cmd::DebugAddWatch)] } else { &[] };
                for c in [Some(Cmd::Cut), Some(Cmd::Copy), Some(Cmd::Paste), None, Some(Cmd::ShowIntentions), None, Some(Cmd::AiExplain), Some(Cmd::AiFixSelection), Some(Cmd::AiSecurity), Some(Cmd::AgentAsk)].into_iter().chain(debug.iter().copied()) {
                    match c {
                        None => {
                            ui.separator();
                        }
                        Some(c) => {
                            let e = entry(c);
                            if ui.add(egui::Button::new(e.label()).shortcut_text(crate::i18n::shortcut(e.keys()))).clicked() {
                                self.menu_request = Some(c);
                                ui.close();
                            }
                        }
                    }
                }
            });
        }
        let text_rect = Rect::from_min_max(pos2(rect.left() + gutter_w, rect.top()), rect.max);
        #[cfg(test)]
        {
            self.line_h = m.line_h;
            self.spots = (text_rect.min + vec2(30.0, 8.0), pos2(rect.right() - 4.0, full.bottom() + 8.0));
        }
        let gutter = Rect::from_min_max(rect.min, pos2(text_rect.left(), rect.bottom()));
        let fold_zone = Rect::from_min_max(pos2(gutter.left() + gl.fold_left, gutter.top()), gutter.max);
        let run_zone = Rect::from_min_max(pos2(gutter.left() + blame_w, gutter.top()), pos2(gutter.left() + blame_w + run_w, gutter.bottom()));
        // Marques d'héritage : entre les numéros de ligne et la barre git.
        let mark_zone = Rect::from_min_max(pos2(gutter.left() + gl.mark_left, gutter.top()), pos2(gutter.left() + gl.mark_left + mark_w, gutter.bottom()));
        self.page_lines = ((rect.height() / m.line_h) as usize).saturating_sub(2).max(1);
        // Une fenêtre (sélecteur, menu…) est ouverte : pas de survol ni de clic dans l'éditeur.
        let hover_p = if opts.blocked { None } else { response.hover_pos().filter(|p| ui.ctx().layer_id_at(*p).is_none_or(|l| l == ui.layer_id())) };
        // Les lignes collées (dessinées à l'image précédente) couvrent le code : pas de survol
        // du code dessous ; un clic y mène à la ligne.
        let sticky_hits = std::mem::take(&mut self.sticky_hits);
        let sticky_at = |p: Pos2| sticky_hits.iter().find(|h| h.0.contains(p)).map(|h| (h.1, h.2));
        let over_sticky = hover_p.and_then(sticky_at);
        let hover_p = hover_p.filter(|_| over_sticky.is_none());
        if over_sticky.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if opts.blocked && self.doc_popup.as_ref().is_some_and(|d| d.hover) {
            self.doc_popup = None;
        }
        let pointer_in_text = hover_p.is_some_and(|p| text_rect.contains(p));

        // ---- bulles : Échap ferme la documentation, puis l'aide aux paramètres.
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            self.ai_stop = true;
        }
        if (self.doc_popup.is_some() || self.param_popup.is_some()) && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.doc_popup.take().is_none()
                && let Some(p) = self.param_popup.take()
            {
                self.param_dismissed = p.arg.map(|_| p.anchor);
            }
        }
        crate::prof::mark(&mut sp, "bulles");
        // ---- survol : la documentation du nom sous la souris, après un court arrêt.
        let pointer = hover_p.filter(|p| text_rect.contains(*p));
        let over_doc = ui.ctx().pointer_hover_pos().is_some_and(|p| self.doc_rect.expand(6.0).contains(p) || opts.debug_card.expand(6.0).contains(p));
        // Ctrl + survol (comme IntelliJ) : le nom se souligne et sa forme courte vient vite,
        // même sans la documentation au survol. Ctrl lâché, elle s'en va (le survol simple
        // reprend son délai).
        let ctrl = ui.input(|i| i.modifiers.command && !i.modifiers.shift && !i.modifiers.alt);
        if !ctrl && self.doc_popup.as_ref().is_some_and(|d| d.hover && d.short) {
            self.doc_popup = None;
            self.hover = None;
        }
        self.link_word = None;
        // Avec Maj, le clic montre la déclaration sur place : le nom se souligne aussi.
        let link = ctrl || (!self.embedded && ui.input(|i| i.modifiers.command && i.modifiers.shift && !i.modifiers.alt));
        if (opts.hover_docs || opts.debug_hover || link) && !over_doc {
            let buttons = ui.input(|i| i.pointer.any_down());
            match pointer.filter(|_| !buttons) {
                Some(p) => {
                    let pos = self.pos_at(ui, doc, m, text_rect, p);
                    let word = doc.word_at_most(pos, 256);
                    if link {
                        self.link_word = word.clone().filter(|w| !w.is_empty() && doc.rope.get_char(w.start).is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$'));
                    }
                    let same_word = self.hover.is_some_and(|(h, _, _)| doc.word_at_most(h, 256) == word);
                    if !same_word {
                        self.hover = Some((pos, Instant::now(), false));
                        if self.doc_popup.as_ref().is_some_and(|d| d.hover) {
                            self.doc_popup = None;
                        }
                    }
                    // Une bulle de diagnostic est ouverte : la documentation ne vient pas la recouvrir.
                    if self.diag_card_shown && self.doc_popup.as_ref().is_some_and(|d| d.hover) {
                        self.doc_popup = None;
                    }
                    if let Some((h, since, asked)) = &mut self.hover
                        && !*asked
                    {
                        let wait = Duration::from_millis(if ctrl { 150 } else { 450 });
                        let left = wait.saturating_sub(since.elapsed());
                        if !left.is_zero() {
                            // Même sous une bulle de diagnostic : c'est celle de l'image
                            // précédente, la souris vient peut-être de la quitter.
                            ui.ctx().request_repaint_after(left);
                        } else if !self.diag_card_shown || opts.debug_hover {
                            *asked = true;
                            self.hover_request = Some((*h, ctrl));
                        }
                    }
                }
                None => {
                    self.hover = None;
                    if self.doc_popup.as_ref().is_some_and(|d| d.hover) {
                        self.doc_popup = None;
                    }
                }
            }
        }
        if pointer_in_text {
            ui.ctx().set_cursor_icon(if ui.input(|i| i.modifiers.command) { egui::CursorIcon::PointingHand } else { egui::CursorIcon::Text });
        }

        crate::prof::mark(&mut sp, "survol");
        // ---- molette : lignes (molette) animées, points (pavé tactile) directs, Ctrl = zoom
        // Un cran de molette reçu à cette image : l'animation ne garde pas plus d'un cran de
        // retard (voir plus bas).
        let mut wheel_notch: Option<f32> = None;
        // Sur une bulle qui dépasse : la molette fait défiler la bulle, pas le texte.
        let hover = ui.ctx().pointer_hover_pos();
        let bubble = if hover.is_some_and(|p| self.doc_rect.contains(p)) && self.doc_scroll.2 > 0.0 {
            Some(&mut self.doc_scroll)
        } else if hover.is_some_and(|p| self.param_rect.contains(p)) && self.param_scroll.2 > 0.0 {
            Some(&mut self.param_scroll)
        } else {
            None
        };
        if let Some(sc) = bubble {
            let dy: f32 = ui.input(|i| {
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        Event::MouseWheel { unit, delta, modifiers, .. } if !modifiers.command => Some(match unit {
                            egui::MouseWheelUnit::Line => delta.y * 3.0 * m.line_h,
                            egui::MouseWheelUnit::Point => delta.y,
                            egui::MouseWheelUnit::Page => delta.y * 300.0,
                        }),
                        _ => None,
                    })
                    .sum()
            });
            if dy != 0.0 {
                sc.1 = (sc.1 - dy).clamp(0.0, sc.2);
                ui.ctx().request_repaint();
            }
        } else if ui.rect_contains_pointer(full) {
            let events = ui.input(|i| i.events.clone());
            for e in events {
                if let Event::MouseWheel { unit, delta, modifiers, phase, .. } = e {
                    if modifiers.command {
                        self.zoom_request += crate::widgets::zoom_steps(&mut self.zoom_acc, unit, delta.y);
                        continue;
                    }
                    let delta = if modifiers.shift { vec2(delta.y, delta.x) } else { delta };
                    match unit {
                        egui::MouseWheelUnit::Line => {
                            self.target -= delta * opts.wheel_lines * m.line_h;
                            wheel_notch = Some(opts.wheel_lines * m.line_h);
                            if !opts.smooth_scroll {
                                self.scroll = self.target;
                            }
                        }
                        egui::MouseWheelUnit::Point => {
                            // Pavé tactile : direct, accéléré ; au lâcher (phase End), l'élan
                            // continue avec la vitesse du geste, comme GTK ou macOS.
                            let d = delta * opts.trackpad_speed;
                            self.target -= d;
                            self.scroll -= d;
                            let now = Instant::now();
                            match phase {
                                egui::TouchPhase::Start => {
                                    self.pad_velocity = Vec2::ZERO;
                                    self.pad_coast = Vec2::ZERO;
                                }
                                egui::TouchPhase::Move => {
                                    self.pad_coast = Vec2::ZERO;
                                    if let Some(last) = self.pad_last {
                                        let dt = now.duration_since(last).as_secs_f32().clamp(0.004, 0.1);
                                        self.pad_velocity = self.pad_velocity * 0.6 + (d / dt) * 0.4;
                                    }
                                }
                                egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                                    let fresh = self.pad_last.is_some_and(|l| now.duration_since(l).as_secs_f32() < 0.06);
                                    if opts.trackpad_inertia && fresh && self.pad_velocity.length() > 120.0 {
                                        self.pad_coast = self.pad_velocity;
                                    }
                                    self.pad_velocity = Vec2::ZERO;
                                }
                            }
                            self.pad_last = Some(now);
                        }
                        egui::MouseWheelUnit::Page => {
                            self.target.y -= delta.y * rect.height();
                        }
                    }
                }
            }
        }

        crate::prof::mark(&mut sp, "molette");
        // ---- souris dans le texte et la marge
        let (mut pressed, modifiers, pointer) = ui.input(|i| (i.pointer.primary_pressed() && !opts.blocked, i.modifiers, i.pointer.interact_pos()));
        // Le lien de la documentation vers le manuel : ouvert dans le navigateur, le clic
        // n'est pas pour le texte dessous.
        if pressed
            && let Some((r, url)) = &self.doc_link
            && pointer.is_some_and(|p| r.contains(p))
        {
            let _ = crate::platform::open_url(url);
            self.doc_popup = None;
            self.doc_link = None;
            pressed = false;
        }
        // Une pastille de couleur (dessinée à l'image précédente) : l'appui ouvre le sélecteur.
        if pressed
            && self.color_pick.is_none()
            && let Some(p) = pointer
            && let Some(&(r, line, col)) = self.color_hits.iter().find(|h| h.0.contains(p))
            && let Some((_, len, color)) = color_spans(&doc.line_text(line)).into_iter().find(|s| s.0 == col)
        {
            self.color_pick = Some(ColorPick { line, col, len, wheel: crate::colorwheel::Wheel::new(color), swatch: r, area: None });
            pressed = false;
        }
        // L'étoile de l'IA (dessinée à l'image précédente) : l'appui est pour elle, il ne doit
        // pas poser le curseur, ce qui effacerait la sélection qu'elle doit envoyer à l'agent.
        if pressed
            && let Some(r) = self.spark_rect
            && pointer.is_some_and(|p| r.contains(p))
        {
            self.agent_request = true;
            pressed = false;
        }
        let mut gutter_click = false;
        // Un clic sur une fenêtre posée au-dessus de l'éditeur (barre de recherche, popup…)
        // n'est pas pour lui.
        let layer = ui.layer_id();
        let on_top = |p: &egui::Pos2| ui.ctx().layer_id_at(*p).is_none_or(|l| l == layer);
        let sticky_press = if pressed { pointer.filter(|p| rect.contains(*p) && on_top(p)).and_then(sticky_at) } else { None };
        if let Some((line, i)) = sticky_press {
            // Clic sur une ligne collée : le curseur au début de son code, la ligne juste sous
            // les en-têtes qui restent collés au-dessus d'elle.
            gutter_click = true;
            if !ui.memory(|mem| mem.has_focus(id)) {
                ui.memory_mut(|mem| mem.request_focus(id));
            }
            self.completion = None;
            let text = doc.line_text(line);
            let lead = text.chars().take_while(|c| c.is_whitespace() && *c != '\n').count();
            doc.set_cursor(doc.line_start(line) + lead, false);
            self.drag_anchor = None;
            let y = gap.top(doc.line_to_vrow(line) as f32 * m.line_h) - i as f32 * m.line_h;
            self.scroll_to(y.max(0.0), opts.smooth_scroll);
        }
        if pressed && sticky_press.is_none() && let Some(p) = pointer.filter(|p| rect.contains(*p) && on_top(p)) {
            if !ui.memory(|mem| mem.has_focus(id)) {
                ui.memory_mut(|mem| mem.request_focus(id));
            }
            self.completion = None;
            let git_hit = git_change_at(doc, opts.git_changes, p, rect, fold_zone, m.line_h, self.scroll.y, gap);
            // La ligne sous la souris, sans le décalage de la proposition (comme la gouttière).
            let click_line = doc.vrow_to_line(((gap.flat(p.y - rect.top() + self.scroll.y) / m.line_h).floor().max(0.0) as usize).min(doc.visible_vrows().saturating_sub(1))).0;
            let run_hit = run_zone.contains(p).then_some(click_line).filter(|l| opts.run_lines.contains(l) || opts.tests.iter().any(|t| t.0 == *l) || opts.revert_lines.contains(l));
            // La pastille d'un diagnostic : toute la hauteur de la ligne, un peu de marge.
            let dot_x = rect.left() + gl.diag_x;
            let diag_hit = ((p.x - dot_x).abs() <= m.char_w.max(6.0))
                .then_some(click_line)
                .filter(|&l| opts.diagnostics.iter().any(|d| d.line <= l && l <= d.end_line.max(d.line)));
            let mark_hit = (mark_w > 0.0 && mark_zone.contains(p))
                .then_some(click_line)
                .and_then(|l| opts.inherit.iter().find(|g| g.line == l))
                .map(|g| (g.line, g.up.is_some() && (g.down.is_none() || p.x < mark_zone.center().x)));
            if let Some((line, up)) = mark_hit {
                gutter_click = true;
                let row = doc.line_to_vrow(line);
                self.inherit_click = Some((line, up, pos2(p.x - 8.0, rect.top() + gap.bottom((row + 1) as f32 * m.line_h) - self.scroll.y)));
            } else if let Some(line) = run_hit {
                gutter_click = true;
                if opts.revert_lines.contains(&line) {
                    self.revert_click = Some(line);
                } else if opts.tests.iter().any(|t| t.0 == line) {
                    let row = doc.line_to_row(line);
                    self.test_click = Some((line, pos2(run_zone.left(), rect.top() + gap.bottom((row + 1) as f32 * m.line_h) - self.scroll.y)));
                } else {
                    self.http_run = Some(line);
                }
            } else if let Some(line) = diag_hit {
                gutter_click = true;
                let row = doc.line_to_vrow(line);
                self.diag_click = Some((line, pos2(dot_x - 6.0, rect.top() + gap.bottom((row + 1) as f32 * m.line_h) - self.scroll.y)));
            } else if let Some(i) = git_hit {
                gutter_click = true;
                // La fenêtre s'ouvre sous le bloc : bord bas de sa dernière ligne.
                let c = &opts.git_changes[i];
                let last = c.lines.end.max(c.lines.start + 1) - 1;
                let last = last.min(doc.len_lines().saturating_sub(1));
                let row = doc.line_to_vrow(last) + doc.line_rows(last) - 1;
                let bottom = rect.top() + gap.bottom((row + 1) as f32 * m.line_h) - self.scroll.y;
                self.git_click = Some((i, pos2(p.x, bottom)));
            } else if opts.debuggable && bp_zone.contains(p) {
                gutter_click = true;
                self.breakpoint_click = Some(click_line);
            } else if gutter.contains(p) {
                gutter_click = true;
                let line = click_line;
                if fold_zone.contains(p) && (doc.is_folded(line) || doc.fold_range(line).is_some()) {
                    doc.toggle_fold(line);
                } else {
                    let end = if line + 1 < doc.len_lines() { doc.line_start(line + 1) } else { doc.line_end(line) };
                    // Toute la ligne, curseur à son début : il reste sur la ligne cliquée.
                    doc.sels = vec![Selection::new(end, doc.line_start(line))];
                    doc.primary = 0;
                }
            } else {
                let pos = self.pos_at(ui, doc, m, text_rect, p);
                self.col_drag = None;
                if modifiers.command && !modifiers.shift {
                    doc.set_cursor(pos, false);
                    self.goto_request = Some(pos);
                    self.drag_anchor = None;
                } else if modifiers.command && modifiers.shift && !modifiers.alt && !self.embedded {
                    doc.set_cursor(pos, false);
                    self.peek_request = Some(pos);
                    self.drag_anchor = None;
                } else if modifiers.alt || self.column_mode {
                    // Alt-clic : un curseur de plus ; Alt-glisser (ou glisser en mode colonne) :
                    // une sélection rectangulaire depuis ce point.
                    self.col_drag = Some(self.column_at(ui, doc, m, text_rect, p));
                    if self.column_mode && !modifiers.alt {
                        doc.set_cursor(pos, false);
                    } else {
                        doc.toggle_cursor(pos);
                    }
                    self.drag_anchor = None;
                } else if let Some(range) = (!modifiers.shift && doc.sels.len() == 1)
                    .then(|| doc.primary().range())
                    .filter(|r| !r.is_empty() && r.start <= pos && pos < r.end)
                {
                    // Clic dans la sélection : on la saisit pour la faire glisser ; un clic sans
                    // bouger place le curseur au relâchement.
                    self.text_drag = Some(TextDrag { range, press: pos, drop: None });
                    self.drag_anchor = None;
                } else {
                    doc.set_cursor(pos, modifiers.shift);
                    self.drag_anchor = Some(doc.primary().anchor);
                }
            }
        }
        if !gutter_click && let Some(p) = pointer.filter(|p| text_rect.contains(*p)) {
            if response.double_clicked() || response.triple_clicked() {
                self.text_drag = None;
            }
            if response.double_clicked() {
                let pos = self.pos_at(ui, doc, m, text_rect, p);
                let w = doc.word_at(pos);
                doc.sels = vec![Selection::new(w.start, w.end)];
                doc.primary = 0;
                self.drag_anchor = None;
            } else if response.triple_clicked() {
                let line = doc.line_of(self.pos_at(ui, doc, m, text_rect, p));
                let end = if line + 1 < doc.len_lines() { doc.line_start(line + 1) } else { doc.line_end(line) };
                doc.sels = vec![Selection::new(doc.line_start(line), end)];
                doc.primary = 0;
            }
        }
        // Bouton du milieu : sélection en colonne, comme Alt-glisser.
        let middle_pressed = ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Middle)) && !opts.blocked;
        if middle_pressed && let Some(p) = pointer.filter(|p| text_rect.contains(*p) && on_top(p)) {
            if !ui.memory(|mem| mem.has_focus(id)) {
                ui.memory_mut(|mem| mem.request_focus(id));
            }
            self.completion = None;
            let pos = self.pos_at(ui, doc, m, text_rect, p);
            doc.set_cursor(pos, false);
            self.col_drag = Some(self.column_at(ui, doc, m, text_rect, p));
            self.drag_anchor = None;
        }
        let any_down = ui.input(|i| i.pointer.primary_down() || i.pointer.button_down(egui::PointerButton::Middle));
        if let (Some(anchor), Some(p), true) = (self.col_drag, pointer, any_down) {
            let head = self.column_at(ui, doc, m, text_rect, p);
            // Un Alt-clic garde son curseur ajouté, même si la main a tremblé : le rectangle
            // commence avec un vrai glissement (et suit ensuite la souris, même revenue).
            self.col_moved |= ui.input(|i| i.pointer.press_origin()).is_none_or(|o| o.distance(p) > 6.0);
            if self.col_moved && head != anchor {
                doc.select_column(anchor, head);
            }
            if p.y < text_rect.top() || p.y > text_rect.bottom() {
                let out = if p.y < text_rect.top() { p.y - text_rect.top() } else { p.y - text_rect.bottom() };
                let step = out.signum() * m.line_h * (1.0 + out.abs() / 30.0);
                self.target.y += step;
                self.scroll.y += step;
                ui.ctx().request_repaint();
            }
        }
        if !any_down {
            self.col_drag = None;
            self.col_moved = false;
        }
        if response.dragged()
            && let (Some(anchor), Some(p)) = (self.drag_anchor, pointer)
        {
            let pos = self.pos_at(ui, doc, m, text_rect, p);
            doc.sels = vec![Selection::new(anchor, pos)];
            doc.primary = 0;
            // Défilement automatique en sortant de la zone, d'autant plus vite qu'on s'en éloigne.
            let out = if p.y < text_rect.top() {
                p.y - text_rect.top()
            } else if p.y > text_rect.bottom() {
                p.y - text_rect.bottom()
            } else {
                0.0
            };
            if out != 0.0 {
                let step = out.signum() * m.line_h * (1.0 + out.abs() / 30.0);
                self.target.y += step;
                self.scroll.y += step;
                ui.ctx().request_repaint();
            }
        }
        // Glisser-déposer du texte sélectionné : la souris montre où il tomberait ; au
        // relâchement, il y est déplacé (copié avec Ctrl ou Alt), en une seule modification.
        if self.text_drag.is_some() && ui.input(|i| i.key_pressed(Key::Escape)) {
            self.text_drag = None;
        }
        if self.text_drag.is_some() {
            let down = ui.input(|i| i.pointer.primary_down());
            if down && response.dragged() && let Some(p) = pointer {
                let at = self.pos_at(ui, doc, m, text_rect, p);
                if let Some(drag) = &mut self.text_drag {
                    drag.drop = Some(at);
                }
                let copy = ui.input(|i| i.modifiers.command || i.modifiers.alt);
                ui.ctx().set_cursor_icon(if copy { egui::CursorIcon::Copy } else { egui::CursorIcon::Grabbing });
                let out = if p.y < text_rect.top() {
                    p.y - text_rect.top()
                } else if p.y > text_rect.bottom() {
                    p.y - text_rect.bottom()
                } else {
                    0.0
                };
                if out != 0.0 {
                    let step = out.signum() * m.line_h * (1.0 + out.abs() / 30.0);
                    self.target.y += step;
                    self.scroll.y += step;
                }
                ui.ctx().request_repaint();
            }
            if !down {
                let drag = self.text_drag.take().expect("glisser en cours");
                match drag.drop {
                    // Un simple clic dans la sélection : le curseur à cet endroit.
                    None => doc.set_cursor(drag.press, false),
                    Some(drop) => {
                        let copy = ui.input(|i| i.modifiers.command || i.modifiers.alt);
                        if let Some((edits, placed)) = drop_edits(doc, drag.range.clone(), drop, copy) {
                            doc.apply(edits, Kind::Other);
                            doc.sels = vec![Selection::new(placed.start, placed.end)];
                            doc.primary = 0;
                            self.reveal_cursor = true;
                        }
                    }
                }
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.drag_anchor = None;
        }

        if std::mem::take(&mut self.want_focus) && !ui.memory(|mem| mem.has_focus(id)) {
            ui.memory_mut(|mem| mem.request_focus(id));
        }

        crate::prof::mark(&mut sp, "souris");
        // ---- clavier
        let focused = ui.memory(|mem| mem.has_focus(id));
        self.had_focus = focused;
        self.focus_id = Some(id);
        if focused {
            ui.memory_mut(|mem| mem.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true }));
            // Un dialogue ou un menu est ouvert : rien de ce qui se tape n'est pour le document.
            let events = if opts.blocked { Vec::new() } else { ui.input(|i| i.events.clone()) };
            let mut typed = false;
            for event in &events {
                // Échap arrête l'autocomplétion par l'IA, quoi qu'il ferme par ailleurs.
                if matches!(event, Event::Key { key: Key::Escape, pressed: true, .. }) {
                    self.ai_stop = true;
                }
                if self.ghost.is_some() && self.ghost_key(doc, event) {
                    self.reveal_cursor = true;
                    continue;
                }
                if self.completion.is_some() && self.completion_key(doc, event) {
                    self.reveal_cursor = true;
                    continue;
                }
                if self.snippet.is_some() && self.snippet_key(doc, event) {
                    self.reveal_cursor = true;
                    continue;
                }
                let before = doc.version();
                let (reveal, word) = self.handle_event(ui, doc, event);
                let keyed = match event {
                    Event::Text(_) | Event::Ime(egui::ImeEvent::Commit(_)) => true,
                    Event::Key { key, pressed: true, modifiers, .. } => {
                        !modifiers.ctrl && !modifiers.alt && !modifiers.command && matches!(key, egui::Key::Enter | egui::Key::Tab)
                    }
                    _ => false,
                };
                if keyed && doc.version() != before {
                    self.typed_version = Some(doc.version());
                }
                self.reveal_cursor |= reveal;
                typed |= word;
                // Guillemet après `[`, parenthèse, virgule, `/` : l'analyse a peut-être quelque
                // chose à proposer (clés, arguments nommés, chemins).
                if let Event::Text(t) = event
                    && t.ends_with(['\'', '"', '(', ',', '/', ' '])
                    && doc.sels.len() == 1
                {
                    self.smart_wanted = Some((doc.primary().head, false));
                }
                // `->`, `::`, `.` : la liste des membres (serveur de langage).
                if let Event::Text(t) = event
                    && matches!(t.as_str(), ">" | ":" | ".")
                {
                    typed = true;
                }
                if !word && !matches!(event, Event::Key { pressed: false, .. } | Event::PointerMoved(_) | Event::MouseMoved(_) | Event::ModifiersChanged(_)) && reveal {
                    self.completion = None;
                }
            }
            if typed {
                self.update_completion(doc, false);
            }
        }
        // Le modèle se termine quand le curseur quitte ses champs (ou qu'on annule).
        if let Some(sn) = &self.snippet {
            let head = doc.primary().head;
            let inside = sn.groups.iter().flatten().chain(sn.end.iter()).filter_map(|&i| doc.tracked.get(i)).any(|r| r.start <= head && head <= r.end);
            if !inside || doc.tracked.is_empty() {
                self.end_snippet(doc);
            }
        }
        doc.reveal_cursors();
        // La proposition ne survit pas à un autre changement (clic, édition, liste ouverte).
        if self.ghost.as_ref().is_some_and(|g| {
            g.version != doc.version() || doc.sels.len() > 1 || !doc.primary().is_empty() || doc.primary().head != g.pos || self.completion.is_some() || g.text.is_empty()
        }) {
            self.ghost = None;
        }

        crate::prof::mark(&mut sp, "clavier");
        // ---- défilement : curseur principal visible, bornes, animation
        let rows = doc.visible_vrows();
        let gap = self.place_gap(doc, m);
        let content_h = rows as f32 * m.line_h + gap.h;
        if std::mem::take(&mut self.reveal_inset) && gap.h > 0.0 {
            // L'encart entier si possible, sous quelques lignes de son contexte.
            let (top, bottom) = (gap.at - 4.0 * m.line_h, gap.at + gap.h + m.line_h);
            if bottom > self.target.y + rect.height() {
                self.target.y = (bottom - rect.height()).min(top).max(0.0);
            } else if top < self.target.y {
                self.target.y = top.max(0.0);
            }
        }
        let max_y = if self.embedded { 0.0 } else { (content_h - text_rect.height() * 0.5).max(0.0) };
        let max_x = (content_w - text_rect.width()).max(0.0);
        if self.reveal_cursor {
            self.reveal_cursor = false;
            let (line, col) = doc.line_col(doc.primary().head);
            let (_, k) = doc.vrow_of(doc.primary().head);
            let y = gap.top((doc.line_to_vrow(line) + k) as f32 * m.line_h);
            let margin = m.line_h * 3.0;
            if y < self.target.y + margin.min(text_rect.height() / 3.0) {
                self.target.y = y - margin;
            } else if y + m.line_h > self.target.y + text_rect.height() - margin {
                self.target.y = y + m.line_h + margin - text_rect.height();
            }
            let x = doc.visual_col(line, col) as f32 * m.char_w;
            if wrapping {
                self.target.x = 0.0;
            } else if x < self.target.x + m.char_w * 2.0 {
                self.target.x = (x - m.char_w * 8.0).max(0.0);
            } else if x + m.char_w * 4.0 > self.target.x + text_rect.width() {
                self.target.x = x + m.char_w * 8.0 - text_rect.width();
            }
            // Un saut lointain (aller à, recherche) n'est pas animé : on arrive directement.
            if (self.target.y - self.scroll.y).abs() > text_rect.height() * 3.0 {
                self.scroll.y = self.target.y;
            }
            // De même en largeur (Fin d'une ligne minifiée) : chaque image de l'animation
            // remettrait en page toutes les lignes visibles.
            if (self.target.x - self.scroll.x).abs() > text_rect.width() * 3.0 {
                self.scroll.x = self.target.x;
            }
        }
        // Barre verticale : le pouce saisi ou un clic dans la bande déplacent le défilement
        // avant la mise en page des lignes, pas après (l'image suivante seulement les aurait
        // montrées : une image de retard sur le pointeur).
        // Clic « magnétique » : près d'un repère d'erreur ou d'avertissement, le clic amène
        // sa ligne au milieu de l'écran et y pose le curseur, au lieu de la laisser quelque
        // part sous le pouce.
        let magnet = {
            let (track, _) = Self::vertical_track(full, rect, content_h);
            let rows = doc.visible_vrows().max(1) as f32;
            let marks: Vec<(f32, Severity, usize, usize)> = opts
                .diagnostics
                .iter()
                .filter(|d| d.severity >= Severity::Warning || opts.loud_weak)
                .map(|d| (track.top() + track.height() * (doc.line_to_vrow(d.line) as f32 / rows), d.severity, d.line, d.col))
                .collect();
            move |y: f32| -> Option<(usize, usize)> {
                // Le plus proche à 6 px près ; à égalité de distance, l'erreur l'emporte.
                marks
                    .iter()
                    .filter(|m| (m.0 - y).abs() <= 6.0)
                    .min_by(|a, b| ((a.0 - y).abs().round(), std::cmp::Reverse(a.1)).partial_cmp(&((b.0 - y).abs().round(), std::cmp::Reverse(b.1))).unwrap_or(std::cmp::Ordering::Equal))
                    .map(|m| (m.2, m.3))
            }
        };
        let vbar = (!self.embedded).then(|| self.vertical_scrollbar_input(ui, full, rect, max_y, content_h, opts.smooth_scroll, &magnet));
        if let Some(line) = self.magnet_hit.take() {
            let (line, col) = line;
            let y = gap.top(doc.line_to_vrow(line) as f32 * m.line_h) - (rect.height() - m.line_h) / 2.0;
            self.scroll_to(y.clamp(0.0, max_y.max(0.0)), opts.smooth_scroll);
            let p = doc.pos(line, col);
            doc.set_cursor(p, false);
            self.reveal_cursor = false;
            ui.ctx().request_repaint();
        }
        // Minimap : de même, son clic ou son glisser déplacent le défilement avant le dessin.
        let mm_geom = opts.minimap.filter(|_| mm_w > 0.0).map(|(_, render)| (render, minimap::Geom { row_h: render.row_h(), rows, view_h: mm_rect.height(), line_h: m.line_h, page_h: rect.height(), max_y }));
        let mm_resp = match &mm_geom {
            Some((_, g)) if !opts.blocked => {
                let (r, want) = self.minimap.input(ui, mm_rect, g, self.scroll.y);
                if let Some((y, animate)) = want {
                    self.scroll_to(y, animate && opts.smooth_scroll);
                    ui.ctx().request_repaint();
                }
                Some(r)
            }
            _ => None,
        };
        // Élan du pavé tactile : décroît en ~0,3 s (frottement exponentiel).
        if self.pad_coast != Vec2::ZERO {
            let dt = ui.input(|i| i.stable_dt).clamp(0.001, 0.05);
            let step = self.pad_coast * dt;
            self.target -= step;
            self.scroll -= step;
            self.pad_coast *= (-dt / 0.32).exp();
            let at_edge = (self.target.y <= 0.0 && self.pad_coast.y > 0.0) || (self.target.y >= max_y && self.pad_coast.y < 0.0);
            if self.pad_coast.length() < 40.0 || at_edge {
                self.pad_coast = Vec2::ZERO;
            } else {
                ui.ctx().request_repaint();
            }
        }
        self.target.y = self.target.y.clamp(0.0, max_y);
        self.target.x = self.target.x.clamp(0.0, max_x);
        if opts.smooth_scroll {
            // Animation courte (constante de 18 ms : arrivé à 95 % en ~55 ms, comme un défilement
            // direct à l'œil) ; un retard de plus d'un écran (molette rapide) est rattrapé d'un coup
            // jusqu'à un écran de la cible, pour ne jamais « traîner ».
            let dt = ui.input(|i| i.stable_dt).clamp(0.001, 0.05);
            let k = 1.0 - (-dt / 0.018).exp();
            let lag = self.target - self.scroll;
            let screen = rect.height().max(1.0);
            if lag.y.abs() > screen {
                self.scroll.y = self.target.y - lag.y.signum() * screen;
            }
            // Molette tournée vite (un cran avant la fin du précédent) : le retard ne s'accumule
            // pas au-delà d'un cran ; la vitesse suit alors la molette, sans traîne à l'arrêt.
            if let Some(notch) = wheel_notch
                && (self.target.y - self.scroll.y).abs() > notch
            {
                self.scroll.y = self.target.y - (self.target.y - self.scroll.y).signum() * notch;
            }
            // Pas exponentiel, mais jamais plus lent que SCROLL_MIN_SPEED : la fin n'avance pas
            // d'un pixel par image pendant des dizaines de millisecondes (la « traîne »).
            let lag = self.target - self.scroll;
            let floor = SCROLL_MIN_SPEED * dt;
            let step = |d: f32| {
                let s = d * k;
                if s.abs() < floor { d.signum() * floor.min(d.abs()) } else { s }
            };
            self.scroll += vec2(step(lag.x), step(lag.y));
            if (self.target - self.scroll).length() < 0.5 {
                self.scroll = self.target;
            } else {
                ui.ctx().request_repaint();
            }
        } else {
            self.scroll = self.target;
        }
        self.scroll.y = self.scroll.y.clamp(0.0, max_y);
        self.scroll.x = self.scroll.x.clamp(0.0, max_x);

        crate::prof::mark(&mut sp, "défilement");
        self.painted = self.scroll;
        // ---- lignes visibles
        let painter = ui.painter_at(full);
        painter.rect_filled(full, CornerRadius::ZERO, theme::EDITOR_BG);
        let first_row = (gap.flat(self.scroll.y) / m.line_h).floor() as usize;
        let last_row = ((gap.flat(self.scroll.y + rect.height()) / m.line_h).ceil() as usize + 1).min(rows);
        self.inset_rect = if gap.h > 0.0 { Rect::from_min_size(pos2(rect.left(), rect.top() + gap.at - self.scroll.y), vec2(rect.width(), gap.h)) } else { Rect::NOTHING };
        // Lignes visibles et la rangée affichée où chacune commence (une ligne coupée en prend
        // plusieurs ; sans retour à la ligne, une par ligne).
        let mut lines: Vec<usize> = Vec::new();
        let mut line_vrows: Vec<usize> = Vec::new();
        if first_row < last_row {
            let (mut l, _) = doc.vrow_to_line(first_row);
            let mut v = doc.line_to_vrow(l);
            while v < last_row && l < doc.len_lines() {
                lines.push(l);
                line_vrows.push(v);
                v += doc.line_rows(l);
                l = doc.folds.iter().find(|f| f.0 == l).map_or(l, |f| f.1) + 1;
            }
        }
        self.drawn_lines = lines.len();
        // Gros fichier : l'arbre suit la vue qui a le clavier (deux vues du même fichier se la
        // disputeraient, chaque image) ; une autre vue ne la donne qu'à sa première image (fichier
        // ouvert sur une ligne sans encore avoir le clavier). Ses lignes hors de l'arbre ont des
        // couleurs simplifiées.
        if let (Some(&a), Some(&b)) = (lines.first(), lines.last())
            && doc.windowed()
            && (self.had_focus || !self.told_view)
        {
            doc.set_view_lines(a..b + 1);
            self.told_view = true;
        }
        if self.rainbow != opts.rainbow_brackets {
            self.rainbow = opts.rainbow_brackets;
            self.highlights = (u64::MAX, HashMap::new());
        }
        self.ensure_highlights(doc, &lines);
        // Coupures des lignes visibles, et fenêtre des lignes très longues (voir line_window) :
        // colonnes visibles, ou rangées visibles d'une ligne coupée.
        let vis_cols = (self.scroll.x / m.char_w) as usize..((self.scroll.x + text_rect.width()) / m.char_w).ceil() as usize + 1;
        let line_breaks: Vec<tenet_core::wrap::Breaks> = lines.iter().map(|&l| if wrapping { doc.wrap_breaks(l) } else { Default::default() }).collect();
        let wins: Vec<Option<Window>> = lines
            .iter()
            .enumerate()
            .map(|(i, &l)| {
                let top = line_vrows[i];
                line_window(doc.line_len(l), &line_breaks[i], vis_cols.clone(), first_row.saturating_sub(top)..last_row.saturating_sub(top))
            })
            .collect();
        let mut win_spans: Vec<Vec<(usize, usize, Highlight)>> = Vec::with_capacity(lines.len());
        for (i, &l) in lines.iter().enumerate() {
            win_spans.push(match &wins[i] {
                Some(w) => clip_spans(self.long_spans(doc, l, w), w),
                None => Vec::new(),
            });
        }
        crate::prof::mark(&mut sp, "coloration");
        // Marques sémantiques (variables inutilisées…) : voir update_marks.
        if opts.semantic_marks && self.marks.0 != doc.version() {
            self.update_marks(ui.ctx(), doc);
            crate::prof::mark(&mut sp, "marques");
        }
        // Gros fichier : la structure se calcule sur un autre fil ; on la redemande jusqu'à ce
        // qu'elle arrive (séparateurs, compteurs, méthode courante suivent).
        if doc.outline_pending() {
            doc.outline();
            ui.ctx().request_repaint_after(Duration::from_millis(30));
        }
        if opts.separators {
            doc.outline();
            crate::prof::mark(&mut sp, "structure");
        }
        // Seules les lignes autour de la vue sont examinées : un gros fichier a des dizaines de
        // milliers d'éléments (30 ms pour 40 000), et chaque frappe refaisait celles de tout le
        // fichier (0,5 ms sur 4 600 lignes). Gros fichier : la structure vient du parcours du
        // fichier entier, que la fenêtre de l'arbre qui suit la vue (une version de plus) ne
        // change pas.
        let key = (doc.outline_key(), doc.outline_stamp());
        let shown = lines.first().copied().unwrap_or(0)..lines.last().map_or(0, |l| l + 1);
        let seen = &self.separators.1;
        if opts.separators && (self.separators.0 != key || shown.start < seen.start || shown.end > seen.end) {
            let range = shown.start.saturating_sub(250)..shown.end + 250;
            let found = doc.separator_lines_in(range.clone()).into_iter().collect();
            self.separators = (key, range, found);
        }
        crate::prof::mark(&mut sp, "séparateurs");
        if self.fold_marks.0 != doc.version() {
            self.fold_marks = (doc.version(), HashMap::new());
        }
        // Les déclarations des lignes affichées seulement (des milliers dans certains fichiers).
        let (first, last) = (lines.iter().min().copied().unwrap_or(0), lines.iter().max().copied().unwrap_or(0));
        let decls_key = (doc.version(), doc.outline_stamp(), first, last);
        if opts.usage_count.is_some() && self.decls.0 != decls_key {
            // Pas de compteur pour les règles CSS : un sélecteur n'a pas d'« usages » dans le code.
            let items: Vec<(usize, String)> = doc
                .outline()
                .iter()
                .filter(|i| (first..=last).contains(&i.line) && !matches!(i.kind, tenet_core::outline::ItemKind::Selector | tenet_core::outline::ItemKind::AtRule))
                .map(|i| (i.line, i.name.clone()))
                .collect();
            let mut map = HashMap::new();
            for (line, name) in items {
                // Ligne très longue (minifiée) : pas de compteur (le texte ne serait pas copié
                // une fois par déclaration).
                if doc.line_len(line) > LONG_LINE {
                    continue;
                }
                let text = doc.line_text(line);
                let short = name.rsplit(['.', ':', '\\']).next().unwrap_or(&name).to_string();
                if let Some(b) = find_word(&text, &short) {
                    map.insert(line, (short, text[..b].chars().count()));
                }
            }
            self.decls = (decls_key, map);
        }
        crate::prof::mark(&mut sp, "déclarations");
        // Les marques de repli ne se montrent qu'au survol de la gouttière : calculées alors
        // seulement (un parcours de l'arbre par ligne affichée, à chaque frappe).
        let lines_to_mark: &[usize] = if hover_p.is_some_and(|p| gutter.contains(p)) { &lines } else { &[] };
        for &l in lines_to_mark {
            if !self.fold_marks.1.contains_key(&l) {
                // Une ligne très longue (minifiée) : pas de repli (tous ses nœuds à parcourir).
                let foldable = doc.line_len(l) <= LONG_LINE && doc.fold_range(l).is_some();
                self.fold_marks.1.insert(l, foldable);
            }
        }
        if let (Some(&first), Some(&last)) = (lines.iter().min(), lines.iter().max())
            && (self.return_marks.0, self.return_marks.1, self.return_marks.2) != (doc.version(), first, last)
        {
            // Une ligne très longue (minifiée) ferait parcourir tout l'arbre : pas de marques.
            let long = lines.iter().any(|&l| doc.line_len(l) > LONG_LINE);
            self.return_marks = (doc.version(), first, last, if long { HashSet::new() } else { return_lines(doc, first, last) });
        }
        crate::prof::mark(&mut sp, "replis+retours");
        let cursor_lines: HashSet<usize> = doc.sels.iter().map(|s| doc.line_of(s.head)).collect();
        // Le chemin du problème sous le curseur (le plus grave qui en a un) : ses étapes dans ce
        // fichier, numérotées dans l'ordre du chemin.
        let trace: Vec<(usize, &Related, Severity)> = opts
            .diagnostics
            .iter()
            .filter(|d| !d.related.is_empty() && cursor_lines.iter().any(|l| d.line <= *l && *l <= d.end_line.max(d.line)))
            .max_by_key(|d| d.severity)
            .map(|d| d.related.iter().enumerate().filter(|(_, r)| doc.path.as_deref().map_or(r.path.is_none(), |p| r.is_in(p))).map(|(k, r)| (k + 1, r, d.severity)).collect())
            .unwrap_or_default();
        let member = if opts.current_member { doc.member_at(doc.line_of(doc.primary().head)) } else { None };
        crate::prof::mark(&mut sp, "méthode courante");
        let text_painter = ui.painter_at(text_rect);
        let pad = m.char_w * 0.5;
        let gutter_hovered = hover_p.is_some_and(|p| gutter.contains(p));

        // Guides d'indentation : niveau de chaque ligne visible (une ligne vide prend celui de
        // la ligne non vide qui suit), et bloc du curseur principal, mis en évidence.
        let tab = tenet_core::document::TAB;
        let indents: Vec<usize> = {
            let raw: Vec<Option<usize>> = lines.iter().map(|&l| line_indent(doc, l)).collect();
            let after = lines.last().map_or(0, |&l| l + 1);
            let mut next = (after..(after + 200).min(doc.len_lines())).find_map(|l| line_indent(doc, l)).unwrap_or(0);
            let mut out = vec![0; raw.len()];
            for i in (0..raw.len()).rev() {
                if let Some(v) = raw[i] {
                    next = v;
                }
                out[i] = raw[i].unwrap_or(next);
            }
            out
        };
        crate::prof::mark(&mut sp, "guides");
        // Couple touché par le curseur : ses deux délimiteurs s'allument, et le guide du bloc
        // qu'ils encadrent aussi ; sinon, le guide du bloc qui contient le curseur.
        let pair = if doc.primary().is_empty() { doc.matching_pair(doc.primary().head) } else { None };
        let active_block = match pair {
            Some((a, b)) if doc.line_of(b) > doc.line_of(a) + 1 => {
                let open_line = doc.line_of(a);
                line_indent(doc, open_line).map(|v| (v / tab, open_line, doc.line_of(b)))
            }
            _ => {
                let line = doc.line_of(doc.primary().head);
                // Le bloc ne dépend que des indentations : une frappe dans le code (ni saut de
                // ligne ni indentation touchés) le laisse, sans relire les lignes jusqu'à ses
                // bords (des milliers, au niveau d'une classe).
                if self.block.1 != line || !doc.indents_same_since(self.block.0) {
                    self.block = (doc.version(), line, active_block(doc, line));
                }
                self.block.0 = doc.version();
                self.block.2
            }
        };
        crate::prof::mark(&mut sp, "bloc du curseur");
        let ghost = self.ghost_parts(doc);
        let guide_x = |level: usize| text_rect.left() + pad - self.scroll.x + (level * tab) as f32 * m.char_w;
        let hover_pos = hover_p.filter(|p| text_rect.contains(*p));
        let mut hovered_diag: Vec<&Diagnostic> = Vec::new();
        let mut hovered_line_y = 0.0f32;
        let mut placeholder_click: Option<usize> = None;

        // Méthode du curseur : une carte surélevée au-dessus du code (fond un rien plus clair,
        // ombre douce dessous), qui déborde un peu sur la gouttière et masque les guides des
        // niveaux extérieurs ; son liseré est peint après les lignes.
        let ghost_shift = |line: usize| match ghost {
            Some((gl, _, n)) if line > gl => n as f32 * m.line_h,
            _ => 0.0,
        };
        let member_rect = member.map(|(a, b)| {
            let top = rect.top() + gap.top(doc.line_to_vrow(a) as f32 * m.line_h) - self.scroll.y;
            let bottom = rect.top() + gap.bottom((doc.line_to_vrow(b) + doc.line_rows(b)) as f32 * m.line_h) - self.scroll.y + ghost_shift(b);
            Rect::from_min_max(pos2(text_rect.left() - MEMBER_OVERHANG, top.round()), pos2(text_rect.right() - 4.0, bottom.round()))
        });
        let member_level = member.and_then(|(a, b)| (a..=b.min(a + 50)).find_map(|l| line_indent(doc, l))).map_or(0, |v| v / tab);
        if let (Some(r), Some(bg)) = (member_rect, opts.member_bg) {
            let radius = CornerRadius::same(MEMBER_RADIUS as u8);
            painter.add(egui::epaint::Shadow { offset: [0, 5], blur: 22, spread: 0, color: Color32::from_black_alpha(100) }.as_shape(r, radius));
            match bg {
                MemberBg::Solid(c) => {
                    painter.rect_filled(r, radius, c);
                }
                MemberBg::Glass => {
                    painter.rect_filled(r, radius, theme::EDITOR_BG);
                    painter.add(glass_mesh(r, MEMBER_RADIUS));
                }
            }
        }

        crate::prof::mark(&mut sp, "lignes: préparation");
        // ---- marques sémantiques, indications, occurrences (calculées une fois par image)
        let marks = if opts.semantic_marks { Some(self.marks.1.clone()) } else { None };
        // Pas d'indications quand une ligne très longue est visible : ses appels feraient
        // parcourir tout l'arbre (et elle n'en affiche pas).
        let any_long = lines.iter().any(|&l| doc.line_len(l) > LONG_LINE);
        match (opts.param_names, lines.first(), lines.last()) {
            (Some(names_of), Some(&fl), Some(&ll)) if !any_long => {
                // Recalculées quand les lignes visibles sortent de la bande, pas à chaque ligne
                // gagnée en défilant (le parcours de l'arbre et la copie du texte coûtent).
                if self.inlays_epoch != opts.hints_epoch {
                    self.inlays_epoch = opts.hints_epoch;
                    self.inlays.0 = u64::MAX;
                }
                if self.inlays.0 != doc.version() || fl < self.inlays.1 || ll > self.inlays.2 {
                    // Un saut lointain (pouce, aller à) ne calcule que l'écran : la bande ne sert
                    // qu'au défilement continu, qui sort de la précédente par un bord.
                    let near = self.inlays.0 == doc.version() && fl <= self.inlays.2 + 1 && ll + 1 >= self.inlays.1;
                    let page = if near { ll - fl + 1 } else { 0 };
                    let (fl, ll) = (fl.saturating_sub(page), (ll + page).min(doc.len_lines().saturating_sub(1)));
                    let mut map: HashMap<usize, Vec<(usize, String)>> = HashMap::new();
                    for call in doc.calls_in_lines(fl..ll + 1) {
                        let Some(names) = names_of(&call) else { continue };
                        for (k, &(pos, literal)) in call.args.iter().enumerate() {
                            let Some(name) = names.get(k) else { break };
                            if literal && !name.is_empty() {
                                let (line, col) = doc.line_col(pos);
                                map.entry(line).or_default().push((col, format!("{name}:\u{a0}")));
                            }
                        }
                    }
                    for v in map.values_mut() {
                        v.sort_by_key(|x| x.0);
                    }
                    self.inlays = (doc.version(), fl, ll, map);
                }
            }
            _ => self.inlays = (u64::MAX, 0, 0, HashMap::new()),
        }
        crate::prof::mark(&mut sp, "lignes: indications");
        let usages: HashMap<usize, Vec<Usage>> = if opts.usages { self.usages(doc, &lines, &wins) } else { HashMap::new() };
        crate::prof::mark(&mut sp, "lignes: occurrences");
        let caret = doc.line_col(doc.primary().head);

        let sql_blocks = if opts.sql_marker {
            let hl = &self.highlights.1;
            // Une ligne très longue n'est jamais colorée entière : pas de requête à suivre.
            sql_blocks(doc, &lines, &|l| hl.get(&l).cloned().or_else(|| (doc.line_len(l) <= LONG_LINE).then(|| doc.highlight_lines(l..l + 1).pop()).flatten()))
        } else {
            Vec::new()
        };
        crate::prof::mark(&mut sp, "lignes: sql");
        let mut sel_rects: Vec<(usize, Rect)> = Vec::new();
        let mut preview_at: Option<egui::Pos2> = None;
        // L'étoile de l'IA à côté d'une sélection : au bout de sa dernière ligne.
        let spark_line = (doc.sels.len() == 1 && !opts.blocked && !self.embedded).then(|| doc.primary()).filter(|s| s.anchor != s.head).map(|s| {
            let e = s.anchor.max(s.head);
            let b = doc.line_of(e);
            if b > doc.line_of(s.anchor.min(s.head)) && doc.line_start(b) == e { b - 1 } else { b }
        });
        let mut spark_at: Option<Pos2> = None;
        // Les pastilles de couleur de cette image (celles de la précédente ont servi au clic).
        self.color_hits.clear();
        LineGalleys::with(|g| g.begin(ui, &m.font));
        for (i, &line) in lines.iter().enumerate() {
            let y = rect.top() + gap.top(line_vrows[i] as f32 * m.line_h) - self.scroll.y + ghost_shift(line);
            // Ligne coupée (retour à la ligne) : ses rangées, et le bas de la dernière.
            let breaks = &line_breaks[i];
            let nrows = breaks.rows();
            let line_bottom = y + nrows as f32 * m.line_h;
            let row = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), nrows as f32 * m.line_h));
            if cursor_lines.contains(&line) {
                match member_rect.filter(|r| r.y_range().contains(y + m.line_h / 2.0)) {
                    // Dans la carte : la ligne du curseur reste dans la carte, un cran plus sombre.
                    Some(r) if opts.member_bg.is_some() => {
                        painter.rect_filled(Rect::from_min_max(row.min, pos2(r.left(), row.bottom())), CornerRadius::ZERO, theme::CURRENT_LINE);
                        // Assombrie en transparence : le verre reste visible dessous.
                        painter.rect_filled(Rect::from_min_max(pos2(r.left(), y), pos2(r.right(), line_bottom)), CornerRadius::ZERO, theme::MEMBER_CURRENT_LINE);
                    }
                    _ => {
                        painter.rect_filled(row, CornerRadius::ZERO, theme::CURRENT_LINE);
                    }
                }
            }
            if opts.exec_line == Some(line) {
                painter.rect_filled(row, CornerRadius::ZERO, EXEC_LINE_BG);
            }
            // Ligne très longue : seule sa fenêtre (partie visible) est copiée, colorée et mise
            // en page ; pas d'indications ni de proposition de l'IA.
            let win = wins[i];
            let ghost = ghost.filter(|_| win.is_none());
            let text = match win {
                Some(w) => doc.line_slice(line, w.c0..w.c1).into_owned(),
                None => doc.line_text(line).into_owned(),
            };
            let spans = match win {
                Some(_) => &win_spans[i][..],
                None => self.highlights.1.get(&line).map_or(&[][..], |v| v.as_slice()),
            };
            let line_start = doc.line_start(line);
            let line_len = doc.line_len(line);
            let on_line = |list: &[std::ops::Range<usize>]| -> Vec<(usize, usize)> {
                list.iter().filter(|r| r.start <= line_start + line_len && r.end > line_start).map(|r| (r.start.max(line_start) - line_start, r.end.min(line_start + line_len) - line_start)).collect()
            };
            let mut fade = match &marks {
                Some(mk) => {
                    let mut f = on_line(&mk.unused);
                    f.extend(on_line(&mk.unreachable));
                    f
                }
                None => Vec::new(),
            };
            // Méthodes et fonctions jamais utilisées : leur nom grisé.
            for d in opts.diagnostics.iter().filter(|d| d.fades() && d.line == line) {
                fade.push((d.col.min(line_len), (if d.end_line == line { d.end_col } else { line_len }).min(line_len)));
            }
            if let Some(w) = win {
                fade = fade.into_iter().filter(|f| f.1 > w.c0 && f.0 < w.c1).map(|f| (w.local(f.0), w.local(f.1))).collect();
            }
            let inlays_owned = if win.is_some() { Vec::new() } else { self.line_inlays(doc, line, &text) };
            let inlays = &inlays_owned[..];
            let ghost_here = ghost.filter(|g| g.0 == line).map(|g| (g.1, self.ghost_colors.1.first().map_or(&[][..], |v| v.as_slice())));
            // Coupures de la fenêtre (relatives à son début) ; si elle commence sur une rangée
            // suivante, son retrait.
            let local_starts: Vec<usize>;
            let (wrap, lead) = match win {
                Some(w) if nrows > 1 => {
                    local_starts = breaks.starts.iter().filter(|&&b| b > w.c0 && b < w.c1).map(|&b| b - w.c0).collect();
                    (Some((local_starts.as_slice(), breaks.indent, m.line_h)), if w.k0 > 0 { breaks.indent as f32 * m.char_w } else { 0.0 })
                }
                _ => ((nrows > 1).then_some((breaks.starts.as_slice(), breaks.indent, m.line_h)), 0.0),
            };
            let laid = layout_line_with(m, &text, spans, &LineExtras { inlays, fade: &fade, ghost: ghost_here, wrap, lead }, |job| LineGalleys::with(|g| g.layout(ui, job)));
            if !wrapping {
                // Largeur d'une ligne fenêtrée : estimée d'après son nombre de caractères.
                let w = if win.is_some() { line_len as f32 * m.char_w } else { laid.galley.size().x };
                self.max_width = self.max_width.max(w + pad * 2.0);
            }
            // Rangées mises en page, et décalage de la fenêtre (colonnes avant elle, ou rangées
            // au-dessus d'elle).
            let (win_rows, wx, wk) = match win {
                Some(w) if wrapping => (breaks.row_of(w.c1.saturating_sub(1)).max(w.k0) + 1 - w.k0, 0.0, w.k0),
                Some(w) => (1, w.c0 as f32 * m.char_w, 0),
                None => (nrows, 0.0, 0),
            };
            // Origine de la mise en page (de la fenêtre pour une ligne fenêtrée).
            let origin = pos2(text_rect.left() + pad - self.scroll.x + wx, y + wk as f32 * m.line_h + (win_rows as f32 * m.line_h - laid.galley.size().y) / 2.0);
            // Abscisse d'un indice affiché, et haut de la rangée d'une colonne.
            let gx = |d: usize| origin.x + laid.galley.pos_from_cursor(CCursor::new(d)).min.x;
            // Abscisse d'une colonne de la ligne ; hors de la fenêtre (sans retour à la ligne),
            // prolongée d'une largeur de caractère par colonne.
            let x_of = |col: usize| match win {
                None => gx(to_display(&laid.map, col)),
                Some(w) if !wrapping && col < w.c0 => origin.x - (w.c0 - col) as f32 * m.char_w,
                Some(w) if !wrapping && col > w.c1 => gx(to_display(&laid.map, w.c1 - w.c0)) + (col - w.c1) as f32 * m.char_w,
                Some(w) => gx(to_display(&laid.map, w.local(col))),
            };
            let row_y = |col: usize| y + breaks.row_of(col) as f32 * m.line_h;
            // Une plage de colonnes en morceaux, un par rangée : (x début, x fin, haut de rangée).
            let segs = |a: usize, b: usize| -> Vec<(f32, f32, f32)> {
                if nrows == 1 {
                    return vec![(x_of(a), x_of(b), y)];
                }
                // Ligne coupée fenêtrée : la plage est ramenée aux rangées mises en page.
                let (a, b) = match win {
                    Some(w) if a.max(w.c0) > b.min(w.c1) => return Vec::new(),
                    Some(w) => (a.max(w.c0), b.min(w.c1)),
                    None => (a, b),
                };
                // Une fin sur une coupure s'arrête au bout de la rangée précédente.
                let at_cut = b > a && breaks.starts.binary_search(&b).is_ok();
                let ra = breaks.row_of(a);
                let rb = if at_cut { breaks.row_of(b) - 1 } else { breaks.row_of(b) }.max(ra);
                // Indices affichés (début, fin) d'une rangée de la mise en page.
                let k0 = win.map_or(0, |w| w.k0);
                let bounds = |k: usize| laid.rows.get(k - k0).copied().unwrap_or_else(|| (0, laid.galley.text().chars().count()));
                (ra..=rb)
                    .map(|k| {
                        let x0 = if k == ra { x_of(a) } else { gx(bounds(k).0) };
                        let x1 = if k < rb || at_cut { gx(bounds(k).1) } else { x_of(b) };
                        (x0, x1, y + k as f32 * m.line_h)
                    })
                    .collect()
            };
            // Bout du texte (étiquettes après la ligne) : fin de la dernière rangée.
            let (tail_x, tail_y) = match (win, laid.rows.last()) {
                (Some(_), _) => (x_of(line_len), line_bottom - m.line_h),
                (None, Some(&(_, end))) => (gx(end), line_bottom - m.line_h),
                (None, None) => (origin.x + laid.galley.size().x, y),
            };

            // Requête SQL sur plusieurs lignes : un trait de lumière à sa gauche, du violet des
            // mots-clés au cyan, avec un halo ; vif quand le curseur est dedans. Sur sa première
            // ligne, après le code, une étiquette « SQL » (et la base qui la valide).
            for b in sql_blocks.iter().filter(|b| b.first == i || b.open == Some(i)) {
                let span = b.open.unwrap_or(b.first)..=b.last.max(b.first);
                let active = lines[span].iter().any(|l| cursor_lines.contains(l));
                let k = if active { 1.0 } else { 0.5 };
                let (c0, c1) = (theme::SQL_SPINE_TOP, theme::SQL_SPINE_BOTTOM);
                if b.first == i {
                    let y1 = rect.top() + gap.bottom((line_vrows[b.last] + doc.line_rows(lines[b.last])) as f32 * m.line_h) - self.scroll.y + ghost_shift(lines[b.last]);
                    let x = (text_rect.left() + pad - self.scroll.x + b.col as f32 * m.char_w - m.char_w * 1.2).max(text_rect.left() + 3.0);
                    let (top, bottom) = (y + 4.0, y1 - 4.0);
                    for (w, a) in [(14.0, 0.035), (7.0, 0.09), (2.0, 1.0)] {
                        let r = Rect::from_min_max(pos2(x - w / 2.0, top), pos2(x + w / 2.0, bottom));
                        vgradient(&text_painter, r, c0.gamma_multiply(a * k), c1.gamma_multiply(a * k));
                    }
                    if b.open.is_some() {
                        text_painter.circle_filled(pos2(x, top), 2.6, c0.gamma_multiply(k));
                    }
                    text_painter.circle_filled(pos2(x, bottom), 2.6, c1.gamma_multiply(k));
                }
                if b.open == Some(i) {
                    let label = match opts.sql_db {
                        Some((db, _)) => format!("SQL · {db}"),
                        None => "SQL".to_string(),
                    };
                    let g = ui.fonts_mut(|f| f.layout_no_wrap(label, crate::widgets::semibold(10.5), c0));
                    let w = g.size().x + 14.0 + if opts.sql_db.is_some() { 10.0 } else { 0.0 };
                    let cx = tail_x + m.char_w * 2.0;
                    let chip = Rect::from_min_size(pos2(cx, tail_y + (m.line_h - 17.0) / 2.0), vec2(w, 17.0));
                    text_painter.rect(chip, 8.5, theme::mix(theme::EDITOR_BG, c0, 0.10 * k + 0.04), Stroke::new(1.0, c0.gamma_multiply(0.25 + 0.25 * k)), StrokeKind::Inside);
                    let mut tx = chip.left() + 7.0;
                    if let Some((_, state)) = opts.sql_db {
                        let color = match state {
                            SqlState::Ready => theme::SUCCESS,
                            SqlState::Loading => theme::FAINT,
                            SqlState::Failed => theme::DANGER,
                        };
                        text_painter.circle_filled(pos2(tx + 3.0, chip.center().y), 3.0, color);
                        tx += 10.0;
                    }
                    text_painter.galley(pos2(tx, chip.center().y - g.size().y / 2.0), g, c0.gamma_multiply(0.6 + 0.4 * k));
                }
            }

            // Occurrences recherchées
            let matches = &self.find_matches;
            let from = matches.partition_point(|r| r.end <= line_start);
            for r in matches[from..].iter().take_while(|r| r.start <= line_start + line_len) {
                let a = r.start.max(line_start) - line_start;
                let b = r.end.min(line_start + line_len) - line_start;
                for (x0, x1, ry) in segs(a, b) {
                    let rr = Rect::from_min_max(pos2(x0, ry + 1.0), pos2(x1.max(x0 + 2.0), ry + m.line_h - 1.0));
                    text_painter.rect_filled(rr, CornerRadius::same(3), theme::find_match());
                }
            }
            // Sélections
            // Longueur d'une ligne (sans copier une ligne très longue).
            let next_len = |l: usize| if doc.line_len(l) > LONG_LINE { doc.line_len(l) } else { doc.line_text(l).trim_end_matches(['\n', '\r']).chars().count() };
            for (si, s) in doc.sels.iter().enumerate() {
                if s.is_empty() || s.end() < line_start || s.start() > line_start + line_len + 1 {
                    continue;
                }
                // Rien à montrer sur la ligne où la sélection ne prend que le saut de ligne final
                // (elle commence en fin de ligne) ni sur celle où elle s'arrête en colonne 0.
                if s.start() >= line_start + line_len || s.end() <= line_start {
                    continue;
                }
                // L'occurrence courante de la recherche : quatre coins bleu néon sur un fond plus vif.
                let hit = self.find_matches.binary_search_by(|r| r.start.cmp(&s.start())).ok().filter(|&k| self.find_matches[k].end == s.end());
                if hit.is_some() {
                    let a = s.start().max(line_start) - line_start;
                    let b = s.end().min(line_start + line_len) - line_start;
                    let parts = segs(a, b);
                    let gold = theme::NEON;
                    if self.replace_preview.as_ref().is_some_and(|(pr, _)| pr.start == s.start() && pr.end == s.end())
                        && let Some(&(x0, _, ry)) = parts.last()
                    {
                        preview_at = Some(pos2(x0, ry + m.line_h));
                    }
                    // Une flèche néon dans la gouttière, pour repérer la ligne au premier coup d'œil.
                    if s.start() >= line_start {
                        let cy = y + m.line_h / 2.0;
                        let tip = text_rect.left() - 2.0;
                        let h = (m.line_h * 0.30).max(4.0);
                        let gp = ui.painter();
                        // Une vraie flèche : la hampe et deux traits de pointe, avec un léger halo.
                        let shaft = [pos2(tip - h * 2.1, cy), pos2(tip, cy)];
                        let head = vec![pos2(tip - h, cy - h), pos2(tip, cy), pos2(tip - h, cy + h)];
                        for (w, c) in [(4.0, crate::widgets::alpha(theme::NEON, 0.18)), (1.6, theme::NEON)] {
                            gp.line_segment(shaft, Stroke::new(w, c));
                            gp.add(Shape::line(head.clone(), Stroke::new(w, c)));
                        }
                    }
                    for (x0, x1, ry) in parts {
                        let r = Rect::from_min_max(pos2(x0, ry + 1.0), pos2(x1.max(x0 + 2.0), ry + m.line_h - 1.0));
                        text_painter.rect_filled(r, CornerRadius::same(3), theme::mix(theme::EDITOR_BG, theme::NEON, 0.38));
                        let r = r.expand(1.5);
                        let l = 5.0;
                        let st = Stroke::new(1.5, gold);
                        for (k, dx, dy) in [(r.left_top(), 1.0, 1.0), (r.right_top(), -1.0, 1.0), (r.left_bottom(), 1.0, -1.0), (r.right_bottom(), -1.0, -1.0)] {
                            text_painter.line_segment([k, pos2(k.x + dx * l, k.y)], st);
                            text_painter.line_segment([k, pos2(k.x, k.y + dy * l)], st);
                        }
                    }
                    continue;
                }
                let a = s.start().max(line_start) - line_start;
                let b = s.end().min(line_start + line_len) - line_start;
                let sel_style = SelStyle::of(opts.selection_style);
                let parts = segs(a, b);
                for (k, &(x0, x1, ry)) in parts.iter().enumerate() {
                    let last = k + 1 == parts.len();
                    let mut right = x1;
                    if last && s.end() > line_start + line_len {
                        right += m.char_w * 0.6; // le saut de ligne est sélectionné
                    }
                    // Une ligne courte (vide) sous une ligne dont la sélection commence plus loin :
                    // élargie jusqu'à la toucher, pour que la sélection reste d'un seul tenant.
                    let bridge = 2.0 * m.char_w;
                    if !sel_style.classic
                        && let Some((_, p)) = sel_rects.iter().rev().find(|(k, p)| *k == si && (p.bottom() - ry).abs() < 0.5)
                        && right < p.left() + bridge
                    {
                        right = p.left() + bridge;
                    }
                    // Une ligne vide au milieu de la sélection : aussi large que la plus courte de
                    // ses voisines, sans encoche dans le contour.
                    let blank = win.is_none() && text.trim().is_empty();
                    if !sel_style.classic
                        && blank
                        && s.start() < line_start
                        && s.end() > line_start + line_len
                        && let Some((_, p)) = sel_rects.iter().rev().find(|(k, p)| *k == si && (p.bottom() - ry).abs() < 0.5)
                    {
                        let next = next_len(line + 1);
                        let next_end = if s.end() <= doc.line_start(line + 1) + next { s.end() - doc.line_start(line + 1) } else { next };
                        let next_right = x_of(0) + next_end as f32 * m.char_w;
                        right = right.max(p.right().min(next_right));
                    }
                    if right > x0 {
                        let r = Rect::from_min_max(pos2(x0, ry), pos2(right, ry + m.line_h));
                        if sel_style.classic {
                            text_painter.rect_filled(r, CornerRadius::same(3), theme::selection());
                        } else {
                            // Coins arrondis seulement à l'extérieur de la forme (lignes voisines).
                            let prev = sel_rects.iter().rev().find(|(k, _)| *k == si).map(|(_, p)| *p).filter(|p| (p.bottom() - r.top()).abs() < 0.5 && p.left() < r.right() && p.right() > r.left());
                            let ends_here = last && s.end() <= line_start + line_len + 1;
                            // Ce qui est sélectionné juste dessous : la rangée suivante de la ligne
                            // coupée, ou la ligne suivante.
                            let (next_left, next_right) = match parts.get(k + 1) {
                                Some(&(nx0, nx1, _)) => (nx0, nx1.max(nx0 + bridge)),
                                None => {
                                    let next_line_len = if ends_here { 0 } else { next_len(line + 1) };
                                    (x_of(0), (x_of(0) + (next_line_len as f32 + 0.6) * m.char_w).max(r.left() + bridge))
                                }
                            };
                            let detached = next_right <= r.left() + 0.5;
                            let rad = 4u8;
                            let tl = prev.is_none_or(|p| p.left() > r.left() + 0.5);
                            let tr = prev.is_none_or(|p| p.right() < r.right() - 0.5);
                            let bl = ends_here || detached || next_left > r.left() + 0.5;
                            let br = ends_here || detached || next_right < r.right() - 0.5;
                            let cr = CornerRadius { nw: if tl { rad } else { 0 }, ne: if tr { rad } else { 0 }, sw: if bl { rad } else { 0 }, se: if br { rad } else { 0 } };
                            text_painter.rect_filled(r, cr, sel_style.fill);
                        }
                        sel_rects.push((si, r));
                    }
                }
            }
            // Guides d'indentation
            let in_member = member.is_some_and(|(a, b)| a <= line && line <= b);
            for level in (if in_member { member_level } else { 0 })..indents[i] / tab {
                let active = active_block.is_some_and(|(lv, a, b)| lv == level && line > a && line < b);
                let x = guide_x(level).round() + 0.5;
                if x > text_rect.left() {
                    let color = if active { theme::GUIDE_ACTIVE } else { theme::GUIDE };
                    text_painter.vline(x, y..=line_bottom, Stroke::new(1.0, color));
                }
            }
            // Séparateur de méthodes
            if opts.separators && self.separators.2.contains(&line) && member.is_none_or(|(a, _)| a != line) {
                text_painter.hline(text_rect.left()..=text_rect.right(), y.round() + 0.5, Stroke::new(1.0, theme::SEPARATOR));
            }
            // Couple de délimiteurs
            if let Some((a, b)) = pair {
                for p in [a, b] {
                    if p >= line_start && p < line_start + line_len.max(1) && doc.line_of(p) == line {
                        let c = p - line_start;
                        let ry = row_y(c);
                        let next_x = if row_y(c + 1) == ry { x_of(c + 1) } else { x_of(c) + m.char_w };
                        let r = Rect::from_min_max(pos2(x_of(c) - 0.5, ry + 2.0), pos2(next_x + 0.5, ry + m.line_h - 2.0));
                        text_painter.rect_filled(r, CornerRadius::same(3), theme::PAIR_FILL);
                        text_painter.rect_stroke(r, CornerRadius::same(3), Stroke::new(1.0, theme::PAIR_STROKE), StrokeKind::Inside);
                    }
                }
            }
            // Occurrences du nom sous le curseur : pastilles, ambrées là où on écrit.
            for &(a, b, write) in usages.get(&line).map_or(&[][..], |v| v.as_slice()) {
                let origin = line == caret.0 && a <= caret.1 && caret.1 <= b;
                for (x0, x1, ry) in segs(a, b) {
                    let r = Rect::from_min_max(pos2(x0 - 1.0, ry + 2.0), pos2(x1 + 1.0, ry + m.line_h - 2.0));
                    usage_mark(&text_painter, opts.usage_style, r, write, origin);
                }
            }
            // Indications : une pastille discrète sous chaque nom de paramètre.
            for (&(a, b), (_, label)) in laid.inlays.iter().zip(inlays.iter()) {
                let pa = laid.galley.pos_from_cursor(CCursor::new(a));
                if label == COLOR_INLAY {
                    continue;
                }
                let x0 = origin.x + pa.min.x;
                let x1 = origin.x + laid.galley.pos_from_cursor(CCursor::new(b.saturating_sub(1))).min.x;
                let ry = if laid.rows.is_empty() { y } else { origin.y + pa.min.y };
                let r = Rect::from_min_max(pos2(x0 - 1.0, ry + 3.5), pos2(x1 + 1.0, ry + m.line_h - 3.5));
                text_painter.rect_filled(r, CornerRadius::same(4), theme::INLAY_BG);
            }
            text_painter.galley(origin, laid.galley.clone(), theme::code_text());
            // Couleurs CSS : la pastille dans la place réservée devant la couleur.
            if inlays.iter().any(|x| x.1 == COLOR_INLAY) {
                let colors = css_colors(doc.language, &text, spans);
                let mut ci = colors.iter();
                for (&(a, b), (_, label)) in laid.inlays.iter().zip(inlays.iter()) {
                    if label != COLOR_INLAY {
                        continue;
                    }
                    let Some(&(col, color)) = ci.next() else { break };
                    let (pa, pb) = (laid.galley.pos_from_cursor(CCursor::new(a)), laid.galley.pos_from_cursor(CCursor::new(b)));
                    let ry = if laid.rows.is_empty() { y } else { origin.y + pa.min.y };
                    let c = pos2(origin.x + (pa.min.x + pb.min.x) / 2.0, ry + m.line_h / 2.0);
                    let d = (m.font.size * 0.62).min(m.char_w * 1.0);
                    // Un liseré clair seulement pour une couleur qui se confond avec le fond
                    // (presque noire, bleu nuit, presque transparente) : un rouge vif s'en passe.
                    let stroke = if swatch_hidden(color, theme::EDITOR_BG) { Stroke::new(1.0, Color32::from_white_alpha(110)) } else { Stroke::NONE };
                    text_painter.circle(c, d / 2.0, color, stroke);
                    // Survol : un anneau autour, il se clique (le pointeur main est posé en fin
                    // d'image, dans `color_picker`, pour ne pas être écrasé par celui du texte).
                    if hover_p.is_some_and(|q| q.distance(c) <= d / 2.0 + 2.0) {
                        text_painter.circle_stroke(c, d / 2.0 + 2.0, Stroke::new(1.2, theme::TEXT.gamma_multiply(0.85)));
                    }
                    // Un clic l'ouvre dans le sélecteur de couleur (voir `color_hits`).
                    if win.is_none() {
                        self.color_hits.push((Rect::from_center_size(c, vec2(d + 4.0, d + 4.0)), line, col));
                    }
                }
            }
            for &(col, c) in &laid.emoji {
                if let Some(tex) = crate::emoji::texture(ui.ctx(), c) {
                    let a = laid.galley.pos_from_cursor(CCursor::new(col));
                    let b = laid.galley.pos_from_cursor(CCursor::new(col + 1));
                    let side = (m.line_h * 0.82).min(m.font.size * 1.25);
                    let ry = if laid.rows.is_empty() { y } else { origin.y + a.min.y };
                    let center = pos2(origin.x + (a.min.x + b.min.x) / 2.0, ry + m.line_h / 2.0);
                    let r = Rect::from_center_size(center, vec2(side, side));
                    text_painter.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
            }
            // Compteur d'usages après une déclaration, comme les « code vision » d'IntelliJ.
            if let (Some(count), Some((name, col))) = (opts.usage_count, self.decls.1.get(&line)) {
                let n = count(line, name);
                let label = match n {
                    0 => crate::i18n::t("aucun usage").to_string(),
                    1 => crate::i18n::t("1 usage").to_string(),
                    n => crate::i18n::tr!("{} usages", n),
                };
                let font = FontId::proportional((m.font.size * 0.8).max(10.0));
                let g = ui.fonts_mut(|f| f.layout_no_wrap(label, font, theme::INLAY_TEXT));
                let x = tail_x + m.char_w * 2.0;
                let r = Rect::from_min_size(pos2(x, tail_y + (m.line_h - g.size().y) / 2.0), g.size());
                let resp = ui.interact(r.expand(2.0), ui.scope_id().with(("usages", line)), if opts.blocked { Sense::hover() } else { Sense::click() });
                let color = if resp.hovered() { theme::ACCENT_TEXT } else { theme::INLAY_TEXT };
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    text_painter.hline(r.x_range(), r.bottom(), Stroke::new(1.0, color.gamma_multiply(0.6)));
                }
                text_painter.galley_with_override_text_color(r.min, g, color);
                if resp.clicked() {
                    self.usages_click = Some(doc.line_start(line) + col);
                }
            }
            // Pause du débogueur : les valeurs des variables de la ligne, au bout du texte.
            if let Some((_, vals)) = opts.inline_values.iter().find(|v| v.0 == line) {
                let font = FontId::new(m.font.size * 0.9, m.font.family.clone());
                let g = ui.fonts_mut(|f| f.layout_no_wrap(vals.clone(), font, theme::INLAY_TEXT));
                let x = tail_x + m.char_w * 3.0;
                let r = Rect::from_min_size(pos2(x, tail_y + (m.line_h - g.size().y) / 2.0), g.size());
                text_painter.rect_filled(r.expand2(vec2(5.0, 1.0)), CornerRadius::same(4), theme::INLAY_BG);
                text_painter.galley_with_override_text_color(r.min, g, theme::mix(theme::INLAY_TEXT, theme::ACCENT_TEXT, 0.35));
            }
            // Une IA rédige pour cette ligne : son logo et son nom, au bout du texte.
            if let Some((_, icon, label)) = self.writing.as_ref().filter(|w| w.0 == line) {
                let s = (m.line_h * 0.62).round();
                let g = ui.fonts_mut(|f| f.layout_no_wrap(label.clone(), FontId::proportional(m.font.size * 0.78), theme::ACCENT_TEXT));
                let x = tail_x + m.char_w * 2.0;
                let chip = Rect::from_min_size(pos2(x, tail_y + (m.line_h - s - 6.0) / 2.0), vec2(s + g.size().x + 18.0, s + 6.0));
                text_painter.rect(chip, CornerRadius::same(6), crate::widgets::alpha(theme::ACCENT, 0.14), Stroke::new(1.0, crate::widgets::alpha(theme::ACCENT_TEXT, 0.35)), StrokeKind::Inside);
                crate::icons::paint_color(&text_painter, *icon, Rect::from_min_size(pos2(chip.left() + 5.0, chip.top() + 3.0), vec2(s, s)));
                text_painter.galley(pos2(chip.left() + s + 10.0, chip.center().y - g.size().y / 2.0), g, theme::ACCENT_TEXT);
            }
            // Lignes suivantes de la proposition : insérées sous la ligne du curseur.
            if let Some((_, gcol, _)) = ghost.filter(|g| g.0 == line) {
                // Le cadre de la proposition : sa partie sur la ligne du curseur, puis le bloc
                // des lignes suivantes (de leur premier caractère au plus long).
                let first_len: usize = self.ghost_colors.1.first().map_or(0, |p| p.iter().map(|(t, _)| t.chars().count()).sum());
                let d0 = to_display(&laid.map, gcol);
                let x0 = gx(d0);
                let x1 = gx(d0 + first_len);
                let gy0 = row_y(gcol);
                let mut block: Option<Rect> = None;
                for (k, parts) in self.ghost_colors.1.iter().enumerate().skip(1) {
                    let mut job = LayoutJob { wrap: egui::text::TextWrapping::no_max_width(), ..Default::default() };
                    for (piece, color) in parts {
                        job.append(piece, 0.0, TextFormat { font_id: m.font.clone(), color: *color, ..Default::default() });
                    }
                    let g = ui.fonts_mut(|f| f.layout_job(job));
                    let gy = line_bottom - m.line_h + k as f32 * m.line_h;
                    let left = text_rect.left() + pad - self.scroll.x;
                    let lead = parts.iter().map(|(t, _)| t.as_str()).collect::<String>().chars().take_while(|c| *c == ' ' || *c == '\t').count() as f32 * m.char_w;
                    if g.size().x > lead + 1.0 {
                        let r = Rect::from_min_max(pos2(left + lead, gy), pos2(left + g.size().x, gy + m.line_h));
                        block = Some(block.map_or(r, |b| b.union(r)));
                    }
                    text_painter.galley(pos2(left, gy + (m.line_h - g.size().y) / 2.0), g, theme::code_text());
                }
                let frame = |r: Rect| {
                    let r = r.expand2(vec2(3.0, -1.0));
                    text_painter.rect(r, CornerRadius::same(4), crate::widgets::alpha(theme::ACCENT, 0.07), Stroke::new(1.0, crate::widgets::alpha(theme::ACCENT_TEXT, 0.38)), StrokeKind::Inside);
                };
                let mut last = None;
                if x1 > x0 + 1.0 {
                    let r = Rect::from_min_max(pos2(x0, gy0), pos2(x1, gy0 + m.line_h));
                    frame(r);
                    last = Some(r);
                }
                if let Some(b) = block {
                    frame(b);
                    last = last.or(Some(b));
                }
                // L'étiquette IA, à droite du cadre : c'est une proposition, pas du code.
                if let Some(r) = last {
                    let s = (m.line_h * 0.62).round();
                    let chip = Rect::from_min_size(pos2(r.right() + 8.0, r.top() + (m.line_h - s - 4.0) / 2.0), vec2(s + 26.0, s + 4.0));
                    text_painter.rect_filled(chip, CornerRadius::same(5), crate::widgets::alpha(theme::ACCENT, 0.16));
                    crate::icons::paint_color(&text_painter, crate::icons::Icon::AiTenet, Rect::from_min_size(pos2(chip.left() + 4.0, chip.top() + 2.0), vec2(s, s)));
                    text_painter.text(pos2(chip.left() + s + 7.0, chip.center().y), egui::Align2::LEFT_CENTER, "IA", FontId::proportional(m.font.size * 0.72), theme::ACCENT_TEXT);
                }
            }
            // Région repliée : résumé cliquable après la ligne.
            if let Some(&(_, end)) = doc.folds.iter().find(|&&(a, _)| a == line) {
                let label = doc.fold_placeholder(end);
                let g = ui.fonts_mut(|f| f.layout_no_wrap(label, m.font.clone(), theme::MUTED));
                let x = tail_x + m.char_w;
                let r = Rect::from_min_size(pos2(x, tail_y + 3.0), vec2(g.size().x + m.char_w, m.line_h - 6.0));
                // Sélectionné avec sa ligne : le bloc caché l'est aussi (voir Document::sel_range).
                let (e0, e1) = (doc.line_end(line), doc.line_end(end));
                let selected = doc.sels.iter().any(|s| !s.is_empty() && {
                    let sr = doc.sel_range(s);
                    sr.start <= e0 && sr.end >= e1
                });
                text_painter.rect_filled(r, CornerRadius::same(4), if selected { theme::selection() } else { theme::RAISE_2 });
                text_painter.galley(pos2(r.left() + m.char_w * 0.5, tail_y + (m.line_h - g.size().y) / 2.0), g, theme::MUTED);
                if response.clicked() && pointer.is_some_and(|p| r.contains(p)) {
                    placeholder_click = Some(line);
                }
            }
            // Diagnostics : soulignés ondulés
            let mut worst: Option<Severity> = None;
            for d in opts.diagnostics.iter().filter(|d| d.line <= line && d.end_line >= line) {
                let a = if d.line == line { d.col.min(line_len) } else { 0 };
                let mut b = if d.end_line == line { d.end_col.min(line_len) } else { line_len };
                // Un diagnostic sans largeur (PHPStan ne donne que la ligne) souligne le code de la ligne.
                let (a, b2) = if b <= a {
                    let start = match win {
                        Some(_) => doc.rope.line(line).chars().take_while(|c| c.is_whitespace() && !matches!(c, '\n' | '\r')).count(),
                        None => text.chars().take_while(|c| c.is_whitespace()).count(),
                    };
                    (start.min(a.max(start)), line_len)
                } else {
                    (a, b)
                };
                b = b2.max(a + 1);
                let quiet = d.severity <= Severity::Weak && !opts.loud_weak;
                if !quiet && !d.fades() {
                    worst = worst.max(Some(d.severity));
                }
                for (x0, x1, ry) in segs(a, b.min(line_len)) {
                    let x1 = x1.max(x0 + m.char_w);
                    if d.fades() {
                        // Grisé plus haut : rien sous le nom, l'infobulle reste.
                    } else if quiet {
                        dotted(&text_painter, x0, x1, ry + m.line_h - 2.0, d.severity.color());
                    } else {
                        wavy(&text_painter, x0, x1, ry + m.line_h - 3.0, d.severity.color());
                    }
                    if let Some(p) = hover_pos
                        && p.y >= ry
                        && p.y < ry + m.line_h
                        && p.x >= x0 - 2.0
                        && p.x <= x1 + 2.0
                        && !hovered_diag.iter().any(|h| h.message == d.message && h.source == d.source)
                    {
                        hovered_diag.push(d);
                        hovered_line_y = ry + m.line_h;
                    }
                }
            }
            // Les étapes du chemin du problème sous le curseur : leur code teinté, et au bout de
            // la ligne leur numéro et ce qu'elles sont.
            let mut chip_x = tail_x + m.char_w * 2.0;
            // Une étape sur plusieurs lignes (« classe déclarée ici » : toute la classe) n'est
            // teintée que sur sa première ligne, sinon chaque ligne du fichier serait encadrée.
            for (k, r, sev) in trace.iter().filter(|(_, r, _)| r.line == line) {
                let color = sev.color();
                let whole = r.end_line == r.line && r.end_col <= r.col;
                if !whole {
                    let a = if r.line == line { r.col.min(line_len) } else { 0 };
                    let b = if r.end_line == line { r.end_col.min(line_len) } else { line_len };
                    for (x0, x1, ry) in segs(a, b.max(a + 1).min(line_len.max(a + 1))) {
                        let rr = Rect::from_min_max(pos2(x0 - 1.0, ry + 1.0), pos2(x1.max(x0 + m.char_w) + 1.0, ry + m.line_h - 1.0));
                        text_painter.rect(rr, CornerRadius::same(3), crate::widgets::alpha(color, 0.12), Stroke::new(1.0, crate::widgets::alpha(color, 0.45)), StrokeKind::Inside);
                    }
                }
                if r.line != line {
                    continue;
                }
                let font = FontId::proportional((m.font.size * 0.8).max(10.0));
                let num = ui.fonts_mut(|f| f.layout_no_wrap(k.to_string(), crate::widgets::semibold((m.font.size * 0.72).max(9.5)), theme::EDITOR_BG));
                let g = ui.fonts_mut(|f| f.layout_job(crate::diagview::rich_line(&r.label, font.size, theme::mix(theme::INLAY_TEXT, color, 0.35))));
                let d = (m.line_h - 5.0).max(num.size().y + 2.0);
                let chip = Rect::from_min_size(pos2(chip_x, tail_y + (m.line_h - d) / 2.0), vec2(d + 6.0 + g.size().x + 8.0, d));
                text_painter.rect(chip, CornerRadius::same((d / 2.0) as u8), theme::mix(theme::EDITOR_BG, color, 0.10), Stroke::new(1.0, crate::widgets::alpha(color, 0.35)), StrokeKind::Inside);
                let c = pos2(chip.left() + d / 2.0, chip.center().y);
                text_painter.circle_filled(c, d / 2.0 - 2.0, color);
                text_painter.galley(c - num.size() / 2.0, num, theme::EDITOR_BG);
                text_painter.galley(pos2(chip.left() + d + 4.0, chip.center().y - g.size().y / 2.0), g, theme::INLAY_TEXT);
                chip_x = chip.right() + m.char_w;
            }
            // Une erreur réellement survenue à l'exécution : un éclair à la place du point.
            let ran = opts.diagnostics.iter().filter(|d| d.source == crate::runtime::SOURCE && d.line == line).map(|d| d.severity).max();
            if let Some(sev) = worst.max(ran) {
                let c = pos2(rect.left() + gl.diag_x, y + m.line_h / 2.0);
                // Cliquable : un halo au survol annonce le menu (ignorer…).
                let hot = hover_p.is_some_and(|p| (p.x - c.x).abs() <= m.char_w.max(6.0) && p.y >= y && p.y < y + m.line_h);
                if hot {
                    painter.circle_filled(c, 7.0, crate::widgets::alpha(sev.color(), 0.18));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if let Some(rs) = ran {
                    let s = (m.line_h * 0.72).clamp(9.0, 15.0);
                    crate::icons::paint(&painter, crate::icons::Icon::Bolt, Rect::from_center_size(c, vec2(s, s)), rs.color());
                } else {
                    painter.circle_filled(c, if hot { 3.6 } else { 3.0 }, sev.color());
                }
            }
            if spark_line == Some(line) {
                spark_at = Some(pos2(x_of(line_len), row_y(line_len) + m.line_h / 2.0));
            }
            // Curseurs
            let live = focused || self.shared_caret;
            if live || doc.sels.len() > 1 {
                for s in &doc.sels {
                    if s.head >= line_start && s.head <= line_start + line_len && doc.line_of(s.head) == line {
                        let x = x_of(s.head - line_start);
                        let ry = row_y(s.head - line_start);
                        // Trait fin qui déborde un peu de la ligne en haut et en bas.
                        let r = Rect::from_min_size(pos2(x - 0.75, ry - m.line_h * 0.06), vec2(1.5, m.line_h * 1.12));
                        text_painter.rect_filled(r, CornerRadius::ZERO, if live { theme::CARET } else { theme::FAINT });
                    }
                }
            }
            // Numéro de ligne et marque de repliage
            let color = if cursor_lines.contains(&line) { theme::LINE_NUMBER_ACTIVE } else { theme::LINE_NUMBER };
            let bp = opts.breakpoints.iter().find(|b| b.0 == line).map(|b| b.1);
            let bp_hot = opts.debuggable && hover_p.is_some_and(|p| bp_zone.contains(p) && p.y >= y && p.y < y + m.line_h);
            let dot_c = pos2(rect.left() + gl.num_right - m.char_w * 0.9, y + m.line_h / 2.0);
            let dot_r = (m.line_h * 0.3).clamp(4.0, 7.5);
            if let Some(mark) = bp {
                // Comme IntelliJ : le point remplace le numéro de la ligne.
                paint_breakpoint(&painter, dot_c, dot_r, mark);
            } else if bp_hot {
                // Au survol : un point pâle annonce le clic.
                painter.circle_filled(dot_c, dot_r, crate::widgets::alpha(BREAKPOINT, 0.35));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            } else {
                let num = LineGalleys::with(|g| g.layout(ui, LayoutJob::simple((line + 1 + self.line_offset).to_string(), m.font.clone(), color, f32::INFINITY)));
                let num_x = rect.left() + gl.num_right - num.size().x;
                painter.galley(pos2(num_x, y + (m.line_h - num.size().y) / 2.0), num, color);
            }
            if opts.exec_line == Some(line) {
                paint_exec_arrow(&painter, pos2(rect.left() + (gl.bookmark.0 + gl.bookmark.1) / 2.0, y + m.line_h / 2.0), (m.line_h * 0.42).min(gl.badge.x * 0.9));
            }
            // Rangées suivantes d'une ligne coupée : une petite flèche à la place du numéro.
            // (seulement celles à l'écran : une ligne de plusieurs Mo en a des milliers)
            let top = line_vrows[i];
            for k in first_row.saturating_sub(top).max(1)..nrows.min(last_row.saturating_sub(top) + 1) {
                let cy = y + (k as f32 + 0.5) * m.line_h;
                let right = rect.left() + gl.num_right;
                painter.text(pos2(right, cy), egui::Align2::RIGHT_CENTER, "↪", FontId::proportional(m.font.size * 0.8), theme::GUIDE_ACTIVE);
            }
            // Signet : dans sa colonne, devant les numéros (à la taille du texte).
            let bm_c = pos2(rect.left() + (gl.bookmark.0 + gl.bookmark.1) / 2.0, y + m.line_h / 2.0);
            if let Some(&(_, digit)) = opts.numbered.iter().find(|b| b.0 == line) {
                // Signet numéroté : son chiffre dans une pastille.
                let r = Rect::from_center_size(bm_c, gl.badge);
                painter.rect_filled(r, (gl.badge.x * 0.22).round(), theme::ACCENT);
                painter.text(r.center(), egui::Align2::CENTER_CENTER, digit.to_string(), FontId::monospace(gl.badge_font), theme::EDITOR_BG);
            } else if opts.bookmarks.contains(&line) {
                // Ruban à encoche : deux quadrilatères convexes.
                let (x, cy) = (bm_c.x, bm_c.y);
                let (hw, hh) = ((gl.badge.x * 0.25).round(), (gl.badge.y * 0.4).round());
                let (top, bot, notch) = (cy - hh, cy + hh, cy + hh * 0.45);
                painter.add(Shape::convex_polygon(vec![pos2(x - hw, top), pos2(x, top), pos2(x, notch), pos2(x - hw, bot)], theme::ACCENT, Stroke::NONE));
                painter.add(Shape::convex_polygon(vec![pos2(x, top), pos2(x + hw, top), pos2(x + hw, bot), pos2(x, notch)], theme::ACCENT, Stroke::NONE));
            }
            // Héritage : ↑ redéfinit / implémente, ↓ redéfinie / implémentée ailleurs.
            if mark_w > 0.0
                && let Some(g) = opts.inherit.iter().find(|g| g.line == line)
            {
                let cy = y + m.line_h / 2.0;
                let both = g.up.is_some() && g.down.is_some();
                let slots = [(true, &g.up), (false, &g.down)];
                for (k, (up, mark)) in slots.iter().enumerate() {
                    let Some((implement, tip)) = mark else { continue };
                    let cx = if both { mark_zone.left() + mark_w * (0.27 + 0.46 * k as f32) } else { mark_zone.center().x };
                    let half = if both { mark_w * 0.25 } else { mark_w * 0.5 };
                    let zone = Rect::from_min_max(pos2(cx - half, y), pos2(cx + half, y + m.line_h));
                    let hot = hover_p.is_some_and(|p| zone.contains(p));
                    inherit_icon(&painter, pos2(cx, cy), *up, *implement, hot, m.line_h);
                    if hot {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        let _ = ui.interact(zone, ui.scope_id().with(("inherit", line, *up)), Sense::hover()).on_hover_text(tip.as_str());
                    }
                }
            }
            // Requête HTTP : triangle vert, plus vif au survol.
            if opts.run_lines.contains(&line) {
                let c = pos2(run_zone.center().x, y + m.line_h / 2.0);
                let hot = hover_p.is_some_and(|p| run_zone.contains(p) && p.y >= y && p.y < y + m.line_h);
                if hot {
                    painter.rect_filled(Rect::from_center_size(c, vec2(run_w - 2.0, m.line_h - 2.0)), CornerRadius::same(4), theme::SUCCESS.gamma_multiply(0.18));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let h = (m.line_h * 0.24).min(run_w * 0.3);
                let color = if hot { theme::mix(theme::SUCCESS, theme::TEXT, 0.25) } else { theme::SUCCESS };
                painter.add(Shape::convex_polygon(vec![pos2(c.x - h * 0.75, c.y - h), pos2(c.x + h, c.y), pos2(c.x - h * 0.75, c.y + h)], color, Stroke::NONE));
            }
            // keymap.json : ↺ remet le raccourci par défaut de la ligne.
            if opts.revert_lines.contains(&line) {
                let c = pos2(run_zone.center().x, y + m.line_h / 2.0);
                let zone = Rect::from_center_size(c, vec2(run_w - 2.0, m.line_h - 2.0));
                let hot = hover_p.is_some_and(|p| run_zone.contains(p) && p.y >= y && p.y < y + m.line_h);
                if hot {
                    painter.rect_filled(zone, CornerRadius::same(4), theme::ACCENT.gamma_multiply(0.22));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    let _ = ui.interact(zone, ui.scope_id().with(("revert", line)), Sense::hover()).on_hover_text(crate::i18n::t("Remettre le raccourci par défaut"));
                }
                painter.text(c, egui::Align2::CENTER_CENTER, "↺", FontId::proportional(m.font.size * 0.95), if hot { theme::TEXT } else { theme::ACCENT_TEXT });
            }
            // Test : ▶ pas encore lancé, ✓ réussi, ✗ en échec ; fond au survol.
            if let Some(&(_, state)) = opts.tests.iter().find(|t| t.0 == line) {
                let c = pos2(run_zone.center().x, y + m.line_h / 2.0);
                let hot = hover_p.is_some_and(|p| run_zone.contains(p) && p.y >= y && p.y < y + m.line_h);
                if hot {
                    painter.rect_filled(Rect::from_center_size(c, vec2(run_w - 2.0, m.line_h - 2.0)), CornerRadius::same(4), theme::SUCCESS.gamma_multiply(0.18));
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                crate::testrun::paint_state(&painter, c, (m.line_h * 0.26).min(run_w * 0.34), state);
            }
            // git blame : date et auteur, en petit, à gauche de la gouttière.
            if let Some(label) = opts.blame.and_then(|b| b.get(line)).filter(|l| !l.is_empty()) {
                let f = FontId::new(m.font.size * 0.82, m.font.family.clone());
                let g = ui.fonts_mut(|fo| fo.layout_no_wrap(label.chars().take(16).collect(), f, theme::FAINT));
                painter.galley(pos2(rect.left() + 6.0, y + (m.line_h - g.size().y) / 2.0), g, theme::FAINT);
            }
            let folded = doc.is_folded(line);
            if folded || (gutter_hovered && self.fold_marks.1.get(&line).copied().unwrap_or(false)) {
                let mark = if folded { "›" } else { "⌄" };
                let c = if folded { theme::ACCENT_TEXT } else { theme::FAINT };
                painter.text(pos2(fold_zone.center().x, y + m.line_h / 2.0), egui::Align2::CENTER_CENTER, mark, FontId::proportional(m.font.size), c);
            } else if self.return_marks.3.contains(&line) {
                return_mark(&painter, pos2(fold_zone.center().x - 4.0, y + m.line_h / 2.0), m.line_h);
            }
        }
        // Le remplacement en vue, dans une étiquette verte sous l'occurrence, au-dessus du code.
        if let (Some(at), Some((_, after))) = (preview_at, &self.replace_preview) {
            let green = theme::rgb(0x9ece6a);
            let shown = if after.is_empty() { "∅".to_string() } else { after.replace('\n', "⏎").replace('\t', "→") };
            let g = ui.painter().layout_no_wrap(shown, m.font.clone(), green);
            let chip = Rect::from_min_size(pos2(at.x - 5.0, at.y + 3.0), vec2(g.size().x + 10.0, m.line_h - 2.0));
            let p = ui.painter_at(text_rect);
            p.rect(chip.translate(vec2(0.0, 2.0)), 5.0, Color32::from_black_alpha(90), Stroke::NONE, StrokeKind::Inside);
            p.rect(chip, 5.0, theme::mix(theme::EDITOR_BG, green, 0.16), Stroke::new(1.0, crate::widgets::alpha(green, 0.7)), StrokeKind::Inside);
            // Petite pointe vers l'occurrence.
            let tip = pos2(chip.left() + 10.0, chip.top());
            p.add(Shape::convex_polygon(vec![pos2(tip.x - 4.0, tip.y + 0.5), pos2(tip.x, tip.y - 4.0), pos2(tip.x + 4.0, tip.y + 0.5)], theme::mix(theme::EDITOR_BG, green, 0.16), Stroke::NONE));
            p.galley(pos2(chip.left() + 5.0, chip.center().y - g.size().y / 2.0), g, green);
        }
        // Contour des sélections : une seule forme par sélection, coins arrondis.
        let sel_style = SelStyle::of(opts.selection_style);
        if !sel_style.classic && sel_style.stroke.a() > 0 {
            let sel_painter = ui.painter_at(text_rect);
            let mut k = 0;
            while k < sel_rects.len() {
                let si = sel_rects[k].0;
                let group: Vec<Rect> = sel_rects.iter().filter(|(x, _)| *x == si).map(|(_, r)| *r).collect();
                k += group.len().max(1);
                // Des lignes qui ne se touchent pas (une ligne vide sous une sélection commencée
                // plus loin) font des formes séparées.
                let mut runs: Vec<Vec<Rect>> = Vec::new();
                for r in group {
                    match runs.last_mut() {
                        Some(run) if run.last().is_some_and(|p| (p.bottom() - r.top()).abs() < 0.5 && p.left() < r.right() && p.right() > r.left()) => run.push(r),
                        _ => runs.push(vec![r]),
                    }
                }
                for run in runs {
                    let pts = selection_outline(&run);
                    if sel_style.glow {
                        sel_painter.add(Shape::closed_line(pts.clone(), Stroke::new(4.0, crate::widgets::alpha(sel_style.stroke, 0.12))));
                    }
                    sel_painter.add(Shape::closed_line(pts, Stroke::new(1.0, sel_style.stroke)));
                }
            }
        }
        if let Some(r) = member_rect {
            // Arêtes du verre : un contour à peine visible, un filet de lumière en haut qui
            // s'éteint vers les bords, un filet sombre en bas (l'épaisseur de la vitre).
            let radius = CornerRadius::same(MEMBER_RADIUS as u8);
            let r = r.shrink(0.5);
            match opts.member_bar {
                MemberBar::None => {}
                MemberBar::Thin => {
                    painter.rect_stroke(r, radius, Stroke::new(1.0, theme::MEMBER_RIM), StrokeKind::Middle);
                    painter.add(glint(r.top(), r.left() + MEMBER_RADIUS, r.right() - MEMBER_RADIUS, 0.22, theme::GLASS_GLINT));
                    painter.hline(r.left() + MEMBER_RADIUS..=r.right() - MEMBER_RADIUS, r.bottom() - 1.0, Stroke::new(1.0, theme::MEMBER_RIM_BOTTOM));
                }
                MemberBar::Dotted => {
                    painter.extend(egui::Shape::dashed_line(&rounded_path(r, MEMBER_RADIUS), Stroke::new(1.0, theme::MEMBER_RIM), 2.0, 3.0));
                }
            }
        }
        if let Some(line) = placeholder_click {
            doc.unfold_line(line);
        }

        // Marques git : barre verte (ajout), bleue (modification), triangle (suppression).
        if !opts.git_changes.is_empty() {
            let x = git_bar_x(fold_zone);
            let gp = painter.with_clip_rect(Rect::from_min_max(pos2(rect.left(), rect.top()), pos2(fold_zone.right(), rect.bottom())));
            let last_row = (gap.flat(self.scroll.y + rect.height()) / m.line_h).ceil() as usize + 1;
            let y_of = |line: usize| {
                let l = line.min(doc.len_lines().saturating_sub(1));
                rect.top() + gap.top(doc.line_to_vrow(l) as f32 * m.line_h) - self.scroll.y + if line >= doc.len_lines() { doc.line_rows(l) as f32 * m.line_h } else { 0.0 }
            };
            // Bas d'une ligne : sous sa dernière rangée.
            let bottom_of = |line: usize| {
                let l = line.min(doc.len_lines().saturating_sub(1));
                rect.top() + gap.bottom((doc.line_to_vrow(l) + doc.line_rows(l)) as f32 * m.line_h) - self.scroll.y
            };
            let hovered = hover_p.and_then(|p| git_change_at(doc, opts.git_changes, p, rect, fold_zone, m.line_h, self.scroll.y, gap));
            for (i, c) in opts.git_changes.iter().enumerate() {
                let (r0, r1) = (doc.line_to_vrow(c.lines.start.min(doc.len_lines().saturating_sub(1))), doc.line_to_vrow(c.lines.end.saturating_sub(1).min(doc.len_lines().saturating_sub(1))));
                if r1 + 1 < first_row || r0 > last_row {
                    continue;
                }
                let wide = hovered == Some(i);
                match c.kind {
                    tenet_core::diff::ChangeKind::Deleted => {
                        let y = y_of(c.lines.start);
                        let s = if wide { 5.5 } else { 4.5 };
                        gp.add(Shape::convex_polygon(vec![pos2(x - 1.0, y - s), pos2(x + s + 1.0, y), pos2(x - 1.0, y + s)], theme::GIT_DELETED, Stroke::NONE));
                    }
                    kind => {
                        let color = if kind == tenet_core::diff::ChangeKind::Added { theme::GIT_ADDED } else { theme::GIT_MODIFIED };
                        let (y0, y1) = (y_of(c.lines.start), bottom_of(c.lines.end.saturating_sub(1)));
                        let w = if wide { 5.0 } else { 3.0 };
                        gp.rect_filled(Rect::from_min_max(pos2(x, y0 + 1.0), pos2(x + w, y1 - 1.0)), 1.0, color);
                    }
                }
            }
            if hovered.is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }

        crate::prof::mark(&mut sp, "lignes: boucle");
        // ---- défilement collant : les en-têtes des blocs englobants sortis de l'écran, figés en
        // haut, poussés vers le haut quand la fin de leur bloc arrive.
        let max_sticky = opts.sticky_lines.min(((rect.height() / m.line_h) as usize) / 3);
        let stuck = self.sticky.update(doc, first_row, max_sticky);
        if !stuck.is_empty() {
            let last_line = doc.len_lines().saturating_sub(1);
            let tops: Vec<f32> = stuck
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    let end = l.scope.end.min(last_line);
                    let bottom = gap.bottom((doc.line_to_vrow(end) + doc.line_rows(end)) as f32 * m.line_h) - self.scroll.y;
                    sticky::top_of(i, m.line_h, bottom)
                })
                .collect();
            let height = tops.iter().map(|t| t + m.line_h).fold(0.0f32, f32::max);
            let band = Rect::from_min_size(rect.min, vec2(rect.width(), height));
            // Ombre douce sous la bande, puis un filet.
            painter.with_clip_rect(rect).add(egui::Shadow { offset: [0, 4], blur: 12, spread: 0, color: Color32::from_black_alpha(110) }.as_shape(band, 0.0));
            let stp = ui.painter_at(band);
            let tp = ui.painter_at(band.intersect(text_rect));
            // De l'intérieur vers l'extérieur : une ligne poussée glisse sous celle d'au-dessus.
            for (i, l) in stuck.iter().enumerate().rev() {
                let line = l.scope.header;
                let y = rect.top() + tops[i];
                let row = Rect::from_min_size(pos2(rect.left(), y), vec2(rect.width(), m.line_h));
                let hot = over_sticky.is_some_and(|(h, _)| h == line);
                stp.rect_filled(row, CornerRadius::ZERO, if hot { theme::STICKY_HOVER } else { theme::STICKY_BG });
                let laid = layout_line(ui, m, &l.text, &l.spans);
                let origin = pos2(text_rect.left() + pad - self.scroll.x, y + (m.line_h - laid.galley.size().y) / 2.0);
                tp.galley(origin, laid.galley.clone(), theme::code_text());
                let color = if hot { theme::LINE_NUMBER_ACTIVE } else { theme::LINE_NUMBER };
                let num = ui.fonts_mut(|f| f.layout_no_wrap((line + 1).to_string(), m.font.clone(), color));
                stp.galley(pos2(rect.left() + gl.num_right - num.size().x, y + (m.line_h - num.size().y) / 2.0), num, color);
                self.sticky_hits.push((row.intersect(band), line, i));
            }
            // Le plus extérieur d'abord : il est au-dessus quand deux lignes se chevauchent.
            self.sticky_hits.reverse();
            stp.hline(rect.x_range(), band.bottom() - 0.5, Stroke::new(1.0, theme::STICKY_RULE));
        }

        crate::prof::mark(&mut sp, "lignes: git+collant");
        // Bulle du diagnostic survolé
        // Pendant une pause, la valeur du débogueur arrivée sur ce mot prend sa place.
        let value_card = opts.debug_hover && opts.debug_card != Rect::NOTHING;
        self.diag_card_shown = hover_pos.is_some() && !hovered_diag.is_empty() && !value_card;
        if let Some(p) = hover_pos
            && !hovered_diag.is_empty()
            && !value_card
        {
            hovered_diag.sort_by_key(|d| std::cmp::Reverse(d.severity));
            hovered_diag.truncate(4);
            crate::diagview::card(ui, pos2(p.x, hovered_line_y), &hovered_diag);
        }

        // Complétion
        if self.completion.is_some() {
            let head = doc.primary().head;
            let (row, _) = screen_of(doc, head);
            let top = rect.top() + gap.top(row as f32 * m.line_h) - self.scroll.y;
            let prefix_chars = self.completion.as_ref().map_or(0, |c| c.prefix_chars);
            let from = head.saturating_sub(prefix_chars).max(doc.line_start(doc.line_of(head)));
            let (_, scol) = screen_of(doc, from);
            let x = text_rect.left() + pad - self.scroll.x + scol as f32 * m.char_w;
            let layer = egui::LayerId::new(egui::Order::Foreground, ui.scope_id().with("completion"));
            let metrics = crate::comppop::Metrics { font: &m.font, char_w: m.char_w, line_h: m.line_h };
            self.paint_completion(ui.ctx(), layer, doc, &metrics, x, (top, top + m.line_h), full);
        }

        crate::prof::mark(&mut sp, "lignes: complétion");
        // Champs du modèle en cours : un cadre autour de chacun, plus marqué pour l'actuel.
        if let Some(sn) = &self.snippet {
            let painter = ui.painter_at(text_rect);
            for (g, group) in sn.groups.iter().enumerate() {
                for &i in group {
                    let Some(r) = doc.tracked.get(i) else { continue };
                    let (l0, c0) = doc.line_col(r.start.min(doc.rope.len_chars()));
                    let (l1, c1) = doc.line_col(r.end.min(doc.rope.len_chars()));
                    if l0 != l1 {
                        continue;
                    }
                    let ((row, s0), (row1, s1)) = (screen_of(doc, doc.pos(l0, c0)), screen_of(doc, doc.pos(l1, c1)));
                    let y = rect.top() + gap.top(row as f32 * m.line_h) - self.scroll.y;
                    let x0 = text_rect.left() + pad - self.scroll.x + s0 as f32 * m.char_w;
                    let x1 = if row1 == row { text_rect.left() + pad - self.scroll.x + s1 as f32 * m.char_w } else { text_rect.right() - pad };
                    let fr = Rect::from_min_max(pos2(x0 - 2.0, y + 1.0), pos2(x1.max(x0 + 2.0) + 2.0, y + m.line_h - 1.0));
                    let color = if g == sn.current { theme::ACCENT } else { theme::mix(theme::SOLID, theme::ACCENT, 0.45) };
                    painter.rect_stroke(fr, 3.0, Stroke::new(1.0, color), StrokeKind::Outside);
                }
            }
        }

        crate::prof::mark(&mut sp, "lignes: dessin");
        // ---- bulles d'aide (paramètres au-dessus de l'appel, documentation sous le nom)
        let char_pos = |pos: usize| {
            let (row, scol) = screen_of(doc, pos);
            let x = text_rect.left() + pad - self.scroll.x + scol as f32 * m.char_w;
            (x, rect.top() + gap.top(row as f32 * m.line_h) - self.scroll.y)
        };
        let bounds = full;
        {
            let (x, y) = char_pos(doc.primary().head);
            self.caret_screen = pos2(x, y + m.line_h);
        }
        // Où tomberait le texte qu'on fait glisser.
        if let Some((drop, range)) = self.text_drag.as_ref().and_then(|d| Some((d.drop?, d.range.clone()))) {
            let (x, y) = char_pos(drop);
            let painter = ui.painter().with_clip_rect(text_rect);
            painter.rect_filled(Rect::from_min_size(pos2(x - 1.0, y), vec2(2.0, m.line_h)), 0.0, theme::ACCENT);
            // Ce qui sera déposé, sous le pointeur (pas dans le texte, où il couperait une ligne) :
            // la première ligne, dans ses couleurs, translucide ; « … » s'il y en a d'autres.
            let copy = ui.input(|i| i.modifiers.command || i.modifiers.alt);
            if drop_edits(doc, range.clone(), drop, copy).is_some()
                && let Some(p) = ui.input(|i| i.pointer.hover_pos())
            {
                let line = doc.line_of(range.start);
                let start_col = range.start - doc.line_start(line);
                let line_len = doc.line_len(line);
                let end_col = (range.end - doc.line_start(line)).min(line_len);
                let full = doc.line_text(line);
                // Sans l'indentation de tête ; au plus 120 caractères.
                let chars: Vec<char> = full.chars().collect();
                let mut c0 = start_col.min(chars.len());
                while c0 < end_col && chars[c0].is_whitespace() {
                    c0 += 1;
                }
                let c1 = end_col.min(c0 + 120).max(c0);
                let more = range.end > doc.line_start(line) + line_len || end_col > c1;
                let piece: String = chars[c0..c1].iter().collect();
                let spans: Vec<(usize, usize, Highlight)> = doc
                    .highlight_lines(line..line + 1)
                    .into_iter()
                    .next()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|(a, b, _)| *b > c0 && *a < c1)
                    .map(|(a, b, h)| (a.max(c0) - c0, b.min(c1) - c0, h))
                    .collect();
                let laid = layout_line(ui, m, &piece, &spans);
                let layer = egui::LayerId::new(egui::Order::Tooltip, ui.id().with("text-drag-ghost"));
                let gp = ui.ctx().layer_painter(layer);
                let gw = laid.galley.size().x;
                let dots_w = if more { m.char_w * 3.0 + 10.0 } else { 0.0 };
                let at = p + vec2(16.0, 14.0);
                let card = Rect::from_min_size(at, vec2(gw + dots_w + 16.0, m.line_h + 8.0));
                gp.rect_filled(card, 6.0, theme::SOLID.gamma_multiply(0.85));
                gp.rect_stroke(card, 6.0, egui::Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.5)), egui::StrokeKind::Inside);
                let mut faded = gp.clone();
                faded.multiply_opacity(0.6);
                let ty = card.center().y - laid.galley.size().y / 2.0;
                faded.galley(pos2(card.left() + 8.0, ty), laid.galley.clone(), theme::TEXT);
                if more {
                    let pill = Rect::from_min_size(pos2(card.left() + 8.0 + gw + 6.0, card.center().y - 7.0), vec2(m.char_w * 3.0 + 4.0, 14.0));
                    gp.rect_filled(pill, 4.0, theme::RAISE_2);
                    gp.text(pill.center(), egui::Align2::CENTER_CENTER, "…", egui::FontId::proportional(11.0), theme::MUTED);
                }
            }
        }
        let mut param_rect = Rect::NOTHING;
        if self.completion.is_none()
            && let Some(pp) = &self.param_popup
        {
            let (x, y) = char_pos(pp.anchor);
            let (cx, cy) = char_pos(doc.primary().head);
            // Au-dessus de la ligne de l'appel ; dessous s'il n'y a pas la place.
            let above = y - 6.0 > rect.top() + 60.0;
            let at = if above { pos2(x - 10.0, y.min(cy) - 4.0) } else { pos2(cx.min(x) - 10.0, cy + m.line_h + 4.0) };
            if y + m.line_h > rect.top() && y < rect.bottom() {
                let key = pp.anchor.wrapping_mul(31).wrapping_add(pp.arg.unwrap_or(0));
                if self.param_scroll.0 != key {
                    self.param_scroll = (key, 0.0, 0.0);
                }
                let d = crate::docpop::draw(ui, pp, at, above, &m.font, bounds, self.param_scroll.1);
                param_rect = d.rect;
                self.param_scroll.2 = d.max_scroll;
            }
        }
        self.param_rect = param_rect;
        // Ctrl + survol : le nom souligné comme un lien (Ctrl-clic y mène).
        if let Some(w) = self.link_word.clone()
            && doc.line_of(w.start) == doc.line_of(w.end)
        {
            let (x0, y) = char_pos(w.start);
            let (x1, _) = char_pos(w.end);
            let base = (y + m.line_h - 2.0).round() + 0.5;
            ui.painter().with_clip_rect(text_rect).hline(x0..=x1, base, Stroke::new(1.0, theme::ACCENT_TEXT));
        }
        self.doc_rect = Rect::NOTHING;
        self.doc_link = None;
        // La valeur du débogueur sous le mot ; la documentation sous elle (« en tête »).
        self.debug_card_at = self.debug_anchor.filter(|&a| a <= doc.rope.len_chars()).map(|a| {
            let (x, y) = char_pos(a);
            (pos2(x - 12.0, y + m.line_h + 4.0), y)
        });
        if let Some(dp) = &self.doc_popup {
            let (x, y) = char_pos(doc.word_at(dp.anchor).start);
            let card = opts.debug_card;
            let below = if card.is_positive() && card.top() > y { card.bottom() + 4.0 } else { y + m.line_h + 4.0 };
            let above = below + 200.0 > rect.bottom() && y > rect.top() + 200.0;
            let at = if above { pos2(x - 12.0, y - 4.0) } else { pos2(x - 12.0, below.max(param_rect.bottom() + 6.0)) };
            let key = dp.anchor.wrapping_mul(31).wrapping_add(dp.entries.len()).wrapping_mul(7).wrapping_add(usize::from(dp.short));
            if self.doc_scroll.0 != key {
                self.doc_scroll = (key, 0.0, 0.0);
            }
            let d = crate::docpop::draw(ui, dp, at, above, &m.font, bounds, self.doc_scroll.1);
            (self.doc_rect, self.doc_link, self.doc_scroll.2) = (d.rect, d.link, d.max_scroll);
        }

        crate::prof::mark(&mut sp, "bulles d'aide");
        // ---- minimap
        if let (Some((render, g)), Some(r)) = (mm_geom, &mm_resp) {
            self.paint_minimap(ui, r, doc, mm_rect, &g, render, opts);
            crate::prof::mark(&mut sp, "minimap");
        }
        self.ai_spark(ui, doc, text_rect, spark_at, m);
        self.color_picker(ui, doc);
        // ---- barres de défilement
        if let Some(vbar) = &vbar {
            self.vertical_scrollbar(ui, vbar, doc, rect, m, opts, max_y, content_h);
        }
        if hbar {
            let strip = Rect::from_min_max(pos2(full.left(), rect.bottom()), full.max);
            ui.painter_at(strip).rect_filled(strip, 0.0, theme::EDITOR_BG);
            self.horizontal_scrollbar(ui, Rect::from_min_max(pos2(text_rect.left(), rect.bottom()), pos2(rect.right(), full.bottom())), text_rect.width(), max_x);
        } else if self.embedded && !wrapping && max_x > 0.0 {
            // Un extrait : une barre fine sous son cadre, dans l'écart avec le suivant.
            let lane = Rect::from_min_max(pos2(text_rect.left(), full.bottom() + 4.0), pos2(rect.right(), full.bottom() + 12.0));
            self.horizontal_scrollbar(ui, lane, text_rect.width(), max_x);
        }
        if self.zoom_request != 0 {
            ui.ctx().request_repaint();
        }
        self.frame_us = started.elapsed().as_micros() as u64;
        crate::prof::mark(&mut sp, "barres");
        if let Some(p) = sp {
            p.finish("  éditeur");
        }
    }

    /// Une bulle de diagnostic est affichée sous la souris.
    pub fn diag_card_shown(&self) -> bool {
        self.diag_card_shown
    }

    /// La bulle de documentation est à l'écran (dernière image).
    #[cfg(test)]
    pub fn doc_shown(&self) -> bool {
        self.doc_rect.is_positive()
    }

    /// La position survolée par la souris (dans le texte), s'il y en a une.
    pub fn hovered(&self) -> Option<usize> {
        self.hover.map(|h| h.0)
    }

    /// La minimap : la miniature (textures en cache), les repères (recherche, diagnostics, git,
    /// curseurs) et la zone visible, plus claire au survol et pendant le glisser.
    #[allow(clippy::too_many_arguments)]
    fn paint_minimap(&mut self, ui: &Ui, r: &egui::Response, doc: &Document, area: Rect, g: &minimap::Geom, render: minimap::Render, opts: &ViewOptions) {
        let p = ui.painter_at(area);
        p.rect_filled(area, CornerRadius::ZERO, theme::EDITOR_BG);
        p.vline(area.left() + 0.5, area.y_range(), Stroke::new(1.0, theme::STICKY_RULE));
        let scroll = self.scroll.y;
        if self.minimap.paint(ui.ctx(), &p, area, doc, g, scroll, render) {
            ui.ctx().request_repaint();
        }
        if g.rows == 0 {
            return;
        }
        // Les lignes visibles dans la minimap : seuls leurs repères sont parcourus.
        let l0 = doc.vrow_to_line(g.row_at(0.0, scroll)).0;
        let l1 = doc.vrow_to_line(g.row_at(area.height(), scroll)).0;
        let x0 = area.left() + 4.0;
        let cw = render.col_w();
        let band = |line: usize| minimap::Minimap::line_band(area, g, scroll, doc, line);
        // Occurrences recherchées : un bloc ambré sur le mot.
        let matches = &self.find_matches;
        let from = matches.partition_point(|m| m.end <= doc.line_start(l0));
        for mr in matches[from..].iter().take(5000) {
            let line = doc.line_of(mr.start);
            if line > l1 {
                break;
            }
            if let Some((t, b)) = band(line) {
                let col = doc.visual_col(line, mr.start - doc.line_start(line)) as f32;
                let w = ((mr.end - mr.start) as f32 * cw).max(2.0);
                p.rect_filled(Rect::from_min_max(pos2(x0 + col * cw - 1.0, t - 1.0), pos2(x0 + col * cw + w + 1.0, b.max(t + 2.0) + 1.0)), 1.0, theme::WARNING.gamma_multiply(0.85));
            }
        }
        // Diagnostics : la ligne teintée, et un trait plein au bord droit.
        for d in opts.diagnostics.iter().filter(|d| (d.severity >= Severity::Warning || opts.loud_weak) && d.line >= l0 && d.line <= l1) {
            if let Some((t, b)) = band(d.line) {
                let b = b.max(t + 2.0);
                let c = d.severity.color();
                p.rect_filled(Rect::from_min_max(pos2(area.left(), t), pos2(area.right(), b)), 0.0, c.gamma_multiply(0.22));
                p.rect_filled(Rect::from_min_max(pos2(area.right() - 3.0, t - 0.5), pos2(area.right(), b + 0.5)), 0.0, c);
            }
        }
        // git : un trait au bord gauche, comme dans la gouttière.
        let last = doc.len_lines().saturating_sub(1);
        for c in opts.git_changes.iter().filter(|c| c.lines.start <= l1 + 1 && c.lines.end.max(c.lines.start + 1) > l0) {
            let a = c.lines.start.min(last);
            let Some((t, _)) = band(a) else { continue };
            let (color, b) = match c.kind {
                tenet_core::diff::ChangeKind::Deleted => (theme::GIT_DELETED, t + 2.0),
                kind => {
                    let e = c.lines.end.saturating_sub(1).clamp(a, last);
                    let b = band(e).map_or(area.bottom(), |x| x.1);
                    (if kind == tenet_core::diff::ChangeKind::Added { theme::GIT_ADDED } else { theme::GIT_MODIFIED }, b)
                }
            };
            p.rect_filled(Rect::from_min_max(pos2(area.left() + 1.0, t), pos2(area.left() + 3.0, b)), 0.0, color);
        }
        // Curseurs.
        for s in &doc.sels {
            let line = doc.line_of(s.head);
            if (l0..=l1).contains(&line)
                && let Some((t, b)) = band(line)
            {
                p.rect_filled(Rect::from_min_max(pos2(area.left(), t), pos2(area.right(), b.max(t + 2.0))), 0.0, theme::ACCENT.gamma_multiply(0.22));
            }
        }
        // La zone visible.
        let ctx = ui.ctx();
        let hover = ctx.animate_bool_with_time(r.id.with("mm-hover"), r.hovered() || r.dragged(), 0.14);
        let drag = ctx.animate_bool_with_time(r.id.with("mm-drag"), r.dragged(), 0.14);
        let top = area.top() + g.slider_top(scroll);
        let slider = Rect::from_min_size(pos2(area.left() + 1.0, top), vec2(area.width() - 1.0, g.slider_h().max(4.0)));
        let k = 0.045 + 0.035 * hover + 0.04 * drag;
        p.rect_filled(slider, CornerRadius::ZERO, Color32::from_white_alpha((255.0 * k) as u8));
        p.hline(slider.x_range(), slider.top() + 0.5, Stroke::new(1.0, Color32::from_white_alpha((255.0 * (k + 0.03)) as u8)));
        p.hline(slider.x_range(), slider.bottom() - 0.5, Stroke::new(1.0, Color32::from_white_alpha((255.0 * (k + 0.03)) as u8)));
    }

    /// La bande de la barre verticale, et la hauteur du pouce.
    /// L'étoile de l'IA locale au bout d'une sélection : elle paraît quand la sélection
    /// n'a plus bougé depuis un instant (pas pendant qu'on sélectionne ou qu'on tape) ; un clic
    /// ouvre l'agent, qui part de la sélection.
    fn ai_spark(&mut self, ui: &Ui, doc: &Document, text_rect: Rect, at: Option<Pos2>, m: &Metrics) {
        let now = ui.input(|i| i.time);
        self.spark_rect = None;
        let Some(p) = at else {
            self.spark_sel = (0, 0, now);
            return;
        };
        let s = doc.primary();
        let key = (s.anchor, s.head);
        if (self.spark_sel.0, self.spark_sel.1) != key {
            self.spark_sel = (key.0, key.1, now);
        }
        let held = ui.input(|i| i.pointer.any_down());
        let age = now - self.spark_sel.2;
        if held || age < 0.45 {
            if !held {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(460));
            }
            return;
        }
        let size = (m.line_h * 0.95).clamp(16.0, 24.0);
        let c = pos2((p.x + m.char_w * 1.5 + size / 2.0).min(text_rect.right() - size), p.y);
        let r = Rect::from_center_size(c, vec2(size, size));
        if !text_rect.contains_rect(r) {
            return;
        }
        let k = ((age - 0.45) / 0.18).clamp(0.0, 1.0) as f32;
        if k < 1.0 {
            ui.ctx().request_repaint();
        }
        self.spark_rect = Some(r);
        let resp = ui.interact(r, ui.scope_id().with("ai-spark"), Sense::hover());
        let h = crate::widgets::ease(ui.ctx(), resp.id, resp.hovered());
        let pt = ui.painter_at(text_rect);
        pt.circle_filled(c, size / 2.0, theme::SOLID.gamma_multiply(0.92 * k));
        pt.circle_stroke(c, size / 2.0, Stroke::new(1.0, crate::aiglyph::at(0.5).gamma_multiply((0.35 + 0.5 * h) * k)));
        crate::aiglyph::paint(&pt, Rect::from_center_size(c, vec2(size * 0.62, size * 0.62)), (0.8 + 0.2 * h) * k, 0.0);
        // Le clic est pris à l'appui, avant l'éditeur (voir `spark_rect`).
        resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(crate::i18n::t("Demander à l'agent local, à partir de la sélection"));
    }

    /// Le sélecteur de couleur ouvert par une pastille. La couleur choisie est écrite une seule
    /// fois, dans sa forme d'origine, quand on le ferme par un clic ailleurs (un seul Ctrl-Z la
    /// défait) ; Échap le ferme sans rien changer.
    fn color_picker(&mut self, ui: &Ui, doc: &mut Document) {
        if !self.color_hits.is_empty()
            && let Some(q) = ui.input(|i| i.pointer.hover_pos())
            && self.color_hits.iter().any(|h| h.0.contains(q))
            && ui.ctx().layer_id_at(q).is_none_or(|l| l == ui.layer_id())
        {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let Some(p) = &mut self.color_pick else { return };
        // Le texte a changé sous le sélecteur (autre modification) : on le ferme.
        let here = (p.line < doc.len_lines()).then(|| color_spans(&doc.line_text(p.line)).into_iter().find(|s| s.0 == p.col && s.1 == p.len)).flatten();
        // Rien n'est écrit pendant qu'on choisit : la couleur l'est une seule fois, à la
        // fermeture par un clic ailleurs ; Échap ferme sans rien changer.
        let cancel = here.is_none() || ui.input(|i| i.key_pressed(egui::Key::Escape));
        let commit = p.area.is_some_and(|a| ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|q| !a.contains(q))));
        if cancel || commit {
            if commit && !cancel && p.wheel.color() != p.wheel.original {
                let start = doc.line_start(p.line) + p.col;
                let orig: String = doc.rope.slice(start..start + p.len).to_string();
                let new = format_color(&orig, p.wheel.color());
                if new != orig {
                    doc.seal_history();
                    doc.apply(vec![(start..start + p.len, new)], tenet_core::history::Kind::Other);
                    doc.seal_history();
                }
            }
            self.color_pick = None;
            return;
        }
        // Dessous la pastille, ou dessus si l'écran s'arrête avant.
        let margin = 10.0;
        let size = vec2(crate::colorwheel::WIDTH, crate::colorwheel::HEIGHT) + vec2(margin, margin) * 2.0;
        let screen = ui.ctx().content_rect();
        let below = p.swatch.bottom() + 6.0;
        let y = if below + size.y <= screen.bottom() - 4.0 { below } else { (p.swatch.top() - 6.0 - size.y).max(screen.top() + 4.0) };
        let x = p.swatch.left().min(screen.right() - size.x - 4.0).max(screen.left() + 4.0);
        let resp = egui::Area::new(ui.scope_id().with("color-pick"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos2(x, y))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).inner_margin(margin).corner_radius(10.0).show(ui, |ui| {
                    ui.set_width(crate::colorwheel::WIDTH);
                    p.wheel.show(ui);
                });
            });
        p.area = Some(resp.response.rect);
    }

    fn vertical_track(full: Rect, rect: Rect, content_h: f32) -> (Rect, f32) {
        let track = Rect::from_min_max(pos2(full.right() - SCROLLBAR_W, full.top()), pos2(full.right(), rect.bottom()));
        let th = (track.height() * (rect.height() / (content_h + rect.height() * 0.5))).clamp(40.0, track.height());
        (track, th)
    }

    /// Ce que fait le pointeur sur la barre verticale (saisir et glisser le pouce, cliquer dans
    /// la bande), appliqué au défilement de cette image ; la réponse sert ensuite au dessin.
    #[allow(clippy::too_many_arguments)]
    fn vertical_scrollbar_input(&mut self, ui: &Ui, full: Rect, rect: Rect, max_y: f32, content_h: f32, smooth: bool, magnet: &dyn Fn(f32) -> Option<(usize, usize)>) -> egui::Response {
        let (track, th) = Self::vertical_track(full, rect, content_h);
        self.vbar = track;
        let r = ui.interact(track, ui.scope_id().with("vscroll"), Sense::click_and_drag());
        if max_y > 0.0 {
            let ty = track.top() + (track.height() - th) * (self.scroll.y / max_y).clamp(0.0, 1.0);
            let thumb = Rect::from_min_size(pos2(track.left() + 1.0, ty), vec2(SCROLLBAR_W - 1.0, th));
            if r.drag_started()
                && let Some(q) = r.interact_pointer_pos()
            {
                self.thumb_grab = Some(if thumb.contains(q) { q.y - thumb.top() } else { th / 2.0 });
            }
            if let (Some(grab), Some(q)) = (self.thumb_grab, r.interact_pointer_pos())
                && (r.dragged() || r.drag_started())
            {
                let f = ((q.y - grab - track.top()) / (track.height() - th)).clamp(0.0, 1.0);
                self.scroll_to(f * max_y, false);
            }
            if r.clicked()
                && let Some(q) = r.interact_pointer_pos()
                && let Some(hit) = magnet(q.y)
            {
                self.magnet_hit = Some(hit);
            } else if r.clicked()
                && let Some(q) = r.interact_pointer_pos()
            {
                let f = ((q.y - th / 2.0 - track.top()) / (track.height() - th)).clamp(0.0, 1.0);
                self.scroll_to(f * max_y, smooth);
                ui.ctx().request_repaint();
            }
        }
        if r.drag_stopped() {
            self.thumb_grab = None;
        }
        r
    }

    /// Barre verticale à la csvfab : glisser le pouce défile sans délai, un clic dans la bande y
    /// saute ; la bande porte des repères (erreurs, avertissements, occurrences, curseurs,
    /// méthodes) et, au survol, une bulle dit la ligne et la méthode qui s'y trouvent.
    /// (Le pointeur est traité avant, par `vertical_scrollbar_input`.)
    #[allow(clippy::too_many_arguments)]
    fn vertical_scrollbar(&mut self, ui: &Ui, r: &egui::Response, doc: &Document, rect: Rect, m: &Metrics, opts: &ViewOptions, max_y: f32, content_h: f32) {
        let track_r = self.vbar;
        let painter = ui.painter_at(track_r);
        let style = scrollbar_style(opts.scrollbar_style);
        let radius = opts.scrollbar_radius;
        let hot = r.hovered() || r.dragged();
        // Transitions : survol et saisie animés (le cadre d'origine garde ses trois paliers).
        let ctx = ui.ctx();
        let hover_k = ctx.animate_bool_with_time(r.id.with("sb-hover"), hot, 0.14);
        let drag_k = ctx.animate_bool_with_time(r.id.with("sb-drag"), r.dragged(), 0.14);
        track_bg(&painter, style, track_r, hover_k);
        let track = track_r;
        let total_lines = doc.len_lines().max(1) as f32;
        // Position dans la bande proportionnelle aux lignes affichées (repliage compris).
        let rows = doc.visible_vrows().max(1) as f32;
        let y_of_line = |line: usize| track.top() + track.height() * (doc.line_to_vrow(line) as f32 / rows);
        let _ = total_lines;
        // Le repère qu'un clic à cette hauteur atteindrait (le même choix que l'entrée).
        let near = |y: f32| {
            opts.diagnostics
                .iter()
                .filter(|d| d.severity >= Severity::Warning || opts.loud_weak)
                .filter(|d| (y_of_line(d.line) - y).abs() <= 6.0)
                .min_by(|a, b| ((y_of_line(a.line) - y).abs().round(), std::cmp::Reverse(a.severity)).partial_cmp(&((y_of_line(b.line) - y).abs().round(), std::cmp::Reverse(b.severity))).unwrap_or(std::cmp::Ordering::Equal))
        };

        // Le pouce : son corps est peint avant les repères (erreurs, avertissements, recherche,
        // git), qui restent ainsi toujours visibles par-dessus ; ses bords viennent après.
        let geom = (max_y > 0.0).then(|| {
            let th = (track.height() * (rect.height() / (content_h + rect.height() * 0.5))).clamp(40.0, track.height());
            let ty = track.top() + (track.height() - th) * (self.scroll.y / max_y);
            (th, Rect::from_min_size(pos2(track_r.left() + 1.0, ty), vec2(SCROLLBAR_W - 1.0, th)))
        });
        let level = if r.dragged() { 2u8 } else if hot { 1 } else { 0 };
        let look = ThumbLook { style, k: if style == "frame" { [0.0f32, 0.5, 1.0][level as usize] } else { 0.5 * hover_k + 0.5 * drag_k }, hover: hover_k, drag: drag_k, radius };
        if let Some((_, thumb)) = geom {
            thumb_body(&painter, &look, look.shape(thumb));
            // Survol hors du pouce : son fantôme là où un clic l'amènera.
            if level == 1
                && let Some(q) = r.hover_pos()
                && !thumb.contains(q)
            {
                let th = thumb.height();
                // Près d'un repère, le fantôme montre où le clic aimanté amènera : la ligne au
                // milieu de l'écran.
                let y = match near(q.y) {
                    Some(d) => {
                        let s = (doc.line_to_vrow(d.line) as f32 * m.line_h - (rect.height() - m.line_h) / 2.0).clamp(0.0, max_y);
                        track.top() + (track.height() - th) * (s / max_y)
                    }
                    None => (q.y - th / 2.0).clamp(track.top(), track.bottom() - th),
                };
                let ghost = Rect::from_min_size(pos2(thumb.left(), y), thumb.size());
                thumb_ghost(&painter, &look, look.shape(ghost));
            }
        }
        // Repères : occurrences, diagnostics, curseurs.
        let lane = |x0: f32, x1: f32, y: f32, color: Color32, h: f32| {
            painter.rect_filled(Rect::from_min_max(pos2(track_r.left() + x0, y - h / 2.0), pos2(track_r.left() + x1, y + h / 2.0)), 1.0, color);
        };
        if self.find_matches.len() < 20_000 {
            let mut last = f32::MIN;
            for mr in self.find_matches.iter() {
                let y = y_of_line(doc.line_of(mr.start));
                if y - last >= 1.0 {
                    lane(3.0, SCROLLBAR_W - 3.0, y, theme::WARNING.gamma_multiply(0.55), 2.0);
                    last = y;
                }
            }
        }
        // Modifications git : une bande à droite, de la hauteur du bloc (ajout vert,
        // modification bleue, suppression : un trait gris).
        for c in opts.git_changes {
            let last = doc.len_lines().saturating_sub(1);
            let y0 = y_of_line(c.lines.start.min(last));
            let (color, y1) = match c.kind {
                tenet_core::diff::ChangeKind::Deleted => (theme::GIT_DELETED, y0 + 2.0),
                tenet_core::diff::ChangeKind::Added => (theme::GIT_ADDED, y_of_line(c.lines.end.min(last + 1).saturating_sub(1)) + track.height() * doc.line_rows(c.lines.end.min(last + 1).saturating_sub(1)) as f32 / rows),
                tenet_core::diff::ChangeKind::Modified => (theme::GIT_MODIFIED, y_of_line(c.lines.end.min(last + 1).saturating_sub(1)) + track.height() * doc.line_rows(c.lines.end.min(last + 1).saturating_sub(1)) as f32 / rows),
            };
            let y1 = y1.max(y0 + 2.0);
            painter.rect_filled(Rect::from_min_max(pos2(track_r.right() - 6.0, y0 - 1.0), pos2(track_r.right() - 2.0, y1)), 1.0, color);
        }
        // Les erreurs en dernier : jamais cachées sous un avertissement de la même ligne.
        let mut marks: Vec<&Diagnostic> = opts.diagnostics.iter().filter(|d| d.severity >= Severity::Warning || opts.loud_weak).collect();
        marks.sort_by_key(|d| d.severity);
        for d in marks {
            let y = y_of_line(d.line);
            let (x0, x1) = if d.severity == Severity::Error { (2.0, SCROLLBAR_W - 2.0) } else { (4.0, SCROLLBAR_W - 4.0) };
            lane(x0, x1, y, d.severity.color(), 3.0);
        }
        for s in &doc.sels {
            lane(1.0, 4.0, y_of_line(doc.line_of(s.head)), theme::ACCENT, 3.0);
        }

        if let Some((_, thumb)) = geom {
            if r.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            }
            thumb_edges(&painter, &look, look.shape(thumb));

            // Bulle : ligne et méthode à cet endroit (ou au centre de l'écran pendant le glisser).
            if let Some(q) = r.hover_pos().or(r.interact_pointer_pos()).filter(|_| hot) {
                let row = if r.dragged() { ((self.scroll.y + rect.height() / 2.0) / m.line_h) as usize } else { (((q.y - track.top()) / track.height()).clamp(0.0, 1.0) * rows) as usize };
                let snapped = near(q.y).filter(|_| !r.dragged());
                let line = snapped.map_or(doc.vrow_to_line(row).0, |d| d.line);
                let mut text = tr!("Ligne {}", line + 1);
                if let Some(item) = doc.outline_cached().and_then(|o| o.iter().rev().find(|i| i.top_line <= line)) {
                    text = format!("{text} · {}", item.name);
                }
                if let Some(d) = snapped {
                    text = format!("{text}\n{}", d.message.chars().take(90).collect::<String>());
                }
                let g = ui.fonts_mut(|f| f.layout(text, FontId::proportional(12.5), theme::TEXT, 420.0));
                let tr = Rect::from_min_size(pos2(track_r.left() - 10.0 - g.size().x - 18.0, q.y - g.size().y / 2.0 - 5.0), g.size() + vec2(18.0, 10.0));
                let fg = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, ui.scope_id().with("strip-tip")));
                fg.add(egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(110) }.as_shape(tr, 6.0));
                fg.rect(tr, 6.0, theme::SOLID, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
                fg.galley(tr.min + vec2(9.0, 5.0), g, theme::TEXT);
            }
        }
    }

    fn horizontal_scrollbar(&mut self, ui: &Ui, lane: Rect, text_w: f32, max_x: f32) {
        let painter = ui.painter_at(lane.intersect(ui.clip_rect()));
        if max_x <= 0.0 {
            return;
        }
        let r = ui.interact(lane, ui.scope_id().with("hscroll"), Sense::click_and_drag());
        let hot = r.hovered() || r.dragged();
        let tw = (lane.width() * text_w / (text_w + max_x)).max(30.0);
        let tx = lane.left() + (lane.width() - tw) * (self.scroll.x / max_x);
        let thumb = Rect::from_min_size(pos2(tx, lane.top() + 2.0), vec2(tw, lane.height() - 4.0));
        if r.drag_started()
            && let Some(q) = r.interact_pointer_pos()
        {
            self.hthumb_grab = Some(if thumb.contains(q) { q.x - thumb.left() } else { tw / 2.0 });
        }
        if let (Some(grab), Some(q)) = (self.hthumb_grab, r.interact_pointer_pos())
            && (r.dragged() || r.drag_started())
        {
            let f = ((q.x - grab - lane.left()) / (lane.width() - tw)).clamp(0.0, 1.0);
            self.target.x = f * max_x;
            self.scroll.x = self.target.x;
        }
        if r.drag_stopped() {
            self.hthumb_grab = None;
        }
        painter.rect_filled(thumb, 4.0, if hot { Color32::from_white_alpha(38) } else { Color32::from_white_alpha(18) });
    }

    // ------------------------------------------------------------------ complétion

    fn doc_words(&mut self, doc: &Document) -> Arc<Vec<String>> {
        let stale = self.words.0.is_none_or(|t| t.elapsed().as_secs_f32() > 1.5);
        if stale {
            let mut set = HashSet::new();
            let mut word = String::new();
            // Un gros fichier : les mots des 200 000 caractères autour du curseur (tout lire
            // prendrait des dizaines de ms, en pleine frappe, toutes les 1,5 s).
            const AROUND: usize = 100_000;
            let (len, head) = (doc.rope.len_chars(), doc.primary().head.min(doc.rope.len_chars()));
            let (a, b) = if len > 2 * AROUND { (head.saturating_sub(AROUND), (head + AROUND).min(len)) } else { (0, len) };
            // PHP : un `$` au milieu commence une variable ("status$type" : `status`, `$type`).
            let php = doc.language == tenet_core::Language::Php;
            for chunk in doc.rope.slice(a..b).chunks() {
                for c in chunk.chars() {
                    if php && c == '$' && !word.is_empty() {
                        if word.chars().count() >= 3 && !word.starts_with(|c: char| c.is_ascii_digit()) {
                            set.insert(std::mem::take(&mut word));
                        }
                        word.clear();
                        word.push(c);
                    } else if is_word_char(c) {
                        word.push(c);
                    } else if !word.is_empty() {
                        if word.chars().count() >= 3 && !word.starts_with(|c: char| c.is_ascii_digit()) {
                            set.insert(std::mem::take(&mut word));
                        }
                        word.clear();
                    }
                }
            }
            if word.chars().count() >= 3 {
                set.insert(word);
            }
            let mut v: Vec<String> = set.into_iter().collect();
            v.sort_unstable();
            self.words = (Some(Instant::now()), Arc::new(v));
        }
        self.words.1.clone()
    }

    /// Complétion à partir des mots du fichier et des symboles du projet. `forced` : Ctrl-Espace,
    /// même avec un préfixe court.
    pub fn update_completion(&mut self, doc: &Document, forced: bool) {
        self.update_completion_words(doc, forced);
        self.add_emmet_item(doc);
    }

    fn update_completion_words(&mut self, doc: &Document, forced: bool) {
        let head = doc.primary().head;
        let line_start = doc.line_start(doc.line_of(head));
        let mut start = head;
        // Un mot de plus de 256 caractères (ligne sans espace de plusieurs Mo) : rien à
        // proposer, et pas de parcours de toute la ligne.
        let limit = head.saturating_sub(256).max(line_start);
        let mut back = doc.rope.chars_at(head);
        // PHP : le mot commence au plus tard à son `$`.
        let php = doc.language == tenet_core::Language::Php;
        while start > limit {
            match back.prev() {
                Some(c) if is_word_char(c) => {
                    start -= 1;
                    if php && c == '$' {
                        break;
                    }
                }
                _ => break,
            }
        }
        if start == limit && limit > line_start && is_word_char(doc.rope.char(limit - 1)) {
            self.completion = None;
            return;
        }
        let prefix: String = doc.rope.slice(start..head).to_string();
        let meaningful = prefix.trim_start_matches('$').chars().count();
        let before = |k: usize| if start >= k { doc.rope.slice(start - k..start).to_string() } else { String::new() };
        let trigger = if before(2) == "->" {
            Some('>')
        } else if before(2) == "::" {
            Some(':')
        } else if before(1) == "." && doc.language != tenet_core::Language::Php {
            Some('.')
        } else {
            None
        };
        if forced || meaningful >= 1 || trigger.is_some() {
            self.lsp_wanted = Some((head, trigger));
        }
        if doc.sels.len() == 1 {
            // Le dernier résultat de l'analyse, s'il vaut encore ici : la liste suit la frappe
            // sans attendre.
            let cached = self.smart_cache.as_ref().filter(|cache| {
                cache.exclusive
                    && cache.anchor <= head
                    && head - cache.anchor <= 80
                    && doc.rope.slice(cache.anchor..head).chars().all(|c| is_word_char(c) || c == '/' || c == '.' || c == '-')
                    && Self::text_before(doc, cache.anchor) == cache.before
            });
            if let Some(cache) = cached {
                let typed: String = doc.rope.slice(cache.anchor..head).to_string();
                let mut items = rank_items(&cache.items, &typed);
                let receiver = cache.receiver.clone();
                // Ce que le serveur avait ajouté reste, filtré, jusqu'à sa prochaine réponse.
                for w in self.carried(&typed).into_iter().filter(|w| !w.smart) {
                    if !items.iter().any(|o| o.label.trim_start_matches('$') == w.label.trim_start_matches('$') || o.insert == w.insert) {
                        items.push(w);
                    }
                }
                self.set_completion(items, typed.chars().count(), receiver, false);
                return;
            }
            if trigger.is_some() || forced || meaningful >= 1 {
                self.smart_wanted = Some((head, forced));
            }
        }
        let postfix = self.postfix_items(doc, start, &prefix);
        // Ce que l'analyse et le serveur ont déjà proposé, filtré : la fenêtre reste ouverte
        // jusqu'à leurs nouvelles réponses au lieu de disparaître à chaque frappe.
        let carried = if meaningful >= 1 || trigger.is_some() { self.carried(&prefix) } else { Vec::new() };
        let receiver = self.completion.as_ref().map(|c| c.receiver.clone()).unwrap_or_default();
        if !forced && meaningful < 2 && postfix.is_empty() {
            self.set_completion(carried, prefix.chars().count(), receiver, false);
            return;
        }
        // Membres (après -> :: .) : les mots du fichier n'ont rien à y faire, l'analyse et le
        // serveur répondront.
        if trigger.is_some() {
            let mut items = postfix;
            items.extend(carried);
            self.set_completion(items, prefix.chars().count(), receiver, false);
            return;
        }
        let words = self.doc_words(doc);
        let symbols = self.symbols.clone();
        let lower = prefix.to_lowercase();
        // (nom, source : 0 mot du fichier, 1 nom du projet, 2 intégré au langage).
        let mut items: Vec<(&str, u8)> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let variable = prefix.starts_with('$');
        // Fonctions et classes du langage, si sa documentation est déjà décompressée (sur un
        // autre fil, à l'ouverture du fichier) : une dichotomie, jamais d'attente.
        let db = crate::comppop::db_of(doc.language).filter(|db| !variable && tenet_core::docs::loaded(*db));
        let candidates = words
            .iter()
            .filter(|w| crate::project::starts_with_lower(w, &lower))
            .map(|w| (w.as_str(), 0))
            .chain((!variable).then(|| symbols.with_prefix(&lower).take(200)).into_iter().flatten().map(|w| (&**w, 1)))
            .chain(db.map(|db| tenet_core::docs::free_with_prefix(db, &lower).take(400)).into_iter().flatten().map(|f| (f.name, 2)));
        for (w, src) in candidates {
            if w != prefix && seen.insert(w) {
                items.push((w, src));
            }
        }
        // Les mots qui commencent avec la même casse d'abord, puis les plus courts, ceux du
        // fichier et du projet avant ceux du langage.
        items.sort_by_key(|&(w, src)| (!w.starts_with(&prefix), w.len(), src));
        let current = doc.path.as_deref();
        let index = self.index.as_deref();
        // Les noms du projet de la même famille de langage seulement (pas de fonctions JS dans
        // un fichier PHP) : vérifié dans l'ordre, jusqu'aux dix premiers retenus.
        let family = crate::comppop::family_at(doc, head);
        let mut kept = 0;
        items.retain(|&(w, src)| {
            if kept >= 10 {
                return false;
            }
            let ok = src != 1 || index.is_none_or(|ix| ix.declared(w).iter().any(|s| crate::comppop::path_family(&s.path) == family && family.is_some()));
            kept += usize::from(ok);
            ok
        });
        // Ce que l'analyse (classe à importer, argument nommé) et le serveur ont déjà proposé
        // reste devant, à la place où leurs réponses le remettront.
        let mut list: Vec<CompItem> = carried;
        for &(w, _) in &items {
            if !list.iter().any(|k| k.label == w) {
                list.push(CompItem::named(w, doc.language, family, index, current));
            }
        }
        // Puis les modèles de code dont l'abréviation commence par le préfixe, et les postfixes.
        if !variable && meaningful >= 1 && postfix.is_empty() {
            for t in crate::snippets::for_language(doc.language).into_iter().filter(|t| t.abbr.to_lowercase().starts_with(&lower)).take(4) {
                list.push(CompItem { label: t.abbr.clone(), insert: t.abbr.clone(), detail: t.desc.clone(), highlight: Some(Highlight::Keyword), depth: 6, template: Some(Box::new(t)), kind: crate::comppop::Kind::Snippet, ..Default::default() });
            }
        }
        // Après `expr.`, les postfixes passent devant (c'est eux qu'on vient chercher).
        if !postfix.is_empty() {
            list.splice(0..0, postfix);
        }
        self.set_completion(list, prefix.chars().count(), String::new(), false);
    }

    /// Dessine la liste de complétion (mot à `word_x`, ligne du curseur `line`) ; retient sa
    /// largeur et son côté pour les images suivantes. Renvoie le cadre.
    #[allow(clippy::too_many_arguments)]
    fn paint_completion(&mut self, ctx: &egui::Context, layer: egui::LayerId, doc: &Document, metrics: &crate::comppop::Metrics, word_x: f32, line: (f32, f32), bounds: Rect) -> Rect {
        let index = self.index.clone();
        let Some(c) = &mut self.completion else { return Rect::NOTHING };
        // La documentation de la ligne choisie, cherchée une fois par choix.
        if c.doc.as_ref().is_none_or(|d| d.0 != c.selected) {
            let found = c.items.get(c.selected).and_then(|it| crate::comppop::documentation(it, doc.language, index.as_deref()));
            c.doc = Some((c.selected, found));
        }
        let head = doc.primary().head;
        let from = head.saturating_sub(c.prefix_chars).max(doc.line_start(doc.line_of(head)));
        let typed: String = doc.rope.slice(from..head).to_string();
        let shown = crate::comppop::Shown { items: &c.items, selected: c.selected, typed: &typed, receiver: &c.receiver, doc: c.doc.as_ref().and_then(|d| d.1.as_ref()), lang: doc.language };
        let (r, above) = crate::comppop::draw(ctx, layer, &shown, metrics, word_x, line, bounds, c.width, c.above);
        c.width = c.width.max(r.width());
        c.above = Some(above);
        r
    }

    /// Remplace la liste. La fenêtre garde sa largeur, son côté, l'élément choisi (après une
    /// réponse tardive, ou s'il a été choisi aux flèches) et sa documentation : recharger la
    /// liste ne la fait ni clignoter ni sauter. Vide : la fenêtre se ferme.
    fn set_completion(&mut self, mut items: Vec<CompItem>, prefix_chars: usize, receiver: String, late: bool) {
        // L'abréviation Emmet reste en tête quand les réponses arrivent.
        if let Some(i) = items.iter().position(|i| i.emmet.is_some()).filter(|&i| i > 0) {
            let e = items.remove(i);
            items.insert(0, e);
        }
        if items.is_empty() {
            self.completion = None;
            return;
        }
        let mut new = Completion { prefix_chars, items, receiver, ..Default::default() };
        if let Some(old) = self.completion.take() {
            new.width = old.width;
            new.above = old.above;
            if let Some(cur) = old.items.get(old.selected) {
                let same = |it: &CompItem| it.label == cur.label && it.insert == cur.insert;
                if (late || old.selected > 0)
                    && let Some(i) = new.items.iter().position(same)
                {
                    new.selected = i;
                }
                if let Some((at, d)) = old.doc
                    && at == old.selected
                    && new.items.get(new.selected).is_some_and(same)
                {
                    new.doc = Some((new.selected, d));
                }
            }
        }
        self.completion = Some(new);
    }

    /// Ce que l'analyse du code et le serveur de langage ont déjà proposé, filtré et classé
    /// pour le nouveau préfixe comme le feraient leurs réponses : la liste ne se vide pas
    /// entre une frappe et ces réponses, qui arrivent quelques images plus tard.
    fn carried(&self, prefix: &str) -> Vec<CompItem> {
        let Some(c) = &self.completion else { return Vec::new() };
        let mut out = rank_items(&c.items.iter().filter(|i| i.smart).cloned().collect::<Vec<_>>(), prefix);
        let server = lsp_rank(c.items.iter().filter(|i| !i.smart && i.scope == crate::comppop::Scope::Server).cloned().collect(), prefix);
        for w in server {
            if !out.iter().any(|o| o.label.trim_start_matches('$') == w.label.trim_start_matches('$')) {
                out.push(w);
            }
        }
        out
    }

    /// Les 40 caractères avant une position (clé du cache).
    fn text_before(doc: &Document, at: usize) -> String {
        let at = at.min(doc.rope.len_chars());
        doc.rope.slice(at.saturating_sub(40)..at).to_string()
    }

    /// Les postfixes proposés après `expr.` (préfixe tapé après le point).
    fn postfix_items(&self, doc: &Document, start: usize, prefix: &str) -> Vec<CompItem> {
        let list = tenet_core::templates::postfixes(doc.language);
        if list.is_empty() || start == 0 || doc.rope.char(start - 1) != '.' || doc.sels.len() > 1 {
            return Vec::new();
        }
        // En PHP, `.` concatène : il faut au moins une lettre de la clé.
        if doc.language == tenet_core::Language::Php && prefix.is_empty() || prefix.starts_with('$') {
            return Vec::new();
        }
        let line_start = doc.line_start(doc.line_of(start));
        let line: String = doc.rope.slice(line_start..start - 1).to_string();
        let Some(b) = tenet_core::templates::expr_start(&line, doc.language) else { return Vec::new() };
        let from = line_start + line[..b].chars().count();
        if from >= start - 1 {
            return Vec::new();
        }
        let lower = prefix.to_lowercase();
        list.iter()
            .enumerate()
            .filter(|(_, p)| p.key.to_lowercase().starts_with(&lower))
            .map(|(i, p)| CompItem { label: format!(".{}", p.key), insert: p.key.to_string(), detail: p.desc.to_string(), highlight: Some(Highlight::Keyword), depth: 7, postfix: Some((i, from)), kind: crate::comppop::Kind::Postfix, ..Default::default() })
            .collect()
    }

    /// Réponse de l'analyse du code (fil à part).
    pub fn smart_completion(&mut self, doc: &Document, reply: crate::smart::Reply) {
        if doc.version() != reply.version || doc.primary().head != reply.head || doc.sels.len() > 1 || !doc.primary().is_empty() {
            return;
        }
        if reply.anchor == usize::MAX || reply.anchor > reply.head {
            self.smart_cache = None;
            return;
        }
        let typed: String = doc.rope.slice(reply.anchor..reply.head).to_string();
        let ranked = rank_items(&reply.items, &typed);
        let receiver = tenet_core::phptypes::short_type(&reply.receiver);
        self.smart_cache = Some(SmartCache { anchor: reply.anchor, before: Self::text_before(doc, reply.anchor), items: reply.items, exclusive: reply.exclusive, receiver: receiver.clone() });
        let prefix_chars = typed.chars().count();
        let mut out = ranked;
        if let Some(c) = &self.completion
            && c.prefix_chars == prefix_chars
        {
            // Le reste de la liste (serveur de langage, mots, modèles) suit, sans doublons ;
            // seulement ce que le serveur propose quand le contexte décide (membres, clés).
            for w in &c.items {
                let keep = !reply.exclusive || w.highlight.is_some() && !w.smart && w.template.is_none() && w.postfix.is_none() || w.postfix.is_some();
                if keep && !out.iter().any(|o| o.label.trim_start_matches('$') == w.label.trim_start_matches('$') || o.insert == w.insert) {
                    out.push(w.clone());
                }
            }
        }
        if out.is_empty() {
            return;
        }
        self.set_completion(out, prefix_chars, receiver, true);
    }

    /// Réponse du serveur de langage : ses propositions d'abord, puis les mots déjà listés.
    pub fn lsp_completion(&mut self, doc: &Document, pos: usize, version: u64, items: Vec<crate::lsp::CompletionItem>) {
        if doc.version() != version || doc.primary().head != pos || doc.sels.len() > 1 || !doc.primary().is_empty() {
            return;
        }
        let line_start = doc.line_start(doc.line_of(pos));
        let mut start = pos;
        while start > line_start && is_word_char(doc.rope.char(start - 1)) {
            start -= 1;
        }
        let prefix: String = doc.rope.slice(start..pos).to_string();
        let out: Vec<CompItem> = items
            .into_iter()
            .map(|it| {
                use tenet_core::Highlight as H;
                let highlight = match it.kind {
                    2 | 3 | 4 => Some(H::Function),
                    5 | 10 => Some(H::Property),
                    6 => Some(if it.label.starts_with('$') { H::PhpVariable } else { H::Variable }),
                    7 | 8 | 13 | 22 | 25 => Some(H::Type),
                    14 => Some(H::Keyword),
                    21 => Some(H::Constant),
                    _ => None,
                };
                let kind = crate::comppop::Kind::from_lsp(it.kind, &it.label);
                CompItem { detail: it.detail.lines().next().unwrap_or("").to_string(), highlight, depth: 4, kind, scope: crate::comppop::Scope::Server, label: it.label, insert: it.insert, ..Default::default() }
            })
            .collect();
        let mut out = lsp_rank(out, &prefix);
        if let Some(c) = &self.completion {
            // L'analyse du code a répondu : ses propositions restent devant (le serveur ne
            // complète que ce qu'elle n'a pas trouvé).
            let smart: Vec<CompItem> = c.items.iter().filter(|i| i.smart).cloned().collect();
            if !smart.is_empty() && c.prefix_chars == prefix.chars().count() {
                out.retain(|o| !smart.iter().any(|s| s.label.trim_start_matches('$') == o.label.trim_start_matches('$')));
                let mut merged = smart;
                merged.extend(out);
                out = merged;
            }
            for w in &c.items {
                if !out.iter().any(|o| o.insert == w.insert) {
                    out.push(w.clone());
                }
            }
        }
        if out.is_empty() {
            return;
        }
        let receiver = self.completion.as_ref().map(|c| c.receiver.clone()).unwrap_or_default();
        self.set_completion(out, prefix.chars().count(), receiver, true);
    }

    /// La liste de complétion est-elle ouverte ?
    pub fn completion_open(&self) -> bool {
        self.completion.is_some()
    }

    /// Touches de la proposition de l'IA : Tab l'accepte, Ctrl-→ mot par mot, Échap l'écarte ;
    /// taper ce qu'elle propose la fait avancer. Renvoie vrai si l'événement est consommé.
    fn ghost_key(&mut self, doc: &mut Document, event: &Event) -> bool {
        let Some(g) = self.ghost.clone() else { return false };
        match event {
            Event::Key { key: Key::Tab, pressed: true, modifiers, .. } if modifiers.is_none() => {
                self.accept_ghost(doc, g.text.len());
                true
            }
            Event::Key { key: Key::ArrowRight, pressed: true, modifiers, .. } if modifiers.command && !modifiers.shift => {
                self.accept_ghost(doc, next_word_len(&g.text));
                true
            }
            Event::Key { key: Key::Escape, pressed: true, .. } => {
                self.ghost = None;
                self.ai_stop = true;
                true
            }
            Event::Text(t) if g.text.starts_with(t.as_str()) && !t.is_empty() => {
                let before = doc.rope.len_chars();
                doc.type_text(t);
                let n = t.chars().count();
                // Fermeture automatique (parenthèse, guillemet) : le texte ne suit plus.
                self.ghost = (doc.rope.len_chars() - before == n && doc.primary().head == g.pos + n && g.text.len() > t.len())
                    .then(|| Ghost { pos: g.pos + n, text: g.text[t.len()..].to_string(), version: doc.version() });
                true
            }
            _ => false,
        }
    }

    /// Insère les `bytes` premiers octets de la proposition ; le reste reste proposé.
    fn accept_ghost(&mut self, doc: &mut Document, bytes: usize) {
        let Some(g) = self.ghost.take() else { return };
        let bytes = bytes.min(g.text.len());
        let (part, rest) = g.text.split_at(bytes);
        doc.seal_history();
        // Fermetures déjà là après le curseur (« ) » ajoutée avec « ( ») que la proposition
        // ferme elle-même : remplacées, sinon elles resteraient en double après le code.
        let line_end = doc.line_start(doc.line_of(g.pos)) + doc.line_text(doc.line_of(g.pos)).trim_end_matches(['\n', '\r']).chars().count();
        let after: String = doc.rope.slice(g.pos..line_end.max(g.pos)).to_string();
        let closers = after.trim_end();
        let replace = if !closers.is_empty() && closers.chars().all(|c| ")]}".contains(c)) && unmatched_closers(part) >= closers.chars().count() { closers.chars().count() } else { 0 };
        doc.apply(vec![(g.pos..g.pos + replace, part.to_string())], Kind::Other);
        let at = g.pos + part.chars().count();
        doc.set_cursor(at, false);
        doc.seal_history();
        if !rest.is_empty() {
            self.ghost = Some(Ghost { pos: at, text: rest.to_string(), version: doc.version() });
        }
    }

    /// Les couleurs de la proposition : chaque ligne en morceaux (texte, couleur atténuée),
    /// colorés comme s'ils étaient déjà dans le fichier.
    fn ghost_parts(&mut self, doc: &Document) -> Option<(usize, usize, usize)> {
        let g = self.ghost.as_ref()?;
        let (line, col) = doc.line_col(g.pos);
        if self.ghost_colors.0 != g.text {
            let before: String = doc.line_text(line).chars().take(col).collect();
            self.ghost_colors = (g.text.clone(), ghost_segments(doc.language, &before, &g.text));
        }
        Some((line, col, g.text.matches('\n').count()))
    }

    /// Touches de la liste de complétion. Renvoie vrai si l'événement est consommé.
    fn completion_key(&mut self, doc: &mut Document, event: &Event) -> bool {
        let Event::Key { key, pressed: true, modifiers, .. } = event else {
            return false;
        };
        let Some(c) = &mut self.completion else {
            return false;
        };
        match key {
            Key::ArrowDown if modifiers.is_none() => c.selected = (c.selected + 1) % c.items.len(),
            Key::ArrowUp if modifiers.is_none() => c.selected = (c.selected + c.items.len() - 1) % c.items.len(),
            // Une abréviation Emmet se déploie avec Tab : Entrée reste un retour à la ligne.
            Key::Enter if c.items[c.selected].emmet.is_some() => {
                self.completion = None;
                return false;
            }
            Key::Enter | Key::Tab if modifiers.is_none() => {
                let item = c.items[c.selected].clone();
                let n = c.prefix_chars;
                self.completion = None;
                self.smart_cache = None;
                self.accept(doc, item, n);
            }
            Key::Escape => self.completion = None,
            _ => return false,
        }
        true
    }

    /// Insère une proposition : texte, import, modèle (ses champs ensuite parcourus avec Tab).
    fn accept(&mut self, doc: &mut Document, item: CompItem, n: usize) {
        crate::smart::used(&item.label);
        let head = doc.primary().head;
        // Modèle ou postfixe : un seul curseur.
        let expansion = if let (Some(from), Some(t)) = (item.emmet, &item.template) {
            let indent = Self::indent_of(doc, head);
            let unit = tenet_core::generate::indent_unit(&doc.rope.to_string());
            Some((from.min(head), tenet_core::templates::expand_template(t, &indent, &unit, None)))
        } else if let Some((i, from)) = item.postfix {
            let p = &tenet_core::templates::postfixes(doc.language)[i];
            let expr: String = doc.rope.slice(from..head.saturating_sub(n + 1).max(from)).to_string();
            let indent = Self::indent_of(doc, from);
            let unit = tenet_core::generate::indent_unit(&doc.rope.to_string());
            Some((from, tenet_core::templates::expand_postfix(p, doc.language, &expr, &indent, &unit)))
        } else if let Some(t) = &item.template {
            let indent = Self::indent_of(doc, head);
            let unit = tenet_core::generate::indent_unit(&doc.rope.to_string());
            Some((head - n, tenet_core::templates::expand_template(t, &indent, &unit, None)))
        } else {
            None
        };
        if let Some((from, exp)) = expansion {
            self.insert_expansion(doc, from..head, exp);
            return;
        }
        let mut edits: Vec<(Range<usize>, String)> = doc.sels.iter().filter(|s| s.is_empty() && s.head >= n).map(|s| (s.head - n..s.head, item.insert.clone())).collect();
        if let Some(imp) = &item.import
            && let Some(e) = crate::smart::import_edit(doc.language, &doc.rope.to_string(), imp)
            && !edits.iter().any(|(r, _)| r.start < e.0.end.max(e.0.start + 1) && e.0.start < r.end.max(r.start + 1))
        {
            edits.push(e);
        }
        doc.seal_history();
        doc.apply(edits, Kind::Other);
        if item.back > 0 {
            for s in &mut doc.sels {
                s.head = s.head.saturating_sub(item.back);
                s.anchor = s.head;
            }
        }
        doc.seal_history();
    }

    /// L'indentation de la ligne qui contient `pos`.
    fn indent_of(doc: &Document, pos: usize) -> String {
        doc.line_text(doc.line_of(pos)).chars().take_while(|c| *c == ' ' || *c == '\t').collect()
    }

    /// Remplace `range` par un modèle déployé et sélectionne son premier champ.
    pub fn insert_expansion(&mut self, doc: &mut Document, range: Range<usize>, exp: tenet_core::templates::Expansion) {
        self.end_snippet(doc);
        let from = range.start;
        doc.seal_history();
        doc.apply(vec![(range, exp.text.clone())], Kind::Other);
        doc.seal_history();
        let mut groups = Vec::new();
        let mut tracked = Vec::new();
        for f in &exp.fields {
            let mut g = Vec::new();
            for r in f {
                g.push(tracked.len());
                tracked.push(from + r.start..from + r.end);
            }
            groups.push(g);
        }
        let end = exp.end.map(|e| {
            tracked.push(from + e..from + e);
            tracked.len() - 1
        });
        if groups.is_empty() {
            let at = exp.end.map_or(from + exp.text.chars().count(), |e| from + e);
            doc.set_cursor(at, false);
            return;
        }
        doc.tracked = tracked;
        self.snippet = Some(Snippet { groups, end, current: 0 });
        self.select_field(doc);
    }

    /// Sélectionne le champ en cours (tous ses exemplaires : un curseur chacun).
    fn select_field(&mut self, doc: &mut Document) {
        let Some(sn) = &self.snippet else { return };
        let sels: Vec<Selection> = sn.groups[sn.current].iter().filter_map(|&i| doc.tracked.get(i)).map(|r| Selection::new(r.start, r.end)).collect();
        if !sels.is_empty() {
            doc.sels = sels;
            doc.primary = 0;
            doc.seal_history();
        }
    }

    fn end_snippet(&mut self, doc: &mut Document) {
        self.snippet = None;
        doc.tracked.clear();
    }

    /// Touches pendant un modèle : Tab, Entrée (champ suivant), Maj-Tab, Échap.
    fn snippet_key(&mut self, doc: &mut Document, event: &Event) -> bool {
        let Event::Key { key, pressed: true, modifiers, .. } = event else { return false };
        let Some(sn) = &mut self.snippet else { return false };
        let forward = match key {
            Key::Tab | Key::Enter if modifiers.is_none() => true,
            Key::Tab if modifiers.shift_only() => false,
            Key::Escape => {
                let head = doc.primary().head;
                self.end_snippet(doc);
                doc.set_cursor(head, false);
                return true;
            }
            _ => return false,
        };
        if forward {
            if sn.current + 1 < sn.groups.len() {
                sn.current += 1;
            } else {
                // Après le dernier champ : la place finale, et c'est fini.
                let last = sn.groups.last().and_then(|g| g.last()).copied();
                let at = sn.end.or(last).and_then(|i| doc.tracked.get(i)).map(|r| r.end);
                self.end_snippet(doc);
                if let Some(at) = at {
                    doc.set_cursor(at, false);
                }
                return true;
            }
        } else if sn.current > 0 {
            sn.current -= 1;
        }
        self.select_field(doc);
        true
    }

    /// Tab après une abréviation Emmet (`ul>li*3`, `m10`) : elle se déploie.
    pub fn expand_emmet_at_cursor(&mut self, doc: &mut Document) -> bool {
        let Some((start, t)) = crate::emmet::at_cursor(doc) else { return false };
        let head = doc.primary().head;
        let indent = Self::indent_of(doc, head);
        let unit = tenet_core::generate::indent_unit(&doc.rope.to_string());
        let exp = tenet_core::templates::expand_template(&t, &indent, &unit, None);
        self.completion = None;
        self.insert_expansion(doc, start..head, exp);
        true
    }

    /// L'abréviation Emmet au curseur, en tête de la liste de complétion : son résultat en
    /// aperçu (première ligne à droite, le tout dans la bulle de documentation).
    fn add_emmet_item(&mut self, doc: &Document) {
        let Some((start, t)) = crate::emmet::at_cursor(doc) else { return };
        let head = doc.primary().head;
        // Un mot d'une lettre (`p`, `a`) ne vaut pas une liste ; Tab le déploie quand même.
        if head - start < 2 {
            return;
        }
        let preview = tenet_core::emmet::preview(&t, "  ");
        let first = preview.lines().next().unwrap_or("").to_string();
        let item = CompItem {
            label: t.abbr.clone(),
            insert: t.abbr.clone(),
            detail: format!("Emmet → {first}"),
            doc: preview,
            highlight: Some(Highlight::Tag),
            depth: 0,
            kind: crate::comppop::Kind::Snippet,
            emmet: Some(start),
            template: Some(Box::new(t)),
            ..Default::default()
        };
        match &mut self.completion {
            Some(c) => {
                c.items.retain(|i| i.emmet.is_none());
                c.items.insert(0, item);
                c.selected = 0;
                c.doc = None;
            }
            None => self.set_completion(vec![item], head - start, String::new(), false),
        }
    }

    /// Tab après l'abréviation d'un modèle : il se déploie.
    fn expand_template_at_cursor(&mut self, doc: &mut Document) -> bool {
        if doc.sels.len() != 1 || !doc.primary().is_empty() {
            return false;
        }
        let head = doc.primary().head;
        let line_start = doc.line_start(doc.line_of(head));
        let mut start = head;
        while start > line_start && {
            let c = doc.rope.char(start - 1);
            c.is_alphanumeric() || c == '_'
        } {
            start -= 1;
        }
        if start == head || start > line_start && matches!(doc.rope.char(start - 1), '$' | '>' | ':' | '.') {
            return false;
        }
        let word: String = doc.rope.slice(start..head).to_string();
        let Some(t) = crate::snippets::for_language(doc.language).into_iter().find(|t| t.abbr == word) else { return false };
        let indent = Self::indent_of(doc, head);
        let unit = tenet_core::generate::indent_unit(&doc.rope.to_string());
        let exp = tenet_core::templates::expand_template(&t, &indent, &unit, None);
        self.insert_expansion(doc, start..head, exp);
        true
    }

    // ------------------------------------------------------------------ clavier

    /// Une entrée clavier. Renvoie (garder le curseur visible, un mot vient d'être tapé).
    fn handle_event(&mut self, ui: &Ui, doc: &mut Document, event: &Event) -> (bool, bool) {
        match event {
            Event::Text(t) => {
                if !t.chars().any(char::is_control) {
                    doc.type_text(t);
                }
                (true, t.chars().all(is_word_char))
            }
            Event::Ime(egui::ImeEvent::Commit(t)) => {
                doc.type_text(t);
                (true, t.chars().all(is_word_char))
            }
            Event::Copy => {
                ui.ctx().copy_text(doc.copy().0);
                (false, false)
            }
            Event::Cut => {
                let text = doc.cut();
                ui.ctx().copy_text(text);
                (true, false)
            }
            Event::Paste(t) => {
                doc.paste(t);
                (true, false)
            }
            Event::Key { key, pressed: true, modifiers, .. } => {
                let backspace = *key == Key::Backspace;
                let handled = self.handle_key(doc, *key, *modifiers);
                if backspace && self.completion.is_some() {
                    self.update_completion(doc, false);
                    return (handled, true);
                }
                (handled, false)
            }
            _ => (false, false),
        }
    }

    /// Mode colonne : Maj-flèche agrandit (ou réduit) le rectangle d'une colonne ou d'une ligne.
    /// Le rectangle repart du curseur principal si les sélections ont changé depuis.
    fn extend_column(&mut self, doc: &mut Document, key: Key) {
        let (anchor, head) = match &self.column {
            Some((a, h, sels)) if *sels == doc.sels => (*a, *h),
            _ => {
                let p = doc.primary();
                let ((al, ac), (hl, hc)) = (doc.line_col(p.anchor), doc.line_col(p.head));
                ((al, doc.visual_col(al, ac)), (hl, doc.visual_col(hl, hc)))
            }
        };
        let head = match key {
            Key::ArrowLeft => (head.0, head.1.saturating_sub(1)),
            Key::ArrowRight => (head.0, head.1 + 1),
            Key::ArrowUp => (doc.step_visible(head.0, -1), head.1),
            _ => (doc.step_visible(head.0, 1), head.1),
        };
        doc.select_column(anchor, head);
        self.column = Some((anchor, head, doc.sels.clone()));
    }

    /// Une commande d'édition (`Scope::Editor`), venue de son raccourci. Faux si elle ne
    /// s'applique pas ici (requête HTTP hors d'un fichier .http) : la touche suit son cours.
    fn run_editor_command(&mut self, doc: &mut Document, cmd: crate::commands::Cmd) -> bool {
        use crate::commands::Cmd;
        match cmd {
            Cmd::Undo => {
                doc.undo();
            }
            Cmd::Redo => {
                doc.redo();
            }
            Cmd::SelectAll => doc.select_all(),
            Cmd::DeleteLine => doc.delete_lines(),
            Cmd::ToggleComment => doc.toggle_comment(),
            Cmd::NextOccurrence => doc.select_next_occurrence(),
            Cmd::AllOccurrences => doc.select_all_occurrences(),
            Cmd::CursorAbove => doc.add_cursor_vertical(false),
            Cmd::CursorBelow => doc.add_cursor_vertical(true),
            Cmd::MoveLineUp => doc.move_lines(false),
            Cmd::MoveLineDown => doc.move_lines(true),
            Cmd::PrevMember => doc.goto_member(false),
            Cmd::NextMember => doc.goto_member(true),
            Cmd::Fold => doc.fold_at_cursor(),
            Cmd::Unfold => doc.unfold_at_cursor(),
            Cmd::FoldAll => doc.fold_all(),
            Cmd::UnfoldAll => doc.unfold_all(),
            Cmd::Complete => self.update_completion(doc, true),
            Cmd::EmmetExpand => {
                self.expand_emmet_at_cursor(doc);
            }
            Cmd::HttpRun if doc.language == tenet_core::Language::Http => self.http_run = Some(doc.line_of(doc.primary().head)),
            _ => return false,
        }
        true
    }

    /// Raccourcis d'édition : ceux des commandes (keymap.json appliqué), puis les touches de
    /// déplacement et de saisie, fixes.
    fn handle_key(&mut self, doc: &mut Document, key: Key, mods: Modifiers) -> bool {
        if let Some(cmd) = crate::keymap::current().editor_command(key, mods)
            && self.run_editor_command(doc, cmd)
        {
            return true;
        }
        let (ctrl, shift) = (mods.command, mods.shift);
        let page = self.page_lines;
        match key {
            // Mode colonne (Alt-Maj-Inser) : Maj-flèches étendent un rectangle.
            Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown if self.column_mode && shift && !ctrl && !mods.alt => self.extend_column(doc, key),
            // Déplacements
            Key::ArrowLeft if ctrl => doc.move_sels(Move::WordLeft, shift),
            Key::ArrowRight if ctrl => doc.move_sels(Move::WordRight, shift),
            Key::ArrowLeft => doc.move_sels(Move::Left, shift),
            Key::ArrowRight => doc.move_sels(Move::Right, shift),
            Key::ArrowUp => doc.move_sels(Move::Up, shift),
            Key::ArrowDown => doc.move_sels(Move::Down, shift),
            Key::Home if ctrl => doc.move_sels(Move::DocStart, shift),
            Key::End if ctrl => doc.move_sels(Move::DocEnd, shift),
            Key::Home => doc.move_sels(Move::Home, shift),
            Key::End => doc.move_sels(Move::End, shift),
            Key::PageUp => doc.move_sels(Move::PageUp(page), shift),
            Key::PageDown => doc.move_sels(Move::PageDown(page), shift),
            // Édition
            Key::Enter if shift => {
                doc.move_sels(Move::End, false);
                doc.type_text("\n");
            }
            Key::Enter => doc.type_text("\n"),
            Key::Backspace => doc.backspace(ctrl),
            Key::Delete => doc.delete(ctrl),
            Key::Tab if !shift && self.expand_template_at_cursor(doc) => {}
            Key::Tab if !shift && self.expand_emmet_at_cursor(doc) => {}
            Key::Tab => doc.indent(shift),
            Key::Escape => {
                if doc.sels.len() > 1 {
                    let p = doc.primary();
                    doc.sels = vec![p];
                    doc.primary = 0;
                } else {
                    let h = doc.primary().head;
                    doc.set_cursor(h, false);
                }
            }
            _ => return false,
        }
        true
    }
}

/// Largeur de l'indentation d'une ligne, en colonnes ; None pour une ligne vide.
#[cfg(test)]
fn indent_of(text: &str) -> Option<usize> {
    let mut v = 0;
    for c in text.chars() {
        match c {
            ' ' => v += 1,
            '\t' => v += tenet_core::document::TAB - v % tenet_core::document::TAB,
            '\n' | '\r' => return None,
            _ => return Some(v),
        }
    }
    None
}

/// Le bloc qui contient la ligne `line` : (niveau du guide, ligne d'ouverture, ligne de fermeture
/// ou première ligne hors du bloc). Le guide est celui de la ligne d'ouverture.
fn active_block(doc: &Document, line: usize) -> Option<(usize, usize, usize)> {
    let tab = tenet_core::document::TAB;
    const SCAN: usize = 3000;
    let n = doc.len_lines();
    if line >= n {
        return None;
    }
    // Les lignes se lisent à la suite dans la corde (sans rechercher chacune) : au niveau 0,
    // aucune ligne moins indentée n'existe et les 3000 lignes d'avant étaient parcourues à
    // chaque image.
    let mut fwd = doc.rope.lines_at(line);
    let here = (line..(line + 50).min(n)).find_map(|_| fwd.next().and_then(slice_indent))?;
    let mut back = doc.rope.lines_at(line);
    let (start, open) = (line.saturating_sub(SCAN)..line).rev().map_while(|l| back.prev().map(|s| (l, slice_indent(s)))).find_map(|(l, v)| v.filter(|&v| v < here).map(|v| (l, v)))?;
    let level = open / tab;
    let mut fwd = doc.rope.lines_at(line + 1);
    let end = (line + 1..(line + SCAN).min(n)).find(|_| fwd.next().and_then(slice_indent).is_some_and(|v| v <= open)).unwrap_or(n);
    Some((level, start, end))
}

/// [`indent_of`] de la ligne `l` du document, sans la copier (une ligne minifiée fait des Mo).
fn line_indent(doc: &Document, l: usize) -> Option<usize> {
    (l < doc.len_lines()).then(|| slice_indent(doc.rope.line(l))).flatten()
}

/// [`indent_of`] d'une ligne de la corde, sans la copier. Lu octet par octet dans les morceaux de
/// la corde (l'indentation est en ASCII ; tout autre octet, début d'un caractère, la termine) :
/// le bloc du curseur en lit des milliers à chaque frappe.
fn slice_indent(line: tenet_core::RopeSlice) -> Option<usize> {
    let mut v = 0;
    for chunk in line.chunks() {
        for &b in chunk.as_bytes() {
            match b {
                b' ' => v += 1,
                b'\t' => v += tenet_core::document::TAB - v % tenet_core::document::TAB,
                b'\n' | b'\r' => return None,
                _ => return Some(v),
            }
        }
    }
    None
}

/// L'ancienne version, ligne par ligne (référence des tests).
#[cfg(test)]
fn active_block_slow(doc: &Document, line: usize) -> Option<(usize, usize, usize)> {
    let tab = tenet_core::document::TAB;
    const SCAN: usize = 3000;
    let indent = |l: usize| indent_of(&doc.line_text(l));
    let here = (line..(line + 50).min(doc.len_lines())).find_map(indent)?;
    let start = (line.saturating_sub(SCAN)..line).rev().find(|&l| indent(l).is_some_and(|v| v < here))?;
    let open = indent(start)?;
    let level = open / tab;
    let end = (line + 1..(line + SCAN).min(doc.len_lines())).find(|&l| indent(l).is_some_and(|v| v <= open)).unwrap_or(doc.len_lines());
    Some((level, start, end))
}

#[cfg(test)]
mod galley_tests {
    use super::*;

    /// Les lignes gardées d'une image à l'autre servent tant que l'atlas des glyphes et les
    /// polices restent ; des polices changées les font refaire.
    #[test]
    fn line_galleys_survive_frames_until_fonts_change() {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, None, None);
        let mut cache = LineGalleys::default();
        let font = FontId::monospace(14.0);
        let job = |t: &str| LayoutJob::simple(t.to_string(), FontId::monospace(14.0), Color32::WHITE, f32::INFINITY);
        let mut frame = |cache: &mut LineGalleys, text: Option<&str>| {
            let mut out = None;
            ctx.run_ui(egui::RawInput::default(), |ui| {
                cache.begin(ui, &font);
                out = text.map(|t| cache.layout(ui, job(t)));
            }).textures_delta.clear();
            out
        };
        let a = frame(&mut cache, Some("$a = 1;")).unwrap();
        // Une image sans cette ligne : egui l'a oubliée, pas la vue.
        frame(&mut cache, None);
        frame(&mut cache, None);
        let b = frame(&mut cache, Some("$a = 1;")).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        // D'autres polices (la famille à chasse fixe sans sa dernière police de secours) : refaite.
        let mut defs = ctx.fonts(|f| f.definitions().clone());
        defs.families.get_mut(&FontFamily::Monospace).unwrap().pop();
        ctx.set_fonts(defs);
        frame(&mut cache, None);
        let c = frame(&mut cache, Some("$a = 1;")).unwrap();
        assert!(!Arc::ptr_eq(&a, &c));
    }
}

#[cfg(test)]
mod one_pass_tests {
    use super::*;
    use tenet_core::Language;

    /// Une ligne de l'éditeur façonnée en un passage et recolorée ([`crate::codelayout`]) : les
    /// mêmes glyphes, aux mêmes places, des mêmes couleurs (sommets et indices du maillage
    /// identiques), la même taille et les mêmes positions des curseurs que la mise en page
    /// section par section d'egui. Sur de vrais fichiers (PHP, JavaScript, Rust), avec
    /// indications en ligne, atténuations, proposition de l'IA, retour à la ligne (avec retrait,
    /// et fenêtre commençant sur une rangée suivante), lignes très longues fenêtrées,
    /// tabulations et caractères non ASCII, dans la police de code réelle, à deux échelles.
    #[test]
    fn editor_line_in_one_pass_draws_the_same() {
        let php = "<?php\nclass Invoice extends Base {\n    public function get_balance(int $id, string $kind = 'invoice'): float {\n        $total = $this->load($id)->sum(fn($l) => $l->price * 1.2); // somme TTC\n        if ($total !== null && $kind != \"x\") { return tools::fmtnum($total, 2); }\n        /* bloc */ $a = [1, 2, 3]; $s = \"Été : {$total} €\"; $u = 0x1F + 2*3;\n\t\treturn $a ?? $b?->c ?: 0; // 👍 fin\n    }\n}\n";
        let js = "const f = async (a, b) => { const r = await fetch(`/api/${a}?q=${b}`); return r.ok ? r.json() : null; }; // fin\nlet x = a >= b && c <= d || e === f;\n";
        let rust: String = include_str!("editor.rs").lines().take(600).collect::<Vec<_>>().join("\n");
        let stubs: String = include_str!("../../tenet-core/src/phpstubs.php").lines().take(400).collect::<Vec<_>>().join("\n");
        let search: String = include_str!("searchview.rs").lines().skip(400).take(200).collect::<Vec<_>>().join("\n");
        // Une ligne très longue (fichier minifié) : seule sa fenêtre est mise en page.
        let long: String = std::iter::repeat_n("$a[1]=f($b,\"x\")+0x2F;if($c!==null){g(A::B);}", 60).collect();
        let long_php = format!("<?php\n{long}\n");
        let (mut compared, mut merged, mut merged_wrapped, mut merged_long) = (0, 0, 0, 0);
        for ppp in [1.0, 2.142857] {
            let ctx = egui::Context::default();
            crate::fonts::install(&ctx, None, None);
            crate::theme::apply_style(&ctx, 15.0, 14.0);
            ctx.set_pixels_per_point(ppp);
            for (text, lang) in [(php, Language::Php), (js, Language::JavaScript), (rust.as_str(), Language::Rust), (stubs.as_str(), Language::Php), (search.as_str(), Language::Rust), (long_php.as_str(), Language::Php)] {
                let doc = Document::new(text, lang);
                let lines: Vec<&str> = text.split('\n').collect();
                let spans = doc.highlight_lines(0..lines.len());
                for _ in 0..2 {
                    ctx.run_ui(egui::RawInput::default(), |ui| {
                        let m = Metrics::new(ui, 14.0, 1.5);
                        for (l, line) in lines.iter().enumerate() {
                            let n = line.chars().count();
                            let sp = &spans[l][..];
                            // Indications avant chaque argument d'un appel.
                            let inlays: Vec<(usize, String)> = line.char_indices().filter(|(_, c)| *c == '(').enumerate().map(|(k, (b, _))| (line[..b].chars().count() + 1, format!("p{k}:"))).take(4).collect();
                            let fade: Vec<(usize, usize)> = if n > 10 { vec![(2, 7), (n / 2, n - 1)] } else { Vec::new() };
                            let ghost_parts = [("Fn(x) => ".to_string(), Color32::from_gray(120)), ("$y".to_string(), Color32::from_rgb(200, 100, 50))];
                            let mut cases: Vec<(String, Vec<(usize, usize, Highlight)>, Vec<(usize, String)>, Vec<(usize, usize)>, Option<usize>, Option<(tenet_core::wrap::Breaks, f32)>)> = Vec::new();
                            if n > LONG_LINE {
                                // Fenêtres sans retour à la ligne, puis coupée (sur une rangée suivante).
                                for cols in [0..80, 517..640, n - 50..n] {
                                    let w = line_window(n, &tenet_core::wrap::Breaks { starts: Vec::new(), indent: 0 }, cols, 0..1).unwrap();
                                    let t: String = line.chars().skip(w.c0).take(w.c1 - w.c0).collect();
                                    cases.push((t, clip_spans(sp, &w), Vec::new(), Vec::new(), None, None));
                                }
                                let breaks = tenet_core::wrap::breaks(line, 97);
                                for rows in [0..20, 9..30] {
                                    let w = line_window(n, &breaks, 0..0, rows).unwrap();
                                    let t: String = line.chars().skip(w.c0).take(w.c1 - w.c0).collect();
                                    let starts: Vec<usize> = breaks.starts.iter().filter(|&&b| b > w.c0 && b < w.c1).map(|&b| b - w.c0).collect();
                                    let lead = if w.k0 > 0 { breaks.indent as f32 * m.char_w } else { 0.0 };
                                    cases.push((t, clip_spans(sp, &w), Vec::new(), Vec::new(), None, Some((tenet_core::wrap::Breaks { starts, indent: breaks.indent }, lead))));
                                }
                            } else {
                                cases.push((line.to_string(), sp.to_vec(), Vec::new(), Vec::new(), None, None));
                                cases.push((line.to_string(), sp.to_vec(), inlays.clone(), fade.clone(), None, None));
                                cases.push((line.to_string(), sp.to_vec(), Vec::new(), Vec::new(), Some(n / 3), None));
                                for width in [24, 41, 70] {
                                    let b = tenet_core::wrap::breaks(line, width);
                                    if !b.starts.is_empty() {
                                        cases.push((line.to_string(), sp.to_vec(), Vec::new(), fade.clone(), None, Some((b, 0.0))));
                                        let b = tenet_core::wrap::breaks(line, width);
                                        cases.push((line.to_string(), sp.to_vec(), inlays.clone(), Vec::new(), None, Some((b, 3.0 * m.char_w))));
                                    }
                                }
                            }
                            for (t, sp, inlays, fade, ghost, wrap) in &cases {
                                let extras = LineExtras {
                                    inlays,
                                    fade,
                                    ghost: ghost.map(|g| (g, &ghost_parts[..])),
                                    wrap: wrap.as_ref().map(|(b, _)| (b.starts.as_slice(), b.indent, m.line_h)),
                                    lead: wrap.as_ref().map_or(0.0, |w| w.1),
                                };
                                let a = layout_line_with(&m, t, sp, &extras, |job| ui.fonts_mut(|f| f.layout_job(job)));
                                let b = layout_line_with(&m, t, sp, &extras, |job| crate::codelayout::layout(ui.ctx(), job, &mut |j| ui.fonts_mut(|f| f.layout_job(j))));
                                let (a, b) = (&a.galley, &b.galley);
                                if b.job.sections.len() < a.job.sections.len() {
                                    merged += 1;
                                    merged_wrapped += usize::from(wrap.is_some() && a.rows.len() > 1);
                                    merged_long += usize::from(n > LONG_LINE);
                                }
                                assert_eq!((a.elided, a.rect, a.mesh_bounds, a.rows.len(), a.num_vertices, a.num_indices), (b.elided, b.rect, b.mesh_bounds, b.rows.len(), b.num_vertices, b.num_indices), "{t:?}");
                                for (ra, rb) in a.rows.iter().zip(&b.rows) {
                                    assert_eq!((ra.pos, ra.size, ra.ends_with_newline), (rb.pos, rb.size, rb.ends_with_newline), "{t:?}");
                                    let ga: Vec<_> = ra.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width, g.line_height, g.uv_rect.offset, g.uv_rect.size, g.uv_rect.min, g.uv_rect.max, g.first_vertex)).collect();
                                    let gb: Vec<_> = rb.glyphs.iter().map(|g| (g.chr, g.pos, g.advance_width, g.line_height, g.uv_rect.offset, g.uv_rect.size, g.uv_rect.min, g.uv_rect.max, g.first_vertex)).collect();
                                    assert_eq!(ga, gb, "{t:?}");
                                    assert_eq!(ra.visuals.mesh.indices, rb.visuals.mesh.indices, "{t:?}");
                                    assert_eq!(ra.visuals.mesh.vertices, rb.visuals.mesh.vertices, "{t:?} ({ppp})");
                                    assert_eq!(ra.visuals.mesh.texture_id, rb.visuals.mesh.texture_id);
                                    assert_eq!((ra.visuals.glyph_index_start, &ra.visuals.glyph_vertex_range), (rb.visuals.glyph_index_start, &rb.visuals.glyph_vertex_range));
                                }
                                // Curseur → position, et clic → curseur (`pos_at`).
                                let chars = a.job.text.chars().count();
                                for d in (0..=chars).step_by(3) {
                                    assert_eq!(a.pos_from_cursor(CCursor::new(d)), b.pos_from_cursor(CCursor::new(d)), "{t:?}");
                                }
                                for x in (0..(a.rect.width() as i32 + 20)).step_by(7) {
                                    for y in [1.0, a.rect.height() / 2.0, a.rect.height() - 1.0] {
                                        let p = egui::vec2(x as f32, y);
                                        assert_eq!(a.cursor_from_pos(p), b.cursor_from_pos(p), "{t:?}");
                                    }
                                }
                                compared += 1;
                            }
                        }
                    }).textures_delta.clear();
                }
            }
        }
        assert!(compared > 1000, "{compared}");
        eprintln!("{compared} lignes comparées, {merged} fusionnées dont {merged_wrapped} coupées et {merged_long} fenêtrées");
        assert!(merged > compared / 2 && merged_wrapped > 100 && merged_long >= 10, "{merged} / {compared}");
    }
}

#[cfg(test)]
mod block_tests {
    use super::*;

    #[test]
    fn active_block_same_as_line_by_line() {
        let text = "<?php\nclass A {\n    function f() {\n        if (x) {\n\t\t\ty();\n\n  \t é();\n        }\n    }\n\n    function g() { }\n}\n\u{a0}f();\n   \n";
        let doc = Document::new(text, tenet_core::Language::Php);
        for line in 0..doc.len_lines() + 2 {
            assert_eq!(active_block(&doc, line), active_block_slow(&doc, line), "ligne {line}");
        }
        let big: String = (0..5000).map(|i| if i % 7 == 0 { "x\n".to_string() } else { format!("{}y\n", " ".repeat(i % 13)) }).collect();
        let doc = Document::new(&big, tenet_core::Language::Php);
        for line in (0..doc.len_lines()).step_by(97) {
            assert_eq!(active_block(&doc, line), active_block_slow(&doc, line), "ligne {line}");
        }
    }
}

#[cfg(test)]
mod ghost_tests {
    use super::*;

    #[test]
    fn word_by_word_and_colors() {
        assert_eq!(next_word_len("users::auth(9);"), 5);
        assert_eq!(next_word_len("\n        $x = 1;"), "\n        $x".len());
        assert_eq!(next_word_len("();"), 1);
        let parts = ghost_segments(tenet_core::Language::Php, "        $sale", "smen = users::auth(9);\n        return 1;");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].iter().map(|p| p.0.as_str()).collect::<String>(), "smen = users::auth(9);");
        // Coloré (plusieurs couleurs), et atténué.
        assert!(parts[0].len() > 2 && parts[0].iter().all(|p| p.1.a() < 255));
    }
}

/// Lignes (entre `first` et `last`) où commence une instruction `return`.
fn return_lines(doc: &Document, first: usize, last: usize) -> HashSet<usize> {
    let mut out = HashSet::new();
    let Some(tree) = doc.tree() else { return out };
    let mut cursor = tree.walk();
    loop {
        let n = cursor.node();
        let (a, b) = (n.start_position().row, n.end_position().row);
        let inside = b >= first && a <= last;
        if inside && matches!(n.kind(), "return_statement" | "return_expression") {
            out.insert(a);
        }
        // Droit au premier enfant qui atteint `first` (des milliers de fonctions à plat).
        if inside && cursor.goto_first_child_for_point(tenet_core::tree_sitter::Point::new(first, 0)).is_some() {
            continue;
        }
        loop {
            // Les frères suivants commencent après la dernière ligne : on remonte.
            if cursor.node().start_position().row <= last && cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}

/// Marque d'un `return` dans la gouttière : une petite flèche coudée vers la gauche, discrète.
fn return_mark(painter: &egui::Painter, c: egui::Pos2, line_h: f32) {
    let s = (line_h * 0.17).clamp(2.5, 4.0);
    let color = theme::mix(theme::FAINT, theme::SUCCESS, 0.55).gamma_multiply(0.85);
    let stroke = Stroke::new(1.2, color);
    let (top, mid) = (c.y - s, c.y + s * 0.6);
    let (right, left) = (c.x + s, c.x - s);
    painter.line_segment([pos2(right, top), pos2(right, mid)], stroke);
    painter.line_segment([pos2(right, mid), pos2(left + 1.0, mid)], stroke);
    painter.add(Shape::convex_polygon(vec![pos2(left - 0.5, mid), pos2(left + s * 0.8, mid - s * 0.6), pos2(left + s * 0.8, mid + s * 0.6)], color, Stroke::NONE));
}

/// L'octet où commence `word` en mot entier dans `text`.
fn find_word(text: &str, word: &str) -> Option<usize> {
    if word.is_empty() {
        return None;
    }
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let mut from = 0;
    while let Some(i) = text[from..].find(word) {
        let a = from + i;
        let b = a + word.len();
        if !text[..a].chars().next_back().is_some_and(ident) && !text[b..].chars().next().is_some_and(ident) {
            return Some(a);
        }
        from = b;
    }
    None
}

/// Place réservée devant une couleur CSS (trois espaces insécables : la pastille au milieu, de
/// l'air de chaque côté), reconnue au dessin.
const COLOR_INLAY: &str = "\u{2007}\u{2007}\u{2007}";

/// Les couleurs d'une ligne à montrer : hors commentaires ; en dehors du CSS, du HTML et du PHP,
/// seulement dans les chaînes et les valeurs (pas « #region », pas un champ privé JS).
/// Le sélecteur ouvert sur une couleur écrite : sa place dans le texte, sa valeur, où
/// l'afficher. Rien n'est calculé tant qu'il n'est pas ouvert.
struct ColorPick {
    line: usize,
    col: usize,
    len: usize,
    wheel: crate::colorwheel::Wheel,
    /// La pastille cliquée : le sélecteur s'ouvre dessous, ou dessus s'il n'y a pas la place.
    swatch: Rect,
    /// La zone du sélecteur à l'image précédente (un clic ailleurs le ferme).
    area: Option<Rect>,
}
/// Une pastille de couleur invisible sur `bg` : le rapport de contraste (WCAG) entre la
/// couleur posée sur le fond et le fond lui-même sous 1,5. Les couleurs sont prémultipliées : une
/// couleur transparente se compose avec le fond, comme à l'écran.
fn swatch_hidden(color: Color32, bg: Color32) -> bool {
    fn lin(c: f32) -> f32 {
        if c <= 0.040_45 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    }
    let lum = |r: f32, g: f32, b: f32| 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
    let k = 1.0 - color.a() as f32 / 255.0;
    let over = |c: u8, f: u8| ((c as f32 + f as f32 * k) / 255.0).min(1.0);
    let fg = lum(over(color.r(), bg.r()), over(color.g(), bg.g()), over(color.b(), bg.b()));
    let back = lum(bg.r() as f32 / 255.0, bg.g() as f32 / 255.0, bg.b() as f32 / 255.0);
    (fg.max(back) + 0.05) / (fg.min(back) + 0.05) < 1.5
}


fn css_colors(lang: tenet_core::Language, text: &str, spans: &[(usize, usize, Highlight)]) -> Vec<(usize, Color32)> {
    if !text.contains('#') && !text.contains("rgb") && !text.contains("RGB") {
        return Vec::new();
    }
    // PHP : « # » hors chaîne y est un commentaire, déjà écarté ; le CSS injecté (heredoc) a
    // ses propres couleurs.
    let css = matches!(lang, tenet_core::Language::Css | tenet_core::Language::Html | tenet_core::Language::Php);
    color_literals(text)
        .into_iter()
        .filter(|&(col, _)| match spans.iter().find(|sp| sp.0 <= col && col < sp.1).map(|sp| sp.2) {
            Some(Highlight::Comment) => false,
            Some(Highlight::String | Highlight::Number | Highlight::Constant | Highlight::ConstantBuiltin | Highlight::HtmlValue | Highlight::SqlLiteral) => true,
            _ => css,
        })
        .collect()
}

/// Les couleurs écrites dans une ligne : (colonne du début, couleur). `#rgb`, `#rgba`,
/// `#rrggbb`, `#rrggbbaa`, `rgb(r, g, b)` et `rgba(r, g, b, a)`.
pub(crate) fn color_literals(text: &str) -> Vec<(usize, Color32)> {
    color_spans(text).into_iter().map(|(col, _, c)| (col, c)).collect()
}

/// Comme `color_literals`, avec la longueur (en caractères) de chaque couleur écrite.
pub(crate) fn color_spans(text: &str) -> Vec<(usize, usize, Color32)> {
    let chars: Vec<char> = text.chars().collect();
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '-' || c == '$';
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '#' && !(i > 0 && (ident(chars[i - 1]) || chars[i - 1] == '&')) {
            let n = chars[i + 1..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
            let after = chars.get(i + 1 + n).copied();
            if matches!(n, 3 | 4 | 6 | 8) && !after.is_some_and(ident) {
                let h: String = chars[i + 1..i + 1 + n].iter().collect();
                let v = |k: usize, w: usize| u8::from_str_radix(&h[k..k + w], 16).unwrap_or(0);
                let (r, g, b, a) = match n {
                    3 | 4 => (v(0, 1) * 17, v(1, 1) * 17, v(2, 1) * 17, if n == 4 { v(3, 1) * 17 } else { 255 }),
                    _ => (v(0, 2), v(2, 2), v(4, 2), if n == 8 { v(6, 2) } else { 255 }),
                };
                out.push((i, 1 + n, Color32::from_rgba_unmultiplied(r, g, b, a)));
                i += 1 + n;
                continue;
            }
        }
        if (c == 'r' || c == 'R') && !(i > 0 && ident(chars[i - 1])) {
            let rest: String = chars[i..chars.len().min(i + 48)].iter().collect();
            let low = rest.to_ascii_lowercase();
            let head = if low.starts_with("rgba(") { 5 } else if low.starts_with("rgb(") { 4 } else { 0 };
            if head > 0
                && let Some(end) = rest.find(')')
            {
                let parts: Vec<&str> = rest[head..end].split([',', ' ', '/']).filter(|p| !p.is_empty()).collect();
                let num = |p: &str| -> Option<f32> {
                    if let Some(x) = p.strip_suffix('%') { x.parse::<f32>().ok().map(|v| v * 2.55) } else { p.parse().ok() }
                };
                if parts.len() >= 3
                    && let (Some(r), Some(g), Some(b)) = (num(parts[0]), num(parts[1]), num(parts[2]))
                {
                    let a = parts.get(3).and_then(|p| if let Some(x) = p.strip_suffix('%') { x.parse::<f32>().ok().map(|v| v / 100.0) } else { p.parse().ok() }).unwrap_or(1.0);
                    let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
                    let len = rest[..=end].chars().count();
                    out.push((i, len, Color32::from_rgba_unmultiplied(q(r), q(g), q(b), q(a * 255.0))));
                    i += len - 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Réécrit `orig` (une couleur écrite) avec la couleur `c`, dans la même forme : `#rgb` reste
/// court si possible, la casse des chiffres hexadécimaux est gardée, l'alpha ajouté seulement
/// s'il le faut ; `rgb()`/`rgba()` gardent leurs séparateurs (virgules ou espaces).
pub(crate) fn format_color(orig: &str, c: Color32) -> String {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    if orig.starts_with('#') {
        let upper = orig.chars().any(|ch| ch.is_ascii_uppercase());
        let short_ok = [r, g, b, a].iter().all(|v| v % 17 == 0);
        let s = match (orig.len(), a == 255) {
            (4, true) if short_ok => format!("#{:x}{:x}{:x}", r / 17, g / 17, b / 17),
            (5, _) if short_ok => format!("#{:x}{:x}{:x}{:x}", r / 17, g / 17, b / 17, a / 17),
            (_, true) => format!("#{r:02x}{g:02x}{b:02x}"),
            _ => format!("#{r:02x}{g:02x}{b:02x}{a:02x}"),
        };
        return if upper { s.to_uppercase() } else { s };
    }
    let alpha = {
        let v = format!("{:.2}", a as f32 / 255.0);
        let v = v.trim_end_matches('0').trim_end_matches('.').to_string();
        if v.is_empty() { "0".to_string() } else { v }
    };
    let caps = orig.starts_with('R');
    let name = |n: &str| if caps { n.to_uppercase() } else { n.to_string() };
    if orig.contains(',') {
        if a == 255 && !orig.to_ascii_lowercase().starts_with("rgba") { format!("{}({r}, {g}, {b})", name("rgb")) } else { format!("{}({r}, {g}, {b}, {alpha})", name("rgba")) }
    } else if a == 255 {
        format!("{}({r} {g} {b})", name("rgb"))
    } else {
        format!("{}({r} {g} {b} / {alpha})", name("rgb"))
    }
}

/// Blanc cassé des looks clairs (« frame-white »).
const SNOW: Color32 = theme::rgb(0xe8eaf2);

/// Comment peindre le pouce de la barre verticale à cette image.
struct ThumbLook {
    /// Un nom de `SCROLLBAR_STYLES`.
    style: &'static str,
    /// 0 au repos, 0,5 survolé, 1 saisi : par paliers pour « frame » (inchangé), animé sinon.
    k: f32,
    /// Survol (glisser compris) et saisie, animés de 0 à 1.
    hover: f32,
    drag: f32,
    /// Rayon réglé (`scrollbar_radius`).
    radius: f32,
}

impl ThumbLook {
    /// La forme peinte du pouce, à partir de sa place dans la bande (`t`, qui reste la zone
    /// que l'on saisit).
    fn shape(&self, t: Rect) -> Rect {
        let lerp = |a: f32, b: f32, x: f32| a + (b - a) * x;
        // Une colonne centrée, de cette largeur, un peu en retrait en haut et en bas.
        let column = |w: f32, inset: f32| Rect::from_center_size(t.center(), vec2(w, (t.height() - 2.0 * inset).max(w)));
        match self.style {
            "pill" => column(lerp(4.0, 9.0, self.hover), 3.0),
            "line" => column(lerp(2.0, t.width() - 4.0, self.hover), 2.0),
            _ => t,
        }
    }

    /// Le rayon des coins pour cette forme : celui du réglage, borné à la moitié de sa plus
    /// petite dimension ; la pilule est toujours entièrement arrondie.
    fn corner(&self, t: Rect) -> f32 {
        let half = t.width().min(t.height()) / 2.0;
        if self.style == "pill" { half } else { self.radius.clamp(0.0, half) }
    }
}

/// Le fond de la bande. « frame », « frame-white » : la bande sombre bordée d'un filet ;
/// « pill », « line » : invisible, elle n'apparaît qu'au survol.
fn track_bg(p: &egui::Painter, style: &str, track: Rect, hover: f32) {
    match style {
        "pill" | "line" => {
            p.rect_filled(track, 0.0, theme::mix(theme::EDITOR_BG, theme::FIELD, hover));
            if hover > 0.0 {
                p.vline(track.left() + 0.5, track.y_range(), Stroke::new(1.0, crate::widgets::alpha(theme::BORDER, hover)));
            }
        }
        _ => {
            p.rect_filled(track, 0.0, theme::FIELD);
            p.vline(track.left() + 0.5, track.y_range(), Stroke::new(1.0, theme::BORDER));
        }
    }
}

/// Le corps du pouce (sous les repères, qui restent visibles par-dessus).
fn thumb_body(p: &egui::Painter, look: &ThumbLook, t: Rect) {
    let (k, c) = (look.k, look.corner(t));
    let alpha = crate::widgets::alpha;
    match look.style {
        // Cadre : un fond à peine teinté, tout est dans le contour.
        "frame" => {
            p.rect_filled(t, c, alpha(theme::ACCENT, 0.10 + 0.08 * k));
        }
        // Le même cadre en blanc cassé : un voile presque transparent.
        "frame-white" => {
            p.rect_filled(t, c, alpha(SNOW, 0.05 + 0.06 * k));
        }
        // Pilule : la couleur du texte, plus franche au survol et au glisser.
        "pill" => {
            p.rect_filled(t, c, alpha(theme::TEXT, 0.20 + 0.30 * k));
        }
        // Trait : l'accent plein quand il est fin ; devenu pouce, un fond léger sous son contour.
        "line" => {
            let a = 0.85 + (0.16 + 0.10 * look.drag - 0.85) * look.hover;
            p.rect_filled(t, c, alpha(theme::ACCENT, a));
        }
        _ => {}
    }
}

/// Les bords du pouce (au-dessus des repères) : un contour fin sur les quatre côtés.
fn thumb_edges(p: &egui::Painter, look: &ThumbLook, t: Rect) {
    let (k, c) = (look.k, look.corner(t));
    let line = |col: Color32| {
        p.rect_stroke(t, c, Stroke::new(1.0, col), StrokeKind::Inside);
    };
    match look.style {
        "frame" => line(theme::mix(theme::ACCENT, Color32::WHITE, 0.25 * k)),
        // Discret au repos, net au survol, franc pendant le glisser.
        "frame-white" => line(crate::widgets::alpha(SNOW, 0.32 + 0.58 * k)),
        // Le contour d'accent n'apparaît qu'en devenant pouce.
        "line" if look.hover > 0.0 => line(crate::widgets::alpha(theme::mix(theme::ACCENT, Color32::WHITE, 0.25 * look.drag), 0.85 * look.hover)),
        _ => {}
    }
}

/// Le fantôme du pouce là où un clic l'amènera (survol hors du pouce).
fn thumb_ghost(p: &egui::Painter, look: &ThumbLook, g: Rect) {
    let c = look.corner(g);
    match look.style {
        // Les cadres à angles droits : fond voilé, arêtes haute et basse en pointillés.
        "frame" | "frame-white" if c == 0.0 => {
            p.rect_filled(g, 0.0, Color32::from_white_alpha(8));
            for yy in [g.top() + 0.5, g.bottom() - 0.5] {
                let mut x = g.left();
                while x < g.right() {
                    p.hline(x..=(x + 3.0).min(g.right()), yy, Stroke::new(1.0, Color32::from_white_alpha(70)));
                    x += 6.0;
                }
            }
        }
        // Arrondis : le même voile, cerclé d'un trait pâle.
        "frame" | "frame-white" => {
            p.rect_filled(g, c, Color32::from_white_alpha(8));
            p.rect_stroke(g, c, Stroke::new(1.0, Color32::from_white_alpha(45)), StrokeKind::Inside);
        }
        _ => {
            p.rect_filled(g, c, Color32::from_white_alpha(14));
        }
    }
}

/// Une occurrence du nom sous le curseur ; `origin` : celle où est le curseur.
fn usage_mark(p: &egui::Painter, style: &str, r: Rect, write: bool, origin: bool) {
    let fill = if write { theme::USAGE_WRITE } else { theme::USAGE_READ };
    let tone = if write { theme::WARNING } else { theme::rgb(0x7dcfff) };
    // Combinaisons « forme-couleur » : l'origine dans un cadre ou entre quatre crochets fins,
    // les autres occurrences soulignées de la même couleur.
    if let Some((shape, hue)) = style.split_once('-') {
        let c = match hue {
            "pink" => theme::rgb(0xdd2266),
            "gold" => theme::GOLD,
            "white" => theme::rgb(0xe6e9f5),
            _ => theme::rgb(0x7aa2f7),
        };
        let s = Stroke::new(1.0, c);
        if !origin {
            p.line_segment([pos2(r.left() + 1.0, r.bottom() - 0.5), pos2(r.right() - 1.0, r.bottom() - 0.5)], s);
        } else if shape == "frame" {
            p.rect_stroke(r.expand(1.0), CornerRadius::same(4), s, StrokeKind::Inside);
        } else {
            let r = r.expand(1.5);
            let l = 5.0;
            for (k, dx, dy) in [(r.left_top(), 1.0, 1.0), (r.right_top(), -1.0, 1.0), (r.left_bottom(), 1.0, -1.0), (r.right_bottom(), -1.0, -1.0)] {
                p.line_segment([k, pos2(k.x + dx * l, k.y)], s);
                p.line_segment([k, pos2(k.x, k.y + dy * l)], s);
            }
        }
        return;
    }
    match style {
        // Cadre : l'origine dans un cadre net, couleur d'accent ; les autres en pastilles.
        "frame" => {
            p.rect_filled(r, CornerRadius::same(4), fill);
            if origin {
                p.rect_stroke(r.expand(1.0), CornerRadius::same(5), Stroke::new(1.5, theme::ACCENT_TEXT), StrokeKind::Outside);
            }
        }
        // Soulignés : un trait de couleur sous chaque usage ; l'origine en pastille cerclée.
        "underline" => {
            if origin {
                p.rect_filled(r, CornerRadius::same(4), theme::mix(theme::EDITOR_BG, tone, 0.22));
                p.rect_stroke(r, CornerRadius::same(4), Stroke::new(1.0, tone.gamma_multiply(0.8)), StrokeKind::Inside);
            } else {
                p.line_segment([pos2(r.left() + 1.0, r.bottom() - 0.5), pos2(r.right() - 1.0, r.bottom() - 0.5)], Stroke::new(2.0, tone.gamma_multiply(0.75)));
            }
        }
        // Halo : l'origine baignée d'une lueur douce ; les autres simplement cerclées.
        "halo" => {
            if origin {
                for (k, a) in [(5.0, 0.05f32), (3.0, 0.09), (1.5, 0.16)] {
                    p.rect_filled(r.expand(k), CornerRadius::same(6 + k as u8), crate::widgets::alpha(tone, a));
                }
            } else {
                p.rect_stroke(r, CornerRadius::same(4), Stroke::new(1.0, tone.gamma_multiply(0.55)), StrokeKind::Inside);
            }
        }
        // Crochets : quatre coins lumineux autour de l'origine, pastilles pour les autres.
        "brackets" => {
            if !origin {
                p.rect_filled(r, CornerRadius::same(4), fill);
            } else {
                let r = r.expand(1.5);
                let (l, s) = (5.0, Stroke::new(1.0, theme::GOLD));
                for (c, dx, dy) in [(r.left_top(), 1.0, 1.0), (r.right_top(), -1.0, 1.0), (r.left_bottom(), 1.0, -1.0), (r.right_bottom(), -1.0, -1.0)] {
                    p.line_segment([c, pos2(c.x + dx * l, c.y)], s);
                    p.line_segment([c, pos2(c.x, c.y + dy * l)], s);
                }
            }
        }
        // Rose : l'origine soulignée d'un trait rose vif, les autres en pastilles.
        "pink" => {
            if origin {
                p.line_segment([pos2(r.left() + 1.0, r.bottom() - 0.5), pos2(r.right() - 1.0, r.bottom() - 0.5)], Stroke::new(2.0, theme::rgb(0xdd2266)));
            } else {
                p.rect_filled(r, CornerRadius::same(4), fill);
            }
        }
        _ => {
            p.rect_filled(r, CornerRadius::same(4), fill);
        }
    }
}

/// L'apparence des sélections (réglage « selection_style ») : fond, contour, halo.
struct SelStyle {
    classic: bool,
    fill: Color32,
    stroke: Color32,
    glow: bool,
}

impl SelStyle {
    fn of(name: &str) -> Self {
        // Les couleurs sont dans `theme` : le tableur peint ses cellules choisies des mêmes.
        let (fill, stroke, glow) = theme::selection_colors(name);
        let classic = !theme::SELECTION_STYLES[1..].contains(&name);
        SelStyle { classic, fill, stroke, glow }
    }
}

/// Le contour d'une sélection sur plusieurs lignes (rectangles empilés) : un polygone qui
/// descend par la droite et remonte par la gauche, aux angles arrondis.
fn selection_outline(rects: &[Rect]) -> Vec<egui::Pos2> {
    let mut pts = Vec::new();
    for r in rects {
        pts.push(pos2(r.right(), r.top()));
        pts.push(pos2(r.right(), r.bottom()));
    }
    for r in rects.iter().rev() {
        pts.push(pos2(r.left(), r.bottom()));
        pts.push(pos2(r.left(), r.top()));
    }
    // Points en double (bords alignés) retirés, puis arrondi de chaque angle.
    pts.dedup_by(|a, b| (a.x - b.x).abs() < 0.5 && (a.y - b.y).abs() < 0.5);
    let n = pts.len();
    let mut out = Vec::with_capacity(n * 4);
    for i in 0..n {
        let (a, p, b) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
        let (da, db) = (a - p, b - p);
        // Point aligné : rien à arrondir.
        if (da.x * db.y - da.y * db.x).abs() < 0.01 {
            out.push(p);
            continue;
        }
        let r = 4.0f32.min(da.length() / 2.0).min(db.length() / 2.0);
        let p1 = p + da.normalized() * r;
        let p2 = p + db.normalized() * r;
        for k in 0..=4 {
            let t = k as f32 / 4.0;
            let q = p1.lerp(p, t).lerp(p.lerp(p2, t), t);
            out.push(q);
        }
    }
    out
}

#[cfg(test)]
mod completion_tests {
    use super::*;
    use tenet_core::Language;

    fn item(label: &str, depth: u32, freq: u32) -> CompItem {
        CompItem { label: label.into(), insert: label.into(), depth, freq, smart: true, ..Default::default() }
    }

    #[test]
    fn ranking_and_camel_humps() {
        let items = vec![item("getTotal", 1, 50), item("get_balance", 0, 2), item("getValue", 0, 1), item("send", 0, 9)];
        let names = |v: Vec<CompItem>| v.into_iter().map(|i| i.label).collect::<Vec<_>>();
        // Membres du type même d'abord, puis les plus utilisés.
        assert_eq!(names(rank_items(&items, "get")), vec!["get_balance", "getValue", "getTotal"]);
        assert_eq!(names(rank_items(&items, "gV")), vec!["getValue"]);
        assert_eq!(names(rank_items(&items, "gb")), vec!["get_balance"]);
        assert_eq!(rank_items(&items, "").len(), 4);
        // Une méthode d'instance après `self::` (atténuée) passe après, même mieux classée.
        let mut faded = item("getAll", 0, 99);
        faded.faded = true;
        let items = vec![faded, item("getTotal", 3, 0)];
        assert_eq!(names(rank_items(&items, "get")), vec!["getTotal", "getAll"]);
    }

    #[test]
    fn snippet_fields_with_tab() {
        let mut doc = Document::new("<?php\n", Language::Php);
        doc.set_cursor(6, false);
        let mut view = EditorView::default();
        let t = tenet_core::templates::defaults("php").into_iter().find(|t| t.abbr == "fore").unwrap();
        let exp = tenet_core::templates::expand_template(&t, "", "    ", None);
        view.insert_expansion(&mut doc, 6..6, exp);
        // Premier champ sélectionné : on tape, Tab passe au suivant.
        doc.type_text("$rows");
        let tab = Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert!(view.snippet_key(&mut doc, &tab));
        doc.type_text("$r");
        let text = doc.rope.to_string();
        assert!(text.contains("foreach ($rows as $r)"), "{text}");
        // Jusqu'à la fin : plus de modèle en cours.
        while view.snippet.is_some() {
            view.snippet_key(&mut doc, &tab);
        }
        assert!(doc.tracked.is_empty());
    }

    #[test]
    fn one_letter_names_have_usages() {
        let src = "destinations.forEach((d, i) => {\n  add(d.id, i, $d, dd, 'd');\n});";
        let mut doc = Document::new(src, Language::JavaScript);
        doc.set_cursor(22, false);
        let mut view = EditorView::default();
        let lines = [0, 1, 2];
        view.ensure_highlights(&doc, &lines);
        let u = view.usages(&doc, &lines, &[]);
        // `d` en paramètre et dans `d.id` ; ni `$d`, ni `dd`, ni la chaîne, ni le `d` de `add`.
        assert_eq!(u.get(&0).map(|v| v.iter().map(|x| x.0).collect::<Vec<_>>()), Some(vec![22]));
        assert_eq!(u.get(&1).map(|v| v.iter().map(|x| x.0).collect::<Vec<_>>()), Some(vec![6]));
        assert!(!u.contains_key(&2));
    }

    /// Les propositions des mots du fichier et des noms du projet portent leur sorte.
    #[test]
    fn word_items_carry_their_kind() {
        use crate::comppop::{Kind, Scope};
        let mut ix = crate::project::ProjectIndex::default();
        ix.insert_for_tests(&[
            ("lib/Mailer.php", "<?php\nclass Mailer { public function sendMail(string $to): bool { return true; } }\n"),
            ("public/vendor.js", "function mailArrow() {}\nfunction sendMailJs() {}\n"),
        ]);
        let ix = Arc::new(ix);
        let mut view = EditorView { symbols: ix.names.clone(), index: Some(ix.clone()), ..Default::default() };
        let mut doc = Document::new("<?php\nfunction mailbox_local() {}\n$mailbox = 1;\nmai", Language::Php);
        doc.path = Some("/projet/main.php".into());
        doc.set_cursor(doc.rope.len_chars(), false);
        view.update_completion(&doc, true);
        let items = &view.completion.as_ref().unwrap().items;
        let get = |l: &str| items.iter().find(|i| i.label == l).unwrap_or_else(|| panic!("{l} absent : {items:?}"));
        assert_eq!((get("Mailer").kind, get("Mailer").scope), (Kind::Class, Scope::Project));
        assert_eq!(get("Mailer").origin, "Mailer.php");
        assert_eq!(get("mailbox_local").kind, Kind::Word);
        // Une fonction d'un fichier JS n'a rien à faire dans un fichier PHP…
        assert!(!items.iter().any(|i| i.label == "mailArrow"), "{items:?}");
        // … mais dans un <script>, si.
        let mut js = Document::new("<?php ?>\n<script>\nmai", Language::Php);
        js.set_cursor(js.rope.len_chars(), false);
        view.update_completion(&js, true);
        assert!(view.completion.as_ref().unwrap().items.iter().any(|i| i.label == "mailArrow" && i.kind == Kind::Function));
        // Un `$` au milieu d'un mot PHP commence une variable ("status$type").
        let mut interp = Document::new("<?php\n$s = \"status$type\";\nsta", Language::Php);
        interp.set_cursor(interp.rope.len_chars(), false);
        let mut fresh = EditorView::default();
        fresh.update_completion(&interp, true);
        let labels: Vec<String> = fresh.completion.as_ref().map(|c| c.items.iter().map(|i| i.label.clone()).collect()).unwrap_or_default();
        assert!(labels.contains(&"status".to_string()) && !labels.iter().any(|l| l.contains("status$")), "{labels:?}");
        // Une méthode d'un autre fichier : sa classe, ses paramètres, son type.
        let mut view2 = EditorView { symbols: ix.names.clone(), index: Some(ix.clone()), ..Default::default() };
        let mut d3 = Document::new("<?php\nsendM", Language::Php);
        d3.set_cursor(d3.rope.len_chars(), false);
        view2.update_completion(&d3, true);
        let m = &view2.completion.as_ref().unwrap().items[0];
        assert_eq!((m.label.as_str(), m.kind, m.origin.as_str(), m.params.as_str(), m.detail.as_str()), ("sendMail", Kind::Method, "Mailer", "(string $to)", "bool"));
        // Fonctions intégrées de PHP, une fois leur documentation décompressée.
        let _ = tenet_core::docs::by_name(tenet_core::docs::Db::Php, "");
        let mut d4 = Document::new("<?php\nstr_rep", Language::Php);
        d4.set_cursor(d4.rope.len_chars(), false);
        view2.update_completion(&d4, false);
        let items = &view2.completion.as_ref().unwrap().items;
        assert!(items.iter().any(|i| i.label == "str_replace" && i.kind == Kind::Builtin && i.scope == Scope::Builtin && i.params.contains("$subject")), "{items:?}");
    }

    /// Coût de la complétion à chaque frappe (sans puis avec sortes et fonctions intégrées) :
    /// `cargo test --profile fast -p tenet-app bench_completion -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_completion() {
        let mut src = String::from("<?php\n");
        for i in 0..3000 {
            src.push_str(&format!("function user_action_{i}($user_{i}) {{ return str_replace('a', 'b', $user_{i}); }}\n"));
        }
        let files: Vec<(String, String)> = (0..200)
            .map(|f| {
                let mut t = format!("<?php\nclass Service{f} {{\n");
                for i in 0..100 {
                    t.push_str(&format!("    public function process{f}_{i}(string $s): int {{ return 0; }}\n"));
                }
                t.push_str("}\n");
                (format!("src/Service{f}.php"), t)
            })
            .collect();
        let refs: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let mut ix = crate::project::ProjectIndex::default();
        ix.insert_for_tests(&refs);
        let ix = Arc::new(ix);
        // Le meilleur de plusieurs passes, sans puis avec l'index et la documentation (déjà
        // décompressée : `free_with_prefix` et `classify` ne l'attendent jamais).
        let time = |view: &mut EditorView, doc: &Document| {
            (0..7)
                .map(|_| {
                    let t = Instant::now();
                    for _ in 0..100 {
                        view.update_completion(doc, false);
                    }
                    t.elapsed().as_secs_f64() * 1e4
                })
                .fold(f64::MAX, f64::min)
        };
        for typed in ["us", "use", "pro", "str", "Serv", "proc"] {
            let mut doc = Document::new(&format!("{src}{typed}"), Language::Php);
            doc.path = Some("/projet/main.php".into());
            doc.set_cursor(doc.rope.len_chars(), false);
            let mut words = EditorView { symbols: ix.names.clone(), ..Default::default() };
            let mut kinds = EditorView { symbols: ix.names.clone(), index: Some(ix.clone()), ..Default::default() };
            let a = time(&mut words, &doc);
            let _ = tenet_core::docs::by_name(tenet_core::docs::Db::Php, "");
            let b = time(&mut kinds, &doc);
            let n = kinds.completion.as_ref().map_or(0, |c| c.items.len());
            let mut it = CompItem::word(typed);
            let t = Instant::now();
            for _ in 0..1000 {
                it.kind = Default::default();
                crate::comppop::classify(&mut it, Language::Php, Some(crate::comppop::Family::Php), Some(&ix), doc.path.as_deref());
            }
            let one = t.elapsed().as_secs_f64() * 1e3;
            println!("« {typed:>4} » : {a:6.1} µs sans sortes, {b:6.1} µs avec ({n} propositions) ; classify : {one:.2} µs le nom");
        }
    }

    /// Frappe lettre par lettre en PHP (mot, `$this->`, `Classe::`), réponses de l'analyse et
    /// du serveur de langage différées de quelques images (parfois dépassées par la frappe
    /// suivante) : à chaque image, la fenêtre ouverte le reste tant qu'il y a des
    /// propositions, ne rétrécit pas, ne change pas de côté, et l'élément choisi aux flèches ne
    /// saute pas à l'arrivée d'une réponse.
    #[test]
    fn completion_does_not_flicker() {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, None, None);
        let src = "<?php\nclass Mailer {\n    const SENDER = 'a';\n    public static function sendNow(): void {}\n    public function sendMail(string $to): bool { return true; }\n    public function sendLater(): void {}\n    public function run() {\n        $sendCount = 0;\n        ";
        // Le serveur de langage simulé : ces noms, que `lsp_completion` filtre par le mot tapé.
        let server = ["sendmail_lsp_hint", "send_via_server", "senderAddressLsp", "sentinel_value", "this_lsp"];
        let lsp_items = || server.iter().map(|n| crate::lsp::CompletionItem { label: n.to_string(), insert: n.to_string(), detail: String::new(), kind: 3 }).collect::<Vec<_>>();
        let font = FontId::monospace(14.0);
        let metrics = crate::comppop::Metrics { font: &font, char_w: 8.4, line_h: 18.0 };
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0));
        let mut ix = crate::project::ProjectIndex::default();
        let tail = "\n    }\n}\n";
        ix.insert_for_tests(&[("main.php", &format!("{src}{tail}"))]);
        let ix = Arc::new(ix);
        enum Due {
            Smart(crate::smart::Reply),
            Lsp(usize, u64),
        }
        for (case, typed) in [("mot", "sendM"), ("membre", "$this->sendL"), ("statique", "Mailer::sen")] {
            let mut doc = Document::new(&format!("{src}{tail}"), Language::Php);
            doc.set_cursor(src.chars().count(), false);
            let mut view = EditorView { symbols: ix.names.clone(), index: Some(ix.clone()), ..Default::default() };
            doc.path = Some("/p/main.php".into());
            let mut queue: Vec<(usize, Due)> = Vec::new();
            let mut frame = 0;
            // Depuis la dernière ouverture : largeur, côté, élément choisi.
            let mut armed = 0u8;
            let mut shown: Vec<String> = Vec::new();
            let (mut width, mut side, mut chose_down) = (0.0_f32, None, false);
            let mut opened_ever = false;
            let run_frame = |view: &mut EditorView, doc: &mut Document, queue: &mut Vec<(usize, Due)>, frame: usize, armed: &mut u8, width: &mut f32, side: &mut Option<bool>, shown: &mut Vec<String>, what: &str| {
                // Les réponses dues à cette image.
                let before = view.completion.as_ref().and_then(|c| c.items.get(c.selected).map(|i| (i.label.clone(), c.selected > 0)));
                let mut late = false;
                let mut i = 0;
                while i < queue.len() {
                    if queue[i].0 <= frame {
                        late = true;
                        match queue.remove(i).1 {
                            Due::Smart(r) => view.smart_completion(doc, r),
                            Due::Lsp(pos, version) => view.lsp_completion(doc, pos, version, lsp_items()),
                        }
                    } else {
                        i += 1;
                    }
                }
                if let Some(c) = &view.completion
                    && late
                    && let Some((label, true)) = &before
                    && c.items.iter().any(|i| &i.label == label)
                {
                    assert_eq!(&c.items[c.selected].label, label, "{case} : l'élément choisi a sauté ({what}, image {frame})");
                }
                let mut r = Rect::NOTHING;
                let mut above = None;
                ctx.run_ui(egui::RawInput { screen_rect: Some(bounds), ..Default::default() }, |ui| {
                    if view.completion.is_some() {
                        let layer = egui::LayerId::new(egui::Order::Foreground, ui.scope_id().with("completion"));
                        r = view.paint_completion(ui.ctx(), layer, doc, &metrics, 300.0, (400.0, 418.0), bounds);
                        above = view.completion.as_ref().and_then(|c| c.above);
                    }
                }).textures_delta.clear();
                // Une frappe filtre la liste : ce qui y était et garde le mot tapé y reste (sans
                // attendre que l'analyse ou le serveur le redonnent).
                let word: String = {
                    let head = doc.primary().head;
                    let mut start = head;
                    while start > 0 && is_word_char(doc.rope.char(start - 1)) {
                        start -= 1;
                        if doc.rope.char(start) == '$' {
                            break;
                        }
                    }
                    doc.rope.slice(start..head).to_string()
                };
                let labels: Vec<String> = view.completion.as_ref().map(|c| c.items.iter().map(|i| i.label.clone()).collect()).unwrap_or_default();
                if what.starts_with("touche") && !word.is_empty() {
                    let bare = word.trim_start_matches('$').to_lowercase();
                    for l in shown.iter().filter(|l| l.trim_start_matches(['$', '.']).to_lowercase().starts_with(&bare) && **l != word) {
                        assert!(labels.contains(l), "{case} : « {l} » a quitté la liste en tapant ({what}, image {frame}) : {labels:?}");
                    }
                }
                *shown = labels;
                // 0 : pas encore ouverte, 1 : ouverte, 2 : fermée faute de propositions (elle ne
                // doit pas revenir sans nouvelle frappe : ce serait un clignotement).
                let open = view.completion.is_some();
                assert!(!(open && *armed == 2), "{case} : fenêtre refermée puis rouverte ({what}, image {frame})");
                if open && *armed == 1 {
                    assert!(r.width() + 0.01 >= *width, "{case} : largeur {} → {} ({what}, image {frame})", width, r.width());
                    assert!(side.is_none() || *side == above, "{case} : changement de côté ({what}, image {frame})");
                }
                if open {
                    *armed = 1;
                    *width = r.width();
                    *side = above;
                } else if *armed == 1 {
                    *armed = 2;
                }
            };
            for (k, ch) in typed.chars().enumerate() {
                let word = is_word_char(ch);
                doc.type_text(&ch.to_string());
                if !word {
                    view.completion = None;
                    armed = 0;
                    width = 0.0;
                    side = None;
                }
                if word || matches!(ch, '>' | ':' | '.') {
                    view.update_completion(&doc, false);
                }
                // Une frappe peut rouvrir une liste fermée faute de propositions.
                if armed == 2 {
                    armed = 0;
                }
                if let Some((head, forced)) = view.smart_wanted.take() {
                    let req = crate::smart::Request { snap: doc.snapshot(), head, path: Some("/p/main.php".into()), root: "/p".into(), index: Some(ix.clone()), forced };
                    queue.push((frame + 2, Due::Smart(crate::smart::answer(&req))));
                }
                if let Some((pos, _)) = view.lsp_wanted.take() {
                    queue.push((frame + 3, Due::Lsp(pos, doc.version())));
                }
                run_frame(&mut view, &mut doc, &mut queue, frame, &mut armed, &mut width, &mut side, &mut shown, &format!("touche {ch:?}"));
                frame += 1;
                // Une fois la liste ouverte, la flèche bas : l'élément choisi doit tenir.
                if armed == 1 && !chose_down && view.completion.as_ref().is_some_and(|c| c.items.len() > 1) {
                    let down = Event::Key { key: Key::ArrowDown, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
                    assert!(view.completion_key(&mut doc, &down));
                    chose_down = true;
                }
                opened_ever |= view.completion.is_some();
                // Frappe tantôt lente (les réponses arrivent), tantôt rapide (elles sont dépassées).
                for _ in 0..if k % 2 == 0 { 4 } else { 1 } {
                    run_frame(&mut view, &mut doc, &mut queue, frame, &mut armed, &mut width, &mut side, &mut shown, "attente");
                    frame += 1;
                }
            }
            for _ in 0..5 {
                run_frame(&mut view, &mut doc, &mut queue, frame, &mut armed, &mut width, &mut side, &mut shown, "fin");
                frame += 1;
            }
            assert!(opened_ever && view.completion.is_some(), "{case} : jamais ouverte");
            assert!(chose_down, "{case}");
        }
    }

    #[test]
    fn accepting_a_class_adds_its_use() {
        let src = "<?php\nnamespace App\\Billing;\n\nuse App\\Zeta\\Thing;\n\n$m = new Mai";
        let mut doc = Document::new(src, Language::Php);
        doc.set_cursor(doc.rope.len_chars(), false);
        let mut view = EditorView::default();
        let it = CompItem { label: "Mailer".into(), insert: "Mailer".into(), import: Some(crate::smart::Import::Php { fqn: "App\\Mail\\Mailer".into() }), smart: true, ..Default::default() };
        view.accept(&mut doc, it, 3);
        assert_eq!(doc.rope.to_string(), "<?php\nnamespace App\\Billing;\n\nuse App\\Mail\\Mailer;\nuse App\\Zeta\\Thing;\n\n$m = new Mailer");
        // Une seule annulation défait tout.
        doc.undo();
        assert_eq!(doc.rope.to_string(), src);
    }
}

#[cfg(test)]
mod color_tests {
    use super::*;

    #[test]
    fn return_lines_only_in_range() {
        let mut js = String::new();
        for i in 0..300 {
            js.push_str(&format!("function f{i}(x) {{\n  if (x) {{\n    return {i};\n  }}\n  return 0;\n}}\n"));
        }
        let doc = Document::new(&js, tenet_core::Language::JavaScript);
        for (first, last) in [(0, 5), (601, 640), (1795, 1799), (3, 3)] {
            let want: HashSet<usize> = (first..=last).filter(|&l| doc.line_text(l).trim_start().starts_with("return")).collect();
            assert_eq!(return_lines(&doc, first, last), want, "{first}..={last}");
        }
    }

    #[test]
    fn rewrites_colors_in_their_own_form() {
        let c = Color32::from_rgb(0x11, 0x22, 0x33);
        assert_eq!(format_color("#fff", c), "#123");
        assert_eq!(format_color("#FFF", Color32::from_rgb(0x12, 0x22, 0x33)), "#122233");
        assert_eq!(format_color("#abcdef", c), "#112233");
        assert_eq!(format_color("rgb(1, 2, 3)", c), "rgb(17, 34, 51)");
        assert_eq!(format_color("rgba(1, 2, 3, 0.5)", c), "rgba(17, 34, 51, 1)");
        // Semi-transparente : egui garde la couleur prémultipliée, à une unité près.
        let half = format_color("rgb(1 2 3)", Color32::from_rgba_unmultiplied(17, 34, 51, 128));
        assert!(half.starts_with("rgb(") && half.ends_with(" / 0.5)"), "{half}");
        assert_eq!(color_spans("a: rgb(1, 2, 3); b: #fff")[0].1, "rgb(1, 2, 3)".len());
        assert_eq!(color_spans("a: rgb(1, 2, 3); b: #fff")[1].1, 4);
    }

    #[test]
    fn finds_css_colors() {
        let v = color_literals("a { color: #fff; background: #12345678; border: 1px solid rgb(10, 20, 30); x: rgba(0 0 0 / 50%) }");
        let cols: Vec<usize> = v.iter().map(|x| x.0).collect();
        assert_eq!(cols.len(), 4, "{cols:?}");
        assert_eq!(v[0].1, Color32::WHITE);
        assert_eq!(v[2].1, Color32::from_rgb(10, 20, 30));
        for no in ["#ab", "#abcde", "foo#fff", "&#123;", "#ffz", "#12345", "$x#fff", "#region"] {
            assert!(color_literals(no).is_empty(), "{no}");
        }
    }
}

#[cfg(test)]
mod text_drag_tests {
    use tenet_core::Language;
    use tenet_core::document::Document;

    fn moved(text: &str, range: std::ops::Range<usize>, drop: usize, copy: bool) -> Option<(String, String)> {
        let mut doc = Document::new(text, Language::from_path(std::path::Path::new("a.txt")));
        let (edits, placed) = super::drop_edits(&doc, range, drop, copy)?;
        doc.apply(edits, tenet_core::history::Kind::Other);
        let all: String = doc.rope.to_string();
        let sel: String = doc.rope.slice(placed).into();
        Some((all, sel))
    }

    #[test]
    fn swatch_ring_only_when_the_color_disappears() {
        use egui::Color32;
        let bg = crate::theme::EDITOR_BG;
        for hidden in [Color32::BLACK, Color32::from_rgb(0, 0, 0x80), Color32::from_rgb(0x22, 0x22, 0x22), Color32::from_rgb(0x1a, 0x10, 0x30), Color32::from_rgba_unmultiplied(255, 0, 0, 10)] {
            assert!(super::swatch_hidden(hidden, bg), "{hidden:?}");
        }
        for seen in [Color32::RED, Color32::from_rgb(0, 0, 255), Color32::from_rgb(0x80, 0, 0), Color32::from_rgb(0x55, 0x55, 0x55), Color32::WHITE, Color32::from_rgb(0, 0x80, 0)] {
            assert!(!super::swatch_hidden(seen, bg), "{seen:?}");
        }
    }

    #[test]
    fn selected_text_moves_and_copies() {
        // Vers la droite, vers la gauche, copie, et sur place (rien).
        assert_eq!(moved("abc def ghi", 0..3, 11, false), Some((" def ghiabc".into(), "abc".into())));
        assert_eq!(moved("abc def ghi", 8..11, 0, false), Some(("ghiabc def ".into(), "ghi".into())));
        assert_eq!(moved("abc def ghi", 4..7, 0, true), Some(("defabc def ghi".into(), "def".into())));
        assert_eq!(moved("abc def ghi", 4..7, 5, false), None);
        assert_eq!(moved("abc def ghi", 4..7, 7, false), None);
        // Sur plusieurs lignes, caractères larges compris.
        assert_eq!(moved("é1\n日本\nz", 3..5, 0, false), Some(("日本é1\n\nz".into(), "日本".into())));
    }

    #[test]
    fn moving_is_one_undo_step() {
        let mut doc = Document::new("abc def ghi", Language::from_path(std::path::Path::new("a.txt")));
        let (edits, _) = super::drop_edits(&doc, 0..3, 11, false).unwrap();
        doc.apply(edits, tenet_core::history::Kind::Other);
        assert_eq!(doc.rope.to_string(), " def ghiabc");
        assert!(doc.undo());
        assert_eq!(doc.rope.to_string(), "abc def ghi");
    }
}

#[cfg(test)]
mod gutter_tests {
    use super::GutterLayout;

    /// La pastille d'un signet numéroté tient dans la gouttière, n'atteint ni les numéros de
    /// ligne (au plus large : autant de chiffres que la dernière ligne) ni la pastille de
    /// diagnostic, et son chiffre y tient en entier ; pour toutes les tailles de police.
    #[test]
    fn bookmark_badge_fits_beside_line_numbers() {
        for size in [8.0_f32, 10.0, 11.0, 13.0, 14.0, 16.0, 20.0, 28.0, 40.0] {
            // Chasse d'un caractère de la police de code (≈ 0,6 de la taille) ; de 1 à 1,8 d'interligne.
            let char_w = size * 0.6;
            for line_height in [1.0_f32, 1.3, 1.5, 1.8] {
                let line_h = (size * line_height).round();
                for lines in [1, 9, 99, 999, 1739, 9999, 12_345, 123_456] {
                    for (blame_w, run_w, mark_w) in [(0.0, 0.0, 0.0), (120.0, 18.0, 22.0), (0.0, 18.0, 0.0)] {
                        let g = GutterLayout::new(lines, char_w, size, line_h, blame_w, run_w, mark_w);
                        let ctx = format!("taille {size}, interligne {line_height}, {lines} lignes, colonnes {blame_w}/{run_w}/{mark_w}");
                        let (bl, br) = g.bookmark;
                        assert!((br - bl - g.badge.x).abs() < 0.01, "{ctx}");
                        // Dans la gouttière, après blame, lancement et diagnostic.
                        assert!(bl >= blame_w + run_w + 0.0, "{ctx}");
                        assert!(g.diag_x + 3.6 <= bl, "diagnostic sous le signet : {ctx}");
                        assert!(br <= g.width, "{ctx}");
                        // Pas plus haut que la ligne.
                        assert!(g.badge.y <= line_h, "{ctx}");
                        // Le chiffre (≈ 0,6 de sa police en largeur, 0,75 en hauteur) entre en entier.
                        assert!(g.badge.x >= g.badge_font * 0.6 + 2.0, "{ctx}");
                        assert!(g.badge.y >= g.badge_font * 0.75, "{ctx}");
                        // Le numéro le plus large (tous les chiffres de la dernière ligne) laisse de l'air.
                        let widest = lines.to_string().len() as f32 * char_w;
                        assert!(g.num_right - widest >= br + 2.0, "numéro sur le signet : {ctx}");
                        // Puis héritage et repliage, dans l'ordre et dans la gouttière.
                        assert!(g.num_right < g.mark_left && g.mark_left + mark_w <= g.fold_left && g.fold_left < g.width, "{ctx}");
                    }
                }
            }
        }
    }

    /// La largeur ne dépend pas des signets et ne bouge pas en dessous de 1000 lignes.
    #[test]
    fn gutter_width_is_stable() {
        let w = |lines| GutterLayout::new(lines, 7.8, 13.0, 18.0, 0.0, 0.0, 0.0).width;
        assert_eq!(w(1), w(999));
        assert!(w(1000) > w(999));
        // Compacte : à peine plus de 5 caractères en plus des chiffres.
        assert!(w(1739) <= (4.0 + 5.5) * 7.8, "{}", w(1739));
    }
}

#[cfg(test)]
mod scrollbar_tests {
    use super::*;

    #[test]
    fn an_old_or_unknown_style_falls_back_to_line() {
        for old in ["spotlight", "neon", "glass", "minimal", "", "n'importe quoi"] {
            assert_eq!(scrollbar_style(old), "line", "{old}");
        }
        for s in SCROLLBAR_STYLES {
            assert_eq!(scrollbar_style(s), s);
        }
        assert_eq!(scrollbar_style(" Frame-White "), "frame-white");
        // Un ancien settings.json se lit sans erreur, et son style retombe sur « line ».
        let s: crate::settings::Settings = serde_json::from_str(r#"{ "scrollbar_style": "neon" }"#).unwrap();
        assert_eq!(scrollbar_style(&s.scrollbar_style), "line");
        assert_eq!(s.scrollbar_radius, 7);
    }

    #[test]
    fn the_radius_is_bounded() {
        assert_eq!(scrollbar_radius(0), 0.0);
        assert_eq!(scrollbar_radius(4), 4.0);
        assert_eq!(scrollbar_radius(SCROLLBAR_RADIUS_MAX), 11.0);
        assert_eq!(scrollbar_radius(500), SCROLLBAR_RADIUS_MAX as f32);
        // Sur un pouce plus étroit que le rayon, les coins s'arrêtent à la moitié de sa largeur.
        let look = |style, radius| ThumbLook { style, k: 0.0, hover: 0.0, drag: 0.0, radius };
        let t = Rect::from_min_size(pos2(0.0, 0.0), vec2(22.0, 100.0));
        assert_eq!(look("frame", 0.0).corner(t), 0.0);
        assert_eq!(look("frame", 11.0).corner(t), 11.0);
        let thin = look("line", 11.0);
        assert_eq!(thin.corner(thin.shape(t)), 1.0);
        // Le cadre garde sa forme ; la pilule, fine au repos, est toujours ronde.
        assert_eq!(look("frame", 0.0).shape(t), t);
        let pill = look("pill", 0.0);
        assert_eq!(pill.shape(t).width(), 4.0);
        assert_eq!(pill.corner(pill.shape(t)), 2.0);
    }
}

#[cfg(test)]
mod ghost_tests_closers {
    #[test]
    fn closers_of_a_proposal() {
        assert_eq!(super::unmatched_closers("!$uid && $mine_only) return ['1=0'];"), 1);
        assert_eq!(super::unmatched_closers("$a, $b)"), 1);
        assert_eq!(super::unmatched_closers("foo($x)"), 0);
        assert_eq!(super::unmatched_closers("')' . $x"), 0);
        assert_eq!(super::unmatched_closers("$x])"), 2);
    }
}
