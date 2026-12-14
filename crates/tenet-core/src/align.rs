//! L'alignement du reformatage (comme IntelliJ) : les `=` des affectations qui se suivent, et
//! les `=>` des clés d'un tableau PHP, mis en colonne.
//!
//! Un groupe : des lignes consécutives de même indentation, chacune avec l'opérateur au premier
//! niveau (hors parenthèses, crochets, accolades et chaînes). Une ligne vide, ou une ligne de même
//! indentation sans l'opérateur, ferme le groupe ; les lignes plus indentées (la suite d'une
//! valeur sur plusieurs lignes, un tableau imbriqué) et les commentaires ne le ferment pas.

/// Les deux sortes d'alignement.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    /// `=` et les affectations composées (`.=`, `+=`, `??=`…).
    Assign,
    /// `=>` (clé → valeur d'un tableau PHP, bras d'un `match`).
    Arrow,
}

/// Ce qu'on a trouvé sur une ligne : la partie gauche (sans les espaces de fin), l'opérateur, la
/// partie droite (sans les espaces de début).
#[derive(Debug, PartialEq)]
struct Split<'a> {
    left: &'a str,
    op: &'a str,
    right: &'a str,
}

/// Cherche l'opérateur au premier niveau de `code` (la ligne sans son indentation).
fn split(code: &str, arrows: bool) -> Option<(Op, Split<'_>)> {
    let b = code.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' | b'"' | b'`' => quote = Some(c),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'/' if b.get(i + 1) == Some(&b'/') || b.get(i + 1) == Some(&b'*') => return None,
            b'#' if i == 0 || b[i - 1] == b' ' => return None,
            b'=' if depth == 0 => {
                let next = b.get(i + 1).copied();
                let prev = if i > 0 { b[i - 1] } else { b' ' };
                if next == Some(b'>') && prev == b'<' {
                    // `<=>` : une comparaison.
                    i += 2;
                    continue;
                }
                if next == Some(b'>') {
                    // `=>` : seulement s'il n'y a pas eu d'affectation avant (sinon c'est la
                    // valeur, `$f = fn($x) => …`, déjà vue comme une affectation).
                    if !arrows {
                        return None;
                    }
                    let left = code[..i].trim_end();
                    if left.is_empty() || left.ends_with("fn") || left.contains("fn(") || left.contains("function") {
                        return None;
                    }
                    // Plusieurs paires sur la ligne (`'a' => 1, 'b' => 2,`) : pas alignée.
                    let right = code[i + 2..].trim_start();
                    if matches!(split(right, true), Some((Op::Arrow, _))) {
                        return None;
                    }
                    return Some((Op::Arrow, Split { left, op: "=>", right: code[i + 2..].trim_start() }));
                }
                if next == Some(b'=') || matches!(prev, b'=' | b'!' | b'<' | b'>') && !(prev == b'<' && i >= 2 && b[i - 2] == b'<') && !(prev == b'>' && i >= 2 && b[i - 2] == b'>') {
                    // `==`, `===`, `!=`, `<=`, `>=` : une comparaison, on continue.
                    i += if next == Some(b'=') { 2 } else { 1 };
                    while b.get(i) == Some(&b'=') {
                        i += 1;
                    }
                    continue;
                }
                // L'opérateur composé : les signes collés avant le `=`.
                let mut s = i;
                while s > 0 && b"+-*/.%&|^?<>".contains(&b[s - 1]) && i - s < 3 {
                    s -= 1;
                }
                let left = code[..s].trim_end();
                if left.is_empty() || !plausible_target(left) {
                    return None;
                }
                return Some((Op::Assign, Split { left, op: &code[s..=i], right: code[i + 1..].trim_start() }));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// La partie gauche ressemble-t-elle à une cible d'affectation (pas `if …`, `return …`) ?
fn plausible_target(left: &str) -> bool {
    let first = left.split_whitespace().next().unwrap_or("");
    !matches!(first, "if" | "elseif" | "else" | "while" | "for" | "foreach" | "return" | "echo" | "print" | "case" | "yield" | "throw" | "do" | "switch" | "match")
}

fn indent(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

fn is_comment(code: &str) -> bool {
    code.starts_with("//") || code.starts_with('#') || code.starts_with("/*") || code.starts_with('*')
}

/// Aligne les lignes `from..to` de `lines` ; `arrows` : aligner aussi les `=>` (PHP). `frozen` :
/// les lignes à ne pas toucher (le contenu d'une chaîne ou d'un commentaire sur plusieurs
/// lignes : du SQL dans un heredoc a des `=` qui ne sont pas du code). Rend les lignes changées
/// (indice, nouveau texte).
pub fn align(lines: &[&str], from: usize, to: usize, arrows: bool, frozen: &dyn Fn(usize) -> bool) -> Vec<(usize, String)> {
    let to = to.min(lines.len());
    let mut out = Vec::new();
    // Les lignes déjà rangées dans un groupe ; les lignes plus indentées qu'il enjambe (un
    // tableau imbriqué) restent à voir.
    let mut seen = vec![false; to];
    let mut i = from;
    while i < to {
        let code = lines[i].trim_start();
        let Some((op, _)) = split(code, arrows).filter(|_| !frozen(i) && !seen[i]) else {
            i += 1;
            continue;
        };
        let ind = indent(lines[i]);
        // Le groupe : les lignes de même indentation avec le même opérateur.
        let mut members = vec![i];
        let mut j = i + 1;
        while j < to {
            let l = lines[j];
            let c = l.trim_start();
            if c.is_empty() || frozen(j) {
                break;
            }
            let li = indent(l);
            if li.len() > ind.len() && li.starts_with(ind) || is_comment(c) {
                j += 1;
                continue;
            }
            if li != ind {
                break;
            }
            // La fermeture d'une valeur sur plusieurs lignes (`],`, `);`) : le groupe continue.
            if c.starts_with([']', ')', '}']) && split(c, arrows).is_none() {
                j += 1;
                continue;
            }
            match split(c, arrows) {
                Some((o, _)) if o == op => members.push(j),
                _ => break,
            }
            j += 1;
        }
        for &k in &members {
            seen[k] = true;
        }
        if members.len() > 1 {
            let parts: Vec<(usize, Split)> = members.iter().map(|&k| (k, split(lines[k].trim_start(), arrows).unwrap().1)).collect();
            // L'opérateur est aligné par sa fin : `$a  .= 1;` sous `$bb = 2;`.
            let col = parts.iter().map(|(_, s)| s.left.chars().count() + 1 + s.op.chars().count()).max().unwrap_or(0);
            for (k, s) in parts {
                let pad = col - s.left.chars().count() - s.op.chars().count();
                let text = if s.right.is_empty() { format!("{ind}{}{}{}", s.left, " ".repeat(pad), s.op) } else { format!("{ind}{}{}{} {}", s.left, " ".repeat(pad), s.op, s.right) };
                if text != lines[k] {
                    out.push((k, text));
                }
            }
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(src: &str, arrows: bool) -> String {
        let lines: Vec<&str> = src.lines().collect();
        let mut owned: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        for (k, t) in align(&lines, 0, lines.len(), arrows, &|_| false) {
            owned[k] = t;
        }
        owned.join("\n")
    }

    #[test]
    fn aligns_assignments() {
        let src = "$a = 1;\n$long_name = 2;\n$b .= 'x';\n\n$c = 3;";
        assert_eq!(run(src, true), "$a         = 1;\n$long_name = 2;\n$b        .= 'x';\n\n$c = 3;");
        assert!(split("$a = $b <=> $c;", true).is_some_and(|(o, s)| o == Op::Assign && s.right == "$b <=> $c;"));
    }

    #[test]
    fn aligns_array_keys_and_skips_nested() {
        let src = "$x = [\n    'id' => 1,\n    'name' => 'a',\n    'list' => [\n        'k' => 1,\n        'kk' => 2,\n    ],\n    'z' => 3,\n];";
        let want = "$x = [\n    'id'   => 1,\n    'name' => 'a',\n    'list' => [\n        'k'  => 1,\n        'kk' => 2,\n    ],\n    'z'    => 3,\n];";
        assert_eq!(run(src, true), want);
    }

    #[test]
    fn leaves_comparisons_and_conditions() {
        let src = "if ($a == 1) {\n$x = $a >= 2;\n$yy = $b !== 3;\n}";
        assert_eq!(run(src, true), "if ($a == 1) {\n$x  = $a >= 2;\n$yy = $b !== 3;\n}");
        // `=` dans des parenthèses ou une chaîne : pas une affectation de la ligne.
        assert!(split("foo($a = 1);", true).is_none());
        assert!(split("echo 'a = b';", true).is_none());
        assert!(split("return $a = 1;", true).is_none());
    }

    #[test]
    fn several_pairs_on_a_line_are_left_alone() {
        let src = "$m = [\n    'a' => 1, 'bb' => 2,\n    'ccc' => 3,\n    'd' => 4,\n];";
        assert_eq!(run(src, true), "$m = [\n    'a' => 1, 'bb' => 2,\n    'ccc' => 3,\n    'd'   => 4,\n];");
        assert!(split("'k' => fn($x) => $x,", true).is_some());
    }

    #[test]
    fn arrow_function_is_an_assignment() {
        let src = "$f = fn($x) => $x * 2;\n$gg = 1;";
        assert_eq!(run(src, true), "$f  = fn($x) => $x * 2;\n$gg = 1;");
    }

    #[test]
    fn javascript_arrows_are_not_aligned() {
        let src = "const a = 1;\nconst bcd = (x) => x;";
        assert_eq!(run(src, false), "const a   = 1;\nconst bcd = (x) => x;");
    }

    #[test]
    fn heredoc_sql_is_left_alone() {
        let src = "<?php\n$sql = <<<SQL\nSELECT * FROM t\nWHERE a = 1\nAND bb = 2\nSQL;\n$x = 1;\n$yy = 2;\n";
        let mut doc = crate::Document::new(src, crate::Language::Php);
        assert_eq!(doc.align_operators(false), Some(1));
        let out = doc.rope.to_string();
        assert!(out.contains("WHERE a = 1\nAND bb = 2"), "{out}");
        assert!(out.contains("$sql = <<<SQL") && out.contains("$x  = 1;\n$yy = 2;"), "{out}");
    }

    #[test]
    fn existing_padding_is_recomputed() {
        let src = "$a      = 1;\n$bb = 2;";
        assert_eq!(run(src, true), "$a  = 1;\n$bb = 2;");
    }
}

/// Essai sur un vrai fichier (rien n'est écrit) : TENET_ALIGN_FILE=chemin, les lignes changées.
#[cfg(test)]
#[test]
#[ignore]
fn try_on_file() {
    let path = std::env::var("TENET_ALIGN_FILE").unwrap();
    let src = std::fs::read_to_string(&path).unwrap();
    let mut doc = crate::Document::new(&src, crate::Language::from_path(std::path::Path::new(&path)));
    let before: Vec<String> = src.lines().map(String::from).collect();
    let n = doc.align_operators(false);
    let out = doc.rope.to_string();
    for (k, l) in out.lines().enumerate() {
        if before.get(k).map(String::as_str) != Some(l) {
            println!("{:>5} - {}\n      + {}", k + 1, before.get(k).map_or("", |s| s.as_str()), l);
        }
    }
    println!("{n:?} lignes");
}
