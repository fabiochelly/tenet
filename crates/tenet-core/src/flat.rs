//! Les nœuds nommés d'un arbre de syntaxe, relevés une fois dans l'ordre du texte.
//!
//! Descendre un arbre par Tree-sitter coûte cher (un curseur par nœud, chaque enfant
//! reconstruit) : les inspections PHP le faisaient une dizaine de fois par fichier, autant que
//! tout le reste de leur travail. Relevés une fois dans un tableau, les nœuds se reparcourent
//! pour presque rien, chaque inspection dans l'ordre qu'elle attendait ; et le parent d'un nœud
//! s'y lit sans redescendre depuis la racine comme le fait `Node::parent`.
//!
//! Aussi, [`kind`] et [`field`] : `Node::kind` et `Node::child_by_field_name` sans leurs frais
//! (la chaîne du nom remesurée et revérifiée à chaque appel ; le nom du champ cherché parmi tous
//! ceux du langage), appelés des dizaines de fois par nœud.

use std::cell::RefCell;

use tree_sitter::{Language, Node};

/// Ce qu'on retient d'un langage : le nom de chaque sorte de nœud, et le numéro de chaque champ
/// déjà demandé.
struct Names {
    lang: &'static Language,
    kinds: std::rc::Rc<[Option<&'static str>]>,
    fields: Vec<(&'static str, u16)>,
}

thread_local! {
    static NAMES: RefCell<Vec<Names>> = const { RefCell::new(Vec::new()) };
}

/// Les noms du langage de `n` (gardés pour toujours : un ou deux langages par programme).
fn with_names<R>(n: Node, f: impl FnOnce(&mut Names) -> R) -> R {
    NAMES.with(|c| {
        let mut all = c.borrow_mut();
        let lang = n.language();
        let at = match all.iter().position(|x| *x.lang == *lang) {
            Some(i) => i,
            None => {
                let lang: &'static Language = Box::leak(Box::new((*lang).clone()));
                let kinds = (0..lang.node_kind_count()).map(|i| lang.node_kind_for_id(i as u16)).collect();
                all.push(Names { lang, kinds, fields: Vec::new() });
                all.len() - 1
            }
        };
        f(&mut all[at])
    })
}

/// Un nœud, ou une référence à un nœud (les tranches de nœuds se parcourent par référence).
pub trait AnyNode<'t> {
    fn node(self) -> Node<'t>;
}

impl<'t> AnyNode<'t> for Node<'t> {
    fn node(self) -> Node<'t> {
        self
    }
}

impl<'t> AnyNode<'t> for &Node<'t> {
    fn node(self) -> Node<'t> {
        *self
    }
}

impl<'t> AnyNode<'t> for &&Node<'t> {
    fn node(self) -> Node<'t> {
        **self
    }
}

/// La sorte d'un nœud, exactement `Node::kind`, lue dans la table de son langage.
pub fn kind<'t>(n: impl AnyNode<'t>) -> &'t str {
    let n = n.node();
    let id = n.kind_id() as usize;
    with_names(n, |l| l.kinds.get(id).copied().flatten()).unwrap_or_else(|| n.kind())
}

/// La table des sortes du langage de `n`, par numéro (lue une fois pour tout un relevé).
fn kind_table(n: Node) -> std::rc::Rc<[Option<&'static str>]> {
    with_names(n, |l| l.kinds.clone())
}

/// L'enfant du champ `name`, exactement `Node::child_by_field_name`, le numéro du champ cherché
/// une fois par langage.
pub fn field<'t>(n: impl AnyNode<'t>, name: &'static str) -> Option<Node<'t>> {
    let n = n.node();
    let id = with_names(n, |l| match l.fields.iter().find(|(k, _)| std::ptr::eq(*k, name) || *k == name) {
        Some((_, id)) => *id,
        None => {
            let id = l.lang.field_id_for_name(name).map_or(0, |x| x.get());
            l.fields.push((name, id));
            id
        }
    });
    if id == 0 { None } else { n.child_by_field_id(id) }
}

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
    /// Pour chaque nœud, sa sorte : lue une fois, quand le nœud est en mémoire proche (la relire
    /// ensuite va chercher le sous-arbre de Tree-sitter, éparpillé).
    kinds: Vec<&'t str>,
}

impl<'t> Flat<'t> {
    /// Le relevé de `root` et de tous ses descendants nommés. Sans récursion : un arbre profond
    /// de milliers de niveaux passe.
    pub fn new(root: Node<'t>) -> Self {
        let mut nodes = Vec::new();
        let mut parent = Vec::new();
        let mut cursor = root.walk();
        let mut kinds: Vec<&'t str> = Vec::new();
        let table = kind_table(root);
        let mut stack: Vec<(Node<'t>, u32)> = vec![(root, NONE)];
        while let Some((n, p)) = stack.pop() {
            let i = nodes.len() as u32;
            nodes.push(n);
            parent.push(p);
            // La sorte, lue quand le nœud est en mémoire proche (la relire ensuite va chercher le
            // sous-arbre de Tree-sitter, éparpillé), exactement `kind`.
            kinds.push(table.get(n.kind_id() as usize).copied().flatten().unwrap_or_else(|| n.kind()));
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
        Flat { nodes, end, parent, kinds }
    }

    /// Le nombre de nœuds relevés.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// La racine du relevé.
    pub fn root(&self) -> Node<'t> {
        self.nodes[0]
    }

    pub fn node(&self, i: usize) -> Node<'t> {
        self.nodes[i]
    }

    /// La sorte du nœud de rang `i`.
    pub fn kind_at(&self, i: usize) -> &'t str {
        self.kinds[i]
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
    /// Les enfants sortent donc du dernier au premier. `visit` reçoit le rang, le nœud et sa
    /// sorte, et rend `false` pour ne pas descendre sous le nœud.
    pub fn walk(&self, i: usize, mut visit: impl FnMut(usize, Node<'t>, &'t str) -> bool) {
        let mut stack = vec![i];
        while let Some(i) = stack.pop() {
            if visit(i, self.nodes[i], self.kinds[i]) {
                stack.extend(self.children(i));
            }
        }
    }

    /// Le parcours dans l'ordre du texte (préfixe) depuis `i` : `skip` rend `true` pour une
    /// sorte de nœud à écarter avec ses descendants (jamais appelé sur `i` lui-même).
    pub fn preorder<'a, F: FnMut(&'t str) -> bool + 'a>(&'a self, i: usize, mut skip: F) -> impl Iterator<Item = (usize, Node<'t>)> + 'a {
        let end = self.end[i] as usize;
        let mut j = i;
        std::iter::from_fn(move || {
            while j < end {
                let k = j;
                let n = self.nodes[k];
                if k != i && skip(self.kinds[k]) {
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
    pub fn parent(&self, n: impl AnyNode<'t>) -> Option<Node<'t>> {
        let n = n.node();
        match self.index(n) {
            Some(i) if self.parent[i] != NONE => Some(self.nodes[self.parent[i] as usize]),
            _ => n.parent(),
        }
    }

    /// Les ancêtres d'un nœud, du parent à la racine de l'arbre, comme des `Node::parent`
    /// successifs : lus dans le relevé (le premier par une recherche, les suivants directement).
    pub fn ancestors(&self, n: Node<'t>) -> impl Iterator<Item = Node<'t>> + '_ {
        let mut at = self.index(n).map_or(NONE, |i| i as u32);
        let mut cur = n;
        std::iter::from_fn(move || {
            let up = if at != NONE && self.parent[at as usize] != NONE {
                at = self.parent[at as usize];
                Some(self.nodes[at as usize])
            } else {
                // Hors du relevé, ou au-dessus de sa racine : Tree-sitter.
                at = NONE;
                cur.parent()
            };
            if let Some(p) = up {
                cur = p;
            }
            up
        })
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
        flat.walk(0, |i, n, k| {
            got.push(n.id());
            assert_eq!((flat.node(i).id(), k), (n.id(), n.kind()));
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
            let mut up = Vec::new();
            let mut x = n;
            while let Some(p) = x.parent() {
                up.push(p.id());
                x = p;
            }
            assert_eq!(flat.ancestors(n).map(|p| p.id()).collect::<Vec<_>>(), up);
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
        // Les sortes et les champs.
        let names = ["name", "body", "left", "right", "condition", "arguments", "function", "scope", "object", "value", "nope", "parameters", "alternative"];
        for (_, n) in flat.preorder(0, |_| false) {
            let mut c = n.walk();
            for x in std::iter::once(n).chain(n.children(&mut c)) {
                assert_eq!(kind(x), x.kind());
                for f in names {
                    assert_eq!(field(x, f), x.child_by_field_name(f));
                }
            }
        }
        // Un sous-arbre écarté (les fonctions) : ni lui ni ses descendants.
        let skipped: Vec<&str> = flat.preorder(0, |k| k == "function_definition").map(|(_, n)| n.kind()).collect();
        assert!(!skipped.contains(&"function_definition") && !skipped.contains(&"switch_statement"));
        assert!(skipped.contains(&"class_declaration"));
    }

    /// Les passes de l'index lues dans le relevé rendent exactement ce que rendent leurs
    /// parcours de l'arbre : types déclarés, signatures, types pour l'inférence.
    #[test]
    fn index_passes_on_flat_match_tree_walks() {
        let src = r#"<?php
namespace App\Models;
use Lib\{Base, Other as O};
/** @property int $id */
abstract class User extends Base implements \JsonSerializable, O {
    use Helpers; const K = 1, L = 'x';
    private ?Db $db = null; /** @var Post[] */ public $posts;
    public function __construct(private Db $d, public int $n = 0) { $this->db = new Db(); $this->x = $d; $f = function () { $this->y = new Z(); }; }
    /** Fait. @param int $a */
    public function self($a) { if ($a) { return $this; } return $this; }
    public static function make() { return new User(); }
    public function mixed() { if (1) return new A(); return new B(); }
    abstract protected function abs(int $x): string;
}
interface I { public function f(); }
trait T { function g() { return new self(); } }
enum E: string { case A = 'a'; }
function free(int $x = 2) { $g = new Gamma(); return new Gamma(); }
$app = new \App\Kernel(); $app2 = new Other();
if (true) { class Late { function h() {} } }
namespace Second;
class Again { function i() { $this->z = 1; } }
"#;
        let mut p = tree_sitter::Parser::new();
        p.set_language(&crate::syntax::php_language()).unwrap();
        let tree = p.parse(src, None).unwrap();
        let flat = Flat::new(tree.root_node());
        let b = src.as_bytes();
        let lang = crate::Language::Php;
        assert_eq!(format!("{:?}", crate::hierarchy::type_decls_flat(&flat, b)), format!("{:?}", crate::hierarchy::type_decls(lang, tree.root_node(), b)));
        assert_eq!(format!("{:?}", crate::signature::signatures_flat(lang, &flat, b)), format!("{:?}", crate::signature::signatures_in(lang, tree.root_node(), b)));
        let types = crate::phptypes::extract_flat(&flat, b);
        assert_eq!(format!("{types:?}"), format!("{:?}", crate::phptypes::extract(tree.root_node(), b)));
        assert!(types.classes.len() >= 6 && types.functions.len() == 1 && types.globals.len() == 2);
    }
}
