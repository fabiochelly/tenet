//! Hiérarchie des types du projet : classes, interfaces, traits et enums de PHP, classes de
//! Python, classes et interfaces de JavaScript / TypeScript, avec leurs parents et leurs
//! méthodes. Sert aux marques d'héritage de la gouttière (« redéfinit », « est redéfinie
//! par »), à « aller à l'implémentation » et à la méthode parente, et à la hiérarchie des types.
//!
//! Les noms se résolvent par leur dernier segment (sans espace de noms), sans casse en PHP,
//! comme le reste de l'index : un nom déclaré deux fois (fichiers en miroir) relie les deux.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

use tree_sitter::Node;

use crate::Language;

/// Les langages dont les types peuvent se relier entre eux.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Php,
    Python,
    Js,
}

impl Family {
    pub fn of(lang: Language) -> Option<Self> {
        match lang {
            Language::Php => Some(Family::Php),
            Language::Python => Some(Family::Python),
            Language::JavaScript | Language::TypeScript | Language::Tsx => Some(Family::Js),
            _ => None,
        }
    }

    /// Les noms de PHP (classes, méthodes) ignorent la casse.
    pub fn same(self, a: &str, b: &str) -> bool {
        if self == Family::Php { a.eq_ignore_ascii_case(b) } else { a == b }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TypeKind {
    #[default]
    Class,
    Interface,
    Trait,
    Enum,
}

/// Lien vers un type parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Rel {
    Extends,
    Implements,
    /// `use Trait;` (PHP).
    Uses,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MethodDecl {
    pub name: String,
    /// Ligne du nom.
    pub line: usize,
    pub is_abstract: bool,
    pub is_static: bool,
    /// Type de retour déclaré ou documenté (@return), tel qu'écrit.
    pub ret: String,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TypeDecl {
    pub name: String,
    pub kind: TypeKind,
    pub is_abstract: bool,
    /// Ligne du nom.
    pub line: usize,
    pub supers: Vec<(String, Rel)>,
    pub methods: Vec<MethodDecl>,
    /// Propriétés typées : (nom sans `$`, type tel qu'écrit).
    pub props: Vec<(String, String)>,
    /// PHP : constantes, cas d'énumération et propriétés déclarés dans le corps, avec la
    /// ligne de leur nom : (nom sans `$`, ligne). Cibles de « aller à la déclaration ».
    pub fields: Vec<(String, usize)>,
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

/// Le nom court d'un type écrit : sans espace de noms, module, paramètres génériques ni `?`.
pub fn short_name(name: &str) -> &str {
    let n = name.trim().trim_start_matches('?');
    let n = n.split('<').next().unwrap_or(n);
    n.trim_start_matches('\\').rsplit(['\\', '.']).next().unwrap_or("").trim()
}

fn has_child(n: Node, kind: &str) -> bool {
    let mut c = n.walk();
    n.children(&mut c).any(|ch| ch.kind() == kind)
}

/// Le premier type de classe d'un type écrit (`?Foo`, `Foo|null`, `Foo[]`, `array<Foo>`) :
/// None pour les types simples (int, string, array…).
pub fn class_of_type(ty: &str) -> Option<String> {
    const SCALARS: &[&str] = &[
        "int", "integer", "float", "double", "string", "bool", "boolean", "array", "mixed", "void", "null", "callable", "iterable", "object", "false", "true", "never", "resource", "number", "any",
        "unknown", "undefined", "str", "list", "dict", "tuple", "set", "none", "bytes", "self", "static", "$this", "Promise", "Optional",
    ];
    for part in ty.split(['|', '&']) {
        let p = part.trim().trim_start_matches('?').trim_start_matches('(').trim_end_matches(')').trim();
        let p = p.trim_end_matches("[]");
        // array<Foo>, list<Foo>, Optional[Foo]… : le type des éléments n'est pas celui-ci.
        if p.contains('<') || p.contains('[') || p.contains('{') || p.is_empty() {
            continue;
        }
        let short = short_name(p);
        if short.is_empty() || !short.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') {
            continue;
        }
        if SCALARS.iter().any(|s| s.eq_ignore_ascii_case(short)) {
            continue;
        }
        return Some(short.to_string());
    }
    // `self`, `static`, `$this` : la classe même (à résoudre par l'appelant).
    let t = ty.trim().trim_start_matches('?');
    if matches!(t.to_ascii_lowercase().as_str(), "self" | "static" | "$this") {
        return Some(t.to_ascii_lowercase());
    }
    None
}

/// Le type des éléments d'une liste typée : `Foo[]`, `array<Foo>`, `array<int, Foo>`,
/// `list<Foo>`, `iterable<Foo>`, `List[Foo]`.
pub fn element_type(ty: &str) -> Option<String> {
    for part in ty.split('|') {
        let p = part.trim().trim_start_matches('?');
        if let Some(inner) = p.strip_suffix("[]") {
            return class_of_type(inner);
        }
        // `a < b` : un morceau d'une forme de tableau coupée aux `|` (`IS_ARRAY>, 2?: list<…`)
        // ferme avant d'ouvrir.
        if let (Some(a), Some(b)) = (p.find(['<', '[']), p.rfind(['>', ']']))
            && a < b
        {
            let inner = &p[a + 1..b];
            let last = inner.rsplit(',').next().unwrap_or(inner);
            if let Some(c) = class_of_type(last) {
                return Some(c);
            }
        }
    }
    None
}

// ---------------------------------------------------------------- extraction

/// Les types déclarés dans un fichier.
pub fn type_decls(lang: Language, root: Node, src: &[u8]) -> Vec<TypeDecl> {
    type_decls_with(lang, root, src, None)
}

/// [`type_decls`] ; `rets` : le type de retour des déclarations dont la signature est déjà faite,
/// par octet de début (voir `signature::signatures_in_rets`), repris tel quel.
///
/// Python : un sous-arbre dont le texte ne contient pas le mot `class` n'est pas parcouru (le
/// mot-clé ouvre toute déclaration de classe, dans son étendue) : le corps de la plupart des
/// fonctions, des milliers de nœuds par fichier. Le parcours garde le même ordre.
pub fn type_decls_with(lang: Language, root: Node, src: &[u8], rets: Option<&HashMap<usize, String>>) -> Vec<TypeDecl> {
    let mut out = Vec::new();
    // Python : les places du mot `class`, triées.
    let starts: Option<Vec<usize>> = (lang == Language::Python).then(|| {
        let r = root.byte_range();
        let r = r.start.min(src.len())..r.end.min(src.len());
        memchr::memmem::find_iter(&src[r.clone()], b"class").map(|i| r.start + i).collect()
    });
    let mentions = |n: Node| match &starts {
        Some(s) => {
            let r = n.byte_range();
            s.get(s.partition_point(|&x| x < r.start)).is_some_and(|&x| x < r.end)
        }
        None => true,
    };
    let mut stack = vec![root];
    let mut c = root.walk();
    while let Some(n) = stack.pop() {
        let decl = match (lang, n.kind()) {
            (Language::Php, "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration") => php_type(n, src, rets),
            (Language::Python, "class_definition") => py_type(n, src, rets),
            (Language::JavaScript | Language::TypeScript | Language::Tsx, "class_declaration" | "abstract_class_declaration" | "interface_declaration" | "class") => js_type(lang, n, src),
            _ => None,
        };
        if let Some(d) = decl {
            out.push(d);
        }
        stack.extend(n.named_children(&mut c).filter(|ch| !matches!(ch.kind(), "comment" | "string" | "encapsed_string") && mentions(*ch)));
    }
    out.sort_by_key(|d| d.line);
    out
}

/// [`type_decls`] d'un fichier PHP dont les nœuds sont déjà relevés (l'index les relève une fois
/// pour toutes ses passes) : le même parcours, dans le même ordre, sans redescendre l'arbre.
pub fn type_decls_flat(flat: &crate::flat::Flat, src: &[u8]) -> Vec<TypeDecl> {
    type_decls_flat_with(flat, src, None)
}

/// [`type_decls_flat`] ; `rets` : le type de retour des déclarations dont la signature est déjà
/// faite, par octet de début (voir `signature::signatures_flat_rets`), repris tel quel.
pub fn type_decls_flat_with(flat: &crate::flat::Flat, src: &[u8], rets: Option<&HashMap<usize, String>>) -> Vec<TypeDecl> {
    let mut out = Vec::new();
    flat.walk(0, |_, n, k| {
        if matches!(k, "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration")
            && let Some(d) = php_type(n, src, rets)
        {
            out.push(d);
        }
        // Ni les commentaires ni les chaînes ne déclarent de type (écartés, comme dans `type_decls`).
        !matches!(k, "comment" | "string" | "encapsed_string")
    });
    out.sort_by_key(|d| d.line);
    out
}

/// `rets` : les types de retour déjà connus (voir [`type_decls_flat_with`]).
fn method_of(lang: Language, m: Node, name: Node, src: &[u8], is_abstract: bool, is_static: bool, rets: Option<&HashMap<usize, String>>) -> MethodDecl {
    let ret = match rets.and_then(|r| r.get(&m.start_byte())) {
        Some(r) => r.clone(),
        None => crate::signature::ret_of(lang, m, src),
    };
    MethodDecl { name: text(name, src).to_string(), line: name.start_position().row, is_abstract, is_static, ret }
}

fn php_type(n: Node, src: &[u8], rets: Option<&HashMap<usize, String>>) -> Option<TypeDecl> {
    let kind = match n.kind() {
        "interface_declaration" => TypeKind::Interface,
        "trait_declaration" => TypeKind::Trait,
        "enum_declaration" => TypeKind::Enum,
        _ => TypeKind::Class,
    };
    let name = n.child_by_field_name("name")?;
    let mut d = TypeDecl { name: text(name, src).to_string(), kind, line: name.start_position().row, is_abstract: has_child(n, "abstract_modifier"), ..Default::default() };
    let names = |x: Node| -> Vec<String> {
        let mut c = x.walk();
        x.named_children(&mut c).filter(|y| matches!(y.kind(), "name" | "qualified_name")).map(|y| text(y, src).to_string()).collect()
    };
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        match ch.kind() {
            "base_clause" => d.supers.extend(names(ch).into_iter().map(|s| (s, Rel::Extends))),
            "class_interface_clause" => d.supers.extend(names(ch).into_iter().map(|s| (s, Rel::Implements))),
            _ => {}
        }
    }
    // Propriétés magiques de la doc de la classe : `@property Foo $bar`.
    if let Some(doc) = crate::signature::doc_comment(n, src) {
        for l in doc.lines() {
            let l = l.trim().trim_start_matches('*').trim();
            if let Some(rest) = l.strip_prefix("@property-read").or_else(|| l.strip_prefix("@property-write")).or_else(|| l.strip_prefix("@property")) {
                let mut it = rest.split_whitespace();
                if let (Some(ty), Some(var)) = (it.next(), it.next())
                    && let Some(v) = var.strip_prefix('$')
                {
                    d.props.push((v.to_string(), ty.to_string()));
                }
            }
        }
    }
    let Some(body) = n.child_by_field_name("body") else { return Some(d) };
    let mut c = body.walk();
    for m in body.named_children(&mut c) {
        match m.kind() {
            "use_declaration" => d.supers.extend(names(m).into_iter().map(|s| (s, Rel::Uses))),
            "method_declaration" => {
                let Some(nm) = m.child_by_field_name("name") else { continue };
                let is_abstract = kind == TypeKind::Interface || has_child(m, "abstract_modifier");
                d.methods.push(method_of(Language::Php, m, nm, src, is_abstract, has_child(m, "static_modifier"), rets));
                // Propriétés promues du constructeur.
                if text(nm, src).eq_ignore_ascii_case("__construct")
                    && let Some(ps) = m.child_by_field_name("parameters")
                {
                    let mut pc = ps.walk();
                    for p in ps.named_children(&mut pc).filter(|p| p.kind() == "property_promotion_parameter") {
                        if let (Some(t), Some(v)) = (p.child_by_field_name("type"), p.child_by_field_name("name")) {
                            d.props.push((text(v, src).trim_start_matches('$').to_string(), text(t, src).to_string()));
                        }
                        if let Some(v) = p.child_by_field_name("name") {
                            d.fields.push((text(v, src).trim_start_matches('$').to_string(), v.start_position().row));
                        }
                    }
                }
            }
            "const_declaration" => {
                let mut cc = m.walk();
                for el in m.named_children(&mut cc).filter(|e| e.kind() == "const_element") {
                    if let Some(nm) = el.named_child(0) {
                        d.fields.push((text(nm, src).to_string(), nm.start_position().row));
                    }
                }
            }
            "enum_case" => {
                if let Some(nm) = m.child_by_field_name("name") {
                    d.fields.push((text(nm, src).to_string(), nm.start_position().row));
                }
            }
            "property_declaration" => {
                let mut ty = m.child_by_field_name("type").map(|t| text(t, src).to_string()).unwrap_or_default();
                if (ty.is_empty() || class_of_type(&ty).is_none())
                    && let Some(doc) = m.prev_named_sibling().filter(|p| p.kind() == "comment")
                    && let Some(v) = doc_var(text(doc, src))
                {
                    ty = v.0;
                }
                let mut pc = m.walk();
                for el in m.named_children(&mut pc).filter(|e| e.kind() == "property_element") {
                    if let Some(v) = el.child_by_field_name("name").or_else(|| el.named_child(0)) {
                        d.props.push((text(v, src).trim_start_matches('$').to_string(), ty.clone()));
                        d.fields.push((text(v, src).trim_start_matches('$').to_string(), v.start_position().row));
                    }
                }
            }
            _ => {}
        }
    }
    Some(d)
}

/// `@var Type [$name]` d'un commentaire : (type, nom sans `$` s'il est donné).
pub fn doc_var(comment: &str) -> Option<(String, Option<String>)> {
    let at = comment.find("@var")?;
    let rest = &comment[at + 4..];
    let mut it = rest.split_whitespace().map(|w| w.trim_end_matches("*/"));
    let first = it.next().filter(|w| !w.is_empty())?;
    // `@var $x Foo` existe aussi (ordre inversé).
    if let Some(v) = first.strip_prefix('$') {
        let ty = it.next()?;
        return Some((ty.to_string(), Some(v.to_string())));
    }
    let name = it.next().and_then(|w| w.strip_prefix('$')).map(|v| v.trim_end_matches([',', ';']).to_string());
    Some((first.to_string(), name))
}

fn py_type(n: Node, src: &[u8], rets: Option<&HashMap<usize, String>>) -> Option<TypeDecl> {
    let name = n.child_by_field_name("name")?;
    let mut d = TypeDecl { name: text(name, src).to_string(), line: name.start_position().row, ..Default::default() };
    if let Some(sup) = n.child_by_field_name("superclasses") {
        let mut c = sup.walk();
        for s in sup.named_children(&mut c) {
            let t = match s.kind() {
                "identifier" | "attribute" => text(s, src),
                // Generic[T], Protocol[T]
                "subscript" => s.child_by_field_name("value").map_or("", |v| text(v, src)),
                _ => continue,
            };
            let short = short_name(t);
            if matches!(short, "ABC" | "Protocol") {
                d.is_abstract = true;
                if short == "Protocol" {
                    d.kind = TypeKind::Interface;
                }
            }
            if !matches!(short, "object" | "Generic" | "ABC" | "Protocol" | "") {
                d.supers.push((t.to_string(), Rel::Extends));
            }
        }
    }
    let Some(body) = n.child_by_field_name("body") else { return Some(d) };
    let mut c = body.walk();
    for m in body.named_children(&mut c) {
        let (def, decorators) = match m.kind() {
            "function_definition" => (m, String::new()),
            "decorated_definition" => match m.child_by_field_name("definition").filter(|x| x.kind() == "function_definition") {
                Some(def) => (def, text(m, src)[..def.start_byte() - m.start_byte()].to_string()),
                None => continue,
            },
            "expression_statement" => {
                // x: Foo = …
                if let Some(a) = m.named_child(0).filter(|a| a.kind() == "assignment")
                    && let (Some(l), Some(t)) = (a.child_by_field_name("left"), a.child_by_field_name("type"))
                {
                    d.props.push((text(l, src).to_string(), text(t, src).to_string()));
                }
                continue;
            }
            _ => continue,
        };
        let Some(nm) = def.child_by_field_name("name") else { continue };
        let is_abstract = decorators.contains("abstractmethod") || (d.kind == TypeKind::Interface);
        let is_static = decorators.contains("staticmethod") || decorators.contains("classmethod");
        d.methods.push(method_of(Language::Python, def, nm, src, is_abstract, is_static, rets));
        // self.x = Foo(…) / self.x: Foo = … dans __init__.
        if text(nm, src) == "__init__"
            && let Some(b) = def.child_by_field_name("body")
        {
            let mut bc = b.walk();
            for st in b.named_children(&mut bc).filter(|s| s.kind() == "expression_statement") {
                let Some(a) = st.named_child(0).filter(|a| a.kind() == "assignment") else { continue };
                let Some(l) = a.child_by_field_name("left").filter(|l| l.kind() == "attribute") else { continue };
                if l.child_by_field_name("object").is_none_or(|o| text(o, src) != "self") {
                    continue;
                }
                let Some(attr) = l.child_by_field_name("attribute") else { continue };
                let ty = match (a.child_by_field_name("type"), a.child_by_field_name("right")) {
                    (Some(t), _) => text(t, src).to_string(),
                    (None, Some(r)) if r.kind() == "call" => r.child_by_field_name("function").map(|f| text(f, src)).filter(|f| short_name(f).starts_with(|c: char| c.is_uppercase())).unwrap_or("").to_string(),
                    _ => String::new(),
                };
                if !ty.is_empty() {
                    d.props.push((text(attr, src).to_string(), ty));
                }
            }
        }
    }
    Some(d)
}

fn js_type(lang: Language, n: Node, src: &[u8]) -> Option<TypeDecl> {
    let name = n.child_by_field_name("name")?;
    let kind = if n.kind() == "interface_declaration" { TypeKind::Interface } else { TypeKind::Class };
    let mut d = TypeDecl { name: text(name, src).to_string(), kind, line: name.start_position().row, is_abstract: n.kind() == "abstract_class_declaration", ..Default::default() };
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        match ch.kind() {
            "class_heritage" => {
                let mut hc = ch.walk();
                for h in ch.named_children(&mut hc) {
                    match h.kind() {
                        // JavaScript : `extends X` directement.
                        "identifier" | "member_expression" => d.supers.push((text(h, src).to_string(), Rel::Extends)),
                        "extends_clause" => {
                            if let Some(v) = h.child_by_field_name("value").filter(|v| matches!(v.kind(), "identifier" | "member_expression")) {
                                d.supers.push((text(v, src).to_string(), Rel::Extends));
                            }
                        }
                        "implements_clause" => {
                            let mut ic = h.walk();
                            for t in h.named_children(&mut ic) {
                                d.supers.push((text(t, src).to_string(), Rel::Implements));
                            }
                        }
                        _ => {}
                    }
                }
            }
            "extends_type_clause" => {
                let mut ec = ch.walk();
                for t in ch.named_children(&mut ec) {
                    d.supers.push((text(t, src).to_string(), Rel::Extends));
                }
            }
            _ => {}
        }
    }
    let Some(body) = n.child_by_field_name("body") else { return Some(d) };
    let mut bc = body.walk();
    for m in body.named_children(&mut bc) {
        match m.kind() {
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                let Some(nm) = m.child_by_field_name("name") else { continue };
                let is_abstract = m.kind() != "method_definition";
                d.methods.push(method_of(lang, m, nm, src, is_abstract, has_child(m, "static"), None));
            }
            "public_field_definition" | "property_signature" | "field_definition" => {
                let nm = m.child_by_field_name("name").or_else(|| m.child_by_field_name("property"));
                let ty = m.child_by_field_name("type").map(|t| text(t, src).trim_start_matches(':').trim().to_string());
                let ty = ty.or_else(|| m.child_by_field_name("value").filter(|v| v.kind() == "new_expression").and_then(|v| v.child_by_field_name("constructor")).map(|c| text(c, src).to_string()));
                if let (Some(nm), Some(ty)) = (nm, ty) {
                    d.props.push((text(nm, src).to_string(), ty));
                }
            }
            _ => {}
        }
    }
    Some(d)
}

// ---------------------------------------------------------------- hiérarchie du projet

/// Un type du projet, avec son fichier (relatif à la racine).
#[derive(Clone, Debug, PartialEq)]
pub struct TypeEntry {
    /// Partagé par les types du fichier.
    pub path: Arc<Path>,
    pub family: Family,
    /// Partagée avec l'index du fichier quand elle en vient (voir [`AsDecl`]).
    pub decl: Arc<TypeDecl>,
    /// Nom de méthode (clé) → rang dans `decl.methods`. Partagée d'une version de la
    /// hiérarchie à la suivante (mise à jour d'un fichier : voir [`Hierarchy::with_files`]).
    methods: Arc<HashMap<String, usize>>,
}

impl TypeEntry {
    fn new(path: Arc<Path>, family: Family, decl: Arc<TypeDecl>) -> Self {
        let methods = Arc::new(decl.methods.iter().enumerate().map(|(i, m)| (key(family, &m.name), i)).rev().collect());
        TypeEntry { path, family, decl, methods }
    }
}

impl TypeEntry {
    pub fn method(&self, name: &str) -> Option<&MethodDecl> {
        self.methods.get(&key(self.family, name)).map(|&i| &self.decl.methods[i])
    }

    pub fn prop(&self, name: &str) -> Option<&str> {
        let name = name.trim_start_matches('$');
        self.decl.props.iter().find(|(n, _)| n == name).map(|(_, t)| t.as_str())
    }
}

/// Clé d'un nom de type ou de méthode : nom court, en minuscules pour PHP.
pub fn key(family: Family, name: &str) -> String {
    let s = short_name(name);
    if family == Family::Php { s.to_ascii_lowercase() } else { s.to_string() }
}

/// Une déclaration de membre trouvée par `Hierarchy::member_decls`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemberDecl {
    Method(MethodTarget),
    /// Constante, cas d'énumération ou propriété : le type qui la déclare et la ligne du nom.
    Field { type_id: usize, line: usize },
}

/// Une méthode trouvée dans un autre type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MethodTarget {
    pub type_id: usize,
    pub method: usize,
}

/// Une marque d'héritage pour une ligne de la gouttière.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub line: usize,
    /// Méthode : redéfinit (false) ou implémente (true) une méthode parente.
    pub up: Option<bool>,
    /// Méthode redéfinie (false) ou implémentée (true) plus bas ; classe héritée (false) ou
    /// interface implémentée, trait utilisé (true).
    pub down: Option<bool>,
    /// Le type concerné, et la méthode (None : marque de classe).
    pub class: String,
    pub member: Option<String>,
    /// Les types parents visés par la marque du haut, et le nombre de cibles en bas.
    pub up_types: Vec<String>,
    pub down_n: usize,
}

/// Une déclaration de la structure d'un fichier, pour `marks` : classe ou méthode, nom,
/// ligne, classe contenante.
pub struct Item<'a> {
    pub is_class: bool,
    pub name: &'a str,
    pub line: usize,
    pub container: Option<&'a str>,
}

/// `PartialEq` : l'égalité de tout (essais : une mise à jour donne la même hiérarchie qu'une
/// construction complète).
#[derive(Default, Debug, PartialEq)]
pub struct Hierarchy {
    pub types: Vec<TypeEntry>,
    /// Partagées d'une version à la suivante tant que les types gardent leurs rangs, leurs noms
    /// et leurs parents (voir [`Hierarchy::with_files`]).
    by_key: Arc<HashMap<(Family, String), Vec<usize>>>,
    /// Clé d'un parent → ses enfants directs, avec le lien.
    subs: Arc<HashMap<(Family, String), Vec<(usize, Rel)>>>,
    /// Les noms des propriétés typées de tous les types, relevés à la première demande.
    prop_names: NameSet,
    /// Les clés des méthodes dont le type de retour est connu, de même.
    ret_names: NameSet,
}

/// Des noms tirés des types (voir [`Hierarchy::has_prop_name`], [`Hierarchy::has_ret_name`]),
/// relevés à la première demande : sans effet sur l'égalité.
#[derive(Default)]
struct NameSet(std::sync::OnceLock<rustc_hash::FxHashSet<Box<str>>>);

impl PartialEq for NameSet {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for NameSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NameSet")
    }
}

/// Les tables de noms de la hiérarchie : clé d'un type → ses rangs, clé d'un parent → ses
/// enfants directs.
type Maps = (HashMap<(Family, String), Vec<usize>>, HashMap<(Family, String), Vec<(usize, Rel)>>);

/// Ce qui, d'un type, compte pour les tables de noms : sa clé, et les clés de ses parents avec
/// leur lien (sans les vides ni lui-même).
fn shape(t: &TypeEntry) -> (String, Vec<(String, Rel)>) {
    let own = key(t.family, &t.decl.name);
    let supers = t.decl.supers.iter().map(|(s, rel)| (key(t.family, s), *rel)).filter(|(k, _)| !k.is_empty() && *k != own).collect();
    (own, supers)
}

fn maps(types: &[TypeEntry]) -> Maps {
    let (mut by_key, mut subs): Maps = Default::default();
    for (i, t) in types.iter().enumerate() {
        let (own, supers) = shape(t);
        by_key.entry((t.family, own)).or_insert_with(|| Vec::with_capacity(1)).push(i);
        for (k, rel) in supers {
            subs.entry((t.family, k)).or_insert_with(|| Vec::with_capacity(1)).push((i, rel));
        }
    }
    (by_key, subs)
}

/// Une déclaration de type à ranger dans la hiérarchie : celles de l'index sont partagées
/// (`Arc`), les autres copiées.
pub trait AsDecl {
    fn shared(&self) -> Arc<TypeDecl>;
}

impl AsDecl for TypeDecl {
    fn shared(&self) -> Arc<TypeDecl> {
        Arc::new(self.clone())
    }
}

impl AsDecl for Arc<TypeDecl> {
    fn shared(&self) -> Arc<TypeDecl> {
        self.clone()
    }
}

impl Hierarchy {
    pub fn build<'a, D: AsDecl + 'a>(files: impl IntoIterator<Item = (&'a Path, Family, &'a [D])>) -> Self {
        let mut types = Vec::new();
        for (path, family, decls) in files {
            if decls.is_empty() {
                continue;
            }
            let path: Arc<Path> = Arc::from(path);
            types.extend(decls.iter().map(|d| TypeEntry::new(path.clone(), family, d.shared())));
        }
        // Ordre stable (fichier, ligne) : les résultats ne dépendent pas de l'ordre des fichiers.
        types.sort_by(|a, b| a.path.cmp(&b.path).then(a.decl.line.cmp(&b.decl.line)));
        let (by_key, subs) = maps(&types);
        Hierarchy { types, by_key: Arc::new(by_key), subs: Arc::new(subs), prop_names: NameSet::default(), ret_names: NameSet::default() }
    }

    /// Une nouvelle hiérarchie : celle-ci avec les types de ces fichiers remplacés (une liste
    /// vide : fichier retiré, ou sans famille). Exactement ce que donnerait [`Self::build`] sur
    /// les fichiers ainsi changés, sans tout refaire : les types des autres fichiers sont
    /// repris (partagés), et les tables de noms aussi quand les types des fichiers changés
    /// gardent leurs rangs, leurs noms et leurs parents (une méthode modifiée, des lignes
    /// décalées : le cas de presque chaque enregistrement) ; sinon, seules les tables sont
    /// refaites, d'après les types (quelques ms pour un gros projet).
    pub fn with_files(&self, changed: &[(&Path, Option<Family>, &[Arc<TypeDecl>])]) -> Self {
        let mut changed: Vec<&(&Path, Option<Family>, &[Arc<TypeDecl>])> = changed.iter().collect();
        changed.sort_by(|a, b| a.0.cmp(b.0));
        changed.dedup_by(|a, b| a.0 == b.0);
        let mut types = Vec::with_capacity(self.types.len());
        let mut same_shape = true;
        let mut at = 0;
        for (path, family, decls) in changed {
            // Les types d'un fichier se suivent (triés par fichier puis ligne).
            let start = at + self.types[at..].partition_point(|t| &*t.path < *path);
            let end = start + self.types[start..].partition_point(|t| &*t.path == *path);
            types.extend_from_slice(&self.types[at..start]);
            let first = types.len();
            if let Some(family) = family.filter(|_| !decls.is_empty()) {
                let shared: Arc<Path> = Arc::from(*path);
                types.extend(decls.iter().map(|d| TypeEntry::new(shared.clone(), family, d.clone())));
                types[first..].sort_by(|a, b| a.decl.line.cmp(&b.decl.line));
            }
            let (old, new) = (&self.types[start..end], &types[first..]);
            same_shape &= old.len() == new.len() && old.iter().zip(new).all(|(a, b)| a.family == b.family && shape(a) == shape(b));
            at = end;
        }
        types.extend_from_slice(&self.types[at..]);
        if same_shape {
            return Hierarchy { types, by_key: self.by_key.clone(), subs: self.subs.clone(), prop_names: NameSet::default(), ret_names: NameSet::default() };
        }
        let (by_key, subs) = maps(&types);
        Hierarchy { types, by_key: Arc::new(by_key), subs: Arc::new(subs), prop_names: NameSet::default(), ret_names: NameSet::default() }
    }

    /// Les types de ce nom.
    pub fn find(&self, family: Family, name: &str) -> &[usize] {
        self.by_key.get(&(family, key(family, name))).map_or(&[], |v| v.as_slice())
    }

    /// Le type de ce nom, celui du fichier `prefer` d'abord.
    pub fn find_one(&self, family: Family, name: &str, prefer: Option<&Path>) -> Option<usize> {
        let all = self.find(family, name);
        all.iter().copied().find(|&i| Some(&*self.types[i].path) == prefer).or_else(|| all.first().copied())
    }

    /// Les types de ce nom : ceux du fichier `prefer` seuls s'il y en a (la classe du fichier
    /// courant), sinon tous (des copies dans d'autres dossiers : une liste de choix).
    pub fn find_preferring(&self, family: Family, name: &str, prefer: Option<&Path>) -> Vec<usize> {
        let all = self.find(family, name);
        let here: Vec<usize> = all.iter().copied().filter(|&i| Some(&*self.types[i].path) == prefer).collect();
        if here.is_empty() { all.to_vec() } else { here }
    }

    /// Les déclarations que `classe::nom` atteint (ou `$x->nom`, `$x` de cette classe), une
    /// par type de ce nom (voir `find_preferring`) : c'est la classe nommée qui décide, jamais
    /// un membre homonyme d'une autre classe (celle du fichier courant, par exemple). `call` :
    /// un appel, la méthode d'abord ; sinon la constante ou la propriété d'abord, dans le type
    /// puis ses ancêtres.
    pub fn member_decls(&self, family: Family, class: &str, name: &str, call: bool, prefer: Option<&Path>) -> Vec<MemberDecl> {
        let name = name.trim_start_matches('$');
        let mut out = Vec::new();
        for id in self.find_preferring(family, class, prefer) {
            let method = self.resolve_method(id, name).map(MemberDecl::Method);
            let field = || {
                std::iter::once(id).chain(self.ancestors(id)).find_map(|t| {
                    let f = &self.types[t].decl.fields;
                    // Constantes et propriétés gardent leur casse (en PHP, seules les classes,
                    // fonctions et méthodes l'ignorent).
                    f.iter().find(|(n, _)| n == name).map(|&(_, line)| MemberDecl::Field { type_id: t, line })
                })
            };
            let found = if call { method.or_else(field) } else { field().or(method) };
            if let Some(d) = found
                && !out.contains(&d)
            {
                out.push(d);
            }
        }
        out
    }

    /// Parents directs (tous les types qui portent chaque nom).
    pub fn supers(&self, id: usize) -> Vec<(usize, Rel)> {
        let t = &self.types[id];
        let mut out = Vec::new();
        // Ensemble à part : des centaines de classes du même nom (une par espace de noms)
        // rendaient le dédoublonnage quadratique, à chaque pas de `ancestors`.
        let mut seen: HashSet<usize> = HashSet::new();
        for (s, rel) in &t.decl.supers {
            for &p in self.find(t.family, s) {
                if p != id && seen.insert(p) {
                    out.push((p, *rel));
                }
            }
        }
        out
    }

    /// Enfants directs.
    pub fn subs(&self, id: usize) -> Vec<(usize, Rel)> {
        let t = &self.types[id];
        let mut out: Vec<(usize, Rel)> = self.subs.get(&(t.family, key(t.family, &t.decl.name))).cloned().unwrap_or_default();
        out.retain(|(x, _)| *x != id);
        out
    }

    /// Un type du projet a-t-il une propriété de ce nom dont le type est connu ? Sinon,
    /// inutile de la chercher dans les ancêtres de chaque type d'un nom (des centaines de
    /// parcours pour une propriété Python posée hors de `__init__`, presque toujours).
    pub fn has_prop_name(&self, name: &str) -> bool {
        let names = self.prop_names.0.get_or_init(|| self.types.iter().flat_map(|t| t.decl.props.iter()).filter(|(_, ty)| !ty.is_empty()).map(|(n, _)| n.as_str().into()).collect());
        names.contains(name.trim_start_matches('$'))
    }

    /// Un type du projet a-t-il une méthode de ce nom dont le type de retour est connu ? Sinon,
    /// aucune méthode de ce nom n'a de retour à donner, quel que soit le type qui la reçoit
    /// (Python sans annotations : presque toutes).
    pub fn has_ret_name(&self, family: Family, name: &str) -> bool {
        let names = self.ret_names.0.get_or_init(|| self.types.iter().flat_map(|t| t.decl.methods.iter().filter(|m| !m.ret.is_empty()).map(|m| key(t.family, &m.name).into())).collect());
        names.contains(key(family, name).as_str())
    }

    /// Tous les ancêtres, les plus proches d'abord.
    pub fn ancestors(&self, id: usize) -> Vec<usize> {
        self.walk(id, |i, out| {
            let t = &self.types[i];
            for (s, _) in &t.decl.supers {
                out.push(self.find(t.family, s));
            }
        })
    }

    /// Tous les descendants, les plus proches d'abord.
    pub fn descendants(&self, id: usize) -> Vec<usize> {
        self.walk(id, |i, out| {
            let t = &self.types[i];
            if let Some(l) = self.subs.get(&(t.family, key(t.family, &t.decl.name))) {
                out.push(l);
            }
        })
    }

    /// Le parcours en largeur de `ancestors` et `descendants` : les voisins de chaque type sont
    /// les listes que `groups` donne (parents, enfants : par nom, partagées par tous les types
    /// de ce nom), sans le type lui-même ni les doublons ; un type paraît à sa première place,
    /// 5001 au plus.
    ///
    /// Les mêmes réponses que la file de tous les voisins, dédoublonnée à la sortie (la manière
    /// d'avant, gardée par les essais), sans ses répétitions : un type n'y entre qu'une fois, et
    /// une liste déjà versée ne l'est plus (tous ses types y sont déjà entrés, sauf celui qui
    /// l'a versée, déjà vu). Des centaines de classes Python du même nom (`Model`, `Meta`,
    /// `TestCase` dans Django) versaient chacune les centaines d'autres à chaque pas : un
    /// dixième de seconde par appel, à chaque type demandé par l'inférence.
    fn walk<'s, T: Walked + 's>(&'s self, id: usize, groups: impl Fn(usize, &mut Vec<&'s [T]>)) -> Vec<usize> {
        let mut seen: rustc_hash::FxHashSet<usize> = rustc_hash::FxHashSet::default();
        seen.insert(id);
        let mut poured: rustc_hash::FxHashSet<*const T> = rustc_hash::FxHashSet::default();
        let mut out = Vec::new();
        let mut todo: VecDeque<usize> = VecDeque::new();
        let mut lists = Vec::new();
        let mut expand = |i: usize, todo: &mut VecDeque<usize>, seen: &mut rustc_hash::FxHashSet<usize>| {
            lists.clear();
            groups(i, &mut lists);
            for l in lists.iter() {
                if l.is_empty() || !poured.insert(l.as_ptr()) {
                    continue;
                }
                todo.extend(l.iter().map(|x| x.id()).filter(|&x| seen.insert(x)));
            }
        };
        expand(id, &mut todo, &mut seen);
        while let Some(i) = todo.pop_front() {
            if out.len() > 5000 {
                break;
            }
            out.push(i);
            expand(i, &mut todo, &mut seen);
        }
        out
    }

    /// Le parcours d'avant (essais) : la file de tous les voisins, dédoublonnée à la sortie.
    #[cfg(test)]
    fn walk_naive(&self, id: usize, next: impl Fn(usize) -> Vec<usize>) -> Vec<usize> {
        let mut seen: HashSet<usize> = HashSet::from([id]);
        let mut out = Vec::new();
        let mut todo: VecDeque<usize> = next(id).into();
        while let Some(i) = todo.pop_front() {
            if !seen.insert(i) || out.len() > 5000 {
                continue;
            }
            out.push(i);
            todo.extend(next(i));
        }
        out
    }

    fn target(&self, type_id: usize, name: &str) -> Option<MethodTarget> {
        let t = &self.types[type_id];
        t.methods.get(&key(t.family, name)).map(|&method| MethodTarget { type_id, method })
    }

    pub fn method_decl(&self, m: MethodTarget) -> &MethodDecl {
        &self.types[m.type_id].decl.methods[m.method]
    }

    /// La méthode telle qu'un appel sur ce type la trouve : le type même, sinon l'ancêtre le
    /// plus proche qui la déclare.
    pub fn resolve_method(&self, id: usize, name: &str) -> Option<MethodTarget> {
        self.target(id, name).or_else(|| self.ancestors(id).into_iter().find_map(|a| self.target(a, name)))
    }

    /// Les méthodes parentes de `name` dans `id` : sur chaque branche, la plus proche.
    ///
    /// Comme `walk`, un type n'entre qu'une fois dans la file, et une liste de parents déjà
    /// versée ne l'est plus : les mêmes réponses que la file de tous les parents, dédoublonnée
    /// à la sortie (`super_methods_naive`, essais).
    pub fn super_methods(&self, id: usize, name: &str) -> Vec<MethodTarget> {
        let mut out = Vec::new();
        let mut queued: rustc_hash::FxHashSet<usize> = rustc_hash::FxHashSet::default();
        queued.insert(id);
        let mut poured: rustc_hash::FxHashSet<*const usize> = rustc_hash::FxHashSet::default();
        let mut todo: VecDeque<usize> = VecDeque::new();
        let mut expand = |i: usize, todo: &mut VecDeque<usize>| {
            let t = &self.types[i];
            for (s, _) in &t.decl.supers {
                let l = self.find(t.family, s);
                if !l.is_empty() && poured.insert(l.as_ptr()) {
                    todo.extend(l.iter().copied().filter(|&x| queued.insert(x)));
                }
            }
        };
        expand(id, &mut todo);
        // Les types sortis de la file, `id` compris.
        let mut seen = 1;
        while let Some(i) = todo.pop_front() {
            seen += 1;
            if seen > 5000 {
                break;
            }
            match self.target(i, name) {
                Some(m) => out.push(m),
                None => expand(i, &mut todo),
            }
        }
        out
    }

    /// `super_methods` d'avant (essais).
    #[cfg(test)]
    fn super_methods_naive(&self, id: usize, name: &str) -> Vec<MethodTarget> {
        let mut out = Vec::new();
        let mut seen: HashSet<usize> = HashSet::from([id]);
        let mut todo: VecDeque<usize> = self.supers(id).into_iter().map(|x| x.0).collect();
        while let Some(i) = todo.pop_front() {
            if !seen.insert(i) || seen.len() > 5000 {
                continue;
            }
            match self.target(i, name) {
                Some(m) => out.push(m),
                None => todo.extend(self.supers(i).into_iter().map(|x| x.0)),
            }
        }
        out
    }

    /// Les redéfinitions de `name` dans tous les descendants de `id`.
    pub fn sub_methods(&self, id: usize, name: &str) -> Vec<MethodTarget> {
        self.descendants(id).into_iter().filter_map(|d| self.target(d, name)).collect()
    }

    /// La méthode est-elle à implémenter (interface, abstraite) ?
    pub fn is_abstract(&self, m: MethodTarget) -> bool {
        let t = &self.types[m.type_id];
        t.decl.kind == TypeKind::Interface || t.decl.methods[m.method].is_abstract
    }

    /// Marques d'héritage des déclarations d'un fichier (`path`, relatif).
    pub fn marks(&self, family: Family, path: Option<&Path>, items: &[Item]) -> Vec<Mark> {
        let mut out = Vec::new();
        let mut desc_cache: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut member_cache: HashMap<(usize, &str), (Vec<MethodTarget>, usize)> = HashMap::new();
        for it in items {
            if it.is_class {
                let Some(id) = self.find_one(family, it.name, path) else { continue };
                let subs = self.subs(id);
                if subs.is_empty() {
                    continue;
                }
                let k = self.types[id].decl.kind;
                let down = Some(matches!(k, TypeKind::Interface | TypeKind::Trait));
                let down_n = desc_cache.entry(id).or_insert_with(|| self.descendants(id)).len();
                out.push(Mark { line: it.line, up: None, down, class: it.name.to_string(), member: None, up_types: Vec::new(), down_n });
                continue;
            }
            let Some(class) = it.container else { continue };
            let Some(id) = self.find_one(family, class, path) else { continue };
            // Constructeurs : pas de marque (IntelliJ n'en met pas non plus sur __construct).
            // Même classe, même nom (fichier généré, classes homonymes) : calculé une fois.
            let (ups, down_n) = member_cache
                .entry((id, it.name))
                .or_insert_with(|| {
                    let desc = desc_cache.entry(id).or_insert_with(|| self.descendants(id));
                    (self.super_methods(id, it.name), desc.iter().filter(|&&d| self.target(d, it.name).is_some()).count())
                })
                .clone();
            let up = if ups.is_empty() { None } else { Some(ups.iter().all(|&m| self.is_abstract(m))) };
            let own_abstract = self.target(id, it.name).is_some_and(|m| self.is_abstract(m));
            let down = (down_n > 0).then_some(own_abstract);
            if up.is_some() || down.is_some() {
                let up_types = ups.iter().map(|m| self.types[m.type_id].decl.name.clone()).collect();
                out.push(Mark { line: it.line, up, down, class: class.to_string(), member: Some(it.name.to_string()), up_types, down_n });
            }
        }
        out
    }
}

/// Un élément des listes de voisins de `Hierarchy::walk` : un type, avec son lien ou non.
trait Walked {
    fn id(&self) -> usize;
}

impl Walked for usize {
    fn id(&self) -> usize {
        *self
    }
}

impl Walked for (usize, Rel) {
    fn id(&self) -> usize {
        self.0
    }
}

/// Ce que l'inférence de types demande au projet, vu depuis la hiérarchie et les signatures
/// des fonctions (`fn_ret`).
pub struct ProjectTypes<'a> {
    pub h: &'a Hierarchy,
    pub family: Family,
    pub fn_ret: &'a dyn Fn(&str) -> Option<String>,
}

impl crate::typeinfer::Types for ProjectTypes<'_> {
    fn method_ret(&self, class: &str, method: &str) -> Option<String> {
        // Aucune méthode de ce nom n'a de type de retour : aucune réponse, sans parcourir les
        // ancêtres de chaque type du nom (202 classes Migration dans Django : des millisecondes
        // par demande).
        if !self.h.has_ret_name(self.family, method) {
            return None;
        }
        self.h.find(self.family, class).iter().find_map(|&id| self.h.resolve_method(id, method).map(|m| self.h.method_decl(m).ret.clone()).filter(|r| !r.is_empty()))
    }

    fn prop_type(&self, class: &str, prop: &str) -> Option<String> {
        // Aucun type n'en a de ce nom : aucune réponse, sans parcourir les ancêtres.
        if !self.h.has_prop_name(prop) {
            return None;
        }
        self.h.find(self.family, class).iter().find_map(|&id| {
            std::iter::once(id).chain(self.h.ancestors(id)).find_map(|t| self.h.types[t].prop(prop).filter(|p| !p.is_empty()).map(str::to_string))
        })
    }

    fn function_ret(&self, name: &str) -> Option<String> {
        (self.fn_ret)(name)
    }

    fn parent_of(&self, class: &str) -> Option<String> {
        self.h.find(self.family, class).iter().find_map(|&id| self.h.types[id].decl.supers.iter().find(|s| s.1 == Rel::Extends).map(|s| short_name(&s.0).to_string()))
    }

    fn is_class(&self, name: &str) -> bool {
        !self.h.find(self.family, name).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn decls(lang: Language, src: &str) -> Vec<TypeDecl> {
        let rope = ropey::Rope::from_str(src);
        let s = crate::syntax::Syntax::new(lang, &rope).unwrap();
        type_decls(lang, s.tree().unwrap().root_node(), src.as_bytes())
    }

    const PHP: &str = "<?php
interface Shape { function area(): float; }
abstract class Base implements Shape {
    use Logs;
    /** @var Repo */
    protected $repo;
    public function __construct(private Clock $clock) {}
    abstract protected function name(): string;
    public function describe(): ?Text { return null; }
}
trait Logs { function log() {} }
class Circle extends Base {
    function area(): float { return 1.0; }
    function name(): string { return 'c'; }
    function log() {}
}
final class Ring extends Circle { function area(): float { return 2.0; } }
";

    #[test]
    fn php_declarations() {
        let d = decls(Language::Php, PHP);
        let names: Vec<&str> = d.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["Shape", "Base", "Logs", "Circle", "Ring"]);
        let base = &d[1];
        assert!(base.is_abstract);
        assert_eq!(base.supers, vec![("Shape".to_string(), Rel::Implements), ("Logs".to_string(), Rel::Uses)]);
        assert_eq!(base.props, vec![("repo".to_string(), "Repo".to_string()), ("clock".to_string(), "Clock".to_string())]);
        let describe = base.methods.iter().find(|m| m.name == "describe").unwrap();
        assert_eq!(describe.ret, "?Text");
        assert_eq!(describe.line, 8);
        assert!(base.methods.iter().find(|m| m.name == "name").unwrap().is_abstract);
        assert_eq!(d[0].kind, TypeKind::Interface);
        assert!(d[0].methods[0].is_abstract);
    }

    fn php_hierarchy() -> Hierarchy {
        let d = decls(Language::Php, PHP);
        let p = PathBuf::from("a.php");
        Hierarchy::build([(p.as_path(), Family::Php, d.as_slice())])
    }

    #[test]
    fn ancestors_descendants_and_methods() {
        let h = php_hierarchy();
        let id = |n: &str| h.find(Family::Php, n)[0];
        let names = |v: Vec<usize>| v.into_iter().map(|i| h.types[i].decl.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(h.ancestors(id("ring"))), ["Circle", "Base", "Shape", "Logs"]);
        assert_eq!(names(h.descendants(id("Shape"))), ["Base", "Circle", "Ring"]);
        // Circle::area implémente Shape::area (à travers Base) ; Ring::area redéfinit Circle::area.
        let up = h.super_methods(id("Circle"), "AREA");
        assert_eq!(up.len(), 1);
        assert_eq!(h.types[up[0].type_id].decl.name, "Shape");
        assert!(h.is_abstract(up[0]));
        let up = h.super_methods(id("Ring"), "area");
        assert_eq!(h.types[up[0].type_id].decl.name, "Circle");
        assert!(!h.is_abstract(up[0]));
        let down: Vec<String> = h.sub_methods(id("Shape"), "area").into_iter().map(|m| h.types[m.type_id].decl.name.clone()).collect();
        assert_eq!(down, ["Circle", "Ring"]);
        // Une méthode de trait redéfinie dans une classe qui hérite de celle qui l'utilise.
        assert_eq!(h.types[h.super_methods(id("Circle"), "log")[0].type_id].decl.name, "Logs");
        assert_eq!(h.types[h.resolve_method(id("Ring"), "describe").unwrap().type_id].decl.name, "Base");
    }

    #[test]
    fn gutter_marks() {
        let h = php_hierarchy();
        let items = [
            Item { is_class: true, name: "Shape", line: 1, container: None },
            Item { is_class: false, name: "area", line: 1, container: Some("Shape") },
            Item { is_class: false, name: "name", line: 7, container: Some("Base") },
            Item { is_class: false, name: "area", line: 12, container: Some("Circle") },
            Item { is_class: false, name: "name", line: 13, container: Some("Circle") },
            Item { is_class: false, name: "area", line: 16, container: Some("Ring") },
            Item { is_class: true, name: "Ring", line: 16, container: None },
        ];
        let m = h.marks(Family::Php, Some(Path::new("a.php")), &items);
        let at = |line: usize, member: bool| m.iter().find(|x| x.line == line && x.member.is_some() == member).map(|x| (x.up, x.down));
        assert_eq!(at(1, false), Some((None, Some(true))));
        assert_eq!(at(1, true), Some((None, Some(true))));
        assert_eq!(at(7, true), Some((None, Some(true))));
        assert_eq!(at(12, true), Some((Some(true), Some(false))));
        assert_eq!(at(13, true), Some((Some(true), None)));
        assert_eq!(at(16, true), Some((Some(false), None)));
        assert_eq!(at(16, false), None);
    }

    #[test]
    fn python_and_typescript() {
        let py = decls(Language::Python, "class A(Base, mod.Mixin, metaclass=M):\n    x: Foo = None\n    @abstractmethod\n    def run(self) -> Bar:\n        pass\n    def __init__(self):\n        self.repo = Repo()\n");
        assert_eq!(py[0].supers, vec![("Base".to_string(), Rel::Extends), ("mod.Mixin".to_string(), Rel::Extends)]);
        assert!(py[0].methods[0].is_abstract);
        assert_eq!(py[0].methods[0].ret, "Bar");
        assert_eq!(py[0].props, vec![("x".to_string(), "Foo".to_string()), ("repo".to_string(), "Repo".to_string())]);
        let ts = decls(Language::TypeScript, "abstract class A extends B implements I, J<T> {\n private x: Foo;\n abstract m(a: Foo): Bar;\n n() {}\n}\ninterface I extends K { f(): void; }\n");
        assert_eq!(ts[0].supers, vec![("B".to_string(), Rel::Extends), ("I".to_string(), Rel::Implements), ("J<T>".to_string(), Rel::Implements)]);
        assert!(ts[0].is_abstract && ts[0].methods[0].is_abstract && !ts[0].methods[1].is_abstract);
        assert_eq!(ts[0].props, vec![("x".to_string(), "Foo".to_string())]);
        assert_eq!(ts[1].kind, TypeKind::Interface);
        assert_eq!(ts[1].supers, vec![("K".to_string(), Rel::Extends)]);
        let js = decls(Language::JavaScript, "class A extends B { m() {} static s() {} }\n");
        assert_eq!(js[0].supers, vec![("B".to_string(), Rel::Extends)]);
        assert!(js[0].methods[1].is_static);
    }

    /// Des classes Python du même nom par dizaines (`Model`, `Meta(Parent.Meta)` qui se nomme
    /// lui-même pour parent, `TestCase`), des cycles, plusieurs parents : ancêtres et
    /// descendants de chaque type, les mêmes, dans le même ordre, que par la file d'avant.
    #[test]
    fn walk_same_as_naive() {
        let mut files: Vec<(PathBuf, Vec<TypeDecl>)> = Vec::new();
        for i in 0..40 {
            let mut src = String::from("from django.db import models\nfrom django.test import TestCase\n");
            src.push_str("class Model(models.Model):\n    class Meta:\n        abstract = True\n");
            src.push_str(&format!("class Author{}(Model, mod.Mixin{}):\n    class Meta(Model.Meta):\n        pass\n    def save(self):\n        pass\n", i % 7, i % 3));
            src.push_str(&format!("class TestCase(TestCase):\n    pass\nclass Tests{i}(TestCase, Author{}):\n    def test(self):\n        pass\n", i % 5));
            src.push_str(&format!("class Mixin{}(Tests{}):\n    pass\nclass Loop{i}(Loop{}):\n    pass\n", i % 3, (i + 1) % 40, (i + 1) % 40));
            files.push((PathBuf::from(format!("m{i}.py")), decls(Language::Python, &src)));
        }
        let h = Hierarchy::build(files.iter().map(|(p, d)| (p.as_path(), Family::Python, d.as_slice())));
        assert!(h.types.len() > 200);
        let mut long = 0;
        for id in 0..h.types.len() {
            let up = h.ancestors(id);
            assert_eq!(up, h.walk_naive(id, |i| h.supers(i).into_iter().map(|x| x.0).collect()), "ancêtres de {id}");
            assert_eq!(h.descendants(id), h.walk_naive(id, |i| h.subs(i).into_iter().map(|x| x.0).collect()), "descendants de {id}");
            for m in ["test", "save", "absent"] {
                assert_eq!(h.super_methods(id, m), h.super_methods_naive(id, m), "{m} de {id}");
            }
            long = long.max(up.len());
        }
        assert!(long > 100, "{long}");
    }

    /// Banc : ancêtres et descendants de chaque type d'un dossier, comparés à la file d'avant.
    ///
    ///   TENET_DIR=<dossier> cargo test --profile fast -p tenet-core --lib walk_same_on_project -- --ignored --nocapture
    #[test]
    #[ignore]
    fn walk_same_on_project() {
        use rayon::prelude::*;
        let Some(dir) = std::env::var_os("TENET_DIR") else { return };
        let mut files = Vec::new();
        let mut stack = vec![PathBuf::from(dir)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if Family::of(Language::from_path(&p)).is_some() {
                    files.push(p);
                }
            }
        }
        let decls: Vec<(PathBuf, Family, Vec<TypeDecl>)> = files
            .par_iter()
            .filter_map(|p| {
                let src = std::fs::read_to_string(p).ok().filter(|s| s.len() <= 3 << 20)?;
                let lang = Language::from_path(p);
                Some((p.clone(), Family::of(lang)?, decls(lang, &src)))
            })
            .collect();
        let h = Hierarchy::build(decls.iter().map(|(p, f, d)| (p.as_path(), *f, d.as_slice())));
        let n: usize = (0..h.types.len())
            .into_par_iter()
            .map(|id| {
                let up = h.ancestors(id);
                assert_eq!(up, h.walk_naive(id, |i| h.supers(i).into_iter().map(|x| x.0).collect()), "ancêtres de {id}");
                let down = h.descendants(id);
                assert_eq!(down, h.walk_naive(id, |i| h.subs(i).into_iter().map(|x| x.0).collect()), "descendants de {id}");
                for m in h.types[id].decl.methods.iter().map(|m| m.name.as_str()).chain(["absent"]) {
                    assert_eq!(h.super_methods(id, m), h.super_methods_naive(id, m), "{m} de {id}");
                }
                up.len() + down.len()
            })
            .sum();
        eprintln!("{} types, {n} ancêtres et descendants : les mêmes", h.types.len());
    }

    /// `type_decls` d'avant : tout l'arbre parcouru, le type de retour de chaque méthode
    /// refait.
    fn type_decls_naive(lang: Language, root: Node, src: &[u8]) -> Vec<TypeDecl> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            let decl = match (lang, n.kind()) {
                (Language::Python, "class_definition") => py_type(n, src, None),
                _ => None,
            };
            if let Some(d) = decl {
                out.push(d);
            }
            let mut c = n.walk();
            stack.extend(n.named_children(&mut c).filter(|ch| !matches!(ch.kind(), "comment" | "string" | "encapsed_string")));
        }
        out.sort_by_key(|d| d.line);
        out
    }

    /// Python : les classes trouvées sans parcourir les sous-arbres sans le mot `class`, les
    /// types de retour repris des signatures, sont celles d'avant : classes imbriquées dans des
    /// fonctions, décorées, deux sur une ligne, le mot dans une chaîne, un commentaire, un nom,
    /// fichiers coupés.
    #[test]
    fn python_type_decls_same_as_naive() {
        let py = "# class Commentee:\n@dataclass\nclass A(B, metaclass=M):\n    x: Foo = None\n    s = 'class S: pass'\n    @abstractmethod\n    def run(self) -> Bar:\n        \"\"\"Run.\n\n        Returns:\n            Baz: un baz.\n        \"\"\"\n        class Local(A):\n            def l(self) -> 'Local':\n                pass\n        return Local\n    def __init__(self):\n        self.repo = Repo()\n        self.classe = 1\ndef f():\n    def g():\n        class Deep(Protocol):\n            def d(self): ...\n    subclass = 1\nclass X: pass\nif x: \n    class Y(X): pass\nclass\n";
        let mut cases: Vec<String> = vec![py.to_string()];
        cases.extend((1..py.len()).step_by(3).filter(|&c| py.is_char_boundary(c)).map(|c| py[..c].to_string()));
        for src in &cases {
            let rope = ropey::Rope::from_str(src);
            let s = crate::syntax::Syntax::new(Language::Python, &rope).unwrap();
            let root = s.tree().unwrap().root_node();
            let want = format!("{:?}", type_decls_naive(Language::Python, root, src.as_bytes()));
            assert_eq!(format!("{:?}", type_decls(Language::Python, root, src.as_bytes())), want, "{src}");
            let (_, rets) = crate::signature::signatures_in_rets(Language::Python, root, src.as_bytes());
            assert_eq!(format!("{:?}", type_decls_with(Language::Python, root, src.as_bytes(), Some(&rets))), want, "{src}");
        }
        assert_eq!(decls(Language::Python, py).iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["A", "Local", "Deep", "X", "Y"]);
    }

    /// Le type d'une propriété : le même qu'en parcourant les ancêtres de chaque type du nom,
    /// que le nom soit celui d'une propriété typée du projet ou non (PHP avec ou sans `$`,
    /// propriété sans type avant une autre du même nom).
    #[test]
    fn prop_type_same_as_naive() {
        use crate::typeinfer::Types;
        let py = decls(Language::Python, "class Base:\n    repo: Repo = None\n    def __init__(self):\n        self.items = Items()\n        self.n = 1\nclass Child(Base):\n    other: 'Other'\nclass Child(Unknown):\n    pass\n");
        let php = decls(Language::Php, "<?php\nclass P { /** @var Repo */ protected $repo; private Clock $clock; }\nclass Q extends P { public $plain; }\n");
        let (a, b) = (PathBuf::from("a.py"), PathBuf::from("b.php"));
        let h = Hierarchy::build([(a.as_path(), Family::Python, py.as_slice()), (b.as_path(), Family::Php, php.as_slice())]);
        let none = |_: &str| None;
        for family in [Family::Python, Family::Php] {
            let t = ProjectTypes { h: &h, family, fn_ret: &none };
            for class in ["Base", "Child", "P", "Q", "Missing"] {
                for prop in ["repo", "$repo", "items", "n", "other", "clock", "$clock", "plain", "$plain", "absent", ""] {
                    let naive = h.find(family, class).iter().find_map(|&id| std::iter::once(id).chain(h.ancestors(id)).find_map(|x| h.types[x].prop(prop).filter(|p| !p.is_empty()).map(str::to_string)));
                    assert_eq!(t.prop_type(class, prop), naive, "{family:?} {class} {prop}");
                }
            }
        }
        assert_eq!(ProjectTypes { h: &h, family: Family::Python, fn_ret: &none }.prop_type("Child", "items"), Some("Items".into()));
        assert!(!h.has_prop_name("absent") && h.has_prop_name("repo"));
    }

    /// Le retour d'une méthode : le même qu'en résolvant la méthode sur chaque type du nom, que
    /// le nom soit celui d'une méthode au retour connu ou non (casse PHP, méthode sans type de
    /// retour d'un côté, avec de l'autre, héritée).
    #[test]
    fn method_ret_same_as_naive() {
        use crate::typeinfer::Types;
        let py = decls(Language::Python, "class Base:\n    def run(self) -> Repo:\n        pass\n    def go(self):\n        pass\nclass Child(Base):\n    def go(self) -> 'Child':\n        pass\nclass Child(Other):\n    def run(self):\n        pass\n");
        let php = decls(Language::Php, "<?php\nclass P { function Find(): Repo {} function plain() {} /** @return Clock */ function clock() {} }\nclass Q extends P { function find() {} }\n");
        let (a, b) = (PathBuf::from("a.py"), PathBuf::from("b.php"));
        let h = Hierarchy::build([(a.as_path(), Family::Python, py.as_slice()), (b.as_path(), Family::Php, php.as_slice())]);
        let none = |_: &str| None;
        for family in [Family::Python, Family::Php] {
            let t = ProjectTypes { h: &h, family, fn_ret: &none };
            for class in ["Base", "Child", "P", "Q", "Missing"] {
                for m in ["run", "go", "Run", "find", "FIND", "Find", "plain", "clock", "absent", "", "ns\\Find"] {
                    let naive = h.find(family, class).iter().find_map(|&id| h.resolve_method(id, m).map(|x| h.method_decl(x).ret.clone()).filter(|r| !r.is_empty()));
                    assert_eq!(t.method_ret(class, m), naive, "{family:?} {class} {m}");
                }
            }
        }
        assert_eq!(ProjectTypes { h: &h, family: Family::Php, fn_ret: &none }.method_ret("Q", "clock"), Some("Clock".into()));
    }

    /// Plus de 5001 ancêtres : le parcours s'arrête au même endroit.
    #[test]
    fn walk_cap_same_as_naive() {
        let mut src = String::new();
        for i in 0..5100 {
            src.push_str(&format!("class C{i}(C{}, Shared):\n    pass\nclass Shared(C{}):\n    pass\n", i + 1, (i * 7) % 5100));
        }
        let d = decls(Language::Python, &src);
        let p = PathBuf::from("big.py");
        let h = Hierarchy::build([(p.as_path(), Family::Python, d.as_slice())]);
        for id in [0, 1, 2, 5000, h.types.len() - 1] {
            let up = h.ancestors(id);
            assert_eq!(up, h.walk_naive(id, |i| h.supers(i).into_iter().map(|x| x.0).collect()));
            assert_eq!(h.descendants(id), h.walk_naive(id, |i| h.subs(i).into_iter().map(|x| x.0).collect()));
            assert_eq!(h.super_methods(id, "absent"), h.super_methods_naive(id, "absent"));
        }
        assert_eq!(h.ancestors(0).len(), 5001);
    }

    #[test]
    fn type_names() {
        assert_eq!(class_of_type("?\\App\\Foo"), Some("Foo".into()));
        assert_eq!(class_of_type("null|Foo"), Some("Foo".into()));
        assert_eq!(class_of_type("int|string"), None);
        assert_eq!(class_of_type("static"), Some("static".into()));
        assert_eq!(element_type("Foo[]"), Some("Foo".into()));
        assert_eq!(element_type("array<int, Foo>"), Some("Foo".into()));
        assert_eq!(element_type("List[Foo]"), Some("Foo".into()));
        // Une forme de tableau coupée aux `|` : un morceau qui ferme avant d'ouvrir (paniquait).
        let _ = element_type("(A|array{1?: int-mask-of<A::X|A::Y>, 2?: list<string|B>})[]");
        assert_eq!(doc_var("/** @var Foo $x */"), Some(("Foo".into(), Some("x".into()))));
        assert_eq!(doc_var("/** @var Foo */"), Some(("Foo".into(), None)));
    }

    /// `search::where(...)` dans `class clients`, qui a aussi une méthode `where` : c'est
    /// `search::where` qui est visée (noms en minuscules, sans espace de noms, casse libre).
    #[test]
    fn static_call_targets_the_named_class() {
        const SEARCH: &str = "<?php
class search {
    const LIMIT = 10;
    public static $cache = [];
    public static function where(string $key, $q) { return ''; }
}
";
        const CLIENTS: &str = "<?php
class clients extends form {
    const LIMIT = 5;
    public static $cache = [];
    public function where(): string {
        return search::where('clients_nom', explode(',', $x));
    }
    function f() {
        $a = Search::where(1, 2);
        $b = search::LIMIT;
        $c = search::$cache;
        $d = self::where();
        $e = $this->where();
        $f = static::LIMIT;
        $g = SEARCH::where(3, 4);
        $h = search::INHERITED;
    }
}
class form { const INHERITED = 1; }
";
        let parse = |src: &str| {
            let rope = ropey::Rope::from_str(src);
            crate::syntax::Syntax::new(Language::Php, &rope).unwrap()
        };
        let (ps, pc) = (parse(SEARCH), parse(CLIENTS));
        let ds = type_decls(Language::Php, ps.tree().unwrap().root_node(), SEARCH.as_bytes());
        let dc = type_decls(Language::Php, pc.tree().unwrap().root_node(), CLIENTS.as_bytes());
        // Les copies d'un autre dossier ne s'imposent pas : la liste de choix les montre.
        let (a, b, copy) = (PathBuf::from("classes/search.php"), PathBuf::from("classes/clients.php"), PathBuf::from("files-en/clients.php"));
        let h = Hierarchy::build([(a.as_path(), Family::Php, ds.as_slice()), (b.as_path(), Family::Php, dc.as_slice()), (copy.as_path(), Family::Php, dc.as_slice())]);
        let none = |_: &str| None;
        let types = ProjectTypes { h: &h, family: Family::Php, fn_ret: &none };
        let inf = crate::typeinfer::Infer::new(Language::Php, CLIENTS.as_bytes(), &types);
        let root = pc.tree().unwrap().root_node();
        // (fichier, ligne) des déclarations visées depuis le n-ième `marker` de clients.php.
        let at = |marker: &str, nth: usize| -> Vec<(String, usize)> {
            let pos = CLIENTS.match_indices(marker).nth(nth).expect("marqueur").0 + marker.len() - 1;
            let Some(crate::typeinfer::Sym::Member { name, class: Some(c), call, decl: false }) = inf.symbol_at(root, pos) else { panic!("pas un membre qualifié : {marker}") };
            h.member_decls(Family::Php, &c, &name, call, Some(b.as_path()))
                .into_iter()
                .map(|d| match d {
                    MemberDecl::Method(m) => (h.types[m.type_id].path.display().to_string(), h.method_decl(m).line),
                    MemberDecl::Field { type_id, line } => (h.types[type_id].path.display().to_string(), line),
                })
                .collect()
        };
        let search = |line: usize| vec![("classes/search.php".to_string(), line)];
        let clients = |line: usize| vec![("classes/clients.php".to_string(), line)];
        // Dans la méthode `where` de clients elle-même, et ailleurs ; casse libre.
        assert_eq!(at("search::wh", 0), search(4));
        assert_eq!(at("Search::wh", 0), search(4));
        assert_eq!(at("SEARCH::wh", 0), search(4));
        assert_eq!(at("search::LI", 0), search(2));
        assert_eq!(at("search::$ca", 0), search(3));
        assert_eq!(at("search::IN", 0), Vec::<(String, usize)>::new());
        // self, $this, static : la classe courante, celle de ce fichier seulement.
        assert_eq!(at("self::wh", 0), clients(4));
        assert_eq!(at("$this->wh", 0), clients(4));
        assert_eq!(at("static::LI", 0), clients(2));
        // Constante héritée : le parent qui la déclare.
        let form = h.find(Family::Php, "form")[0];
        assert_eq!(h.member_decls(Family::Php, "clients", "INHERITED", false, Some(b.as_path())), vec![MemberDecl::Field { type_id: form, line: 18 }]);
        // Depuis un fichier qui ne déclare pas `clients` : ses deux copies, au choix.
        assert_eq!(h.member_decls(Family::Php, "CLIENTS", "where", true, Some(a.as_path())).len(), 2);
    }
}
