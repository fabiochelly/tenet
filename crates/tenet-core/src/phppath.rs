//! Les chemins calculés en PHP : `dirname(__DIR__, 2) . '/vendor/autoload.php'`,
//! `$base . DIRECTORY_SEPARATOR . 'x.php'`, `sprintf('%s/conf.php', ROOT)`… évalués sur l'arbre
//! de syntaxe, sans exécuter quoi que ce soit.
//!
//! Sert au survol (le chemin obtenu, s'il existe), au Ctrl-clic sur un `require` (ouvrir le
//! fichier), à l'avertissement d'un `require` / `include` qui mène à un fichier absent, et à la
//! proposition du bon chemin (le même fichier trouvé plus haut dans l'arborescence).
//!
//! Ne sont évalués que les morceaux sûrs : chaînes, concaténations, `__DIR__`, `__FILE__`,
//! `DIRECTORY_SEPARATOR`, constantes (`define`, `const`, ou celles que l'appelant sait trouver
//! ailleurs), variables affectées plus haut dans la même fonction, et quelques fonctions
//! (`dirname`, `realpath`, `rtrim`, `sprintf`, `implode`). Tout le reste rend `None` : un chemin
//! qu'on ne sait pas calculer n'est ni montré ni signalé.

use std::ops::Range;
use std::path::{Path, PathBuf};

use tree_sitter::Node;

/// Profondeur au plus des renvois (variable → constante → variable…).
const DEPTH: usize = 8;

/// De quoi évaluer : le texte, le fichier (pour `__DIR__`) et les constantes déclarées ailleurs
/// (l'appelant les trouve par l'index du projet et les évalue dans leur propre fichier).
pub struct Ctx<'a> {
    pub src: &'a [u8],
    pub file: &'a Path,
    pub consts: &'a dyn Fn(&str) -> Option<String>,
}

/// Une valeur calculée ; `anchored` : elle part de `__DIR__`, `__FILE__` ou d'un chemin absolu,
/// donc ne dépend pas du dossier courant ni de l'`include_path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Eval {
    pub value: String,
    pub anchored: bool,
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

fn field<'t>(n: Node<'t>, name: &str) -> Option<Node<'t>> {
    n.child_by_field_name(name)
}

fn named_children(n: Node) -> Vec<Node> {
    let mut c = n.walk();
    n.named_children(&mut c).collect()
}

/// Les arguments d'un appel (le nœud de chaque argument, sans l'enveloppe `argument`).
fn args(call: Node) -> Vec<Node> {
    let Some(a) = field(call, "arguments") else { return Vec::new() };
    named_children(a).into_iter().map(|x| if x.kind() == "argument" { x.named_child(0).unwrap_or(x) } else { x }).collect()
}

/// Le chemin sans `.` ni `..` (à la façon de `realpath`, sans lire le disque).
pub fn normalize(p: &str) -> String {
    let abs = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !abs {
                    parts.push("..");
                }
            }
            c => parts.push(c),
        }
    }
    let joined = parts.join("/");
    if abs { format!("/{joined}") } else if joined.is_empty() { ".".into() } else { joined }
}

/// `dirname()` de PHP : le dossier parent (`/` reste `/`, un nom seul donne `.`).
fn dirname(p: &str) -> String {
    let t = p.trim_end_matches('/');
    if t.is_empty() {
        return if p.starts_with('/') { "/".into() } else { ".".into() };
    }
    match t.rfind('/') {
        Some(i) => {
            let d = t[..i].trim_end_matches('/');
            if d.is_empty() { "/".into() } else { d.to_string() }
        }
        None => ".".into(),
    }
}

/// Une séquence d'échappement d'une chaîne entre guillemets.
fn unescape_double(s: &str) -> String {
    match s {
        "\\n" => "\n".into(),
        "\\t" => "\t".into(),
        "\\r" => "\r".into(),
        "\\\\" => "\\".into(),
        "\\$" => "$".into(),
        "\\\"" => "\"".into(),
        "\\0" => "\0".into(),
        _ => s.into(),
    }
}

fn eval_in(n: Node, cx: &Ctx, depth: usize) -> Option<Eval> {
    if depth > DEPTH {
        return None;
    }
    let plain = |s: String| Some(Eval { anchored: s.starts_with('/'), value: s });
    match n.kind() {
        "string" => {
            // Entre apostrophes : seuls \' et \\ sont des échappements.
            let mut out = String::new();
            for c in named_children(n) {
                let t = text(c, cx.src);
                match c.kind() {
                    "string_content" | "string_value" => out.push_str(t),
                    "escape_sequence" => out.push_str(match t {
                        "\\'" => "'",
                        "\\\\" => "\\",
                        t => t,
                    }),
                    _ => return None,
                }
            }
            plain(out)
        }
        "encapsed_string" => {
            let mut out = String::new();
            let mut anchored = false;
            for c in named_children(n) {
                match c.kind() {
                    "string_content" | "string_value" => out.push_str(text(c, cx.src)),
                    "escape_sequence" => out.push_str(&unescape_double(text(c, cx.src))),
                    _ => {
                        let e = eval_in(c, cx, depth + 1)?;
                        anchored |= out.is_empty() && e.anchored;
                        out.push_str(&e.value);
                    }
                }
            }
            Some(Eval { anchored: anchored || out.starts_with('/'), value: out })
        }
        "integer" => plain(text(n, cx.src).to_string()),
        "parenthesized_expression" => eval_in(n.named_child(0)?, cx, depth + 1),
        "binary_expression" => {
            let op = field(n, "operator").map(|o| text(o, cx.src)).or_else(|| (0..n.child_count() as u32).filter_map(|i| n.child(i)).find(|c| !c.is_named()).map(|c| text(c, cx.src)))?;
            if op != "." {
                return None;
            }
            let l = eval_in(field(n, "left")?, cx, depth + 1)?;
            let r = eval_in(field(n, "right")?, cx, depth + 1)?;
            Some(Eval { value: l.value + &r.value, anchored: l.anchored })
        }
        "name" | "qualified_name" => {
            let name = text(n, cx.src).trim_start_matches('\\');
            match name {
                "__DIR__" => Some(Eval { value: cx.file.parent()?.to_string_lossy().into_owned(), anchored: true }),
                "__FILE__" => Some(Eval { value: cx.file.to_string_lossy().into_owned(), anchored: true }),
                "DIRECTORY_SEPARATOR" => plain("/".into()),
                _ => constant(n, name, cx, depth),
            }
        }
        "variable_name" => variable(n, cx, depth),
        "function_call_expression" => call(n, cx, depth),
        _ => None,
    }
}

/// Une constante : `define('X', …)` ou `const X = …` de ce fichier, sinon l'appelant.
fn constant(at: Node, name: &str, cx: &Ctx, depth: usize) -> Option<Eval> {
    let mut root = at;
    while let Some(p) = root.parent() {
        root = p;
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "const_element" => {
                let kids = named_children(n);
                if kids.first().is_some_and(|k| text(*k, cx.src) == name)
                    && let Some(v) = kids.get(1)
                {
                    return eval_in(*v, cx, depth + 1);
                }
                continue;
            }
            "function_call_expression" if field(n, "function").is_some_and(|f| text(f, cx.src).eq_ignore_ascii_case("define")) => {
                let a = args(n);
                if a.len() >= 2 && eval_in(a[0], cx, depth + 1).is_some_and(|k| k.value == name) {
                    return eval_in(a[1], cx, depth + 1);
                }
                continue;
            }
            _ => {}
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c));
    }
    let v = (cx.consts)(name)?;
    Some(Eval { anchored: v.starts_with('/'), value: v })
}

/// La portée d'une variable : la fonction qui l'entoure, sinon le fichier.
fn scope_of(n: Node) -> Node {
    let mut cur = n;
    while let Some(p) = cur.parent() {
        if matches!(p.kind(), "function_definition" | "method_declaration" | "anonymous_function" | "anonymous_function_creation_expression" | "arrow_function" | "program") {
            return p;
        }
        cur = p;
    }
    cur
}

/// Une variable : sa dernière affectation avant cet usage dans la même fonction, suivie des
/// `.=` qui viennent ensuite.
fn variable(n: Node, cx: &Ctx, depth: usize) -> Option<Eval> {
    let name = text(n, cx.src);
    if name == "$this" {
        return None;
    }
    let scope = scope_of(n);
    // (début, nœud valeur, concaténation)
    let mut writes: Vec<(usize, Node, bool)> = Vec::new();
    let mut stack = vec![scope];
    while let Some(x) = stack.pop() {
        if x != scope && matches!(x.kind(), "function_definition" | "method_declaration" | "anonymous_function" | "anonymous_function_creation_expression" | "arrow_function" | "class_declaration") {
            continue;
        }
        if x.start_byte() >= n.start_byte() {
            continue;
        }
        if matches!(x.kind(), "assignment_expression" | "augmented_assignment_expression")
            && x.end_byte() <= n.start_byte()
            && field(x, "left").is_some_and(|l| l.kind() == "variable_name" && text(l, cx.src) == name)
            && let Some(r) = field(x, "right")
        {
            let concat = x.kind() == "augmented_assignment_expression";
            // `+=`, `??=`… : valeur inconnue.
            if concat && !text(x, cx.src)[..r.start_byte() - x.start_byte()].contains(".=") {
                return None;
            }
            writes.push((x.start_byte(), r, concat));
        }
        let mut c = x.walk();
        stack.extend(x.named_children(&mut c));
    }
    writes.sort_by_key(|w| w.0);
    let start = writes.iter().rposition(|w| !w.2)?;
    let mut out = eval_in(writes[start].1, cx, depth + 1)?;
    for (_, r, _) in &writes[start + 1..] {
        out.value.push_str(&eval_in(*r, cx, depth + 1)?.value);
    }
    Some(out)
}

/// `sprintf` : `%s`, `%d` et `%%` seulement.
fn sprintf(fmt: &str, vals: &[String]) -> Option<String> {
    let mut out = String::new();
    let mut it = vals.iter();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '%' => out.push('%'),
            's' | 'd' => out.push_str(it.next()?),
            _ => return None,
        }
    }
    Some(out)
}

fn call(n: Node, cx: &Ctx, depth: usize) -> Option<Eval> {
    let f = text(field(n, "function")?, cx.src).trim_start_matches('\\').to_ascii_lowercase();
    let a = args(n);
    let ev = |i: usize| a.get(i).and_then(|x| eval_in(*x, cx, depth + 1));
    match f.as_str() {
        "dirname" => {
            let p = ev(0)?;
            let levels: usize = match a.len() {
                1 => 1,
                2 => ev(1)?.value.parse().ok().filter(|l| (1..=32).contains(l))?,
                _ => return None,
            };
            let mut v = p.value;
            for _ in 0..levels {
                v = dirname(&v);
            }
            Some(Eval { value: v, anchored: p.anchored })
        }
        "realpath" if a.len() == 1 => {
            let p = ev(0)?;
            Some(Eval { value: normalize(&p.value), anchored: p.anchored })
        }
        "rtrim" | "trim" if !a.is_empty() && a.len() <= 2 => {
            let p = ev(0)?;
            let chars: Vec<char> = match a.len() {
                2 => ev(1)?.value.chars().collect(),
                _ => vec![' ', '\t', '\n', '\r', '\0', '\x0B'],
            };
            // Une plage (`a..z`) : non suivie.
            if chars.windows(2).any(|w| w == ['.', '.']) {
                return None;
            }
            let v = if f == "rtrim" { p.value.trim_end_matches(chars.as_slice()).to_string() } else { p.value.trim_matches(chars.as_slice()).to_string() };
            Some(Eval { anchored: p.anchored && v.starts_with('/'), value: v })
        }
        "sprintf" if !a.is_empty() => {
            let fmt = ev(0)?;
            let vals: Vec<Eval> = (1..a.len()).map(ev).collect::<Option<_>>()?;
            let anchored = fmt.value.starts_with("%s") && vals.first().is_some_and(|v| v.anchored);
            let v = sprintf(&fmt.value, &vals.iter().map(|v| v.value.clone()).collect::<Vec<_>>())?;
            Some(Eval { anchored: anchored || v.starts_with('/'), value: v })
        }
        "implode" | "join" if a.len() == 2 => {
            let sep = ev(0)?;
            let arr = a[1];
            if arr.kind() != "array_creation_expression" {
                return None;
            }
            let mut parts = Vec::new();
            for e in named_children(arr) {
                if e.kind() != "array_element_initializer" || named_children(e).len() != 1 {
                    return None;
                }
                parts.push(eval_in(e.named_child(0)?, cx, depth + 1)?);
            }
            let anchored = parts.first().is_some_and(|p| p.anchored);
            let v = parts.iter().map(|p| p.value.as_str()).collect::<Vec<_>>().join(&sep.value);
            Some(Eval { anchored: anchored || v.starts_with('/'), value: v })
        }
        _ => None,
    }
}

/// La valeur d'une constante déclarée dans ce fichier (`define`, `const`), évaluée dans son
/// contexte (`__DIR__` est celui de ce fichier).
pub fn constant_value(root: Node, name: &str, cx: &Ctx) -> Option<Eval> {
    constant(root, name, cx, 0)
}

/// Évalue une expression (voir le module).
pub fn eval(n: Node, cx: &Ctx) -> Option<Eval> {
    eval_in(n, cx, 0)
}

/// Ce qui peut faire partie d'une expression de chemin (on remonte tant qu'on y est).
fn composable(n: Node, src: &[u8]) -> bool {
    match n.kind() {
        "string" | "encapsed_string" | "string_content" | "string_value" | "escape_sequence" | "parenthesized_expression" | "variable_name" | "name" | "qualified_name" | "integer" | "argument" | "arguments" => true,
        "binary_expression" => text(n, src).contains('.') && named_children(n).len() == 2 && (0..n.child_count() as u32).filter_map(|i| n.child(i)).any(|c| !c.is_named() && text(c, src) == "."),
        "function_call_expression" => field(n, "function").is_some_and(|f| matches!(text(f, src).trim_start_matches('\\').to_ascii_lowercase().as_str(), "dirname" | "realpath" | "rtrim" | "trim" | "sprintf" | "implode" | "join")),
        _ => false,
    }
}

/// Les instructions qui chargent un fichier.
pub fn is_include(kind: &str) -> bool {
    matches!(kind, "include_expression" | "include_once_expression" | "require_expression" | "require_once_expression")
}

/// Un chemin trouvé sous le curseur.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// L'expression évaluée (octets).
    pub range: Range<usize>,
    /// Le chemin, normalisé (absolu s'il est ancré).
    pub path: String,
    pub anchored: bool,
    /// L'argument d'un `require` / `include`.
    pub include: bool,
}

/// Le chemin calculé sous `byte` : l'expression la plus large qui le compose (survoler
/// `dirname`, `__DIR__` ou la chaîne donne le même résultat), ou une variable qui en contient
/// un. Rien si ce n'est pas un chemin (ni ancré, ni chargé par un `require`, sans `/`).
pub fn at(root: Node, byte: usize, cx: &Ctx) -> Option<Hit> {
    let mut n = root.descendant_for_byte_range(byte, byte)?;
    if !composable(n, cx.src) {
        return None;
    }
    while let Some(p) = n.parent() {
        if !composable(p, cx.src) {
            break;
        }
        n = p;
    }
    // L'enveloppe d'un argument : l'expression qu'il porte.
    while matches!(n.kind(), "argument" | "arguments") {
        n = n.named_child(0)?;
    }
    // L'expression de gauche d'une affectation n'est pas un chemin à calculer… sauf pour
    // montrer ce que la variable contient après coup.
    let include = n.parent().is_some_and(|p| is_include(p.kind()));
    let e = eval(n, cx)?;
    if e.value.is_empty() || (!e.anchored && !include) || !(e.value.contains('/') || include) {
        return None;
    }
    let path = if e.anchored { normalize(&e.value) } else { e.value.clone() };
    Some(Hit { range: n.byte_range(), path, anchored: e.anchored, include })
}

/// Le chemin d'un `require` / `include` qui part du fichier ; un chemin relatif se résout,
/// faute de mieux, depuis le dossier du fichier (c'est le dernier endroit où PHP le cherche).
pub fn resolved(hit: &Hit, file: &Path) -> PathBuf {
    if hit.anchored || hit.path.starts_with('/') {
        PathBuf::from(&hit.path)
    } else {
        PathBuf::from(normalize(&format!("{}/{}", file.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), hit.path)))
    }
}

/// Un `require` / `include` dont le chemin, entièrement calculé, ne mène à rien.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    /// L'expression du chemin (octets).
    pub range: Range<usize>,
    pub path: PathBuf,
    /// Le fichier trouvé ailleurs et l'expression qui y mène, depuis ce fichier.
    pub fix: Option<(PathBuf, String)>,
}

/// L'inclusion se fait sous condition d'existence (`if (file_exists($p)) require $p;`), ou
/// ses erreurs sont tues (`@include`) : un fichier absent y est prévu.
fn guarded(n: Node, src: &[u8]) -> bool {
    let mut cur = n;
    while let Some(p) = cur.parent() {
        match p.kind() {
            "error_suppression_expression" => return true,
            "if_statement" | "conditional_expression" | "binary_expression" | "while_statement" => {
                let t = text(p, src);
                let cond_end = field(p, "body").map_or(p.end_byte(), |b| b.start_byte());
                let cond = &t[..cond_end.saturating_sub(p.start_byte()).min(t.len())];
                if ["file_exists", "is_file", "is_readable", "stream_resolve_include_path"].iter().any(|f| cond.contains(f)) {
                    return true;
                }
            }
            "function_definition" | "method_declaration" | "program" => return false,
            _ => {}
        }
        cur = p;
    }
    false
}

/// Les `require` / `include` du fichier dont le chemin, ancré (`__DIR__`, `__FILE__`, absolu)
/// et entièrement calculé, ne mène à aucun fichier ; avec, si on la trouve, la correction.
/// `exists` : le fichier existe (le disque, ou un double dans les tests).
pub fn missing_includes(root: Node, cx: &Ctx, exists: &dyn Fn(&Path) -> bool) -> Vec<Missing> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if is_include(n.kind()) {
            if let Some(arg) = n.named_child(0)
                && let Some(e) = eval(arg, cx)
                && e.anchored
                && !guarded(n, cx.src)
            {
                let path = PathBuf::from(normalize(&e.value));
                if !exists(&path) {
                    let fix = suggest(cx.file, &path, exists);
                    out.push(Missing { range: arg.byte_range(), path, fix });
                }
            }
            continue;
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c));
    }
    out.sort_by_key(|m| m.range.start);
    out
}

/// L'expression PHP qui mène de `file` à `target` : `__DIR__ . '/x'` ou
/// `dirname(__DIR__, n) . '/x'` (le fichier dans un dossier parent ou à côté), sinon `None`.
pub fn expression_to(file: &Path, target: &Path) -> Option<String> {
    let dir = file.parent()?;
    let mut up = 0;
    let mut base = dir;
    loop {
        if let Ok(rest) = target.strip_prefix(base) {
            let rest = rest.to_string_lossy().replace('\\', "/");
            let quoted = format!("'/{}'", rest.replace('\'', "\\'"));
            return Some(match up {
                0 => format!("__DIR__ . {quoted}"),
                1 => format!("dirname(__DIR__) . {quoted}"),
                n => format!("dirname(__DIR__, {n}) . {quoted}"),
            });
        }
        base = base.parent()?;
        up += 1;
        if up > 32 {
            return None;
        }
    }
}

/// Le fichier visé, trouvé ailleurs : la fin la plus longue de son chemin (au moins le dossier
/// qui le contient et son nom, ou son seul nom si c'est la seule piste) cherchée dans le dossier
/// du fichier puis dans chacun de ses parents. Pour `vendor/autoload.php`, le `vendor-dir` d'un
/// composer.json rencontré en remontant compte aussi.
pub fn suggest(file: &Path, missing: &Path, exists: &dyn Fn(&Path) -> bool) -> Option<(PathBuf, String)> {
    let parts: Vec<String> = missing.components().filter_map(|c| match c {
        std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
        _ => None,
    }).collect();
    let dir = file.parent()?;
    let ancestors: Vec<&Path> = dir.ancestors().take(12).collect();
    let max = parts.len().min(5);
    for k in (1..=max).rev() {
        let tail: PathBuf = parts[parts.len() - k..].iter().collect();
        // Un nom seul (`config.php`) ne vaut que tout près : le dossier du fichier et ses deux
        // parents.
        let reach = if k == 1 { 3 } else { ancestors.len() };
        for base in ancestors.iter().take(reach) {
            let cand = base.join(&tail);
            if cand != missing && exists(&cand) {
                let expr = expression_to(file, &cand)?;
                return Some((cand, expr));
            }
        }
    }
    // Composer : le dossier vendor configuré ailleurs (`"config": {"vendor-dir": "lib"}`).
    if parts.last().is_some_and(|l| l == "autoload.php") {
        for base in &ancestors {
            let Ok(json) = std::fs::read_to_string(base.join("composer.json")) else { continue };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) else { continue };
            let vendor = v.pointer("/config/vendor-dir").and_then(|x| x.as_str()).unwrap_or("vendor");
            let cand = PathBuf::from(normalize(&base.join(vendor).join("autoload.php").to_string_lossy()));
            if cand != missing && exists(&cand) {
                let expr = expression_to(file, &cand)?;
                return Some((cand, expr));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> tree_sitter::Tree {
        let mut p = tree_sitter::Parser::new();
        p.set_language(&crate::syntax::php_language()).unwrap();
        p.parse(src, None).unwrap()
    }

    fn hit(src: &str, at_text: &str) -> Option<Hit> {
        let tree = parse(src);
        let none = |_: &str| None;
        let cx = Ctx { src: src.as_bytes(), file: Path::new("/p/app/public/index.php"), consts: &none };
        at(tree.root_node(), src.find(at_text).unwrap() + 1, &cx)
    }

    #[test]
    fn dirname_levels_and_concat() {
        let src = "<?php\n$dir = dirname(__DIR__, 2) . '/vendor/autoload.php';\n";
        let h = hit(src, "dirname").unwrap();
        assert_eq!(h.path, "/p/vendor/autoload.php");
        assert!(h.anchored && !h.include);
        // Même résultat sur `__DIR__` ou sur la chaîne.
        assert_eq!(hit(src, "__DIR__").unwrap().path, "/p/vendor/autoload.php");
        assert_eq!(hit(src, "/vendor").unwrap().path, "/p/vendor/autoload.php");
    }

    #[test]
    fn variables_constants_and_functions() {
        let src = "<?php\ndefine('ROOT', dirname(__DIR__));\n$base = ROOT . DIRECTORY_SEPARATOR;\n$base .= 'lib';\nrequire_once \"$base/x.php\";\ninclude sprintf('%s/conf/%s.php', ROOT, 'db');\nrequire implode('/', [__DIR__, '..', 'a.php']);\nrequire realpath(__DIR__ . '/../b.php');\n";
        assert_eq!(hit(src, "$base/x").unwrap().path, "/p/app/lib/x.php");
        assert_eq!(hit(src, "sprintf").unwrap().path, "/p/app/conf/db.php");
        assert_eq!(hit(src, "implode").unwrap().path, "/p/app/a.php");
        assert_eq!(hit(src, "realpath").unwrap().path, "/p/app/b.php");
        // Une variable survolée : ce qu'elle contient.
        assert_eq!(hit(src, "$base .=").unwrap().path, "/p/app");
    }

    #[test]
    fn unknown_parts_give_nothing() {
        assert_eq!(hit("<?php\nrequire $_SERVER['DOCUMENT_ROOT'] . '/x.php';\n", "/x.php"), None);
        assert_eq!(hit("<?php\n$a = 'hello world';\necho $a;\n", "hello"), None);
        assert_eq!(hit("<?php\n$p = 'a/b';\n", "a/b"), None);
        // Un include relatif : montré, non ancré.
        let h = hit("<?php\nrequire 'lib/x.php';\n", "lib").unwrap();
        assert!(h.include && !h.anchored);
        assert_eq!(resolved(&h, Path::new("/p/app/public/index.php")), PathBuf::from("/p/app/public/lib/x.php"));
    }

    #[test]
    fn missing_include_and_its_fix() {
        let src = "<?php\nrequire dirname(__DIR__, 3) . '/vendor/autoload.php';\nrequire __DIR__ . '/ok.php';\nif (file_exists(__DIR__ . '/opt.php')) { require __DIR__ . '/opt.php'; }\n@include __DIR__ . '/quiet.php';\nrequire $x . '/y.php';\n";
        let tree = parse(src);
        let none = |_: &str| None;
        let file = Path::new("/p/app/public/index.php");
        let cx = Ctx { src: src.as_bytes(), file, consts: &none };
        let disk = [PathBuf::from("/p/app/vendor/autoload.php"), PathBuf::from("/p/app/public/ok.php")];
        let exists = |p: &Path| disk.iter().any(|d| d == p);
        let m = missing_includes(tree.root_node(), &cx, &exists);
        assert_eq!(m.len(), 1, "{m:?}");
        assert_eq!(m[0].path, PathBuf::from("/vendor/autoload.php"));
        assert_eq!(m[0].fix, Some((PathBuf::from("/p/app/vendor/autoload.php"), "dirname(__DIR__) . '/vendor/autoload.php'".to_string())));
    }

    #[test]
    fn expressions_to_targets() {
        let f = Path::new("/p/a/b/f.php");
        assert_eq!(expression_to(f, Path::new("/p/a/b/x.php")).unwrap(), "__DIR__ . '/x.php'");
        assert_eq!(expression_to(f, Path::new("/p/vendor/autoload.php")).unwrap(), "dirname(__DIR__, 2) . '/vendor/autoload.php'");
        assert_eq!(normalize("/a/b/../c/./d/"), "/a/c/d");
        assert_eq!(dirname("/a/b/"), "/a");
        assert_eq!(dirname("/a"), "/");
    }
}
