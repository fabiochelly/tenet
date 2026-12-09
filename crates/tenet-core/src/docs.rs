//! Documentation intégrée des fonctions natives : PHP (phpstorm-stubs), JS et DOM
//! (déclarations de TypeScript), CSS et HTML (vscode-custom-data). Décompressée et indexée au
//! premier usage seulement ; voir docs/LICENSES.md et examples/gen_docs.rs.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::signature::{SigKind, Signature, decode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Db {
    Php,
    Js,
    Css,
    Html,
}

struct Base {
    sigs: Vec<Signature>,
    /// Nom en minuscules → signatures.
    by_name: HashMap<String, Vec<u32>>,
}

fn base(db: Db) -> &'static Base {
    static BASES: [OnceLock<Base>; 4] = [OnceLock::new(), OnceLock::new(), OnceLock::new(), OnceLock::new()];
    let (slot, data): (&OnceLock<Base>, &[u8]) = match db {
        Db::Php => (&BASES[0], include_bytes!("../docs/php.bin")),
        Db::Js => (&BASES[1], include_bytes!("../docs/js.bin")),
        Db::Css => (&BASES[2], include_bytes!("../docs/css.bin")),
        Db::Html => (&BASES[3], include_bytes!("../docs/html.bin")),
    };
    slot.get_or_init(|| {
        let raw = miniz_oxide::inflate::decompress_to_vec(data).unwrap_or_default();
        let sigs = decode(&String::from_utf8_lossy(&raw));
        let mut by_name: HashMap<String, Vec<u32>> = HashMap::new();
        for (i, s) in sigs.iter().enumerate() {
            by_name.entry(s.name.to_ascii_lowercase()).or_default().push(i as u32);
        }
        Base { sigs, by_name }
    })
}

/// Toutes les entrées d'un nom (insensible à la casse).
pub fn by_name(db: Db, name: &str) -> Vec<&'static Signature> {
    let b = base(db);
    b.by_name.get(&name.to_ascii_lowercase()).map(|ix| ix.iter().map(|&i| &b.sigs[i as usize]).collect()).unwrap_or_default()
}

/// Classes et interfaces PHP qui ont des méthodes documentées (minuscules).
pub fn php_containers() -> &'static std::collections::HashSet<String> {
    static C: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    C.get_or_init(|| base(Db::Php).sigs.iter().filter(|s| !s.container.is_empty()).map(|s| s.container.to_ascii_lowercase()).collect())
}

/// Conteneurs JS les plus courants, pour départager un appel dont on ignore le receveur.
const JS_PREFERRED: &[&str] =
    &["Array", "String", "Promise", "Object", "Number", "Map", "Set", "Document", "Element", "HTMLElement", "Node", "EventTarget", "Window", "Console", "JSON", "Math", "Date", "RegExp"];

/// Le type d'un objet global JS (`Math` → `Math`, `document` → `Document`, `Array` → `ArrayConstructor`).
pub fn js_global_type(name: &str) -> Option<&'static str> {
    by_name(Db::Js, name).into_iter().find(|s| s.kind == SigKind::Class && s.container == "var" && s.name == name).map(|s| s.ret.as_str())
}

/// Un type JS et tous ses ancêtres (`Document` → `Node`, `ParentNode`, `EventTarget`…).
fn js_ancestry(ty: &str) -> Vec<String> {
    let mut out = vec![ty.to_string()];
    let mut i = 0;
    while i < out.len() && out.len() < 40 {
        let cur = out[i].clone();
        for s in by_name(Db::Js, &cur) {
            if s.kind == SigKind::Class && s.container == "extends" && s.name == cur {
                for p in s.ret.split(',') {
                    if !p.is_empty() && !out.iter().any(|o| o == p) {
                        out.push(p.to_string());
                    }
                }
            }
        }
        i += 1;
    }
    out
}

/// Les signatures d'une fonction ou d'une méthode native. `class` : la classe du receveur si
/// elle est connue (PHP : classe ; JS : objet global ou classe).
pub fn lookup(db: Db, name: &str, class: Option<&str>) -> Vec<&'static Signature> {
    let all: Vec<&Signature> = by_name(db, name).into_iter().filter(|s| s.kind != SigKind::Class).collect();
    match (db, class) {
        (Db::Php, None) => {
            let free: Vec<_> = all.iter().copied().filter(|s| s.container.is_empty()).collect();
            if free.is_empty() { all } else { free }
        }
        (Db::Php, Some(c)) => {
            let own: Vec<_> = all.iter().copied().filter(|s| s.container.eq_ignore_ascii_case(c)).collect();
            if own.is_empty() { Vec::new() } else { own }
        }
        (Db::Js, Some(c)) => {
            let ty = js_global_type(c).unwrap_or(c);
            let line = js_ancestry(ty);
            let mut v: Vec<_> = all.into_iter().filter(|s| line.iter().any(|t| *t == s.container)).collect();
            v.sort_by_key(|s| line.iter().position(|t| *t == s.container));
            v
        }
        (Db::Js, None) => {
            let mut v = all;
            let rank = |s: &Signature| JS_PREFERRED.iter().position(|p| *p == s.container).unwrap_or(if s.container.is_empty() { 0 } else { 100 });
            v.sort_by_key(|s| rank(s));
            v
        }
        _ => all,
    }
}

/// Une propriété CSS (ou règle @, pseudo-classe).
pub fn css(name: &str) -> Option<&'static Signature> {
    let n = name.trim();
    let (container, bare) = if let Some(b) = n.strip_prefix("::") {
        ("::", b)
    } else if let Some(b) = n.strip_prefix(':') {
        (":", b)
    } else if n.starts_with('@') {
        ("@", n)
    } else {
        ("css", n)
    };
    let key = if container == "::" {
        format!("::{bare}")
    } else if container == ":" {
        format!(":{bare}")
    } else {
        bare.to_string()
    };
    by_name(Db::Css, &key).into_iter().find(|s| s.container == container).or_else(|| by_name(Db::Css, bare).into_iter().next())
}

/// Un élément HTML.
pub fn html_tag(tag: &str) -> Option<&'static Signature> {
    by_name(Db::Html, tag).into_iter().find(|s| s.kind == SigKind::Class)
}

/// Un attribut HTML : propre à l'élément, sinon global.
pub fn html_attribute(tag: &str, name: &str) -> Option<&'static Signature> {
    let all = by_name(Db::Html, name);
    all.iter().copied().find(|s| s.container == tag).or_else(|| all.iter().copied().find(|s| s.container == "*"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_docs() {
        let s = lookup(Db::Php, "str_replace", None);
        assert!(!s.is_empty());
        assert_eq!(s[0].params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["search", "replace", "subject", "count"]);
        assert!(!s[0].doc.is_empty(), "{:?}", s[0]);
        assert!(!s[0].params[0].doc.is_empty());
        assert!(!lookup(Db::Php, "prepare", Some("PDO")).is_empty());
        assert!(!lookup(Db::Php, "STRLEN", None).is_empty());
        let max = lookup(Db::Js, "max", Some("Math"));
        assert_eq!(max[0].container, "Math");
        assert!(!lookup(Db::Js, "querySelector", Some("document")).is_empty());
        assert_eq!(lookup(Db::Js, "push", None)[0].container, "Array");
        let d = css("display").unwrap();
        assert!(!d.doc.is_empty() && !d.params.is_empty());
        assert!(html_attribute("a", "href").is_some());
        assert!(html_tag("div").is_some());
    }
}
