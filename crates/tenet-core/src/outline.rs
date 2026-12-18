//! Structure du fichier : classes, méthodes, fonctions. Sert aux séparateurs de méthodes,
//! à la navigation de méthode en méthode et, plus tard, à la vue structure.

use ropey::Rope;
use tree_sitter::{Node, QueryCursor, StreamingIterator, Tree};

use crate::Language;

use crate::syntax::{RopeText, Syntax};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Class,
    Method,
    Function,
    /// CSS : une règle (ses sélecteurs).
    Selector,
    /// CSS : une règle @ (@media, @keyframes, @supports…).
    AtRule,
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
/// `parent` : celui de `node` (connu du parcours : `Node::parent` repart de la racine).
fn top_of(node: Node, parent: Option<Node>) -> usize {
    let mut node = node;
    if let Some(parent) = parent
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

/// Les déclarations que cherche la requête de structure d'un langage, quand elle n'a que des
/// motifs simples `(genre name: (genre_du_nom) @name) @capture` : (genre, genre du nom, sorte).
/// Un parcours de l'arbre les trouve plusieurs fois plus vite que la requête (la structure
/// est recalculée à chaque modification).
fn simple_patterns(lang: Language) -> Option<&'static [(&'static str, &'static str, ItemKind)]> {
    use ItemKind::*;
    Some(match lang {
        Language::Php => &[
            ("class_declaration", "name", Class),
            ("interface_declaration", "name", Class),
            ("trait_declaration", "name", Class),
            ("enum_declaration", "name", Class),
            ("method_declaration", "name", Method),
            ("function_definition", "name", Function),
        ],
        Language::Python => &[("class_definition", "identifier", Class), ("function_definition", "identifier", Function)],
        Language::JavaScript => &[
            ("class_declaration", "identifier", Class),
            ("method_definition", "property_identifier", Method),
            ("function_declaration", "identifier", Function),
            ("generator_function_declaration", "identifier", Function),
        ],
        Language::TypeScript | Language::Tsx => &[
            ("class_declaration", "type_identifier", Class),
            ("abstract_class_declaration", "type_identifier", Class),
            ("interface_declaration", "type_identifier", Class),
            ("method_definition", "property_identifier", Method),
            ("abstract_method_signature", "property_identifier", Method),
            ("method_signature", "property_identifier", Method),
            ("function_declaration", "identifier", Function),
        ],
        _ => return None,
    })
}

/// Un élément de la structure : `ancestors`, du plus haut au parent de `def`. `top` : sa première
/// ligne quand l'appelant la connaît déjà (voir `top_of`).
fn item(def: Node, name: Node, mut kind: ItemKind, ancestors: &[Node], rope: &Rope, top: Option<usize>) -> OutlineItem {
    // Une fonction Python dans une classe est une méthode.
    let mut depth = 0;
    for p in ancestors.iter().rev() {
        if matches!(p.kind(), "class_definition" | "class_declaration" | "class_body" | "declaration_list" | "interface_body") {
            depth += 1;
            if kind == ItemKind::Function && p.kind() == "class_definition" {
                kind = ItemKind::Method;
            }
        }
    }
    let r = name.byte_range();
    // Sans passer par `Display` (le formatage coûtait plus que le reste de l'élément).
    let text = String::from(rope.byte_slice(r.start..r.end.min(rope.len_bytes())));
    let top_line = top.unwrap_or_else(|| top_of(def, ancestors.last().copied()));
    OutlineItem { kind, name: text, line: name.start_position().row, top_line, end_line: end_of(def), depth: depth.min(8) }
}

/// Le frère précédent d'un nœud, tel que `top_of` le regarde : un commentaire, sa dernière ligne
/// et la première ligne des commentaires collés qu'il termine.
#[derive(Clone, Copy)]
struct Sib {
    comment: bool,
    end_row: usize,
    chain_top: usize,
}

/// Comme `top_of`, d'après le frère précédent déjà vu par le parcours : `Node::prev_sibling`
/// repart du parent (lui-même retrouvé depuis la racine), des centaines de pas par élément d'une
/// classe de 200 méthodes, à chaque frappe.
fn top_from(start_row: usize, prev: Option<Sib>) -> usize {
    match prev {
        Some(p) if p.comment && p.end_row + 1 >= start_row => p.chain_top,
        _ => start_row,
    }
}

/// Ce qu'un nœud devient pour le suivant (`prev` : son propre frère précédent).
fn sib_of(node: Node, prev: Option<Sib>) -> Sib {
    let comment = node.kind() == "comment";
    Sib { comment, end_row: node.end_position().row, chain_top: if comment { top_from(node.start_position().row, prev) } else { 0 } }
}

pub fn outline(syntax: &Syntax, rope: &Rope) -> Vec<OutlineItem> {
    outline_reusing(syntax, rope, &mut None)
}

/// Ce que le parcours précédent a appris : les sous-arbres (par identifiant de nœud) qui ne
/// contenaient aucune déclaration, et l'arbre auquel ils appartiennent.
///
/// Après une modification, Tree-sitter réutilise tels quels les sous-arbres intacts, avec le
/// même identifiant : un sous-arbre déjà vu vide l'est encore et n'est pas reparcouru (le
/// corps des méthodes non touchées). L'ancien arbre est gardé : tant qu'il vit, ses
/// identifiants (des adresses) ne peuvent pas être repris par de nouveaux nœuds.
pub struct Reuse {
    _tree: Tree,
    empty: std::collections::HashSet<usize>,
}

/// Taille (en nœuds) à partir de laquelle un sous-arbre vide est retenu.
const REUSE_MIN_NODES: usize = 48;

/// Comme `outline`, en reprenant le travail du parcours précédent (`reuse`, mis à jour).
pub fn outline_reusing(syntax: &Syntax, rope: &Rope, reuse: &mut Option<Reuse>) -> Vec<OutlineItem> {
    match syntax.tree() {
        Some(tree) => outline_parts(syntax.config, syntax.language, tree, rope, reuse),
        None => {
            *reuse = None;
            Vec::new()
        }
    }
}

/// Comme `outline_reusing`, à partir des morceaux de l'analyse (utilisable sur un autre fil).
pub(crate) fn outline_parts(config: &crate::syntax::LangConfig, language: Language, tree: &Tree, rope: &Rope, reuse: &mut Option<Reuse>) -> Vec<OutlineItem> {
    outline_keyed(config, language, tree, rope, reuse).into_iter().map(|(item, _)| item).collect()
}

/// L'identité d'une déclaration dans un arbre : l'octet de son début et la sorte de son nœud.
/// Sert à corriger la fin d'un élément vu dans un morceau d'un gros fichier (voir `window`).
pub(crate) type DeclKey = (usize, u16);

/// Comme `outline_parts`, chaque élément avec la clé de son nœud de déclaration.
pub(crate) fn outline_keyed(config: &crate::syntax::LangConfig, language: Language, tree: &Tree, rope: &Rope, reuse: &mut Option<Reuse>) -> Vec<(OutlineItem, DeclKey)> {
    if language == Language::Css {
        *reuse = None;
        let mut items = Vec::new();
        css_walk(tree.root_node(), 0, rope, &mut items);
        return items;
    }
    let Some(query) = &config.outline else {
        *reuse = None;
        return Vec::new();
    };
    let mut items = match simple_patterns(language) {
        Some(patterns) => {
            let mut empty = std::collections::HashSet::new();
            let items = outline_walk(tree, patterns, declaration_words(language), rope, reuse.as_ref().map(|r| &r.empty), &mut empty);
            *reuse = Some(Reuse { _tree: tree.clone(), empty });
            items
        }
        None => outline_query(query, tree, rope),
    };
    items.sort_by_key(|i| i.0.line);
    items.dedup_by(|a, b| a.0.line == b.0.line && a.0.name == b.0.name);
    items
}

fn key_of(node: Node) -> DeclKey {
    (node.start_byte(), node.kind_id())
}

/// Les mots dont chaque déclaration cherchée par `simple_patterns` contient au moins un, en
/// minuscules (`function`, `class`… ; PHP les accepte en majuscules) : un sous-arbre dont le
/// texte n'en contient aucun n'a pas de déclaration. None : pas de tel mot (une méthode
/// JavaScript n'a pas de mot-clé).
fn declaration_words(lang: Language) -> Option<&'static [&'static str]> {
    match lang {
        Language::Php => Some(&["function", "class", "interface", "trait", "enum"]),
        Language::Python => Some(&["def", "class"]),
        _ => None,
    }
}

/// Les octets où commence un de `words` dans `range` du texte (sans tenir compte de la casse),
/// triés : un sous-arbre en contient un si l'une de ces places tombe dans son étendue.
fn word_starts(rope: &Rope, range: std::ops::Range<usize>, words: &[&str]) -> Vec<usize> {
    let range = range.start.min(rope.len_bytes())..range.end.min(rope.len_bytes());
    let mut lower = Vec::with_capacity(range.len());
    for chunk in rope.byte_slice(range.clone()).chunks() {
        lower.extend(chunk.bytes().map(|b| b.to_ascii_lowercase()));
    }
    let mut at: Vec<usize> = words.iter().flat_map(|w| memchr::memmem::find_iter(&lower, w.as_bytes()).map(|i| range.start + i).collect::<Vec<_>>()).collect();
    at.sort_unstable();
    at
}

/// Une des places `starts` (triées) dans `range` ?
fn mentions(starts: &[usize], range: std::ops::Range<usize>) -> bool {
    starts.get(starts.partition_point(|&s| s < range.start)).is_some_and(|&s| s < range.end)
}

/// Taille (octets) au-delà de laquelle un parcours repris (`skip`) ne lit pas le texte d'un
/// sous-arbre : la racine et les classes changent à chaque frappe, le corps d'une méthode
/// rarement plus de quelques Ko.
const SCAN_MAX_BYTES: usize = 64 * 1024;

/// La structure par un parcours de l'arbre (équivalent de la requête pour `patterns`).
/// `skip` : sous-arbres connus pour ne rien contenir (voir `Reuse`) ; `empty` reçoit ceux de
/// ce parcours. `words` (voir `declaration_words`) : au premier parcours, un sous-arbre dont le
/// texte n'en contient aucun n'est pas parcouru (le corps de la plupart des méthodes : le premier parcours d'un
/// fichier en devient plusieurs fois plus court).
fn outline_walk(tree: &Tree, patterns: &[(&str, &str, ItemKind)], words: Option<&[&str]>, rope: &Rope, skip: Option<&std::collections::HashSet<usize>>, empty: &mut std::collections::HashSet<usize>) -> Vec<(OutlineItem, DeclKey)> {
    // Au premier parcours, les places des mots dans tout le texte ; les suivants reprennent ses
    // sous-arbres vides (`skip`) et ne lisent que le texte des sous-arbres changés, assez petits.
    let starts = words.filter(|_| skip.is_none()).map(|w| word_starts(rope, tree.root_node().byte_range(), w));
    let mut items = Vec::new();
    let mut cursor = tree.walk();
    let mut ancestors: Vec<Node> = Vec::new();
    // Nombre d'éléments trouvés à l'entrée de chaque ancêtre : sans nouveaux à la sortie, son
    // sous-arbre est vide.
    let mut found_before: Vec<usize> = Vec::new();
    // Le motif de chaque genre de nœud (par numéro), trouvé à sa première rencontre : on évite
    // de comparer des chaînes sur chacun des dizaines de milliers de nœuds.
    let mut by_kind: Vec<Option<Option<usize>>> = vec![None; tree.language().node_kind_count() + 1];
    // Le frère précédent du nœud courant à chaque profondeur (voir `top_from`).
    let mut prevs: Vec<Option<Sib>> = vec![None];
    // Les places des mots dans le dernier sous-arbre changé lu (parcours repris) : voir plus bas.
    let mut local: Option<(std::ops::Range<usize>, Vec<usize>)> = None;
    loop {
        let node = cursor.node();
        let find = || patterns.iter().position(|p| p.0 == node.kind());
        let pattern = if !node.is_named() {
            None
        } else {
            match by_kind.get_mut(node.kind_id() as usize) {
                Some(slot) => *slot.get_or_insert_with(find),
                None => find(),
            }
        };
        if let Some(&(_, name_kind, kind)) = pattern.map(|i| &patterns[i])
            && let Some(name) = node.child_by_field_name("name").filter(|n| n.is_named() && n.kind() == name_kind)
        {
            // Un élément décoré (Python) commence à son décorateur : le frère précédent est celui
            // du parent.
            let depth = prevs.len() - 1;
            let top = match ancestors.last() {
                Some(p) if p.kind() == "decorated_definition" => top_from(p.start_position().row, prevs[depth - 1]),
                _ => top_from(node.start_position().row, prevs[depth]),
            };
            items.push((item(node, name, kind, &ancestors, rope, Some(top)), key_of(node)));
        }
        let reused = skip.is_some_and(|s| s.contains(&node.id()));
        let unmentioned = |local: &mut Option<(std::ops::Range<usize>, Vec<usize>)>| match (&starts, words) {
            (Some(s), _) => node.child_count() > 0 && !mentions(s, node.byte_range()),
            (None, Some(w)) => {
                let r = node.byte_range();
                // Le texte d'un sous-arbre changé est lu une fois (le plus haut assez petit) :
                // ses descendants regardent les places trouvées, comme au premier parcours. Lu
                // à chaque niveau, et sans regarder les petits sous-arbres (moins de
                // REUSE_MIN_NODES nœuds, jamais retenus vides), un tableau de centaines
                // d'éléments était parcouru nœud par nœud à chaque frappe (2,3 M d'instructions).
                if !local.as_ref().is_some_and(|(l, _)| l.start <= r.start && r.end <= l.end) {
                    if r.len() > SCAN_MAX_BYTES || node.child_count() == 0 {
                        return false;
                    }
                    *local = Some((r.clone(), word_starts(rope, r.clone(), w)));
                }
                node.child_count() > 0 && local.as_ref().is_some_and(|(_, at)| !mentions(at, r))
            }
            (None, None) => false,
        };
        if reused || unmentioned(&mut local) {
            if reused || node.descendant_count() >= REUSE_MIN_NODES {
                empty.insert(node.id());
            }
        } else if cursor.goto_first_child() {
            ancestors.push(node);
            found_before.push(items.len());
            prevs.push(None);
            continue;
        }
        loop {
            let left = cursor.node();
            if cursor.goto_next_sibling() {
                let depth = prevs.len() - 1;
                prevs[depth] = Some(sib_of(left, prevs[depth]));
                break;
            }
            if !cursor.goto_parent() {
                return items;
            }
            prevs.pop();
            if let (Some(n), Some(before)) = (ancestors.pop(), found_before.pop())
                && items.len() == before
                && n.descendant_count() >= REUSE_MIN_NODES
            {
                empty.insert(n.id());
            }
        }
    }
}

/// La structure par la requête du langage.
fn outline_query(query: &tree_sitter::Query, tree: &Tree, rope: &Rope) -> Vec<(OutlineItem, DeclKey)> {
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
        let (Some(def), Some(name), Some(kind)) = (def, name, kind) else {
            continue;
        };
        let mut ancestors = Vec::new();
        let mut up = def.parent();
        while let Some(p) = up {
            ancestors.push(p);
            up = p.parent();
        }
        ancestors.reverse();
        items.push((item(def, name, kind, &ancestors, rope, None), key_of(def)));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le parcours donne exactement ce que donne la requête.
    fn same(lang: Language, src: &str) -> usize {
        let rope = Rope::from_str(src);
        let syntax = Syntax::new(lang, &rope).unwrap();
        let (query, tree) = (syntax.config.outline.as_ref().unwrap(), syntax.tree().unwrap());
        let key = |mut v: Vec<(OutlineItem, DeclKey)>| {
            v.sort_by_key(|i| i.0.line);
            v.dedup_by(|a, b| a.0.line == b.0.line && a.0.name == b.0.name);
            v.into_iter().map(|(i, k)| (i.kind, i.name, i.line, i.top_line, i.end_line, i.depth, k)).collect::<Vec<_>>()
        };
        let fast = key(outline_walk(tree, simple_patterns(lang).unwrap(), declaration_words(lang), &rope, None, &mut Default::default()));
        let slow = key(outline_query(query, tree, &rope));
        assert_eq!(fast, slow, "{lang:?}");
        fast.len()
    }

    #[test]
    fn walk_matches_query() {
        assert_eq!(same(Language::Php, "<?php\nclass A { function f() {} }\n"), 2);
        same(Language::Php, "<?php\n/** doc */\nclass A extends B {\n  // c\n  public function f() { function g() {} $x = new class { function h() {} }; }\n}\ninterface I { function i(); }\ntrait T {}\nenum E {}\nfunction top() {}\n");
        // Déclarations au fond de longs corps (sous-arbres parcourus parce que leur texte nomme
        // une déclaration), mots-clés en majuscules, corps sans déclaration (non parcourus).
        let body: String = (0..40).map(|i| format!("    $x{i} = foo($a, [1, 2, 3], 'b' . $c->d({i}));\n")).collect();
        let php = format!("<?php\nclass A {{\n  // c\n  public function f() {{\n{body}    if ($x) {{\n{body}      FUNCTION inner() {{ return 1; }}\n      Class Late {{ Public Function m() {{}} }}\n    }}\n  }}\n  /** d */\n  function g() {{\n{body}  }}\n  function h() {{ $f = function () {{ return 2; }}; }}\n}}\nINTERFACE I {{ function i(); }}\n");
        assert_eq!(same(Language::Php, &php), 9);
        for broken in ["<?php\nclass A {\n  public foo() {}\n  public static bar($x) { return 1; }\n  private fonction baz() {}\n}\n", "<?php\nclass A {\n  public function () {}\n  function\n}\n", "<?php\nA { function f() {} }\nfoo() { $x = 1; }\n"] {
            let bodies: String = (0..20).map(|i| format!("  public m{i}() {{\n{body}  }}\n")).collect();
            same(Language::Php, broken);
            same(Language::Php, &format!("<?php\nclass B {{\n{bodies}}}\n{}", &broken[6..]));
        }
        same(Language::Python, "class A:\n    @dec\n    def f(self):\n        def g():\n            pass\n\ndef top():\n    pass\n");
        same(Language::JavaScript, "class A { m() {} }\nfunction f() { function g() {} }\nfunction* gen() {}\n");
        same(Language::TypeScript, "interface I { x: number }\nclass A { m(): void {} }\nfunction f(): void {}\n");
    }

    /// `TENET_OUTLINE=a.php:b.js cargo test -p tenet-core outline_real -- --ignored` : même
    /// comparaison sur de vrais fichiers.
    #[test]
    #[ignore]
    fn outline_real() {
        let Ok(paths) = std::env::var("TENET_OUTLINE") else { return };
        for path in paths.split(':').filter(|p| !p.is_empty()) {
            let lang = Language::from_path(std::path::Path::new(path));
            if simple_patterns(lang).is_some() {
                same(lang, &std::fs::read_to_string(path).unwrap());
            }
        }
    }
}

/// La structure d'une feuille CSS : chaque règle sous ses sélecteurs (`.btn, .btn:hover`), et
/// les règles @ (`@media (max-width: 600px)`) avec les règles qu'elles contiennent en dessous.
///
/// Sans récursion (des blocs imbriqués sur des milliers de niveaux feraient déborder la pile) :
/// une pile de nœuds à lire, chacun avec sa profondeur, dans l'ordre de la version récursive
/// (une règle, puis ses règles imbriquées, puis la suivante).
fn css_walk(node: Node, depth: usize, rope: &Rope, out: &mut Vec<(OutlineItem, DeclKey)>) {
    let text = |n: Node| {
        let r = n.byte_range();
        let raw = rope.byte_slice(r.start..r.end.min(rope.len_bytes())).to_string();
        let one: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if one.chars().count() > 90 { format!("{}…", one.chars().take(90).collect::<String>()) } else { one }
    };
    // (nœud, profondeur, bloc dont lire les enfants ?)
    let mut stack = vec![(node, depth, true)];
    while let Some((node, depth, is_block)) = stack.pop() {
        if is_block {
            let mut cursor = node.walk();
            let kids: Vec<Node> = node.named_children(&mut cursor).collect();
            stack.extend(kids.into_iter().rev().map(|c| (c, depth, false)));
            continue;
        }
        let child = node;
        let kind = child.kind();
        let (name, item_kind) = match kind {
            "rule_set" => match child.child_by_field_name("selectors").or_else(|| child.named_child(0).filter(|c| c.kind() == "selectors")) {
                Some(sel) => (text(sel), ItemKind::Selector),
                None => continue,
            },
            "media_statement" | "keyframes_statement" | "supports_statement" | "scope_statement" | "at_rule" | "postcss_statement" => {
                // L'en-tête, sans le bloc : « @media (max-width: 600px) ».
                let end = child.named_children(&mut child.walk()).find(|c| matches!(c.kind(), "block" | "keyframe_block_list")).map(|b| b.start_byte()).unwrap_or(child.end_byte());
                let head = rope.byte_slice(child.start_byte()..end.min(rope.len_bytes())).to_string();
                let one: String = head.split_whitespace().collect::<Vec<_>>().join(" ");
                (one.trim_end_matches(';').to_string(), ItemKind::AtRule)
            }
            _ => continue,
        };
        if name.is_empty() {
            continue;
        }
        out.push((OutlineItem { kind: item_kind, name, line: child.start_position().row, top_line: child.start_position().row, end_line: child.end_position().row, depth: depth.min(8) }, key_of(child)));
        // Règles imbriquées (@media, CSS imbriqué) : un cran plus bas.
        let mut c2 = child.walk();
        let blocks: Vec<Node> = child.named_children(&mut c2).filter(|c| c.kind() == "block").collect();
        stack.extend(blocks.into_iter().rev().map(|b| (b, depth + 1, true)));
    }
}

#[cfg(test)]
mod css_tests {
    use super::*;

    #[test]
    fn css_selectors_and_media() {
        let src = ".btn, .btn:hover {\n  color: red;\n}\n#main > p { margin: 0 }\n@media (max-width: 600px) {\n  .btn { color: blue }\n}\n@keyframes spin { from { opacity: 0 } to { opacity: 1 } }\n";
        let rope = Rope::from_str(src);
        let syn = Syntax::new(Language::Css, &rope).unwrap();
        let items = outline(&syn, &rope);
        let names: Vec<(&str, usize)> = items.iter().map(|i| (i.name.as_str(), i.depth)).collect();
        assert_eq!(names, vec![(".btn, .btn:hover", 0), ("#main > p", 0), ("@media (max-width: 600px)", 0), (".btn", 1), ("@keyframes spin", 0)], "{names:?}");
    }
}

#[cfg(test)]
mod deep_tests {
    #[test]
    fn deeply_nested_css_does_not_overflow_the_stack() {
        const N: usize = 20_000;
        let text = format!("{}a {{ color: red; }}{}", "@media (x) { ".repeat(N), " }".repeat(N));
        let n = std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(move || {
                // Directement sur l'arbre : un Document ouvrirait ce fichier en mode simplifié
                // (imbrication > 500 niveaux), sans structure.
                let rope = crate::Rope::from_str(&text);
                let syn = crate::syntax::Syntax::new(crate::Language::Css, &rope).unwrap();
                super::outline(&syn, &rope).len()
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(n, N + 1);
    }
}

#[cfg(test)]
mod incremental_tests {
    use super::*;

    /// La structure reprise d'un parcours à l'autre (sous-arbres vides gardés, texte lu) est
    /// celle d'un parcours complet du même arbre, modification après modification (l'arbre
    /// d'une analyse reprise peut différer d'une analyse neuve dans un texte cassé : on compare
    /// sur le même). `TENET_OUTLINE_FILE=a.php cargo test -p tenet-core incremental_walk_real --
    /// --ignored`.
    #[test]
    #[ignore]
    fn incremental_walk_real() {
        let Ok(path) = std::env::var("TENET_OUTLINE_FILE") else { return };
        let src = std::fs::read_to_string(&path).unwrap();
        let lang = Language::from_path(std::path::Path::new(&path));
        let Some(patterns) = simple_patterns(lang) else { return };
        let mut d = crate::Document::new(&src, lang);
        let key = |v: Vec<OutlineItem>| v.into_iter().map(|i| (i.kind, i.name, i.line, i.top_line, i.end_line, i.depth)).collect::<Vec<_>>();
        let inserts = ["x", "\n", "}", "{", "function f() {}\n", "/** c */\n", "class K { function m() {} }\n", "  ", "'", "/*", "*/", "FUNCTION z() {", "\"", "$f = function () { return 1; };", "def g():\n    pass\n"];
        // Pseudo-hasard reproductible.
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        d.outline();
        for step in 0..300 {
            let len = d.rope.len_chars();
            let at = next(len + 1);
            if next(3) == 0 && len > 0 {
                let end = (at + 1 + next(40)).min(len);
                d.apply(vec![(at.min(end)..end, String::new())], crate::history::Kind::Other);
            } else {
                d.apply(vec![(at..at, inserts[next(inserts.len())].to_string())], crate::history::Kind::Other);
            }
            let got = key(d.outline().to_vec());
            let tree = d.tree().unwrap();
            let mut whole = outline_walk(&tree, patterns, None, &d.rope, None, &mut Default::default());
            whole.sort_by_key(|i| i.0.line);
            whole.dedup_by(|a, b| a.0.line == b.0.line && a.0.name == b.0.name);
            assert_eq!(got, key(whole.into_iter().map(|x| x.0).collect()), "étape {step}");
        }
    }
}
