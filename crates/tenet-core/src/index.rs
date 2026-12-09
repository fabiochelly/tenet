//! Index d'un fichier pour la recherche de symboles du projet (Ctrl-N, aller à la déclaration)
//! et pour PHPStan : les constantes déclarées par define().

use ropey::Rope;
use tree_sitter::Node;

use crate::Language;
use crate::outline::{ItemKind, outline};
use crate::syntax::Syntax;

#[derive(Clone, Debug)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// Ligne (à partir de 0) du nom.
    pub line: usize,
    /// Classe contenante, pour une méthode.
    pub container: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymbolKind {
    Class,
    Method,
    Function,
    Constant,
}

#[derive(Clone, Debug)]
pub struct Define {
    pub name: String,
    /// Valeur telle qu'écrite, si c'est un littéral (chaîne, nombre, booléen, null).
    pub literal: Option<String>,
    /// Type déduit de l'expression quand ce n'est pas un littéral (« string », « int »…).
    pub guess: &'static str,
    pub line: usize,
}

#[derive(Clone, Debug, Default)]
pub struct FileIndex {
    pub symbols: Vec<Symbol>,
    pub defines: Vec<Define>,
    /// Signatures et documentation des fonctions et méthodes du fichier.
    pub sigs: Vec<crate::signature::Signature>,
    /// PHP : classes (héritage, méthodes, constantes) et fonctions, pour les inspections.
    pub php: crate::phpcheck::Decls,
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
    if lang == Language::Php
        && let Some(tree) = syntax.tree()
    {
        collect_defines(tree.root_node(), text.as_bytes(), &mut defines);
        php = crate::phpcheck::declarations(tree.root_node(), text.as_bytes());
        for d in &defines {
            symbols.push(Symbol { name: d.name.clone(), kind: SymbolKind::Constant, line: d.line, container: None });
        }
    }
    let sigs = crate::signature::signatures(&syntax, &rope, lang);
    FileIndex { symbols, defines, sigs, php }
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

/// Un littéral recopiable tel quel, sinon le type probable de l'expression.
fn classify(node: Node, src: &[u8]) -> (Option<String>, &'static str) {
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
        "parenthesized_expression" => node.named_child(0).map_or((None, "mixed"), |n| classify(n, src)),
        _ => (None, "mixed"),
    }
}
