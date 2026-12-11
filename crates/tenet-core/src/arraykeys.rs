//! Complétion dans les chaînes PHP : clés d'un tableau dont la forme se lit dans la fonction
//! (`$row['…']` après `$row = db::row("SELECT a, b …")`, un `foreach` sur `db::rows(…)`, un
//! tableau littéral, des `$x['k'] = …`), et chemins de fichiers dans `include` / `require`.

use std::collections::HashSet;

use tenet_sql::sql::lexer::{Kind, significant};
use tree_sitter::Node;

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

/// Les noms des colonnes d'un SELECT, au premier niveau : alias, sinon le nom de la colonne
/// (sans table), sinon l'expression telle qu'écrite (`COUNT(*)`). `*` ne donne rien.
pub fn select_columns(sql: &str) -> Vec<String> {
    let toks = significant(sql);
    let upper = |i: usize| toks.get(i).map(|t| t.text(sql).to_ascii_uppercase()).unwrap_or_default();
    let Some(sel) = (0..toks.len()).find(|&i| upper(i) == "SELECT") else { return Vec::new() };
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut item: Vec<usize> = Vec::new();
    let mut i = sel + 1;
    let flush = |item: &mut Vec<usize>, out: &mut Vec<String>| {
        if item.is_empty() {
            return;
        }
        // Mots d'ouverture (DISTINCT, SQL_CALC_FOUND_ROWS…) sautés.
        while item.len() > 1 && matches!(toks[item[0]].text(sql).to_ascii_uppercase().as_str(), "DISTINCT" | "ALL" | "SQL_CALC_FOUND_ROWS" | "SQL_NO_CACHE" | "STRAIGHT_JOIN" | "HIGH_PRIORITY") {
            item.remove(0);
        }
        let n = item.len();
        let t = |k: usize| toks[item[k]].text(sql);
        let unq = |s: &str| s.trim_matches(|c| c == '`' || c == '"' || c == '\'').to_string();
        let name = if n >= 2 && t(n - 2).eq_ignore_ascii_case("AS") {
            unq(t(n - 1))
        } else if n >= 2 && matches!(toks[item[n - 1]].kind, Kind::Ident | Kind::QuotedIdent) && !matches!(t(n - 2), "." | "(" | ",") && !matches!(toks[item[n - 2]].kind, Kind::Operator) {
            // Alias sans AS : `COUNT(*) total`.
            unq(t(n - 1))
        } else if n == 1 && t(0) == "*" {
            String::new()
        } else if n == 3 && t(1) == "." {
            if t(2) == "*" { String::new() } else { unq(t(2)) }
        } else if n == 1 {
            unq(t(0))
        } else {
            let start = toks[item[0]].start;
            let end = toks[item[n - 1]].end;
            sql[start..end].to_string()
        };
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
        item.clear();
    };
    while i < toks.len() {
        let tx = toks[i].text(sql);
        if depth == 0 && toks[i].kind == Kind::Keyword && matches!(tx.to_ascii_uppercase().as_str(), "FROM" | "WHERE" | "GROUP" | "ORDER" | "LIMIT" | "HAVING" | "UNION" | "INTO") {
            break;
        }
        match tx {
            "(" => depth += 1,
            ")" => depth -= 1,
            "," if depth == 0 => {
                flush(&mut item, &mut out);
                i += 1;
                continue;
            }
            _ => {}
        }
        item.push(i);
        i += 1;
    }
    flush(&mut item, &mut out);
    out
}

/// Le contenu d'une chaîne PHP (sans guillemets), interpolations gardées telles quelles.
fn string_content(n: Node, src: &[u8]) -> Option<String> {
    if n.kind() != "binary_expression" {
        return literal_content(n, src);
    }
    // Concaténation : les morceaux littéraux suffisent pour la liste des colonnes. Sans
    // récursion : `'a' . 'b' . …` sur des milliers de termes donne un arbre aussi profond.
    let mut s = String::new();
    let mut stack = vec![n];
    while let Some(x) = stack.pop() {
        if x.kind() == "binary_expression" {
            let mut c = x.walk();
            let kids: Vec<Node> = x.named_children(&mut c).collect();
            stack.extend(kids.into_iter().rev());
        } else if let Some(t) = literal_content(x, src) {
            s.push_str(&t);
        } else {
            s.push_str(" ? ");
        }
    }
    Some(s)
}

/// Le contenu d'un littéral de chaîne (chaîne, heredoc, nowdoc).
fn literal_content(n: Node, src: &[u8]) -> Option<String> {
    match n.kind() {
        "string" | "encapsed_string" => {
            let t = text(n, src);
            Some(t.get(1..t.len().saturating_sub(1)).unwrap_or("").to_string())
        }
        "heredoc" | "nowdoc" => {
            let mut c = n.walk();
            let body: Vec<String> = n.named_children(&mut c).filter(|x| x.kind().ends_with("body")).map(|x| text(x, src).to_string()).collect();
            Some(body.join(""))
        }
        _ => None,
    }
}

const FUNCTION_LIKE: &[&str] = &["function_definition", "method_declaration", "anonymous_function", "arrow_function"];

struct Ctx<'a> {
    src: &'a [u8],
    body: Node<'a>,
    at: usize,
}

impl<'a> Ctx<'a> {
    /// Les nœuds de la fonction avant le curseur (fonctions imbriquées exclues).
    fn nodes(&self) -> Vec<Node<'a>> {
        let mut out = Vec::new();
        let mut stack = vec![self.body];
        while let Some(n) = stack.pop() {
            if n.start_byte() >= self.at {
                continue;
            }
            if FUNCTION_LIKE.contains(&n.kind()) && n.id() != self.body.id() {
                continue;
            }
            out.push(n);
            let mut c = n.walk();
            stack.extend(n.named_children(&mut c));
        }
        out.sort_by_key(|n| n.start_byte());
        out
    }

    fn is_var(&self, n: Node, name: &str) -> bool {
        n.kind() == "variable_name" && text(n, self.src).trim_start_matches('$') == name
    }

    /// Le SQL d'une expression : chaîne, ou variable affectée d'une chaîne.
    fn sql_of(&self, n: Node, depth: u32) -> Option<String> {
        if let Some(s) = string_content(n, self.src) {
            return s.to_ascii_uppercase().contains("SELECT").then_some(s);
        }
        if n.kind() == "variable_name" && depth < 3 {
            let name = text(n, self.src).trim_start_matches('$').to_string();
            let mut last = None;
            for a in self.nodes() {
                if a.kind() == "assignment_expression"
                    && a.end_byte() <= n.start_byte()
                    && a.child_by_field_name("left").is_some_and(|l| self.is_var(l, &name))
                    && let Some(r) = a.child_by_field_name("right")
                {
                    last = Some(r);
                }
            }
            return last.and_then(|r| self.sql_of(r, depth + 1));
        }
        None
    }

    /// Le SQL passé en premier argument d'un appel (`db::row($sql)`, `$pdo->query("…")`).
    fn call_sql(&self, call: Node, depth: u32) -> Option<String> {
        if !matches!(call.kind(), "function_call_expression" | "scoped_call_expression" | "member_call_expression" | "nullsafe_member_call_expression") {
            return None;
        }
        let args = call.child_by_field_name("arguments")?;
        let first = args.named_child(0)?;
        let e = if first.kind() == "argument" { first.named_child(0)? } else { first };
        self.sql_of(e, depth)
    }

    /// Les clés connues d'une variable avant le curseur.
    fn keys_of(&self, name: &str, depth: u32) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        let add = |k: String, keys: &mut Vec<String>| {
            if !k.is_empty() && !keys.contains(&k) {
                keys.push(k);
            }
        };
        if depth > 3 {
            return keys;
        }
        for n in self.nodes() {
            match n.kind() {
                "assignment_expression" => {
                    let (Some(l), Some(r)) = (n.child_by_field_name("left"), n.child_by_field_name("right")) else { continue };
                    if self.is_var(l, name) {
                        // Une nouvelle valeur remplace ce qu'on savait.
                        keys.clear();
                        let r = if r.kind() == "binary_expression" { r.named_child(0).unwrap_or(r) } else { r };
                        if r.kind() == "array_creation_expression" {
                            let mut c = r.walk();
                            for el in r.named_children(&mut c) {
                                if let Some(k) = el.named_child(0).filter(|_| el.child_count() >= 3)
                                    && let Some(s) = string_content(k, self.src)
                                {
                                    add(s, &mut keys);
                                }
                            }
                        } else if let Some(sql) = self.call_sql(r, 0) {
                            for c in select_columns(&sql) {
                                add(c, &mut keys);
                            }
                        }
                    } else if l.kind() == "subscript_expression"
                        && l.named_child(0).is_some_and(|v| self.is_var(v, name))
                        && let Some(k) = l.named_child(1)
                        && let Some(s) = string_content(k, self.src)
                    {
                        add(s, &mut keys);
                    }
                }
                "foreach_statement" => {
                    let mut c = n.walk();
                    let kids: Vec<Node> = n.named_children(&mut c).filter(|x| x.kind() != "comment").collect();
                    let (Some(coll), Some(target)) = (kids.first(), kids.get(1)) else { continue };
                    let value = if target.kind() == "pair" { target.named_child((target.named_child_count() as u32).saturating_sub(1)) } else { Some(*target) };
                    if !value.is_some_and(|v| self.is_var(v, name)) || n.end_byte() < self.at {
                        continue;
                    }
                    keys.clear();
                    if let Some(sql) = self.call_sql(*coll, 0) {
                        for c in select_columns(&sql) {
                            add(c, &mut keys);
                        }
                    } else if coll.kind() == "variable_name" {
                        // `foreach ($rows as $r)` : les clés des lignes de `$rows`.
                        let rows = text(*coll, self.src).trim_start_matches('$').to_string();
                        for a in self.nodes() {
                            if a.kind() == "assignment_expression"
                                && a.child_by_field_name("left").is_some_and(|l| self.is_var(l, &rows))
                                && let Some(sql) = a.child_by_field_name("right").and_then(|r| self.call_sql(r, 0))
                            {
                                keys = select_columns(&sql);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        keys
    }
}

/// Les clés proposées dans `$var['…` au curseur (octet `pos`) : (octet où commence ce qui est
/// déjà tapé, clés). Rien si la forme du tableau est inconnue.
pub fn keys_at(src: &str, tree: &tree_sitter::Tree, pos: usize) -> Option<(usize, Vec<String>)> {
    let b = src.as_bytes();
    // Le texte avant le curseur : `$nom[` puis un guillemet éventuel, puis le début de la clé.
    let mut start = pos;
    while start > 0 && (b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'_' || b[start - 1] >= 0x80) {
        start -= 1;
    }
    let mut q = start;
    if q > 0 && (b[q - 1] == b'\'' || b[q - 1] == b'"') {
        q -= 1;
    }
    if q == 0 || b[q - 1] != b'[' {
        return None;
    }
    let mut v = q - 1;
    let vend = v;
    while v > 0 && (b[v - 1].is_ascii_alphanumeric() || b[v - 1] == b'_') {
        v -= 1;
    }
    if v == 0 || b[v - 1] != b'$' {
        return None;
    }
    let name = &src[v..vend];
    let root = tree.root_node();
    let mut scope = root.descendant_for_byte_range(v, v);
    while let Some(s) = scope {
        if FUNCTION_LIKE.contains(&s.kind()) {
            break;
        }
        scope = s.parent();
    }
    let body = scope.and_then(|s| s.child_by_field_name("body")).unwrap_or(root);
    let ctx = Ctx { src: b, body, at: v };
    let mut keys = ctx.keys_of(name, 0);
    let mut seen = HashSet::new();
    keys.retain(|k| seen.insert(k.clone()));
    (!keys.is_empty()).then_some((start, keys))
}

/// Dans `include` / `require` : le chemin déjà tapé, et s'il part du dossier du fichier
/// (`__DIR__ . '/…'`, `dirname(__FILE__)`). `line` : le texte de la ligne avant le curseur.
pub fn include_context(line: &str) -> Option<(String, bool)> {
    let t = line.trim_start();
    let lower = t.to_ascii_lowercase();
    let kw = ["require_once", "include_once", "require", "include"].into_iter().find(|k| lower.starts_with(k) || lower.contains(&format!(" {k}")) || lower.contains(&format!("={k}")))?;
    let after = &t[lower.find(kw)? + kw.len()..];
    // Le dernier guillemet ouvert.
    let (qpos, _) = after.char_indices().filter(|(_, c)| *c == '\'' || *c == '"').last()?;
    let quotes = after.chars().filter(|c| *c == '\'' || *c == '"').count();
    if quotes % 2 == 0 {
        return None;
    }
    let before = &after[..qpos];
    let partial = after[qpos + 1..].to_string();
    let dir_based = before.contains("__DIR__") || before.contains("dirname(__FILE__)");
    Some((partial, dir_based))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_of_select() {
        assert_eq!(select_columns("SELECT id, first_name, last_name, mobile FROM vc_clients WHERE id=$id"), vec!["id", "first_name", "last_name", "mobile"]);
        assert_eq!(select_columns("select c.id, COUNT(*) AS n, SUM(x) total, DATE_FORMAT(d, '%Y') FROM t c"), vec!["id", "n", "total", "DATE_FORMAT(d, '%Y')"]);
        assert_eq!(select_columns("SELECT DISTINCT `name`, t.* FROM t"), vec!["name"]);
    }

    fn keys(src: &str) -> Vec<String> {
        let pos = src.find('|').unwrap();
        let text = src.replacen('|', "", 1);
        let tree = crate::phptypes::parse(&text).unwrap();
        keys_at(&text, &tree, pos).map(|k| k.1).unwrap_or_default()
    }

    #[test]
    fn keys_from_sql_literals_and_loops() {
        // Extraits anonymisés de crmchelly (classes/invoice.php).
        assert_eq!(keys("<?php\nfunction f($id) {\n $clt = db::row(\"SELECT id, first_name, last_name, mobile FROM vc_clients WHERE id=$id\");\n echo $clt['|'];\n}"), vec!["id", "first_name", "last_name", "mobile"]);
        assert_eq!(keys("<?php\nfunction f($ids) {\n $sql = \"SELECT invoice_id, state FROM vc_payment WHERE invoice_id IN ($ids)\";\n foreach (db::rows($sql) as $p) { $x = $p['st|']; }\n}"), vec!["invoice_id", "state"]);
        assert_eq!(keys("<?php\n$rows = db::rows('SELECT name, body FROM vc_template');\nforeach ($rows as $k => $r) { echo $r[\"|\"]; }"), vec!["name", "body"]);
        assert_eq!(keys("<?php\nfunction f() { $o = ['a' => 1, 'b' => 2]; $o['c'] = 3; return $o['|']; }"), vec!["a", "b", "c"]);
        assert!(keys("<?php\nfunction f($x) { return $x['|']; }").is_empty());
    }

    #[test]
    fn a_long_concatenation_does_not_overflow_the_stack() {
        // `'…' . '…' . …` : un arbre aussi profond que la chaîne est longue.
        let src = format!("<?php\nfunction f() {{\n $sql = 'SELECT id, name FROM t'{};\n $r = db::row($sql);\n echo $r['|'];\n}}", " . ' WHERE 1'".repeat(20_000));
        let keys = std::thread::Builder::new().stack_size(256 << 10).spawn(move || keys(&src)).unwrap().join().unwrap();
        assert_eq!(keys, vec!["id", "name"]);
    }

    #[test]
    fn include_paths() {
        assert_eq!(include_context("    require_once __DIR__ . '/classes/in"), Some(("/classes/in".into(), true)));
        assert_eq!(include_context("include 'layout/"), Some(("layout/".into(), false)));
        assert_eq!(include_context("include 'a.php';"), None);
    }
}
