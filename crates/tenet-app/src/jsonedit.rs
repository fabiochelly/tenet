//! Retouches d'un fichier JSON écrit à la main (settings.json, `.tenet/inspections.json`) :
//! changer, ajouter ou retirer une clé, éventuellement dans un objet, ou un élément d'une liste,
//! sans toucher au reste du texte (mise en forme, ordre, commentaires `//` et `/* */`).
//!
//! Le texte est lu tel quel, octet par octet : seules les plages concernées sont réécrites.

use serde_json::Value;

/// Une clé d'objet : où commence son nom, où commence et finit sa valeur (octets).
#[derive(Debug, Clone)]
pub struct Member {
    pub key: String,
    pub key_start: usize,
    pub val_start: usize,
    pub val_end: usize,
}

/// Un objet lu : ses clés et la place de son « } ».
#[derive(Debug, Clone)]
pub struct Obj {
    pub members: Vec<Member>,
    pub close: usize,
}

/// Saute les blancs et les commentaires.
fn ws(b: &[u8], mut i: usize) -> usize {
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            i = b[i + 2..].windows(2).position(|w| w == b"*/").map_or(b.len(), |p| i + 2 + p + 2);
        } else {
            return i;
        }
    }
}

/// `i` sur un « " » : la position après le « " » fermant.
fn string_end(b: &[u8], mut i: usize) -> Option<usize> {
    i += 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

fn value_end(b: &[u8], i: usize) -> Option<usize> {
    match *b.get(i)? {
        b'"' => string_end(b, i),
        b'{' => object(b, i).map(|o| o.close + 1),
        b'[' => array(b, i).map(|a| a.1 + 1),
        _ => {
            let mut j = i;
            while j < b.len() && !b",}] \t\r\n/".contains(&b[j]) {
                j += 1;
            }
            (j > i).then_some(j)
        }
    }
}

/// L'objet qui commence en `open` (un « { »).
pub fn object(b: &[u8], open: usize) -> Option<Obj> {
    if b.get(open) != Some(&b'{') {
        return None;
    }
    let mut members = Vec::new();
    let mut i = ws(b, open + 1);
    loop {
        match *b.get(i)? {
            b'}' => return Some(Obj { members, close: i }),
            b'"' => {}
            _ => return None,
        }
        let ke = string_end(b, i)?;
        let key: String = serde_json::from_slice(&b[i..ke]).ok()?;
        let colon = ws(b, ke);
        if b.get(colon) != Some(&b':') {
            return None;
        }
        let vs = ws(b, colon + 1);
        let ve = value_end(b, vs)?;
        members.push(Member { key, key_start: i, val_start: vs, val_end: ve });
        i = ws(b, ve);
        match *b.get(i)? {
            b',' => i = ws(b, i + 1),
            b'}' => return Some(Obj { members, close: i }),
            _ => return None,
        }
    }
}

/// La liste qui commence en `open` : ses éléments (début, fin) et la place de son « ] ».
fn array(b: &[u8], open: usize) -> Option<(Vec<(usize, usize)>, usize)> {
    let mut items = Vec::new();
    let mut i = ws(b, open + 1);
    loop {
        if *b.get(i)? == b']' {
            return Some((items, i));
        }
        let e = value_end(b, i)?;
        items.push((i, e));
        i = ws(b, e);
        match *b.get(i)? {
            b',' => i = ws(b, i + 1),
            b']' => return Some((items, i)),
            _ => return None,
        }
    }
}

/// L'objet de premier niveau du texte.
pub fn root(text: &str) -> Option<(usize, Obj)> {
    let b = text.as_bytes();
    let open = ws(b, 0);
    object(b, open).map(|o| (open, o))
}

fn line_start(b: &[u8], i: usize) -> usize {
    b[..i].iter().rposition(|&c| c == b'\n').map_or(0, |p| p + 1)
}

/// Le début de ligne s'il n'y a que des blancs avant `i`.
fn own_line(b: &[u8], i: usize) -> Option<usize> {
    let s = line_start(b, i);
    b[s..i].iter().all(|c| *c == b' ' || *c == b'\t').then_some(s)
}

fn indent_of(b: &[u8], i: usize) -> String {
    let s = line_start(b, i);
    b[s..].iter().take_while(|c| **c == b' ' || **c == b'\t').map(|&c| c as char).collect()
}

fn splice(text: &str, r: std::ops::Range<usize>, with: &str) -> String {
    let mut out = String::with_capacity(text.len() + with.len());
    out.push_str(&text[..r.start]);
    out.push_str(with);
    out.push_str(&text[r.end..]);
    out
}

/// Retire l'élément `i` d'une suite (clés d'un objet, éléments d'une liste) donnée par
/// (début, fin) ; `inner` : l'intérieur des accolades ou crochets, vidé s'il ne reste rien.
fn remove_item(text: &str, spans: &[(usize, usize)], i: usize, inner: std::ops::Range<usize>) -> String {
    let b = text.as_bytes();
    if spans.len() == 1 {
        return splice(text, inner, "");
    }
    let (s, e) = spans[i];
    // La virgule qui suit (ou celle d'avant, pour le dernier).
    if i + 1 < spans.len() {
        let comma = ws(b, e);
        let next = spans[i + 1].0;
        match own_line(b, s) {
            // Tout jusqu'à la fin de la ligne de la virgule (un commentaire de fin compris).
            Some(ls) if line_start(b, next) > comma => {
                let end = b[comma..].iter().position(|&c| c == b'\n').map_or(b.len(), |p| comma + p + 1);
                splice(text, ls..end, "")
            }
            _ => splice(text, s..next, ""),
        }
    } else {
        let prev_end = spans[i - 1].1;
        let comma = ws(b, prev_end);
        let cut = match own_line(b, s) {
            Some(ls) if ls > 0 => ls - 1..e,
            _ => comma + 1..e,
        };
        let t = splice(text, cut, "");
        splice(&t, comma..comma + 1, "")
    }
}

/// `{ "a": v }` (chemin `[a]`) ou plus profond, sur plusieurs lignes, à l'indentation donnée.
fn nest(path: &[&str], value: &str, indent: &str) -> String {
    match path.split_first() {
        None => value.to_string(),
        Some((k, rest)) => {
            let inner = format!("{indent}  ");
            format!("{{\n{inner}{}: {}\n{indent}}}", Value::from(*k), nest(rest, value, &inner))
        }
    }
}

/// Donne la valeur `value` (du JSON déjà écrit) à la clé au bout de `path` ; None retire la
/// clé (et l'objet qui la contenait, s'il devient vide). None si le texte n'est pas lisible.
pub fn set(text: &str, path: &[&str], value: Option<&str>) -> Option<String> {
    let (open, _) = root(text)?;
    set_in(text, open, path, value)
}

fn set_in(text: &str, open: usize, path: &[&str], value: Option<&str>) -> Option<String> {
    let b = text.as_bytes();
    let o = object(b, open)?;
    let (k, rest) = path.split_first()?;
    let spans: Vec<(usize, usize)> = o.members.iter().map(|m| (m.key_start, m.val_end)).collect();
    match o.members.iter().position(|m| m.key == *k) {
        Some(i) => {
            let m = &o.members[i];
            if rest.is_empty() {
                return Some(match value {
                    Some(v) => splice(text, m.val_start..m.val_end, v),
                    None => remove_item(text, &spans, i, open + 1..o.close),
                });
            }
            if b[m.val_start] != b'{' {
                return match value {
                    Some(v) => Some(splice(text, m.val_start..m.val_end, &nest(rest, v, &indent_of(b, m.key_start)))),
                    None => Some(text.to_string()),
                };
            }
            let t = set_in(text, m.val_start, rest, value)?;
            let tb = t.as_bytes();
            match object(tb, m.val_start) {
                Some(inner) if inner.members.is_empty() && value.is_none() => {
                    let o2 = object(tb, open)?;
                    let spans2: Vec<(usize, usize)> = o2.members.iter().map(|m| (m.key_start, m.val_end)).collect();
                    Some(remove_item(&t, &spans2, i, open + 1..o2.close))
                }
                _ => Some(t),
            }
        }
        None => {
            let Some(v) = value else { return Some(text.to_string()) };
            let close_indent = indent_of(b, open);
            let indent = match o.members.first() {
                Some(m) if own_line(b, m.key_start).is_some() => indent_of(b, m.key_start),
                _ => format!("{close_indent}  "),
            };
            let entry = format!("{}: {}", Value::from(*k), nest(rest, v, &indent));
            Some(match o.members.last() {
                None => splice(text, open..o.close + 1, &format!("{{\n{indent}{entry}\n{close_indent}}}")),
                Some(last) if own_line(b, last.key_start).is_some() => splice(text, last.val_end..last.val_end, &format!(",\n{indent}{entry}")),
                Some(last) => splice(text, last.val_end..last.val_end, &format!(", {entry}")),
            })
        }
    }
}

/// Retire de la liste `key` (premier niveau) les éléments égaux à `item`.
pub fn remove_from_list(text: &str, key: &str, item: &Value) -> Option<String> {
    let (_, o) = root(text)?;
    let m = o.members.iter().find(|m| m.key == key)?;
    let b = text.as_bytes();
    let (items, close) = array(b, m.val_start)?;
    let i = items.iter().position(|&(s, e)| serde_json::from_slice::<Value>(&b[s..e]).ok().as_ref() == Some(item))?;
    let t = remove_item(text, &items, i, m.val_start + 1..close);
    // Retiré plusieurs fois s'il y est plusieurs fois.
    Some(remove_from_list(&t, key, item).unwrap_or(t))
}

/// La clé de premier niveau dont la ligne ou la valeur contient l'octet `at`.
pub fn key_at(text: &str, at: usize) -> Option<String> {
    let (_, o) = root(text)?;
    let b = text.as_bytes();
    // De la ligne du nom à la fin de la ligne où finit la valeur (virgule comprise).
    let line_end = |i: usize| b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |p| i + p);
    o.members.iter().find(|m| line_start(b, m.key_start) <= at && at <= line_end(m.val_end)).map(|m| m.key.clone())
}

/// Où est la valeur de la clé de premier niveau `key` (octet), pour y mettre le curseur.
pub fn value_offset(text: &str, key: &str) -> Option<usize> {
    root(text)?.1.members.iter().find(|m| m.key == key).map(|m| m.val_start)
}

/// Le plus petit remplacement (en caractères) qui mène de `old` à `new` : (début, fin, texte).
pub fn char_diff(old: &str, new: &str) -> (usize, usize, String) {
    let a: Vec<char> = old.chars().collect();
    let b: Vec<char> = new.chars().collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let max_suf = a.len().min(b.len()) - pre;
    let suf = a.iter().rev().zip(b.iter().rev()).take(max_suf).take_while(|(x, y)| x == y).count();
    (pre, a.len() - suf, b[pre..b.len() - suf].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "{\n  // Ma police.\n  \"code_font\": \"MonoLisa\",\n  \"inspection_levels\": {\n    \"unknown-class\": \"weak\"\n  },\n  /* fin */\n  \"soft_wrap\": true\n}\n";

    fn parsed(t: &str) -> Value {
        serde_json::from_str(&t.lines().filter(|l| !l.trim_start().starts_with("//") && !l.trim_start().starts_with("/*")).collect::<Vec<_>>().join("\n")).unwrap()
    }

    #[test]
    fn changes_a_value_and_keeps_the_rest() {
        let t = set(SRC, &["soft_wrap"], Some("false")).unwrap();
        assert_eq!(t, SRC.replace("\"soft_wrap\": true", "\"soft_wrap\": false"));
        let t = set(SRC, &["code_font"], Some("\"Iosevka\"")).unwrap();
        assert!(t.contains("// Ma police.\n  \"code_font\": \"Iosevka\","));
        let t = set(SRC, &["scrollbar_radius"], Some("7")).unwrap();
        assert!(t.ends_with("  \"soft_wrap\": true,\n  \"scrollbar_radius\": 7\n}\n"), "{t}");
        assert_eq!(parsed(&t)["scrollbar_radius"], 7);
        let t = set(SRC, &["search_exclude"], Some("[\"vendor\"]")).unwrap();
        assert_eq!(parsed(&t)["search_exclude"][0], "vendor");
        assert!(t.contains("/* fin */"));
    }

    #[test]
    fn removes_a_key_cleanly() {
        let t = set(SRC, &["code_font"], None).unwrap();
        assert_eq!(t, "{\n  // Ma police.\n  \"inspection_levels\": {\n    \"unknown-class\": \"weak\"\n  },\n  /* fin */\n  \"soft_wrap\": true\n}\n");
        let t = set(SRC, &["soft_wrap"], None).unwrap();
        assert!(t.contains("  }\n  /* fin */\n}\n"), "{t}");
        parsed(&t);
        assert_eq!(set("{\"a\": 1}", &["a"], None).unwrap(), "{}");
        assert_eq!(set("{\"a\": 1, \"b\": 2}", &["a"], None).unwrap(), "{\"b\": 2}");
        assert_eq!(set("{\"a\": 1, \"b\": 2}", &["b"], None).unwrap(), "{\"a\": 1}");
    }

    #[test]
    fn edits_inside_an_object() {
        // Ajout.
        let t = set(SRC, &["inspection_levels", "unreachable"], Some("\"off\"")).unwrap();
        assert!(t.contains("    \"unknown-class\": \"weak\",\n    \"unreachable\": \"off\"\n  },"), "{t}");
        // Modification.
        let t = set(SRC, &["inspection_levels", "unknown-class"], Some("\"error\"")).unwrap();
        assert!(t.contains("\"unknown-class\": \"error\""));
        // Retour au défaut : la clé part, et l'objet vide avec elle.
        let t = set(SRC, &["inspection_levels", "unknown-class"], None).unwrap();
        assert_eq!(t, "{\n  // Ma police.\n  \"code_font\": \"MonoLisa\",\n  /* fin */\n  \"soft_wrap\": true\n}\n");
        // Objet absent : créé.
        let t = set("{\n  \"a\": 1\n}\n", &["inspection_levels", "x"], Some("\"weak\"")).unwrap();
        assert_eq!(t, "{\n  \"a\": 1,\n  \"inspection_levels\": {\n    \"x\": \"weak\"\n  }\n}\n");
        let t = set("{}", &["inspection_levels", "x"], Some("\"weak\"")).unwrap();
        assert_eq!(parsed(&t)["inspection_levels"]["x"], "weak");
        // Retirer ce qui n'est pas là ne change rien.
        assert_eq!(set(SRC, &["inspection_levels", "nope"], None).unwrap(), SRC);
    }

    #[test]
    fn removes_from_a_list() {
        let src = "{\n  \"disabled_inspections\": [\n    \"a\",\n    \"b\"\n  ],\n  \"x\": [\"a\", \"b\", \"c\"]\n}";
        let t = remove_from_list(src, "disabled_inspections", &Value::from("a")).unwrap();
        assert!(t.contains("[\n    \"b\"\n  ]"), "{t}");
        let t = remove_from_list(src, "x", &Value::from("b")).unwrap();
        assert!(t.contains("[\"a\", \"c\"]"), "{t}");
        assert!(remove_from_list(src, "x", &Value::from("z")).is_none());
    }

    #[test]
    fn finds_keys_and_offsets() {
        let at = SRC.find("\"weak\"").unwrap();
        assert_eq!(key_at(SRC, at).as_deref(), Some("inspection_levels"));
        assert_eq!(key_at(SRC, SRC.find("Ma police").unwrap()), None);
        assert_eq!(key_at(SRC, SRC.rfind('}').unwrap()), None);
        assert_eq!(key_at(SRC, SRC.find("fin */").unwrap()), None);
        assert_eq!(key_at(SRC, SRC.find("\"weak\"").unwrap() + 7).as_deref(), Some("inspection_levels"));
        let off = value_offset(SRC, "soft_wrap").unwrap();
        assert!(SRC[off..].starts_with("true"));
        assert!(root("{ pas du json").is_none());
        assert_eq!(char_diff("abcé", "abXcé"), (2, 2, "X".into()));
    }
}
