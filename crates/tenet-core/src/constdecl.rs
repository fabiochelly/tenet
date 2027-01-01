//! La déclaration d'une constante (`const x = …`) sous le curseur et ses usages. Les constantes
//! ne sont pas dans la structure du fichier (`outline`) : Ctrl-clic ne savait pas qu'il était
//! sur une déclaration. En JavaScript et TypeScript, la portée est suivie : une constante d'une
//! fonction, d'un bloc ou d'un module qui ne l'exporte pas n'a d'usages que là, homonymes
//! exclus.

use std::collections::HashSet;
use std::ops::Range;

use tree_sitter::Node;

use crate::Language;
use crate::usages::UsageKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConstDecl {
    /// Visible dans ce fichier seulement : ses usages (octets), dans l'ordre du texte.
    Local(Vec<(Range<usize>, UsageKind)>),
    /// Une constante de classe PHP : ses usages se cherchent par type.
    Member,
    /// Visible d'autres fichiers : à chercher dans le projet.
    Project,
}

/// Le nom qui occupe `name` (octets) est-il celui d'une constante (ou variable JavaScript)
/// déclarée là ?
pub fn declared_at(lang: Language, root: Option<Node>, src: &str, name: Range<usize>) -> Option<ConstDecl> {
    let word = src.get(name.clone()).filter(|w| !w.is_empty())?;
    match (lang, root) {
        (Language::JavaScript | Language::TypeScript | Language::Tsx, Some(root)) => js(root, src, word, name.start),
        (Language::Php, Some(root)) => php(root, name.start).or_else(|| textual(src, &name)),
        _ => textual(src, &name),
    }
}

fn php(root: Node, at: usize) -> Option<ConstDecl> {
    let n = root.descendant_for_byte_range(at, at + 1)?;
    let el = n.parent().filter(|p| p.kind() == "const_element" && p.named_child(0).is_some_and(|c| c.id() == n.id()))?;
    let owner = el.parent()?.parent()?;
    Some(if matches!(owner.kind(), "declaration_list" | "enum_declaration_list") { ConstDecl::Member } else { ConstDecl::Project })
}

/// Sans arbre qui le dise (autres langages, `<script>` d'une page) : `const x =`,
/// `const X: T =`, `const int X =`, `const x int =`.
fn textual(src: &str, name: &Range<usize>) -> Option<ConstDecl> {
    let start = src[..name.start].rfind('\n').map_or(0, |i| i + 1);
    let end = src[name.end..].find('\n').map_or(src.len(), |i| name.end + i);
    let before = &src[start..name.start];
    if !before.ends_with([' ', '\t']) {
        return None;
    }
    let is_type = |w: &str| w.chars().all(|c| c.is_alphanumeric() || "_:<>*&?\\".contains(c));
    before.split_whitespace().rev().take_while(|w| is_type(w)).find(|w| *w == "const")?;
    let assigned = |s: &str| (s.starts_with('=') && !s.starts_with("==") && !s.starts_with("=>")) || (s.starts_with(':') && !s.starts_with("::"));
    let after = src[name.end..end].trim_start();
    let typed = after.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_').trim_start();
    (assigned(after) || (typed.starts_with('=') && assigned(typed))).then_some(ConstDecl::Project)
}

/// Une portée : celle qui la contient, et si elle retient les `var`.
struct Scope {
    parent: Option<usize>,
    function: bool,
}

/// Le nom rencontré sous ce nœud y est déclaré, dans cette portée.
#[derive(Clone, Copy)]
struct Binds {
    scope: usize,
    /// Par `const x`, `let x`, `const [x]` : ni paramètre, ni import, ni `const { x }`, dont la
    /// déclaration est ailleurs (la propriété).
    variable: bool,
}

const JS_FUNCTIONS: &[&str] = &[
    "function_declaration",
    "generator_function_declaration",
    "function_expression",
    "generator_function",
    "arrow_function",
    "method_definition",
    "function_signature",
    "method_signature",
    "abstract_method_signature",
    "call_signature",
    "construct_signature",
    "function_type",
    "constructor_type",
];
const JS_BLOCKS: &[&str] = &["statement_block", "for_statement", "for_in_statement", "catch_clause", "switch_body", "class_static_block", "class"];

/// Un seul parcours, sans récursion (fichiers minifiés, arbres profonds) : chaque occurrence du
/// nom avec sa portée, et les portées qui le déclarent ; puis chaque occurrence est rendue à la
/// portée la plus proche qui le déclare.
fn js(root: Node, src: &str, word: &str, at: usize) -> Option<ConstDecl> {
    let mut scopes = vec![Scope { parent: None, function: true }];
    let mut declaring: HashSet<usize> = HashSet::new();
    let mut found: Vec<(Range<usize>, usize, UsageKind)> = Vec::new();
    let mut target = None;
    let (mut module, mut exported) = (false, false);
    let mut cursor = root.walk();
    // Nœud, parent, portée, déclaration en cours, sous un `export`.
    let mut stack: Vec<(Node, Option<Node>, usize, Option<Binds>, bool)> = vec![(root, None, 0, None, false)];
    while let Some((n, parent, outer, binds, export)) = stack.pop() {
        let kind = n.kind();
        let field = |f: &str| n.child_by_field_name(f).map(|x| x.id());
        if matches!(kind, "identifier" | "shorthand_property_identifier" | "shorthand_property_identifier_pattern" | "type_identifier") {
            if src.get(n.byte_range()) != Some(word) {
                continue;
            }
            if let Some(b) = binds {
                declaring.insert(b.scope);
                if n.start_byte() == at && b.variable {
                    target = Some(b.scope);
                    exported |= export && b.scope == 0;
                } else if b.scope == 0 && export {
                    exported = true;
                }
                found.push((n.byte_range(), outer, UsageKind::Declaration));
                continue;
            }
            // Un type homonyme n'est pas la constante.
            if kind == "type_identifier" {
                continue;
            }
            let is = |f: &str| parent.and_then(|p| p.child_by_field_name(f)).is_some_and(|x| x.id() == n.id());
            let use_kind = match parent.map_or("", |p| p.kind()) {
                "call_expression" if is("function") => UsageKind::Call,
                "new_expression" if is("constructor") => UsageKind::New,
                "assignment_expression" | "augmented_assignment_expression" | "for_in_statement" if is("left") => UsageKind::Write,
                "update_expression" => UsageKind::Write,
                // `export { x }`, `export default x`.
                "export_specifier" if !is("name") => continue,
                "export_specifier" | "export_statement" => {
                    exported = true;
                    UsageKind::Read
                }
                _ => UsageKind::Read,
            };
            found.push((n.byte_range(), outer, use_kind));
            continue;
        }
        let mut export = export;
        match kind {
            "import_statement" => module = true,
            "export_statement" => {
                module = true;
                // `export { x } from './y'` ne parle pas du `x` d'ici.
                if field("source").is_some() {
                    continue;
                }
                export = true;
            }
            _ => {}
        }
        let function = JS_FUNCTIONS.contains(&kind);
        let scope = if function || JS_BLOCKS.contains(&kind) {
            scopes.push(Scope { parent: Some(outer), function: function || kind == "class_static_block" });
            scopes.len() - 1
        } else {
            outer
        };
        if function || kind == "statement_block" {
            export = false;
        }
        let holder = |mut s: usize| {
            while !scopes[s].function {
                s = scopes[s].parent.unwrap_or(0);
            }
            s
        };
        let bind = |scope: usize, variable: bool| Some(Binds { scope, variable });
        // Le champ qui porte le nom déclaré, et ce qu'il déclare ; None : tous les enfants.
        let (named, b): (Option<&[&str]>, Option<Binds>) = match kind {
            "variable_declarator" => {
                let var = parent.is_some_and(|p| p.kind() == "variable_declaration");
                (Some(&["name"]), bind(if var { holder(scope) } else { scope }, true))
            }
            // `for (const x of xs)` ; sans mot-clé, une écriture.
            "for_in_statement" => {
                let word = n.child_by_field_name("kind").map(|k| k.kind());
                (Some(&["left"]), word.and_then(|w| bind(if w == "var" { holder(scope) } else { scope }, true)))
            }
            "function_declaration" | "generator_function_declaration" | "function_signature" | "class_declaration" | "abstract_class_declaration" | "enum_declaration" | "internal_module" => (Some(&["name"]), bind(outer, false)),
            "function_expression" | "generator_function" | "class" => (Some(&["name"]), bind(scope, false)),
            "arrow_function" | "catch_clause" => (Some(&["parameter"]), bind(scope, false)),
            "formal_parameters" | "import_clause" | "named_imports" | "namespace_import" => (None, bind(scope, false)),
            "import_specifier" => (Some(if field("alias").is_some() { &["alias"] } else { &["name"] }), bind(scope, false)),
            "required_parameter" | "optional_parameter" => (Some(&["pattern"]), binds),
            "array_pattern" | "rest_pattern" => (None, binds),
            "object_pattern" => (None, binds.map(|b| Binds { variable: false, ..b })),
            "pair_pattern" => (Some(&["value"]), binds),
            "assignment_pattern" | "object_assignment_pattern" => (Some(&["left"]), binds),
            _ => (Some(&[]), None),
        };
        let named = named.map(|fs| fs.iter().filter_map(|f| field(f)).collect::<Vec<_>>());
        for ch in n.named_children(&mut cursor) {
            let b = b.filter(|_| named.as_ref().is_none_or(|ids| ids.contains(&ch.id())));
            stack.push((ch, Some(n), scope, b, export));
        }
    }
    let target = target?;
    // Au plus haut d'un script sans import ni export, une constante est visible des autres
    // scripts (ou de `module.exports`).
    if target == 0 && (exported || !module) {
        return Some(ConstDecl::Project);
    }
    let owner = |mut s: usize| loop {
        if declaring.contains(&s) {
            return Some(s);
        }
        s = scopes[s].parent?;
    };
    let mut uses: Vec<_> = found.into_iter().filter(|(_, s, k)| *k != UsageKind::Declaration && owner(*s) == Some(target)).map(|(r, _, k)| (r, k)).collect();
    uses.sort_by_key(|u| u.0.start);
    Some(ConstDecl::Local(uses))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le curseur est sur le premier `|` (retiré) ; les usages locaux rendus en (ligne, genre).
    fn at(lang: Language, src: &str) -> Option<Result<Vec<(usize, UsageKind)>, ConstDecl>> {
        let start = src.find('|').unwrap();
        let src = src.replacen('|', "", 1);
        let end = start + src[start..].find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap();
        let tree = crate::refactor::parse(lang, &src);
        declared_at(lang, tree.as_ref().map(|t| t.root_node()), &src, start..end).map(|d| match d {
            ConstDecl::Local(v) => Ok(v.into_iter().map(|(r, k)| (src[..r.start].matches('\n').count(), k)).collect()),
            other => Err(other),
        })
    }

    use UsageKind::{Call, Read, Write};

    #[test]
    fn js_const_in_function_skips_homonyms() {
        let src = "function f(a) {\n  const |x = a + 1;\n  g(x);\n  [1].map(x => x + 1);\n  { const x = 3; h(x); }\n  const o = { x, y: o.x };\n  return () => x();\n}\nconst x = 2;\ng(x);\n";
        for lang in [Language::JavaScript, Language::TypeScript, Language::Tsx] {
            assert_eq!(at(lang, src), Some(Ok(vec![(2, Read), (5, Read), (6, Call)])), "{lang:?}");
        }
    }

    #[test]
    fn js_module_const() {
        let ts = Language::TypeScript;
        assert_eq!(at(ts, "import a from 'a';\nconst |x: number = a;\nfunction f(y = x, z: typeof x) { return `${x}`; }\n"), Some(Ok(vec![(2, Read), (2, Read), (2, Read)])));
        // Exportée, d'une façon ou d'une autre, ou script sans module : dans le projet.
        for src in ["export const |x = 1;\n", "import 'a';\nconst |x = 1;\nexport { x };\n", "import 'a';\nconst |x = 1;\nexport default x;\n", "const |x = 1;\nmodule.exports = { x };\n"] {
            assert_eq!(at(ts, src), Some(Err(ConstDecl::Project)), "{src}");
        }
        // Une constante dans une fonction exportée n'est pas exportée.
        assert_eq!(at(ts, "export function f() {\n  const |x = 1;\n  return x;\n}\n"), Some(Ok(vec![(2, Read)])));
        assert_eq!(at(ts, "export const f = () => {\n  const |x = 1;\n  return x;\n};\n"), Some(Ok(vec![(2, Read)])));
    }

    #[test]
    fn js_other_declarations() {
        let js = Language::JavaScript;
        assert_eq!(at(js, "function f() {\n  if (a) { var |x = 1; }\n  x = 2;\n  x++;\n}\n"), Some(Ok(vec![(2, Write), (3, Write)])));
        assert_eq!(at(js, "function f() {\n  const [a, |b] = g();\n  b(a);\n}\n"), Some(Ok(vec![(2, Call)])));
        assert_eq!(at(js, "function f() {\n  for (const |x of xs) {\n    g(x);\n  }\n  g(x);\n}\n"), Some(Ok(vec![(2, Read)])));
        // Un usage, une affectation, un paramètre, une propriété : pas une constante déclarée.
        for src in ["const x = 1;\ng(|x);\n", "|x = 1;\n", "function f(|x) {}\n", "const { |x } = o;\n", "const o = { |x: 1 };\n", "const y = |x;\n"] {
            assert_eq!(at(js, src), None, "{src}");
        }
    }

    #[test]
    fn php_and_others() {
        let php = Language::Php;
        assert_eq!(at(php, "<?php\nclass A { const |X = 1; }\n"), Some(Err(ConstDecl::Member)));
        assert_eq!(at(php, "<?php\nclass A { public const string |X = 'a'; }\n"), Some(Err(ConstDecl::Member)));
        assert_eq!(at(php, "<?php\nconst |X = 1;\n"), Some(Err(ConstDecl::Project)));
        assert_eq!(at(php, "<?php\nclass A { const Y = |X; }\n"), None);
        assert_eq!(at(php, "<script>\nconst |x = 1;\n</script>\n"), Some(Err(ConstDecl::Project)));
        assert_eq!(at(Language::Rust, "pub const |X: usize = 1;\n"), Some(Err(ConstDecl::Project)));
        for src in ["let a = X as *const |T;\n", "const fn |f() {}\n", "const Y: usize = |X;\n", "if a == |X {}\n"] {
            assert_eq!(at(Language::Rust, src), None, "{src}");
        }
    }
}
