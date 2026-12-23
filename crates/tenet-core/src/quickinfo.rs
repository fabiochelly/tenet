//! Infobulle des variables et des constantes (survol, Ctrl + survol) : le type et la valeur de
//! ce que désigne le curseur, comme la documentation rapide d'IntelliJ.
//!
//! Tout part de l'arbre de syntaxe déjà tenu à jour par le document : rien n'est réanalysé.
//! Une constante ou une propriété déclarée ailleurs se signale (`Lookup::Member`,
//! `Lookup::Global`) ; l'appelant trouve le fichier par l'index du projet, puis cherche la
//! déclaration dans son arbre (`member`, `global`).
//!
//! PHP d'abord : constantes de classe, cas d'énumération, `define()`, `const`, propriétés,
//! variables locales et paramètres. JavaScript / TypeScript et Python : variables, constantes
//! du module et champs de classe du même fichier.

use tree_sitter::Node;

use crate::Language;
use crate::hierarchy::doc_var;
use crate::typeinfer::{Infer, Sym, node_at};

/// Ce que l'infobulle montre.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Constante de classe (`A::NAME`).
    ClassConstant,
    /// Cas d'une énumération (`Suit::Hearts`).
    EnumCase,
    /// Constante globale : `define('X', …)`, `const X = …`, constante d'un module JS / Python.
    Constant,
    Property {
        is_static: bool,
    },
    Variable,
    Parameter,
}

/// Une valeur telle qu'écrite, raccourcie pour tenir dans une bulle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Value {
    /// Le code montré : en entier s'il est court, sinon l'ouverture et les premiers éléments
    /// (un par ligne), sans la fermeture.
    pub code: String,
    /// Éléments non montrés (tableau tronqué).
    pub more: usize,
    /// La fermeture d'un tableau tronqué (`]`, `)`, `}`), à montrer après « N éléments de plus ».
    pub close: String,
    /// La même valeur sur une ligne courte (Ctrl + survol).
    pub short: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub kind: Kind,
    /// La classe qui déclare le membre.
    pub owner: Option<String>,
    /// Le nom, avec `$` pour les variables et les propriétés PHP.
    pub name: String,
    /// Type déclaré, documenté (@var, @param) ou déduit de la valeur.
    pub ty: Option<String>,
    pub value: Option<Value>,
    /// Nombre d'éléments d'un tableau littéral.
    pub count: Option<usize>,
    /// Ligne (à partir de 0) de la déclaration ou de la dernière affectation.
    pub line: usize,
    /// La valeur est une autre constante : où la chercher (un pas, voir `resolved`).
    pub follow: Option<Box<Lookup>>,
    /// La valeur de la constante suivie, remplie par l'appelant.
    pub resolved: Option<Value>,
    /// Le résumé du commentaire de documentation de la déclaration.
    pub doc: String,
}

/// Ce qu'on sait du nom sous le curseur.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Lookup {
    Found(Info),
    /// Un membre de classe déclaré ailleurs : `name` porte un `$` pour une propriété.
    Member {
        class: String,
        name: String,
    },
    /// Une constante globale déclarée ailleurs.
    Global {
        name: String,
    },
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

/// Lignes d'une valeur montrées en entier ; au-delà, les premiers éléments seulement.
const MAX_LINES: usize = 10;
const MAX_CHARS: usize = 900;
/// Éléments d'un tableau tronqué, et longueur d'un élément mis sur une ligne.
const SHOWN: usize = 7;
const ELEM_CHARS: usize = 100;
const SHORT_CHARS: usize = 80;

// ---------------------------------------------------------------- sous le curseur

/// Ce que désigne l'octet `byte` : une information complète si tout est dans ce fichier, sinon
/// où la chercher. None : rien à montrer (mot-clé, appel, nom inconnu).
pub fn at<'t>(inf: &Infer<'t>, root: Node<'t>, byte: usize) -> Option<Lookup> {
    let src = inf.src;
    let lang = inf.lang;
    let n = node_at(root, src, byte)?;
    let sym = inf.symbol_at(root, byte);
    match (lang, sym) {
        (_, Some(Sym::Variable { name })) => {
            let v = if lang == Language::Php && n.kind() != "variable_name" { n.parent()? } else { n };
            variable(inf, v, &name, byte).map(Lookup::Found)
        }
        // JS, Python : un nom en majuscules passe pour une classe ; c'est une constante.
        (Language::JavaScript | Language::TypeScript | Language::Tsx | Language::Python, Some(Sym::Class { name, decl: false })) if constant_like(&name) => {
            variable(inf, n, &name, byte).map(Lookup::Found)
        }
        (_, Some(Sym::Member { name, class, call: false, decl })) => {
            if name == "class" {
                return None;
            }
            let parent = n.parent()?;
            // PHP : une propriété garde son `$` (une constante n'en a pas).
            let prop = lang == Language::Php
                && matches!(parent.kind(), "scoped_property_access_expression" | "member_access_expression" | "nullsafe_member_access_expression" | "property_element" | "variable_name");
            let key = if prop { format!("${name}") } else { name };
            let class = class?;
            if decl {
                return member(lang, root, src, &class, &key).map(Lookup::Found);
            }
            // Dans ce fichier d'abord (modifications non enregistrées comprises).
            match member(lang, root, src, &class, &key) {
                Some(i) => Some(Lookup::Found(i)),
                None => Some(Lookup::Member { class, name: key }),
            }
        }
        (Language::Php, _) => {
            // Constante globale : `FOO`, ou sa déclaration `const FOO = …` hors classe.
            if n.kind() != "name" {
                return None;
            }
            let name = text(n, src);
            let parent = n.parent()?;
            if parent.kind() == "const_element" {
                return global(lang, root, src, name).map(Lookup::Found);
            }
            // À ces places, un nom nu est toujours une constante, majuscules ou non ; sauf la
            // classe d'un `instanceof` et le nom d'un argument nommé (`f(limit: 5)`).
            let class = parent.kind() == "binary_expression" && parent.child_by_field_name("operator").is_some_and(|o| text(o, src).eq_ignore_ascii_case("instanceof")) && parent.child_by_field_name("right").is_some_and(|x| x.id() == n.id());
            let label = parent.kind() == "argument" && parent.child_by_field_name("name").is_some_and(|x| x.id() == n.id());
            if class
                || label
                || !matches!(
                    parent.kind(),
                    "argument"
                        | "binary_expression"
                        | "assignment_expression"
                        | "echo_statement"
                        | "return_statement"
                        | "subscript_expression"
                        | "array_element_initializer"
                        | "parenthesized_expression"
                        | "conditional_expression"
                        | "expression_statement"
                        | "unary_op_expression"
                        | "const_element"
                        | "property_element"
                        | "simple_parameter"
                        | "match_condition_list"
                        | "case_statement"
                        | "sequence_expression"
                        | "augmented_assignment_expression"
                        | "cast_expression"
                        | "match_conditional_expression"
                        | "match_default_expression"
                        | "arrow_function"
                        | "print_intrinsic"
                )
            {
                return None;
            }
            match global(lang, root, src, name) {
                Some(i) => Some(Lookup::Found(i)),
                None => Some(Lookup::Global { name: name.to_string() }),
            }
        }
        _ => None,
    }
}

/// Un nom écrit comme une constante : majuscules, chiffres et `_`, au moins une lettre.
fn constant_like(name: &str) -> bool {
    name.chars().any(|c| c.is_ascii_uppercase()) && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Le nœud de nom d'un paramètre, s'il en est un.
fn param_of(lang: Language, v: Node) -> Option<Node> {
    let p = v.parent()?;
    let named = p.child_by_field_name("name").or_else(|| p.child_by_field_name("pattern")).is_some_and(|x| x.id() == v.id());
    match (lang, p.kind()) {
        (Language::Php, "simple_parameter" | "property_promotion_parameter" | "variadic_parameter") if named => Some(p),
        (Language::TypeScript | Language::Tsx, "required_parameter" | "optional_parameter") if named => Some(p),
        (Language::JavaScript | Language::TypeScript | Language::Tsx, "formal_parameters") => Some(v),
        (Language::JavaScript | Language::TypeScript | Language::Tsx, "assignment_pattern") if p.child_by_field_name("left").is_some_and(|x| x.id() == v.id()) => Some(p),
        (Language::Python, "parameters" | "lambda_parameters") => Some(v),
        (Language::Python, "typed_parameter") if p.named_child(0).is_some_and(|x| x.id() == v.id()) => Some(p),
        (Language::Python, "default_parameter" | "typed_default_parameter") if named => Some(p),
        _ => None,
    }
}

/// Un paramètre : son type (déclaré ou @param) et sa valeur par défaut.
fn parameter<'t>(inf: &Infer<'t>, p: Node<'t>, name: &str) -> Info {
    let src = inf.src;
    let lang = inf.lang;
    // Le type : celui que l'inférence donne au paramètre (déclaré, précisé par @param).
    let f = inf.scope_of(p);
    let ty = inf.params(f).into_iter().find(|(n, _)| n == name).and_then(|(_, t)| t).or_else(|| p.child_by_field_name("type").map(|t| text(t, src).trim_start_matches(':').trim().to_string()));
    let default = match (lang, p.kind()) {
        (Language::Php, _) => p.child_by_field_name("default_value"),
        (Language::JavaScript | Language::TypeScript | Language::Tsx, "assignment_pattern") => p.child_by_field_name("right"),
        (Language::TypeScript | Language::Tsx, _) => p.child_by_field_name("value"),
        (Language::Python, _) => p.child_by_field_name("value"),
        _ => None,
    };
    let (value, lit, count) = match default {
        Some(d) => (Some(render(d, src)), literal_type(lang, d), element_count(lang, d)),
        None => (None, None, None),
    };
    Info {
        kind: Kind::Parameter,
        owner: None,
        name: name.to_string(),
        ty: ty.filter(|t| !t.is_empty()).or(lit),
        value,
        count,
        line: p.start_position().row,
        follow: None,
        resolved: None,
        doc: String::new(),
    }
}

/// Une variable : type déduit, et valeur de sa dernière affectation avant le curseur.
fn variable<'t>(inf: &Infer<'t>, v: Node<'t>, name: &str, byte: usize) -> Option<Info> {
    let src = inf.src;
    let lang = inf.lang;
    if let Some(p) = param_of(lang, v) {
        return Some(parameter(inf, p, name));
    }
    // La dernière affectation visible, dans la portée puis (fermetures, JS, Python) les
    // portées englobantes.
    let mut scope_at = v;
    let mut found: Option<Write> = None;
    loop {
        let scope = inf.scope_of(scope_at);
        if let Some(w) = last_write(inf, scope, name, byte) {
            found = Some(w);
            break;
        }
        let up = match (lang, scope.kind()) {
            (_, k) if !inf.funcs().contains(&k) => false,
            (Language::Php, "arrow_function") => true,
            (Language::Php, "anonymous_function" | "anonymous_function_creation_expression") => {
                let mut c = scope.walk();
                scope.named_children(&mut c).any(|u| u.kind() == "anonymous_function_use_clause" && text(u, src).split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$')).any(|w| w == name))
            }
            (Language::Php, _) => false,
            _ => true,
        };
        // Un paramètre de la fonction, jamais réaffecté.
        if inf.funcs().contains(&scope.kind())
            && let Some(ps) = scope.child_by_field_name("parameters")
        {
            let mut c = ps.walk();
            for p in ps.named_children(&mut c) {
                let pv = match p.kind() {
                    "identifier" => Some(p),
                    "typed_parameter" => p.named_child(0),
                    _ => p.child_by_field_name("name").or_else(|| p.child_by_field_name("pattern")).or_else(|| p.child_by_field_name("left")),
                };
                if pv.is_some_and(|pv| text(pv, src) == name) {
                    return Some(parameter(inf, p, name));
                }
            }
        }
        if !up || scope.parent().is_none() {
            break;
        }
        scope_at = scope;
    }
    let infered = || inf.type_text(v).or_else(|| inf.var_type(name, v));
    let Some(w) = found else {
        // Rien d'écrit avant : le type seul (@var, global…), s'il est connu.
        let ty = infered()?;
        return Some(Info {
            kind: Kind::Variable,
            owner: None,
            name: name.to_string(),
            ty: Some(ty),
            value: None,
            count: None,
            line: v.start_position().row,
            follow: None,
            resolved: None,
            doc: String::new(),
        });
    };
    // Un calcul se montre tel qu'écrit : `$key = API_KEY`, `$url = "…?q=$q"`.
    let (value, lit, count) = match w.value {
        Some(r) => (Some(render(r, src)), literal_type(lang, r), element_count(lang, r)),
        None => (None, None, None),
    };
    // PHP : la valeur n'est qu'une constante, l'appelant la suivra (en JS et en Python, un nom
    // peut être une autre variable locale).
    let follow = w.value.filter(|_| lang == Language::Php).and_then(|r| reference(lang, r, src)).and_then(|l| match l {
        Lookup::Member { class, name } if matches!(class.to_ascii_lowercase().as_str(), "self" | "static") => inf.enclosing_class(v).map(|class| Lookup::Member { class, name }),
        l => Some(l),
    });
    // `/** @var array<string, int> */` au-dessus de l'affectation précise un littéral.
    let documented = w.doc.and_then(|d| doc_var(text(d, src))).filter(|(_, n)| n.as_deref().is_none_or(|n| n == name.trim_start_matches('$'))).map(|(t, _)| t);
    let ty = w.declared.or(documented).or(lit).or_else(infered);
    // Sans type ni valeur (`foreach`, `$x[] = …`), reste la ligne où elle est écrite.
    Some(Info { kind: Kind::Variable, owner: None, name: name.to_string(), ty, value, count, line: w.line, follow: follow.map(Box::new), resolved: None, doc: String::new() })
}

/// Une écriture de la variable : la valeur affectée (None : modifiée autrement, `$x[] = …`,
/// `.=`, `foreach`), le type annoté, le commentaire qui précède.
struct Write<'t> {
    start: usize,
    value: Option<Node<'t>>,
    declared: Option<String>,
    doc: Option<Node<'t>>,
    line: usize,
}

/// La dernière écriture de `name` dans `scope` (sans descendre dans les fonctions imbriquées)
/// avant l'octet `pos`. Une affectation dont la valeur contient le curseur n'en est pas une
/// (`$x = $x + 1`, survol du second).
fn last_write<'t>(inf: &Infer, scope: Node<'t>, name: &str, pos: usize) -> Option<Write<'t>> {
    let src = inf.src;
    let lang = inf.lang;
    let mut best: Option<Write> = None;
    let mut stack = vec![scope];
    while let Some(n) = stack.pop() {
        if n.start_byte() > pos {
            continue;
        }
        if n != scope && inf.funcs().contains(&n.kind()) {
            continue;
        }
        let field = |f: &str| n.child_by_field_name(f);
        let w: Option<Write> = match (lang, n.kind()) {
            (Language::Php, "assignment_expression" | "reference_assignment_expression") => {
                let (l, r) = (field("left"), field("right"));
                match l {
                    Some(l) if l.kind() == "variable_name" && text(l, src) == name => {
                        Some(Write { start: n.start_byte(), value: r, declared: None, doc: statement_doc(n), line: n.start_position().row })
                    }
                    // `$x['a'] = …`, `$x[] = …` : le tableau a changé.
                    Some(l) if l.kind() == "subscript_expression" && l.named_child(0).is_some_and(|b| b.kind() == "variable_name" && text(b, src) == name) => {
                        Some(Write { start: n.start_byte(), value: None, declared: None, doc: None, line: n.start_position().row })
                    }
                    _ => None,
                }
            }
            (Language::Php, "augmented_assignment_expression") => {
                field("left").filter(|l| text(*l, src) == name).map(|_| Write { start: n.start_byte(), value: None, declared: None, doc: None, line: n.start_position().row })
            }
            (Language::Php, "foreach_statement") => {
                // Avant le corps : `$row` dans `foreach (rows() as $k => $row)`.
                let head = text_between(src, n.start_byte(), field("body").map_or(n.end_byte(), |b| b.start_byte()));
                head.split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$')).any(|w| w == name).then(|| Write {
                    start: n.start_byte(),
                    value: None,
                    declared: None,
                    doc: None,
                    line: n.start_position().row,
                })
            }
            (Language::JavaScript | Language::TypeScript | Language::Tsx, "variable_declarator") => field("name").filter(|l| text(*l, src) == name).map(|_| {
                let r = field("value");
                let decl = n.parent();
                Write {
                    start: n.start_byte(),
                    value: r,
                    declared: field("type").map(|t| text(t, src).trim_start_matches(':').trim().to_string()),
                    doc: decl.and_then(statement_doc),
                    line: n.start_position().row,
                }
            }),
            (Language::JavaScript | Language::TypeScript | Language::Tsx, "assignment_expression" | "augmented_assignment_expression") => {
                field("left").filter(|l| l.kind() == "identifier" && text(*l, src) == name).map(|_| {
                    let r = if n.kind() == "assignment_expression" { field("right") } else { None };
                    Write { start: n.start_byte(), value: r, declared: None, doc: None, line: n.start_position().row }
                })
            }
            (Language::Python, "assignment") => field("left").filter(|l| l.kind() == "identifier" && text(*l, src) == name).map(|_| Write {
                start: n.start_byte(),
                value: field("right"),
                declared: field("type").map(|t| text(t, src).to_string()),
                doc: None,
                line: n.start_position().row,
            }),
            (Language::Python, "augmented_assignment" | "for_statement") => {
                field("left").filter(|l| text(*l, src) == name).map(|_| Write { start: n.start_byte(), value: None, declared: None, doc: None, line: n.start_position().row })
            }
            _ => None,
        };
        if let Some(w) = w.filter(|w| w.value.is_none_or(|r| !(r.start_byte() <= pos && pos < r.end_byte())))
            && best.as_ref().is_none_or(|b| w.start >= b.start)
        {
            best = Some(w);
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c));
    }
    best
}

/// Le commentaire qui précède l'instruction de `n` (`/** @var … */`).
fn statement_doc(n: Node) -> Option<Node> {
    let mut s = n;
    while let Some(p) = s.parent() {
        if matches!(p.kind(), "expression_statement" | "lexical_declaration" | "variable_declaration") {
            s = p;
        } else {
            break;
        }
    }
    if matches!(s.parent().map(|p| p.kind()), Some("export_statement")) {
        s = s.parent()?;
    }
    s.prev_named_sibling().filter(|p| p.kind() == "comment")
}

// ---------------------------------------------------------------- déclarations

/// Les types déclarés dans l'arbre qui portent ce nom (court, casse ignorée en PHP).
fn classes_named<'t>(lang: Language, root: Node<'t>, src: &[u8], class: &str) -> Vec<Node<'t>> {
    const KINDS: &[&str] = &["class_declaration", "interface_declaration", "trait_declaration", "enum_declaration", "class_definition", "abstract_class_declaration", "class"];
    let short = crate::hierarchy::short_name(class);
    let same = |a: &str| if lang == Language::Php { a.eq_ignore_ascii_case(short) } else { a == short };
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if KINDS.contains(&n.kind()) && n.child_by_field_name("name").is_some_and(|x| same(text(x, src))) {
            out.push(n);
        }
        // Pas dans les chaînes, les commentaires ni les corps de fonctions (classes déclarées
        // à l'intérieur : rares, et coûteuses à parcourir dans un gros fichier).
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c).filter(|ch| !matches!(ch.kind(), "comment" | "string" | "encapsed_string" | "compound_statement" | "statement_block" | "block" | "method_declaration")));
    }
    out
}

/// La déclaration de `class::name` dans cet arbre : constante, cas d'énumération ou propriété
/// (`name` commence par `$` pour une propriété PHP).
pub fn member(lang: Language, root: Node, src: &[u8], class: &str, name: &str) -> Option<Info> {
    for c in classes_named(lang, root, src, class) {
        let owner = c.child_by_field_name("name").map(|x| text(x, src).to_string());
        let Some(body) = c.child_by_field_name("body") else { continue };
        let mut cur = body.walk();
        for m in body.named_children(&mut cur) {
            let found = match (lang, m.kind()) {
                (Language::Php, "const_declaration") if !name.starts_with('$') => {
                    let declared = m.child_by_field_name("type").map(|t| text(t, src).to_string());
                    let mut cc = m.walk();
                    m.named_children(&mut cc).filter(|e| e.kind() == "const_element").find(|e| e.named_child(0).is_some_and(|x| text(x, src) == name)).map(|e| {
                        let v = e.named_child(1);
                        constant_info(lang, Kind::ClassConstant, name, declared.clone(), v, e, src)
                    })
                }
                (Language::Php, "enum_case") if !name.starts_with('$') => m.child_by_field_name("name").filter(|x| text(*x, src) == name).map(|_| {
                    let mut i = constant_info(lang, Kind::EnumCase, name, None, m.child_by_field_name("value"), m, src);
                    i.ty = owner.clone();
                    i
                }),
                (Language::Php, "property_declaration") if name.starts_with('$') => {
                    let is_static = {
                        let mut k = m.walk();
                        m.children(&mut k).any(|x| x.kind() == "static_modifier")
                    };
                    let mut ty = m.child_by_field_name("type").map(|t| text(t, src).to_string());
                    if let Some(doc) = m.prev_named_sibling().filter(|p| p.kind() == "comment")
                        && let Some((t, _)) = doc_var(text(doc, src))
                        && ty.as_deref().is_none_or(|d| crate::hierarchy::class_of_type(d).is_none())
                    {
                        ty = Some(t);
                    }
                    let mut pc = m.walk();
                    m.named_children(&mut pc).filter(|e| e.kind() == "property_element").find(|e| e.child_by_field_name("name").or_else(|| e.named_child(0)).is_some_and(|x| text(x, src) == name)).map(
                        |e| {
                            let v = e.child_by_field_name("default_value").or_else(|| e.named_child(1));
                            constant_info(lang, Kind::Property { is_static }, name, ty.clone(), v, e, src)
                        },
                    )
                }
                (Language::Php, "method_declaration") if name.starts_with('$') => {
                    // Propriété promue du constructeur.
                    let ctor = m.child_by_field_name("name").is_some_and(|x| text(x, src).eq_ignore_ascii_case("__construct"));
                    let ps = m.child_by_field_name("parameters").filter(|_| ctor);
                    ps.and_then(|ps| {
                        let mut pc = ps.walk();
                        let p = ps.named_children(&mut pc).find(|p| p.kind() == "property_promotion_parameter" && p.child_by_field_name("name").is_some_and(|x| text(x, src) == name))?;
                        let ty = p.child_by_field_name("type").map(|t| text(t, src).to_string());
                        Some(constant_info(lang, Kind::Property { is_static: false }, name, ty, p.child_by_field_name("default_value"), p, src))
                    })
                }
                (Language::Python, "expression_statement") => {
                    let a = m.named_child(0).filter(|a| a.kind() == "assignment");
                    a.and_then(|a| {
                        let l = a.child_by_field_name("left").filter(|l| text(*l, src) == name)?;
                        let ty = a.child_by_field_name("type").map(|t| text(t, src).to_string());
                        let kind = if constant_like(name) { Kind::ClassConstant } else { Kind::Property { is_static: true } };
                        Some(constant_info(lang, kind, name, ty, a.child_by_field_name("right"), l, src))
                    })
                }
                (Language::JavaScript | Language::TypeScript | Language::Tsx, "field_definition" | "public_field_definition") => {
                    let nm = m.child_by_field_name("property").or_else(|| m.child_by_field_name("name"));
                    nm.filter(|x| text(*x, src) == name).map(|_| {
                        let is_static = {
                            let mut k = m.walk();
                            m.children(&mut k).any(|x| x.kind() == "static")
                        };
                        let ty = m.child_by_field_name("type").map(|t| text(t, src).trim_start_matches(':').trim().to_string());
                        constant_info(lang, Kind::Property { is_static }, name, ty, m.child_by_field_name("value"), m, src)
                    })
                }
                _ => None,
            };
            if let Some(mut i) = found {
                i.owner = owner.clone();
                i.doc = doc_summary(m, src);
                // `self::A`, `static::A` : la classe de la déclaration.
                if let Some(f) = i.follow.as_deref_mut()
                    && let Lookup::Member { class, .. } = f
                    && matches!(class.to_ascii_lowercase().as_str(), "self" | "static")
                    && let Some(o) = &owner
                {
                    *class = o.clone();
                }
                return Some(i);
            }
        }
    }
    None
}

/// Une constante globale déclarée dans cet arbre : `define('NAME', …)` ou `const NAME = …` (PHP),
/// `const NAME = …` au niveau du module (JS), `NAME = …` au niveau du module (Python).
pub fn global(lang: Language, root: Node, src: &[u8], name: &str) -> Option<Info> {
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let found = match (lang, n.kind()) {
            (Language::Php, "function_call_expression") => {
                let f = n.child_by_field_name("function");
                let args = n.child_by_field_name("arguments");
                match (f, args) {
                    (Some(f), Some(args)) if text(f, src).trim_start_matches('\\').eq_ignore_ascii_case("define") => {
                        let mut c = args.walk();
                        let list: Vec<Node> = args.named_children(&mut c).filter(|a| a.kind() == "argument").collect();
                        let quoted = list.first().map(|a| text(a.named_child(0).unwrap_or(*a), src).trim());
                        let same = quoted.is_some_and(|q| q.len() >= 2 && &q[1..q.len() - 1] == name);
                        same.then(|| constant_info(lang, Kind::Constant, name, None, list.get(1).map(|v| v.named_child(0).unwrap_or(*v)), n, src))
                    }
                    _ => None,
                }
            }
            (Language::Php, "const_declaration") if !n.parent().is_some_and(|p| p.kind() == "declaration_list") => {
                let mut c = n.walk();
                n.named_children(&mut c)
                    .filter(|e| e.kind() == "const_element")
                    .find(|e| e.named_child(0).is_some_and(|x| text(x, src) == name))
                    .map(|e| constant_info(lang, Kind::Constant, name, None, e.named_child(1), e, src))
            }
            (Language::JavaScript | Language::TypeScript | Language::Tsx, "variable_declarator") => n.child_by_field_name("name").filter(|x| text(*x, src) == name).map(|_| {
                let ty = n.child_by_field_name("type").map(|t| text(t, src).trim_start_matches(':').trim().to_string());
                constant_info(lang, Kind::Constant, name, ty, n.child_by_field_name("value"), n, src)
            }),
            (Language::Python, "assignment") => n.child_by_field_name("left").filter(|l| l.kind() == "identifier" && text(*l, src) == name).map(|_| {
                let ty = n.child_by_field_name("type").map(|t| text(t, src).to_string());
                constant_info(lang, Kind::Constant, name, ty, n.child_by_field_name("right"), n, src)
            }),
            _ => None,
        };
        if let Some(mut i) = found {
            let stmt = if n.parent().is_some_and(|p| p.kind() == "expression_statement") { n.parent().unwrap_or(n) } else { n };
            i.doc = doc_summary(stmt, src);
            return Some(i);
        }
        // PHP : define() peut être n'importe où (dans un `if`) ; JS et Python : le niveau du
        // module seulement (et `export`).
        let mut c = n.walk();
        let children: Vec<Node> = n.named_children(&mut c).collect();
        for ch in children.into_iter().rev() {
            let go = match lang {
                Language::Php => !matches!(ch.kind(), "comment" | "string" | "encapsed_string" | "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration"),
                Language::Python => matches!(ch.kind(), "expression_statement" | "assignment" | "if_statement" | "block" | "try_statement"),
                _ => matches!(ch.kind(), "lexical_declaration" | "variable_declaration" | "export_statement" | "variable_declarator"),
            };
            if go {
                stack.push(ch);
            }
        }
    }
    None
}

/// Le résumé de la documentation (`/** … */`) qui précède une déclaration.
fn doc_summary(decl: Node, src: &[u8]) -> String {
    let Some(raw) = crate::signature::doc_comment(decl, src) else { return String::new() };
    crate::signature::parse_docblock(raw).summary
}

/// L'information d'une déclaration à valeur (constante, propriété) : `decl` donne la ligne.
fn constant_info(lang: Language, kind: Kind, name: &str, declared: Option<String>, value: Option<Node>, decl: Node, src: &[u8]) -> Info {
    let (v, lit, count) = match value {
        Some(r) => (Some(render(r, src)), literal_type(lang, r), element_count(lang, r)),
        None => (None, None, None),
    };
    let follow = value.and_then(|r| reference(lang, r, src)).map(Box::new);
    let ty = declared.filter(|t| !t.is_empty()).or(lit);
    Info { kind, owner: None, name: name.to_string(), ty, value: v, count, line: decl.start_position().row, follow, resolved: None, doc: String::new() }
}

/// Une valeur qui n'est qu'une autre constante : où la chercher.
fn reference(lang: Language, n: Node, src: &[u8]) -> Option<Lookup> {
    match (lang, n.kind()) {
        (Language::Php, "class_constant_access_expression") => {
            let scope = n.named_child(0)?;
            let name = text(n.named_child(1)?, src);
            if name == "class" {
                return None;
            }
            let class = text(scope, src);
            if class.eq_ignore_ascii_case("parent") {
                return None;
            }
            Some(Lookup::Member { class: crate::hierarchy::short_name(class).to_string(), name: name.to_string() })
        }
        (Language::Php, "name") => Some(Lookup::Global { name: text(n, src).to_string() }),
        (Language::JavaScript | Language::TypeScript | Language::Tsx | Language::Python, "identifier") => Some(Lookup::Global { name: text(n, src).to_string() }),
        _ => None,
    }
}

// ---------------------------------------------------------------- valeurs

/// Le type d'un littéral, dans les mots du langage.
fn literal_type(lang: Language, n: Node) -> Option<String> {
    let t = match lang {
        Language::Php => match n.kind() {
            "array_creation_expression" => "array",
            "string" | "encapsed_string" | "heredoc" | "nowdoc" => "string",
            "integer" => "int",
            "float" => "float",
            "boolean" => "bool",
            "null" => "null",
            "unary_op_expression" => return n.named_child(0).and_then(|c| literal_type(lang, c)),
            "binary_expression" if n.child_by_field_name("operator").is_some_and(|o| o.kind() == ".") => "string",
            _ => return None,
        },
        Language::Python => match n.kind() {
            "list" => "list",
            "dictionary" => "dict",
            "tuple" => "tuple",
            "set" => "set",
            "string" | "concatenated_string" => "str",
            "integer" => "int",
            "float" => "float",
            "true" | "false" => "bool",
            "none" => "None",
            "unary_operator" => return n.named_child(0).and_then(|c| literal_type(lang, c)),
            _ => return None,
        },
        _ => match n.kind() {
            "array" => "array",
            "object" => "object",
            "string" | "template_string" => "string",
            "number" => "number",
            "true" | "false" => "boolean",
            "null" => "null",
            "undefined" => "undefined",
            "regex" => "RegExp",
            "unary_expression" => return n.named_child(0).and_then(|c| literal_type(lang, c)),
            "as_expression" | "satisfies_expression" => return n.named_child(0).and_then(|c| literal_type(lang, c)),
            _ => return None,
        },
    };
    Some(t.to_string())
}

/// Les éléments d'un tableau, d'une liste, d'un objet ou d'un dictionnaire littéraux.
fn elements<'t>(n: Node<'t>) -> Option<Vec<Node<'t>>> {
    let list = matches!(n.kind(), "array_creation_expression" | "array" | "object" | "list" | "dictionary" | "tuple" | "set");
    if !list {
        return None;
    }
    let mut c = n.walk();
    Some(n.named_children(&mut c).filter(|e| e.kind() != "comment").collect())
}

fn element_count(lang: Language, n: Node) -> Option<usize> {
    let _ = lang;
    elements(n).map(|e| e.len())
}

/// Une valeur raccourcie : en entier si elle tient en quelques lignes ; sinon, un tableau
/// montre ses premiers éléments (un par ligne) et le nombre des autres, un texte ses
/// premières lignes.
pub fn render(n: Node, src: &[u8]) -> Value {
    let full = text(n, src);
    let short = short_form(full, elements(n).is_some());
    let code = dedent(full);
    let lines = code.lines().count();
    if lines <= MAX_LINES && code.chars().count() <= MAX_CHARS {
        return Value { code, more: 0, close: String::new(), short };
    }
    if let Some(els) = elements(n).filter(|e| !e.is_empty()) {
        let open = text_between(src, n.start_byte(), els[0].start_byte()).trim().to_string();
        let last = els[els.len() - 1];
        let close = text_between(src, last.end_byte(), n.end_byte()).trim().trim_start_matches(',').trim().to_string();
        let shown = els.len().min(SHOWN);
        let mut code = open;
        for e in &els[..shown] {
            code.push_str("\n    ");
            code.push_str(&one_line(text(*e, src), ELEM_CHARS));
            code.push(',');
        }
        if shown == els.len() {
            code.push('\n');
            code.push_str(&close);
            return Value { code, more: 0, close: String::new(), short };
        }
        return Value { code, more: els.len() - shown, close, short };
    }
    // Un long texte : ses premières lignes.
    let mut out: String = code.lines().take(MAX_LINES).collect::<Vec<_>>().join("\n");
    if out.chars().count() > MAX_CHARS {
        out = out.chars().take(MAX_CHARS).collect();
    }
    out.push('…');
    Value { code: out, more: 0, close: String::new(), short }
}

fn text_between(src: &[u8], a: usize, b: usize) -> &str {
    std::str::from_utf8(&src[a.min(b)..b]).unwrap_or("")
}

/// Sur une ligne, espaces réduits, coupé à `max` caractères.
fn one_line(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            // Pas d'espace après une ouverture ni avant une fermeture.
            if !out.ends_with(['[', '(', '{']) && !matches!(ch, ']' | ')' | '}' | ',') {
                out.push(' ');
            }
            space = false;
        }
        out.push(ch);
        if out.chars().count() > max {
            let cut: String = out.chars().take(max.saturating_sub(1)).collect();
            return format!("{}…", cut.trim_end());
        }
    }
    out
}

/// La forme courte, pour Ctrl + survol : une ligne ; un tableau coupé garde sa fermeture.
fn short_form(full: &str, list: bool) -> String {
    // Les premiers caractères suffisent (un tableau de mille lignes).
    let head: String = full.chars().take(SHORT_CHARS * 4).collect();
    let one = one_line(&head, SHORT_CHARS);
    let cut = one.ends_with('…') || head.len() < full.len();
    if !cut {
        return one;
    }
    let one = one.trim_end_matches('…').trim_end().trim_end_matches(',').to_string();
    if list {
        let close = full.trim_end().chars().last().map(String::from).unwrap_or_default();
        format!("{one}, …{close}")
    } else {
        format!("{one}…")
    }
}

/// Retire l'indentation commune des lignes après la première (la première commence au
/// signe `=`, son indentation est ailleurs).
fn dedent(s: &str) -> String {
    let mut lines = s.lines();
    let Some(first) = lines.next() else { return String::new() };
    let rest: Vec<&str> = lines.collect();
    let indent = rest.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    let mut out = first.trim_end().to_string();
    for l in rest {
        out.push('\n');
        out.push_str(l.get(indent..).unwrap_or(l.trim_start()).trim_end());
    }
    out
}

/// La première ligne de l'infobulle, comme on l'écrirait dans le langage : `const array
/// Config::ROLES`, `static ?User Repo::$user`, `array $rows`, `rows: list`.
pub fn header(lang: Language, i: &Info) -> String {
    let qualified = match &i.owner {
        Some(o) if lang == Language::Php => format!("{o}::{}", i.name),
        Some(o) => format!("{o}.{}", i.name),
        None => i.name.clone(),
    };
    let ty = i.ty.as_deref().filter(|t| !t.is_empty());
    match lang {
        Language::Php => {
            let lead = match i.kind {
                Kind::ClassConstant | Kind::Constant => "const ",
                Kind::EnumCase => "case ",
                Kind::Property { is_static: true } => "static ",
                _ => "",
            };
            match (i.kind, ty) {
                (Kind::EnumCase, _) | (_, None) => format!("{lead}{qualified}"),
                (_, Some(t)) => format!("{lead}{t} {qualified}"),
            }
        }
        _ => match ty {
            Some(t) => format!("{qualified}: {t}"),
            None => qualified,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::typeinfer::NoTypes;

    fn parse(lang: Language, src: &str) -> tree_sitter::Tree {
        let rope = ropey::Rope::from_str(src);
        crate::syntax::Syntax::new(lang, &rope).unwrap().tree().unwrap().clone()
    }

    /// Ce que donne le survol du marqueur (son dernier caractère).
    fn hover(lang: Language, src: &str, marker: &str) -> Option<Lookup> {
        let pos = src.find(marker).expect("marqueur") + marker.len() - 1;
        let tree = parse(lang, src);
        at(&Infer::new(lang, src.as_bytes(), &NoTypes), tree.root_node(), pos)
    }

    fn found(l: Option<Lookup>) -> Info {
        match l {
            Some(Lookup::Found(i)) => i,
            other => panic!("pas trouvé : {other:?}"),
        }
    }

    #[test]
    fn class_constant_array_from_another_class() {
        // Le fichier qui utilise la constante : elle vit ailleurs.
        let user = "<?php\nclass Page {\n    function f() { return Config::ROLES; }\n}\n";
        assert_eq!(hover(Language::Php, user, "ROLES"), Some(Lookup::Member { class: "Config".into(), name: "ROLES".into() }));
        // Le fichier qui la déclare (trouvé par l'index) : 12 éléments, 7 montrés.
        let roles: Vec<String> = (0..12).map(|i| format!("        'r{i}' => {i},")).collect();
        let decl = format!("<?php\nnamespace App;\nclass Config {{\n    /** Les rôles. */\n    const ROLES = [\n{}\n    ];\n    const OTHER = 1;\n}}\n", roles.join("\n"));
        let tree = parse(Language::Php, &decl);
        let i = member(Language::Php, tree.root_node(), decl.as_bytes(), "\\App\\Config", "ROLES").unwrap();
        assert_eq!((i.kind, i.owner.as_deref(), i.ty.as_deref(), i.count, i.line), (Kind::ClassConstant, Some("Config"), Some("array"), Some(12), 4));
        assert_eq!(i.doc, "Les rôles.");
        let v = i.value.unwrap();
        assert_eq!(v.more, 5);
        assert_eq!(v.close, "]");
        assert!(v.code.starts_with("[\n    'r0' => 0,\n    'r1' => 1,"), "{}", v.code);
        assert_eq!(v.code.lines().count(), 8);
        assert!(v.short.starts_with("['r0' => 0, 'r1' => 1,") && v.short.ends_with(", …]"), "{}", v.short);
        let other = member(Language::Php, tree.root_node(), decl.as_bytes(), "Config", "OTHER").unwrap();
        assert_eq!(header(Language::Php, &other), "const int Config::OTHER");
    }

    #[test]
    fn self_constant_in_the_same_file_and_following() {
        let src = "<?php\nclass A {\n    const BASE = '/var';\n    const LOGS = self::BASE;\n    function f() { return self::LOGS . static::BASE; }\n}\n";
        let i = found(hover(Language::Php, src, "self::LOGS"));
        assert_eq!((i.name.as_str(), i.value.as_ref().map(|v| v.code.as_str())), ("LOGS", Some("self::BASE")));
        // La valeur renvoie à une autre constante : l'appelant la suivra dans `A`.
        assert_eq!(i.follow.as_deref(), Some(&Lookup::Member { class: "A".into(), name: "BASE".into() }));
        let j = found(hover(Language::Php, src, "static::BASE"));
        assert_eq!((j.ty.as_deref(), j.value.map(|v| v.code)), (Some("string"), Some("'/var'".to_string())));
    }

    #[test]
    fn define_and_global_const() {
        let src = "<?php\ndefine('APP_DIR', __DIR__ . '/app');\nconst LIMITS = [10, 20];\necho APP_DIR, LIMITS[0], UNKNOWN_X;\n";
        let i = found(hover(Language::Php, src, "echo APP_DIR"));
        assert_eq!((i.kind, i.ty.as_deref(), i.value.map(|v| v.code)), (Kind::Constant, Some("string"), Some("__DIR__ . '/app'".to_string())));
        let j = found(hover(Language::Php, src, "APP_DIR, LIMITS"));
        assert_eq!((j.ty.as_deref(), j.count, j.line), (Some("array"), Some(2), 2));
        assert_eq!(header(Language::Php, &j), "const array LIMITS");
        // Ailleurs : l'index dira où.
        assert_eq!(hover(Language::Php, src, "UNKNOWN_X"), Some(Lookup::Global { name: "UNKNOWN_X".into() }));
        // Un nom quelconque n'est pas une constante.
        assert_eq!(hover(Language::Php, "<?php\nfoo();\n", "foo"), None);
    }

    #[test]
    fn lowercase_constants_and_computed_locals() {
        let src = "<?php\ndefine('api_key', 'abc');\nclass G {\n    const base = 'https://x';\n    function f(string $a) {\n        $a = urlencode($a);\n        $key = api_key;\n        $root = self::base;\n        $url = \"$root?a=$a&key=$key\";\n        foreach (g() as $row) { echo $row; }\n        return h($url, api_key, limit: 5) instanceof thing;\n    }\n}\n";
        let i = found(hover(Language::Php, src, "&key=$key"));
        assert_eq!((i.kind, i.value.map(|v| v.code), i.line), (Kind::Variable, Some("api_key".to_string()), 6));
        assert_eq!(i.follow.as_deref(), Some(&Lookup::Global { name: "api_key".into() }));
        let r = found(hover(Language::Php, src, "\"$root"));
        assert_eq!(r.follow.as_deref(), Some(&Lookup::Member { class: "G".into(), name: "base".into() }));
        let u = found(hover(Language::Php, src, "h($url"));
        assert_eq!((u.ty.as_deref(), u.value.map(|v| v.code)), (Some("string"), Some("\"$root?a=$a&key=$key\"".to_string())));
        let w = found(hover(Language::Php, src, "echo $row"));
        assert_eq!((w.value, w.line), (None, 9));
        // La constante elle-même, en minuscules.
        for at in ["$key = api_key", "$url, api_key"] {
            assert_eq!(found(hover(Language::Php, src, at)).value.map(|v| v.code), Some("'abc'".to_string()));
        }
        // Ni l'étiquette d'un argument, ni une classe.
        assert_eq!(hover(Language::Php, src, "limit"), None);
        assert_eq!(hover(Language::Php, src, "instanceof thing"), None);
    }

    #[test]
    fn local_variable_with_literal_array() {
        let src = "<?php\nfunction f() {\n    $map = ['a' => 1, 'b' => 2];\n    echo $map['a'];\n    $map[] = 3;\n    echo $map;\n    $n = 4;\n    $n = $n + 1;\n}\n";
        let i = found(hover(Language::Php, src, "echo $map"));
        assert_eq!((i.kind, i.ty.as_deref(), i.count), (Kind::Variable, Some("array"), Some(2)));
        assert_eq!(i.value.unwrap().code, "['a' => 1, 'b' => 2]");
        // Modifiée depuis (`$map[] = 3`) : plus de valeur sûre.
        let j = hover(Language::Php, src, "echo $map;");
        assert!(match j {
            Some(Lookup::Found(j)) => j.value.is_none(),
            other => other.is_none(),
        });
        // `$n = $n + 1` : le second `$n` vaut encore 4.
        let k = found(hover(Language::Php, src, "= $n"));
        assert_eq!(k.value.map(|v| v.code), Some("4".to_string()));
        // @var au-dessus d'un littéral : le type documenté.
        let doc = "<?php\n/** @var int[] $m */\n$m = [];\necho $m;\n";
        assert_eq!(found(hover(Language::Php, doc, "echo $m")).ty.as_deref(), Some("int[]"));
    }

    #[test]
    fn typed_property_and_static_property() {
        let src = "<?php\nclass Repo {\n    private ?User $user = null;\n    /** @var string[] */\n    public static $names = ['a', 'b'];\n    function f() { return [$this->user, self::$names, Repo::$names]; }\n}\n";
        let i = found(hover(Language::Php, src, "this->user"));
        assert_eq!((i.kind, i.name.as_str(), i.ty.as_deref()), (Kind::Property { is_static: false }, "$user", Some("?User")));
        assert_eq!(header(Language::Php, &i), "?User Repo::$user");
        let j = found(hover(Language::Php, src, "self::$names"));
        assert_eq!((j.kind, j.ty.as_deref(), j.count), (Kind::Property { is_static: true }, Some("string[]"), Some(2)));
        assert_eq!(header(Language::Php, &j), "static string[] Repo::$names");
        // Une autre classe : à chercher par l'index.
        let other = "<?php\nfunction g() { return Repo::$names; }\n";
        assert_eq!(hover(Language::Php, other, "$names"), Some(Lookup::Member { class: "Repo".into(), name: "$names".into() }));
    }

    #[test]
    fn parameter_with_default() {
        let src = "<?php\n/**\n * @param string[] $tags\n */\nfunction f(int $limit = 50, array $tags = ['a']) {\n    return $limit + count($tags);\n}\n";
        let i = found(hover(Language::Php, src, "return $limit"));
        assert_eq!((i.kind, i.ty.as_deref(), i.value.map(|v| v.code)), (Kind::Parameter, Some("int"), Some("50".to_string())));
        let j = found(hover(Language::Php, src, "count($tags"));
        assert_eq!((j.ty.as_deref(), j.count), (Some("string[]"), Some(1)));
        // Sur la déclaration même.
        assert_eq!(found(hover(Language::Php, src, "int $limit")).kind, Kind::Parameter);
    }

    #[test]
    fn truncation() {
        // Une longue chaîne : ses premières lignes, puis « … ».
        let long: String = (0..30).map(|i| format!("ligne {i}\n")).collect();
        let src = format!("<?php\n$s = <<<TXT\n{long}TXT;\necho $s;\n");
        let i = found(hover(Language::Php, &src, "echo $s"));
        let v = i.value.unwrap();
        assert!(v.code.lines().count() <= MAX_LINES && v.code.ends_with('…'), "{}", v.code);
        // Un élément de tableau très long tient sur une ligne, coupé.
        let big = format!("'{}'", "x".repeat(300));
        let items: Vec<String> = (0..20).map(|_| big.clone()).collect();
        let src = format!("<?php\n$a = [{}];\necho $a;\n", items.join(", "));
        let v = found(hover(Language::Php, &src, "echo $a")).value.unwrap();
        assert_eq!(v.more, 20 - SHOWN);
        assert!(v.code.lines().skip(1).all(|l| l.chars().count() <= ELEM_CHARS + 6), "{}", v.code);
        assert!(v.short.chars().count() <= SHORT_CHARS + 4);
        // Courte : rendue telle quelle, sans l'indentation du fichier.
        assert_eq!(dedent("[\n            1,\n        ]"), "[\n    1,\n]");
    }

    #[test]
    fn javascript_and_python() {
        let js = "const COLORS = ['red', 'green'];\nfunction f(n = 3) {\n  let x = { a: 1 };\n  return COLORS[n] + x.a + n;\n}\n";
        let i = found(hover(Language::JavaScript, js, "return COLORS"));
        assert_eq!((i.ty.as_deref(), i.count), (Some("array"), Some(2)));
        assert_eq!(found(hover(Language::JavaScript, js, "+ x")).ty.as_deref(), Some("object"));
        assert_eq!(found(hover(Language::JavaScript, js, "+ n")).value.map(|v| v.code), Some("3".to_string()));
        let py = "LIMITS = {'a': 1}\ndef f(n: int = 2):\n    return LIMITS['a'] + n\n";
        let p = found(hover(Language::Python, py, "return LIMITS"));
        assert_eq!((p.ty.as_deref(), p.count), (Some("dict"), Some(1)));
        let q = found(hover(Language::Python, py, "+ n"));
        assert_eq!((q.kind, q.ty.as_deref()), (Kind::Parameter, Some("int")));
    }
}
