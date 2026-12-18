//! Inférence de types légère, pour la navigation : le type d'une variable (`new X`, `@var`,
//! `@param`, paramètres typés, `catch`, `instanceof`, `foreach` sur une liste typée), d'une
//! propriété, du retour d'un appel de méthode ou de fonction. PHP d'abord ; Python et
//! JavaScript / TypeScript pour les cas simples (`X()`, `new X()`, annotations).
//!
//! Le principe est celui des inspections : ne rien dire quand on ne sait pas. Une variable
//! affectée plusieurs fois prend le type de la dernière affectation dont le type est connu
//! avant la position demandée.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rustc_hash::FxHashMap;

use tree_sitter::Node;

use crate::Language;
use crate::hierarchy::{class_of_type, doc_var, element_type};

/// Ce que l'index du projet sait des types : retours de méthodes et de fonctions, propriétés.
pub trait Types {
    /// Type de retour (tel qu'écrit) de `class::method`, cherché aussi dans les ancêtres.
    fn method_ret(&self, class: &str, method: &str) -> Option<String>;
    /// Type (tel qu'écrit) de la propriété `class::$prop`, ancêtres compris.
    fn prop_type(&self, class: &str, prop: &str) -> Option<String>;
    fn function_ret(&self, name: &str) -> Option<String>;
    /// La classe parente (`parent::`).
    fn parent_of(&self, class: &str) -> Option<String>;
    /// Ce nom est-il une classe du projet ?
    fn is_class(&self, name: &str) -> bool;
}

/// Aucun index : seul le fichier compte.
pub struct NoTypes;

impl Types for NoTypes {
    fn method_ret(&self, _: &str, _: &str) -> Option<String> {
        None
    }
    fn prop_type(&self, _: &str, _: &str) -> Option<String> {
        None
    }
    fn function_ret(&self, _: &str) -> Option<String> {
        None
    }
    fn parent_of(&self, _: &str) -> Option<String> {
        None
    }
    fn is_class(&self, name: &str) -> bool {
        name.starts_with(|c: char| c.is_uppercase())
    }
}

/// Ce qu'il y a sous le curseur, pour la navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sym {
    /// Méthode, propriété ou constante : son nom, la classe du receveur si on la connaît.
    Member { name: String, class: Option<String>, call: bool, decl: bool },
    Class { name: String, decl: bool },
    Function { name: String, decl: bool },
    Variable { name: String },
}

impl Sym {
    pub fn name(&self) -> &str {
        match self {
            Sym::Member { name, .. } | Sym::Class { name, .. } | Sym::Function { name, .. } | Sym::Variable { name } => name,
        }
    }
}

/// Le type qu'une liaison donne à une variable, à calculer (voir `Infer::var_type_here`).
enum Ty<'t> {
    /// Écrit tel quel (paramètre, `@var`, `catch`, `instanceof`).
    Known(Option<String>),
    /// Celui de l'expression (affectation).
    Of(Option<Node<'t>>),
    /// Celui d'un élément de l'expression (`foreach`, `for`).
    ElementOf(Option<Node<'t>>),
    /// L'annotation, sinon celui de l'expression.
    Or(Option<String>, Option<Node<'t>>),
}

/// La variable que nomme une liaison.
enum Key<'a> {
    /// Telle qu'écrite (`$x`, `x`).
    Exact(&'a str),
    /// `@var Foo $x` : le nom sans `$`, comparé au nom demandé sans ses `$`.
    Bare(String),
}

/// Ce qui donne un type aux variables d'une portée (paramètres, affectations, `@var`, `catch`,
/// `instanceof`, `foreach`), relevé une fois par portée : chaque variable de la portée y était
/// cherchée par un parcours de toute la fonction, recommencé à chaque endroit demandé.
struct ScopeBindings<'a> {
    /// Les liaisons dans l'ordre du parcours (paramètres d'abord) : (octet où elle s'applique,
    /// type à calculer).
    all: Vec<(usize, Ty<'a>)>,
    /// Les rangs dans `all` des liaisons de chaque nom, par (octet, rang) croissants.
    exact: FxHashMap<Cow<'a, str>, Vec<u32>>,
    bare: FxHashMap<String, Vec<u32>>,
}

type Members = FxHashMap<Box<str>, FxHashMap<Box<str>, Option<String>>>;

/// `get(class, member)`, gardé dans `cache`.
fn cached(cache: &RefCell<Members>, class: &str, member: &str, get: impl FnOnce() -> Option<String>) -> Option<String> {
    if let Some(r) = cache.borrow().get(class).and_then(|m| m.get(member)) {
        return r.clone();
    }
    let r = get();
    cache.borrow_mut().entry(class.into()).or_default().insert(member.into(), r.clone());
    r
}

pub struct Infer<'a> {
    pub lang: Language,
    pub src: &'a [u8],
    pub types: &'a dyn Types,
    depth: Cell<u32>,
    /// Le type de chaque expression déjà demandée, par nœud et par profondeur (la réponse
    /// dépend de la profondeur, coupée à 16) : la même expression est redemandée par chaque
    /// variable qui en dépend (affectations en chaîne d'une même variable).
    memo: RefCell<FxHashMap<(usize, u32), Option<String>>>,
    /// Les retours de méthodes et les types de propriétés déjà demandés à l'index, par classe
    /// puis par membre : les mêmes reviennent à chaque appel du fichier, et l'index les cherche
    /// chaque fois dans les ancêtres de la classe.
    rets: RefCell<Members>,
    props: RefCell<Members>,
    /// Les liaisons de chaque portée déjà vue, par nœud de la portée. Vit autant que l'`Infer`
    /// (un fichier, une requête) : quelques dizaines d'octets par affectation.
    scopes: RefCell<FxHashMap<usize, Rc<ScopeBindings<'a>>>>,
    /// La racine de l'arbre, trouvée à la première remontée (voir `ancestors`).
    root: Cell<Option<Node<'a>>>,
    /// Le chemin de la dernière demande d'ancêtres : de la racine au nœud demandé.
    finger: RefCell<Vec<Node<'a>>>,
    /// Essais : l'inférence d'avant (un parcours de la portée par variable demandée, ancêtres
    /// par `Node::parent`, index sans cache), la référence des comparaisons.
    #[cfg(test)]
    naive: bool,
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

const PHP_FUNCS: &[&str] = &["method_declaration", "function_definition", "anonymous_function", "anonymous_function_creation_expression", "arrow_function"];
const PY_FUNCS: &[&str] = &["function_definition", "lambda"];
const JS_FUNCS: &[&str] = &["function_declaration", "method_definition", "arrow_function", "function_expression", "function", "generator_function_declaration"];
const CLASSES: &[&str] = &["class_declaration", "interface_declaration", "trait_declaration", "enum_declaration", "class_definition", "abstract_class_declaration", "class"];

/// Le nœud nommé qui couvre l'octet `pos` (ou celui juste avant : curseur en fin de mot).
pub fn node_at<'t>(root: Node<'t>, src: &[u8], pos: usize) -> Option<Node<'t>> {
    let ident = |n: &Node| matches!(n.kind(), "name" | "identifier" | "property_identifier" | "type_identifier" | "variable_name" | "shorthand_property_identifier");
    let n = root.descendant_for_byte_range(pos, pos)?;
    if ident(&n) {
        return Some(n);
    }
    if pos > 0 && pos <= src.len() {
        let m = root.descendant_for_byte_range(pos - 1, pos - 1)?;
        if ident(&m) {
            return Some(m);
        }
    }
    Some(n)
}

impl<'a> Infer<'a> {
    pub fn new(lang: Language, src: &'a [u8], types: &'a dyn Types) -> Self {
        Self { lang, src, types, depth: Cell::new(0), memo: RefCell::new(FxHashMap::default()), rets: RefCell::default(), props: RefCell::default(), scopes: RefCell::new(FxHashMap::default()), root: Cell::new(None), finger: RefCell::default(), #[cfg(test)] naive: false }
    }

    pub(crate) fn funcs(&self) -> &'static [&'static str] {
        match self.lang {
            Language::Php => PHP_FUNCS,
            Language::Python => PY_FUNCS,
            _ => JS_FUNCS,
        }
    }

    fn t(&self, n: Node) -> &'a str {
        text(n, self.src)
    }

    /// `f` sur les ancêtres de `n`, de la racine à son parent : ceux que donnerait
    /// `Node::parent` de proche en proche, trouvés en une seule descente (chaque
    /// `Node::parent` redescend depuis la racine : remonter de `d` niveaux en coûtait `d`
    /// descentes). La descente est celle de `Node::parent` (`child_with_descendant` : à
    /// chaque niveau, le premier enfant non feuille qui finit après la fin du nœud) ; tant que
    /// le nœud n'est pas vide, elle passe par tout nœud déjà trouvé ainsi dont l'étendue
    /// contient la sienne. Elle part donc du plus profond nœud du chemin précédent qui contient
    /// `n` (les demandes suivent l'ordre du fichier : voisines, elles partagent presque tous
    /// leurs ancêtres), sinon de la racine. None quand on ne sait pas (nœud vide, nœud d'un
    /// autre arbre) : remonter alors un à un.
    fn with_ancestors<R>(&self, n: Node<'a>, f: impl FnOnce(&[Node<'a>]) -> R) -> Option<R> {
        #[cfg(test)]
        if self.naive {
            return None;
        }
        if n.start_byte() == n.end_byte() {
            return None;
        }
        let root = match self.root.get() {
            Some(r) => r,
            None => {
                let mut r = n;
                while let Some(p) = r.parent() {
                    r = p;
                }
                self.root.set(Some(r));
                r
            }
        };
        let mut finger = self.finger.borrow_mut();
        if root == n {
            finger.clear();
            finger.push(root);
            return Some(f(&[]));
        }
        // Le chemin précédent finit par le nœud demandé alors : `n` y est peut-être déjà.
        if let Some(j) = finger.iter().position(|&x| x == n) {
            finger.truncate(j + 1);
            return Some(f(&finger[..j]));
        }
        let (start, end) = (n.start_byte(), n.end_byte());
        let k = finger.iter().rposition(|x| x.start_byte() <= start && end <= x.end_byte());
        let descend = |path: &mut Vec<Node<'a>>| -> Option<()> {
            let mut node = *path.last()?;
            loop {
                let next = node.child_with_descendant(n)?;
                if next == n {
                    path.push(n);
                    return Some(());
                }
                path.push(next);
                node = next;
            }
        };
        let found = k.is_some_and(|k| {
            finger.truncate(k + 1);
            descend(&mut finger).is_some()
        });
        if !found {
            // Le nœud d'un chemin précédent est un descendant de même étendue : depuis la racine.
            finger.clear();
            finger.push(root);
            if descend(&mut finger).is_none() {
                finger.clear();
                return None;
            }
        }
        Some(f(&finger[..finger.len() - 1]))
    }

    /// La classe qui contient un nœud.
    pub fn enclosing_class(&self, n: Node<'a>) -> Option<String> {
        if let Some(r) = self.with_ancestors(n, |path| path.iter().rev().find(|p| CLASSES.contains(&p.kind())).copied()) {
            return r.and_then(|p| p.child_by_field_name("name")).map(|x| self.t(x).to_string());
        }
        let mut up = n.parent();
        while let Some(p) = up {
            if CLASSES.contains(&p.kind()) {
                return p.child_by_field_name("name").map(|x| self.t(x).to_string());
            }
            up = p.parent();
        }
        None
    }

    /// Le type d'une expression, tel qu'écrit (« Foo », « Foo[] », « ?Foo »).
    pub fn type_text(&self, n: Node<'a>) -> Option<String> {
        let d = self.depth.get();
        if d > 16 {
            return None;
        }
        if let Some(r) = self.memo.borrow().get(&(n.id(), d)) {
            return r.clone();
        }
        self.depth.set(d + 1);
        let r = self.type_text_inner(n);
        self.depth.set(d);
        self.memo.borrow_mut().insert((n.id(), d), r.clone());
        r
    }

    /// La classe d'une expression.
    pub fn class_of(&self, n: Node<'a>) -> Option<String> {
        let ty = self.type_text(n)?;
        let c = class_of_type(&ty)?;
        if matches!(c.as_str(), "self" | "static" | "$this") { self.enclosing_class(n) } else { Some(c) }
    }

    /// `Types::method_ret`, une fois par (classe, méthode).
    fn method_ret(&self, class: &str, method: &str) -> Option<String> {
        #[cfg(test)]
        if self.naive {
            return self.types.method_ret(class, method);
        }
        cached(&self.rets, class, method, || self.types.method_ret(class, method))
    }

    /// `Types::prop_type`, une fois par (classe, propriété).
    fn prop_type(&self, class: &str, prop: &str) -> Option<String> {
        #[cfg(test)]
        if self.naive {
            return self.types.prop_type(class, prop);
        }
        cached(&self.props, class, prop, || self.types.prop_type(class, prop))
    }

    /// Retour d'une méthode appelée sur `class` : `static`, `self`, `$this` donnent `class`.
    fn ret_on(&self, class: &str, method: &str) -> Option<String> {
        let ret = self.method_ret(class, method)?;
        match class_of_type(&ret).as_deref() {
            Some("self" | "static" | "$this") => Some(class.to_string()),
            _ => Some(ret),
        }
    }

    fn scope_class(&self, scope: Node<'a>) -> Option<String> {
        match scope.kind() {
            "relative_scope" => {
                let here = self.enclosing_class(scope)?;
                if self.t(scope).eq_ignore_ascii_case("parent") { self.types.parent_of(&here) } else { Some(here) }
            }
            "name" | "qualified_name" => Some(crate::hierarchy::short_name(self.t(scope)).to_string()),
            _ => self.class_of(scope),
        }
    }

    fn type_text_inner(&self, n: Node<'a>) -> Option<String> {
        let field = |f: &str| n.child_by_field_name(f);
        match (self.lang, n.kind()) {
            (_, "parenthesized_expression" | "clone_expression" | "await_expression" | "non_null_expression" | "await") => self.type_text(n.named_child(0)?),
            (Language::Php, "object_creation_expression") => {
                let mut c = n.walk();
                let x = n.named_children(&mut c).find(|x| matches!(x.kind(), "name" | "qualified_name" | "relative_scope"))?;
                if x.kind() == "relative_scope" { self.enclosing_class(n) } else { Some(self.t(x).to_string()) }
            }
            (Language::Php, "variable_name") => {
                let v = self.t(n);
                if v == "$this" { self.enclosing_class(n) } else { self.var_type(v, n) }
            }
            (Language::Php, "member_call_expression" | "nullsafe_member_call_expression") => {
                let c = self.class_of(field("object")?)?;
                self.ret_on(&c, self.t(field("name")?))
            }
            (Language::Php, "member_access_expression" | "nullsafe_member_access_expression") => {
                let c = self.class_of(field("object")?)?;
                self.prop_type(&c, self.t(field("name")?))
            }
            (Language::Php, "scoped_call_expression") => {
                let c = self.scope_class(field("scope")?)?;
                self.ret_on(&c, self.t(field("name")?))
            }
            (Language::Php, "function_call_expression") => self.types.function_ret(crate::hierarchy::short_name(self.t(field("function")?))),
            (Language::Php, "assignment_expression") => self.type_text(field("right")?),
            (Language::Php, "binary_expression") if field("operator").is_some_and(|o| self.t(o) == "??") => self.type_text(field("left")?).or_else(|| self.type_text(field("right")?)),
            (Language::Php, "conditional_expression") => field("body").and_then(|b| self.type_text(b)).or_else(|| self.type_text(field("alternative")?)),
            (Language::Python, "call") => {
                let f = field("function")?;
                match f.kind() {
                    "identifier" => {
                        let name = self.t(f);
                        if self.types.is_class(name) { Some(name.to_string()) } else { self.types.function_ret(name) }
                    }
                    "attribute" => {
                        let c = self.class_of(f.child_by_field_name("object")?)?;
                        self.ret_on(&c, self.t(f.child_by_field_name("attribute")?))
                    }
                    _ => None,
                }
            }
            (Language::Python, "identifier") => {
                let v = self.t(n);
                if v == "self" || v == "cls" {
                    return self.enclosing_class(n);
                }
                self.var_type(v, n).or_else(|| self.types.is_class(v).then(|| v.to_string()))
            }
            (Language::Python, "attribute") => {
                let c = self.class_of(field("object")?)?;
                self.prop_type(&c, self.t(field("attribute")?))
            }
            (Language::JavaScript | Language::TypeScript | Language::Tsx, k) => match k {
                "new_expression" => Some(self.t(field("constructor")?).to_string()),
                "this" => self.enclosing_class(n),
                "identifier" => {
                    let v = self.t(n);
                    self.var_type(v, n).or_else(|| self.types.is_class(v).then(|| v.to_string()))
                }
                "member_expression" => {
                    let c = self.class_of(field("object")?)?;
                    self.prop_type(&c, self.t(field("property")?))
                }
                "call_expression" => {
                    let f = field("function")?;
                    match f.kind() {
                        "identifier" => self.types.function_ret(self.t(f)),
                        "member_expression" => {
                            let c = self.class_of(f.child_by_field_name("object")?)?;
                            self.ret_on(&c, self.t(f.child_by_field_name("property")?))
                        }
                        _ => None,
                    }
                }
                "as_expression" | "satisfies_expression" => n.named_child(1).map(|t| self.t(t).to_string()),
                "assignment_expression" => self.type_text(field("right")?),
                _ => None,
            },
            _ => None,
        }
    }

    /// La fonction (ou le fichier) où vit une variable.
    pub(crate) fn scope_of(&self, n: Node<'a>) -> Node<'a> {
        if let Some(s) = self.with_ancestors(n, |path| path.iter().rev().find(|p| self.funcs().contains(&p.kind())).or(path.first()).copied().unwrap_or(n)) {
            return s;
        }
        let mut up = n.parent();
        let mut last = n;
        while let Some(p) = up {
            if self.funcs().contains(&p.kind()) {
                return p;
            }
            last = p;
            up = p.parent();
        }
        last
    }

    /// Le type d'une variable à l'endroit `at` : paramètres, affectations et commentaires de
    /// type de sa fonction, avant `at`.
    ///
    /// Une fermeture qui voit la portée parente y poursuit la recherche : en boucle plutôt
    /// qu'en récursion (des fonctions fléchées imbriquées sur des milliers de niveaux).
    pub fn var_type(&self, var: &str, at: Node<'a>) -> Option<String> {
        let mut at = at;
        loop {
            if let Some(found) = self.var_type_here(var, at) {
                return found;
            }
            at = self.scope_of(at);
        }
    }

    /// `var_type` dans la portée de `at` seule : Some(réponse), ou None quand la fermeture
    /// voit la portée parente et qu'il faut y chercher (depuis la fermeture même).
    fn var_type_here(&self, var: &str, at: Node<'a>) -> Option<Option<String>> {
        #[cfg(test)]
        if self.naive {
            return self.var_type_here_naive(var, at);
        }
        let scope = self.scope_of(at);
        let pos = at.start_byte();
        // Ce qui donne un type à la variable avant `pos` (voir `scope_bindings`). Le type retenu
        // est celui de la dernière liaison (par octet ; à octet égal, la dernière rencontrée)
        // dont le type est connu : les types sont calculés de la plus récente à la plus
        // ancienne, jusqu'au premier connu. Les calculer tous d'avance coûtait une
        // exponentielle : `$c = $c->map(…)` demande le type de `$c` à sa propre affectation, qui
        // le redemande à chacune des affectations précédentes, et ainsi de suite jusqu'à la
        // limite de profondeur (des minutes pour une classe de tests qui enchaîne les
        // affectations).
        let b = self.scope_bindings(scope);
        let before = |l: &[u32]| l.partition_point(|&i| b.all[i as usize].0 <= pos);
        let exact = b.exact.get(var).map_or(&[][..], |l| &l[..before(l)]);
        let bare = if b.bare.is_empty() { &[][..] } else { b.bare.get(var.trim_start_matches('$')).map_or(&[][..], |l| &l[..before(l)]) };
        let merged;
        let order: &[u32] = if bare.is_empty() {
            exact
        } else {
            let mut m: Vec<u32> = exact.iter().chain(bare).copied().collect();
            m.sort_by_key(|&i| (b.all[i as usize].0, i));
            merged = m;
            &merged
        };
        for &i in order.iter().rev() {
            if let Some(t) = self.resolve(&b.all[i as usize].1).filter(|t| !t.is_empty()) {
                return Some(Some(t));
            }
        }
        // Fermeture : `function () use ($x)` et les fonctions fléchées voient la portée parente.
        // `Node::parent` (une descente depuis la racine) en dernier : la plupart des portées
        // (fonctions, méthodes) ne voient pas la portée parente.
        if self.funcs().contains(&scope.kind()) {
            let captures = match scope.kind() {
                "arrow_function" => self.lang == Language::Php || !self.t(scope).is_empty(),
                "anonymous_function" | "anonymous_function_creation_expression" => {
                    let mut c = scope.walk();
                    scope.named_children(&mut c).any(|u| u.kind() == "anonymous_function_use_clause" && self.t(u).split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$')).any(|w| w == var))
                }
                "function_expression" | "function" | "lambda" => true,
                _ => false,
            };
            if captures && scope.parent().is_some() {
                return None;
            }
        }
        Some(None)
    }

    /// Les paramètres d'une fonction : (nom tel qu'utilisé dans le corps, type).
    pub(crate) fn params(&self, f: Node<'a>) -> Vec<(String, Option<String>)> {
        let mut out = Vec::new();
        let doc = crate::signature::doc_comment(f, self.src).map(crate::signature::parse_docblock);
        let Some(ps) = f.child_by_field_name("parameters") else { return out };
        let mut c = ps.walk();
        for p in ps.named_children(&mut c) {
            let (name, ty) = match (self.lang, p.kind()) {
                (Language::Php, _) => {
                    let Some(v) = p.child_by_field_name("name") else { continue };
                    (self.t(v).to_string(), p.child_by_field_name("type").map(|t| self.t(t).to_string()))
                }
                (Language::Python, "identifier") => {
                    let v = self.t(p).to_string();
                    let ty = if v == "self" || v == "cls" { self.enclosing_class(f) } else { None };
                    (v, ty)
                }
                (Language::Python, "typed_parameter") => {
                    let Some(v) = p.named_child(0) else { continue };
                    (self.t(v).to_string(), p.child_by_field_name("type").map(|t| self.t(t).to_string()))
                }
                (Language::Python, "default_parameter" | "typed_default_parameter") => {
                    let Some(v) = p.child_by_field_name("name") else { continue };
                    (self.t(v).to_string(), p.child_by_field_name("type").map(|t| self.t(t).to_string()))
                }
                (_, "required_parameter" | "optional_parameter") => {
                    let Some(v) = p.child_by_field_name("pattern") else { continue };
                    (self.t(v).to_string(), p.child_by_field_name("type").map(|t| self.t(t).trim_start_matches(':').trim().to_string()))
                }
                _ => continue,
            };
            // La doc précise un type vague (array, mixed) ou absent.
            let bare = name.trim_start_matches('$');
            let documented = doc.as_ref().and_then(|d| d.params.iter().find(|(n, _, _)| n == bare)).map(|(_, t, _)| t.clone()).filter(|t| !t.is_empty());
            let ty = match (ty, documented) {
                (Some(t), Some(d)) if class_of_type(&t).is_none() => Some(d),
                (None, d) => d,
                (t, _) => t,
            };
            out.push((name, ty));
        }
        out
    }

    /// Le type d'une liaison, calculé seulement quand il est demandé.
    fn resolve(&self, ty: &Ty<'a>) -> Option<String> {
        match ty {
            Ty::Known(t) => t.clone(),
            Ty::Of(n) => n.and_then(|n| self.type_text(n)),
            Ty::ElementOf(n) => n.and_then(|n| self.type_text(n)).and_then(|t| element_type(&t)),
            Ty::Or(t, n) => t.clone().or_else(|| self.type_text((*n)?)),
        }
    }

    /// Essais : `var_type_here` d'avant les liaisons par portée, tel quel (un parcours de la
    /// portée par demande), pour vérifier que les réponses n'ont pas changé.
    #[cfg(test)]
    fn var_type_here_naive(&self, var: &str, at: Node<'a>) -> Option<Option<String>> {
        let scope = self.scope_of(at);
        let pos = at.start_byte();
        // Ce qui donne un type à la variable avant `pos`, dans l'ordre où on le rencontre :
        // paramètres (et @param de la doc), puis le corps, sans descendre dans les fonctions
        // imbriquées. Le type retenu est celui de la dernière (par octet ; à octet égal, la
        // dernière rencontrée) dont le type est connu : les types sont calculés de la plus
        // récente à la plus ancienne, jusqu'au premier connu. Les calculer tous d'avance
        // coûtait une exponentielle : `$c = $c->map(…)` demande le type de `$c` à sa propre
        // affectation, qui le redemande à chacune des affectations précédentes, et ainsi de
        // suite jusqu'à la limite de profondeur (des minutes pour une classe de tests qui
        // enchaîne les affectations).
        let mut found: Vec<(usize, Ty)> = Vec::new();
        if self.funcs().contains(&scope.kind()) {
            for (name, ty) in self.params(scope) {
                if name == var {
                    found.push((scope.start_byte(), Ty::Known(ty)));
                }
            }
        }
        let mut stack = vec![scope];
        while let Some(n) = stack.pop() {
            if n.start_byte() > pos {
                continue;
            }
            if n != scope && self.funcs().contains(&n.kind()) {
                continue;
            }
            if let Some((ty, byte)) = self.binding_naive(n, var) {
                found.push((byte, ty));
            }
            let mut c = n.walk();
            stack.extend(n.named_children(&mut c));
        }
        // Les plus récentes d'abord ; à octet égal, la dernière rencontrée (tri stable, à l'envers).
        let mut order: Vec<usize> = (0..found.len()).filter(|&i| found[i].0 <= pos).collect();
        order.reverse();
        order.sort_by(|&a, &b| found[b].0.cmp(&found[a].0));
        for i in order {
            if let Some(t) = self.resolve(&found[i].1).filter(|t| !t.is_empty()) {
                return Some(Some(t));
            }
        }
        // Fermeture : `function () use ($x)` et les fonctions fléchées voient la portée parente.
        if self.funcs().contains(&scope.kind()) && scope.parent().is_some() {
            let captures = match scope.kind() {
                "arrow_function" => self.lang == Language::Php || !self.t(scope).is_empty(),
                "anonymous_function" | "anonymous_function_creation_expression" => {
                    let mut c = scope.walk();
                    scope.named_children(&mut c).any(|u| u.kind() == "anonymous_function_use_clause" && self.t(u).split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$')).any(|w| w == var))
                }
                "function_expression" | "function" | "lambda" => true,
                _ => false,
            };
            if captures {
                return None;
            }
        }
        Some(None)
    }

    /// Essais : la liaison d'avant, telle quelle.
    #[cfg(test)]
    fn binding_naive<'t>(&self, n: Node<'t>, var: &str) -> Option<(Ty<'t>, usize)> {
        let field = |f: &str| n.child_by_field_name(f);
        match (self.lang, n.kind()) {
            (Language::Php, "assignment_expression") => {
                let l = field("left")?;
                (l.kind() == "variable_name" && self.t(l) == var).then(|| (Ty::Of(field("right")), n.start_byte()))
            }
            (Language::Php, "comment") => {
                let (ty, name) = doc_var(self.t(n))?;
                let bare = var.trim_start_matches('$');
                match name {
                    Some(v) if v == bare => Some((Ty::Known(Some(ty)), n.start_byte())),
                    // `/** @var Foo */` au-dessus de `$x = …`.
                    None => {
                        let next = n.next_named_sibling()?;
                        let a = if next.kind() == "expression_statement" { next.named_child(0)? } else { next };
                        let l = a.child_by_field_name("left")?;
                        (a.kind() == "assignment_expression" && self.t(l) == var).then(|| (Ty::Known(Some(ty)), next.end_byte()))
                    }
                    _ => None,
                }
            }
            (Language::Php, "foreach_statement") => {
                let iter = n.named_child(0)?;
                let target = n.named_child(1)?;
                let value = if target.kind() == "pair" { target.named_child(1)? } else { target };
                let value = if value.kind() == "by_ref" { value.named_child(0)? } else { value };
                (self.t(value) == var).then(|| (Ty::ElementOf(Some(iter)), value.start_byte()))
            }
            (Language::Php, "catch_clause") => {
                let v = field("name")?;
                (self.t(v) == var).then(|| (Ty::Known(field("type").map(|t| self.t(t).split('|').next().unwrap_or("").trim().to_string())), v.start_byte()))
            }
            (Language::Php, "binary_expression") => {
                let op = field("operator")?;
                let l = field("left")?;
                (self.t(op).eq_ignore_ascii_case("instanceof") && self.t(l) == var).then(|| (Ty::Known(field("right").map(|r| self.t(r).to_string())), n.start_byte()))
            }
            (Language::Python, "assignment") => {
                let l = field("left")?;
                (l.kind() == "identifier" && self.t(l) == var).then(|| (Ty::Or(field("type").map(|t| self.t(t).to_string()), field("right")), n.start_byte()))
            }
            (Language::Python, "for_statement") => {
                let l = field("left")?;
                (self.t(l) == var).then(|| (Ty::ElementOf(field("right")), n.start_byte()))
            }
            (Language::JavaScript | Language::TypeScript | Language::Tsx, "variable_declarator") => {
                let l = field("name")?;
                (self.t(l) == var).then(|| (Ty::Or(field("type").map(|t| self.t(t).trim_start_matches(':').trim().to_string()), field("value")), n.start_byte()))
            }
            (Language::JavaScript | Language::TypeScript | Language::Tsx, "assignment_expression") => {
                let l = field("left")?;
                (l.kind() == "identifier" && self.t(l) == var).then(|| (Ty::Of(field("right")), n.start_byte()))
            }
            _ => None,
        }
    }

    /// Les liaisons de la portée `scope`, relevées à sa première demande : paramètres (et
    /// @param de la doc), puis le corps, sans descendre dans les fonctions imbriquées, dans
    /// l'ordre d'un parcours en profondeur (le dernier enfant d'abord).
    fn scope_bindings(&self, scope: Node<'a>) -> Rc<ScopeBindings<'a>> {
        if let Some(b) = self.scopes.borrow().get(&scope.id()) {
            return b.clone();
        }
        let mut b = ScopeBindings { all: Vec::new(), exact: FxHashMap::default(), bare: FxHashMap::default() };
        if self.funcs().contains(&scope.kind()) {
            for (name, ty) in self.params(scope) {
                b.exact.entry(Cow::Owned(name)).or_default().push(b.all.len() as u32);
                b.all.push((scope.start_byte(), Ty::Known(ty)));
            }
        }
        let mut stack = vec![scope];
        // Un seul curseur pour tout le parcours (`named_children` le replace sur le nœud).
        let mut c = scope.walk();
        while let Some(n) = stack.pop() {
            if n != scope && self.funcs().contains(&n.kind()) {
                continue;
            }
            if let Some((key, ty, byte)) = self.binder(n) {
                let i = b.all.len() as u32;
                match key {
                    Key::Exact(k) => b.exact.entry(Cow::Borrowed(k)).or_default().push(i),
                    Key::Bare(k) => b.bare.entry(k).or_default().push(i),
                }
                b.all.push((byte, ty));
            }
            stack.extend(n.named_children(&mut c));
        }
        // Par octet, puis par rang de rencontre (le tri est stable : les rangs restent croissants).
        for l in b.exact.values_mut().chain(b.bare.values_mut()) {
            l.sort_by_key(|&i| b.all[i as usize].0);
        }
        let b = Rc::new(b);
        self.scopes.borrow_mut().insert(scope.id(), b.clone());
        b
    }

    /// Ce que le nœud `n` dit du type d'une variable : (laquelle, type à calculer, octet où il
    /// s'applique).
    fn binder<'t>(&self, n: Node<'t>) -> Option<(Key<'a>, Ty<'t>, usize)> {
        let field = |f: &str| n.child_by_field_name(f);
        match (self.lang, n.kind()) {
            (Language::Php, "assignment_expression") => {
                let l = field("left")?;
                (l.kind() == "variable_name").then(|| (Key::Exact(self.t(l)), Ty::Of(field("right")), n.start_byte()))
            }
            (Language::Php, "comment") => {
                let (ty, name) = doc_var(self.t(n))?;
                match name {
                    Some(v) => Some((Key::Bare(v), Ty::Known(Some(ty)), n.start_byte())),
                    // `/** @var Foo */` au-dessus de `$x = …`.
                    None => {
                        let next = n.next_named_sibling()?;
                        let a = if next.kind() == "expression_statement" { next.named_child(0)? } else { next };
                        let l = a.child_by_field_name("left")?;
                        (a.kind() == "assignment_expression").then(|| (Key::Exact(self.t(l)), Ty::Known(Some(ty)), next.end_byte()))
                    }
                }
            }
            (Language::Php, "foreach_statement") => {
                let iter = n.named_child(0)?;
                let target = n.named_child(1)?;
                let value = if target.kind() == "pair" { target.named_child(1)? } else { target };
                let value = if value.kind() == "by_ref" { value.named_child(0)? } else { value };
                Some((Key::Exact(self.t(value)), Ty::ElementOf(Some(iter)), value.start_byte()))
            }
            (Language::Php, "catch_clause") => {
                let v = field("name")?;
                Some((Key::Exact(self.t(v)), Ty::Known(field("type").map(|t| self.t(t).split('|').next().unwrap_or("").trim().to_string())), v.start_byte()))
            }
            (Language::Php, "binary_expression") => {
                let op = field("operator")?;
                let l = field("left")?;
                self.t(op).eq_ignore_ascii_case("instanceof").then(|| (Key::Exact(self.t(l)), Ty::Known(field("right").map(|r| self.t(r).to_string())), n.start_byte()))
            }
            (Language::Python, "assignment") => {
                let l = field("left")?;
                (l.kind() == "identifier").then(|| (Key::Exact(self.t(l)), Ty::Or(field("type").map(|t| self.t(t).to_string()), field("right")), n.start_byte()))
            }
            (Language::Python, "for_statement") => {
                let l = field("left")?;
                Some((Key::Exact(self.t(l)), Ty::ElementOf(field("right")), n.start_byte()))
            }
            (Language::JavaScript | Language::TypeScript | Language::Tsx, "variable_declarator") => {
                let l = field("name")?;
                Some((Key::Exact(self.t(l)), Ty::Or(field("type").map(|t| self.t(t).trim_start_matches(':').trim().to_string()), field("value")), n.start_byte()))
            }
            (Language::JavaScript | Language::TypeScript | Language::Tsx, "assignment_expression") => {
                let l = field("left")?;
                (l.kind() == "identifier").then(|| (Key::Exact(self.t(l)), Ty::Of(field("right")), n.start_byte()))
            }
            _ => None,
        }
    }

    /// Le symbole à l'octet `pos`.
    pub fn symbol_at(&self, root: Node<'a>, pos: usize) -> Option<Sym> {
        let n = node_at(root, self.src, pos)?;
        let parent = n.parent()?;
        let name = self.t(n).to_string();
        let is_field = |p: Node, f: &str| p.child_by_field_name(f).is_some_and(|x| x.id() == n.id());
        match self.lang {
            Language::Php => {
                if n.kind() == "variable_name" || parent.kind() == "variable_name" {
                    let v = if n.kind() == "variable_name" { n } else { parent };
                    // `$this->x` : le receveur ; `A::$x` : propriété statique.
                    if let Some(pp) = v.parent()
                        && pp.kind() == "scoped_property_access_expression"
                        && pp.child_by_field_name("name").is_some_and(|x| x.id() == v.id())
                    {
                        let class = pp.child_by_field_name("scope").and_then(|s| self.scope_class(s));
                        return Some(Sym::Member { name: self.t(v).trim_start_matches('$').to_string(), class, call: false, decl: false });
                    }
                    if pp_is(v, "property_element") {
                        return Some(Sym::Member { name: self.t(v).trim_start_matches('$').to_string(), class: self.enclosing_class(v), call: false, decl: true });
                    }
                    return Some(Sym::Variable { name: self.t(v).to_string() });
                }
                if n.kind() != "name" {
                    return None;
                }
                match parent.kind() {
                    "member_call_expression" | "nullsafe_member_call_expression" | "member_access_expression" | "nullsafe_member_access_expression" if is_field(parent, "name") => {
                        let class = parent.child_by_field_name("object").and_then(|o| self.class_of(o));
                        Some(Sym::Member { name, class, call: parent.kind().contains("call"), decl: false })
                    }
                    "scoped_call_expression" if is_field(parent, "name") => {
                        let class = parent.child_by_field_name("scope").and_then(|s| self.scope_class(s));
                        Some(Sym::Member { name, class, call: true, decl: false })
                    }
                    "class_constant_access_expression" if parent.named_child(1).is_some_and(|x| x.id() == n.id()) => {
                        let class = parent.named_child(0).and_then(|s| self.scope_class(s));
                        Some(Sym::Member { name, class, call: false, decl: false })
                    }
                    "method_declaration" => Some(Sym::Member { name, class: self.enclosing_class(parent), call: true, decl: true }),
                    "const_element" => Some(Sym::Member { name, class: self.enclosing_class(parent), call: false, decl: true }),
                    "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" => Some(Sym::Class { name, decl: true }),
                    "function_definition" => Some(Sym::Function { name, decl: true }),
                    "function_call_expression" => Some(Sym::Function { name, decl: false }),
                    "qualified_name" => {
                        let gp = parent.parent()?;
                        if gp.kind() == "function_call_expression" { Some(Sym::Function { name, decl: false }) } else { Some(Sym::Class { name, decl: false }) }
                    }
                    "scoped_call_expression" | "class_constant_access_expression" | "scoped_property_access_expression" | "object_creation_expression" | "named_type" | "base_clause" | "class_interface_clause" | "use_declaration" | "binary_expression" | "type_list" | "namespace_use_clause" | "catch_clause" => {
                        Some(Sym::Class { name, decl: false })
                    }
                    _ => None,
                }
            }
            Language::Python => {
                if n.kind() != "identifier" {
                    return None;
                }
                match parent.kind() {
                    "attribute" if is_field(parent, "attribute") => {
                        let class = parent.child_by_field_name("object").and_then(|o| self.class_of(o));
                        let call = parent.parent().is_some_and(|g| g.kind() == "call");
                        Some(Sym::Member { name, class, call, decl: false })
                    }
                    "class_definition" => Some(Sym::Class { name, decl: true }),
                    "function_definition" => match self.enclosing_class(parent) {
                        Some(c) => Some(Sym::Member { name, class: Some(c), call: true, decl: true }),
                        None => Some(Sym::Function { name, decl: true }),
                    },
                    _ if self.types.is_class(&name) => Some(Sym::Class { name, decl: false }),
                    "call" => Some(Sym::Function { name, decl: false }),
                    _ => Some(Sym::Variable { name }),
                }
            }
            _ => match (n.kind(), parent.kind()) {
                ("property_identifier", "member_expression") => {
                    let class = parent.child_by_field_name("object").and_then(|o| self.class_of(o));
                    let call = parent.parent().is_some_and(|g| g.kind() == "call_expression");
                    Some(Sym::Member { name, class, call, decl: false })
                }
                ("property_identifier", "method_definition" | "method_signature" | "abstract_method_signature" | "public_field_definition" | "property_signature") => {
                    Some(Sym::Member { name, class: self.enclosing_class(parent), call: parent.kind().starts_with("method") || parent.kind().starts_with("abstract"), decl: true })
                }
                ("type_identifier" | "identifier", "class_declaration" | "abstract_class_declaration" | "interface_declaration" | "class") => Some(Sym::Class { name, decl: true }),
                ("identifier", "function_declaration" | "generator_function_declaration") => Some(Sym::Function { name, decl: true }),
                ("type_identifier", _) => Some(Sym::Class { name, decl: false }),
                ("identifier", "new_expression") => Some(Sym::Class { name, decl: false }),
                ("identifier", "call_expression") => Some(Sym::Function { name, decl: false }),
                ("identifier", _) if self.types.is_class(&name) => Some(Sym::Class { name, decl: false }),
                ("identifier", _) => Some(Sym::Variable { name }),
                _ => None,
            },
        }
    }

    /// Le type à aller voir depuis l'octet `pos` (Ctrl-Maj-B) : celui de la variable, du
    /// retour de la méthode ou de la propriété, ou la classe nommée.
    pub fn type_at(&self, root: Node<'a>, pos: usize) -> Option<String> {
        let n = node_at(root, self.src, pos)?;
        let sym = self.symbol_at(root, pos)?;
        let ty = match sym {
            Sym::Class { name, .. } => return Some(crate::hierarchy::short_name(&name).to_string()),
            Sym::Variable { .. } => {
                let v = if n.kind() == "name" && n.parent().is_some_and(|p| p.kind() == "variable_name") { n.parent()? } else { n };
                // Un paramètre sous le curseur : son type déclaré.
                if let Some(p) = v.parent()
                    && let Some(t) = p.child_by_field_name("type")
                    && p.child_by_field_name("name").or_else(|| p.child_by_field_name("pattern")).is_some_and(|x| x.id() == v.id())
                {
                    Some(self.t(t).trim_start_matches(':').trim().to_string())
                } else {
                    self.type_text(v).or_else(|| self.var_type(self.t(v), v))
                }
            }
            Sym::Member { name, class, call, decl } => {
                let class = class?;
                if call || (decl && self.types.method_ret(&class, &name).is_some()) { self.ret_on(&class, &name) } else { self.types.prop_type(&class, &name) }
            }
            Sym::Function { name, .. } => self.types.function_ret(&name),
        }?;
        let c = class_of_type(&ty).or_else(|| element_type(&ty))?;
        if matches!(c.as_str(), "self" | "static" | "$this") { self.enclosing_class(n) } else { Some(c) }
    }
}

fn pp_is(n: Node, kind: &str) -> bool {
    n.parent().is_some_and(|p| p.kind() == kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un petit index : `Repo::find(): ?User`, `User::$team: Team`, `make(): Repo`.
    struct Fake;
    impl Types for Fake {
        fn method_ret(&self, class: &str, method: &str) -> Option<String> {
            match (class, method) {
                ("Repo", "find") => Some("?User".into()),
                ("Repo", "all") => Some("User[]".into()),
                ("Repo", "self") => Some("static".into()),
                ("User", "team") => Some("Team".into()),
                ("Base", "make") => Some("Repo".into()),
                _ => None,
            }
        }
        fn prop_type(&self, class: &str, prop: &str) -> Option<String> {
            match (class, prop) {
                ("User", "team") => Some("Team".into()),
                ("Ctl", "repo") => Some("Repo".into()),
                _ => None,
            }
        }
        fn function_ret(&self, name: &str) -> Option<String> {
            (name == "repo").then(|| "Repo".into())
        }
        fn parent_of(&self, class: &str) -> Option<String> {
            (class == "Ctl").then(|| "Base".into())
        }
        fn is_class(&self, name: &str) -> bool {
            name.starts_with(|c: char| c.is_uppercase())
        }
    }

    fn type_at(lang: Language, src: &str, marker: &str) -> Option<String> {
        let pos = src.find(marker).expect("marqueur") + marker.len() - 1;
        let rope = ropey::Rope::from_str(src);
        let s = crate::syntax::Syntax::new(lang, &rope).unwrap();
        let root = s.tree().unwrap().root_node();
        Infer::new(lang, src.as_bytes(), &Fake).type_at(root, pos)
    }

    fn sym_at(lang: Language, src: &str, marker: &str) -> Option<Sym> {
        let pos = src.find(marker).expect("marqueur") + marker.len() - 1;
        let rope = ropey::Rope::from_str(src);
        let s = crate::syntax::Syntax::new(lang, &rope).unwrap();
        let root = s.tree().unwrap().root_node();
        Infer::new(lang, src.as_bytes(), &Fake).symbol_at(root, pos)
    }

    const PHP: &str = r#"<?php
class Ctl extends Base {
    private Repo $repo;
    /**
     * @param User[] $list
     */
    function run(Repo $r, $list, $plain) {
        $u = $r->find(1);
        $u->team;
        $t = $this->repo->find(2)->team;
        $m = parent::make();
        $s = new static();
        /** @var Team $doc */
        $doc = something();
        foreach ($list as $one) { $one->x(); }
        foreach ($r->all() as $k => $two) { $two->y(); }
        try {} catch (Oops|Other $e) { $e->z(); }
        if ($plain instanceof User) { $plain->w(); }
        $f = function () use ($u) { return $u->q(); };
        $g = repo();
        $u = 3;
        $w = $u;
    }
}
"#;

    /// Une variable réaffectée des dizaines de fois à partir d'elle-même (`$c = $c->m()`,
    /// fréquent dans les tests) : chaque affectation demande le type de la précédente. Les
    /// types se calculaient tous, à chaque niveau, jusqu'à la limite de profondeur : des
    /// minutes pour une seule méthode ; ici, le type de la dernière affectation connue, tout de
    /// suite, et rien quand aucune ne l'est.
    #[test]
    fn php_chained_reassignments() {
        let body = |first: &str| {
            let mut s = format!("<?php\nfunction f($cls) {{\n    $c = {first};\n");
            for _ in 0..40 {
                s.push_str("    $c = $c->self();\n    $d = $c;\n");
            }
            s.push_str("    $last = $c;\n}\n");
            s
        };
        assert_eq!(type_at(Language::Php, &body("new Repo()"), "$last = $c"), Some("Repo".into()));
        assert_eq!(type_at(Language::Php, &body("new $cls()"), "$last = $c"), None);
    }

    #[test]
    fn php_variables() {
        assert_eq!(type_at(Language::Php, PHP, "$u-"), Some("User".into()));
        assert_eq!(type_at(Language::Php, PHP, "$t"), Some("Team".into()));
        assert_eq!(type_at(Language::Php, PHP, "$m"), Some("Repo".into()));
        assert_eq!(type_at(Language::Php, PHP, "$s"), Some("Ctl".into()));
        assert_eq!(type_at(Language::Php, PHP, "\n        $doc"), Some("Team".into()));
        assert_eq!(type_at(Language::Php, PHP, "$one-"), Some("User".into()));
        assert_eq!(type_at(Language::Php, PHP, "$two-"), Some("User".into()));
        assert_eq!(type_at(Language::Php, PHP, "$e-"), Some("Oops".into()));
        assert_eq!(type_at(Language::Php, PHP, "$plain-"), Some("User".into()));
        assert_eq!(type_at(Language::Php, PHP, "return $u"), Some("User".into()));
        assert_eq!(type_at(Language::Php, PHP, "$g"), Some("Repo".into()));
        assert_eq!(type_at(Language::Php, PHP, "Repo $r"), Some("Repo".into()));
        // Réaffectée à un entier : le dernier type connu reste celui de l'objet.
        assert_eq!(type_at(Language::Php, PHP, "$w = $u"), Some("User".into()));
        // Sur un appel : le type de retour ; sur une propriété : son type.
        assert_eq!(type_at(Language::Php, PHP, "->find"), Some("User".into()));
        assert_eq!(type_at(Language::Php, PHP, "u->team"), Some("Team".into()));
    }

    #[test]
    fn php_symbols() {
        assert_eq!(sym_at(Language::Php, PHP, "->find"), Some(Sym::Member { name: "find".into(), class: Some("Repo".into()), call: true, decl: false }));
        assert_eq!(sym_at(Language::Php, PHP, "$one->x"), Some(Sym::Member { name: "x".into(), class: Some("User".into()), call: true, decl: false }));
        assert_eq!(sym_at(Language::Php, PHP, "parent::make"), Some(Sym::Member { name: "make".into(), class: Some("Base".into()), call: true, decl: false }));
        assert_eq!(sym_at(Language::Php, PHP, "function run"), Some(Sym::Member { name: "run".into(), class: Some("Ctl".into()), call: true, decl: true }));
        assert_eq!(sym_at(Language::Php, PHP, "extends Base"), Some(Sym::Class { name: "Base".into(), decl: false }));
        assert_eq!(sym_at(Language::Php, PHP, "$plain)"), Some(Sym::Variable { name: "$plain".into() }));
    }

    #[test]
    fn python_and_js() {
        let py = "class Svc:\n    def run(self, repo: Repo):\n        u = repo.find(1)\n        u.team\n        x = Repo()\n        x.all()\n        self.go()\n";
        assert_eq!(type_at(Language::Python, py, "u."), Some("User".into()));
        assert_eq!(type_at(Language::Python, py, "x."), Some("Repo".into()));
        assert_eq!(sym_at(Language::Python, py, "self.go"), Some(Sym::Member { name: "go".into(), class: Some("Svc".into()), call: true, decl: false }));
        let ts = "class Svc {\n  run(repo: Repo) {\n    const u = repo.find(1);\n    u.team;\n    let x = new Repo();\n    x.all();\n  }\n}\n";
        assert_eq!(type_at(Language::TypeScript, ts, "u."), Some("User".into()));
        assert_eq!(sym_at(Language::TypeScript, ts, "x.all"), Some(Sym::Member { name: "all".into(), class: Some("Repo".into()), call: true, decl: false }));
    }

    #[test]
    fn nested_closures_do_not_overflow_the_stack() {
        // Chaque fonction fléchée voit la portée parente : la recherche remonte tous les
        // niveaux. 4 000 niveaux suffisent à faire déborder 256 Ko de pile si chaque niveau
        // coûtait un appel (au-delà, `Node::parent`, linéaire, rend le test lent).
        const N: usize = 4_000;
        let src = format!("<?php\n$x = new Foo();\n$f = {}$x;\n", "fn() => ".repeat(N));
        let ty = std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(move || {
                let tree = crate::phptypes::parse(&src).unwrap();
                let inf = Infer::new(Language::Php, src.as_bytes(), &NoTypes);
                inf.type_at(tree.root_node(), src.len() - 3)
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(ty.as_deref(), Some("Foo"));
    }

    /// Tout ce que l'inférence peut répondre sur un arbre, nœud par nœud, dans l'ordre `order`
    /// des nœuds : type et classe de chaque nœud, classe et portée englobantes, type de chaque
    /// variable, symbole et type sous chaque octet de début de nœud.
    fn answers<'a>(inf: &Infer<'a>, root: Node<'a>, nodes: &[Node<'a>]) -> Vec<String> {
        nodes
            .iter()
            .map(|&n| {
                let var = (matches!(n.kind(), "variable_name" | "identifier")).then(|| inf.var_type(inf.t(n), n));
                format!(
                    "{} {}..{} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
                    n.kind(),
                    n.start_byte(),
                    n.end_byte(),
                    inf.type_text(n),
                    inf.class_of(n),
                    inf.enclosing_class(n),
                    inf.scope_of(n).id(),
                    var,
                    inf.symbol_at(root, n.start_byte()),
                    inf.type_at(root, n.start_byte()),
                )
            })
            .collect()
    }

    fn all_nodes(root: Node) -> Vec<Node> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            out.push(n);
            let mut c = n.walk();
            let children: Vec<Node> = n.children(&mut c).collect();
            stack.extend(children.into_iter().rev());
        }
        out
    }

    /// Les réponses de l'inférence (liaisons par portée, ancêtres en une descente, caches de
    /// l'index) sont celles de l'inférence d'avant, nœud par nœud, que les demandes suivent
    /// l'ordre du fichier, l'ordre inverse ou un ordre mélangé.
    fn same_as_naive(lang: Language, src: &str, types: &dyn Types) {
        let rope = ropey::Rope::from_str(src);
        let s = crate::syntax::Syntax::new(lang, &rope).unwrap();
        let root = s.tree().unwrap().root_node();
        let nodes = all_nodes(root);
        let mut naive = Infer::new(lang, src.as_bytes(), types);
        naive.naive = true;
        let want = answers(&naive, root, &nodes);
        let mut orders: Vec<Vec<usize>> = vec![(0..nodes.len()).collect(), (0..nodes.len()).rev().collect()];
        // Mélangé (congruences : reproductible).
        let mut mixed: Vec<usize> = (0..nodes.len()).collect();
        let mut x = 12345u64;
        for i in (1..mixed.len()).rev() {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            mixed.swap(i, (x >> 33) as usize % (i + 1));
        }
        orders.push(mixed);
        for order in orders {
            let inf = Infer::new(lang, src.as_bytes(), types);
            let picked: Vec<Node> = order.iter().map(|&i| nodes[i]).collect();
            let got = answers(&inf, root, &picked);
            for (k, &i) in order.iter().enumerate() {
                assert_eq!(got[k], want[i], "nœud {i} de {lang:?}");
            }
        }
    }

    const PHP_CASES: &str = r#"<?php
class Ctl extends Base {
    private Repo $repo;
    /**
     * @param User $u
     */
    function a(Repo $r, $u, ?Repo $maybe = null) {
        $x = $r;
        $x->find(1);
        $x = $x->find(1);
        $x->team;
        $x = $x->team();
        $lastx = $x;
        if ($maybe) { $y = new User(); } else { $y = repo(); }
        $y->all();
        foreach ($r->all() as $k => $item) { $item->team(); }
        foreach ($y->all() as &$ref) { $ref->team(); }
        for ($i = 0; $i < 3; $i++) { $z = $r->find($i); }
        $z->team();
        while ($w = $r->find(1)) { $w->team(); }
        $f = function () use ($r, $x) { $inner = $r->find(1); return $inner->team(); };
        $g = fn() => $r->all();
        $h = fn($p) => fn() => $r->self();
        $own = $this->repo->self();
        $s = new static();
        $pt = parent::make()->find(2)->team();
        $m = (clone $r)->find(1);
        $q = $maybe ?? $r;
        $t = $maybe ? $maybe : $r;
        /** @var User $doc */
        $doc = mystery();
        /** @var Team */
        $doc2 = mystery();
        $afterdoc = $doc2;
        try { $u->x(); } catch (Oops|Other $e) { $e->y(); }
        if ($u instanceof User) { $u->team(); }
        $a = $b = new Repo();
        $b->find(1);
        [$l1, $l2] = [1, 2];
        $c = new Repo();
        $c = $c->self();
        $c = $c->self();
        $endc = $c;
        $c = 3;
        $afterint = $c;
    }
    function b() {
        $x = new User();
        $bx = $x;
        $r->find(1);
        return function () { return $x; };
    }
    static function st() { return static::make(); }
}
function top(Repo $r) { $u = $r->find(1); return $u->team(); }
$g = new Repo();
$g->all();
$cl = function () use ($g) { return $g->find(1)->team(); };
$arrow = fn() => $g->find(1);
"#;

    /// Cas ciblés : réaffectations, conditions, boucles, fermetures, paramètres typés et
    /// documentés, propriétés, `$this`, `static`, `parent`, retours chaînés, `@var`, `catch`,
    /// `instanceof` ; et les mêmes réponses que l'inférence d'avant sur chaque nœud.
    #[test]
    fn php_cases() {
        let ty = |m: &str| type_at(Language::Php, PHP_CASES, m);
        let bad = std::cell::RefCell::new(Vec::new());
        let chk = |m: &str, w: Option<String>| { let g = ty(m); if g != w { bad.borrow_mut().push(format!("{m:?}: {g:?} != {w:?}")); } };
        // Réaffectations : le dernier type connu avant l'endroit.
        chk("$x = $r;\n        $x-", Some("Repo".into()));
        chk("find(1);\n        $x-", Some("User".into()));
        // `$lastx` (après `$x = $x->team()`, qui redemande le type de `$x` à sa propre
        // affectation jusqu'à la limite de profondeur) : la réponse dépend de cette limite ;
        // seule la comparaison avec l'inférence d'avant la vérifie.
        chk("$endc", Some("Repo".into()));
        chk("$afterint", Some("Repo".into()));
        // Conditions : la dernière branche dans le texte.
        chk("$y-", Some("Repo".into()));
        // Boucles.
        chk("$item-", Some("User".into()));
        chk("$ref-", Some("User".into()));
        chk("$z-", Some("User".into()));
        chk("$w-", Some("User".into()));
        // Fermetures : `use`, fonctions fléchées imbriquées, sans `use` rien.
        chk("$inner-", Some("User".into()));
        chk("$g = fn() => $r-", Some("Repo".into()));
        chk("$h = fn($p) => fn() => $r-", Some("Repo".into()));
        chk("return $x;", None);
        chk("use ($g) { return $g-", Some("Repo".into()));
        chk("$arrow = fn() => $g", Some("Repo".into()));
        // Paramètres : typé, documenté.
        chk("$u-", Some("User".into()));
        chk("$q", Some("Repo".into()));
        chk("\n        $t", Some("Repo".into()));
        // Propriétés, $this, static, parent, retours chaînés.
        chk("$own", Some("Repo".into()));
        chk("\n        $s", Some("Ctl".into()));
        chk("$pt", Some("Team".into()));
        chk("\n        $m", Some("User".into()));
        chk("$this-", Some("Ctl".into()));
        // @var, catch, instanceof, affectations en chaîne.
        chk("\n        $doc", Some("User".into()));
        // `@var` sans nom : à partir de la fin de l'affectation qui suit.
        chk("$doc2", None);
        chk("= $doc2", Some("Team".into()));
        chk("$e-", Some("Oops".into()));
        chk("User) { $u-", Some("User".into()));
        chk("$b-", Some("Repo".into()));
        // Une autre méthode : ses propres variables.
        chk("$bx", Some("User".into()));
        chk("User();\n        $bx = $x;\n        $r-", None);
        chk("return $u-", Some("User".into()));
        assert!(bad.borrow().is_empty(), "{:#?}", bad.borrow());
        same_as_naive(Language::Php, PHP_CASES, &Fake);
    }

    /// Les mêmes réponses que l'inférence d'avant, nœud par nœud, sur les autres exemples (dont
    /// une variable réaffectée à partir d'elle-même des dizaines de fois) et en Python, en
    /// JavaScript et en TypeScript.
    #[test]
    fn same_answers_as_before() {
        same_as_naive(Language::Php, PHP, &Fake);
        let mut chained = String::from("<?php\nfunction f($cls) {\n    $c = new Repo();\n");
        for _ in 0..40 {
            chained.push_str("    $c = $c->self();\n    $d = $c;\n");
        }
        chained.push_str("    $last = $c;\n}\n");
        same_as_naive(Language::Php, &chained, &Fake);
        let py = "class Svc:\n    def run(self, repo: Repo, n):\n        u = repo.find(1)\n        u.team\n        x = Repo()\n        x.all()\n        for one in repo.all():\n            one.team()\n        f = lambda: x.all()\n        def inner():\n            return u.team\n        y: Repo = make()\n        y.find(2)\n        self.go()\n";
        same_as_naive(Language::Python, py, &Fake);
        let js = "class Svc {\n  run(repo) {\n    const u = repo.find(1);\n    let x = new Repo();\n    x = x.self();\n    x.all();\n    const f = () => x.find(1);\n    function g() { return u; }\n    for (const one of repo.all()) { one.team(); }\n    this.go();\n  }\n}\nconst r = new Repo();\nr.all();\n";
        same_as_naive(Language::JavaScript, js, &Fake);
        let ts = "class Svc {\n  run(repo: Repo, u?: User) {\n    const v = repo.find(1);\n    let x: Repo = make();\n    x.all();\n    const y = v as User;\n    y.team;\n    const f = (z: Repo) => z.find(2);\n  }\n}\n";
        same_as_naive(Language::TypeScript, ts, &Fake);
    }

    /// Banc : les réponses de l'inférence comparées à celles d'avant sur tous les fichiers d'un
    /// dossier, nœud par nœud, avec la hiérarchie de tout le dossier.
    ///
    ///   TENET_DIR=<dossier> cargo test --profile fast -p tenet-core --lib same_answers_on_project -- --ignored --nocapture
    #[test]
    #[ignore]
    fn same_answers_on_project() {
        use crate::hierarchy::{Family, Hierarchy};
        use rayon::prelude::*;
        let Some(dir) = std::env::var_os("TENET_DIR") else { return };
        let mut files = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if matches!(Language::from_path(&p), Language::Php | Language::JavaScript | Language::TypeScript | Language::Python) {
                    files.push(p);
                }
            }
        }
        files.sort();
        let texts: Vec<(std::path::PathBuf, String)> = files.into_iter().filter_map(|p| Some((p.clone(), std::fs::read_to_string(&p).ok().filter(|s| s.len() <= 1 << 20)?))).collect();
        let decls: Vec<(std::path::PathBuf, Family, Vec<crate::hierarchy::TypeDecl>)> = texts
            .iter()
            .filter_map(|(p, src)| {
                let lang = Language::from_path(p);
                let s = crate::syntax::Syntax::new(lang, &ropey::Rope::from_str(src))?;
                Some((p.clone(), Family::of(lang)?, crate::hierarchy::type_decls(lang, s.tree()?.root_node(), src.as_bytes())))
            })
            .collect();
        let h = Hierarchy::build(decls.iter().map(|(p, f, d)| (p.as_path(), *f, d.as_slice())));
        let none = |_: &str| None;
        let checked: usize = texts
            .par_iter()
            .map(|(p, src)| {
                let lang = Language::from_path(p);
                let Some(family) = Family::of(lang) else { return 0 };
                let types = crate::hierarchy::ProjectTypes { h: &h, family, fn_ret: &none };
                let Some(s) = crate::syntax::Syntax::new(lang, &ropey::Rope::from_str(src)) else { return 0 };
                let root = s.tree().unwrap().root_node();
                // Les nœuds que le relevé des références interroge, et les variables : tous les
                // nœuds d'un gros fichier coûteraient des minutes à l'inférence d'avant.
                let nodes: Vec<Node> = all_nodes(root).into_iter().filter(|n| n.is_named() && (n.child_count() == 0 || n.kind() == "variable_name" || n.parent().is_some_and(|p| p.child_by_field_name("object").is_some_and(|o| o == *n) || p.child_by_field_name("scope").is_some_and(|o| o == *n)))).collect();
                let mut naive = Infer::new(lang, src.as_bytes(), &types);
                naive.naive = true;
                fn lite<'a>(inf: &Infer<'a>, nodes: &[Node<'a>]) -> Vec<String> {
                    nodes.iter().map(|&n| format!("{:?} {:?} {:?}", inf.type_text(n), inf.class_of(n), inf.scope_of(n).id())).collect()
                }
                let want = lite(&naive, &nodes);
                let got = lite(&Infer::new(lang, src.as_bytes(), &types), &nodes);
                for (i, (a, b)) in want.iter().zip(&got).enumerate() {
                    assert_eq!(a, b, "{} : nœud {:?}", p.display(), nodes[i]);
                }
                nodes.len()
            })
            .sum();
        eprintln!("{} fichiers, {checked} nœuds : mêmes réponses", texts.len());
    }
}
