//! Les pages modèles (gabarits) : du HTML, ou un autre texte, avec des marqueurs qu'un moteur
//! remplace à l'exécution (`{cle}`, `{bloc}…{/bloc}`, `{{ x }}`, `{% if %}…{% endif %}`).
//!
//! Deux usages :
//! - [`analyze`] neutralise les marqueurs pour qu'un validateur HTML lise la page sans s'y
//!   tromper : chaque marqueur devient un texte neutre de même nombre de caractères (lignes et
//!   colonnes inchangées), choisi selon l'endroit (une valeur, une place d'attribut, un texte) ;
//! - elle relève les fautes propres au gabarit : une fermeture sans ouverture (qui sortirait
//!   telle quelle dans la page), des blocs croisés, un bloc qui ferme une balise ouverte hors de
//!   lui ou en laisse une ouverte (selon les données, le bloc disparaît ou se répète, et la page
//!   sort cassée).

use std::collections::HashMap;
use std::ops::Range;

/// La syntaxe des marqueurs d'un moteur de gabarits.
#[derive(Clone, Debug)]
pub enum Syntax {
    /// `{cle}` et `{bloc}…{/bloc}` : un bloc est un `{nom}` suivi plus loin de `{/nom}` (appariés
    /// comme le fait un remplacement par `\{(nom)\}(.*?)\{/\1\}`, du premier au plus proche) ;
    /// `${x}` (JavaScript) n'en est pas un.
    Braces,
    /// Mustache, Handlebars : `{{x}}`, `{{{x}}}`, `{{#x}}…{{/x}}`, `{{^x}}…{{/x}}`, `{{! … }}`,
    /// `{{else}}`.
    Mustache,
    /// Jinja, Twig, Nunjucks, Liquid : `{{ … }}`, `{# … #}`, `{% if %}…{% else %}…{% endif %}`.
    Jinja,
    /// Une expression régulière : chaque correspondance est une valeur (pas de blocs).
    Custom(regex::Regex),
}

impl Syntax {
    /// `braces`, `mustache` (`handlebars`), `jinja` (`twig`, `nunjucks`, `liquid`), sinon une
    /// expression régulière ; None si elle est invalide.
    pub fn parse(name: &str) -> Option<Syntax> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "braces" | "accolades" | "" => Syntax::Braces,
            "mustache" | "handlebars" | "hbs" => Syntax::Mustache,
            "jinja" | "jinja2" | "twig" | "nunjucks" | "liquid" | "django" => Syntax::Jinja,
            _ => Syntax::Custom(regex::Regex::new(name).ok()?),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Une valeur insérée.
    Value,
    /// L'ouverture d'un bloc (son nom).
    Open(String),
    /// La fermeture d'un bloc.
    Close(String),
    /// Braces : un `{/nom}` que le moteur n'apparie à aucune ouverture (il sort tel quel).
    Stray(String),
    /// Une branche (`{% else %}`, `{{else}}`).
    Else,
    /// Un commentaire ou une instruction sans sortie.
    Silent,
}

#[derive(Clone, Debug)]
pub struct Marker {
    pub range: Range<usize>,
    pub kind: Kind,
}

/// Une faute du gabarit : `code` et ses arguments, comme les constats des inspections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub range: Range<usize>,
    pub code: &'static str,
    pub args: Vec<String>,
    /// Un autre endroit en cause (l'ouverture, le bloc qui contient).
    pub related: Option<Range<usize>>,
}

pub struct Analysis {
    /// Le texte, marqueurs neutralisés (même nombre de caractères, mêmes retours à la ligne).
    pub masked: String,
    pub markers: Vec<Marker>,
    pub problems: Vec<Problem>,
}

/// Les marqueurs de `text`, dans l'ordre.
pub fn markers(text: &str, syntax: &Syntax) -> Vec<Marker> {
    match syntax {
        Syntax::Braces => braces(text),
        Syntax::Mustache => mustache(text),
        Syntax::Jinja => jinja(text),
        Syntax::Custom(re) => re.find_iter(text).filter(|m| !m.is_empty()).map(|m| Marker { range: m.range(), kind: Kind::Value }).collect(),
    }
}

fn braces(text: &str) -> Vec<Marker> {
    let b = text.as_bytes();
    // Les jetons `{nom}` et `{/nom}`, puis l'appariement du moteur.
    let mut tokens: Vec<(Range<usize>, bool, &str)> = Vec::new();
    let mut i = 0;
    while let Some(off) = memchr::memchr(b'{', &b[i..]) {
        let s = i + off;
        i = s + 1;
        if s > 0 && b[s - 1] == b'$' {
            continue;
        }
        let close = b.get(s + 1) == Some(&b'/');
        let start = s + 1 + close as usize;
        let mut e = start;
        while e < b.len() && (b[e].is_ascii_alphanumeric() || matches!(b[e], b'_' | b'-' | b'+' | b'.')) {
            e += 1;
        }
        if e > start && b.get(e) == Some(&b'}') {
            tokens.push((s..e + 1, close, &text[start..e]));
            i = e + 1;
        }
    }
    let mut kinds: Vec<Kind> = tokens.iter().map(|t| if t.1 { Kind::Stray(t.2.to_string()) } else { Kind::Value }).collect();
    // Les fermetures de chaque nom, dans l'ordre : la plus proche après un `{nom}` s'y trouve
    // par dichotomie, au lieu de relire tous les jetons qui suivent pour chaque valeur (le
    // carré de leur nombre dans un gabarit fait de valeurs).
    let mut closes: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, t) in tokens.iter().enumerate().filter(|(_, t)| t.1) {
        closes.entry(t.2).or_default().push(j);
    }
    // Un `{nom}` ouvre un bloc s'il a un `{/nom}` plus loin dans la même portée : le plus proche.
    // Les fermetures qui restent sont laissées telles quelles par le moteur.
    fn pair(tokens: &[(Range<usize>, bool, &str)], closes: &HashMap<&str, Vec<usize>>, kinds: &mut [Kind], from: usize, to: usize) {
        let mut k = from;
        while k < to {
            let (_, close, name) = tokens[k];
            if !close
                && let Some(j) = closes.get(name).and_then(|c| c.get(c.partition_point(|&j| j <= k))).copied().filter(|&j| j < to)
            {
                kinds[k] = Kind::Open(name.to_string());
                kinds[j] = Kind::Close(name.to_string());
                pair(tokens, closes, kinds, k + 1, j);
                k = j + 1;
                continue;
            }
            k += 1;
        }
    }
    pair(&tokens, &closes, &mut kinds, 0, tokens.len());
    tokens.into_iter().zip(kinds).map(|(t, kind)| Marker { range: t.0, kind }).collect()
}

fn mustache(text: &str) -> Vec<Marker> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = text[i..].find("{{") {
        let s = i + off;
        let triple = text[s..].starts_with("{{{");
        let end_tok = if triple { "}}}" } else { "}}" };
        let body_from = s + if triple { 3 } else { 2 };
        let Some(e) = text[body_from..].find(end_tok).map(|e| body_from + e + end_tok.len()) else { break };
        let inner = text[body_from..e - end_tok.len()].trim().trim_start_matches('~').trim_end_matches('~').trim();
        let name = |s: &str| s.split_whitespace().next().unwrap_or("").to_string();
        let kind = if triple {
            Kind::Value
        } else if let Some(r) = inner.strip_prefix('#').or_else(|| inner.strip_prefix('^')) {
            Kind::Open(name(r))
        } else if let Some(r) = inner.strip_prefix('/') {
            Kind::Close(name(r))
        } else if inner.starts_with('!') {
            Kind::Silent
        } else if inner == "else" || inner.starts_with("else ") {
            Kind::Else
        } else {
            Kind::Value
        };
        out.push(Marker { range: s..e, kind });
        i = e;
    }
    out
}

/// Les instructions de Jinja et Twig qui ouvrent un bloc fermé par `end<nom>`.
const JINJA_BLOCKS: &[&str] = &["if", "for", "block", "macro", "filter", "with", "autoescape", "raw", "verbatim", "apply", "embed", "spaceless", "trans", "call", "unless", "case", "capture", "comment", "tablerow", "sandbox", "cache", "guard"];

fn jinja(text: &str) -> Vec<Marker> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = text[i..].find('{') {
        let s = i + off;
        let (end_tok, kind_of): (&str, u8) = match text.as_bytes().get(s + 1) {
            Some(b'{') => ("}}", 0),
            Some(b'%') => ("%}", 1),
            Some(b'#') => ("#}", 2),
            _ => {
                i = s + 1;
                continue;
            }
        };
        let Some(e) = text[s + 2..].find(end_tok).map(|e| s + 2 + e + 2) else { break };
        let kind = match kind_of {
            0 => Kind::Value,
            2 => Kind::Silent,
            _ => {
                let inner = text[s + 2..e - 2].trim_matches(|c: char| c == '-' || c == '~' || c == '+' || c.is_whitespace());
                let word = inner.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
                if let Some(n) = word.strip_prefix("end").filter(|n| JINJA_BLOCKS.contains(n)) {
                    Kind::Close(n.to_string())
                } else if JINJA_BLOCKS.contains(&word) || (word == "set" && !inner.contains('=')) {
                    Kind::Open(word.to_string())
                } else if matches!(word, "else" | "elif" | "elseif" | "elsif" | "empty" | "when") {
                    Kind::Else
                } else if word == "endset" {
                    Kind::Close("set".into())
                } else {
                    Kind::Silent
                }
            }
        };
        out.push(Marker { range: s..e, kind });
        i = e;
    }
    out
}

/// Où se trouve un marqueur dans le HTML : son remplissage en dépend.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    /// Texte, valeur d'attribut entre guillemets, ou après `=` : des lettres (un `<h1>`, un
    /// bouton ou un `id` gardent un contenu).
    Value,
    /// Toute la valeur d'un attribut (`rowspan="{n}"`, `id="{id}"`) : des chiffres, valides
    /// aussi là où un nombre est attendu.
    WholeValue,
    /// Dans une balise, à la place d'un attribut (`<input {checked}>`) : des espaces.
    Attribute,
}

/// Les places des marqueurs : un parcours du HTML qui saute les marqueurs eux-mêmes.
fn places(text: &str, markers: &[Marker]) -> Vec<Place> {
    #[derive(PartialEq)]
    enum St {
        Text,
        Tag,
        Quote(u8),
        Comment,
        Raw(&'static str),
    }
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(markers.len());
    let mut st = St::Text;
    let mut last = 0u8; // dernier octet significatif dans une balise
    let mut tag_name = String::new();
    let mut m = 0;
    let mut i = 0;
    while i < b.len() {
        if m < markers.len() && markers[m].range.start == i {
            let end = markers[m].range.end;
            out.push(match st {
                St::Tag if last != b'=' => Place::Attribute,
                St::Quote(q) if b[i - 1] == q && b.get(end) == Some(&q) => Place::WholeValue,
                _ => Place::Value,
            });
            i = markers[m].range.end;
            m += 1;
            if st == St::Tag {
                last = b'x';
            }
            continue;
        }
        let c = b[i];
        match st {
            St::Text => {
                if c == b'<' {
                    if b[i..].starts_with(b"<!--") {
                        st = St::Comment;
                        i += 4;
                        continue;
                    }
                    if b.get(i + 1).is_some_and(|n| n.is_ascii_alphabetic() || *n == b'/' || *n == b'!') {
                        st = St::Tag;
                        last = b'<';
                        let mut e = i + 1;
                        while e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'-') {
                            e += 1;
                        }
                        tag_name = text[i + 1..e].to_ascii_lowercase();
                    }
                }
            }
            St::Tag => match c {
                b'"' | b'\'' => st = St::Quote(c),
                b'>' => {
                    st = match tag_name.as_str() {
                        "script" => St::Raw("</script"),
                        "style" => St::Raw("</style"),
                        _ => St::Text,
                    };
                }
                c if c.is_ascii_whitespace() => {}
                c => last = c,
            },
            St::Quote(q) => {
                if c == q {
                    st = St::Tag;
                    last = q;
                }
            }
            St::Comment => {
                if b[i..].starts_with(b"-->") {
                    st = St::Text;
                    i += 3;
                    continue;
                }
            }
            St::Raw(end) => {
                if b[i..].len() >= end.len() && b[i..i + end.len()].eq_ignore_ascii_case(end.as_bytes()) {
                    st = St::Tag;
                    tag_name.clear();
                    last = b'<';
                    i += end.len();
                    continue;
                }
            }
        }
        i += 1;
    }
    while out.len() < markers.len() {
        out.push(Place::Value);
    }
    out
}

/// Des lettres propres à la n-ième valeur (deux `id="x_{id}"` ne se ressemblent pas : un
/// validateur n'y voit pas de doublon), complétées de `x`.
fn letters(n: usize, len: usize) -> Vec<u8> {
    let mut code = Vec::new();
    let mut k = n;
    loop {
        code.push(b'a' + (k % 26) as u8);
        k /= 26;
        if k == 0 {
            break;
        }
    }
    let mut out = vec![b'x'; len.saturating_sub(code.len())];
    out.extend(code.into_iter().rev());
    out.truncate(len);
    out
}

/// Des chiffres propres à la n-ième valeur, sans zéro en tête.
fn digits(n: usize, len: usize) -> Vec<u8> {
    let code = (n + 1).to_string().into_bytes();
    let mut out = vec![b'1'; len.saturating_sub(code.len())];
    out.extend(code);
    out.truncate(len);
    out
}

/// Les blocs qui contiennent `at`, du plus extérieur au plus intérieur : leurs marques
/// d'ouverture (indices dans `markers`).
pub fn enclosing(markers: &[Marker], at: usize) -> Vec<usize> {
    let mut stack = Vec::new();
    for (k, m) in markers.iter().enumerate() {
        if m.range.start >= at {
            break;
        }
        match m.kind {
            Kind::Open(_) => stack.push(k),
            Kind::Close(_) => {
                stack.pop();
            }
            _ => {}
        }
    }
    stack
}

/// Les marqueurs neutralisés et les fautes du gabarit.
pub fn analyze(text: &str, syntax: &Syntax) -> Analysis {
    let markers = markers(text, syntax);
    let places = places(text, &markers);
    let mut masked = String::with_capacity(text.len());
    let mut at = 0;
    for (k, (mk, place)) in markers.iter().zip(&places).enumerate() {
        masked.push_str(&text[at..mk.range.start]);
        let body = &text[mk.range.clone()];
        let n = body.chars().filter(|c| *c != '\n').count();
        let fill = match (&mk.kind, place) {
            (Kind::Value, Place::Value) => letters(k, n),
            (Kind::Value, Place::WholeValue) => digits(k, n),
            _ => vec![b' '; n],
        };
        let mut f = fill.into_iter();
        for c in body.chars() {
            masked.push(if c == '\n' { '\n' } else { f.next().unwrap_or(b' ') as char });
        }
        at = mk.range.end;
    }
    masked.push_str(&text[at..]);
    let mut problems = blocks(text, &markers);
    problems.extend(block_html(&masked, &markers, &problems));
    problems.sort_by_key(|p| p.range.start);
    Analysis { masked, markers, problems }
}

/// Fermetures sans ouverture, blocs croisés ou jamais fermés.
fn blocks(text: &str, markers: &[Marker]) -> Vec<Problem> {
    let mut out = Vec::new();
    let mut stack: Vec<(String, Range<usize>)> = Vec::new();
    for m in markers {
        match &m.kind {
            Kind::Open(n) => stack.push((n.clone(), m.range.clone())),
            Kind::Stray(n) => {
                // Un `{nom}` plus tôt, devenu une valeur parce qu'un autre bloc s'est fermé
                // entre les deux : des blocs croisés.
                let open = format!("{{{n}}}");
                let earlier = markers.iter().rev().find(|x| x.range.end <= m.range.start && x.kind == Kind::Value && text[x.range.clone()] == open).map(|x| x.range.clone());
                out.push(Problem { range: m.range.clone(), code: if earlier.is_some() { "template-crossed-close" } else { "template-stray-close" }, args: vec![text[m.range.clone()].to_string(), n.clone()], related: earlier });
            }
            Kind::Close(n) => {
                if let Some(pos) = stack.iter().rposition(|(o, _)| o == n) {
                    // Des blocs ouverts après celui-ci restent ouverts : croisés.
                    for (inner, r) in stack.drain(pos + 1..).rev() {
                        out.push(Problem { range: r, code: "template-crossed", args: vec![inner, n.clone()], related: Some(m.range.clone()) });
                    }
                    stack.pop();
                } else {
                    out.push(Problem { range: m.range.clone(), code: "template-stray-close", args: vec![text[m.range.clone()].to_string(), n.clone()], related: None });
                }
            }
            _ => {}
        }
    }
    for (n, r) in stack {
        out.push(Problem { range: r, code: "template-unclosed", args: vec![n], related: None });
    }
    out
}

/// Les éléments dont la balise de fin peut être omise (fermés par le suivant ou le parent).
const OPTIONAL_END: &[&str] = &["li", "p", "td", "th", "tr", "option", "optgroup", "dt", "dd", "thead", "tbody", "tfoot", "colgroup", "rp", "rt", "caption", "html", "head", "body"];
const VOID: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr", "param", "keygen", "command"];

/// Les balises de chaque bloc (et de chaque branche) : un bloc doit fermer ce qu'il ouvre.
fn block_html(masked: &str, markers: &[Marker], known: &[Problem]) -> Vec<Problem> {
    // Les plages des branches : d'une ouverture (ou d'un `else`) à la marque suivante qui la
    // termine, au même niveau.
    let mut out = Vec::new();
    if !known.is_empty() {
        // Des blocs mal appariés : leurs contenus ne veulent rien dire.
        return out;
    }
    let mut stack: Vec<(String, usize, Range<usize>)> = Vec::new();
    let mut branches: Vec<(String, Range<usize>, Range<usize>)> = Vec::new();
    for m in markers {
        match &m.kind {
            Kind::Open(n) => stack.push((n.clone(), m.range.end, m.range.clone())),
            Kind::Else => {
                if let Some(top) = stack.last_mut() {
                    branches.push((top.0.clone(), top.1..m.range.start, top.2.clone()));
                    top.1 = m.range.end;
                }
            }
            Kind::Close(_) => {
                if let Some((n, from, open)) = stack.pop() {
                    branches.push((n, from..m.range.start, open));
                }
            }
            _ => {}
        }
    }
    for (name, range, open) in branches {
        // Les marqueurs des blocs intérieurs sont des espaces dans `masked` : leurs balises
        // comptent dans celles de la branche, ce qui est juste (un bloc intérieur équilibré ne
        // change rien, un déséquilibré est signalé pour lui-même et pour celui-ci).
        if let Some((tag, at, opened)) = unbalanced(&masked[range.clone()]) {
            let at = range.start + at;
            out.push(Problem { range: at..at + tag.len() + 1 + (!opened) as usize, code: "template-block-html", args: vec![name, tag, if opened { "open".into() } else { "close".into() }], related: Some(open) });
        }
    }
    out
}

/// La première balise d'un morceau de HTML qui n'y est pas fermée (true) ou qui ferme un
/// élément ouvert avant lui (false), et sa position.
fn unbalanced(html: &str) -> Option<(String, usize, bool)> {
    let b = html.as_bytes();
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut i = 0;
    while let Some(off) = memchr::memchr(b'<', &b[i..]) {
        let s = i + off;
        i = s + 1;
        if b[s..].starts_with(b"<!--") {
            match html[s..].find("-->") {
                Some(e) => {
                    i = s + e + 3;
                    continue;
                }
                None => break,
            }
        }
        let close = b.get(s + 1) == Some(&b'/');
        let ns = s + 1 + close as usize;
        let mut e = ns;
        while e < b.len() && (b[e].is_ascii_alphanumeric() || b[e] == b'-') {
            e += 1;
        }
        if e == ns || !b[ns].is_ascii_alphabetic() {
            continue;
        }
        let name = html[ns..e].to_ascii_lowercase();
        // La fin de la balise (hors guillemets).
        let mut q: Option<u8> = None;
        let mut j = e;
        while j < b.len() {
            match (q, b[j]) {
                (None, b'"' | b'\'') => q = Some(b[j]),
                (Some(c), x) if x == c => q = None,
                (None, b'>') => break,
                _ => {}
            }
            j += 1;
        }
        if j >= b.len() {
            break;
        }
        let self_closing = b[j - 1] == b'/';
        i = j + 1;
        if close {
            loop {
                match stack.last() {
                    Some((top, _)) if *top == name => {
                        stack.pop();
                        break;
                    }
                    Some((top, _)) if OPTIONAL_END.contains(&top.as_str()) => {
                        stack.pop();
                    }
                    _ => {
                        if VOID.contains(&name.as_str()) || OPTIONAL_END.contains(&name.as_str()) && stack.is_empty() {
                            break;
                        }
                        return Some((name, s, false));
                    }
                }
            }
        } else if !self_closing && !VOID.contains(&name.as_str()) {
            if name == "script" || name == "style" {
                let end = format!("</{name}");
                match html[i..].to_ascii_lowercase().find(&end) {
                    Some(k) => match memchr::memchr(b'>', &b[i + k..]) {
                        Some(g) => i += k + g + 1,
                        None => break,
                    },
                    None => return Some((name, s, true)),
                }
                continue;
            }
            stack.push((name, s));
        }
    }
    stack.into_iter().find(|(n, _)| !OPTIONAL_END.contains(&n.as_str())).map(|(n, at)| (n, at, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(text: &str, s: &Syntax) -> Vec<(&'static str, Vec<String>)> {
        analyze(text, s).problems.into_iter().map(|p| (p.code, p.args)).collect()
    }

    #[test]
    fn masking_keeps_lines_columns_and_places() {
        let text = "<html lang=\"fr\"{attr}>\n<h1>{title}</h1>\n<div id=\"row_{id}\">{rows}<b>x</b>{/rows}</div><div id=\"row_{id}\"></div>\n<script>let a = `${x}`;</script>";
        let a = analyze(text, &Syntax::Braces);
        assert_eq!(a.masked.chars().count(), text.chars().count());
        assert_eq!(a.masked.lines().count(), text.lines().count());
        // Une place d'attribut : des espaces ; un titre et un id : des lettres, différentes.
        assert!(a.masked.starts_with("<html lang=\"fr\"      >"), "{}", a.masked);
        assert!(a.masked.contains("<h1>xxxxxab</h1>") || a.masked.contains("<h1>xxxxxxb</h1>"), "{}", a.masked);
        let ids: Vec<&str> = a.masked.match_indices("id=\"row_").map(|(i, _)| &a.masked[i + 8..i + 12]).collect();
        let whole = analyze("<td rowspan=\"{n}\" id=\"{id}\">", &Syntax::Braces).masked;
        assert!(whole.starts_with("<td rowspan=\"111\" id=\"1112\""), "{whole}");
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        assert!(ids.iter().all(|s| s.chars().all(|c| c.is_ascii_lowercase())));
        // Les marques de bloc : des espaces ; `${x}` (JavaScript) n'est pas touché.
        assert!(a.masked.contains("      <b>x</b>       </div>"), "{}", a.masked);
        assert!(a.masked.contains("`${x}`"));
        assert!(a.problems.is_empty(), "{:?}", a.problems);
    }

    #[test]
    fn braces_pairing_follows_the_engine() {
        // Un `{/x}` sans ouverture sort tel quel.
        assert_eq!(codes("<p>{a}</p>{/b}", &Syntax::Braces), vec![("template-stray-close", vec!["{/b}".into(), "b".into()])]);
        // Croisés : `{b}` devient une valeur dans le bloc `a`, `{/b}` sort tel quel.
        assert_eq!(codes("{a}<i>{b}</i>{/a}{/b}", &Syntax::Braces), vec![("template-crossed-close", vec!["{/b}".into(), "b".into()])]);
        // Imbriqués et répétés : rien.
        assert!(codes("{a}{b}x{/b}{b}y{/b}{/a}{a}z{/a}", &Syntax::Braces).is_empty());
    }

    #[test]
    fn a_block_closes_what_it_opens() {
        assert_eq!(codes("<div>{rows}<div class=\"r\">{x}{/rows}</div></div>", &Syntax::Braces), vec![("template-block-html", vec!["rows".into(), "div".into(), "open".into()])]);
        assert_eq!(codes("<div>{rows}</div><div>{/rows}</div>", &Syntax::Braces), vec![("template-block-html", vec!["rows".into(), "div".into(), "close".into()])]);
        // Fins omises permises, éléments vides, commentaires, scripts : rien.
        assert!(codes("<ul>{rows}<li>{x}{/rows}</ul><table>{r}<tr><td>a<td>b{/r}</table>{c}<br><img src=\"{s}\"><!-- <div> --><script>if (a<b) x='</div>'</script>{/c}", &Syntax::Braces).is_empty());
    }

    #[test]
    fn mustache_and_jinja_blocks() {
        assert!(codes("{{#items}}<li>{{name}}</li>{{/items}}{{! note }}{{{raw}}}", &Syntax::Mustache).is_empty());
        assert_eq!(codes("{{#a}}<b>{{/a}}</b>", &Syntax::Mustache), vec![("template-block-html", vec!["a".into(), "b".into(), "open".into()])]);
        assert_eq!(codes("{{#a}}{{#b}}{{/a}}{{/b}}", &Syntax::Mustache).into_iter().map(|c| c.0).collect::<Vec<_>>(), vec!["template-crossed", "template-stray-close"]);
        assert!(codes("{% if x %}<p>a</p>{% elif y %}<p>b</p>{% else %}c{% endif %}{# c #}{{ v|e }}", &Syntax::Jinja).is_empty());
        assert_eq!(codes("{% for x in y %}<div>{% endfor %}", &Syntax::Jinja), vec![("template-block-html", vec!["for".into(), "div".into(), "open".into()])]);
        assert_eq!(codes("{% if x %}a", &Syntax::Jinja), vec![("template-unclosed", vec!["if".into()])]);
        // Chaque branche se ferme seule : `<div>` ouvert dans le `if` et fermé dans le `else`.
        assert_eq!(codes("{% if x %}<div>{% else %}</div>{% endif %}", &Syntax::Jinja).len(), 2);
    }

    #[test]
    fn custom_and_parse() {
        let s = Syntax::parse("\\[\\[\\w+\\]\\]").unwrap();
        let a = analyze("<p>[[name]]</p>", &s);
        assert_eq!(a.masked, "<p>xxxxxxxa</p>");
        assert!(matches!(Syntax::parse("twig"), Some(Syntax::Jinja)));
        assert!(Syntax::parse("(").is_none());
    }
}
