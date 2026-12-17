//! Variables locales et code mort, d'après l'arbre : variables jamais lues (à atténuer),
//! variables réaffectées (à souligner, comme RustRover), code inatteignable après un
//! `return` / `throw` / `exit` / `break` / `continue`. PHP et JavaScript.

use std::collections::HashMap;
use std::ops::Range;

use tree_sitter::Node;

use crate::Language;
use crate::flat::{self, Flat, field};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalMarks {
    /// Plages en octets, triées.
    pub unused: Vec<Range<usize>>,
    pub reassigned: Vec<Range<usize>>,
    pub unreachable: Vec<Range<usize>>,
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

const PHP_SCOPES: &[&str] = &["function_definition", "method_declaration", "anonymous_function"];
const JS_SCOPES: &[&str] = &["function_declaration", "function_expression", "arrow_function", "method_definition", "generator_function_declaration", "function"];

const SUPERGLOBALS: &[&str] = &["$this", "$_GET", "$_POST", "$_REQUEST", "$_SERVER", "$_SESSION", "$_COOKIE", "$_FILES", "$_ENV", "$GLOBALS", "$http_response_header", "$argv", "$argc"];

/// Une occurrence de variable : où, et ce qu'on y fait.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    Read,
    /// Affectation (`=`, `+=`, `++`…).
    Write,
    /// Naissance : paramètre, variable de foreach, de catch, déclaration JS.
    Declare,
}

/// Les marques de `root` (tout le fichier) : l'arbre est relevé une fois ([`Flat`]), puis les
/// portées, leurs variables et les blocs se reparcourent dans le relevé. Avant, trois descentes
/// de Tree-sitter (un curseur par nœud, la sorte relue en chaîne) : 24 M d'instructions par
/// frappe sur un fichier PHP de 500 lignes, faites à chaque version.
pub fn analyze(lang: Language, root: Node, src: &[u8]) -> LocalMarks {
    let mut marks = LocalMarks::default();
    let scopes = match lang {
        Language::Php => PHP_SCOPES,
        Language::JavaScript | Language::TypeScript | Language::Tsx => JS_SCOPES,
        _ => return marks,
    };
    let flat = Flat::new(root);
    each(&flat, scopes, &mut |scope| match lang {
        Language::Php => php_scope(&flat, scope, src, &mut marks),
        _ => js_scope(&flat, scope, src, &mut marks),
    });
    unreachable(&flat, src, lang, &mut marks.unreachable);
    marks.unused.sort_by_key(|r| r.start);
    marks.reassigned.sort_by_key(|r| r.start);
    marks.unreachable.sort_by_key(|r| r.start);
    marks
}

/// Appelle `f` sur le rang de chaque nœud dont la sorte est dans `kinds`, dans l'ordre du
/// parcours sur pile d'autrefois (voir [`Flat::walk`]).
fn each(flat: &Flat, kinds: &[&str], f: &mut dyn FnMut(usize)) {
    flat.walk(0, |i, _, kind| {
        if kinds.contains(&kind) {
            f(i);
        }
        true
    });
}

/// Ce qu'on fait de la variable de rang `i`, d'après ses ancêtres.
fn php_use(flat: &Flat, i: usize) -> Use {
    let Some(pi) = flat.parent_of(i) else { return Use::Read };
    let node = flat.node(i);
    let p = flat.node(pi);
    match flat.kind_at(pi) {
        "assignment_expression" | "reference_assignment_expression" | "augmented_assignment_expression" if field(p, "left") == Some(node) => Use::Write,
        "update_expression" => Use::Write,
        "simple_parameter" | "variadic_parameter" | "property_promotion_parameter" | "catch_clause" => Use::Declare,
        "pair" if flat.parent_of(pi).is_some_and(|g| flat.kind_at(g) == "foreach_statement") => Use::Declare,
        "foreach_statement" => {
            // foreach ($liste as $v) : la liste est lue, $v naît.
            if flat.children(pi).next() == Some(i) { Use::Read } else { Use::Declare }
        }
        "by_ref" => php_use(flat, pi),
        // [$a, $b] = … ; list($a, $b) = …
        "array_element_initializer" | "list_literal" => {
            let mut q = flat.parent_of(pi);
            while let Some(qi) = q {
                let kind = flat.kind_at(qi);
                if kind == "assignment_expression" {
                    return if field(flat.node(qi), "left").is_some_and(|l| l.byte_range().contains(&node.start_byte())) { Use::Write } else { Use::Read };
                }
                if !matches!(kind, "array_element_initializer" | "array_creation_expression" | "list_literal" | "pair") {
                    break;
                }
                q = flat.parent_of(qi);
            }
            Use::Read
        }
        _ => Use::Read,
    }
}

fn php_scope(flat: &Flat, scope: usize, src: &[u8], marks: &mut LocalMarks) {
    let mut vars: HashMap<&str, Vec<(Range<usize>, Use)>> = HashMap::new();
    let mut dynamic = false;
    flat.walk(scope, |i, n, kind| {
        if i == scope {
            return true;
        }
        match kind {
            // Fonctions imbriquées : leur propre portée (une closure ne voit que son `use`).
            "function_definition" | "method_declaration" | "class_declaration" => false,
            "anonymous_function" => {
                // Seule sa clause `use` est parcourue : la sauter ici, la visiter à part.
                for ch in flat.children(i).filter(|&c| flat.kind_at(c) == "anonymous_function_use_clause") {
                    flat.walk(ch, |j, n, kind| php_visit(flat, j, n, kind, src, &mut vars, &mut dynamic));
                }
                false
            }
            _ => php_visit(flat, i, n, kind, src, &mut vars, &mut dynamic),
        }
    });
    let abstract_or_empty = field(flat.node(scope), "body").is_none();
    for (_, uses) in vars {
        let reads = uses.iter().filter(|u| u.1 == Use::Read).count();
        let writes = uses.iter().filter(|u| u.1 == Use::Write).count();
        let declared = uses.iter().any(|u| u.1 == Use::Declare);
        let real = uses.iter().filter(|u| !u.0.is_empty());
        if reads == 0 && !dynamic && !abstract_or_empty {
            // Paramètre par référence : écrire suffit à « l'utiliser ».
            marks.unused.extend(real.clone().map(|u| u.0.clone()));
        } else if writes >= 2 || (declared && writes >= 1) {
            marks.reassigned.extend(real.map(|u| u.0.clone()));
        }
    }
}

/// Un nœud d'une portée PHP (hors fonctions imbriquées) : ses variables notées. Rend `true`
/// pour descendre dessous.
fn php_visit<'s>(flat: &Flat, i: usize, n: Node, kind: &str, src: &'s [u8], vars: &mut HashMap<&'s str, Vec<(Range<usize>, Use)>>, dynamic: &mut bool) -> bool {
    match kind {
        "function_definition" | "method_declaration" | "class_declaration" | "anonymous_function" => false,
        "global_declaration" | "function_static_declaration" => {
            // Variables liées ailleurs : jamais signalées.
            for ch in flat.children(i) {
                let name = text(flat.node(ch), src).split('=').next().unwrap_or("").trim();
                vars.entry(name).or_default().push((0..0, Use::Declare));
                vars.entry(name).or_default().push((0..0, Use::Read));
            }
            false
        }
        "variable_name" => {
            let name = text(n, src);
            if flat.parent_of(i).is_some_and(|p| flat.kind_at(p) == "dynamic_variable_name") {
                *dynamic = true;
            }
            if !SUPERGLOBALS.contains(&name) {
                vars.entry(name).or_default().push((n.byte_range(), php_use(flat, i)));
            }
            false
        }
        "dynamic_variable_name" => {
            *dynamic = true;
            true
        }
        "function_call_expression" => {
            if let Some(f) = field(n, "function")
                && matches!(text(f, src).to_ascii_lowercase().as_str(), "compact" | "extract" | "get_defined_vars" | "eval" | "parse_str")
            {
                *dynamic = true;
            }
            true
        }
        "include_expression" | "include_once_expression" | "require_expression" | "require_once_expression" => {
            *dynamic = true;
            true
        }
        _ => true,
    }
}

fn js_scope(flat: &Flat, scope: usize, src: &[u8], marks: &mut LocalMarks) {
    // Noms déclarés dans cette fonction (pas dans les fonctions imbriquées).
    let mut declared: HashMap<&str, (Range<usize>, bool)> = HashMap::new(); // (déclaration, est un paramètre)
    flat.walk(scope, |i, n, kind| {
        if i == scope {
            return true;
        }
        if JS_SCOPES.contains(&kind) {
            return false;
        }
        match kind {
            "variable_declarator" => {
                if let Some(name) = field(n, "name").filter(|x| flat::kind(*x) == "identifier") {
                    declared.insert(text(name, src), (name.byte_range(), false));
                }
                true
            }
            "formal_parameters" => {
                for p in flat.children(i) {
                    let pn = flat.node(p);
                    let id = match flat.kind_at(p) {
                        "identifier" => Some(pn),
                        "assignment_pattern" => field(pn, "left").filter(|x| flat::kind(*x) == "identifier"),
                        "required_parameter" | "optional_parameter" => field(pn, "pattern").filter(|x| flat::kind(*x) == "identifier"),
                        _ => None,
                    };
                    if let Some(id) = id {
                        declared.insert(text(id, src), (id.byte_range(), true));
                    }
                }
                false
            }
            _ => true,
        }
    });
    if declared.is_empty() {
        return;
    }
    // Toutes les occurrences, fonctions imbriquées comprises (les closures lisent).
    let mut uses: HashMap<&str, Vec<(Range<usize>, Use)>> = HashMap::new();
    for (i, n) in flat.preorder(scope, |_| false) {
        if matches!(flat.kind_at(i), "identifier" | "shorthand_property_identifier") {
            let name = text(n, src);
            if declared.contains_key(name) {
                let p = flat.parent_of(i);
                let u = match p.map(|p| flat.kind_at(p)) {
                    Some("assignment_expression" | "augmented_assignment_expression") if p.and_then(|p| field(flat.node(p), "left")) == Some(n) => Use::Write,
                    Some("update_expression") => Use::Write,
                    _ if declared.get(name).is_some_and(|d| d.0 == n.byte_range()) => Use::Declare,
                    _ => Use::Read,
                };
                uses.entry(name).or_default().push((n.byte_range(), u));
            }
        }
    }
    for (name, list) in uses {
        let reads = list.iter().filter(|u| u.1 == Use::Read).count();
        let writes = list.iter().filter(|u| u.1 == Use::Write).count();
        let is_param = declared.get(name).is_some_and(|d| d.1);
        // Un paramètre inutilisé suivi d'autres paramètres est souvent imposé : seul le
        // dernier non lu est signalé… on reste simple : les variables seulement.
        if reads == 0 && !is_param {
            marks.unused.extend(list.iter().map(|u| u.0.clone()));
        } else if writes >= 1 && reads > 0 {
            marks.reassigned.extend(list.iter().map(|u| u.0.clone()));
        }
    }
}

/// Les blocs d'instructions où chercher du code après une sortie.
fn blocks(lang: Language) -> &'static [&'static str] {
    match lang {
        Language::Php => &["compound_statement", "case_statement", "default_statement"],
        _ => &["statement_block", "switch_case", "switch_default"],
    }
}

/// Instructions qui suivent une sortie dans le même bloc.
fn unreachable(flat: &Flat, src: &[u8], lang: Language, out: &mut Vec<Range<usize>>) {
    each(flat, blocks(lang), &mut |block| dead_code(flat_statements(flat, block), src, out));
}

/// Une instruction d'un bloc : le nœud, sa sorte et, pour une expression, son premier enfant
/// nommé et la sorte de celui-ci.
type Statement<'t> = (Node<'t>, &'t str, Option<(Node<'t>, &'t str)>);

/// Les instructions du bloc de rang `block`, lues dans le relevé.
fn flat_statements<'a, 't>(flat: &'a Flat<'t>, block: usize) -> impl Iterator<Item = Statement<'t>> + 'a {
    flat.children(block).map(|i| {
        let kind = flat.kind_at(i);
        let first = if kind == "expression_statement" { flat.children(i).next().map(|e| (flat.node(e), flat.kind_at(e))) } else { None };
        (flat.node(i), kind, first)
    })
}

/// Les instructions d'un bloc qui suivent une sortie (de la première morte, commentaires
/// sautés, à la fin de la dernière).
fn dead_code<'t>(statements: impl Iterator<Item = Statement<'t>>, src: &[u8], out: &mut Vec<Range<usize>>) {
    let mut dead_from: Option<usize> = None;
    let mut first = None;
    let mut end = 0;
    for (st, kind, expr) in statements {
        if let Some(from) = dead_from {
            if first.is_none() && st.start_byte() >= from && kind != "comment" {
                first = Some(st.start_byte());
            }
            if !matches!(kind, "comment" | "function_definition" | "function_declaration" | "class_declaration") {
                end = st.end_byte();
            }
            continue;
        }
        let exits = match kind {
            "return_statement" | "break_statement" | "continue_statement" | "throw_statement" => true,
            "expression_statement" => expr.is_some_and(|(e, kind)| match kind {
                "throw_expression" | "exit_statement" => true,
                "function_call_expression" => field(e, "function").is_some_and(|f| matches!(text(f, src), "exit" | "die")),
                _ => false,
            }),
            "exit_statement" => true,
            _ => false,
        };
        if exits {
            dead_from = Some(st.end_byte());
        }
    }
    // Depuis le début de la première instruction morte.
    if let Some(f) = first
        && end > 0
        && f < end
    {
        out.push(f..end);
    }
}

/// Ce qu'une analyse garde pour la suivante : les marques de chaque grand nœud de l'arbre
/// (relatives à son début), l'arbre lui-même et son texte. Une frappe ne change qu'un chemin
/// de l'arbre : Tree-sitter reprend tels quels les sous-arbres d'à côté (les autres méthodes,
/// les autres instructions), dont les marques se relisent ici décalées au lieu de tout
/// reparcourir (des milliers de nœuds : 8 M d'instructions par frappe sur 500 lignes de PHP).
#[derive(Default)]
pub struct Reuse {
    lang: Option<Language>,
    /// L'arbre de l'analyse précédente, gardé en vie : ses sous-arbres (les clés de `units`)
    /// ne peuvent être ni libérés ni modifiés, ni leur adresse reprise par un autre.
    _tree: Option<tree_sitter::Tree>,
    src: Vec<u8>,
    units: HashMap<usize, Unit>,
}

/// Les marques d'un grand nœud, relatives à son début.
#[derive(Clone)]
struct Unit {
    start: usize,
    len: usize,
    kind: u16,
    marks: LocalMarks,
}

/// Un nœud d'au moins tant d'octets garde ses marques pour l'analyse suivante.
const UNIT_BYTES: usize = 128;

/// Le sous-arbre de Tree-sitter derrière `n` (l'adresse de ses données) : Tree-sitter le
/// partage entre l'arbre précédent et le suivant quand une modification ne le touche pas.
/// `Node::id` ne suffit pas : c'est la place du sous-arbre chez son parent, qui change dès que
/// le parent est recopié (tout le chemin de la modification).
fn subtree_key(n: Node) -> usize {
    // SAFETY: `Node::id` est l'adresse d'un `Subtree` de l'arbre (vivant tant que `n` l'est),
    // une valeur de 8 octets : un pointeur vers les données du sous-arbre (ou, pour une petite
    // feuille, les données elles-mêmes : jamais demandé ici, `n` a des enfants). Seule la
    // valeur est lue, pour servir de clé ; une clé retrouvée est encore vérifiée (sorte,
    // longueur et texte identiques).
    unsafe { std::ptr::read_unaligned(n.id() as *const usize) }
}

/// Comme [`analyze`], en reprenant de `reuse` les marques des grands nœuds que la modification
/// n'a pas touchés (même sous-arbre de Tree-sitter, même sorte, même texte), puis en y gardant
/// celles de cet arbre-ci pour la fois suivante. Même résultat qu'`analyze` : les marques d'un
/// nœud ne dépendent que de lui et de ses descendants (une portée, un bloc et ce qu'ils
/// contiennent).
pub fn analyze_reusing(lang: Language, tree: &tree_sitter::Tree, src: &[u8], reuse: &mut Reuse) -> LocalMarks {
    let mut marks = LocalMarks::default();
    let scopes = match lang {
        Language::Php => PHP_SCOPES,
        Language::JavaScript | Language::TypeScript | Language::Tsx => JS_SCOPES,
        _ => {
            *reuse = Reuse::default();
            return marks;
        }
    };
    if reuse.lang != Some(lang) {
        reuse.units.clear();
    }
    let blocks = blocks(lang);
    enum Step<'t> {
        Enter(Node<'t>),
        /// Fin d'un grand nœud : les marques ajoutées depuis ces longueurs sont les siennes.
        Leave(Node<'t>, usize, [usize; 3]),
    }
    let mut units: HashMap<usize, Unit> = HashMap::new();
    let mut cursor = tree.walk();
    let mut block_cursor = tree.walk();
    let mut stack = vec![Step::Enter(tree.root_node())];
    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(n) => {
                let range = n.byte_range();
                let unit = range.len() >= UNIT_BYTES && n.child_count() > 0;
                let key = if unit { subtree_key(n) } else { 0 };
                if unit
                    && let Some(u) = reuse.units.get(&key)
                    && u.kind == n.kind_id()
                    && u.len == range.len()
                    && reuse.src.get(u.start..u.start + u.len) == src.get(range.clone())
                {
                    let at = range.start;
                    marks.unused.extend(u.marks.unused.iter().map(|r| r.start + at..r.end + at));
                    marks.reassigned.extend(u.marks.reassigned.iter().map(|r| r.start + at..r.end + at));
                    marks.unreachable.extend(u.marks.unreachable.iter().map(|r| r.start + at..r.end + at));
                    units.insert(key, Unit { start: at, ..u.clone() });
                    continue;
                }
                if unit {
                    stack.push(Step::Leave(n, key, [marks.unused.len(), marks.reassigned.len(), marks.unreachable.len()]));
                }
                let kind = flat::kind(n);
                if scopes.contains(&kind) {
                    // Une portée à refaire : relevée une fois, ses variables, ses portées
                    // imbriquées et ses blocs se lisent dans le relevé, sans redescendre dans
                    // l'arbre (ses grands nœuds ne gardent rien : la portée sera refaite entière
                    // si elle change encore).
                    let flat = Flat::new(n);
                    each(&flat, scopes, &mut |scope| match lang {
                        Language::Php => php_scope(&flat, scope, src, &mut marks),
                        _ => js_scope(&flat, scope, src, &mut marks),
                    });
                    each(&flat, blocks, &mut |block| dead_code(flat_statements(&flat, block), src, &mut marks.unreachable));
                    continue;
                }
                if blocks.contains(&kind) {
                    let statements = n.named_children(&mut block_cursor).map(|st| {
                        let kind = flat::kind(st);
                        (st, kind, if kind == "expression_statement" { st.named_child(0).map(|e| (e, flat::kind(e))) } else { None })
                    });
                    dead_code(statements, src, &mut marks.unreachable);
                }
                let from = stack.len();
                stack.extend(n.named_children(&mut cursor).map(Step::Enter));
                stack[from..].reverse();
            }
            Step::Leave(n, key, at) => {
                let start = n.start_byte();
                let rel = |v: &[Range<usize>]| v.iter().map(|r| r.start - start..r.end - start).collect();
                let marks = LocalMarks { unused: rel(&marks.unused[at[0]..]), reassigned: rel(&marks.reassigned[at[1]..]), unreachable: rel(&marks.unreachable[at[2]..]) };
                units.insert(key, Unit { start, len: n.end_byte() - start, kind: n.kind_id(), marks });
            }
        }
    }
    marks.unused.sort_by_key(|r| r.start);
    marks.reassigned.sort_by_key(|r| r.start);
    marks.unreachable.sort_by_key(|r| r.start);
    *reuse = Reuse { lang: Some(lang), _tree: Some(tree.clone()), src: src.to_vec(), units };
    marks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(lang: Language, src: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
        let mut p = tree_sitter::Parser::new();
        p.set_language(&crate::syntax::ts_language(lang).unwrap()).unwrap();
        let t = p.parse(src, None).unwrap();
        let m = analyze(lang, t.root_node(), src.as_bytes());
        let s = |v: &Vec<Range<usize>>| v.iter().map(|r| src[r.clone()].to_string()).collect::<Vec<_>>();
        (s(&m.unused), s(&m.reassigned), s(&m.unreachable))
    }

    #[test]
    fn php_locals() {
        let src = "<?php\nfunction f($a, $unusedParam) {\n    $x = 1;\n    $tmp = 2;\n    $x += $a;\n    foreach ($a as $k => $v) { echo $v; }\n    return $x;\n    echo 'mort';\n}\n";
        let (unused, reassigned, dead) = marks(Language::Php, src);
        assert!(unused.contains(&"$tmp".to_string()) && unused.contains(&"$unusedParam".to_string()) && unused.contains(&"$k".to_string()), "{unused:?}");
        assert!(!unused.contains(&"$v".to_string()));
        assert_eq!(reassigned.iter().filter(|r| *r == "$x").count(), 3);
        assert_eq!(dead, vec!["echo 'mort';"]);
        // compact() : rien n'est signalé.
        let (unused, _, _) = marks(Language::Php, "<?php\nfunction g() { $a = 1; return compact('a'); }\n");
        assert!(unused.is_empty());
    }

    /// Après chaque modification, les marques reprises de l'analyse précédente sont celles
    /// d'une analyse complète : frappe dans une méthode, accolade qui déplace tout, sortie
    /// ajoutée, retour en arrière.
    #[test]
    fn reusing_same_as_full() {
        use tree_sitter::{InputEdit, Point};
        let cases = [
            (Language::Php, "<?php\nclass A {\n    function f($a, $b) {\n        $x = 1;\n        $x = $a;\n        return $x;\n        echo 'mort';\n    }\n    function g() {\n        $u = 2;\n        $h = function () use ($u) { $w = 1; return $u; };\n        foreach ([1, 2] as $k => $v) { echo $v; }\n        if (true) { exit; $z = 3; }\n        return $h;\n    }\n}\nif ($q) { return; $dead = 1; }\n"),
            (Language::JavaScript, "function f(p) {\n  let n = 0;\n  const unused = 3;\n  n += p;\n  return n;\n  n = 4;\n}\nfunction g() {\n  let a = 1;\n  const h = () => { let b = a; return 2; };\n  return h;\n}\n"),
        ];
        let point = |s: &str, b: usize| Point { row: s[..b].matches('\n').count(), column: b - s[..b].rfind('\n').map_or(0, |i| i + 1) };
        for (lang, text) in cases {
            let mut src = text.to_string();
            let mut p = tree_sitter::Parser::new();
            p.set_language(&crate::syntax::ts_language(lang).unwrap()).unwrap();
            let mut tree = p.parse(&src, None).unwrap();
            let mut reuse = Reuse::default();
            let edits: [(usize, usize, &str); 7] = [(40, 40, "$y = 2; "), (60, 60, "z"), (20, 20, "}"), (20, 21, ""), (src.len() - 20, src.len() - 20, " return; "), (55, 63, ""), (10, 10, "\n\n")];
            for (k, &(a, b, ins)) in edits.iter().enumerate() {
                assert_eq!(analyze_reusing(lang, &tree, src.as_bytes(), &mut reuse), analyze(lang, tree.root_node(), src.as_bytes()), "{lang:?}, étape {k}");
                let (a, b) = (a.min(src.len()), b.min(src.len()));
                let (sp, op) = (point(&src, a), point(&src, b));
                src.replace_range(a..b, ins);
                let end = a + ins.len();
                tree.edit(&InputEdit { start_byte: a, old_end_byte: b, new_end_byte: end, start_position: sp, old_end_position: op, new_end_position: point(&src, end) });
                tree = p.parse(&src, Some(&tree)).unwrap();
            }
            assert_eq!(analyze_reusing(lang, &tree, src.as_bytes(), &mut reuse), analyze(lang, tree.root_node(), src.as_bytes()), "{lang:?}, fin");
        }
    }

    #[test]
    fn js_locals() {
        let src = "function f(p) {\n  let n = 0;\n  const unused = 3;\n  n += p;\n  return n;\n  n = 4;\n}\n";
        let (unused, reassigned, dead) = marks(Language::JavaScript, src);
        assert_eq!(unused, vec!["unused"]);
        assert!(reassigned.iter().all(|r| r == "n") && reassigned.len() >= 3);
        assert_eq!(dead, vec!["n = 4;"]);
    }
}

#[cfg(test)]
mod real_files {
    /// `TENET_LOCALS=fichier.php cargo test -p tenet-core real_files -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_marks() {
        let Ok(paths) = std::env::var("TENET_LOCALS") else { return };
        for path in paths.split(':') {
            let src = std::fs::read_to_string(path).unwrap();
            let lang = crate::Language::from_path(std::path::Path::new(path));
            let mut p = tree_sitter::Parser::new();
            p.set_language(&crate::syntax::ts_language(lang).unwrap()).unwrap();
            let t = p.parse(&src, None).unwrap();
            let m = super::analyze(lang, t.root_node(), src.as_bytes());
            let line = |b: usize| src[..b].matches('\n').count() + 1;
            for r in &m.unused {
                println!("{path}:{} unused {}", line(r.start), &src[r.clone()]);
            }
            for r in &m.unreachable {
                println!("{path}:{} dead {:?}", line(r.start), &src[r.clone()].chars().take(50).collect::<String>());
            }
            println!("{path}: {} reassigned", m.reassigned.len());
        }
    }
}


