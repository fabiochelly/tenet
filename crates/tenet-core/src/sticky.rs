//! Défilement collant : les blocs englobants d'une ligne (espace de noms, classe, méthode,
//! fonction anonyme, if, foreach…), pris dans l'arbre Tree-sitter, du plus extérieur au plus
//! intérieur. L'éditeur fige leurs lignes d'en-tête en haut de l'écran quand elles en sortent.

use tree_sitter::{Node, Point, Tree};

/// Un bloc englobant : sa ligne d'en-tête et sa dernière ligne.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub header: usize,
    pub end: usize,
}

/// Les sortes de nœuds qui font un bloc collant, toutes grammaires confondues (PHP, JavaScript,
/// TypeScript, Python, Rust, Lua, Bash…). Les noms sont assez distincts pour une seule liste.
const KINDS: &[&str] = &[
    // Déclarations
    "namespace_definition",
    "class_declaration",
    "abstract_class_declaration",
    "class_definition",
    "class",
    "interface_declaration",
    "trait_declaration",
    "enum_declaration",
    "method_declaration",
    "method_definition",
    "function_definition",
    "function_declaration",
    "generator_function_declaration",
    "function_expression",
    "function",
    "anonymous_function",
    "anonymous_function_creation_expression",
    "arrow_function",
    "lambda",
    "internal_module",
    "module",
    "function_item",
    "impl_item",
    "trait_item",
    "mod_item",
    "struct_item",
    "enum_item",
    "union_item",
    "closure_expression",
    // Contrôle
    "if_statement",
    "if_expression",
    "else_if_clause",
    "elif_clause",
    "else_clause",
    "foreach_statement",
    "for_statement",
    "for_in_statement",
    "for_expression",
    "while_statement",
    "while_expression",
    "loop_expression",
    "do_statement",
    "switch_statement",
    "match_expression",
    "match_statement",
    "match_arm",
    "case_clause",
    "try_statement",
    "catch_clause",
    "except_clause",
    "finally_clause",
    "with_statement",
];

/// Ce nœud fait-il un bloc collant ?
pub fn is_scope_kind(kind: &str) -> bool {
    KINDS.contains(&kind)
}

/// La ligne d'en-tête d'un bloc : celle de son début, sans les attributs, décorateurs et
/// commentaires qui le précèdent (`#[Route]`, `@decorator`).
fn header_row(node: Node) -> usize {
    let mut cursor = node.walk();
    let row = node
        .children(&mut cursor)
        .find(|c| !matches!(c.kind(), "attribute_list" | "attribute_group" | "attribute" | "decorator" | "comment" | "attribute_item"))
        .map_or(node.start_position().row, |c| c.start_position().row);
    row.max(node.start_position().row)
}

/// Dernière ligne d'un nœud qui finit en `end` ; en colonne 0 (fin de ligne incluse), la précédente.
fn last_row(end: Point) -> usize {
    if end.column == 0 && end.row > 0 { end.row - 1 } else { end.row }
}

/// Les blocs qui contiennent `line` et dont l'en-tête est au-dessus d'elle, du plus extérieur
/// au plus intérieur. Deux blocs qui commencent sur la même ligne (`} else if (…) {`) n'en font
/// qu'un : l'extérieur, qui dure le plus. Coût : la profondeur de l'arbre à cette ligne.
pub fn scopes_at(tree: &Tree, line: usize) -> Vec<Scope> {
    scopes_at_with(tree, line, &|n| n.end_position())
}

/// Comme `scopes_at`, la fin des nœuds donnée par `end_of` (voir `fold::EndOf`).
pub fn scopes_at_with(tree: &Tree, line: usize, end_of: crate::fold::EndOf) -> Vec<Scope> {
    let root = tree.root_node();
    // Le nœud le plus profond au début de la ligne (après son retrait : une colonne assez loin
    // pour tomber dans le code, sans dépasser la fin de la ligne).
    let Some(mut node) = root.descendant_for_point_range(Point::new(line, 0), Point::new(line, 0)) else {
        return Vec::new();
    };
    let mut out: Vec<Scope> = Vec::new();
    loop {
        if is_scope_kind(node.kind()) {
            let (header, end) = (header_row(node), last_row(end_of(node)));
            if header < line && end >= line && end > header {
                match out.last_mut() {
                    // Les nœuds viennent de l'intérieur vers l'extérieur : même en-tête, on
                    // garde l'extérieur.
                    Some(s) if s.header == header => s.end = s.end.max(end),
                    _ => out.push(Scope { header, end }),
                }
            }
        }
        match node.parent() {
            Some(p) => node = p,
            None => break,
        }
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use crate::{Document, Language};

    fn headers(lang: Language, text: &str, line: usize) -> Vec<String> {
        let doc = Document::new(text, lang);
        doc.sticky_scopes(line).iter().map(|s| doc.line_text(s.header).trim().to_string()).collect()
    }

    #[test]
    fn php_class_method_if_foreach_closure() {
        let src = "<?php\nnamespace App {\n#[Attr]\nclass Foo\n{\n    public function bar($xs)\n    {\n        foreach ($xs as $x) {\n            if ($x) {\n                $f = function () {\n                    return 1;\n                };\n            } else {\n                echo 2;\n            }\n        }\n    }\n}\n}\n";
        // Ligne 10 : `return 1;`
        assert_eq!(headers(Language::Php, src, 10), ["namespace App {", "class Foo", "public function bar($xs)", "foreach ($xs as $x) {", "if ($x) {", "$f = function () {"]);
        // Ligne 13 : `echo 2;` dans le else (son en-tête est `} else {`).
        assert_eq!(headers(Language::Php, src, 13), ["namespace App {", "class Foo", "public function bar($xs)", "foreach ($xs as $x) {", "if ($x) {", "} else {"]);
        // L'en-tête lui-même n'est pas collant : il est encore à l'écran.
        assert_eq!(headers(Language::Php, src, 5), ["namespace App {", "class Foo"]);
        // Hors de tout bloc.
        assert!(headers(Language::Php, src, 0).is_empty());
    }

    #[test]
    fn javascript_class_method_arrow() {
        let src = "class A {\n  run(list) {\n    list.forEach((x) => {\n      if (x) {\n        go(x);\n      } else if (y) {\n        stop();\n      }\n    });\n  }\n}\n";
        assert_eq!(headers(Language::JavaScript, src, 4), ["class A {", "run(list) {", "list.forEach((x) => {", "if (x) {"]);
        // `} else if (y) {` : un seul en-tête pour le else et son if.
        assert_eq!(headers(Language::JavaScript, src, 6), ["class A {", "run(list) {", "list.forEach((x) => {", "if (x) {", "} else if (y) {"]);
    }

    #[test]
    fn python_class_def_for_with() {
        let src = "class A:\n    @property\n    def f(self):\n        for x in y:\n            with open(x) as h:\n                pass\n        return 1\n";
        assert_eq!(headers(Language::Python, src, 5), ["class A:", "def f(self):", "for x in y:", "with open(x) as h:"]);
        assert_eq!(headers(Language::Python, src, 6), ["class A:", "def f(self):"]);
    }

    #[test]
    fn rust_impl_fn_match() {
        let src = "mod m {\n    impl S {\n        #[inline]\n        fn f(&self) -> u8 {\n            match self.x {\n                0 => {\n                    1\n                }\n                _ => 2,\n            }\n        }\n    }\n}\n";
        assert_eq!(headers(Language::Rust, src, 6), ["mod m {", "impl S {", "fn f(&self) -> u8 {", "match self.x {", "0 => {"]);
        assert_eq!(headers(Language::Rust, src, 8), ["mod m {", "impl S {", "fn f(&self) -> u8 {", "match self.x {"]);
    }
}
