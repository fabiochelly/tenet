//! Les nœuds nommés d'un arbre de syntaxe, relevés une fois dans l'ordre du texte.
//!
//! Descendre un arbre par Tree-sitter coûte cher (un curseur par nœud, chaque enfant
//! reconstruit) : les inspections PHP le faisaient une dizaine de fois par fichier, autant que
//! tout le reste de leur travail. Relevés une fois dans un tableau, les nœuds se reparcourent
//! pour presque rien, chaque inspection dans l'ordre qu'elle attendait ; et le parent d'un nœud
//! s'y lit sans redescendre depuis la racine comme le fait `Node::parent`.

use tree_sitter::Node;

/// Pas de parent dans le relevé : la racine.
const NONE: u32 = u32::MAX;

pub struct Flat<'t> {
    /// Les nœuds nommés en ordre préfixe : un nœud, puis ses enfants nommés (`named_children`)
    /// dans l'ordre, chacun suivi de ses descendants.
    nodes: Vec<Node<'t>>,
    /// Pour chaque nœud, le rang qui suit son dernier descendant.
    end: Vec<u32>,
    /// Pour chaque nœud, le rang de son parent.
    parent: Vec<u32>,
}

impl<'t> Flat<'t> {
    /// Le relevé de `root` et de tous ses descendants nommés. Sans récursion : un arbre profond
    /// de milliers de niveaux passe.
    pub fn new(root: Node<'t>) -> Self {
        let mut nodes = Vec::new();
        let mut parent = Vec::new();
        let mut cursor = root.walk();
        let mut stack: Vec<(Node<'t>, u32)> = vec![(root, NONE)];
        while let Some((n, p)) = stack.pop() {
            let i = nodes.len() as u32;
            nodes.push(n);
            parent.push(p);
            let from = stack.len();
            stack.extend(n.named_children(&mut cursor).map(|c| (c, i)));
            stack[from..].reverse();
        }
        // Chaque descendant suit son parent : en remontant le tableau, la fin d'un nœud est
        // connue avant celle de son parent.
        let mut end: Vec<u32> = (1..=nodes.len() as u32).collect();
        for i in (1..nodes.len()).rev() {
            let p = parent[i] as usize;
            end[p] = end[p].max(end[i]);
        }
        Flat { nodes, end, parent }
    }

    /// La racine du relevé.
    pub fn root(&self) -> Node<'t> {
        self.nodes[0]
    }

    pub fn node(&self, i: usize) -> Node<'t> {
        self.nodes[i]
    }

    /// Le rang qui suit le dernier descendant de `i`.
    pub fn end(&self, i: usize) -> usize {
        self.end[i] as usize
    }

    /// Le nœud `i` et ses descendants, en ordre préfixe.
    pub fn subtree(&self, i: usize) -> &[Node<'t>] {
        &self.nodes[i..self.end[i] as usize]
    }

    /// Les rangs des enfants nommés de `i`, dans l'ordre.
    pub fn children(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let end = self.end[i] as usize;
        let mut j = i + 1;
        std::iter::from_fn(move || {
            (j < end).then(|| {
                let k = j;
                j = self.end[k] as usize;
                k
            })
        })
    }

    /// Le parcours sur pile des inspections, à l'identique :
    /// `pile = [i]; tant que pile.pop() → n : visite(n), et si elle le veut, pile.extend(enfants nommés de n)`.
    /// Les enfants sortent donc du dernier au premier. `visit` rend `false` pour ne pas
    /// descendre sous le nœud.
    pub fn walk(&self, i: usize, mut visit: impl FnMut(usize, Node<'t>) -> bool) {
        let mut stack = vec![i];
        while let Some(i) = stack.pop() {
            if visit(i, self.nodes[i]) {
                stack.extend(self.children(i));
            }
        }
    }

    /// Le parcours dans l'ordre du texte (préfixe) depuis `i` : `skip` rend `true` pour un nœud
    /// à écarter avec ses descendants (jamais appelé sur `i` lui-même).
    pub fn preorder<'a, F: FnMut(Node<'t>) -> bool + 'a>(&'a self, i: usize, mut skip: F) -> impl Iterator<Item = (usize, Node<'t>)> + 'a {
        let end = self.end[i] as usize;
        let mut j = i;
        std::iter::from_fn(move || {
            while j < end {
                let k = j;
                let n = self.nodes[k];
                if k != i && skip(n) {
                    j = self.end[k] as usize;
                    continue;
                }
                j += 1;
                return Some((k, n));
            }
            None
        })
    }

    /// Le rang d'un nœud du relevé (`None` : un nœud anonyme, ou hors du relevé). Les nœuds se
    /// suivent par octet de début croissant : une recherche dichotomique, puis les quelques
    /// nœuds qui commencent au même octet (imbriqués).
    pub fn index(&self, n: Node<'t>) -> Option<usize> {
        let start = n.start_byte();
        let from = self.nodes.partition_point(|x| x.start_byte() < start);
        self.nodes[from..].iter().take_while(|x| x.start_byte() == start).position(|x| x.id() == n.id()).map(|k| from + k)
    }

    /// Le parent d'un nœud, comme `Node::parent`, sans redescendre depuis la racine quand le
    /// nœud est dans le relevé.
    pub fn parent(&self, n: Node<'t>) -> Option<Node<'t>> {
        match self.index(n) {
            Some(i) if self.parent[i] != NONE => Some(self.nodes[self.parent[i] as usize]),
            _ => n.parent(),
        }
    }

    /// Le parent du nœud de rang `i`.
    pub fn parent_of(&self, i: usize) -> Option<usize> {
        (self.parent[i] != NONE).then_some(self.parent[i] as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le relevé rend les mêmes parcours que Tree-sitter, et les mêmes parents.
    #[test]
    fn same_order_and_parents_as_tree_sitter() {
        let src = "<?php\nnamespace A;\nuse B\\C;\nclass K extends P { const X = 1; function f($a, $b = 2) { if ($a = 1) { return [1 => 'a', '1' => 'b']; } $g = function () use ($a) { return $a . $_GET['x']; }; foreach ($_POST as $k => $v) { echo \"x $v\"; } } }\nfunction g() { switch ($x) { case 1: f(); case 2: break; } $o = new K(...); }\n$y = fn($z) => $z + 1;\n<?php if (\n";
        let mut p = tree_sitter::Parser::new();
        p.set_language(&crate::syntax::php_language()).unwrap();
        let tree = p.parse(src, None).unwrap();
        let flat = Flat::new(tree.root_node());
        // Le parcours sur pile de Tree-sitter.
        let mut expected = Vec::new();
        let mut stack = vec![tree.root_node()];
        while let Some(n) = stack.pop() {
            expected.push(n.id());
            let mut c = n.walk();
            stack.extend(n.named_children(&mut c));
        }
        let mut got = Vec::new();
        flat.walk(0, |_, n| {
            got.push(n.id());
            true
        });
        assert_eq!(got, expected);
        // L'ordre du texte, et les parents.
        let mut pre = Vec::new();
        let mut stack = vec![tree.root_node()];
        while let Some(n) = stack.pop() {
            pre.push(n.id());
            let mut c = n.walk();
            let kids: Vec<Node> = n.named_children(&mut c).collect();
            stack.extend(kids.into_iter().rev());
        }
        assert_eq!(flat.preorder(0, |_| false).map(|(_, n)| n.id()).collect::<Vec<_>>(), pre);
        for (i, n) in flat.preorder(0, |_| false) {
            assert_eq!(flat.index(n), Some(i));
            assert_eq!(flat.parent(n).map(|p| p.id()), n.parent().map(|p| p.id()));
            assert_eq!(flat.subtree(i).len(), {
                let mut k = 0;
                let mut stack = vec![n];
                while let Some(x) = stack.pop() {
                    k += 1;
                    let mut c = x.walk();
                    stack.extend(x.named_children(&mut c));
                }
                k
            });
        }
        // Un sous-arbre écarté (les fonctions) : ni lui ni ses descendants.
        let skipped: Vec<&str> = flat.preorder(0, |n| n.kind() == "function_definition").map(|(_, n)| n.kind()).collect();
        assert!(!skipped.contains(&"function_definition") && !skipped.contains(&"switch_statement"));
        assert!(skipped.contains(&"class_declaration"));
    }
}
