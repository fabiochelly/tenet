//! Types PHP, à la manière d'IntelliJ : ce que déclarent les classes du projet (méthodes,
//! propriétés, constantes, avec leurs types et ceux de la phpdoc), et l'inférence du type d'une
//! expression, pour compléter les membres après `->`, `?->` et `::`.
//!
//! L'inférence suit le code sans l'exécuter : `new X`, paramètres et propriétés typés, types de
//! retour déclarés ou écrits en phpdoc (`@var`, `@param`, `@return`, `@property`, `@method`,
//! `@mixin`), `instanceof` (dans le bloc du `if`, ou après un `if (!$x instanceof X) return;`),
//! `catch (X $e)`, `foreach` sur un tableau typé (`X[]`, `array<int, X>`), appels chaînés,
//! fabriques statiques (`static`, `self`), `$this` dans la classe, `global $x` (affectation au
//! niveau du fichier dans le projet). Les classes natives courantes viennent de `phpstubs.php`.
//!
//! Principe : mieux vaut ne rien proposer que proposer faux. Une expression dont le type est
//! inconnu ne donne rien ; l'application se rabat alors sur le serveur de langage.

use std::collections::HashSet;
use std::sync::OnceLock;

use tree_sitter::{Node, Parser, Tree};

use crate::flat::{Flat, field, kind as node_kind};
pub use crate::phpcheck::{ClassKind, Vis};
use crate::signature::Param;

// ---------------------------------------------------------------- modèle

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum MemberKind {
    Method,
    Property,
    Constant,
    /// Cas d'une énumération.
    Case,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Member {
    /// Nom tel qu'écrit ; une propriété, sans `$`.
    pub name: String,
    pub kind: MemberKind,
    /// Type de retour (méthode), type (propriété), valeur (constante). Noms de classes résolus
    /// (espace de noms complet, sans `\` initial) ; vide : inconnu.
    pub ty: String,
    pub params: Vec<Param>,
    pub is_static: bool,
    pub is_abstract: bool,
    pub is_final: bool,
    pub vis: Vis,
    /// Déclaré par la phpdoc (`@property`, `@method`) ou affecté sans déclaration (`$this->x = …`).
    pub magic: bool,
    pub deprecated: bool,
    /// Première phrase de la documentation.
    pub doc: String,
    pub line: usize,
}

impl Member {
    fn new(name: &str, kind: MemberKind) -> Self {
        Self {
            name: name.to_string(),
            kind,
            ty: String::new(),
            params: Vec::new(),
            is_static: false,
            is_abstract: false,
            is_final: false,
            vis: Vis::Public,
            magic: false,
            deprecated: false,
            doc: String::new(),
            line: 0,
        }
    }

    /// `(int $a, string $b = '')`, pour la liste de complétion.
    pub fn params_text(&self) -> String {
        let mut s = String::from("(");
        for (i, p) in self.params.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            if !p.ty.is_empty() {
                s.push_str(&short_type(&p.ty));
                s.push(' ');
            }
            if p.variadic {
                s.push_str("...");
            }
            s.push('$');
            s.push_str(&p.name);
            if !p.default.is_empty() {
                s.push_str(" = ");
                s.push_str(&p.default);
            }
        }
        s.push(')');
        s
    }
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Class {
    pub name: String,
    /// Nom complet, sans `\` initial.
    pub fqn: String,
    pub kind: ClassKind,
    pub is_abstract: bool,
    pub is_final: bool,
    pub parent: Option<String>,
    pub interfaces: Vec<String>,
    pub traits: Vec<String>,
    /// `@mixin X` : les membres de X sont aussi ceux de la classe.
    pub mixins: Vec<String>,
    pub members: Vec<Member>,
    pub line: usize,
    /// Octets de la déclaration dans son fichier.
    pub span: (usize, usize),
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Function {
    pub name: String,
    pub fqn: String,
    pub ret: String,
    pub params: Vec<Param>,
    pub doc: String,
    pub line: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum UseKind {
    Class,
    Function,
    Const,
}

/// Un `use` du fichier.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Use {
    pub alias: String,
    pub fqn: String,
    pub kind: UseKind,
}

/// Ce qu'un fichier PHP apprend aux types.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FileTypes {
    pub namespace: String,
    pub uses: Vec<Use>,
    pub classes: Vec<Class>,
    pub functions: Vec<Function>,
    /// Variables affectées par `new X` hors de toute fonction : (nom sans `$`, classe).
    pub globals: Vec<(String, String)>,
}

/// Où chercher classes et fonctions : l'index du projet.
pub trait Classes {
    /// Les classes de ce nom court (minuscules, sans espace de noms).
    fn classes(&self, key: &str) -> Vec<&Class>;
    /// Les fonctions de ce nom court (minuscules).
    fn functions(&self, key: &str) -> Vec<&Function>;
    /// Type d'une variable globale du projet (`$tpl = new tpl()` au niveau d'un fichier).
    fn global(&self, _name: &str) -> Option<String> {
        None
    }
}

/// Aucun projet : pour les tests et les fichiers isolés.
pub struct NoClasses;

impl Classes for NoClasses {
    fn classes(&self, _key: &str) -> Vec<&Class> {
        Vec::new()
    }
    fn functions(&self, _key: &str) -> Vec<&Function> {
        Vec::new()
    }
}

/// Classe ou fonction : clé de recherche (nom court en minuscules).
pub fn key(name: &str) -> String {
    name.trim().trim_start_matches('\\').rsplit('\\').next().unwrap_or("").to_ascii_lowercase()
}

/// Nom court d'un nom complet.
pub fn short(name: &str) -> &str {
    name.rsplit('\\').next().unwrap_or(name)
}

// ---------------------------------------------------------------- types en texte

const PRIMITIVES: &[&str] = &[
    "int",
    "integer",
    "float",
    "double",
    "string",
    "bool",
    "boolean",
    "array",
    "object",
    "mixed",
    "void",
    "null",
    "callable",
    "iterable",
    "false",
    "true",
    "never",
    "resource",
    "list",
    "non-empty-array",
    "non-empty-list",
    "array-key",
    "class-string",
    "positive-int",
    "negative-int",
    "non-negative-int",
    "non-empty-string",
    "numeric-string",
    "literal-string",
    "callable-string",
    "scalar",
    "numeric",
    "key-of",
    "value-of",
    "self",
    "static",
    "parent",
    "$this",
];

pub fn is_primitive(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    PRIMITIVES.contains(&l.as_str())
}

/// Le nom complet d'un nom de classe écrit dans un fichier (règles de PHP : `\` absolu, alias
/// des `use`, sinon l'espace de noms du fichier).
pub fn resolve_name(name: &str, ns: &str, uses: &[Use]) -> String {
    let name = name.trim();
    if let Some(abs) = name.strip_prefix('\\') {
        return abs.to_string();
    }
    if is_primitive(name) {
        return name.to_ascii_lowercase();
    }
    if let Some(rest) = name.strip_prefix("namespace\\") {
        return if ns.is_empty() { rest.to_string() } else { format!("{ns}\\{rest}") };
    }
    let (first, rest) = match name.split_once('\\') {
        Some((f, r)) => (f, Some(r)),
        None => (name, None),
    };
    if let Some(u) = uses.iter().find(|u| u.kind == UseKind::Class && u.alias.eq_ignore_ascii_case(first)) {
        return match rest {
            Some(r) => format!("{}\\{r}", u.fqn),
            None => u.fqn.clone(),
        };
    }
    if ns.is_empty() { name.to_string() } else { format!("{ns}\\{name}") }
}

/// Résout chaque nom de classe d'une expression de type (`?Foo|Bar[]`, `array<int, Foo>`).
pub fn resolve_type(ty: &str, ns: &str, uses: &[Use]) -> String {
    let ty = ty.trim();
    if ty.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(ty.len() + 8);
    let mut token = String::new();
    // Profondeur dans `{…}` (formes de tableaux : les clés ne sont pas des classes).
    let mut brace = 0;
    let flush = |token: &mut String, out: &mut String, brace: i32| {
        if token.is_empty() {
            return;
        }
        if brace > 0 || token.chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-') || token.starts_with('\'') {
            out.push_str(token);
        } else {
            out.push_str(&resolve_name(token, ns, uses));
        }
        token.clear();
    };
    for c in ty.chars() {
        if c.is_alphanumeric() || c == '_' || c == '\\' || c == '$' || (c == '-' && !token.is_empty()) {
            token.push(c);
        } else {
            flush(&mut token, &mut out, brace);
            match c {
                '{' => brace += 1,
                '}' => brace -= 1,
                _ => {}
            }
            out.push(c);
        }
    }
    flush(&mut token, &mut out, brace);
    out
}

/// Les parties d'une union ou d'une intersection, sans `?` ni parenthèses.
pub fn union_parts(ty: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in ty.char_indices() {
        match c {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            '|' | '&' if depth == 0 => {
                parts.push(&ty[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&ty[start..]);
    parts.into_iter().map(|p| p.trim().trim_start_matches('?').trim()).map(|p| if p.starts_with('(') && p.ends_with(')') { &p[1..p.len() - 1] } else { p }).filter(|p| !p.is_empty()).collect()
}

/// Les classes nommées par un type (`?Foo|null` → Foo ; `Collection<User>` → Collection),
/// mots-clés relatifs compris (`static`, `self`, `$this`, `parent`).
pub fn class_types(ty: &str) -> Vec<String> {
    let mut out = Vec::new();
    for p in union_parts(ty) {
        if p.ends_with("[]") || p.contains('{') {
            continue;
        }
        let base = p.split('<').next().unwrap_or(p).trim();
        let l = base.to_ascii_lowercase();
        if matches!(l.as_str(), "static" | "self" | "$this" | "parent") || (!is_primitive(base) && !base.is_empty() && !base.starts_with('\'') && !base.starts_with('"')) {
            let b = base.trim_start_matches('\\').to_string();
            if !out.contains(&b) {
                out.push(b);
            }
        }
    }
    out
}

/// Les arguments `<…>` d'un type générique, au premier niveau.
fn generic_args(p: &str) -> Option<(&str, Vec<&str>)> {
    let open = p.find('<')?;
    let close = p.rfind('>')?;
    if close <= open {
        return None;
    }
    let inner = &p[open + 1..close];
    let mut args = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in inner.char_indices() {
        match c {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            ',' if depth == 0 => {
                args.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    args.push(inner[start..].trim());
    Some((p[..open].trim(), args))
}

/// Le type des éléments d'une collection : `Foo[]` → Foo, `array<int, Foo>` → Foo,
/// `Generator<int, Foo>` → Foo, `Collection<Foo>` → Foo.
pub fn element_type(ty: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for p in union_parts(ty) {
        let elem = if let Some(e) = p.strip_suffix("[]") {
            Some(e.to_string())
        } else if let Some((base, args)) = generic_args(p) {
            let b = key(base);
            if b == "generator" && args.len() >= 2 { Some(args[1].to_string()) } else { args.last().map(|a| a.to_string()) }
        } else {
            None
        };
        if let Some(e) = elem.filter(|e| !e.is_empty())
            && !out.contains(&e)
        {
            out.push(e);
        }
    }
    out.join("|")
}

/// Un type à afficher : noms de classes sans espace de noms.
pub fn short_type(ty: &str) -> String {
    let mut out = String::with_capacity(ty.len());
    let mut token = String::new();
    for c in ty.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() || c == '_' || c == '\\' || c == '$' || c == '-' {
            token.push(c);
        } else {
            out.push_str(short(&token));
            token.clear();
            out.push(c);
        }
    }
    out.pop();
    out
}

// ---------------------------------------------------------------- extraction

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

fn has_child(n: Node, kind: &str) -> bool {
    let mut c = n.walk();
    n.children(&mut c).any(|ch| node_kind(ch) == kind)
}

fn vis_of(n: Node, src: &[u8]) -> Vis {
    let mut c = n.walk();
    n.children(&mut c).find(|x| node_kind(x) == "visibility_modifier").map_or(Vis::Public, |v| match text(v, src) {
        "private" => Vis::Private,
        "protected" => Vis::Protected,
        _ => Vis::Public,
    })
}

fn names_in(n: Node, src: &[u8]) -> Vec<String> {
    let mut c = n.walk();
    n.named_children(&mut c).filter(|x| matches!(node_kind(x), "name" | "qualified_name")).map(|x| text(x, src).to_string()).collect()
}

/// Le commentaire `/** … */` collé au-dessus d'un nœud (attributs sautés).
fn doc_before<'a>(n: Node, src: &'a [u8]) -> Option<&'a str> {
    let mut prev = n.prev_sibling();
    while let Some(p) = prev {
        if node_kind(p) == "attribute_list" {
            prev = p.prev_sibling();
            continue;
        }
        break;
    }
    let c = prev.filter(|p| node_kind(p) == "comment")?;
    let t = text(c, src);
    t.starts_with("/**").then_some(t)
}

/// Les lignes `@tag valeur` d'un docblock (valeurs sur une ligne).
fn doc_tags(doc: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    for l in doc.lines() {
        let t = l.trim().trim_start_matches("/**").trim_start_matches('*').trim().trim_end_matches("*/").trim();
        if let Some(rest) = t.strip_prefix('@') {
            let (name, value) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            out.push((name, value.trim()));
        }
    }
    out
}

/// Un type phpdoc en tête de texte, et le reste.
fn split_doc_type(s: &str) -> (&str, &str) {
    let mut depth = 0i32;
    for (i, c) in s.char_indices() {
        match c {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            c if c.is_whitespace() && depth <= 0 => return (&s[..i], s[i..].trim_start()),
            _ => {}
        }
    }
    (s, "")
}

/// `@var Type $nom` ou `@var Type` d'un commentaire : (type, nom sans `$`).
pub fn doc_var(doc: &str) -> Option<(String, Option<String>)> {
    let (_, v) = doc_tags(doc).into_iter().find(|(t, _)| *t == "var" || *t == "psalm-var" || *t == "phpstan-var")?;
    let (ty, rest) = split_doc_type(v);
    if ty.starts_with('$') {
        // Forme inversée : `@var $x Type`.
        let (ty2, _) = split_doc_type(rest);
        return Some((ty2.to_string(), Some(ty.trim_start_matches('$').to_string())));
    }
    let name = rest.split_whitespace().next().filter(|n| n.starts_with('$')).map(|n| n.trim_start_matches('$').to_string());
    Some((ty.to_string(), name))
}

/// Les paramètres d'une `@method` : `int $a, string $b = 'x'`.
fn doc_params(s: &str, ns: &str, uses: &[Use]) -> Vec<Param> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (decl, default) = match part.split_once('=') {
            Some((d, v)) => (d.trim(), v.trim().to_string()),
            None => (part, String::new()),
        };
        let mut words: Vec<&str> = decl.split_whitespace().collect();
        let name = words.pop().unwrap_or("");
        let variadic = name.starts_with("...");
        let name = name.trim_start_matches("...").trim_start_matches('&').trim_start_matches('$').to_string();
        let ty = resolve_type(&words.join(" "), ns, uses);
        out.push(Param { name, ty, optional: !default.is_empty(), default, doc: String::new(), variadic });
    }
    out
}

struct Extractor<'a> {
    src: &'a [u8],
    ns: String,
    uses: Vec<Use>,
    out: FileTypes,
    /// Les nœuds du fichier déjà relevés (index) : les corps de méthodes s'y reparcourent sans
    /// redescendre l'arbre.
    flat: Option<&'a Flat<'a>>,
    /// Les signatures du fichier déjà faites par l'index, et le rang de chacune par octet de
    /// début de sa déclaration : reprises plutôt que refaites (le commentaire de doc relu).
    known: Option<(&'a [crate::signature::Signature], &'a std::collections::HashMap<usize, usize>)>,
}

/// Ce que fait le parcours d'un nœud du fichier, une fois le nœud lu.
enum Step<'a> {
    /// Ses enfants nommés, à parcourir.
    Descend,
    /// Rien sous lui.
    Skip,
    /// Ce seul enfant (le corps d'un espace de noms).
    Only(Node<'a>),
}

/// Ce que déclare un fichier PHP (arbre déjà analysé).
pub fn extract(root: Node, src: &[u8]) -> FileTypes {
    let mut x = Extractor { src, ns: String::new(), uses: Vec::new(), out: FileTypes::default(), flat: None, known: None };
    x.walk(root);
    x.out.namespace = x.ns.clone();
    x.out.uses = x.uses.clone();
    x.out
}

/// [`extract`] sur les nœuds déjà relevés du fichier (l'index les relève une fois pour toutes
/// ses passes) : même résultat, mêmes parcours dans le même ordre, lus dans le relevé.
pub fn extract_flat<'a>(flat: &'a Flat<'a>, src: &'a [u8]) -> FileTypes {
    extract_flat_with(flat, src, None)
}

/// [`extract_flat`], les signatures déjà faites pour le fichier ([`crate::signature::signatures_flat_at`])
/// reprises plutôt que refaites : même résultat.
pub fn extract_flat_with<'a>(flat: &'a Flat<'a>, src: &'a [u8], known: Option<(&'a [crate::signature::Signature], &'a std::collections::HashMap<usize, usize>)>) -> FileTypes {
    let mut x = Extractor { src, ns: String::new(), uses: Vec::new(), out: FileTypes::default(), flat: Some(flat), known };
    // Le parcours de `walk`, sur les rangs du relevé : une pile, les enfants dans l'ordre.
    let mut stack = vec![0];
    while let Some(i) = stack.pop() {
        match x.step(flat.node(i), flat.kind_at(i)) {
            Step::Descend => {
                let from = stack.len();
                stack.extend(flat.children(i));
                stack[from..].reverse();
            }
            Step::Skip => {}
            Step::Only(body) => stack.extend(flat.index(body)),
        }
    }
    x.out.namespace = x.ns.clone();
    x.out.uses = x.uses.clone();
    x.out
}

impl<'a> Extractor<'a> {
    fn t(&self, n: Node) -> &'a str {
        text(n, self.src)
    }

    /// La signature de la déclaration `n` : celle déjà faite par l'index s'il y en a une pour ce
    /// nœud, sinon refaite. `container` : avec la classe qui la contient (`from_node`), ou sans
    /// (`without_container`) ; elles ne diffèrent que par `container`, que les types ne lisent
    /// pas.
    fn signature(&self, n: Node, container: bool) -> Option<crate::signature::Signature> {
        if let Some((sigs, at)) = self.known
            && let Some(&i) = at.get(&n.start_byte())
        {
            return Some(sigs[i].clone());
        }
        if container { crate::signature::from_node(crate::Language::Php, n, self.src) } else { crate::signature::without_container(crate::Language::Php, n, self.src) }
    }

    fn walk(&mut self, root: Node<'a>) {
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            match self.step(n, node_kind(n)) {
                Step::Descend => {
                    let mut c = n.walk();
                    let kids: Vec<Node> = n.named_children(&mut c).collect();
                    stack.extend(kids.into_iter().rev());
                }
                Step::Skip => {}
                Step::Only(body) => stack.push(body),
            }
        }
    }

    /// Un nœud du parcours de [`Self::walk`] : ce qu'il déclare, et ce qui reste à parcourir sous lui.
    fn step(&mut self, n: Node<'a>, kind: &str) -> Step<'a> {
        {
            match kind {
                "namespace_definition" => {
                    self.ns = field(n, "name").map(|x| self.t(x).to_string()).unwrap_or_default();
                    self.uses.clear();
                    return field(n, "body").map_or(Step::Skip, Step::Only);
                }
                "namespace_use_declaration" => {
                    self.use_decl(n);
                    return Step::Skip;
                }
                "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" => {
                    if let Some(c) = self.class(n) {
                        self.out.classes.push(c);
                    }
                    return Step::Skip;
                }
                "function_definition" => {
                    if let Some(sig) = self.signature(n, true) {
                        let ret = if sig.ret.is_empty() { self.infer_return(n, None) } else { resolve_type(&sig.ret, &self.ns, &self.uses) };
                        let params = self.resolve_params(sig.params);
                        let fqn = if self.ns.is_empty() { sig.name.clone() } else { format!("{}\\{}", self.ns, sig.name) };
                        self.out.functions.push(Function { name: sig.name, fqn, ret, params, doc: first_sentence(&sig.doc), line: n.start_position().row });
                    }
                    return Step::Skip;
                }
                "anonymous_function" | "arrow_function" | "method_declaration" => return Step::Skip,
                "assignment_expression" => {
                    if let (Some(l), Some(r)) = (field(n, "left"), field(n, "right"))
                        && node_kind(l) == "variable_name"
                        && node_kind(r) == "object_creation_expression"
                        && let Some(cn) = class_name_child(r)
                    {
                        let name = self.t(l).trim_start_matches('$').to_string();
                        let class = resolve_name(self.t(cn), &self.ns, &self.uses);
                        if !is_primitive(&class) && !self.out.globals.iter().any(|g| g.0 == name) {
                            self.out.globals.push((name, class));
                        }
                    }
                }
                _ => {}
            }
        }
        Step::Descend
    }

    /// Le parcours sur pile de `top` et de ses descendants nommés (les enfants sortent du dernier
    /// au premier), `visit` rendant `false` pour ne pas descendre sous un nœud : dans le relevé
    /// des nœuds s'il y en a un, sinon dans l'arbre, dans le même ordre.
    fn walk_from(&self, top: Node<'a>, mut visit: impl FnMut(Node<'a>, &str) -> bool) {
        if let Some(flat) = self.flat
            && let Some(i) = flat.index(top)
        {
            flat.walk(i, |_, n, k| visit(n, k));
            return;
        }
        let mut stack = vec![top];
        while let Some(n) = stack.pop() {
            if visit(n, node_kind(n)) {
                let mut c = n.walk();
                stack.extend(n.named_children(&mut c));
            }
        }
    }

    fn use_decl(&mut self, n: Node) {
        let decl_kind = {
            let mut c = n.walk();
            let k = n.children(&mut c).find_map(|ch| match node_kind(ch) {
                "function" => Some(UseKind::Function),
                "const" => Some(UseKind::Const),
                _ => None,
            });
            k.unwrap_or(UseKind::Class)
        };
        let mut prefix = String::new();
        let mut clauses = Vec::new();
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            match node_kind(ch) {
                "namespace_name" | "qualified_name" | "name" => prefix = self.t(ch).trim_start_matches('\\').to_string(),
                "namespace_use_clause" => clauses.push(ch),
                "namespace_use_group" => {
                    let mut cc = ch.walk();
                    clauses.extend(ch.named_children(&mut cc).filter(|x| node_kind(x) == "namespace_use_clause"));
                }
                _ => {}
            }
        }
        for cl in clauses {
            let mut kind = decl_kind;
            let mut cc = cl.walk();
            for k in cl.children(&mut cc) {
                match node_kind(k) {
                    "function" => kind = UseKind::Function,
                    "const" => kind = UseKind::Const,
                    _ => {}
                }
            }
            let alias_node = field(cl, "alias");
            let mut cc = cl.walk();
            let Some(name) = cl.named_children(&mut cc).find(|x| matches!(node_kind(x), "qualified_name" | "name") && Some(*x) != alias_node) else { continue };
            let raw = self.t(name).trim_start_matches('\\');
            let fqn = if prefix.is_empty() { raw.to_string() } else { format!("{prefix}\\{raw}") };
            let alias = alias_node.map(|a| self.t(a).to_string()).unwrap_or_else(|| short(&fqn).to_string());
            self.uses.push(Use { alias, fqn, kind });
        }
    }

    fn resolve_params(&self, params: Vec<Param>) -> Vec<Param> {
        params
            .into_iter()
            .map(|mut p| {
                // `int &` (par référence) : le `&` reste à la fin.
                let by_ref = p.ty.ends_with('&');
                let base = p.ty.trim_end_matches('&').trim();
                p.ty = resolve_type(base, &self.ns, &self.uses);
                if by_ref {
                    p.ty = if p.ty.is_empty() { "&".into() } else { format!("{} &", p.ty) };
                }
                p
            })
            .collect()
    }

    fn class(&mut self, n: Node<'a>) -> Option<Class> {
        let kind = match node_kind(n) {
            "class_declaration" => ClassKind::Class,
            "interface_declaration" => ClassKind::Interface,
            "trait_declaration" => ClassKind::Trait,
            _ => ClassKind::Enum,
        };
        let name = self.t(field(n, "name")?).to_string();
        let fqn = if self.ns.is_empty() { name.clone() } else { format!("{}\\{}", self.ns, name) };
        let mut c = Class { name, fqn, kind, line: n.start_position().row, span: (n.start_byte(), n.end_byte()), ..Default::default() };
        c.is_abstract = has_child(n, "abstract_modifier");
        c.is_final = has_child(n, "final_modifier");
        let mut cur = n.walk();
        for ch in n.named_children(&mut cur) {
            match node_kind(ch) {
                "base_clause" if kind == ClassKind::Interface => c.interfaces.extend(names_in(ch, self.src).iter().map(|x| resolve_name(x, &self.ns, &self.uses))),
                "base_clause" => c.parent = names_in(ch, self.src).first().map(|x| resolve_name(x, &self.ns, &self.uses)),
                "class_interface_clause" => c.interfaces.extend(names_in(ch, self.src).iter().map(|x| resolve_name(x, &self.ns, &self.uses))),
                _ => {}
            }
        }
        if kind == ClassKind::Enum {
            // Un enum à valeurs (`enum X: string`) a `->value` ; tous ont `->name`.
            let backed = field(n, "body").is_some_and(|b| self.src[n.start_byte()..b.start_byte()].contains(&b':'));
            let mut m = Member::new("name", MemberKind::Property);
            m.ty = "string".into();
            m.magic = true;
            c.members.push(m);
            if backed {
                let mut v = Member::new("value", MemberKind::Property);
                v.ty = "int|string".into();
                v.magic = true;
                c.members.push(v);
                c.interfaces.push("BackedEnum".into());
            } else {
                c.interfaces.push("UnitEnum".into());
            }
        }
        if let Some(doc) = doc_before(n, self.src) {
            self.class_doc(&mut c, doc);
        }
        let Some(body) = field(n, "body") else { return Some(c) };
        let mut cur = body.walk();
        let members: Vec<Node> = body.named_children(&mut cur).collect();
        // Les paramètres (types résolus) de chaque méthode, dans l'ordre : relus par `assigned_props`.
        let mut params: Vec<Vec<Param>> = Vec::new();
        for m in &members {
            match node_kind(m) {
                "use_declaration" => c.traits.extend(names_in(*m, self.src).iter().map(|x| resolve_name(x, &self.ns, &self.uses))),
                "const_declaration" => {
                    let vis = vis_of(*m, self.src);
                    let mut cc = m.walk();
                    for el in m.named_children(&mut cc).filter(|e| node_kind(e) == "const_element") {
                        if let Some(nm) = el.named_child(0) {
                            let mut k = Member::new(self.t(nm), MemberKind::Constant);
                            k.vis = vis;
                            k.is_static = true;
                            k.ty = el.named_child(1).map(|v| literal_type(node_kind(v)).to_string()).unwrap_or_default();
                            k.doc = el.named_child(1).map(|v| self.t(v).chars().take(40).collect()).unwrap_or_default();
                            k.line = el.start_position().row;
                            c.members.push(k);
                        }
                    }
                }
                "enum_case" => {
                    if let Some(nm) = field(m, "name") {
                        let mut k = Member::new(self.t(nm), MemberKind::Case);
                        k.is_static = true;
                        k.ty = c.fqn.clone();
                        k.line = m.start_position().row;
                        c.members.push(k);
                    }
                }
                "property_declaration" => self.property(&mut c, *m),
                "method_declaration" => params.push(self.method(&mut c, *m)),
                _ => {}
            }
        }
        // Propriétés affectées sans être déclarées, et type des propriétés non typées.
        let mut params = params.into_iter();
        for m in &members {
            if node_kind(m) == "method_declaration" {
                self.assigned_props(&mut c, *m, params.next().unwrap_or_default());
            }
        }
        Some(c)
    }

    fn class_doc(&self, c: &mut Class, doc: &str) {
        for (tag, value) in doc_tags(doc) {
            match tag {
                "property" | "property-read" | "property-write" | "phpstan-property" | "psalm-property" => {
                    let (ty, rest) = split_doc_type(value);
                    let (ty, name) = if ty.starts_with('$') { ("", ty) } else { (ty, rest.split_whitespace().next().unwrap_or("")) };
                    let name = name.trim_start_matches('$');
                    if name.is_empty() {
                        continue;
                    }
                    let mut m = Member::new(name, MemberKind::Property);
                    m.ty = resolve_type(ty, &self.ns, &self.uses);
                    m.magic = true;
                    c.members.retain(|x| !(x.kind == MemberKind::Property && x.name == name));
                    c.members.push(m);
                }
                "method" | "phpstan-method" | "psalm-method" => {
                    let Some(open) = value.find('(') else { continue };
                    let close = value.rfind(')').unwrap_or(value.len());
                    let mut head: Vec<&str> = value[..open].split_whitespace().collect();
                    let Some(name) = head.pop() else { continue };
                    let is_static = head.first() == Some(&"static") && head.len() >= 2;
                    if is_static {
                        head.remove(0);
                    }
                    let mut m = Member::new(name, MemberKind::Method);
                    m.ty = resolve_type(&head.join(" "), &self.ns, &self.uses);
                    m.is_static = is_static;
                    m.params = doc_params(&value[open + 1..close.max(open + 1)], &self.ns, &self.uses);
                    m.magic = true;
                    m.doc = value[close.min(value.len())..].trim_start_matches(')').trim().to_string();
                    c.members.push(m);
                }
                "mixin" => {
                    let (ty, _) = split_doc_type(value);
                    if !ty.is_empty() {
                        c.mixins.push(resolve_name(ty, &self.ns, &self.uses));
                    }
                }
                _ => {}
            }
        }
    }

    fn property(&self, c: &mut Class, m: Node) {
        let vis = vis_of(m, self.src);
        let is_static = has_child(m, "static_modifier");
        let declared = field(m, "type").map(|t| resolve_type(self.t(t), &self.ns, &self.uses)).unwrap_or_default();
        let doc = doc_before(m, self.src);
        let doc_ty = doc.and_then(doc_var).map(|(t, _)| resolve_type(&t, &self.ns, &self.uses));
        let summary = doc.map(|d| first_sentence(&crate::signature::parse_docblock(d).summary)).unwrap_or_default();
        let mut cur = m.walk();
        for el in m.named_children(&mut cur).filter(|e| node_kind(e) == "property_element") {
            let Some(name) = field(el, "name").or_else(|| el.named_child(0)) else { continue };
            let mut p = Member::new(self.t(name).trim_start_matches('$'), MemberKind::Property);
            p.vis = vis;
            p.is_static = is_static;
            p.line = el.start_position().row;
            p.doc = summary.clone();
            // La phpdoc précise un type vague du code (`array` → `User[]`).
            p.ty = match (&doc_ty, declared.as_str()) {
                (Some(d), "" | "array" | "mixed" | "object" | "iterable" | "?array") if !d.is_empty() => d.clone(),
                _ if !declared.is_empty() => declared.clone(),
                _ => field(el, "default_value").map(|v| literal_type(node_kind(v)).to_string()).unwrap_or_default(),
            };
            c.members.push(p);
        }
    }

    /// La méthode `m`, ajoutée aux membres de `c` ; ses paramètres, types résolus (aucun sans
    /// signature).
    fn method(&self, c: &mut Class, m: Node<'a>) -> Vec<Param> {
        // La classe qui la contient, c'est `c` : la signature n'a pas à la chercher.
        let Some(sig) = self.signature(m, false) else { return Vec::new() };
        let mut x = Member::new(&sig.name, MemberKind::Method);
        x.vis = vis_of(m, self.src);
        x.is_static = has_child(m, "static_modifier");
        x.is_abstract = c.kind == ClassKind::Interface || has_child(m, "abstract_modifier");
        x.is_final = has_child(m, "final_modifier");
        x.deprecated = sig.doc.starts_with("⚠");
        x.doc = first_sentence(sig.doc.trim_start_matches(|ch: char| ch != '\n' && sig.doc.starts_with('⚠')).trim());
        x.line = m.start_position().row;
        x.ty = if sig.ret.is_empty() { self.infer_return(m, Some(&c.fqn)) } else { resolve_type(&sig.ret, &self.ns, &self.uses) };
        x.params = self.resolve_params(sig.params);
        // Paramètres promus : des propriétés.
        if x.name.eq_ignore_ascii_case("__construct")
            && let Some(ps) = field(m, "parameters")
        {
            let mut cur = ps.walk();
            for p in ps.named_children(&mut cur).filter(|p| node_kind(p) == "property_promotion_parameter") {
                let Some(name) = field(p, "name") else { continue };
                let mut prop = Member::new(self.t(name).trim_start_matches('$'), MemberKind::Property);
                prop.vis = field(p, "visibility").map_or(Vis::Public, |v| match self.t(v) {
                    "private" => Vis::Private,
                    "protected" => Vis::Protected,
                    _ => Vis::Public,
                });
                prop.ty = field(p, "type").map(|t| resolve_type(self.t(t), &self.ns, &self.uses)).unwrap_or_default();
                if prop.ty.is_empty() || prop.ty == "array" {
                    if let Some(doc_ty) = x.params.iter().find(|q| q.name == prop.name).map(|q| q.ty.clone()).filter(|t| !t.is_empty()) {
                        prop.ty = doc_ty;
                    }
                }
                prop.line = p.start_position().row;
                c.members.push(prop);
            }
        }
        let params = x.params.clone();
        c.members.push(x);
        params
    }

    /// Type de retour d'une fonction sans déclaration : tous ses `return` donnent `$this`
    /// (→ static) ou `new X` (→ X).
    fn infer_return(&self, f: Node<'a>, _class: Option<&str>) -> String {
        let Some(body) = field(f, "body") else { return String::new() };
        let mut found: Option<String> = None;
        // Un `return` qui ne dit rien du type : la réponse est vide, le reste n'est plus lu.
        let mut unknown = false;
        self.walk_from(body, |n, k| {
            if unknown {
                return false;
            }
            match k {
                "anonymous_function" | "arrow_function" | "function_definition" | "class_declaration" => false,
                "return_statement" => {
                    let ty = match n.named_child(0) {
                        Some(e) => match node_kind(e) {
                            "variable_name" if self.t(e) == "$this" => Some("static".to_string()),
                            "object_creation_expression" => class_name_child(e).map(|cn| resolve_name(self.t(cn), &self.ns, &self.uses)),
                            _ => None,
                        },
                        None => None,
                    };
                    match (ty, &found) {
                        (None, _) => unknown = true,
                        (Some(ty), Some(f)) if *f != ty => unknown = true,
                        (Some(ty), _) => found = Some(ty),
                    }
                    false
                }
                _ => true,
            }
        });
        if unknown { String::new() } else { found.unwrap_or_default() }
    }

    /// `$this->x = new X` ou `$this->x = $param` dans les méthodes : le type des propriétés
    /// non typées, et les propriétés affectées sans être déclarées. `params` : ceux de la méthode,
    /// types résolus (code ou phpdoc), tels que [`Self::method`] les a lus.
    fn assigned_props(&self, c: &mut Class, m: Node<'a>, params: Vec<Param>) {
        let Some(body) = field(m, "body") else { return };
        self.walk_from(body, |n, k| {
            if matches!(k, "anonymous_function" | "arrow_function" | "class_declaration") {
                return false;
            }
            if k == "assignment_expression"
                && let (Some(l), Some(r)) = (field(n, "left"), field(n, "right"))
                && node_kind(l) == "member_access_expression"
                && field(l, "object").is_some_and(|o| self.t(o) == "$this")
                && let Some(name) = field(l, "name").filter(|x| node_kind(x) == "name")
            {
                let name = self.t(name);
                let ty = match node_kind(r) {
                    "object_creation_expression" => class_name_child(r).map(|cn| resolve_name(self.t(cn), &self.ns, &self.uses)).unwrap_or_default(),
                    "variable_name" => params.iter().find(|p| p.name == self.t(r).trim_start_matches('$')).map(|p| p.ty.clone()).unwrap_or_default(),
                    k => literal_type(k).to_string(),
                };
                let ty = if ty == "static" || ty == "self" { c.fqn.clone() } else { ty };
                match c.members.iter_mut().find(|x| x.kind == MemberKind::Property && x.name == name) {
                    Some(p) => {
                        if (p.ty.is_empty() || p.ty == "null") && !ty.is_empty() && !is_primitive(&ty) {
                            p.ty = ty;
                        }
                    }
                    None => {
                        let mut p = Member::new(name, MemberKind::Property);
                        p.ty = ty;
                        p.magic = true;
                        p.line = n.start_position().row;
                        c.members.push(p);
                    }
                }
            }
            true
        });
    }
}

fn first_sentence(doc: &str) -> String {
    let first = doc.split("\n\n").next().unwrap_or("").trim();
    let s = match first.find(". ") {
        Some(i) => &first[..=i],
        None => first,
    };
    s.chars().take(120).collect()
}

/// Type d'un littéral.
fn literal_type(kind: &str) -> &'static str {
    match kind {
        "string" | "encapsed_string" | "heredoc" | "nowdoc" => "string",
        "integer" => "int",
        "float" => "float",
        "boolean" => "bool",
        "array_creation_expression" => "array",
        "null" => "null",
        _ => "",
    }
}

/// Le nom de classe d'un `new X(…)` (rien pour une classe anonyme).
fn class_name_child(n: Node) -> Option<Node> {
    let mut c = n.walk();
    n.named_children(&mut c).find(|x| matches!(node_kind(x), "name" | "qualified_name" | "relative_name"))
}

// ---------------------------------------------------------------- natifs

fn php_parser() -> Parser {
    let mut p = Parser::new();
    let _ = p.set_language(&tree_sitter_php::LANGUAGE_PHP.into());
    p
}

pub fn parse(src: &str) -> Option<Tree> {
    php_parser().parse(src, None)
}

/// Les classes natives (DateTime, PDO, Exception…), lues une fois.
pub fn builtins() -> &'static FileTypes {
    static B: OnceLock<FileTypes> = OnceLock::new();
    B.get_or_init(|| {
        let src = include_str!("phpstubs.php");
        parse(src).map(|t| extract(t.root_node(), src.as_bytes())).unwrap_or_default()
    })
}

// ---------------------------------------------------------------- base de classes

/// Les classes visibles : le fichier en cours (texte de l'éditeur), le projet, les natives.
pub struct Db<'a> {
    pub current: &'a FileTypes,
    pub project: &'a dyn Classes,
}

/// Un membre trouvé dans une classe ou ses ancêtres.
#[derive(Clone, Copy, Debug)]
pub struct Found<'a> {
    pub member: &'a Member,
    /// La classe qui le déclare.
    pub owner: &'a Class,
    /// La classe qui le porte : `owner`, ou celle qui utilise le trait.
    pub holder: &'a Class,
    /// 0 : la classe elle-même (traits compris), 1 : son parent, etc.
    pub depth: u32,
}

impl<'a> Db<'a> {
    pub fn new(current: &'a FileTypes, project: &'a dyn Classes) -> Self {
        Self { current, project }
    }

    /// La classe d'un nom complet ; à défaut, une classe du même nom court.
    pub fn class(&self, fqn: &str) -> Option<&'a Class> {
        let fqn = fqn.trim_start_matches('\\');
        let k = key(fqn);
        if k.is_empty() {
            return None;
        }
        let exact = |c: &&Class| c.fqn.eq_ignore_ascii_case(fqn);
        if let Some(c) = self.current.classes.iter().find(exact) {
            return Some(c);
        }
        let project = self.project.classes(&k);
        if let Some(c) = project.iter().find(|c| exact(c)) {
            return Some(c);
        }
        let native = builtins().classes.iter().filter(|c| key(&c.fqn) == k);
        let mut native = native.peekable();
        if let Some(c) = native.peek().copied().filter(exact) {
            return Some(c);
        }
        // Nom court seulement (espaces de noms mal connus, fichiers sans namespace).
        self.current.classes.iter().find(|c| key(&c.fqn) == k).or_else(|| project.first().copied()).or_else(|| native.next())
    }

    pub fn function(&self, name: &str) -> Option<&'a Function> {
        let k = key(name);
        self.current.functions.iter().find(|f| key(&f.fqn) == k).or_else(|| self.project.functions(&k).first().copied()).or_else(|| builtins().functions.iter().find(|f| key(&f.fqn) == k))
    }

    /// Tous les membres d'une classe : les siens et ceux des traits d'abord, puis ceux des
    /// ancêtres et des interfaces. Un membre redéfini n'apparaît qu'une fois (le plus proche).
    pub fn members(&self, fqn: &str) -> Vec<Found<'a>> {
        let mut out: Vec<Found<'a>> = Vec::new();
        let mut seen_names: HashSet<(MemberKind, String)> = HashSet::new();
        let mut visited: HashSet<String> = HashSet::new();
        let Some(start) = self.class(fqn) else { return out };
        // (classe, porteur, profondeur)
        let mut queue: std::collections::VecDeque<(&'a Class, &'a Class, u32)> = std::collections::VecDeque::new();
        queue.push_back((start, start, 0));
        while let Some((c, holder, depth)) = queue.pop_front() {
            if !visited.insert(c.fqn.to_ascii_lowercase()) || visited.len() > 40 {
                continue;
            }
            for m in &c.members {
                let k = if m.kind == MemberKind::Method { m.name.to_ascii_lowercase() } else { m.name.clone() };
                let kind = if m.kind == MemberKind::Case { MemberKind::Constant } else { m.kind };
                if seen_names.insert((kind, k)) {
                    out.push(Found { member: m, owner: c, holder, depth });
                }
            }
            // Traits : au même niveau que la classe qui les utilise.
            for t in &c.traits {
                if let Some(tc) = self.class(t) {
                    queue.push_front((tc, holder, depth));
                }
            }
            if let Some(p) = &c.parent
                && let Some(pc) = self.class(p)
            {
                queue.push_back((pc, pc, depth + 1));
            }
            for i in c.interfaces.iter().chain(c.mixins.iter()) {
                if let Some(ic) = self.class(i) {
                    queue.push_back((ic, ic, depth + 1));
                }
            }
        }
        out
    }

    /// `a` est-elle `b`, ou une descendante de `b` (classes, interfaces) ?
    pub fn is_a(&self, a: &str, b: &str) -> bool {
        let mut visited = HashSet::new();
        let mut stack = vec![a.to_string()];
        while let Some(x) = stack.pop() {
            if x.eq_ignore_ascii_case(b) || key(&x) == key(b) && !b.contains('\\') {
                return true;
            }
            if !visited.insert(x.to_ascii_lowercase()) || visited.len() > 40 {
                continue;
            }
            if let Some(c) = self.class(&x) {
                stack.extend(c.parent.iter().cloned());
                stack.extend(c.interfaces.iter().cloned());
                stack.extend(c.traits.iter().cloned());
            }
        }
        false
    }

    /// Le membre est-il accessible depuis la classe `ctx` (aucune : hors classe) ?
    pub fn visible(&self, f: &Found, ctx: Option<&str>) -> bool {
        match f.member.vis {
            Vis::Public => true,
            Vis::Private => ctx.is_some_and(|c| c.eq_ignore_ascii_case(&f.holder.fqn) || c.eq_ignore_ascii_case(&f.owner.fqn)),
            Vis::Protected => ctx.is_some_and(|c| self.is_a(c, &f.holder.fqn) || self.is_a(&f.holder.fqn, c)),
        }
    }
}

/// Remplace `static`, `self`, `$this`, `parent` d'un type de membre par les classes réelles.
fn bind_relative(ty: &str, receiver: &str, owner: &Class) -> String {
    if ty.is_empty() {
        return String::new();
    }
    let mut out = Vec::new();
    for p in union_parts(ty) {
        let l = p.to_ascii_lowercase();
        let b = match l.as_str() {
            "static" | "$this" => receiver.to_string(),
            "self" => owner.fqn.clone(),
            "parent" => owner.parent.clone().unwrap_or_default(),
            _ => p.to_string(),
        };
        if !b.is_empty() {
            out.push(b);
        }
    }
    out.join("|")
}

// ---------------------------------------------------------------- inférence

const FUNCTION_LIKE: &[&str] = &["function_definition", "method_declaration", "anonymous_function", "arrow_function"];

pub struct Infer<'a> {
    pub db: Db<'a>,
    /// Le fichier en cours (texte tel qu'analysé).
    src: &'a [u8],
    root: Node<'a>,
    /// Types de variables déjà calculés : (nom, octet, fonction) → type. Une chaîne
    /// d'affectations (`$x = $x->suivant()`) ne se recalcule pas à chaque maillon.
    memo: std::cell::RefCell<std::collections::HashMap<(String, usize, usize), String>>,
}

/// Ce qu'on sait d'une variable à un endroit.
enum Fact<'t> {
    Expr(Node<'t>),
    Type(String),
    Elem(Node<'t>),
    Global,
}

impl<'a> Infer<'a> {
    pub fn new(db: Db<'a>, src: &'a [u8], root: Node<'a>) -> Self {
        Self { db, src, root, memo: Default::default() }
    }

    fn t(&self, n: Node) -> &'a str {
        text(n, self.src)
    }

    fn resolve(&self, name: &str) -> String {
        resolve_name(name, &self.db.current.namespace, &self.db.current.uses)
    }

    /// La classe du fichier qui contient cet octet.
    pub fn class_at(&self, at: usize) -> Option<&'a Class> {
        self.db.current.classes.iter().filter(|c| c.span.0 <= at && at <= c.span.1).min_by_key(|c| c.span.1 - c.span.0)
    }

    /// La fonction (ou le fichier) qui contient cet octet.
    pub fn scope_at(&self, at: usize) -> Node<'a> {
        let mut n = self.root.descendant_for_byte_range(at, at);
        while let Some(x) = n {
            if FUNCTION_LIKE.contains(&node_kind(x)) && x.start_byte() < at {
                // Dans la liste des paramètres ou le corps, pas sur le mot-clé.
                return x;
            }
            n = x.parent();
        }
        self.root
    }

    /// Le type d'une expression. `s` : le texte du nœud (le fichier, ou un extrait analysé à
    /// part) ; `at` : l'octet du fichier où l'on se place, pour les variables.
    pub fn type_of(&self, n: Node, s: &[u8], at: usize, depth: u32) -> String {
        if depth > 14 {
            return String::new();
        }
        let txt = |x: Node| text(x, s);
        match node_kind(n) {
            "parenthesized_expression" | "expression_statement" => n.named_child(0).map(|c| self.type_of(c, s, at, depth + 1)).unwrap_or_default(),
            "variable_name" => {
                let name = txt(n);
                if name == "$this" {
                    self.class_at(at).map(|c| c.fqn.clone()).unwrap_or_default()
                } else {
                    self.var_type(name.trim_start_matches('$'), at, self.scope_at(at), depth + 1)
                }
            }
            "object_creation_expression" => match class_name_child(n) {
                Some(cn) => self.class_ref(txt(cn), at),
                None => String::new(),
            },
            "member_call_expression" | "nullsafe_member_call_expression" | "member_access_expression" | "nullsafe_member_access_expression" => {
                let (Some(obj), Some(name)) = (field(n, "object"), field(n, "name")) else { return String::new() };
                if node_kind(name) != "name" {
                    return String::new();
                }
                let recv = self.type_of(obj, s, at, depth + 1);
                let kind = if node_kind(n).ends_with("call_expression") { MemberKind::Method } else { MemberKind::Property };
                self.member_type(&recv, txt(name), kind)
            }
            "scoped_call_expression" | "scoped_property_access_expression" => {
                let (Some(scope), Some(name)) = (field(n, "scope"), field(n, "name")) else { return String::new() };
                let recv = self.scope_type(scope, s, at, depth);
                let kind = if node_kind(n) == "scoped_call_expression" { MemberKind::Method } else { MemberKind::Property };
                self.member_type(&recv, txt(name).trim_start_matches('$'), kind)
            }
            "class_constant_access_expression" => {
                // Cas d'enum : `Status::Active` est un Status.
                let (Some(scope), Some(name)) = (n.named_child(0), n.named_child(1)) else { return String::new() };
                let recv = self.scope_type(scope, s, at, depth);
                for c in class_types(&recv) {
                    if let Some(f) = self.db.members(&c).into_iter().find(|f| f.member.kind == MemberKind::Case && f.member.name == txt(name)) {
                        return f.owner.fqn.clone();
                    }
                }
                String::new()
            }
            "function_call_expression" => {
                let Some(f) = field(n, "function") else { return String::new() };
                if !matches!(node_kind(f), "name" | "qualified_name") {
                    return String::new();
                }
                self.db.function(txt(f)).map(|f| f.ret.clone()).unwrap_or_default()
            }
            "subscript_expression" => n.named_child(0).map(|c| element_type(&self.type_of(c, s, at, depth + 1))).unwrap_or_default(),
            "assignment_expression" => field(n, "right").map(|c| self.type_of(c, s, at, depth + 1)).unwrap_or_default(),
            "clone_expression" => n.named_child(0).map(|c| self.type_of(c, s, at, depth + 1)).unwrap_or_default(),
            "binary_expression" => {
                let op = field(n, "operator").map(txt).unwrap_or("");
                if op == "??" {
                    let l = field(n, "left").map(|c| self.type_of(c, s, at, depth + 1)).unwrap_or_default();
                    if !class_types(&l).is_empty() {
                        return l;
                    }
                    return field(n, "right").map(|c| self.type_of(c, s, at, depth + 1)).unwrap_or_default();
                }
                String::new()
            }
            "conditional_expression" => {
                for f in ["body", "alternative"] {
                    if let Some(c) = n.child_by_field_name(f) {
                        let t = self.type_of(c, s, at, depth + 1);
                        if !class_types(&t).is_empty() {
                            return t;
                        }
                    }
                }
                String::new()
            }
            "name" | "qualified_name" => self.class_ref(txt(n), at),
            _ => String::new(),
        }
    }

    /// Un nom de classe écrit (`self`, `static`, `parent` compris) → nom complet.
    fn class_ref(&self, name: &str, at: usize) -> String {
        match name.to_ascii_lowercase().as_str() {
            "self" | "static" => self.class_at(at).map(|c| c.fqn.clone()).unwrap_or_default(),
            "parent" => self.class_at(at).and_then(|c| c.parent.clone()).unwrap_or_default(),
            _ => self.resolve(name),
        }
    }

    /// Ce qui précède `::` : un nom de classe, `self`/`static`/`parent`, ou une expression.
    fn scope_type(&self, scope: Node, s: &[u8], at: usize, depth: u32) -> String {
        match node_kind(scope) {
            "name" | "qualified_name" | "relative_scope" => self.class_ref(text(scope, s), at),
            _ => self.type_of(scope, s, at, depth + 1),
        }
    }

    /// Le type d'un membre d'un type (union : la première classe qui l'a).
    pub fn member_type(&self, recv: &str, name: &str, kind: MemberKind) -> String {
        for c in class_types(recv) {
            let members = self.db.members(&c);
            let hit = members.iter().find(|f| f.member.kind == kind && if kind == MemberKind::Method { f.member.name.eq_ignore_ascii_case(name) } else { f.member.name == name });
            if let Some(f) = hit {
                return bind_relative(&f.member.ty, &c, f.owner);
            }
        }
        String::new()
    }

    /// Le type d'une variable avant l'octet `at`, dans la fonction `scope`.
    pub fn var_type(&self, name: &str, at: usize, scope: Node<'a>, depth: u32) -> String {
        if depth > 14 {
            return String::new();
        }
        let key = (name.to_string(), at, scope.id());
        if let Some(t) = self.memo.borrow().get(&key) {
            return t.clone();
        }
        // Une variable définie par elle-même ne boucle pas : vide pendant le calcul.
        self.memo.borrow_mut().insert(key.clone(), String::new());
        let t = self.var_type_uncached(name, at, scope, depth);
        self.memo.borrow_mut().insert(key, t.clone());
        t
    }

    fn var_type_uncached(&self, name: &str, at: usize, scope: Node<'a>, depth: u32) -> String {
        let mut facts: Vec<(usize, Fact<'a>)> = Vec::new();
        let body = if node_kind(scope) == "program" { Some(scope) } else { field(scope, "body") };
        if let Some(body) = body {
            self.collect_facts(body, name, at, &mut facts);
        }
        facts.sort_by_key(|f| f.0);
        for (_, fact) in facts.iter().rev() {
            let ty = match fact {
                Fact::Expr(e) => self.type_of(*e, self.src, e.start_byte(), depth + 1),
                Fact::Type(t) => t.clone(),
                Fact::Elem(e) => element_type(&self.type_of(*e, self.src, e.start_byte(), depth + 1)),
                Fact::Global => self.db.project.global(name).unwrap_or_default(),
            };
            if !class_types(&ty).is_empty() || ty.ends_with("[]") || ty.contains('<') {
                return ty;
            }
        }
        if node_kind(scope) == "program" {
            return String::new();
        }
        // Paramètres (types du code, ou de la phpdoc).
        if let Some(ps) = field(scope, "parameters") {
            let mut c = ps.walk();
            for p in ps.named_children(&mut c) {
                let Some(pn) = field(p, "name") else { continue };
                if self.t(pn).trim_start_matches('$') != name {
                    continue;
                }
                if let Some(t) = field(p, "type") {
                    let ty = resolve_type(self.t(t), &self.db.current.namespace, &self.db.current.uses);
                    if !matches!(ty.as_str(), "array" | "?array" | "iterable" | "mixed" | "object") {
                        return ty;
                    }
                }
                if matches!(node_kind(scope), "function_definition" | "method_declaration")
                    && let Some(sig) = crate::signature::from_node(crate::Language::Php, scope, self.src)
                    && let Some(sp) = sig.params.iter().find(|x| x.name == name)
                {
                    return resolve_type(sp.ty.trim_end_matches('&').trim(), &self.db.current.namespace, &self.db.current.uses);
                }
                return String::new();
            }
        }
        // Fermetures : `use ($x)` et fonctions fléchées voient la fonction englobante.
        let captured = match node_kind(scope) {
            "arrow_function" => true,
            "anonymous_function" => {
                let mut c = scope.walk();
                scope.named_children(&mut c).filter(|x| node_kind(x) == "anonymous_function_use_clause").any(|u| {
                    let mut cc = u.walk();
                    u.named_children(&mut cc).any(|v| self.t(v).trim_start_matches('&').trim_start_matches('$') == name)
                })
            }
            _ => false,
        };
        if captured
            && let Some(parent) = scope.parent()
        {
            let outer = self.scope_at(parent.start_byte().max(1) - 1);
            let outer = if outer.id() == scope.id() { self.root } else { outer };
            return self.var_type(name, scope.start_byte(), outer, depth + 1);
        }
        String::new()
    }

    fn is_var(&self, n: Node, name: &str) -> bool {
        node_kind(n) == "variable_name" && self.t(n).trim_start_matches('$') == name
    }

    /// `$x instanceof X` dans une condition (pas sous une négation) : X.
    fn instanceof_in(&self, cond: Node, name: &str, negated: bool) -> Option<String> {
        let mut stack = vec![(cond, false)];
        while let Some((n, neg)) = stack.pop() {
            match node_kind(n) {
                "binary_expression" => {
                    let op = field(n, "operator").map(|o| self.t(o)).unwrap_or("");
                    if op == "instanceof" {
                        if neg == negated
                            && let (Some(l), Some(r)) = (field(n, "left"), field(n, "right"))
                            && self.is_var(l, name)
                            && matches!(node_kind(r), "name" | "qualified_name")
                        {
                            return Some(self.resolve(self.t(r)));
                        }
                    } else if (op == "&&" || op == "and") && !neg || (op == "||" || op == "or") && neg {
                        let mut c = n.walk();
                        stack.extend(n.named_children(&mut c).map(|x| (x, neg)));
                    }
                }
                "unary_op_expression" if self.t(n).trim_start().starts_with('!') => {
                    if let Some(x) = n.named_child(0) {
                        stack.push((x, !neg));
                    }
                }
                "parenthesized_expression" => {
                    if let Some(x) = n.named_child(0) {
                        stack.push((x, neg));
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Le bloc se termine-t-il par une sortie (`return`, `throw`, `continue`, `break`, `exit`) ?
    fn exits(&self, body: Node) -> bool {
        let last = if node_kind(body) == "compound_statement" { body.named_child((body.named_child_count() as u32).saturating_sub(1)) } else { Some(body) };
        last.is_some_and(|l| {
            matches!(node_kind(l), "return_statement" | "throw_expression" | "continue_statement" | "break_statement" | "exit_statement")
                || (node_kind(l) == "expression_statement"
                    && l.named_child(0).is_some_and(|e| matches!(node_kind(e), "throw_expression" | "exit_statement") || self.t(e).starts_with("exit") || self.t(e).starts_with("die")))
        })
    }

    fn collect_facts(&self, body: Node<'a>, name: &str, at: usize, out: &mut Vec<(usize, Fact<'a>)>) {
        let mut stack = vec![body];
        while let Some(n) = stack.pop() {
            if n.start_byte() >= at {
                continue;
            }
            match node_kind(n) {
                k if FUNCTION_LIKE.contains(&k) && n.id() != body.id() => continue,
                "class_declaration" => continue,
                "assignment_expression" | "augmented_assignment_expression" => {
                    if n.end_byte() <= at
                        && let (Some(l), Some(r)) = (field(n, "left"), field(n, "right"))
                        && self.is_var(l, name)
                    {
                        out.push((n.end_byte(), Fact::Expr(r)));
                    }
                }
                "comment" => {
                    let t = self.t(n);
                    if t.starts_with("/**")
                        && t.contains("@var")
                        && let Some((ty, var)) = doc_var(t)
                    {
                        let ty = resolve_type(&ty, &self.db.current.namespace, &self.db.current.uses);
                        match var {
                            Some(v) if v == name => out.push((n.end_byte(), Fact::Type(ty))),
                            None => {
                                // `/** @var X */` au-dessus de `$x = …;`
                                if let Some(next) = n.next_named_sibling()
                                    && node_kind(next) == "expression_statement"
                                    && let Some(a) = next.named_child(0).filter(|a| node_kind(a) == "assignment_expression")
                                    && field(a, "left").is_some_and(|l| self.is_var(l, name))
                                    && a.end_byte() <= at
                                {
                                    out.push((a.end_byte() + 1, Fact::Type(ty)));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "foreach_statement" => {
                    let mut c = n.walk();
                    let kids: Vec<Node> = n.named_children(&mut c).filter(|x| node_kind(x) != "comment").collect();
                    if let (Some(coll), Some(target)) = (kids.first(), kids.get(1)) {
                        let value = if node_kind(target) == "pair" { target.named_child((target.named_child_count() as u32).saturating_sub(1)) } else { Some(*target) };
                        let value = value.map(|v| if node_kind(v) == "by_ref" { v.named_child(0).unwrap_or(v) } else { v });
                        if let Some(v) = value
                            && self.is_var(v, name)
                            && v.end_byte() <= at
                        {
                            out.push((v.end_byte(), Fact::Elem(*coll)));
                        }
                    }
                }
                "catch_clause" => {
                    if n.end_byte() >= at
                        && let (Some(t), Some(v)) = (field(n, "type"), field(n, "name"))
                        && self.is_var(v, name)
                    {
                        let first = if node_kind(t) == "type_list" { t.named_child(0).unwrap_or(t) } else { t };
                        out.push((v.end_byte(), Fact::Type(self.resolve(self.t(first)))));
                    }
                }
                "if_statement" | "while_statement" => {
                    if let (Some(cond), Some(b)) = (field(n, "condition"), field(n, "body")) {
                        if b.start_byte() <= at
                            && at <= b.end_byte()
                            && let Some(ty) = self.instanceof_in(cond, name, false)
                        {
                            out.push((b.start_byte(), Fact::Type(ty)));
                        } else if n.end_byte() <= at
                            && node_kind(n) == "if_statement"
                            && self.exits(b)
                            && let Some(ty) = self.instanceof_in(cond, name, true)
                        {
                            out.push((n.end_byte(), Fact::Type(ty)));
                        }
                    }
                }
                "function_call_expression" => {
                    if n.end_byte() <= at
                        && field(n, "function").is_some_and(|f| self.t(f).eq_ignore_ascii_case("assert"))
                        && let Some(args) = field(n, "arguments")
                        && let Some(ty) = self.instanceof_in(args.named_child(0).and_then(|a| a.named_child(0)).unwrap_or(args), name, false)
                    {
                        out.push((n.end_byte(), Fact::Type(ty)));
                    }
                }
                "global_declaration" => {
                    let mut c = n.walk();
                    if n.named_children(&mut c).any(|v| self.is_var(v, name)) {
                        out.push((n.end_byte(), Fact::Global));
                    }
                }
                _ => {}
            }
            let mut c = n.walk();
            stack.extend(n.named_children(&mut c));
        }
    }
}

// ---------------------------------------------------------------- complétion

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// `$x->`, `$x?->`
    Instance,
    /// `X::`
    Static,
    /// `parent::` : méthodes d'instance comprises.
    Parent,
    /// `self::`, `static::` (dans la classe).
    SelfStatic,
}

/// Une proposition de membre.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Ce qui s'insère (une propriété statique avec `$`).
    pub name: String,
    pub kind: MemberKind,
    /// `(int $a, $b = 2)` pour une méthode.
    pub params: String,
    pub has_params: bool,
    /// Type de retour ou de la propriété, à afficher (noms courts).
    pub ty: String,
    /// Classe qui déclare le membre (nom court).
    pub owner: String,
    pub depth: u32,
    pub is_static: bool,
    pub deprecated: bool,
    pub magic: bool,
    pub doc: String,
    /// Légal mais rare à cet endroit (méthode d'instance après `self::`, statique après `->`) :
    /// proposé après les autres, atténué.
    pub secondary: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completion {
    /// Le type inféré du receveur (complet), pour l'affichage.
    pub receiver: String,
    pub items: Vec<Item>,
    /// Octet où commence le préfixe déjà tapé.
    pub start: usize,
}

fn ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Le texte du receveur qui se termine juste avant `end` (`$a->b()->c`, `X::make()`,
/// `(new X)`), en remontant parenthèses, crochets et chaînes : (début, texte).
pub fn receiver_before(src: &str, end: usize) -> Option<(usize, String)> {
    let b = src.as_bytes();
    let mut i = end;
    let skip_ws = |mut i: usize| {
        while i > 0 && b[i - 1].is_ascii_whitespace() {
            i -= 1;
        }
        i
    };
    i = skip_ws(i);
    let stop = i;
    loop {
        if i == 0 {
            break;
        }
        let c = b[i - 1];
        if c == b')' || c == b']' {
            // Groupe équilibré, chaînes sautées.
            let (open, close) = if c == b')' { (b'(', b')') } else { (b'[', b']') };
            let mut depth = 0i32;
            let mut j = i;
            let mut ok = false;
            while j > 0 {
                let d = b[j - 1];
                if d == b'\'' || d == b'"' {
                    // Chaîne : jusqu'au guillemet ouvrant non échappé.
                    let q = d;
                    j -= 1;
                    while j > 0 && !(b[j - 1] == q && (j < 2 || b[j - 2] != b'\\')) {
                        j -= 1;
                    }
                    j = j.saturating_sub(1);
                    continue;
                }
                if d == close {
                    depth += 1;
                } else if d == open {
                    depth -= 1;
                    if depth == 0 {
                        j -= 1;
                        ok = true;
                        break;
                    }
                }
                j -= 1;
            }
            if !ok || stop - j > 4000 {
                return None;
            }
            i = j;
            // Un nom juste avant : appel ou indexation ; sinon, expression entre parenthèses.
            if i > 0 && (ident_byte(b[i - 1]) || b[i - 1] == b']' || b[i - 1] == b')') {
                continue;
            }
            // `$a->b (` n'existe pas ; `(new X)` oui.
            break;
        }
        if ident_byte(c) || c == b'\\' || c == b'$' {
            while i > 0 && (ident_byte(b[i - 1]) || b[i - 1] == b'\\' || b[i - 1] == b'$') {
                i -= 1;
            }
            // `new X` : le mot-clé fait partie de l'expression.
            let k = skip_ws(i);
            if k >= 3 && &b[k - 3..k] == b"new" && (k == 3 || !ident_byte(b[k - 4])) && k < i {
                i = k - 3;
                break;
            }
            // Opérateur d'accès avant : la chaîne continue.
            let k2 = skip_ws(i);
            if k2 >= 2 && (&b[k2 - 2..k2] == b"->" || &b[k2 - 2..k2] == b"::") {
                i = k2 - 2;
                if i > 0 && b[i - 1] == b'?' {
                    i -= 1;
                }
                i = skip_ws(i);
                continue;
            }
            break;
        }
        break;
    }
    let text = src.get(i..stop)?.trim();
    (!text.is_empty()).then(|| (i, text.to_string()))
}

/// Les membres proposés après `->`, `?->` ou `::` à l'octet `pos` (curseur, préfixe tapé
/// compris). `None` : pas d'accès à un membre ici, ou type inconnu.
pub fn complete(src: &str, pos: usize, project: &dyn Classes) -> Option<Completion> {
    complete_with(src, pos, project, None)
}

/// Comme `complete`, avec l'arbre déjà analysé de `src` (celui de l'éditeur) : l'insertion
/// du nom factice se réanalyse alors en incrémental, en une fraction de milliseconde.
pub fn complete_with(src: &str, pos: usize, project: &dyn Classes, base: Option<&Tree>) -> Option<Completion> {
    let b = src.as_bytes();
    if pos > b.len() || !src.is_char_boundary(pos) {
        return None;
    }
    let mut start = pos;
    while start > 0 && (ident_byte(b[start - 1]) || b[start - 1] == b'$') {
        start -= 1;
    }
    let (op_len, access_static) = if start >= 3 && &b[start - 3..start] == b"?->" {
        (3, false)
    } else if start >= 2 && &b[start - 2..start] == b"->" {
        (2, false)
    } else if start >= 2 && &b[start - 2..start] == b"::" {
        (2, true)
    } else {
        return None;
    };
    let (recv_start, recv) = receiver_before(src, start - op_len)?;
    // Le fichier avec un nom à la place du curseur : l'arbre reste correct autour.
    let rest_blank = src[pos..].split('\n').next().is_some_and(|l| l.trim().is_empty());
    let dummy = if rest_blank { "tenetDummy;" } else { "tenetDummy" };
    let patched = format!("{}{dummy}{}", &src[..pos], &src[pos..]);
    let tree = match base {
        Some(old) => {
            let mut t = old.clone();
            let row = src[..pos].matches('\n').count();
            let col = pos - src[..pos].rfind('\n').map_or(0, |i| i + 1);
            let p0 = tree_sitter::Point::new(row, col);
            t.edit(&tree_sitter::InputEdit {
                start_byte: pos,
                old_end_byte: pos,
                new_end_byte: pos + dummy.len(),
                start_position: p0,
                old_end_position: p0,
                new_end_position: tree_sitter::Point::new(row, col + dummy.len()),
            });
            php_parser().parse(&patched, Some(&t))?
        }
        None => parse(&patched)?,
    };
    let current = extract(tree.root_node(), patched.as_bytes());
    let db = Db::new(&current, project);
    let infer = Infer::new(db, patched.as_bytes(), tree.root_node());
    let ctx = infer.class_at(recv_start).map(|c| c.fqn.clone());
    // Dans une méthode d'instance (`$this` existe) ? Une fonction libre, une méthode statique ou
    // le niveau du fichier : non.
    let instance_ctx = ctx.is_some() && in_instance_method(tree.root_node(), recv_start);
    let lower = recv.to_ascii_lowercase();
    let (ty, access) = if access_static {
        match lower.as_str() {
            "parent" => (ctx.as_deref().and_then(|c| infer.db.class(c)).and_then(|c| c.parent.clone()).unwrap_or_default(), Access::Parent),
            "self" | "static" => (ctx.clone().unwrap_or_default(), Access::SelfStatic),
            _ if recv.starts_with('$') || recv.contains("->") || recv.contains('(') => (expr_type(&infer, &recv, recv_start)?, Access::Static),
            _ => {
                let ty = infer.class_ref(&recv, recv_start);
                // La classe courante écrite en toutes lettres vaut `self::` ; une ancêtre, depuis
                // une méthode d'instance, vaut `parent::`.
                let access = match ctx.as_deref() {
                    Some(c) if !ty.is_empty() && (c.eq_ignore_ascii_case(&ty) || key(c) == key(&ty)) => Access::SelfStatic,
                    Some(c) if instance_ctx && !ty.is_empty() && infer.db.is_a(c, &ty) => Access::Parent,
                    _ => Access::Static,
                };
                (ty, access)
            }
        }
    } else {
        (expr_type(&infer, &recv, recv_start)?, Access::Instance)
    };
    let classes = class_types(&ty);
    if classes.is_empty() {
        return None;
    }
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut known = false;
    for c in &classes {
        let members = infer.db.members(c);
        known |= infer.db.class(c).is_some();
        for f in members {
            let m = f.member;
            let class_level = m.is_static || matches!(m.kind, MemberKind::Constant | MemberKind::Case);
            // Comme PhpStorm : `->` les membres d'instance (les méthodes statiques, légales,
            // après) ; `X::` les membres statiques ; `self::` dans une méthode d'instance, les
            // statiques puis les méthodes d'instance ; `parent::` toutes les méthodes. Jamais
            // de propriété d'instance après `::`, ni de constante ou propriété statique après `->`.
            let (fits, secondary) = match access {
                Access::Instance => match m.kind {
                    MemberKind::Method => (true, m.is_static),
                    MemberKind::Property => (!m.is_static, false),
                    _ => (false, false),
                },
                Access::Static => (class_level, false),
                Access::SelfStatic => (class_level || m.kind == MemberKind::Method && instance_ctx, !class_level),
                Access::Parent => (class_level || m.kind == MemberKind::Method, false),
            };
            // Méthodes magiques : seulement `parent::__construct()` et compagnie.
            let magic_name = m.kind == MemberKind::Method && m.name.starts_with("__");
            if !fits || (magic_name && access != Access::Parent) || !infer.db.visible(&f, ctx.as_deref()) {
                continue;
            }
            let name = if m.kind == MemberKind::Property && m.is_static { format!("${}", m.name) } else { m.name.clone() };
            if !seen.insert((m.kind == MemberKind::Method, name.to_ascii_lowercase())) {
                continue;
            }
            let ty = bind_relative(&m.ty, c, f.owner);
            items.push(Item {
                name,
                kind: m.kind,
                params: if m.kind == MemberKind::Method { m.params_text() } else { String::new() },
                has_params: !m.params.is_empty(),
                ty: short_type(&ty),
                owner: f.owner.name.clone(),
                depth: f.depth,
                is_static: m.is_static,
                deprecated: m.deprecated,
                magic: m.magic,
                doc: m.doc.clone(),
                secondary,
            });
        }
    }
    if access == Access::Static || access == Access::SelfStatic {
        items.push(Item { name: "class".into(), kind: MemberKind::Constant, params: String::new(), has_params: false, ty: "string".into(), owner: short(&classes[0]).to_string(), depth: 9, is_static: true, deprecated: false, magic: true, doc: String::new(), secondary: false });
    }
    if !known {
        return None;
    }
    items.sort_by(|a, b| a.secondary.cmp(&b.secondary).then(a.depth.cmp(&b.depth)).then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())));
    Some(Completion { receiver: ty, items, start })
}

/// L'octet `at` est-il dans une méthode d'instance (pas `static`), ou une fonction anonyme
/// non statique qu'elle contient ?
fn in_instance_method(root: Node, at: usize) -> bool {
    let mut n = root.descendant_for_byte_range(at, at);
    while let Some(x) = n {
        match node_kind(x) {
            "method_declaration" => return !has_child(x, "static_modifier"),
            "anonymous_function" | "arrow_function" if has_child(x, "static_modifier") => return false,
            "function_definition" | "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" => return false,
            _ => {}
        }
        n = x.parent();
    }
    false
}

/// Les paramètres de l'appel dont la parenthèse ouvrante est à l'octet `open` (arguments
/// nommés de PHP 8) : fonction, méthode (`$x->f(`, `X::f(`, `parent::f(`) ou `new X(`.
/// `current` : les types du fichier déjà extraits (ceux de l'index suffisent : les signatures
/// changent rarement pendant la saisie d'un appel) ; sinon, extraits ici.
pub fn call_params(src: &str, open: usize, project: &dyn Classes, base: Option<&Tree>, current: Option<&FileTypes>) -> Option<Vec<Param>> {
    let b = src.as_bytes();
    if open >= b.len() || b[open] != b'(' {
        return None;
    }
    let mut end = open;
    while end > 0 && b[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && (ident_byte(b[start - 1]) || b[start - 1] == b'\\') {
        start -= 1;
    }
    let name = src.get(start..end)?.to_string();
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let owned;
    let tree = match base {
        Some(t) => t,
        None => {
            owned = parse(src)?;
            &owned
        }
    };
    let extracted;
    let current = match current {
        Some(c) => c,
        None => {
            extracted = extract(tree.root_node(), b);
            &extracted
        }
    };
    let infer = Infer::new(Db::new(current, project), b, tree.root_node());
    let method_of = |class: &str, method: &str| -> Option<Vec<Param>> {
        class_types(class).iter().find_map(|c| infer.db.members(c).into_iter().find(|f| f.member.kind == MemberKind::Method && f.member.name.eq_ignore_ascii_case(method)).map(|f| f.member.params.clone()))
    };
    let mut k = start;
    while k > 0 && b[k - 1].is_ascii_whitespace() {
        k -= 1;
    }
    // `new X(`
    if k >= 3 && &b[k - 3..k] == b"new" && (k == 3 || !ident_byte(b[k - 4])) {
        let class = infer.class_ref(&name, start);
        return method_of(&class, "__construct");
    }
    let op = if k >= 3 && &b[k - 3..k] == b"?->" { 3 } else if k >= 2 && (&b[k - 2..k] == b"->" || &b[k - 2..k] == b"::") { 2 } else { 0 };
    if op == 0 {
        return infer.db.function(&infer.resolve(&name)).or_else(|| infer.db.function(&name)).map(|f| f.params.clone());
    }
    let (recv_start, recv) = receiver_before(src, k - op)?;
    let ty = if &b[k - 2..k] == b"::" && !recv.starts_with('$') && !recv.contains('(') && !recv.contains("->") {
        infer.class_ref(&recv, recv_start)
    } else {
        expr_type(&infer, &recv, recv_start)?
    };
    method_of(&ty, &name)
}

/// Le type d'une expression écrite (le receveur), analysée à part, au point `at` du fichier.
fn expr_type(infer: &Infer, expr: &str, at: usize) -> Option<String> {
    let mini = format!("<?php {expr};");
    let tree = parse(&mini)?;
    let stmt = tree.root_node().named_child(1)?;
    let e = if node_kind(stmt) == "expression_statement" { stmt.named_child(0)? } else { stmt };
    if e.has_error() && node_kind(e) == "ERROR" {
        return None;
    }
    let ty = infer.type_of(e, mini.as_bytes(), at, 0);
    (!ty.is_empty()).then_some(ty)
}

/// Le type de l'expression qui se termine à l'octet `end` (avant `->`), pour les autres modules
/// (complétion des clés, génération) : (type, classe du contexte).
pub fn type_before(src: &str, end: usize, project: &dyn Classes) -> Option<String> {
    let (start, recv) = receiver_before(src, end)?;
    let tree = parse(src)?;
    let current = extract(tree.root_node(), src.as_bytes());
    let infer = Infer::new(Db::new(&current, project), src.as_bytes(), tree.root_node());
    expr_type(&infer, &recv, start)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Complète au `|` du texte.
    fn at(src: &str) -> Option<Completion> {
        let pos = src.rfind('|').unwrap();
        let text = format!("{}{}", &src[..pos], &src[pos + 1..]);
        complete(&text, pos, &NoClasses)
    }

    fn names(src: &str) -> Vec<String> {
        at(src).map(|c| c.items.into_iter().map(|i| i.name).collect()).unwrap_or_default()
    }

    const USERS: &str = r#"<?php
class base {
    protected $db;
    private $secret;
    public function save(): bool { return true; }
    protected function log(string $msg) {}
    private function hidden() {}
    public static function create(): static { return new static(); }
}
/**
 * @property string $nom
 * @method clients withTag(string $tag)
 */
class clients extends base {
    public int $id = 0;
    public array $rows = [];
    /** @var invoice[] */
    public array $invoices = [];
    public static int $count = 0;
    const TABLE = 'clients';
    public function __construct() { $this->tpl = new tpl('x.htm'); }
    public function name(): string { return ''; }
    /** @return invoice */
    public function last() { return $this->invoices[0]; }
    public function self_ref() { return $this; }
}
class invoice { public float $total = 0; public function pdf(int $copies = 1): string { return ''; } }
class tpl { public function assign(string $k, $v) {} public function render(): string { return ''; } }
"#;

    #[test]
    fn new_and_inheritance() {
        let n = names(&format!("{USERS}\nfunction f() {{ $c = new clients(); $c->| }}"));
        assert!(n.contains(&"name".to_string()), "{n:?}");
        assert!(n.contains(&"save".to_string()));
        assert!(n.contains(&"nom".to_string()), "phpdoc @property");
        assert!(n.contains(&"withTag".to_string()), "phpdoc @method");
        assert!(n.contains(&"tpl".to_string()), "propriété affectée dans le constructeur");
        // Visibilité : hors de la classe, ni protégé ni privé ; après ->, ni propriété statique
        // ni constante, et les méthodes statiques en dernier, atténuées.
        assert!(!n.contains(&"log".to_string()) && !n.contains(&"hidden".to_string()) && !n.contains(&"secret".to_string()));
        assert!(!n.contains(&"count".to_string()) && !n.contains(&"$count".to_string()) && !n.contains(&"TABLE".to_string()));
        let c = at(&format!("{USERS}\nfunction f() {{ $c = new clients(); $c->| }}")).unwrap();
        let create = c.items.iter().position(|i| i.name == "create").expect("create");
        assert!(c.items[create].secondary && c.items[create..].iter().all(|i| i.secondary), "{:?}", c.items);
        // La classe elle-même d'abord, puis le parent.
        assert_eq!(at(&format!("{USERS}\nfunction f() {{ $c = new clients(); $c->| }}")).unwrap().items[0].owner, "clients");
    }

    #[test]
    fn this_sees_protected_and_parent_static() {
        let n = names(&format!("{USERS}\nclass sub extends clients {{ function g() {{ $this->| }} }}"));
        assert!(n.contains(&"log".to_string()) && n.contains(&"db".to_string()));
        assert!(!n.contains(&"hidden".to_string()), "privé du parent");
        let n = names(&format!("{USERS}\nclass sub extends clients {{ function __construct() {{ parent::| }} }}"));
        assert!(n.contains(&"__construct".to_string()) && n.contains(&"name".to_string()) && n.contains(&"TABLE".to_string()));
        let n = names(&format!("{USERS}\nfunction f() {{ clients::| }}"));
        assert!(n.contains(&"create".to_string()) && n.contains(&"$count".to_string()) && n.contains(&"TABLE".to_string()) && n.contains(&"class".to_string()));
        assert!(!n.contains(&"name".to_string()));
    }

    /// `::` et `->` comme PhpStorm : statiques seulement, statiques puis méthodes d'instance
    /// atténuées, toutes les méthodes du parent, jamais de propriété d'instance après `::`.
    #[test]
    fn static_and_instance_access() {
        let shop = |body: &str| format!("{USERS}\nclass shop extends clients {{\n    public $cart;\n    const VAT = 20;\n    public static function make() {{}}\n    {body}\n}}");
        let split = |src: &str| {
            let c = at(src).unwrap();
            let (sec, main): (Vec<Item>, Vec<Item>) = c.items.into_iter().partition(|i| i.secondary);
            (main.into_iter().map(|i| i.name).collect::<Vec<_>>(), sec.into_iter().map(|i| i.name).collect::<Vec<_>>())
        };
        let has = |v: &[String], n: &str| v.iter().any(|x| x == n);
        // self:: dans une méthode d'instance : statiques d'abord, puis les méthodes d'instance.
        let (main, sec) = split(&shop("public function run() { self::| }"));
        for n in ["VAT", "TABLE", "$count", "make", "create", "class"] {
            assert!(has(&main, n), "{n} : {main:?}");
        }
        assert!(has(&sec, "run") && has(&sec, "name") && has(&sec, "save"), "{sec:?}");
        assert!(!has(&main, "name") && !has(&main, "cart") && !has(&sec, "cart") && !has(&sec, "id"), "{main:?} {sec:?}");
        // static:: et la classe courante écrite en toutes lettres : pareil.
        assert_eq!(split(&shop("public function run() { static::| }")).1, sec);
        assert_eq!(split(&shop("public function run() { shop::| }")).1, sec);
        // self:: dans une méthode statique : statiques seulement.
        let (main, sec) = split(&shop("public static function build() { self::| }"));
        assert!(sec.is_empty() && has(&main, "make") && has(&main, "VAT") && !has(&main, "name") && !has(&main, "run"), "{main:?} {sec:?}");
        // parent:: : toutes les méthodes (constructeur compris), constantes, propriétés statiques.
        let (main, sec) = split(&shop("public function __construct() { parent::| }"));
        assert!(sec.is_empty());
        for n in ["__construct", "name", "save", "create", "TABLE", "$count"] {
            assert!(has(&main, n), "{n} : {main:?}");
        }
        assert!(!has(&main, "id") && !has(&main, "rows"), "{main:?}");
        // Une ancêtre écrite en toutes lettres, depuis une méthode d'instance : comme parent::.
        let (main, _) = split(&shop("public function run() { clients::| }"));
        assert!(has(&main, "name") && has(&main, "TABLE") && !has(&main, "id"), "{main:?}");
        // … depuis une méthode statique ou une fonction libre : statiques seulement.
        let (main, _) = split(&shop("public static function build() { clients::| }"));
        assert!(has(&main, "create") && !has(&main, "name"), "{main:?}");
        let (main, sec) = split(&format!("{USERS}\nfunction f() {{ clients::| }}"));
        assert!(sec.is_empty() && has(&main, "create") && has(&main, "$count") && !has(&main, "name") && !has(&main, "id"), "{main:?}");
        // -> : membres d'instance, puis les méthodes statiques ; ni constantes ni propriétés statiques.
        let (main, sec) = split(&shop("public function run() { $this->| }"));
        assert!(has(&main, "cart") && has(&main, "name") && has(&main, "run") && !has(&main, "make"), "{main:?}");
        assert!(has(&sec, "make") && has(&sec, "create") && !has(&sec, "VAT") && !has(&sec, "$count") && !has(&main, "count"), "{sec:?}");
    }

    #[test]
    fn chains_factories_and_phpdoc() {
        let n = names(&format!("{USERS}\nfunction f() {{ clients::create()->| }}"));
        assert!(n.contains(&"name".to_string()), "static → clients : {n:?}");
        let n = names(&format!("{USERS}\nfunction f() {{ $c = new clients(); $c->last()->| }}"));
        assert_eq!(n, vec!["pdf", "total"]);
        let n = names(&format!("{USERS}\nfunction f() {{ (new clients())->self_ref()->tpl->| }}"));
        assert_eq!(n, vec!["assign", "render"]);
        let n = names(&format!("{USERS}\nfunction f() {{ $c = new clients(); $c\n    ->self_ref()\n    ->last()\n    ->| }}"));
        assert_eq!(n, vec!["pdf", "total"]);
        let n = names(&format!("{USERS}\nfunction f() {{ /** @var invoice $i */\n $i->| }}"));
        assert_eq!(n, vec!["pdf", "total"]);
        let n = names(&format!("{USERS}\n/** @param invoice $x */\nfunction f($x) {{ $x->| }}"));
        assert_eq!(n, vec!["pdf", "total"]);
    }

    #[test]
    fn foreach_instanceof_catch_and_closures() {
        let n = names(&format!("{USERS}\nfunction f(clients $c) {{ foreach ($c->invoices as $k => $inv) {{ $inv->| }} }}"));
        assert_eq!(n, vec!["pdf", "total"]);
        let n = names(&format!("{USERS}\nfunction f($o) {{ if ($o instanceof invoice && $o) {{ $o->| }} }}"));
        assert_eq!(n, vec!["pdf", "total"]);
        let n = names(&format!("{USERS}\nfunction f($o) {{ if (!$o instanceof invoice) {{ return; }}\n $o->| }}"));
        assert_eq!(n, vec!["pdf", "total"]);
        let n = names(&format!("{USERS}\nfunction f($o) {{ if ($o instanceof invoice) {{ }}\n $o->| }}"));
        assert!(n.is_empty(), "hors du bloc : {n:?}");
        let n = names("<?php\nfunction f() { try { } catch (InvalidArgumentException|TypeError $e) { $e->| } }");
        assert!(n.contains(&"getMessage".to_string()), "{n:?}");
        let n = names(&format!("{USERS}\nfunction f() {{ $t = new tpl(); $g = function () use ($t) {{ $t->| }}; }}"));
        assert_eq!(n, vec!["assign", "render"]);
        let n = names(&format!("{USERS}\nfunction f() {{ $t = new tpl(); $g = fn() => $t->| ; }}"));
        assert_eq!(n, vec!["assign", "render"]);
    }

    #[test]
    fn natives_namespaces_and_reassignment() {
        let n = names("<?php\n$d = new DateTime();\n$d->modify('+1 day')->|");
        assert!(n.contains(&"format".to_string()), "{n:?}");
        let n = names("<?php\n$pdo = new PDO('x');\n$st = $pdo->prepare('q');\n$st->|");
        assert!(n.contains(&"fetchAll".to_string()), "{n:?}");
        let src = "<?php\nnamespace App\\Model;\nuse App\\Util\\Clock as C;\nclass User { public function clock(): C {} }\nnamespace App\\Util;\nclass Clock { public function now(): int {} }\n$u = new \\App\\Model\\User();\n$u->clock()->|";
        assert_eq!(names(src), vec!["now"]);
        // La dernière affectation compte.
        let n = names(&format!("{USERS}\nfunction f() {{ $x = new tpl(); $x = new invoice(); $x->| }}"));
        assert_eq!(n, vec!["pdf", "total"]);
        // Une affectation qui suit le curseur ne compte pas.
        let n = names(&format!("{USERS}\nfunction f() {{ $x = new tpl(); $x->| \n $x = new invoice(); }}"));
        assert_eq!(n, vec!["assign", "render"]);
    }

    #[test]
    fn enums_and_unknown_types() {
        let c = at("<?php\nenum Status: string { case Active = 'a'; case Off = 'o'; public function label(): string { return ''; } }\nfunction f() { Status::Active->| }").unwrap();
        let main: Vec<&str> = c.items.iter().filter(|i| !i.secondary).map(|i| i.name.as_str()).collect();
        assert_eq!(main, vec!["label", "name", "value"]);
        // Les méthodes statiques de l'énumération, légales après `->`, viennent après.
        assert!(c.items.iter().filter(|i| i.secondary).all(|i| matches!(i.name.as_str(), "from" | "tryFrom" | "cases")));
        let n = names("<?php\nenum Status { case Active; }\nfunction f() { Status::| }");
        assert!(n.contains(&"Active".to_string()) && n.contains(&"cases".to_string()), "{n:?}");
        assert!(at("<?php\nfunction f($x) { $x->| }").is_none());
        assert!(at("<?php\n$y = unknown(); $y->|").is_none());
    }

    #[test]
    fn receiver_text() {
        let s = "$a = foo($x->bar(1, ')'), $y)->baz[0]->";
        assert_eq!(receiver_before(s, s.len() - 2).unwrap().1, "foo($x->bar(1, ')'), $y)->baz[0]");
        let s = "if ((new X(1))->";
        assert_eq!(receiver_before(s, s.len() - 2).unwrap().1, "(new X(1))");
        let s = "return self::$inst->";
        assert_eq!(receiver_before(s, s.len() - 2).unwrap().1, "self::$inst");
        let s = "$x = $tpl\n        ->assign('a', 1)\n        ->";
        assert_eq!(receiver_before(s, s.len() - 2).unwrap().1, "$tpl\n        ->assign('a', 1)");
    }

    #[test]
    fn types_in_text() {
        assert_eq!(class_types("?Foo|null|false"), vec!["Foo"]);
        assert_eq!(element_type("array<int, \\App\\User>|null"), "\\App\\User");
        assert_eq!(element_type("User[]"), "User");
        assert_eq!(element_type("Generator<int, Row, mixed, void>"), "Row");
        let uses = vec![Use { alias: "C".into(), fqn: "App\\Util\\Clock".into(), kind: UseKind::Class }];
        assert_eq!(resolve_type("?C|Foo[]|array{a: Bar}", "App", &uses), "?App\\Util\\Clock|App\\Foo[]|array{a: Bar}");
        assert_eq!(short_type("App\\Util\\Clock|null"), "Clock|null");
    }

    #[test]
    fn named_argument_targets() {
        let src = "<?php\nclass mailer { public function __construct(string $to, bool $html = false) {} public function send(string $subject, array $files = []) {} public static function make(int $n = 1) {} }\nfunction notify(string $who, int $level = 0) {}\n$m = new mailer(to: 'a');\n$m->send(x);\nmailer::make(x);\nnotify(x);\n";
        let names = |needle: &str| {
            let open = src.find(needle).unwrap() + needle.len() - 1;
            call_params(src, open, &NoClasses, None, None).map(|v| v.into_iter().map(|p| format!("{}={}", p.name, p.default)).collect::<Vec<_>>().join(",")).unwrap_or_default()
        };
        assert_eq!(names("new mailer("), "to=,html=false");
        assert_eq!(names("$m->send("), "subject=,files=[]");
        assert_eq!(names("mailer::make("), "n=1");
        assert_eq!(names("\nnotify("), "who=,level=0");
    }
}
