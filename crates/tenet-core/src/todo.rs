//! Les TODO, FIXME, XXX et HACK des commentaires (vue « TODO »), lus ligne par ligne : un mot
//! clé en majuscules, après une marque de commentaire de la même ligne (`//`, `#`, `/*`, `*`,
//! `<!--`, `--`, `;`) ou dans la suite d'un commentaire `/* … */` sur plusieurs lignes.

/// Un TODO : ligne (à partir de 0), mot clé, colonne du mot clé (caractères) et texte qui suit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Todo {
    pub line: usize,
    pub col: usize,
    pub kind: &'static str,
    pub text: String,
}

const KINDS: &[&str] = &["TODO", "FIXME", "XXX", "HACK", "BUG"];
/// Marques de commentaire valables n'importe où sur la ligne…
const MARKERS: &[&str] = &["//", "#", "/*", "<!--", "\"\"\"", "'''"];
/// … et celles qui ne comptent qu'en début de ligne (suite de bloc, SQL, INI).
const LEADING: &[&str] = &["*", "--", ";"];

fn word_at(line: &str, i: usize) -> Option<&'static str> {
    let b = line.as_bytes();
    if i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
        return None;
    }
    KINDS.iter().copied().find(|k| line[i..].starts_with(k) && line.as_bytes().get(i + k.len()).is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_')))
}

/// Les TODO d'un texte.
pub fn todos(text: &str) -> Vec<Todo> {
    let mut out = Vec::new();
    let mut in_block = false;
    for (n, line) in text.lines().enumerate() {
        // Rapide : rien qui ressemble à un mot clé.
        let has = KINDS.iter().any(|k| line.contains(k));
        let starts_block = line.contains("/*");
        if !has {
            if starts_block && !line[line.rfind("/*").unwrap_or(0)..].contains("*/") {
                in_block = true;
            } else if in_block && line.contains("*/") {
                in_block = false;
            }
            continue;
        }
        // Début du commentaire sur cette ligne (ou toute la ligne dans un bloc).
        let from = if in_block {
            Some(0)
        } else {
            let lead = line.len() - line.trim_start().len();
            let leading = LEADING.iter().any(|m| line[lead..].starts_with(m)).then_some(lead);
            MARKERS.iter().filter_map(|m| line.find(m).filter(|&i| !inside_string(line, i))).chain(leading).min()
        };
        if let Some(from) = from {
            let mut i = from;
            while i < line.len() {
                if line.is_char_boundary(i)
                    && let Some(k) = word_at(line, i)
                    && (in_block || !inside_string(line, i))
                {
                    let rest = line[i + k.len()..].trim_start_matches(|c: char| c == ':' || c == '(' || c.is_whitespace());
                    let rest = rest.trim_end().trim_end_matches("*/").trim_end_matches("-->").trim_end();
                    out.push(Todo { line: n, col: line[..i].chars().count(), kind: k, text: rest.to_string() });
                    break;
                }
                i += 1;
            }
        }
        if starts_block && !line[line.rfind("/*").unwrap_or(0)..].contains("*/") {
            in_block = true;
        } else if in_block && line.contains("*/") {
            in_block = false;
        }
    }
    out
}

/// L'octet `i` est-il dans une chaîne ouverte plus tôt sur la ligne ? (approximation : nombre
/// de guillemets avant lui)
fn inside_string(line: &str, i: usize) -> bool {
    let before = &line[..i];
    before.matches('"').count() % 2 == 1 || before.matches('\'').count() % 2 == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_todos_in_comments_only() {
        let src = "<?php\n// TODO: vérifier le total\n$x = 'TODO pas un commentaire';\n/*\n * FIXME (fabio) arrondi\n */\n# XXX à revoir\nfunction todoList() {} // HACK\n$a = \"// TODO dans une chaîne\";\nfor ($i = 1; $i < 2; $i++) $v = 'XXX';\n-- TODO requête lente\n";
        let t = todos(src);
        let got: Vec<(usize, &str, &str)> = t.iter().map(|x| (x.line, x.kind, x.text.as_str())).collect();
        assert_eq!(got, vec![(1, "TODO", "vérifier le total"), (4, "FIXME", "fabio) arrondi"), (6, "XXX", "à revoir"), (7, "HACK", ""), (10, "TODO", "requête lente")]);
        assert_eq!(t[0].col, 3);
    }
}
