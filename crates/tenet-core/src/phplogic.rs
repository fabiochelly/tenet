//! Inspections PHP de logique : du code valide, que PHP exécute sans rien dire, mais qui ne fait
//! pas ce qu'il semble faire.
//!
//! - `position-as-bool` : `strpos()`, `array_search()`… lus comme un booléen ; la position ou
//!   la clé 0 passe pour « pas trouvé » ;
//! - `loop-off-by-one` : `for ($i = 0; $i <= count($a); $i++)` qui lit `$a[$i]` : une case de
//!   trop au dernier tour ;
//! - `switch-fallthrough` : un `case` qui continue dans le suivant, sans `break` ni commentaire
//!   qui le dise voulu ;
//! - `sprintf-args` : `sprintf()` / `printf()` avec plus ou moins d'arguments que de marqueurs
//!   dans le format (moins : ArgumentCountError en PHP 8) ;
//! - `bool-strict-compare` : une fonction qui renvoie un booléen comparée par `===` à un nombre
//!   ou une chaîne : toujours faux (`!==` : toujours vrai) ;
//! - `division-by-zero` : `/` ou `%` par le littéral 0.
//!
//! Même principe que le reste des inspections : dans le doute, ne rien dire. Seuls des motifs
//! reconnus à coup sûr dans le texte sont signalés (format littéral, littéral 0, fonctions de
//! PHP connues par leur nom).

use tree_sitter::Node;

use crate::flat::{field, kind};

use crate::phpcheck::{Finding, Level};

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

/// Le nom d'une fonction appelée, en minuscules, s'il est simple (sans espace de noms autre
/// que la racine) ; `None` pour une méthode, une variable ou une closure.
fn called(call: Node, src: &[u8]) -> Option<String> {
    if kind(call) != "function_call_expression" {
        return None;
    }
    let f = field(call, "function")?;
    if !matches!(kind(f), "name" | "qualified_name") {
        return None;
    }
    let name = text(f, src).trim_start_matches('\\');
    (!name.contains('\\')).then(|| name.to_ascii_lowercase())
}

fn args<'t>(call: Node<'t>) -> Vec<Node<'t>> {
    let Some(a) = field(call, "arguments") else { return Vec::new() };
    let mut c = a.walk();
    a.named_children(&mut c).filter(|n| kind(n) != "comment").collect()
}

/// L'opérateur d'une expression binaire.
fn op<'a>(n: Node, src: &'a [u8]) -> &'a str {
    field(n, "operator").map(|o| text(o, src)).unwrap_or("")
}

/// La première ligne d'un nœud (pour souligner une instruction sur plusieurs lignes).
fn first_line(n: Node, src: &[u8]) -> std::ops::Range<usize> {
    let t = text(n, src);
    n.start_byte()..n.start_byte() + t.find('\n').unwrap_or(t.len()).max(1)
}

pub fn check(root: Node, src: &[u8], out: &mut Vec<Finding>) {
    check_flat(&crate::flat::Flat::new(root), src, out);
}

/// [`check`] sur les nœuds déjà relevés du fichier.
pub fn check_flat(flat: &crate::flat::Flat, src: &[u8], out: &mut Vec<Finding>) {
    check_flat_with(flat, src, &|_| false, out);
}

/// [`check_flat`], qui sait en plus quels appels ne rendent jamais la main (`never` : fonction
/// ou méthode du projet déclarée `: never`), d'après l'index du projet.
pub fn check_flat_with<'t>(flat: &crate::flat::Flat<'t>, src: &[u8], never: &dyn Fn(Node<'t>) -> bool, out: &mut Vec<Finding>) {
    flat.walk(0, |i, n, k| {
        if flat.broken(i) {
            return false;
        }
        match k {
            "function_call_expression" => {
                position_as_bool(n, src, out);
                sprintf_args(n, src, out);
            }
            "binary_expression" => {
                bool_strict_compare(n, src, out);
                division_by_zero(n, field(n, "right"), op(n, src), src, out);
            }
            "augmented_assignment_expression" => {
                let o = field(n, "operator").map(|o| text(o, src)).unwrap_or("");
                division_by_zero(n, field(n, "right"), o.trim_end_matches('='), src, out);
            }
            "for_statement" => loop_off_by_one(n, src, out),
            "switch_block" => fallthrough(n, src, never, out),
            _ => {}
        }
        true
    });
}

// ---------------------------------------------------------------- position lue comme un booléen

/// Fonctions qui renvoient une position ou une clé (0 possible), ou false. Pas `strrpos` :
/// sa position 0 (la seule occurrence en tête) est presque toujours traitée exprès comme
/// « rien d'utile » (`if (!$p = strrpos($url, '/'))`), mesuré sur un vrai projet.
const POSITION: &[&str] = &["strpos", "stripos", "mb_strpos", "mb_stripos", "array_search"];

fn position_as_bool(call: Node, src: &[u8], out: &mut Vec<Finding>) {
    let Some(name) = called(call, src) else { return };
    if !POSITION.contains(&name.as_str()) {
        return;
    }
    // Ce qui reçoit la valeur, parenthèses sautées.
    let mut child = call;
    let mut up = call.parent();
    while let Some(p) = up.filter(|p| kind(p) == "parenthesized_expression") {
        child = p;
        up = p.parent();
    }
    let Some(p) = up else { return };
    // `$k = array_search(…);` puis `if (!$k)` ou `if ($k)` juste après.
    if kind(p) == "assignment_expression" && field(p, "right").is_some_and(|r| r.id() == child.id()) {
        stored_position(p, &name, src, out);
        return;
    }
    let as_bool = match kind(p) {
        "if_statement" | "while_statement" | "else_if_clause" | "do_statement" => field(p, "condition").is_some_and(|c| c.id() == child.id()),
        "unary_op_expression" => p.child(0).is_some_and(|o| text(o, src) == "!"),
        "binary_expression" => matches!(op(p, src).to_ascii_lowercase().as_str(), "&&" | "||" | "and" | "or" | "xor"),
        // `array_search(…) ?: 0` : la clé 0 et « pas trouvé » donnent 0 tous les deux.
        "conditional_expression" => field(p, "condition").is_some_and(|c| c.id() == child.id()) && !(field(p, "body").is_none() && field(p, "alternative").is_some_and(|a| kind(a) == "integer" && text(a, src).trim() == "0")),
        _ => false,
    };
    if as_bool {
        out.push(Finding { range: call.byte_range(), level: Level::Warning, code: "position-as-bool", args: vec![name], notes: Vec::new() });
    }
}

/// La position rangée dans une variable (`$k = strpos(…);`), testée comme un booléen par l'une
/// des trois instructions suivantes (`if ($k)`, `if (!$k)`, `$k ? … : …`), sans être réaffectée
/// entre-temps.
fn stored_position(assign: Node, name: &str, src: &[u8], out: &mut Vec<Finding>) {
    let Some(var) = field(assign, "left").filter(|l| kind(l) == "variable_name") else { return };
    let var = text(var, src);
    let Some(stmt) = assign.parent().filter(|s| kind(s) == "expression_statement") else { return };
    let strip = |n: Node| -> String { text(n, src).split_whitespace().collect::<String>().trim_start_matches('(').trim_end_matches(')').to_string() };
    let mut next = stmt.next_named_sibling();
    for _ in 0..3 {
        let Some(s) = next else { return };
        if kind(s) == "comment" {
            next = s.next_named_sibling();
            continue;
        }
        let cond = match kind(s) {
            "if_statement" | "while_statement" => field(s, "condition"),
            "expression_statement" => s.named_child(0).filter(|e| kind(e) == "conditional_expression").and_then(|e| field(e, "condition")),
            "return_statement" => s.named_child(0).filter(|e| kind(e) == "conditional_expression").and_then(|e| field(e, "condition")),
            _ => None,
        };
        if let Some(c) = cond {
            let t = strip(c);
            if t == var || t == format!("!{var}") {
                out.push(Finding { range: c.byte_range(), level: Level::Warning, code: "position-as-bool", args: vec![name.to_string()], notes: Vec::new() });
            }
            return;
        }
        // Réaffectée, ou lue autrement : on ne suit pas plus loin.
        if text(s, src).contains(var) {
            return;
        }
        next = s.next_named_sibling();
    }
}

// ---------------------------------------------------------------- boucle d'une case de trop

/// `for ($i = 0; $i <= count($a); …)` (ou `sizeof`, ou `$n` égal à `count($a)` juste avant)
/// dont le corps lit `$a[$i]`.
fn loop_off_by_one(f: Node, src: &[u8], out: &mut Vec<Finding>) {
    let (Some(init), Some(cond), Some(body)) = (field(f, "initialize"), field(f, "condition"), field(f, "body")) else { return };
    if kind(cond) != "binary_expression" || op(cond, src) != "<=" {
        return;
    }
    let (Some(l), Some(r)) = (field(cond, "left"), field(cond, "right")) else { return };
    if kind(l) != "variable_name" {
        return;
    }
    let i = text(l, src);
    // L'index part de 0.
    let init_text: String = text(init, src).split_whitespace().collect();
    if init_text != format!("{i}=0") {
        return;
    }
    // Le tableau mesuré : `count($a)`, ou `$n` tel que `$n = count($a)` le précède.
    let counted = |call: Node| -> Option<String> {
        let name = called(call, src)?;
        if !matches!(name.as_str(), "count" | "sizeof") {
            return None;
        }
        let a = args(call);
        if a.len() != 1 {
            return None;
        }
        let v = a[0].named_child(0)?;
        matches!(kind(v), "variable_name" | "member_access_expression" | "subscript_expression").then(|| text(v, src).to_string())
    };
    let array = match kind(r) {
        "function_call_expression" => counted(r),
        "variable_name" => {
            let n = text(r, src);
            let mut prev = f.prev_named_sibling();
            let mut found = None;
            // Les quelques instructions d'avant : `$n = count($a);`.
            for _ in 0..3 {
                let Some(s) = prev else { break };
                if let Some(a) = s.named_child(0).filter(|a| kind(s) == "expression_statement" && kind(a) == "assignment_expression")
                    && field(a, "left").is_some_and(|x| text(x, src) == n)
                {
                    found = field(a, "right").and_then(counted);
                    break;
                }
                prev = s.prev_named_sibling();
            }
            found
        }
        _ => None,
    };
    let Some(array) = array else { return };
    // Le corps lit `$a[$i]` (et ne fait pas une écriture en fin de tableau, `$a[$i] = …`).
    let needle = format!("{array}[{i}]");
    let mut reads = false;
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        if kind(n) == "subscript_expression" && text(n, src).split_whitespace().collect::<String>() == needle {
            let written = n.parent().is_some_and(|p| matches!(kind(p), "assignment_expression" | "reference_assignment_expression") && field(p, "left").is_some_and(|x| x.id() == n.id()));
            if written {
                return;
            }
            reads = true;
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c));
    }
    if reads {
        out.push(Finding { range: cond.byte_range(), level: Level::Warning, code: "loop-off-by-one", args: vec![text(cond, src).to_string(), needle], notes: Vec::new() });
    }
}

// ---------------------------------------------------------------- case sans break

fn terminates(n: Node, src: &[u8]) -> bool {
    match kind(n) {
        "return_statement" | "break_statement" | "continue_statement" | "exit_statement" | "goto_statement" => true,
        "expression_statement" => n.named_child(0).is_some_and(|e| {
            matches!(kind(e), "throw_expression" | "exit_statement")
                || (kind(e) == "function_call_expression" && field(e, "function").is_some_and(|f| matches!(text(f, src).to_ascii_lowercase().as_str(), "exit" | "die")))
        }),
        // Un bloc qui se termine lui-même par une sortie.
        "compound_statement" => {
            let mut c = n.walk();
            let last = n.named_children(&mut c).filter(|s| kind(s) != "comment").last();
            last.is_some_and(|s| terminates(s, src))
        }
        _ => false,
    }
}

/// Un commentaire qui dit la suite voulue : « falls through », « fallthrough » (la règle
/// d'ESLint), « no break », « pas de break », « sans break ».
fn says_fallthrough(t: &str) -> bool {
    let t = t.to_lowercase();
    let squeezed: String = t.split_whitespace().collect();
    squeezed.contains("fallthrough") || squeezed.contains("fallsthrough") || ["no break", "pas de break", "sans break"].iter().any(|k| t.contains(k))
}

fn fallthrough<'t>(block: Node<'t>, src: &[u8], never: &dyn Fn(Node<'t>) -> bool, out: &mut Vec<Finding>) {
    let mut c = block.walk();
    let cases: Vec<Node> = block.named_children(&mut c).filter(|n| matches!(kind(n), "case_statement" | "default_statement")).collect();
    for w in cases.windows(2) {
        let (case, next) = (w[0], w[1]);
        let mut cc = case.walk();
        let skip = usize::from(kind(case) == "case_statement"); // la valeur du case
        let stmts: Vec<Node> = case.named_children(&mut cc).skip(skip).filter(|s| !matches!(kind(s), "comment" | "empty_statement")).collect();
        let Some(last) = stmts.last() else { continue }; // case vide : regroupement voulu
        // Seulement des instructions simples : un if, une boucle ou un bloc qui finissent
        // peut-être tous par une sortie, on ne sait pas.
        if terminates(*last, src) || !matches!(kind(last), "expression_statement" | "echo_statement" | "unset_statement" | "global_declaration") {
            continue;
        }
        // Un appel qui ne rend jamais la main (`: never`) termine le case comme un `exit`.
        if kind(last) == "expression_statement" && last.named_child(0).is_some_and(|e| matches!(kind(e), "function_call_expression" | "scoped_call_expression" | "member_call_expression") && never(e)) {
            continue;
        }
        // Un commentaire entre la dernière instruction et le case suivant (ou dans le case).
        let between = std::str::from_utf8(&src[case.start_byte()..next.start_byte()]).unwrap_or("");
        let comments: String = between.lines().filter_map(|l| l.find("//").or_else(|| l.find('#')).or_else(|| l.find("/*")).map(|i| &l[i..])).collect::<Vec<_>>().join(" ");
        if says_fallthrough(&comments) {
            continue;
        }
        out.push(Finding { range: first_line(*last, src), level: Level::Warning, code: "switch-fallthrough", args: vec![text(next, src).lines().next().unwrap_or("").trim().trim_end_matches(':').to_string()], notes: Vec::new() });
    }
}

// ---------------------------------------------------------------- sprintf et ses arguments

/// Le nombre d'arguments que demande un format de `sprintf` ; `None` s'il n'est pas sûr
/// (marqueur inconnu).
fn format_args(fmt: &str) -> Option<usize> {
    let b = fmt.as_bytes();
    let (mut seq, mut max_pos) = (0usize, 0usize);
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            i += 1;
            continue;
        }
        i += 1;
        if i >= b.len() {
            return None;
        }
        if b[i] == b'%' {
            i += 1;
            continue;
        }
        // Position : `1$`.
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let mut pos = None;
        if i < b.len() && b[i] == b'$' && i > start {
            pos = fmt[start..i].parse::<usize>().ok().filter(|&p| p > 0);
            pos?;
            i += 1;
        } else {
            i = start;
        }
        // Drapeaux : - + espace 0 et 'x (caractère de remplissage).
        loop {
            match b.get(i) {
                Some(b'-' | b'+' | b' ' | b'0') => i += 1,
                Some(b'\'') => i += 2,
                _ => break,
            }
        }
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if b.get(i) == Some(&b'.') {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        }
        if !matches!(b.get(i), Some(b'b' | b'c' | b'd' | b'e' | b'E' | b'f' | b'F' | b'g' | b'G' | b'h' | b'H' | b'o' | b's' | b'u' | b'x' | b'X')) {
            return None;
        }
        i += 1;
        match pos {
            Some(p) => max_pos = max_pos.max(p),
            None => seq += 1,
        }
    }
    Some(seq.max(max_pos))
}

/// Le texte d'une chaîne littérale sans variable ; `None` sinon.
fn literal(n: Node, src: &[u8]) -> Option<String> {
    match kind(n) {
        "string" => {
            let t = text(n, src);
            Some(t.get(1..t.len().saturating_sub(1))?.replace("\\'", "'"))
        }
        "encapsed_string" => {
            let mut c = n.walk();
            if n.named_children(&mut c).any(|k| !matches!(kind(k), "string_content" | "escape_sequence")) {
                return None;
            }
            let t = text(n, src);
            Some(t.get(1..t.len().saturating_sub(1))?.to_string())
        }
        _ => None,
    }
}

fn sprintf_args(call: Node, src: &[u8], out: &mut Vec<Finding>) {
    let Some(name) = called(call, src) else { return };
    let at = match name.as_str() {
        "sprintf" | "printf" => 0,
        "fprintf" => 1,
        _ => return,
    };
    let a = args(call);
    // Arguments nommés ou dépliés (`...$x`) : leur nombre n'est pas connu.
    if a.iter().any(|x| kind(x) != "argument" || field(x, "name").is_some() || text(*x, src).starts_with("...")) {
        return;
    }
    let Some(fmt) = a.get(at).and_then(|x| x.named_child(0)).and_then(|x| literal(x, src)) else { return };
    let Some(want) = format_args(&fmt) else { return };
    let given = a.len() - at - 1;
    if given != want {
        out.push(Finding { range: call.byte_range(), level: Level::Warning, code: "sprintf-args", args: vec![name, want.to_string(), given.to_string()], notes: Vec::new() });
    }
}

// ---------------------------------------------------------------- booléen comparé à un nombre

/// Fonctions de PHP qui renvoient toujours un booléen.
const BOOL_FNS: &[&str] = &[
    "in_array", "array_key_exists", "key_exists", "is_array", "is_string", "is_int", "is_integer", "is_long", "is_numeric", "is_null", "is_bool", "is_float", "is_double", "is_object",
    "is_callable", "is_iterable", "is_countable", "is_scalar", "is_resource", "str_contains", "str_starts_with", "str_ends_with", "file_exists", "is_file", "is_dir", "is_readable",
    "is_writable", "is_writeable", "is_link", "ctype_digit", "ctype_alpha", "ctype_alnum", "ctype_upper", "ctype_lower", "ctype_space", "ctype_xdigit", "method_exists",
    "property_exists", "class_exists", "interface_exists", "function_exists", "enum_exists", "trait_exists", "array_is_list", "is_a", "is_subclass_of",
];

fn bool_strict_compare(n: Node, src: &[u8], out: &mut Vec<Finding>) {
    let o = op(n, src);
    if !matches!(o, "===" | "!==") {
        return;
    }
    let (Some(l), Some(r)) = (field(n, "left"), field(n, "right")) else { return };
    for (call, other) in [(l, r), (r, l)] {
        let Some(name) = called(call, src) else { continue };
        if !BOOL_FNS.contains(&name.as_str()) {
            continue;
        }
        let lit = match kind(other) {
            "integer" | "float" => true,
            "string" | "encapsed_string" => literal(other, src).is_some(),
            "unary_op_expression" => other.named_child(0).is_some_and(|x| matches!(kind(x), "integer" | "float")),
            _ => false,
        };
        if lit {
            // Arguments : la fonction, la comparaison (`=== 1`), et « toujours vrai » (`!==`).
            let always_true = if o == "===" { "" } else { "1" };
            out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "bool-strict-compare", args: vec![name, format!("{o} {}", text(other, src)), always_true.to_string()], notes: Vec::new() });
            return;
        }
    }
}

// ---------------------------------------------------------------- division par 0

fn division_by_zero(n: Node, right: Option<Node>, o: &str, src: &[u8], out: &mut Vec<Finding>) {
    if !matches!(o, "/" | "%") {
        return;
    }
    let Some(r) = right else { return };
    let zero = matches!(kind(r), "integer" | "float") && text(r, src).trim_start_matches('0').trim_start_matches('.').trim_start_matches('0').is_empty();
    if zero {
        out.push(Finding { range: n.byte_range(), level: Level::Warning, code: "division-by-zero", args: vec![o.to_string()], notes: Vec::new() });
    }
}

#[cfg(test)]
mod tests {
    use crate::phpcheck::tests::run;

    fn hits(code: &str, which: &str) -> Vec<String> {
        run(code).into_iter().filter(|(c, _)| *c == which).map(|(_, t)| t).collect()
    }

    #[test]
    fn position_read_as_bool() {
        let src = "<?php
if (strpos($a, 'x')) {}
if (!array_search($v, $l)) {}
$y = stripos($a, 'b') ? 1 : 2;
if ($ok && mb_strpos($a, 'c')) {}
while ((strpos($a, '/'))) {}
if (!strrpos($url, '/')) {}
if (strpos($a, 'x') !== false) {}
if (strpos($a, 'x') === 0) {}
$p = strpos($a, 'x');
if (array_search($v, $l) !== false) {}
$y = strpos($a, 'b') > 2 ? 1 : 2;
if ($o->strpos($a)) {}
$k = array_search('x', $items);
if (!$k) { return null; }
$p = strpos($s, ',');
if ($p !== false) {}
$q = strpos($s, ';');
$q = 3;
if (!$q) {}
$t = (int)(array_search($c, $cities, true) ?: 0);
$u = array_search($c, $cities) ?: null;
";
        assert_eq!(hits(src, "position-as-bool"), vec!["strpos($a, 'x')", "array_search($v, $l)", "stripos($a, 'b')", "mb_strpos($a, 'c')", "strpos($a, '/')", "(!$k)", "array_search($c, $cities)"]);
    }

    #[test]
    fn loop_one_too_far() {
        let src = "<?php
for ($i = 0; $i <= count($a); $i++) { $t += $a[$i]; }
$n = count($rows);
for ($i = 0; $i <= $n; $i++) { echo $rows[$i]['id']; }
for ($i = 0; $i < count($a); $i++) { $t += $a[$i]; }
for ($i = 1; $i <= count($a); $i++) { $t += $a[$i]; }
for ($i = 0; $i <= count($a); $i++) { $t += $b[$i]; }
for ($i = 0; $i <= count($a); $i++) { $a[$i] = 0; }
for ($i = 0; $i <= $max; $i++) { echo $a[$i]; }
";
        assert_eq!(hits(src, "loop-off-by-one"), vec!["$i <= count($a)", "$i <= $n"]);
    }

    #[test]
    fn case_falls_into_next() {
        let src = "<?php
switch ($k) {
    case 1:
        $r = 'one';
    case 2:
        $r = 'two';
        break;
    case 3:
    case 4:
        $r = 'x';
        // fall through
    case 5:
        $r = 'y';
        return $r;
    case 6:
        if ($a) { return 1; } else { return 2; }
    case 7:
        foo();
        /* pas de break : on veut aussi la suite */
    case 9:
        bar(); // Falls through
    case 10:
        baz(); // BUG break manquant (fall-through)
    case 8:
        throw new E();
    default:
        $r = 'z';
}
";
        assert_eq!(hits(src, "switch-fallthrough"), vec!["$r = 'one';", "baz();"]);
    }

    /// Un appel à une fonction ou une méthode déclarée `: never` termine le case.
    #[test]
    fn never_returning_call_ends_a_case() {
        let src = "<?php
function stop(): never { exit; }
function go(): void {}
class Out {
    public static function quit(string $m): never { throw new E($m); }
    private function halt(): never { exit(1); }
    function route($k) {
        switch ($k) {
            case 1: stop();
            case 2: Out::quit('x');
            case 3: self::quit('y');
            case 4: $this->halt();
            case 5: go();
            case 6: return 1;
        }
    }
}
";
        assert_eq!(hits(src, "switch-fallthrough"), vec!["go();"]);
    }

    #[test]
    fn sprintf_argument_count() {
        let src = r#"<?php
sprintf('%s %s', 'one');
printf("%d items", 1, 2);
fprintf($f, '%s');
sprintf('%s-%d', 'a', 3);
sprintf('100%% %s', 'a');
sprintf('%1$s %2$s %1$s', 'a', 'b');
sprintf('%05.2f|%-10s|%\'*8d', 1.5, 'x', 3);
sprintf($fmt, 'a');
sprintf("%s $x", 'a');
sprintf('%s %s', ...$parts);
sprintf('%y', 1);
"#;
        assert_eq!(hits(src, "sprintf-args"), vec!["sprintf('%s %s', 'one')", "printf(\"%d items\", 1, 2)", "fprintf($f, '%s')"]);
    }

    #[test]
    fn bool_compared_to_number() {
        let src = "<?php
in_array('0', $roles) === 1;
'yes' !== is_numeric($v);
in_array('0', $roles) === true;
in_array('0', $roles) == 1;
strpos($a, 'b') === 0;
count($a) === 1;
";
        assert_eq!(hits(src, "bool-strict-compare"), vec!["in_array('0', $roles) === 1", "'yes' !== is_numeric($v)"]);
    }

    #[test]
    fn divided_by_zero() {
        let src = "<?php
$a / 0; $b % 0; $c /= 0; $d / 0.0;
$a / 10; $a / $n; $a * 0; $a / 0.5;
";
        assert_eq!(hits(src, "division-by-zero"), vec!["$a / 0", "$b % 0", "$c /= 0", "$d / 0.0"]);
    }
}
