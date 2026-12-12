//! Imports : ajouter celui d'un nom (PHP `use`, Python `from … import`, JS/TS `import { … }`)
//! à sa place dans l'ordre, et « Optimiser les imports » (Ctrl-Alt-O) : enlever ceux qui ne
//! servent pas, trier les autres.
//!
//! Prudence d'abord : un fichier qui a une erreur de syntaxe n'est pas touché ; en PHP, un nom
//! cité dans la phpdoc ou dans un attribut compte comme utilisé ; en Python, un nom écrit dans
//! une chaîne (annotations différées, `__all__`) aussi. Remplacements en octets, triés.

use std::collections::HashSet;
use std::ops::Range;

use tree_sitter::{Node, Parser, Tree};

use crate::Language;

pub type Edits = Vec<(Range<usize>, String)>;

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

fn parse(lang: Language, src: &str) -> Option<Tree> {
    let mut p = Parser::new();
    let l: tree_sitter::Language = match lang {
        Language::Php => tree_sitter_php::LANGUAGE_PHP.into(),
        Language::Python => tree_sitter_python::LANGUAGE.into(),
        Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        _ => return None,
    };
    p.set_language(&l).ok()?;
    p.parse(src, None)
}

/// La ligne entière d'un nœud, fin de ligne comprise (pour supprimer une instruction).
fn whole_lines(src: &[u8], r: Range<usize>) -> Range<usize> {
    let start = src[..r.start].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let only_ws_before = src[start..r.start].iter().all(|b| b.is_ascii_whitespace());
    let mut end = r.end;
    while end < src.len() && (src[end] == b' ' || src[end] == b'\t') {
        end += 1;
    }
    let only_ws_after = end >= src.len() || src[end] == b'\n' || src[end] == b'\r';
    if only_ws_before && only_ws_after {
        if end < src.len() && src[end] == b'\r' {
            end += 1;
        }
        if end < src.len() && src[end] == b'\n' {
            end += 1;
        }
        start..end
    } else {
        r
    }
}

/// Les lignes d'un bloc supprimé, et une ligne vide en trop s'il était entre deux.
fn removed_block(src: &[u8], r: Range<usize>) -> Range<usize> {
    let mut r = whole_lines(src, r);
    let blank_before = src[..r.start].ends_with(b"\n\n") || r.start == 0;
    if blank_before && src[r.end..].starts_with(b"\n") {
        r.end += 1;
    }
    r
}

fn line_ending(src: &str) -> &'static str {
    if src.contains("\r\n") { "\r\n" } else { "\n" }
}

// ================================================================ PHP

#[derive(Clone, Debug, PartialEq)]
struct PhpClause {
    fqn: String,
    alias: Option<String>,
    /// "", "function " ou "const ".
    kind: &'static str,
}

impl PhpClause {
    fn local(&self) -> &str {
        self.alias.as_deref().unwrap_or_else(|| self.fqn.rsplit('\\').next().unwrap_or(&self.fqn))
    }
    fn render(&self) -> String {
        match &self.alias {
            Some(a) if a != self.fqn.rsplit('\\').next().unwrap_or("") => format!("use {}{} as {a};", self.kind, self.fqn),
            _ => format!("use {}{};", self.kind, self.fqn),
        }
    }
}

struct PhpUse<'t> {
    node: Node<'t>,
    clauses: Vec<PhpClause>,
}

fn php_uses<'t>(scope: Node<'t>, src: &[u8]) -> Vec<PhpUse<'t>> {
    let mut out = Vec::new();
    let mut c = scope.walk();
    for n in scope.named_children(&mut c) {
        if n.kind() != "namespace_use_declaration" {
            continue;
        }
        let mut kind = "";
        let mut prefix = String::new();
        let mut clauses = Vec::new();
        let mut cc = n.walk();
        for ch in n.children(&mut cc) {
            match ch.kind() {
                "function" => kind = "function ",
                "const" => kind = "const ",
                "namespace_name" | "qualified_name" | "name" => prefix = text(ch, src).trim_start_matches('\\').to_string(),
                "namespace_use_clause" => clauses.push(ch),
                "namespace_use_group" => {
                    let mut gc = ch.walk();
                    clauses.extend(ch.named_children(&mut gc).filter(|x| x.kind() == "namespace_use_clause"));
                }
                _ => {}
            }
        }
        let mut list = Vec::new();
        for cl in clauses {
            let mut k = kind;
            let mut kc = cl.walk();
            for x in cl.children(&mut kc) {
                match x.kind() {
                    "function" => k = "function ",
                    "const" => k = "const ",
                    _ => {}
                }
            }
            let alias = cl.child_by_field_name("alias");
            let mut kc = cl.walk();
            let Some(name) = cl.named_children(&mut kc).find(|x| matches!(x.kind(), "qualified_name" | "name") && Some(*x) != alias) else { continue };
            let raw = text(name, src).trim_start_matches('\\');
            let fqn = if prefix.is_empty() { raw.to_string() } else { format!("{prefix}\\{raw}") };
            list.push(PhpClause { fqn, alias: alias.map(|a| text(a, src).to_string()), kind: k });
        }
        out.push(PhpUse { node: n, clauses: list });
    }
    out
}

/// Là où vivent les `use` : le corps d'un `namespace X { }`, sinon le fichier.
fn php_scope<'t>(root: Node<'t>) -> (Node<'t>, Option<Node<'t>>) {
    let mut c = root.walk();
    let ns = root.named_children(&mut c).find(|n| n.kind() == "namespace_definition");
    match ns.and_then(|n| n.child_by_field_name("body")) {
        Some(body) => (body, ns),
        None => (root, ns),
    }
}

fn php_namespace(root: Node, src: &[u8]) -> String {
    let mut c = root.walk();
    root.named_children(&mut c).find(|n| n.kind() == "namespace_definition").and_then(|n| n.child_by_field_name("name")).map(|n| text(n, src).to_string()).unwrap_or_default()
}

/// Faut-il un `use` pour écrire `fqn` par son nom court dans ce fichier ?
pub fn php_needs_use(src: &str, fqn: &str) -> bool {
    let fqn = fqn.trim_start_matches('\\');
    let Some(tree) = parse(Language::Php, src) else { return false };
    let root = tree.root_node();
    let ns = php_namespace(root, src.as_bytes());
    let class_ns = fqn.rsplit_once('\\').map_or("", |(n, _)| n);
    if class_ns.eq_ignore_ascii_case(&ns) {
        return false;
    }
    let (scope, _) = php_scope(root);
    let uses = php_uses(scope, src.as_bytes());
    !uses.iter().flat_map(|u| u.clauses.iter()).any(|c| c.kind.is_empty() && c.fqn.eq_ignore_ascii_case(fqn))
}

/// Le `use` d'une classe (ou fonction, `kind` = "function "), à sa place alphabétique.
/// `None` : déjà importé, inutile (même espace de noms), ou nom court déjà pris.
pub fn php_add_use(src: &str, fqn: &str, kind: &str) -> Option<(Range<usize>, String)> {
    let fqn = fqn.trim_start_matches('\\');
    let tree = parse(Language::Php, src)?;
    let root = tree.root_node();
    let b = src.as_bytes();
    let ns = php_namespace(root, b);
    let class_ns = fqn.rsplit_once('\\').map_or("", |(n, _)| n);
    if kind.is_empty() && class_ns.eq_ignore_ascii_case(&ns) {
        return None;
    }
    let (scope, ns_node) = php_scope(root);
    let uses = php_uses(scope, b);
    let short = fqn.rsplit('\\').next().unwrap_or(fqn);
    for c in uses.iter().flat_map(|u| u.clauses.iter()) {
        if c.kind.trim() == kind.trim() && (c.fqn.eq_ignore_ascii_case(fqn) || c.local().eq_ignore_ascii_case(short)) {
            return None;
        }
    }
    let kind: &'static str = match kind.trim() {
        "function" => "function ",
        "const" => "const ",
        _ => "",
    };
    let line = PhpClause { fqn: fqn.to_string(), alias: None, kind }.render();
    let nl = line_ending(src);
    let sort_key = |k: &str, f: &str| (match k.trim() { "" => 0, "function" => 1, _ => 2 }, f.to_ascii_lowercase());
    let mine = sort_key(kind, fqn);
    if !uses.is_empty() {
        // Avant le premier `use` qui vient après dans l'ordre, sinon après le dernier.
        for u in &uses {
            let first = u.clauses.first().map(|c| sort_key(c.kind, &c.fqn));
            if first.is_some_and(|f| f > mine) {
                let at = whole_lines(b, u.node.byte_range()).start;
                let indent: String = src[at..u.node.start_byte()].to_string();
                return Some((at..at, format!("{indent}{line}{nl}")));
            }
        }
        let last = uses.last()?.node;
        let at = last.end_byte();
        let lstart = src[..last.start_byte()].rfind('\n').map_or(0, |i| i + 1);
        let indent: String = src[lstart..last.start_byte()].chars().take_while(|c| c.is_whitespace()).collect();
        return Some((at..at, format!("{nl}{indent}{line}")));
    }
    // Pas encore de `use` : après le `namespace X;`, sinon après `<?php` (et `declare`).
    if let Some(nsn) = ns_node
        && nsn.child_by_field_name("body").is_none()
    {
        let at = nsn.end_byte();
        return Some((at..at, format!("{nl}{nl}{line}")));
    }
    if let Some(nsn) = ns_node
        && let Some(body) = nsn.child_by_field_name("body")
    {
        let at = body.start_byte() + 1;
        return Some((at..at, format!("{nl}    {line}")));
    }
    let mut c = root.walk();
    let mut after = None;
    for n in root.children(&mut c) {
        match n.kind() {
            "php_tag" => after = Some(n.end_byte()),
            "declare_statement" => after = Some(n.end_byte()),
            "comment" if after.is_some() && text(n, b).starts_with("/**") && n.start_position().row <= 3 => after = Some(n.end_byte()),
            "text" => {}
            _ => break,
        }
    }
    let at = after?;
    Some((at..at, format!("{nl}{nl}{line}")))
}

/// Les noms utilisés par le code PHP hors des `use` : premiers segments des noms, noms des
/// fonctions appelées, mots de la phpdoc et des attributs.
fn php_used_names(root: Node, src: &[u8]) -> HashSet<String> {
    let mut used = HashSet::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "namespace_use_declaration" => continue,
            "namespace_definition" => {
                if let Some(b) = n.child_by_field_name("body") {
                    stack.push(b);
                } else {
                    let mut c = n.walk();
                    stack.extend(n.named_children(&mut c).filter(|x| x.kind() != "namespace_name"));
                }
                continue;
            }
            "qualified_name" => {
                let t = text(n, src);
                if !t.starts_with('\\') {
                    used.insert(t.split('\\').next().unwrap_or("").to_ascii_lowercase());
                }
                continue;
            }
            "name" => {
                used.insert(text(n, src).to_ascii_lowercase());
                continue;
            }
            "comment" => {
                let t = text(n, src);
                if t.starts_with("/**") || t.contains('@') {
                    for w in t.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '\\')) {
                        if let Some(first) = w.trim_start_matches('\\').split('\\').next().filter(|f| !f.is_empty()) {
                            used.insert(first.to_ascii_lowercase());
                        }
                    }
                }
                continue;
            }
            // `'App\Model\User'` ou `"User::class"` dans une chaîne : pas une référence pour
            // PHP, mais on ne prend pas le risque d'enlever un import cité ainsi.
            "string" | "encapsed_string" => {
                let t = text(n, src);
                if t.len() < 200 {
                    for w in t.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '\\')) {
                        if w.contains('\\') || w.chars().next().is_some_and(|c| c.is_uppercase()) {
                            if let Some(first) = w.trim_start_matches('\\').split('\\').next().filter(|f| !f.is_empty()) {
                                used.insert(first.to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        let mut c = n.walk();
        stack.extend(n.children(&mut c));
    }
    used
}

fn optimize_php(src: &str, tree: &Tree) -> Result<Edits, &'static str> {
    let root = tree.root_node();
    let b = src.as_bytes();
    let mut c = root.walk();
    if root.named_children(&mut c).filter(|n| n.kind() == "namespace_definition").count() > 1 {
        return Err("Plusieurs espaces de noms dans le fichier : imports laissés tels quels");
    }
    let (scope, _) = php_scope(root);
    let uses = php_uses(scope, b);
    if uses.is_empty() {
        return Ok(Vec::new());
    }
    let used = php_used_names(root, b);
    let keep = |c: &PhpClause| used.contains(&c.local().to_ascii_lowercase());
    // Les `use` forment-ils un seul bloc (rien d'autre que des blancs entre eux) ?
    let contiguous = uses.windows(2).all(|w| src[w[0].node.end_byte()..w[1].node.start_byte()].trim().is_empty());
    let nl = line_ending(src);
    if contiguous {
        let mut kept: Vec<PhpClause> = uses.iter().flat_map(|u| u.clauses.iter()).filter(|c| keep(c)).cloned().collect();
        kept.sort_by_key(|c| (match c.kind { "" => 0, "function " => 1, _ => 2 }, c.fqn.to_ascii_lowercase()));
        kept.dedup();
        let first = uses[0].node;
        let last = uses[uses.len() - 1].node;
        let lstart = src[..first.start_byte()].rfind('\n').map_or(0, |i| i + 1);
        let indent: String = src[lstart..first.start_byte()].chars().take_while(|c| c.is_whitespace()).collect();
        let lines: Vec<String> = kept.iter().map(|c| c.render()).collect();
        let new = lines.join(&format!("{nl}{indent}"));
        let range = if kept.is_empty() { whole_lines(b, first.start_byte()..last.end_byte()) } else { first.start_byte()..last.end_byte() };
        let old = &src[range.clone()];
        if old == new {
            return Ok(Vec::new());
        }
        // Une ligne vide qui suivait le bloc supprimé ne reste pas en double.
        let mut range = range;
        if kept.is_empty() && src[range.end..].starts_with(nl) && src[..range.start].ends_with(&format!("{nl}{nl}")) {
            range.end += nl.len();
        }
        return Ok(vec![(range, new)]);
    }
    // Sinon : seulement enlever ce qui ne sert pas, sans déplacer.
    let mut edits = Vec::new();
    for u in &uses {
        let kept: Vec<&PhpClause> = u.clauses.iter().filter(|c| keep(c)).collect();
        if kept.len() == u.clauses.len() {
            continue;
        }
        if kept.is_empty() {
            edits.push((whole_lines(b, u.node.byte_range()), String::new()));
        } else {
            let lines: Vec<String> = kept.iter().map(|c| c.render()).collect();
            edits.push((u.node.byte_range(), lines.join(" ")));
        }
    }
    Ok(edits)
}

// ================================================================ Python

#[derive(Clone, Debug, PartialEq)]
enum PyImport {
    /// `import a.b as c`
    Module { module: String, alias: Option<String> },
    /// `from m import a as b, c`
    From { module: String, names: Vec<(String, Option<String>)> },
    /// À garder tel quel (`__future__`, `*`).
    Keep(String),
}

impl PyImport {
    fn sort_key(&self) -> (u8, String) {
        match self {
            PyImport::Keep(t) => (0, t.to_ascii_lowercase()),
            PyImport::Module { module, .. } => (1, module.to_ascii_lowercase()),
            PyImport::From { module, .. } => (2, module.to_ascii_lowercase()),
        }
    }
    fn render(&self) -> String {
        match self {
            PyImport::Keep(t) => t.clone(),
            PyImport::Module { module, alias: Some(a) } => format!("import {module} as {a}"),
            PyImport::Module { module, alias: None } => format!("import {module}"),
            PyImport::From { module, names } => {
                let list: Vec<String> = names.iter().map(|(n, a)| a.as_ref().map_or(n.clone(), |a| format!("{n} as {a}"))).collect();
                let line = format!("from {module} import {}", list.join(", "));
                if line.len() > 100 { format!("from {module} import (\n    {},\n)", list.join(",\n    ")) } else { line }
            }
        }
    }
}

/// Les imports d'une instruction (une instruction `import a, b` en donne deux).
fn py_parse_stmt(n: Node, src: &[u8]) -> Vec<PyImport> {
    let mut out = Vec::new();
    match n.kind() {
        "import_statement" => {
            let mut c = n.walk();
            for ch in n.children_by_field_name("name", &mut c) {
                match ch.kind() {
                    "aliased_import" => out.push(PyImport::Module {
                        module: ch.child_by_field_name("name").map(|x| text(x, src).to_string()).unwrap_or_default(),
                        alias: ch.child_by_field_name("alias").map(|x| text(x, src).to_string()),
                    }),
                    _ => out.push(PyImport::Module { module: text(ch, src).to_string(), alias: None }),
                }
            }
        }
        "import_from_statement" => {
            let module = n.child_by_field_name("module_name").map(|x| text(x, src).to_string()).unwrap_or_default();
            let mut c = n.walk();
            if n.named_children(&mut c).any(|x| x.kind() == "wildcard_import") {
                return vec![PyImport::Keep(text(n, src).to_string())];
            }
            let mut names = Vec::new();
            let mut c = n.walk();
            for ch in n.children_by_field_name("name", &mut c) {
                match ch.kind() {
                    "aliased_import" => names.push((ch.child_by_field_name("name").map(|x| text(x, src).to_string()).unwrap_or_default(), ch.child_by_field_name("alias").map(|x| text(x, src).to_string()))),
                    _ => names.push((text(ch, src).to_string(), None)),
                }
            }
            out.push(PyImport::From { module, names });
        }
        _ => out.push(PyImport::Keep(text(n, src).to_string())),
    }
    out
}

fn py_used_names(root: Node, src: &[u8]) -> HashSet<String> {
    let mut used = HashSet::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "import_statement" | "import_from_statement" | "future_import_statement" => continue,
            "identifier" => {
                used.insert(text(n, src).to_string());
                continue;
            }
            "string" => {
                for w in text(n, src).split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                    if !w.is_empty() {
                        used.insert(w.to_string());
                    }
                }
            }
            _ => {}
        }
        let mut c = n.walk();
        stack.extend(n.children(&mut c));
    }
    used
}

/// Groupes d'instructions d'import consécutives au niveau du module (une ligne vide sépare
/// deux groupes).
fn import_groups<'t>(root: Node<'t>, src: &[u8], is_import: impl Fn(Node) -> bool) -> Vec<Vec<Node<'t>>> {
    let mut groups: Vec<Vec<Node<'t>>> = Vec::new();
    let mut cur: Vec<Node<'t>> = Vec::new();
    let mut c = root.walk();
    for n in root.named_children(&mut c) {
        if is_import(n) {
            if let Some(prev) = cur.last() {
                let between = &src[prev.end_byte()..n.start_byte()];
                if between.iter().filter(|&&b| b == b'\n').count() > 1 || !between.iter().all(|b| b.is_ascii_whitespace() || *b == b';') {
                    groups.push(std::mem::take(&mut cur));
                }
            }
            cur.push(n);
        } else if !cur.is_empty() {
            groups.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    groups
}

fn optimize_python(src: &str, tree: &Tree, remove: bool) -> Edits {
    let root = tree.root_node();
    let b = src.as_bytes();
    let used = py_used_names(root, b);
    let nl = line_ending(src);
    let mut edits = Vec::new();
    for group in import_groups(root, b, |n| matches!(n.kind(), "import_statement" | "import_from_statement" | "future_import_statement")) {
        let mut items: Vec<PyImport> = Vec::new();
        for n in &group {
            for imp in py_parse_stmt(*n, b) {
                let imp = match imp {
                    PyImport::Module { module, alias } if remove => {
                        let bound = alias.clone().unwrap_or_else(|| module.split('.').next().unwrap_or("").to_string());
                        if !used.contains(&bound) {
                            continue;
                        }
                        PyImport::Module { module, alias }
                    }
                    PyImport::From { module, names } if remove => {
                        let names: Vec<(String, Option<String>)> = names.into_iter().filter(|(n, a)| used.contains(a.as_deref().unwrap_or(n))).collect();
                        if names.is_empty() {
                            continue;
                        }
                        PyImport::From { module, names }
                    }
                    other => other,
                };
                items.push(imp);
            }
        }
        // Mêmes modules réunis, noms triés.
        let mut merged: Vec<PyImport> = Vec::new();
        for it in items {
            if let PyImport::From { module, names } = &it
                && let Some(PyImport::From { names: existing, .. }) = merged.iter_mut().find(|m| matches!(m, PyImport::From { module: m2, .. } if m2 == module))
            {
                for n in names {
                    if !existing.contains(n) {
                        existing.push(n.clone());
                    }
                }
                continue;
            }
            if !merged.contains(&it) {
                merged.push(it);
            }
        }
        for m in &mut merged {
            if let PyImport::From { names, .. } = m {
                names.sort_by_key(|(n, _)| n.to_ascii_lowercase());
            }
        }
        merged.sort_by_key(|m| m.sort_key());
        let range = group[0].start_byte()..group[group.len() - 1].end_byte();
        let new = merged.iter().map(|m| m.render()).collect::<Vec<_>>().join(nl);
        if new != src[range.clone()] {
            let range = if new.is_empty() { removed_block(b, range) } else { range };
            edits.push((range, new));
        }
    }
    edits
}

/// Ajoute `from module import name` (ou l'ajoute à l'import existant du module).
pub fn py_add_import(src: &str, module: &str, name: &str) -> Option<(Range<usize>, String)> {
    let tree = parse(Language::Python, src)?;
    let root = tree.root_node();
    let b = src.as_bytes();
    let nl = line_ending(src);
    let mut c = root.walk();
    let stmts: Vec<Node> = root.named_children(&mut c).filter(|n| matches!(n.kind(), "import_statement" | "import_from_statement" | "future_import_statement")).collect();
    for n in &stmts {
        for imp in py_parse_stmt(*n, b) {
            match imp {
                PyImport::From { module: m, mut names } if m == module => {
                    if names.iter().any(|(x, a)| a.as_deref().unwrap_or(x) == name) {
                        return None;
                    }
                    names.push((name.to_string(), None));
                    names.sort_by_key(|(n, _)| n.to_ascii_lowercase());
                    return Some((n.byte_range(), PyImport::From { module: m, names }.render()));
                }
                PyImport::Module { module: m, alias: None } if m == name => return None,
                _ => {}
            }
        }
    }
    let line = PyImport::From { module: module.to_string(), names: vec![(name.to_string(), None)] }.render();
    let key = (2u8, module.to_ascii_lowercase());
    // Dans le premier groupe, à sa place.
    if let Some(group) = import_groups(root, b, |n| matches!(n.kind(), "import_statement" | "import_from_statement" | "future_import_statement")).into_iter().next() {
        for n in &group {
            let k = py_parse_stmt(*n, b).first().map(|i| i.sort_key());
            if k.is_some_and(|k| k > key) {
                let at = n.start_byte();
                return Some((at..at, format!("{line}{nl}")));
            }
        }
        let at = group.last()?.end_byte();
        return Some((at..at, format!("{nl}{line}")));
    }
    // Aucun import : après la docstring du module et les commentaires de tête.
    let mut at = 0;
    let mut c = root.walk();
    for n in root.children(&mut c) {
        let docstring = n.kind() == "expression_statement" && n.named_child(0).is_some_and(|s| s.kind() == "string");
        if n.kind() == "comment" || (docstring && at == 0) {
            at = n.end_byte();
            continue;
        }
        break;
    }
    if at == 0 {
        Some((0..0, format!("{line}{nl}{nl}")))
    } else {
        Some((at..at, format!("{nl}{nl}{line}")))
    }
}

// ================================================================ JavaScript / TypeScript

#[derive(Clone, Debug, PartialEq)]
struct JsImport {
    type_only: bool,
    default: Option<String>,
    namespace: Option<String>,
    named: Vec<(String, Option<String>)>,
    source: String,
    /// Guillemet d'origine.
    quote: char,
    semi: bool,
    /// `import './x.css'` : effet de bord, toujours gardé.
    side_effect: bool,
}

impl JsImport {
    fn render(&self) -> String {
        let q = self.quote;
        let semi = if self.semi { ";" } else { "" };
        if self.side_effect {
            return format!("import {q}{}{q}{semi}", self.source);
        }
        let mut parts = Vec::new();
        if let Some(d) = &self.default {
            parts.push(d.clone());
        }
        if let Some(n) = &self.namespace {
            parts.push(format!("* as {n}"));
        }
        if !self.named.is_empty() {
            let list: Vec<String> = self.named.iter().map(|(n, a)| a.as_ref().map_or(n.clone(), |a| format!("{n} as {a}"))).collect();
            parts.push(format!("{{ {} }}", list.join(", ")));
        }
        format!("import {}{} from {q}{}{q}{semi}", if self.type_only { "type " } else { "" }, parts.join(", "), self.source)
    }
}

fn js_parse(n: Node, src: &[u8]) -> Option<JsImport> {
    let source = n.child_by_field_name("source")?;
    let raw = text(source, src);
    let quote = raw.chars().next().unwrap_or('\'');
    let mut imp = JsImport {
        type_only: false,
        default: None,
        namespace: None,
        named: Vec::new(),
        source: raw.trim_matches(|c| c == '\'' || c == '"').to_string(),
        quote,
        semi: text(n, src).trim_end().ends_with(';'),
        side_effect: true,
    };
    let mut c = n.walk();
    for ch in n.children(&mut c) {
        match ch.kind() {
            "type" => imp.type_only = true,
            "import_clause" => {
                imp.side_effect = false;
                let mut cc = ch.walk();
                for x in ch.named_children(&mut cc) {
                    match x.kind() {
                        "identifier" => imp.default = Some(text(x, src).to_string()),
                        "namespace_import" => imp.namespace = x.named_child(0).map(|i| text(i, src).to_string()),
                        "named_imports" => {
                            let mut sc = x.walk();
                            for s in x.named_children(&mut sc).filter(|s| s.kind() == "import_specifier") {
                                let name = s.child_by_field_name("name").map(|v| text(v, src).to_string()).unwrap_or_default();
                                let alias = s.child_by_field_name("alias").map(|v| text(v, src).to_string());
                                imp.named.push((name, alias));
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    // `import type X from` : le mot `type` n'est pas toujours un nœud à part.
    if !imp.type_only && text(n, src).trim_start().starts_with("import type ") {
        imp.type_only = true;
    }
    Some(imp)
}

fn js_used_names(root: Node, src: &[u8]) -> HashSet<String> {
    let mut used = HashSet::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        match n.kind() {
            "import_statement" => continue,
            "identifier" | "type_identifier" | "shorthand_property_identifier" | "jsx_identifier" => {
                used.insert(text(n, src).to_string());
                continue;
            }
            _ => {}
        }
        let mut c = n.walk();
        stack.extend(n.children(&mut c));
    }
    used
}

fn optimize_js(src: &str, tree: &Tree) -> Edits {
    let root = tree.root_node();
    let b = src.as_bytes();
    let used = js_used_names(root, b);
    let nl = line_ending(src);
    let mut edits = Vec::new();
    for group in import_groups(root, b, |n| n.kind() == "import_statement") {
        let mut items: Vec<JsImport> = Vec::new();
        let mut unknown = false;
        for n in &group {
            let Some(mut imp) = js_parse(*n, b) else {
                unknown = true;
                break;
            };
            if !imp.side_effect {
                imp.default = imp.default.filter(|d| used.contains(d));
                imp.namespace = imp.namespace.filter(|d| used.contains(d));
                imp.named.retain(|(n, a)| used.contains(a.as_deref().unwrap_or(n)));
                imp.named.sort_by_key(|(n, _)| n.to_ascii_lowercase());
                if imp.default.is_none() && imp.namespace.is_none() && imp.named.is_empty() {
                    continue;
                }
            }
            items.push(imp);
        }
        if unknown {
            continue;
        }
        // Les effets de bord gardent leur place relative : un groupe qui en a n'est pas trié.
        if !items.iter().any(|i| i.side_effect) {
            items.sort_by_key(|i| (i.source.starts_with('.'), i.source.to_ascii_lowercase()));
        }
        let range = group[0].start_byte()..group[group.len() - 1].end_byte();
        let new = items.iter().map(|i| i.render()).collect::<Vec<_>>().join(nl);
        if new != src[range.clone()] {
            let range = if new.is_empty() { removed_block(b, range) } else { range };
            edits.push((range, new));
        }
    }
    edits
}

/// Ajoute `import { name } from 'source'` (ou le nom à l'import existant de la source).
pub fn js_add_import(lang: Language, src: &str, source: &str, name: &str, default: bool) -> Option<(Range<usize>, String)> {
    let tree = parse(lang, src)?;
    let root = tree.root_node();
    let b = src.as_bytes();
    let nl = line_ending(src);
    let mut c = root.walk();
    let stmts: Vec<Node> = root.named_children(&mut c).filter(|n| n.kind() == "import_statement").collect();
    for n in &stmts {
        let Some(mut imp) = js_parse(*n, b) else { continue };
        if imp.source != source || imp.side_effect || imp.type_only {
            continue;
        }
        if imp.default.as_deref() == Some(name) || imp.named.iter().any(|(x, a)| a.as_deref().unwrap_or(x) == name) {
            return None;
        }
        if default {
            if imp.default.is_some() {
                continue;
            }
            imp.default = Some(name.to_string());
        } else {
            if imp.namespace.is_some() {
                continue;
            }
            imp.named.push((name.to_string(), None));
            imp.named.sort_by_key(|(n, _)| n.to_ascii_lowercase());
        }
        return Some((n.byte_range(), imp.render()));
    }
    let quote = stmts.first().and_then(|n| js_parse(*n, b)).map_or('\'', |i| i.quote);
    let semi = stmts.first().and_then(|n| js_parse(*n, b)).is_none_or(|i| i.semi);
    let imp = JsImport {
        type_only: false,
        default: default.then(|| name.to_string()),
        namespace: None,
        named: if default { Vec::new() } else { vec![(name.to_string(), None)] },
        source: source.to_string(),
        quote,
        semi,
        side_effect: false,
    };
    let line = imp.render();
    match stmts.last() {
        Some(last) => {
            let at = last.end_byte();
            Some((at..at, format!("{nl}{line}")))
        }
        None => {
            // Après un éventuel « use strict » ou commentaire d'en-tête.
            let mut at = 0;
            let mut c = root.walk();
            for n in root.children(&mut c) {
                if n.kind() == "comment" || n.kind() == "hash_bang_line" || (n.kind() == "expression_statement" && text(n, b).contains("use strict")) {
                    at = n.end_byte();
                    continue;
                }
                break;
            }
            if at == 0 { Some((0..0, format!("{line}{nl}{nl}"))) } else { Some((at..at, format!("{nl}{line}"))) }
        }
    }
}

// ================================================================ commun

/// Optimiser les imports : remplacements à faire, ou la raison du refus (texte à traduire).
/// `remove` : enlever ceux qui ne servent pas (faux pour un `__init__.py`, qui ré-exporte).
pub fn optimize(lang: Language, src: &str, remove: bool) -> Result<Edits, &'static str> {
    let tree = parse(lang, src).ok_or("Langage sans imports à optimiser")?;
    if tree.root_node().has_error() {
        return Err("Le fichier a des erreurs de syntaxe : imports laissés tels quels");
    }
    match lang {
        Language::Php => optimize_php(src, &tree),
        Language::Python => Ok(optimize_python(src, &tree, remove)),
        Language::JavaScript | Language::TypeScript | Language::Tsx => Ok(optimize_js(src, &tree)),
        _ => Err("Langage sans imports à optimiser"),
    }
}

/// Le nom de classe PHP sous le curseur (octet `pos`), s'il est écrit court (sans `\`) à une
/// place de classe : `new X`, `X::`, type, `instanceof`, `catch`, `extends`, attribut.
pub fn php_class_name_at(src: &str, pos: usize) -> Option<(Range<usize>, String)> {
    let tree = parse(Language::Php, src)?;
    php_class_name_at_in(tree.root_node(), src, pos)
}

/// [`php_class_name_at`] sur un arbre déjà analysé (celui du document : pas de nouvelle analyse).
pub fn php_class_name_at_in(root: tree_sitter::Node, src: &str, pos: usize) -> Option<(Range<usize>, String)> {
    let at = |p: usize| root.descendant_for_byte_range(p, p);
    let n = at(pos).filter(|n| n.kind() == "name").or_else(|| at(pos.saturating_sub(1)).filter(|n| n.kind() == "name"))?;
    let parent = n.parent()?;
    let ok = match parent.kind() {
        "named_type" | "object_creation_expression" | "base_clause" | "class_interface_clause" | "attribute" | "use_declaration" => true,
        "scoped_call_expression" | "class_constant_access_expression" | "scoped_property_access_expression" => parent.named_child(0).is_some_and(|f| f.id() == n.id()),
        "binary_expression" => parent.child_by_field_name("right").is_some_and(|r| r.id() == n.id()),
        "type_list" | "catch_clause" => true,
        _ => false,
    };
    let t = text(n, src.as_bytes());
    if !ok || crate::phptypes::is_primitive(t) {
        return None;
    }
    Some((n.byte_range(), t.to_string()))
}

/// Les noms de classes déjà connus du fichier PHP sans import : déclarés ici ou importés.
pub fn php_local_names(src: &str) -> HashSet<String> {
    match parse(Language::Php, src) {
        Some(tree) => php_local_names_in(tree.root_node(), src),
        None => HashSet::new(),
    }
}

/// [`php_local_names`] sur un arbre déjà analysé.
pub fn php_local_names_in(root: tree_sitter::Node, src: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let (scope, _) = php_scope(root);
    for c in php_uses(scope, src.as_bytes()).iter().flat_map(|u| u.clauses.iter()) {
        out.insert(c.local().to_ascii_lowercase());
    }
    let types = crate::phptypes::extract(root, src.as_bytes());
    for c in types.classes {
        out.insert(c.name.to_ascii_lowercase());
    }
    out
}

/// Les `use` de classes d'un fichier PHP : (nom local, nom complet).
pub fn php_class_imports(src: &str) -> Vec<(String, String)> {
    let Some(tree) = parse(Language::Php, src) else { return Vec::new() };
    let (scope, _) = php_scope(tree.root_node());
    php_uses(scope, src.as_bytes()).into_iter().flat_map(|u| u.clauses).filter(|c| c.kind.is_empty()).map(|c| (c.local().to_string(), c.fqn.clone())).collect()
}

/// L'espace de noms d'un fichier PHP.
pub fn php_file_namespace(src: &str) -> String {
    parse(Language::Php, src).map(|t| php_namespace(t.root_node(), src.as_bytes())).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(src: &str, mut edits: Edits) -> String {
        edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
        let mut s = src.to_string();
        for (r, t) in edits {
            s.replace_range(r, &t);
        }
        s
    }

    #[test]
    fn php_adds_use_in_order() {
        let src = "<?php\nnamespace App;\n\nuse Mpdf\\Mpdf;\nuse Zeta\\Z;\n\nclass A {}\n";
        let (r, t) = php_add_use(src, "PHPMailer\\PHPMailer\\PHPMailer", "").unwrap();
        assert_eq!(apply(src, vec![(r, t)]), "<?php\nnamespace App;\n\nuse Mpdf\\Mpdf;\nuse PHPMailer\\PHPMailer\\PHPMailer;\nuse Zeta\\Z;\n\nclass A {}\n");
        assert!(php_add_use(src, "Mpdf\\Mpdf", "").is_none(), "déjà importé");
        assert!(php_add_use(src, "App\\Other", "").is_none(), "même espace de noms");
        let src = "<?php\n\nclass invoice extends form {}\n";
        let (r, t) = php_add_use(src, "Aws\\S3\\S3Client", "").unwrap();
        assert_eq!(apply(src, vec![(r, t)]), "<?php\n\nuse Aws\\S3\\S3Client;\n\nclass invoice extends form {}\n");
        let src = "<?php\nnamespace App\\Http;\n\nclass C {}\n";
        let (r, t) = php_add_use(src, "DateTime", "").unwrap();
        assert_eq!(apply(src, vec![(r, t)]), "<?php\nnamespace App\\Http;\n\nuse DateTime;\n\nclass C {}\n");
    }

    #[test]
    fn php_optimize_keeps_phpdoc_and_attributes() {
        // Extrait anonymisé de crmchelly (classes/invoice.php) : Mpdf sert, FontVariables non.
        let src = "<?php\n\nuse Mpdf\\Mpdf;\nuse Mpdf\\Config\\ConfigVariables;\nuse Mpdf\\Config\\FontVariables;\nuse App\\Attr\\Route;\nuse App\\Dto\\Line;\nuse Some\\Unused;\n\n#[Route('/x')]\nclass invoice extends form {\n    /** @var Line[] */\n    private array $lines = [];\n    function pdf() { $c = (new ConfigVariables())->getDefaults(); return new Mpdf($c); }\n}\n";
        let out = apply(src, optimize(Language::Php, src, true).unwrap());
        assert_eq!(out, "<?php\n\nuse App\\Attr\\Route;\nuse App\\Dto\\Line;\nuse Mpdf\\Config\\ConfigVariables;\nuse Mpdf\\Mpdf;\n\n#[Route('/x')]\nclass invoice extends form {\n    /** @var Line[] */\n    private array $lines = [];\n    function pdf() { $c = (new ConfigVariables())->getDefaults(); return new Mpdf($c); }\n}\n");
        // Rien à faire : aucun remplacement.
        assert!(optimize(Language::Php, &out, true).unwrap().is_empty());
        // Erreur de syntaxe : refus.
        assert!(optimize(Language::Php, "<?php\nuse A\\B;\nfunction ( {", true).is_err());
        // `use function` gardé s'il est appelé ; groupe éclaté et trié.
        let src = "<?php\nuse A\\{Z, B};\nuse function str\\fmt;\nfmt(new B());\n";
        assert_eq!(apply(src, optimize(Language::Php, src, true).unwrap()), "<?php\nuse A\\B;\nuse function str\\fmt;\nfmt(new B());\n");
    }

    #[test]
    fn python_optimize_and_add() {
        let src = "\"\"\"Doc.\"\"\"\nimport sys\nimport os\nfrom typing import Optional, List\nfrom x import (b, a)\n\nimport json\n\ndef f(p: \"List[int]\") -> Optional[int]:\n    return os.getcwd() or a\n";
        let out = apply(src, optimize(Language::Python, src, true).unwrap());
        assert_eq!(out, "\"\"\"Doc.\"\"\"\nimport os\nfrom typing import List, Optional\nfrom x import a\n\ndef f(p: \"List[int]\") -> Optional[int]:\n    return os.getcwd() or a\n");
        let (r, t) = py_add_import(&out, "typing", "Dict").unwrap();
        assert!(apply(&out, vec![(r, t)]).contains("from typing import Dict, List, Optional\n"));
        let (r, t) = py_add_import(&out, "app.models", "User").unwrap();
        assert!(apply(&out, vec![(r, t)]).contains("import os\nfrom app.models import User\nfrom typing import List, Optional\n"));
        let (r, t) = py_add_import("x = 1\n", "m", "N").unwrap();
        assert_eq!(apply("x = 1\n", vec![(r, t)]), "from m import N\n\nx = 1\n");
    }

    #[test]
    fn js_optimize_and_add() {
        let src = "import { b, a, unused } from './util';\nimport React from 'react';\nimport './style.css';\nimport * as ns from './ns';\n\nconsole.log(a, b, React);\n";
        let out = apply(src, optimize(Language::JavaScript, src, true).unwrap());
        assert_eq!(out, "import { a, b } from './util';\nimport React from 'react';\nimport './style.css';\n\nconsole.log(a, b, React);\n");
        let (r, t) = js_add_import(Language::JavaScript, &out, "./util", "c", false).unwrap();
        assert!(apply(&out, vec![(r, t)]).starts_with("import { a, b, c } from './util';\n"));
        let (r, t) = js_add_import(Language::TypeScript, "const x = 1;\n", "./m", "Y", false).unwrap();
        assert_eq!(apply("const x = 1;\n", vec![(r, t)]), "import { Y } from './m';\n\nconst x = 1;\n");
        let ts = "import type { T } from './t';\nimport { U } from './u';\nlet a: T;\n";
        assert_eq!(apply(ts, optimize(Language::TypeScript, ts, true).unwrap()), "import type { T } from './t';\nlet a: T;\n");
    }

    #[test]
    fn php_class_under_cursor() {
        let src = "<?php\nfunction f() { $x = new Mpdf(); }";
        let p = src.find("Mpdf").unwrap() + 2;
        assert_eq!(php_class_name_at(src, p).unwrap().1, "Mpdf");
        let src = "<?php\nfunction f(): S3Client { }";
        assert_eq!(php_class_name_at(src, src.find("S3").unwrap()).unwrap().1, "S3Client");
        assert!(php_class_name_at("<?php\nfoo();", 7).is_none());
    }
}
