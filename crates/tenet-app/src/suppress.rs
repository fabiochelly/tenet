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
/// les résultats de plusieurs analyseurs.
pub type Scopes = Vec<(usize, usize, Vec<String>)>;

/// Lignes (incluses) et codes que fait taire chaque commentaire `noinspection`.
pub fn scopes(text: &str, lang: Language) -> Scopes {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:@|\b)noinspection\s+([A-Za-z0-9_.,:\- ]+)").unwrap());
    if !text.contains("noinspection") {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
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
            out.push((0, lines.len(), codes));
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
            out.push((start, element_end(&lines, s, lang), codes));
        }
        i = end + 1;
    }
    out
}

/// Dernière ligne de l'élément qui commence à `s` : jusqu'à son `;` ou à l'accolade qui ferme son
/// bloc ; en Python, son bloc indenté.
fn element_end(lines: &[&str], s: usize, lang: Language) -> usize {
    if lang == Language::Python {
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
        return e;
    }
    let mut depth = 0i32;
    let mut opened = false;
    for (k, l) in lines.iter().enumerate().skip(s) {
        let mut quote: Option<char> = None;
        let mut prev = ' ';
        for ch in l.chars() {
            match quote {
                Some(q) => {
                    if ch == q && prev != '\\' {
                        quote = None;
                    }
                }
                None => match ch {
                    '\'' | '"' | '`' => quote = Some(ch),
                    '{' | '(' | '[' => {
                        depth += 1;
                        opened |= ch == '{';
                    }
                    '}' | ')' | ']' => {
                        depth -= 1;
                        if depth <= 0 && opened && ch == '}' {
                            return k;
                        }
                    }
                    ';' if depth <= 0 && !opened => return k,
                    _ => {}
                },
            }
            prev = ch;
        }
        if l.trim_start().starts_with("//") {
            continue;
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
            // La syntaxe se corrige, elle ne se fait pas taire.
            if d.breaks_syntax() {
                return true;
            }
            let code = code_of(d).map(str::to_lowercase);
            let hit = |c: &String| c == "all" || code.as_ref() == Some(c) || c.eq_ignore_ascii_case(d.source);
            if code.as_ref().is_some_and(|c| disabled.iter().any(|x| x.eq_ignore_ascii_case(c))) {
                return false;
            }
            !scopes.iter().any(|(a, b, codes)| *a <= d.line && d.line <= *b && codes.iter().any(hit))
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
        Diagnostic { line, col: 0, end_line: line, end_col: 1, severity: Severity::Warning, message: format!("x [{code}]"), source: "Mago" }
    }

    #[test]
    fn comments_silence_their_element() {
        let text = "<?php\nfunction a() {\n    /** @noinspection possibly-null-array-access */\n    $x = $r['a'];\n    $y = $r['b'];\n}\n/** @noinspection ALL */\nfunction b() {\n    $z = $r['c'];\n}\n$w = $r['d'];\n";
        let list = vec![diag(3, "possibly-null-array-access"), diag(4, "possibly-null-array-access"), diag(8, "mixed-assignment"), diag(10, "possibly-null-array-access")];
        let kept: Vec<usize> = filter(Some(text), Language::Php, list, &[]).iter().map(|d| d.line).collect();
        assert_eq!(kept, vec![4, 10]);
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
        let d = |line: usize, code: &str, source: &'static str| Diagnostic { line, col: 0, end_line: line, end_col: 1, severity: Severity::Warning, message: format!("x [{code}]"), source };
        let list = vec![d(2, "sql-no-where", "SQL"), d(4, "unknown-class", "tenet"), d(4, "unknown-function", "tenet")];
        let kept = filter(Some(text), Language::Php, list, &[]);
        assert_eq!(kept.len(), 1);
        assert_eq!(code_of(&kept[0]), Some("unknown-function"));
    }
}
