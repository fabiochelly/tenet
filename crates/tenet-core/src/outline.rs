//! Structure du fichier : classes, méthodes, fonctions. Sert aux séparateurs de méthodes,
//! à la navigation de méthode en méthode et, plus tard, à la vue structure.

use ropey::Rope;
use tree_sitter::{Node, QueryCursor, StreamingIterator};

use crate::syntax::{RopeText, Syntax};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Class,
    Method,
    Function,
}

#[derive(Clone, Debug)]
pub struct OutlineItem {
    pub kind: ItemKind,
    pub name: String,
    /// Ligne du nom (cible de la navigation).
    pub line: usize,
    /// Première ligne de l'élément, décorateurs et commentaire de doc compris (place du séparateur).
    pub top_line: usize,
    /// Dernière ligne de l'élément (accolade ou dernière instruction).
    pub end_line: usize,
    pub depth: usize,
}

/// Remonte au-dessus des décorateurs (Python) et des commentaires collés à l'élément.
fn top_of(node: Node) -> usize {
    let mut node = node;
    if let Some(parent) = node.parent()
        && parent.kind() == "decorated_definition"
    {
        node = parent;
    }
    let mut top = node.start_position().row;
    let mut prev = node.prev_sibling();
    while let Some(p) = prev {
        if p.kind() == "comment" && p.end_position().row + 1 >= top {
            top = p.start_position().row;
            prev = p.prev_sibling();
        } else {
            break;
        }
    }
    top
}

/// Dernière ligne d'un nœud : celle de son dernier caractère.
fn end_of(node: Node) -> usize {
    let end = node.end_position();
    if end.column == 0 && end.row > node.start_position().row { end.row - 1 } else { end.row }
}

pub fn outline(syntax: &Syntax, rope: &Rope) -> Vec<OutlineItem> {
    let (Some(query), Some(tree)) = (&syntax.config.outline, syntax.tree()) else {
        return Vec::new();
    };
    let names = query.capture_names();
    let mut items = Vec::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(query, tree.root_node(), RopeText(rope));
    while let Some(m) = matches.next() {
        let (mut def, mut name, mut kind) = (None, None, None);
        for cap in m.captures() {
            match names[cap.index as usize] {
                "name" => name = Some(cap.node),
                "class" => (def, kind) = (Some(cap.node), Some(ItemKind::Class)),
                "method" => (def, kind) = (Some(cap.node), Some(ItemKind::Method)),
                "function" => (def, kind) = (Some(cap.node), Some(ItemKind::Function)),
                _ => {}
            }
        }
        let (Some(def), Some(name), Some(mut kind)) = (def, name, kind) else {
            continue;
        };
        // Une fonction Python dans une classe est une méthode.
        let mut depth = 0;
        let mut up = def.parent();
        while let Some(p) = up {
            if matches!(p.kind(), "class_definition" | "class_declaration" | "class_body" | "declaration_list") {
                depth += 1;
                if kind == ItemKind::Function && p.kind() == "class_definition" {
                    kind = ItemKind::Method;
                }
            }
            up = p.parent();
        }
        let r = name.byte_range();
        let text = rope.byte_slice(r.start..r.end.min(rope.len_bytes())).to_string();
        items.push(OutlineItem { kind, name: text, line: name.start_position().row, top_line: top_of(def), end_line: end_of(def), depth: depth.min(8) });
    }
    items.sort_by_key(|i| i.line);
    items.dedup_by(|a, b| a.line == b.line && a.name == b.name);
    items
}
