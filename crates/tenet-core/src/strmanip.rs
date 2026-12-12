//! Manipulation de texte, à la manière de l'extension « String Manipulation » d'IntelliJ :
//! styles de nommage (camelCase, snake_case…), casse, échappements et encodages, empreintes,
//! opérations sur les lignes (tri, doublons, alignement…) et sur les nombres.

use std::collections::HashSet;

/// Ce que transforme une opération.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Chaque sélection (ou le mot du curseur).
    Word,
    /// Chaque sélection (ou la ligne du curseur, sans son retrait).
    Text,
    /// Les lignes des sélections (ou tout le fichier).
    Lines,
    /// Les nombres sous les curseurs.
    Numbers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    ToggleStyle,
    Camel,
    Pascal,
    Snake,
    ScreamingSnake,
    Kebab,
    Dot,
    Words,
    Capitalized,
    Sentence,
    Upper,
    Lower,
    SwapCase,
    Reverse,
    StripDiacritics,
    Trim,
    RemoveSpaces,
    CollapseSpaces,
    EscapeJs,
    UnescapeJs,
    EscapeJson,
    UnescapeJson,
    EscapeHtml,
    UnescapeHtml,
    EscapeSql,
    UnescapeSql,
    EscapeRegex,
    UrlEncode,
    UrlDecode,
    Base64Encode,
    Base64Decode,
    Md5,
    Sha1,
    Sha256,
    SortAsc,
    SortDesc,
    SortCaseInsensitive,
    SortNatural,
    SortLength,
    ReverseLines,
    ShuffleLines,
    Dedupe,
    RemoveEmptyLines,
    TrimLines,
    AlignColumns,
    NumberLines,
    SortTokens,
    Increment,
    Decrement,
    Sequence,
}

/// (opération, libellé français — clé de traduction, mots-clés de recherche).
pub const OPS: &[(Op, &str, &str)] = &[
    (Op::ToggleStyle, "Changer de style (camel → snake → SCREAMING → kebab → Pascal)", "toggle switch case style"),
    (Op::Camel, "En camelCase", "camel case"),
    (Op::Pascal, "En PascalCase", "pascal upper camel case"),
    (Op::Snake, "En snake_case", "snake underscore case"),
    (Op::ScreamingSnake, "En SCREAMING_SNAKE_CASE", "screaming constant upper snake"),
    (Op::Kebab, "En kebab-case", "kebab hyphen dash case"),
    (Op::Dot, "En dot.case", "dot case"),
    (Op::Words, "En mots séparés", "words space lower"),
    (Op::Capitalized, "En Mots Capitalisés", "capitalize title case words"),
    (Op::Sentence, "En phrase (majuscule initiale)", "sentence case first letter"),
    (Op::Upper, "En MAJUSCULES", "upper case"),
    (Op::Lower, "En minuscules", "lower case"),
    (Op::SwapCase, "Inverser la casse", "swap invert case"),
    (Op::Reverse, "Inverser les lettres", "reverse letters"),
    (Op::StripDiacritics, "Retirer les accents", "accents diacritics normalize ascii"),
    (Op::Trim, "Supprimer les espaces aux extrémités", "trim"),
    (Op::RemoveSpaces, "Supprimer tous les espaces", "remove whitespace spaces"),
    (Op::CollapseSpaces, "Réduire les espaces multiples", "collapse whitespace"),
    (Op::EscapeJs, "Échapper (chaîne JS / PHP / Java)", "escape java javascript php string"),
    (Op::UnescapeJs, "Déséchapper (chaîne JS / PHP / Java)", "unescape java javascript php string"),
    (Op::EscapeJson, "Échapper (JSON)", "escape json"),
    (Op::UnescapeJson, "Déséchapper (JSON)", "unescape json"),
    (Op::EscapeHtml, "Échapper (HTML / XML)", "escape html xml entities"),
    (Op::UnescapeHtml, "Déséchapper (HTML / XML)", "unescape html xml entities"),
    (Op::EscapeSql, "Échapper (SQL)", "escape sql quote"),
    (Op::UnescapeSql, "Déséchapper (SQL)", "unescape sql quote"),
    (Op::EscapeRegex, "Échapper (expression régulière)", "escape regex regexp"),
    (Op::UrlEncode, "Encoder pour une URL", "url encode percent"),
    (Op::UrlDecode, "Décoder une URL", "url decode percent"),
    (Op::Base64Encode, "Encoder en Base64", "base64 encode"),
    (Op::Base64Decode, "Décoder du Base64", "base64 decode"),
    (Op::Md5, "Empreinte MD5", "hash md5"),
    (Op::Sha1, "Empreinte SHA-1", "hash sha1"),
    (Op::Sha256, "Empreinte SHA-256", "hash sha256"),
    (Op::SortAsc, "Trier les lignes (A → Z)", "sort lines ascending"),
    (Op::SortDesc, "Trier les lignes (Z → A)", "sort lines descending reverse"),
    (Op::SortCaseInsensitive, "Trier les lignes sans tenir compte de la casse", "sort lines case insensitive"),
    (Op::SortNatural, "Trier les lignes (ordre naturel : 2 avant 10)", "sort lines natural numbers"),
    (Op::SortLength, "Trier les lignes par longueur", "sort lines length"),
    (Op::ReverseLines, "Inverser l'ordre des lignes", "reverse lines order"),
    (Op::ShuffleLines, "Mélanger les lignes", "shuffle random lines"),
    (Op::Dedupe, "Supprimer les lignes en double", "remove duplicate lines unique"),
    (Op::RemoveEmptyLines, "Supprimer les lignes vides", "remove empty blank lines"),
    (Op::TrimLines, "Supprimer les espaces en fin de ligne", "trim trailing whitespace lines"),
    (Op::AlignColumns, "Aligner en colonnes (sur =, =>, :, |, ,)", "align columns equals separator"),
    (Op::NumberLines, "Numéroter les lignes", "number lines"),
    (Op::SortTokens, "Trier les éléments séparés par des virgules", "sort tokens comma"),
    (Op::Increment, "Incrémenter les nombres", "increment number plus"),
    (Op::Decrement, "Décrémenter les nombres", "decrement number minus"),
    (Op::Sequence, "Créer une suite (un nombre par curseur)", "sequence increment multiple cursors"),
];

impl Op {
    pub fn scope(self) -> Scope {
        use Op::*;
        match self {
            ToggleStyle | Camel | Pascal | Snake | ScreamingSnake | Kebab | Dot | Words | Capitalized | Upper | Lower | SwapCase => Scope::Word,
            SortAsc | SortDesc | SortCaseInsensitive | SortNatural | SortLength | ReverseLines | ShuffleLines | Dedupe | RemoveEmptyLines | TrimLines | AlignColumns | NumberLines => Scope::Lines,
            Increment | Decrement | Sequence => Scope::Numbers,
            _ => Scope::Text,
        }
    }
}

// ------------------------------------------------------------------ styles de nommage

/// Découpe un identifiant (ou un texte) en mots : majuscules internes, `_`, `-`, `.`,
/// espaces ; « HTTPServer » donne « HTTP », « Server ».
pub fn words(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut cur = String::new();
    for i in 0..chars.len() {
        let c = chars[i];
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if !cur.is_empty() {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            let boundary = (c.is_uppercase() && prev.is_lowercase()) || (c.is_uppercase() && prev.is_uppercase() && next.is_some_and(|n| n.is_lowercase()));
            if boundary {
                out.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn cap(w: &str) -> String {
    let mut c = w.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c.flat_map(char::to_lowercase)).collect(),
        None => String::new(),
    }
}

/// Le préfixe et le suffixe non alphanumériques (« $ », « _ » de tête) restent en place.
fn keep_edges(s: &str, f: impl Fn(&str) -> String) -> String {
    let start = s.find(|c: char| c.is_alphanumeric()).unwrap_or(s.len());
    let end = s.rfind(|c: char| c.is_alphanumeric()).map_or(start, |i| i + s[i..].chars().next().map_or(1, char::len_utf8));
    if start >= end {
        return s.to_string();
    }
    format!("{}{}{}", &s[..start], f(&s[start..end]), &s[end..])
}

fn style(s: &str, op: Op) -> String {
    keep_edges(s, |core| {
        let w = words(core);
        let lower: Vec<String> = w.iter().map(|x| x.to_lowercase()).collect();
        match op {
            Op::Camel => lower.iter().enumerate().map(|(i, x)| if i == 0 { x.clone() } else { cap(x) }).collect(),
            Op::Pascal => lower.iter().map(|x| cap(x)).collect(),
            Op::Snake => lower.join("_"),
            Op::ScreamingSnake => lower.join("_").to_uppercase(),
            Op::Kebab => lower.join("-"),
            Op::Dot => lower.join("."),
            Op::Words => lower.join(" "),
            Op::Capitalized => lower.iter().map(|x| cap(x)).collect::<Vec<_>>().join(" "),
            _ => core.to_string(),
        }
    })
}

/// Le style actuel d'un identifiant, pour passer au suivant.
fn next_style(s: &str) -> Op {
    let core: String = s.chars().filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ')).collect();
    let has_lower = core.chars().any(char::is_lowercase);
    let has_upper = core.chars().any(char::is_uppercase);
    if core.contains('_') {
        if has_lower { Op::ScreamingSnake } else { Op::Kebab }
    } else if core.contains('-') {
        Op::Pascal
    } else if core.contains('.') || core.contains(' ') || (core.chars().next().is_some_and(char::is_uppercase) && has_lower) {
        Op::Camel
    } else if has_upper && has_lower {
        Op::Snake
    } else {
        // un seul mot : minuscules → SCREAMING, MAJUSCULES → minuscules
        if has_upper { Op::Lower } else { Op::Upper }
    }
}

// ------------------------------------------------------------------ échappements

fn escape_js(s: &str, json: bool) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\'' if !json => o.push_str("\\'"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

fn unescape_js(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('n') => o.push('\n'),
            Some('r') => o.push('\r'),
            Some('t') => o.push('\t'),
            Some('0') => o.push('\0'),
            Some('b') => o.push('\u{8}'),
            Some('f') => o.push('\u{c}'),
            Some('u') => {
                let hex: String = (0..4).filter_map(|_| it.next_if(|c| c.is_ascii_hexdigit())).collect();
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(ch) => o.push(ch),
                    None => o.push_str(&format!("\\u{hex}")),
                }
            }
            Some(x) => o.push(x),
            None => o.push('\\'),
        }
    }
    o
}

fn escape_html(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

fn unescape_html(s: &str) -> String {
    const NAMED: &[(&str, char)] = &[
        ("amp", '&'), ("lt", '<'), ("gt", '>'), ("quot", '"'), ("apos", '\''), ("nbsp", '\u{a0}'), ("ndash", '–'), ("mdash", '—'), ("hellip", '…'),
        ("laquo", '«'), ("raquo", '»'), ("euro", '€'), ("copy", '©'), ("reg", '®'), ("eacute", 'é'), ("egrave", 'è'), ("ecirc", 'ê'), ("agrave", 'à'),
        ("acirc", 'â'), ("ccedil", 'ç'), ("ocirc", 'ô'), ("ucirc", 'û'), ("ugrave", 'ù'), ("icirc", 'î'), ("iuml", 'ï'), ("euml", 'ë'), ("ntilde", 'ñ'),
    ];
    let mut o = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        o.push_str(&rest[..i]);
        rest = &rest[i..];
        // En octets : la 12e peut tomber au milieu d'un caractère.
        let Some(end) = rest.as_bytes()[..rest.len().min(12)].iter().position(|&b| b == b';') else {
            o.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let ch = if let Some(n) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
            u32::from_str_radix(n, 16).ok().and_then(char::from_u32)
        } else if let Some(n) = name.strip_prefix('#') {
            n.parse().ok().and_then(char::from_u32)
        } else {
            NAMED.iter().find(|(k, _)| *k == name).map(|(_, c)| *c)
        };
        match ch {
            Some(c) => {
                o.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                o.push('&');
                rest = &rest[1..];
            }
        }
    }
    o.push_str(rest);
    o
}

fn url_encode(s: &str) -> String {
    let mut o = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(s: &str) -> String {
    let b = s.as_bytes();
    let mut o = String::with_capacity(b.len().div_ceil(3) * 4);
    for chunk in b.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= chunk.len() {
                o.push(B64[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                o.push('=');
            }
        }
    }
    o
}

fn base64_decode(s: &str) -> Option<String> {
    let mut buf = 0u32;
    let mut bits = 0;
    let mut out = Vec::new();
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32;
        buf = buf << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits & 0xff) as u8);
        }
    }
    String::from_utf8(out).ok()
}

fn strip_diacritics(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let r: &str = match c {
                'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => "a",
                'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => "A",
                'ç' => "c",
                'Ç' => "C",
                'è' | 'é' | 'ê' | 'ë' => "e",
                'È' | 'É' | 'Ê' | 'Ë' => "E",
                'ì' | 'í' | 'î' | 'ï' => "i",
                'Ì' | 'Í' | 'Î' | 'Ï' => "I",
                'ñ' => "n",
                'Ñ' => "N",
                'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => "o",
                'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => "O",
                'ù' | 'ú' | 'û' | 'ü' => "u",
                'Ù' | 'Ú' | 'Û' | 'Ü' => "U",
                'ý' | 'ÿ' => "y",
                'Ý' | 'Ÿ' => "Y",
                'œ' => "oe",
                'Œ' => "OE",
                'æ' => "ae",
                'Æ' => "AE",
                'ß' => "ss",
                _ => "",
            };
            if r.is_empty() { vec![c] } else { r.chars().collect() }
        })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Transforme un morceau de texte (portée Word ou Text). None : rien à faire (décodage
/// impossible…).
pub fn transform(op: Op, s: &str) -> Option<String> {
    use Op::*;
    Some(match op {
        ToggleStyle => {
            let next = next_style(s);
            match next {
                Upper => s.to_uppercase(),
                Lower => s.to_lowercase(),
                o => style(s, o),
            }
        }
        Camel | Pascal | Snake | ScreamingSnake | Kebab | Dot | Words | Capitalized => style(s, op),
        Sentence => {
            let l = s.to_lowercase();
            keep_edges(&l, cap)
        }
        Upper => s.to_uppercase(),
        Lower => s.to_lowercase(),
        SwapCase => s.chars().flat_map(|c| if c.is_uppercase() { c.to_lowercase().collect::<Vec<_>>() } else { c.to_uppercase().collect() }).collect(),
        Reverse => s.chars().rev().collect(),
        StripDiacritics => strip_diacritics(s),
        Trim => s.trim().to_string(),
        RemoveSpaces => s.chars().filter(|c| !c.is_whitespace()).collect(),
        CollapseSpaces => s.split_whitespace().collect::<Vec<_>>().join(" "),
        EscapeJs => escape_js(s, false),
        UnescapeJs | UnescapeJson => unescape_js(s),
        EscapeJson => escape_js(s, true),
        EscapeHtml => escape_html(s),
        UnescapeHtml => unescape_html(s),
        EscapeSql => s.replace('\'', "''"),
        UnescapeSql => s.replace("''", "'"),
        EscapeRegex => {
            let mut o = String::new();
            for c in s.chars() {
                if "\\.+*?()|[]{}^$#&-~/".contains(c) {
                    o.push('\\');
                }
                o.push(c);
            }
            o
        }
        UrlEncode => url_encode(s),
        UrlDecode => url_decode(s),
        Base64Encode => base64_encode(s),
        Base64Decode => base64_decode(s.trim())?,
        Md5 => {
            use md5::Digest;
            hex(&md5::Md5::digest(s.as_bytes()))
        }
        Sha1 => {
            use sha1::Digest;
            hex(&sha1::Sha1::digest(s.as_bytes()))
        }
        Sha256 => {
            use sha2::Digest;
            hex(&sha2::Sha256::digest(s.as_bytes()))
        }
        SortTokens => {
            let trailing = s.trim_end().ends_with(',');
            let mut toks: Vec<&str> = s.split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
            toks.sort_by_key(|t| t.to_lowercase());
            let mut o = toks.join(", ");
            if trailing {
                o.push(',');
            }
            o
        }
        _ => return None,
    })
}

// ------------------------------------------------------------------ lignes

/// Compare en ordre naturel : les nombres par valeur (« ligne 2 » avant « ligne 10 »).
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let n1: String = std::iter::from_fn(|| x.next_if(char::is_ascii_digit)).collect();
                let n2: String = std::iter::from_fn(|| y.next_if(char::is_ascii_digit)).collect();
                let (t1, t2) = (n1.trim_start_matches('0'), n2.trim_start_matches('0'));
                let o = t1.len().cmp(&t2.len()).then_with(|| t1.cmp(t2));
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// Aligne les lignes sur le premier séparateur qu'elles ont toutes en commun.
fn align(lines: &[String]) -> Vec<String> {
    let seps = ["=>", "+=", "-=", ".=", "??=", "=", ":", "|", ","];
    let content: Vec<&String> = lines.iter().filter(|l| !l.trim().is_empty()).collect();
    let Some(sep) = seps.iter().find(|s| content.iter().all(|l| find_sep(l, s).is_some())) else { return lines.to_vec() };
    // Colonne (en caractères) du séparateur une fois les espaces avant lui réduits.
    let parts: Vec<Option<(String, String)>> = lines
        .iter()
        .map(|l| {
            let i = find_sep(l, sep)?;
            Some((l[..i].trim_end().to_string(), l[i..].to_string()))
        })
        .collect();
    let width = parts.iter().flatten().map(|(a, _)| a.chars().count()).max().unwrap_or(0);
    let pad_after = *sep != "," && *sep != ":";
    lines
        .iter()
        .zip(parts)
        .map(|(l, p)| match p {
            Some((a, b)) => {
                let fill = width - a.chars().count();
                let rest = b[sep.len()..].trim_start();
                if pad_after { format!("{a}{} {sep} {rest}", " ".repeat(fill)) } else { format!("{a}{sep}{} {rest}", " ".repeat(fill)) }
            }
            None => l.clone(),
        })
        .collect()
}

/// Premier séparateur hors chaînes ; « = » ne compte pas dans « == », « => », « <= »…
fn find_sep(l: &str, sep: &str) -> Option<usize> {
    let b = l.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match quote {
            Some(q) => {
                if c == b'\\' {
                    i += 1;
                } else if c == q {
                    quote = None;
                }
            }
            None if c == b'\'' || c == b'"' => quote = Some(c),
            // En octets : `i` peut tomber au milieu d'un caractère (é, emoji…).
            None if b[i..].starts_with(sep.as_bytes()) => {
                let before = if i > 0 { b[i - 1] } else { b' ' };
                let after = b.get(i + sep.len()).copied().unwrap_or(b' ');
                let ok = sep != "=" || (!b"=!<>+-*/.?%&|^:".contains(&before) && !b"=>".contains(&after));
                if ok && i > 0 {
                    return Some(i);
                }
            }
            None => {}
        }
        i += 1;
    }
    None
}

/// Transforme un bloc de lignes (portée Lines).
pub fn transform_lines(op: Op, lines: Vec<String>, seed: u64) -> Vec<String> {
    use Op::*;
    let mut v = lines;
    match op {
        SortAsc => v.sort(),
        SortDesc => {
            v.sort();
            v.reverse();
        }
        SortCaseInsensitive => v.sort_by_key(|l| l.to_lowercase()),
        SortNatural => v.sort_by(|a, b| natural_cmp(a.trim(), b.trim())),
        SortLength => v.sort_by_key(|l| l.chars().count()),
        ReverseLines => v.reverse(),
        ShuffleLines => {
            // Mélange de Fisher-Yates, graine fournie (pas de dépendance au hasard).
            let mut s = seed | 1;
            for i in (1..v.len()).rev() {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                v.swap(i, (s % (i as u64 + 1)) as usize);
            }
        }
        Dedupe => {
            let mut seen = HashSet::new();
            v.retain(|l| seen.insert(l.clone()));
        }
        RemoveEmptyLines => v.retain(|l| !l.trim().is_empty()),
        TrimLines => v = v.into_iter().map(|l| l.trim_end().to_string()).collect(),
        AlignColumns => v = align(&v),
        NumberLines => {
            let w = v.len().to_string().len();
            v = v.into_iter().enumerate().map(|(i, l)| format!("{:>w$}. {l}", i + 1)).collect();
        }
        _ => {}
    }
    v
}

/// Ajoute `delta` au nombre écrit `s` (entier, décimal, hexadécimal), en gardant sa forme
/// (zéros de tête, nombre de décimales).
pub fn add_to_number(s: &str, delta: i64) -> Option<String> {
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        // Arithmétique vérifiée : 0x7fffffffffffffff + 1, 19 décimales… débordaient (panique en
        // débogage, nombre faux en release) ; le nombre reste alors tel quel.
        let v = i64::from_str_radix(h, 16).ok()?.checked_add(delta)?;
        let upper = h.chars().any(|c| c.is_ascii_uppercase());
        let out = format!("{:0w$x}", v.max(0), w = h.len());
        return Some(format!("{}{}", &s[..2], if upper { out.to_uppercase() } else { out }));
    }
    if let Some((a, b)) = s.split_once('.') {
        let scale = 10i64.checked_pow(u32::try_from(b.len()).ok()?)?;
        let neg = a.starts_with('-');
        let whole: i64 = a.parse().ok()?;
        let frac: i64 = b.parse().ok()?;
        let v = whole.checked_mul(scale)?.checked_add(if neg { -frac } else { frac })?.checked_add(delta.checked_mul(scale)?)?;
        let sign = if v < 0 { "-" } else { "" };
        let abs = v.checked_abs()?;
        return Some(format!("{sign}{}.{:0w$}", abs / scale, abs % scale, w = b.len()));
    }
    let v: i64 = s.parse().ok()?;
    let digits = s.trim_start_matches('-').len();
    let r = v.checked_add(delta)?;
    let pad = if s.trim_start_matches('-').starts_with('0') && digits > 1 { digits } else { 0 };
    Some(if r < 0 { format!("-{:0pad$}", r.unsigned_abs()) } else { format!("{r:0pad$}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles() {
        assert_eq!(words("getHTTPResponseCode"), ["get", "HTTP", "Response", "Code"]);
        assert_eq!(transform(Op::Snake, "getHttpResponse").unwrap(), "get_http_response");
        assert_eq!(transform(Op::Camel, "get_http_response").unwrap(), "getHttpResponse");
        assert_eq!(transform(Op::Pascal, "user-name").unwrap(), "UserName");
        assert_eq!(transform(Op::ScreamingSnake, "maxValue").unwrap(), "MAX_VALUE");
        assert_eq!(transform(Op::Kebab, "$userName").unwrap(), "$user-name");
        assert_eq!(transform(Op::Snake, "$userName").unwrap(), "$user_name");
        // Le cycle repasse par tous les styles.
        let mut s = "userName".to_string();
        let mut seen = vec![s.clone()];
        for _ in 0..5 {
            s = transform(Op::ToggleStyle, &s).unwrap();
            seen.push(s.clone());
        }
        assert_eq!(seen, ["userName", "user_name", "USER_NAME", "user-name", "UserName", "userName"]);
    }

    #[test]
    fn encodings() {
        assert_eq!(transform(Op::EscapeJs, "l'a \"b\"\n").unwrap(), "l\\'a \\\"b\\\"\\n");
        assert_eq!(transform(Op::UnescapeJs, "a\\n\\u00e9").unwrap(), "a\né");
        assert_eq!(transform(Op::UnescapeHtml, "&lt;b&gt; &amp; &#233; &eacute;").unwrap(), "<b> & é é");
        assert_eq!(transform(Op::UrlEncode, "a b/é").unwrap(), "a%20b%2F%C3%A9");
        assert_eq!(transform(Op::UrlDecode, "a%20b%2F%C3%A9+c").unwrap(), "a b/é c");
        assert_eq!(transform(Op::Base64Encode, "tenet!").unwrap(), "dGVuZXQh");
        assert_eq!(transform(Op::Base64Decode, "dGVuZXQh").unwrap(), "tenet!");
        assert_eq!(transform(Op::Md5, "abc").unwrap(), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(transform(Op::Sha256, "abc").unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(transform(Op::StripDiacritics, "Éléphant œuf").unwrap(), "Elephant oeuf");
        assert_eq!(transform(Op::SortTokens, "c, a, B").unwrap(), "a, B, c");
    }

    #[test]
    fn lines_and_numbers() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(transform_lines(Op::SortNatural, l(&["a10", "a2", "a1"]), 0), l(&["a1", "a2", "a10"]));
        assert_eq!(transform_lines(Op::Dedupe, l(&["x", "y", "x"]), 0), l(&["x", "y"]));
        assert_eq!(
            transform_lines(Op::AlignColumns, l(&["$a = 1;", "$long_name = 2;", "$ok = $b == 3;"]), 0),
            l(&["$a         = 1;", "$long_name = 2;", "$ok        = $b == 3;"])
        );
        assert_eq!(transform_lines(Op::AlignColumns, l(&["'a' => 1,", "'bbb' => 2,"]), 0), l(&["'a'   => 1,", "'bbb' => 2,"]));
        assert_eq!(add_to_number("007", 1).unwrap(), "008");
        assert_eq!(add_to_number("-1", 2).unwrap(), "1");
        assert_eq!(add_to_number("1.50", 1).unwrap(), "2.50");
        assert_eq!(add_to_number("0xFF", 1).unwrap(), "0x100");
        // Débordements : refusés, sans panique.
        assert_eq!(add_to_number("9223372036854775807", 1), None);
        assert_eq!(add_to_number("0x7fffffffffffffff", 1), None);
        assert_eq!(add_to_number("1.0000000000000000000", 1), None);
        assert_eq!(add_to_number("-9223372036854775807", -1).unwrap(), "-9223372036854775808");
    }
}
