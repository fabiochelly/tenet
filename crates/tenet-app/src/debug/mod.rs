//! Le débogueur : client DAP ([`dap`]), devinettes du lancement ([`launch`]), PHP dans Docker
//! ([`phpdocker`]), sessions ([`session`]) et interface ([`view`]). Voir docs/debugger.md.

pub mod check;
pub mod checkview;
pub mod dap;
pub mod firewall;
pub mod launch;
pub mod phpdocker;
pub mod session;
pub mod view;
pub mod xdebugver;

use std::path::{Path, PathBuf};

/// Un point d'arrêt, rangé avec la session du projet.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Breakpoint {
    pub path: PathBuf,
    /// Ligne, comptée depuis 0.
    pub line: usize,
    /// Le texte de la ligne (sans les blancs autour), pour la retrouver si le fichier a bougé.
    pub text: String,
    /// Condition (« $i > 3 ») ; vide : aucune.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub condition: String,
    /// Point de trace : ce message est écrit au lieu de s'arrêter (« x = {x} »).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub log: String,
    pub disabled: bool,
}

/// Les fichiers où un point d'arrêt a un sens (ceux d'un adaptateur connu).
pub fn debuggable(path: &Path) -> bool {
    launch::lang_of(path).is_some()
}

/// Pose ou retire le point d'arrêt de la ligne.
pub fn toggle(list: &mut Vec<Breakpoint>, path: &Path, line: usize, text: &str) {
    if let Some(i) = list.iter().position(|b| b.path == path && b.line == line) {
        list.remove(i);
    } else {
        list.push(Breakpoint { path: path.to_path_buf(), line, text: text.trim().to_string(), ..Default::default() });
    }
}

/// Les points d'arrêt d'un fichier, remis sur leur ligne si le texte a bougé (comme les
/// signets) : `line_text(l)` donne le texte de la ligne l, `n` le nombre de lignes.
/// Vrai si l'un d'eux a changé de ligne.
pub fn relocate(list: &mut [Breakpoint], path: &Path, n: usize, line_text: impl Fn(usize) -> String) -> bool {
    let mut moved = false;
    for b in list.iter_mut().filter(|b| b.path == path) {
        if b.text.is_empty() || (b.line < n && line_text(b.line).trim() == b.text) {
            continue;
        }
        let found = (1..400).flat_map(|d| [b.line.checked_sub(d), Some(b.line + d)]).flatten().find(|&l| l < n && line_text(l).trim() == b.text);
        if let Some(l) = found {
            b.line = l;
            moved = true;
        } else if b.line >= n {
            b.line = n.saturating_sub(1);
            moved = true;
        }
    }
    moved
}

/// Un texte coupé à `n` caractères (« … » au bout).
pub fn short(s: &str, n: usize) -> String {
    let one = s.lines().next().unwrap_or("");
    if one.chars().count() <= n && one.len() == s.len() { s.to_string() } else { one.chars().take(n).collect::<String>() + "…" }
}

/// L'expression à évaluer sous la souris, comme IntelliJ : le nom survolé et ce qui le
/// précède par `.`, `->` ou `::` (`$this->total`, `obj.items`) ; pas un appel (`f(`), pas un
/// nombre ni un mot-clé. `col` : la colonne (en caractères) dans `line`. Rend les colonnes
/// de début et de fin.
pub fn hover_expr(line: &str, col: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let at = |i: usize| chars.get(i).is_some_and(|&c| word(c));
    let mut start = col;
    if !at(start) {
        if start > 0 && at(start - 1) {
            start -= 1;
        } else {
            return None;
        }
    }
    while start > 0 && at(start - 1) {
        start -= 1;
    }
    let mut end = start;
    while at(end) {
        end += 1;
    }
    if chars[start].is_ascii_digit() {
        return None;
    }
    let name: String = chars[start..end].iter().collect();
    const KEYWORDS: &[&str] = &[
        "if", "else", "elif", "for", "foreach", "while", "return", "function", "def", "fn", "let", "const", "var", "class", "new", "public", "private", "protected", "static", "use", "import", "from", "as", "in", "and", "or", "not", "true", "false", "null", "None", "True", "False", "echo", "pub", "mut", "match", "impl", "struct", "enum", "async", "await", "try", "catch", "except", "finally", "throw", "raise", "with", "yield", "lambda", "pass", "break", "continue", "elseif", "namespace", "extends", "implements", "interface", "trait", "typeof", "instanceof", "undefined",
    ];
    if KEYWORDS.contains(&name.as_str()) {
        return None;
    }
    // Un appel : on n'évalue pas (effets de bord).
    let mut k = end;
    while chars.get(k).is_some_and(|c| *c == ' ') {
        k += 1;
    }
    if chars.get(k) == Some(&'(') {
        return None;
    }
    // Le $ de PHP.
    if start > 0 && chars[start - 1] == '$' {
        start -= 1;
    }
    // Les membres qui précèdent : a.b, $a->b, A::$b.
    loop {
        let sep = if start >= 2 && chars[start - 2..start] == ['-', '>'] || start >= 2 && chars[start - 2..start] == [':', ':'] {
            2
        } else if start >= 1 && chars[start - 1] == '.' {
            1
        } else {
            break;
        };
        let mut a = start - sep;
        let b = a;
        // Un appel ou un index avant le point : on s'arrête (pas d'effet de bord).
        while a > 0 && at(a - 1) {
            a -= 1;
        }
        if a == b {
            break;
        }
        if a > 0 && chars[a - 1] == '$' {
            a -= 1;
        }
        if chars[a..b].iter().all(|c| c.is_ascii_digit()) {
            break;
        }
        start = a;
    }
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoints_toggle_and_follow_their_line() {
        let p = Path::new("/p/a.py");
        let mut list = Vec::new();
        toggle(&mut list, p, 2, "  x = 1  ");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].text, "x = 1");
        // Deux lignes insérées au-dessus : il suit.
        let lines = ["import os", "", "", "", "x = 1"];
        assert!(relocate(&mut list, p, lines.len(), |l| lines[l].to_string()));
        assert_eq!(list[0].line, 4);
        assert!(!relocate(&mut list, p, lines.len(), |l| lines[l].to_string()));
        toggle(&mut list, p, 4, "x = 1");
        assert!(list.is_empty());
    }

    #[test]
    fn the_hovered_expression_takes_its_receivers() {
        let e = |line: &str, col: usize| hover_expr(line, col).map(|(a, b)| line.chars().skip(a).take(b - a).collect::<String>());
        let php = "    $sum = $this->items->count + $total;";
        assert_eq!(e(php, php.find("items").unwrap() + 2).as_deref(), Some("$this->items"));
        assert_eq!(e(php, php.find("count").unwrap()).as_deref(), Some("$this->items->count"));
        assert_eq!(e(php, php.find("total").unwrap() + 4).as_deref(), Some("$total"));
        assert_eq!(e(php, php.find("$sum").unwrap()).as_deref(), None, "sur le $ lui-même : rien");
        assert_eq!(e(php, php.find("sum").unwrap()).as_deref(), Some("$sum"));
        let py = "    total = obj.attr.value + f(n)";
        assert_eq!(e(py, py.find("value").unwrap()).as_deref(), Some("obj.attr.value"));
        assert_eq!(e(py, py.find("obj").unwrap() + 1).as_deref(), Some("obj"));
        assert_eq!(e(py, py.find("f(").unwrap()), None, "un appel n'est pas évalué");
        assert_eq!(e(py, py.find("n)").unwrap()).as_deref(), Some("n"));
        assert_eq!(e("return 42", 8), None);
        assert_eq!(e("return x", 2), None);
        assert_eq!(e("A::$b", 4).as_deref(), Some("A::$b"));
        assert_eq!(short("abc", 5), "abc");
        assert_eq!(short("abcdef", 3), "abc…");
        assert_eq!(short("a\nb", 5), "a…");
    }

    #[test]
    fn breakpoints_survive_a_round_trip_in_the_session_file() {
        let b = Breakpoint { path: "/p/a.php".into(), line: 3, text: "echo 1;".into(), condition: "$i > 2".into(), ..Default::default() };
        let s = serde_json::to_string(&b).unwrap();
        assert!(!s.contains("\"log\""));
        assert_eq!(serde_json::from_str::<Breakpoint>(&s).unwrap(), b);
    }
}
