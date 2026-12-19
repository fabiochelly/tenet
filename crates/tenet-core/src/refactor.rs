//! Refactorisations à la IntelliJ : extraire une variable, une constante, une méthode ;
//! intégrer une variable ou une méthode (`inline`) ; changer une signature (déclaration et
//! appels) ; déplacer une classe dans son fichier ; suppression sûre (`safedelete`) ; monter,
//! descendre des membres, extraire une interface (`members`). PHP d'abord, JavaScript / TypeScript et Python quand c'est la même chose.
//! Tout se calcule sur l'arbre Tree-sitter, en octets, et rend des remplacements comme les
//! actions d'Alt-Entrée ; l'application les convertit et les annule d'un coup (Ctrl-Z).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use tree_sitter::Node;

use crate::intentions::Intention;
use crate::language::Language;

pub use tree_sitter::Tree;

pub type Edits = Vec<(Range<usize>, String)>;

/// L'arbre d'un texte qui n'est pas dans un onglet (autres fichiers du projet).
pub fn parse(lang: Language, text: &str) -> Option<Tree> {
    if lang == Language::Yaml && crate::syntax::yaml_text_too_deep(text) {
        return None;
    }
    let mut p = tree_sitter::Parser::new();
    p.set_language(&crate::syntax::ts_language(lang)?).ok()?;
    p.parse(text, None)
}

/// Un refus, en français (clé de traduction).
pub type Res<T> = Result<T, &'static str>;

// ------------------------------------------------------------------ outils communs

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fam {
    Php,
    Js,
    Py,
}

fn fam(lang: Language) -> Option<Fam> {
    match lang {
        Language::Php => Some(Fam::Php),
        Language::JavaScript | Language::TypeScript | Language::Tsx => Some(Fam::Js),
        Language::Python => Some(Fam::Py),
        _ => None,
    }
}

/// Le langage se prête-t-il aux refactorisations ?
pub fn supported(lang: Language) -> bool {
    fam(lang).is_some()
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

fn slice(src: &[u8], r: Range<usize>) -> &str {
    std::str::from_utf8(&src[r]).unwrap_or("")
}

fn named_children<'a>(n: Node<'a>) -> Vec<Node<'a>> {
    let mut c = n.walk();
    n.named_children(&mut c).filter(|c| c.kind() != "comment").collect()
}

fn line_start(src: &[u8], byte: usize) -> usize {
    src[..byte].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
}

fn line_end(src: &[u8], byte: usize) -> usize {
    src[byte..].iter().position(|&b| b == b'\n').map_or(src.len(), |i| byte + i)
}

/// Indentation de la ligne qui contient `byte`.
fn indent_at(src: &[u8], byte: usize) -> String {
    let s = line_start(src, byte);
    src[s..].iter().take_while(|&&b| b == b' ' || b == b'\t').map(|&b| b as char).collect()
}

/// Seuls des blancs entre le début de la ligne et `byte` ?
fn starts_line(src: &[u8], byte: usize) -> bool {
    src[line_start(src, byte)..byte].iter().all(|&b| b == b' ' || b == b'\t')
}

/// L'unité d'indentation du fichier : tabulation, ou le plus petit retrait en espaces.
fn indent_unit(src: &[u8]) -> String {
    let mut min = usize::MAX;
    for line in src.split(|&b| b == b'\n') {
        if line.first() == Some(&b'\t') {
            return "\t".into();
        }
        let n = line.iter().take_while(|&&b| b == b' ').count();
        if n > 0 && n < line.len() && line[n] != b'*' {
            min = min.min(n);
        }
    }
    if (2..=8).contains(&min) { " ".repeat(min) } else { "    ".into() }
}

/// Applique des remplacements (en octets) à un texte.
pub fn apply(src: &str, edits: &[(Range<usize>, String)]) -> String {
    let mut sorted: Vec<&(Range<usize>, String)> = edits.iter().collect();
    sorted.sort_by_key(|e| e.0.start);
    let mut out = src.to_string();
    for (r, t) in sorted.iter().rev() {
        out.replace_range(r.clone(), t);
    }
    out
}

fn intention(title: &'static str, mut edits: Edits, caret: Option<(Range<usize>, usize)>) -> Intention {
    edits.sort_by_key(|e| e.0.start);
    // Curseur : dans le texte du remplacement qui porte cette plage.
    let caret = caret.and_then(|(r, off)| edits.iter().position(|e| e.0 == r).map(|i| (i, off)));
    Intention { title, edits, caret }
}

/// Le plus petit nœud nommé qui couvre la plage.
fn node_at<'a>(root: Node<'a>, r: Range<usize>) -> Option<Node<'a>> {
    root.named_descendant_for_byte_range(r.start, r.end)
}

fn ancestors(n: Node) -> impl Iterator<Item = Node> {
    std::iter::successors(Some(n), |x| x.parent())
}

/// `n` et ses ancêtres, calculés d'un coup depuis la racine : `ancestors` (un `parent` par pas)
/// est quadratique quand il faut remonter loin dans un arbre profond.
fn ancestors_in<'a>(root: Node<'a>, n: Node<'a>) -> impl Iterator<Item = Node<'a>> {
    crate::syntax::ancestors(root, n).into_iter()
}

fn is_function(f: Fam, kind: &str) -> bool {
    match f {
        Fam::Php => matches!(kind, "function_definition" | "method_declaration" | "anonymous_function" | "arrow_function"),
        Fam::Js => matches!(kind, "function_declaration" | "function_expression" | "arrow_function" | "method_definition" | "generator_function_declaration" | "generator_function" | "function"),
        Fam::Py => matches!(kind, "function_definition" | "lambda"),
    }
}

fn is_block(f: Fam, kind: &str) -> bool {
    match f {
        Fam::Php => matches!(kind, "program" | "compound_statement" | "colon_block" | "case_statement" | "default_statement"),
        Fam::Js => matches!(kind, "program" | "statement_block" | "switch_case" | "switch_default" | "class_static_block"),
        Fam::Py => matches!(kind, "module" | "block"),
    }
}

fn is_expression(f: Fam, kind: &str) -> bool {
    match f {
        Fam::Php => matches!(
            kind,
            "binary_expression"
                | "unary_op_expression"
                | "function_call_expression"
                | "member_call_expression"
                | "nullsafe_member_call_expression"
                | "scoped_call_expression"
                | "member_access_expression"
                | "nullsafe_member_access_expression"
                | "scoped_property_access_expression"
                | "class_constant_access_expression"
                | "subscript_expression"
                | "conditional_expression"
                | "object_creation_expression"
                | "array_creation_expression"
                | "string"
                | "encapsed_string"
                | "integer"
                | "float"
                | "boolean"
                | "cast_expression"
                | "match_expression"
                | "anonymous_function"
                | "arrow_function"
                | "heredoc"
                | "nowdoc"
                | "clone_expression"
                | "error_suppression_expression"
        ),
        Fam::Js => matches!(
            kind,
            "binary_expression"
                | "unary_expression"
                | "call_expression"
                | "member_expression"
                | "subscript_expression"
                | "ternary_expression"
                | "new_expression"
                | "array"
                | "object"
                | "string"
                | "template_string"
                | "number"
                | "true"
                | "false"
                | "arrow_function"
                | "function_expression"
                | "await_expression"
                | "regex"
                | "as_expression"
        ),
        Fam::Py => matches!(
            kind,
            "binary_operator"
                | "boolean_operator"
                | "comparison_operator"
                | "not_operator"
                | "unary_operator"
                | "call"
                | "attribute"
                | "subscript"
                | "conditional_expression"
                | "list"
                | "dictionary"
                | "set"
                | "string"
                | "concatenated_string"
                | "integer"
                | "float"
                | "true"
                | "false"
                | "lambda"
                | "list_comprehension"
                | "dictionary_comprehension"
                | "set_comprehension"
                | "generator_expression"
                | "await"
        ),
    }
}

fn field_is(parent: Node, field: &str, n: Node) -> bool {
    parent.child_by_field_name(field).is_some_and(|c| c.id() == n.id())
}

/// L'expression peut-elle être extraite (pas l'appelé d'un appel, pas une cible d'affectation) ?
fn extractable(f: Fam, n: Node) -> bool {
    if !is_expression(f, n.kind()) {
        return false;
    }
    let Some(p) = n.parent() else { return false };
    match f {
        Fam::Php => !(matches!(p.kind(), "assignment_expression" | "augmented_assignment_expression" | "reference_assignment_expression") && field_is(p, "left", n)) && p.kind() != "string",
        Fam::Js => !(p.kind() == "call_expression" && field_is(p, "function", n)) && !(matches!(p.kind(), "assignment_expression" | "augmented_assignment_expression") && field_is(p, "left", n)) && p.kind() != "template_string",
        Fam::Py => !(p.kind() == "call" && field_is(p, "function", n)) && !(matches!(p.kind(), "assignment" | "augmented_assignment") && field_is(p, "left", n)) && p.kind() != "concatenated_string",
    }
}

/// La fonction (ou le programme) qui porte les variables autour de `n`.
fn scope_of<'a>(f: Fam, n: Node<'a>) -> Node<'a> {
    let mut x = n.parent();
    while let Some(p) = x {
        // Une fonction fléchée PHP voit les variables de sa fonction englobante.
        if is_function(f, p.kind()) && !(f == Fam::Php && p.kind() == "arrow_function") {
            return p;
        }
        if p.parent().is_none() {
            return p;
        }
        x = p.parent();
    }
    n
}

/// La classe englobante (son nœud) d'un nœud.
fn class_of<'a>(f: Fam, n: Node<'a>) -> Option<Node<'a>> {
    ancestors(n).find(|a| match f {
        Fam::Php => matches!(a.kind(), "class_declaration" | "trait_declaration" | "enum_declaration" | "interface_declaration"),
        Fam::Js => matches!(a.kind(), "class_declaration" | "class"),
        Fam::Py => a.kind() == "class_definition",
    })
}

// ------------------------------------------------------------------ variables

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Access {
    Read,
    Write,
    /// `.=`, `+=`, `++` : lue puis écrite.
    ReadWrite,
    /// Paramètre, variable de foreach, de catch, déclaration JS…
    Declare,
}

#[derive(Clone, Copy, Debug)]
struct Occ<'a> {
    node: Node<'a>,
    access: Access,
}

impl Occ<'_> {
    /// Le moment où l'accès a lieu : une affectation écrit après avoir évalué sa valeur.
    fn when(&self) -> usize {
        if matches!(self.access, Access::Write | Access::Declare) {
            let mut n = self.node;
            while let Some(p) = n.parent() {
                if matches!(p.kind(), "assignment_expression" | "assignment" | "variable_declarator" | "reference_assignment_expression") {
                    return p.end_byte();
                }
                if matches!(p.kind(), "list_literal" | "array_creation_expression" | "array_element_initializer" | "array_pattern" | "object_pattern" | "pattern_list" | "tuple_pattern" | "list_pattern" | "by_ref" | "pair_pattern" | "shorthand_property_identifier_pattern") {
                    n = p;
                    continue;
                }
                break;
            }
        }
        self.node.start_byte()
    }
}

const SUPERGLOBALS: &[&str] = &["$this", "$_GET", "$_POST", "$_REQUEST", "$_SERVER", "$_SESSION", "$_COOKIE", "$_FILES", "$_ENV", "$GLOBALS", "$http_response_header", "$argv", "$argc"];

fn php_access(n: Node) -> Option<Access> {
    let p = n.parent()?;
    Some(match p.kind() {
        "assignment_expression" | "reference_assignment_expression" if field_is(p, "left", n) => Access::Write,
        "augmented_assignment_expression" if field_is(p, "left", n) => Access::ReadWrite,
        "update_expression" => Access::ReadWrite,
        "simple_parameter" | "variadic_parameter" | "property_promotion_parameter" | "catch_clause" | "global_declaration" | "static_variable_declaration" => Access::Declare,
        "scoped_property_access_expression" if field_is(p, "name", n) => return None,
        "pair" if p.parent().is_some_and(|g| g.kind() == "foreach_statement") => Access::Declare,
        "foreach_statement" => {
            if p.named_child(0).is_some_and(|c| c.id() == n.id()) {
                Access::Read
            } else {
                Access::Declare
            }
        }
        "by_ref" => {
            if p.parent().is_some_and(|g| g.kind() == "anonymous_function_use_clause") {
                Access::ReadWrite
            } else {
                php_access(p)?
            }
        }
        "array_element_initializer" | "list_literal" => {
            let mut up = p;
            while let Some(q) = up.parent() {
                if q.kind() == "assignment_expression" {
                    return Some(if q.child_by_field_name("left").is_some_and(|l| l.byte_range().contains(&n.start_byte())) { Access::Write } else { Access::Read });
                }
                if q.kind() == "foreach_statement" {
                    return Some(Access::Declare);
                }
                if !matches!(q.kind(), "array_element_initializer" | "array_creation_expression" | "list_literal" | "pair") {
                    break;
                }
                up = q;
            }
            Access::Read
        }
        _ => Access::Read,
    })
}

fn js_access(n: Node) -> Option<Access> {
    let p = n.parent()?;
    Some(match p.kind() {
        "variable_declarator" if field_is(p, "name", n) => Access::Declare,
        "assignment_expression" if field_is(p, "left", n) => Access::Write,
        "augmented_assignment_expression" if field_is(p, "left", n) => Access::ReadWrite,
        "update_expression" => Access::ReadWrite,
        "formal_parameters" | "rest_pattern" | "required_parameter" | "optional_parameter" => Access::Declare,
        "assignment_pattern" if field_is(p, "left", n) => Access::Declare,
        "catch_clause" | "import_specifier" | "import_clause" | "namespace_import" | "function_declaration" | "class_declaration" | "generator_function_declaration" => Access::Declare,
        "for_in_statement" if field_is(p, "left", n) => Access::Write,
        "array_pattern" | "object_pattern" | "pair_pattern" => {
            // Déstructuration : déclarée (const [a, b] = …) ou affectée ([a, b] = …).
            let mut up = p;
            while let Some(q) = up.parent() {
                match q.kind() {
                    "variable_declarator" | "formal_parameters" | "for_in_statement" => return Some(Access::Declare),
                    "assignment_expression" => return Some(Access::Write),
                    "array_pattern" | "object_pattern" | "pair_pattern" | "assignment_pattern" | "rest_pattern" => up = q,
                    _ => break,
                }
            }
            Access::Read
        }
        "member_expression" if field_is(p, "property", n) => return None,
        _ => Access::Read,
    })
}

fn py_access(n: Node) -> Option<Access> {
    let p = n.parent()?;
    Some(match p.kind() {
        "assignment" if field_is(p, "left", n) => Access::Write,
        "augmented_assignment" if field_is(p, "left", n) => Access::ReadWrite,
        "for_statement" | "for_in_clause" if field_is(p, "left", n) => Access::Write,
        "attribute" if field_is(p, "attribute", n) => return None,
        "keyword_argument" if field_is(p, "name", n) => return None,
        "parameters" | "lambda_parameters" | "list_splat_pattern" | "dictionary_splat_pattern" | "typed_parameter" => Access::Declare,
        "default_parameter" | "typed_default_parameter" if field_is(p, "name", n) => Access::Declare,
        "function_definition" | "class_definition" if field_is(p, "name", n) => Access::Declare,
        "global_statement" | "nonlocal_statement" | "aliased_import" | "dotted_name" | "as_pattern_target" => Access::Declare,
        "pattern_list" | "tuple_pattern" | "list_pattern" => {
            let mut up = p;
            while let Some(q) = up.parent() {
                match q.kind() {
                    "assignment" | "for_statement" | "for_in_clause" => return Some(Access::Write),
                    "pattern_list" | "tuple_pattern" | "list_pattern" => up = q,
                    _ => break,
                }
            }
            Access::Read
        }
        _ => Access::Read,
    })
}

/// Le nom d'une variable si `n` en est une (`$x` en PHP, un identifiant ailleurs).
fn var_name<'a>(f: Fam, n: Node, src: &'a [u8]) -> Option<&'a str> {
    match f {
        Fam::Php if n.kind() == "variable_name" => Some(text(n, src)),
        Fam::Js if matches!(n.kind(), "identifier" | "shorthand_property_identifier" | "shorthand_property_identifier_pattern") => Some(text(n, src)),
        Fam::Py if n.kind() == "identifier" => Some(text(n, src)),
        _ => None,
    }
}

fn access(f: Fam, n: Node) -> Option<Access> {
    match f {
        Fam::Php => php_access(n),
        Fam::Js => match n.kind() {
            "shorthand_property_identifier" => Some(Access::Read),
            "shorthand_property_identifier_pattern" => js_access(n).or(Some(Access::Declare)).map(|a| if a == Access::Read { Access::Declare } else { a }),
            _ => js_access(n),
        },
        Fam::Py => py_access(n),
    }
}

/// Les occurrences de variables d'une portée (sans celles des fonctions imbriquées en PHP,
/// où une closure ne voit que son `use`), par nom.
fn variables<'a>(f: Fam, scope: Node<'a>, src: &'a [u8]) -> HashMap<&'a str, Vec<Occ<'a>>> {
    let mut out: HashMap<&'a str, Vec<Occ<'a>>> = HashMap::new();
    let mut stack: Vec<Node<'a>> = Vec::new();
    let mut c = scope.walk();
    for ch in scope.children(&mut c) {
        stack.push(ch);
    }
    while let Some(n) = stack.pop() {
        if f == Fam::Php {
            match n.kind() {
                "function_definition" | "method_declaration" | "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" => continue,
                "anonymous_function" => {
                    let mut c = n.walk();
                    for ch in n.named_children(&mut c) {
                        if ch.kind() == "anonymous_function_use_clause" {
                            stack.push(ch);
                        }
                    }
                    continue;
                }
                _ => {}
            }
        }
        if f == Fam::Py && n.kind() == "class_definition" && n.id() != scope.id() {
            continue;
        }
        if let Some(name) = var_name(f, n, src) {
            let skip = (f == Fam::Php && SUPERGLOBALS.contains(&name)) || (f == Fam::Py && name == "self");
            if !skip && let Some(a) = access(f, n) {
                out.entry(name).or_default().push(Occ { node: n, access: a });
            }
        }
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            stack.push(ch);
        }
    }
    for v in out.values_mut() {
        v.sort_by_key(|o| o.node.start_byte());
    }
    out
}

/// Un nom libre dans la portée : `base`, sinon `base2`, `base3`…
fn free_name(base: &str, taken: &dyn Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base}{i}")).find(|n| !taken(n)).unwrap()
}

// ------------------------------------------------------------------ noms suggérés

fn words(s: &str) -> Vec<String> {
    // Découpe camelCase, snake_case et le texte libre en mots minuscules.
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if c.is_uppercase() && prev_lower && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
            cur.extend(c.to_lowercase());
        } else {
            prev_lower = false;
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn camel(ws: &[String]) -> String {
    let mut o = String::new();
    for (i, w) in ws.iter().enumerate() {
        if i == 0 {
            o.push_str(w);
        } else {
            let mut c = w.chars();
            if let Some(f) = c.next() {
                o.extend(f.to_uppercase());
                o.push_str(c.as_str());
            }
        }
    }
    o
}

/// Nom d'une variable tiré d'un nom de fonction : `getUser` → user, `get_user_name` → user_name.
fn from_callee(name: &str, f: Fam) -> String {
    let ws = words(name);
    let ws: Vec<String> = if ws.len() > 1 && matches!(ws[0].as_str(), "get" | "fetch" | "load" | "find" | "read" | "compute" | "build" | "create" | "make" | "to") { ws[1..].to_vec() } else { ws };
    if ws.is_empty() {
        return String::new();
    }
    if f == Fam::Py || name.contains('_') { ws.join("_") } else { camel(&ws) }
}

fn last_ident(s: &str) -> &str {
    let s = s.trim_end_matches(|c: char| !(c.is_alphanumeric() || c == '_'));
    let start = s.rfind(|c: char| !(c.is_alphanumeric() || c == '_')).map_or(0, |i| i + 1);
    &s[start..]
}

/// Nom suggéré (sans `$`) pour une expression.
fn suggest_base(f: Fam, n: Node, src: &[u8]) -> String {
    // Les enveloppes (parenthèses, `(int)`, `$a[0]`) se traversent sans récursion :
    // `$a[0][0][0]…` sur des milliers de niveaux ferait déborder la pile. Le nom vient de
    // l'expression intérieure, comme le faisait l'appel récursif.
    // `checked` : une enveloppe autre que des parenthèses vérifie le nom (vide → « value »).
    let mut n = n;
    let mut checked = false;
    loop {
        let inner = match n.kind() {
            "parenthesized_expression" => n.named_child(0),
            "subscript_expression" | "subscript" if subscript_key(f, n, src).is_none() => {
                checked = true;
                n.named_child(0)
            }
            "cast_expression" => {
                checked = true;
                n.child_by_field_name("value")
            }
            _ => break,
        };
        match inner {
            Some(c) => n = c,
            None => return if checked { "value".into() } else { String::new() },
        }
    }
    let field = |name: &str| n.child_by_field_name(name).map(|c| text(c, src).to_string());
    let name = match n.kind() {
        "function_call_expression" => field("function").map(|s| from_callee(last_ident(&s), f)),
        "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" | "member_access_expression" | "nullsafe_member_access_expression" | "scoped_property_access_expression" => field("name").map(|s| from_callee(s.trim_start_matches('$'), f)),
        "class_constant_access_expression" => n.named_child(1).map(|c| words(text(c, src)).join("_")),
        "call_expression" | "call" => field("function").map(|s| from_callee(last_ident(&s), f)),
        "member_expression" => field("property").map(|s| from_callee(&s, f)),
        "attribute" => field("attribute").map(|s| from_callee(&s, f)),
        "subscript_expression" | "subscript" => subscript_key(f, n, src),
        "object_creation_expression" | "new_expression" => {
            let class = n.named_children(&mut n.walk()).find(|c| matches!(c.kind(), "name" | "qualified_name" | "identifier" | "member_expression")).map(|c| text(c, src).to_string());
            class.map(|c| camel(&words(last_ident(&c))))
        }
        "string" | "encapsed_string" => {
            let ws = words(text(n, src));
            let ws: Vec<String> = ws.into_iter().filter(|w| w.chars().next().is_some_and(char::is_alphabetic)).take(3).collect();
            Some(if ws.is_empty() || ws.iter().map(String::len).sum::<usize>() > 24 { "str".into() } else if f == Fam::Py { ws.join("_") } else { camel(&ws) })
        }
        "integer" | "float" | "number" => Some("number".into()),
        "boolean" | "true" | "false" | "comparison_operator" | "boolean_operator" | "not_operator" => Some(if f == Fam::Py { "is_ok" } else { "isOk" }.into()),
        "binary_expression" if n.child_by_field_name("operator").is_some_and(|o| matches!(text(o, src), "==" | "===" | "!=" | "!==" | "<" | ">" | "<=" | ">=" | "&&" | "||" | "and" | "or" | "instanceof")) => Some(if f == Fam::Py { "is_ok" } else { "isOk" }.into()),
        "array_creation_expression" | "array" | "list" => Some("items".into()),
        "dictionary" | "object" => Some(if f == Fam::Js { "options" } else { "data" }.into()),
        "anonymous_function" | "arrow_function" | "function_expression" | "lambda" => Some("callback".into()),
        "variable_name" | "identifier" => Some(text(n, src).trim_start_matches('$').to_string()),
        _ => None,
    };
    let name = name.unwrap_or_default();
    let ok = name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && name.chars().all(|c| c.is_alphanumeric() || c == '_');
    if ok { name } else { "value".into() }
}

/// Le nom tiré de la clé littérale d'un accès (`$row['user_id']` → userId), s'il y en a une.
fn subscript_key(f: Fam, n: Node, src: &[u8]) -> Option<String> {
    let idx = n.child_by_field_name("index").or_else(|| n.child_by_field_name("subscript")).or_else(|| n.named_child(1));
    let ws = idx.map(|i| text(i, src)).filter(|k| k.starts_with(['\'', '"'])).map(|k| words(k)).filter(|w| !w.is_empty())?;
    Some(if f == Fam::Py { ws.join("_") } else { camel(&ws) })
}

fn is_keyword(f: Fam, name: &str) -> bool {
    match f {
        Fam::Php => false,
        Fam::Js => matches!(name, "new" | "class" | "function" | "default" | "delete" | "this" | "var" | "let" | "const" | "return" | "if" | "for" | "in" | "of" | "do" | "while" | "switch" | "case" | "typeof" | "void" | "with" | "yield"),
        Fam::Py => matches!(name, "list" | "dict" | "str" | "id" | "type" | "len" | "class" | "def" | "in" | "is" | "not" | "and" | "or" | "if" | "for" | "from" | "import" | "lambda" | "return" | "with" | "pass" | "global" | "print"),
    }
}

// ------------------------------------------------------------------ extraire une variable

/// Une expression à extraire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub range: Range<usize>,
    /// Le texte, sur une ligne et abrégé, pour le choix.
    pub label: String,
}

fn label(s: &str) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 70 { one.chars().take(68).collect::<String>() + "…" } else { one }
}

/// L'expression exactement sélectionnée (aux blancs près) ; `statement` : une instruction
/// sélectionnée avec son `;` donne son expression.
fn exact_expression<'a>(f: Fam, root: Node<'a>, src: &[u8], sel: Range<usize>, statement: bool) -> Option<Node<'a>> {
    let s = slice(src, sel.clone());
    let a = sel.start + (s.len() - s.trim_start().len());
    let b = sel.end - (s.len() - s.trim_end().len());
    if a >= b {
        return None;
    }
    let n = node_at(root, a..b)?;
    let same: Vec<Node> = ancestors_in(root, n).take_while(|x| x.byte_range() == (a..b)).collect();
    if let Some(e) = same.iter().rev().find(|x| extractable(f, **x)) {
        return Some(*e);
    }
    // (a + b) sélectionné avec ses parenthèses : l'expression dedans (les parenthèses restent).
    if let Some(inner) = same.iter().find(|x| x.kind() == "parenthesized_expression").and_then(|p| p.named_child(0)).filter(|e| extractable(f, *e)) {
        return Some(inner);
    }
    if statement && let Some(st) = same.iter().find(|x| x.kind() == "expression_statement") {
        return st.named_child(0).filter(|e| extractable(f, *e));
    }
    None
}

/// Les expressions à extraire : celle de la sélection, ou celles qui entourent le curseur,
/// de la plus petite à la plus grande (jusqu'à l'instruction).
pub fn expression_candidates(lang: Language, root: Node, src: &[u8], sel: Range<usize>) -> Vec<Candidate> {
    let Some(f) = fam(lang) else { return Vec::new() };
    let mk = |n: Node| Candidate { range: n.byte_range(), label: label(text(n, src)) };
    if sel.start != sel.end {
        return exact_expression(f, root, src, sel, true).map(mk).into_iter().collect();
    }
    let pos = sel.start;
    let mut out: Vec<Candidate> = Vec::new();
    for p in [pos, pos.saturating_sub(1)] {
        let Some(start) = root.descendant_for_byte_range(p, p) else { continue };
        for n in ancestors_in(root, start) {
            if is_block(f, n.kind()) || is_function(f, n.kind()) && !extractable(f, n) {
                break;
            }
            if n.parent().is_some_and(|p| is_block(f, p.kind())) {
                break;
            }
            if extractable(f, n) && !out.iter().any(|c| c.range == n.byte_range()) {
                out.push(mk(n));
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out.sort_by_key(|c| c.range.len());
    out
}

/// L'instruction (enfant d'un bloc) qui contient `n`, et le bloc.
fn statement_of<'a>(f: Fam, n: Node<'a>) -> Option<(Node<'a>, Node<'a>)> {
    let mut x = n;
    while let Some(p) = x.parent() {
        if is_block(f, p.kind()) {
            return Some((x, p));
        }
        if is_function(f, p.kind()) && f == Fam::Js && p.kind() == "arrow_function" {
            return None;
        }
        x = p;
    }
    None
}

/// Le chemin de `n` à l'instruction `stmt` passe-t-il par un endroit où l'expression ne peut
/// pas être évaluée plus tôt (condition de boucle, corps sans accolades, fonction fléchée…) ?
fn hoist_problem(f: Fam, n: Node, stmt: Node) -> Option<&'static str> {
    let mut x = n;
    while x.id() != stmt.id() {
        let Some(p) = x.parent() else { break };
        let k = p.kind();
        if (f == Fam::Php && k == "arrow_function") || (f == Fam::Js && k == "arrow_function" && field_is(p, "body", x)) || (f == Fam::Py && k == "lambda") {
            return Some("L'expression est dans une fonction fléchée");
        }
        if matches!(k, "while_statement" | "do_statement" | "for_statement") && !(f == Fam::Py && k == "for_statement" && field_is(p, "right", x)) {
            return Some("L'expression est dans une condition de boucle");
        }
        if matches!(k, "else_if_clause" | "elif_clause" | "else_clause") {
            return Some("L'expression est dans un elseif");
        }
        if k == "if_statement" && !field_is(p, "condition", x) {
            return Some("Ajoutez des accolades au if d'abord");
        }
        if matches!(k, "list_comprehension" | "dictionary_comprehension" | "set_comprehension" | "generator_expression") {
            return Some("L'expression est dans une compréhension");
        }
        x = p;
    }
    None
}

/// Les occurrences d'une expression (même texte, même type) dans sa portée.
fn same_expressions<'a>(f: Fam, root: Node<'a>, src: &[u8], expr: Range<usize>) -> Vec<Node<'a>> {
    let Some(target) = node_at(root, expr.clone()).and_then(|n| ancestors_in(root, n).find(|a| a.byte_range() == expr && extractable(f, *a))) else { return Vec::new() };
    let scope = scope_of(f, target);
    let want = text(target, src);
    let mut out = Vec::new();
    let mut stack = vec![scope];
    while let Some(n) = stack.pop() {
        if n.id() != scope.id() && is_function(f, n.kind()) && !(f == Fam::Php && n.kind() == "arrow_function") && !n.byte_range().contains(&target.start_byte()) {
            continue;
        }
        if n.kind() == target.kind() && n.byte_range().len() == want.len() && text(n, src) == want && extractable(f, n) {
            out.push(n);
            continue;
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push(ch);
        }
    }
    out.sort_by_key(|n| n.start_byte());
    // Comme IntelliJ : seules les occurrences qui valent la même chose que la sélection, sans
    // affectation d'une de ses variables entre elles (`$a[$i]` avant et après `$i++`).
    let vars = variables(f, scope, src);
    let changes: Vec<usize> = vars
        .values()
        .filter(|list| list.iter().any(|o| target.byte_range().contains(&o.node.start_byte())))
        .flat_map(|list| list.iter().filter(|o| o.access != Access::Read).map(|o| o.when()))
        .collect();
    let here = target.start_byte();
    out.retain(|o| {
        let (a, b) = (o.start_byte().min(here), o.start_byte().max(here));
        !changes.iter().any(|&w| a < w && w <= b)
    });
    out
}

/// Nombre d'occurrences de l'expression dans sa fonction (pour « remplacer les N »).
pub fn count_occurrences(lang: Language, root: Node, src: &[u8], expr: Range<usize>) -> usize {
    fam(lang).map_or(0, |f| same_expressions(f, root, src, expr).len())
}

/// Le nom suggéré pour la variable (avec `$` en PHP), libre dans la portée.
pub fn suggest_variable(lang: Language, root: Node, src: &[u8], expr: Range<usize>) -> String {
    let Some(f) = fam(lang) else { return String::new() };
    let Some(n) = node_at(root, expr.clone()).and_then(|n| ancestors_in(root, n).find(|a| a.byte_range() == expr)) else { return String::new() };
    let mut base = suggest_base(f, n, src);
    if is_keyword(f, &base) {
        base = format!("{base}_value");
    }
    let vars = variables(f, scope_of(f, n), src);
    let prefix = if f == Fam::Php { "$" } else { "" };
    let name = free_name(&base, &|b: &str| vars.contains_key(format!("{prefix}{b}").as_str()));
    format!("{prefix}{name}")
}

fn valid_identifier(f: Fam, name: &str) -> bool {
    let n = if f == Fam::Php { name.strip_prefix('$').unwrap_or("") } else { name };
    n.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_' || (f == Fam::Js && c == '$')) && n.chars().all(|c| c.is_alphanumeric() || c == '_' || (f == Fam::Js && c == '$'))
}

/// Extrait l'expression `expr` dans une variable `name`, déclarée juste avant l'instruction ;
/// `all` : remplace aussi les autres occurrences de la fonction.
pub fn extract_variable(lang: Language, root: Node, src: &[u8], expr: Range<usize>, name: &str, all: bool) -> Res<Intention> {
    let f = fam(lang).ok_or("Langage non pris en charge")?;
    let mut name = name.trim().to_string();
    if f == Fam::Php && !name.starts_with('$') {
        name.insert(0, '$');
    }
    if !valid_identifier(f, &name) {
        return Err("Nom invalide");
    }
    let target = node_at(root, expr.clone()).and_then(|n| ancestors_in(root, n).find(|a| a.byte_range() == expr && extractable(f, *a))).ok_or("Sélectionnez une expression")?;
    let occurrences = if all { same_expressions(f, root, src, expr.clone()) } else { vec![target] };
    let occurrences = if occurrences.is_empty() { vec![target] } else { occurrences };
    // L'instruction avant laquelle déclarer : dans le bloc commun à toutes les occurrences.
    let (stmt, _) = statement_of(f, target).ok_or("Pas d'instruction où déclarer la variable")?;
    let anchor = if occurrences.len() == 1 {
        if let Some(p) = hoist_problem(f, target, stmt) {
            return Err(p);
        }
        stmt
    } else {
        let chains: Vec<Vec<(Node, Node)>> = occurrences
            .iter()
            .map(|o| {
                let mut v = Vec::new();
                let mut x = *o;
                while let Some((s, b)) = statement_of(f, x) {
                    v.push((s, b));
                    x = b;
                    if is_function(f, b.parent().map_or("", |p| p.kind())) {
                        break;
                    }
                }
                v
            })
            .collect();
        let first = &chains[0];
        let common = first.iter().find(|(_, b)| chains.iter().all(|c| c.iter().any(|(_, b2)| b2.id() == b.id()))).ok_or("Pas d'instruction où déclarer la variable")?;
        let anchor = chains.iter().filter_map(|c| c.iter().find(|(_, b)| b.id() == common.1.id()).map(|(s, _)| *s)).min_by_key(|s| s.start_byte()).unwrap();
        for o in &occurrences {
            let mut x = *o;
            while x.id() != anchor.id() && x.byte_range().len() < anchor.byte_range().len() {
                let Some(p) = x.parent() else { break };
                if (f == Fam::Php && p.kind() == "arrow_function") || (f == Fam::Py && p.kind() == "lambda") || (f == Fam::Js && p.kind() == "arrow_function" && field_is(p, "body", x)) {
                    return Err("L'expression est dans une fonction fléchée");
                }
                x = p;
            }
        }
        anchor
    };
    let mut value = text(target, src);
    if target.kind() == "parenthesized_expression" && value.starts_with('(') && value.ends_with(')') {
        value = &value[1..value.len() - 1];
    }
    let indent = indent_at(src, anchor.start_byte());
    let decl = match f {
        Fam::Php => format!("{name} = {value};"),
        Fam::Js => format!("const {name} = {value};"),
        Fam::Py if value.contains('\n') && !py_bracketed(target.kind()) => format!("{name} = ({value})"),
        Fam::Py => format!("{name} = {value}"),
    };
    if f == Fam::Py && !starts_line(src, anchor.start_byte()) {
        return Err("L'instruction n'est pas seule sur sa ligne");
    }
    let sep = if starts_line(src, anchor.start_byte()) { format!("\n{indent}") } else { " ".into() };
    let insert = anchor.start_byte()..anchor.start_byte();
    let mut edits: Edits = vec![(insert.clone(), format!("{decl}{sep}"))];
    for o in &occurrences {
        let mut with = name.clone();
        // Interpolation PHP sans accolades : "{$x}" garde le même sens.
        if f == Fam::Php && o.parent().is_some_and(|p| p.kind() == "encapsed_string") && src.get(o.start_byte().wrapping_sub(1)) != Some(&b'{') {
            with = format!("{{{name}}}");
        }
        edits.push((o.byte_range(), with));
    }
    // Deux remplacements au même endroit (l'occurrence en tête d'instruction) : réunis.
    edits.sort_by_key(|e| (e.0.start, e.0.end));
    let mut merged: Edits = Vec::new();
    for (r, t) in edits {
        if let Some(last) = merged.last_mut()
            && last.0.end == r.start
            && last.0.start == last.0.end
            && r.start == insert.start
        {
            last.0.end = r.end;
            last.1.push_str(&t);
            continue;
        }
        merged.push((r, t));
    }
    let caret_off = match f {
        Fam::Js => 6,
        _ => 0,
    };
    let caret_range = merged[0].0.clone();
    Ok(intention("Extraire une variable…", merged, Some((caret_range, caret_off))))
}

// ------------------------------------------------------------------ extraire une constante

fn is_literal(f: Fam, n: Node, src: &[u8]) -> bool {
    match f {
        Fam::Php => match n.kind() {
            "string" | "integer" | "float" | "boolean" => true,
            "encapsed_string" => !named_children(n).iter().any(|c| !matches!(c.kind(), "string_content" | "string_value" | "escape_sequence")),
            "unary_op_expression" => text(n, src).starts_with('-') && n.named_child(0).is_some_and(|c| matches!(c.kind(), "integer" | "float")),
            _ => false,
        },
        Fam::Js => match n.kind() {
            "string" | "number" | "true" | "false" => true,
            "template_string" => !named_children(n).iter().any(|c| c.kind() == "template_substitution"),
            "unary_expression" => text(n, src).starts_with('-') && n.named_child(0).is_some_and(|c| c.kind() == "number"),
            _ => false,
        },
        Fam::Py => match n.kind() {
            "integer" | "float" | "true" | "false" => true,
            "string" => !named_children(n).iter().any(|c| c.kind() == "interpolation") && !n.parent().is_some_and(|p| p.kind() == "concatenated_string"),
            "unary_operator" => text(n, src).starts_with('-') && n.named_child(0).is_some_and(|c| matches!(c.kind(), "integer" | "float")),
            _ => false,
        },
    }
}

/// Dans une chaîne interpolée (`"$a[0]"`) : rien n'y est remplaçable par une expression.
fn in_string(n: Node) -> bool {
    ancestors(n).skip(1).any(|a| matches!(a.kind(), "encapsed_string" | "heredoc" | "heredoc_body" | "template_string" | "interpolation"))
}

/// Le littéral sélectionné ou sous le curseur.
pub fn literal_at(lang: Language, root: Node, src: &[u8], sel: Range<usize>) -> Option<Range<usize>> {
    let f = fam(lang)?;
    if sel.start != sel.end {
        let s = slice(src, sel.clone());
        let a = sel.start + (s.len() - s.trim_start().len());
        let b = sel.end - (s.len() - s.trim_end().len());
        let n = node_at(root, a..b)?;
        return ancestors_in(root, n).take_while(|x| x.byte_range() == (a..b)).find(|x| is_literal(f, *x, src) && !in_string(*x)).map(|x| x.byte_range());
    }
    for p in [sel.start, sel.start.saturating_sub(1)] {
        if let Some(n) = root.descendant_for_byte_range(p, p)
            && let Some(l) = ancestors_in(root, n).take(4).find(|x| is_literal(f, *x, src))
            && !in_string(l)
        {
            // -1 : le signe avec le nombre.
            let l = l.parent().filter(|p| is_literal(f, *p, src)).unwrap_or(l);
            return Some(l.byte_range());
        }
    }
    None
}

/// Le nom suggéré pour une constante : les mots du texte, en majuscules.
pub fn suggest_constant(lang: Language, root: Node, src: &[u8], lit: Range<usize>) -> String {
    let ws: Vec<String> = words(slice(src, lit.clone())).into_iter().filter(|w| w.chars().next().is_some_and(char::is_alphabetic)).take(4).collect();
    let base = if ws.is_empty() || ws.iter().map(String::len).sum::<usize>() > 30 { "VALUE".to_string() } else { ws.join("_").to_uppercase() };
    let existing = fam(lang).map(|f| constant_names(f, root, src, lit.start)).unwrap_or_default();
    let taken = |n: &str| existing.contains(n);
    if !taken(&base) {
        return base;
    }
    (2..).map(|i| format!("{base}_{i}")).find(|n| !taken(n)).unwrap()
}

/// Les constantes déjà déclarées là où la nouvelle irait.
fn constant_names(f: Fam, root: Node, src: &[u8], at: usize) -> HashSet<String> {
    let mut out = HashSet::new();
    let scope = root.descendant_for_byte_range(at, at).and_then(|n| if f == Fam::Php { class_of(f, n) } else { None }).unwrap_or(root);
    let mut stack = vec![scope];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "const_element" => {
                if let Some(c) = n.named_child(0) {
                    out.insert(text(c, src).to_string());
                }
            }
            "variable_declarator" | "assignment" => {
                if let Some(c) = n.child_by_field_name("name").or_else(|| n.child_by_field_name("left")) {
                    out.insert(text(c, src).to_string());
                }
            }
            "function_call_expression" if n.child_by_field_name("function").is_some_and(|c| text(c, src).eq_ignore_ascii_case("define")) => {
                if let Some(a) = n.child_by_field_name("arguments").and_then(|a| a.named_child(0)) {
                    out.insert(text(a, src).trim_matches(['\'', '"']).to_string());
                }
            }
            _ => {}
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push(ch);
        }
    }
    out
}

/// Les littéraux identiques à `target` dans `scope` (sauf les valeurs d'autres constantes).
fn same_literals<'a>(f: Fam, scope: Node<'a>, src: &[u8], target: Node<'a>) -> Vec<Node<'a>> {
    let value = text(target, src);
    let mut out = Vec::new();
    let mut stack = vec![scope];
    while let Some(n) = stack.pop() {
        if is_literal(f, n, src) && n.kind() == target.kind() && text(n, src) == value {
            if !n.parent().is_some_and(|p| p.kind() == "const_element") && !in_string(n) {
                out.push(n);
            }
            continue;
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push(ch);
        }
    }
    out.sort_by_key(|n| n.start_byte());
    if out.is_empty() {
        out.push(target);
    }
    out
}

/// Nombre d'occurrences du littéral là où la constante serait visible (classe ou fichier).
pub fn count_literals(lang: Language, root: Node, src: &[u8], lit: Range<usize>) -> usize {
    let Some(f) = fam(lang) else { return 0 };
    let Some(target) = node_at(root, lit.clone()).and_then(|n| ancestors_in(root, n).find(|a| a.byte_range() == lit && is_literal(f, *a, src))) else { return 0 };
    let scope = if f == Fam::Php { class_of(f, target).unwrap_or(root) } else { root };
    same_literals(f, scope, src, target).len()
}

/// Extrait le littéral `lit` dans une constante : de classe en PHP dans une classe
/// (`const NOM = …;` et `self::NOM`), sinon en tête de fichier. `all` : remplace aussi les
/// autres occurrences du même littéral (dans la classe, sinon dans le fichier).
pub fn extract_constant(lang: Language, root: Node, src: &[u8], lit: Range<usize>, name: &str, all: bool) -> Res<Intention> {
    let f = fam(lang).ok_or("Langage non pris en charge")?;
    let name = name.trim().to_string();
    let probe = if f == Fam::Php { format!("${name}") } else { name.clone() };
    if !valid_identifier(f, &probe) || name.starts_with('$') {
        return Err("Nom invalide");
    }
    let target = node_at(root, lit.clone()).and_then(|n| ancestors_in(root, n).find(|a| a.byte_range() == lit && is_literal(f, *a, src))).ok_or("Sélectionnez un littéral (chaîne, nombre)")?;
    let value = text(target, src);
    let class = if f == Fam::Php { class_of(f, target) } else { None };
    let scope = class.unwrap_or(root);
    let targets = if all { same_literals(f, scope, src, target) } else { vec![target] };
    let reference = if class.is_some() { format!("self::{name}") } else { name.clone() };
    let mut edits: Edits = targets.iter().map(|t| (t.byte_range(), reference.clone())).collect();
    let (at, decl) = match (f, class) {
        (Fam::Php, Some(c)) => {
            let body = c.child_by_field_name("body").ok_or("Classe sans corps")?;
            let members = named_children(body);
            let mind = members.first().map(|m| indent_at(src, m.start_byte())).unwrap_or_else(|| indent_at(src, c.start_byte()) + &indent_unit(src));
            let line = format!("const {name} = {value};");
            let consts: Vec<&Node> = members.iter().take_while(|m| matches!(m.kind(), "const_declaration" | "use_declaration")).collect();
            match consts.last() {
                Some(last) => (last.end_byte(), format!("\n{mind}{line}")),
                None => {
                    (body.start_byte() + 1, format!("\n{mind}{line}\n"))
                }
            }
        }
        _ => {
            // En tête de fichier : après l'ouverture, les use, les imports et les constantes.
            let top = named_children(root);
            let leading = |n: &Node| -> bool {
                let t = text(*n, src);
                match f {
                    Fam::Php => matches!(n.kind(), "php_tag" | "namespace_use_declaration" | "const_declaration" | "declare_statement") || (n.kind() == "namespace_definition" && n.child_by_field_name("body").is_none()) || (n.kind() == "expression_statement" && (t.starts_with("define(") || t.starts_with("require") || t.starts_with("include"))),
                    Fam::Js => matches!(n.kind(), "import_statement") || (n.kind() == "expression_statement" && t.starts_with(['\'', '"'])) || (n.kind() == "lexical_declaration" && t.starts_with("const") && t.chars().nth(6).is_some_and(|c| c.is_uppercase())),
                    Fam::Py => matches!(n.kind(), "import_statement" | "import_from_statement" | "future_import_statement") || (n.kind() == "expression_statement" && n.named_child(0).is_some_and(|c| c.kind() == "string" || (c.kind() == "assignment" && c.child_by_field_name("left").is_some_and(|l| text(l, src).chars().all(|ch| ch.is_uppercase() || ch == '_' || ch.is_ascii_digit()))))),
                }
            };
            let last = top.iter().take_while(|n| leading(n) && n.end_byte() <= target.start_byte()).last();
            let uses_define = f == Fam::Php && top.iter().any(|n| n.kind() == "expression_statement" && text(*n, src).starts_with("define(")) && !top.iter().any(|n| n.kind() == "const_declaration");
            let line = match f {
                Fam::Php if uses_define => format!("define('{name}', {value});"),
                Fam::Php => format!("const {name} = {value};"),
                Fam::Js => format!("const {name} = {value};"),
                Fam::Py => format!("{name} = {value}"),
            };
            match last {
                Some(l) if l.kind() == "php_tag" => (l.end_byte(), if src[l.end_byte()..].starts_with(b"\n\n") { format!("\n{line}") } else { format!("\n{line}\n") }),
                Some(l) => {
                    // Après un bloc d'imports, une ligne vide sépare.
                    let imports = matches!(l.kind(), "import_statement" | "import_from_statement" | "namespace_use_declaration" | "future_import_statement");
                    (l.end_byte(), if imports { format!("\n\n{line}") } else { format!("\n{line}") })
                }
                None => (0, format!("{line}\n\n")),
            }
        }
    };
    edits.push((at..at, decl));
    let caret = targets.first().map(|t| (t.byte_range(), reference.len()));
    Ok(intention("Extraire une constante…", edits, caret))
}

// ------------------------------------------------------------------ intégrer une variable

/// La variable sous le curseur.
fn variable_at<'a>(f: Fam, root: Node<'a>, src: &[u8], pos: usize) -> Option<Node<'a>> {
    // Le curseur dans le nom, juste avant (`|$x`, début d'une sélection) ou juste après.
    for p in [pos, pos.saturating_sub(1), pos + 1] {
        let Some(n) = root.descendant_for_byte_range(p, p) else { continue };
        let n = if f == Fam::Php && matches!(n.kind(), "name" | "$") && n.parent().is_some_and(|x| x.kind() == "variable_name") { n.parent()? } else { n };
        if var_name(f, n, src).is_some() && access(f, n).is_some() {
            return Some(n);
        }
    }
    None
}

fn atomic(f: Fam, kind: &str) -> bool {
    match f {
        Fam::Php => matches!(
            kind,
            "variable_name" | "member_access_expression" | "nullsafe_member_access_expression" | "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" | "scoped_property_access_expression" | "function_call_expression" | "subscript_expression" | "parenthesized_expression" | "string" | "encapsed_string" | "integer" | "float" | "boolean" | "null" | "array_creation_expression" | "class_constant_access_expression" | "name" | "qualified_name"
        ),
        Fam::Js => matches!(kind, "identifier" | "member_expression" | "call_expression" | "subscript_expression" | "parenthesized_expression" | "string" | "template_string" | "number" | "true" | "false" | "null" | "undefined" | "array" | "this" | "regex"),
        Fam::Py => matches!(kind, "identifier" | "attribute" | "call" | "subscript" | "parenthesized_expression" | "string" | "concatenated_string" | "integer" | "float" | "true" | "false" | "none" | "list" | "dictionary" | "set" | "tuple" | "list_comprehension" | "dictionary_comprehension" | "set_comprehension"),
    }
}

/// L'emplacement accepte-t-il n'importe quelle expression sans parenthèses ?
fn whole_value_context(f: Fam, usage: Node) -> bool {
    let Some(p) = usage.parent() else { return true };
    match f {
        Fam::Php => match p.kind() {
            "argument" | "expression_statement" | "return_statement" | "echo_statement" | "parenthesized_expression" | "array_element_initializer" | "arguments" => true,
            "assignment_expression" | "augmented_assignment_expression" => field_is(p, "right", usage),
            "subscript_expression" => p.named_child(0).is_some_and(|c| c.id() != usage.id()),
            _ => false,
        },
        Fam::Js => match p.kind() {
            "arguments" | "expression_statement" | "return_statement" | "parenthesized_expression" | "array" | "template_substitution" => true,
            "variable_declarator" => field_is(p, "value", usage),
            "assignment_expression" | "augmented_assignment_expression" => field_is(p, "right", usage),
            "pair" => field_is(p, "value", usage),
            "subscript_expression" => field_is(p, "index", usage),
            _ => false,
        },
        Fam::Py => match p.kind() {
            "argument_list" | "expression_statement" | "return_statement" | "parenthesized_expression" | "list" | "set" | "interpolation" => true,
            "assignment" | "augmented_assignment" => field_is(p, "right", usage),
            "pair" | "keyword_argument" => field_is(p, "value", usage),
            "subscript" => field_is(p, "subscript", usage),
            _ => false,
        },
    }
}

/// Une expression Python entre ses propres crochets : elle peut s'étendre sur plusieurs lignes.
fn py_bracketed(kind: &str) -> bool {
    matches!(kind, "call" | "list" | "dictionary" | "set" | "tuple" | "parenthesized_expression" | "subscript" | "list_comprehension" | "dictionary_comprehension" | "set_comprehension" | "generator_expression" | "string")
}

/// `$a[] = …`, `a.b = …`, `a[k] += …` : la valeur de la variable est modifiée.
fn mutated_through(n: Node) -> bool {
    let mut x = n;
    while let Some(p) = x.parent() {
        match p.kind() {
            "subscript_expression" | "member_access_expression" | "nullsafe_member_access_expression" | "subscript" | "attribute" | "member_expression" if p.named_child(0).is_some_and(|c| c.id() == x.id()) => x = p,
            "assignment_expression" | "augmented_assignment_expression" | "reference_assignment_expression" | "assignment" | "augmented_assignment" => return x.id() != n.id() && field_is(p, "left", x),
            "update_expression" => return x.id() != n.id(),
            _ => return false,
        }
    }
    false
}

/// La plage d'une instruction et de sa ligne (si elle est seule sur sa ligne).
fn statement_lines(src: &[u8], stmt: Node) -> Range<usize> {
    let (mut a, mut b) = (stmt.start_byte(), stmt.end_byte());
    let ls = line_start(src, a);
    let le = line_end(src, b);
    if src[ls..a].iter().all(|c| c.is_ascii_whitespace()) && src[b..le].iter().all(|c| c.is_ascii_whitespace()) {
        a = ls;
        b = (le + 1).min(src.len());
    }
    a..b
}

fn is_loop(kind: &str) -> bool {
    matches!(kind, "while_statement" | "do_statement" | "for_statement" | "foreach_statement" | "for_in_statement")
}

/// Intègre la variable sous le curseur, comme « Inline » d'IntelliJ : l'affectation sous le
/// curseur (ou, sur une lecture, la dernière affectation qui la précède) donne sa valeur aux
/// lectures qu'elle atteint, jusqu'à la réaffectation suivante ; chacune reçoit l'expression
/// (entre parenthèses s'il le faut). L'affectation disparaît quand plus rien ne peut la lire.
pub fn inline_variable(lang: Language, root: Node, src: &[u8], pos: usize) -> Res<Intention> {
    let f = fam(lang).ok_or("Langage non pris en charge")?;
    let var = variable_at(f, root, src, pos).ok_or("Placez le curseur sur une variable")?;
    let name = var_name(f, var, src).unwrap_or("");
    let scope = scope_of(f, var);
    let vars = variables(f, scope, src);
    let occs = vars.get(name).ok_or("Placez le curseur sur une variable")?;
    let writes: Vec<&Occ> = occs.iter().filter(|o| o.access != Access::Read).collect();
    if writes.is_empty() {
        return Err("La variable n'est jamais affectée ici");
    }
    // L'affectation choisie : celle sous le curseur, sinon la dernière avant la lecture.
    let here = occs.iter().find(|o| o.node.id() == var.id()).ok_or("Placez le curseur sur une variable")?;
    let w = if here.access != Access::Read {
        here
    } else {
        *writes.iter().rev().find(|w| w.when() <= var.start_byte()).ok_or("La variable est lue avant son affectation")?
    };
    if w.access == Access::ReadWrite {
        return Err("La variable n'est pas affectée par « = »");
    }
    let (value, stmt) = match f {
        Fam::Php => {
            let a = w.node.parent().filter(|p| p.kind() == "assignment_expression" && w.access == Access::Write).ok_or("La variable n'est pas affectée par « = »")?;
            let s = a.parent().filter(|s| s.kind() == "expression_statement").ok_or("L'affectation n'est pas une instruction")?;
            (a.child_by_field_name("right").ok_or("Affectation incomplète")?, s)
        }
        Fam::Js => {
            let d = w.node.parent().filter(|p| p.kind() == "variable_declarator").ok_or("La variable n'est pas déclarée avec une valeur")?;
            let decl = d.parent().ok_or("Affectation incomplète")?;
            if named_children(decl).iter().filter(|c| c.kind() == "variable_declarator").count() != 1 {
                return Err("Plusieurs variables dans la déclaration");
            }
            (d.child_by_field_name("value").ok_or("La variable n'est pas déclarée avec une valeur")?, decl)
        }
        Fam::Py => {
            let a = w.node.parent().filter(|p| p.kind() == "assignment").ok_or("La variable n'est pas affectée par « = »")?;
            let s = a.parent().filter(|s| s.kind() == "expression_statement").ok_or("L'affectation n'est pas une instruction")?;
            (a.child_by_field_name("right").ok_or("Affectation incomplète")?, s)
        }
    };
    if value.kind() == "assignment_expression" || value.kind() == "assignment" {
        return Err("Affectation en chaîne");
    }
    // `$x = $x + 1` : ailleurs, l'expression ne vaudrait plus la même chose.
    if occs.iter().any(|o| value.byte_range().contains(&o.node.start_byte())) {
        return Err("La valeur dépend de la variable elle-même");
    }
    let block = stmt.parent().filter(|b| is_block(f, b.kind())).ok_or("L'affectation n'est pas une instruction")?;
    // La réaffectation suivante borne les lectures atteintes.
    let next = writes.iter().filter(|o| o.node.start_byte() >= stmt.end_byte()).min_by_key(|o| o.node.start_byte()).copied();
    let bound = next.map_or(usize::MAX, |n| n.node.start_byte());
    // Seules les lectures toujours précédées de l'affectation (dans son bloc, après elle)
    // la reçoivent ; une lecture après le bloc (`if` sans `else`…) garde la variable.
    let (reads, elsewhere): (Vec<&Occ>, Vec<&Occ>) = occs
        .iter()
        .filter(|o| o.access == Access::Read && o.node.start_byte() >= stmt.end_byte() && o.node.start_byte() < bound)
        .partition(|o| block.byte_range().contains(&o.node.start_byte()));
    if reads.is_empty() {
        return Err("La variable n'est pas lue après cette affectation");
    }
    for r in &reads {
        // Dans une boucle qui réaffecte la variable : un tour suivant lirait une autre valeur.
        let looped = ancestors_in(root, r.node).take_while(|a| a.id() != block.id()).filter(|a| is_loop(a.kind())).any(|l| writes.iter().any(|o| o.node.id() != w.node.id() && l.byte_range().contains(&o.node.start_byte())));
        if looped {
            return Err("La variable est réaffectée dans une boucle");
        }
    }
    if reads.iter().any(|r| mutated_through(r.node)) {
        return Err("La variable est modifiée après son affectation");
    }
    // Une variable de l'expression réaffectée avant le dernier usage : le sens changerait.
    if let Some(last) = reads.last().map(|r| r.node.start_byte()) {
        for list in vars.values() {
            let used = list.iter().any(|o| value.byte_range().contains(&o.node.start_byte()));
            if used && list.iter().any(|o| o.access != Access::Read && o.node.start_byte() >= stmt.end_byte() && o.node.start_byte() < last) {
                return Err("Une variable de l'expression change avant un usage");
            }
        }
    }
    // L'affectation reste si une autre lecture peut encore la voir : hors de son bloc, après
    // une réaffectation qui n'écrase pas toujours (conditionnelle, `.=`, `++`), ou au tour
    // suivant d'une boucle.
    let reader = |o: &&Occ| o.access != Access::Write && o.access != Access::Declare;
    let kills = next.is_none_or(|n| n.access == Access::Write && statement_of(f, n.node).is_some_and(|(_, b)| b.id() == block.id()));
    let after = !kills && occs.iter().filter(reader).any(|o| o.node.start_byte() >= bound);
    let looped = ancestors_in(root, stmt).skip(1).take_while(|a| a.id() != scope.id()).find(|a| is_loop(a.kind())).is_some_and(|l| occs.iter().filter(reader).any(|o| l.byte_range().contains(&o.node.start_byte()) && o.node.start_byte() < stmt.start_byte()));
    let keep = !elsewhere.is_empty() || after || looped;
    let vtext = text(value, src);
    let mut edits: Edits = Vec::new();
    for r in &reads {
        let p = r.node.parent();
        if f == Fam::Php && p.is_some_and(|p| matches!(p.kind(), "anonymous_function_use_clause" | "by_ref")) {
            return Err("La variable est capturée par une closure");
        }
        let in_string = p.is_some_and(|p| matches!(p.kind(), "encapsed_string" | "heredoc_body" | "heredoc"));
        let in_interpolation = r.node.parent().is_some_and(|p| matches!(p.kind(), "interpolation" | "template_substitution"));
        let deep_in_string = !in_string && !in_interpolation && ancestors_in(root, r.node).take_while(|a| a.id() != stmt.id()).any(|a| matches!(a.kind(), "encapsed_string" | "heredoc_body" | "heredoc"));
        if deep_in_string && value.kind() != "variable_name" {
            return Err("La variable est utilisée dans une chaîne");
        }
        // isset(), unset() et les passages par référence veulent une variable.
        if f == Fam::Php && value.kind() != "variable_name" && ancestors_in(root, r.node).skip(1).take(3).any(|a| matches!(a.kind(), "unset_statement") || (a.kind() == "function_call_expression" && a.child_by_field_name("function").is_some_and(|fun| text(fun, src).eq_ignore_ascii_case("isset"))) || a.kind() == "by_ref") {
            return Err("La variable est passée à isset(), unset() ou par référence");
        }
        let replacement = if in_string {
            if !(vtext.starts_with('$') && matches!(value.kind(), "variable_name" | "member_access_expression" | "member_call_expression" | "subscript_expression")) {
                return Err("La variable est utilisée dans une chaîne");
            }
            if src.get(r.node.start_byte().wrapping_sub(1)) == Some(&b'{') { vtext.to_string() } else { format!("{{{vtext}}}") }
        } else if in_interpolation && !atomic(f, value.kind()) || (vtext.starts_with('{') && ancestors_in(root, r.node).take_while(|a| a.id() != stmt.id()).any(|a| matches!(a.kind(), "interpolation" | "template_substitution"))) {
            format!("({vtext})")
        } else if f == Fam::Py && vtext.contains('\n') && !py_bracketed(value.kind()) {
            format!("({vtext})")
        } else if f == Fam::Js && r.node.kind() == "shorthand_property_identifier" {
            format!("{name}: {vtext}")
        } else if atomic(f, value.kind()) && !(f == Fam::Php && value.kind() == "object_creation_expression") || whole_value_context(f, r.node) {
            vtext.to_string()
        } else {
            format!("({vtext})")
        };
        edits.push((r.node.byte_range(), replacement));
    }
    if !keep {
        edits.push((statement_lines(src, stmt), String::new()));
    }
    Ok(intention("Intégrer la variable", edits, None))
}

// ------------------------------------------------------------------ extraire une méthode

/// Ce qu'on extrait : des instructions entières d'un même bloc, ou une expression.
enum Extracted<'a> {
    Statements(Vec<Node<'a>>),
    Expression(Node<'a>),
}

fn selected_statements<'a>(f: Fam, root: Node<'a>, src: &[u8], sel: Range<usize>) -> Option<Extracted<'a>> {
    let s = slice(src, sel.clone());
    let a = sel.start + (s.len() - s.trim_start().len());
    let b = sel.end - (s.len() - s.trim_end().len());
    if a >= b {
        return None;
    }
    if let Some(e) = exact_expression(f, root, src, a..b, false)
        && !e.parent().is_some_and(|p| p.kind() == "expression_statement" && p.byte_range() == e.byte_range())
    {
        return Some(Extracted::Expression(e));
    }
    let mut n = node_at(root, a..b)?;
    loop {
        if is_block(f, n.kind()) {
            let stmts: Vec<Node> = named_children(n).into_iter().filter(|c| c.end_byte() > a && c.start_byte() < b && !field_is(n, "value", *c)).collect();
            let first = stmts.first()?;
            let last = stmts.last()?;
            // Les bords de la sélection tombent entre les instructions (blancs, commentaires).
            if first.start_byte() >= a && last.end_byte() <= b + 1 && !stmts.iter().any(|s| matches!(s.kind(), "php_tag" | "text_interpolation" | "text" | "namespace_use_declaration" | "namespace_definition" | "function_definition" | "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" | "const_declaration" | "import_statement" | "import_from_statement" | "export_statement" | "class_definition" | "decorated_definition" | "function_declaration")) {
                return Some(Extracted::Statements(stmts));
            }
            return None;
        }
        if is_function(f, n.kind()) {
            return None;
        }
        n = n.parent()?;
    }
}

fn is_comment(kind: &str) -> bool {
    kind == "comment"
}

/// La position `p` est-elle dans une instruction d'un bloc imbriqué dans `outer` (le corps d'un
/// `if`, d'une boucle, d'une fonction anonyme…) ? Les accolades du bloc n'en font pas partie.
fn in_nested_block(f: Fam, root: Node, outer: Node, p: usize) -> bool {
    let Some(leaf) = root.descendant_for_byte_range(p, p + 1) else { return false };
    let mut prev: Option<Node> = None;
    for x in ancestors_in(root, leaf) {
        if x.id() == outer.id() {
            return false;
        }
        if is_block(f, x.kind()) && prev.is_some_and(|c| c.is_named()) {
            return true;
        }
        prev = Some(x);
    }
    false
}

/// La sélection ajustée pour extraire une méthode, comme IntelliJ : telle quelle si elle
/// convient ; sinon élargie aux instructions entières du même bloc qu'elle touche (blancs et
/// commentaires des bords ignorés), ou à la plus petite expression qui la contient. `None` :
/// pas d'ajustement possible (la sélection traverse la fin d'un bloc, par exemple).
pub fn adjust_method_selection(lang: Language, root: Node, src: &[u8], sel: Range<usize>) -> Option<Range<usize>> {
    let f = fam(lang)?;
    if sel.start >= sel.end || sel.end > src.len() {
        return None;
    }
    if selected_statements(f, root, src, sel.clone()).is_some() {
        return Some(sel);
    }
    let s = std::str::from_utf8(&src[sel.clone()]).ok()?;
    let a = sel.start + (s.len() - s.trim_start().len());
    let b = sel.end - (s.len() - s.trim_end().len());
    if a >= b {
        return None;
    }
    let ok = |c: Node| !in_nested_block(f, root, c, a) && !in_nested_block(f, root, c, b - 1);
    let mut n = node_at(root, a..b)?;
    loop {
        if is_block(f, n.kind()) {
            // Les instructions du bloc que la sélection touche, sans les commentaires des bords.
            let mut stmts: Vec<Node> = named_children(n).into_iter().filter(|c| c.end_byte() > a && c.start_byte() < b && !field_is(n, "value", *c)).collect();
            while stmts.first().is_some_and(|c| is_comment(c.kind())) {
                stmts.remove(0);
            }
            while stmts.last().is_some_and(|c| is_comment(c.kind())) {
                stmts.pop();
            }
            let (first, last) = (stmts.first()?, stmts.last()?);
            if !ok(n) {
                return None;
            }
            let r = first.start_byte()..last.end_byte();
            return matches!(selected_statements(f, root, src, r.clone()), Some(Extracted::Statements(_))).then_some(r);
        }
        let statement = n.parent().is_some_and(|p| is_block(f, p.kind()));
        if (extractable(f, n) || statement) && ok(n) {
            let r = n.byte_range();
            if selected_statements(f, root, src, r.clone()).is_some() {
                return Some(r);
            }
        }
        if is_function(f, n.kind()) && !extractable(f, n) {
            return None;
        }
        n = n.parent()?;
    }
}

/// Tous les chemins de `n` finissent-ils par un `return` (ou un `throw`, un `raise`) ? Un `if`
/// n'y arrive qu'avec un `else`, et chacune de ses branches.
fn always_returns(f: Fam, n: Node) -> bool {
    match n.kind() {
        "return_statement" | "throw_statement" | "raise_statement" => true,
        "expression_statement" => n.named_child(0).is_some_and(|e| matches!(e.kind(), "throw_expression")),
        k if is_block(f, k) || k == "compound_statement" => named_children(n).into_iter().rfind(|c| !is_comment(c.kind())).is_some_and(|c| always_returns(f, c)),
        "if_statement" => {
            let Some(main) = n.child_by_field_name("body").or_else(|| n.child_by_field_name("consequence")) else { return false };
            let clauses: Vec<Node> = named_children(n).into_iter().filter(|c| matches!(c.kind(), "else_clause" | "else_if_clause" | "elif_clause")).collect();
            always_returns(f, main) && clauses.iter().any(|c| c.kind() == "else_clause") && clauses.iter().all(|c| c.child_by_field_name("body").or_else(|| c.child_by_field_name("consequence")).or_else(|| named_children(*c).into_iter().last()).is_some_and(|b| always_returns(f, b)))
        }
        _ => false,
    }
}

/// Les `return` des instructions extraites (hors fonctions imbriquées).
fn returns_in<'a>(f: Fam, nodes: &[Node<'a>]) -> Vec<Node<'a>> {
    let mut out = Vec::new();
    let mut stack: Vec<Node> = nodes.to_vec();
    while let Some(n) = stack.pop() {
        if is_function(f, n.kind()) || matches!(n.kind(), "class_declaration" | "class_definition") {
            continue;
        }
        if n.kind() == "return_statement" {
            out.push(n);
        }
        stack.extend(named_children(n));
    }
    out
}

/// Un `return`, un `break` ou un `continue` qui sortirait des instructions extraites ;
/// `returning` : les `return` sont permis (la sélection finit par rendre une valeur).
fn escapes(f: Fam, nodes: &[Node], returning: bool) -> bool {
    let mut stack: Vec<(Node, bool)> = nodes.iter().map(|n| (*n, false)).collect();
    while let Some((n, in_loop)) = stack.pop() {
        if is_function(f, n.kind()) || matches!(n.kind(), "class_declaration" | "class_definition") {
            continue;
        }
        match n.kind() {
            "return_statement" if returning => {}
            "return_statement" | "yield_expression" | "yield" => return true,
            "break_statement" | "continue_statement" if !in_loop => return true,
            _ => {}
        }
        let loop_here = in_loop || matches!(n.kind(), "while_statement" | "do_statement" | "for_statement" | "foreach_statement" | "for_in_statement" | "switch_statement" | "match_statement");
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push((ch, loop_here));
        }
    }
    false
}

fn reindent(src: &[u8], range: Range<usize>, indent: &str) -> String {
    let start = line_start(src, range.start);
    let body = slice(src, start..range.end);
    let lines: Vec<&str> = body.split('\n').collect();
    let strip = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    lines
        .iter()
        .map(|l| if l.trim().is_empty() { String::new() } else { format!("{indent}{}", &l[strip.min(l.len() - l.trim_start().len())..]) })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Le nom proposé pour la méthode extraite.
pub fn suggest_method(lang: Language, root: Node, src: &[u8], sel: Range<usize>) -> String {
    let Some(f) = fam(lang) else { return String::new() };
    let base = match selected_statements(f, root, src, sel.clone()) {
        Some(Extracted::Expression(e)) => {
            let b = suggest_base(f, e, src);
            if b == "value" || b == "str" || b == "number" { "compute".to_string() } else if f == Fam::Py { format!("get_{b}") } else { camel(&[String::from("get"), b]) }
        }
        _ => if f == Fam::Py { "extracted" } else { "extracted" }.to_string(),
    };
    let taken: HashSet<String> = {
        let mut s = HashSet::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            if matches!(n.kind(), "method_declaration" | "function_definition" | "function_declaration" | "method_definition")
                && let Some(nm) = n.child_by_field_name("name")
            {
                s.insert(text(nm, src).to_ascii_lowercase());
            }
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                stack.push(ch);
            }
        }
        s
    };
    free_name(&base, &|n: &str| taken.contains(&n.to_ascii_lowercase()))
}

/// Extrait les instructions sélectionnées (ou l'expression) dans une nouvelle méthode privée
/// (dans une classe) ou une fonction. Paramètres : les variables lues dans la sélection et
/// définies avant ; valeur rendue : celles qui y sont affectées et servent après.
pub fn extract_method(lang: Language, root: Node, src: &[u8], sel: Range<usize>, name: &str) -> Res<Intention> {
    let f = fam(lang).ok_or("Langage non pris en charge")?;
    let name = name.trim();
    if !valid_identifier(f, &if f == Fam::Php { format!("${name}") } else { name.to_string() }) || name.starts_with('$') {
        return Err("Nom invalide");
    }
    let extracted = selected_statements(f, root, src, sel).ok_or("Sélectionnez des instructions entières ou une expression")?;
    let nodes: Vec<Node> = match &extracted {
        Extracted::Statements(s) => s.clone(),
        Extracted::Expression(e) => vec![*e],
    };
    let range = nodes[0].start_byte()..nodes[nodes.len() - 1].end_byte();
    // Comme IntelliJ : une sélection dont tous les chemins finissent par un `return` devient
    // `return $this->nouvelle(…);` (ou l'appel puis `return;` si les `return` sont vides).
    let returning = matches!(extracted, Extracted::Statements(_)) && always_returns(f, nodes[nodes.len() - 1]);
    let bare = returning && returns_in(f, &nodes).iter().all(|r| named_children(*r).iter().all(|c| is_comment(c.kind())));
    if escapes(f, &nodes, returning) {
        return Err("La sélection contient un return, un break ou un continue");
    }
    let scope = scope_of(f, nodes[0]);
    let vars = variables(f, scope, src);
    // Une boucle autour de la sélection : ce qui est lu en haut de la boucle sert « après ».
    let looping = ancestors_in(root, nodes[0]).take_while(|a| a.id() != scope.id()).find(|a| matches!(a.kind(), "while_statement" | "do_statement" | "for_statement" | "foreach_statement" | "for_in_statement"));
    let mut params: Vec<(usize, &str)> = Vec::new();
    let mut outputs: Vec<(usize, &str)> = Vec::new();
    let mut declared_inside: HashMap<&str, bool> = HashMap::new();
    for (name, occs) in &vars {
        let inside: Vec<&Occ> = occs.iter().filter(|o| range.contains(&o.node.start_byte())).collect();
        if inside.is_empty() {
            continue;
        }
        let before = occs.iter().any(|o| o.node.start_byte() < range.start && !(f != Fam::Php && o.access == Access::Read && !occs.iter().any(|w| w.access != Access::Read && w.node.start_byte() < range.start)));
        let first = inside.iter().min_by_key(|o| o.when()).unwrap();
        let read_first = matches!(first.access, Access::Read | Access::ReadWrite);
        if before && read_first && !(f != Fam::Php && scope.id() == root.id()) {
            params.push((first.node.start_byte(), name));
        }
        let written = inside.iter().any(|o| o.access != Access::Read);
        let after = occs.iter().any(|o| o.node.start_byte() >= range.end) || looping.is_some_and(|l| occs.iter().any(|o| o.node.start_byte() < range.start && o.node.start_byte() >= l.start_byte()));
        if written && after {
            outputs.push((inside[0].node.start_byte(), name));
            declared_inside.insert(name, !before);
        }
        // JS/Python : un nom lu sans être défini avant ni dedans est global (fonction, module).
    }
    params.sort();
    outputs.sort();
    if matches!(extracted, Extracted::Expression(_)) || returning {
        outputs.clear();
    }
    let params: Vec<&str> = params.into_iter().map(|p| p.1).collect();
    let outputs: Vec<&str> = outputs.into_iter().map(|p| p.1).collect();
    // L'endroit de la nouvelle méthode : après le membre de classe (ou la fonction de tête).
    let class = class_of(f, nodes[0]).filter(|c| scope.id() != root.id() && c.byte_range().contains(&scope.start_byte()));
    let host = match class {
        Some(c) => ancestors_in(root, nodes[0]).find(|a| a.parent().is_some_and(|p| p.parent().is_some_and(|g| g.id() == c.id()) || p.id() == c.id())).ok_or("Classe sans corps")?,
        None => ancestors_in(root, nodes[nodes.len() - 1]).find(|a| a.parent().is_some_and(|p| p.id() == root.id())).ok_or("Pas d'endroit où placer la fonction")?,
    };
    let host = if f == Fam::Py { ancestors_in(root, host).find(|a| a.parent().is_some_and(|p| p.kind() == "decorated_definition")).and_then(|a| a.parent()).unwrap_or(host) } else { host };
    let enclosing = ancestors_in(root, nodes[0]).find(|a| matches!(a.kind(), "method_declaration" | "method_definition" | "function_definition"));
    let is_static = class.is_some()
        && enclosing.is_some_and(|m| match f {
            Fam::Php => named_children(m).iter().any(|c| c.kind() == "static_modifier"),
            Fam::Js => text(m, src).starts_with("static"),
            Fam::Py => false,
        });
    // Python : une méthode seulement si la fonction englobante reçoit self.
    let py_self = f == Fam::Py
        && class.is_some()
        && enclosing.and_then(|m| m.child_by_field_name("parameters")).and_then(|p| p.named_child(0)).is_some_and(|p| text(p, src) == "self");
    let as_method = match f {
        Fam::Py => py_self,
        _ => class.is_some(),
    };
    let unit = indent_unit(src);
    let mind = indent_at(src, host.start_byte());
    let bind = format!("{mind}{unit}");
    let args = params.join(", ");
    let call = match (f, as_method) {
        (Fam::Php, true) if is_static => format!("self::{name}({args})"),
        (Fam::Php, true) => format!("$this->{name}({args})"),
        (Fam::Js, true) if is_static => {
            let cname = class.and_then(|c| c.child_by_field_name("name")).map(|n| text(n, src)).unwrap_or("this");
            format!("{cname}.{name}({args})")
        }
        (Fam::Js, true) => format!("this.{name}({args})"),
        (Fam::Py, true) => format!("self.{name}({args})"),
        _ => format!("{name}({args})"),
    };
    let mut body = match &extracted {
        Extracted::Expression(e) => match f {
            Fam::Py => format!("{bind}return {}", text(*e, src)),
            _ => format!("{bind}return {};", text(*e, src)),
        },
        Extracted::Statements(_) => reindent(src, range.clone(), &bind),
    };
    let ret = |list: &[&str]| -> String {
        match (f, list) {
            (_, [one]) => one.to_string(),
            (Fam::Py, many) => many.join(", "),
            (_, many) => format!("[{}]", many.join(", ")),
        }
    };
    if !outputs.is_empty() {
        body.push_str(&match f {
            Fam::Py => format!("\n{bind}return {}", ret(&outputs)),
            _ => format!("\n{bind}return {};", ret(&outputs)),
        });
    }
    let call_stmt = match &extracted {
        Extracted::Expression(_) => call.clone(),
        Extracted::Statements(_) if returning => {
            let semi = if f == Fam::Py { "" } else { ";" };
            if bare { format!("{call}{semi}\n{}return{semi}", indent_at(src, range.start)) } else { format!("return {call}{semi}") }
        }
        Extracted::Statements(_) => {
            let semi = if f == Fam::Py { "" } else { ";" };
            if outputs.is_empty() {
                format!("{call}{semi}")
            } else {
                let lhs = ret(&outputs);
                let decl = if f == Fam::Js {
                    let inside: Vec<bool> = outputs.iter().map(|o| declared_inside.get(o).copied().unwrap_or(false)).collect();
                    if inside.iter().all(|&b| b) {
                        let kw = vars.get(outputs[0]).and_then(|o| o.iter().find(|x| x.access == Access::Declare)).and_then(|o| ancestors_in(root, o.node).find(|a| matches!(a.kind(), "lexical_declaration" | "variable_declaration"))).map(|d| text(d, src).split_whitespace().next().unwrap_or("let").to_string()).unwrap_or_else(|| "let".into());
                        format!("{kw} ")
                    } else if inside.iter().any(|&b| b) {
                        return Err("Les variables rendues sont déclarées pour certaines avant la sélection, pour d'autres dedans");
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                };
                format!("{decl}{lhs} = {call}{semi}")
            }
        }
    };
    // Déclaration, dans le style d'accolades de la fonction englobante.
    let brace_own_line = enclosing.and_then(|m| m.child_by_field_name("body")).is_some_and(|b| starts_line(src, b.start_byte()));
    let open = if brace_own_line { format!("\n{mind}{{") } else { " {".into() };
    // Le type de retour de la fonction d'origine, repris quand la sélection rend sa valeur.
    let rtype = ancestors_in(root, nodes[0]).find(|a| is_function(f, a.kind())).filter(|_| returning).and_then(|m| m.child_by_field_name("return_type")).map(|t| {
        let t = text(t, src).trim();
        match f {
            Fam::Py => format!(" -> {t}"),
            _ if t.starts_with(':') => t.to_string(),
            _ => format!(": {t}"),
        }
    });
    let rtype = rtype.unwrap_or_default();
    let decl = match (f, as_method) {
        (Fam::Php, true) => format!("{mind}private {}function {name}({args}){rtype}{open}\n{body}\n{mind}}}", if is_static { "static " } else { "" }),
        (Fam::Php, false) => format!("{mind}function {name}({args}){rtype}{open}\n{body}\n{mind}}}"),
        (Fam::Js, true) => format!("{mind}{}{name}({args}){rtype}{open}\n{body}\n{mind}}}", if is_static { "static " } else { "" }),
        (Fam::Js, false) => format!("{mind}function {name}({args}){rtype}{open}\n{body}\n{mind}}}"),
        (Fam::Py, true) => format!("{mind}def {name}(self{}{args}){rtype}:\n{body}", if args.is_empty() { "" } else { ", " }),
        (Fam::Py, false) => format!("{mind}def {name}({args}){rtype}:\n{body}"),
    };
    let gap = if f == Fam::Py && !as_method { "\n\n\n" } else { "\n\n" };
    // Python n'a pas de remontée des déclarations : au niveau du module, la fonction va avant.
    let module_level = f == Fam::Py && scope.id() == root.id();
    let first_top = ancestors_in(root, nodes[0]).find(|a| a.parent().is_some_and(|p| p.id() == root.id())).unwrap_or(nodes[0]);
    let insert = if module_level { (first_top.start_byte(), format!("{decl}{gap}")) } else { (host.end_byte(), format!("{gap}{decl}")) };
    if !module_level && host.end_byte() > range.start && host.end_byte() < range.end {
        return Err("Pas d'endroit où placer la fonction");
    }
    let name_off = call_stmt.find(&format!("{name}(")).unwrap_or(0);
    if insert.0 == range.start {
        // La fonction juste avant l'appel : un seul remplacement.
        let off = insert.1.len() + name_off;
        let indent = indent_at(src, range.start);
        return Ok(intention("Extraire une méthode…", vec![(range.clone(), format!("{}{indent}{call_stmt}", insert.1))], Some((range, off + indent.len()))));
    }
    let edits: Edits = vec![(range.clone(), call_stmt.clone()), (insert.0..insert.0, insert.1)];
    Ok(intention("Extraire une méthode…", edits, Some((range, name_off))))
}

// ------------------------------------------------------------------ changer la signature

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    /// `$a` en PHP, `a` ailleurs.
    pub name: String,
    /// La déclaration complète (`int $a = 2`, `b: int = 3`).
    pub text: String,
    pub default: Option<String>,
}

/// La fonction ou la méthode dont on change la signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub name: String,
    pub class: Option<String>,
    pub is_method: bool,
    pub constructor: bool,
    pub params: Vec<Param>,
    /// Paramètre implicite gardé en tête (`self` en Python).
    pub receiver: Option<String>,
    pub name_range: Range<usize>,
    pub params_range: Range<usize>,
    pub body_range: Option<Range<usize>>,
}

/// Un paramètre de la nouvelle signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewParam {
    /// Indice dans l'ancienne signature ; None pour un paramètre ajouté.
    pub origin: Option<usize>,
    /// La déclaration (`$a`, `int $b = 0`).
    pub text: String,
    /// Valeur à passer aux appels existants (paramètre ajouté).
    pub value: String,
}

fn is_decl(kind: &str) -> bool {
    matches!(kind, "function_definition" | "method_declaration" | "function_declaration" | "method_definition" | "generator_function_declaration")
}

fn param_name(f: Fam, decl: &str) -> String {
    match f {
        Fam::Php => decl.find('$').map(|i| decl[i..].chars().take_while(|c| *c == '$' || c.is_alphanumeric() || *c == '_').collect()).unwrap_or_default(),
        _ => decl.trim_start_matches(['*', '.', ' ']).chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$').collect(),
    }
}

fn signature_of(f: Fam, d: Node, src: &[u8]) -> Option<Signature> {
    let name_node = d.child_by_field_name("name")?;
    let params_node = d.child_by_field_name("parameters")?;
    let name = text(name_node, src).to_string();
    let class = class_of(f, d).filter(|c| c.id() != d.id());
    let is_method = class.is_some() && matches!(d.kind(), "method_declaration" | "method_definition" | "function_definition");
    let mut params: Vec<Param> = named_children(params_node)
        .into_iter()
        .map(|p| {
            let t = text(p, src).to_string();
            let default = p.child_by_field_name("default_value").or_else(|| p.child_by_field_name("value")).or_else(|| if p.kind() == "assignment_pattern" { p.child_by_field_name("right") } else { None }).map(|v| text(v, src).to_string());
            Param { name: param_name(f, &t), text: t, default }
        })
        .collect();
    let mut receiver = None;
    if f == Fam::Py && is_method && params.first().is_some_and(|p| p.name == "self" || p.name == "cls") {
        receiver = Some(params.remove(0).text);
    }
    let cname = class.and_then(|c| c.child_by_field_name("name")).map(|n| text(n, src).to_string());
    let constructor = is_method && matches!(name.to_ascii_lowercase().as_str(), "__construct" | "constructor" | "__init__");
    Some(Signature { name, class: cname, is_method, constructor, params, receiver, name_range: name_node.byte_range(), params_range: params_node.byte_range(), body_range: d.child_by_field_name("body").map(|b| b.byte_range()) })
}

/// La fonction ou la méthode à changer : celle dont le curseur est dans la déclaration ou
/// dans le corps.
pub fn signature_at(lang: Language, root: Node, src: &[u8], pos: usize) -> Option<Signature> {
    let f = fam(lang)?;
    let n = root.descendant_for_byte_range(pos, pos)?;
    let d = ancestors_in(root, n).find(|a| is_decl(a.kind()))?;
    signature_of(f, d, src)
}

/// Le nom de la fonction appelée sous le curseur (pour trouver sa déclaration ailleurs).
pub fn called_name_at(lang: Language, root: Node, src: &[u8], pos: usize) -> Option<String> {
    let f = fam(lang)?;
    let n = root.descendant_for_byte_range(pos, pos)?;
    let call = ancestors_in(root, n).take(4).find(|a| matches!(a.kind(), "function_call_expression" | "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" | "call_expression" | "call"))?;
    let callee = callee_name(f, call, src)?;
    // Le curseur sur le nom, pas dans les arguments.
    let args = call.child_by_field_name("arguments")?;
    (pos <= args.start_byte()).then(|| callee.to_string())
}

/// La déclaration d'une fonction de ce nom sur cette ligne (fichier lu sur le disque).
pub fn signature_on_line(lang: Language, root: Node, src: &[u8], line: usize, name: &str) -> Option<Signature> {
    let f = fam(lang)?;
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if is_decl(n.kind())
            && let Some(nm) = n.child_by_field_name("name")
            && nm.start_position().row == line
            && text(nm, src).eq_ignore_ascii_case(name)
        {
            return signature_of(f, n, src);
        }
        if n.start_position().row <= line && n.end_position().row >= line {
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                stack.push(ch);
            }
        }
    }
    None
}

fn callee_name<'a>(f: Fam, call: Node, src: &'a [u8]) -> Option<&'a str> {
    match (f, call.kind()) {
        (Fam::Php, "function_call_expression") => call.child_by_field_name("function").map(|c| last_ident(text(c, src))),
        (Fam::Php, _) => call.child_by_field_name("name").map(|c| text(c, src)),
        (Fam::Js, _) => call.child_by_field_name("function").map(|c| match c.kind() {
            "member_expression" => c.child_by_field_name("property").map_or("", |p| text(p, src)),
            _ => text(c, src),
        }),
        (Fam::Py, _) => call.child_by_field_name("function").map(|c| match c.kind() {
            "attribute" => c.child_by_field_name("attribute").map_or("", |p| text(p, src)),
            _ => text(c, src),
        }),
    }
}

/// Remplacements de la déclaration : nom, liste des paramètres, et les paramètres renommés
/// dans le corps.
pub fn change_signature_declaration(lang: Language, root: Node, src: &[u8], sig: &Signature, new_name: &str, params: &[NewParam]) -> Edits {
    let Some(f) = fam(lang) else { return Vec::new() };
    let mut edits = Vec::new();
    let new_name = new_name.trim();
    if !new_name.is_empty() && new_name != sig.name {
        edits.push((sig.name_range.clone(), new_name.to_string()));
    }
    let mut list: Vec<String> = sig.receiver.iter().cloned().collect();
    list.extend(params.iter().map(|p| p.text.trim().to_string()));
    let multiline = slice(src, sig.params_range.clone()).contains('\n');
    let inner = if multiline && !list.is_empty() {
        let ind = indent_at(src, sig.name_range.start);
        let unit = indent_unit(src);
        format!("\n{ind}{unit}{}\n{ind}", list.join(&format!(",\n{ind}{unit}")))
    } else {
        list.join(", ")
    };
    edits.push((sig.params_range.start + 1..sig.params_range.end - 1, inner));
    // Paramètres renommés : leurs occurrences dans le corps.
    if let Some(body) = sig.body_range.clone()
        && let Some(decl) = node_at(root, body.clone()).and_then(|b| ancestors_in(root, b).find(|a| is_decl(a.kind())))
    {
        let vars = variables(f, decl, src);
        for p in params {
            let Some(old) = p.origin.and_then(|i| sig.params.get(i)) else { continue };
            let new = param_name(f, &p.text);
            if new.is_empty() || new == old.name {
                continue;
            }
            for o in vars.get(old.name.as_str()).into_iter().flatten() {
                if body.contains(&o.node.start_byte()) {
                    edits.push((o.node.byte_range(), new.clone()));
                }
            }
        }
    }
    edits.sort_by_key(|e| e.0.start);
    edits
}

/// Remplacements des appels de la fonction dans un fichier, le nombre d'appels modifiés et
/// celui des appels laissés tels quels (arguments dépliés `...$x`).
pub fn change_signature_calls(lang: Language, root: Node, src: &[u8], sig: &Signature, new_name: &str, params: &[NewParam]) -> (Edits, usize, usize) {
    let Some(f) = fam(lang) else { return (Vec::new(), 0, 0) };
    let new_name = new_name.trim();
    let rename = !new_name.is_empty() && new_name != sig.name;
    let mut edits = Vec::new();
    let mut skipped = 0;
    let mut calls = 0;
    let mut stack = vec![root];
    let class = sig.class.as_deref().unwrap_or("");
    while let Some(n) = stack.pop() {
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push(ch);
        }
        let k = n.kind();
        let (is_call, name_node) = match f {
            Fam::Php => match k {
                "function_call_expression" if !sig.is_method => (true, n.child_by_field_name("function")),
                "member_call_expression" | "nullsafe_member_call_expression" | "scoped_call_expression" if sig.is_method => (true, n.child_by_field_name("name")),
                "object_creation_expression" if sig.constructor => (true, None),
                _ => (false, None),
            },
            Fam::Js => match k {
                "call_expression" => {
                    let fun = n.child_by_field_name("function");
                    match fun {
                        Some(m) if m.kind() == "member_expression" && sig.is_method => (true, m.child_by_field_name("property")),
                        Some(i) if i.kind() == "identifier" && !sig.is_method => (true, Some(i)),
                        _ => (false, None),
                    }
                }
                "new_expression" if sig.constructor => (true, None),
                _ => (false, None),
            },
            Fam::Py => match k {
                "call" => {
                    let fun = n.child_by_field_name("function");
                    match fun {
                        Some(a) if a.kind() == "attribute" && sig.is_method => (true, a.child_by_field_name("attribute")),
                        Some(i) if i.kind() == "identifier" && (!sig.is_method || sig.constructor) => (true, Some(i)),
                        _ => (false, None),
                    }
                }
                _ => (false, None),
            },
        };
        if !is_call {
            continue;
        }
        let matches = if sig.constructor && name_node.is_none_or(|nn| f == Fam::Py && nn.kind() == "identifier" && n.child_by_field_name("function").is_some_and(|x| x.id() == nn.id())) {
            // new Classe(…) / Classe(…) en Python.
            let cls = match name_node {
                Some(nn) => text(nn, src),
                None => n.named_children(&mut n.walk()).find(|c| matches!(c.kind(), "name" | "qualified_name" | "identifier" | "member_expression")).map_or("", |c| text(c, src)),
            };
            !class.is_empty() && last_ident(cls).eq_ignore_ascii_case(class)
        } else {
            let Some(nn) = name_node else { continue };
            let nm = if f == Fam::Php { last_ident(text(nn, src)) } else { text(nn, src) };
            if f == Fam::Php { nm.eq_ignore_ascii_case(&sig.name) } else { nm == sig.name }
        };
        if !matches {
            continue;
        }
        let Some(args) = n.child_by_field_name("arguments").or_else(|| named_children(n).into_iter().find(|c| c.kind() == "arguments")) else { continue };
        match rewrite_args(f, args, src, sig, params) {
            Some(new_args) => {
                calls += 1;
                if new_args != text(args, src) {
                    edits.push((args.byte_range(), new_args));
                }
                if rename
                    && !sig.constructor
                    && let Some(nn) = name_node
                {
                    let r = if f == Fam::Php && k == "function_call_expression" {
                        let t = text(nn, src);
                        nn.end_byte() - last_ident(t).len()..nn.end_byte()
                    } else {
                        nn.byte_range()
                    };
                    edits.push((r, new_name.to_string()));
                }
            }
            None => skipped += 1,
        }
    }
    edits.sort_by_key(|e| e.0.start);
    (edits, calls, skipped)
}

/// La nouvelle liste d'arguments d'un appel ; None si on ne sait pas la réécrire.
fn rewrite_args(f: Fam, args: Node, src: &[u8], sig: &Signature, params: &[NewParam]) -> Option<String> {
    let items = named_children(args);
    let mut positional: Vec<&str> = Vec::new();
    let mut named: Vec<(String, &str)> = Vec::new();
    for a in &items {
        let t = text(*a, src);
        match (f, a.kind()) {
            (Fam::Php, "variadic_unpacking") | (Fam::Js, "spread_element") | (Fam::Py, "list_splat" | "dictionary_splat") => return None,
            (Fam::Php, "argument") => {
                if a.child_by_field_name("name").is_some() || named_children(*a).iter().any(|c| c.kind() == "name") && t.contains(':') && !t.contains("::") {
                    let (k, v) = t.split_once(':')?;
                    named.push((format!("${}", k.trim()), v.trim()));
                } else if t.starts_with("...") {
                    return None;
                } else {
                    if !named.is_empty() {
                        return None;
                    }
                    positional.push(t);
                }
            }
            (Fam::Py, "keyword_argument") => {
                let k = a.child_by_field_name("name").map(|n| text(n, src))?;
                let v = a.child_by_field_name("value").map(|n| text(n, src))?;
                named.push((k.to_string(), v));
            }
            _ => {
                if !named.is_empty() {
                    return None;
                }
                positional.push(t);
            }
        }
    }
    if positional.len() > sig.params.len() && !sig.params.last().is_some_and(|p| p.text.contains("...") || p.text.starts_with('*')) {
        return None;
    }
    let bare = |n: &str| if f == Fam::Php { n.trim_start_matches('$').to_string() } else { n.to_string() };
    let mut out: Vec<Option<String>> = Vec::new();
    let mut by_name = false;
    for p in params {
        let new_name = param_name(f, &p.text);
        let value: Option<(String, bool)> = match p.origin {
            Some(i) => {
                let old = sig.params.get(i)?;
                if old.text.contains("...") || old.text.starts_with('*') {
                    // Paramètre variadique : tous les arguments restants.
                    let rest: Vec<&str> = positional.iter().skip(i).copied().collect();
                    (!rest.is_empty()).then(|| (rest.join(", "), false))
                } else if let Some(v) = positional.get(i) {
                    Some((v.to_string(), false))
                } else {
                    named.iter().find(|(k, _)| *k == old.name).map(|(_, v)| (v.to_string(), true))
                }
            }
            None => Some((p.value.trim().to_string(), false)).filter(|(v, _)| !v.is_empty()),
        };
        match value {
            Some((v, is_named)) => {
                by_name |= is_named;
                if by_name {
                    let sep = if f == Fam::Php { ": " } else { "=" };
                    out.push(Some(format!("{}{sep}{v}", bare(&new_name))));
                } else {
                    out.push(Some(v));
                }
            }
            None => out.push(None),
        }
    }
    // Arguments absents : en fin de liste, on les omet ; au milieu, la valeur par défaut.
    while out.last().is_some_and(|o| o.is_none()) {
        out.pop();
    }
    let mut list = Vec::new();
    for (i, o) in out.into_iter().enumerate() {
        match o {
            Some(v) => list.push(v),
            None if by_name => {}
            None => {
                let p = &params[i];
                let d = p.origin.and_then(|j| sig.params.get(j)).and_then(|x| x.default.clone()).or_else(|| (!p.value.trim().is_empty()).then(|| p.value.trim().to_string()))?;
                list.push(d);
            }
        }
    }
    let t = text(args, src);
    let (open, close) = if t.starts_with('(') { ("(", ")") } else { ("", "") };
    Some(format!("{open}{}{close}", list.join(", ")))
}

// ------------------------------------------------------------------ déplacer une classe

/// Une classe à déplacer dans son propre fichier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassMove {
    pub name: String,
    /// Ce qu'on retire du fichier (lignes entières, PHPDoc compris).
    pub range: Range<usize>,
    /// Le texte de la classe, PHPDoc compris.
    pub text: String,
    /// namespace et use du fichier, à recopier dans le nouveau.
    pub header: String,
    /// La seule déclaration du fichier ?
    pub alone: bool,
}

/// La classe (interface, trait, enum) de premier niveau sous le curseur.
pub fn class_to_move(lang: Language, root: Node, src: &[u8], pos: usize) -> Option<ClassMove> {
    if lang != Language::Php {
        return None;
    }
    let n = root.descendant_for_byte_range(pos, pos)?;
    let c = ancestors_in(root, n).find(|a| matches!(a.kind(), "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration"))?;
    let top = c.parent().is_some_and(|p| p.kind() == "program" || (p.kind() == "compound_statement" && p.parent().is_some_and(|g| g.kind() == "namespace_definition")));
    if !top {
        return None;
    }
    let name = text(c.child_by_field_name("name")?, src).to_string();
    // PHPDoc et commentaires collés au-dessus.
    let mut start = c.start_byte();
    let mut prev = c.prev_named_sibling();
    while let Some(p) = prev {
        if p.kind() != "comment" {
            break;
        }
        let between = slice(src, p.end_byte()..start);
        if between.matches('\n').count() > 1 {
            break;
        }
        start = p.start_byte();
        prev = p.prev_named_sibling();
    }
    let text_ = slice(src, start..c.end_byte()).to_string();
    let mut a = line_start(src, start);
    if !src[a..start].iter().all(|b| b.is_ascii_whitespace()) {
        a = start;
    }
    let mut b = c.end_byte();
    let le = line_end(src, b);
    if src[b..le].iter().all(|x| x.is_ascii_whitespace()) {
        b = (le + 1).min(src.len());
    }
    // Une ligne vide de part et d'autre : on n'en garde qu'une.
    if a >= 1 && src[..a].ends_with(b"\n\n") {
        let next = line_end(src, b);
        if b < src.len() && src[b..next].iter().all(|x| x.is_ascii_whitespace()) {
            b = (next + 1).min(src.len());
        }
    }
    let mut header = String::new();
    let mut decls = 0;
    let mut stack = vec![root];
    while let Some(x) = stack.pop() {
        match x.kind() {
            "namespace_definition" if x.child_by_field_name("body").is_none() => header.push_str(&format!("{}\n\n", text(x, src))),
            "namespace_use_declaration" => header.push_str(&format!("{}\n", text(x, src))),
            "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" | "function_definition" => decls += 1,
            "expression_statement" | "echo_statement" | "if_statement" | "return_statement" => decls += 1,
            "program" | "compound_statement" => {
                let mut cur = x.walk();
                let mut kids: Vec<Node> = x.named_children(&mut cur).collect();
                kids.reverse();
                stack.extend(kids);
            }
            "namespace_definition" => {
                if let Some(bd) = x.child_by_field_name("body") {
                    stack.push(bd);
                }
            }
            _ => {}
        }
    }
    if header.contains("use ") && !header.ends_with("\n\n") {
        header.push('\n');
    }
    Some(ClassMove { name, range: a..b, text: text_, header, alone: decls <= 1 })
}

/// Le contenu d'un nouveau fichier pour la classe.
pub fn new_class_file(m: &ClassMove) -> String {
    format!("<?php\n\n{}{}\n", m.header, m.text)
}

/// Ajoute la classe à la fin d'un fichier existant.
pub fn append_class(existing: &str, m: &ClassMove) -> String {
    let trimmed = existing.trim_end();
    if let Some(body) = trimmed.strip_suffix("?>") {
        return format!("{}\n\n{}\n?>\n", body.trim_end(), m.text);
    }
    format!("{trimmed}\n\n{}\n", m.text)
}

// ------------------------------------------------------------------ Alt-Entrée

/// Les refactorisations proposées par Alt-Entrée à cet endroit (titres français).
pub fn available(lang: Language, root: Node, src: &[u8], sel: Range<usize>) -> Vec<&'static str> {
    let Some(f) = fam(lang) else { return Vec::new() };
    let mut out = Vec::new();
    // Des instructions ou une expression, au besoin élargies (voir `adjust_method_selection`).
    if sel.start != sel.end && adjust_method_selection(lang, root, src, sel.clone()).is_some() {
        out.push("Extraire une méthode…");
    }
    if !expression_candidates(lang, root, src, sel.clone()).is_empty() {
        out.push("Extraire une variable…");
    }
    if literal_at(lang, root, src, sel.clone()).is_some() {
        out.push("Extraire une constante…");
    }
    if sel.start == sel.end && variable_at(f, root, src, sel.start).is_some() && inline_variable(lang, root, src, sel.start).is_ok() {
        out.push("Intégrer la variable");
    }
    if sel.start == sel.end
        && let Some(n) = root.descendant_for_byte_range(sel.start, sel.start)
        && let Some(d) = ancestors_in(root, n).find(|a| is_decl(a.kind()))
        && d.child_by_field_name("body").is_none_or(|b| sel.start <= b.start_byte())
    {
        out.push("Changer la signature…");
    }
    if sel.start == sel.end
        && let Some(m) = class_to_move(lang, root, src, sel.start)
        && !m.alone
        && root.descendant_for_byte_range(sel.start, sel.start).is_some_and(|n| !ancestors_in(root, n).any(|a| a.kind() == "declaration_list"))
    {
        out.push("Déplacer la classe dans son fichier…");
    }
    if sel.start == sel.end && safedelete::delete_target(lang, root, src, sel.start).is_some() {
        out.push("Suppression sûre…");
    }
    if sel.start == sel.end && !out.contains(&"Intégrer la variable") && inline::inline_offered(lang, root, src, sel.start) {
        out.push("Intégrer la méthode…");
    }
    if sel.start == sel.end && members::on_class_or_member_name(lang, root, src, sel.start) {
        if let Some((parent, public)) = members::quick_offers(lang, root, src, sel.start) {
            if parent {
                out.push("Monter des membres…");
            }
            out.push("Descendre des membres…");
            if public {
                out.push("Extraire une interface…");
            }
        }
    }
    out.dedup();
    out
}

pub mod inline;
pub mod members;
pub mod safedelete;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_inline;
#[cfg(test)]
mod tests_members;
#[cfg(test)]
mod tests_safedelete;
