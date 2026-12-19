//! Aide aux paramètres et documentation rapide : trouver les signatures d'un appel ou d'un
//! nom (fichier courant, projet, fonctions natives), et les dessiner dans une bulle.

use tenet_core::Language;
use tenet_core::docs::{self, Db};
use tenet_core::Highlight;
use tenet_core::quickinfo::{Info, Value};
use tenet_core::signature::{CallSite, DocTarget, Receiver, SigKind, Signature};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Pos2, Rect, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::i18n::t;
use crate::project::ProjectIndex;
use crate::theme;

#[derive(Clone, Debug)]
pub struct Entry {
    pub sig: Signature,
    /// D'où vient la signature : « PHP », « JavaScript », « CSS », ou le fichier du projet.
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct Popup {
    pub entries: Vec<Entry>,
    pub lang: Language,
    /// Aide aux paramètres : argument en cours et parenthèse ouvrante (caractère).
    pub arg: Option<usize>,
    /// Position (caractère) à laquelle la bulle s'accroche.
    pub anchor: usize,
    /// Ouverte par le survol de la souris (se ferme quand elle s'en va).
    pub hover: bool,
    /// Ctrl + survol : la forme courte (une ligne), qui s'en va quand Ctrl est lâché.
    pub short: bool,
    /// Une variable ou une constante : type et valeur, à la place des signatures.
    pub quick: Option<Box<Quick>>,
    /// Un chemin calculé (PHP) : où il mène, s'il existe, le bon chemin s'il est introuvable.
    pub path: Option<Box<crate::phppaths::PathView>>,
    /// La page de documentation en ligne, quand la bulle ne vient pas de la base intégrée
    /// (Python : docs.python.org).
    pub url: Option<String>,
}

/// La documentation intégrée couvre ce langage (sinon, le serveur de langage).
pub fn has_builtin_docs(lang: Language) -> bool {
    db_of(lang).is_some()
}

/// Les fonctions intégrées de Python (page « Built-in Functions »).
const PY_BUILTINS: &[&str] = &[
    "abs", "aiter", "all", "anext", "any", "ascii", "bin", "bool", "breakpoint", "bytearray", "bytes", "callable", "chr", "classmethod", "compile", "complex", "delattr", "dict", "dir", "divmod", "enumerate", "eval", "exec", "filter", "float", "format", "frozenset", "getattr", "globals", "hasattr", "hash", "help", "hex", "id", "input", "int", "isinstance", "issubclass", "iter", "len", "list", "locals", "map", "max", "memoryview", "min", "next", "object", "oct", "open", "ord", "pow", "print", "property", "range", "repr", "reversed", "round", "set", "setattr", "slice", "sorted", "staticmethod", "str", "sum", "super", "tuple", "type", "vars", "zip",
];

/// La documentation de Python d'un nom : la page des fonctions intégrées, sinon la recherche
/// de docs.python.org.
pub fn python_url(name: &str, method: bool) -> String {
    if !method && PY_BUILTINS.contains(&name) {
        format!("https://docs.python.org/3/library/functions.html#{name}")
    } else {
        format!("https://docs.python.org/3/search.html?q={name}")
    }
}

type Spans = Vec<Vec<(usize, usize, Highlight)>>;

/// Infobulle d'une variable ou d'une constante (voir `tenet_core::quickinfo`) : la coloration
/// de ses valeurs est calculée une fois, à la création, pas à chaque image.
#[derive(Clone, Debug)]
pub struct Quick {
    pub info: Info,
    /// Sa nature, déjà traduite (« Constante de classe · 12 éléments »).
    pub kind: String,
    /// Fichier et ligne de la déclaration (ou de la dernière affectation).
    pub source: String,
    value: Spans,
    value_short: Spans,
    resolved: Spans,
    resolved_short: Spans,
}

impl Quick {
    pub fn new(lang: Language, info: Info, kind: String, source: String) -> Self {
        let full = |v: &Option<Value>| v.as_ref().map(|v| crate::mdview::code_highlights(lang, &with_close(v))).unwrap_or_default();
        let short = |v: &Option<Value>| v.as_ref().map(|v| crate::mdview::code_highlights(lang, &v.short)).unwrap_or_default();
        Self { value: full(&info.value), value_short: short(&info.value), resolved: full(&info.resolved), resolved_short: short(&info.resolved), info, kind, source }
    }
}

/// Le code d'une valeur et, tronquée, sa fermeture sur la ligne suivante (colorés ensemble).
fn with_close(v: &Value) -> String {
    if v.more > 0 { format!("{}\n{}", v.code, v.close) } else { v.code.clone() }
}

/// Décompresse d'avance, sur un autre fil, la documentation intégrée de ces langages (des
/// dizaines de ms au premier usage : aide aux paramètres, indications).
pub fn warm(langs: Vec<Language>) {
    let mut dbs: Vec<Db> = Vec::new();
    for db in langs.into_iter().filter_map(db_of) {
        if !dbs.contains(&db) && !docs::loaded(db) {
            dbs.push(db);
        }
    }
    if !dbs.is_empty() {
        std::thread::spawn(move || {
            for db in dbs {
                tenet_core::docs::by_name(db, "");
            }
        });
    }
}

fn db_of(lang: Language) -> Option<Db> {
    match lang {
        Language::Php => Some(Db::Php),
        Language::JavaScript | Language::TypeScript | Language::Tsx | Language::Html => Some(Db::Js),
        _ => None,
    }
}

fn builtin_source(db: Db) -> &'static str {
    match db {
        Db::Php => "PHP",
        Db::Js => "JavaScript · DOM",
        Db::Css => "CSS · MDN",
        Db::Html => "HTML · MDN",
    }
}

/// Les signatures d'un nom selon son receveur : fichier courant, projet, puis natives.
///
/// Un nom très déclaré (`__init__` : près de 900 fois dans Django) : les doublons se cherchent
/// parmi les sources de même numéro de ligne (et non dans toutes : 4 à 6 ms par appel, à chaque
/// frappe pour les indications des paramètres des appels visibles), et seules les signatures
/// gardées (12 au plus) sont copiées.
pub fn resolve(lang: Language, name: &str, receiver: &Receiver, current: &[Signature], current_path: &str, index: Option<&ProjectIndex>) -> Vec<Entry> {
    let ci = lang == Language::Php;
    let same = |a: &str, b: &str| if ci { a.eq_ignore_ascii_case(b) } else { a == b };
    // (signature, source) : le fichier courant, puis le projet sans les doublons.
    let mut local: Vec<(&Signature, String)> = Vec::new();
    // Les places dans `local` par numéro de ligne de la source (« chemin:ligne ») : une source
    // qui finit par « autre:12 » finit par « :12 », et a donc le même numéro.
    let mut by_line: std::collections::HashMap<usize, Vec<usize>> = std::collections::HashMap::new();
    for s in current.iter().filter(|s| same(&s.name, name)) {
        by_line.entry(s.line + 1).or_default().push(local.len());
        local.push((s, format!("{current_path}:{}", s.line + 1)));
    }
    if let Some(idx) = index {
        for (path, s) in idx.signatures(name) {
            let src = format!("{}:{}", path.display(), s.line + 1);
            let dup = by_line.get(&(s.line + 1)).is_some_and(|v| v.iter().any(|&i| local[i].1.ends_with(&src)))
                || (path.ends_with(current_path) && local.iter().any(|(e, source)| e.container == s.container && e.name == s.name && source.starts_with(current_path)));
            if !dup {
                by_line.entry(s.line + 1).or_default().push(local.len());
                local.push((s, src));
            }
        }
    }
    let builtin = |class: Option<&str>| -> Vec<(&'static Signature, String)> {
        let Some(db) = db_of(lang) else { return Vec::new() };
        docs::lookup(db, name, class).into_iter().map(|s| (s, builtin_source(db).to_string())).collect()
    };
    let out: Vec<(&Signature, String)> = match receiver {
        Receiver::None => {
            let mut v: Vec<(&Signature, String)> = local.into_iter().filter(|e| e.0.container.is_empty() || e.0.kind == SigKind::Constructor).collect();
            v.extend(builtin(None).into_iter().filter(|e| e.0.container.is_empty()));
            v
        }
        Receiver::This(class) => {
            let (own, other): (Vec<_>, Vec<_>) = local.into_iter().partition(|e| same(&e.0.container, class));
            let mut v = own;
            // Les autres classes (héritage), et les méthodes d'une classe que l'erreur de saisie
            // en cours empêche de reconnaître (sans conteneur).
            v.extend(other);
            v
        }
        Receiver::Class(class) => {
            let mut v: Vec<(&Signature, String)> = local.into_iter().filter(|e| same(&e.0.container, class)).collect();
            v.extend(builtin(Some(class)));
            if v.is_empty() && lang == Language::Php {
                // Classe inconnue (alias, héritage) : les méthodes de ce nom, toutes classes.
                v.extend(docs::by_name(Db::Php, name).into_iter().filter(|s| s.kind == SigKind::Method).map(|s| (s, "PHP".to_string())));
            }
            v
        }
        Receiver::Unknown => {
            let mut v: Vec<(&Signature, String)> = local.into_iter().filter(|e| !e.0.container.is_empty()).collect();
            if let Some(db) = db_of(lang) {
                let natives: Vec<&Signature> = match db {
                    Db::Js => docs::lookup(Db::Js, name, None),
                    _ => docs::by_name(db, name).into_iter().filter(|s| matches!(s.kind, SigKind::Method | SigKind::Property)).collect(),
                };
                v.extend(natives.into_iter().map(|s| (s, builtin_source(db).to_string())));
            }
            v
        }
    };
    out.into_iter().take(12).map(|(sig, source)| Entry { sig: sig.clone(), source }).collect()
}

pub fn for_call(lang: Language, call: &CallSite, current: &[Signature], current_path: &str, index: Option<&ProjectIndex>) -> Vec<Entry> {
    resolve(lang, &call.name, &call.receiver, current, current_path, index).into_iter().filter(|e| e.sig.kind != SigKind::Property).collect()
}

pub fn for_target(lang: Language, target: &DocTarget, current: &[Signature], current_path: &str, index: Option<&ProjectIndex>) -> Vec<Entry> {
    match target {
        DocTarget::Code { name, receiver } => resolve(lang, name, receiver, current, current_path, index),
        DocTarget::CssProperty(p) => docs::css(p).map(|s| Entry { sig: s.clone(), source: builtin_source(Db::Css).into() }).into_iter().collect(),
        DocTarget::HtmlTag(tag) => docs::html_tag(tag).map(|s| Entry { sig: s.clone(), source: builtin_source(Db::Html).into() }).into_iter().collect(),
        DocTarget::HtmlAttribute { tag, name } => docs::html_attribute(tag, name).map(|s| Entry { sig: s.clone(), source: builtin_source(Db::Html).into() }).into_iter().collect(),
    }
}

// ---------------------------------------------------------------- rendu

/// Une signature mise en forme : nom, paramètres (celui en cours en évidence), retour.
pub(crate) fn signature_job(lang: Language, sig: &Signature, active: Option<usize>, font: &FontId, wrap: f32) -> LayoutJob {
    let mut job = LayoutJob { wrap: egui::text::TextWrapping { max_width: wrap, ..Default::default() }, ..Default::default() };
    let fmt = |c: Color32| TextFormat::simple(font.clone(), c);
    let (kw, _) = theme::syntax(tenet_core::syntax::Highlight::Keyword);
    let (func, _) = theme::syntax(tenet_core::syntax::Highlight::Function);
    let (ty, _) = theme::syntax(tenet_core::syntax::Highlight::Type);
    let (var, _) = theme::syntax(if lang == Language::Php { tenet_core::syntax::Highlight::PhpVariable } else { tenet_core::syntax::Highlight::Parameter });
    let (num, _) = theme::syntax(tenet_core::syntax::Highlight::Number);
    let punct = theme::MUTED;
    if sig.kind == SigKind::Property {
        // Propriété CSS, attribut HTML, propriété JS : nom, puis syntaxe ou type.
        job.append(&sig.name, 0.0, fmt(func));
        if !sig.ret.is_empty() {
            job.append(if lang == Language::Css || sig.source_is_markup() { " : " } else { ": " }, 0.0, fmt(punct));
            job.append(&sig.ret, 0.0, fmt(ty));
        }
        return job;
    }
    if sig.kind == SigKind::Class {
        job.append(&format!("<{}>", sig.name), 0.0, fmt(func));
        return job;
    }
    if !sig.container.is_empty() {
        let sep = match lang {
            Language::Php if sig.kind == SigKind::Constructor => "",
            Language::Php => "::",
            _ => ".",
        };
        job.append(&sig.container, 0.0, fmt(ty));
        if sig.kind == SigKind::Constructor && lang == Language::Php {
            job.append(" ", 0.0, fmt(punct));
        } else {
            job.append(sep, 0.0, fmt(punct));
        }
    }
    let shown = if sig.kind == SigKind::Constructor && lang == Language::Php { "__construct" } else { sig.name.as_str() };
    if sig.kind == SigKind::Constructor && lang != Language::Php && lang != Language::Python {
        job.append("new ", 0.0, fmt(kw));
        job.append(&sig.container, 0.0, fmt(ty));
    } else {
        job.append(shown, 0.0, fmt(func));
    }
    job.append("(", 0.0, fmt(punct));
    let last = sig.params.len().saturating_sub(1);
    for (i, p) in sig.params.iter().enumerate() {
        if i > 0 {
            job.append(", ", 0.0, fmt(punct));
        }
        let is_active = active.is_some_and(|a| a == i || (p.variadic && a >= i && i == last));
        let mut f = |text: &str, c: Color32| {
            let mut tf = fmt(if active.is_some() && !is_active { theme::mix(c, theme::SOLID, 0.45) } else { c });
            if is_active {
                tf.background = theme::mix(theme::SOLID, theme::ACCENT, 0.32);
                tf.color = theme::mix(c, Color32::WHITE, 0.25);
            }
            job.append(text, 0.0, tf);
        };
        match lang {
            Language::Php => {
                if !p.ty.is_empty() {
                    f(&p.ty, ty);
                    f(" ", punct);
                }
                f(&format!("{}${}", if p.variadic { "..." } else { "" }, p.name), var);
            }
            _ => {
                f(&format!("{}{}{}", if p.variadic && !p.name.starts_with('*') { "..." } else { "" }, p.name, if p.optional && p.default.is_empty() { "?" } else { "" }), var);
                if !p.ty.is_empty() {
                    f(": ", punct);
                    f(&p.ty, ty);
                }
            }
        }
        if !p.default.is_empty() {
            f(" = ", punct);
            f(&p.default, num);
        }
    }
    if sig.params.is_empty() && active.is_some() {
        job.append(t("aucun paramètre"), 0.0, fmt(theme::FAINT));
    }
    job.append(")", 0.0, fmt(punct));
    if !sig.ret.is_empty() {
        job.append(if lang == Language::Python { " -> " } else { ": " }, 0.0, fmt(punct));
        job.append(&sig.ret, 0.0, fmt(ty));
    }
    job
}

trait Markup {
    fn source_is_markup(&self) -> bool;
}

impl Markup for Signature {
    fn source_is_markup(&self) -> bool {
        self.container == "css" || self.container == "*" || self.container.starts_with(':') || self.container == "@"
    }
}

/// L'entrée la plus adaptée à l'argument en cours : la première qui a assez de paramètres.
fn best(entries: &[Entry], arg: Option<usize>) -> usize {
    match arg {
        Some(a) => entries.iter().position(|e| e.sig.params.len() > a || e.sig.params.last().is_some_and(|p| p.variadic)).unwrap_or(0),
        None => 0,
    }
}

/// La page du manuel de PHP (php.net, dans la langue de l'interface) d'une fonction, classe
/// ou méthode native ; None pour une déclaration du projet.
pub fn manual_url(lang: Language, e: &Entry) -> Option<String> {
    if lang != Language::Php || e.source != builtin_source(Db::Php) || e.sig.name.is_empty() {
        return None;
    }
    let page = |s: &str| s.trim_start_matches('\\').trim_start_matches("__").to_ascii_lowercase().replace('_', "-");
    let file = match e.sig.kind {
        SigKind::Class => format!("class.{}", page(&e.sig.name)),
        _ if e.sig.container.is_empty() => format!("function.{}", page(&e.sig.name)),
        _ => format!("{}.{}", page(&e.sig.container), page(&e.sig.name)),
    };
    let l = match crate::i18n::lang() {
        crate::i18n::Lang::Fr => "fr",
        crate::i18n::Lang::En => "en",
        crate::i18n::Lang::Es => "es",
    };
    Some(format!("https://www.php.net/manual/{l}/{file}.php"))
}

/// Ce que la bulle dessinée occupe.
pub struct Drawn {
    pub rect: Rect,
    /// Le lien vers le manuel : rectangle cliquable, adresse.
    pub link: Option<(Rect, String)>,
    /// Le défilement possible du contenu (0 s'il tient).
    pub max_scroll: f32,
}

/// Dessine la bulle ; `at` : point d'accroche (coin bas-gauche si `above`, haut-gauche sinon) ;
/// `scroll` : le contenu défilé de tant de points (molette sur une bulle trop haute).
#[allow(clippy::too_many_arguments)]
pub fn draw(ui: &Ui, popup: &Popup, at: Pos2, above: bool, code_font: &FontId, bounds: Rect, scroll: f32) -> Drawn {
    if let Some(q) = &popup.quick {
        return Drawn { rect: draw_quick(ui, popup.lang, q, popup.short, at, above, code_font, bounds), link: None, max_scroll: 0.0 };
    }
    if let Some(p) = &popup.path {
        return Drawn { rect: draw_path(ui, p, popup.short, at, above, code_font, bounds), link: None, max_scroll: 0.0 };
    }
    let i = best(&popup.entries, popup.arg);
    let Some(e) = popup.entries.get(i) else { return Drawn { rect: Rect::NOTHING, link: None, max_scroll: 0.0 } };
    let compact = popup.arg.is_some();
    let width = if compact { 680.0_f32 } else { 620.0 }.min(bounds.width() - 24.0).max(240.0);
    let inner = width - 28.0;
    let mono = FontId::monospace(code_font.size * 0.92);
    let body = FontId::proportional(13.0);
    let mut galleys: Vec<(std::sync::Arc<egui::Galley>, f32)> = Vec::new();
    galleys.push((ui.fonts_mut(|f| f.layout_job(signature_job(popup.lang, &e.sig, popup.arg, &mono, inner))), 0.0));
    let para = |text: &str, color: Color32, font: &FontId| ui.fonts_mut(|f| f.layout(text.to_string(), font.clone(), color, inner));
    if popup.short {
        // Ctrl + survol : la signature seule.
    } else if compact {
        // Le paramètre en cours, puis le résumé.
        let a = popup.arg.unwrap_or(0);
        let last = e.sig.params.len().saturating_sub(1);
        if let Some(prm) = e.sig.params.get(a).or_else(|| e.sig.params.last().filter(|p| p.variadic && a >= last)) {
            if !prm.doc.is_empty() {
                let name = if popup.lang == Language::Php { format!("${}", prm.name) } else { prm.name.clone() };
                galleys.push((para(&format!("{name} — {}", prm.doc), theme::TEXT, &body), 6.0));
            }
        }
        let summary = e.sig.summary();
        if !summary.is_empty() {
            galleys.push((para(summary, theme::MUTED, &body), 4.0));
        }
    } else {
        if !e.sig.doc.is_empty() {
            let doc: String = e.sig.doc.chars().take(8000).collect();
            galleys.push((para(&doc, theme::TEXT, &body), 8.0));
        }
        // Chaque paramètre en entier (le tableau des formats de `date()`…), ses lignes
        // suivantes en retrait ; la bulle défile si c'est trop haut.
        let params: Vec<String> = e
            .sig
            .params
            .iter()
            .filter(|p| !p.doc.is_empty() || e.sig.kind == SigKind::Property)
            .take(24)
            .map(|p| {
                let name = if popup.lang == Language::Php && e.sig.kind != SigKind::Property { format!("${}", p.name) } else { p.name.clone() };
                if p.doc.is_empty() {
                    format!("•  {name}")
                } else {
                    let doc: String = p.doc.chars().take(8000).collect();
                    format!("•  {name} — {}", doc.replace('\n', "\n     "))
                }
            })
            .collect();
        if !params.is_empty() {
            galleys.push((para(&params.join("\n"), theme::MUTED, &body), 8.0));
        }
    }
    let more = if popup.entries.len() > 1 { format!("  ·  {}/{}", i + 1, popup.entries.len()) } else { String::new() };
    if !(popup.short && e.source.is_empty()) {
        galleys.push((para(&format!("{}{more}", e.source), theme::FAINT, &FontId::proportional(11.5)), if popup.short { 4.0 } else { 8.0 }));
    }
    // Le lien vers le manuel : la bulle complète seulement (le survol peut aller le cliquer).
    let link = (!compact && !popup.short).then(|| popup.url.clone().or_else(|| manual_url(popup.lang, e))).flatten();
    let text = if popup.lang == Language::Python { crate::i18n::t("Documentation Python ↗") } else { crate::i18n::t("Documentation PHP ↗") };
    let label = link.as_ref().map(|_| ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), FontId::proportional(11.5), theme::ACCENT_TEXT)));
    let (rect, lr, max_scroll) = frame(ui, galleys, at, above, bounds, if compact { 300.0 } else { (bounds.height() * 0.6).max(460.0) }, label, scroll);
    Drawn { rect, link: link.zip(lr).map(|(url, lr)| (lr, url)), max_scroll }
}

/// Le cadre d'une bulle et son contenu, des blocs (galley, espace au-dessus) les uns sous les
/// autres ; un espace d'au moins 6 points porte une fine séparation.
/// `link` : un lien en bas à droite (le manuel), toujours visible ; rend aussi son rectangle.
/// `scroll` : le contenu défilé (borné) ; rend le défilement possible.
#[allow(clippy::too_many_arguments)]
fn frame(ui: &Ui, galleys: Vec<(std::sync::Arc<egui::Galley>, f32)>, at: Pos2, above: bool, bounds: Rect, max_h: f32, link: Option<std::sync::Arc<egui::Galley>>, scroll: f32) -> (Rect, Option<Rect>, f32) {
    let foot = link.as_ref().map_or(0.0, |g| g.size().y + 6.0);
    // Pas plus haut que l'éditeur.
    let max_h = max_h.min(bounds.height() - 16.0 - foot).max(80.0);
    let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("tenet-docpop"));
    let p = ui.ctx().layer_painter(layer);
    let h: f32 = galleys.iter().map(|(g, gap)| g.size().y + gap).sum::<f32>() + 20.0;
    let w = galleys.iter().map(|(g, _)| g.size().x).fold(0.0, f32::max) + 28.0;
    let w = if foot > 0.0 { w.max(260.0) } else { w };
    let content_h = h;
    let h = h.min(max_h) + foot;
    let max_scroll = (content_h - (h - foot)).max(0.0);
    let scroll = scroll.clamp(0.0, max_scroll);
    let mut r = if above { Rect::from_min_size(pos2(at.x, at.y - h), vec2(w, h)) } else { Rect::from_min_size(at, vec2(w, h)) };
    // Dans la zone de l'éditeur.
    let dx = (bounds.right() - 8.0 - r.right()).min(0.0);
    r = r.translate(vec2(dx, 0.0));
    r = r.translate(vec2((bounds.left() + 4.0 - r.left()).max(0.0), 0.0));
    if r.top() < bounds.top() + 2.0 {
        r = r.translate(vec2(0.0, bounds.top() + 2.0 - r.top()));
    }
    p.add(egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(150) }.as_shape(r, 8.0));
    p.rect(r, 8.0, theme::SOLID, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
    let body = Rect::from_min_max(r.min, pos2(r.right(), r.bottom() - foot)).shrink(1.0);
    let clip = p.with_clip_rect(body);
    let mut y = r.top() + 10.0 - scroll;
    for (k, (g, gap)) in galleys.into_iter().enumerate() {
        y += gap;
        if k > 0 && gap >= 6.0 {
            // Séparation discrète entre la signature et la doc.
            clip.hline(r.left() + 12.0..=r.right() - 12.0, (y - gap / 2.0).round() + 0.5, Stroke::new(1.0, crate::widgets::alpha(Color32::WHITE, 0.04)));
        }
        let gh = g.size().y;
        clip.galley(pos2(r.left() + 14.0, y), g, theme::TEXT);
        y += gh;
    }
    if max_scroll > 0.0 {
        // Une fine barre : où l'on est dans le contenu.
        let track = body.shrink2(vec2(0.0, 6.0));
        let len = (track.height() * body.height() / content_h).max(18.0);
        let top = track.top() + (track.height() - len) * scroll / max_scroll;
        p.rect_filled(Rect::from_min_size(pos2(body.right() - 5.0, top), vec2(3.0, len)), 1.5, crate::widgets::alpha(Color32::WHITE, 0.25));
    }
    let lr = link.map(|g| {
        let lr = Rect::from_min_size(pos2(r.right() - 14.0 - g.size().x, r.bottom() - 9.0 - g.size().y), g.size());
        let hot = ui.ctx().pointer_hover_pos().is_some_and(|q| lr.expand(3.0).contains(q));
        p.galley(lr.min, g, theme::ACCENT_TEXT);
        if hot {
            p.hline(lr.x_range(), lr.bottom() - 0.5, Stroke::new(1.0, theme::ACCENT_TEXT));
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        lr.expand(3.0)
    });
    (r, lr, max_scroll)
}

/// La bulle d'une variable ou d'une constante : `const array Config::ROLES = [` suivi des
/// premiers éléments, « … N éléments de plus », la fermeture ; puis sa nature et son fichier.
/// Courte (Ctrl + survol) : une ligne.
#[allow(clippy::too_many_arguments)]
fn draw_quick(ui: &Ui, lang: Language, q: &Quick, short: bool, at: Pos2, above: bool, code_font: &FontId, bounds: Rect) -> Rect {
    let width = 620.0_f32.min(bounds.width() - 24.0).max(240.0);
    let inner = width - 28.0;
    let mono = FontId::monospace(code_font.size * 0.92);
    let mut job = LayoutJob { wrap: egui::text::TextWrapping { max_width: inner, ..Default::default() }, ..Default::default() };
    header_job(&mut job, lang, &q.info, &mono);
    let punct = TextFormat::simple(mono.clone(), theme::MUTED);
    let more_label = |n: usize| crate::i18n::tr!("… {} éléments de plus", n);
    if let Some(v) = &q.info.value {
        job.append(" = ", 0.0, punct.clone());
        if short {
            code_append(&mut job, &v.short, &q.value_short, &mono);
        } else {
            value_append(&mut job, v, &q.value, &mono, &more_label(v.more));
        }
    }
    if let Some(r) = &q.info.resolved {
        job.append(if short { "  → " } else { "\n→ " }, 0.0, punct.clone());
        if short {
            code_append(&mut job, &r.short, &q.resolved_short, &mono);
        } else {
            value_append(&mut job, r, &q.resolved, &mono, &more_label(r.more));
        }
    }
    let mut galleys = vec![(ui.fonts_mut(|f| f.layout_job(job)), 0.0)];
    if !short {
        let body = FontId::proportional(12.5);
        if !q.info.doc.is_empty() {
            let doc: String = q.info.doc.chars().take(600).collect();
            galleys.push((ui.fonts_mut(|f| f.layout(doc, FontId::proportional(13.0), theme::TEXT, inner)), 8.0));
        }
        galleys.push((ui.fonts_mut(|f| f.layout(q.kind.clone(), body, theme::MUTED, inner)), 8.0));
        if !q.source.is_empty() {
            galleys.push((ui.fonts_mut(|f| f.layout(q.source.clone(), FontId::proportional(11.5), theme::FAINT, inner)), 3.0));
        }
    }
    frame(ui, galleys, at, above, bounds, 460.0, None, 0.0).0
}

/// La bulle d'un chemin calculé : le chemin, son état ; introuvable, le fichier trouvé
/// ailleurs et l'expression qui y mène. Courte (Ctrl + survol) : le chemin seul.
fn draw_path(ui: &Ui, p: &crate::phppaths::PathView, short: bool, at: Pos2, above: bool, code_font: &FontId, bounds: Rect) -> Rect {
    let width = 620.0_f32.min(bounds.width() - 24.0).max(240.0);
    let inner = width - 28.0;
    let mono = FontId::monospace(code_font.size * 0.92);
    let (string, _) = theme::syntax(Highlight::String);
    let mut galleys = vec![(ui.fonts_mut(|f| f.layout(p.path.clone(), mono.clone(), string, inner)), 0.0)];
    if !short {
        let color = if p.missing { theme::WARNING } else { theme::MUTED };
        galleys.push((ui.fonts_mut(|f| f.layout(p.status.clone(), FontId::proportional(12.5), color, inner)), 6.0));
        if let Some((found, expr)) = &p.fix {
            galleys.push((ui.fonts_mut(|f| f.layout(crate::i18n::tr!("Trouvé : {}", found), FontId::proportional(12.5), theme::TEXT, inner)), 8.0));
            galleys.push((ui.fonts_mut(|f| f.layout(expr.clone(), mono.clone(), theme::code_text(), inner)), 3.0));
            galleys.push((ui.fonts_mut(|f| f.layout(t("Alt-Entrée sur le require pour corriger").to_string(), FontId::proportional(11.5), theme::FAINT, inner)), 3.0));
        }
        if let Some(n) = &p.note {
            galleys.push((ui.fonts_mut(|f| f.layout(n.clone(), FontId::proportional(11.5), theme::FAINT, inner)), 6.0));
        }
    }
    frame(ui, galleys, at, above, bounds, 460.0, None, 0.0).0
}

/// L'en-tête coloré : mot-clé, type, classe, nom (`quickinfo::header`).
fn header_job(job: &mut LayoutJob, lang: Language, info: &Info, font: &FontId) {
    let fmt = |c: Color32| TextFormat::simple(font.clone(), c);
    let (kw, _) = theme::syntax(Highlight::Keyword);
    let (ty, _) = theme::syntax(Highlight::Type);
    let (var, _) = theme::syntax(if lang == Language::Php { Highlight::PhpVariable } else { Highlight::Variable });
    let (constant, _) = theme::syntax(Highlight::Constant);
    let name_color = |n: &str| if n.starts_with('$') || matches!(info.kind, tenet_core::quickinfo::Kind::Variable | tenet_core::quickinfo::Kind::Parameter) { var } else { constant };
    let qualified = |job: &mut LayoutJob, q: &str| {
        let sep = if lang == Language::Php { "::" } else { "." };
        match q.rsplit_once(sep).filter(|_| info.owner.is_some()) {
            Some((owner, name)) => {
                job.append(owner, 0.0, fmt(ty));
                job.append(sep, 0.0, fmt(theme::MUTED));
                job.append(name, 0.0, fmt(name_color(name)));
            }
            None => job.append(q, 0.0, fmt(name_color(q))),
        }
    };
    let text = tenet_core::quickinfo::header(lang, info);
    if lang == Language::Php {
        let words: Vec<&str> = text.split(' ').collect();
        let last = words.len().saturating_sub(1);
        for (k, w) in words.iter().enumerate() {
            if k > 0 {
                job.append(" ", 0.0, fmt(theme::MUTED));
            }
            if k == last {
                qualified(job, w);
            } else if k == 0 && matches!(*w, "const" | "static" | "case") {
                job.append(w, 0.0, fmt(kw));
            } else {
                job.append(w, 0.0, fmt(ty));
            }
        }
    } else {
        match text.split_once(": ") {
            Some((name, t)) => {
                qualified(job, name);
                job.append(": ", 0.0, fmt(theme::MUTED));
                job.append(t, 0.0, fmt(ty));
            }
            None => qualified(job, &text),
        }
    }
}

/// Une valeur : son code coloré ; tronquée, « … N éléments de plus » puis sa fermeture.
fn value_append(job: &mut LayoutJob, v: &Value, spans: &Spans, font: &FontId, more: &str) {
    if v.more == 0 {
        code_append(job, &v.code, spans, font);
        return;
    }
    let n = v.code.split('\n').count();
    code_append(job, &v.code, &spans[..n.min(spans.len())], font);
    job.append(&format!("\n    {more}\n"), 0.0, TextFormat { font_id: FontId::proportional(font.size), color: theme::FAINT, italics: true, ..Default::default() });
    code_append(job, &v.close, spans.get(n..).unwrap_or(&[]), font);
}

/// Du code coloré par tranches (début, fin en caractères dans la ligne, catégorie).
fn code_append(job: &mut LayoutJob, code: &str, spans: &[Vec<(usize, usize, Highlight)>], font: &FontId) {
    for (i, line) in code.split('\n').enumerate() {
        if i > 0 {
            job.append("\n", 0.0, TextFormat::simple(font.clone(), theme::code_text()));
        }
        let line_spans = spans.get(i).map_or(&[][..], |v| v.as_slice());
        let chars: Vec<char> = line.chars().collect();
        let at = |c: usize| line_spans.iter().find(|s| s.0 <= c && c < s.1).map(|s| s.2);
        let mut col = 0;
        while col < chars.len() {
            let hl = at(col);
            let mut end = col + 1;
            while end < chars.len() && at(end) == hl {
                end += 1;
            }
            let (color, italics) = hl.map_or((theme::code_text(), false), theme::syntax);
            let piece: String = chars[col..end].iter().collect();
            job.append(&piece, 0.0, TextFormat { font_id: font.clone(), color, italics, ..Default::default() });
            col = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenet_core::Document;

    /// La page du manuel de PHP d'une fonction, d'une méthode, d'une classe natives ; rien
    /// pour une déclaration du projet.
    #[test]
    fn php_manual_urls() {
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        crate::i18n::set("fr");
        let url = |name: &str, class: Option<&str>| {
            let e = docs::lookup(Db::Php, name, class).into_iter().next().map(|s| Entry { sig: s.clone(), source: "PHP".into() }).unwrap();
            manual_url(Language::Php, &e)
        };
        assert_eq!(url("base_convert", None).as_deref(), Some("https://www.php.net/manual/fr/function.base-convert.php"));
        assert_eq!(url("format", Some("DateTime")).as_deref(), Some("https://www.php.net/manual/fr/datetime.format.php"));
        assert_eq!(url("__construct", Some("DateTime")).as_deref(), Some("https://www.php.net/manual/fr/datetime.construct.php"));
        let mine = Entry { sig: Signature { name: "base_convert".into(), ..Default::default() }, source: "tools.php:4".into() };
        assert_eq!(manual_url(Language::Php, &mine), None);
    }

    #[test]
    fn parameter_help_while_typing() {
        // Fonction native, pendant la saisie (appel incomplet).
        let mut d = Document::new("<?php\n$s = str_replace('a', ", Language::Php);
        let call = d.call_at(d.rope.len_chars()).unwrap();
        let e = for_call(Language::Php, &call, &d.signatures(), "a.php", None);
        assert_eq!((e[0].sig.name.as_str(), call.arg, e[0].source.as_str()), ("str_replace", 1, "PHP"));
        // Méthode du projet (fichier courant), via $this.
        let src = "<?php\nclass A {\n    /**\n     * Envoie.\n     * @param int $n Combien.\n     */\n    function send(int $n) {}\n    function f() { $this->send(";
        let mut d = Document::new(src, Language::Php);
        let call = d.call_at(d.rope.len_chars()).unwrap();
        let e = for_call(Language::Php, &call, &d.signatures(), "a.php", None);
        assert_eq!((e[0].sig.name.as_str(), e[0].sig.params[0].name.as_str(), e[0].sig.params[0].doc.as_str()), ("send", "n", "Combien."));
        assert_eq!(e[0].source, "a.php:7");
        // JS natif, et documentation d'une propriété CSS.
        let mut d = Document::new("document.querySelector(", Language::JavaScript);
        let call = d.call_at(d.rope.len_chars()).unwrap();
        assert!(!for_call(Language::JavaScript, &call, &[], "", None).is_empty());
        let d = Document::new("a { display: flex }", Language::Css);
        let target = d.doc_target(5).unwrap();
        assert!(for_target(Language::Css, &target, &[], "", None)[0].sig.doc.contains("display") || !for_target(Language::Css, &target, &[], "", None)[0].sig.doc.is_empty());
    }

    #[test]
    fn quick_value_is_highlighted_once_with_its_closing() {
        // Un tableau tronqué : la fermeture est colorée avec le reste (une ligne de plus).
        let items: Vec<String> = (0..20).map(|i| format!("'k{i}' => {i}")).collect();
        let src = format!("<?php\nclass C {{\n    const ALL = [{}];\n}}\n", items.join(",\n"));
        let d = Document::new(&src, Language::Php);
        let tree = d.tree().unwrap();
        let info = tenet_core::quickinfo::member(Language::Php, tree.root_node(), src.as_bytes(), "C", "ALL").unwrap();
        let v = info.value.clone().unwrap();
        assert!(v.more > 0);
        let q = Quick::new(Language::Php, info, String::new(), String::new());
        assert_eq!(q.value.len(), v.code.lines().count() + 1);
        assert!(q.value.iter().flatten().any(|s| s.2 == Highlight::String));
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    /// L'ancienne `resolve` (doublons cherchés dans toute la liste, toutes les signatures
    /// copiées) : la nouvelle doit donner exactement la même liste.
    fn resolve_reference(lang: Language, name: &str, receiver: &Receiver, current: &[Signature], current_path: &str, index: Option<&ProjectIndex>) -> Vec<Entry> {
        let ci = lang == Language::Php;
        let same = |a: &str, b: &str| if ci { a.eq_ignore_ascii_case(b) } else { a == b };
        let mut local: Vec<Entry> = Vec::new();
        for s in current.iter().filter(|s| same(&s.name, name)) {
            local.push(Entry { sig: s.clone(), source: format!("{current_path}:{}", s.line + 1) });
        }
        if let Some(idx) = index {
            for (path, s) in idx.signatures(name) {
                let src = format!("{}:{}", path.display(), s.line + 1);
                if !local.iter().any(|e| e.source.ends_with(&src) || (e.sig.container == s.container && e.sig.name == s.name && e.source.starts_with(current_path) && path.ends_with(current_path))) {
                    local.push(Entry { sig: s.clone(), source: src });
                }
            }
        }
        let builtin = |class: Option<&str>| -> Vec<Entry> {
            let Some(db) = db_of(lang) else { return Vec::new() };
            docs::lookup(db, name, class).into_iter().map(|s| Entry { sig: s.clone(), source: builtin_source(db).to_string() }).collect()
        };
        let mut out: Vec<Entry> = match receiver {
            Receiver::None => {
                let mut v: Vec<Entry> = local.into_iter().filter(|e| e.sig.container.is_empty() || e.sig.kind == SigKind::Constructor).collect();
                v.extend(builtin(None).into_iter().filter(|e| e.sig.container.is_empty()));
                v
            }
            Receiver::This(class) => {
                let (own, other): (Vec<Entry>, Vec<Entry>) = local.into_iter().partition(|e| same(&e.sig.container, class));
                let mut v = own;
                // Les autres classes (héritage), et les méthodes d'une classe que l'erreur de saisie
                // en cours empêche de reconnaître (sans conteneur).
                v.extend(other);
                v
            }
            Receiver::Class(class) => {
                let mut v: Vec<Entry> = local.into_iter().filter(|e| same(&e.sig.container, class)).collect();
                v.extend(builtin(Some(class)));
                if v.is_empty() && lang == Language::Php {
                    // Classe inconnue (alias, héritage) : les méthodes de ce nom, toutes classes.
                    v.extend(docs::by_name(Db::Php, name).into_iter().filter(|s| s.kind == SigKind::Method).map(|s| Entry { sig: s.clone(), source: "PHP".into() }));
                }
                v
            }
            Receiver::Unknown => {
                let mut v: Vec<Entry> = local.into_iter().filter(|e| !e.sig.container.is_empty()).collect();
                if let Some(db) = db_of(lang) {
                    let natives: Vec<&Signature> = match db {
                        Db::Js => docs::lookup(Db::Js, name, None),
                        _ => docs::by_name(db, name).into_iter().filter(|s| matches!(s.kind, SigKind::Method | SigKind::Property)).collect(),
                    };
                    v.extend(natives.into_iter().map(|s| Entry { sig: s.clone(), source: builtin_source(db).to_string() }));
                }
                v
            }
        };
        out.truncate(12);
        out
    }

    fn pairs(v: Vec<Entry>) -> Vec<(Signature, String)> {
        v.into_iter().map(|e| (e.sig, e.source)).collect()
    }

    fn receivers() -> Vec<Receiver> {
        vec![Receiver::None, Receiver::Unknown, Receiver::This("A".into()), Receiver::This("a".into()), Receiver::Class("A".into()), Receiver::Class("Zz".into()), Receiver::This("Nope".into())]
    }

    /// La même liste que l'ancienne recherche, dans le même ordre : fichier courant aussi
    /// dans l'index (lignes décalées ou non), propriété et son mutateur (même nom, même
    /// classe), chemins dont l'un finit l'autre, plus de 12 déclarations, casse de PHP.
    #[test]
    fn resolve_same_as_reference() {
        let py_cur = "class A:\n    def __init__(self, a):\n        pass\n    @property\n    def x(self):\n        return 1\n    @x.setter\n    def x(self, v):\n        pass\ndef free(a, b):\n    pass\n";
        let mut files: Vec<(String, String)> = vec![
            ("pkg/cur.py".into(), py_cur.into()),
            // Le fichier courant tel qu'enregistré : une ligne de plus en tête.
            ("cur.py".into(), format!("import os\n{py_cur}")),
            ("b.py".into(), "class B:\n    def __init__(self, b):\n        pass\n    def x(self):\n        pass\n".into()),
            ("sub/b.py".into(), "class B:\n    def __init__(self, b):\n        pass\n    def x(self):\n        pass\n".into()),
            ("free.py".into(), "def free(a):\n    pass\ndef __init__(z):\n    pass\n".into()),
        ];
        for k in 0..20 {
            files.push((format!("m{k}/mod.py"), format!("class C{k}:\n    def __init__(self, p{k}):\n        pass\n\n    def x(self):\n        pass\n")));
        }
        let php_cur = "<?php\nclass A {\n    function __construct($a) {}\n    function Run($x) {}\n}\nfunction run($y) {}\n";
        files.push(("src/A.php".into(), php_cur.into()));
        files.push(("A.php".into(), php_cur.into()));
        files.push(("lib/B.php".into(), "<?php\nclass B {\n    function run($z) {}\n    function count($c) {}\n}\n".into()));
        let refs: Vec<(&str, &str)> = files.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
        let mut ix = ProjectIndex::default();
        ix.insert_for_tests(&refs);
        let cases: [(Language, &str, &str, &[&str]); 4] = [
            (Language::Python, py_cur, "pkg/cur.py", &["__init__", "x", "free", "nothing"]),
            (Language::Python, py_cur, "cur.py", &["__init__", "x", "free"]),
            (Language::Php, php_cur, "src/A.php", &["__construct", "run", "RUN", "count", "strlen"]),
            (Language::Php, php_cur, "A.php", &["run", "Run"]),
        ];
        for (lang, src, path, names) in cases {
            let current = tenet_core::Document::new(src, lang).signatures();
            for name in names {
                for r in receivers() {
                    for index in [None, Some(&ix)] {
                        let (new, old) = (resolve(lang, name, &r, &current, path, index), resolve_reference(lang, name, &r, &current, path, index));
                        assert_eq!(pairs(new), pairs(old), "{lang:?} {path} {name} {r:?}");
                    }
                }
            }
        }
        // Le cas qui comptait : beaucoup de déclarations du même nom, au plus 12 gardées.
        assert_eq!(resolve(Language::Python, "__init__", &Receiver::Unknown, &[], "x.py", Some(&ix)).len(), 12);
    }

    /// TENET_BENCH_ROOT=projet : le temps de `resolve` (et de l'ancienne) pour des noms très
    /// déclarés, résultats comparés.
    #[test]
    #[ignore]
    fn resolve_bench() {
        let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(std::path::PathBuf::from) else { return };
        let index = crate::project::build(&root, &crate::settings::Settings::default());
        let time = |f: &dyn Fn() -> Vec<Entry>| {
            let t = std::time::Instant::now();
            for _ in 0..20 {
                f();
            }
            t.elapsed().as_secs_f64() * 1000.0 / 20.0
        };
        for name in ["__init__", "__str__", "setUp", "as_sql", "get", "save"] {
            for r in [Receiver::Unknown, Receiver::This("Model".into()), Receiver::None] {
                let path = "django/db/models/base.py";
                assert_eq!(pairs(resolve(Language::Python, name, &r, &[], path, Some(&index))), pairs(resolve_reference(Language::Python, name, &r, &[], path, Some(&index))));
                let new = time(&|| resolve(Language::Python, name, &r, &[], path, Some(&index)));
                let old = time(&|| resolve_reference(Language::Python, name, &r, &[], path, Some(&index)));
                println!("{name} {r:?} : {} déclarations · avant {old:.3} ms · après {new:.3} ms", index.signatures(name).len());
            }
        }
    }
}
