//! Inspections PHP faites par tenet lui-même, sur l'arbre de syntaxe et l'index du projet,
//! à la manière d'IntelliJ : appels au mauvais nombre d'arguments, fonctions, classes,
//! méthodes et constantes inconnues, erreurs fatales de PHP 8 (méthode d'instance appelée en
//! statique, classe abstraite instanciée, méthode abstraite non écrite, visibilité), et petites
//! fautes visibles dans le texte (affectation dans une condition, clé ou `case` en double…).
//!
//! Principe : ne rien dire quand on ne sait pas. Une classe dont un ancêtre ou un trait est
//! introuvable, ou qui a `__call` / `__callStatic`, est « ouverte » : aucun membre inconnu n'y
//! est signalé. Un nom déclaré plusieurs fois (fichiers en miroir) prend la version la plus
//! permissive.
//!
//! Un fichier se vérifie en une seule descente de l'arbre (quelques centaines de µs) ; le
//! projet entier, fichier par fichier sur tous les cœurs (`check_all`).

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::OnceLock;

use rayon::prelude::*;

use crate::flat::{Flat, field, kind};
use tree_sitter::Node;

// ---------------------------------------------------------------- déclarations

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FnInfo {
    pub name: String,
    /// Arguments obligatoires.
    pub min: usize,
    /// Arguments au plus ; `None` : variadique, ou `func_get_args()` dans le corps.
    pub max: Option<usize>,
    /// Noms des paramètres, sans `$` (arguments nommés).
    pub params: Vec<String>,
    pub deprecated: bool,
    pub line: usize,
    /// Le type de retour déclaré (`array`, `?array`, `array|false`), s'il y en a un.
    pub returns: Option<String>,
    /// Le type natif de chaque paramètre, tel qu'écrit (vide : sans type).
    #[serde(default)]
    pub ptypes: Vec<String>,
}

impl FnInfo {
    /// Peut-elle renvoyer false ou null ? Sans type déclaré : on n'en sait rien, oui.
    pub fn may_fail(&self) -> bool {
        self.returns.as_deref().is_none_or(|t| {
            let t = t.to_ascii_lowercase();
            t.starts_with('?') || ["false", "null", "bool", "mixed"].iter().any(|w| t.split(['|', '(', ')', '&']).any(|p| p.trim() == *w))
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Vis {
    #[default]
    Public,
    Protected,
    Private,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MethodInfo {
    pub f: FnInfo,
    pub is_static: bool,
    pub is_abstract: bool,
    pub vis: Vis,
    #[serde(default)]
    pub is_final: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ClassKind {
    #[default]
    Class,
    Interface,
    Trait,
    Enum,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ClassInfo {
    pub name: String,
    pub kind: ClassKind,
    pub is_abstract: bool,
    pub parent: Option<String>,
    pub interfaces: Vec<String>,
    pub traits: Vec<String>,
    pub methods: Vec<MethodInfo>,
    /// Constantes et cas d'enum.
    pub consts: Vec<String>,
    /// `__call` ou `__callStatic` : n'importe quel nom de méthode est valable.
    pub magic_call: bool,
    pub magic_static: bool,
    pub line: usize,
    /// Déclarée dans un espace de noms : un fichier hors espace de noms ne l'atteint par son
    /// nom court qu'en l'important (`use`).
    pub namespaced: bool,
    /// `final class` : aucune classe ne peut l'étendre.
    #[serde(default)]
    pub is_final: bool,
}

/// Ce qu'un fichier PHP déclare.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Decls {
    pub classes: Vec<ClassInfo>,
    pub functions: Vec<FnInfo>,
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

/// Clé de recherche d'un nom de classe ou de fonction : sans espace de noms, en minuscules.
pub fn key(name: &str) -> String {
    name.trim().trim_start_matches('\\').rsplit('\\').next().unwrap_or("").to_ascii_lowercase()
}

fn has_child(n: Node, wanted: &str) -> bool {
    let mut c = n.walk();
    n.children(&mut c).any(|ch| kind(ch) == wanted)
}

fn fn_info(n: Node, src: &[u8]) -> Option<FnInfo> {
    let name = text(field(n, "name")?, src).to_string();
    let mut f = FnInfo { name, line: n.start_position().row, ..Default::default() };
    let mut variadic = false;
    if let Some(ps) = field(n, "parameters") {
        let mut c = ps.walk();
        for (i, p) in ps.named_children(&mut c).filter(|p| kind(p).ends_with("parameter")).enumerate() {
            let pname = field(p, "name").map(|v| text(v, src).trim_start_matches('$').to_string()).unwrap_or_default();
            f.params.push(pname);
            // `int $x = null` : nullable implicite (`?int`).
            let ty = field(p, "type").map_or(String::new(), |t| text(t, src).to_string());
            let null_default = field(p, "default_value").is_some_and(|d| kind(d) == "null");
            f.ptypes.push(if null_default && !ty.is_empty() && !ty.starts_with('?') && !ty.to_ascii_lowercase().split('|').any(|x| x.trim() == "null") { format!("{ty}|null") } else { ty });
            if kind(p) == "variadic_parameter" {
                variadic = true;
            } else if field(p, "default_value").is_none() {
                f.min = i + 1;
            }
        }
    }
    let body = field(n, "body").map(|b| text(b, src)).unwrap_or("");
    let dynamic = body.contains("func_get_arg") || body.contains("func_num_args");
    f.max = if variadic || dynamic { None } else { Some(f.params.len()) };
    if dynamic {
        f.min = f.min.min(f.params.len());
    }
    f.deprecated = n.prev_named_sibling().is_some_and(|d| kind(d) == "comment" && text(d, src).contains("@deprecated"));
    f.returns = field(n, "return_type").map(|t| text(t, src).trim_start_matches(':').trim().to_string());
    Some(f)
}

fn names_in(n: Node, src: &[u8]) -> Vec<String> {
    let mut c = n.walk();
    n.named_children(&mut c).filter(|x| matches!(kind(x), "name" | "qualified_name")).map(|x| text(x, src).to_string()).collect()
}

fn class_info(n: Node, src: &[u8]) -> Option<ClassInfo> {
    let class_kind = match kind(n) {
        "class_declaration" => ClassKind::Class,
        "interface_declaration" => ClassKind::Interface,
        "trait_declaration" => ClassKind::Trait,
        "enum_declaration" => ClassKind::Enum,
        _ => return None,
    };
    let mut ci = ClassInfo { name: text(field(n, "name")?, src).to_string(), kind: class_kind, line: n.start_position().row, ..Default::default() };
    ci.is_abstract = has_child(n, "abstract_modifier");
    ci.is_final = has_child(n, "final_modifier");
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        match kind(ch) {
            "base_clause" if class_kind == ClassKind::Interface => ci.interfaces.extend(names_in(ch, src)),
            "base_clause" => ci.parent = names_in(ch, src).into_iter().next(),
            "class_interface_clause" => ci.interfaces.extend(names_in(ch, src)),
            _ => {}
        }
    }
    let Some(body) = field(n, "body") else { return Some(ci) };
    let mut c = body.walk();
    for m in body.named_children(&mut c) {
        match kind(m) {
            "use_declaration" => ci.traits.extend(names_in(m, src)),
            "const_declaration" => {
                let mut cc = m.walk();
                for el in m.named_children(&mut cc).filter(|e| kind(e) == "const_element") {
                    if let Some(nm) = el.named_child(0) {
                        ci.consts.push(text(nm, src).to_string());
                    }
                }
            }
            "enum_case" => {
                if let Some(nm) = field(m, "name") {
                    ci.consts.push(text(nm, src).to_string());
                }
            }
            "method_declaration" => {
                let Some(f) = fn_info(m, src) else { continue };
                let lname = f.name.to_ascii_lowercase();
                ci.magic_call |= lname == "__call";
                ci.magic_static |= lname == "__callstatic";
                let mut cc = m.walk();
                let vis = m.named_children(&mut cc).find(|x| kind(x) == "visibility_modifier").map_or(Vis::Public, |v| match text(v, src) {
                    "private" => Vis::Private,
                    "protected" => Vis::Protected,
                    _ => Vis::Public,
                });
                let is_abstract = class_kind == ClassKind::Interface || has_child(m, "abstract_modifier");
                ci.methods.push(MethodInfo { f, is_static: has_child(m, "static_modifier"), is_abstract, vis, is_final: has_child(m, "final_modifier") });
            }
            _ => {}
        }
    }
    Some(ci)
}

/// Les classes et fonctions déclarées dans un fichier PHP.
pub fn declarations(root: Node, src: &[u8]) -> Decls {
    declarations_flat(&Flat::new(root), src)
}

/// [`declarations`] sur les nœuds déjà relevés du fichier.
pub fn declarations_flat(flat: &Flat, src: &[u8]) -> Decls {
    let mut d = Decls::default();
    let spaces = namespaced_spans(flat.root());
    flat.walk(0, |_, n, k| {
        match k {
            "function_definition" => {
                if let Some(f) = fn_info(n, src) {
                    d.functions.push(f);
                }
            }
            k if k.ends_with("_declaration") && k != "method_declaration" => {
                if let Some(mut c) = class_info(n, src) {
                    c.namespaced = spaces.iter().any(|r| r.contains(&n.start_byte()));
                    d.classes.push(c);
                }
            }
            _ => {}
        }
        true
    });
    d
}

/// Les étendues d'un fichier sous un espace de noms nommé : le bloc de `namespace A { … }`, ou
/// ce qui suit `namespace A;` jusqu'à la déclaration suivante.
fn namespaced_spans(root: Node) -> Vec<Range<usize>> {
    let mut c = root.walk();
    let defs: Vec<Node> = root.named_children(&mut c).filter(|n| kind(n) == "namespace_definition").collect();
    let mut out = Vec::new();
    for (i, n) in defs.iter().enumerate() {
        if field(*n, "name").is_none() {
            continue; // `namespace { … }` : l'espace global
        }
        match field(*n, "body") {
            Some(b) => out.push(b.byte_range()),
            None => out.push(n.end_byte()..defs.get(i + 1).map_or(usize::MAX, |x| x.start_byte())),
        }
    }
    out
}

// ---------------------------------------------------------------- noms natifs

struct Natives {
    classes: HashSet<String>,
    /// Fonction native → (obligatoires, maximum ou `None` si variadique, noms des paramètres),
    /// d'après la réflexion de PHP.
    functions: HashMap<String, (usize, Option<usize>, Vec<String>)>,
}

/// Classes et fonctions de PHP (liste tirée de `php -r`, voir docs/php_names.txt) et des
/// extensions documentées (phpstorm-stubs).
fn natives() -> &'static Natives {
    static N: OnceLock<Natives> = OnceLock::new();
    N.get_or_init(|| {
        let mut n = Natives { classes: HashSet::new(), functions: HashMap::new() };
        let mut section = "";
        for l in include_str!("../docs/php_names.txt").lines() {
            if let Some(s) = l.strip_prefix('#') {
                section = if s == "classes" { "c" } else if s == "functions" { "f" } else { "" };
                continue;
            }
            match section {
                "c" => {
                    n.classes.insert(key(l));
                }
                "f" => {
                    let mut it = l.split(' ');
                    let name = key(it.next().unwrap_or(""));
                    let min = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                    let max = it.next().and_then(|x| x.parse().ok());
                    let params = it.next().map(|p| p.split(',').filter(|x| !x.is_empty()).map(String::from).collect()).unwrap_or_default();
                    n.functions.insert(name, (min, max, params));
                }
                _ => {}
            }
        }
        for c in crate::docs::php_containers() {
            n.classes.insert(c.clone());
        }
        n
    })
}

/// Une fonction de PHP ou de l'une de ses extensions (gmp, intl…), quel que soit son nom écrit.
pub fn is_native_function(name: &str) -> bool {
    native_function(&key(name.trim_start_matches('\\')))
}

fn native_function(k: &str) -> bool {
    natives().functions.contains_key(k) || crate::docs::lookup(crate::docs::Db::Php, k, None).iter().any(|s| s.container.is_empty())
}

/// Constructions du langage que l'arbre range parmi les appels.
const CONSTRUCTS: &[&str] = &["isset", "empty", "eval", "exit", "die", "list", "array", "print", "echo", "unset", "include", "require", "include_once", "require_once"];

// ---------------------------------------------------------------- recherche dans le projet

/// L'index du projet, vu par les inspections. Les clés sont celles de [`key`].
pub trait Lookup: Sync {
    fn functions(&self, key: &str) -> Vec<&FnInfo>;
    fn classes(&self, key: &str) -> Vec<&ClassInfo>;
    /// Nom cité par les dépendances (composer.lock) : classe d'une bibliothèque de vendor/.
    fn in_vendor(&self, key: &str) -> bool;
    /// Les conventions apprises du projet (voir `beliefs`), si l'index les connaît.
    fn norms(&self) -> Option<&crate::beliefs::Norms> {
        None
    }
    /// Le fichier qui déclare cette classe (rendue par `classes`) ; `None` : le fichier vérifié.
    fn class_file(&self, _c: &ClassInfo) -> Option<std::path::PathBuf> {
        None
    }
    /// Le fichier qui déclare cette fonction (rendue par `functions`) ; `None` : le fichier vérifié.
    fn function_file(&self, _f: &FnInfo) -> Option<std::path::PathBuf> {
        None
    }
}

/// Ce que l'on sait d'un membre cherché dans une hiérarchie.
enum Found<'a> {
    Yes(Vec<(&'a ClassInfo, &'a MethodInfo)>),
    No,
    /// Hiérarchie incomplète ou magique : on ne sait pas.
    Open,
}

struct Ctx<'a> {
    look: &'a dyn Lookup,
    /// Les nœuds du fichier, relevés une fois.
    flat: &'a Flat<'a>,
    src: &'a [u8],
    /// Noms importés par `use` (alias en minuscules) : classes d'ailleurs, jamais signalées.
    imported: HashSet<String>,
    /// Fichier dans un espace de noms (bibliothèque recopiée) : les noms s'y résolvent
    /// autrement que par leur dernier segment ; on ne vérifie pas les noms.
    namespaced: bool,
    /// Texte du fichier en minuscules : gardes `function_exists`, `method_exists`, `class_exists`.
    lower: String,
    /// Le texte contient-il `function_exists`, `class_exists`, `method_exists` ? Cherché une fois
    /// par fichier plutôt qu'à chaque nom vérifié (tout le texte relu à chaque fois).
    guards: [bool; 3],
    out: Vec<Finding>,
}

const GUARDS: [&str; 3] = ["function_exists", "class_exists", "method_exists"];

impl<'a> Ctx<'a> {
    fn guarded(&self, what: &str, name: &str) -> bool {
        let has = |w: &str| memchr::memmem::find(self.lower.as_bytes(), w.as_bytes()).is_some();
        let present = match GUARDS.iter().position(|g| *g == what) {
            Some(i) => self.guards[i],
            None => has(what),
        };
        if !present {
            return false;
        }
        let n = name.to_ascii_lowercase();
        has(&format!("'{n}'")) || has(&format!("\"{n}\""))
    }

    fn class_exists(&self, k: &str) -> bool {
        self.namespaced || self.guarded("class_exists", k) || !self.look.classes(k).is_empty() || natives().classes.contains(k) || self.look.in_vendor(k) || self.imported.contains(k)
    }

    /// Le nom court `k`, écrit dans un fichier hors espace de noms sans être importé, ne désigne
    /// que des classes déclarées dans un espace de noms : PHP cherche `\k`, que le projet ne
    /// déclare pas. Un `class_alias()` peut pourtant la fournir : on ne sait pas laquelle c'est.
    fn only_namespaced(&self, k: &str) -> bool {
        let defs = self.look.classes(k);
        !defs.is_empty()
            && defs.iter().all(|c| c.namespaced)
            && !self.imported.contains(k)
            && !natives().classes.contains(k)
            && !self.look.in_vendor(k)
            && !self.guarded("class_exists", k)
    }

    /// L'appel `call` (fonction, `A::m()`, `$this->m()`) vise une fonction ou une méthode du
    /// projet déclarée `: never` : il ne rend jamais la main. Recherche par nom court, comme les
    /// fichiers d'un espace de noms importent ce qu'ils appellent.
    fn never_returns(&self, call: Node) -> bool {
        let src = self.src;
        let never = |f: &FnInfo| f.returns.as_deref().is_some_and(|r| r.trim().eq_ignore_ascii_case("never"));
        let (class, m) = match kind(call) {
            "function_call_expression" => {
                let Some(f) = field(call, "function").filter(|f| matches!(kind(f), "name" | "qualified_name")) else { return false };
                let defs = self.look.functions(&key(text(f, src)));
                return !defs.is_empty() && defs.iter().all(|d| never(d));
            }
            "scoped_call_expression" => {
                let (Some(scope), Some(m)) = (field(call, "scope"), field(call, "name")) else { return false };
                let raw = text(scope, src).trim();
                let class = match raw.to_ascii_lowercase().as_str() {
                    "self" | "static" => enclosing_class(self.flat, call).and_then(|c| field(c, "name")).map(|n| key(text(n, src))),
                    "parent" => return false,
                    _ if matches!(kind(scope), "name" | "qualified_name") => Some(key(raw)),
                    _ => None,
                };
                (class, m)
            }
            "member_call_expression" => {
                let (Some(obj), Some(m)) = (field(call, "object"), field(call, "name")) else { return false };
                if text(obj, src) != "$this" {
                    return false;
                }
                (enclosing_class(self.flat, call).and_then(|c| field(c, "name")).map(|n| key(text(n, src))), m)
            }
            _ => return false,
        };
        let (Some(class), m) = (class, text(m, src)) else { return false };
        // La classe, puis ses ancêtres connus : la première qui déclare la méthode décide.
        let mut todo = vec![class];
        let mut seen = HashSet::new();
        while let Some(k) = todo.pop() {
            if !seen.insert(k.clone()) || seen.len() > 64 {
                break;
            }
            let defs = self.look.classes(&k);
            let hits: Vec<&MethodInfo> = defs.iter().flat_map(|c| c.methods.iter().filter(|x| x.f.name.eq_ignore_ascii_case(m))).collect();
            if !hits.is_empty() {
                return hits.iter().all(|h| never(&h.f));
            }
            todo.extend(defs.iter().filter_map(|c| c.parent.as_deref().map(key)));
        }
        false
    }

    /// Les déclarations de la classe et de tous ses ancêtres et traits ; `None` si une partie
    /// manque ou si une classe de la chaîne est magique.
    fn lineage(&self, k: &str, statics: bool) -> Option<Vec<&'a ClassInfo>> {
        let mut out: Vec<&'a ClassInfo> = Vec::new();
        let mut seen = HashSet::new();
        let mut todo = vec![k.to_string()];
        while let Some(k) = todo.pop() {
            if !seen.insert(k.clone()) || seen.len() > 64 {
                continue;
            }
            let mut defs = self.look.classes(&k);
            // Hors espace de noms, un nom court non importé désigne `\k` : pas une classe de même
            // nom déclarée dans un espace de noms (`NumberFormatter` est celle d'intl, pas
            // `PhpOffice\…\NumberFormatter`).
            if out.is_empty() && !self.namespaced && !self.imported.contains(&k) {
                defs.retain(|d| !d.namespaced);
            }
            if defs.is_empty() {
                return None; // ancêtre natif, de vendor ou introuvable
            }
            for d in defs {
                if (statics && d.magic_static) || (!statics && d.magic_call) {
                    return None;
                }
                if let Some(p) = &d.parent {
                    // Un parent du même nom court qu'une classe déjà vue est une autre classe
                    // (`class CompiledContainer extends DI\CompiledContainer`) : l'index par nom
                    // court ne la distingue pas, l'ascendance reste inconnue.
                    if seen.contains(&key(p)) {
                        return None;
                    }
                    todo.push(key(p));
                }
                todo.extend(d.traits.iter().map(|t| key(t)));
                todo.extend(d.interfaces.iter().map(|t| key(t)));
                out.push(d);
            }
        }
        Some(out)
    }

    fn method(&self, class: &str, name: &str, statics: bool) -> Found<'a> {
        let Some(line) = self.lineage(class, statics) else { return Found::Open };
        let hits: Vec<_> = line.iter().flat_map(|c| c.methods.iter().filter(|m| m.f.name.eq_ignore_ascii_case(name)).map(move |m| (*c, m))).collect();
        if hits.is_empty() { Found::No } else { Found::Yes(hits) }
    }

    fn has_const(&self, class: &str, name: &str) -> Option<bool> {
        let line = self.lineage(class, true)?;
        Some(line.iter().any(|c| c.consts.iter().any(|x| x == name)))
    }

    /// `sub` est-elle `sup` ou une de ses descendantes ?
    fn inherits(&self, sub: &str, sup: &str) -> bool {
        let mut seen = HashSet::new();
        let mut todo = vec![sub.to_string()];
        while let Some(k) = todo.pop() {
            if k == sup {
                return true;
            }
            if !seen.insert(k.clone()) || seen.len() > 64 {
                continue;
            }
            for d in self.look.classes(&k) {
                if let Some(p) = &d.parent {
                    todo.push(key(p));
                }
            }
        }
        false
    }

    fn push(&mut self, r: Range<usize>, level: Level, code: &'static str, args: Vec<String>) {
        self.push_notes(r, level, code, args, Vec::new());
    }

    fn push_notes(&mut self, r: Range<usize>, level: Level, code: &'static str, args: Vec<String>, notes: Vec<Note>) {
        self.out.push(Finding { range: r, level, code, args, notes });
    }

    /// L'étape « déclarée ici » d'une fonction.
    fn fn_decl(&self, f: &FnInfo, label: &str) -> Note {
        Note { at: Place::Line(self.look.function_file(f), f.line), what: "declared", arg: label.to_string() }
    }

    /// L'étape « déclarée ici » d'une méthode de la classe `c`.
    fn method_decl(&self, c: &ClassInfo, m: &MethodInfo, what: &'static str, label: &str) -> Note {
        Note { at: Place::Line(self.look.class_file(c), m.f.line), what, arg: label.to_string() }
    }
}

// ---------------------------------------------------------------- erreurs au chargement
//
// Ce qui fait échouer PHP dès que le fichier est inclus, avant d'exécuter quoi que ce soit
// (vérifié avec php 8.5) : une méthode qui redéfinit celle d'un parent ou d'une interface sans
// accepter les mêmes appels (arguments, types natifs, statique, visibilité, `final`), une classe
// qui étend une classe `final`, un membre déclaré deux fois, une valeur par défaut contraire au
// type natif. Seuls les types natifs comptent : ceux des docblocs, PHP ne les lit pas.

/// Les types natifs simples, en bits ; `mixed` les contient tous sauf `void`.
const T_INT: u16 = 1;
const T_FLOAT: u16 = 2;
const T_STRING: u16 = 4;
const T_FALSE: u16 = 8;
const T_TRUE: u16 = 16;
const T_ARRAY: u16 = 32;
const T_NULL: u16 = 64;
const T_VOID: u16 = 128;
const T_OBJECT: u16 = 256;
const T_MIXED: u16 = T_INT | T_FLOAT | T_STRING | T_FALSE | T_TRUE | T_ARRAY | T_NULL | T_OBJECT;

/// Un type natif fait seulement de types simples (`int`, `?string`, `int|false`, `mixed`) ;
/// `None` pour une classe, `self`, `iterable`, une intersection… : on n'en sait pas assez.
fn builtin_type(t: &str) -> Option<u16> {
    let t = t.trim().to_ascii_lowercase();
    let (mut bits, t) = match t.strip_prefix('?') {
        Some(rest) => (T_NULL, rest.trim().to_string()),
        None => (0, t),
    };
    for part in t.split('|') {
        bits |= match part.trim() {
            "int" => T_INT,
            "float" => T_FLOAT,
            "string" => T_STRING,
            "bool" => T_FALSE | T_TRUE,
            "false" => T_FALSE,
            "true" => T_TRUE,
            "array" => T_ARRAY,
            "null" => T_NULL,
            "void" => T_VOID,
            "mixed" => T_MIXED,
            _ => return None,
        };
    }
    Some(bits)
}

/// Le type d'une valeur par défaut littérale ; `None` pour une constante, une expression.
fn literal_type(v: Node, src: &[u8]) -> Option<u16> {
    Some(match kind(v) {
        "integer" => T_INT,
        "float" => T_FLOAT,
        "string" | "encapsed_string" => T_STRING,
        "boolean" => {
            if text(v, src).eq_ignore_ascii_case("true") {
                T_TRUE
            } else {
                T_FALSE
            }
        }
        "null" => T_NULL,
        "array_creation_expression" => T_ARRAY,
        "unary_op_expression" if matches!(text(v, src).trim_start().chars().next(), Some('-' | '+')) => match field(v, "argument").map(kind) {
            Some("integer") => T_INT,
            Some("float") => T_FLOAT,
            _ => return None,
        },
        _ => return None,
    })
}

/// `= "a"` pour un `int` : PHP refuse de compiler le fichier. Un entier vaut pour un `float` ;
/// `null` pour un paramètre (nullable implicite, seulement déprécié), pas pour une propriété.
fn default_mismatch(cx: &mut Ctx, ty: Node, value: Node, param: bool) {
    let src = cx.src;
    let (Some(t), Some(v)) = (builtin_type(text(ty, src)), literal_type(value, src)) else { return };
    let ok = v & t == v || (v == T_INT && t & T_FLOAT != 0) || (param && v == T_NULL);
    if !ok {
        cx.push(value.byte_range(), Level::Error, "default-type-mismatch", vec![text(value, src).to_string(), text(ty, src).to_string()]);
    }
}

/// Méthodes, constantes et propriétés déclarées deux fois dans la même classe.
fn duplicate_members(cx: &mut Ctx, n: Node) {
    let src = cx.src;
    let Some(body) = field(n, "body") else { return };
    let mut seen: HashMap<(u8, String), Range<usize>> = HashMap::new();
    let mut c = body.walk();
    for m in body.named_children(&mut c) {
        let names: Vec<(u8, Node)> = match kind(m) {
            "method_declaration" => field(m, "name").map(|x| (0, x)).into_iter().collect(),
            "const_declaration" => {
                let mut cc = m.walk();
                m.named_children(&mut cc).filter(|e| kind(*e) == "const_element").filter_map(|e| e.named_child(0)).map(|x| (1, x)).collect()
            }
            "property_declaration" => {
                let mut cc = m.walk();
                m.named_children(&mut cc).filter(|e| kind(*e) == "property_element").filter_map(|e| field(e, "name")).map(|x| (2, x)).collect()
            }
            _ => Vec::new(),
        };
        for (what, x) in names {
            // Les méthodes ne distinguent pas la casse ; constantes et propriétés, si.
            let name = if what == 0 { text(x, src).to_ascii_lowercase() } else { text(x, src).to_string() };
            match seen.get(&(what, name.clone())) {
                Some(first) => {
                    let notes = vec![Note::here(first.clone(), "first", text(x, src))];
                    cx.push_notes(x.byte_range(), Level::Error, "duplicate-member", vec![text(x, src).to_string()], notes);
                }
                None => {
                    seen.insert((what, name), x.byte_range());
                }
            }
        }
    }
}

/// Pourquoi une méthode ne peut pas redéfinir celle d'un ancêtre ; `None` : compatible, ou on
/// n'en sait pas assez.
fn override_problem(child: &MethodInfo, parent: &MethodInfo) -> Option<&'static str> {
    if parent.is_final {
        return Some("final");
    }
    if parent.is_static != child.is_static {
        return Some("static");
    }
    let rank = |v: Vis| match v {
        Vis::Public => 0,
        Vis::Protected => 1,
        Vis::Private => 2,
    };
    if rank(child.vis) > rank(parent.vis) {
        return Some("visibility");
    }
    let (c, p) = (&child.f, &parent.f);
    // Chaque appel valable pour le parent doit l'être pour l'enfant. `max` inconnu
    // (`func_get_args()`) : on ne compare pas.
    if c.min > p.min || matches!((c.max, p.max), (Some(cm), Some(pm)) if cm < pm) {
        return Some("arity");
    }
    for i in 0..p.params.len().min(c.params.len()) {
        let (pt, ct) = (p.ptypes.get(i).map_or("", String::as_str), c.ptypes.get(i).map_or("", String::as_str));
        if ct.is_empty() {
            continue; // sans type : accepte tout
        }
        let wider = match (builtin_type(if pt.is_empty() { "mixed" } else { pt }), builtin_type(ct)) {
            (Some(pb), Some(cb)) => pb & !cb == 0,
            // Le parent accepte tout, l'enfant une classe : plus étroit à coup sûr.
            (Some(T_MIXED), None) => false,
            _ => true,
        };
        if !wider {
            return Some("param-type");
        }
    }
    if let Some(pr) = p.returns.as_deref().filter(|r| !r.is_empty()) {
        let narrower = match (&c.returns, builtin_type(pr)) {
            (None, _) => false,
            (Some(cr), Some(pb)) => builtin_type(cr).is_none_or(|cb| cb & !pb == 0),
            (Some(_), None) => true,
        };
        if !narrower {
            return Some("return-type");
        }
    }
    None
}

/// Les méthodes de la classe face à celles de ses ancêtres et interfaces, et son parent `final`.
fn check_overrides(cx: &mut Ctx, n: Node) {
    let src = cx.src;
    let Some(name) = field(n, "name") else { return };
    let Some(me) = class_info(n, src) else { return };
    let class = text(name, src).to_string();
    let mut ancestors: Vec<&ClassInfo> = Vec::new();
    for sup in me.parent.iter().chain(me.interfaces.iter()) {
        // Une branche incomplète (vendor, magique) ne dit rien ; les autres, si.
        if let Some(line) = cx.lineage(&key(sup), false) {
            ancestors.extend(line.into_iter().filter(|c| c.kind != ClassKind::Trait));
        }
    }
    if let Some(p) = &me.parent {
        let defs = cx.look.classes(&key(p));
        if !defs.is_empty() && defs.iter().all(|d| d.is_final) {
            let notes = vec![Note { at: Place::Line(cx.look.class_file(defs[0]), defs[0].line), what: "declared", arg: defs[0].name.clone() }];
            let at = n.named_children(&mut n.walk()).find(|c| kind(*c) == "base_clause").map_or(name.byte_range(), |b| b.byte_range());
            cx.push_notes(at, Level::Error, "extends-final", vec![class.clone(), defs[0].name.clone()], notes);
        }
    }
    let Some(body) = field(n, "body") else { return };
    let mut c = body.walk();
    let decls: Vec<Node> = body.named_children(&mut c).filter(|m| kind(*m) == "method_declaration").collect();
    for node in decls {
        let Some(m) = me.methods.iter().find(|m| m.f.line == node.start_position().row && field(node, "name").is_some_and(|x| text(x, src) == m.f.name)) else { continue };
        let lname = m.f.name.to_ascii_lowercase();
        let hits: Vec<(&ClassInfo, &MethodInfo)> = ancestors
            .iter()
            .flat_map(|a| a.methods.iter().filter(|x| x.f.name.eq_ignore_ascii_case(&lname)).map(move |x| (*a, x)))
            // Une méthode privée ne s'hérite pas ; un constructeur ne se compare qu'à un
            // constructeur abstrait ou d'interface.
            .filter(|(a, x)| x.vis != Vis::Private && (lname != "__construct" || x.is_abstract || a.kind == ClassKind::Interface))
            .collect();
        // Le même nom déclaré plusieurs fois (fichiers en miroir) : seulement si aucune version
        // ne convient.
        let problems: Vec<_> = hits.iter().map(|(a, x)| (override_problem(m, x), *a, *x)).collect();
        if problems.is_empty() || problems.iter().any(|(p, _, _)| p.is_none()) {
            continue;
        }
        let (why, a, x) = problems[0];
        let Some(at) = field(node, "name") else { continue };
        let notes = vec![cx.method_decl(a, x, "declared", &format!("{}::{}()", a.name, x.f.name))];
        cx.push_notes(at.byte_range(), Level::Error, "incompatible-override", vec![format!("{class}::{}()", m.f.name), format!("{}::{}()", a.name, x.f.name), why.unwrap_or_default().to_string()], notes);
    }
}

// ---------------------------------------------------------------- résultats

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Plante à l'exécution.
    Error,
    Warning,
    /// Avertissement faible (pointillé discret) : bug possible, selon les données.
    Weak,
    /// Remarque discrète (déprécié…).
    Info,
}

/// Une anomalie : où (octets), gravité, code stable, et les noms à mettre dans le message.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub range: Range<usize>,
    pub level: Level,
    pub code: &'static str,
    pub args: Vec<String>,
    /// Les étapes qui expliquent l'anomalie, dans l'ordre où le code les traverse : d'où vient
    /// la valeur, par où elle passe, la déclaration en cause.
    pub notes: Vec<Note>,
}

/// Où se trouve une étape.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// Dans le fichier vérifié (octets).
    Here(Range<usize>),
    /// Une ligne (depuis 0) d'un fichier du projet ; `None` : le fichier vérifié.
    Line(Option<std::path::PathBuf>, usize),
}

/// Une étape qui explique une anomalie. `what` dit son rôle (le message vient de l'application,
/// traduit) :
/// - `source` : la donnée de la requête HTTP qui entre (`arg` : son texte) ;
/// - `via` : copiée dans une variable (`arg` : la variable) ;
/// - `assigned` : la variable reçoit un résultat qui peut manquer (`arg` : la variable) ;
/// - `declared` : la déclaration de la fonction, méthode ou classe en cause (`arg` : son nom) ;
/// - `abstract` : la méthode abstraite à écrire (`arg` : son nom) ;
/// - `first` : la première occurrence d'une clé ou d'un `case` en double (`arg` : son texte) ;
/// - `example` : ailleurs dans le projet, le cas qui suit la convention (`arg` : ce qui est fait).
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub at: Place,
    pub what: &'static str,
    pub arg: String,
}

impl Note {
    pub fn here(range: Range<usize>, what: &'static str, arg: impl Into<String>) -> Self {
        Note { at: Place::Here(range), what, arg: arg.into() }
    }
}

// ---------------------------------------------------------------- vérifications

/// La classe qui entoure un nœud (`None` hors classe), et si c'est un trait. Les ancêtres sont
/// lus dans le relevé : `Node::parent` redescend depuis la racine à chaque pas.
fn enclosing_class<'t>(flat: &Flat<'t>, n: Node<'t>) -> Option<Node<'t>> {
    for p in flat.ancestors(n) {
        if matches!(kind(p), "class_declaration" | "trait_declaration" | "enum_declaration" | "interface_declaration") {
            return Some(p);
        }
        if kind(p) == "anonymous_class" {
            return None;
        }
    }
    None
}

/// Une expression de portée (`self`, `static`, `parent`, `A`) → clé de classe, et si c'est un
/// nom explicite. `None` : variable, trait, ou classe inconnue d'ici.
fn scope_class(cx: &Ctx, scope: Node, at: Node) -> Option<(String, bool)> {
    let raw = text(scope, cx.src).trim();
    if raw.trim_start_matches('\\').contains('\\') {
        return None; // nom d'un espace de noms : bibliothèque résolue par l'autoload
    }
    let encl = enclosing_class(cx.flat, at);
    if encl.is_some_and(|c| kind(c) == "trait_declaration") && matches!(raw.to_ascii_lowercase().as_str(), "self" | "static" | "parent") {
        return None;
    }
    let own = || encl.and_then(|c| field(c, "name")).map(|n| key(text(n, cx.src)));
    match raw.to_ascii_lowercase().as_str() {
        "self" | "static" => Some((own()?, false)),
        "parent" => {
            let me = own()?;
            let p = cx.look.classes(&me).into_iter().find_map(|c| c.parent.clone())?;
            Some((key(&p), false))
        }
        _ if matches!(kind(scope), "name" | "qualified_name") => Some((key(raw), true)),
        _ => None,
    }
}

/// Arguments d'un appel : nombre de positionnels, noms des nommés ; `None` si `...$x`.
fn args_of<'s>(args: Node, src: &'s [u8]) -> Option<(usize, Vec<(&'s str, Range<usize>)>)> {
    let mut pos = 0;
    let mut named = Vec::new();
    let mut c = args.walk();
    for a in args.named_children(&mut c).filter(|a| kind(a) == "argument") {
        if has_child(a, "variadic_unpacking") {
            return None;
        }
        match field(a, "name") {
            Some(n) => named.push((text(n, src), n.byte_range())),
            None => pos += 1,
        }
    }
    // `f(...)` : syntaxe d'appelable de première classe (le texte sans ses blancs).
    if text(args, src).chars().filter(|c| !c.is_whitespace()).eq("(...)".chars()) {
        return None;
    }
    Some((pos, named))
}

/// Le nom d'un argument, pour le comparer aux paramètres : `$date_fin`, `$this->dateFin` et
/// `$dateFin` donnent `datefin` ; une autre expression, rien.
fn arg_name(a: Node, src: &[u8]) -> Option<String> {
    let e = a.named_child(0).filter(|_| a.named_child_count() == 1)?;
    let raw = match e.kind() {
        "variable_name" => text(e, src),
        "member_access_expression" | "nullsafe_member_access_expression" => text(e.child_by_field_name("name")?, src),
        _ => return None,
    };
    Some(norm_name(raw))
}

fn norm_name(s: &str) -> String {
    s.trim_start_matches('$').chars().filter(|c| *c != '_').flat_map(char::to_lowercase).collect()
}

/// Deux arguments croisés : chacun porte le nom de l'autre paramètre (`f($fin, $debut)` pour
/// `f($debut, $fin)`). Les noms disent ce qu'est une valeur ; les deux qui se répondent ne
/// laissent guère de doute.
fn check_swap(cx: &mut Ctx, args: Node, label: &str, params: &[String], decl: Option<Note>) {
    // Il faut deux paramètres et deux arguments pour un croisement.
    if params.len() < 2 {
        return;
    }
    let src = cx.src;
    let mut c = args.walk();
    let list: Vec<Node> = args.named_children(&mut c).filter(|a| a.kind() == "argument").take_while(|a| a.child_by_field_name("name").is_none()).collect();
    if list.len() < 2 {
        return;
    }
    let names: Vec<Option<String>> = list.iter().map(|a| arg_name(*a, src)).collect();
    let ps: Vec<String> = params.iter().map(|p| norm_name(p)).collect();
    for i in 0..names.len().min(ps.len()) {
        for j in i + 1..names.len().min(ps.len()) {
            if ps[i] != ps[j] && ps[i].len() > 1 && ps[j].len() > 1 && names[i].as_deref() == Some(ps[j].as_str()) && names[j].as_deref() == Some(ps[i].as_str()) {
                if mirrored(args, list[i], list[j], src) {
                    return;
                }
                let r = list[i].start_byte()..list[j].end_byte();
                cx.push_notes(r, Level::Warning, "swapped-args", vec![label.to_string(), text(list[i], src).to_string(), text(list[j], src).to_string(), params[i].clone(), params[j].clone()], decl.into_iter().collect());
                return;
            }
        }
    }
}

/// Le même appel, dans la même fonction, avec ces deux arguments dans l'ordre des paramètres
/// (`copy($a, $b); copy($b, $a);`) : une opération faite dans les deux sens, exprès.
fn mirrored(args: Node, a: Node, b: Node, src: &[u8]) -> bool {
    let Some(call) = args.parent() else { return false };
    let callee = &src[call.start_byte()..args.start_byte()];
    let mut scope = call;
    while let Some(p) = scope.parent() {
        scope = p;
        if matches!(kind(p), "function_definition" | "method_declaration" | "anonymous_function" | "arrow_function") {
            break;
        }
    }
    let (ta, tb) = (text(a, src), text(b, src));
    let mut stack = vec![scope];
    while let Some(n) = stack.pop() {
        if n.id() != call.id()
            && kind(n) == call.kind()
            && let Some(other) = field(n, "arguments").or_else(|| {
                let mut c = n.walk();
                n.named_children(&mut c).find(|x| kind(*x) == "arguments")
            })
            && src.get(n.start_byte()..other.start_byte()) == Some(callee)
        {
            let mut c = other.walk();
            let list: Vec<&str> = other.named_children(&mut c).filter(|x| x.kind() == "argument").map(|x| text(x, src)).collect();
            let at = |t: &str| list.iter().position(|x| *x == t);
            if let (Some(x), Some(y)) = (at(tb), at(ta))
                && x < y
            {
                return true;
            }
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c));
    }
    false
}

fn check_arity(cx: &mut Ctx, call: Node, name_node: Node, label: &str, min: usize, max: Option<usize>, params: &[String], strict_extra: bool, decl: Option<Note>) {
    let Some(args) = field(call, "arguments").or_else(|| {
        let mut c = call.walk();
        call.named_children(&mut c).find(|x| kind(x) == "arguments")
    }) else {
        return;
    };
    let Some((pos, named)) = args_of(args, cx.src) else { return };
    check_swap(cx, args, label, params, decl.clone());
    for (n, r) in &named {
        if !params.is_empty() && max.is_some() && !params.iter().any(|p| p == n) {
            cx.push_notes(r.clone(), Level::Error, "named-arg-unknown", vec![label.to_string(), format!("${n}")], decl.clone().into_iter().collect());
        }
    }
    let given = (0..min).filter(|i| *i < pos || params.get(*i).is_some_and(|p| named.iter().any(|(n, _)| n == p))).count();
    if given < min {
        cx.push_notes(name_node.byte_range(), Level::Error, "too-few-args", vec![label.to_string(), (pos + named.len()).to_string(), min.to_string()], decl.into_iter().collect());
    } else if let Some(max) = max
        && pos > max
    {
        let level = if strict_extra { Level::Error } else { Level::Warning };
        cx.push_notes(args.byte_range(), level, "too-many-args", vec![label.to_string(), pos.to_string(), max.to_string()], decl.into_iter().collect());
    }
}

/// Une chaîne numérique pour PHP (`"12"`, `" 1.5e3 "`) : acceptée par un paramètre `int` ou
/// `float` ; une autre (`""`, `"12abc"`) lève une TypeError.
fn numeric_string(s: &str) -> bool {
    let t = s.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c'));
    let t = t.strip_prefix(['+', '-']).unwrap_or(t);
    let (mant, exp) = match t.find(['e', 'E']) {
        Some(i) => (&t[..i], Some(&t[i + 1..])),
        None => (t, None),
    };
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    let mant_ok = match mant.split_once('.') {
        Some((a, b)) => (a.is_empty() || digits(a)) && (b.is_empty() || digits(b)) && !(a.is_empty() && b.is_empty()),
        None => digits(mant),
    };
    mant_ok && exp.is_none_or(|e| digits(e.strip_prefix(['+', '-']).unwrap_or(e)))
}

/// Une valeur littérale passée à un paramètre de type natif qui la refuse : TypeError à coup sûr
/// quand l'appel s'exécute (vérifié avec php 8.5). Sans `strict_types`, PHP convertit les
/// scalaires entre eux ; il refuse `null` (type non nullable), un tableau pour un scalaire, un
/// scalaire pour `array`, une chaîne non numérique pour `int` ou `float`. Avec `strict_types`,
/// seul `int` pour `float` est converti. Plusieurs déclarations du même nom (fichiers en
/// miroir) : seulement si toutes refusent.
fn check_arg_types(cx: &mut Ctx, call: Node, label: &str, fs: &[&FnInfo], decl: Option<Note>) {
    let src = cx.src;
    if fs.is_empty() {
        return;
    }
    let Some(args) = field(call, "arguments").or_else(|| {
        let mut c = call.walk();
        call.named_children(&mut c).find(|x| kind(x) == "arguments")
    }) else {
        return;
    };
    let strict = cx.lower.contains("strict_types=1") || cx.lower.contains("strict_types = 1");
    let mut c = args.walk();
    let list: Vec<Node> = args.named_children(&mut c).filter(|a| kind(*a) == "argument").collect();
    if list.iter().any(|a| has_child(*a, "variadic_unpacking")) {
        return;
    }
    for (i, a) in list.iter().enumerate() {
        let Some(value) = a.named_children(&mut a.walk()).filter(|x| kind(*x) != "name").last() else { continue };
        // Une chaîne qui interpole une variable : sa valeur n'est pas connue.
        if kind(value) == "encapsed_string" && text(value, src).contains('$') {
            continue;
        }
        let Some(lit) = literal_type(value, src) else { continue };
        let named = field(*a, "name").map(|n| text(n, src).to_string());
        let refused = |f: &FnInfo| -> Option<String> {
            let idx = match &named {
                Some(n) => f.params.iter().position(|p| p == n)?,
                None => i,
            };
            // Au-delà des paramètres déclarés (variadique) : on ne sait pas.
            let ty = f.ptypes.get(idx).filter(|t| !t.is_empty())?;
            if f.max.is_none() && idx + 1 >= f.params.len() {
                return None;
            }
            let t = builtin_type(ty)?;
            let ok = if t & lit != 0 {
                true
            } else if strict {
                lit == T_INT && t & T_FLOAT != 0
            } else {
                let scalar = T_INT | T_FLOAT | T_STRING | T_FALSE | T_TRUE;
                match lit {
                    T_NULL | T_ARRAY => false,
                    // Une chaîne vers un type seulement numérique : il la faut numérique.
                    T_STRING if t & (T_STRING | T_FALSE | T_TRUE) == 0 && t & (T_INT | T_FLOAT) != 0 => numeric_string(&string_value(value, src)),
                    _ => t & scalar != 0,
                }
            };
            (!ok).then(|| ty.clone())
        };
        let verdicts: Vec<Option<String>> = fs.iter().map(|f| refused(f)).collect();
        if let Some(Some(ty)) = verdicts.first()
            && verdicts.iter().all(Option::is_some)
        {
            cx.push_notes(value.byte_range(), Level::Error, "arg-type-mismatch", vec![label.to_string(), text(value, src).to_string(), ty.clone()], decl.clone().into_iter().collect());
        }
    }
}

/// Le contenu d'une chaîne littérale, sans ses guillemets.
fn string_value(n: Node, src: &[u8]) -> String {
    let t = text(n, src);
    t.get(1..t.len().saturating_sub(1)).unwrap_or("").to_string()
}

/// Arité fusionnée de déclarations homonymes : la plus permissive.
fn merged<'f>(fs: impl Iterator<Item = &'f FnInfo>) -> Option<(usize, Option<usize>, Vec<String>, bool)> {
    let mut out: Option<(usize, Option<usize>, Vec<String>, bool)> = None;
    for f in fs {
        out = Some(match out {
            None => (f.min, f.max, f.params.clone(), f.deprecated),
            Some((a, b, p, d)) => (a.min(f.min), b.zip(f.max).map(|(x, y)| x.max(y)), if p == f.params { p } else { Vec::new() }, d && f.deprecated),
        });
    }
    out
}

fn is_literal(n: Node, src: &[u8]) -> bool {
    match kind(n) {
        "integer" | "float" | "boolean" | "null" | "string" => true,
        "encapsed_string" => !text(n, src).contains('$'),
        "unary_op_expression" => n.named_child(0).is_some_and(|x| matches!(kind(x), "integer" | "float")),
        _ => false,
    }
}

/// Valeur normalisée d'une clé ou d'un `case` littéral (`'1'` et `1` sont la même clé).
fn literal_key(n: Node, src: &[u8]) -> Option<String> {
    let t = text(n, src).trim();
    match kind(n) {
        "integer" => Some(t.replace('_', "")),
        "string" | "encapsed_string" if !t.contains('$') && t.len() >= 2 => {
            let inner = &t[1..t.len() - 1];
            Some(if inner.parse::<i64>().is_ok_and(|v| v.to_string() == inner) { inner.to_string() } else { format!("'{inner}") })
        }
        "boolean" | "null" => Some(t.to_ascii_lowercase()),
        _ => None,
    }
}

/// `node_kind` : la sorte de `n`, lue dans le relevé.
fn visit(cx: &mut Ctx, n: Node, node_kind: &str) {
    let src = cx.src;
    match node_kind {
        "function_call_expression" => {
            let Some(f) = field(n, "function").filter(|f| matches!(kind(f), "name" | "qualified_name")) else { return };
            let name = text(f, src);
            let k = key(name);
            let defs = cx.look.functions(&k);
            let decl = defs.first().map(|d| cx.fn_decl(d, &format!("{name}()")));
            if let Some((min, max, params, dep)) = merged(defs.into_iter()) {
                check_arity(cx, n, f, &format!("{name}()"), min, max, &params, false, decl.clone());
                check_arg_types(cx, n, &format!("{name}()"), &cx.look.functions(&k), decl.clone());
                if dep {
                    cx.push_notes(f.byte_range(), Level::Info, "deprecated", vec![format!("{name}()")], decl.into_iter().collect());
                }
            } else if let Some((min, max, params)) = natives().functions.get(&k) {
                check_arity(cx, n, f, &format!("{name}()"), *min, *max, params, true, None);
            } else if native_function(&k) || CONSTRUCTS.contains(&k.as_str()) || cx.namespaced {
            } else if !cx.guarded("function_exists", &k) {
                cx.push(f.byte_range(), Level::Error, "unknown-function", vec![format!("{name}()")]);
            }
        }
        "scoped_call_expression" => {
            let (Some(scope), Some(mname)) = (field(n, "scope"), field(n, "name")) else { return };
            if kind(mname) != "name" {
                return;
            }
            if cx.namespaced {
                return;
            }
            let Some((ck, explicit)) = scope_class(cx, scope, n) else { return };
            if explicit && !cx.class_exists(&ck) && !reserved(&ck) && !n.has_error() {
                cx.push(scope.byte_range(), Level::Warning, "unknown-class", vec![text(scope, src).to_string()]);
                return;
            }
            if explicit && cx.only_namespaced(&ck) {
                cx.push(scope.byte_range(), Level::Weak, "unknown-class", vec![text(scope, src).to_string()]);
                return;
            }
            let m = text(mname, src);
            let label = format!("{}::{m}()", text(scope, src));
            match cx.method(&ck, m, true) {
                Found::Open => {}
                Found::No => {
                    if !cx.guarded("method_exists", m) && (explicit || cx.lineage(&ck, false).is_some()) {
                        // La classe où la méthode a été cherchée : utile quand ce n'est pas celle qu'on croit.
                        let notes = cx.look.classes(&ck).first().map(|c| Note { at: Place::Line(cx.look.class_file(c), c.line), what: "searched", arg: c.name.clone() });
                        cx.push_notes(mname.byte_range(), Level::Error, "unknown-method", vec![m.to_string(), text(scope, src).to_string()], notes.into_iter().collect());
                    }
                }
                Found::Yes(hits) => {
                    let decl = |cx: &Ctx, label: &str| hits.first().map(|(c, h)| cx.method_decl(c, h, "declared", label)).into_iter().collect::<Vec<_>>();
                    if let Some((min, max, params, _)) = merged(hits.iter().map(|(_, h)| &h.f)) {
                        check_arity(cx, n, mname, &label, min, max, &params, false, decl(cx, &label).pop());
                    }
                    check_arg_types(cx, n, &label, &hits.iter().map(|(_, h)| &h.f).collect::<Vec<_>>(), decl(cx, &label).pop());
                    let encl = enclosing_class(cx.flat, n).and_then(|c| field(c, "name")).map(|x| key(text(x, src)));
                    let related = |cx: &Ctx, owner: &str| encl.as_deref().is_some_and(|e| cx.inherits(e, owner) || cx.inherits(owner, e));
                    if explicit && hits.iter().all(|(_, h)| !h.is_static) && !hits.iter().any(|(c, _)| related(cx, &key(&c.name))) {
                        let notes = decl(cx, &label);
                        cx.push_notes(mname.byte_range(), Level::Error, "static-call-instance", vec![label.clone()], notes);
                    }
                    if hits.iter().all(|(c, h)| h.vis == Vis::Private && encl.as_deref() != Some(key(&c.name).as_str())) {
                        let notes = decl(cx, &label);
                        cx.push_notes(mname.byte_range(), Level::Error, "private-access", vec![label.clone()], notes);
                    } else if hits.iter().all(|(c, h)| h.vis == Vis::Protected && !related(cx, &key(&c.name))) {
                        let notes = decl(cx, &label);
                        cx.push_notes(mname.byte_range(), Level::Error, "protected-access", vec![label.clone()], notes);
                    }
                    if hits.iter().all(|(_, h)| h.f.deprecated) {
                        let notes = decl(cx, &label);
                        cx.push_notes(mname.byte_range(), Level::Info, "deprecated", vec![label], notes);
                    }
                }
            }
        }
        "member_call_expression" => {
            let (Some(obj), Some(mname)) = (field(n, "object"), field(n, "name")) else { return };
            if text(obj, src) != "$this" || kind(mname) != "name" {
                return;
            }
            let Some(c) = enclosing_class(cx.flat, n).filter(|c| kind(c) == "class_declaration" || kind(c) == "enum_declaration") else { return };
            let Some(cn) = field(c, "name") else { return };
            let ck = key(text(cn, src));
            let m = text(mname, src);
            match cx.method(&ck, m, false) {
                Found::Open => {}
                Found::No if cx.guarded("method_exists", m) || cx.namespaced => {}
                Found::No => cx.push(mname.byte_range(), Level::Error, "unknown-method", vec![m.to_string(), text(cn, src).to_string()]),
                Found::Yes(hits) => {
                    let decl = hits.first().map(|(c, h)| cx.method_decl(c, h, "declared", &format!("{m}()")));
                    if let Some((min, max, params, _)) = merged(hits.iter().map(|(_, h)| &h.f)) {
                        check_arity(cx, n, mname, &format!("{m}()"), min, max, &params, false, decl.clone());
                    }
                    check_arg_types(cx, n, &format!("{m}()"), &hits.iter().map(|(_, h)| &h.f).collect::<Vec<_>>(), decl);
                }
            }
        }
        "class_constant_access_expression" => {
            let (Some(scope), Some(cname)) = (n.named_child(0), n.named_child(1)) else { return };
            let c = text(cname, src);
            if c.eq_ignore_ascii_case("class") || kind(cname) != "name" || cx.namespaced {
                return;
            }
            let Some((ck, explicit)) = scope_class(cx, scope, n) else { return };
            if explicit && !cx.class_exists(&ck) && !reserved(&ck) && !n.has_error() {
                cx.push(scope.byte_range(), Level::Warning, "unknown-class", vec![text(scope, src).to_string()]);
                return;
            }
            if explicit && cx.only_namespaced(&ck) {
                cx.push(scope.byte_range(), Level::Weak, "unknown-class", vec![text(scope, src).to_string()]);
                return;
            }
            if cx.has_const(&ck, c) == Some(false) {
                cx.push(cname.byte_range(), Level::Error, "unknown-constant", vec![c.to_string(), text(scope, src).to_string()]);
            }
        }
        "object_creation_expression" => {
            let Some(cls) = n.named_child(0).filter(|x| matches!(kind(x), "name" | "qualified_name")) else { return };
            if cx.namespaced || (kind(cls) == "qualified_name" && text(cls, src).trim_start_matches('\\').contains('\\')) {
                return; // classe d'un espace de noms : d'une bibliothèque, résolue par l'autoload
            }
            let raw = text(cls, src);
            let (ck, explicit) = match raw.to_ascii_lowercase().as_str() {
                "self" | "static" | "parent" => match scope_class(cx, cls, n) {
                    Some(x) => x,
                    None => return,
                },
                _ => (key(raw), true),
            };
            if explicit && !cx.class_exists(&ck) && !reserved(&ck) && !n.has_error() {
                cx.push(cls.byte_range(), Level::Warning, "unknown-class", vec![raw.to_string()]);
                return;
            }
            if explicit && cx.only_namespaced(&ck) {
                cx.push(cls.byte_range(), Level::Weak, "unknown-class", vec![raw.to_string()]);
                return;
            }
            let defs = cx.look.classes(&ck);
            if raw.eq_ignore_ascii_case("static") {
                return;
            }
            if !defs.is_empty() && defs.iter().all(|d| d.is_abstract || d.kind != ClassKind::Class) {
                let notes = vec![Note { at: Place::Line(cx.look.class_file(defs[0]), defs[0].line), what: "declared", arg: defs[0].name.clone() }];
                cx.push_notes(cls.byte_range(), Level::Error, "instantiate-abstract", vec![raw.to_string()], notes);
                return;
            }
            if let Found::Yes(hits) = cx.method(&ck, "__construct", false)
                && let Some((min, max, params, _)) = merged(hits.iter().map(|(_, h)| &h.f))
            {
                let decl = hits.first().map(|(c, h)| cx.method_decl(c, h, "declared", &format!("{}::__construct()", c.name)));
                check_arity(cx, n, cls, &format!("new {raw}"), min, max, &params, false, decl.clone());
                check_arg_types(cx, n, &format!("new {raw}"), &hits.iter().map(|(_, h)| &h.f).collect::<Vec<_>>(), decl);
            }
        }
        "interface_declaration" | "trait_declaration" | "enum_declaration" => duplicate_members(cx, n),
        "simple_parameter" | "property_promotion_parameter" => {
            if let (Some(t), Some(v)) = (field(n, "type"), field(n, "default_value")) {
                // Le `null` implicite ne vaut que pour un paramètre simple, pas pour une propriété promue.
                default_mismatch(cx, t, v, kind(n) == "simple_parameter");
            }
        }
        "property_element" => {
            if let (Some(t), Some(v)) = (n.parent().filter(|p| kind(*p) == "property_declaration").and_then(|p| field(p, "type")), field(n, "default_value")) {
                default_mismatch(cx, t, v, false);
            }
        }
        "class_declaration" => {
            duplicate_members(cx, n);
            if !cx.namespaced {
                check_overrides(cx, n);
            }
            // Classe concrète : toutes les méthodes abstraites héritées doivent être écrites.
            if has_child(n, "abstract_modifier") {
                return;
            }
            let Some(name) = field(n, "name") else { return };
            if cx.namespaced {
                return;
            }
            let ck = key(text(name, src));
            let Some(line) = cx.lineage(&ck, false) else { return };
            let concrete: HashSet<String> = line.iter().filter(|c| c.kind != ClassKind::Interface).flat_map(|c| c.methods.iter().filter(|m| !m.is_abstract).map(|m| m.f.name.to_ascii_lowercase())).collect();
            let mut missing: Vec<String> = Vec::new();
            let mut notes = Vec::new();
            for c in &line {
                for m in c.methods.iter().filter(|m| m.is_abstract) {
                    let l = m.f.name.to_ascii_lowercase();
                    if !concrete.contains(&l) && !missing.iter().any(|x| x.eq_ignore_ascii_case(&m.f.name)) {
                        missing.push(m.f.name.clone());
                        // Où chaque méthode à écrire est déclarée (classe abstraite ou interface).
                        notes.push(cx.method_decl(c, m, "abstract", &format!("{}::{}()", c.name, m.f.name)));
                    }
                }
            }
            if !missing.is_empty() {
                missing.sort();
                notes.truncate(6);
                let shown = missing.iter().take(4).map(|m| format!("{m}()")).collect::<Vec<_>>().join(", ");
                cx.push_notes(name.byte_range(), Level::Error, "abstract-missing", vec![text(name, src).to_string(), shown], notes);
            }
        }
        "if_statement" | "while_statement" | "else_if_clause" => {
            let Some(cond) = field(n, "condition") else { return };
            let inner = if kind(cond) == "parenthesized_expression" { cond.named_child(0) } else { Some(cond) };
            if let Some(a) = inner.filter(|a| kind(a) == "assignment_expression")
                && let Some(r) = field(a, "right")
                && is_literal(r, src)
            {
                cx.push(a.byte_range(), Level::Warning, "assign-in-condition", vec![text(a, src).to_string()]);
            }
        }
        "array_creation_expression" => {
            let mut seen: HashMap<String, Range<usize>> = HashMap::new();
            let mut c = n.walk();
            for el in n.named_children(&mut c).filter(|e| kind(e) == "array_element_initializer") {
                if el.named_child_count() != 2 {
                    continue;
                }
                let Some(k) = el.named_child(0) else { continue };
                let Some(v) = literal_key(k, src) else { continue };
                match seen.get(&v) {
                    Some(first) => {
                        let notes = vec![Note::here(first.clone(), "first", text(k, src))];
                        cx.push_notes(k.byte_range(), Level::Warning, "duplicate-key", vec![text(k, src).to_string()], notes);
                    }
                    None => {
                        seen.insert(v, k.byte_range());
                    }
                }
            }
        }
        "switch_block" => {
            let mut seen: HashMap<String, Range<usize>> = HashMap::new();
            let mut c = n.walk();
            for cs in n.named_children(&mut c).filter(|e| kind(e) == "case_statement") {
                let Some(v) = field(cs, "value") else { continue };
                let Some(k) = literal_key(v, src) else { continue };
                match seen.get(&k) {
                    Some(first) => {
                        let notes = vec![Note::here(first.clone(), "first", text(v, src))];
                        cx.push_notes(v.byte_range(), Level::Warning, "duplicate-case", vec![text(v, src).to_string()], notes);
                    }
                    None => {
                        seen.insert(k, v.byte_range());
                    }
                }
            }
        }
        "binary_expression" => {
            let (Some(l), Some(r)) = (field(n, "left"), field(n, "right")) else { return };
            let op = src.get(l.end_byte()..r.start_byte()).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("").trim();
            let simple = |x: Node| matches!(kind(x), "variable_name" | "member_access_expression" | "subscript_expression") && !text(x, src).contains('(');
            if matches!(op, "==" | "===" | "!=" | "!==" | "<>" | "<" | ">" | "<=" | ">=") && simple(l) && text(l, src) == text(r, src) {
                cx.push(n.byte_range(), Level::Warning, "self-compare", vec![text(n, src).to_string()]);
            }
        }
        "formal_parameters" => {
            let mut c = n.walk();
            let ps: Vec<Node> = n.named_children(&mut c).filter(|p| kind(p).ends_with("parameter")).collect();
            let last_required = ps.iter().rposition(|p| kind(p) != "variadic_parameter" && field(p, "default_value").is_none());
            if let Some(lr) = last_required {
                for p in &ps[..lr] {
                    if let Some(d) = field(p, "default_value") {
                        let name = field(p, "name").map(|x| text(x, src)).unwrap_or("");
                        cx.push(d.byte_range(), Level::Warning, "optional-before-required", vec![name.to_string()]);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Les anomalies d'un fichier PHP.
pub fn check(root: Node, src: &[u8], look: &dyn Lookup) -> Vec<Finding> {
    check_flat(&Flat::new(root), src, look)
}

/// [`check`] sur les nœuds déjà relevés du fichier (relevé partagé avec [`declarations_flat`]).
pub fn check_flat(flat: &Flat, src: &[u8], look: &dyn Lookup) -> Vec<Finding> {
    let root = flat.root();
    let file_text = std::str::from_utf8(src).unwrap_or("");
    let mut imported = HashSet::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if kind(n) == "namespace_use_clause" {
            let last = field(n, "alias").or_else(|| n.named_child(n.named_child_count().saturating_sub(1) as u32));
            if let Some(x) = last {
                imported.insert(key(text(x, src)));
            }
        }
        if kind(n) == "namespace_use_declaration"
            || kind(n) == "program"
            || kind(n) == "namespace_definition"
            || kind(n) == "compound_statement" && n.parent().is_some_and(|p| kind(p) == "namespace_definition")
            || kind(n) == "namespace_use_group"
        {
            let mut c = n.walk();
            stack.extend(n.named_children(&mut c));
        }
    }
    let namespaced = {
        let mut c = root.walk();
        root.named_children(&mut c).any(|n| kind(n) == "namespace_definition")
    };
    // Les nœuds relevés une fois, reparcourus par chaque famille d'inspections.
    let lower = file_text.to_ascii_lowercase();
    let guards = GUARDS.map(|g| memchr::memmem::find(lower.as_bytes(), g.as_bytes()).is_some());
    let mut cx = Ctx { look, flat, src, imported, namespaced, lower, guards, out: Vec::new() };
    flat.walk(0, |i, n, k| {
        if flat.broken(i) {
            return false;
        }
        visit(&mut cx, n, k);
        true
    });
    // `db::row()` sans ligne : false dans l'ancienne API ; une version typée qui renvoie
    // toujours un tableau ne laisse rien à vérifier.
    let row_may_fail = match cx.method(&key("db"), "row", true) {
        Found::Yes(hits) => hits.iter().any(|(_, h)| h.f.may_fail()),
        _ => true,
    };
    crate::phpflow::check_flat(flat, src, row_may_fail, &mut cx.out);
    let mut logic = Vec::new();
    crate::phplogic::check_flat_with(flat, src, &|call| cx.never_returns(call), &mut logic);
    cx.out.extend(logic);
    crate::apiknow::check_flat(flat, src, &mut cx.out);
    if let Some(n) = look.norms() {
        crate::beliefs::check_flat(flat, src, n, &mut cx.out);
    }
    crate::phpsec::check_flat(flat, src, &mut cx.out);
    // Une donnée de la requête dans le SQL : l'injection suivie (avec son chemin) suffit, l'écart
    // à la convention du projet au même endroit, ou sur son chemin (la chaîne SQL construite une
    // ligne plus haut), ne la répète pas.
    let injected: Vec<Range<usize>> = cx
        .out
        .iter()
        .filter(|f| f.code == "sql-injection")
        .flat_map(|f| std::iter::once(f.range.clone()).chain(f.notes.iter().filter_map(|n| if let Place::Here(r) = &n.at { Some(r.clone()) } else { None })))
        .collect();
    cx.out.retain(|f| f.code != "learned-raw-sql" || !injected.iter().any(|r| r.start < f.range.end && f.range.start < r.end));
    cx.out.sort_by_key(|f| f.range.start);
    cx.out
}

/// Tous les fichiers à la fois, sur tous les cœurs : chaque fichier est lu, analysé et
/// vérifié par un fil de rayon.
pub fn check_all<P: AsRef<std::path::Path> + Sync>(files: &[P], look: &dyn Lookup) -> Vec<(usize, Vec<Finding>)> {
    files
        .par_iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let text = std::fs::read_to_string(p.as_ref()).ok()?;
            if text.len() > 3 << 20 {
                return None;
            }
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&crate::syntax::php_language()).ok()?;
            let tree = parser.parse(&text, None)?;
            let found = check(tree.root_node(), text.as_bytes(), look);
            Some((i, found))
        })
        .collect()
}

/// Les noms qu'une vérification a demandés à l'index (clés de [`key`]), triés : le résultat d'un
/// fichier ne dépend du reste du projet que par les déclarations de ces noms (et par les
/// conventions apprises et composer.lock). Une déclaration changée ailleurs ne fait revérifier
/// que les fichiers qui l'ont demandée.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub functions: Vec<String>,
    pub classes: Vec<String>,
}

/// L'index, en notant chaque nom demandé.
struct Recorder<'a> {
    look: &'a dyn Lookup,
    functions: std::sync::Mutex<HashSet<String>>,
    classes: std::sync::Mutex<HashSet<String>>,
}

impl Recorder<'_> {
    fn note(set: &std::sync::Mutex<HashSet<String>>, k: &str) {
        let mut set = set.lock().unwrap_or_else(|e| e.into_inner());
        if !set.contains(k) {
            set.insert(k.to_string());
        }
    }

    fn asked(self) -> Asked {
        let sorted = |m: std::sync::Mutex<HashSet<String>>| {
            let mut v: Vec<String> = m.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().collect();
            v.sort_unstable();
            v
        };
        Asked { functions: sorted(self.functions), classes: sorted(self.classes) }
    }
}

impl Lookup for Recorder<'_> {
    fn functions(&self, k: &str) -> Vec<&FnInfo> {
        Self::note(&self.functions, k);
        self.look.functions(k)
    }
    fn classes(&self, k: &str) -> Vec<&ClassInfo> {
        Self::note(&self.classes, k);
        self.look.classes(k)
    }
    fn in_vendor(&self, k: &str) -> bool {
        self.look.in_vendor(k)
    }
    fn norms(&self) -> Option<&crate::beliefs::Norms> {
        self.look.norms()
    }
    fn class_file(&self, c: &ClassInfo) -> Option<std::path::PathBuf> {
        self.look.class_file(c)
    }
    fn function_file(&self, f: &FnInfo) -> Option<std::path::PathBuf> {
        self.look.function_file(f)
    }
}

/// [`check_all`], avec pour chaque fichier les noms demandés à l'index ([`Asked`]).
pub fn check_all_asked<P: AsRef<std::path::Path> + Sync>(files: &[P], look: &dyn Lookup) -> Vec<(usize, Vec<Finding>, Asked)> {
    files
        .par_iter()
        .enumerate()
        .filter_map(|(i, p)| {
            let text = std::fs::read_to_string(p.as_ref()).ok()?;
            if text.len() > 3 << 20 {
                return None;
            }
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&crate::syntax::php_language()).ok()?;
            let tree = parser.parse(&text, None)?;
            let rec = Recorder { look, functions: Default::default(), classes: Default::default() };
            let found = check(tree.root_node(), text.as_bytes(), &rec);
            Some((i, found, rec.asked()))
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[derive(Default)]
    struct Mem {
        d: Decls,
    }

    impl Lookup for Mem {
        fn functions(&self, k: &str) -> Vec<&FnInfo> {
            self.d.functions.iter().filter(|f| key(&f.name) == k).collect()
        }
        fn classes(&self, k: &str) -> Vec<&ClassInfo> {
            self.d.classes.iter().filter(|c| key(&c.name) == k).collect()
        }
        fn in_vendor(&self, k: &str) -> bool {
            k == "tcpdf"
        }
    }

    pub(crate) fn run(code: &str) -> Vec<(&'static str, String)> {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&crate::syntax::php_language()).unwrap();
        let tree = parser.parse(code, None).unwrap();
        let look = Mem { d: declarations(tree.root_node(), code.as_bytes()) };
        check(tree.root_node(), code.as_bytes(), &look).into_iter().map(|f| (f.code, code[f.range].to_string())).collect()
    }

    fn codes(code: &str) -> Vec<&'static str> {
        run(code).into_iter().map(|(c, _)| c).collect()
    }

    /// Les étapes du premier constat `which` : (rôle, texte visé ou ligne, argument).
    fn notes(code: &str, which: &str) -> Vec<(&'static str, String, String)> {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&crate::syntax::php_language()).unwrap();
        let tree = parser.parse(code, None).unwrap();
        let look = Mem { d: declarations(tree.root_node(), code.as_bytes()) };
        let found = check(tree.root_node(), code.as_bytes(), &look);
        let f = found.into_iter().find(|f| f.code == which).unwrap_or_else(|| panic!("pas de {which}"));
        f.notes
            .into_iter()
            .map(|n| {
                let at = match n.at {
                    Place::Here(r) => code[r].to_string(),
                    Place::Line(_, l) => format!("l{l}"),
                };
                (n.what, at, n.arg)
            })
            .collect()
    }

    /// `code` vérifié avec, en plus de ses déclarations, celles d'un autre fichier `other`.
    fn run_with(other: &str, code: &str) -> Vec<(&'static str, Level, String)> {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&crate::syntax::php_language()).unwrap();
        let lib = parser.parse(other, None).unwrap();
        let tree = parser.parse(code, None).unwrap();
        let mut d = declarations(lib.root_node(), other.as_bytes());
        d.classes.extend(declarations(tree.root_node(), code.as_bytes()).classes);
        let look = Mem { d };
        check(tree.root_node(), code.as_bytes(), &look).into_iter().map(|f| (f.code, f.level, code[f.range].to_string())).collect()
    }

    #[test]
    fn native_class_is_not_its_namespaced_homonym() {
        // `NumberFormatter` hors espace de noms : celle d'intl, pas celle de PhpSpreadsheet.
        let lib = "<?php\nnamespace PhpOffice\\Sheet;\nclass NumberFormatter { const OTHER = 1; public static function format() {} }\n";
        let r = run_with(lib, "<?php\nNumberFormatter::SPELLOUT;\nNumberFormatter::create('fr', 5);\n");
        assert_eq!(r, vec![]);
        // Importée : c'est bien elle.
        let r = run_with(lib, "<?php\nuse PhpOffice\\Sheet\\NumberFormatter;\nNumberFormatter::SPELLOUT;\n");
        assert_eq!(r, vec![("unknown-constant", Level::Error, "SPELLOUT".to_string())]);
    }

    #[test]
    fn global_name_does_not_reach_a_namespaced_class() {
        let lib = "<?php\nnamespace App\\Core;\nfinal class Db { public function run(int $x) {} }\n";
        let braced = "<?php\nnamespace App\\Core { class Db { public function run(int $x) {} } }\nnamespace { class Other {} }\n";
        // Hors espace de noms, `db` est `\db` : pas la classe `App\Core\Db`. Ni « méthode
        // inconnue », ni « pas statique », ni arité : la classe elle-même manque (un alias peut
        // la fournir : faible).
        let code = "<?php\ndb::rows('x');\ndb::run();\nnew Db();\ndb::X;\n";
        for l in [lib, braced] {
            let r = run_with(l, code);
            assert_eq!(r, vec![
                ("unknown-class", Level::Weak, "db".to_string()),
                ("unknown-class", Level::Weak, "db".to_string()),
                ("unknown-class", Level::Weak, "Db".to_string()),
                ("unknown-class", Level::Weak, "db".to_string()),
            ]);
        }
        // Importée : c'est bien elle.
        let r = run_with(lib, "<?php\nuse App\\Core\\Db;\ndb::rows('x');\n");
        assert_eq!(r, vec![("unknown-method", Level::Error, "rows".to_string())]);
        // L'espace global de `namespace { … }` : la classe y est atteinte par son nom.
        let r = run_with(braced, "<?php\nother::nope();\n");
        assert_eq!(r, vec![("unknown-method", Level::Error, "nope".to_string())]);
    }

    #[test]
    fn raw_sql_against_the_norm_is_not_repeated_along_an_injection() {
        struct Normed {
            d: Decls,
            norms: crate::beliefs::Norms,
        }
        impl Lookup for Normed {
            fn functions(&self, k: &str) -> Vec<&FnInfo> {
                self.d.functions.iter().filter(|f| key(&f.name) == k).collect()
            }
            fn classes(&self, k: &str) -> Vec<&ClassInfo> {
                self.d.classes.iter().filter(|c| key(&c.name) == k).collect()
            }
            fn in_vendor(&self, _: &str) -> bool {
                false
            }
            fn norms(&self) -> Option<&crate::beliefs::Norms> {
                Some(&self.norms)
            }
        }
        let mut learn = String::from("<?php\nclass A {\n");
        for i in 0..20 {
            learn.push_str(&format!("  #[ajax]\n  public function a{i}(array $args): array {{\n    $id = (int)$args['id'];\n    return db::rows(\"SELECT * FROM t WHERE id=$id\");\n  }}\n"));
        }
        learn.push_str("}\n");
        // La chaîne SQL construite une ligne avant la requête : une seule alerte, l'injection.
        let src = "<?php\nclass B {\n  #[ajax]\n  public function b(array $args): array {\n    $sql = \"SELECT * FROM t WHERE id IN ($args[ids])\";\n    return db::rows($sql);\n  }\n}\n";
        let parse = |s: &str| {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&crate::syntax::php_language()).unwrap();
            parser.parse(s, None).unwrap()
        };
        let (tl, ts) = (parse(&learn), parse(src));
        let all = [crate::beliefs::facts(tl.root_node(), learn.as_bytes()), crate::beliefs::facts(ts.root_node(), src.as_bytes())];
        let norms = crate::beliefs::Norms::build(all.iter().enumerate().map(|(i, f)| (std::path::Path::new(["a.php", "b.php"][i]), f)));
        let look = Normed { d: declarations(ts.root_node(), src.as_bytes()), norms };
        let found: Vec<&str> = check(ts.root_node(), src.as_bytes(), &look).into_iter().map(|f| f.code).filter(|c| c.contains("sql")).collect();
        assert_eq!(found, vec!["sql-injection"]);
    }

    #[test]
    fn parent_of_the_same_short_name_is_another_class() {
        // Conteneur compilé de PHP-DI : le parent, de vendor, porte le même nom court.
        let src = "<?php\nclass CompiledContainer extends DI\\CompiledContainer {\n  protected function get1() { return $this->resolveFactory(1); }\n}\n";
        assert!(!codes(src).contains(&"unknown-method"), "{:?}", codes(src));
        // Une méthode absente d'une ascendance connue reste signalée.
        let src = "<?php\nclass A {}\nclass B extends A {\n  function f() { return $this->nope(); }\n}\n";
        assert_eq!(codes(src), vec!["unknown-method"]);
    }

    #[test]
    fn notes_explain_findings() {
        // Le chemin d'une donnée de la requête : l'entrée, puis chaque variable traversée.
        let src = "<?php\nfunction f() {\n  $id = $_GET['id'];\n  $q = 'SELECT * FROM t WHERE id=' . trim($id);\n  db::query($q);\n}\n";
        let n = notes(src, "sql-injection");
        assert_eq!(n, vec![("source", "$_GET['id']".into(), "$_GET['id']".into()), ("via", "$id".into(), "$id".into()), ("via", "$q".into(), "$q".into())]);
        // Directement dans l'appel : rien à expliquer.
        assert!(notes("<?php\nfunction f() { echo $_GET['x']; }\n", "xss").is_empty());
        // Le mauvais nombre d'arguments : la déclaration.
        let n = notes("<?php\n\nfunction g($a, $b) {}\ng(1);\n", "too-few-args");
        assert_eq!(n, vec![("declared", "l2".into(), "g()".into())]);
        // Clé en double : la première.
        let n = notes("<?php\n$a = ['k' => 1, 'x' => 2, 'k' => 3];\n", "duplicate-key");
        assert_eq!(n.len(), 1);
        assert_eq!((n[0].0, n[0].1.as_str()), ("first", "'k'"));
        // Méthode abstraite non écrite : où elle est déclarée.
        let n = notes("<?php\nabstract class A {\n  abstract function run();\n}\nclass B extends A {}\n", "abstract-missing");
        assert_eq!(n, vec![("abstract", "l2".into(), "A::run()".into())]);
        // db::row() : la variable qui reçoit le résultat.
        let n = notes("<?php\nfunction f($id) {\n  $r = db::row(\"SELECT * FROM t WHERE id=$id\");\n  return $r['x'];\n}\n", "unchecked-db-row");
        assert_eq!(n[0].0, "assigned");
    }

    #[test]
    fn swapped_arguments() {
        let src = "<?php\nfunction period($date_debut, $date_fin, $label = '') {}\nclass R {\n  public $dateFin;\n  function m($debut) {\n    period($this->dateFin, $debut);\n    period($date_fin, $date_debut, 'x');\n    period($a, $b);\n    period($date_fin, $x);\n  }\n  function n() { period($date_debut, $date_fin); }\n}\n";
        let found: Vec<String> = run(src).into_iter().filter(|(c, _)| *c == "swapped-args").map(|(_, t)| t).collect();
        // `$this->dateFin` vaut `date_fin`, mais `$debut` n'est pas `date_debut` : rien. Seul le
        // croisement complet compte.
        assert_eq!(found, vec!["$date_fin, $date_debut"]);
        // Le même appel fait aussi dans l'ordre, dans la même fonction : les deux sens, exprès
        // (synchronisation dans un sens puis dans l'autre).
        let src = "<?php\nclass S {\n  function copy_dir($dir1, $dir2) {}\n  function sync($dir1, $dir2) {\n    $this->copy_dir($dir1, $dir2);\n    $this->copy_dir($dir2, $dir1);\n  }\n}\n";
        assert!(!codes(src).contains(&"swapped-args"), "{:?}", codes(src));
        // Fonction de PHP : leurs noms de paramètres aussi.
        let src = "<?php\nfunction f($needle, $haystack) { return in_array($haystack, $needle); }\n";
        assert_eq!(codes(src), vec!["swapped-args"]);
    }

    #[test]
    fn db_row_typed_array_is_not_checked() {
        let body = "function f($id) {\n  $r = db::row(\"SELECT * FROM t WHERE id=$id\");\n  return $r['x'];\n}\n";
        let old = format!("<?php\nclass db {{ public static function row(string $sql) {{ }} }}\n{body}");
        assert!(codes(&old).contains(&"unchecked-db-row"));
        let falsy = format!("<?php\nclass db {{ public static function row(string $sql): array|false {{ }} }}\n{body}");
        assert!(codes(&falsy).contains(&"unchecked-db-row"));
        let typed = format!("<?php\nclass db {{ public static function row(string $sql): array {{ }} }}\n{body}");
        assert!(!codes(&typed).contains(&"unchecked-db-row"), "{:?}", codes(&typed));
    }

    #[test]
    fn arity_of_calls() {
        let src = "<?php
function two($a, $b, $c = 1) {}
function any() { return func_get_args(); }
two(1); two(1, 2); two(1, 2, 3, 4); two(...$x); any(1, 2, 3);
two(1, c: 3); two(a: 1, b: 2); two(1, 2, d: 4);
strlen(); strlen('a', 'b'); str_replace('a', 'b', 'c');
class K { function __construct(int $x) {} static function s($a) {} function i() {} }
new K(); new K(1); K::s(); K::s(1);
";
        let r = run(src);
        let c: Vec<_> = r.iter().map(|(c, t)| format!("{c}:{t}")).collect();
        assert_eq!(c, vec![
            "too-few-args:two",
            "too-many-args:(1, 2, 3, 4)",
            "too-few-args:two",
            "named-arg-unknown:d",
            "too-few-args:strlen",
            "too-many-args:('a', 'b')",
            "too-few-args:K",
            "too-few-args:s",
        ], "{r:?}");
    }

    #[test]
    fn unknown_names_and_fatal_errors() {
        let src = "<?php
use Vendor\\Thing;
abstract class Base { abstract function run(); function inst() {} private static function hidden() {} const A = 1; }
class Child extends Base { function run() {} function go() { parent::inst(); $this->inst(); $this->nope(); self::A; self::B; } }
class Missing extends Base {}
interface I { function m(); }
class Impl implements I { function m() {} }
class Magic { function __call($n, $a) {} function x() { $this->whatever(); } }
nofunc(); if (function_exists('maybe')) { maybe(); }
new Base(); new Unknown(); new Thing(); new TCPDF(); new DateTime(); new I();
Base::inst(); Base::hidden(); Base::A; Base::Z; Base::class; Ghost::x();
";
        let r: Vec<String> = run(src).iter().filter(|(c, _)| *c != "unused-private").map(|(c, t)| format!("{c}:{t}")).collect();
        assert_eq!(r, vec![
            "unknown-method:nope",
            "unknown-constant:B",
            "abstract-missing:Missing",
            "unknown-function:nofunc",
            "instantiate-abstract:Base",
            "unknown-class:Unknown",
            "instantiate-abstract:I",
            "static-call-instance:inst",
            "private-access:hidden",
            "unknown-constant:Z",
            "unknown-class:Ghost",
        ]);
    }

    /// Les erreurs que PHP lève en chargeant le fichier (chacune vérifiée avec php 8.5).
    #[test]
    fn errors_at_load() {
        // Seulement les constats de chargement (les exemples déclenchent aussi `unused-private`…).
        let codes = |c: &str| codes(c).into_iter().filter(|k| matches!(*k, "incompatible-override" | "extends-final" | "duplicate-member" | "default-type-mismatch")).collect::<Vec<_>>();
        let bad = [
            "class A { function f($a, $b) {} } class B extends A { function f(array $args) {} }",
            "class A { function f($a) {} } class B extends A { function f($a, $b) {} }",
            "class A { function f($a, $b) {} } class B extends A { function f($a) {} }",
            "class A { function f(int $a) {} } class B extends A { function f(float $a) {} }",
            "class A { function f($a) {} } class B extends A { function f(int $a) {} }",
            "class A { function f(?int $a) {} } class B extends A { function f(int $a) {} }",
            "class A { function f(): int {} } class B extends A { function f() {} }",
            "class A { function f(): void {} } class B extends A { function f() {} }",
            "class A { function f(): int {} } class B extends A { function f(): string {} }",
            "class A { static function f() {} } class B extends A { function f() {} }",
            "class A { function f() {} } class B extends A { private function f() {} }",
            "class A { final function f() {} } class B extends A { function f() {} }",
            "interface I { function f($a); } class B implements I { function f($a, $b) {} }",
            "abstract class A { abstract function __construct($a); } class B extends A { function __construct($a, $b) {} }",
        ];
        for code in bad {
            assert_eq!(codes(&format!("<?php\n{code}\n")), vec!["incompatible-override"], "{code}");
        }
        let good = [
            "class A { function f(int $a) {} } class B extends A { function f($a) {} }",
            "class A { function f() {} } class B extends A { function f(): int {} }",
            "class A { function f($a) {} } class B extends A { function f($a, $b = 1) {} }",
            "class A { function f() {} } class B extends A { function f(...$x) {} }",
            "class A { function f(?int $a) {} } class B extends A { function f(mixed $a) {} }",
            "class A { function f(int $a) {} } class B extends A { function f(int|string $a) {} }",
            "class A { function f(): ?int {} } class B extends A { function f(): int {} }",
            "class A { function __construct($a) {} } class B extends A { function __construct($a, $b) {} }",
            "class A { private function f($a) {} } class B extends A { function f($a, $b) {} }",
            "trait T { function f($a) {} } class A { use T; function f($a, $b) {} }",
            // Docbloc ou classe : PHP ne compare que les types natifs connus.
            "class A { function f(Foo $a) {} } class B extends A { function f(Bar $a) {} }",
            "class A { /** @param int $a */ function f($a) {} } class B extends A { /** @param string $a */ function f($a) {} }",
        ];
        for code in good {
            assert_eq!(codes(&format!("<?php\n{code}\n")), Vec::<&str>::new(), "{code}");
        }
        assert_eq!(codes("<?php\nfinal class A {} class B extends A {}\n"), vec!["extends-final"]);
        assert_eq!(codes("<?php\nclass A { function f() {} function F() {} }\n"), vec!["duplicate-member"]);
        assert_eq!(codes("<?php\nclass A { const X = 1; const X = 2; public $p; public $p; }\n"), vec!["duplicate-member", "duplicate-member"]);
        for code in ["function f(int $x = \"a\") {}", "function f(bool $x = 0) {}", "function f(int|string $x = 1.5) {}", "class A { public string $x = null; }", "class A { public ?string $x = 1; }", "class A { function __construct(public string $x = null) {} }"] {
            assert_eq!(codes(&format!("<?php\n{code}\n")), vec!["default-type-mismatch"], "{code}");
        }
        for code in ["function f(string $x = null) {}", "function f(float $x = 1) {}", "function f(int $x = -1, ?array $a = null, $u = 'x') {}", "function f(int $x = PHP_INT_MAX) {}", "class A { public ?string $x = null; public float $f = 2; }"] {
            assert_eq!(codes(&format!("<?php\n{code}\n")), Vec::<&str>::new(), "{code}");
        }
        // L'ancêtre dans un autre fichier.
        let r = run_with("<?php\nclass form { public function delete($id, $table) {} }\n", "<?php\nclass clients extends form {\n  public function delete(array $args) {}\n}\n");
        assert_eq!(r, vec![("incompatible-override", Level::Error, "delete".to_string())]);
    }

    /// Une valeur littérale que le type natif du paramètre refuse : TypeError à l'appel (php 8.5).
    #[test]
    fn literal_argument_refused_by_the_parameter_type() {
        let codes = |c: &str| codes(c).into_iter().filter(|k| *k == "arg-type-mismatch").count();
        for call in ["f('')", "f('12abc')", "f(null)", "f([])", "g(1, 'x')", "h(null)", "h([])", "a('')", "a(1)", "f(x: 'abc')", "new C('')", "C::s([])"] {
            let code = format!("<?php\nfunction f(int $x) {{}}\nfunction g($a, int $x) {{}}\nfunction h(string $s) {{}}\nfunction a(array $a) {{}}\nclass C {{ function __construct(int $i = 0) {{}} function m(string $s) {{}} static function s(string $s) {{}} }}\n{call};\n");
            assert!(codes(&code) >= 1, "{call}");
        }
        for call in ["f('12')", "f(' 12')", "f(1.5)", "f(true)", "f('1e3')", "h(12)", "h(true)", "n(null)", "o(null)", "u(null)", "u('a')", "v(1, 2, 'x')", "f(\"$y\")", "f(PHP_INT_MAX)", "k('a')"] {
            let code = format!("<?php\nfunction f(int $x) {{}}\nfunction h(string $s) {{}}\nfunction n(?int $x) {{}}\nfunction o(int $x = null) {{}}\nfunction u(int|string|null $x) {{}}\nfunction v(int ...$n) {{}}\nfunction k(bool $b) {{}}\n{call};\n");
            assert_eq!(codes(&code), 0, "{call}");
        }
        assert_eq!(codes("<?php\nclass C { function m(string $s) { $this->m(null); } }\n"), 1);
        // strict_types : int pour float seulement.
        assert_eq!(codes("<?php\ndeclare(strict_types=1);\nfunction h(string $s) {}\nfunction g(float $f) {}\nh(12);\ng(1);\n"), 1);
        // Déclarations homonymes : seulement si toutes refusent.
        let r = run_with("<?php\nfunction f($x) {}\n", "<?php\nfunction f(int $x) {}\nf('a');\n");
        assert!(r.iter().all(|(c, _, _)| *c != "arg-type-mismatch"), "{r:?}");
    }

    #[test]
    fn small_mistakes() {
        let src = "<?php
if ($a = 1) {} if ($row = db::row()) {} while ($x = 'a') {}
$t = ['a' => 1, 'b' => 2, 'a' => 3, 1 => 'x', '1' => 'y', 'c'];
switch ($v) { case 'x': break; case 'y': break; case 'x': break; }
$a == $a; $a == $b; $o->p === $o->p; f() == f();
function opt($a = 1, $b) {}
";
        let c = codes(src);
        assert_eq!(c.iter().filter(|c| **c == "assign-in-condition").count(), 2, "{c:?}");
        assert_eq!(c.iter().filter(|c| **c == "duplicate-key").count(), 2, "{c:?}");
        assert_eq!(c.iter().filter(|c| **c == "duplicate-case").count(), 1, "{c:?}");
        assert_eq!(c.iter().filter(|c| **c == "self-compare").count(), 2, "{c:?}");
        assert_eq!(c.iter().filter(|c| **c == "optional-before-required").count(), 1, "{c:?}");
    }
}

/// Mots réservés de PHP : jamais des noms de classe (un arbre en cours de frappe peut en
/// mettre un à la place d'un nom).
fn reserved(k: &str) -> bool {
    matches!(
        k,
        "return" | "if" | "else" | "elseif" | "echo" | "print" | "new" | "function" | "fn" | "class" | "foreach" | "for" | "while" | "do" | "switch" | "case" | "default" | "break" | "continue" | "throw" | "try" | "catch" | "finally" | "use" | "namespace" | "global" | "static" | "const" | "public" | "private" | "protected" | "abstract" | "final" | "match" | "yield" | "include" | "require" | "include_once" | "require_once" | "and" | "or" | "xor" | "instanceof" | "clone" | "list" | "array" | "isset" | "unset" | "empty" | "exit" | "die" | "eval" | "goto" | "declare" | "enddeclare" | "endif" | "endfor" | "endforeach" | "endwhile" | "endswitch" | "insteadof" | "interface" | "trait" | "enum" | "extends" | "implements" | "var"
    )
}

#[cfg(test)]
mod keyword_tests {
    #[test]
    fn return_is_never_a_class() {
        for src in [
            "<?php\nclass A { function f() { $res = db::row($sql);\n return $res && is_array($res) ? $res :['status' => 1, 'name' => ''];\n } }\n",
            "<?php\nclass A { function f() { $res = db::row($sql);\n return $res && is_array($res) ? $res :['status' => 1, 'name' => '']\n } }\n",
            "<?php\nclass A { function f() { $res = db::row($sql);\n return $res && is_array($res) ? $res :\n } }\n",
            "<?php\nclass A { function f() { $res = db::row($sql)\n return $res && is_array($res) ? $res :[];\n } }\n",
            "<?php\nclass A { function f() { $res = db::\n return $res;\n } }\n",
        ] {
            let r = super::tests::run(src);
            assert!(!r.iter().any(|(_, t)| t.eq_ignore_ascii_case("return")), "{src}\n{r:?}");
        }
        // La ligne tapée caractère par caractère, et chaque ligne voisine incomplète.
        let head = "<?php\nclass A {\n#[ajax]\npublic function get_salesman(array $args): array {\n    if (users::role() > 4 || !users::auth(9)) return ['status' => 0, 'msg' => \"x\"];\n    $cltid = (int)$args['client_id'];\n    $sql = \"SELECT 1\";\n    $res = db::row($sql);\n";
        let line = "    return $res && is_array($res) ? $res :['status' => 1, 'name' => '', 'email' => ''];";
        for k in 0..=line.len() {
            if !line.is_char_boundary(k) {
                continue;
            }
            for tail in ["\n}\n}\n", "\n}\n\n/** x */\npublic static function set_mailopen(int $client_id, bool $state): void {\n}\n}\n"] {
                let src = format!("{head}{}{tail}", &line[..k]);
                let r = super::tests::run(&src);
                assert!(!r.iter().any(|(_, t)| t.eq_ignore_ascii_case("return")), "{}\n{r:?}", &line[..k]);
            }
        }
    }
}

#[cfg(test)]
mod incremental_tests {
    use super::*;

    /// Le texte tapé caractère par caractère dans un Document : l'arbre incrémental doit
    /// donner les mêmes constats qu'une analyse neuve.
    #[test]
    fn incremental_tree_matches_fresh_parse() {
        let head = "<?php\nclass A {\n#[ajax]\npublic function get_salesman(array $args): array {\n    if (users::role() > 4 || !users::auth(9)) return ['status' => 0, 'msg' => \"x\"];\n    $cltid = (int)$args['client_id'];\n    $sql = \"SELECT 1\";\n    $res = db::row($sql);\n    \n}\n}\n";
        let line = "return $res && is_array($res) ? $res :['status' => 1, 'name' => '', 'email' => ''];";
        let mut doc = crate::Document::new(head, crate::Language::Php);
        let mut at = doc.rope.byte_to_char(head.find("    \n}").unwrap() + 4);
        for ch in line.chars() {
            doc.apply(vec![(at..at, ch.to_string())], crate::history::Kind::Typing);
            at += 1;
            let text = doc.rope.to_string();
            let tree = doc.tree().unwrap();
            let look = |src: &str| {
                let mut p = tree_sitter::Parser::new();
                p.set_language(&crate::syntax::php_language()).unwrap();
                p.parse(src, None).unwrap()
            };
            let fresh = look(&text);
            let decls = declarations(fresh.root_node(), text.as_bytes());
            struct M(Decls);
            impl Lookup for M {
                fn functions(&self, k: &str) -> Vec<&FnInfo> {
                    self.0.functions.iter().filter(|f| key(&f.name) == k).collect()
                }
                fn classes(&self, k: &str) -> Vec<&ClassInfo> {
                    self.0.classes.iter().filter(|c| key(&c.name) == k).collect()
                }
                fn in_vendor(&self, _: &str) -> bool {
                    false
                }
            }
            let m = M(decls);
            let a: Vec<String> = check(tree.root_node(), text.as_bytes(), &m).into_iter().map(|f| format!("{}:{}", f.code, &text[f.range])).collect();
            let b: Vec<String> = check(fresh.root_node(), text.as_bytes(), &m).into_iter().map(|f| format!("{}:{}", f.code, &text[f.range])).collect();
            assert_eq!(a, b, "après « {} »", &text[text.find("    return").unwrap_or(0)..].lines().next().unwrap_or(""));
        }
    }
}
