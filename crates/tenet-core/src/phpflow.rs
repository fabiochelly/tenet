//! Inspections PHP qui suivent le code d'une fonction dans l'ordre où il s'écrit :
//!
//! - `unchecked-db-row` : le résultat de `db::row()` (false quand la requête ne trouve rien)
//!   lu comme un tableau avant toute vérification ;
//! - `unreachable` : instruction placée après un `return`, `throw`, `exit`, `break`… ;
//! - `unused-private` : méthode ou propriété privée que la classe n'utilise jamais ;
//! - `loose-numeric-string` : `==` avec une chaîne comme '0123', que PHP compare en nombre ;
//! - `sql-injection`, `xss`, `command-injection`, `path-injection` : une donnée de la requête
//!   HTTP (`$_GET`, `$_POST`…) qui arrive telle quelle dans une requête SQL, un `echo`, une
//!   commande système ou un chemin de fichier ;
//! - `object-injection` (`unserialize`), `file-inclusion` (`include`/`require`), `open-redirect`
//!   (`header('Location: ' . …)`), `ssrf` (URL vers `curl`, `file_get_contents('http…')`, un
//!   client HTTP), `header-injection` (en-têtes de `mail()`), `code-injection` (`eval`,
//!   `assert`, `create_function`), `mass-assignment` (`extract()` de la requête) : la même
//!   donnée, vers d'autres usages dangereux.
//!
//! Même principe que le reste des inspections : dans le doute, ne rien dire. Une donnée qui
//! passe par une fonction inconnue, un cast numérique ou une condition (`if`, `preg_match`…)
//! est considérée comme vérifiée.

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use crate::flat::{Flat, field, kind};
use crate::phpcheck::{Finding, Level, Note};

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

fn is_function(n: Node) -> bool {
    is_function_kind(kind(n))
}

fn is_function_kind(k: &str) -> bool {
    matches!(k, "function_definition" | "method_declaration" | "anonymous_function" | "arrow_function")
}

fn is_class(n: Node) -> bool {
    is_class_kind(kind(n))
}

fn is_class_kind(k: &str) -> bool {
    matches!(k, "class_declaration" | "trait_declaration" | "enum_declaration" | "interface_declaration" | "anonymous_class")
}

/// Les nœuds d'une portée (corps d'une fonction, ou le fichier hors fonctions et classes), dans
/// l'ordre du texte. Les fonctions imbriquées n'y sont pas, sauf leur clause `use (…)`. À côté,
/// la sorte de chaque nœud, lue dans le relevé.
fn scope_nodes<'t>(flat: &Flat<'t>, scope: usize) -> (Vec<Node<'t>>, Vec<&'t str>) {
    let mut out = Vec::new();
    let mut kinds = Vec::new();
    let end = flat.end(scope);
    let mut i = scope;
    while i < end {
        let (n, k) = (flat.node(i), flat.kind_at(i));
        if i != scope && (is_function_kind(k) || is_class_kind(k)) {
            if k == "anonymous_function" {
                for u in flat.children(i).filter(|&u| flat.kind_at(u) == "anonymous_function_use_clause") {
                    out.push(flat.node(u));
                    kinds.push(flat.kind_at(u));
                    out.extend(flat.children(u).map(|k| flat.node(k)));
                    kinds.extend(flat.children(u).map(|k| flat.kind_at(k)));
                }
            }
            i = flat.end(i);
            continue;
        }
        out.push(n);
        kinds.push(k);
        i += 1;
    }
    (out, kinds)
}

/// Toutes les portées d'un fichier : le fichier lui-même, puis chaque fonction et méthode.
fn scopes(flat: &Flat) -> Vec<usize> {
    let mut out = vec![0];
    flat.walk(0, |i, _, k| {
        if i != 0 && is_function_kind(k) {
            out.push(i);
        }
        true
    });
    out
}

/// `row_may_fail` : `db::row()` du projet peut renvoyer false (sinon `unchecked-db-row` se tait).
pub fn check(root: Node, src: &[u8], row_may_fail: bool, out: &mut Vec<Finding>) {
    check_flat(&Flat::new(root), src, row_may_fail, out);
}

/// [`check`] sur les nœuds déjà relevés du fichier.
pub fn check_flat(flat: &Flat, src: &[u8], row_may_fail: bool, out: &mut Vec<Finding>) {
    for scope in scopes(flat) {
        let (nodes, kinds) = scope_nodes(flat, scope);
        if row_may_fail {
            db_row(flat, &nodes, &kinds, src, out);
        }
        taint(flat, flat.node(scope), &nodes, &kinds, src, out);
        if scope != 0 {
            unused_locals(flat, scope, src, out);
        }
    }
    flat.walk(0, |_, n, k| {
        match k {
            "compound_statement" | "case_statement" | "default_statement" | "colon_block" | "program" => unreachable(flat, n, src, out),
            "class_declaration" | "enum_declaration" => unused_private(n, src, out),
            "binary_expression" => loose_numeric(n, src, out),
            _ => {}
        }
        true
    });
}

// ---------------------------------------------------------------- variables jamais lues

/// Variable locale qui reçoit une valeur (`$x = …`) que la fonction ne lit jamais. Prudent : toute
/// mention de `$x` ailleurs dans la fonction compte comme une lecture (closures, `unset`,
/// `$x[] = …`) ; rien n'est dit dans une fonction qui peut lire ses variables autrement
/// (`compact`, `extract`, `get_defined_vars`, `$$`, `include`, `eval`), ni des variables
/// `global`, `static` ou prises par référence. Les paramètres sont l'affaire de Mago.
fn unused_locals(flat: &Flat, scope: usize, src: &[u8], out: &mut Vec<Finding>) {
    let body = flat.node(scope);
    let lower = text(body, src).to_ascii_lowercase();
    let dynamic = ["compact(", "extract(", "get_defined_vars(", "$$", "${", "eval(", "include", "require", "func_get_args("];
    if dynamic.iter().any(|d| lower.contains(d)) {
        return;
    }
    let mut writes: Vec<(String, Node)> = Vec::new();
    let mut reads: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut skipped: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Les fonctions imbriquées ont leur propre passage : leurs écritures ne comptent pas ici,
    // leurs lectures si (prudence).
    let mut nested: Vec<std::ops::Range<usize>> = Vec::new();
    flat.walk(scope, |i, n, k| {
        match k {
            _ if i != scope && is_function_kind(k) => nested.push(n.byte_range()),
            // Un paramètre pris par référence (`&$cnt`) : l'appelant lit ce qu'on y écrit.
            "simple_parameter" | "variadic_parameter" if field(n, "reference_modifier").is_some() => {
                if let Some(v) = field(n, "name") {
                    skipped.insert(text(v, src).to_string());
                }
            }
            "global_declaration" | "function_static_declaration" | "by_ref" | "reference_modifier" => {
                let mut vars = Vec::new();
                vars_in(n, src, &mut vars);
                skipped.extend(vars.into_iter().map(str::to_string));
            }
            "assignment_expression" if text(n, src).contains("= &") || text(n, src).contains("=&") => {
                let mut vars = Vec::new();
                vars_in(n, src, &mut vars);
                skipped.extend(vars.into_iter().map(str::to_string));
            }
            "variable_name" => {
                let name = text(n, src).to_string();
                let parent = flat.parent(n);
                let written = parent.is_some_and(|p| p.kind() == "assignment_expression" && crate::flat::field(p, "left").is_some_and(|l| l.id() == n.id()));
                if written {
                    if !nested.iter().any(|r| r.contains(&n.start_byte())) {
                        writes.push((name, n));
                    }
                } else if !parent.is_some_and(|p| p.kind() == "simple_parameter" || p.kind() == "variadic_parameter" || p.kind() == "property_promotion_parameter") {
                    reads.insert(name);
                }
            }
            _ => {}
        }
        true
    });
    let mut seen = std::collections::HashSet::new();
    for (name, n) in writes {
        // `$this` et les superglobales (`$_SESSION = …` est lu ailleurs).
        if name == "$this" || name == "$GLOBALS" || name.starts_with("$_") && name[2..].chars().all(|c| c.is_ascii_uppercase()) || reads.contains(&name) || skipped.contains(&name) || !seen.insert(name.clone()) {
            continue;
        }
        out.push(Finding { range: n.byte_range(), level: Level::Weak, code: "unused-variable", args: vec![name], notes: Vec::new() });
    }
}

// ---------------------------------------------------------------- db::row non vérifié

/// Une requête qui trouve toujours une ligne : `SELECT COUNT(*)…` sans GROUP BY, `SELECT` sans
/// table (`SELECT NOW()`), table lue sans condition (`… ORDER BY id LIMIT 1`, vide seulement
/// sur une base vide), ou l'utilisateur connecté (`WHERE id=$_SESSION[user_id]`, il existe
/// forcément). Sur du code ancien, ce sont les cas les plus fréquents de fausse alerte.
fn always_one_row(sql: &str) -> bool {
    let s = sql.to_ascii_uppercase();
    let aggregate = ["COUNT(", "SUM(", "MAX(", "MIN(", "AVG(", "GROUP_CONCAT("].iter().any(|a| s.contains(a));
    if aggregate && !s.contains("GROUP BY") {
        return true;
    }
    let select = s.trim_start_matches(['"', '\'', ' ']).starts_with("SELECT ");
    let word = |w: &str| s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|t| t == w);
    if select && !word("WHERE") && !word("HAVING") && !word("JOIN") && !word("GROUP") {
        return true;
    }
    // L'utilisateur connecté, seul critère.
    let me = ["$_SESSION[USER_ID]", "$_SESSION['USER_ID']", "{$_SESSION['USER_ID']}"].iter().any(|m| s.contains(&format!("ID={m}")) || s.contains(&format!("ID = {m}")));
    select && me && !word("AND") && !word("OR")
}

fn is_db_call(n: Node, src: &[u8], names: &[&str]) -> bool {
    kind(n) == "scoped_call_expression"
        && field(n, "scope").is_some_and(|s| text(s, src).trim_start_matches('\\').eq_ignore_ascii_case("db"))
        && field(n, "name").is_some_and(|m| names.iter().any(|x| text(m, src).eq_ignore_ascii_case(x)))
}

fn first_arg<'t>(call: Node<'t>) -> Option<Node<'t>> {
    let args = field(call, "arguments")?;
    let mut c = args.walk();
    let a = args.named_children(&mut c).find(|a| kind(a) == "argument")?;
    a.named_child(a.named_child_count().saturating_sub(1) as u32)
}

/// La lecture est-elle sans danger sur false ? Sous `isset`, `empty`, à gauche de `??`, ou `@`.
fn guarded_read<'t>(flat: &Flat<'t>, mut n: Node<'t>, src: &[u8]) -> bool {
    while let Some(p) = flat.parent(n) {
        match kind(p) {
            "function_call_expression" if field(p, "function").is_some_and(|f| matches!(text(f, src).to_ascii_lowercase().as_str(), "isset" | "empty")) => return true,
            "binary_expression" if field(p, "left").is_some_and(|l| l.id() == n.id()) && op(p, src) == "??" => return true,
            "error_suppression_expression" => return true,
            "expression_statement" | "compound_statement" | "return_statement" | "echo_statement" => return false,
            _ => {}
        }
        n = p;
    }
    false
}

fn op<'a>(n: Node, src: &'a [u8]) -> &'a str {
    match (field(n, "left"), field(n, "right")) {
        (Some(l), Some(r)) => std::str::from_utf8(&src[l.end_byte()..r.start_byte()]).unwrap_or("").trim(),
        _ => "",
    }
}

fn db_row(flat: &Flat, nodes: &[Node], kinds: &[&str], src: &[u8], out: &mut Vec<Finding>) {
    for (i, a) in nodes.iter().enumerate() {
        if kinds[i] != "assignment_expression" || flat.parent(a).is_none_or(|p| kind(p) != "expression_statement") {
            continue;
        }
        let (Some(left), Some(right)) = (field(a, "left"), field(a, "right")) else { continue };
        if kind(left) != "variable_name" || !is_db_call(right, src, &["row"]) {
            continue;
        }
        let var = text(left, src);
        // La requête : en clair, ou dans une variable affectée plus haut.
        if let Some(arg) = first_arg(right) {
            let sql = if kind(arg) == "variable_name" {
                let name = text(arg, src);
                nodes[..i]
                    .iter()
                    .zip(&kinds[..i])
                    .rev()
                    .find(|(n, k)| **k == "assignment_expression" && field(n, "left").is_some_and(|l| text(l, src) == name))
                    .and_then(|(n, _)| field(n, "right"))
                    .map_or("", |r| text(r, src))
            } else {
                text(arg, src)
            };
            if always_one_row(sql) {
                continue;
            }
        }
        // La première mention de la variable après l'affectation.
        let Some((next, _)) = nodes[i + 1..].iter().zip(&kinds[i + 1..]).find(|(n, k)| **k == "variable_name" && n.start_byte() >= a.end_byte() && text(**n, src) == var) else { continue };
        let Some(sub) = flat.parent(next).filter(|p| kind(p) == "subscript_expression" && p.named_child(0).is_some_and(|o| o.id() == next.id())) else { continue };
        // Une écriture ($row['x'] = …) n'est pas une lecture.
        if flat
            .parent(sub)
            .is_some_and(|p| matches!(kind(p), "assignment_expression" | "augmented_assignment_expression" | "reference_assignment_expression") && field(p, "left").is_some_and(|l| l.id() == sub.id()))
        {
            continue;
        }
        if guarded_read(flat, sub, src) {
            continue;
        }
        out.push(Finding { range: sub.byte_range(), level: Level::Warning, code: "unchecked-db-row", args: vec![var.to_string(), text(sub, src).to_string()], notes: vec![Note::here(a.byte_range(), "assigned", var)] });
    }
}

// ---------------------------------------------------------------- code jamais atteint

fn terminates(n: Node, src: &[u8]) -> bool {
    match kind(n) {
        "return_statement" | "break_statement" | "continue_statement" | "exit_statement" | "goto_statement" => true,
        "expression_statement" => n.named_child(0).is_some_and(|e| {
            matches!(kind(e), "throw_expression" | "exit_statement")
                || (kind(e) == "function_call_expression" && field(e, "function").is_some_and(|f| matches!(text(f, src).to_ascii_lowercase().as_str(), "exit" | "die")))
        }),
        _ => false,
    }
}

fn unreachable(flat: &Flat, block: Node, src: &[u8], out: &mut Vec<Finding>) {
    // Les enfants nommés du bloc, lus dans le relevé.
    let Some(b) = flat.index(block) else { return };
    let stmts: Vec<Node> = flat.children(b).filter(|&i| !matches!(flat.kind_at(i), "comment" | "empty_statement")).map(|i| flat.node(i)).collect();
    let skip = usize::from(matches!(kind(block), "case_statement" | "default_statement")); // la valeur du case
    for (i, s) in stmts.iter().enumerate().skip(skip) {
        if !terminates(*s, src) {
            continue;
        }
        let Some(next) = stmts.get(i + 1) else { break };
        // Déclarations (connues avant l'exécution), étiquettes de goto, HTML après `?>`.
        if is_function(*next)
            || is_class(*next)
            || matches!(kind(next), "named_label_statement" | "text_interpolation" | "text" | "php_tag" | "const_declaration" | "namespace_definition" | "namespace_use_declaration")
        {
            break;
        }
        // `return …; break;` dans un case : une habitude sans conséquence.
        if skip == 1 && kind(next) == "break_statement" && stmts.len() == i + 2 {
            break;
        }
        if kind(s) == "break_statement" && kind(next) == "break_statement" {
            break;
        }
        let what = text(*s, src).split(['(', ';', ' ']).next().unwrap_or("").to_string();
        let first_line = text(*next, src).lines().next().unwrap_or("");
        out.push(Finding { range: next.start_byte()..next.start_byte() + first_line.len(), level: Level::Warning, code: "unreachable", args: vec![what], notes: Vec::new() });
        break;
    }
}

// ---------------------------------------------------------------- privés inutilisés

/// Les mentions de `word` (mot entier, sans tenir compte de la casse) dans `lower`, le texte
/// déjà mis en minuscules (ASCII), une fois pour tous les membres de la classe.
fn word_count(lower: &str, word: &str) -> usize {
    let hb = lower.as_bytes();
    let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80;
    let w = word.to_ascii_lowercase();
    let whole = |i: usize| {
        let before = i == 0 || !is_id(hb[i - 1]);
        let after = i + w.len() >= hb.len() || !is_id(hb[i + w.len()]);
        before && after
    };
    if w.is_empty() {
        return lower.match_indices("").filter(|(i, _)| whole(*i)).count();
    }
    // Les mêmes occurrences que `str::match_indices` (sans chevauchement, de gauche à droite),
    // cherchées plus vite : une classe de 200 membres privés relit 200 fois son texte.
    memchr::memmem::find_iter(hb, w.as_bytes()).filter(|&i| whole(i)).count()
}

fn unused_private(class: Node, src: &[u8], out: &mut Vec<Finding>) {
    let Some(body) = field(class, "body") else { return };
    let all = text(class, src);
    let has = |w: &str| memchr::memmem::find(all.as_bytes(), w.as_bytes()).is_some();
    // Appels et accès dynamiques : `$this->$m()`, `[$this, $m]`, `call_user_func`… on ne sait pas.
    // Cherchés dans le texte de la classe seulement s'il y a un membre privé à juger.
    let mut dynamic_calls = None;
    let mut dynamic_props = None;
    let mut lower = None;
    let mut c = body.walk();
    for m in body.named_children(&mut c) {
        let mut cc = m.walk();
        let private = m.named_children(&mut cc).any(|x| kind(x) == "visibility_modifier" && text(x, src) == "private");
        if !private {
            continue;
        }
        match kind(m) {
            "method_declaration" if !*dynamic_calls.get_or_insert_with(|| has("->$") || has("->{") || has("::$$") || has("call_user_func") || has("__call")) => {
                let Some(name) = field(m, "name") else { continue };
                let n = text(name, src);
                if n.starts_with("__") {
                    continue;
                }
                if word_count(lower.get_or_insert_with(|| all.to_ascii_lowercase()), n) <= 1 {
                    out.push(Finding { range: name.byte_range(), level: Level::Info, code: "unused-private", args: vec![format!("{n}()")], notes: Vec::new() });
                }
            }
            "property_declaration" if !*dynamic_props.get_or_insert_with(|| has("->$") || has("->{") || ["get_object_vars", "__get", "__set", "(array)", "serialize", "var_export", "json_encode", "property_exists", "Reflection", "__sleep", "__serialize", "foreach ($this"].iter().any(|w| has(w))) => {
                let mut ec = m.walk();
                for el in m.named_children(&mut ec).filter(|e| kind(e) == "property_element") {
                    let Some(v) = el.named_child(0).filter(|v| kind(v) == "variable_name") else { continue };
                    let n = text(v, src).trim_start_matches('$');
                    if word_count(lower.get_or_insert_with(|| all.to_ascii_lowercase()), n) <= 1 {
                        out.push(Finding { range: v.byte_range(), level: Level::Info, code: "unused-private", args: vec![format!("${n}")], notes: Vec::new() });
                    }
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- == et chaînes numériques

fn loose_numeric(n: Node, src: &[u8], out: &mut Vec<Finding>) {
    let o = op(n, src);
    if !matches!(o, "==" | "!=" | "<>") {
        return;
    }
    let (Some(l), Some(r)) = (field(n, "left"), field(n, "right")) else { return };
    for (lit, other) in [(l, r), (r, l)] {
        if !matches!(kind(lit), "string" | "encapsed_string") || matches!(kind(other), "string" | "encapsed_string") {
            continue;
        }
        let raw = text(lit, src);
        let inner = raw.trim_matches(['\'', '"']);
        let digits = inner.len() >= 2 && inner.bytes().all(|b| b.is_ascii_digit());
        // '0123' == '123', '1e3' == '1000' : comparés comme des nombres.
        let leading_zero = digits && inner.starts_with('0');
        let exponent = {
            let (a, b) = inner.split_once(['e', 'E']).unwrap_or(("", ""));
            !a.is_empty() && !b.is_empty() && a.bytes().all(|x| x.is_ascii_digit()) && b.bytes().all(|x| x.is_ascii_digit())
        };
        if leading_zero || exponent {
            out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "loose-numeric-string", args: vec![raw.to_string(), o.to_string()], notes: Vec::new() });
            return;
        }
    }
}

// ---------------------------------------------------------------- données de la requête HTTP

/// Fonctions qui rendent leur argument presque tel quel : la donnée reste dangereuse.
const TRANSPARENT: &[&str] = &[
    "trim", "ltrim", "rtrim", "strtolower", "strtoupper", "ucfirst", "lcfirst", "ucwords", "sprintf", "vsprintf", "implode", "join", "str_replace", "str_ireplace", "substr", "mb_substr", "urldecode",
    "rawurldecode", "stripslashes", "base64_decode", "html_entity_decode", "strrev", "str_pad", "mb_strtolower", "mb_strtoupper", "nl2br", "strval", "preg_replace", "str_repeat",
];

const SOURCES: &[&str] = &["$_GET", "$_POST", "$_REQUEST", "$_COOKIE"];

struct Taint<'s> {
    src: &'s [u8],
    /// Variables qui portent une donnée de la requête → le chemin qui l'y a menée.
    vars: HashMap<String, Vec<Note>>,
    /// Paramètres du point d'entrée (`$args` d'une méthode `#[ajax]`) : remplis par la requête.
    params: Vec<String>,
    /// Clés vérifiées d'une entrée (`$args['id']` testé par `is_numeric`, ou réaffecté propre) :
    /// les autres clés restent à vérifier.
    clean: HashSet<(String, String)>,
    /// Variables copiées d'une clé d'entrée (`$t = $args['t']`) → cette clé.
    alias: HashMap<String, (String, String)>,
    /// Variables dont la valeur commence par une adresse dont le site est écrit en clair
    /// (`'https://site.fr/api' . $x`, `'/page?id=' . $x`) : une redirection vers elles reste
    /// sur ce site.
    pinned: HashSet<String>,
}

/// Les paramètres d'un point d'entrée (méthode publique marquée d'un attribut comme `#[ajax]`
/// ou `#[Route]`) : ce que la requête HTTP y envoie. Un paramètre typé nombre, booléen ou objet
/// ne porte rien de dangereux.
fn entry_params(f: Node, src: &[u8]) -> Vec<String> {
    if kind(f) != "method_declaration" {
        return Vec::new();
    }
    let attrs = crate::beliefs::attributes(f, src);
    if !attrs.iter().any(|a| !matches!(a.as_str(), "override" | "deprecated" | "returntypewillchange" | "pure" | "noreturn" | "sensitiveparameter")) {
        return Vec::new();
    }
    let mut c = f.walk();
    let public = f.named_children(&mut c).find(|c| kind(c) == "visibility_modifier").is_none_or(|v| text(v, src).eq_ignore_ascii_case("public"));
    if !public {
        return Vec::new();
    }
    let Some(ps) = field(f, "parameters") else { return Vec::new() };
    let mut c = ps.walk();
    ps.named_children(&mut c)
        .filter(|p| kind(p) == "simple_parameter")
        .filter(|p| field(p, "type").is_none_or(|t| matches!(text(t, src).trim_start_matches('?').to_ascii_lowercase().as_str(), "array" | "string" | "mixed")))
        .filter_map(|p| field(p, "name").map(|n| text(n, src).to_string()))
        .collect()
}

/// `n` (dans la condition `top`) n'est que testé pour sa présence : `isset(…)`, `empty(…)`,
/// `array_key_exists(…)`, `… ?? …`. `flat` : le relevé des nœuds, où lire les parents s'il y
/// en a un (sinon, dans l'arbre).
fn presence_only<'t>(flat: Option<&Flat<'t>>, n: Node<'t>, top: Node<'t>, src: &[u8]) -> bool {
    let parent = |x: Node<'t>| match flat {
        Some(f) => f.parent(x),
        None => x.parent(),
    };
    let mut up = parent(n);
    while let Some(p) = up {
        let head = text(p, src).trim_start().to_ascii_lowercase();
        if kind(p).contains("isset") || kind(p).contains("empty") || (kind(p) == "function_call_expression" && (head.starts_with("isset") || head.starts_with("empty") || head.starts_with("array_key_exists"))) || (kind(p) == "binary_expression" && op(p, src) == "??") {
            return true;
        }
        if p.id() == top.id() || is_function(p) {
            break;
        }
        up = parent(p);
    }
    false
}

/// `$x['clé']` (clé écrite en clair) : la variable et la clé.
fn keyed<'s>(n: Node, src: &'s [u8]) -> Option<(&'s str, &'s str)> {
    if kind(n) != "subscript_expression" {
        return None;
    }
    let obj = n.named_child(0).filter(|o| kind(o) == "variable_name")?;
    let k = n.named_child(1)?;
    if !matches!(kind(k), "string" | "encapsed_string" | "name" | "integer" | "string_content") {
        return None;
    }
    Some((text(obj, src), text(k, src).trim_matches(['\'', '"'])))
}

/// Une donnée de la requête trouvée dans une expression : son nom, et le chemin depuis l'entrée
/// (entrée, puis variables traversées).
type Flow = (String, Vec<Note>);

/// Au plus tant d'étapes : l'entrée, puis les dernières variables traversées.
const MAX_STEPS: usize = 8;

/// Le chemin de `flow` prolongé par la variable `var` (son nœud à gauche de l'affectation).
fn through(mut steps: Vec<Note>, var: Node, src: &[u8]) -> Vec<Note> {
    let name = text(var, src);
    // `$x = trim($x)` : la même variable, pas une nouvelle étape.
    if steps.last().is_some_and(|n| n.what == "via" && n.arg == name) {
        return steps;
    }
    steps.push(Note::here(var.byte_range(), "via", name));
    if steps.len() > MAX_STEPS {
        steps.drain(1..steps.len() - (MAX_STEPS - 1));
    }
    steps
}

impl Taint<'_> {
    /// L'expression porte-t-elle une donnée de la requête non vérifiée ? Rend le nom de la source
    /// et le chemin depuis l'entrée.
    ///
    /// Sans récursion : chaque forme rend sa réponse, ou s'en remet à des sous-expressions dans
    /// l'ordre (la première qui répond l'emporte), d'où un parcours en profondeur sur une pile.
    /// `'a' . $x . 'b' . …` sur des milliers de termes est un arbre aussi profond.
    fn of(&self, n: Node) -> Option<Flow> {
        let src = self.src;
        // Chaque nœud porte l'indice de ce que les conditions des ternaires qui l'entourent ont
        // vérifié (`preg_match($re, $args['ids']) ? "… $args[ids]" : …`) : `guards[0]` est vide.
        let mut guards: Vec<HashSet<String>> = vec![HashSet::new()];
        let mut stack = vec![(n, 0usize)];
        let mut next: Vec<Node> = Vec::new();
        while let Some((n, g)) = stack.pop() {
            next.clear();
            let mut body_guard = None;
            match kind(n) {
                "variable_name" => {
                    let v = text(n, src);
                    if guards[g].contains(v) {
                        continue;
                    }
                    if SOURCES.contains(&v) || self.params.iter().any(|p| p == v) {
                        // `$_GET['id']` plutôt que `$_GET` seul.
                        let at = n.parent().filter(|p| kind(p) == "subscript_expression" && p.named_child(0).is_some_and(|o| o.id() == n.id())).unwrap_or(n);
                        return Some((v.to_string(), vec![Note::here(at.byte_range(), "source", text(at, src))]));
                    }
                    if let Some(steps) = self.vars.get(v) {
                        return Some((v.to_string(), steps.clone()));
                    }
                }
                "subscript_expression" => {
                    if let Some(obj) = n.named_child(0) {
                        if text(obj, src) == "$_SERVER" {
                            let k = n.named_child(1).map_or("", |k| text(k, src));
                            let k = k.trim_matches(['\'', '"']);
                            if k.starts_with("HTTP_") || matches!(k, "REQUEST_URI" | "QUERY_STRING" | "PHP_SELF" | "PATH_INFO") {
                                return Some((format!("$_SERVER['{k}']"), vec![Note::here(n.byte_range(), "source", text(n, src))]));
                            }
                        } else if keyed(n, src).is_none_or(|(v, k)| !self.clean.contains(&(v.to_string(), k.to_string())) && !guards[g].contains(&format!("{v}\0{k}"))) {
                            next.push(obj);
                        }
                    }
                }
                "parenthesized_expression" => next.extend(n.named_child(0)),
                "binary_expression" => {
                    // Calculs et comparaisons : un nombre ou un booléen.
                    if matches!(op(n, src), "." | "??")
                        && let Some(l) = field(n, "left")
                    {
                        next.push(l);
                        next.extend(field(n, "right"));
                    }
                }
                "conditional_expression" => {
                    // Ce que la condition vérifie vaut dans la branche « vrai ».
                    let checked = field(n, "condition").map(|c| self.checked_in(c)).unwrap_or_default();
                    if let Some(b) = field(n, "body") {
                        if checked.is_empty() {
                            next.push(b);
                        } else {
                            let mut set = guards[g].clone();
                            set.extend(checked);
                            guards.push(set);
                            body_guard = Some((b, guards.len() - 1));
                        }
                    }
                    next.extend(field(n, "alternative"));
                }
                "assignment_expression" => next.extend(field(n, "right")),
                "cast_expression" => {
                    let ty = field(n, "type").map_or("", |t| text(t, src)).to_ascii_lowercase();
                    if ty.contains("string") {
                        next.extend(field(n, "value"));
                    }
                }
                "encapsed_string" | "heredoc" | "heredoc_body" | "array_creation_expression" | "array_element_initializer" | "argument" | "arguments" | "sequence_expression" => {
                    let mut c = n.walk();
                    next.extend(n.named_children(&mut c));
                }
                "function_call_expression" => {
                    if let Some(f) = field(n, "function")
                        && TRANSPARENT.contains(&text(f, src).to_ascii_lowercase().as_str())
                    {
                        next.extend(field(n, "arguments"));
                    }
                }
                _ => {}
            }
            // À l'envers sur la pile : la première sous-expression sort la première.
            stack.extend(next.iter().rev().map(|x| (*x, g)));
            stack.extend(body_guard);
        }
        None
    }

    /// Ce qu'une condition vérifie : les clés d'entrée testées (`$args['id']` passé à
    /// `preg_match`, comparé…, pas seulement `isset`), noté `variable\0clé`, et les variables
    /// passées à une fonction qui vérifie (`is_numeric($x)`).
    fn checked_in(&self, c: Node) -> Vec<String> {
        let src = self.src;
        let mut out = Vec::new();
        let mut stack = vec![c];
        while let Some(x) = stack.pop() {
            if let Some((v, k)) = keyed(x, src)
                && !presence_only(None, x, c, src)
            {
                out.push(format!("{v}\0{k}"));
            }
            if validates(x, src) {
                let mut vs = Vec::new();
                vars_in(x, src, &mut vs);
                out.extend(vs.into_iter().filter(|v| !self.params.iter().any(|p| p == v) && !SOURCES.contains(v)).map(String::from));
            }
            let mut cc = x.walk();
            stack.extend(x.named_children(&mut cc));
        }
        out
    }
}

/// Fonctions qui vérifient une donnée : passée par l'une d'elles, elle est considérée sûre.
fn validates(n: Node, src: &[u8]) -> bool {
    match kind(n) {
        "function_call_expression" => field(n, "function").is_some_and(|f| {
            let f = text(f, src).to_ascii_lowercase();
            f.starts_with("is_") || f.starts_with("ctype_") || matches!(f.as_str(), "preg_match" | "in_array" | "array_key_exists" | "filter_var" | "checkdate" | "strlen" | "mb_strlen" | "settype" | "hash_equals")
        }),
        // `csrf::check($args, "rename|$field")` : le jeton signé par le serveur lie ces valeurs,
        // qui ne peuvent plus être changées par la requête.
        "scoped_call_expression" => {
            let m = field(n, "name").map(|m| text(m, src).to_ascii_lowercase()).unwrap_or_default();
            let scope = field(n, "scope").map(|x| text(x, src).to_ascii_lowercase()).unwrap_or_default();
            m.starts_with("is_") || scope.contains("csrf") || m.contains("csrf") || m.contains("hmac") || m.contains("signature")
        }
        _ => false,
    }
}

fn condition_of(n: Node) -> Option<Node> {
    match kind(n) {
        "if_statement" | "while_statement" | "else_if_clause" | "do_statement" | "switch_statement" | "match_expression" | "conditional_expression" => field(n, "condition"),
        _ => None,
    }
}

/// Les variables sous `n`, dans l'ordre du texte. Sans récursion (une condition peut être
/// imbriquée sur des milliers de niveaux).
fn vars_in<'s>(n: Node, src: &'s [u8], out: &mut Vec<&'s str>) {
    vars_in_flat(None, n, src, out)
}

/// [`vars_in`], dans le relevé des nœuds s'il y en a un et que `n` y est (ses descendants y
/// sont à la suite, dans l'ordre du texte).
fn vars_in_flat<'s>(flat: Option<&Flat>, n: Node, src: &'s [u8], out: &mut Vec<&'s str>) {
    if let Some(f) = flat
        && let Some(i) = f.index(n)
    {
        out.extend((i..f.end(i)).filter(|&j| f.kind_at(j) == "variable_name").map(|j| text(f.node(j), src)));
        return;
    }
    let mut stack = vec![n];
    while let Some(n) = stack.pop() {
        if kind(n) == "variable_name" {
            out.push(text(n, src));
        }
        let mut c = n.walk();
        let kids: Vec<Node> = n.named_children(&mut c).collect();
        stack.extend(kids.into_iter().rev());
    }
}

fn taint(flat: &Flat, scope: Node, nodes: &[Node], kinds: &[&str], src: &[u8], out: &mut Vec<Finding>) {
    let mut t = Taint { src, vars: HashMap::new(), params: entry_params(scope, src), clean: HashSet::new(), alias: HashMap::new(), pinned: HashSet::new() };
    // Rien à suivre dans une portée qui ne lit pas la requête.
    if t.params.is_empty() && !nodes.iter().zip(kinds).any(|(n, k)| *k == "variable_name" && (SOURCES.contains(&text(*n, src)) || text(*n, src) == "$_SERVER")) {
        return;
    }
    let entry = |v: &str, t: &Taint| SOURCES.contains(&v) || t.params.iter().any(|p| p == v);
    let mut reported: HashSet<usize> = HashSet::new();
    let mut report = |out: &mut Vec<Finding>, node: Node, code: &'static str, (what, steps): Flow| {
        if reported.insert(node.start_byte()) {
            // Les étapes dans l'expression signalée elle-même n'apprennent rien.
            let r = node.byte_range();
            // Le message nomme l'entrée elle-même (`$args['status']`), pas la dernière copie.
            let what = steps.first().filter(|n| n.what == "source").map_or(what, |n| n.arg.clone());
            let notes = steps.into_iter().filter(|n| !matches!(&n.at, crate::phpcheck::Place::Here(x) if x.start >= r.start && x.end <= r.end)).collect();
            out.push(Finding { range: r, level: Level::Warning, code, args: vec![what], notes });
        }
    };
    for &n in nodes {
        // Une variable testée (if, preg_match, in_array, is_numeric…) est considérée vérifiée.
        if let Some(c) = condition_of(n).or_else(|| validates(n, src).then_some(n)) {
            let mut vs = Vec::new();
            vars_in_flat(Some(flat), c, src, &mut vs);
            for v in vs {
                t.vars.remove(v);
                // Une copie d'une clé d'entrée (`$t = $args['t']`) vérifiée : la clé l'est aussi.
                if let Some(key) = t.alias.get(v) {
                    t.clean.insert(key.clone());
                }
            }
            // Une clé d'une entrée testée (`is_numeric($args['id'])`, `in_array($_GET['t'], …)`) :
            // cette clé seule ; `isset` et `empty` ne disent que sa présence. Les nœuds de la
            // condition dans le relevé (l'ordre n'importe pas : un ensemble).
            let mut clean = |x: Node| {
                if let Some((v, k)) = keyed(x, src).filter(|(v, _)| entry(v, &t))
                    && !presence_only(Some(flat), x, c, src)
                {
                    t.clean.insert((v.to_string(), k.to_string()));
                }
            };
            match flat.index(c) {
                Some(i) => flat.subtree(i).iter().for_each(|x| clean(*x)),
                None => {
                    let mut stack = vec![c];
                    while let Some(x) = stack.pop() {
                        clean(x);
                        let mut cc = x.walk();
                        stack.extend(x.named_children(&mut cc));
                    }
                }
            }
            continue;
        }
        match kind(n) {
            "assignment_expression" | "augmented_assignment_expression" => {
                let (Some(l), Some(r)) = (field(n, "left"), field(n, "right")) else { continue };
                // `$args['id'] = (int)$args['id']` : la clé devient sûre (ou ne l'est plus).
                if let Some((v, k)) = keyed(l, src).filter(|(v, _)| entry(v, &t)) {
                    let key = (v.to_string(), k.to_string());
                    if t.of(r).is_some() {
                        t.clean.remove(&key);
                    } else if kind(n) == "assignment_expression" {
                        t.clean.insert(key);
                    }
                    continue;
                }
                if kind(l) != "variable_name" {
                    continue;
                }
                let name = text(l, src).to_string();
                t.alias.remove(&name);
                if kind(n) == "assignment_expression" {
                    if pins_site(r, src) {
                        t.pinned.insert(name.clone());
                    } else {
                        t.pinned.remove(&name);
                    }
                }
                if let Some((_, steps)) = t.of(r) {
                    if let Some((v, k)) = keyed(r, src).filter(|(v, _)| entry(v, &t)) {
                        t.alias.insert(name.clone(), (v.to_string(), k.to_string()));
                    }
                    let steps = through(steps, l, src);
                    t.vars.insert(name, steps);
                } else if kind(n) == "assignment_expression" {
                    t.vars.remove(&name);
                    // `$app = db::esc($app)` : le paramètre réaffecté propre n'est plus une entrée.
                    t.params.retain(|p| *p != name);
                }
            }
            "foreach_statement" => {
                // foreach ($_POST as $k => $v)
                let mut c = n.walk();
                let kids: Vec<Node> = n.named_children(&mut c).collect();
                if let Some(first) = kids.first()
                    && let Some((_, steps)) = t.of(*first)
                {
                    for k in kids.iter().skip(1).take(2) {
                        if kind(k) == "compound_statement" {
                            continue;
                        }
                        let mut stack = vec![*k];
                        while let Some(x) = stack.pop() {
                            if kind(x) == "variable_name" {
                                t.vars.insert(text(x, src).to_string(), through(steps.clone(), x, src));
                            }
                            let mut c = x.walk();
                            stack.extend(x.named_children(&mut c));
                        }
                    }
                }
            }
            "scoped_call_expression" if is_db_call(n, src, &["query", "row", "rows", "val", "vals", "ival", "ivals", "dict", "real_query", "query_in"]) => {
                if let Some(a) = first_arg(n)
                    && let Some(s) = t.of(a)
                {
                    report(out, a, "sql-injection", s);
                }
            }
            "member_call_expression" if field(n, "name").is_some_and(|m| matches!(text(m, src).to_ascii_lowercase().as_str(), "query" | "real_query" | "multi_query" | "exec")) => {
                if let Some(a) = first_arg(n)
                    && let Some(s) = t.of(a)
                {
                    report(out, a, "sql-injection", s);
                }
            }
            "echo_statement" | "print_intrinsic" => {
                let mut c = n.walk();
                let kids: Vec<Node> = n.named_children(&mut c).collect();
                for k in kids {
                    if let Some(s) = t.of(k) {
                        report(out, k, "xss", s);
                    }
                }
            }
            "shell_command_expression" => {
                if let Some(s) = t.of_shell(n) {
                    report(out, n, "command-injection", s);
                }
            }
            "include_expression" | "include_once_expression" | "require_expression" | "require_once_expression" => {
                if let Some(a) = n.named_child(0)
                    && let Some(s) = t.of(a)
                {
                    report(out, a, "file-inclusion", s);
                }
            }
            // Un client HTTP (Guzzle…) : `$client->get($url)`, `$http->request('GET', $url)`.
            "member_call_expression" if http_client_call(n, src).is_some() => {
                let i = http_client_call(n, src).unwrap_or(0);
                if let Some(args) = field(n, "arguments") {
                    let mut c = args.walk();
                    let list: Vec<Node> = args.named_children(&mut c).filter(|a| kind(a) == "argument").collect();
                    if let Some(a) = list.get(i)
                        && let Some(s) = t.of(*a)
                    {
                        report(out, *a, "ssrf", s);
                    }
                }
            }
            "function_call_expression" => {
                let Some(f) = field(n, "function") else { continue };
                let f = text(f, src).to_ascii_lowercase();
                let Some(args) = field(n, "arguments") else { continue };
                let mut c = args.walk();
                let list: Vec<Node> = args.named_children(&mut c).filter(|a| kind(a) == "argument").collect();
                let arg_text = |i: usize| list.get(i).map_or("", |a| text(*a, src));
                let (code, target) = match f.as_str() {
                    "exec" | "system" | "passthru" | "shell_exec" | "popen" | "proc_open" | "pcntl_exec" => ("command-injection", 0),
                    // Une adresse web écrite en tête : c'est une requête vers un serveur (SSRF).
                    "file_get_contents" | "fopen" | "file" | "readfile" if url_prefix(arg_text(0)) => ("ssrf", 0),
                    "file_get_contents" | "readfile" | "fopen" | "unlink" | "file" | "file_put_contents" | "copy" | "rename" | "mkdir" | "rmdir" | "opendir" | "scandir" => ("path-injection", 0),
                    "mysqli_query" => ("sql-injection", 1),
                    "eval" | "assert" => ("code-injection", 0),
                    "create_function" => ("code-injection", 1),
                    // `['allowed_classes' => false]` : aucun objet ne peut en sortir.
                    "unserialize" if !arg_text(1).to_ascii_lowercase().contains("allowed_classes") => ("object-injection", 0),
                    "extract" => ("mass-assignment", 0),
                    "curl_init" => ("ssrf", 0),
                    "curl_setopt" if arg_text(1).eq_ignore_ascii_case("CURLOPT_URL") => ("ssrf", 2),
                    // Redirection vers une adresse venue de la requête : seulement si elle suit
                    // directement « Location: » (`/page?id=…` reste sur le site).
                    "header" if redirect_target(arg_text(0)) && !redirect_var(arg_text(0)).is_some_and(|v| t.pinned.contains(v)) => ("open-redirect", 0),
                    "mail" => ("header-injection", 3),
                    _ => continue,
                };
                if let Some(a) = list.get(target)
                    && let Some(s) = t.of(*a)
                {
                    report(out, *a, code, s);
                }
            }
            _ => {}
        }
    }
}

/// Le texte d'un argument commence par une adresse web écrite en clair (`'https://…' . $x`).
fn url_prefix(arg: &str) -> bool {
    let a = arg.trim_start_matches(['\'', '"']).to_ascii_lowercase();
    a.starts_with("http://") || a.starts_with("https://") || a.starts_with("ftp://")
}

/// `header('Location: ' . $x)`, `header("Location: $x")` : la cible vient juste après.
fn redirect_target(arg: &str) -> bool {
    let a = arg.trim_start_matches(['\'', '"']).to_ascii_lowercase();
    let Some(rest) = a.strip_prefix("location:").or_else(|| a.strip_prefix("refresh:")) else { return false };
    let rest = rest.trim_start_matches(' ');
    // Refresh : `0; url=…`.
    let rest = rest.split_once("url=").map_or(rest, |(_, r)| r);
    rest.starts_with(['\'', '"', '$', '{'])
}

/// La variable qui forme toute la cible de `header("Location: $url")` ou
/// `header('Location: ' . $url)`.
fn redirect_var(arg: &str) -> Option<&str> {
    let i = arg.to_ascii_lowercase().find("location:")?;
    let rest = arg[i + "location:".len()..].trim_start_matches(' ');
    let rest = rest.strip_prefix(['\'', '"']).map_or(rest, |r| r.trim_start().trim_start_matches('.').trim_start());
    let rest = rest.strip_prefix('{').unwrap_or(rest);
    let end = rest.char_indices().skip(1).find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '_')).map_or(rest.len(), |(i, _)| i);
    let (v, after) = rest.split_at(end);
    let after = after.trim_start_matches('}').trim();
    (v.starts_with('$') && v.len() > 1 && (after.is_empty() || after == "\"")).then_some(v)
}

/// L'expression commence par un texte qui fixe le site : un chemin du site (`/page`, pas
/// `//autre`), ou une adresse complète dont l'hôte est suivi d'un `/`.
fn pins_site(n: Node, src: &[u8]) -> bool {
    let mut n = n;
    while kind(n) == "binary_expression" && field(n, "operator").is_some_and(|o| text(o, src) == ".") {
        let Some(l) = field(n, "left") else { return false };
        n = l;
    }
    if !matches!(kind(n), "string" | "encapsed_string") {
        return false;
    }
    let t = text(n, src);
    let t = t.get(1..).unwrap_or("");
    let lit = &t[..t.find(['$', '{', '\'', '"']).unwrap_or(t.len())];
    if let Some(p) = lit.strip_prefix('/') {
        return !p.is_empty() && !p.starts_with(['/', '\\']);
    }
    let Some((scheme, rest)) = lit.split_once("://") else { return false };
    !scheme.is_empty() && scheme.chars().all(|c| c.is_ascii_alphabetic()) && rest.find('/').is_some_and(|i| i > 0 && !rest[..i].contains(['@', '\\']))
}

/// Un appel de client HTTP sur un objet nommé comme tel (`$client`, `$http`, `$guzzle`) :
/// l'indice de l'argument qui porte l'adresse.
fn http_client_call(n: Node, src: &[u8]) -> Option<usize> {
    let obj = field(n, "object").map(|o| text(o, src))?;
    // Le dernier mot du nom (`$httpClient`, `$this->client`, `new Client()`) : un client ;
    // `http`, `guzzle`, `curl` n'importe où. Pas `new ClientDelete()`, `$clientRepo`, `$clients`.
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in obj.chars() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && prev_lower && !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
            cur.push(c.to_ascii_lowercase());
        } else {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let named = words.last().is_some_and(|w| matches!(w.as_str(), "client" | "http" | "guzzle" | "curl" | "httpclient")) || words.iter().any(|w| matches!(w.as_str(), "http" | "guzzle" | "curl"));
    if !named {
        return None;
    }
    match field(n, "name").map(|m| text(m, src).to_ascii_lowercase())?.as_str() {
        "get" | "post" | "put" | "patch" | "delete" | "head" | "getasync" | "postasync" => Some(0),
        "request" | "requestasync" => Some(1),
        _ => None,
    }
}

impl Taint<'_> {
    fn of_shell(&self, n: Node) -> Option<Flow> {
        let mut c = n.walk();
        let kids: Vec<Node> = n.named_children(&mut c).collect();
        kids.into_iter().find_map(|k| self.of(k))
    }
}

#[cfg(test)]
mod tests {
    use crate::phpcheck::tests::run;

    fn hits(code: &str, which: &str) -> Vec<String> {
        run(code).into_iter().filter(|(c, _)| *c == which).map(|(_, t)| t).collect()
    }

    #[test]
    fn db_row_used_without_check() {
        let src = "<?php
function a($id) { $r = db::row(\"SELECT * FROM t WHERE id=$id\"); return $r['name']; }
function b($id) { $r = db::row('x'); if (!$r) return ''; return $r['name']; }
function c() { $r = db::row('SELECT COUNT(*) n FROM t'); return $r['n']; }
function d() { $r = db::row('x'); return $r['n'] ?? 0; }
function e() { $r = db::row('x'); $r['y'] = 1; return isset($r['n']); }
function f() { if ($r = db::row('x')) { echo $r['a']; } }
function g() { $sql = 'SELECT MAX(id) m FROM t'; $r = db::row($sql); return $r['m']; }
function h() { $r = db::row('x'); $f = function () use ($r) { return $r['a']; }; echo $r['b']; }
function i() { $r = db::row(\"SELECT * FROM vc_users WHERE role=1 ORDER BY id LIMIT 1\"); return $r['login']; }
function j() { $r = db::row('SELECT * FROM vc_users ORDER BY id LIMIT 1'); return $r['login']; }
function k() { $r = db::row(\"SELECT mobile FROM vc_users WHERE id=$_SESSION[user_id]\"); return $r['mobile']; }
function l() { $r = db::row(\"SELECT mobile FROM vc_users WHERE id=$_SESSION[user_id] AND active=1\"); return $r['mobile']; }
function m() { $r = db::row('SELECT NOW() AS n'); return $r['n']; }
";
        assert_eq!(hits(src, "unchecked-db-row"), vec!["$r['name']", "$r['login']", "$r['mobile']"]);
    }

    #[test]
    fn unreachable_statements() {
        let src = "<?php
function a() { return 1; echo 'x'; }
function b($v) { switch ($v) { case 1: return 'a'; break; case 2: throw new E(); } }
function c() { if (1) { exit; } foo(); return 2; function inner() {} }
function d() { die('x'); $y = 1; $z = 2; }
function e() { foreach ([] as $x) { continue; break; } }
";
        assert_eq!(hits(src, "unreachable"), vec!["echo 'x';", "$y = 1;", "break;"]);
    }

    #[test]
    fn unused_private_members() {
        let src = "<?php
class A {
    private $used = 1; private $unused = 2; private static $st = 0;
    private function helper() { return $this->used + self::$st; }
    private function dead() {}
    private function cb() {}
    private function __construct() {}
    public function run() { return array_map([$this, 'cb'], [$this->helper()]); }
}
class B { private function x() {} public function y() { $m = 'x'; return $this->$m(); } }
";
        assert_eq!(hits(src, "unused-private"), vec!["$unused", "dead"]);
    }

    #[test]
    fn loose_comparison_with_numeric_strings() {
        let src = "<?php
if ($code == '0123') {} if ($a != \"1e3\") {} if ($a === '0123') {} if ($a == '123') {} if ('01' == '1') {} if ($a == '0') {}
";
        assert_eq!(hits(src, "loose-numeric-string").len(), 2);
    }

    #[test]
    fn request_data_reaching_sinks() {
        let src = "<?php
$id = $_GET['id'] ?? '';
db::query(\"DELETE FROM t WHERE id=$id\");
$n = (int)$_GET['n'];
db::query(\"DELETE FROM t WHERE id=$n\");
$name = $_POST['name'];
echo 'Bonjour ' . $name;
echo htmlspecialchars($_POST['x']);
$ok = $_GET['k'];
if (!preg_match('/^\\w+$/', $ok)) die();
include \"pages/$ok.php\";
$f = $_GET['f'];
readfile('/data/' . $f);
system('ls ' . escapeshellarg($_GET['d']));
shell_exec('ls ' . $_GET['d']);
$e = db::esc($_GET['e']);
db::row(\"SELECT * FROM t WHERE e='$e'\");
function inner() { echo $_GET['q']; }
";
        let r: Vec<String> = crate::phpcheck::tests::run(src).into_iter().filter(|(c, _)| c.contains("injection") || *c == "xss").map(|(c, t)| format!("{c}:{t}")).collect();
        assert_eq!(r, vec![
            "sql-injection:\"DELETE FROM t WHERE id=$id\"",
            "xss:'Bonjour ' . $name",
            "path-injection:'/data/' . $f",
            "command-injection:'ls ' . $_GET['d']",
            "xss:$_GET['q']",
        ]);
    }

    #[test]
    fn request_data_reaching_other_sinks() {
        let src = "<?php
$o = unserialize($_COOKIE['cart']);
$ok = unserialize(base64_decode($_POST['d']));
$safe = json_decode($_POST['j'], true);
$plain = unserialize($_POST['s'], ['allowed_classes' => false]);
include $_GET['page'] . '.php';
$p = $_GET['p'];
if (in_array($p, ['a', 'b'], true)) { include \"pages/$p.php\"; }
header('Location: ' . $_GET['next']);
header('Location: /fiche.php?id=' . $_GET['id']);
header(\"Location: {$_POST['url']}\");
$back = 'https://site.example/api' . $_SERVER['REQUEST_URI'] . $_GET['q'];
header(\"Location: $back\");
$there = 'https://' . $_GET['host'] . '/x';
header('Location: ' . $there);
$u = $_GET['url'];
$ch = curl_init($u);
curl_setopt($ch, CURLOPT_URL, $_POST['target']);
curl_setopt($ch, CURLOPT_POSTFIELDS, $_POST['body']);
$html = file_get_contents('https://api.example.com/?q=' . $_GET['q']);
$r = $client->get($_GET['feed']);
$r = $http->request('GET', $_POST['endpoint']);
$r = $repo->get($_GET['id']);
$r = (new ClientDelete())->delete($_GET['id']);
$r = $clientRepo->get($_GET['id']);
$r = $this->httpClient->post($_POST['hook']);
mail('a@b.c', 'Sujet', 'Corps', 'From: ' . $_POST['email']);
eval('return ' . $_GET['expr'] . ';');
extract($_POST);
extract($row);
";
        let r: Vec<String> = crate::phpcheck::tests::run(src).into_iter().filter(|(c, _)| ["object-injection", "file-inclusion", "open-redirect", "ssrf", "header-injection", "code-injection", "mass-assignment", "path-injection"].contains(c)).map(|(c, t)| format!("{c}:{t}")).collect();
        assert_eq!(r, vec![
            "object-injection:$_COOKIE['cart']",
            "object-injection:base64_decode($_POST['d'])",
            "file-inclusion:$_GET['page'] . '.php'",
            "open-redirect:'Location: ' . $_GET['next']",
            "open-redirect:\"Location: {$_POST['url']}\"",
            "open-redirect:'Location: ' . $there",
            "ssrf:$u",
            "ssrf:$_POST['target']",
            "ssrf:'https://api.example.com/?q=' . $_GET['q']",
            "ssrf:$_GET['feed']",
            "ssrf:$_POST['endpoint']",
            "ssrf:$_POST['hook']",
            "header-injection:'From: ' . $_POST['email']",
            "code-injection:'return ' . $_GET['expr'] . ';'",
            "mass-assignment:$_POST",
        ]);
    }

    #[test]
    fn entry_point_parameters_are_request_data() {
        let class = |body: &str| format!("<?php\nclass C {{\n  #[ajax]\n  public function a(array $args): array {{\n{body}\n  }}\n}}\n");
        // Une clé brute dans le SQL ; une clé castée ou testée ne l'est pas.
        let src = class("    $id = (int)$args['id'];\n    $name = $args['name'];\n    db::query(\"UPDATE t SET n='$name' WHERE id=$id\");");
        assert_eq!(hits(&src, "sql-injection"), vec!["\"UPDATE t SET n='$name' WHERE id=$id\""]);
        let src = class("    if (!is_numeric($args['id'])) die();\n    db::query(\"DELETE FROM t WHERE id=\" . $args['id']);");
        assert!(hits(&src, "sql-injection").is_empty());
        // La vérification d'une clé ne vaut pas pour une autre.
        let src = class("    if (!is_numeric($args['id'])) die();\n    db::query(\"DELETE FROM t WHERE n=\" . $args['name']);");
        assert_eq!(hits(&src, "sql-injection").len(), 1);
        // isset ne dit que la présence.
        let src = class("    if (!isset($args['id'])) die();\n    db::query(\"DELETE FROM t WHERE id=\" . $args['id']);");
        assert_eq!(hits(&src, "sql-injection").len(), 1);
        // Réaffectée propre.
        let src = class("    $args['id'] = (int)$args['id'];\n    db::query(\"DELETE FROM t WHERE id=\" . $args['id']);");
        assert!(hits(&src, "sql-injection").is_empty());
        // Paramètre typé nombre, méthode sans attribut ou privée : rien.
        let src = "<?php\nclass C {\n  #[ajax]\n  public function a(int $id): array {\n    db::query(\"DELETE FROM t WHERE id=$id\");\n  }\n  public function b(array $args) {\n    db::query(\"DELETE FROM t WHERE id=\" . $args['id']);\n  }\n}\n";
        assert!(hits(src, "sql-injection").is_empty());
        // Vérifiée par sa copie.
        let src = class("    $t = $args['t'];\n    if (!preg_match('/^\\d+$/', $t)) die();\n    db::query(\"DELETE FROM t WHERE id IN ($args[t])\");");
        assert!(hits(&src, "sql-injection").is_empty());
        // Vérifiée dans la condition du ternaire : seulement dans sa branche « vrai ».
        let src = class("    $w = preg_match('/^\\d+$/', $args['ids']) ? \"WHERE id IN ($args[ids])\" : '';\n    db::rows(\"SELECT * FROM t $w\");");
        assert!(hits(&src, "sql-injection").is_empty());
        let src = class("    $w = preg_match('/^\\d+$/', $args['ids']) ? '' : \"WHERE id IN ($args[ids])\";\n    db::rows(\"SELECT * FROM t $w\");");
        assert_eq!(hits(&src, "sql-injection").len(), 1);
        // Liée au jeton CSRF signé par le serveur.
        let src = class("    $f = $args['field'];\n    csrf::check($args, \"rename|$f\");\n    db::query(\"UPDATE t SET $f=1\");");
        assert!(hits(&src, "sql-injection").is_empty());
        // Paramètre réaffecté propre.
        let src = "<?php\nclass C {\n  #[ajax]\n  public function r(string $app): array {\n    $app = db::esc($app);\n    return db::rows(\"SELECT * FROM t WHERE a='$app'\");\n  }\n}\n";
        assert!(hits(src, "sql-injection").is_empty());
        // Les superglobales aussi, clé par clé.
        let src = "<?php\nfunction f() {\n  if (!ctype_digit($_GET['id'])) die();\n  db::query(\"DELETE FROM t WHERE id=\" . $_GET['id']);\n  db::query(\"DELETE FROM t WHERE n=\" . $_GET['n']);\n}\n";
        assert_eq!(hits(src, "sql-injection"), vec!["\"DELETE FROM t WHERE n=\" . $_GET['n']"]);
    }

    #[test]
    fn deep_expressions_do_not_overflow_the_stack() {
        const N: usize = 20_000;
        // Une donnée de la requête au fond d'une longue concaténation, puis vérifiée par une
        // condition entre des milliers de parenthèses.
        let src = format!("<?php\n$x = $_GET['a']{};\necho $x;\n$y = $_GET['b'];\nif ({}is_numeric($y){}) {{ echo $y; }}\n", " . 'b'".repeat(N), "(".repeat(N), ")".repeat(N));
        let xss = std::thread::Builder::new().stack_size(256 << 10).spawn(move || hits(&src, "xss")).unwrap().join().unwrap();
        assert_eq!(xss, vec!["$x"]);
    }

    #[test]
    fn unused_local_variables() {
        let src = "<?php\nfunction f($p) {\n    $go = function () { $inner = 1; };\n    $go();\n    $dead = compute();\n    $used = 1;\n    $list = [];\n    $list[] = 2;\n    $cb = function () use ($captured) { return 1; };\n    $captured = 3;\n    $arrow = fn() => $used;\n    return $arrow;\n}\nfunction g() {\n    $x = 1;\n    return compact('x');\n}\nfunction h() {\n    static $count = 0;\n    global $cfg;\n    $cfg = 2;\n    $count = 1;\n}\n$top = 1;\nfunction s() {\n    $_SESSION = [];\n}\nfunction r(int &$cnt, array &...$more) {\n    $cnt = 3;\n    $more = [];\n}\n";
        let mut found = hits(src, "unused-variable");
        found.sort();
        // `$inner` : signalé une fois, par le passage de sa closure.
        assert_eq!(found, vec!["$cb", "$dead", "$inner"]);
    }
}
