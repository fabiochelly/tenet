//! Signatures et documentation des fonctions, méthodes et propriétés : extraites du code
//! (paramètres, types, valeurs par défaut, phpdoc / jsdoc / docstring), et appel sous le
//! curseur (fonction appelée, receveur, argument en cours). Sert à l'aide aux paramètres
//! (pendant la saisie), au survol et à la documentation rapide (Ctrl-Q).

use std::ops::Range;

use ropey::Rope;
use tree_sitter::Node;

use crate::Language;
use crate::syntax::Syntax;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum SigKind {
    #[default]
    Function,
    Method,
    Constructor,
    /// Propriété ou constante (JS / TS), propriété CSS, élément ou attribut HTML.
    Property,
    Class,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Param {
    pub name: String,
    pub ty: String,
    pub default: String,
    pub doc: String,
    pub variadic: bool,
    pub optional: bool,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Signature {
    pub kind: SigKind,
    /// Classe, interface ou élément HTML qui contient le membre ; vide pour une fonction.
    pub container: String,
    pub name: String,
    pub params: Vec<Param>,
    /// Type de retour (fonction), syntaxe (propriété CSS), type (propriété).
    pub ret: String,
    /// Description, en texte simple (paragraphes séparés par une ligne vide).
    pub doc: String,
    /// Ligne de la déclaration, dans son fichier (0 pour une signature intégrée).
    pub line: usize,
}

impl Signature {
    /// La première phrase de la description.
    pub fn summary(&self) -> &str {
        let first = self.doc.split("\n\n").next().unwrap_or("");
        match first.find(". ") {
            Some(i) if i > 20 => &first[..=i],
            _ => first,
        }
    }
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

/// Un texte source dont lire des plages d'octets : tout le texte copié, ou la corde d'un
/// document (un gros fichier ne se copie pas pour les quelques noms qu'on en lit).
pub trait Src {
    fn get(&self, r: Range<usize>) -> std::borrow::Cow<'_, str>;
}

impl Src for [u8] {
    fn get(&self, r: Range<usize>) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(std::str::from_utf8(&self[r]).unwrap_or(""))
    }
}

impl Src for Rope {
    fn get(&self, r: Range<usize>) -> std::borrow::Cow<'_, str> {
        self.get_byte_slice(r).map_or(std::borrow::Cow::Borrowed(""), std::borrow::Cow::from)
    }
}

fn txt<'a, S: Src + ?Sized>(n: Node, src: &'a S) -> std::borrow::Cow<'a, str> {
    src.get(n.byte_range())
}

/// Séparateur des cellules d'un tableau, posé par [`clean`] et rendu par [`squash`].
const CELL: char = '\u{1f}';

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Une description : les blancs de chaque ligne réduits à un espace, les lignes vides
/// retirées ; les cellules d'un tableau séparées par « — » (sans les « --- » des titres).
fn squash_doc(s: &str) -> String {
    s.split('\n')
        .map(|l| {
            let l = l.split_whitespace().collect::<Vec<_>>().join(" ");
            l.split(CELL).map(str::trim).filter(|c| !c.is_empty() && *c != "---").collect::<Vec<_>>().join(" — ")
        })
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------- docblocks

/// Ce qu'un commentaire de doc dit d'une fonction.
#[derive(Default, Debug)]
pub struct DocBlock {
    pub summary: String,
    /// (nom sans `$`, type, description)
    pub params: Vec<(String, String, String)>,
    pub ret: String,
    pub ret_doc: String,
    pub deprecated: Option<String>,
}

/// Enlève les balises HTML, les entités courantes et les `{@link X}` d'une description ; les
/// paragraphes, listes et lignes de tableau passent à la ligne (le tableau des formats de
/// `date()` : une ligne par lettre).
fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut first_cell = true;
    while let Some(c) = chars.next() {
        if c == '<' {
            // Balise : sautée ; <br> et </p> deviennent des espaces.
            let mut tag = String::new();
            for d in chars.by_ref() {
                if d == '>' {
                    break;
                }
                tag.push(d);
            }
            if tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '/' || c == ' ' || c == '=' || c == '"' || c == '-' || c == ':' || c == '.' || c == '_' || c == '#' || c == '\'')
                && !tag.is_empty()
            {
                let name = tag.trim_start_matches('/').split(|c: char| c == ' ' || c == '/').next().unwrap_or("").to_ascii_lowercase();
                let closing = tag.starts_with('/');
                match name.as_str() {
                    "tr" if !closing => {
                        out.push('\n');
                        first_cell = true;
                    }
                    "td" | "th" if !closing => {
                        if !first_cell {
                            out.push(CELL);
                        }
                        first_cell = false;
                    }
                    "li" if !closing => out.push_str("\n• "),
                    "p" | "br" | "table" | "ul" | "ol" | "pre" => out.push('\n'),
                    _ => out.push(' '),
                }
            } else {
                out.push('<');
                out.push_str(&tag);
                out.push('>');
            }
        } else if c == '{' && chars.peek() == Some(&'@') {
            let mut inner = String::new();
            for d in chars.by_ref() {
                if d == '}' {
                    break;
                }
                inner.push(d);
            }
            let mut words = inner.split_whitespace().skip(1);
            let target = words.next().unwrap_or("");
            let label: Vec<&str> = words.collect();
            out.push_str(if label.is_empty() { target.trim_start_matches('#') } else { "" });
            out.push_str(&label.join(" "));
        } else {
            out.push(c);
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&nbsp;", " ").replace("&amp;", "&")
}

/// Lit un commentaire `/** … */` (phpdoc, jsdoc).
pub fn parse_docblock(raw: &str) -> DocBlock {
    let body = raw.trim().trim_start_matches("/**").trim_start_matches("/*").trim_end_matches("*/");
    let lines: Vec<&str> = body.lines().map(|l| l.trim().trim_start_matches('*').strip_prefix(' ').unwrap_or(l.trim().trim_start_matches('*')).trim_end()).collect();
    let mut doc = DocBlock::default();
    let mut summary: Vec<String> = Vec::new();
    // Étiquette en cours : (nom, texte accumulé).
    let mut tags: Vec<(String, String)> = Vec::new();
    for l in lines {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix('@') {
            let (name, value) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            tags.push((name.to_string(), value.trim().to_string()));
        } else if let Some(last) = tags.last_mut() {
            if !t.is_empty() {
                last.1.push(' ');
                last.1.push_str(t);
            }
        } else {
            summary.push(t.to_string());
        }
    }
    // Paragraphes : lignes vides gardées, le reste rejoint.
    let mut paras: Vec<String> = Vec::new();
    let mut cur = String::new();
    for l in summary {
        if l.is_empty() {
            if !cur.is_empty() {
                paras.push(std::mem::take(&mut cur));
            }
        } else {
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(&l);
        }
    }
    if !cur.is_empty() {
        paras.push(cur);
    }
    doc.summary = paras.iter().map(|p| squash_doc(&clean(p))).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n");
    for (name, value) in tags {
        let value = squash_doc(&clean(&value));
        match name.as_str() {
            "param" => {
                // phpdoc : « type $nom desc » ou « $nom desc » ; jsdoc : « {type} nom desc ».
                let (ty, rest) = if let Some(r) = value.strip_prefix('{') {
                    let end = matching_brace(r);
                    (r[..end].to_string(), r[end..].trim_start_matches('}').trim())
                } else if value.starts_with('$') || value.starts_with("...$") || value.starts_with("&$") {
                    (String::new(), value.as_str())
                } else if !split_type(&value).1.trim_start_matches("...").trim_start_matches('&').starts_with('$') {
                    // jsdoc sans type : « nom description ».
                    (String::new(), value.as_str())
                } else {
                    let (t, r) = split_type(&value);
                    (t.to_string(), r)
                };
                let (pname, desc) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let pname = pname.trim_start_matches("...").trim_start_matches('&').trim_start_matches('$').trim_start_matches('[').trim_end_matches(']');
                let pname = pname.split('=').next().unwrap_or(pname);
                let desc = desc.trim().trim_start_matches("- ").trim();
                doc.params.push((pname.to_string(), ty, desc.to_string()));
            }
            "return" | "returns" => {
                let (ty, rest) = if let Some(r) = value.strip_prefix('{') {
                    let end = matching_brace(r);
                    (r[..end].to_string(), r[end..].trim_start_matches('}').trim().to_string())
                } else {
                    let (t, r) = split_type(&value);
                    (t.to_string(), r.to_string())
                };
                doc.ret = ty;
                doc.ret_doc = rest;
            }
            "deprecated" => doc.deprecated = Some(value),
            _ => {}
        }
    }
    doc
}

/// Position de l'accolade fermante qui équilibre une ouverte déjà consommée.
fn matching_brace(s: &str) -> usize {
    let mut depth = 1;
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    s.len()
}

/// Un type phpdoc en tête de texte (`array<int, string>|null reste`), avec ses chevrons.
fn split_type(s: &str) -> (&str, &str) {
    let mut depth = 0i32;
    for (i, c) in s.char_indices() {
        match c {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            c if c.is_whitespace() && depth <= 0 => return (&s[..i], s[i..].trim_start()),
            _ => {}
        }
    }
    (s, "")
}

/// La docstring Python (premier énoncé du corps) : résumé, et descriptions des paramètres
/// (styles Sphinx « :param x: » et Google « Args: »).
fn parse_docstring(raw: &str) -> DocBlock {
    let s = raw.trim();
    let s = s.trim_start_matches(|c: char| c.is_ascii_alphabetic());
    let s = s.trim_start_matches("\"\"\"").trim_start_matches("'''").trim_start_matches('"').trim_start_matches('\'');
    let s = s.trim_end_matches("\"\"\"").trim_end_matches("'''").trim_end_matches('"').trim_end_matches('\'');
    let mut doc = DocBlock::default();
    let mut summary = Vec::new();
    let mut in_args = false;
    for line in s.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix(":param ") {
            let (head, desc) = rest.split_once(':').unwrap_or((rest, ""));
            let name = head.split_whitespace().last().unwrap_or("");
            doc.params.push((name.to_string(), String::new(), desc.trim().to_string()));
            continue;
        }
        if let Some(rest) = t.strip_prefix(":return:").or_else(|| t.strip_prefix(":returns:")) {
            doc.ret_doc = rest.trim().to_string();
            continue;
        }
        if t == "Args:" || t == "Arguments:" || t == "Parameters:" {
            in_args = true;
            continue;
        }
        if in_args {
            if t.is_empty() || (t.ends_with(':') && !t.contains(' ')) {
                in_args = t.is_empty() && doc.params.is_empty();
                if !t.is_empty() {
                    in_args = false;
                }
                continue;
            }
            if let Some((head, desc)) = t.split_once(':') {
                let (name, ty) = match head.split_once('(') {
                    Some((n, ty)) => (n.trim(), ty.trim_end_matches(')').trim()),
                    None => (head.trim(), ""),
                };
                if !name.contains(' ') {
                    doc.params.push((name.trim_start_matches('*').to_string(), ty.to_string(), desc.trim().to_string()));
                    continue;
                }
            }
            if let Some(last) = doc.params.last_mut() {
                last.2.push(' ');
                last.2.push_str(t);
            }
            continue;
        }
        if t.starts_with(':') {
            continue;
        }
        summary.push(t);
    }
    doc.summary = summary.join("\n").split("\n\n").map(squash).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n");
    doc
}

/// Le commentaire de doc collé au-dessus d'une déclaration.
pub fn doc_comment<'a>(node: Node, src: &'a [u8]) -> Option<&'a str> {
    let mut prev = node.prev_sibling();
    // TypeScript / JS : la déclaration peut être enveloppée (export, ambient).
    if prev.is_none()
        && let Some(p) = node.parent()
        && matches!(p.kind(), "export_statement" | "ambient_declaration" | "lexical_declaration" | "variable_declaration")
    {
        prev = p.prev_sibling();
        if prev.is_none()
            && let Some(pp) = p.parent()
            && matches!(pp.kind(), "export_statement" | "lexical_declaration" | "variable_declaration")
        {
            prev = pp.prev_sibling();
        }
    }
    let c = prev.filter(|p| p.kind() == "comment")?;
    let t = text(c, src);
    t.starts_with("/**").then_some(t)
}

// ---------------------------------------------------------------- extraction

/// Applique la doc aux paramètres : description, et type quand le code n'en donne pas (ou
/// qu'il est moins précis : `array` contre `array<string, int>`).
fn apply_doc(sig: &mut Signature, doc: DocBlock) {
    for (name, ty, desc) in doc.params {
        if let Some(p) = sig.params.iter_mut().find(|p| p.name == name) {
            p.doc = desc;
            if !ty.is_empty() && (p.ty.is_empty() || p.ty == "array" || p.ty == "mixed" || p.ty == "callable" || p.ty == "object" || p.ty == "iterable") {
                p.ty = ty;
            }
        }
    }
    if sig.ret.is_empty() || matches!(sig.ret.as_str(), "array" | "mixed" | "object" | "iterable") {
        if !doc.ret.is_empty() {
            sig.ret = doc.ret;
        }
    }
    let mut d = doc.summary;
    if !doc.ret_doc.is_empty() {
        if !d.is_empty() {
            d.push_str("\n\n");
        }
        d.push_str("↳ ");
        d.push_str(&doc.ret_doc);
    }
    if let Some(dep) = doc.deprecated {
        d = format!("⚠ Deprecated{}{}\n\n{d}", if dep.is_empty() { "" } else { " : " }, dep);
    }
    sig.doc = d.trim().to_string();
}

fn php_params(params: Node, src: &[u8]) -> Vec<Param> {
    let mut out = Vec::new();
    let mut c = params.walk();
    for p in params.named_children(&mut c) {
        if !matches!(p.kind(), "simple_parameter" | "variadic_parameter" | "property_promotion_parameter") {
            continue;
        }
        let name = p.child_by_field_name("name").map(|n| text(n, src).trim_start_matches('$').to_string()).unwrap_or_default();
        let ty = p.child_by_field_name("type").map(|n| squash(text(n, src))).unwrap_or_default();
        let default = p.child_by_field_name("default_value").map(|n| squash(text(n, src))).unwrap_or_default();
        let by_ref = p.child_by_field_name("reference_modifier").is_some();
        out.push(Param { name: if by_ref { format!("&{name}") } else { name }, ty, optional: !default.is_empty(), default, doc: String::new(), variadic: p.kind() == "variadic_parameter" });
    }
    // La doc nomme les paramètres sans `&`.
    for p in &mut out {
        if let Some(n) = p.name.strip_prefix('&') {
            p.name = n.to_string();
            p.ty = if p.ty.is_empty() { "&".into() } else { format!("{} &", p.ty) };
        }
    }
    out
}

fn js_params(params: Node, src: &[u8]) -> Vec<Param> {
    let mut out = Vec::new();
    let mut c = params.walk();
    for p in params.named_children(&mut c) {
        let mut param = Param::default();
        let mut pat = p;
        match p.kind() {
            "required_parameter" | "optional_parameter" => {
                param.optional = p.kind() == "optional_parameter";
                param.ty = p.child_by_field_name("type").map(|t| squash(text(t, src).trim_start_matches(':').trim())).unwrap_or_default();
                param.default = p.child_by_field_name("value").map(|v| squash(text(v, src))).unwrap_or_default();
                if let Some(x) = p.child_by_field_name("pattern") {
                    pat = x;
                }
            }
            "assignment_pattern" => {
                param.default = p.child_by_field_name("right").map(|v| squash(text(v, src))).unwrap_or_default();
                param.optional = true;
                if let Some(x) = p.child_by_field_name("left") {
                    pat = x;
                }
            }
            "comment" => continue,
            _ => {}
        }
        if pat.kind() == "rest_pattern" {
            param.variadic = true;
            pat = pat.named_child(0).unwrap_or(pat);
        }
        param.name = squash(text(pat, src));
        if !param.default.is_empty() {
            param.optional = true;
        }
        out.push(param);
    }
    out
}

fn py_params(params: Node, src: &[u8], skip_self: bool) -> Vec<Param> {
    let mut out = Vec::new();
    let mut c = params.walk();
    for p in params.named_children(&mut c) {
        let mut param = Param::default();
        match p.kind() {
            "identifier" => param.name = text(p, src).to_string(),
            "typed_parameter" => {
                param.name = p.named_child(0).map(|n| text(n, src).to_string()).unwrap_or_default();
                param.ty = p.child_by_field_name("type").map(|t| squash(text(t, src))).unwrap_or_default();
            }
            "default_parameter" | "typed_default_parameter" => {
                param.name = p.child_by_field_name("name").map(|n| text(n, src).to_string()).unwrap_or_default();
                param.ty = p.child_by_field_name("type").map(|t| squash(text(t, src))).unwrap_or_default();
                param.default = p.child_by_field_name("value").map(|v| squash(text(v, src))).unwrap_or_default();
                param.optional = true;
            }
            "list_splat_pattern" | "dictionary_splat_pattern" => {
                let star = if p.kind() == "list_splat_pattern" { "*" } else { "**" };
                param.name = format!("{star}{}", p.named_child(0).map(|n| text(n, src)).unwrap_or(""));
                param.variadic = true;
            }
            "keyword_separator" | "positional_separator" => continue,
            _ => param.name = squash(text(p, src)),
        }
        out.push(param);
    }
    if skip_self && out.first().is_some_and(|p| p.name == "self" || p.name == "cls") {
        out.remove(0);
    }
    out
}

/// Les sortes de nœuds dont un membre prend le nom pour classe (voir [`container_of`]).
fn is_container(kind: &str) -> bool {
    matches!(kind, "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" | "class_definition" | "class" | "abstract_class_declaration")
}

/// Nom de la classe (ou interface) qui contient un nœud.
fn container_of<S: Src + ?Sized>(node: Node, src: &S) -> String {
    let mut up = node.parent();
    while let Some(p) = up {
        if is_container(p.kind()) {
            return container_name(p, src);
        }
        up = p.parent();
    }
    String::new()
}

/// Le nom d'une classe trouvée par [`container_of`].
fn container_name<S: Src + ?Sized>(class: Node, src: &S) -> String {
    class.child_by_field_name("name").map(|n| txt(n, src).into_owned()).unwrap_or_default()
}

/// La classe qui contient une déclaration : à chercher en remontant l'arbre, déjà connue (le
/// plus proche ancêtre de `is_container`, None sans tel ancêtre), ou sans intérêt.
#[derive(Clone, Copy)]
enum Container<'t> {
    Find,
    Known(Option<Node<'t>>),
    Skip,
}

/// La signature d'une déclaration (fonction, méthode, signature d'interface…), s'il en est une.
pub fn from_node(lang: Language, node: Node, src: &[u8]) -> Option<Signature> {
    from_node_in(lang, node, src, Container::Find)
}

/// Le type de retour de la déclaration `node` (`from_node(…).ret`, vide sans signature), sans
/// chercher la classe qui la contient (des remontées dans l'arbre qui ne changent pas le type).
pub fn ret_of(lang: Language, node: Node, src: &[u8]) -> String {
    from_node_in(lang, node, src, Container::Skip).map(|s| s.ret).unwrap_or_default()
}

/// [`from_node`] sans la classe qui contient la déclaration (`container` vide, et ce qui en
/// dépend : la sorte, les paramètres en Python), pour qui n'en a pas besoin : les remontées
/// dans l'arbre qui la trouvent coûtent cher.
pub fn without_container(lang: Language, node: Node, src: &[u8]) -> Option<Signature> {
    from_node_in(lang, node, src, Container::Skip)
}

/// [`from_node`] ; `container` : la classe qui contient la déclaration, à chercher ou déjà
/// connue (`Skip` : `container` reste vide, et ce qui en dépend aussi : la sorte, les
/// paramètres en Python).
fn from_node_in(lang: Language, node: Node, src: &[u8], container: Container) -> Option<Signature> {
    let container_of = |node: Node, src: &[u8]| match container {
        Container::Find => container_of(node, src),
        Container::Known(class) => class.map(|c| container_name(c, src)).unwrap_or_default(),
        Container::Skip => String::new(),
    };
    let mut sig = Signature { line: node.start_position().row, ..Default::default() };
    match (lang, node.kind()) {
        (Language::Php, "function_definition" | "method_declaration") => {
            sig.name = text(node.child_by_field_name("name")?, src).to_string();
            sig.params = php_params(node.child_by_field_name("parameters")?, src);
            sig.ret = node.child_by_field_name("return_type").map(|r| squash(text(r, src))).unwrap_or_default();
            if node.kind() == "method_declaration" {
                sig.container = container_of(node, src);
                sig.kind = if sig.name.eq_ignore_ascii_case("__construct") { SigKind::Constructor } else { SigKind::Method };
            }
            if let Some(d) = doc_comment(node, src) {
                apply_doc(&mut sig, parse_docblock(d));
            }
        }
        (
            Language::JavaScript | Language::TypeScript | Language::Tsx,
            k @ ("function_declaration" | "generator_function_declaration" | "method_definition" | "method_signature" | "function_signature" | "construct_signature" | "abstract_method_signature"),
        ) => {
            sig.name = match k {
                "construct_signature" => "constructor".to_string(),
                _ => text(node.child_by_field_name("name")?, src).to_string(),
            };
            sig.params = js_params(node.child_by_field_name("parameters")?, src);
            let ret = node.child_by_field_name("return_type").or_else(|| node.child_by_field_name("type"));
            sig.ret = ret.map(|r| squash(text(r, src).trim_start_matches(':').trim())).unwrap_or_default();
            sig.container = container_of(node, src);
            sig.kind = match k {
                "construct_signature" => SigKind::Constructor,
                _ if sig.name == "constructor" => SigKind::Constructor,
                _ if sig.container.is_empty() => SigKind::Function,
                _ => SigKind::Method,
            };
            if let Some(d) = doc_comment(node, src) {
                apply_doc(&mut sig, parse_docblock(d));
            }
        }
        (Language::JavaScript | Language::TypeScript | Language::Tsx, "variable_declarator") => {
            // const f = (a, b) => … ; const g = function (a) {…}
            let value = node.child_by_field_name("value").filter(|v| matches!(v.kind(), "arrow_function" | "function_expression" | "function"))?;
            sig.name = text(node.child_by_field_name("name")?, src).to_string();
            sig.params = match value.child_by_field_name("parameters") {
                Some(p) => js_params(p, src),
                None => value.child_by_field_name("parameter").map(|p| vec![Param { name: text(p, src).to_string(), ..Default::default() }]).unwrap_or_default(),
            };
            if let Some(d) = doc_comment(node, src) {
                apply_doc(&mut sig, parse_docblock(d));
            }
        }
        (Language::TypeScript | Language::Tsx, "property_signature") => {
            sig.name = text(node.child_by_field_name("name")?, src).to_string();
            sig.ret = node.child_by_field_name("type").map(|r| squash(text(r, src).trim_start_matches(':').trim())).unwrap_or_default();
            sig.container = container_of(node, src);
            sig.kind = SigKind::Property;
            if let Some(d) = doc_comment(node, src) {
                apply_doc(&mut sig, parse_docblock(d));
            }
        }
        (Language::Python, "function_definition") => {
            sig.name = text(node.child_by_field_name("name")?, src).to_string();
            sig.container = container_of(node, src);
            sig.params = py_params(node.child_by_field_name("parameters")?, src, !sig.container.is_empty());
            sig.ret = node.child_by_field_name("return_type").map(|r| squash(text(r, src))).unwrap_or_default();
            sig.kind = match (sig.container.is_empty(), sig.name.as_str()) {
                (true, _) => SigKind::Function,
                (false, "__init__") => SigKind::Constructor,
                _ => SigKind::Method,
            };
            let body = node.child_by_field_name("body");
            let first = body.and_then(|b| b.named_child(0)).filter(|s| s.kind() == "expression_statement").and_then(|s| s.named_child(0)).filter(|s| s.kind() == "string");
            if let Some(s) = first {
                apply_doc(&mut sig, parse_docstring(text(s, src)));
            }
        }
        _ => return None,
    }
    Some(sig)
}

/// Toutes les signatures d'un fichier.
pub fn signatures(syntax: &Syntax, rope: &Rope, lang: Language) -> Vec<Signature> {
    let Some(tree) = syntax.tree() else { return Vec::new() };
    let src = rope.to_string();
    signatures_in(lang, tree.root_node(), src.as_bytes())
}

pub fn signatures_in(lang: Language, root: Node, src: &[u8]) -> Vec<Signature> {
    signatures_walk(lang, root, src, None)
}

/// [`signatures_in`], et le type de retour de chaque déclaration trouvée, par octet de début de
/// son nœud : ce que la hiérarchie des types en garde, sans refaire la signature (voir
/// `hierarchy::type_decls_with`).
pub fn signatures_in_rets(lang: Language, root: Node, src: &[u8]) -> (Vec<Signature>, std::collections::HashMap<usize, String>) {
    let mut rets = std::collections::HashMap::new();
    let sigs = signatures_walk(lang, root, src, Some(&mut rets));
    (sigs, rets)
}

/// Le parcours de [`signatures_in`]. Le parent de chaque nœud et la classe qui le contient (le
/// plus proche ancêtre de `is_container`) viennent du parcours : `Node::parent` redescend depuis
/// la racine de l'arbre, deux fois au moins par méthode.
fn signatures_walk(lang: Language, root: Node, src: &[u8], mut rets: Option<&mut std::collections::HashMap<usize, String>>) -> Vec<Signature> {
    let mut out = Vec::new();
    let mut stack: Vec<(Node, Option<Node>, Option<Node>)> = vec![(root, None, None)];
    let mut c = root.walk();
    while let Some((n, parent, class)) = stack.pop() {
        if let Some(s) = from_node_in(lang, n, src, Container::Known(class)) {
            if let Some(r) = rets.as_deref_mut() {
                r.insert(n.start_byte(), s.ret.clone());
            }
            out.push(s);
        }
        // Pas de descente dans les corps de fonctions : seules les déclarations comptent.
        if matches!(n.kind(), "compound_statement" | "statement_block" | "block")
            && parent.is_some_and(|p| {
                matches!(
                    p.kind(),
                    "function_definition"
                        | "method_declaration"
                        | "function_declaration"
                        | "method_definition"
                        | "arrow_function"
                        | "function_expression"
                        | "anonymous_function"
                        | "generator_function_declaration"
                )
            })
        {
            continue;
        }
        let class = if is_container(n.kind()) { Some(n) } else { class };
        for ch in n.named_children(&mut c) {
            stack.push((ch, Some(n), class));
        }
    }
    out.sort_by_key(|s| s.line);
    out
}

/// [`signatures_in`] sur des nœuds déjà relevés (l'index relève ceux d'un fichier PHP une fois
/// pour toutes ses passes) : le même parcours, le parent d'un bloc lu dans le relevé plutôt que
/// redescendu depuis la racine.
pub fn signatures_flat(lang: Language, flat: &crate::flat::Flat, src: &[u8]) -> Vec<Signature> {
    signatures_flat_rets(lang, flat, src).0
}

/// [`signatures_flat`], et le type de retour de chaque déclaration trouvée, par octet de début
/// de son nœud : ce que la hiérarchie des types en garde, sans refaire la signature.
pub fn signatures_flat_rets(lang: Language, flat: &crate::flat::Flat, src: &[u8]) -> (Vec<Signature>, std::collections::HashMap<usize, String>) {
    let (sigs, at) = signatures_flat_at(lang, flat, src);
    let rets = at.iter().map(|(b, i)| (*b, sigs[*i].ret.clone())).collect();
    (sigs, rets)
}

/// [`signatures_flat`], et le rang dans la liste rendue de la signature de chaque déclaration,
/// par octet de début de son nœud : les types PHP et la hiérarchie la reprennent sans refaire
/// la signature (commentaire de doc compris).
pub fn signatures_flat_at(lang: Language, flat: &crate::flat::Flat, src: &[u8]) -> (Vec<Signature>, std::collections::HashMap<usize, usize>) {
    let mut out: Vec<(usize, Signature)> = Vec::new();
    flat.walk(0, |i, n, k| {
        if let Some(s) = from_node(lang, n, src) {
            out.push((n.start_byte(), s));
        }
        !(matches!(k, "compound_statement" | "statement_block" | "block")
            && flat.parent_of(i).is_some_and(|p| {
                matches!(
                    flat.kind_at(p),
                    "function_definition"
                        | "method_declaration"
                        | "function_declaration"
                        | "method_definition"
                        | "arrow_function"
                        | "function_expression"
                        | "anonymous_function"
                        | "generator_function_declaration"
                )
            }))
    });
    // Le tri par ligne, stable, comme avant.
    out.sort_by_key(|(_, s)| s.line);
    let mut at = std::collections::HashMap::new();
    let sigs = out
        .into_iter()
        .enumerate()
        .map(|(i, (b, s))| {
            at.insert(b, i);
            s
        })
        .collect();
    (sigs, at)
}

// ---------------------------------------------------------------- appel sous le curseur

/// Ce que l'on sait du receveur d'un appel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Receiver {
    /// Fonction libre : `f()`.
    None,
    /// `$this->f()`, `self::f()`, `self.f()` : la classe qui contient l'appel.
    This(String),
    /// Classe connue : `A::f()`, `new A()`, `Math.max()`.
    Class(String),
    /// Expression dont on ignore le type : `$o->f()`, `x.f()`.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallSite {
    pub name: String,
    pub receiver: Receiver,
    /// Argument en cours (à partir de 0).
    pub arg: usize,
    /// Octet de la parenthèse ouvrante.
    pub open: usize,
}

/// L'appel dont les parenthèses contiennent l'octet `pos`. Lu dans le texte plutôt que dans
/// l'arbre : pendant la saisie, l'appel est presque toujours incomplet (pas de parenthèse
/// fermante), et l'arbre n'y voit qu'une erreur. Les chaînes et les commentaires sont sautés.
/// `class` : la classe qui contient la position (pour `$this->`, `self::`, `self.`).
pub fn call_at(lang: Language, src: &str, pos: usize, class: &str) -> Option<CallSite> {
    let from = pos.saturating_sub(4000);
    let from = (from..pos).find(|&i| src.is_char_boundary(i)).unwrap_or(pos);
    let text = &src[from..pos];
    let b = text.as_bytes();
    let hash_comments = matches!(lang, Language::Php | Language::Python);
    // Pile des ouvrants : (octet, est une parenthèse, virgules vues).
    let mut stack: Vec<(usize, bool, usize)> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'"' | b'\'' | b'`' => {
                i += 1;
                while i < b.len() && b[i] != c {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'/') && lang != Language::Python => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'#' if hash_comments && b.get(i + 1) != Some(&b'[') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b'(' | b'[' | b'{' => stack.push((i, c == b'(', 0)),
            b')' | b']' | b'}' => {
                stack.pop();
            }
            b',' => {
                if let Some(top) = stack.last_mut() {
                    top.2 += 1;
                }
            }
            // Une instruction terminée hors parenthèses : rien d'ouvert ne la traverse.
            b';' if stack.last().is_none_or(|t| !t.1) => stack.clear(),
            _ => {}
        }
        i += 1;
    }
    let &(open, true, arg) = stack.last()? else { return None };
    let (name, receiver) = callee_text(lang, &text[..open], class)?;
    Some(CallSite { name, receiver, arg, open: from + open })
}

/// Le nom appelé juste avant une parenthèse ouvrante, et son receveur.
fn callee_text(lang: Language, before: &str, class: &str) -> Option<(String, Receiver)> {
    let before = before.trim_end();
    let is_ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$' || c == '\\';
    let start = before.rfind(|c: char| !is_ident(c)).map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
    let raw = &before[start..];
    let name = raw.rsplit('\\').next().unwrap_or(raw);
    if name.is_empty() || name.starts_with('$') || name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "if" | "elseif"
            | "while"
            | "for"
            | "foreach"
            | "switch"
            | "catch"
            | "function"
            | "fn"
            | "return"
            | "echo"
            | "print"
            | "isset"
            | "unset"
            | "empty"
            | "list"
            | "array"
            | "match"
            | "def"
            | "class"
            | "and"
            | "or"
            | "not"
            | "in"
            | "elif"
            | "with"
            | "use"
            | "declare"
            | "exit"
            | "die"
            | "eval"
            | "include"
            | "require"
            | "include_once"
            | "require_once"
            | "typeof"
            | "await"
            | "yield"
            | "lambda"
    ) {
        return None;
    }
    let rest = before[..start].trim_end();
    let this = || Receiver::This(class.to_string());
    // new Classe(
    if rest.ends_with("new") && rest[..rest.len() - 3].chars().last().is_none_or(|c| !is_ident(c)) {
        let ctor = if lang == Language::Php { "__construct" } else { "constructor" };
        return Some((ctor.to_string(), Receiver::Class(name.to_string())));
    }
    let object = |r: &str| {
        let r = r.trim_end();
        // Après le caractère trouvé, quelle que soit sa longueur (espace insécable, « …).
        let s = r.rfind(|c: char| !is_ident(c)).map_or(0, |i| i + r[i..].chars().next().map_or(1, char::len_utf8));
        r[s..].to_string()
    };
    if let Some(r) = rest.strip_suffix("?->").or_else(|| rest.strip_suffix("->")) {
        return Some((name.to_string(), if object(r) == "$this" { this() } else { Receiver::Unknown }));
    }
    if let Some(r) = rest.strip_suffix("::") {
        let scope = object(r);
        let scope = scope.rsplit('\\').next().unwrap_or(&scope).to_string();
        let recv = match scope.to_ascii_lowercase().as_str() {
            "self" | "static" | "parent" => this(),
            "" => Receiver::Unknown,
            _ => Receiver::Class(scope),
        };
        return Some((name.to_string(), recv));
    }
    if let Some(r) = rest.strip_suffix('.').filter(|_| lang != Language::Php) {
        let o = object(r);
        let recv = match o.as_str() {
            "this" | "self" | "cls" => this(),
            "" => Receiver::Unknown,
            o if r.trim_end().ends_with(o) && !r.trim_end().ends_with(')') => Receiver::Class(o.to_string()),
            _ => Receiver::Unknown,
        };
        return Some((name.to_string(), recv));
    }
    if lang == Language::Python && name.chars().next().is_some_and(char::is_uppercase) {
        return Some(("__init__".to_string(), Receiver::Class(name.to_string())));
    }
    Some((name.to_string(), Receiver::None))
}

fn this_class<S: Src + ?Sized>(node: Node, src: &S) -> String {
    container_of(node, src)
}

/// Nom appelé et receveur d'un nœud d'appel.
fn callee<S: Src + ?Sized>(lang: Language, call: Node, src: &S) -> Option<(String, Receiver)> {
    let last = |s: &str| s.rsplit(['\\', '.']).next().unwrap_or(s).to_string();
    match (lang, call.kind()) {
        (Language::Php, "function_call_expression") => Some((last(&txt(call.child_by_field_name("function")?, src)), Receiver::None)),
        (Language::Php, "member_call_expression" | "nullsafe_member_call_expression") => {
            let name = txt(call.child_by_field_name("name")?, src).to_string();
            let obj = call.child_by_field_name("object").map(|o| txt(o, src)).unwrap_or_default();
            Some((name, if obj == "$this" { Receiver::This(this_class(call, src)) } else { Receiver::Unknown }))
        }
        (Language::Php, "scoped_call_expression") => {
            let name = txt(call.child_by_field_name("name")?, src).to_string();
            let scope = call.child_by_field_name("scope").map(|o| txt(o, src)).unwrap_or_default();
            let recv = match scope.to_ascii_lowercase().as_str() {
                "self" | "static" | "parent" => Receiver::This(this_class(call, src)),
                _ => Receiver::Class(last(&scope)),
            };
            Some((name, recv))
        }
        (Language::Php, "object_creation_expression") => {
            let mut c = call.walk();
            let class = call.named_children(&mut c).find(|n| matches!(n.kind(), "name" | "qualified_name")).map(|n| last(&txt(n, src)))?;
            Some(("__construct".into(), Receiver::Class(class)))
        }
        (Language::JavaScript | Language::TypeScript | Language::Tsx, "call_expression") => {
            let f = call.child_by_field_name("function")?;
            match f.kind() {
                "identifier" => Some((txt(f, src).to_string(), Receiver::None)),
                "member_expression" => {
                    let name = txt(f.child_by_field_name("property")?, src).to_string();
                    let obj = f.child_by_field_name("object")?;
                    let recv = match (obj.kind(), &*txt(obj, src)) {
                        ("this", _) => Receiver::This(this_class(call, src)),
                        ("identifier", o) => Receiver::Class(o.to_string()),
                        _ => Receiver::Unknown,
                    };
                    Some((name, recv))
                }
                _ => None,
            }
        }
        (Language::JavaScript | Language::TypeScript | Language::Tsx, "new_expression") => {
            let c = call.child_by_field_name("constructor")?;
            Some(("constructor".into(), Receiver::Class(last(&txt(c, src)))))
        }
        (Language::Python, "call") => {
            let f = call.child_by_field_name("function")?;
            match f.kind() {
                "identifier" => Some((txt(f, src).to_string(), Receiver::None)),
                "attribute" => {
                    let name = txt(f.child_by_field_name("attribute")?, src).to_string();
                    let obj = f.child_by_field_name("object").map(|o| txt(o, src)).unwrap_or_default();
                    Some((name, if obj == "self" || obj == "cls" { Receiver::This(this_class(call, src)) } else { Receiver::Unknown }))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Un appel et ses arguments, pour les indications en ligne (noms des paramètres).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallArgs {
    pub name: String,
    pub receiver: Receiver,
    /// (octet de début, est une valeur littérale) de chaque argument positionnel ; les
    /// arguments nommés arrêtent la liste.
    pub args: Vec<(usize, bool)>,
}

fn is_literal(lang: Language, n: Node) -> bool {
    let n = if n.kind() == "unary_op_expression" || n.kind() == "unary_expression" { n.named_child(0).unwrap_or(n) } else { n };
    match lang {
        Language::Php => matches!(n.kind(), "integer" | "float" | "string" | "encapsed_string" | "boolean" | "null" | "heredoc" | "nowdoc"),
        Language::Python => matches!(n.kind(), "integer" | "float" | "string" | "true" | "false" | "none"),
        _ => matches!(n.kind(), "number" | "string" | "template_string" | "true" | "false" | "null" | "undefined"),
    }
}

/// Les appels dont les arguments commencent dans la plage d'octets donnée.
pub fn calls_in<S: Src + ?Sized>(lang: Language, root: Node, src: &S, range: Range<usize>) -> Vec<CallArgs> {
    let mut out = Vec::new();
    // Le champ cherché par son numéro : par son nom, Tree-sitter compare le nom à tous ceux de
    // la grammaire, pour chaque nœud parcouru.
    let arguments = root.language().field_id_for_name("arguments");
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.end_byte() < range.start || n.start_byte() > range.end {
            continue;
        }
        let args_field = if lang == Language::Php && n.kind() == "object_creation_expression" { None } else { arguments.and_then(|f| n.child_by_field_id(f.get())) };
        let args = args_field.or_else(|| {
            if n.kind() != "object_creation_expression" {
                return None;
            }
            let mut c = n.walk();
            n.named_children(&mut c).find(|ch| ch.kind() == "arguments")
        });
        if let Some(args) = args
            && args.start_byte() >= range.start
        {
            let mut list = Vec::new();
            let mut c = args.walk();
            for a in args.named_children(&mut c) {
                let (value, named) = match (lang, a.kind()) {
                    (Language::Php, "argument") => (a.named_child(a.named_child_count().saturating_sub(1) as u32), a.child_by_field_name("name").is_some()),
                    (Language::Php, "variadic_unpacking") => break,
                    (Language::Python, "keyword_argument") => (None, true),
                    (_, "spread_element" | "list_splat" | "dictionary_splat") => break,
                    (_, "comment") => continue,
                    _ => (Some(a), false),
                };
                if named {
                    break;
                }
                list.push((a.start_byte(), value.is_some_and(|v| is_literal(lang, v))));
            }
            // L'appelé (texte lu, classe englobante remontée) seulement pour un appel qui a
            // une valeur littérale : la plupart n'en ont pas.
            if list.iter().any(|a| a.1)
                && let Some((name, receiver)) = callee(lang, n, src)
            {
                out.push(CallArgs { name, receiver, args: list });
            }
        }
        // Seulement les enfants qui touchent la plage : le corps d'une grosse classe (des
        // milliers de méthodes) n'est pas parcouru en entier à chaque image du défilement.
        let mut c = n.walk();
        if c.goto_first_child_for_byte(range.start).is_some() {
            loop {
                let ch = c.node();
                if ch.start_byte() > range.end {
                    break;
                }
                if ch.is_named() {
                    stack.push(ch);
                }
                if !c.goto_next_sibling() {
                    break;
                }
            }
        }
    }
    out
}

/// Ce qui est sous le curseur, pour la documentation rapide et le survol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocTarget {
    /// Fonction, méthode ou classe (code).
    Code {
        name: String,
        receiver: Receiver,
    },
    /// Propriété CSS (nom, ou valeur dont on montre la propriété).
    CssProperty(String),
    /// Élément HTML, ou attribut (avec son élément).
    HtmlTag(String),
    HtmlAttribute {
        tag: String,
        name: String,
    },
}

pub fn doc_target(lang: Language, root: Node, src: &[u8], pos: usize) -> Option<DocTarget> {
    let node = root.descendant_for_byte_range(pos, pos)?;
    match lang {
        Language::Css => {
            let mut n = node;
            loop {
                if n.kind() == "property_name" {
                    return Some(DocTarget::CssProperty(text(n, src).to_string()));
                }
                if n.kind() == "declaration" {
                    let p = n.named_child(0).filter(|c| c.kind() == "property_name")?;
                    return Some(DocTarget::CssProperty(text(p, src).to_string()));
                }
                n = n.parent()?;
            }
        }
        Language::Html => {
            let mut n = node;
            loop {
                match n.kind() {
                    "tag_name" => return Some(DocTarget::HtmlTag(text(n, src).to_ascii_lowercase())),
                    "attribute_name" => {
                        let tag = n.parent().and_then(|a| a.parent()).and_then(|t| t.named_child(0)).filter(|t| t.kind() == "tag_name").map(|t| text(t, src).to_ascii_lowercase()).unwrap_or_default();
                        return Some(DocTarget::HtmlAttribute { tag, name: text(n, src).to_ascii_lowercase() });
                    }
                    "attribute" => {
                        let a = n.named_child(0).filter(|c| c.kind() == "attribute_name")?;
                        return doc_target(lang, root, src, a.start_byte());
                    }
                    _ => {}
                }
                n = n.parent()?;
            }
        }
        _ => {
            if !matches!(node.kind(), "name" | "identifier" | "property_identifier" | "type_identifier") {
                return None;
            }
            let parent = node.parent()?;
            // Le nom appelé d'un appel : même receveur que pour l'aide aux paramètres.
            let mut call = parent;
            if matches!(call.kind(), "member_expression" | "attribute" | "qualified_name") {
                call = call.parent()?;
            }
            if let Some((name, receiver)) = callee(lang, call, src) {
                let own = text(node, src);
                if name == own || (name == "__construct" || name == "constructor") {
                    return Some(DocTarget::Code { name, receiver });
                }
            }
            // Une déclaration : sa propre doc.
            if matches!(parent.kind(), "function_definition" | "method_declaration" | "function_declaration" | "method_definition") {
                return Some(DocTarget::Code { name: text(node, src).to_string(), receiver: Receiver::This(container_of(parent, src)) });
            }
            // Un nom de classe, un accès à une propriété : on cherche le nom tel quel.
            if matches!(parent.kind(), "member_expression" | "member_access_expression" | "named_type" | "class_constant_access_expression") || node.kind() == "property_identifier" {
                let recv = match parent.child_by_field_name("object").map(|o| (o.kind(), text(o, src))) {
                    Some(("identifier", o)) => Receiver::Class(o.to_string()),
                    _ => Receiver::Unknown,
                };
                return Some(DocTarget::Code { name: text(node, src).to_string(), receiver: recv });
            }
            None
        }
    }
}

// ---------------------------------------------------------------- forme compacte

/// Une signature par enregistrement, champs séparés par 0x1F, enregistrements par 0x1E :
/// la forme des bases de documentation intégrées (générées par `examples/gen_docs.rs`).
pub fn encode(sigs: &[Signature]) -> String {
    let mut out = String::new();
    let esc = |s: &str| s.replace(['\u{1e}', '\u{1f}', '\u{1d}'], " ");
    for s in sigs {
        let kind = match s.kind {
            SigKind::Function => 'F',
            SigKind::Method => 'M',
            SigKind::Constructor => 'C',
            SigKind::Property => 'P',
            SigKind::Class => 'K',
        };
        out.push(kind);
        for f in [&s.container, &s.name, &s.ret, &s.doc] {
            out.push('\u{1f}');
            out.push_str(&esc(f));
        }
        for p in &s.params {
            out.push('\u{1d}');
            let flags = format!("{}{}", if p.variadic { "v" } else { "" }, if p.optional { "o" } else { "" });
            out.push_str(&[esc(&p.name), esc(&p.ty), esc(&p.default), esc(&p.doc), flags].join("\u{1f}"));
        }
        out.push('\u{1e}');
    }
    out
}

pub fn decode(data: &str) -> Vec<Signature> {
    let mut out = Vec::new();
    for rec in data.split('\u{1e}').filter(|r| !r.is_empty()) {
        let mut parts = rec.split('\u{1d}');
        let head = parts.next().unwrap_or("");
        let mut f = head.split('\u{1f}');
        let kind = match f.next() {
            Some("M") => SigKind::Method,
            Some("C") => SigKind::Constructor,
            Some("P") => SigKind::Property,
            Some("K") => SigKind::Class,
            _ => SigKind::Function,
        };
        let mut next = || f.next().unwrap_or("").to_string();
        let (container, name, ret, doc) = (next(), next(), next(), next());
        let params = parts
            .map(|p| {
                let mut g = p.split('\u{1f}');
                let mut n = || g.next().unwrap_or("").to_string();
                let (name, ty, default, doc, flags) = (n(), n(), n(), n(), n());
                Param { name, ty, default, doc, variadic: flags.contains('v'), optional: flags.contains('o') }
            })
            .collect();
        out.push(Signature { kind, container, name, params, ret, doc, line: 0 });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(lang: Language, src: &str) -> tree_sitter::Tree {
        let mut p = tree_sitter::Parser::new();
        p.set_language(&crate::syntax::ts_language(lang).unwrap()).unwrap();
        p.parse(src, None).unwrap()
    }

    #[test]
    fn php_signature_with_phpdoc() {
        let src = "<?php\nclass A {\n    /**\n     * Envoie un <b>message</b>.\n     *\n     * @param array<string, int> $opts Les options\n     *        sur deux lignes.\n     * @param int $n Combien.\n     * @return bool Vrai si envoyé.\n     */\n    public function send(array $opts, int $n = 3, string ...$to): bool {}\n}\n";
        let t = parse(Language::Php, src);
        let sigs = signatures_in(Language::Php, t.root_node(), src.as_bytes());
        assert_eq!(sigs.len(), 1);
        let s = &sigs[0];
        assert_eq!((s.container.as_str(), s.name.as_str(), s.kind), ("A", "send", SigKind::Method));
        assert_eq!(s.params[0].ty, "array<string, int>");
        assert_eq!(s.params[0].doc, "Les options sur deux lignes.");
        assert_eq!((s.params[1].default.as_str(), s.params[1].optional), ("3", true));
        assert!(s.params[2].variadic);
        assert_eq!(s.doc, "Envoie un message .\n\n↳ Vrai si envoyé.");
        assert_eq!(decode(&encode(&sigs)), sigs.iter().map(|s| Signature { line: 0, ..s.clone() }).collect::<Vec<_>>());
    }

    #[test]
    fn calls_under_the_cursor() {
        let src = "<?php\nclass A { function f() { $this->g(1, foo(2, ";
        let c = call_at(Language::Php, src, src.len(), "A").unwrap();
        assert_eq!((c.name.as_str(), c.arg), ("foo", 1));
        let c = call_at(Language::Php, "<?php $this->g(1, 'a,(b', ", 26, "A").unwrap();
        assert_eq!((c.name.as_str(), c.arg, c.receiver), ("g", 2, Receiver::This("A".into())));
        assert_eq!(call_at(Language::Php, "<?php if ($a, ", 14, ""), None);
        assert_eq!(call_at(Language::Php, "<?php f(1); g", 13, ""), None);
        let src = "<?php\n$o->send(['a' => 1], 2);\nA::make(1);\nnew B(1, 2);\n";
        let at = |needle: &str| call_at(Language::Php, src, src.find(needle).unwrap(), "").unwrap();
        let c = at(" 2);");
        assert_eq!((c.name.as_str(), c.arg, c.receiver.clone()), ("send", 1, Receiver::Unknown));
        assert_eq!(at("1);\nnew").receiver, Receiver::Class("A".into()));
        assert_eq!(at("1, 2);").name, "__construct");
        let js = "Math.max(1, ";
        let c = call_at(Language::JavaScript, js, js.len(), "").unwrap();
        assert_eq!((c.name.as_str(), c.arg, c.receiver), ("max", 1, Receiver::Class("Math".into())));
    }

    #[test]
    fn calls_with_literal_arguments() {
        let src = "<?php\n$s = str_replace('a', $b, 'c');\nfoo($x);\nbar(name: 1);\n";
        let t = parse(Language::Php, src);
        let calls = calls_in(Language::Php, t.root_node(), src.as_bytes(), 0..src.len());
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "str_replace");
        assert_eq!(calls[0].args.iter().map(|a| a.1).collect::<Vec<_>>(), [true, false, true]);
        assert_eq!(&src[calls[0].args[2].0..calls[0].args[2].0 + 3], "'c'");
    }

    /// Le parcours d'avant : la classe de chaque déclaration cherchée en remontant l'arbre, le
    /// parent de chaque bloc par `Node::parent`.
    fn signatures_naive(lang: Language, root: Node, src: &[u8]) -> Vec<Signature> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            if let Some(s) = from_node(lang, n, src) {
                out.push(s);
            }
            if matches!(n.kind(), "compound_statement" | "statement_block" | "block")
                && n.parent().is_some_and(|p| matches!(p.kind(), "function_definition" | "method_declaration" | "function_declaration" | "method_definition" | "arrow_function" | "function_expression" | "anonymous_function" | "generator_function_declaration"))
            {
                continue;
            }
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                stack.push(ch);
            }
        }
        out.sort_by_key(|s| s.line);
        out
    }

    /// Les signatures, et les types de retour par octet de début, les mêmes que par le parcours
    /// d'avant : classes imbriquées, fonctions dans des fonctions, décorateurs, fichiers coupés.
    #[test]
    fn signatures_same_as_naive() {
        let py = "import x\n@dec\nclass A(B):\n    \"\"\"Doc.\"\"\"\n    def m(self, a: int = 1, *args) -> Foo:\n        \"\"\"Fait m.\n\n        Returns:\n            Bar: le bar.\n        \"\"\"\n        def inner(y):\n            class Local:\n                def l(self): pass\n        return 1\n    class Inner:\n        @staticmethod\n        def s(cls, b) -> 'A':\n            pass\n    if True:\n        def cond(self): pass\ndef free(a, /, b, *, c):\n    return a\nclass E:\n    pass\n";
        let php = "<?php\nclass K extends P {\n  /** @return Foo */\n  function a() { $f = function () {}; }\n  function b(): int { return 1; }\n}\ninterface I { function i(); }\nfunction free() { class Late { function l() {} } }\n";
        let ts = "class A { m(): number { return 1; } }\ninterface I { f(a: string): void; p: number; }\nfunction g() { class L { h() {} } }\nconst k = (a) => a;\n";
        for (lang, src) in [(Language::Python, py), (Language::Php, php), (Language::TypeScript, ts)] {
            let mut cases: Vec<String> = vec![src.to_string()];
            cases.extend((1..src.len()).step_by(5).filter(|&c| src.is_char_boundary(c)).map(|c| src[..c].to_string()));
            for src in &cases {
                let t = parse(lang, src);
                let want = signatures_naive(lang, t.root_node(), src.as_bytes());
                assert_eq!(format!("{:?}", signatures_in(lang, t.root_node(), src.as_bytes())), format!("{want:?}"), "{src}");
                let (sigs, rets) = signatures_in_rets(lang, t.root_node(), src.as_bytes());
                assert_eq!(format!("{sigs:?}"), format!("{want:?}"));
                // Le retour de chaque déclaration, tel que la hiérarchie le calcule sans signature.
                let mut stack = vec![t.root_node()];
                while let Some(n) = stack.pop() {
                    if let Some(r) = rets.get(&n.start_byte())
                        && from_node(lang, n, src.as_bytes()).is_some()
                    {
                        assert_eq!(*r, ret_of(lang, n, src.as_bytes()));
                    }
                    let mut c = n.walk();
                    stack.extend(n.named_children(&mut c));
                }
            }
            assert!(!signatures_in(lang, parse(lang, src).root_node(), src.as_bytes()).is_empty());
        }
    }

    #[test]
    fn typescript_declarations_and_python() {
        let src = "interface Math {\n    /**\n     * Returns the larger of a set of supplied numeric expressions.\n     * @param values Numeric expressions to be evaluated.\n     */\n    max(...values: number[]): number;\n}\ndeclare function parseInt(string: string, radix?: number): number;\n";
        let t = parse(Language::TypeScript, src);
        let sigs = signatures_in(Language::TypeScript, t.root_node(), src.as_bytes());
        let max = sigs.iter().find(|s| s.name == "max").unwrap();
        assert_eq!((max.container.as_str(), max.ret.as_str()), ("Math", "number"));
        assert_eq!(max.params[0].doc, "Numeric expressions to be evaluated.");
        assert!(max.params[0].variadic);
        let pi = sigs.iter().find(|s| s.name == "parseInt").unwrap();
        assert!(pi.params[1].optional);
        let py = "class A:\n    def m(self, a: int = 1, *args):\n        \"\"\"Fait m.\n\n        Args:\n            a (int): Le a.\n        \"\"\"\n";
        let t = parse(Language::Python, py);
        let s = &signatures_in(Language::Python, t.root_node(), py.as_bytes())[0];
        assert_eq!(s.params.len(), 2);
        assert_eq!((s.params[0].name.as_str(), s.params[0].doc.as_str()), ("a", "Le a."));
        assert_eq!(s.doc, "Fait m.");
    }
}
