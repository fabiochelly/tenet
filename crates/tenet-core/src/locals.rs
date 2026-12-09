//! Variables locales et code mort, d'après l'arbre : variables jamais lues (à atténuer),
//! variables réaffectées (à souligner, comme RustRover), code inatteignable après un
//! `return` / `throw` / `exit` / `break` / `continue`. PHP et JavaScript.

use std::collections::HashMap;
use std::ops::Range;

use tree_sitter::Node;

use crate::Language;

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

pub fn analyze(lang: Language, root: Node, src: &[u8]) -> LocalMarks {
    let mut marks = LocalMarks::default();
    match lang {
        Language::Php => {
            each(root, PHP_SCOPES, &mut |scope| php_scope(scope, src, &mut marks));
        }
        Language::JavaScript | Language::TypeScript | Language::Tsx => {
            each(root, JS_SCOPES, &mut |scope| js_scope(scope, src, &mut marks));
        }
        _ => return marks,
    }
    unreachable(root, src, lang, &mut marks.unreachable);
    marks.unused.sort_by_key(|r| r.start);
    marks.reassigned.sort_by_key(|r| r.start);
    marks.unreachable.sort_by_key(|r| r.start);
    marks
}

/// Appelle `f` sur chaque nœud dont le type est dans `kinds`.
fn each(root: Node, kinds: &[&str], f: &mut dyn FnMut(Node)) {
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if kinds.contains(&n.kind()) {
            f(n);
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push(ch);
        }
    }
}

/// Le parent de `path[i]` : l'ancêtre précédent du chemin, ou (en haut du chemin) celui de
/// l'arbre. `Node::parent` repart de la racine à chaque appel : coûteux sur un gros fichier,
/// d'où le chemin des ancêtres tenu pendant le parcours.
fn up_at<'t>(path: &[Node<'t>], i: usize) -> Option<Node<'t>> {
    if i > 0 { Some(path[i - 1]) } else { path.first()?.parent() }
}

/// Ce qu'on fait de la variable `node` ; `path` : ses ancêtres, le dernier est son parent.
fn php_use<'t>(node: Node<'t>, path: &[Node<'t>]) -> Use {
    let owned: Vec<Node>;
    let path = if path.is_empty() {
        owned = node.parent().into_iter().collect();
        &owned[..]
    } else {
        path
    };
    let Some(&p) = path.last() else { return Use::Read };
    let pi = path.len() - 1;
    match p.kind() {
        "assignment_expression" | "reference_assignment_expression" | "augmented_assignment_expression" if p.child_by_field_name("left") == Some(node) => Use::Write,
        "update_expression" => Use::Write,
        "simple_parameter" | "variadic_parameter" | "property_promotion_parameter" | "catch_clause" => Use::Declare,
        "pair" if up_at(path, pi).is_some_and(|g| g.kind() == "foreach_statement") => Use::Declare,
        "foreach_statement" => {
            // foreach ($liste as $v) : la liste est lue, $v naît.
            if p.named_child(0) == Some(node) { Use::Read } else { Use::Declare }
        }
        "by_ref" => php_use(p, &path[..pi]),
        // [$a, $b] = … ; list($a, $b) = …
        "array_element_initializer" | "list_literal" => {
            // On remonte : dans le chemin (path[i]) tant qu'il y en a, puis par l'arbre.
            let mut i = pi;
            let mut above: Option<Node> = None;
            loop {
                let q = match above {
                    Some(a) => a.parent(),
                    None => up_at(path, i),
                };
                let Some(q) = q else { break };
                if matches!(q.kind(), "assignment_expression") {
                    return if q.child_by_field_name("left").is_some_and(|l| l.byte_range().contains(&node.start_byte())) { Use::Write } else { Use::Read };
                }
                if !matches!(q.kind(), "array_element_initializer" | "array_creation_expression" | "list_literal" | "pair") {
                    break;
                }
                if above.is_none() && i > 0 {
                    i -= 1;
                } else {
                    above = Some(q);
                }
            }
            Use::Read
        }
        _ => Use::Read,
    }
}

fn php_scope(scope: Node, src: &[u8], marks: &mut LocalMarks) {
    let mut vars: HashMap<&str, Vec<(Range<usize>, Use)>> = HashMap::new();
    let mut dynamic = false;
    // Chaque nœud avec sa profondeur : path[..profondeur] sont ses ancêtres (path[0] : la portée).
    let mut path: Vec<Node> = vec![scope];
    let mut stack: Vec<(Node, usize)> = Vec::new();
    let mut c = scope.walk();
    for ch in scope.named_children(&mut c) {
        stack.push((ch, 1));
    }
    while let Some((n, depth)) = stack.pop() {
        path.truncate(depth);
        match n.kind() {
            // Fonctions imbriquées : leur propre portée (une closure ne voit que son `use`).
            "function_definition" | "method_declaration" | "class_declaration" => continue,
            "anonymous_function" => {
                let mut c = n.walk();
                path.push(n);
                for ch in n.named_children(&mut c) {
                    if ch.kind() == "anonymous_function_use_clause" {
                        stack.push((ch, depth + 1));
                    }
                }
                continue;
            }
            "global_declaration" | "function_static_declaration" => {
                // Variables liées ailleurs : jamais signalées.
                let mut c = n.walk();
                for ch in n.named_children(&mut c) {
                    let name = text(ch, src).split('=').next().unwrap_or("").trim();
                    vars.entry(name).or_default().push((0..0, Use::Declare));
                    vars.entry(name).or_default().push((0..0, Use::Read));
                }
                continue;
            }
            "variable_name" => {
                let name = text(n, src);
                if path.last().is_some_and(|p| p.kind() == "dynamic_variable_name") {
                    dynamic = true;
                }
                if !SUPERGLOBALS.contains(&name) {
                    vars.entry(name).or_default().push((n.byte_range(), php_use(n, &path)));
                }
                continue;
            }
            "dynamic_variable_name" => dynamic = true,
            "function_call_expression" => {
                let f = n.child_by_field_name("function").map(|f| text(f, src).to_ascii_lowercase()).unwrap_or_default();
                if matches!(f.as_str(), "compact" | "extract" | "get_defined_vars" | "eval" | "parse_str") {
                    dynamic = true;
                }
            }
            "include_expression" | "include_once_expression" | "require_expression" | "require_once_expression" => dynamic = true,
            _ => {}
        }
        path.push(n);
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push((ch, depth + 1));
        }
    }
    let abstract_or_empty = scope.child_by_field_name("body").is_none();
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

fn js_scope(scope: Node, src: &[u8], marks: &mut LocalMarks) {
    // Noms déclarés dans cette fonction (pas dans les fonctions imbriquées).
    let mut declared: HashMap<&str, (Range<usize>, bool)> = HashMap::new(); // (déclaration, est un paramètre)
    let mut stack: Vec<Node> = Vec::new();
    let mut c = scope.walk();
    for ch in scope.named_children(&mut c) {
        stack.push(ch);
    }
    while let Some(n) = stack.pop() {
        if JS_SCOPES.contains(&n.kind()) {
            continue;
        }
        match n.kind() {
            "variable_declarator" => {
                if let Some(name) = n.child_by_field_name("name").filter(|x| x.kind() == "identifier") {
                    declared.insert(text(name, src), (name.byte_range(), false));
                }
            }
            "formal_parameters" => {
                let mut c = n.walk();
                for p in n.named_children(&mut c) {
                    let id = match p.kind() {
                        "identifier" => Some(p),
                        "assignment_pattern" => p.child_by_field_name("left").filter(|x| x.kind() == "identifier"),
                        "required_parameter" | "optional_parameter" => p.child_by_field_name("pattern").filter(|x| x.kind() == "identifier"),
                        _ => None,
                    };
                    if let Some(id) = id {
                        declared.insert(text(id, src), (id.byte_range(), true));
                    }
                }
                continue;
            }
            _ => {}
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push(ch);
        }
    }
    if declared.is_empty() {
        return;
    }
    // Toutes les occurrences, fonctions imbriquées comprises (les closures lisent).
    let mut uses: HashMap<&str, Vec<(Range<usize>, Use)>> = HashMap::new();
    // Les ancêtres tenus pendant le parcours (voir up_at).
    let mut path: Vec<Node> = Vec::new();
    let mut stack = vec![(scope, 0)];
    while let Some((n, depth)) = stack.pop() {
        path.truncate(depth);
        if matches!(n.kind(), "identifier" | "shorthand_property_identifier") {
            let name = text(n, src);
            if declared.contains_key(name) {
                let p = if path.is_empty() { n.parent() } else { path.last().copied() };
                let u = match p.map(|p| p.kind()) {
                    Some("assignment_expression" | "augmented_assignment_expression") if p.and_then(|p| p.child_by_field_name("left")) == Some(n) => Use::Write,
                    Some("update_expression") => Use::Write,
                    _ if declared.get(name).is_some_and(|d| d.0 == n.byte_range()) => Use::Declare,
                    _ => Use::Read,
                };
                uses.entry(name).or_default().push((n.byte_range(), u));
            }
        }
        path.push(n);
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            stack.push((ch, depth + 1));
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

/// Instructions qui suivent une sortie dans le même bloc.
fn unreachable(root: Node, src: &[u8], lang: Language, out: &mut Vec<Range<usize>>) {
    let blocks: &[&str] = match lang {
        Language::Php => &["compound_statement", "case_statement", "default_statement"],
        _ => &["statement_block", "switch_case", "switch_default"],
    };
    each(root, blocks, &mut |block| {
        let mut c = block.walk();
        let mut dead_from: Option<usize> = None;
        let mut end = 0;
        for st in block.named_children(&mut c) {
            if let Some(start) = dead_from {
                if !matches!(st.kind(), "comment" | "function_definition" | "function_declaration" | "class_declaration") {
                    end = st.end_byte();
                    let _ = start;
                }
                continue;
            }
            let exits = match st.kind() {
                "return_statement" | "break_statement" | "continue_statement" | "throw_statement" => true,
                "expression_statement" => {
                    let e = st.named_child(0);
                    e.is_some_and(|e| e.kind() == "throw_expression" || (e.kind() == "exit_statement") || (e.kind() == "function_call_expression" && e.child_by_field_name("function").is_some_and(|f| matches!(text(f, src), "exit" | "die"))))
                }
                "exit_statement" => true,
                _ => false,
            };
            if exits {
                dead_from = Some(st.end_byte());
            }
        }
        if let Some(_from) = dead_from
            && end > 0
        {
            // Depuis le début de la première instruction morte.
            let mut c = block.walk();
            let first = block.named_children(&mut c).find(|s| s.start_byte() >= _from && !matches!(s.kind(), "comment")).map(|s| s.start_byte());
            if let Some(f) = first
                && f < end
            {
                out.push(f..end);
            }
        }
    });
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
