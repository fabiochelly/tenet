//! Repliage : les régions repliables viennent de l'arbre syntaxique (blocs entre accolades,
//! tableaux, listes d'arguments, commentaires sur plusieurs lignes, blocs Python, éléments HTML).

use tree_sitter::{Node, Point, Tree};

/// La fin d'un nœud, telle que l'arbre la donne, ou corrigée : dans un gros fichier, l'arbre ne
/// couvre qu'une fenêtre et un bloc qui la dépasse y finit à son bord (voir `window::Whole::end_of`).
pub type EndOf<'a> = &'a dyn Fn(Node) -> Point;

fn tree_end(node: Node) -> Point {
    node.end_position()
}

/// Catégories de régions, par ordre de préférence quand plusieurs commencent sur la même ligne.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Rank {
    Other,
    Bracket,
    PythonBlock,
}

/// Dernière ligne de la région repliable qui commence sur `line` (la ligne reste visible, les
/// suivantes jusqu'à celle-ci comprise sont cachées).
pub fn fold_end(tree: &Tree, line: usize) -> Option<usize> {
    fold_end_with(tree, line, &tree_end)
}

/// Comme `fold_end`, la fin des nœuds donnée par `end_of`.
pub fn fold_end_with(tree: &Tree, line: usize, end_of: EndOf) -> Option<usize> {
    let mut best: Option<(Rank, usize)> = None;
    visit(tree.root_node(), line, &mut best, end_of);
    best.map(|(_, end)| end).filter(|&end| end > line)
}

fn consider(node: Node, line: usize, best: &mut Option<(Rank, usize)>, end_of: EndOf) {
    let first = node.kind().chars().next().unwrap_or(' ');
    // Un bloc Python commence à la ligne suivante : on le rattache à la ligne d'en-tête.
    let mut cursor = node.walk();
    let block = node.children(&mut cursor).find(|c| c.kind() == "block" && c.start_position().row > line);
    let (rank, end) = if let Some(b) = block {
        (Rank::PythonBlock, end_of(b).row)
    } else if matches!(first, '{' | '[' | '(') || node.child(0).is_some_and(|c| matches!(c.kind(), "{" | "[" | "(")) {
        if node.start_position().row != line {
            return;
        }
        (Rank::Bracket, closing_row(end_of(node)))
    } else {
        if node.start_position().row != line {
            return;
        }
        (Rank::Other, closing_row(end_of(node)))
    };
    if end <= line {
        return;
    }
    if best.is_none_or(|(r, e)| rank > r || (rank == r && end > e)) {
        *best = Some((rank, end));
    }
}

/// Dernière ligne d'un nœud qui finit en `end` ; en colonne 0 (fin de ligne incluse), la précédente.
fn closing_row(end: Point) -> usize {
    if end.column == 0 && end.row > 0 { end.row - 1 } else { end.row }
}

/// Les nœuds qui touchent `line`, en profondeur d'abord et dans l'ordre du texte. Sans
/// récursion : un fichier imbriqué sur des milliers de niveaux (JSON généré) ferait déborder la
/// pile.
fn visit(node: Node, line: usize, best: &mut Option<(Rank, usize)>, end_of: EndOf) {
    let mut stack = vec![node];
    let mut cursor = node.walk();
    let mut children = Vec::new();
    while let Some(n) = stack.pop() {
        children.clear();
        // Droit au premier enfant qui atteint la ligne : un fichier de milliers de fonctions
        // à plat ferait passer chaque ligne affichée sur tous les frères qui la précèdent.
        cursor.reset(n);
        if cursor.goto_first_child_for_point(tree_sitter::Point::new(line, 0)).is_some() {
            loop {
                let child = cursor.node();
                let (s, e) = (child.start_position().row, child.end_position().row);
                if s > line {
                    break;
                }
                if e >= line {
                    children.push(child);
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        // À l'envers sur la pile : le premier enfant sort le premier.
        for &child in children.iter().rev() {
            stack.push(child);
        }
        // L'ordre de la version récursive : chaque enfant est examiné avant ses descendants,
        // et ses frères après eux. `consider` au dépilement le respecte.
        if n != node {
            let (s, e) = (n.start_position().row, n.end_position().row);
            if s == line && e > line {
                consider(n, line, best, end_of);
            }
        }
    }
}

/// Ligne d'ouverture de la plus petite région repliable qui contient `line` (Ctrl-moins).
pub fn enclosing_fold_start(tree: &Tree, line: usize) -> Option<usize> {
    enclosing_fold_start_with(tree, line, &tree_end)
}

/// Comme `enclosing_fold_start`, la fin des nœuds donnée par `end_of`.
pub fn enclosing_fold_start_with(tree: &Tree, line: usize, end_of: EndOf) -> Option<usize> {
    let point = tree_sitter::Point::new(line, 0);
    let mut node = tree.root_node().descendant_for_point_range(point, tree_sitter::Point::new(line, usize::MAX))?;
    loop {
        let start = node.start_position().row;
        if node.parent().is_none() {
            return None;
        }
        if start < line || end_of(node).row > line {
            // La région de la ligne d'ouverture de ce nœud doit couvrir `line`.
            if let Some(end) = fold_end_with(tree, start, end_of)
                && end >= line
                && start <= line
                && (start < line || end > line)
            {
                return Some(start);
            }
        }
        node = node.parent()?;
    }
}

/// Erreurs de syntaxe : nœuds ERROR et éléments manquants. Plages en octets.
pub fn syntax_errors(tree: &Tree, limit: usize) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out = Vec::new();
    // Bash : la grammaire ne connaît pas toutes les formes de `${…}` (calcul dans une
    // sous-chaîne `${f:i++%10:1}`, parenthèses dans `${X:+ (texte)}`) et y voit des erreurs
    // que bash accepte. Dans une chaîne entre guillemets ou un `${…}`, rien d'autre ne peut être
    // faux : ces erreurs-là sont écartées (un guillemet ou une accolade non fermés restent
    // signalés plus haut dans l'arbre).
    let bash = tree.language().name() == Some("bash");
    let mut stack = vec![(tree.root_node(), false)];
    while let Some((node, quiet)) = stack.pop() {
        if out.len() >= limit {
            break;
        }
        if quiet && node.is_error() {
            continue;
        }
        if node.is_missing() {
            out.push((node.start_byte()..node.end_byte(), format!("Syntaxe : « {} » manquant", node.kind())));
            continue;
        }
        if node.is_error() {
            out.push((node.start_byte()..node.end_byte(), "Erreur de syntaxe".to_string()));
            continue;
        }
        if node.has_error() {
            let quiet = quiet || (bash && matches!(node.kind(), "expansion" | "string"));
            let mut cursor = node.walk();
            let children: Vec<Node> = node.children(&mut cursor).collect();
            stack.extend(children.into_iter().rev().map(|c| (c, quiet)));
        }
    }
    out.sort_by_key(|(r, _)| r.start);
    out
}

#[cfg(test)]
mod deep_tests {
    #[test]
    fn a_deeply_nested_file_does_not_overflow_the_stack() {
        let text = format!("{}{}", "[{\"a\":\n".repeat(20_000), "1}]".repeat(20_000));
        let rope = crate::Rope::from_str(&text);
        let syntax = crate::syntax::Syntax::new(crate::Language::from_path(std::path::Path::new("x.json")), &rope).unwrap();
        let tree = syntax.tree().unwrap().clone();
        // Sur un fil à la pile courte, comme les fils de travail.
        std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
            let _ = super::fold_end(&tree, 10);
            let _ = super::fold_end(&tree, 19_999);
        }).unwrap().join().unwrap();
    }
}

#[cfg(test)]
mod bash_tests {
    fn errors(text: &str) -> usize {
        let rope = crate::Rope::from_str(text);
        let syntax = crate::syntax::Syntax::new(crate::Language::from_path(std::path::Path::new("x.sh")), &rope).unwrap();
        super::syntax_errors(syntax.tree().unwrap(), 200).len()
    }

    /// Formes de `${…}` valides pour bash, que la grammaire ne connaît pas : pas d'erreur.
    #[test]
    fn bash_expansions_the_grammar_does_not_know() {
        assert_eq!(errors("printf '%s' \"${f:i++%10:1}\"\n"), 0);
        assert_eq!(errors("printf '%s\\n' \"${DETAIL:+  ($DETAIL)}\"\n"), 0);
        assert_eq!(errors("echo \"ok ${PREV:+ (retour : $0 --rollback $PREV)}\"\n"), 0);
        // Les vraies erreurs restent.
        assert!(errors("if true; then\n  echo a\n") > 0);
        assert!(errors("echo \"pas fermé\n") > 0);
        assert!(errors("case x in\n") > 0);
    }
}
