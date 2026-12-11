//! Générer (Alt-Inser), à la manière d'IntelliJ : constructeur, accesseurs, méthodes à
//! implémenter ou à redéfinir, `__toString`, `__init__`, `__repr__`, champs de dataclass…
//! Le code suit les habitudes du fichier : indentation, accolade de méthode sur sa ligne ou
//! non, noms en snake_case ou camelCase, types déclarés ou non, setters chaînables.
//!
//! `entries` liste ce qui est possible au curseur (avec, pour chaque entrée, les champs ou
//! méthodes à cocher) ; `generate` produit les remplacements (octets) pour un choix.

use std::ops::Range;

use tree_sitter::{Node, Parser, Tree};

use crate::Language;
use crate::phptypes::{self, Classes, MemberKind, Vis};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    PhpConstructor,
    PhpGetters,
    PhpSetters,
    PhpAccessors,
    PhpImplement,
    PhpOverride,
    PhpToString,
    PhpDoc,
    PyInit,
    PyRepr,
    PyDataclass,
    JsConstructor,
    JsGetters,
}

impl Kind {
    /// Libellé français (clé de traduction).
    pub fn title(self) -> &'static str {
        match self {
            Kind::PhpConstructor | Kind::JsConstructor => "Constructeur",
            Kind::PhpGetters | Kind::JsGetters => "Getters",
            Kind::PhpSetters => "Setters",
            Kind::PhpAccessors => "Getters et setters",
            Kind::PhpImplement => "Implémenter les méthodes",
            Kind::PhpOverride => "Redéfinir des méthodes",
            Kind::PhpToString => "__toString()",
            Kind::PhpDoc => "PHPDoc de la fonction",
            Kind::PyInit => "__init__()",
            Kind::PyRepr => "__repr__()",
            Kind::PyDataclass => "Champs de dataclass",
        }
    }
}

/// Une case à cocher : un champ ou une méthode.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: String,
    pub checked: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    pub items: Vec<Item>,
    /// Options (libellé français, valeur par défaut).
    pub options: Vec<(&'static str, bool)>,
}

/// Le résultat : remplacements en octets, et le curseur (octet dans le texte final).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Output {
    pub edits: Vec<(Range<usize>, String)>,
    pub caret: Option<usize>,
}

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

/// La classe qui contient l'octet `pos`.
fn class_at<'t>(root: Node<'t>, pos: usize, kinds: &[&str]) -> Option<Node<'t>> {
    // Au bout d'une classe (fin de son dernier membre), l'octet d'avant y est encore.
    // Ancêtres calculés d'un coup (`parent` en boucle est quadratique sur un arbre profond).
    for p in [pos, pos.saturating_sub(1)] {
        let Some(n) = root.descendant_for_byte_range(p, p) else { continue };
        if let Some(&x) = crate::syntax::ancestors(root, n).iter().find(|x| kinds.contains(&x.kind())) {
            return Some(x);
        }
    }
    None
}

/// Un niveau d'indentation du fichier (tabulation, ou le plus petit retrait en espaces).
pub fn indent_unit(src: &str) -> String {
    let (mut tabs, mut spaced) = (0, 0);
    let mut widths = [0usize; 9];
    for l in src.lines().take(3000) {
        if l.trim().is_empty() || l.trim_start().starts_with('*') {
            continue;
        }
        if l.starts_with('\t') {
            tabs += 1;
        } else {
            let n = l.chars().take_while(|c| *c == ' ').count();
            if n >= 2 {
                spaced += 1;
                for (w, count) in widths.iter_mut().enumerate().skip(2) {
                    if n % w == 0 {
                        *count += 1;
                    }
                }
            }
        }
    }
    if tabs > spaced {
        return "\t".into();
    }
    // La plus grande largeur qui divise presque tous les retraits (4 plutôt que 2).
    let best = (2..=8).rev().find(|&w| spaced > 0 && widths[w] * 10 >= spaced * 9).unwrap_or(4);
    " ".repeat(best)
}

fn line_indent(src: &str, byte: usize) -> String {
    let start = src[..byte].rfind('\n').map_or(0, |i| i + 1);
    src[start..].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

fn camel(s: &str) -> String {
    let mut out = String::new();
    let mut up = true;
    for c in s.chars() {
        if c == '_' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// Où insérer de nouveaux membres : après le membre qui contient le curseur, au début de sa
/// ligne entre deux membres, sinon avant l'accolade fermante. (octet, texte à mettre avant).
fn insertion_point(src: &str, body: Node, pos: usize) -> usize {
    let mut c = body.walk();
    let members: Vec<Node> = body.named_children(&mut c).collect();
    if let Some(m) = members.iter().find(|m| m.start_byte() <= pos && pos <= m.end_byte()) {
        return m.end_byte();
    }
    let inside = body.start_byte() < pos && pos < body.end_byte();
    if inside {
        // Fin du membre qui précède le curseur.
        if let Some(prev) = members.iter().rev().find(|m| m.end_byte() <= pos) {
            return prev.end_byte();
        }
        return body.start_byte() + 1;
    }
    members.last().map_or(body.start_byte() + 1, |m| m.end_byte())
        .min(src.len())
}

// ================================================================ PHP

struct PhpClass<'t> {
    node: Node<'t>,
    body: Node<'t>,
    info: phptypes::Class,
    file: phptypes::FileTypes,
}

/// Habitudes du fichier PHP.
struct PhpStyle {
    unit: String,
    /// Accolade d'ouverture des méthodes sur sa propre ligne (PSR-12).
    brace_newline: bool,
    snake: bool,
    typed: bool,
    fluent: bool,
}

fn php_style(src: &str, class: &PhpClass) -> PhpStyle {
    let b = src.as_bytes();
    let mut c = class.body.walk();
    let methods: Vec<Node> = class.body.named_children(&mut c).filter(|m| m.kind() == "method_declaration").collect();
    let mut newline = 0;
    let mut same = 0;
    let mut ret_types = 0;
    for m in &methods {
        if let (Some(p), Some(body)) = (m.child_by_field_name("parameters"), m.child_by_field_name("body")) {
            let between = &src[p.end_byte()..body.start_byte()];
            if between.contains('\n') {
                newline += 1;
            } else {
                same += 1;
            }
        }
        if m.child_by_field_name("return_type").is_some() {
            ret_types += 1;
        }
    }
    // Noms : snake_case si la majorité des méthodes à plusieurs mots en ont.
    let names: Vec<&str> = methods.iter().filter_map(|m| m.child_by_field_name("name")).map(|n| text(n, b)).filter(|n| !n.starts_with("__")).collect();
    let snake_n = names.iter().filter(|n| n.contains('_') && !n.chars().any(|c| c.is_uppercase())).count();
    let camel_n = names.iter().filter(|n| n.chars().skip(1).any(|c| c.is_uppercase())).count();
    // Types déclarés dans le code (pas déduits d'une valeur par défaut).
    let mut c = class.body.walk();
    let decls: Vec<Node> = class.body.named_children(&mut c).filter(|m| m.kind() == "property_declaration").collect();
    let typed_props = decls.iter().filter(|d| d.child_by_field_name("type").is_some()).count();
    let props = decls.len();
    let fluent = class.info.members.iter().any(|m| m.kind == MemberKind::Method && m.name.starts_with("set") && (m.ty == "static" || m.ty == class.info.fqn || m.ty == "self"));
    PhpStyle {
        unit: indent_unit(src),
        brace_newline: newline >= same,
        snake: snake_n > camel_n,
        typed: if props > 0 { typed_props * 2 >= props } else { ret_types * 2 > methods.len() },
        fluent,
    }
}

fn php_class<'t>(root: Node<'t>, src: &str, pos: usize) -> Option<PhpClass<'t>> {
    let node = class_at(root, pos, &["class_declaration", "trait_declaration", "enum_declaration", "interface_declaration"])?;
    let body = node.child_by_field_name("body")?;
    let file = phptypes::extract(root, src.as_bytes());
    let info = file.classes.iter().find(|c| c.span.0 == node.start_byte())?.clone();
    Some(PhpClass { node, body, info, file })
}

/// Propriétés déclarées (pas magiques), non statiques.
fn php_props<'a>(c: &'a PhpClass) -> Vec<&'a phptypes::Member> {
    c.info.members.iter().filter(|m| m.kind == MemberKind::Property && !m.magic && !m.is_static).collect()
}

fn has_method(c: &PhpClass, name: &str) -> bool {
    c.info.members.iter().any(|m| m.kind == MemberKind::Method && m.name.eq_ignore_ascii_case(name))
}

fn getter_name(p: &phptypes::Member, snake: bool) -> String {
    let bool_ty = p.ty.trim_start_matches('?') == "bool";
    let prefix = if bool_ty { "is" } else { "get" };
    if snake { format!("{prefix}_{}", p.name) } else { format!("{prefix}{}", camel(&p.name)) }
}

fn setter_name(p: &phptypes::Member, snake: bool) -> String {
    if snake { format!("set_{}", p.name) } else { format!("set{}", camel(&p.name)) }
}

/// Le type tel qu'écrit dans ce fichier (noms courts si importés ou même espace de noms).
fn php_type_here(ty: &str, file: &phptypes::FileTypes) -> String {
    let mut out = String::new();
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String| {
        if token.is_empty() {
            return;
        }
        if phptypes::is_primitive(token) || !token.contains('\\') {
            let in_ns = !token.contains('\\') && !file.namespace.is_empty() && !phptypes::is_primitive(token);
            out.push_str(&if in_ns { format!("\\{token}") } else { token.clone() });
        } else {
            let (ns, short) = token.rsplit_once('\\').unwrap_or(("", token));
            let imported = file.uses.iter().find(|u| u.fqn.eq_ignore_ascii_case(token));
            if let Some(u) = imported {
                out.push_str(&u.alias);
            } else if ns.eq_ignore_ascii_case(&file.namespace) {
                out.push_str(short);
            } else {
                out.push('\\');
                out.push_str(token);
            }
        }
        token.clear();
    };
    for ch in ty.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '\\' {
            token.push(ch);
        } else {
            flush(&mut token, &mut out);
            out.push(ch);
        }
    }
    flush(&mut token, &mut out);
    // Les types phpdoc (`Foo[]`, `array<…>`) ne s'écrivent pas dans le code.
    if out.contains('[') || out.contains('<') || out.contains('{') { "array".into() } else { out }
}

fn php_method(st: &PhpStyle, indent: &str, head: &str, body_lines: &[String]) -> String {
    let u = &st.unit;
    let mut s = format!("{indent}{head}");
    if st.brace_newline {
        s.push_str(&format!("\n{indent}{{\n"));
    } else {
        s.push_str(" {\n");
    }
    for l in body_lines {
        if l.is_empty() {
            s.push('\n');
        } else {
            s.push_str(&format!("{indent}{u}{l}\n"));
        }
    }
    s.push_str(&format!("{indent}}}"));
    s
}

fn php_params_text(params: &[crate::signature::Param], file: &phptypes::FileTypes, typed: bool) -> String {
    params
        .iter()
        .map(|p| {
            let ty = p.ty.trim_end_matches('&').trim();
            let by_ref = p.ty.ends_with('&');
            let mut s = String::new();
            if typed && !ty.is_empty() {
                s.push_str(&php_type_here(ty, file));
                s.push(' ');
            }
            if by_ref {
                s.push('&');
            }
            if p.variadic {
                s.push_str("...");
            }
            s.push('$');
            s.push_str(&p.name);
            if !p.default.is_empty() {
                s.push_str(" = ");
                s.push_str(&p.default);
            }
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn php_entries(src: &str, root: Node, pos: usize, project: &dyn Classes) -> Vec<Entry> {
    let mut out = Vec::new();
    let Some(c) = php_class(root, src, pos) else {
        if crate::intentions::available(Language::Php, root, src.as_bytes(), pos).iter().any(|i| i.title == "Ajouter un PHPDoc") {
            out.push(Entry { kind: Kind::PhpDoc, items: Vec::new(), options: Vec::new() });
        }
        return out;
    };
    let st = php_style(src, &c);
    let props = php_props(&c);
    let item = |p: &phptypes::Member| Item { label: format!("${}", p.name), detail: phptypes::short_type(&p.ty), checked: true };
    if c.info.kind == phptypes::ClassKind::Class || c.info.kind == phptypes::ClassKind::Trait {
        if !has_method(&c, "__construct") {
            out.push(Entry { kind: Kind::PhpConstructor, items: props.iter().map(|p| item(p)).collect(), options: vec![("Propriétés promues (PHP 8)", false)] });
        }
        let getters: Vec<Item> = props.iter().filter(|p| !has_method(&c, &getter_name(p, st.snake))).map(|p| item(p)).collect();
        let setters: Vec<Item> = props.iter().filter(|p| !has_method(&c, &setter_name(p, st.snake))).map(|p| item(p)).collect();
        if !getters.is_empty() {
            out.push(Entry { kind: Kind::PhpGetters, items: getters.clone(), options: Vec::new() });
        }
        if !setters.is_empty() {
            out.push(Entry { kind: Kind::PhpSetters, items: setters, options: vec![("Setters chaînables (return $this)", st.fluent)] });
        }
        if !getters.is_empty() {
            let both: Vec<Item> = props.iter().filter(|p| !has_method(&c, &getter_name(p, st.snake)) || !has_method(&c, &setter_name(p, st.snake))).map(|p| item(p)).collect();
            out.push(Entry { kind: Kind::PhpAccessors, items: both, options: vec![("Setters chaînables (return $this)", st.fluent)] });
        }
        let db = phptypes::Db::new(&c.file, project);
        let (abstracts, overridable) = php_inherited(&db, &c);
        if !abstracts.is_empty() {
            out.push(Entry { kind: Kind::PhpImplement, items: abstracts.iter().map(|(m, owner)| Item { label: format!("{}{}", m.name, m.params_text()), detail: owner.clone(), checked: true }).collect(), options: Vec::new() });
        }
        if !overridable.is_empty() {
            out.push(Entry { kind: Kind::PhpOverride, items: overridable.iter().map(|(m, owner)| Item { label: format!("{}{}", m.name, m.params_text()), detail: owner.clone(), checked: false }).collect(), options: Vec::new() });
        }
        if !has_method(&c, "__toString") {
            out.push(Entry { kind: Kind::PhpToString, items: props.iter().map(|p| item(p)).collect(), options: Vec::new() });
        }
    }
    if crate::intentions::available(Language::Php, root, src.as_bytes(), pos).iter().any(|i| i.title == "Ajouter un PHPDoc") {
        out.push(Entry { kind: Kind::PhpDoc, items: Vec::new(), options: Vec::new() });
    }
    out
}

/// Méthodes héritées : abstraites non écrites (à implémenter), et redéfinissables.
fn php_inherited(db: &phptypes::Db, c: &PhpClass) -> (Vec<(phptypes::Member, String)>, Vec<(phptypes::Member, String)>) {
    let mut abstracts = Vec::new();
    let mut overridable = Vec::new();
    for f in db.members(&c.info.fqn) {
        let m = f.member;
        if m.kind != MemberKind::Method || f.depth == 0 || m.magic {
            continue;
        }
        if m.is_abstract {
            abstracts.push((m.clone(), f.owner.name.clone()));
        } else if m.vis != Vis::Private && !m.is_final && !m.name.eq_ignore_ascii_case("__construct") {
            overridable.push((m.clone(), f.owner.name.clone()));
        }
    }
    (abstracts, overridable)
}

fn php_generate(src: &str, root: Node, pos: usize, kind: Kind, chosen: &[bool], options: &[bool], project: &dyn Classes) -> Option<Output> {
    if kind == Kind::PhpDoc {
        let it = crate::intentions::available(Language::Php, root, src.as_bytes(), pos).into_iter().find(|i| i.title == "Ajouter un PHPDoc")?;
        let caret = it.caret.and_then(|(i, off)| it.edits.get(i).map(|(r, _)| r.start + off));
        return Some(Output { edits: it.edits, caret });
    }
    let c = php_class(root, src, pos)?;
    let st = php_style(src, &c);
    let at = insertion_point(src, c.body, pos);
    let indent = {
        let mut cc = c.body.walk();
        let first = c.body.named_children(&mut cc).next();
        match first {
            Some(f) => line_indent(src, f.start_byte()),
            None => format!("{}{}", line_indent(src, c.node.start_byte()), st.unit),
        }
    };
    let u = st.unit.clone();
    let pick = |all: Vec<&phptypes::Member>| -> Vec<phptypes::Member> { all.into_iter().zip(chosen.iter().chain(std::iter::repeat(&true))).filter(|(_, k)| **k).map(|(m, _)| m.clone()).collect() };
    let ty_of = |p: &phptypes::Member| if st.typed && !p.ty.is_empty() && p.ty != "null" { format!("{} ", php_type_here(&p.ty, &c.file)) } else { String::new() };
    let mut methods: Vec<String> = Vec::new();
    let mut extra_edits: Vec<(Range<usize>, String)> = Vec::new();
    let opt = |i: usize| options.get(i).copied().unwrap_or(false);
    match kind {
        Kind::PhpConstructor => {
            let fields = pick(php_props(&c));
            let promoted = opt(0);
            if promoted {
                // Chaque propriété promue quitte sa déclaration (seule sur sa ligne).
                let mut params = Vec::new();
                for p in &fields {
                    let decl = php_prop_decl(c.body, src, &p.name);
                    let vis = match p.vis {
                        Vis::Private => "private",
                        Vis::Protected => "protected",
                        Vis::Public => "public",
                    };
                    let ro = decl.is_some_and(|d| text(d, src.as_bytes()).contains("readonly"));
                    let default = decl.and_then(|d| php_prop_default(d, src, &p.name)).map(|v| format!(" = {v}")).unwrap_or_default();
                    params.push(format!("{indent}{u}{vis} {}{}${}{default}", if ro { "readonly " } else { "" }, if p.ty.is_empty() { String::new() } else { format!("{} ", php_type_here(&p.ty, &c.file)) }, p.name));
                    if let Some(d) = decl
                        && php_decl_count(d) == 1
                    {
                        extra_edits.push((whole_line(src, d.byte_range()), String::new()));
                    }
                }
                let head = if params.is_empty() { "public function __construct()".to_string() } else { format!("public function __construct(\n{},\n{indent})", params.join(",\n")) };
                // PSR-12 : après une liste de paramètres sur plusieurs lignes, `) {`.
                let style = PhpStyle { brace_newline: st.brace_newline && params.is_empty(), ..st_copy(&st) };
                methods.push(php_method(&style, &indent, &head, &[]));
            } else {
                let params: Vec<String> = fields.iter().map(|p| format!("{}${}", ty_of(p), p.name)).collect();
                let body: Vec<String> = fields.iter().map(|p| format!("$this->{} = ${};", p.name, p.name)).collect();
                methods.push(php_method(&st, &indent, &format!("public function __construct({})", params.join(", ")), &body));
            }
        }
        Kind::PhpGetters | Kind::PhpSetters | Kind::PhpAccessors => {
            let all: Vec<&phptypes::Member> = php_props(&c)
                .into_iter()
                .filter(|p| match kind {
                    Kind::PhpGetters => !has_method(&c, &getter_name(p, st.snake)),
                    Kind::PhpSetters => !has_method(&c, &setter_name(p, st.snake)),
                    _ => !has_method(&c, &getter_name(p, st.snake)) || !has_method(&c, &setter_name(p, st.snake)),
                })
                .collect();
            let fluent = opt(0);
            for p in pick(all) {
                let ret = |t: &str| if st.typed && !t.is_empty() { format!(": {t}") } else { String::new() };
                if kind != Kind::PhpSetters && !has_method(&c, &getter_name(&p, st.snake)) {
                    let t = if p.ty.is_empty() || p.ty == "null" { String::new() } else { php_type_here(&p.ty, &c.file) };
                    methods.push(php_method(&st, &indent, &format!("public function {}(){}", getter_name(&p, st.snake), ret(&t)), &[format!("return $this->{};", p.name)]));
                }
                if kind != Kind::PhpGetters && !has_method(&c, &setter_name(&p, st.snake)) {
                    let mut body = vec![format!("$this->{} = ${};", p.name, p.name)];
                    if fluent {
                        body.push("return $this;".into());
                    }
                    let r = if fluent { "static" } else { "void" };
                    methods.push(php_method(&st, &indent, &format!("public function {}({}${}){}", setter_name(&p, st.snake), ty_of(&p), p.name, ret(r)), &body));
                }
            }
        }
        Kind::PhpImplement | Kind::PhpOverride => {
            let db = phptypes::Db::new(&c.file, project);
            let (abstracts, overridable) = php_inherited(&db, &c);
            let list = if kind == Kind::PhpImplement { abstracts } else { overridable };
            for ((m, _), keep) in list.into_iter().zip(chosen.iter().chain(std::iter::repeat(&true))) {
                if !*keep {
                    continue;
                }
                let vis = if m.vis == Vis::Protected { "protected" } else { "public" };
                let stat = if m.is_static { "static " } else { "" };
                let params = php_params_text(&m.params, &c.file, true);
                let ret_ty = if m.ty.is_empty() { String::new() } else { php_type_here(&m.ty, &c.file) };
                let ret = if ret_ty.is_empty() { String::new() } else { format!(": {ret_ty}") };
                let head = format!("{vis} {stat}function {}({params}){ret}", m.name);
                let body = if kind == Kind::PhpImplement {
                    vec!["// TODO".to_string()]
                } else {
                    let args: Vec<String> = m.params.iter().map(|p| format!("{}${}", if p.variadic { "..." } else { "" }, p.name)).collect();
                    let call = format!("parent::{}({})", m.name, args.join(", "));
                    if ret_ty == "void" || ret_ty == "never" { vec![format!("{call};")] } else { vec![format!("return {call};")] }
                };
                methods.push(php_method(&st, &indent, &head, &body));
            }
        }
        Kind::PhpToString => {
            let fields = pick(php_props(&c));
            let parts: Vec<String> = fields
                .iter()
                .map(|p| {
                    let t = p.ty.trim_start_matches('?');
                    if t == "array" || t.ends_with("[]") || t.contains('<') { format!("json_encode($this->{})", p.name) } else { format!("$this->{}", p.name) }
                })
                .collect();
            let fmt: Vec<String> = fields.iter().map(|p| format!("{}=%s", p.name)).collect();
            let body = if fields.is_empty() {
                vec![format!("return '{}';", c.info.name)]
            } else {
                vec![format!("return sprintf('{}{{{}}}', {});", c.info.name, fmt.join(", "), parts.join(", "))]
            };
            let ret = if st.typed { ": string" } else { "" };
            methods.push(php_method(&st, &indent, &format!("public function __toString(){ret}"), &body));
        }
        _ => return None,
    }
    if methods.is_empty() {
        return None;
    }
    // Une ligne supprimée (propriété promue) qui contient le point d'insertion : on insère
    // à sa place, en début de ligne.
    let mut at = at;
    if let Some((r, _)) = extra_edits.iter().find(|(r, _)| r.start <= at && at < r.end) {
        at = r.start;
    }
    let line_start = at == 0 || src.as_bytes()[at - 1] == b'\n';
    let text = if line_start { format!("\n{}\n", methods.join("\n\n")) } else { format!("\n\n{}", methods.join("\n\n")) };
    // Curseur : dans le premier corps généré (fin de sa première ligne).
    let caret_rel = text.find("{\n").map(|i| {
        let line_end = text[i + 2..].find('\n').map_or(text.len(), |j| i + 2 + j);
        line_end
    });
    let mut edits = extra_edits;
    edits.push((at..at, text.clone()));
    edits.sort_by_key(|e| e.0.start);
    // Décalage des suppressions placées avant le point d'insertion.
    let removed_before: isize = edits.iter().filter(|(r, t)| r.end <= at && t.is_empty() && !r.is_empty()).map(|(r, _)| r.len() as isize).sum();
    let caret = caret_rel.map(|c| (at as isize - removed_before) as usize + c);
    Some(Output { edits, caret })
}

fn st_copy(s: &PhpStyle) -> PhpStyle {
    PhpStyle { unit: s.unit.clone(), brace_newline: s.brace_newline, snake: s.snake, typed: s.typed, fluent: s.fluent }
}

fn whole_line(src: &str, r: Range<usize>) -> Range<usize> {
    let start = src[..r.start].rfind('\n').map_or(0, |i| i + 1);
    let end = src[r.end..].find('\n').map_or(src.len(), |i| r.end + i + 1);
    if src[start..r.start].trim().is_empty() && src[r.end..end].trim().is_empty() { start..end } else { r }
}

fn php_prop_decl<'t>(body: Node<'t>, src: &str, name: &str) -> Option<Node<'t>> {
    let mut c = body.walk();
    body.named_children(&mut c).filter(|m| m.kind() == "property_declaration").find(|d| {
        let mut cc = d.walk();
        d.named_children(&mut cc).filter(|e| e.kind() == "property_element").any(|e| e.child_by_field_name("name").is_some_and(|n| text(n, src.as_bytes()).trim_start_matches('$') == name))
    })
}

fn php_decl_count(d: Node) -> usize {
    let mut c = d.walk();
    d.named_children(&mut c).filter(|e| e.kind() == "property_element").count()
}

fn php_prop_default(d: Node, src: &str, name: &str) -> Option<String> {
    let mut c = d.walk();
    let el = d.named_children(&mut c).find(|e| e.kind() == "property_element" && e.child_by_field_name("name").is_some_and(|n| text(n, src.as_bytes()).trim_start_matches('$') == name))?;
    el.child_by_field_name("default_value").map(|v| text(v, src.as_bytes()).to_string())
}

// ================================================================ Python

struct PyField {
    name: String,
    ty: String,
    default: String,
}

fn py_class<'t>(root: Node<'t>, pos: usize) -> Option<(Node<'t>, Node<'t>)> {
    let c = class_at(root, pos, &["class_definition"])?;
    let body = c.child_by_field_name("body")?;
    Some((c, body))
}

fn py_method<'t>(body: Node<'t>, src: &[u8], name: &str) -> Option<Node<'t>> {
    let mut c = body.walk();
    body.named_children(&mut c)
        .map(|n| if n.kind() == "decorated_definition" { n.child_by_field_name("definition").unwrap_or(n) } else { n })
        .find(|n| n.kind() == "function_definition" && n.child_by_field_name("name").is_some_and(|x| text(x, src) == name))
}

/// Champs d'une classe Python : annotations de classe, puis `self.x = …` des méthodes.
fn py_fields(body: Node, src: &[u8]) -> Vec<PyField> {
    let mut out: Vec<PyField> = Vec::new();
    let mut c = body.walk();
    for st in body.named_children(&mut c) {
        if st.kind() == "expression_statement"
            && let Some(a) = st.named_child(0).filter(|a| a.kind() == "assignment")
            && let Some(l) = a.child_by_field_name("left").filter(|l| l.kind() == "identifier")
        {
            let ty = a.child_by_field_name("type").map(|t| text(t, src).to_string()).unwrap_or_default();
            if ty.is_empty() {
                continue; // attribut de classe sans annotation : pas un champ d'instance
            }
            out.push(PyField { name: text(l, src).to_string(), ty, default: a.child_by_field_name("right").map(|r| text(r, src).to_string()).unwrap_or_default() });
        }
    }
    let mut stack = vec![body];
    while let Some(n) = stack.pop() {
        if n.kind() == "assignment"
            && let Some(l) = n.child_by_field_name("left").filter(|l| l.kind() == "attribute")
            && l.child_by_field_name("object").is_some_and(|o| text(o, src) == "self")
            && let Some(attr) = l.child_by_field_name("attribute")
        {
            let name = text(attr, src).to_string();
            if !out.iter().any(|f| f.name == name) {
                out.push(PyField { name, ty: n.child_by_field_name("type").map(|t| text(t, src).to_string()).unwrap_or_default(), default: String::new() });
            }
        }
        let mut c = n.walk();
        stack.extend(n.named_children(&mut c).filter(|x| x.kind() != "class_definition"));
    }
    out
}

fn py_entries(src: &str, root: Node, pos: usize) -> Vec<Entry> {
    let b = src.as_bytes();
    let Some((_, body)) = py_class(root, pos) else { return Vec::new() };
    let fields = py_fields(body, b);
    let item = |f: &PyField| Item { label: f.name.clone(), detail: f.ty.clone(), checked: true };
    let mut out = Vec::new();
    if py_method(body, b, "__init__").is_none() {
        out.push(Entry { kind: Kind::PyInit, items: fields.iter().map(item).collect(), options: Vec::new() });
    }
    if py_method(body, b, "__repr__").is_none() {
        out.push(Entry { kind: Kind::PyRepr, items: fields.iter().map(item).collect(), options: Vec::new() });
    }
    if let Some(init) = py_method(body, b, "__init__")
        && let Some(ps) = init.child_by_field_name("parameters")
    {
        let params = crate::signature::from_node(Language::Python, init, b).map(|s| s.params).unwrap_or_default();
        let _ = ps;
        if !params.is_empty() {
            out.push(Entry { kind: Kind::PyDataclass, items: params.iter().map(|p| Item { label: p.name.clone(), detail: p.ty.clone(), checked: true }).collect(), options: Vec::new() });
        }
    }
    out
}

fn py_generate(src: &str, root: Node, pos: usize, kind: Kind, chosen: &[bool]) -> Option<Output> {
    let b = src.as_bytes();
    let (class, body) = py_class(root, pos)?;
    let unit = indent_unit(src);
    let indent = line_indent(src, body.start_byte());
    let keep = |i: usize| chosen.get(i).copied().unwrap_or(true);
    match kind {
        Kind::PyInit | Kind::PyRepr => {
            let fields: Vec<PyField> = py_fields(body, b).into_iter().enumerate().filter(|(i, _)| keep(*i)).map(|(_, f)| f).collect();
            let text = if kind == Kind::PyInit {
                let mut params = vec!["self".to_string()];
                // Paramètres sans valeur par défaut d'abord (Python l'exige).
                let mut sorted: Vec<&PyField> = fields.iter().collect();
                sorted.sort_by_key(|f| !f.default.is_empty());
                for f in sorted {
                    let mut p = f.name.clone();
                    if !f.ty.is_empty() {
                        p.push_str(&format!(": {}", f.ty));
                    }
                    if !f.default.is_empty() {
                        p.push_str(if f.ty.is_empty() { "=" } else { " = " });
                        p.push_str(&f.default);
                    }
                    params.push(p);
                }
                let mut s = format!("def __init__({}) -> None:\n", params.join(", "));
                if fields.is_empty() {
                    s.push_str(&format!("{indent}{unit}pass\n"));
                }
                for f in &fields {
                    s.push_str(&format!("{indent}{unit}self.{} = {}\n", f.name, f.name));
                }
                s
            } else {
                let name = class.child_by_field_name("name").map(|n| text(n, b)).unwrap_or("");
                let _ = name;
                let parts: Vec<String> = fields.iter().map(|f| format!("{}={{self.{}!r}}", f.name, f.name)).collect();
                format!("def __repr__(self) -> str:\n{indent}{unit}return f\"{{type(self).__name__}}({})\"\n", parts.join(", "))
            };
            // Après les annotations de classe, avant la première méthode ; sinon à la fin.
            let mut c = body.walk();
            let first_def = body.named_children(&mut c).find(|n| matches!(n.kind(), "function_definition" | "decorated_definition"));
            let (at, out) = match (kind, first_def) {
                (Kind::PyInit, Some(d)) => {
                    let at = src[..d.start_byte()].rfind('\n').map_or(0, |i| i + 1);
                    (at, format!("{indent}{text}\n"))
                }
                _ => {
                    let at = body.end_byte();
                    (at, format!("\n\n{indent}{}", text.trim_end()))
                }
            };
            let caret = Some(at + out.find(":\n").map_or(0, |i| i + 1));
            Some(Output { edits: vec![(at..at, out)], caret })
        }
        Kind::PyDataclass => {
            let init = py_method(body, b, "__init__")?;
            let sig = crate::signature::from_node(Language::Python, init, b)?;
            let fields: Vec<String> = sig
                .params
                .iter()
                .enumerate()
                .filter(|(i, p)| keep(*i) && !p.variadic)
                .map(|(_, p)| {
                    let ty = if p.ty.is_empty() { "object".to_string() } else { p.ty.clone() };
                    if p.default.is_empty() { format!("{indent}{}: {ty}", p.name) } else { format!("{indent}{}: {ty} = {}", p.name, p.default) }
                })
                .collect();
            let mut edits = Vec::new();
            // Le __init__ disparaît s'il ne fait que recopier ses paramètres.
            let init_body = init.child_by_field_name("body")?;
            let mut c = init_body.walk();
            let only_copies = init_body.named_children(&mut c).all(|s| {
                let t = text(s, b).replace(' ', "");
                t.starts_with("self.") && t.split_once('=').is_some_and(|(l, r)| l.trim_start_matches("self.") == r)
            });
            let init_node = if init.parent().is_some_and(|p| p.kind() == "decorated_definition") { init.parent()? } else { init };
            let fields_text = fields.join("\n") + "\n";
            if only_copies {
                let r = whole_line(src, init_node.byte_range());
                edits.push((r, fields_text));
            } else {
                let at = src[..body.start_byte()].rfind('\n').map_or(0, |i| i + 1);
                edits.push((at..at, fields_text + "\n"));
            }
            // Le décorateur, et son import.
            let has_deco = class.parent().is_some_and(|p| p.kind() == "decorated_definition" && text(p, b).contains("dataclass"));
            if !has_deco {
                let cstart = src[..class.start_byte()].rfind('\n').map_or(0, |i| i + 1);
                let ci = line_indent(src, class.start_byte());
                edits.push((cstart..cstart, format!("{ci}@dataclass\n")));
            }
            if !src.contains("from dataclasses import") && !src.contains("import dataclasses")
                && let Some(imp) = crate::imports::py_add_import(src, "dataclasses", "dataclass")
            {
                edits.push(imp);
            }
            edits.sort_by_key(|e| e.0.start);
            Some(Output { edits, caret: None })
        }
        _ => None,
    }
}

// ================================================================ JavaScript / TypeScript

struct JsField {
    name: String,
    ty: String,
    private: bool,
}

fn js_class<'t>(root: Node<'t>, pos: usize) -> Option<(Node<'t>, Node<'t>)> {
    let c = class_at(root, pos, &["class_declaration", "class", "abstract_class_declaration"])?;
    let body = c.child_by_field_name("body")?;
    Some((c, body))
}

fn js_fields(body: Node, src: &[u8]) -> Vec<JsField> {
    let mut out = Vec::new();
    let mut c = body.walk();
    for m in body.named_children(&mut c) {
        if !matches!(m.kind(), "field_definition" | "public_field_definition") {
            continue;
        }
        if text(m, src).trim_start().starts_with("static") {
            continue;
        }
        let Some(name) = m.child_by_field_name("property").or_else(|| m.child_by_field_name("name")) else { continue };
        let ty = m.child_by_field_name("type").map(|t| text(t, src).trim_start_matches(':').trim().to_string()).unwrap_or_default();
        let raw = text(name, src).to_string();
        let mut mc = m.walk();
        let private = m.named_children(&mut mc).any(|x| x.kind() == "accessibility_modifier" && text(x, src) != "public");
        out.push(JsField { name: raw, ty, private });
    }
    out
}

fn js_has_member(body: Node, src: &[u8], name: &str) -> bool {
    let mut c = body.walk();
    body.named_children(&mut c).any(|m| m.kind() == "method_definition" && m.child_by_field_name("name").is_some_and(|n| text(n, src) == name))
}

/// Le nom public d'un champ : `#x` et `_x` → `x`.
fn js_public(name: &str) -> &str {
    name.trim_start_matches('#').trim_start_matches('_')
}

fn js_entries(src: &str, root: Node, pos: usize) -> Vec<Entry> {
    let b = src.as_bytes();
    let Some((_, body)) = js_class(root, pos) else { return Vec::new() };
    let fields = js_fields(body, b);
    let item = |f: &JsField| Item { label: f.name.clone(), detail: f.ty.clone(), checked: true };
    let mut out = Vec::new();
    if !js_has_member(body, b, "constructor") {
        out.push(Entry { kind: Kind::JsConstructor, items: fields.iter().map(item).collect(), options: Vec::new() });
    }
    let getters: Vec<Item> = fields.iter().filter(|f| !js_has_member(body, b, &js_getter_name(f))).map(item).collect();
    if !getters.is_empty() {
        out.push(Entry { kind: Kind::JsGetters, items: getters, options: Vec::new() });
    }
    out
}

fn js_getter_name(f: &JsField) -> String {
    if f.name.starts_with('#') || f.name.starts_with('_') || f.private {
        if f.private && !f.name.starts_with('#') && !f.name.starts_with('_') {
            return format!("get{}", camel(&f.name));
        }
        js_public(&f.name).to_string()
    } else {
        format!("get{}", camel(&f.name))
    }
}

fn js_generate(lang: Language, src: &str, root: Node, pos: usize, kind: Kind, chosen: &[bool]) -> Option<Output> {
    let b = src.as_bytes();
    let (_, body) = js_class(root, pos)?;
    let unit = indent_unit(src);
    let indent = {
        let mut c = body.walk();
        let first = body.named_children(&mut c).next();
        match first {
            Some(f) => line_indent(src, f.start_byte()),
            None => format!("{}{unit}", line_indent(src, body.start_byte())),
        }
    };
    let ts = lang != Language::JavaScript;
    let semi = if src.contains(";\n") { ";" } else { "" };
    let all = js_fields(body, b);
    let fields: Vec<&JsField> = match kind {
        Kind::JsGetters => all.iter().filter(|f| !js_has_member(body, b, &js_getter_name(f))).collect(),
        _ => all.iter().collect(),
    };
    let fields: Vec<&JsField> = fields.into_iter().zip(chosen.iter().chain(std::iter::repeat(&true))).filter(|(_, k)| **k).map(|(f, _)| f).collect();
    let mut methods = Vec::new();
    match kind {
        Kind::JsConstructor => {
            let params: Vec<String> = fields.iter().map(|f| if ts && !f.ty.is_empty() { format!("{}: {}", js_public(&f.name), f.ty) } else { js_public(&f.name).to_string() }).collect();
            let mut s = format!("{indent}constructor({}) {{\n", params.join(", "));
            for f in &fields {
                s.push_str(&format!("{indent}{unit}this.{} = {}{semi}\n", f.name, js_public(&f.name)));
            }
            s.push_str(&format!("{indent}}}"));
            methods.push(s);
        }
        Kind::JsGetters => {
            for f in &fields {
                let name = js_getter_name(f);
                let accessor = !name.starts_with("get") || name == js_public(&f.name);
                let ret = if ts && !f.ty.is_empty() { format!(": {}", f.ty) } else { String::new() };
                let head = if accessor { format!("get {name}(){ret}") } else { format!("{name}(){ret}") };
                methods.push(format!("{indent}{head} {{\n{indent}{unit}return this.{}{semi}\n{indent}}}", f.name));
            }
        }
        _ => return None,
    }
    if methods.is_empty() {
        return None;
    }
    let at = insertion_point(src, body, pos);
    let text = format!("\n\n{}", methods.join("\n\n"));
    Some(Output { edits: vec![(at..at, text)], caret: None })
}

// ================================================================ entrée

/// Ce qui peut être généré au curseur (octet `pos`).
pub fn entries(lang: Language, src: &str, pos: usize, project: &dyn Classes) -> Vec<Entry> {
    let Some(tree) = parse(lang, src) else { return Vec::new() };
    let root = tree.root_node();
    match lang {
        Language::Php => php_entries(src, root, pos, project),
        Language::Python => py_entries(src, root, pos),
        Language::JavaScript | Language::TypeScript | Language::Tsx => js_entries(src, root, pos),
        _ => Vec::new(),
    }
}

/// Le code d'une entrée, pour les cases cochées (`chosen`, dans l'ordre de `items`).
pub fn generate(lang: Language, src: &str, pos: usize, kind: Kind, chosen: &[bool], options: &[bool], project: &dyn Classes) -> Option<Output> {
    let tree = parse(lang, src)?;
    let root = tree.root_node();
    match lang {
        Language::Php => php_generate(src, root, pos, kind, chosen, options, project),
        Language::Python => py_generate(src, root, pos, kind, chosen),
        Language::JavaScript | Language::TypeScript | Language::Tsx => js_generate(lang, src, root, pos, kind, chosen),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phptypes::NoClasses;

    fn run(lang: Language, src: &str, kind: Kind, chosen: &[bool], options: &[bool]) -> String {
        let pos = src.find('|').unwrap();
        let text = src.replacen('|', "", 1);
        let out = generate(lang, &text, pos, kind, chosen, options, &NoClasses).expect("rien de généré");
        let mut s = text.clone();
        let mut edits = out.edits.clone();
        edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
        for (r, t) in edits {
            s.replace_range(r, &t);
        }
        s
    }

    // Extrait anonymisé de crmchelly (style : tabulations, accolade sur la ligne, snake_case).
    const LEGACY: &str = "<?php\nclass wallet extends form {\n\tpublic $client_id;\n\tprivate $balance = 0;\n\tpublic function have_funds() {\n\t\treturn $this->balance > 0;\n\t}|\n}\n";

    #[test]
    fn php_accessors_follow_the_file() {
        let out = run(Language::Php, LEGACY, Kind::PhpAccessors, &[false, true], &[false]);
        assert!(out.contains("\n\n\tpublic function get_balance() {\n\t\treturn $this->balance;\n\t}\n\n\tpublic function set_balance($balance) {\n\t\t$this->balance = $balance;\n\t}\n}"), "{out}");
        assert!(!out.contains("get_client_id"));
        let entries = entries(Language::Php, &LEGACY.replace('|', ""), LEGACY.find('|').unwrap(), &NoClasses);
        assert!(entries.iter().any(|e| e.kind == Kind::PhpConstructor));
        // PSR-12 typé, camelCase, accolade à la ligne.
        let modern = "<?php\nnamespace App\\Model;\n\nuse App\\Util\\Clock;\n\nfinal class Invoice\n{\n    private int $id;\n    private ?Clock $clock = null;\n    private bool $paid = false;\n\n    public function totalAmount(): float\n    {\n        return 0.0;\n    }\n|}\n";
        let out = run(Language::Php, modern, Kind::PhpGetters, &[true, true, true], &[]);
        assert!(out.contains("    public function getId(): int\n    {\n        return $this->id;\n    }"), "{out}");
        assert!(out.contains("public function getClock(): ?Clock"), "{out}");
        assert!(out.contains("public function isPaid(): bool"), "{out}");
        let out = run(Language::Php, modern, Kind::PhpSetters, &[true, false, false], &[true]);
        assert!(out.contains("    public function setId(int $id): static\n    {\n        $this->id = $id;\n        return $this;\n    }"), "{out}");
    }

    #[test]
    fn php_constructor_plain_and_promoted() {
        let src = "<?php\nclass Point\n{\n    private int $x;\n    private int $y = 0;\n|}\n";
        let out = run(Language::Php, src, Kind::PhpConstructor, &[true, true], &[false]);
        assert!(out.contains("    public function __construct(int $x, int $y)\n    {\n        $this->x = $x;\n        $this->y = $y;\n    }"), "{out}");
        let out = run(Language::Php, src, Kind::PhpConstructor, &[true, true], &[true]);
        assert_eq!(out, "<?php\nclass Point\n{\n\n    public function __construct(\n        private int $x,\n        private int $y = 0,\n    ) {\n    }\n}\n");
    }

    #[test]
    fn php_implement_override_tostring() {
        let src = "<?php\ninterface Shape { public function area(): float; public function name(string $lang = 'fr'): string; }\nabstract class Base implements Shape { public function describe(int ...$parts): string { return ''; } abstract protected function kind(): void; }\nclass Square extends Base\n{\n    private float $side = 1.0;\n    private array $tags = [];\n|}\n";
        let ents = entries(Language::Php, &src.replace('|', ""), src.find('|').unwrap(), &NoClasses);
        let imp = ents.iter().find(|e| e.kind == Kind::PhpImplement).unwrap();
        let labels: Vec<&str> = imp.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels.len(), 3, "{labels:?}");
        let out = run(Language::Php, src, Kind::PhpImplement, &[true, true, true], &[]);
        assert!(out.contains("    protected function kind(): void\n    {\n        // TODO\n    }"), "{out}");
        assert!(out.contains("public function name(string $lang = 'fr'): string"), "{out}");
        let out = run(Language::Php, src, Kind::PhpOverride, &[true], &[]);
        assert!(out.contains("    public function describe(int ...$parts): string\n    {\n        return parent::describe(...$parts);\n    }"), "{out}");
        let out = run(Language::Php, src, Kind::PhpToString, &[true, true], &[]);
        assert!(out.contains("return sprintf('Square{side=%s, tags=%s}', $this->side, json_encode($this->tags));"), "{out}");
    }

    #[test]
    fn python_init_repr_dataclass() {
        let src = "class User:\n    name: str\n    age: int = 0\n\n    def greet(self):\n        self.greeted = True|\n";
        let out = run(Language::Python, src, Kind::PyInit, &[true, true, false], &[]);
        assert!(out.contains("    def __init__(self, name: str, age: int = 0) -> None:\n        self.name = name\n        self.age = age\n\n    def greet"), "{out}");
        let out = run(Language::Python, src, Kind::PyRepr, &[true, true, true], &[]);
        assert!(out.contains("        return f\"{type(self).__name__}(name={self.name!r}, age={self.age!r}, greeted={self.greeted!r})\""), "{out}");
        let src = "import os\n\nclass P:\n    def __init__(self, x: int, y: str = 'a'):\n        self.x = x\n        self.y = y|\n";
        let out = run(Language::Python, src, Kind::PyDataclass, &[true, true], &[]);
        assert_eq!(out, "import os\nfrom dataclasses import dataclass\n\n@dataclass\nclass P:\n    x: int\n    y: str = 'a'\n");
    }

    #[test]
    fn js_constructor_and_getters() {
        let src = "class Cart {\n  #items = [];\n  total = 0;\n|}\n";
        let out = run(Language::JavaScript, src, Kind::JsConstructor, &[true, true], &[]);
        assert!(out.contains("  constructor(items, total) {\n    this.#items = items\n    this.total = total\n  }") || out.contains("this.#items = items;"), "{out}");
        let out = run(Language::JavaScript, src, Kind::JsGetters, &[true, true], &[]);
        assert!(out.contains("  get items() {\n    return this.#items"), "{out}");
        assert!(out.contains("  getTotal() {\n    return this.total"), "{out}");
        let ts = "class A {\n  private name: string;\n|}\n";
        let out = run(Language::TypeScript, ts, Kind::JsConstructor, &[true], &[]);
        assert!(out.contains("constructor(name: string) {"), "{out}");
    }
}
