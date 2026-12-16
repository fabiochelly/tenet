//! Index d'un fichier pour la recherche de symboles du projet (Ctrl-N, aller à la déclaration)
//! et pour PHPStan : les constantes déclarées par define().

use ropey::Rope;
use tree_sitter::Node;

use crate::Language;
use crate::outline::{ItemKind, outline};
use crate::syntax::Syntax;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// Ligne (à partir de 0) du nom.
    pub line: usize,
    /// Classe contenante, pour une méthode.
    pub container: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SymbolKind {
    Class,
    Method,
    Function,
    Constant,
}

/// `Deserialize` : dans `index_cache` (`guess` est un `&'static str`).
#[derive(Clone, Debug, serde::Serialize)]
pub struct Define {
    pub name: String,
    /// Valeur telle qu'écrite, si c'est un littéral (chaîne, nombre, booléen, null).
    pub literal: Option<String>,
    /// Type déduit de l'expression quand ce n'est pas un littéral (« string », « int »…).
    pub guess: &'static str,
    pub line: usize,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct FileIndex {
    pub symbols: Vec<Symbol>,
    pub defines: Vec<Define>,
    /// Signatures et documentation des fonctions et méthodes du fichier.
    pub sigs: Vec<crate::signature::Signature>,
    /// PHP : classes (héritage, méthodes, constantes) et fonctions, pour les inspections.
    pub php: crate::phpcheck::Decls,
    /// Références à des noms (appels, `->x`, `::x`, `new X`), en minuscules, avec leur nombre :
    /// les compteurs d'usages au-dessus des méthodes.
    pub refs: Vec<(Box<str>, u32)>,
    /// Classes, interfaces, traits : parents et méthodes (hiérarchie des types).
    pub types: Vec<crate::hierarchy::TypeDecl>,
    /// PHP : classes avec membres et types, pour l'inférence (complétion après `->`).
    pub phpt: crate::phptypes::FileTypes,
    /// PHP : ce que le fichier apprend des conventions du projet (voir `beliefs`).
    pub beliefs: crate::beliefs::Facts,
}

pub fn index_text(lang: Language, text: &str) -> FileIndex {
    let rope = Rope::from_str(text);
    let Some(syntax) = Syntax::new(lang, &rope) else {
        return FileIndex::default();
    };
    let mut symbols = Vec::new();
    let mut class: Option<(String, usize)> = None;
    for item in outline(&syntax, &rope) {
        let kind = match item.kind {
            ItemKind::Class => SymbolKind::Class,
            ItemKind::Method => SymbolKind::Method,
            ItemKind::Function => SymbolKind::Function,
            ItemKind::Selector | ItemKind::AtRule => SymbolKind::Class,
        };
        if kind == SymbolKind::Class {
            class = Some((item.name.clone(), item.depth));
        }
        let container = match (&class, kind) {
            (Some((name, depth)), SymbolKind::Method) if item.depth > *depth => Some(name.clone()),
            _ => None,
        };
        symbols.push(Symbol { name: item.name, kind, line: item.line, container });
    }
    let mut defines = Vec::new();
    let mut php = crate::phpcheck::Decls::default();
    let mut phpt = crate::phptypes::FileTypes::default();
    let mut beliefs = crate::beliefs::Facts::default();
    if lang == Language::Php
        && let Some(tree) = syntax.tree()
    {
        collect_defines(tree.root_node(), text.as_bytes(), &mut defines);
        php = crate::phpcheck::declarations(tree.root_node(), text.as_bytes());
        phpt = crate::phptypes::extract(tree.root_node(), text.as_bytes());
        beliefs = crate::beliefs::facts(tree.root_node(), text.as_bytes());
        for d in &defines {
            symbols.push(Symbol { name: d.name.clone(), kind: SymbolKind::Constant, line: d.line, container: None });
        }
        collect_consts(tree.root_node(), text.as_bytes(), &mut symbols);
    }
    let sigs = crate::signature::signatures(&syntax, &rope, lang);
    let types = match syntax.tree() {
        Some(tree) if crate::hierarchy::Family::of(lang).is_some() => crate::hierarchy::type_decls(lang, tree.root_node(), text.as_bytes()),
        _ => Vec::new(),
    };
    FileIndex { symbols, defines, sigs, php, refs: references(text), types, phpt, beliefs }
}

/// Les noms référencés dans un texte : suivis de `(`, ou précédés de `->`, `?->`, `::`, `.`
/// ou `new`, sauf les déclarations (`function x(`, `def x(`). Un balayage d'octets, sans
/// arbre : quelques ms pour un gros fichier.
///
/// À part, sous leur propre clé, les noms appelés par une chaîne : `x@` pour `'x@Classe'`
/// (appel de méthode par un moteur JS), `'x'` pour un nom seul entre guillemets (rappel
/// `[$this, 'x']`, `call_user_func('x')`). Ils font qu'une méthode n'est pas « inutilisée ».
pub fn references(text: &str) -> Vec<(Box<str>, u32)> {
    let b = text.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    let mut counts: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut i = 0;
    while i < b.len() {
        if !ident(b[i]) || b[i].is_ascii_digit() || (i > 0 && (ident(b[i - 1]) || b[i - 1] == b'$')) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && ident(b[i]) {
            i += 1;
        }
        let word = &text[start..i];
        if word.len() < 2 {
            continue;
        }
        // Ce qui précède (espaces sautés) et ce qui suit.
        let mut p = start;
        while p > 0 && (b[p - 1] == b' ' || b[p - 1] == b'\t') {
            p -= 1;
        }
        let before = &b[..p];
        let mut n = i;
        while n < b.len() && (b[n] == b' ' || b[n] == b'\t') {
            n += 1;
        }
        let call = n < b.len() && b[n] == b'(';
        let member = before.ends_with(b"->") || before.ends_with(b"::") || (before.ends_with(b".") && !before.ends_with(b".."));
        let new = before.len() >= 3 && before.ends_with(b"new") && (before.len() == 3 || !ident(before[before.len() - 4]));
        let decl = ["function", "def", "fn", "fun"].iter().any(|k| before.ends_with(k.as_bytes()) && (before.len() == k.len() || !ident(before[before.len() - k.len() - 1])));
        if (call || member || new) && !decl {
            *counts.entry(word.to_ascii_lowercase()).or_default() += 1;
        }
        let quote = |c: u8| c == b'\'' || c == b'"' || c == b'`';
        if i + 1 < b.len() && b[i] == b'@' && ident(b[i + 1]) {
            *counts.entry(format!("{}@", word.to_ascii_lowercase())).or_default() += 1;
        } else if start > 0 && quote(b[start - 1]) && i < b.len() && b[i] == b[start - 1] {
            *counts.entry(format!("'{}'", word.to_ascii_lowercase())).or_default() += 1;
        }
    }
    let mut v: Vec<(Box<str>, u32)> = counts.into_iter().map(|(k, n)| (k.into_boxed_str(), n)).collect();
    v.sort();
    v
}

fn node_text<'a>(node: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[node.byte_range()]).unwrap_or("")
}

fn collect_defines(root: Node, src: &[u8], out: &mut Vec<Define>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "function_call_expression" {
            if let (Some(f), Some(args)) = (node.child_by_field_name("function"), node.child_by_field_name("arguments"))
                && node_text(f, src).trim_start_matches('\\').eq_ignore_ascii_case("define")
            {
                let mut c = args.walk();
                let list: Vec<Node> = args.named_children(&mut c).filter(|n| n.kind() == "argument").collect();
                if let (Some(name), Some(value)) = (list.first(), list.get(1)) {
                    let name_node = name.named_child(0).unwrap_or(*name);
                    let raw = node_text(name_node, src);
                    if matches!(name_node.kind(), "string" | "encapsed_string") && raw.len() >= 2 && !raw.contains('$') {
                        let value = value.named_child(0).unwrap_or(*value);
                        let (literal, guess) = classify(value, src);
                        out.push(Define { name: raw[1..raw.len() - 1].to_string(), literal, guess, line: node.start_position().row });
                    }
                }
            }
            continue;
        }
        let mut c = node.walk();
        let children: Vec<Node> = node.children(&mut c).collect();
        stack.extend(children.into_iter().rev());
    }
}

/// Les constantes `const X = …` hors des classes (niveau du fichier ou d'un espace de noms) :
/// des cibles de « aller à la déclaration » et de l'infobulle de survol. PHPStan les connaît
/// déjà : elles ne vont pas dans `defines`.
fn collect_consts(root: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            match ch.kind() {
                "const_declaration" => {
                    let mut cc = ch.walk();
                    for el in ch.named_children(&mut cc).filter(|e| e.kind() == "const_element") {
                        if let Some(nm) = el.named_child(0) {
                            out.push(Symbol { name: node_text(nm, src).to_string(), kind: SymbolKind::Constant, line: nm.start_position().row, container: None });
                        }
                    }
                }
                "namespace_definition" | "compound_statement" => stack.push(ch),
                _ => {}
            }
        }
    }
}

/// Un littéral recopiable tel quel, sinon le type probable de l'expression.
fn classify(node: Node, src: &[u8]) -> (Option<String>, &'static str) {
    // Les parenthèses sans récursion (`((((…))))` sur des milliers de niveaux).
    let mut node = node;
    while node.kind() == "parenthesized_expression" {
        match node.named_child(0) {
            Some(n) => node = n,
            None => return (None, "mixed"),
        }
    }
    let text = node_text(node, src);
    match node.kind() {
        "string" | "integer" | "float" | "boolean" | "null" => (Some(text.to_string()), ""),
        "encapsed_string" if !text.contains('$') && !text.contains('{') => (Some(text.to_string()), ""),
        "unary_op_expression" if text.trim_start_matches('-').trim().parse::<f64>().is_ok() => (Some(text.to_string()), ""),
        "encapsed_string" | "heredoc" | "nowdoc" => (None, "string"),
        "binary_expression" => {
            let op = node.child_by_field_name("operator").map(|o| node_text(o, src)).unwrap_or("");
            match op {
                "." => (None, "string"),
                "+" | "-" | "*" | "/" | "%" | "**" | "<<" | ">>" | "|" | "&" | "^" => (None, "int|float"),
                "==" | "===" | "!=" | "!==" | "<" | ">" | "<=" | ">=" | "&&" | "||" | "and" | "or" => (None, "bool"),
                _ => (None, "mixed"),
            }
        }
        "array_creation_expression" => (None, "array"),
        _ => (None, "mixed"),
    }
}

#[cfg(test)]
mod refs_tests {
    #[test]
    fn counts_calls_but_not_declarations() {
        let r = super::references("<?php\nclass A { function load() { $this->load(); self::make(); return new Item(); } }\nload ( ); $x->total; $s = 'a'.trim($b);\n");
        let get = |k: &str| r.iter().find(|(n, _)| &**n == k).map(|x| x.1).unwrap_or(0);
        assert_eq!(get("load"), 2);
        assert_eq!(get("make"), 1);
        assert_eq!(get("item"), 1);
        assert_eq!(get("total"), 1);
        assert_eq!(get("trim"), 1);
        assert_eq!(get("function"), 0);
    }

    #[test]
    fn counts_names_called_by_strings() {
        let r = super::references("call('save@Client', x); cb = [$this, 'refresh']; \"mail@example\"; 'two words'");
        let get = |k: &str| r.iter().find(|(n, _)| &**n == k).map(|x| x.1).unwrap_or(0);
        assert_eq!(get("save@"), 1);
        assert_eq!(get("'refresh'"), 1);
        assert_eq!(get("'two'"), 0);
        assert_eq!(get("save"), 0);
    }
}

#[cfg(test)]
mod deep_tests {
    #[test]
    fn deeply_parenthesized_define_does_not_overflow_the_stack() {
        let src = format!("<?php\ndefine('A', {}1{});\n", "(".repeat(20_000), ")".repeat(20_000));
        let index = std::thread::Builder::new().stack_size(256 << 10).spawn(move || super::index_text(crate::Language::Php, &src)).unwrap().join().unwrap();
        assert_eq!(index.defines[0].literal.as_deref(), Some("1"));
    }
}

#[cfg(test)]
mod const_tests {
    #[test]
    fn top_level_consts_are_symbols_but_not_defines() {
        let index = super::index_text(crate::Language::Php, "<?php\nnamespace App {\n    const LIMITS = [1, 2];\n}\nclass A { const B = 1; }\ndefine('C', 2);\n");
        let consts: Vec<(&str, usize)> = index.symbols.iter().filter(|s| s.kind == super::SymbolKind::Constant).map(|s| (s.name.as_str(), s.line)).collect();
        assert_eq!(consts, [("C", 5), ("LIMITS", 2)]);
        assert_eq!(index.defines.len(), 1);
    }
}
