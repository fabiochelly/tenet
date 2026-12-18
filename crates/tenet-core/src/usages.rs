//! Les références d'un fichier, lues dans l'arbre de syntaxe : appels, instanciations,
//! héritage, imports, types, lectures et écritures de propriétés, chacune avec son genre, la
//! classe de son receveur quand l'inférence la connaît, et la fonction qui la contient.
//! Les commentaires et les chaînes n'en contiennent pas (sauf le code interpolé, qui compte).
//!
//! Sert à « rechercher les usages » (groupés par genre, filtrés par le type du receveur), aux
//! compteurs d'usages et à la hiérarchie des appels.

use std::borrow::Cow;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use tree_sitter::Node;

use crate::Language;
use crate::hierarchy::{Family, Hierarchy, MethodTarget, short_name};
use crate::typeinfer::{Infer, Types};

/// Genre d'usage, dans l'ordre d'affichage des groupes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum UsageKind {
    Call,
    New,
    Extends,
    Implements,
    Import,
    TypeRef,
    StaticRef,
    Read,
    Write,
    Declaration,
}

/// Un nom des références d'un fichier (nom d'un site, classe d'un receveur, fonction) : son
/// rang dans [`FileRefs::names`], où chaque nom n'est écrit qu'une fois.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NameId(u32);

impl NameId {
    /// Le rang du nom, dans l'ordre de [`FileRefs::names`].
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// Ce que la référence désigne.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefTarget {
    /// Méthode, propriété ou constante de classe ; la classe du receveur si on la connaît.
    Member(Option<NameId>),
    Class,
    Function,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefSite {
    /// Le nom (voir [`FileRefs::name`]).
    pub name: NameId,
    pub kind: UsageKind,
    pub target: RefTarget,
    /// Octet de début et de fin dans le fichier.
    pub start: u32,
    pub end: u32,
    /// Ligne (à partir de 0).
    pub line: u32,
    /// La fonction ou méthode qui la contient (rang dans `FileRefs::callables`).
    pub caller: Option<u32>,
}

/// Une fonction ou méthode du fichier : (classe, nom, ligne du nom).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Callable {
    pub class: Option<NameId>,
    pub name: NameId,
    pub line: u32,
}

/// Les références d'un fichier. Les noms (des sites, des classes des receveurs, des fonctions)
/// sont écrits une fois chacun, bout à bout : un gros projet a des centaines de milliers de
/// sites pour quelques dizaines de milliers de noms, et chaque site ne garde qu'un rang.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FileRefs {
    pub sites: Vec<RefSite>,
    pub callables: Vec<Callable>,
    /// Les noms bout à bout, et la fin de chacun.
    text: Box<str>,
    ends: Box<[u32]>,
}

impl FileRefs {
    pub fn name(&self, id: NameId) -> &str {
        let i = id.0 as usize;
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.text[start..self.ends[i] as usize]
    }

    /// Les noms, dans l'ordre de leur rang.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        (0..self.ends.len()).map(|i| self.name(NameId(i as u32)))
    }
}

/// Les noms d'un fichier en cours de relevé : chacun reçoit un rang à sa première rencontre.
#[derive(Default)]
struct Names {
    text: String,
    ends: Vec<u32>,
    ids: FxHashMap<Box<str>, NameId>,
}

impl Names {
    fn id(&mut self, s: &str) -> NameId {
        if let Some(&id) = self.ids.get(s) {
            return id;
        }
        let id = NameId(self.ends.len() as u32);
        self.text.push_str(s);
        self.ends.push(self.text.len() as u32);
        self.ids.insert(s.into(), id);
        id
    }
}

/// Ce que [`classify`] trouve : la classe d'un receveur est lue dans le texte ou inférée.
enum Found<'c> {
    Member(Option<Cow<'c, str>>),
    Class,
    Function,
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

fn is_field(parent: Node, field: &str, n: Node) -> bool {
    parent.child_by_field_name(field).is_some_and(|x| x.id() == n.id())
}

/// Une écriture : la cible d'une affectation (`up` : le parent de `n`).
fn written(n: Node, up: Option<Node>) -> bool {
    up.is_some_and(|p| matches!(p.kind(), "assignment_expression" | "augmented_assignment_expression" | "assignment" | "augmented_assignment" | "reference_assignment_expression") && is_field(p, "left", n))
}

/// Le parent de `n`, celui du parcours (`known`) : le même que `Node::parent`, qui redescend
/// depuis la racine (à chaque feuille, des centaines de frères passés en revue dans une longue
/// classe), sauf pour un nœud vide (un nœud manquant), où `Node::parent` peut s'arrêter sur un
/// autre ancêtre : celui-là reste demandé à `Node::parent`.
fn parent_of<'t>(n: Node<'t>, known: Option<Node<'t>>) -> Option<Node<'t>> {
    if n.start_byte() < n.end_byte() {
        #[cfg(test)]
        if CHECK_PARENTS.get() {
            assert_eq!(known, n.parent(), "parent de {n:?}");
        }
        known
    } else {
        n.parent()
    }
}

#[cfg(test)]
thread_local! {
    /// Essais : vérifier chaque parent pris au parcours contre `Node::parent`.
    static CHECK_PARENTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const CLASSES: &[&str] = &["class_declaration", "interface_declaration", "trait_declaration", "enum_declaration", "class_definition", "abstract_class_declaration"];
const CALLABLES: &[&str] = &["method_declaration", "function_definition", "method_definition", "function_declaration", "generator_function_declaration"];

/// Les références d'un fichier.
pub fn file_refs(lang: Language, root: Node, src: &[u8], types: &dyn Types) -> FileRefs {
    let inf = Infer::new(lang, src, types);
    let mut out = FileRefs::default();
    let mut names = Names::default();
    // (nœud, son parent, le parent de son parent, classe englobante, fonction englobante). Les
    // parents viennent du parcours : `Node::parent` redescend depuis la racine de l'arbre, à
    // chaque feuille du fichier.
    type Frame<'t, 's> = (Node<'t>, Option<Node<'t>>, Option<Node<'t>>, Option<&'s str>, Option<u32>);
    let mut stack: Vec<Frame> = vec![(root, None, None, None, None)];
    while let Some((n, parent, grand, class, caller)) = stack.pop() {
        let (mut class, mut caller) = (class, caller);
        if CLASSES.contains(&n.kind())
            && let Some(nm) = n.child_by_field_name("name")
        {
            class = Some(text(nm, src));
        }
        if CALLABLES.contains(&n.kind())
            && let Some(nm) = n.child_by_field_name("name")
        {
            out.callables.push(Callable { class: class.map(|c| names.id(c)), name: names.id(text(nm, src)), line: nm.start_position().row as u32 });
            caller = Some(out.callables.len() as u32 - 1);
        }
        if n.kind() == "comment" {
            continue;
        }
        if n.child_count() == 0 || matches!(n.kind(), "variable_name" | "qualified_name") {
            if let Some(parent) = parent
                && let Some((kind, found, at)) = classify(lang, &inf, n, parent, grand, src, class)
            {
                let name = text(at, src);
                let name = if lang == Language::Php { name.trim_start_matches('$') } else { name };
                let target = match found {
                    Found::Member(c) => RefTarget::Member(c.map(|c| names.id(&c))),
                    Found::Class => RefTarget::Class,
                    Found::Function => RefTarget::Function,
                };
                out.sites.push(RefSite { name: names.id(short_name(name)), kind, target, start: at.start_byte() as u32, end: at.end_byte() as u32, line: at.start_position().row as u32, caller });
            }
            continue;
        }
        let mut c = n.walk();
        let children: Vec<Node> = n.children(&mut c).collect();
        for ch in children.into_iter().rev() {
            stack.push((ch, Some(n), parent, class, caller));
        }
    }
    out.sites.sort_by_key(|s| s.start);
    // Gardées par la recherche d'usages tant que le fichier ne change pas : sans la marge de
    // croissance du vecteur (un tiers de la place en moyenne).
    out.sites = exact(out.sites);
    out.callables = exact(out.callables);
    out.text = names.text.into_boxed_str();
    out.ends = names.ends.into_boxed_slice();
    out
}

/// Le vecteur dans un bloc à sa taille. `shrink_to_fit` n'y suffit pas : mimalloc garde le
/// même bloc tant que la nouvelle taille en dépasse la moitié.
fn exact<T>(v: Vec<T>) -> Vec<T> {
    if v.capacity() == v.len() {
        return v;
    }
    let mut out = Vec::with_capacity(v.len());
    out.extend(v);
    out
}

/// Le genre de référence d'un nœud feuille (ou d'un nom qualifié, d'une variable PHP).
/// `grand` : le parent de `parent` dans le parcours (voir [`parent_of`]).
#[allow(clippy::too_many_arguments)]
fn classify<'t, 'c>(lang: Language, inf: &Infer<'t>, n: Node<'t>, parent: Node<'t>, grand: Option<Node<'t>>, src: &[u8], class: Option<&'c str>) -> Option<(UsageKind, Found<'c>, Node<'t>)> {
    use Found as T;
    use UsageKind as K;
    // Le parent de `parent`, et les écritures sur `parent` ou sur `n`.
    let grand = || parent_of(parent, grand);
    let parent_written = || written(parent, grand());
    let member = |obj: Option<Node<'t>>| T::Member(obj.and_then(|o| inf.class_of(o)).map(Into::into));
    match lang {
        Language::Php => {
            // `A::$x` : propriété statique.
            if n.kind() == "variable_name" {
                if parent.kind() == "scoped_property_access_expression" && is_field(parent, "name", n) {
                    let scope = parent.child_by_field_name("scope");
                    let cls = scope.and_then(|s| scope_class(inf, s, src));
                    return Some((if parent_written() { K::Write } else { K::Read }, T::Member(cls.map(Into::into)), n));
                }
                if parent.kind() == "property_element" {
                    return Some((K::Declaration, T::Member(class.map(Into::into)), n));
                }
                return None;
            }
            let qualified = n.kind() == "qualified_name";
            if n.kind() != "name" && !qualified {
                return None;
            }
            // Les segments d'un nom qualifié : le nom entier compte, une fois.
            if parent.kind() == "qualified_name" || parent.kind() == "namespace_name" || parent.kind() == "variable_name" {
                return None;
            }
            let p = parent.kind();
            Some(match p {
                "member_call_expression" | "nullsafe_member_call_expression" if is_field(parent, "name", n) => (K::Call, member(parent.child_by_field_name("object")), n),
                "member_access_expression" | "nullsafe_member_access_expression" if is_field(parent, "name", n) => (if parent_written() { K::Write } else { K::Read }, member(parent.child_by_field_name("object")), n),
                "scoped_call_expression" if is_field(parent, "name", n) => {
                    let cls = parent.child_by_field_name("scope").and_then(|s| scope_class(inf, s, src));
                    (K::Call, T::Member(cls.map(Into::into)), n)
                }
                "scoped_call_expression" | "scoped_property_access_expression" => (K::StaticRef, T::Class, n),
                "class_constant_access_expression" => {
                    if parent.named_child(0).is_some_and(|x| x.id() == n.id()) {
                        (K::StaticRef, T::Class, n)
                    } else {
                        let cls = parent.named_child(0).and_then(|s| scope_class(inf, s, src));
                        (K::Read, T::Member(cls.map(Into::into)), n)
                    }
                }
                "object_creation_expression" => (K::New, T::Class, n),
                "function_call_expression" if is_field(parent, "function", n) => (K::Call, T::Function, n),
                "base_clause" => (K::Extends, T::Class, n),
                "class_interface_clause" => (K::Implements, T::Class, n),
                "use_declaration" => (K::Extends, T::Class, n),
                "named_type" | "type_list" | "catch_clause" => (K::TypeRef, T::Class, n),
                "binary_expression" if is_field(parent, "right", n) && parent.child_by_field_name("operator").is_some_and(|o| text(o, src).eq_ignore_ascii_case("instanceof")) => (K::TypeRef, T::Class, n),
                "namespace_use_clause" => (K::Import, T::Class, n),
                "method_declaration" => (K::Declaration, T::Member(class.map(Into::into)), n),
                "const_element" => (K::Declaration, T::Member(class.map(Into::into)), n),
                "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" => (K::Declaration, T::Class, n),
                "function_definition" => (K::Declaration, T::Function, n),
                _ => return None,
            })
        }
        Language::Python => {
            if n.kind() != "identifier" {
                return None;
            }
            let name = text(n, src);
            let p = parent.kind();
            Some(match p {
                "attribute" if is_field(parent, "attribute", n) => {
                    let call = grand().is_some_and(|g| g.kind() == "call" && is_field(g, "function", parent));
                    (if call { K::Call } else if parent_written() { K::Write } else { K::Read }, member(parent.child_by_field_name("object")), n)
                }
                "call" if is_field(parent, "function", n) => {
                    if inf.types.is_class(name) {
                        (K::New, T::Class, n)
                    } else {
                        (K::Call, T::Function, n)
                    }
                }
                "class_definition" if is_field(parent, "name", n) => (K::Declaration, T::Class, n),
                "function_definition" if is_field(parent, "name", n) => match class {
                    Some(c) if grand().is_some_and(|b| b.kind() == "block") => (K::Declaration, T::Member(Some(c.into())), n),
                    _ => (K::Declaration, T::Function, n),
                },
                "argument_list" if grand().is_some_and(|g| g.kind() == "class_definition") => (K::Extends, T::Class, n),
                "dotted_name" | "aliased_import" if ancestor_is(n, &["import_statement", "import_from_statement"]) => (K::Import, if inf.types.is_class(name) { T::Class } else { T::Function }, n),
                "type" | "generic_type" | "type_parameter" => (K::TypeRef, T::Class, n),
                _ if inf.types.is_class(name) && !written(n, parent_of(n, Some(parent))) => {
                    if p == "attribute" { (K::StaticRef, T::Class, n) } else { (K::TypeRef, T::Class, n) }
                }
                _ => return None,
            })
        }
        Language::JavaScript | Language::TypeScript | Language::Tsx => {
            let name = text(n, src);
            let p = parent.kind();
            Some(match (n.kind(), p) {
                ("property_identifier", "member_expression") if is_field(parent, "property", n) => {
                    let call = grand().is_some_and(|g| g.kind() == "call_expression" && is_field(g, "function", parent));
                    (if call { K::Call } else if parent_written() { K::Write } else { K::Read }, member(parent.child_by_field_name("object")), n)
                }
                ("property_identifier", "method_definition" | "method_signature" | "abstract_method_signature" | "public_field_definition" | "property_signature") if is_field(parent, "name", n) => {
                    (K::Declaration, T::Member(class.map(Into::into)), n)
                }
                ("identifier" | "type_identifier", "class_declaration" | "abstract_class_declaration" | "interface_declaration") if is_field(parent, "name", n) => (K::Declaration, T::Class, n),
                ("identifier", "function_declaration" | "generator_function_declaration") if is_field(parent, "name", n) => (K::Declaration, T::Function, n),
                ("identifier", "new_expression") => (K::New, T::Class, n),
                ("identifier", "call_expression") if is_field(parent, "function", n) => (K::Call, T::Function, n),
                ("identifier", "class_heritage" | "extends_clause") => (K::Extends, T::Class, n),
                ("type_identifier", "implements_clause") => (K::Implements, T::Class, n),
                ("type_identifier", "extends_type_clause") => (K::Extends, T::Class, n),
                ("identifier", "import_specifier" | "import_clause" | "namespace_import") => (K::Import, if inf.types.is_class(name) { T::Class } else { T::Function }, n),
                ("type_identifier", _) => (K::TypeRef, T::Class, n),
                ("identifier", "member_expression") if is_field(parent, "object", n) && inf.types.is_class(name) => (K::StaticRef, T::Class, n),
                ("identifier", "binary_expression") if parent.child_by_field_name("operator").is_some_and(|o| text(o, src) == "instanceof") && is_field(parent, "right", n) => (K::TypeRef, T::Class, n),
                _ => return None,
            })
        }
        _ => None,
    }
}

fn ancestor_is(n: Node, kinds: &[&str]) -> bool {
    let mut up = n.parent();
    while let Some(p) = up {
        if kinds.contains(&p.kind()) {
            return true;
        }
        up = p.parent();
    }
    false
}

fn scope_class<'t>(inf: &Infer<'t>, scope: Node<'t>, src: &[u8]) -> Option<String> {
    match scope.kind() {
        "relative_scope" => {
            let here = inf.enclosing_class(scope)?;
            if text(scope, src).eq_ignore_ascii_case("parent") { inf.types.parent_of(&here) } else { Some(here) }
        }
        "name" | "qualified_name" => Some(short_name(text(scope, src)).to_string()),
        _ => inf.class_of(scope),
    }
}

// ---------------------------------------------------------------- recherche

/// Ce que l'on cherche.
#[derive(Clone, Debug)]
pub enum Want {
    /// Une méthode, propriété ou constante : son nom, et la déclaration visée si on la connaît.
    Member { name: String, decl: Option<MethodTarget>, class: Option<String> },
    Class { name: String },
    Function { name: String },
}

/// Ce qu'un usage trouvé vaut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    /// Sûr : le receveur est du bon type (ou ce n'est pas un membre).
    Yes,
    /// Le receveur est inconnu : peut-être.
    Maybe,
}

/// Pour une méthode visée : les noms (clés) des types dont le receveur atteint cette
/// déclaration, et si le nom est porté par d'autres méthodes du projet (sinon un receveur
/// inconnu est presque sûrement le bon).
#[derive(Clone, Debug)]
pub struct MemberFilter {
    accept: std::collections::HashSet<String>,
    ambiguous: bool,
    family: Family,
}

impl MemberFilter {
    pub fn new(h: &Hierarchy, family: Family, name: &str, decl: Option<MethodTarget>, class: Option<&str>) -> Self {
        let mut accept = std::collections::HashSet::new();
        let owners = h.types.iter().filter(|t| t.family == family && t.method(name).is_some()).count();
        match (decl, class) {
            (Some(d), _) => {
                let start = d.type_id;
                for id in std::iter::once(start).chain(h.descendants(start)) {
                    if h.resolve_method(id, name) == Some(d) {
                        accept.insert(crate::hierarchy::key(family, &h.types[id].decl.name));
                    }
                }
            }
            // Propriété ou constante : la classe et ses descendants.
            (None, Some(c)) => {
                for &id in h.find(family, c) {
                    accept.insert(crate::hierarchy::key(family, c));
                    for d in h.descendants(id) {
                        accept.insert(crate::hierarchy::key(family, &h.types[d].decl.name));
                    }
                }
                if h.find(family, c).is_empty() {
                    accept.insert(crate::hierarchy::key(family, c));
                }
            }
            (None, None) => {}
        }
        // Plusieurs classes déclarent ce nom (ou la cible est une propriété) : un receveur
        // inconnu reste un « peut-être ».
        let ambiguous = owners != 1 || decl.is_none();
        MemberFilter { accept, ambiguous, family }
    }

    pub fn check(&self, receiver: Option<&str>) -> Option<Match> {
        match receiver {
            None => Some(if self.ambiguous { Match::Maybe } else { Match::Yes }),
            // Rien de connu sur la cible : tout receveur est possible.
            Some(_) if self.accept.is_empty() => Some(Match::Maybe),
            Some(r) => self.accept.contains(&crate::hierarchy::key(self.family, r)).then_some(Match::Yes),
        }
    }
}

/// Le site correspond-il à ce que l'on cherche ? Les déclarations n'en sont pas.
pub fn site_matches(refs: &FileRefs, site: &RefSite, want: &Want, family: Family, filter: Option<&MemberFilter>) -> Option<Match> {
    if site.kind == UsageKind::Declaration {
        return None;
    }
    let site_name = refs.name(site.name);
    match (want, site.target) {
        (Want::Member { name, .. }, RefTarget::Member(recv)) if family.same(name, site_name) => match filter {
            Some(f) => f.check(recv.map(|c| refs.name(c))),
            None => Some(Match::Yes),
        },
        (Want::Class { name }, RefTarget::Class) if family.same(short_name(name), site_name) => Some(Match::Yes),
        (Want::Class { name } | Want::Function { name }, _) if site.kind == UsageKind::Import && family.same(short_name(name), site_name) => Some(Match::Yes),
        (Want::Function { name }, RefTarget::Function) if family.same(short_name(name), site_name) => Some(Match::Yes),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hierarchy::{ProjectTypes, type_decls};

    const SRC: &str = r#"<?php
use App\Models\Repo;
class Base { function save() {} }
class Child extends Base implements Thing {
    private Repo $repo;
    function save() { parent::save(); $this->repo->find(1); }
    function run(Base $b) {
        // save() dans un commentaire, et dans une chaîne : 'save()'
        $b->save();
        $x->save();
        $c = new Child();
        $c->save();
        $this->total = 3;
        echo $this->total;
        if ($b instanceof Child) {}
        helper(Base::KIND);
        echo "{$c->save()}";
    }
}
"#;

    /// Les parents pris au parcours sont ceux de `Node::parent`, pour chaque nœud non vide
    /// qu'interroge le relevé, dans des fichiers PHP, Python et JavaScript, entiers ou coupés
    /// (nœuds manquants, erreurs) ; les références relevées ne dépendent pas de la vérification.
    #[test]
    fn parents_from_walk_match_node_parent() {
        let py = "import os\nfrom a.b import C as D\nclass K(Base, metaclass=M):\n    x: int = 1\n    def run(self, repo: Repo):\n        self.y = repo.find(1)\n        self.y.z += 2\n        K.attr = os.path.join('a', 'b')\n        Base.go(self)\n        call()(1).w = 3\n        def inner():\n            return self.y\n";
        let js = "class A extends B { m() { this.x = 1; this.go(); new C().d.e = f(); } }\nconst o = { a: 1 }; o.a = A.b;\n";
        let mut cases: Vec<(Language, String)> = vec![(Language::Python, py.into()), (Language::Php, SRC.into()), (Language::JavaScript, js.into())];
        for (lang, src) in cases.clone() {
            // Coupés en plusieurs endroits : des nœuds manquants (vides) et des erreurs.
            for cut in (1..src.len()).step_by(7).filter(|&c| src.is_char_boundary(c)) {
                cases.push((lang, src[..cut].to_string()));
            }
            cases.push((lang, src.replace(':', "")));
            cases.push((lang, src.replace(')', "")));
        }
        // Des classes connues : la branche des noms de classe est prise.
        let decls: Vec<(std::path::PathBuf, Family, Vec<crate::hierarchy::TypeDecl>)> = [(Language::Python, "k.py", py, "class Base:\n    pass\nclass C:\n    pass\n"), (Language::JavaScript, "a.js", js, "class B {}\nclass C {}\n")]
            .iter()
            .map(|(l, p, src, extra)| {
                let src = format!("{src}\n{extra}");
                let s = crate::syntax::Syntax::new(*l, &ropey::Rope::from_str(&src)).unwrap();
                (std::path::PathBuf::from(p), Family::of(*l).unwrap(), type_decls(*l, s.tree().unwrap().root_node(), src.as_bytes()))
            })
            .collect();
        let h = Hierarchy::build(decls.iter().map(|(p, f, d)| (p.as_path(), *f, d.as_slice())));
        let none = |_: &str| None;
        for (lang, src) in &cases {
            let s = crate::syntax::Syntax::new(*lang, &ropey::Rope::from_str(src)).unwrap();
            let Some(family) = Family::of(*lang) else { continue };
            let types = ProjectTypes { h: &h, family, fn_ret: &none };
            let root = s.tree().unwrap().root_node();
            let plain = file_refs(*lang, root, src.as_bytes(), &types);
            CHECK_PARENTS.set(true);
            let checked = file_refs(*lang, root, src.as_bytes(), &types);
            CHECK_PARENTS.set(false);
            assert_eq!(format!("{:?}", plain.sites), format!("{:?}", checked.sites));
        }
    }

    fn setup() -> (Hierarchy, FileRefs) {
        let rope = ropey::Rope::from_str(SRC);
        let s = crate::syntax::Syntax::new(Language::Php, &rope).unwrap();
        let root = s.tree().unwrap().root_node();
        let decls = type_decls(Language::Php, root, SRC.as_bytes());
        let p = std::path::PathBuf::from("a.php");
        let h = Hierarchy::build([(p.as_path(), Family::Php, decls.as_slice())]);
        let none = |_: &str| None;
        let types = ProjectTypes { h: &h, family: Family::Php, fn_ret: &none };
        let refs = file_refs(Language::Php, root, SRC.as_bytes(), &types);
        (h, refs)
    }

    #[test]
    fn classifies_sites() {
        let (_, refs) = setup();
        let kinds = |name: &str| refs.sites.iter().filter(|s| refs.name(s.name) == name).map(|s| (s.kind, s.line)).collect::<Vec<_>>();
        assert_eq!(kinds("save"), vec![(UsageKind::Declaration, 2), (UsageKind::Declaration, 5), (UsageKind::Call, 5), (UsageKind::Call, 8), (UsageKind::Call, 9), (UsageKind::Call, 11), (UsageKind::Call, 16)]);
        assert_eq!(kinds("Child"), vec![(UsageKind::Declaration, 3), (UsageKind::New, 10), (UsageKind::TypeRef, 14)]);
        assert_eq!(kinds("Base"), vec![(UsageKind::Declaration, 2), (UsageKind::Extends, 3), (UsageKind::TypeRef, 6), (UsageKind::StaticRef, 15)]);
        assert_eq!(kinds("total"), vec![(UsageKind::Write, 12), (UsageKind::Read, 13)]);
        assert_eq!(kinds("Repo"), vec![(UsageKind::Import, 1), (UsageKind::TypeRef, 4)]);
        assert_eq!(kinds("helper"), vec![(UsageKind::Call, 15)]);
        // La fonction qui contient l'appel.
        let s = refs.sites.iter().find(|s| refs.name(s.name) == "find").unwrap();
        let c = &refs.callables[s.caller.unwrap() as usize];
        assert_eq!((c.class.map(|c| refs.name(c)), refs.name(c.name)), (Some("Child"), "save"));
    }

    #[test]
    fn filters_by_receiver() {
        let (h, refs) = setup();
        let base = h.find(Family::Php, "Base")[0];
        let child = h.find(Family::Php, "Child")[0];
        let base_save = h.resolve_method(base, "save").unwrap();
        let child_save = h.resolve_method(child, "save").unwrap();
        let hits = |d: MethodTarget| {
            let want = Want::Member { name: "save".into(), decl: Some(d), class: None };
            let f = MemberFilter::new(&h, Family::Php, "save", Some(d), None);
            refs.sites.iter().filter_map(|s| site_matches(&refs, s, &want, Family::Php, Some(&f)).map(|m| (s.line, m))).collect::<Vec<_>>()
        };
        // Base::save : parent::save() et $b->save() ; $x inconnu : peut-être.
        assert_eq!(hits(base_save), vec![(5, Match::Yes), (8, Match::Yes), (9, Match::Maybe)]);
        // Child::save : les appels sur un Child.
        assert_eq!(hits(child_save), vec![(9, Match::Maybe), (11, Match::Yes), (16, Match::Yes)]);
    }
}

/// Banc : les références de tous les fichiers d'un dossier, une ligne par fichier (chemin,
/// nombre de sites, empreinte des sites et des fonctions), pour vérifier qu'un changement de
/// l'inférence ou du relevé ne change rien. La hiérarchie est celle de tout le dossier.
///
///   TENET_DIR=<dossier> TENET_OUT=<fichier> [TENET_SKIP=chemin,…] cargo test --profile fast \
///     -p tenet-core --lib refs_dump -- --ignored --nocapture
#[cfg(test)]
mod bench {
    use super::*;

    #[test]
    #[ignore]
    fn refs_dump() {
        use std::hash::{Hash, Hasher};
        let (Some(dir), Some(out)) = (std::env::var_os("TENET_DIR"), std::env::var_os("TENET_OUT")) else { return };
        let skip: Vec<String> = std::env::var("TENET_SKIP").unwrap_or_default().split(',').filter(|s| !s.is_empty()).map(String::from).collect();
        let mut files = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if matches!(Language::from_path(&p), Language::Php | Language::JavaScript | Language::TypeScript | Language::Python) && !skip.iter().any(|s| p.ends_with(s)) {
                    files.push(p);
                }
            }
        }
        files.sort();
        let parsed: Vec<(std::path::PathBuf, String, crate::syntax::Syntax)> = files
            .into_iter()
            .filter_map(|p| {
                let src = std::fs::read_to_string(&p).ok().filter(|s| s.len() <= 1 << 20)?;
                let s = crate::syntax::Syntax::new(Language::from_path(&p), &ropey::Rope::from_str(&src))?;
                Some((p, src, s))
            })
            .collect();
        let decls: Vec<(std::path::PathBuf, Family, Vec<crate::hierarchy::TypeDecl>)> = parsed.iter().filter_map(|(p, src, s)| Some((p.clone(), Family::of(Language::from_path(p))?, crate::hierarchy::type_decls(Language::from_path(p), s.tree()?.root_node(), src.as_bytes())))).collect();
        let h = Hierarchy::build(decls.iter().map(|(p, f, d)| (p.as_path(), *f, d.as_slice())));
        let none = |_: &str| None;
        let mut text = String::new();
        let t = std::time::Instant::now();
        for (p, src, s) in &parsed {
            let Some(family) = Family::of(Language::from_path(p)) else { continue };
            let types = crate::hierarchy::ProjectTypes { h: &h, family, fn_ret: &none };
            let one = std::time::Instant::now();
            let refs = file_refs(Language::from_path(p), s.tree().unwrap().root_node(), src.as_bytes(), &types);
            if one.elapsed().as_millis() >= 300 {
                eprintln!("lent : {} ({} Ko) {} ms", p.display(), src.len() >> 10, one.elapsed().as_millis());
            }
            let mut hh = std::collections::hash_map::DefaultHasher::new();
            // Les sites et les fonctions en clair (noms et classes), indépendamment de leur forme
            // en mémoire.
            for s in &refs.sites {
                let target = match s.target {
                    RefTarget::Member(c) => format!("Member({:?})", c.map(|c| refs.name(c))),
                    RefTarget::Class => "Class".into(),
                    RefTarget::Function => "Function".into(),
                };
                (refs.name(s.name), s.kind, target, s.start, s.end, s.line, s.caller).hash(&mut hh);
            }
            for c in &refs.callables {
                (c.class.map(|c| refs.name(c)), refs.name(c.name), c.line).hash(&mut hh);
            }
            text.push_str(&format!("{} {} {:016x}\n", p.display(), refs.sites.len(), hh.finish()));
        }
        eprintln!("{} fichiers en {} ms", parsed.len(), t.elapsed().as_millis());
        std::fs::write(out, text).unwrap();
    }
}
