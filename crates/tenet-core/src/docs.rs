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
    /// Fonctions sans conteneur et classes PHP (connues par leurs méthodes), une par nom, triées
    /// par nom en minuscules : la complétion y trouve un préfixe par dichotomie. (Nom, rang de
    /// la signature — le constructeur ou une méthode pour une classe —, classe ?)
    free: Vec<(Box<str>, u32, bool)>,
}

/// Un nom intégré proposé par la complétion : une fonction, ou une classe ; `sig` est alors
/// son constructeur ou l'une de ses méthodes.
#[derive(Clone, Copy, Debug)]
pub struct Free {
    pub name: &'static str,
    pub sig: &'static Signature,
    pub class: bool,
}

fn base(db: Db) -> &'static Base {
    slot(db).get_or_init(|| {
        let data: &[u8] = match db {
            Db::Php => include_bytes!("../docs/php.bin"),
            Db::Js => include_bytes!("../docs/js.bin"),
            Db::Css => include_bytes!("../docs/css.bin"),
            Db::Html => include_bytes!("../docs/html.bin"),
        };
        let raw = miniz_oxide::inflate::decompress_to_vec(data).unwrap_or_default();
        let sigs = decode(&String::from_utf8_lossy(&raw));
        let mut by_name: HashMap<String, Vec<u32>> = HashMap::new();
        for (i, s) in sigs.iter().enumerate() {
            by_name.entry(s.name.to_ascii_lowercase()).or_default().push(i as u32);
        }
        // Les fonctions JS sans conteneur sont des méthodes statiques (AbortSignal.abort) : seul
        // PHP a des fonctions libres et des classes à proposer.
        let mut free: Vec<(Box<str>, u32, bool)> = Vec::new();
        if db == Db::Php {
            for (i, s) in sigs.iter().enumerate() {
                match s.kind {
                    SigKind::Function if s.container.is_empty() => free.push((s.name.to_lowercase().into(), i as u32, false)),
                    SigKind::Constructor | SigKind::Method if !s.container.is_empty() => free.push((s.container.to_lowercase().into(), i as u32, true)),
                    _ => {}
                }
            }
        }
        // Une entrée par nom : la fonction, sinon la classe par son constructeur.
        let key = |e: &(Box<str>, u32, bool)| (e.0.clone(), e.2, sigs[e.1 as usize].kind != SigKind::Constructor, e.1);
        free.sort_by_cached_key(key);
        free.dedup_by(|a, b| a.0 == b.0);
        Base { sigs, by_name, free }
    })
}

fn slot(db: Db) -> &'static OnceLock<Base> {
    static BASES: [OnceLock<Base>; 4] = [OnceLock::new(), OnceLock::new(), OnceLock::new(), OnceLock::new()];
    &BASES[db as usize]
}

/// La base est-elle déjà décompressée ? La complétion ne l'attend pas (voir `docpop::warm`).
pub fn loaded(db: Db) -> bool {
    slot(db).get().is_some()
}

fn free_entry(b: &'static Base, i: u32, class: bool) -> Free {
    let sig = &b.sigs[i as usize];
    Free { name: if class { sig.container.as_str() } else { sig.name.as_str() }, sig, class }
}

/// Les fonctions et classes intégrées dont le nom commence par `lower` (en minuscules), dans
/// l'ordre alphabétique.
pub fn free_with_prefix(db: Db, lower: &str) -> impl Iterator<Item = Free> + '_ {
    let b = base(db);
    let start = b.free.partition_point(|(n, _, _)| &**n < lower);
    b.free[start..].iter().take_while(move |(n, _, _)| n.starts_with(lower)).map(move |&(_, i, class)| free_entry(b, i, class))
}

/// La fonction ou la classe intégrée de ce nom (casse ignorée, comme PHP).
pub fn free_named(db: Db, name: &str) -> Option<Free> {
    let b = base(db);
    let lower = name.to_lowercase();
    let i = b.free.partition_point(|(n, _, _)| **n < *lower);
    b.free.get(i).filter(|(n, _, _)| **n == *lower).map(|&(_, i, class)| free_entry(b, i, class))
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
        // Extension GMP (grands nombres).
        let g = lookup(Db::Php, "gmp_init", None);
        assert_eq!(g.first().map(|s| s.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>()), Some(vec!["num", "base"]));
        assert!(free_with_prefix(Db::Php, "gmp_").count() > 40);
        // Le tableau des formats de date() : une ligne par lettre.
        let d = lookup(Db::Php, "date", None);
        let format = &d[0].params[0].doc;
        assert!(format.lines().any(|l| l == "i — Minutes with leading zeros — 00 to 59"), "{format}");
        assert!(format.lines().any(|l| l == "Month"), "titre de groupe sans « --- »");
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

    #[test]
    fn builtins_by_prefix() {
        let names: Vec<&str> = free_with_prefix(Db::Php, "str_re").map(|f| f.name).collect();
        assert!(names.contains(&"str_replace") && names.contains(&"str_repeat"), "{names:?}");
        assert!(names.iter().all(|n| n.starts_with("str_re")));
        assert!(free_with_prefix(Db::Php, "arrayobj").any(|f| f.class && f.name == "ArrayObject"));
        let pdo = free_named(Db::Php, "pdo").unwrap();
        assert!(pdo.class && pdo.name == "PDO" && pdo.sig.kind == SigKind::Constructor, "{pdo:?}");
        assert!(free_named(Db::Php, "STRLEN").is_some_and(|f| !f.class && f.name == "strlen"));
        assert!(free_named(Db::Php, "strle").is_none());
        assert_eq!(free_with_prefix(Db::Js, "a").count(), 0);
        assert!(loaded(Db::Php));
        assert_eq!(free_with_prefix(Db::Php, "zzzzqq").count(), 0);
    }
}
