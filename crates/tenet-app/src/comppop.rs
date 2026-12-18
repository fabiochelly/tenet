//! La fenêtre de complétion. Chaque proposition porte une sorte (fonction intégrée du langage,
//! fonction ou méthode de ce fichier ou d'un autre, classe, propriété, variable, modèle…) et
//! son origine, retrouvées à peu de frais pour les seules propositions retenues : une
//! dichotomie dans les symboles de l'index, une table de hachage dans la documentation
//! intégrée. Le dessin reprend le style des bulles et de la palette de commandes : badge coloré
//! par sorte (couleurs de la palette du code), préfixe tapé en gras, signature et type
//! atténués, origine à droite, description de la ligne choisie en pied, et sa documentation à
//! côté quand elle existe.

use std::path::Path;

use egui::text::{LayoutJob, TextFormat, TextWrapping};
use egui::{Align2, Color32, FontFamily, FontId, LayerId, Rect, Stroke, StrokeKind, pos2, vec2};
use tenet_core::docs::{self, Db};
use tenet_core::index::SymbolKind;
use tenet_core::signature::Signature;
use tenet_core::{Highlight, Language};

use crate::editor::CompItem;
use crate::i18n::t;
use crate::project::ProjectIndex;
use crate::{icons, theme, widgets};

/// Ce qu'est une proposition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// Un mot du fichier, sans déclaration connue.
    #[default]
    Word,
    Variable,
    Function,
    Method,
    /// Fonction intégrée du langage (PHP, JavaScript).
    Builtin,
    /// Classe intégrée du langage.
    BuiltinClass,
    Class,
    Interface,
    Trait,
    Enum,
    Property,
    Constant,
    Keyword,
    /// Modèle de code (abréviation).
    Snippet,
    /// Postfixe (`expr.if`).
    Postfix,
    /// Argument nommé (PHP 8).
    Argument,
    /// Clé d'un tableau.
    Key,
    File,
    Folder,
    Module,
    /// Type générique, paramètre de type (serveur de langage).
    Type,
}

/// D'où vient une proposition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    Unknown,
    /// Déclarée dans le fichier courant.
    Here,
    /// Déclarée dans un autre fichier du projet.
    Project,
    /// Intégrée au langage.
    Builtin,
    /// Proposée par le serveur de langage.
    Server,
}

impl Kind {
    /// Lettre du badge et catégorie de syntaxe qui le colore (aucune : un simple mot).
    pub fn badge(self, label: &str) -> (&'static str, Option<Highlight>) {
        use Highlight as H;
        match self {
            Kind::Word => ("ab", None),
            Kind::Variable => (if label.starts_with('$') { "$" } else { "v" }, Some(H::PhpVariable)),
            Kind::Function => ("f", Some(H::Function)),
            Kind::Method => ("m", Some(H::Method)),
            Kind::Builtin => ("f", Some(H::FunctionBuiltin)),
            Kind::BuiltinClass => ("C", Some(H::TypeBuiltin)),
            Kind::Class => ("C", Some(H::Type)),
            Kind::Interface => ("I", Some(H::Type)),
            Kind::Trait => ("T", Some(H::Type)),
            Kind::Enum => ("E", Some(H::Type)),
            Kind::Type => ("T", Some(H::TypeBuiltin)),
            Kind::Property => ("p", Some(H::Property)),
            Kind::Constant => ("K", Some(H::Constant)),
            Kind::Keyword => ("kw", Some(H::Keyword)),
            Kind::Snippet => ("{}", Some(H::Keyword)),
            Kind::Postfix => (".", Some(H::Keyword)),
            Kind::Argument => ("a:", Some(H::Parameter)),
            Kind::Key => ("[]", Some(H::String)),
            Kind::File => ("", Some(H::String)),
            Kind::Folder => ("", Some(H::Namespace)),
            Kind::Module => ("N", Some(H::Namespace)),
        }
    }

    /// Le nom de la sorte, pour le pied de la liste.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Word => t("mot du fichier"),
            Kind::Variable => t("variable"),
            Kind::Function => t("fonction"),
            Kind::Method => t("méthode"),
            Kind::Builtin => t("fonction intégrée"),
            Kind::BuiltinClass => t("classe intégrée"),
            Kind::Class => t("classe"),
            Kind::Interface => t("interface"),
            Kind::Trait => t("trait"),
            Kind::Enum => t("énumération"),
            Kind::Type => t("type"),
            Kind::Property => t("propriété"),
            Kind::Constant => t("constante"),
            Kind::Keyword => t("mot-clé"),
            Kind::Snippet => t("modèle de code"),
            Kind::Postfix => t("postfixe"),
            Kind::Argument => t("argument nommé"),
            Kind::Key => t("clé"),
            Kind::File => t("fichier"),
            Kind::Folder => t("dossier"),
            Kind::Module => t("module"),
        }
    }

    /// La sorte d'un genre LSP (2 méthode, 3 fonction, 5 champ, 6 variable, 7 classe…).
    pub fn from_lsp(kind: u8, label: &str) -> Kind {
        match kind {
            2 | 4 => Kind::Method,
            3 => Kind::Function,
            5 | 10 => Kind::Property,
            6 => Kind::Variable,
            7 | 22 => Kind::Class,
            8 => Kind::Interface,
            9 => Kind::Module,
            13 => Kind::Enum,
            14 => Kind::Keyword,
            15 => Kind::Snippet,
            17 => Kind::File,
            19 => Kind::Folder,
            20 | 21 => Kind::Constant,
            25 => Kind::Type,
            _ if label.starts_with('$') => Kind::Variable,
            _ => Kind::Word,
        }
    }
}

/// La documentation intégrée d'un langage.
pub fn db_of(lang: Language) -> Option<Db> {
    match lang {
        Language::Php => Some(Db::Php),
        // La base JavaScript n'a pas de fonctions libres (que des méthodes statiques) : rien à
        // proposer hors d'un membre.
        _ => None,
    }
}

fn db_name(db: Db) -> &'static str {
    match db {
        Db::Php => "PHP",
        Db::Js => "JavaScript",
        Db::Css => "CSS",
        Db::Html => "HTML",
    }
}

/// Mots-clés courants : un mot du fichier qui en est un est montré comme tel.
const PHP_KEYWORDS: &str = "abstract array break case catch class clone const continue declare default echo else elseif empty enum extends false final finally fn for foreach function global implements include include_once instanceof insteadof interface isset list match namespace new null private protected public readonly require require_once return static switch throw trait true try unset use while yield";
const JS_KEYWORDS: &str = "async await break case catch class const continue default delete else export extends false finally for from function import instanceof interface let new null return static super switch this throw true try type typeof undefined var void while yield";
const PY_KEYWORDS: &str = "False None True and async await break class continue def elif else except finally for from global import lambda nonlocal pass raise return while with yield";

fn is_keyword(lang: Language, w: &str) -> bool {
    match lang {
        Language::Php => PHP_KEYWORDS.split(' ').any(|k| k.eq_ignore_ascii_case(w)),
        Language::JavaScript | Language::TypeScript | Language::Tsx => JS_KEYWORDS.split(' ').any(|k| k == w),
        Language::Python => PY_KEYWORDS.split(' ').any(|k| k == w),
        _ => false,
    }
}

/// Les paramètres d'une signature, sur une ligne : `(string $a, int ...$b)`, `(a: number)`.
pub fn params_text(lang: Language, sig: &Signature) -> String {
    let php = lang == Language::Php;
    let parts: Vec<String> = sig
        .params
        .iter()
        .map(|p| {
            let dots = if p.variadic { "..." } else { "" };
            let ty = if php { tenet_core::phptypes::short_type(&p.ty) } else { p.ty.clone() };
            match (php, ty.is_empty()) {
                (true, true) => format!("{dots}${}", p.name),
                (true, false) => format!("{ty} {dots}${}", p.name),
                (false, true) => format!("{dots}{}", p.name),
                (false, false) => format!("{dots}{}: {ty}", p.name),
            }
        })
        .collect();
    format!("({})", parts.join(", "))
}

fn short_ret(lang: Language, ret: &str) -> String {
    if lang == Language::Php { tenet_core::phptypes::short_type(ret) } else { ret.to_string() }
}

/// Famille de langages dont les symboles se répondent (un fichier PHP n'appelle pas une
/// fonction JS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Php,
    Js,
    Python,
}

pub fn family(lang: Language) -> Option<Family> {
    match lang {
        Language::Php => Some(Family::Php),
        Language::JavaScript | Language::TypeScript | Language::Tsx | Language::Html => Some(Family::Js),
        Language::Python => Some(Family::Python),
        _ => None,
    }
}

/// La famille d'un fichier de l'index, d'après son extension (sans allocation).
pub fn path_family(path: &Path) -> Option<Family> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let is = |list: &[&str]| list.iter().any(|x| ext.eq_ignore_ascii_case(x));
    if is(&["php", "phtml", "inc", "php5", "php7", "phpt"]) {
        Some(Family::Php)
    } else if is(&["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "vue", "html", "htm"]) {
        Some(Family::Js)
    } else if is(&["py", "pyi", "pyw"]) {
        Some(Family::Python)
    } else {
        family(Language::from_path(path))
    }
}

/// La famille au curseur : celle du fichier, ou JavaScript dans un `<script>` d'un fichier PHP
/// ou HTML (les 30 000 caractères précédents suffisent à le savoir).
pub fn family_at(doc: &tenet_core::Document, head: usize) -> Option<Family> {
    if !matches!(doc.language, Language::Php | Language::Html) {
        return family(doc.language);
    }
    let head = head.min(doc.rope.len_chars());
    let before = doc.rope.slice(head.saturating_sub(30_000)..head).to_string().to_ascii_lowercase();
    match (before.rfind("<script"), before.rfind("</script")) {
        (Some(open), close) if close.is_none_or(|c| c < open) && before[open..].contains('>') => Some(Family::Js),
        _ => family(doc.language),
    }
}

/// La sorte, l'origine et la signature d'un nom venu des mots du fichier ou des noms du projet :
/// une déclaration du projet (ce fichier ou un autre), sinon une fonction ou classe intégrée,
/// sinon une variable (`$`) ou un mot-clé, sinon un simple mot. Une dichotomie et deux tables
/// de hachage par nom : à faire pour les seules propositions montrées. `current` : le chemin
/// du fichier courant.
pub fn classify(it: &mut CompItem, lang: Language, family: Option<Family>, index: Option<&ProjectIndex>, current: Option<&Path>) {
    let name = it.label.clone();
    if name.starts_with('$') {
        it.kind = Kind::Variable;
        return;
    }
    if let Some(ix) = index {
        // Les déclarations de la même famille de langage seulement.
        let found: Vec<&crate::project::SymbolRef> = ix.declared(&name).iter().filter(|s| family.is_some() && path_family(&s.path) == family).collect();
        if !found.is_empty() {
            let here = found.iter().find(|s| current.is_some_and(|c| c.ends_with(&s.path)));
            let s = here.copied().unwrap_or(found[0]);
            it.kind = match s.kind {
                SymbolKind::Class => class_kind(ix, &s.path, &name),
                SymbolKind::Method => Kind::Method,
                SymbolKind::Function => Kind::Function,
                SymbolKind::Constant => Kind::Constant,
            };
            it.scope = if here.is_some() { Scope::Here } else { Scope::Project };
            it.place = s.path.display().to_string();
            let file = s.path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            it.origin = match &s.container {
                Some(c) if !c.is_empty() => c.to_string(),
                _ if here.is_some() => String::new(),
                _ => file,
            };
            let files = found.iter().filter(|o| o.path != s.path).map(|o| &o.path).collect::<std::collections::HashSet<_>>().len();
            if files > 0 && here.is_none() {
                it.origin = format!("{} +{files}", it.origin);
            }
            if matches!(it.kind, Kind::Function | Kind::Method)
                && let Some((_, sig)) = ix.signatures(&name).into_iter().find(|(p, g)| p.as_path() == &*s.path && s.container.as_deref().is_none_or(|c| c == g.container))
            {
                if it.params.is_empty() {
                    it.params = params_text(lang, sig);
                }
                if it.detail.is_empty() {
                    it.detail = short_ret(lang, &sig.ret);
                }
            }
            return;
        }
    }
    if let Some(db) = db_of(lang)
        && family == Some(Family::Php)
        && docs::loaded(db)
        && let Some(found) = docs::free_named(db, &name)
    {
        it.scope = Scope::Builtin;
        it.origin = db_name(db).to_string();
        if found.class {
            it.kind = Kind::BuiltinClass;
        } else {
            let sig = found.sig;
            it.kind = Kind::Builtin;
            if it.params.is_empty() {
                it.params = params_text(lang, sig);
            }
            if it.detail.is_empty() {
                it.detail = short_ret(lang, &sig.ret);
            }
        }
        return;
    }
    it.kind = if is_keyword(lang, &name) { Kind::Keyword } else { Kind::Word };
}

/// Classe, interface, trait ou énumération (PHP ; ailleurs : classe).
fn class_kind(ix: &ProjectIndex, path: &Path, name: &str) -> Kind {
    use tenet_core::phptypes::ClassKind;
    match ix.files.get(path).and_then(|f| f.phpt.classes.iter().find(|c| c.name == name)).map(|c| c.kind) {
        Some(ClassKind::Interface) => Kind::Interface,
        Some(ClassKind::Trait) => Kind::Trait,
        Some(ClassKind::Enum) => Kind::Enum,
        _ => Kind::Class,
    }
}

/// La documentation de la proposition choisie, montrée à côté de la liste.
#[derive(Clone, Debug)]
pub struct Doc {
    pub sig: Option<Signature>,
    pub text: String,
    pub source: String,
}

/// La documentation d'une proposition, si elle en a : celle qu'elle porte (membres), sinon
/// celle de la fonction intégrée ou de la déclaration du projet. Appelée quand la ligne choisie
/// change, pas à chaque image.
pub fn documentation(it: &CompItem, lang: Language, index: Option<&ProjectIndex>) -> Option<Doc> {
    let name = it.label.as_str();
    let sig: Option<Signature> = match it.scope {
        Scope::Builtin => db_of(lang).filter(|db| docs::loaded(*db)).and_then(|db| docs::free_named(db, name)).map(|f| f.sig.clone()),
        Scope::Here | Scope::Project if matches!(it.kind, Kind::Function | Kind::Method | Kind::Class | Kind::Interface | Kind::Trait | Kind::Enum) => {
            let sigs = index.map(|ix| ix.signatures(name)).unwrap_or_default();
            sigs.iter().find(|(p, _)| p.display().to_string() == it.place).or(sigs.first()).map(|(_, s)| (*s).clone())
        }
        _ => None,
    };
    let text = match &sig {
        Some(s) if !s.doc.is_empty() => s.doc.clone(),
        _ => it.doc.clone(),
    };
    if text.trim().is_empty() {
        return None;
    }
    let source = if it.place.is_empty() { it.origin.clone() } else { it.place.clone() };
    Some(Doc { sig, text, source })
}

/// La couleur d'une proposition : sa catégorie de syntaxe, sinon celle de sa sorte.
fn colors(it: &CompItem) -> (Color32, Color32) {
    // Ce qui est intégré au langage prend la couleur de son logo (pas celle, plus criarde, des
    // fonctions natives dans le code) ; le nom, éclairci pour le fond sombre.
    if let Some((logo, light)) = lang_colors(it) {
        return (logo, light);
    }
    let (_, hl) = it.kind.badge(&it.label);
    let kind = hl.map_or(theme::MUTED, |h| theme::syntax(h).0);
    let label = match it.highlight.or(hl) {
        Some(h) => theme::syntax(h).0,
        None => theme::code_text(),
    };
    (kind, label)
}

/// Couleur du logo du langage et sa version éclaircie, pour une proposition intégrée.
fn lang_colors(it: &CompItem) -> Option<(Color32, Color32)> {
    if it.scope != Scope::Builtin {
        return None;
    }
    match it.origin.as_str() {
        "PHP" => Some((theme::rgb(0x777bb4), theme::rgb(0x9a9dd0))),
        "JavaScript" => Some((theme::rgb(0xc9b54a), theme::rgb(0xe0cf6a))),
        "Python" => Some((theme::rgb(0x3776ab), theme::rgb(0x6c9fd0))),
        _ => None,
    }
}

/// Les caractères de `label` que le texte tapé désigne : son début, ou les initiales des mots
/// (`gV` → **g**et**V**alue).
pub fn matched(label: &str, typed: &str) -> Vec<usize> {
    let skip = label.chars().take_while(|c| matches!(c, '$' | '.' | '@')).count();
    let typed = typed.trim_start_matches(['$', '.', '@']);
    if typed.is_empty() {
        return Vec::new();
    }
    let body: Vec<char> = label.chars().skip(skip).collect();
    let t: Vec<char> = typed.chars().collect();
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    if t.len() <= body.len() && t.iter().zip(&body).all(|(a, b)| lower(*a) == lower(*b)) {
        return (skip..skip + t.len()).collect();
    }
    let mut out = Vec::new();
    let mut k = 0;
    for (i, c) in body.iter().enumerate() {
        let hump = i == 0 || c.is_uppercase() || body[i - 1] == '_';
        if k < t.len() && hump && lower(*c) == lower(t[k]) {
            out.push(skip + i);
            k += 1;
        }
    }
    if k == t.len() { out } else { Vec::new() }
}

/// Ce que la fenêtre montre.
pub struct Shown<'a> {
    pub items: &'a [CompItem],
    pub selected: usize,
    /// Le texte tapé que les propositions remplacent.
    pub typed: &'a str,
    /// Type inféré du receveur (`->`, `::`).
    pub receiver: &'a str,
    pub doc: Option<&'a Doc>,
    pub lang: Language,
}

/// Les mesures du code : police, largeur d'un caractère, hauteur de ligne.
pub struct Metrics<'a> {
    pub font: &'a FontId,
    pub char_w: f32,
    pub line_h: f32,
}

const SHOWN: usize = 12;
const PAD: f32 = 5.0;
const RADIUS: f32 = 10.0;

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() > n { s.chars().take(n - 1).chain(std::iter::once('…')).collect() } else { s.to_string() }
}

/// Dessine la liste sous la ligne du curseur (`line` : haut et bas), le nom aligné sur le mot
/// tapé (`word_x`), au-dessus quand une liste pleine n'aurait pas la place dessous ; la
/// documentation à côté. `min_w` et `side` (au-dessus ?) : ceux des images précédentes de la
/// même liste, pour qu'elle ne rétrécisse ni ne saute d'un côté à l'autre pendant la frappe.
/// Renvoie le cadre et le côté retenu.
#[allow(clippy::too_many_arguments)]
pub fn draw(ctx: &egui::Context, layer: LayerId, s: &Shown, m: &Metrics, word_x: f32, line: (f32, f32), bounds: Rect, min_w: f32, side: Option<bool>) -> (Rect, bool) {
    let n = s.items.len();
    if n == 0 {
        return (Rect::NOTHING, side.unwrap_or(false));
    }
    let p = ctx.layer_painter(layer);
    let row_h = (m.line_h + 4.0).max(24.0).round();
    let badge = (row_h - 8.0).clamp(16.0, 20.0);
    let first = s.selected.saturating_sub(SHOWN - 1).min(n.saturating_sub(SHOWN));
    let visible = &s.items[first..(first + SHOWN).min(n)];
    let detail_font = FontId::proportional((m.font.size - 1.5).clamp(10.5, 13.0));
    let small = FontId::proportional(11.0);
    let bold = FontId::new(m.font.size, FontFamily::Name(crate::fonts::MONO_BOLD.into()));

    // Largeurs : nom et paramètres (chasse fixe), type, origine.
    let label_w = visible.iter().map(|it| it.label.chars().count() + it.params.chars().count().min(40)).max().unwrap_or(8) as f32 * m.char_w;
    let width_of = |text: &str, font: &FontId| if text.is_empty() { 0.0 } else { p.layout_no_wrap(text.to_string(), font.clone(), theme::FAINT).size().x };
    let detail_w = visible.iter().map(|it| width_of(&truncate(&it.detail, 48), &detail_font)).fold(0.0, f32::max).min(280.0);
    let origin_w = visible.iter().map(|it| origin_width(it, &small, &width_of)).fold(0.0, f32::max).min(180.0);
    let lead = 8.0 + badge + 8.0;
    let scroll = n > SHOWN;
    let want = PAD * 2.0 + lead + label_w + if detail_w > 0.0 { 24.0 + detail_w } else { 0.0 } + if origin_w > 0.0 { 16.0 + origin_w } else { 0.0 } + 12.0 + if scroll { 6.0 } else { 0.0 };
    let w = want.max(300.0).max(min_w).min((bounds.width() * 0.7).max(300.0));
    let foot_h = 24.0;
    let rows_h = visible.len() as f32 * row_h;
    let h = PAD * 2.0 + rows_h + foot_h;
    // Le nom sous le mot tapé ; au-dessus de la ligne si la place manque dessous.
    let mut x = word_x - PAD - lead;
    x = x.min(bounds.right() - w - 6.0).max(bounds.left() + 4.0);
    let below = line.1 + 3.0;
    // Le côté se décide pour une liste pleine, une fois : elle grandit et rapetisse sans changer de côté.
    let full_h = PAD * 2.0 + SHOWN as f32 * row_h + foot_h;
    let above = side.unwrap_or(below + full_h > bounds.bottom() && line.0 - 3.0 - full_h >= bounds.top());
    let y = if above { (line.0 - 3.0 - h).max(bounds.top()) } else { below };
    let r = Rect::from_min_size(pos2(x, y), vec2(w, h));

    p.add(egui::Shadow { offset: [0, 12], blur: 32, spread: 0, color: Color32::from_black_alpha(160) }.as_shape(r, RADIUS));
    p.rect(r, RADIUS, theme::SOLID, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
    // Un filet de lumière sur l'arête haute.
    p.hline(r.left() + RADIUS..=r.right() - RADIUS, r.top() + 1.5, Stroke::new(1.0, widgets::alpha(Color32::WHITE, 0.05)));
    let clip = p.with_clip_rect(r.shrink(1.0));

    let row_w = w - PAD * 2.0 - if scroll { 6.0 } else { 0.0 };
    for (k, it) in visible.iter().enumerate() {
        let sel = first + k == s.selected;
        let ir = Rect::from_min_size(pos2(r.left() + PAD, r.top() + PAD + k as f32 * row_h), vec2(row_w, row_h));
        let cy = ir.center().y;
        let (kc, base) = colors(it);
        if sel {
            let c = if it.kind == Kind::Word { theme::ACCENT } else { kc };
            clip.rect(ir, 7.0, theme::mix(theme::SOLID, c, 0.18), Stroke::new(1.0, widgets::alpha(c, 0.45)), StrokeKind::Inside);
            clip.rect_filled(Rect::from_min_size(pos2(ir.left() + 1.0, ir.top() + 6.0), vec2(3.0, row_h - 12.0)), 1.5, c);
        }
        // Badge.
        let br = Rect::from_center_size(pos2(ir.left() + 8.0 + badge / 2.0, cy), vec2(badge, badge));
        paint_badge(&clip, it, br, if it.faded { kc.gamma_multiply(0.6) } else { kc }, sel);
        // Origine, tout à droite.
        let mut right = ir.right() - 10.0;
        let ow = paint_origin(&clip, it, right, cy, &small, kc, sel);
        if ow > 0.0 {
            right -= ow + 14.0;
        }
        // Nom, le texte tapé en gras et plus clair, puis les paramètres.
        let lx = ir.left() + lead;
        let hits = matched(&it.label, s.typed);
        let mut job = LayoutJob::default();
        let strong = theme::mix(base, theme::TEXT, 0.35);
        let dim = if it.deprecated || it.faded { 0.55 } else { 1.0 };
        let mut run = String::new();
        let mut run_hit = false;
        for (ci, ch) in it.label.chars().enumerate() {
            let hit = hits.contains(&ci);
            if hit != run_hit && !run.is_empty() {
                job.append(&std::mem::take(&mut run), 0.0, TextFormat::simple(if run_hit { bold.clone() } else { m.font.clone() }, (if run_hit { strong } else { base }).gamma_multiply(dim)));
            }
            run_hit = hit;
            run.push(ch);
        }
        job.append(&run, 0.0, TextFormat::simple(if run_hit { bold.clone() } else { m.font.clone() }, (if run_hit { strong } else { base }).gamma_multiply(dim)));
        if !it.params.is_empty() {
            job.append(&truncate(&it.params, 40), 0.0, TextFormat::simple(m.font.clone(), if sel { theme::MUTED } else { theme::FAINT }));
        }
        job.wrap = TextWrapping { max_width: (right - lx - 8.0).max(40.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let g = clip.layout_job(job);
        let gy = cy - g.size().y / 2.0;
        let label_end = lx + g.size().x;
        clip.galley(pos2(lx, gy), g, base);
        if it.deprecated {
            let lw = (it.label.chars().count() as f32 * m.char_w).min(label_end - lx);
            clip.hline(lx..=lx + lw, cy, Stroke::new(1.0, base.gamma_multiply(0.7)));
        }
        // Le type, juste avant l'origine.
        if !it.detail.is_empty() {
            let room = right - label_end - 20.0;
            if room > 24.0 {
                let color = if sel { theme::MUTED } else { theme::FAINT };
                let mut job = LayoutJob::simple_singleline(truncate(&it.detail, 48), detail_font.clone(), color);
                job.wrap = TextWrapping { max_width: room, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                let g = clip.layout_job(job);
                clip.galley(pos2(right - g.size().x, cy - g.size().y / 2.0), g, color);
            }
        }
    }
    // Ascenseur : où l'on est dans une longue liste.
    if scroll {
        let track = Rect::from_min_max(pos2(r.right() - PAD - 3.0, r.top() + PAD + 4.0), pos2(r.right() - PAD, r.top() + PAD + rows_h - 4.0));
        let th = (track.height() * SHOWN as f32 / n as f32).max(14.0);
        let ty = track.top() + (track.height() - th) * first as f32 / (n - SHOWN) as f32;
        clip.rect_filled(track, 1.5, widgets::alpha(theme::TEXT, 0.05));
        clip.rect_filled(Rect::from_min_size(pos2(track.left(), ty), vec2(3.0, th)), 1.5, widgets::alpha(theme::TEXT, 0.25));
    }
    // Pied : type du receveur, sorte et origine de la ligne choisie, rang.
    let fy = (r.top() + PAD + rows_h + PAD / 2.0).round();
    let foot = Rect::from_min_max(pos2(r.left() + 1.0, fy), pos2(r.right() - 1.0, r.bottom() - 1.0));
    let corner = (RADIUS - 1.0) as u8;
    clip.rect_filled(foot, egui::CornerRadius { nw: 0, ne: 0, sw: corner, se: corner }, theme::mix(theme::SOLID, theme::BG, 0.6));
    clip.hline(foot.x_range(), fy + 0.5, Stroke::new(1.0, theme::BORDER));
    let fcy = foot.center().y;
    let count = format!("{}/{}", s.selected + 1, n);
    let cg = clip.layout_no_wrap(count, small.clone(), theme::FAINT);
    let cx = r.right() - 12.0 - cg.size().x;
    clip.galley(pos2(cx, fcy - cg.size().y / 2.0), cg, theme::FAINT);
    let mut job = LayoutJob::default();
    let fmt = |c: Color32| TextFormat::simple(small.clone(), c);
    if !s.receiver.is_empty() {
        job.append(t("Type :"), 0.0, fmt(theme::FAINT));
        job.append(&format!(" {}", s.receiver), 0.0, fmt(theme::syntax(Highlight::Type).0));
        job.append("   ·   ", 0.0, fmt(theme::FAINT));
    }
    if let Some(it) = s.items.get(s.selected) {
        let (kc, _) = colors(it);
        job.append(it.kind.name(), 0.0, fmt(theme::mix(kc, theme::TEXT, 0.15)));
        let place = match it.scope {
            Scope::Here => t("ce fichier").to_string(),
            Scope::Server => t("serveur de langage").to_string(),
            _ if !it.place.is_empty() => it.place.clone(),
            _ => it.origin.clone(),
        };
        if !place.is_empty() && place != s.receiver {
            job.append(&format!("  ·  {place}"), 0.0, fmt(theme::FAINT));
        }
    }
    job.wrap = TextWrapping { max_width: (cx - r.left() - 26.0).max(40.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let g = clip.layout_job(job);
    clip.galley(pos2(r.left() + 13.0, fcy - g.size().y / 2.0), g, theme::FAINT);

    if let Some(d) = s.doc {
        doc_panel(ctx, layer, d, s, m, r, bounds);
    }
    (r, above)
}

/// La largeur de l'origine d'une proposition (icône comprise).
fn origin_width(it: &CompItem, font: &FontId, width_of: &dyn Fn(&str, &FontId) -> f32) -> f32 {
    match it.scope {
        Scope::Builtin => width_of(&it.origin, font) + 12.0,
        Scope::Here => width_of(t("ce fichier"), font) + if it.origin.is_empty() { 0.0 } else { width_of(&it.origin, font) + 10.0 },
        Scope::Project => width_of(&it.origin, font) + 16.0,
        _ => width_of(&truncate(&it.origin, 28), font),
    }
}

/// Le badge d'une proposition : sa lettre sur une pastille de sa couleur, pleine pour ce qui
/// est intégré au langage ; un point vert pour ce qui est déclaré dans ce fichier.
fn paint_badge(p: &egui::Painter, it: &CompItem, br: Rect, kc: Color32, sel: bool) {
    match it.kind {
        Kind::File => return icons::paint_color(p, icons::file_icon(&it.label), br.shrink(1.0)),
        Kind::Folder => return icons::paint_color(p, icons::Icon::IjFolder, br.shrink(1.0)),
        _ => {}
    }
    let (letter, _) = it.kind.badge(&it.label);
    let builtin = it.scope == Scope::Builtin;
    let (fill, ink) = if builtin { (kc, Color32::from_rgb(0xf4, 0xf4, 0xfa)) } else { (theme::mix(theme::SOLID, kc, if sel { 0.30 } else { 0.17 }), kc) };
    p.rect(br, 5.0, fill, Stroke::new(1.0, widgets::alpha(kc, if builtin { 0.0 } else { 0.30 })), StrokeKind::Inside);
    let size = if letter.chars().count() > 1 { br.height() * 0.5 } else { br.height() * 0.62 };
    p.text(br.center() + vec2(0.0, 0.5), Align2::CENTER_CENTER, letter, widgets::semibold(size), ink);
    if it.scope == Scope::Here {
        let c = br.right_bottom() - vec2(1.0, 1.0);
        p.circle(c, 3.0, theme::SUCCESS, Stroke::new(1.5, theme::SOLID));
    }
}

/// L'origine, alignée à droite sur `right` : « PHP » dans une pastille, « ce fichier », ou
/// l'icône et le nom du fichier (la classe, pour un membre). Renvoie la largeur occupée.
fn paint_origin(p: &egui::Painter, it: &CompItem, right: f32, cy: f32, font: &FontId, kc: Color32, sel: bool) -> f32 {
    let faint = if sel { theme::MUTED } else { theme::FAINT };
    let text_at = |text: &str, right: f32, color: Color32| -> f32 {
        let g = p.layout_no_wrap(text.to_string(), font.clone(), color);
        let w = g.size().x;
        p.galley(pos2(right - w, cy - g.size().y / 2.0), g, color);
        w
    };
    match it.scope {
        Scope::Builtin if !it.origin.is_empty() => {
            let ink = lang_colors(it).map_or(kc, |c| c.1);
            let g = p.layout_no_wrap(it.origin.clone(), widgets::semibold(10.5), ink);
            let pr = Rect::from_min_size(pos2(right - g.size().x - 12.0, cy - 8.0), vec2(g.size().x + 12.0, 16.0));
            p.rect_filled(pr, 4.0, widgets::alpha(kc, 0.22));
            p.galley(pos2(pr.left() + 6.0, cy - g.size().y / 2.0), g, ink);
            pr.width()
        }
        Scope::Here => {
            let mut w = text_at(t("ce fichier"), right, widgets::alpha(theme::SUCCESS, if sel { 0.95 } else { 0.7 }));
            if !it.origin.is_empty() {
                w += 10.0 + text_at(&it.origin, right - w - 10.0, faint);
            }
            w
        }
        Scope::Project if !it.origin.is_empty() => {
            let w = text_at(&it.origin, right, faint);
            let file = Path::new(&it.place).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            icons::paint_color(p, icons::file_icon(&file), Rect::from_center_size(pos2(right - w - 9.0, cy), vec2(12.0, 12.0)));
            w + 16.0
        }
        _ if !it.origin.is_empty() => text_at(&truncate(&it.origin, 28), right, faint),
        _ => 0.0,
    }
}

/// La documentation de la ligne choisie, à droite de la liste (à gauche si la place manque).
fn doc_panel(ctx: &egui::Context, layer: LayerId, d: &Doc, s: &Shown, m: &Metrics, list: Rect, bounds: Rect) {
    let Some(it) = s.items.get(s.selected) else { return };
    let p = ctx.layer_painter(layer);
    let pw = 380.0_f32;
    let px = if list.right() + 6.0 + pw <= bounds.right() {
        list.right() + 6.0
    } else if list.left() - 6.0 - pw >= bounds.left() {
        list.left() - 6.0 - pw
    } else {
        return;
    };
    let inner = pw - 28.0;
    let (kc, _) = colors(it);
    let mono = FontId::monospace(m.font.size * 0.92);
    // Le résultat d'une abréviation Emmet : du code, en chasse fixe.
    let body = if it.emmet.is_some() { mono.clone() } else { FontId::proportional(12.5) };
    let mut parts: Vec<(std::sync::Arc<egui::Galley>, f32)> = Vec::new();
    // En-tête : la sorte, dans une pastille de sa couleur.
    let chip = p.layout_no_wrap(it.kind.name().to_uppercase(), widgets::semibold(10.0), lang_colors(it).map_or(kc, |c| c.1));
    let sig_job = match &d.sig {
        Some(sig) => crate::docpop::signature_job(s.lang, sig, None, &mono, inner),
        None => {
            let mut job = LayoutJob { wrap: TextWrapping { max_width: inner, ..Default::default() }, ..Default::default() };
            let (_, label) = colors(it);
            job.append(&it.label, 0.0, TextFormat::simple(mono.clone(), label));
            job.append(&it.params, 0.0, TextFormat::simple(mono.clone(), theme::MUTED));
            if !it.detail.is_empty() {
                job.append(&format!(": {}", it.detail), 0.0, TextFormat::simple(mono.clone(), theme::syntax(Highlight::Type).0));
            }
            job
        }
    };
    parts.push((p.layout_job(sig_job), 0.0));
    let text: String = d.text.chars().take(900).collect();
    parts.push((p.layout(text, body, widgets::alpha(theme::TEXT, 0.88), inner), 10.0));
    if !d.source.is_empty() {
        parts.push((p.layout(d.source.clone(), FontId::proportional(11.0), theme::FAINT, inner), 10.0));
    }
    let chip_h = 18.0;
    let ph = (12.0 + chip_h + 8.0 + parts.iter().map(|(g, gap)| g.size().y + gap).sum::<f32>() + 12.0).min(340.0);
    let py = if list.top() > bounds.top() && list.bottom() + 0.5 >= bounds.bottom() { list.bottom() - ph } else { list.top() };
    let py = py.min(bounds.bottom() - ph - 4.0).max(bounds.top() + 2.0);
    let r = Rect::from_min_size(pos2(px, py), vec2(pw, ph));
    p.add(egui::Shadow { offset: [0, 12], blur: 32, spread: 0, color: Color32::from_black_alpha(150) }.as_shape(r, RADIUS));
    p.rect(r, RADIUS, theme::SOLID, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
    let clip = p.with_clip_rect(r.shrink(1.0));
    // Un liseré de la couleur de la sorte, à gauche.
    clip.rect_filled(Rect::from_min_size(pos2(r.left() + 1.0, r.top() + 12.0), vec2(3.0, ph - 24.0)), 1.5, widgets::alpha(kc, 0.8));
    let cr = Rect::from_min_size(pos2(r.left() + 14.0, r.top() + 12.0), vec2(chip.size().x + 14.0, chip_h));
    clip.rect_filled(cr, 9.0, widgets::alpha(kc, 0.15));
    clip.galley(pos2(cr.left() + 7.0, cr.center().y - chip.size().y / 2.0), chip, kc);
    let mut y = cr.bottom() + 8.0;
    for (k, (g, gap)) in parts.into_iter().enumerate() {
        y += gap;
        if k > 0 {
            clip.hline(r.left() + 14.0..=r.right() - 14.0, (y - gap / 2.0).round() + 0.5, Stroke::new(1.0, widgets::alpha(Color32::WHITE, 0.05)));
        }
        let gh = g.size().y;
        clip.galley(pos2(r.left() + 14.0, y), g, theme::TEXT);
        y += gh;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_letters_are_found() {
        assert_eq!(matched("getValue", "get"), vec![0, 1, 2]);
        assert_eq!(matched("getValue", "GEt"), vec![0, 1, 2]);
        assert_eq!(matched("getValue", "gV"), vec![0, 3]);
        assert_eq!(matched("get_balance", "gb"), vec![0, 4]);
        assert_eq!(matched("$userName", "$us"), vec![1, 2]);
        assert_eq!(matched("$userName", "us"), vec![1, 2]);
        assert_eq!(matched(".foreach", "fo"), vec![1, 2]);
        assert!(matched("send", "x").is_empty());
        assert!(matched("send", "").is_empty());
    }

    #[test]
    fn families() {
        assert_eq!(path_family(Path::new("a/b.PHP")), Some(Family::Php));
        assert_eq!(path_family(Path::new("public/app.3a34e8.js")), Some(Family::Js));
        assert_eq!(path_family(Path::new("x.py")), Some(Family::Python));
        let mut doc = tenet_core::Document::new("<?php echo 1; ?>\n<script>\nconst a = 1;\n", Language::Php);
        assert_eq!(family_at(&doc, doc.rope.len_chars()), Some(Family::Js));
        assert_eq!(family_at(&doc, 8), Some(Family::Php));
        doc = tenet_core::Document::new("<script>a</script>\n<?php $x", Language::Php);
        assert_eq!(family_at(&doc, doc.rope.len_chars()), Some(Family::Php));
    }

    #[test]
    fn php_builtins_take_the_logo_mauve() {
        let it = CompItem { label: "strlen".into(), kind: Kind::Builtin, scope: Scope::Builtin, origin: "PHP".into(), ..Default::default() };
        assert_eq!(colors(&it), (theme::rgb(0x777bb4), theme::rgb(0x9a9dd0)));
        let local = CompItem { label: "go".into(), kind: Kind::Function, scope: Scope::Here, ..Default::default() };
        assert_eq!(colors(&local).0, theme::syntax(Highlight::Function).0);
    }

    #[test]
    fn lsp_kinds() {
        assert_eq!(Kind::from_lsp(2, "send"), Kind::Method);
        assert_eq!(Kind::from_lsp(3, "f"), Kind::Function);
        assert_eq!(Kind::from_lsp(7, "User"), Kind::Class);
        assert_eq!(Kind::from_lsp(8, "Countable"), Kind::Interface);
        assert_eq!(Kind::from_lsp(21, "PHP_EOL"), Kind::Constant);
        assert_eq!(Kind::from_lsp(1, "$x"), Kind::Variable);
        assert_eq!(Kind::from_lsp(1, "x"), Kind::Word);
    }

    fn word(w: &str) -> CompItem {
        CompItem { label: w.into(), insert: w.into(), ..Default::default() }
    }

    #[test]
    fn words_of_the_file_get_their_kind() {
        let mut ix = ProjectIndex::default();
        let user = "<?php\nnamespace App;\ninterface Payable {}\nclass User implements Payable {\n    /** Le nom affiché. */\n    public function displayName(string $sep): string { return ''; }\n}\nfunction helper(int $n) {}\n";
        let main = "<?php\nfunction local_one() {}\n";
        ix.insert_for_tests(&[("src/User.php", user), ("main.php", main)]);
        let current = Path::new("/projet/main.php");
        let kind = |w: &str| {
            let mut it = word(w);
            classify(&mut it, Language::Php, Some(Family::Php), Some(&ix), Some(current));
            it
        };
        let u = kind("User");
        assert_eq!((u.kind, u.scope, u.origin.as_str(), u.place.as_str()), (Kind::Class, Scope::Project, "User.php", "src/User.php"));
        assert_eq!(kind("Payable").kind, Kind::Interface);
        let m = kind("displayName");
        assert_eq!((m.kind, m.scope, m.origin.as_str()), (Kind::Method, Scope::Project, "User"));
        assert_eq!((m.params.as_str(), m.detail.as_str()), ("(string $sep)", "string"));
        let h = kind("helper");
        assert_eq!((h.kind, h.params.as_str()), (Kind::Function, "(int $n)"));
        let l = kind("local_one");
        assert_eq!((l.kind, l.scope), (Kind::Function, Scope::Here));
        assert_eq!(kind("$total").kind, Kind::Variable);
        assert_eq!(kind("foreach").kind, Kind::Keyword);
        assert_eq!(kind("whatever_word").kind, Kind::Word);
        // Fonctions et classes intégrées, une fois la documentation décompressée.
        let _ = docs::by_name(Db::Php, "");
        let b = kind("str_replace");
        assert_eq!((b.kind, b.scope, b.origin.as_str()), (Kind::Builtin, Scope::Builtin, "PHP"));
        assert!(b.params.starts_with('(') && b.params.contains("$subject"), "{}", b.params);
        assert_eq!(kind("ArrayObject").kind, Kind::BuiltinClass);
        // Documentation : celle de la déclaration du projet, celle de la fonction intégrée.
        assert!(documentation(&m, Language::Php, Some(&ix)).is_some_and(|d| d.text.contains("Le nom affiché") && d.source == "src/User.php"));
        assert!(documentation(&b, Language::Php, Some(&ix)).is_some_and(|d| d.sig.is_some() && !d.text.is_empty()));
        assert!(documentation(&h, Language::Php, Some(&ix)).is_none());
    }
}
