//! Actions contextuelles (Alt-Entrée), à la manière des « intentions » d'IntelliJ :
//! guillemets, concaténation ↔ interpolation, découpage de chaîne, opérandes, conditions,
//! accolades, syntaxe courte des tableaux, PHPDoc, fonctions fléchées…
//! Tout se calcule sur l'arbre de syntaxe, en octets ; le document convertit.

use std::ops::Range;

use tree_sitter::Node;

use crate::language::Language;

/// Une action proposée, prête à appliquer.
#[derive(Clone, Debug)]
pub struct Intention {
    /// Libellé français (clé de traduction).
    pub title: &'static str,
    /// Remplacements, en octets, disjoints et triés.
    pub edits: Vec<(Range<usize>, String)>,
    /// Curseur après coup : (indice du remplacement, décalage en octets dans son texte).
    pub caret: Option<(usize, usize)>,
}

impl Intention {
    fn new(title: &'static str, range: Range<usize>, text: String) -> Self {
        Self { title, edits: vec![(range, text)], caret: None }
    }
}

struct Ctx<'a> {
    lang: Language,
    src: &'a [u8],
    /// Nœuds de départ (celui sous le curseur et celui juste avant), chacun suivi de ses
    /// ancêtres jusqu'à la racine, calculés une fois (voir `syntax::ancestors`).
    starts: Vec<Vec<Node<'a>>>,
    pos: usize,
}

impl<'a> Ctx<'a> {
    fn text(&self, n: Node) -> &'a str {
        std::str::from_utf8(&self.src[n.byte_range()]).unwrap_or("")
    }

    /// Le plus petit ancêtre (des nœuds de départ) qui vérifie `pred`.
    fn find(&self, pred: impl Fn(Node<'a>) -> bool) -> Option<Node<'a>> {
        let mut best: Option<Node<'a>> = None;
        for chain in &self.starts {
            if let Some(&x) = chain.iter().find(|&&x| pred(x))
                && best.is_none_or(|b| x.byte_range().len() < b.byte_range().len())
            {
                best = Some(x);
            }
        }
        best
    }

    /// Les ancêtres de `n` (trouvé par `find`), du parent à la racine.
    fn above(&self, n: Node<'a>) -> &[Node<'a>] {
        self.starts.iter().find_map(|c| c.iter().position(|x| *x == n).map(|i| &c[i + 1..])).unwrap_or(&[])
    }

    fn php(&self) -> bool {
        self.lang == Language::Php
    }

    fn js(&self) -> bool {
        matches!(self.lang, Language::JavaScript | Language::TypeScript | Language::Tsx)
    }

    /// Indentation de la ligne qui contient `byte`.
    fn indent_at(&self, byte: usize) -> String {
        let start = self.src[..byte].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        self.src[start..].iter().take_while(|&&b| b == b' ' || b == b'\t').map(|&b| b as char).collect()
    }

    fn unit(&self, indent: &str) -> &'static str {
        if indent.starts_with('\t') { "\t" } else { "    " }
    }
}

fn children<'a>(n: Node<'a>) -> Vec<Node<'a>> {
    let mut c = n.walk();
    n.children(&mut c).collect()
}

fn named_children<'a>(n: Node<'a>) -> Vec<Node<'a>> {
    let mut c = n.walk();
    n.named_children(&mut c).collect()
}

fn op_of<'a>(n: Node<'a>, src: &'a [u8]) -> Option<&'a str> {
    let op = n.child_by_field_name("operator")?;
    op.utf8_text(src).ok()
}

/// Les actions disponibles au curseur `pos` (octets), dans l'ordre d'affichage.
pub fn available(lang: Language, root: Node, src: &[u8], pos: usize) -> Vec<Intention> {
    let mut starts = Vec::new();
    if let Some(n) = root.descendant_for_byte_range(pos, pos) {
        starts.push(crate::syntax::ancestors(root, n));
    }
    if pos > 0
        && let Some(n) = root.descendant_for_byte_range(pos - 1, pos - 1)
    {
        starts.push(crate::syntax::ancestors(root, n));
    }
    let cx = Ctx { lang, src, starts, pos };
    let mut out = Vec::new();
    if !(cx.php() || cx.js() || lang == Language::Python) {
        return out;
    }
    strings(&cx, &mut out);
    concatenation(&cx, &mut out);
    if cx.php() || cx.js() {
        operators(&cx, &mut out);
        if_statements(&cx, &mut out);
        braces(&cx, &mut out);
    }
    if cx.php() {
        php_specific(&cx, &mut out);
    }
    if cx.js() {
        js_specific(&cx, &mut out);
    }
    out
}

// ------------------------------------------------------------------ chaînes

fn is_string(cx: &Ctx, n: Node) -> bool {
    match n.kind() {
        "string" | "encapsed_string" => {
            let t = cx.text(n);
            t.starts_with('\'') || t.starts_with('"')
        }
        _ => false,
    }
}

/// Valeur d'une chaîne PHP entre apostrophes.
fn php_single_value(inner: &str) -> String {
    let mut o = String::new();
    let mut it = inner.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\\' && matches!(it.peek(), Some('\\' | '\'')) {
            o.push(it.next().unwrap());
        } else {
            o.push(c);
        }
    }
    o
}

fn php_single_literal(value: &str) -> String {
    let mut o = String::from("'");
    let chars: Vec<char> = value.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '\'' => o.push_str("\\'"),
            // Une barre oblique ne se double que si elle pourrait former un échappement.
            '\\' if matches!(chars.get(i + 1), None | Some('\\' | '\'')) => o.push_str("\\\\"),
            c => o.push(c),
        }
    }
    o.push('\'');
    o
}

/// Contenu (sans les guillemets) d'une chaîne PHP entre guillemets pour une valeur brute.
fn php_double_content(value: &str) -> String {
    let mut o = String::new();
    for c in value.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '$' => o.push_str("\\$"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            c => o.push(c),
        }
    }
    o
}

/// Change le délimiteur d'une chaîne de style C (JS, Python) : `\'` perd sa barre, le
/// nouveau guillemet en gagne une.
fn c_requote(inner: &str, to: char) -> String {
    let mut o = String::new();
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some(q @ ('\'' | '"' | '`')) if q != to => o.push(q),
                Some(x) => {
                    o.push('\\');
                    o.push(x);
                }
                None => o.push('\\'),
            }
        } else if c == to {
            o.push('\\');
            o.push(c);
        } else {
            o.push(c);
        }
    }
    o
}

/// Contenu de gabarit JS pour un texte de chaîne (échappements gardés).
fn template_content(inner: &str) -> String {
    c_requote(inner, '`').replace("${", "\\${")
}

fn strings(cx: &Ctx, out: &mut Vec<Intention>) {
    let Some(s) = cx.find(|n| is_string(cx, n) || n.kind() == "template_string") else { return };
    let t = cx.text(s);
    let r = s.byte_range();
    if t.len() < 2 {
        return;
    }
    // Chaîne non fermée (en cours de frappe) : `get` refuse une coupe dans un caractère.
    let Some(inner) = t.get(1..t.len() - 1) else { return };
    let quote = t.as_bytes()[0];
    if cx.php() {
        if s.kind() == "string" && quote == b'\'' {
            let content = php_double_content(&php_single_value(inner));
            out.push(Intention::new("Remplacer les apostrophes par des guillemets", r.clone(), format!("\"{content}\"")));
        } else if s.kind() == "encapsed_string"
            && let Some(text) = php_double_to_single(cx, s)
        {
            // Variables et échappements compris : une concaténation au besoin.
            out.push(Intention::new("Remplacer les guillemets par des apostrophes", r.clone(), text));
        }
    } else if s.kind() == "template_string" {
        if !named_children(s).iter().any(|c| c.kind() == "template_substitution") && !inner.contains('\n') {
            let body = c_requote(inner, '\'').replace("\\${", "${");
            out.push(Intention::new("Convertir en chaîne simple", r.clone(), format!("'{body}'")));
        }
    } else if (quote == b'\'' || quote == b'"') && !inner.contains('\n') && !t.starts_with("'''") && !t.starts_with("\"\"\"") {
        let to = if quote == b'\'' { '"' } else { '\'' };
        let title = if quote == b'\'' { "Remplacer les apostrophes par des guillemets" } else { "Remplacer les guillemets par des apostrophes" };
        out.push(Intention::new(title, r.clone(), format!("{to}{}{to}", c_requote(inner, to))));
        if cx.js() {
            out.push(Intention::new("Convertir en littéral de gabarit", r.clone(), format!("`{}`", template_content(inner))));
        }
    }
    // Couper la chaîne au curseur.
    let p = cx.pos;
    if (cx.php() || cx.js()) && s.kind() != "template_string" && p > r.start && p < r.end - 1 {
        let before = &cx.src[r.start + 1..p];
        let backslashes = before.iter().rev().take_while(|&&b| b == b'\\').count();
        let inside_expr = s.descendant_for_byte_range(p, p).is_some_and(|d| !matches!(d.kind(), "string" | "encapsed_string" | "string_content" | "string_value" | "string_fragment") && d.id() != s.id())
            && s.descendant_for_byte_range(p.saturating_sub(1), p).is_some_and(|d| d.kind() != "string_content" && d.kind() != "string_fragment");
        if backslashes % 2 == 0 && !inside_expr {
            let q = quote as char;
            let op = if cx.php() { "." } else { "+" };
            let ins = format!("{q} {op} {q}");
            let after = ins.len();
            out.push(Intention { title: "Couper la chaîne ici", edits: vec![(p..p, ins)], caret: Some((0, after)) });
        }
    }
}

// ------------------------------------------------------------------ concaténation

fn concat_op(cx: &Ctx) -> &'static str {
    if cx.php() { "." } else { "+" }
}

fn is_concat(cx: &Ctx, n: Node) -> bool {
    n.kind() == "binary_expression" && op_of(n, cx.src) == Some(concat_op(cx))
}

/// Les termes d'une concaténation, de gauche à droite. Sans récursion : `a . b . c . …` sur
/// des milliers de termes est un arbre aussi profond.
fn flatten<'a>(cx: &Ctx<'a>, n: Node<'a>, out: &mut Vec<Node<'a>>) {
    let mut stack = vec![n];
    while let Some(n) = stack.pop() {
        if is_concat(cx, n)
            && let (Some(l), Some(r)) = (n.child_by_field_name("left"), n.child_by_field_name("right"))
        {
            stack.push(r);
            stack.push(l);
            continue;
        }
        out.push(n);
    }
}

fn concatenation(cx: &Ctx, out: &mut Vec<Intention>) {
    if !(cx.php() || cx.js()) {
        return;
    }
    // Concaténation → interpolation (ou chaînes jointes).
    if let Some(mut top) = cx.find(|n| is_concat(cx, n)) {
        for &p in cx.above(top) {
            if !is_concat(cx, p) {
                break;
            }
            top = p;
        }
        let mut parts = Vec::new();
        flatten(cx, top, &mut parts);
        let is_str = |n: &Node| is_string(cx, *n) || n.kind() == "template_string";
        let all_strings = parts.iter().all(is_str);
        let any_string = parts.iter().any(is_str);
        if any_string {
            if cx.php() {
                php_concat(cx, top, &parts, all_strings, out);
            } else {
                js_concat(cx, top, &parts, all_strings, out);
            }
        }
    }
    if cx.js()
        && let Some(s) = cx.find(|n| n.kind() == "template_string")
        && named_children(s).iter().any(|c| c.kind() == "template_substitution")
    {
        let mut pieces: Vec<String> = Vec::new();
        let mut lit = String::new();
        let t = cx.text(s);
        let base = s.start_byte();
        let mut last = base + 1;
        for c in named_children(s).into_iter().filter(|c| c.kind() == "template_substitution") {
            let Some(piece) = t.get(last - base..c.start_byte() - base) else { return };
            lit.push_str(piece);
            if !lit.is_empty() {
                pieces.push(format!("'{}'", c_requote(&lit, '\'').replace('\n', "\\n").replace("\\${", "${")));
                lit.clear();
            }
            let e = named_children(c).first().map(|e| (cx.text(*e), e.kind())).unwrap_or(("", ""));
            pieces.push(if matches!(e.1, "binary_expression" | "ternary_expression" | "assignment_expression") { format!("({})", e.0) } else { e.0.to_string() });
            last = c.end_byte();
        }
        // Gabarit non fermé : pas de ` final à ôter.
        if !t.ends_with('`') {
            return;
        }
        let Some(piece) = t.get(last - base..t.len() - 1) else { return };
        lit.push_str(piece);
        if !lit.is_empty() {
            pieces.push(format!("'{}'", c_requote(&lit, '\'').replace('\n', "\\n").replace("\\${", "${")));
        }
        if !pieces[0].starts_with('\'') && pieces.get(1).is_none_or(|p| !p.starts_with('\'')) {
            pieces.insert(0, "''".into());
        }
        out.push(Intention::new("Remplacer le gabarit par une concaténation", s.byte_range(), pieces.join(" + ")));
    }
}

/// Une chaîne qui commence par un guillemet est fermée par le même (pas une chaîne en cours de
/// frappe) : ses délimiteurs peuvent être ôtés par `[1..len - 1]`. Les autres formes (`b'x'`)
/// ne sont pas découpées ainsi.
fn closed_string(t: &str) -> bool {
    let b = t.as_bytes();
    match b.first() {
        Some(q @ (b'\'' | b'"' | b'`')) => b.len() >= 2 && b[b.len() - 1] == *q,
        _ => true,
    }
}

fn php_concat(cx: &Ctx, top: Node, parts: &[Node], all_strings: bool, out: &mut Vec<Intention>) {
    if parts.iter().any(|p| matches!(p.kind(), "string" | "encapsed_string") && !closed_string(cx.text(*p))) {
        return;
    }
    if all_strings && parts.iter().all(|p| p.kind() == "string" && cx.text(*p).starts_with('\'')) {
        let v: String = parts.iter().map(|p| php_single_value(&cx.text(*p)[1..cx.text(*p).len() - 1])).collect();
        out.push(Intention::new("Joindre les chaînes", top.byte_range(), php_single_literal(&v)));
        return;
    }
    let mut o = String::from("\"");
    for p in parts {
        let t = cx.text(*p);
        match p.kind() {
            "string" if t.starts_with('\'') => o.push_str(&php_double_content(&php_single_value(&t[1..t.len() - 1]))),
            "encapsed_string" if t.starts_with('"') => o.push_str(&t[1..t.len() - 1]),
            "variable_name" | "member_access_expression" | "member_call_expression" | "subscript_expression" | "nullsafe_member_access_expression" | "nullsafe_member_call_expression" => {
                o.push('{');
                o.push_str(t);
                o.push('}');
            }
            _ => return,
        }
    }
    o.push('"');
    let title = if all_strings { "Joindre les chaînes" } else { "Remplacer la concaténation par une interpolation" };
    out.push(Intention::new(title, top.byte_range(), o));
}

fn js_concat(cx: &Ctx, top: Node, parts: &[Node], all_strings: bool, out: &mut Vec<Intention>) {
    if parts.iter().any(|p| matches!(p.kind(), "string" | "template_string") && !closed_string(cx.text(*p))) {
        return;
    }
    // `1 + 2 + 'a'` additionne d'abord : on exige une chaîne parmi les deux premiers.
    if !parts.iter().take(2).any(|p| p.kind() == "string" || p.kind() == "template_string") {
        return;
    }
    let first_quote = cx.text(parts[0]).chars().next().filter(|c| *c == '\'' || *c == '"');
    if all_strings && let Some(q) = first_quote.filter(|_| parts.iter().all(|p| p.kind() == "string")) {
        let v: String = parts.iter().map(|p| {
            let t = cx.text(*p);
            c_requote(&t[1..t.len() - 1], q)
        }).collect();
        out.push(Intention::new("Joindre les chaînes", top.byte_range(), format!("{q}{v}{q}")));
        return;
    }
    let mut o = String::from("`");
    for p in parts {
        let t = cx.text(*p);
        match p.kind() {
            "string" => o.push_str(&template_content(&t[1..t.len() - 1])),
            "template_string" => o.push_str(&t[1..t.len() - 1]),
            _ => {
                o.push_str("${");
                o.push_str(t);
                o.push('}');
            }
        }
    }
    o.push('`');
    out.push(Intention::new("Remplacer la concaténation par un gabarit", top.byte_range(), o));
}

/// Morceau d'une chaîne PHP entre guillemets une fois passée entre apostrophes.
enum Piece {
    /// Texte (valeur brute), écrit entre apostrophes.
    Lit(String),
    /// Échappements qu'une chaîne entre apostrophes ne sait pas écrire (`\n`, `\t`, `\x41`…) :
    /// gardés dans un petit morceau entre guillemets.
    Raw(String),
    /// Variable ou expression interpolée.
    Expr(String),
}

/// Découpe le texte d'une chaîne entre guillemets (sans interpolation) en morceaux.
fn php_double_pieces(text: &str, out: &mut Vec<Piece>) {
    let push_lit = |out: &mut Vec<Piece>, c: &str| match out.last_mut() {
        Some(Piece::Lit(v)) => v.push_str(c),
        _ => out.push(Piece::Lit(c.to_string())),
    };
    let push_raw = |out: &mut Vec<Piece>, c: &str| match out.last_mut() {
        Some(Piece::Raw(v)) => v.push_str(c),
        _ => out.push(Piece::Raw(c.to_string())),
    };
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '\\' || i + 1 >= chars.len() {
            push_lit(out, &c.to_string());
            i += 1;
            continue;
        }
        let n = chars[i + 1];
        match n {
            '\\' | '"' | '$' => {
                push_lit(out, &n.to_string());
                i += 2;
            }
            'n' | 'r' | 't' | 'v' | 'e' | 'f' => {
                push_raw(out, &format!("\\{n}"));
                i += 2;
            }
            'x' | 'u' | '0'..='7' => {
                // \x41, \u{1F600}, \101 : jusqu'au bout de la séquence.
                let mut j = i + 2;
                if n == 'u' && chars.get(j) == Some(&'{') {
                    while j < chars.len() && chars[j] != '}' {
                        j += 1;
                    }
                    j += 1;
                } else {
                    while j < chars.len() && j < i + 5 && chars[j].is_ascii_hexdigit() {
                        j += 1;
                    }
                }
                let seq: String = chars[i..j.min(chars.len())].iter().collect();
                push_raw(out, &seq);
                i = j;
            }
            _ => {
                push_lit(out, "\\");
                i += 1;
            }
        }
    }
}

/// Une chaîne PHP entre guillemets écrite entre apostrophes : les variables interpolées
/// deviennent une concaténation (`"Bonjour $nom\n"` → `'Bonjour ' . $nom . "\n"`).
fn php_double_to_single(cx: &Ctx, s: Node) -> Option<String> {
    let t = cx.text(s);
    let base = s.start_byte();
    let kids = children(s);
    let mut pieces: Vec<Piece> = Vec::new();
    let mut i = 1;
    while i + 1 < kids.len() {
        let c = kids[i];
        match c.kind() {
            "string_content" | "string_value" | "escape_sequence" => php_double_pieces(&t[c.start_byte() - base..c.end_byte() - base], &mut pieces),
            "{" => {
                // {$expr} : l'expression suivante, puis « } ».
                let e = kids.get(i + 1)?;
                if kids.get(i + 2).map(|k| k.kind()) != Some("}") {
                    return None;
                }
                pieces.push(Piece::Expr(cx.text(*e).to_string()));
                i += 3;
                continue;
            }
            "variable_name" | "member_access_expression" => pieces.push(Piece::Expr(cx.text(c).to_string())),
            "subscript_expression" => {
                // "$a[cle]" : hors de la chaîne, la clé nue doit être entre apostrophes.
                let text = cx.text(c);
                let open = text.find('[')?;
                let key = text.get(open + 1..text.len().checked_sub(1)?)?.trim();
                let bare = key.chars().next().is_some_and(|ch| ch.is_alphabetic() || ch == '_') && key.chars().all(|ch| ch.is_alphanumeric() || ch == '_');
                pieces.push(Piece::Expr(if bare { format!("{}['{key}']", &text[..open]) } else { text.to_string() }));
            }
            _ => return None,
        }
        i += 1;
    }
    if pieces.is_empty() {
        return Some("''".into());
    }
    Some(
        pieces
            .iter()
            .map(|p| match p {
                Piece::Lit(v) => php_single_literal(v),
                Piece::Raw(r) => format!("\"{r}\""),
                Piece::Expr(e) => e.clone(),
            })
            .collect::<Vec<_>>()
            .join(" . "),
    )
}

// ------------------------------------------------------------------ opérateurs

fn flipped(op: &str) -> Option<&'static str> {
    Some(match op {
        "==" => "==",
        "!=" => "!=",
        "<>" => "<>",
        "===" => "===",
        "!==" => "!==",
        "<" => ">",
        ">" => "<",
        "<=" => ">=",
        ">=" => "<=",
        "&&" => "&&",
        "||" => "||",
        "and" => "and",
        "or" => "or",
        "*" => "*",
        "&" => "&",
        "|" => "|",
        _ => return None,
    })
}

fn negated(op: &str) -> Option<&'static str> {
    Some(match op {
        "==" => "!=",
        "!=" | "<>" => "==",
        "===" => "!==",
        "!==" => "===",
        "<" => ">=",
        ">" => "<=",
        "<=" => ">",
        ">=" => "<",
        _ => return None,
    })
}

fn operators(cx: &Ctx, out: &mut Vec<Intention>) {
    let Some(b) = cx.find(|n| n.kind() == "binary_expression" && op_of(n, cx.src).and_then(flipped).is_some()) else { return };
    let (Some(l), Some(r), Some(op)) = (b.child_by_field_name("left"), b.child_by_field_name("right"), b.child_by_field_name("operator")) else { return };
    let ops = cx.text(op);
    let new_op = flipped(ops).unwrap();
    let before = std::str::from_utf8(&cx.src[l.end_byte()..op.start_byte()]).unwrap_or(" ");
    let after = std::str::from_utf8(&cx.src[op.end_byte()..r.start_byte()]).unwrap_or(" ");
    out.push(Intention::new(
        "Inverser les opérandes",
        b.byte_range(),
        format!("{}{before}{new_op}{after}{}", cx.text(r), cx.text(l)),
    ));
    let strict = match ops {
        "==" => Some(("Remplacer == par ===", "===")),
        "!=" => Some(("Remplacer != par !==", "!==")),
        "===" => Some(("Remplacer === par ==", "==")),
        "!==" => Some(("Remplacer !== par !=", "!=")),
        _ => None,
    };
    if let Some((title, to)) = strict {
        out.push(Intention::new(title, op.byte_range(), to.to_string()));
    }
}

/// Le texte de la négation d'une condition.
fn negate(cx: &Ctx, n: Node) -> String {
    // Les parenthèses sans récursion (`((((…))))` sur des milliers de niveaux).
    let mut n = n;
    while n.kind() == "parenthesized_expression"
        && let Some(&inner) = named_children(n).first()
    {
        n = inner;
    }
    let t = cx.text(n);
    match n.kind() {
        "unary_op_expression" | "unary_expression" if t.starts_with('!') => {
            let inner = t[1..].trim_start();
            if let Some(stripped) = inner.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
                return stripped.to_string();
            }
            return inner.to_string();
        }
        "binary_expression" => {
            if let (Some(op), Some(new)) = (n.child_by_field_name("operator"), op_of(n, cx.src).and_then(negated)) {
                let base = n.start_byte();
                return format!("{}{new}{}", &t[..op.start_byte() - base], &t[op.end_byte() - base..]);
            }
        }
        _ => {}
    }
    let simple = matches!(
        n.kind(),
        "variable_name" | "identifier" | "name" | "member_access_expression" | "member_expression" | "function_call_expression" | "call_expression" | "member_call_expression" | "scoped_call_expression" | "subscript_expression" | "boolean" | "true" | "false"
    );
    if simple { format!("!{t}") } else { format!("!({t})") }
}

fn if_statements(cx: &Ctx, out: &mut Vec<Intention>) {
    let Some(i) = cx.find(|n| n.kind() == "if_statement") else { return };
    let body_field = if cx.php() { "body" } else { "consequence" };
    let (Some(cond), Some(body), Some(alt)) = (i.child_by_field_name("condition"), i.child_by_field_name(body_field), i.child_by_field_name("alternative")) else { return };
    // Seulement sur la tête du if, pas dans ses blocs.
    if cx.pos > body.start_byte() || alt.kind() != "else_clause" {
        return;
    }
    let else_body = if cx.php() { alt.child_by_field_name("body") } else { named_children(alt).into_iter().next() };
    let Some(else_body) = else_body else { return };
    let block = |n: Node| matches!(n.kind(), "compound_statement" | "statement_block");
    if !block(body) || !block(else_body) || else_body.kind() == "if_statement" {
        return;
    }
    let inner = named_children(cond).into_iter().next().unwrap_or(cond);
    let neg = negate(cx, inner);
    out.push(Intention {
        title: "Inverser la condition du if",
        edits: vec![
            (inner.byte_range(), neg),
            (body.byte_range(), cx.text(else_body).to_string()),
            (else_body.byte_range(), cx.text(body).to_string()),
        ],
        caret: None,
    });
}

fn braces(cx: &Ctx, out: &mut Vec<Intention>) {
    let fields: &[(&str, &str)] = if cx.php() {
        &[("if_statement", "body"), ("else_clause", "body"), ("else_if_clause", "body"), ("for_statement", "body"), ("foreach_statement", "body"), ("while_statement", "body")]
    } else {
        &[("if_statement", "consequence"), ("for_statement", "body"), ("for_in_statement", "body"), ("while_statement", "body")]
    };
    fn body_of<'t>(cx: &Ctx, fields: &[(&str, &str)], n: Node<'t>) -> Option<Node<'t>> {
        if n.kind() == "else_clause" && cx.js() {
            return named_children(n).into_iter().next();
        }
        let f = fields.iter().find(|(k, _)| *k == n.kind())?.1;
        n.child_by_field_name(f)
    }
    let body_of = |n| body_of(cx, fields, n);
    let Some(stmt) = cx.find(|n| (fields.iter().any(|(k, _)| *k == n.kind()) || (cx.js() && n.kind() == "else_clause")) && body_of(n).is_some()) else { return };
    let Some(body) = body_of(stmt) else { return };
    if body.kind() == "if_statement" || cx.text(stmt).contains("endif") || cx.text(stmt).contains("endforeach") {
        return;
    }
    let Some(prev) = body.prev_sibling() else { return };
    let indent = cx.indent_at(stmt.start_byte());
    let unit = cx.unit(&indent);
    if matches!(body.kind(), "compound_statement" | "statement_block") {
        let inner = named_children(body);
        let has_comment = inner.iter().any(|n| n.kind() == "comment");
        // Pas de « else » qui changerait de propriétaire.
        let dangling = stmt.kind() == "if_statement" && inner.first().is_some_and(|n| n.kind() == "if_statement") && stmt.child_by_field_name("alternative").is_some();
        if inner.len() == 1 && !has_comment && !dangling && !matches!(inner[0].kind(), "variable_declaration" | "lexical_declaration") {
            out.push(Intention::new(
                "Retirer les accolades",
                prev.end_byte()..body.end_byte(),
                format!("\n{indent}{unit}{}", cx.text(inner[0])),
            ));
        }
    } else if body.kind() != ";" && body.kind() != "empty_statement" {
        out.push(Intention::new(
            "Ajouter des accolades",
            prev.end_byte()..body.end_byte(),
            format!(" {{\n{indent}{unit}{}\n{indent}}}", cx.text(body)),
        ));
    }
}

// ------------------------------------------------------------------ PHP

fn php_specific(cx: &Ctx, out: &mut Vec<Intention>) {
    // array(…) ↔ […]
    if let Some(a) = cx.find(|n| n.kind() == "array_creation_expression") {
        let t = cx.text(a);
        let r = a.byte_range();
        if t.len() >= 7 && t.as_bytes()[..5].eq_ignore_ascii_case(b"array") && t.ends_with(')') {
            if let Some(open) = t.find('(') {
                out.push(Intention {
                    title: "Utiliser la syntaxe courte des tableaux",
                    edits: vec![(r.start..r.start + open + 1, "[".into()), (r.end - 1..r.end, "]".into())],
                    caret: None,
                });
            }
        } else if t.starts_with('[') && t.ends_with(']') {
            out.push(Intention {
                title: "Utiliser la syntaxe array()",
                edits: vec![(r.start..r.start + 1, "array(".into()), (r.end - 1..r.end, ")".into())],
                caret: None,
            });
        }
    }
    // isset($x) ? $x : $d → $x ?? $d
    if let Some(c) = cx.find(|n| n.kind() == "conditional_expression") {
        let (Some(cond), Some(body), Some(alt)) = (c.child_by_field_name("condition"), c.child_by_field_name("body"), c.child_by_field_name("alternative")) else { return };
        let ct = cx.text(cond).trim();
        if let Some(arg) = ct.strip_prefix("isset(").and_then(|s| s.strip_suffix(')'))
            && arg.trim() == cx.text(body).trim()
            && !arg.contains(',')
        {
            out.push(Intention::new("Remplacer par l'opérateur ??", c.byte_range(), format!("{} ?? {}", arg.trim(), cx.text(alt))));
        }
    }
    // PHPDoc d'une fonction ou d'une méthode. Un bloc qui ne contient que des consignes aux
    // outils (@noinspection, @phpstan-ignore…) ne compte pas : il est repris dans le nouveau.
    if let Some(f) = cx.find(|n| matches!(n.kind(), "function_definition" | "method_declaration"))
        && f.child_by_field_name("body").is_none_or(|b| cx.pos <= b.start_byte())
        && let doc_before = f.prev_named_sibling().filter(|p| p.kind() == "comment" && cx.text(*p).starts_with("/**"))
        && doc_before.is_none_or(|c| tool_tags_only(cx.text(c)).is_some())
    {
        let indent = cx.indent_at(f.start_byte());
        let kept: Vec<String> = doc_before.and_then(|c| tool_tags_only(cx.text(c))).unwrap_or_default();
        let mut lines = vec![format!("{indent}/**"), format!("{indent} * ")];
        let params: Vec<Node> = f.child_by_field_name("parameters").map(named_children).unwrap_or_default();
        let mut tags = Vec::new();
        for p in params.iter().filter(|p| p.kind().ends_with("parameter")) {
            let name = p.child_by_field_name("name").map(|n| cx.text(n)).unwrap_or("");
            let dots = if p.kind() == "variadic_parameter" { "..." } else { "" };
            match p.child_by_field_name("type") {
                Some(t) => tags.push(format!("{indent} * @param {} {dots}{name}", cx.text(t))),
                None => tags.push(format!("{indent} * @param mixed {dots}{name}")),
            }
        }
        if let Some(rt) = f.child_by_field_name("return_type") {
            tags.push(format!("{indent} * @return {}", cx.text(rt).trim_start_matches(':').trim()));
        }
        tags.extend(kept.iter().map(|k| format!("{indent} * {k}")));
        if !tags.is_empty() {
            lines.push(format!("{indent} *"));
            lines.extend(tags);
        }
        lines.push(format!("{indent} */"));
        let text = lines.join("\n") + "\n";
        let line_start = cx.src[..f.start_byte()].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        // L'ancien bloc de consignes est remplacé (de sa ligne jusqu'à la fonction).
        let start = match doc_before {
            Some(c) => cx.src[..c.start_byte()].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1),
            None => line_start,
        };
        let caret = lines[0].len() + 1 + lines[1].len();
        out.push(Intention { title: "Ajouter un PHPDoc", edits: vec![(start.min(line_start)..line_start, text)], caret: Some((0, caret)) });
    }
}

/// Un bloc `/** … */` qui ne contient que des consignes aux outils : ces lignes (sans « * »),
/// sinon `None` (un vrai PHPDoc).
fn tool_tags_only(doc: &str) -> Option<Vec<String>> {
    let body = doc.trim().strip_prefix("/**")?.strip_suffix("*/")?;
    let lines: Vec<String> = body.lines().map(|l| l.trim().trim_start_matches('*').trim().to_string()).filter(|l| !l.is_empty()).collect();
    let tool = |l: &String| ["@noinspection", "@phpstan-ignore", "@psalm-suppress", "@phpcs", "@codeCoverageIgnore", "@SuppressWarnings"].iter().any(|t| l.starts_with(t));
    (!lines.is_empty() && lines.iter().all(tool)).then_some(lines)
}

// ------------------------------------------------------------------ JavaScript

fn mentions(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(i, _)| {
        let b = text.as_bytes();
        let before = i.checked_sub(1).map(|j| b[j]);
        let after = b.get(i + word.len()).copied();
        let w = |c: Option<u8>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'$');
        !w(before) && !w(after)
    })
}

fn js_specific(cx: &Ctx, out: &mut Vec<Intention>) {
    if let Some(v) = cx.find(|n| n.kind() == "variable_declaration")
        && cx.text(v).starts_with("var")
    {
        let r = v.start_byte()..v.start_byte() + 3;
        out.push(Intention::new("Remplacer var par let", r.clone(), "let".into()));
        let all_init = named_children(v).iter().filter(|d| d.kind() == "variable_declarator").all(|d| d.child_by_field_name("value").is_some());
        if all_init {
            out.push(Intention::new("Remplacer var par const", r, "const".into()));
        }
    }
    if let Some(f) = cx.find(|n| n.kind() == "function_expression" || (n.kind() == "function" && n.is_named()))
        && f.child_by_field_name("name").is_none()
        && let (Some(params), Some(body)) = (f.child_by_field_name("parameters"), f.child_by_field_name("body"))
    {
        let bt = cx.text(body);
        if !mentions(bt, "this") && !mentions(bt, "arguments") && !cx.text(f).starts_with("function*") {
            let asyn = if cx.text(f).starts_with("async") { "async " } else { "" };
            let stmts = named_children(body);
            let new_body = match stmts.as_slice() {
                [r] if r.kind() == "return_statement" => match named_children(*r).first() {
                    Some(e) if cx.text(*e).starts_with('{') => format!("({})", cx.text(*e)),
                    Some(e) => cx.text(*e).to_string(),
                    None => bt.to_string(),
                },
                _ => bt.to_string(),
            };
            out.push(Intention::new("Convertir en fonction fléchée", f.byte_range(), format!("{asyn}{} => {new_body}", cx.text(params))));
        }
    }
    if let Some(a) = cx.find(|n| n.kind() == "arrow_function")
        && let Some(body) = a.child_by_field_name("body")
    {
        let indent = cx.indent_at(a.start_byte());
        let unit = cx.unit(&indent);
        if body.kind() == "statement_block" {
            let stmts = named_children(body);
            if let [r] = stmts.as_slice()
                && r.kind() == "return_statement"
                && let Some(e) = named_children(*r).first()
            {
                let et = cx.text(*e);
                let et = if et.starts_with('{') { format!("({et})") } else { et.to_string() };
                out.push(Intention::new("Convertir en corps d'expression", body.byte_range(), et));
            }
        } else {
            let mut et = cx.text(body);
            if body.kind() == "parenthesized_expression" && et.starts_with("({") && et.ends_with(')') {
                et = &et[1..et.len() - 1];
            }
            out.push(Intention::new("Convertir en corps de bloc", body.byte_range(), format!("{{\n{indent}{unit}return {et};\n{indent}}}")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::Syntax;

    /// Applique l'action `title` au curseur marqué par « | ».
    fn run(lang: Language, src: &str, title: &str) -> Option<String> {
        let pos = src.find('|').unwrap();
        let src = src.replacen('|', "", 1);
        let rope = ropey::Rope::from_str(&src);
        let syntax = Syntax::new(lang, &rope).unwrap();
        let tree = syntax.tree().unwrap();
        let list = available(lang, tree.root_node(), src.as_bytes(), pos);
        let i = list.into_iter().find(|i| i.title == title)?;
        let mut out = src.clone();
        for (r, t) in i.edits.iter().rev() {
            out.replace_range(r.clone(), t);
        }
        Some(out)
    }

    #[test]
    fn php_strings() {
        let p = Language::Php;
        assert_eq!(run(p, "<?php $a = 'it\\'s |$x \"q\"';", "Remplacer les apostrophes par des guillemets").unwrap(), "<?php $a = \"it's \\$x \\\"q\\\"\";");
        assert_eq!(run(p, "<?php $a = \"a|b 'c' \\$d\";", "Remplacer les guillemets par des apostrophes").unwrap(), "<?php $a = 'ab \\'c\\' $d';");
        assert_eq!(run(p, "<?php $a = \"a|b\\n\";", "Remplacer les guillemets par des apostrophes").unwrap(), "<?php $a = 'ab' . \"\\n\";");
        assert_eq!(run(p, "<?php $a = 'ab|cd';", "Couper la chaîne ici").unwrap(), "<?php $a = 'ab' . 'cd';");
        assert_eq!(run(p, "<?php $a = 'Bonjour ' . $nom| . ' !';", "Remplacer la concaténation par une interpolation").unwrap(), "<?php $a = \"Bonjour {$nom} !\";");
        assert_eq!(run(p, "<?php $a = \"Bon|jour $nom et {$u->name}\";", "Remplacer les guillemets par des apostrophes").unwrap(), "<?php $a = 'Bonjour ' . $nom . ' et ' . $u->name;");
        assert_eq!(run(p, "<?php $a = \"|Total : {$t['ht']} €\\n\";", "Remplacer les guillemets par des apostrophes").unwrap(), "<?php $a = 'Total : ' . $t['ht'] . ' €' . \"\\n\";");
        assert_eq!(run(p, "<?php $a = \"|l'id $row[id]\";", "Remplacer les guillemets par des apostrophes").unwrap(), "<?php $a = 'l\\'id ' . $row['id'];");
        assert_eq!(run(p, "<?php $a = 'a' .| 'b';", "Joindre les chaînes").unwrap(), "<?php $a = 'ab';");
    }

    #[test]
    fn php_code() {
        let p = Language::Php;
        assert_eq!(run(p, "<?php if ($a =|= 1) { f(); } else { g(); }", "Inverser la condition du if").unwrap(), "<?php if ($a != 1) { g(); } else { f(); }");
        assert_eq!(run(p, "<?php if (ok|($a)) { f(); } else { g(); }", "Inverser la condition du if").unwrap(), "<?php if (!ok($a)) { g(); } else { f(); }");
        assert_eq!(run(p, "<?php $b = $a <| 3;", "Inverser les opérandes").unwrap(), "<?php $b = 3 > $a;");
        assert_eq!(run(p, "<?php $b = $a =|= 3;", "Remplacer == par ===").unwrap(), "<?php $b = $a === 3;");
        assert_eq!(run(p, "<?php\nif| ($a) f();\n", "Ajouter des accolades").unwrap(), "<?php\nif ($a) {\n    f();\n}\n");
        assert_eq!(run(p, "<?php\nif| ($a) {\n    f();\n}\n", "Retirer les accolades").unwrap(), "<?php\nif ($a)\n    f();\n");
        assert_eq!(run(p, "<?php $x = arr|ay(1, 'a' => 2);", "Utiliser la syntaxe courte des tableaux").unwrap(), "<?php $x = [1, 'a' => 2];");
        assert_eq!(run(p, "<?php $x = isset($a['k']) |? $a['k'] : 0;", "Remplacer par l'opérateur ??").unwrap(), "<?php $x = $a['k'] ?? 0;");
        assert_eq!(
            run(p, "<?php\nclass A {\n    public function f|(int $a, $b = 2): string { return ''; }\n}", "Ajouter un PHPDoc").unwrap(),
            "<?php\nclass A {\n    /**\n     * \n     *\n     * @param int $a\n     * @param mixed $b\n     * @return string\n     */\n    public function f(int $a, $b = 2): string { return ''; }\n}"
        );
        // Un bloc de consignes seules (@noinspection) : repris dans le nouveau PHPDoc.
        assert_eq!(
            run(p, "<?php\nclass A {\n    /** @noinspection PhpUnused */\n    public function f|(int $a): int { return 1; }\n}", "Ajouter un PHPDoc").unwrap(),
            "<?php\nclass A {\n    /**\n     * \n     *\n     * @param int $a\n     * @return int\n     * @noinspection PhpUnused\n     */\n    public function f(int $a): int { return 1; }\n}"
        );
        // Un vrai PHPDoc : rien n'est proposé.
        assert!(run(p, "<?php\nclass A {\n    /** Fait f. */\n    public function f|(int $a): int { return 1; }\n}", "Ajouter un PHPDoc").is_none());
    }

    #[test]
    fn js() {
        let j = Language::JavaScript;
        assert_eq!(run(j, "let a = 'x|' + b + \"y\";", "Remplacer la concaténation par un gabarit").unwrap(), "let a = `x${b}y`;");
        assert_eq!(run(j, "let a = `x|${b + 1}y`;", "Remplacer le gabarit par une concaténation").unwrap(), "let a = 'x' + (b + 1) + 'y';");
        assert_eq!(run(j, "let a = 'it\\'s| \"q\"';", "Remplacer les apostrophes par des guillemets").unwrap(), "let a = \"it's \\\"q\\\"\";");
        assert_eq!(run(j, "va|r a = 1;", "Remplacer var par const").unwrap(), "const a = 1;");
        assert_eq!(run(j, "f(func|tion (x) { return x * 2; });", "Convertir en fonction fléchée").unwrap(), "f((x) => x * 2);");
        assert_eq!(run(j, "f((x) =|> x * 2);", "Convertir en corps de bloc").unwrap(), "f((x) => {\n    return x * 2;\n});");
        assert!(run(j, "f(func|tion () { return this.x; });", "Convertir en fonction fléchée").is_none());
    }

    /// Sur un fil à la pile courte, comme les fils de travail.
    fn run_small(lang: Language, src: String, title: &'static str) -> Option<String> {
        std::thread::Builder::new().stack_size(256 << 10).spawn(move || run(lang, &src, title)).unwrap().join().unwrap()
    }

    #[test]
    fn deep_trees_do_not_overflow_the_stack() {
        const N: usize = 20_000;
        // `'a' . 'b' . …` : un arbre aussi profond que la chaîne est longue.
        let out = run_small(Language::Php, format!("<?php\n$s = '|a'{};", " . 'b'".repeat(N)), "Joindre les chaînes").unwrap();
        assert_eq!(out, format!("<?php\n$s = 'a{}';", "b".repeat(N)));
        let out = run_small(Language::JavaScript, format!("const s = '|a'{};", " + 'b'".repeat(N)), "Joindre les chaînes").unwrap();
        assert_eq!(out, format!("const s = 'a{}';", "b".repeat(N)));
        // Une condition entre des milliers de parenthèses.
        let (open, close) = ("(".repeat(N), ")".repeat(N));
        let out = run_small(Language::Php, format!("<?php\ni|f ({open}$a == 1{close}) {{ x(); }} else {{ y(); }}"), "Inverser la condition du if").unwrap();
        assert_eq!(out, format!("<?php\nif ($a != 1) {{ y(); }} else {{ x(); }}"));
    }
}
