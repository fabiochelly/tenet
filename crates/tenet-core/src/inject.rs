//! Langages écrits dans les chaînes du code : du HTML dans un heredoc `<<<HTML` ou dans une
//! chaîne qui commence par une balise, du CSS, du JavaScript, du JSON ou du XML dans un heredoc
//! qui porte ce nom (le SQL a son propre chemin, voir `syntax`).
//!
//! Le contenu de la chaîne est analysé à part, ses zones interpolées (`$x`, `{$x}`, `${x}`)
//! masquées ; le résultat est gardé en mémoire d'après le texte, si bien qu'une frappe ailleurs
//! dans le fichier ne fait pas réanalyser la chaîne.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};

use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator};

use crate::language::Language;
use crate::syntax::{config, ts_language, Highlight};

/// Au-delà, une chaîne n'est pas analysée (comme pour le SQL).
pub const MAX_LEN: usize = 64 * 1024;

/// L'étiquette d'un heredoc ou d'un nowdoc (`<<<HTML`, `<<<'HTML'`, `<<<"HTML"`).
pub fn heredoc_label(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("<<<")?;
    let line = rest.split('\n').next()?.trim();
    let label = line.trim_matches(|c| c == '\'' || c == '"');
    (!label.is_empty() && label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')).then_some(label)
}

/// Le langage désigné par une étiquette de heredoc ou le nom d'un gabarit JavaScript
/// (html`…`, css`…`).
fn language_of_label(label: &str) -> Option<Language> {
    Some(match label.to_ascii_uppercase().as_str() {
        "HTML" | "HTM" | "XHTML" => Language::Html,
        "CSS" => Language::Css,
        "JS" | "JAVASCRIPT" => Language::JavaScript,
        "JSON" => Language::Json,
        "XML" => Language::Xml,
        "SQL" => Language::Sql,
        _ => return None,
    })
}

/// Un texte qui commence par du balisage : `<balise …>`, `</balise>`, `<!--`, `<!DOCTYPE`, ou un
/// peu de texte suivi d'une balise, si le texte se ferme plus loin par `</balise>`.
fn markup_start() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r#"(?i)^(?:\s*(?:<!--|<!DOCTYPE\s|</?[a-z][a-z0-9-]*(?:\s[^<>]*)?/?>)|[^<>]{0,80}\s<[a-z][a-z0-9-]*(?:\s[^<>]*)?/?>[\s\S]*</[a-z])"#)
            .unwrap()
    })
}

/// Compile d'avance l'expression de `markup_start` (voir `syntax::warm_strings`).
pub(crate) fn warm() {
    let _ = markup_start();
}

/// Les langages hôtes dont les chaînes peuvent contenir du HTML reconnu à son contenu.
fn hosts_markup(host: Language) -> bool {
    matches!(host, Language::Php | Language::JavaScript | Language::TypeScript | Language::Tsx | Language::Python | Language::Rust | Language::Lua)
}

/// Le langage écrit dans une chaîne (texte complet, guillemets compris) d'un fichier `host`.
/// `tag` : le nom d'un gabarit JavaScript étiqueté (html`…`). `Some(Language::Sql)` seulement
/// pour un heredoc `<<<SQL`, les autres requêtes étant reconnues par `syntax`.
pub fn injected_language(host: Language, text: &str, tag: Option<&str>) -> Option<Language> {
    if text.len() >= MAX_LEN {
        return None;
    }
    // Étiquette connue : son langage ; sinon (<<<EOT), le contenu décide.
    if let Some(lang) = heredoc_label(text).and_then(language_of_label) {
        return Some(lang);
    }
    if let Some(lang) = tag.and_then(language_of_label).filter(|l| matches!(l, Language::Html | Language::Css)) {
        return Some(lang);
    }
    if !hosts_markup(host) {
        return None;
    }
    let (a, b) = crate::syntax::string_content(text);
    markup_start().is_match(&text[a..b]).then_some(Language::Html)
}

/// Les zones interpolées d'une chaîne (en octets dans le fichier) : ses enfants nommés qui ne
/// sont pas du texte, accolades de `{$x}` comprises.
pub(crate) fn holes(node: Node, bytes: impl Fn(usize) -> Option<u8>) -> Vec<Range<usize>> {
    let text_like = |k: &str| k.contains("content") || k.contains("fragment") || k.contains("escape") || k == "string_value" || k == "nowdoc_string" || k.ends_with("_start") || k.ends_with("_end");
    let mut out = Vec::new();
    let mut push = |r: Range<usize>| {
        // `{$x}` : les accolades font partie de la zone.
        let r = if r.start > 0 && bytes(r.start - 1) == Some(b'{') && bytes(r.end) == Some(b'}') { r.start - 1..r.end + 1 } else { r };
        out.push(r);
    };
    let mut walk = node.walk();
    for child in node.named_children(&mut walk) {
        let kind = child.kind();
        if kind.ends_with("_body") {
            let mut w2 = child.walk();
            for c in child.named_children(&mut w2) {
                if !text_like(c.kind()) {
                    push(c.byte_range());
                }
            }
        } else if !text_like(kind) {
            push(child.byte_range());
        }
    }
    out
}

/// Le contenu à analyser : les zones interpolées (positions relatives au contenu) remplacées par
/// un texte neutre de même longueur, `\"` par ` "` (l'analyse ne voit que des guillemets).
pub(crate) fn mask(content: &str, holes: &[Range<usize>], lang: Language, escapes: bool) -> Vec<u8> {
    let mut b = content.as_bytes().to_vec();
    let filler = match lang {
        Language::Html | Language::Xml => b'x',
        _ => b'0',
    };
    for h in holes {
        let (s, e) = (h.start.min(b.len()), h.end.min(b.len()));
        b[s..e].fill(filler);
    }
    if escapes {
        for i in 0..b.len().saturating_sub(1) {
            if b[i] == b'\\' && matches!(b[i + 1], b'"' | b'\'' | b'`') {
                b[i] = b' ';
            }
        }
    }
    b
}

type Spans = Arc<Vec<(u32, u32, Highlight)>>;

/// La coloration d'un texte `lang` (tranches en octets), gardée en mémoire d'après le texte.
pub(crate) fn spans(lang: Language, text: &[u8]) -> Spans {
    static CACHE: OnceLock<Mutex<HashMap<u64, Spans>>> = OnceLock::new();
    let key = {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        lang.hash(&mut h);
        text.hash(&mut h);
        h.finish()
    };
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(s) = cache.lock().unwrap().get(&key) {
        return s.clone();
    }
    let s: Spans = Arc::new(compute(lang, text));
    let mut c = cache.lock().unwrap();
    if c.len() >= 512 {
        c.clear();
    }
    c.insert(key, s.clone());
    s
}

fn compute(lang: Language, text: &[u8]) -> Vec<(u32, u32, Highlight)> {
    thread_local! {
        static PARSERS: RefCell<HashMap<Language, Parser>> = RefCell::new(HashMap::new());
    }
    let (Some(cfg), Some(grammar)) = (config(lang), ts_language(lang)) else { return Vec::new() };
    // Un YAML trop profond fait avorter sa grammaire (voir syntax::YAML_MAX_BLOCK_COLUMN).
    if lang == Language::Yaml && crate::syntax::yaml_too_deep_chunks(std::iter::once(text)) {
        return Vec::new();
    }
    let tree = PARSERS.with(|p| {
        let mut p = p.borrow_mut();
        let parser = p.entry(lang).or_insert_with(|| {
            let mut parser = Parser::new();
            let _ = parser.set_language(&grammar);
            parser
        });
        parser.parse(text, None)
    });
    let Some(tree) = tree else { return Vec::new() };
    // Même règle que pour un fichier : la capture la plus interne gagne, et pour un même nœud,
    // le premier motif de la requête.
    let mut paint = vec![0u8; text.len()];
    let mut owner: HashMap<(usize, usize), usize> = HashMap::new();
    let mut cursor = QueryCursor::new();
    let mut captures = cursor.captures(&cfg.highlights, tree.root_node(), text);
    while let Some((m, index)) = captures.next() {
        let cap = m.captures()[*index];
        let Some(hl) = cfg.capture_map[cap.index as usize] else { continue };
        let r = cap.node.byte_range();
        let key = (r.start, r.end);
        if owner.get(&key).is_some_and(|&p| p < m.pattern_index) {
            continue;
        }
        owner.insert(key, m.pattern_index);
        let (a, b) = (r.start.min(text.len()), r.end.min(text.len()));
        paint[a..b].fill(hl as u8);
    }
    // Le CSS des <style>, le JavaScript des <script> et des attributs style="…", onclick="…".
    if lang == Language::Html {
        for (r, sub) in html_embedded(tree.root_node(), None, &|r: Range<usize>| String::from_utf8_lossy(&text[r]).into_owned()) {
            paint_embedded(&mut paint, 0, r.clone(), sub, &text[r]);
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < paint.len() {
        let v = paint[i];
        let start = i;
        while i < paint.len() && paint[i] == v {
            i += 1;
        }
        if let Some(hl) = Highlight::from_u8(v) {
            out.push((start as u32, i as u32, hl));
        }
    }
    out
}

/// Repère dans un arbre HTML les zones écrites dans un autre langage.
fn html_embedded_query() -> Option<&'static Query> {
    static Q: OnceLock<Option<Query>> = OnceLock::new();
    Q.get_or_init(|| {
        Query::new(
            &tree_sitter_html::LANGUAGE.into(),
            r#"
(script_element (start_tag) @start (raw_text) @js)
(style_element (raw_text) @css)
(attribute (attribute_name) @name (quoted_attribute_value (attribute_value) @value))
"#,
        )
        .ok()
    })
    .as_ref()
}

/// Les zones CSS et JavaScript d'un arbre HTML (en octets), limitées à `range` s'il est donné :
/// contenu des <style> et <script> (sauf un `type` qui n'est pas du JavaScript), valeur des
/// attributs `style` et `on…`. `text` donne le texte d'une zone de l'arbre.
pub(crate) fn html_embedded(root: Node, range: Option<Range<usize>>, text: &dyn Fn(Range<usize>) -> String) -> Vec<(Range<usize>, Language)> {
    let Some(query) = html_embedded_query() else { return Vec::new() };
    let mut cursor = QueryCursor::new();
    if let Some(r) = range {
        cursor.set_byte_range(r);
    }
    let mut out = Vec::new();
    let names = query.capture_names();
    let mut matches = cursor.matches(query, root, |n: Node| std::iter::once(text(n.byte_range()).into_bytes()));
    while let Some(m) = matches.next() {
        let get = |name: &str| m.captures().iter().find(|c| names[c.index as usize] == name).map(|c| c.node);
        let found = if let Some(js) = get("js") {
            let start = get("start").map(|n| text(n.byte_range()).to_ascii_lowercase()).unwrap_or_default();
            let plain = !start.contains("type") || ["javascript", "module", "ecmascript"].iter().any(|t| start.contains(t));
            plain.then_some((js, Language::JavaScript))
        } else if let Some(css) = get("css") {
            Some((css, Language::Css))
        } else if let (Some(name), Some(value)) = (get("name"), get("value")) {
            let name = text(name.byte_range()).to_ascii_lowercase();
            if name == "style" {
                Some((value, Language::Css))
            } else if name.len() > 2 && name.starts_with("on") && name.bytes().all(|c| c.is_ascii_alphabetic()) {
                Some((value, Language::JavaScript))
            } else {
                None
            }
        } else {
            None
        };
        if let Some((node, lang)) = found
            && node.byte_range().len() < MAX_LEN
        {
            out.push((node.byte_range(), lang));
        }
    }
    out
}

/// Peint la zone `region` (octets du texte, `paint` commençant à `offset`), écrite en `lang` et de
/// texte `bytes` : ce qui n'a pas d'autre couleur que « chaîne » prend celles du langage.
pub(crate) fn paint_embedded(paint: &mut [u8], offset: usize, region: Range<usize>, lang: Language, bytes: &[u8]) {
    let end = offset + paint.len();
    let (sa, sb) = (region.start.max(offset), region.end.min(end));
    if sa >= sb {
        return;
    }
    let (string, value) = (Highlight::String as u8, Highlight::HtmlValue as u8);
    for v in &mut paint[sa - offset..sb - offset] {
        if *v == string || *v == value {
            *v = 0;
        }
    }
    // Attribut style="…" : des déclarations sans règle, que la grammaire CSS ne lit que dans
    // un bloc ; elles y sont placées (deux octets devant).
    let wrapped = lang == Language::Css && !bytes.contains(&b'{');
    let spans = if wrapped { spans(lang, &[b"*{".as_slice(), bytes, b"\n}"].concat()) } else { spans(lang, bytes) };
    let shift = if wrapped { 2 } else { 0 };
    for &(s, e, hl) in spans.iter() {
        let (s, e) = (s as usize, (e as usize).min(shift + bytes.len()));
        if e <= shift || s >= e {
            continue;
        }
        let (s, e) = (s.max(shift) - shift, e - shift);
        let (s, e) = ((region.start + s).max(sa), (region.start + e).min(sb));
        // Un jeton hors des lignes peintes (avant ou après) : rien à faire.
        if s >= e {
            continue;
        }
        for v in paint[s - offset..e - offset].iter_mut() {
            if *v == 0 {
                *v = hl as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlighting_from_the_middle_does_not_panic() {
        let mut src = String::from("<!DOCTYPE html>\n<html><head><style>\n");
        for i in 0..80 {
            src += &format!("  .c{i} {{ color: red; margin: {i}px; }}\n");
        }
        src += "</style>\n<script>\n";
        for i in 0..80 {
            src += &format!("  function f{i}(a) {{ return a + {i}; }}\n");
        }
        src += "</script></head><body onclick=\"go(1)\" style=\"padding: 0\"></body></html>\n";
        let doc = crate::Document::new(&src, Language::Html);
        let n = doc.rope.len_lines();
        for a in 0..n {
            let _ = doc.highlight_lines(a..(a + 7).min(n));
        }
    }

    #[test]
    fn markup_is_recognised_conservatively() {
        for yes in ["'<div class=\"x\">'", "\"</div>\"", "'<!-- c -->'", "'<!DOCTYPE html>'", "\"  <br/>\"", "`<li>${x}</li>`", "'Bonjour <b>vous</b>'"] {
            assert_eq!(injected_language(Language::Php, yes, None), Some(Language::Html), "{yes}");
        }
        for no in ["'a < b'", "\"<=\"", "'<'", "'x > 3 && y < 2'", "\"Option<T>\"", "'<?php'", "'1 <2> 3'", "'Vec<String> attendu'"] {
            assert_eq!(injected_language(Language::Php, no, None), None, "{no}");
        }
        assert_eq!(injected_language(Language::Html, "\"<b>\"", None), None);
    }

    #[test]
    fn heredoc_labels() {
        assert_eq!(injected_language(Language::Php, "<<<HTML\n<p>a</p>\nHTML", None), Some(Language::Html));
        assert_eq!(injected_language(Language::Php, "<<<'XHTML'\nrien\nXHTML", None), Some(Language::Html));
        assert_eq!(injected_language(Language::Php, "<<<\"CSS\"\na{}\nCSS", None), Some(Language::Css));
        assert_eq!(injected_language(Language::Php, "<<<JS\nf()\nJS", None), Some(Language::JavaScript));
        assert_eq!(injected_language(Language::Php, "<<<JSON\n{}\nJSON", None), Some(Language::Json));
        assert_eq!(injected_language(Language::Php, "<<<XML\n<a/>\nXML", None), Some(Language::Xml));
        assert_eq!(injected_language(Language::Php, "<<<EOT\n<p>a</p>\nEOT", None), Some(Language::Html), "étiquette inconnue : le contenu décide");
        assert_eq!(injected_language(Language::Php, "<<<EOT\nBonjour\nEOT", None), None);
        assert_eq!(injected_language(Language::JavaScript, "`<p>`", Some("html")), Some(Language::Html));
        assert_eq!(injected_language(Language::JavaScript, "`a { color: red }`", Some("css")), Some(Language::Css));
    }

    #[test]
    fn masking_keeps_length() {
        let m = mask("<a href=\"{$u}\">$n</a>", &[9..13, 15..17], Language::Html, true);
        assert_eq!(m, b"<a href=\"xxxx\">xx</a>");
        assert_eq!(mask("<a b=\\\"c\\\">", &[], Language::Html, true), b"<a b= \"c \">");
    }
}
