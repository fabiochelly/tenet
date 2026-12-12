//! Les membres d'une classe PHP (méthodes, propriétés, constantes) : les monter vers la
//! classe parente, les descendre vers les classes filles, extraire une interface ou une
//! classe abstraite de ses méthodes publiques. Les outils communs aux refactorisations de
//! déclarations (lignes entières, PHPDoc, réindentation, remplacement minimal) sont ici.

use super::*;

// ------------------------------------------------------------------ outils communs

/// Un avertissement : une clé de traduction (« {} » remplis dans l'ordre) et ses valeurs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warning {
    pub key: &'static str,
    pub args: Vec<String>,
}

fn warn(key: &'static str, args: &[&str]) -> Warning {
    Warning { key, args: args.iter().map(|s| s.to_string()).collect() }
}

impl Warning {
    /// Le texte français (les tests, et à défaut de traduction).
    pub fn french(&self) -> String {
        let mut out = String::new();
        let mut args = self.args.iter();
        let mut rest = self.key;
        while let Some(i) = rest.find("{}") {
            out.push_str(&rest[..i]);
            out.push_str(args.next().map_or("", String::as_str));
            rest = &rest[i + 2..];
        }
        out.push_str(rest);
        out
    }
}

/// Le début d'une déclaration, PHPDoc et commentaires collés au-dessus compris.
pub(super) fn with_doc(src: &[u8], n: Node) -> usize {
    let mut start = n.start_byte();
    let mut prev = n.prev_sibling();
    while let Some(p) = prev {
        if p.kind() != "comment" {
            break;
        }
        if slice(src, p.end_byte()..start).matches('\n').count() > 1 {
            break;
        }
        start = p.start_byte();
        prev = p.prev_sibling();
    }
    start
}

/// Les lignes entières de `a..b` (fin de ligne comprise) quand rien d'autre n'y est écrit.
pub(super) fn whole_lines(src: &[u8], a: usize, b: usize) -> Range<usize> {
    let (mut a, mut b) = (a, b);
    let ls = line_start(src, a);
    if src[ls..a].iter().all(|c| *c == b' ' || *c == b'\t') {
        a = ls;
    }
    let le = line_end(src, b);
    if src[b..le].iter().all(|c| c.is_ascii_whitespace()) {
        b = (le + 1).min(src.len());
    }
    a..b
}

fn blank_line_at(src: &[u8], at: usize) -> Option<usize> {
    if at >= src.len() {
        return None;
    }
    let le = line_end(src, at);
    src[at..le].iter().all(|c| c.is_ascii_whitespace()).then(|| (le + 1).min(src.len()))
}

/// Ce qu'on retire pour supprimer une déclaration (lignes `r`) : une ligne vide en trop avec,
/// pour ne pas laisser deux lignes vides de suite ni une ligne vide contre une accolade.
pub(super) fn removal(src: &[u8], r: Range<usize>) -> Range<usize> {
    let (a, b) = (r.start, r.end);
    if b > src.len() || a > 0 && src[a - 1] != b'\n' {
        return r;
    }
    // Les lignes vides juste après, et juste avant.
    let mut after = b;
    while let Some(e) = blank_line_at(src, after) {
        if e == after {
            break;
        }
        after = e;
    }
    let mut before = a;
    while before > 0 {
        let s = line_start(src, before - 1);
        if !slice(src, s..before).trim().is_empty() {
            break;
        }
        before = s;
    }
    let prev = if before == 0 { "" } else { slice(src, line_start(src, before - 1)..before - 1).trim() };
    let next = slice(src, after..line_end(src, after)).trim();
    let opening = before == 0 || prev.ends_with('{') || prev.ends_with(':') || prev.starts_with("<?php");
    if opening {
        // Rien au-dessus : les lignes vides du dessous partent aussi.
        return a..after;
    }
    if next.starts_with('}') || after >= src.len() {
        return before..after;
    }
    if before < a && after > b {
        return a..after;
    }
    a..b
}

/// Le texte réindenté : le retrait commun ôté, `indent` ajouté à chaque ligne non vide.
pub(super) fn reindent_text(s: &str, indent: &str) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    let strip = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    lines
        .iter()
        .map(|l| if l.trim().is_empty() { String::new() } else { format!("{indent}{}", &l[strip.min(l.len() - l.trim_start().len())..]) })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Le plus petit remplacement qui change `old` en `new` (préfixe et suffixe communs gardés).
pub fn minimal_edit(old: &str, new: &str) -> Option<(Range<usize>, String)> {
    if old == new {
        return None;
    }
    let (a, b) = (old.as_bytes(), new.as_bytes());
    let mut p = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(p) || !new.is_char_boundary(p) {
        p -= 1;
    }
    let max = a.len().min(b.len()) - p;
    let mut s = a.iter().rev().zip(b.iter().rev()).take(max).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(a.len() - s) || !new.is_char_boundary(b.len() - s) {
        s -= 1;
    }
    Some((p..a.len() - s, new[p..b.len() - s].to_string()))
}

/// Les `use` de classes d'un fichier PHP : (nom local, nom complet).
pub fn php_imports(src: &str) -> Vec<(String, String)> {
    crate::imports::php_class_imports(src)
}

/// Ajoute à un texte PHP les `use` des noms complets donnés (ceux qui manquent).
pub fn add_php_uses(text: &str, fqns: &[String]) -> String {
    let mut out = text.to_string();
    for f in fqns {
        if let Some((r, t)) = crate::imports::php_add_use(&out, f, "") {
            out.replace_range(r, &t);
        }
    }
    out
}

const PHP_BUILTIN_TYPES: &[&str] = &["self", "static", "parent", "int", "float", "string", "bool", "array", "callable", "iterable", "object", "mixed", "void", "null", "never", "false", "true", "integer", "boolean", "double"];

/// Les noms complets des classes citées par des membres, vus depuis le fichier d'origine :
/// importées par un `use`, sinon de son espace de noms.
pub fn needed_imports(source: &str, classes: &[String]) -> Vec<String> {
    let imports = php_imports(source);
    let ns = crate::imports::php_file_namespace(source);
    let mut out: Vec<String> = Vec::new();
    for c in classes {
        if c.starts_with('\\') || PHP_BUILTIN_TYPES.contains(&c.to_ascii_lowercase().as_str()) {
            continue;
        }
        let first = c.split('\\').next().unwrap_or(c);
        let fqn = match imports.iter().find(|(local, _)| local.eq_ignore_ascii_case(first)) {
            Some((_, full)) => match c.split_once('\\') {
                Some((_, rest)) => format!("{full}\\{rest}"),
                None => full.clone(),
            },
            None if !ns.is_empty() => format!("{ns}\\{c}"),
            None => continue,
        };
        // Un nom qualifié relatif (Sous\Classe) s'écrit tel quel : on n'importe que les noms courts.
        if c.contains('\\') {
            continue;
        }
        if !out.iter().any(|o| o.eq_ignore_ascii_case(&fqn)) {
            out.push(fqn);
        }
    }
    out
}

// ------------------------------------------------------------------ membres d'une classe

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemberKind {
    Method,
    Property,
    Constant,
}

/// Un membre de classe (une déclaration : `const A = 1, B = 2;` en est une).
#[derive(Clone, Debug)]
pub struct Member {
    pub kind: MemberKind,
    /// Les noms déclarés (propriétés sans `$`).
    pub names: Vec<String>,
    /// Ce que la liste affiche : `public function m(int $a): int`, `private $x`, `const A`.
    pub label: String,
    /// Les lignes de la déclaration, PHPDoc compris.
    pub range: Range<usize>,
    /// Le texte de ces lignes (sans la fin de ligne finale).
    pub text: String,
    /// Le mot de visibilité dans `text` (s'il est écrit).
    pub vis_range: Option<Range<usize>>,
    pub visibility: &'static str,
    pub is_static: bool,
    pub is_abstract: bool,
    /// Les membres de la même classe qu'il utilise (`$this->x`, `self::X`, `static::m()`).
    pub deps: Vec<(MemberKind, String)>,
    /// Appelle `parent::`.
    pub uses_parent: bool,
    /// Méthode : l'en-tête sans le corps (`public function m(int $a): int`), PHPDoc à part.
    pub signature: Option<String>,
    pub doc: Option<String>,
    /// Les classes citées (telles qu'écrites) : types, `new`, `X::`, `instanceof`, `catch`.
    pub classes: Vec<String>,
}

impl Member {
    pub fn declares(&self, kind: MemberKind, name: &str) -> bool {
        self.kind == kind && self.names.iter().any(|n| if kind == MemberKind::Method { n.eq_ignore_ascii_case(name) } else { n == name })
    }

    pub fn is_constructor(&self) -> bool {
        self.kind == MemberKind::Method && self.names.first().is_some_and(|n| n.eq_ignore_ascii_case("__construct"))
    }

    /// Le nom affiché (`m()`, `$x`, `A`).
    pub fn display(&self) -> String {
        let n = self.names.join(", ");
        match self.kind {
            MemberKind::Method => format!("{n}()"),
            MemberKind::Property => self.names.iter().map(|n| format!("${n}")).collect::<Vec<_>>().join(", "),
            MemberKind::Constant => n,
        }
    }
}

/// Une classe PHP et ses membres.
#[derive(Clone, Debug)]
pub struct ClassInfo {
    pub name: String,
    /// « class », « interface », « trait » ou « enum ».
    pub kind: &'static str,
    pub is_abstract: bool,
    pub parent: Option<String>,
    pub interfaces: Vec<String>,
    pub namespace: String,
    pub members: Vec<Member>,
    /// Le début de la déclaration (`abstract`, `final` compris).
    pub decl_start: usize,
    /// Le nom de la classe.
    pub name_range: Range<usize>,
    pub base_clause: Option<Range<usize>>,
    pub interface_clause: Option<Range<usize>>,
    /// Les accolades du corps.
    pub open: usize,
    pub close: usize,
    /// Le retrait des membres.
    pub indent: String,
    /// Le retrait de la déclaration.
    pub class_indent: String,
}

impl ClassInfo {
    pub fn has(&self, kind: MemberKind, name: &str) -> bool {
        self.members.iter().any(|m| m.declares(kind, name))
    }
}

fn class_kind(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "class_declaration" => "class",
        "interface_declaration" => "interface",
        "trait_declaration" => "trait",
        "enum_declaration" => "enum",
        _ => return None,
    })
}

fn has_kid<'a>(n: Node<'a>, kind: &str) -> Option<Node<'a>> {
    let mut c = n.walk();
    n.children(&mut c).find(|ch| ch.kind() == kind)
}

/// Les classes citées sous `n`.
fn cited_classes(n: Node, src: &[u8], out: &mut Vec<String>) {
    let mut stack = vec![n];
    while let Some(x) = stack.pop() {
        if matches!(x.kind(), "name" | "qualified_name")
            && let Some(p) = x.parent()
        {
            let cited = match p.kind() {
                "named_type" | "object_creation_expression" | "type_list" | "attribute" | "base_clause" | "class_interface_clause" => true,
                "scoped_call_expression" | "scoped_property_access_expression" => field_is(p, "scope", x),
                "class_constant_access_expression" => p.named_child(0).is_some_and(|c| c.id() == x.id()),
                "binary_expression" => p.child_by_field_name("right").is_some_and(|c| c.id() == x.id()) && text(p, src).contains("instanceof"),
                _ => false,
            };
            let t = text(x, src);
            if cited && !out.iter().any(|o| o == t) {
                out.push(t.to_string());
            }
            continue;
        }
        let mut c = x.walk();
        stack.extend(x.named_children(&mut c));
    }
}

/// Les membres de la classe utilisés sous `n`.
fn member_deps(n: Node, src: &[u8]) -> (Vec<(MemberKind, String)>, bool) {
    let mut out: Vec<(MemberKind, String)> = Vec::new();
    let mut parent = false;
    let mut stack = vec![n];
    let this = |x: Option<Node>| x.is_some_and(|o| text(o, src) == "$this");
    let own_scope = |x: Option<Node>| x.is_some_and(|o| matches!(text(o, src).to_ascii_lowercase().as_str(), "self" | "static"));
    while let Some(x) = stack.pop() {
        let dep = match x.kind() {
            "member_call_expression" | "nullsafe_member_call_expression" if this(x.child_by_field_name("object")) => x.child_by_field_name("name").map(|nm| (MemberKind::Method, text(nm, src).to_string())),
            "member_access_expression" | "nullsafe_member_access_expression" if this(x.child_by_field_name("object")) => x.child_by_field_name("name").map(|nm| (MemberKind::Property, text(nm, src).to_string())),
            "scoped_call_expression" => {
                let scope = x.child_by_field_name("scope");
                if scope.is_some_and(|s| text(s, src).eq_ignore_ascii_case("parent")) {
                    parent = true;
                }
                own_scope(scope).then(|| x.child_by_field_name("name").map(|nm| (MemberKind::Method, text(nm, src).to_string()))).flatten()
            }
            "scoped_property_access_expression" => own_scope(x.child_by_field_name("scope")).then(|| x.child_by_field_name("name").map(|nm| (MemberKind::Property, text(nm, src).trim_start_matches('$').to_string()))).flatten(),
            "class_constant_access_expression" => {
                let kids = named_children(x);
                (kids.len() == 2 && own_scope(kids.first().copied())).then(|| (MemberKind::Constant, text(kids[1], src).to_string()))
            }
            _ => None,
        };
        if let Some(d) = dep
            && !out.contains(&d)
        {
            out.push(d);
        }
        let mut c = x.walk();
        stack.extend(x.named_children(&mut c));
    }
    (out, parent)
}

fn member_of(src: &[u8], m: Node) -> Option<Member> {
    let kind = match m.kind() {
        "method_declaration" => MemberKind::Method,
        "property_declaration" => MemberKind::Property,
        "const_declaration" => MemberKind::Constant,
        _ => return None,
    };
    let names: Vec<String> = match kind {
        MemberKind::Method => vec![text(m.child_by_field_name("name")?, src).to_string()],
        MemberKind::Property => named_children(m).into_iter().filter(|e| e.kind() == "property_element").filter_map(|e| e.child_by_field_name("name").or_else(|| e.named_child(0))).map(|v| text(v, src).trim_start_matches('$').to_string()).collect(),
        MemberKind::Constant => named_children(m).into_iter().filter(|e| e.kind() == "const_element").filter_map(|e| e.named_child(0)).map(|v| text(v, src).to_string()).collect(),
    };
    if names.is_empty() {
        return None;
    }
    let start = with_doc(src, m);
    let range = whole_lines(src, start, m.end_byte());
    let text_start = line_start(src, start).min(range.start);
    let text_ = slice(src, text_start..range.end).trim_end_matches('\n').to_string();
    let vis = has_kid(m, "visibility_modifier");
    let visibility = match vis.map(|v| text(v, src).to_ascii_lowercase()) {
        Some(v) if v == "private" => "private",
        Some(v) if v == "protected" => "protected",
        Some(_) => "public",
        None => "",
    };
    let vis_range = vis.map(|v| v.start_byte() - text_start..v.end_byte() - text_start);
    let body = m.child_by_field_name("body");
    let signature = (kind == MemberKind::Method).then(|| {
        let end = body.map_or(m.end_byte(), |b| b.start_byte());
        let s = slice(src, m.start_byte()..end).trim().trim_end_matches(';').trim();
        s.split_whitespace().collect::<Vec<_>>().join(" ").replace("( ", "(").replace(" )", ")")
    });
    let doc = crate::signature::doc_comment(m, src).map(str::to_string);
    let label = match kind {
        MemberKind::Method => signature.clone().unwrap_or_default(),
        _ => {
            let head: String = slice(src, m.start_byte()..m.end_byte()).split(['=', ';']).next().unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
            if names.len() > 1 { format!("{head}, …") } else { head }
        }
    };
    let (deps, uses_parent) = member_deps(m, src);
    let mut classes = Vec::new();
    cited_classes(m, src, &mut classes);
    Some(Member {
        kind,
        names,
        label,
        range,
        text: text_,
        vis_range,
        visibility,
        is_static: has_kid(m, "static_modifier").is_some(),
        is_abstract: has_kid(m, "abstract_modifier").is_some() || body.is_none() && kind == MemberKind::Method,
        deps,
        uses_parent,
        signature,
        doc,
        classes,
    })
}

fn class_info(src: &[u8], root: Node, c: Node) -> Option<ClassInfo> {
    let kind = class_kind(c.kind())?;
    let name_node = c.child_by_field_name("name")?;
    let body = c.child_by_field_name("body")?;
    let (open, close) = (body.start_byte(), body.end_byte().saturating_sub(1));
    if src.get(close) != Some(&b'}') {
        return None;
    }
    let names = |x: Node| -> Vec<String> { named_children(x).into_iter().filter(|y| matches!(y.kind(), "name" | "qualified_name")).map(|y| text(y, src).to_string()).collect() };
    let base = has_kid(c, "base_clause");
    let ifaces = has_kid(c, "class_interface_clause");
    let mut members = Vec::new();
    let mut indent = None;
    for m in named_children(body) {
        if let Some(mm) = member_of(src, m) {
            members.push(mm);
        }
        if indent.is_none() && m.kind() != "comment" && starts_line(src, m.start_byte()) {
            indent = Some(indent_at(src, m.start_byte()));
        }
    }
    let class_indent = indent_at(src, c.start_byte());
    let unit = indent_unit(src);
    let mut ns = String::new();
    for n in named_children(root) {
        if n.kind() == "namespace_definition"
            && let Some(nm) = n.child_by_field_name("name")
            && n.start_byte() < c.start_byte()
        {
            ns = text(nm, src).to_string();
        }
    }
    Some(ClassInfo {
        name: text(name_node, src).to_string(),
        kind,
        is_abstract: has_kid(c, "abstract_modifier").is_some(),
        parent: base.and_then(|b| names(b).into_iter().next()).filter(|_| kind == "class"),
        interfaces: ifaces.map(names).unwrap_or_default(),
        namespace: ns,
        members,
        decl_start: c.start_byte(),
        name_range: name_node.byte_range(),
        base_clause: base.map(|b| b.byte_range()),
        interface_clause: ifaces.map(|b| b.byte_range()),
        open,
        close,
        indent: indent.unwrap_or_else(|| format!("{class_indent}{unit}")),
        class_indent,
    })
}

/// La classe PHP (interface, trait) sous le curseur.
pub fn class_at(lang: Language, root: Node, src: &[u8], pos: usize) -> Option<ClassInfo> {
    if lang != Language::Php {
        return None;
    }
    let n = root.descendant_for_byte_range(pos, pos)?;
    let c = ancestors_in(root, n).find(|a| class_kind(a.kind()).is_some())?;
    class_info(src, root, c)
}

/// La classe de ce nom dans le fichier.
pub fn class_named(lang: Language, root: Node, src: &[u8], name: &str) -> Option<ClassInfo> {
    if lang != Language::Php {
        return None;
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if class_kind(n.kind()).is_some() && n.child_by_field_name("name").is_some_and(|nm| text(nm, src).eq_ignore_ascii_case(crate::hierarchy::short_name(name))) {
            return class_info(src, root, n);
        }
        if matches!(n.kind(), "program" | "namespace_definition" | "compound_statement" | "declaration_list") || n.kind() == "program" {
            stack.extend(named_children(n));
        }
    }
    None
}

/// Le curseur est-il sur le nom de la classe ou sur celui d'un membre ? (Alt-Entrée.)
/// Sans analyser la classe (`class_info` relit tous ses membres : 30 ms pour une classe de
/// 4 600 lignes, à chaque Alt-Entrée) : le nœud sous le curseur et ses ancêtres suffisent.
pub fn on_class_or_member_name(lang: Language, root: Node, src: &[u8], pos: usize) -> bool {
    let _ = src;
    if lang != Language::Php {
        return false;
    }
    let Some(n0) = root.descendant_for_byte_range(pos, pos) else { return false };
    let Some(c) = ancestors_in(root, n0).find(|a| class_kind(a.kind()).is_some()) else { return false };
    if c.child_by_field_name("name").is_some_and(|nm| nm.start_byte() <= pos && pos <= nm.end_byte()) {
        return true;
    }
    let Some(n) = root.descendant_for_byte_range(pos, pos) else { return false };
    let n = if n.kind() == "name" && n.parent().is_some_and(|p| p.kind() == "variable_name") { n.parent().unwrap_or(n) } else { n };
    n.parent().is_some_and(|p| (p.kind() == "method_declaration" && field_is(p, "name", n)) || p.kind() == "property_element" || p.kind() == "const_element") && ancestors_in(root, n).filter(|a| class_kind(a.kind()).is_some()).count() == 1
}

/// Ce qu'Alt-Entrée propose sur une classe, lu dans l'arbre sans `class_info` : (une classe,
/// pas une interface ni un trait ; elle a un parent ; elle a des méthodes publiques à extraire).
pub fn quick_offers(lang: Language, root: Node, src: &[u8], pos: usize) -> Option<(bool, bool)> {
    if lang != Language::Php {
        return None;
    }
    let n = root.descendant_for_byte_range(pos, pos)?;
    let c = ancestors_in(root, n).find(|a| class_kind(a.kind()).is_some())?;
    if c.kind() != "class_declaration" {
        return None;
    }
    let parent = has_kid(c, "base_clause").is_some();
    // Comme `interface_candidates` : une méthode publique (ou sans visibilité), hors __construct
    // et méthodes magiques.
    let public = c.child_by_field_name("body").is_some_and(|b| {
        named_children(b).into_iter().filter(|m| m.kind() == "method_declaration").any(|m| {
            let vis_ok = has_kid(m, "visibility_modifier").is_none_or(|v| text(v, src).eq_ignore_ascii_case("public"));
            let name_ok = m.child_by_field_name("name").is_some_and(|nm| !text(nm, src).starts_with("__"));
            vis_ok && name_ok
        })
    });
    Some((parent, public))
}

/// Le membre sous le curseur (à cocher d'office dans la liste).
pub fn member_at(info: &ClassInfo, pos: usize) -> Option<usize> {
    info.members.iter().position(|m| m.range.contains(&pos))
}

/// Les textes des membres, réindentés pour la classe cible ; `private` devient `protected`
/// quand on monte (la classe d'origine en hérite encore).
fn member_texts(from: &ClassInfo, picks: &[usize], to_indent: &str, widen_private: bool) -> Vec<String> {
    picks
        .iter()
        .filter_map(|&i| from.members.get(i))
        .map(|m| {
            let mut t = m.text.clone();
            if widen_private
                && m.visibility == "private"
                && let Some(r) = m.vis_range.clone()
            {
                t.replace_range(r, "protected");
            }
            reindent_text(&t, to_indent)
        })
        .collect()
}

/// L'insertion de membres à la fin du corps d'une classe.
fn insert_members(src: &[u8], to: &ClassInfo, texts: &[String]) -> (Range<usize>, String) {
    let joined = texts.join("\n\n");
    let inner = slice(src, to.open + 1..to.close);
    if inner.trim().is_empty() {
        return (to.open + 1..to.close, format!("\n{joined}\n{}", to.class_indent));
    }
    if starts_line(src, to.close) {
        let at = line_start(src, to.close);
        return (at..at, format!("\n{joined}\n"));
    }
    (to.close..to.close, format!("\n\n{joined}\n{}", to.class_indent))
}

/// Les suppressions des membres choisis de la classe d'origine.
fn remove_members(src: &[u8], from: &ClassInfo, picks: &[usize]) -> Edits {
    let mut ranges: Vec<Range<usize>> = picks.iter().filter_map(|&i| from.members.get(i)).map(|m| m.range.clone()).collect();
    ranges.sort_by_key(|r| r.start);
    // Des membres voisins : une seule plage (les lignes vides qui les séparent comprises).
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in ranges {
        if let Some(last) = merged.last_mut()
            && slice(src, last.end..r.start).trim().is_empty()
        {
            last.end = r.end;
            continue;
        }
        merged.push(r);
    }
    merged.into_iter().map(|r| (removal(src, r), String::new())).collect()
}

/// Ce que les membres choisis utilisent sans le suivre, et ce qui, resté, utilise un membre
/// déplacé. `up` : vers la classe parente (sinon vers les filles) ; `target` : son nom.
pub fn dependency_warnings(from: &ClassInfo, picks: &[usize], up: bool, target: Option<&ClassInfo>) -> Vec<Warning> {
    let mut out = Vec::new();
    let picked = |m: &Member| picks.iter().any(|&i| std::ptr::eq(&from.members[i], m));
    let tname = target.map_or(String::new(), |t| t.name.clone());
    for &i in picks {
        let Some(m) = from.members.get(i) else { continue };
        if up {
            for (k, n) in &m.deps {
                let in_target = target.is_some_and(|t| t.has(*k, n));
                let stays = from.members.iter().any(|o| !picked(o) && o.declares(*k, n));
                if stays && !in_target {
                    let shown = match k {
                        MemberKind::Method => format!("{n}()"),
                        MemberKind::Property => format!("${n}"),
                        MemberKind::Constant => n.clone(),
                    };
                    out.push(warn("Le membre « {} » utilise « {} », qui reste dans « {} »", &[&m.display(), &shown, &from.name]));
                }
            }
            if m.uses_parent {
                out.push(warn("Le membre « {} » appelle parent:: : vérifiez qu'il garde son sens dans « {} »", &[&m.display(), &tname]));
            }
            if let Some(t) = target {
                for n in &m.names {
                    if t.has(m.kind, n) {
                        out.push(warn("Le membre « {} » existe déjà dans « {} » : il n'est pas déplacé", &[&m.display(), &t.name]));
                        break;
                    }
                }
            }
        } else {
            for o in from.members.iter().filter(|o| !picked(o)) {
                if m.names.iter().any(|n| o.deps.iter().any(|(k, d)| *k == m.kind && if *k == MemberKind::Method { d.eq_ignore_ascii_case(n) } else { d == n })) {
                    out.push(warn("Le membre « {} » est utilisé par « {} », qui reste dans « {} »", &[&m.display(), &o.display(), &from.name]));
                }
            }
        }
    }
    out
}

/// Monte des membres vers la classe parente : les remplacements de la classe d'origine et
/// ceux de la parente (mêmes positions si c'est le même fichier : remplacements disjoints).
/// Les membres que la parente a déjà restent en place.
pub fn pull_up(src: &[u8], from: &ClassInfo, picks: &[usize], target_src: &[u8], to: &ClassInfo) -> Res<(Edits, Edits)> {
    if to.kind != "class" {
        return Err("La classe parente n'est pas une classe");
    }
    let picks: Vec<usize> = picks.iter().copied().filter(|&i| from.members.get(i).is_some_and(|m| !m.names.iter().any(|n| to.has(m.kind, n)))).collect();
    if picks.is_empty() {
        return Err("Aucun membre à déplacer");
    }
    let texts = member_texts(from, &picks, &to.indent, true);
    let mut target: Edits = vec![insert_members(target_src, to, &texts)];
    // Une méthode abstraite rend la parente abstraite.
    if !to.is_abstract && picks.iter().any(|&i| from.members[i].is_abstract) {
        target.push((to.decl_start..to.decl_start, "abstract ".into()));
    }
    Ok((remove_members(src, from, &picks), target))
}

/// Descend des membres vers une classe fille : ses remplacements (rien si elle a déjà tout).
pub fn push_into(target_src: &[u8], from: &ClassInfo, picks: &[usize], to: &ClassInfo) -> Edits {
    let picks: Vec<usize> = picks.iter().copied().filter(|&i| from.members.get(i).is_some_and(|m| !m.names.iter().any(|n| to.has(m.kind, n)))).collect();
    if picks.is_empty() {
        return Vec::new();
    }
    vec![insert_members(target_src, to, &member_texts(from, &picks, &to.indent, false))]
}

/// Les classes filles qui déclarent déjà un membre descendu : elles gardent le leur.
pub fn push_conflicts(from: &ClassInfo, picks: &[usize], to: &ClassInfo) -> Vec<Warning> {
    let mut out = Vec::new();
    for &i in picks {
        let Some(m) = from.members.get(i) else { continue };
        if m.names.iter().any(|n| to.has(m.kind, n)) {
            out.push(warn("La classe « {} » déclare déjà « {} » : elle garde la sienne", &[&to.name, &m.display()]));
        }
    }
    out
}

/// Retire les membres descendus de la classe d'origine.
pub fn push_down(src: &[u8], from: &ClassInfo, picks: &[usize]) -> Res<Edits> {
    if picks.is_empty() {
        return Err("Aucun membre à déplacer");
    }
    Ok(remove_members(src, from, picks))
}

// ------------------------------------------------------------------ extraire une interface

/// Les méthodes qu'une interface peut reprendre : publiques, ni constructeur ni abstraites
/// d'une interface.
pub fn interface_candidates(info: &ClassInfo) -> Vec<usize> {
    info.members.iter().enumerate().filter(|(_, m)| m.kind == MemberKind::Method && matches!(m.visibility, "public" | "") && !m.is_constructor() && !m.names[0].starts_with("__")).map(|(i, _)| i).collect()
}

/// Un nom de classe PHP valide.
pub fn valid_class_name(name: &str) -> bool {
    let mut cs = name.chars();
    cs.next().is_some_and(|c| c.is_alphabetic() || c == '_') && cs.all(|c| c.is_alphanumeric() || c == '_')
}

/// Extrait une interface (ou une classe abstraite) des méthodes choisies : le texte du
/// nouveau fichier, et les remplacements de la classe d'origine (`implements`, `extends`).
pub fn extract_interface(src: &[u8], info: &ClassInfo, picks: &[usize], name: &str, abstract_class: bool) -> Res<(String, Edits)> {
    let name = name.trim();
    if !valid_class_name(name) {
        return Err("Nom invalide");
    }
    if name.eq_ignore_ascii_case(&info.name) || info.interfaces.iter().any(|i| crate::hierarchy::short_name(i).eq_ignore_ascii_case(name)) {
        return Err("Ce nom est déjà pris");
    }
    if info.kind != "class" {
        return Err("Placez le curseur dans une classe");
    }
    if picks.is_empty() {
        return Err("Choisissez au moins une méthode");
    }
    let unit = indent_unit(src);
    let mut body: Vec<String> = Vec::new();
    let mut classes: Vec<String> = Vec::new();
    for &i in picks {
        let Some(m) = info.members.get(i) else { continue };
        let Some(sig) = &m.signature else { continue };
        let sig: String = sig.split(' ').filter(|w| !matches!(w.to_ascii_lowercase().as_str(), "abstract" | "final")).collect::<Vec<_>>().join(" ");
        let sig = if m.visibility.is_empty() { format!("public {sig}") } else { sig };
        let decl = if abstract_class { format!("abstract {sig};") } else { format!("{sig};") };
        let mut t = String::new();
        if let Some(d) = &m.doc {
            t.push_str(&reindent_text(d, &unit));
            t.push('\n');
        }
        t.push_str(&format!("{unit}{decl}"));
        body.push(t);
        classes.extend(m.classes.iter().cloned());
    }
    let source = slice(src, 0..src.len());
    // Les `use` du fichier d'origine que les signatures citent.
    let imports = php_imports(source);
    let mut uses: Vec<String> = Vec::new();
    for c in &classes {
        let first = c.trim_start_matches('?').split('\\').next().unwrap_or(c);
        if let Some((_, fqn)) = imports.iter().find(|(l, _)| l.eq_ignore_ascii_case(first))
            && !uses.contains(fqn)
        {
            uses.push(fqn.clone());
        }
    }
    let mut parent_use = None;
    let mut edits: Edits = Vec::new();
    let head = if abstract_class {
        match (&info.parent, &info.base_clause) {
            (Some(p), Some(b)) => {
                // La classe abstraite prend la place de la parente.
                if let Some((_, fqn)) = imports.iter().find(|(l, _)| l.eq_ignore_ascii_case(p)) {
                    parent_use = Some(fqn.clone());
                }
                edits.push((b.clone(), format!("extends {name}")));
                format!("abstract class {name} extends {p}")
            }
            _ => {
                edits.push((info.name_range.end..info.name_range.end, format!(" extends {name}")));
                format!("abstract class {name}")
            }
        }
    } else {
        match &info.interface_clause {
            Some(r) => edits.push((r.end..r.end, format!(", {name}"))),
            None => {
                let at = info.base_clause.as_ref().map_or(info.name_range.end, |b| b.end);
                edits.push((at..at, format!(" implements {name}")));
            }
        }
        format!("interface {name}")
    };
    if let Some(p) = parent_use
        && !uses.contains(&p)
    {
        uses.push(p);
    }
    uses.sort_by_key(|u| u.to_ascii_lowercase());
    let mut file = String::from("<?php\n\n");
    if source.contains("declare(strict_types=1)") {
        file.push_str("declare(strict_types=1);\n\n");
    }
    if !info.namespace.is_empty() {
        file.push_str(&format!("namespace {};\n\n", info.namespace));
    }
    for u in &uses {
        file.push_str(&format!("use {u};\n"));
    }
    if !uses.is_empty() {
        file.push('\n');
    }
    file.push_str(&format!("{head}\n{{\n{}\n}}\n", body.join("\n\n")));
    Ok((file, edits))
}

/// Le chemin (relatif à la racine) d'une classe selon l'autoload PSR-4 de composer.json ;
/// le préfixe le plus long l'emporte. None : aucun préfixe ne couvre l'espace de noms.
pub fn psr4_path(composer_json: &str, fqn: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(composer_json).ok()?;
    let fqn = fqn.trim_start_matches('\\');
    let mut best: Option<(usize, String)> = None;
    for section in ["autoload", "autoload-dev"] {
        let Some(map) = v.get(section).and_then(|a| a.get("psr-4")).and_then(|p| p.as_object()) else { continue };
        for (prefix, dirs) in map {
            let p = prefix.trim_start_matches('\\');
            let matches = p.is_empty() || fqn.len() > p.len() && fqn[..p.len()].eq_ignore_ascii_case(p) && (p.ends_with('\\') || fqn[p.len()..].starts_with('\\'));
            if !matches {
                continue;
            }
            let dir = match dirs {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Array(a) => a.first().and_then(|x| x.as_str()).unwrap_or("").to_string(),
                _ => continue,
            };
            let rest = fqn[p.len()..].trim_start_matches('\\').replace('\\', "/");
            let dir = dir.trim_end_matches('/');
            let path = if dir.is_empty() || dir == "." { format!("{rest}.php") } else { format!("{dir}/{rest}.php") };
            if best.as_ref().is_none_or(|(l, _)| p.len() > *l) {
                best = Some((p.len(), path));
            }
        }
    }
    best.map(|b| b.1)
}
