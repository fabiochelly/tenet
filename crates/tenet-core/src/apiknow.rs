//! Ce que tenet sait des fonctions de PHP, sans les deviner : une base livrée avec lui
//! (`data/php-api.json`), écrite d'après la documentation de PHP, et les pièges classiques que
//! le texte suffit à reconnaître.
//!
//! - `unchecked-failure` : une fonction qui renvoie false ou null en cas d'échec
//!   (`DateTime::createFromFormat()`, `getimagesize()`, `mysqli_fetch_assoc()`…), dont le résultat
//!   est lu comme un tableau ou un objet, ou passé à une autre fonction, sans être vérifié ;
//! - `unchecked-match` : `preg_match($re, $s, $m);` dont le résultat est ignoré, puis `$m[1]`
//!   lu : sans correspondance, `$m` est vide ;
//! - `in-place-result` : `$x = sort($a)` (sort, usort, shuffle… trient sur place et renvoient
//!   true), `$a = array_push($a, …)` (renvoie le nombre d'éléments) ;
//! - `date-format` : `date('H:m')` (m : le mois, pas les minutes), `'Y-i-d'`, `'H:i:S'`,
//!   `'Y-m-D'`, `'%Y-%m-%d'` (format de MySQL ou strftime), `'YYYY'` (format de JavaScript) ;
//! - `implode-order` : `implode($liste, ',')`, l'ancien ordre des arguments, retiré de PHP 8
//!   (TypeError) ;
//! - `datetime-alias` : `$fin = $debut->modify('+1 day')` sur un `DateTime` (modifiable) :
//!   `$debut` change aussi, les deux variables sont le même objet ;
//! - `mailer-unchecked` : `$mail->send();` de PHPMailer créé sans exceptions, résultat ignoré :
//!   un courriel non parti passe inaperçu.
//!
//! Même principe que le reste des inspections : dans le doute, ne rien dire. La base ne retient
//! que les fonctions dont l'échec arrive en usage normal ; celles qui échouent en silence
//! (`file_get_contents()` lu comme une chaîne, `strtotime()` dans un calcul) n'y sont pas.
//! Déjà vu ailleurs, pas répété : `strpos()` et `array_search()` lus comme des booléens
//! (`phplogic`), `db::row()` (`phpflow`).

use std::collections::HashMap;
use std::sync::OnceLock;

use tree_sitter::Node;

use crate::flat::{Flat, field, kind};
use crate::phpcheck::{Finding, Level, Note};

// ---------------------------------------------------------------- la base

/// Un texte en trois langues (français, anglais, espagnol).
#[derive(serde::Deserialize, Debug)]
pub struct Tr {
    pub fr: String,
    pub en: String,
    pub es: String,
}

/// Une fonction qui renvoie false ou null en cas d'échec.
#[derive(serde::Deserialize, Debug)]
pub struct Failure {
    /// En minuscules ; méthode statique : `classe::méthode`.
    pub name: String,
    /// « false » ou « null ».
    pub fails: String,
    /// Ce qui casse si le résultat n'est pas vérifié : « array », « object », « resource ».
    pub uses: Vec<String>,
    /// « warning » (l'échec arrive en usage normal) ou « weak ».
    pub level: String,
    pub fix: Tr,
}

#[derive(serde::Deserialize, Debug)]
pub struct Knowledge {
    pub failures: Vec<Failure>,
    /// Fonctions qui trient ou parcourent sur place et renvoient un booléen.
    pub in_place: Vec<String>,
    /// Fonctions qui modifient leur tableau et renvoient le nombre d'éléments.
    pub count_returning: Vec<String>,
    /// Les tests qui, appelés plus haut sur le même argument, rendent l'échec impossible
    /// (`is_dir($d)` avant `scandir($d)`).
    pub checks: HashMap<String, Vec<String>>,
}

/// La base, lue une fois.
pub fn knowledge() -> &'static Knowledge {
    static K: OnceLock<Knowledge> = OnceLock::new();
    K.get_or_init(|| serde_json::from_str(include_str!("../data/php-api.json")).expect("data/php-api.json"))
}

fn failures() -> &'static HashMap<&'static str, &'static Failure> {
    static M: OnceLock<HashMap<&'static str, &'static Failure>> = OnceLock::new();
    M.get_or_init(|| knowledge().failures.iter().map(|f| (f.name.as_str(), f)).collect())
}

/// La fonction de la base de ce nom (en minuscules).
pub fn failure(name: &str) -> Option<&'static Failure> {
    failures().get(name).copied()
}

/// La correction conseillée pour une fonction de la base : `lang` 0 français, 1 anglais,
/// 2 espagnol.
pub fn fix(name: &str, lang: usize) -> &'static str {
    failure(name).map_or("", |f| match lang {
        1 => f.fix.en.as_str(),
        2 => f.fix.es.as_str(),
        _ => f.fix.fr.as_str(),
    })
}

// ---------------------------------------------------------------- arbre

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

fn is_function(n: Node) -> bool {
    is_function_kind(kind(n))
}

fn is_function_kind(k: &str) -> bool {
    matches!(k, "function_definition" | "method_declaration" | "anonymous_function" | "arrow_function")
}

/// Les nœuds d'une portée (fichier ou fonction), dans l'ordre du texte, sans ceux des fonctions
/// imbriquées.
fn scope_nodes<'t>(flat: &Flat<'t>, scope: usize) -> (Vec<Node<'t>>, Vec<&'t str>) {
    flat.preorder(scope, is_function_kind).map(|(i, n)| (n, flat.kind_at(i))).unzip()
}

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

/// Le nom appelé, en minuscules : `f` pour `f()`, `classe::m` pour `Classe::m()` ; `None` pour
/// le reste (méthode d'un objet, closure, nom dans un espace de noms).
fn called(call: Node, src: &[u8]) -> Option<String> {
    match kind(call) {
        "function_call_expression" => {
            let f = field(call, "function")?;
            if !matches!(kind(f), "name" | "qualified_name") {
                return None;
            }
            let name = text(f, src).trim_start_matches('\\');
            (!name.contains('\\')).then(|| name.to_ascii_lowercase())
        }
        "scoped_call_expression" => {
            let scope = text(field(call, "scope")?, src).trim_start_matches('\\');
            let name = text(field(call, "name")?, src);
            (!scope.contains('\\')).then(|| format!("{}::{}", scope.to_ascii_lowercase(), name.to_ascii_lowercase()))
        }
        _ => None,
    }
}

/// Les expressions passées en arguments (sans les noms d'arguments nommés).
fn args<'t>(call: Node<'t>) -> Vec<Node<'t>> {
    let Some(a) = field(call, "arguments") else { return Vec::new() };
    let mut c = a.walk();
    a.named_children(&mut c).filter(|n| kind(n) == "argument").filter_map(|n| n.named_child(n.named_child_count().saturating_sub(1) as u32)).collect()
}

/// Le contenu d'une chaîne littérale sans variable (`'…'` ou `"…"`), sinon None.
fn literal(n: Node, src: &[u8]) -> Option<String> {
    let t = text(n, src);
    match kind(n) {
        "string" => Some(t.get(1..t.len().saturating_sub(1)).unwrap_or("").to_string()),
        "encapsed_string" if !t.contains('$') => Some(t.get(1..t.len().saturating_sub(1)).unwrap_or("").to_string()),
        _ => None,
    }
}

/// `n` vu de ce qui le contient, parenthèses sautées : (le parent, l'enfant direct de ce parent).
fn user<'t>(n: Node<'t>) -> Option<(Node<'t>, Node<'t>)> {
    let mut child = n;
    let mut up = n.parent();
    while let Some(p) = up.filter(|p| kind(p) == "parenthesized_expression") {
        child = p;
        up = p.parent();
    }
    up.map(|p| (p, child))
}

/// La lecture est-elle sans danger sur false ou null ? Sous `isset`, `empty`, à gauche de `??`,
/// ou `@`.
fn guarded(mut n: Node, src: &[u8]) -> bool {
    while let Some(p) = n.parent() {
        match kind(p) {
            "function_call_expression" if field(p, "function").is_some_and(|f| matches!(text(f, src).to_ascii_lowercase().as_str(), "isset" | "empty")) => return true,
            "binary_expression" if field(p, "left").is_some_and(|l| l.id() == n.id()) && field(p, "operator").is_some_and(|o| text(o, src) == "??") => return true,
            "error_suppression_expression" => return true,
            "expression_statement" | "compound_statement" | "return_statement" | "echo_statement" | "if_statement" => return false,
            _ => {}
        }
        n = p;
    }
    false
}

/// Comment une valeur est employée par ce qui la contient : « array » (lue par `[…]` ou
/// parcourue par foreach), « object » (`->`), « resource » (passée en argument), ou rien.
fn use_of(n: Node, src: &[u8]) -> Option<&'static str> {
    let (p, child) = user(n)?;
    match kind(p) {
        "subscript_expression" if p.named_child(0).is_some_and(|o| o.id() == child.id()) => {
            // Une écriture (`$x['a'] = …`) ne lit rien.
            let written = p.parent().is_some_and(|w| {
                matches!(kind(w), "assignment_expression" | "augmented_assignment_expression" | "reference_assignment_expression") && field(w, "left").is_some_and(|l| l.id() == p.id())
            });
            (!written && !guarded(p, src)).then_some("array")
        }
        "member_access_expression" | "member_call_expression" if field(p, "object").is_some_and(|o| o.id() == child.id()) => (!guarded(p, src)).then_some("object"),
        "foreach_statement" if p.named_child(0).is_some_and(|o| o.id() == child.id()) => Some("array"),
        "argument" => {
            let call = p.parent().and_then(|a| a.parent())?;
            // Le test lui-même (`is_resource($h)`, `is_array($x)`…) n'est pas un emploi.
            let name = called(call, src).unwrap_or_default();
            (!name.starts_with("is_") && !matches!(name.as_str(), "isset" | "empty" | "var_dump" | "print_r" | "gettype" | "get_debug_type")).then_some("resource")
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- inspections

pub fn check(root: Node, src: &[u8], out: &mut Vec<Finding>) {
    check_flat(&Flat::new(root), src, out);
}

/// [`check`] sur les nœuds déjà relevés du fichier.
pub fn check_flat(flat: &Flat, src: &[u8], out: &mut Vec<Finding>) {
    for scope in scopes(flat) {
        let (nodes, kinds) = scope_nodes(flat, scope);
        for (i, (&n, k)) in nodes.iter().zip(kinds).enumerate() {
            match k {
                "function_call_expression" | "scoped_call_expression" => {
                    let name = called(n, src);
                    let name = name.as_deref();
                    unchecked_failure(n, name, &nodes[..i], &nodes[i + 1..], src, out);
                    in_place_result(n, name, src, out);
                    unchecked_match(n, name, &nodes[i + 1..], src, out);
                    date_format(n, name, src, out);
                    implode_order(n, name, src, out);
                }
                "member_call_expression" => {
                    date_format(n, None, src, out);
                    datetime_alias(n, &nodes, i, src, out);
                    mailer_unchecked(n, &nodes[..i], src, out);
                }
                "assignment_expression" => count_returning(n, src, out),
                _ => {}
            }
        }
    }
}

/// La première mention de `var` dans `after` (les nœuds qui suivent dans la portée), au-delà
/// de l'octet `from` (les arguments de l'appel lui-même sont sautés).
fn first_mention<'t>(after: &[Node<'t>], var: &str, from: usize, src: &[u8]) -> Option<Node<'t>> {
    after.iter().copied().find(|n| kind(n) == "variable_name" && n.start_byte() >= from && text(*n, src) == var)
}

fn unchecked_failure(call: Node, name: Option<&str>, before: &[Node], after: &[Node], src: &[u8], out: &mut Vec<Finding>) {
    let Some(name) = name else { return };
    let Some(f) = failure(name) else { return };
    let name = name.to_string();
    let a = args(call);
    if name == "json_decode" {
        // Du JSON écrit dans le code ne rate pas ; JSON_THROW_ON_ERROR lève au lieu de renvoyer null.
        if a.first().is_some_and(|x| literal(*x, src).is_some()) || a.iter().any(|x| text(*x, src).contains("JSON_THROW_ON_ERROR")) {
            return;
        }
    }
    // L'argument a déjà été vérifié plus haut (`is_dir($d)` avant `scandir($d)`), ou c'est une
    // constante de configuration (`parse_url(s3['endpoint'])`) : rien à craindre.
    if let Some(first) = a.first() {
        let arg = text(*first, src);
        if name == "parse_url" && !arg.contains('$') {
            return;
        }
        let tests = knowledge().checks.get(&name);
        let checked = tests.is_some_and(|tests| {
            before.iter().any(|n| matches!(kind(n), "function_call_expression") && called(*n, src).is_some_and(|c| tests.contains(&c)) && args(*n).first().is_some_and(|x| text(*x, src) == arg))
        });
        if checked {
            return;
        }
    }
    let level = if f.level == "warning" { Level::Warning } else { Level::Weak };
    let wanted = |u: &str| f.uses.iter().any(|x| x == u);
    // Employé tel quel : `getimagesize($f)[0]`, `DateTime::createFromFormat(…)->format(…)`.
    if let Some(u) = use_of(call, src).filter(|u| *u != "resource" && wanted(u)) {
        out.push(Finding { range: call.byte_range(), level, code: "unchecked-failure", args: vec![name, f.fails.clone(), u.to_string()], notes: Vec::new() });
        return;
    }
    // Rangé dans une variable, puis employé sans test : `$d = date_create($s); $d->format(…)`.
    let Some((assign, child)) = user(call) else { return };
    if kind(assign) != "assignment_expression" || field(assign, "right").is_none_or(|r| r.id() != child.id()) || assign.parent().is_none_or(|p| kind(p) != "expression_statement") {
        return;
    }
    let Some(var) = field(assign, "left").filter(|l| kind(l) == "variable_name") else { return };
    let var = text(var, src);
    let Some(next) = first_mention(after, var, assign.end_byte(), src) else { return };
    if let Some(u) = use_of(next, src).filter(|u| wanted(u)) {
        // Une ressource passée à une fonction : moins sûr (souvent un chemin connu), faible.
        let level = if u == "resource" { Level::Weak } else { level };
        let at = user(next).map_or(next, |(p, _)| p);
        let at = if u == "resource" { at.parent().and_then(|a| a.parent()).unwrap_or(at) } else { at };
        out.push(Finding { range: at.byte_range(), level, code: "unchecked-failure", args: vec![name, f.fails.clone(), u.to_string()], notes: vec![Note::here(assign.byte_range(), "assigned", var)] });
    }
}

/// `$x = sort($a)`, `return sort($a)`, `foreach (sort($a) as …)`, `f(sort($a))` : le tableau trié
/// est `$a`, la fonction renvoie true.
fn in_place_result(call: Node, name: Option<&str>, src: &[u8], out: &mut Vec<Finding>) {
    let Some(name) = name.filter(|name| knowledge().in_place.iter().any(|x| x == name)) else { return };
    let name = name.to_string();
    let Some((p, child)) = user(call) else { return };
    let used = match kind(p) {
        "assignment_expression" => field(p, "right").is_some_and(|r| r.id() == child.id()),
        "return_statement" => !returns_bool(p, src),
        "foreach_statement" => p.named_child(0).is_some_and(|o| o.id() == child.id()),
        "subscript_expression" => true,
        "argument" => p.parent().and_then(|a| a.parent()).and_then(|c| called(c, src)).is_some_and(|c| matches!(c.as_str(), "array_slice" | "array_values" | "array_keys" | "implode" | "join" | "count" | "array_map" | "array_filter" | "json_encode" | "array_merge" | "reset" | "end" | "current")),
        _ => false,
    };
    if used {
        out.push(Finding { range: call.byte_range(), level: Level::Warning, code: "in-place-result", args: vec![name], notes: Vec::new() });
    }
}

/// La fonction qui contient ce `return` annonce-t-elle un booléen (`: bool`) ?
fn returns_bool(ret: Node, src: &[u8]) -> bool {
    let mut up = ret.parent();
    while let Some(p) = up {
        if is_function(p) {
            // L'en-tête, sans le corps : `function x(…): bool`.
            let body = field(p, "body").map_or(p.end_byte(), |b| b.start_byte());
            let head: String = std::str::from_utf8(&src[p.start_byte()..body]).unwrap_or("").split_whitespace().collect();
            return head.ends_with(":bool") || head.ends_with(":?bool");
        }
        up = p.parent();
    }
    false
}

/// `$a = array_push($a, $x)` : array_push renvoie le nombre d'éléments, `$a` devient un entier.
fn count_returning(assign: Node, src: &[u8], out: &mut Vec<Finding>) {
    let (Some(left), Some(right)) = (field(assign, "left"), field(assign, "right")) else { return };
    let Some(name) = called(right, src) else { return };
    if !knowledge().count_returning.iter().any(|x| *x == name) {
        return;
    }
    if args(right).first().is_some_and(|a| text(*a, src) == text(left, src)) {
        out.push(Finding { range: assign.byte_range(), level: Level::Warning, code: "in-place-result", args: vec![name], notes: Vec::new() });
    }
}

/// `preg_match($re, $s, $m);` sans regarder son résultat, puis `$m[1]` lu : sans correspondance,
/// `$m` est un tableau vide.
fn unchecked_match(call: Node, name: Option<&str>, after: &[Node], src: &[u8], out: &mut Vec<Finding>) {
    let Some(name) = name else { return };
    let all = match name {
        "preg_match" => false,
        "preg_match_all" => true,
        _ => return,
    };
    if call.parent().is_none_or(|p| kind(p) != "expression_statement") {
        return;
    }
    let a = args(call);
    let Some(m) = a.get(2).filter(|m| kind(m) == "variable_name") else { return };
    let var = text(*m, src);
    let Some(next) = first_mention(after, var, call.end_byte(), src) else { return };
    if use_of(next, src) != Some("array") {
        return;
    }
    let Some((sub, _)) = user(next) else { return };
    // preg_match_all remplit toujours `$m[1]` (une liste, vide au besoin) : c'est `$m[1][0]` qui manque.
    let at = if all {
        match user(sub) {
            Some((p, c)) if kind(p) == "subscript_expression" && p.named_child(0).is_some_and(|o| o.id() == c.id()) && !guarded(p, src) => p,
            _ => return,
        }
    } else {
        sub
    };
    out.push(Finding {
        range: at.byte_range(),
        level: Level::Warning,
        code: "unchecked-match",
        args: vec![name.to_string(), var.to_string(), text(at, src).to_string()],
        notes: vec![Note::here(call.byte_range(), "assigned", var)],
    });
}

/// Le format de date d'un appel : `date('…')`, `gmdate('…')`, `date_format($d, '…')`,
/// `$d->format('…')`, `DateTime::createFromFormat('…', …)`.
/// `name` : le nom appelé (voir [`called`]), pour une fonction ou une méthode statique.
fn date_format(call: Node, name: Option<&str>, src: &[u8], out: &mut Vec<Finding>) {
    let fmt = match kind(call) {
        "member_call_expression" => {
            let m = field(call, "name").map(|m| text(m, src).to_ascii_lowercase()).unwrap_or_default();
            if m != "format" {
                return;
            }
            let a = args(call);
            if a.len() != 1 {
                return;
            }
            a.first().copied()
        }
        _ => {
            let at = match name {
                Some("date" | "gmdate") => 0,
                Some("date_format") => 1,
                Some("datetime::createfromformat" | "datetimeimmutable::createfromformat" | "date_create_from_format" | "date_create_immutable_from_format") => 0,
                _ => return,
            };
            args(call).get(at).copied()
        }
    };
    let Some(fmt) = fmt.and_then(|f| literal(f, src)) else { return };
    // `$intervalle->format('%a jours')` : DateInterval a ses propres `%`, sans rapport.
    if kind(call) == "member_call_expression" && fmt.contains('%') {
        return;
    }
    if let Some(why) = date_mistake(&fmt) {
        out.push(Finding { range: call.byte_range(), level: Level::Warning, code: "date-format", args: vec![fmt, why.to_string()], notes: Vec::new() });
    }
}

/// L'erreur d'un format de date de PHP, s'il en a une sûre : « m-minutes », « i-mois »,
/// « S-secondes », « D-jour », « strftime », « double ».
pub fn date_mistake(fmt: &str) -> Option<&'static str> {
    // Les lettres échappées (`\T`, `\h`) ne comptent pas.
    let mut chars: Vec<char> = Vec::new();
    let mut it = fmt.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            it.next();
            chars.push(' ');
        } else {
            chars.push(c);
        }
    }
    let s: String = chars.iter().collect();
    let sep = |c: char| matches!(c, '-' | '/' | '.');
    // `%Y`, `%m`, `%d`… : le format de MySQL ou de strftime, que date() recopie tel quel.
    if chars.windows(2).any(|w| w[0] == '%' && matches!(w[1], 'Y' | 'y' | 'm' | 'd' | 'H' | 'i' | 'M' | 'S' | 's' | 'e' | 'j')) {
        return Some("strftime");
    }
    // `YYYY`, `DD`, `MM`, `HH` : le format de JavaScript ou de Java ; en PHP, chaque lettre se répète.
    if ["YYYY", "yyyy", "DD", "dd", "MM", "HH", "mm", "ii", "ss"].iter().any(|d| s.contains(d)) {
        return Some("double");
    }
    for w in chars.windows(3) {
        // `H:m` : m est le mois.
        if matches!(w[0], 'H' | 'h' | 'G' | 'g') && w[1] == ':' && w[2] == 'm' {
            return Some("m-minutes");
        }
        // `i:S` : S est le suffixe anglais du jour (st, nd).
        if w[0] == 'i' && w[1] == ':' && w[2] == 'S' {
            return Some("S-secondes");
        }
        // `Y-i-d`, `d/i/Y` : i est la minute.
        if (matches!(w[0], 'Y' | 'y' | 'd' | 'j') && sep(w[1]) && w[2] == 'i') || (w[0] == 'i' && sep(w[1]) && matches!(w[2], 'Y' | 'y' | 'd' | 'j')) {
            return Some("i-mois");
        }
        // `Y-m-D`, `D/m/Y` : D est le nom du jour (Mon).
        if (matches!(w[0], 'm' | 'n') && sep(w[1]) && w[2] == 'D') || (w[0] == 'D' && sep(w[1]) && matches!(w[2], 'm' | 'n')) {
            return Some("D-jour");
        }
    }
    None
}

/// `implode($liste, ',')` : l'ancien ordre, retiré de PHP 8.
fn implode_order(call: Node, name: Option<&str>, src: &[u8], out: &mut Vec<Finding>) {
    let Some(name) = name.filter(|name| matches!(*name, "implode" | "join")) else { return };
    let a = args(call);
    if a.len() != 2 || literal(a[0], src).is_some() || literal(a[1], src).is_none() {
        return;
    }
    // Le premier : un tableau sûr (variable, tableau écrit, appel) ; pas une constante (`SEP`).
    if matches!(a[0].kind(), "variable_name" | "array_creation_expression" | "subscript_expression" | "member_access_expression") {
        out.push(Finding {
            range: call.byte_range(),
            level: Level::Warning,
            code: "implode-order",
            args: vec![name.to_string(), text(a[0], src).to_string(), text(a[1], src).to_string()],
            notes: Vec::new(),
        });
    }
}

/// Méthodes de `DateTime` qui le modifient et renvoient le même objet.
const MUTATORS: &[&str] = &["modify", "add", "sub", "settime", "setdate", "settimestamp", "settimezone", "setisodate"];

/// `$fin = $debut->modify('+1 day')` sur un `DateTime` créé dans la fonction, puis `$debut` relu :
/// les deux variables désignent le même objet, déjà décalé.
fn datetime_alias(call: Node, nodes: &[Node], i: usize, src: &[u8], out: &mut Vec<Finding>) {
    let method = field(call, "name").map(|m| text(m, src).to_ascii_lowercase()).unwrap_or_default();
    if !MUTATORS.contains(&method.as_str()) {
        return;
    }
    let Some(obj) = field(call, "object").filter(|o| kind(o) == "variable_name") else { return };
    let var = text(obj, src);
    let Some((assign, child)) = user(call) else { return };
    if kind(assign) != "assignment_expression" || field(assign, "right").is_none_or(|r| r.id() != child.id()) {
        return;
    }
    let Some(left) = field(assign, "left").filter(|l| kind(l) == "variable_name") else { return };
    let new = text(left, src);
    if new == var {
        return;
    }
    // `$debut` est un DateTime (modifiable), créé plus haut dans la portée.
    let mutable = nodes[..i].iter().any(|n| {
        kind(n) == "assignment_expression"
            && field(n, "left").is_some_and(|l| text(l, src) == var)
            && field(n, "right").is_some_and(|r| {
                let t = text(r, src).trim_start().to_ascii_lowercase();
                (t.starts_with("new datetime(") || t.starts_with("new \\datetime(") || t.starts_with("date_create(") || t.starts_with("datetime::createfromformat(") || t.starts_with("\\datetime::createfromformat(")) && !t.contains("immutable")
            })
    });
    if !mutable {
        return;
    }
    // Relu après : sinon, l'alias ne gêne personne.
    let end = assign.end_byte();
    if nodes[i..].iter().any(|n| kind(n) == "variable_name" && n.start_byte() >= end && text(*n, src) == var) {
        out.push(Finding { range: assign.byte_range(), level: Level::Warning, code: "datetime-alias", args: vec![var.to_string(), new.to_string(), method], notes: Vec::new() });
    }
}

/// `$mail->send();` de PHPMailer créé sans exceptions (`new PHPMailer()`), résultat ignoré.
fn mailer_unchecked(call: Node, before: &[Node], src: &[u8], out: &mut Vec<Finding>) {
    let method = field(call, "name").map(|m| text(m, src).to_ascii_lowercase()).unwrap_or_default();
    if method != "send" || call.parent().is_none_or(|p| kind(p) != "expression_statement") {
        return;
    }
    let Some(obj) = field(call, "object").filter(|o| kind(o) == "variable_name") else { return };
    let var = text(obj, src);
    let created = before.iter().rev().find(|n| kind(n) == "assignment_expression" && field(n, "left").is_some_and(|l| text(l, src) == var));
    let Some(right) = created.and_then(|a| field(a, "right")) else { return };
    let t: String = text(right, src).split_whitespace().collect::<String>().to_ascii_lowercase();
    // `new PHPMailer()` ou `new PHPMailer(false)` : send() renvoie false sans rien lever.
    let silent = t.ends_with("phpmailer()") || t.ends_with("phpmailer(false)");
    if t.starts_with("new") && silent {
        out.push(Finding { range: call.byte_range(), level: Level::Weak, code: "mailer-unchecked", args: vec![var.to_string()], notes: Vec::new() });
    }
}

#[cfg(test)]
mod tests {
    fn codes(src: &str) -> Vec<(String, String)> {
        let mut p = tree_sitter::Parser::new();
        p.set_language(&tree_sitter_php::LANGUAGE_PHP.into()).unwrap();
        let tree = p.parse(src, None).unwrap();
        let mut out = Vec::new();
        super::check(tree.root_node(), src.as_bytes(), &mut out);
        out.iter().map(|f| (f.code.to_string(), src[f.range.clone()].to_string())).collect()
    }

    fn has(src: &str, code: &str) -> bool {
        codes(src).iter().any(|(c, _)| c == code)
    }

    #[test]
    fn knowledge_loads() {
        let k = super::knowledge();
        assert!(k.failures.len() > 10);
        assert!(super::failure("datetime::createfromformat").is_some());
        assert!(!super::fix("getimagesize", 1).is_empty());
    }

    #[test]
    fn failures_used_without_check() {
        assert!(has("<?php function f($s){ return DateTime::createFromFormat('d/m/Y', $s)->format('Y-m-d'); }", "unchecked-failure"));
        assert!(has("<?php function f($p){ $s = getimagesize($p); return $s[0]; }", "unchecked-failure"));
        assert!(has("<?php function f($r){ $row = mysqli_fetch_assoc($r); echo $row['id']; }", "unchecked-failure"));
        assert!(has("<?php function f($d){ $x = date_create($d); return $x->format('Y'); }", "unchecked-failure"));
        assert!(has("<?php function f($d){ foreach (scandir($d) as $x) echo $x; }", "unchecked-failure"));
        assert!(has("<?php function f($h){ $s = fsockopen($h, 80); fwrite($s, 'x'); }", "unchecked-failure"));
        // Vérifiés, ou sans danger.
        assert!(!has("<?php function f($p){ $s = getimagesize($p); if (!$s) return 0; return $s[0]; }", "unchecked-failure"));
        assert!(!has("<?php function f($p){ $s = getimagesize($p); return $s[0] ?? 0; }", "unchecked-failure"));
        assert!(!has("<?php function f($s){ $d = DateTime::createFromFormat('d/m/Y', $s); return $d ? $d->format('Y') : ''; }", "unchecked-failure"));
        assert!(!has("<?php function f($h){ $s = fsockopen($h, 80); if (!is_resource($s)) return; fwrite($s, 'x'); }", "unchecked-failure"));
        assert!(!has("<?php function f($d){ if (!is_dir($d)) return []; foreach (scandir($d) as $x) echo $x; }", "unchecked-failure"));
        assert!(!has("<?php function f($s){ if (!json_validate($s)) return; $a = json_decode($s, true); foreach ($a as $x) echo $x; }", "unchecked-failure"));
        assert!(!has("<?php $ep = parse_url(s3['endpoint']); echo $ep['host'];", "unchecked-failure"));
        assert!(!has("<?php function f($r){ while ($row = mysqli_fetch_assoc($r)) echo $row['id']; }", "unchecked-failure"));
        assert!(!has("<?php $c = json_decode('{\"a\":1}', true)['a'];", "unchecked-failure"));
        assert!(!has("<?php function f($s){ return json_decode($s, true, 512, JSON_THROW_ON_ERROR)['a']; }", "unchecked-failure"));
        assert!(!has("<?php function f($p){ $s = @getimagesize($p); }", "unchecked-failure"));
    }

    #[test]
    fn in_place_results() {
        assert!(has("<?php function f($a){ $b = sort($a); return $b; }", "in-place-result"));
        assert!(has("<?php function f(array $a): array { return usort($a, fn($x, $y) => $x <=> $y); }", "in-place-result"));
        assert!(has("<?php function f($a){ foreach (rsort($a) as $x) echo $x; }", "in-place-result"));
        assert!(has("<?php function f($a, $x){ $a = array_push($a, $x); return $a; }", "in-place-result"));
        assert!(!has("<?php function f($a){ sort($a); return $a; }", "in-place-result"));
        assert!(!has("<?php function f($a): bool { return sort($a); }", "in-place-result"));
        assert!(!has("<?php function f($a){ if (!usort($a, 'cmp')) throw new Exception(); }", "in-place-result"));
        assert!(!has("<?php function f($a, $x){ $n = array_push($a, $x); return $n; }", "in-place-result"));
    }

    #[test]
    fn match_read_without_checking() {
        assert!(has("<?php function f($s){ preg_match('/(\\d+)/', $s, $m); return $m[1]; }", "unchecked-match"));
        assert!(has("<?php function f($s){ preg_match_all('/(\\d+)/', $s, $m); return $m[1][0]; }", "unchecked-match"));
        assert!(!has("<?php function f($s){ if (preg_match('/(\\d+)/', $s, $m)) return $m[1]; }", "unchecked-match"));
        assert!(!has("<?php function f($s){ preg_match('/(\\d+)/', $s, $m); return $m[1] ?? ''; }", "unchecked-match"));
        assert!(!has("<?php function f($s){ preg_match('/(\\d+)/', $s, $m); if (!$m) return; return $m[1]; }", "unchecked-match"));
        assert!(!has("<?php function f($s){ preg_match_all('/(\\d+)/', $s, $m); return count($m[1]); }", "unchecked-match"));
    }

    #[test]
    fn date_formats() {
        use super::date_mistake;
        assert_eq!(date_mistake("Y-m-d H:m"), Some("m-minutes"));
        assert_eq!(date_mistake("H:i:S"), Some("S-secondes"));
        assert_eq!(date_mistake("Y-i-d"), Some("i-mois"));
        assert_eq!(date_mistake("Y-m-D"), Some("D-jour"));
        assert_eq!(date_mistake("%Y-%m-%d"), Some("strftime"));
        assert_eq!(date_mistake("DD/MM/YYYY"), Some("double"));
        for ok in ["Y-m-d H:i:s", "d/m/Y", "D d M Y", "l jS \\of F Y h:i:s A", "H\\hi", "Y-m-d\\TH:i:sP", "j/n/y", "D, d M Y H:i:s"] {
            assert_eq!(date_mistake(ok), None, "{ok}");
        }
        assert!(has("<?php echo date('d/m/Y H:m');", "date-format"));
        assert!(has("<?php function f(DateTime $d){ return $d->format('Y-m-d H:m'); }", "date-format"));
        assert!(!has("<?php echo date('d/m/Y H:i');", "date-format"));
        assert!(!has("<?php function f(DateInterval $i){ return $i->format('%d jours %H:%I'); }", "date-format"));
        assert!(has("<?php echo date('%Y-%m-%d');", "date-format"));
    }

    #[test]
    fn implode_in_old_order() {
        assert!(has("<?php function f($ids){ return implode($ids, ','); }", "implode-order"));
        assert!(!has("<?php function f($ids){ return implode(',', $ids); }", "implode-order"));
        assert!(!has("<?php function f($ids){ return implode(SEP, ','); }", "implode-order"));
    }

    #[test]
    fn datetime_modified_through_an_alias() {
        assert!(has("<?php function f(){ $debut = new DateTime(); $fin = $debut->modify('+1 day'); return [$debut, $fin]; }", "datetime-alias"));
        assert!(!has("<?php function f(){ $debut = new DateTimeImmutable(); $fin = $debut->modify('+1 day'); return [$debut, $fin]; }", "datetime-alias"));
        assert!(!has("<?php function f(){ $debut = new DateTime(); $fin = (clone $debut)->modify('+1 day'); return [$debut, $fin]; }", "datetime-alias"));
        assert!(!has("<?php function f(){ $d = new DateTime(); $d = $d->modify('+1 day'); return $d; }", "datetime-alias"));
        assert!(!has("<?php function f(){ $debut = new DateTime(); $fin = $debut->modify('+1 day'); return $fin; }", "datetime-alias"));
    }

    #[test]
    fn phpmailer_send_ignored() {
        assert!(has("<?php function f(){ $m = new PHPMailer(); $m->Subject = 'x'; $m->send(); }", "mailer-unchecked"));
        assert!(!has("<?php function f(){ $m = new PHPMailer(true); $m->send(); }", "mailer-unchecked"));
        assert!(!has("<?php function f(){ $m = new PHPMailer(); if (!$m->send()) log($m->ErrorInfo); }", "mailer-unchecked"));
    }
}
