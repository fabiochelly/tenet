//! Failles JavaScript devinables dans le texte, en plus d'oxlint (qui garde `eval`,
//! `new Function`, `setTimeout('…')` et les liens `javascript:`) :
//!
//! - `dom-xss` : une donnée de l'adresse de la page (`location.search`, `location.hash`,
//!   `URLSearchParams`, `document.referrer`, `window.name` ; pas `location.href`, qui sert
//!   surtout à fabriquer des liens) écrite comme du HTML (`innerHTML`, `outerHTML`,
//!   `insertAdjacentHTML`, `document.write`, `.html()` de jQuery), directement ou par une
//!   variable déclarée dans les 40 lignes qui précèdent ;
//! - `message-origin` : un écouteur `message` de la fenêtre qui ne regarde jamais
//!   `event.origin` : n'importe quel site qui ouvre la page peut lui envoyer des ordres.
//!
//! Lu ligne à ligne, sans arbre : dans le doute (une fonction de nettoyage, un écouteur passé
//! par son nom), rien.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::editor::{Diagnostic, Severity};
use crate::i18n::tr;

static SOURCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"location\.(?:hash|search)\b|document\.referrer\b|window\.name\b|\bURLSearchParams\b|\.searchParams\b").unwrap());
static DECL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\b(?:const|let|var)\s+|^\s*|[;{]\s*)([A-Za-z_$][\w$]*)\s*=\s*([^=;\n][^;\n]*)").unwrap());
static SINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.(?:innerHTML|outerHTML)\s*\+?=\s*([^;\n]*)|\.insertAdjacentHTML\s*\(\s*[^,]+,\s*([^;\n]*)|\bdocument\.write(?:ln)?\s*\(([^;\n]*)|\.html\s*\(([^;\n)][^;\n]*)").unwrap());
static LISTENER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:\bwindow\.|^|[^.\w$])(?:addEventListener\s*\(\s*['"]message['"]\s*,|onmessage\s*=)"#).unwrap());
/// Un écouteur passé par son nom (`addEventListener('message', onMessage)`).
static NAMED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*[A-Za-z_$][\w$.]*\s*[),;]").unwrap());
static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)(?:^|\s)//.*$|/\*[\s\S]*?\*/").unwrap());
static SOURCE_CHECK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.source\s*[!=]==?|[!=]==?\s*[\w$.]*\.source\b").unwrap());
static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"'(?:[^'\\]|\\.)*'|"(?:[^"\\]|\\.)*""#).unwrap());

/// Une fonction de nettoyage ou une écriture en texte : la valeur n'est plus du HTML dangereux.
fn sanitized(expr: &str) -> bool {
    let low = expr.to_ascii_lowercase();
    ["escape", "encodeuri", "dompurify", "sanitize", "textcontent", "htmlspecialchars", "esc(", "parseint", "number("].iter().any(|s| low.contains(s))
}

fn mentions(expr: &str, vars: &HashSet<String>) -> bool {
    // Les chaînes écrites en clair ne portent rien.
    let bare = QUOTED.replace_all(expr, "''");
    SOURCE.is_match(&bare)
        || bare.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).any(|w| vars.contains(w))
}

fn pos(text: &str, byte: usize) -> (usize, usize) {
    let before = &text[..byte];
    let line = before.matches('\n').count();
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count());
    (line, col)
}

fn diag(text: &str, at: usize, len: usize, message: String) -> Diagnostic {
    let (line, col) = pos(text, at);
    Diagnostic { line, col, end_line: line, end_col: col + len.max(1), severity: Severity::Warning, message, source: crate::inspect::SOURCE, related: Vec::new() }
}

pub fn check(text: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    // Un fichier minifié : ni lignes, ni noms lisibles.
    if text.lines().any(|l| l.len() > 2000) {
        return out;
    }
    if SOURCE.is_match(text) {
        let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
        for c in SINK.captures_iter(text) {
            let Some(rhs) = (1..=4).find_map(|i| c.get(i)) else { continue };
            let m = c.get(0).unwrap();
            if sanitized(rhs.as_str()) {
                continue;
            }
            // Les variables qui portent une donnée de l'adresse, dans les 40 lignes qui
            // précèdent : un même nom (`html`, `code`) sert ailleurs à tout autre chose.
            // Trois passes : `p = new URLSearchParams(location.search)`, puis `q = p.get('q')`,
            // puis `html = '<b>' + q`.
            let line = starts.partition_point(|&s| s <= m.start()) - 1;
            let window = &text[starts[line.saturating_sub(40)]..m.start()];
            let mut vars: HashSet<String> = HashSet::new();
            if SOURCE.is_match(window) {
                for _ in 0..3 {
                    for d in DECL.captures_iter(window) {
                        let r = &d[2];
                        if !sanitized(r) && mentions(r, &vars) {
                            vars.insert(d[1].to_string());
                        }
                    }
                }
            }
            if mentions(rhs.as_str(), &vars) {
                out.push(diag(text, m.start(), m.len(), format!("{} [dom-xss]", tr!("Donnée de l'adresse de la page écrite comme du HTML (`{}`) : un lien piégé injecte du script ; textContent ou un échappement", rhs.as_str().trim()))));
            }
        }
    }
    // Les écouteurs `message` de la fenêtre (pas ceux d'un worker, qui ne parle qu'à sa page).
    // Les deux formes d'écouteur contiennent le mot `message` : sans lui, rien à chercher.
    let worker = text.contains("importScripts(") || text.contains("self.postMessage(") || text.contains("self.addEventListener(");
    if !worker && text.contains("message") {
        for m in LISTENER.find_iter(text) {
            // Le corps de l'écouteur : du premier `{` à l'accolade qui le ferme ; un écouteur
            // passé par son nom n'est pas lu.
            let rest = &text[m.end()..];
            let head = rest.find('{');
            let Some(h) = head.filter(|_| !NAMED.is_match(rest)) else { continue };
            let mut depth = 0usize;
            let mut end = rest.len();
            for (i, ch) in rest[h..].char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = h + i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            // `event.origin` lu, ou l'expéditeur comparé (`e.source !== window`) : un autre site
            // n'a pas la même fenêtre, ses messages sont écartés.
            let body = COMMENT.replace_all(&rest[h..end], "");
            if !body.contains("origin") && !SOURCE_CHECK.is_match(&body) {
                let start = m.start() + m.as_str().find(|c: char| c.is_alphabetic()).unwrap_or(0);
                out.push(diag(text, start, m.end() - start, format!("{} [message-origin]", crate::i18n::t("Écouteur « message » sans contrôle de `event.origin` : n'importe quel site qui ouvre cette page peut lui envoyer des ordres"))));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    fn codes(src: &str) -> Vec<(usize, String)> {
        super::check(src).into_iter().map(|d| (d.line, d.message.rsplit('[').next().unwrap_or("").trim_end_matches(']').to_string())).collect()
    }

    #[test]
    fn dom_xss_from_the_address() {
        let src = "const p = new URLSearchParams(location.search);
const q = p.get('q');
el.innerHTML = '<b>' + q + '</b>';
el.textContent = q;
el.innerHTML = escapeHtml(q);
$('#x').html(location.hash.slice(1));
el.innerHTML = '<b>location.hash</b>';
const n = parseInt(p.get('n'));
el.innerHTML = 'n=' + n;
other.innerHTML = data.html;
";
        assert_eq!(codes(src), vec![(2, "dom-xss".to_string()), (5, "dom-xss".to_string())]);
    }

    #[test]
    fn message_listener_without_origin() {
        let src = "window.addEventListener('message', (e) => {
  run(e.data.cmd);
});
window.addEventListener('message', (e) => { // pas d'origin ici
  run(e.data);
});
window.addEventListener('message', function (e) {
  if (e.origin !== 'https://crm.example') return;
  run(e.data);
});
window.addEventListener('message', (e) => {
  if (e.source !== window) return;
  run(e.data);
});
window.addEventListener('message', (e) => { if (frame.contentWindow === e.source) run(e.data); });
window.addEventListener('message', (e) => { log(e.source); run(e.data); });
window.addEventListener('message', onMessage);
worker.onmessage = (e) => { show(e.data); };
";
        assert_eq!(codes(src), vec![(0, "message-origin".to_string()), (3, "message-origin".to_string()), (15, "message-origin".to_string())]);
    }

    #[test]
    fn workers_are_left_alone() {
        assert!(codes("self.addEventListener('message', (e) => { postMessage(e.data * 2); });\naddEventListener('message', (e) => { go(e.data); });").is_empty());
    }
}
