//! Inspections désactivées, comme dans IntelliJ :
//! - un commentaire `/** @noinspection code */` (PHP), `// noinspection code` (JS…) ou
//!   `# noinspection code` (Python) devant une instruction, une fonction ou une classe la fait
//!   taire pour cet élément ;
//! - le même commentaire en tête de fichier (après `<?php`) vaut pour tout le fichier ;
//! - `ALL` à la place du code les fait toutes taire ;
//! - le réglage `disabled_inspections` les désactive partout.
//!
//! Le texte n'est parcouru que s'il contient « noinspection » : sans commentaire, rien ne coûte.

use std::sync::LazyLock;

use regex::Regex;
use tenet_core::Language;

use crate::editor::Diagnostic;

/// Code d'un diagnostic : le dernier `[code]` de sa première ligne.
pub fn code_of(d: &Diagnostic) -> Option<&str> {
    let first = d.message.lines().next()?;
    let inner = first.strip_suffix(']')?;
    let code = &inner[inner.rfind('[')? + 1..];
    (!code.is_empty()).then_some(code)
}

/// Les portées des commentaires d'un texte (voir `scopes`), calculées une fois pour filtrer
/// les résultats de plusieurs analyseurs : lignes (incluses), colonnes, et codes. Avec des
/// colonnes (les marqueurs d'un fichier modèle, voir [`crate::pagetpl::quiet`]), la portée
/// fait taire aussi les erreurs de syntaxe : un marqueur n'est pas du code à corriger.
pub type Scopes = Vec<(usize, usize, Option<(usize, usize)>, Vec<String>)>;

/// Les portées d'un fichier : ses commentaires, et ce que son projet déclare dans
/// `.tenet/inspections.json` (marqueurs d'un modèle, contrôles coupés).
pub fn scopes_of_file(path: &std::path::Path, text: &str, lang: Language) -> Scopes {
    let mut out = scopes(text, lang);
    out.extend(crate::pagetpl::quiet(path, text));
    out
}

/// [`scopes_of_file`] d'un texte ouvert : sans « noinspection » dans la corde ni règle de
/// modèle pour le fichier, aucune portée, sans copier le texte (10 Mo copiés à chaque
/// nouvelle liste de diagnostics du fichier : 10 ms d'image pendant la frappe).
pub fn scopes_of_rope(path: &std::path::Path, rope: &tenet_core::Rope, lang: Language) -> Scopes {
    if !mentions(rope, b"noinspection") && !crate::pagetpl::has_rule(path) {
        return Vec::new();
    }
    scopes_of_file(path, &rope.to_string(), lang)
}

/// La corde contient-elle `word`, à cheval sur des morceaux compris ?
fn mentions(rope: &tenet_core::Rope, word: &[u8]) -> bool {
    let finder = memchr::memmem::Finder::new(word);
    let keep = word.len() - 1;
    // Les derniers octets vus (moins d'un mot), pour un mot coupé entre deux morceaux.
    let mut tail: Vec<u8> = Vec::new();
    for chunk in rope.chunks() {
        let bytes = chunk.as_bytes();
        if !tail.is_empty() {
            let mut joint = tail.clone();
            joint.extend_from_slice(&bytes[..bytes.len().min(keep)]);
            if finder.find(&joint).is_some() {
                return true;
            }
        }
        if finder.find(bytes).is_some() {
            return true;
        }
        if bytes.len() >= keep {
            tail.clear();
            tail.extend_from_slice(&bytes[bytes.len() - keep..]);
        } else {
            tail.extend_from_slice(bytes);
            let excess = tail.len().saturating_sub(keep);
            tail.drain(..excess);
        }
    }
    false
}

#[cfg(test)]
mod rope_tests {
    /// Le mot trouvé partout dans la corde, même coupé entre deux morceaux ; absent, non.
    #[test]
    fn mentions_across_chunks() {
        let mut text = String::new();
        for k in 0..3000 {
            text.push_str(&"x".repeat(k % 37));
            text.push_str(" code();\n");
        }
        let rope = tenet_core::Rope::from_str(&text);
        assert!(!super::mentions(&rope, b"noinspection"));
        for at in (0..text.len()).step_by(997) {
            let mut t = text.clone();
            t.insert_str(at, "noinspection");
            assert!(super::mentions(&tenet_core::Rope::from_str(&t), b"noinspection"), "{at}");
        }
    }
}

/// Lignes (incluses) et codes que fait taire chaque commentaire `noinspection`.
pub fn scopes(text: &str, lang: Language) -> Scopes {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:@|\b)noinspection\s+([A-Za-z0-9_.,:\- ]+)").unwrap());
    if !text.contains("noinspection") {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    // Les accolades, parenthèses, crochets et points-virgules de chaque ligne, hors chaînes :
    // relevés une fois par ligne, à la demande (un fichier a souvent des dizaines de
    // commentaires, et chaque élément se parcourait caractère par caractère ; la plupart des
    // éléments n'ont besoin que de leurs propres lignes).
    let mut marks: Vec<Option<Vec<u8>>> = vec![None; lines.len()];
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        // Le mot d'abord (simple recherche) : l'expression ne sert qu'aux lignes qui l'ont.
        let Some(c) = lines[i].contains("noinspection").then(|| RE.captures(lines[i])).flatten() else {
            i += 1;
            continue;
        };
        let codes: Vec<String> = c[1].split([',', ' ']).map(|s| s.trim().trim_end_matches("*/").trim().to_lowercase()).filter(|s| !s.is_empty() && s != "*/").collect();
        // Fin du commentaire (bloc /** … */ sur plusieurs lignes).
        let start = i;
        let mut end = i;
        if lines[i].contains("/*") && !lines[i].contains("*/") {
            while end + 1 < lines.len() && !lines[end].contains("*/") {
                end += 1;
            }
        }
        // En tête de fichier : seul `<?php` (ou d'autres commentaires) le précède.
        let header = lines[..start].iter().all(|l| {
            let t = l.trim();
            t.is_empty() || t.starts_with("<?php") || t.starts_with("//") || t.starts_with('#') || t.starts_with("/*") || t.starts_with('*') || t.starts_with("declare(")
        });
        if header {
            out.push((0, lines.len(), None, codes));
            i = end + 1;
            continue;
        }
        // Sinon : l'élément qui suit (commentaires, doc et attributs #[…] sautés).
        let mut s = end + 1;
        while s < lines.len() {
            let t = lines[s].trim();
            let skip = t.is_empty() || t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') || (t.starts_with("#[") && lang != Language::Python) || (t.starts_with('#') && lang == Language::Python);
            if !skip {
                break;
            }
            s += 1;
        }
        if s < lines.len() {
            let end = if lang == Language::Python { element_end_python(&lines, s) } else { element_end(&lines, &mut marks, s) };
            out.push((start, end, None, codes));
        }
        i = end + 1;
    }
    out
}

/// Python : la dernière ligne du bloc indenté de l'élément qui commence à `s`.
fn element_end_python(lines: &[&str], s: usize) -> usize {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let base = indent(lines[s]);
    if !lines[s].trim_end().ends_with(':') {
        return s;
    }
    let mut e = s;
    for (k, l) in lines.iter().enumerate().skip(s + 1) {
        if l.trim().is_empty() {
            continue;
        }
        if indent(l) <= base {
            break;
        }
        e = k;
    }
    e
}

/// Les signes `{ ( [ ] ) } ;` d'une ligne, hors chaînes (une chaîne ne dépasse pas sa ligne) et
/// hors commentaires : `//`, `/* … */`, et les lignes d'un bloc de documentation (` * …`). Une
/// parenthèse dans un commentaire, suivie d'une apostrophe (« (comme pour l'équipe) »), laissait
/// sinon l'élément ouvert jusqu'à la fin du fichier.
/// Lus octet par octet, les autres octets sautés d'un coup d'œil à une table : signes, guillemets
/// et barre oblique inverse sont en ASCII, et aucun octet d'un caractère plus long ne leur
/// ressemble (un élément mal délimité fait relever tout le reste du fichier, à chaque frappe).
fn line_marks(l: &str) -> Vec<u8> {
    const SEEN: [bool; 256] = {
        let mut t = [false; 256];
        let signs = b"'\"`{([})];/";
        let mut i = 0;
        while i < signs.len() {
            t[signs[i] as usize] = true;
            i += 1;
        }
        t
    };
    let bytes = l.as_bytes();
    let mut out = Vec::new();
    let mut quote: Option<u8> = None;
    // Dans un commentaire `/* … */` jusqu'à cette position (une ligne ` * …` d'un bloc de
    // documentation commence dedans).
    let t = l.trim_start();
    let mut skip_to = if t.starts_with('*') && !t.starts_with("*/") { l.find("*/").map_or(bytes.len(), |e| e + 2) } else { 0 };
    for (i, &ch) in bytes.iter().enumerate() {
        if i < skip_to || !SEEN[ch as usize] {
            continue;
        }
        if quote.is_none() && ch == b'/' {
            match bytes.get(i + 1) {
                Some(b'/') => break,
                Some(b'*') => {
                    skip_to = l[i + 2..].find("*/").map_or(bytes.len(), |e| i + 2 + e + 2);
                    continue;
                }
                _ => continue,
            }
        }
        match quote {
            Some(q) => {
                if ch == q && (i == 0 || bytes[i - 1] != b'\\') {
                    quote = None;
                }
            }
            None => match ch {
                b'\'' | b'"' | b'`' => quote = Some(ch),
                _ => out.push(ch),
            },
        }
    }
    out
}

/// Dernière ligne de l'élément qui commence à `s` : jusqu'à son `;` ou à l'accolade qui ferme son
/// bloc (`marks` : les signes des lignes déjà relevées, voir [`line_marks`], complétés au fur et
/// à mesure).
fn element_end(lines: &[&str], marks: &mut [Option<Vec<u8>>], s: usize) -> usize {
    let mut depth = 0i32;
    let mut opened = false;
    for k in s..lines.len() {
        for &ch in marks[k].get_or_insert_with(|| line_marks(lines[k])).iter() {
            match ch {
                b'{' | b'(' | b'[' => {
                    depth += 1;
                    opened |= ch == b'{';
                }
                b'}' | b')' | b']' => {
                    depth -= 1;
                    if depth <= 0 && opened && ch == b'}' {
                        return k;
                    }
                }
                b';' if depth <= 0 && !opened => return k,
                _ => {}
            }
        }
    }
    s
}

/// Retire les diagnostics désactivés : réglage `disabled` ou commentaire dans `text`.
#[cfg(test)]
pub fn filter(text: Option<&str>, lang: Language, list: Vec<Diagnostic>, disabled: &[String]) -> Vec<Diagnostic> {
    filter_with(&text.map(|t| scopes(t, lang)).unwrap_or_default(), list, disabled)
}

/// Comme `filter`, avec les portées déjà calculées.
pub fn filter_with(scopes: &Scopes, list: Vec<Diagnostic>, disabled: &[String]) -> Vec<Diagnostic> {
    if scopes.is_empty() && disabled.is_empty() {
        return list;
    }
    list.into_iter()
        .filter(|d| {
            // Un marqueur de modèle (ou un fichier sans contrôles) : rien n'y est signalé.
            let cover = |a: usize, b: usize, (c0, c1): (usize, usize)| {
                if a != b {
                    return a <= d.line && d.line <= b;
                }
                let end = if d.end_line > d.line { usize::MAX } else { d.end_col.max(d.col + 1) };
                d.line == a && d.col < c1 && end > c0
            };
            if scopes.iter().any(|(a, b, cols, _)| cols.is_some_and(|c| cover(*a, *b, c))) {
                return false;
            }
            // La syntaxe se corrige, elle ne se fait pas taire.
            if d.breaks_syntax() {
                return true;
            }
            let code = code_of(d).map(str::to_lowercase);
            let hit = |c: &String| c == "all" || code.as_ref() == Some(c) || c.eq_ignore_ascii_case(d.source);
            if code.as_ref().is_some_and(|c| disabled.iter().any(|x| x.eq_ignore_ascii_case(c))) {
                return false;
            }
            !scopes.iter().any(|(a, b, cols, codes)| cols.is_none() && *a <= d.line && d.line <= *b && codes.iter().any(hit))
        })
        .collect()
}

/// Le commentaire qui fait taire `code`, dans la syntaxe du langage, indenté comme `indent`.
pub fn comment(lang: Language, code: &str, indent: &str) -> String {
    match lang {
        Language::Php => format!("{indent}/** @noinspection {code} */\n"),
        Language::Python => format!("{indent}# noinspection {code}\n"),
        _ => format!("{indent}// noinspection {code}\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Severity;

    fn diag(line: usize, code: &str) -> Diagnostic {
        Diagnostic { line, col: 0, end_line: line, end_col: 1, severity: Severity::Warning, message: format!("x [{code}]"), source: "Mago", related: Vec::new() }
    }

    #[test]
    fn comments_silence_their_element() {
        let text = "<?php\nfunction a() {\n    /** @noinspection possibly-null-array-access */\n    $x = $r['a'];\n    $y = $r['b'];\n}\n/** @noinspection ALL */\nfunction b() {\n    $z = $r['c'];\n}\n$w = $r['d'];\n";
        let list = vec![diag(3, "possibly-null-array-access"), diag(4, "possibly-null-array-access"), diag(8, "mixed-assignment"), diag(10, "possibly-null-array-access")];
        let kept: Vec<usize> = filter(Some(text), Language::Php, list, &[]).iter().map(|d| d.line).collect();
        assert_eq!(kept, vec![4, 10]);
    }

    #[test]
    fn comments_do_not_unbalance_an_element() {
        // Parenthèse ouverte dans un commentaire, puis une apostrophe : la fonction se ferme
        // quand même à son accolade.
        let text = "<?php\nclass C {\n    /** @noinspection PhpUnused */\n    function a() {\n        // pour l'équipe (comme avant) et l'autre (\n        /* l'un ( */ $x = 1;\n        /**\n         * l'id (voir\n         */\n        return 1;\n    }\n    function b() {\n        $y = $r['a'];\n    }\n}\n";
        let kept: Vec<usize> = filter(Some(text), Language::Php, vec![diag(9, "PhpUnused"), diag(12, "PhpUnused")], &[]).iter().map(|d| d.line).collect();
        assert_eq!(kept, vec![12]);
        assert_eq!(line_marks("$a = 1; // f(x"), b";".to_vec());
        assert_eq!(line_marks("$a = '//' . f(1);"), b"();".to_vec());
        assert_eq!(line_marks("$a = 8 / 2;"), b";".to_vec());
    }

    #[test]
    fn header_and_setting_cover_everything() {
        let text = "<?php\n/** @noinspection possibly-null-array-access */\n\nfunction a() {\n    $x = $r['a'];\n}\n";
        assert!(filter(Some(text), Language::Php, vec![diag(4, "possibly-null-array-access")], &[]).is_empty());
        assert_eq!(filter(Some(text), Language::Php, vec![diag(4, "other")], &[]).len(), 1);
        assert!(filter(None, Language::Php, vec![diag(4, "other")], &["other".into()]).is_empty());
    }

    #[test]
    fn sql_and_tenet_codes_are_suppressible() {
        let text = "<?php\n/** @noinspection sql-no-where */\n$sql = \"DELETE FROM t\";\n/** @noinspection unknown-class */\nfoo::bar();\n";
        let d = |line: usize, code: &str, source: &'static str| Diagnostic { line, col: 0, end_line: line, end_col: 1, severity: Severity::Warning, message: format!("x [{code}]"), source, related: Vec::new() };
        let list = vec![d(2, "sql-no-where", "SQL"), d(4, "unknown-class", "tenet"), d(4, "unknown-function", "tenet")];
        let kept = filter(Some(text), Language::Php, list, &[]);
        assert_eq!(kept.len(), 1);
        assert_eq!(code_of(&kept[0]), Some("unknown-function"));
    }
}
