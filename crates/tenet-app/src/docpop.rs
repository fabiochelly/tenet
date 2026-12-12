//! Aide aux paramètres et documentation rapide : trouver les signatures d'un appel ou d'un
//! nom (fichier courant, projet, fonctions natives), et les dessiner dans une bulle.

use tenet_core::Language;
use tenet_core::docs::{self, Db};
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
pub fn resolve(lang: Language, name: &str, receiver: &Receiver, current: &[Signature], current_path: &str, index: Option<&ProjectIndex>) -> Vec<Entry> {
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

/// Dessine la bulle ; `at` : point d'accroche (coin bas-gauche si `above`, haut-gauche sinon).
/// Rend le rectangle occupé.
pub fn draw(ui: &Ui, popup: &Popup, at: Pos2, above: bool, code_font: &FontId, bounds: Rect) -> Rect {
    let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("tenet-docpop"));
    let p = ui.ctx().layer_painter(layer);
    let i = best(&popup.entries, popup.arg);
    let Some(e) = popup.entries.get(i) else { return Rect::NOTHING };
    let compact = popup.arg.is_some();
    let width = if compact { 680.0_f32 } else { 620.0 }.min(bounds.width() - 24.0).max(240.0);
    let inner = width - 28.0;
    let mono = FontId::monospace(code_font.size * 0.92);
    let body = FontId::proportional(13.0);
    let mut galleys: Vec<(std::sync::Arc<egui::Galley>, f32)> = Vec::new();
    galleys.push((ui.fonts_mut(|f| f.layout_job(signature_job(popup.lang, &e.sig, popup.arg, &mono, inner))), 0.0));
    let para = |text: &str, color: Color32, font: &FontId| ui.fonts_mut(|f| f.layout(text.to_string(), font.clone(), color, inner));
    if compact {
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
            let doc: String = e.sig.doc.chars().take(1600).collect();
            galleys.push((para(&doc, theme::TEXT, &body), 8.0));
        }
        let params: Vec<String> = e
            .sig
            .params
            .iter()
            .filter(|p| !p.doc.is_empty() || e.sig.kind == SigKind::Property)
            .take(24)
            .map(|p| {
                let name = if popup.lang == Language::Php && e.sig.kind != SigKind::Property { format!("${}", p.name) } else { p.name.clone() };
                if p.doc.is_empty() { format!("•  {name}") } else { format!("•  {name} — {}", p.doc.chars().take(240).collect::<String>()) }
            })
            .collect();
        if !params.is_empty() {
            galleys.push((para(&params.join("\n"), theme::MUTED, &body), 8.0));
        }
    }
    let more = if popup.entries.len() > 1 { format!("  ·  {}/{}", i + 1, popup.entries.len()) } else { String::new() };
    galleys.push((para(&format!("{}{more}", e.source), theme::FAINT, &FontId::proportional(11.5)), 8.0));
    let h: f32 = galleys.iter().map(|(g, gap)| g.size().y + gap).sum::<f32>() + 20.0;
    let w = galleys.iter().map(|(g, _)| g.size().x).fold(0.0, f32::max) + 28.0;
    let h = h.min(if compact { 240.0 } else { 460.0 });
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
    let clip = p.with_clip_rect(r.shrink(1.0));
    let mut y = r.top() + 10.0;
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
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenet_core::Document;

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
}
