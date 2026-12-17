//! Les pages modèles (gabarits) du projet : quels fichiers en sont, avec quelle syntaxe, et
//! leurs fautes en diagnostics.
//!
//! Déclarés dans `.tenet/inspections.json` :
//!
//! ```json
//! "templates": [{ "files": "layout/**/*.htm", "syntax": "braces" }]
//! ```
//!
//! `syntax` : `braces` (`{cle}`, `{bloc}…{/bloc}`), `mustache`, `jinja` (Twig…), ou une
//! expression régulière des marqueurs (voir [`tenet_core::htmltpl::Syntax`]). Le validateur HTML
//! lit ces fichiers marqueurs neutralisés ; leurs blocs sont vérifiés pendant la frappe.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use tenet_core::htmltpl::{self, Syntax};

use crate::editor::{Diagnostic, Related, Severity};
use crate::i18n::tr;

/// La source des diagnostics des gabarits.
pub const SOURCE: &str = "Template";

#[derive(serde::Deserialize)]
struct Rule {
    files: String,
    #[serde(default)]
    syntax: String,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct File {
    templates: Vec<Rule>,
}

type Rules = Arc<Vec<(regex::Regex, Arc<Syntax>)>>;

/// Les règles d'un projet, relues quand `.tenet/inspections.json` change.
fn rules(root: &Path) -> Rules {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Option<SystemTime>, Rules)>>> = OnceLock::new();
    let file = crate::diagfilter::project_file(root);
    let stamp = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, r)) = cache.get(root)
        && *s == stamp
    {
        return r.clone();
    }
    let parsed: File = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let list: Vec<(regex::Regex, Arc<Syntax>)> = parsed.templates.iter().filter_map(|r| Some((glob(&r.files)?, Arc::new(Syntax::parse(&r.syntax)?)))).collect();
    let r: Rules = Arc::new(list);
    cache.insert(root.to_path_buf(), (stamp, r.clone()));
    r
}

/// Un motif de fichiers (`layout/**/*.htm`, `*.tpl`, `emails/*`) en expression régulière sur
/// le chemin relatif (séparateurs `/`). Sans `/`, il vaut dans tout dossier.
fn glob(g: &str) -> Option<regex::Regex> {
    let g = g.trim().trim_start_matches("./");
    let mut re = String::from(if g.contains('/') { "^" } else { "^(?:.*/)?" });
    let mut chars = g.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                if chars.peek() == Some(&'/') {
                    chars.next();
                    re.push_str("(?:.*/)?");
                } else {
                    re.push_str(".*");
                }
            }
            '*' => re.push_str("[^/]*"),
            '?' => re.push_str("[^/]"),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    re.push('$');
    regex::Regex::new(&re).ok()
}

/// La syntaxe des marqueurs de `path` s'il est déclaré comme gabarit.
pub fn syntax_for(root: &Path, path: &Path) -> Option<Arc<Syntax>> {
    let rel = path.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
    rules(root).iter().find(|(re, _)| re.is_match(&rel)).map(|(_, s)| s.clone())
}

/// (ligne, colonne en caractères) d'un octet.
fn line_col(text: &str, at: usize) -> (usize, usize) {
    let at = at.min(text.len());
    let before = &text[..at];
    let line = before.matches('\n').count();
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    (line, text[start..at].chars().count())
}

fn related(text: &str, r: &Range<usize>, label: String) -> Related {
    let (line, col) = line_col(text, r.start);
    let (end_line, end_col) = line_col(text, r.end);
    Related { path: None, line, col, end_line, end_col, label }
}

/// Les fautes du gabarit `text`, en diagnostics.
pub fn diagnostics(text: &str, syntax: &Syntax) -> Vec<Diagnostic> {
    htmltpl::analyze(text, syntax)
        .problems
        .into_iter()
        .map(|p| {
            let a = |i: usize| p.args.get(i).cloned().unwrap_or_default();
            let (severity, message, label) = match p.code {
                "template-stray-close" => (Severity::Error, tr!("`{}` ne ferme aucun bloc : le moteur le laisse tel quel dans la page", a(0)), String::new()),
                "template-crossed-close" => {
                    let open = format!("{{{}}}", a(1));
                    (Severity::Error, tr!("`{}` ne ferme pas `{}` : un autre bloc s'est fermé entre les deux, `{}` devient une simple valeur et `{}` sort tel quel dans la page", a(0), open, open, a(0)), tr!("`{}`, lu comme une valeur", open))
                }
                "template-crossed" => (Severity::Error, tr!("Bloc `{}` croisé avec `{}` : il doit se fermer avant lui", a(0), a(1)), tr!("Fermeture de `{}`", a(1))),
                "template-unclosed" => (Severity::Error, tr!("Bloc `{}` jamais fermé", a(0)), String::new()),
                _ => {
                    let (block, tag) = (a(0), a(1));
                    let message = if a(2) == "open" {
                        tr!("Le bloc `{}` ouvre <{}> sans le fermer : selon les données, le bloc disparaît ou se répète, et la page sort mal imbriquée", block, tag)
                    } else {
                        tr!("Le bloc `{}` ferme </{}>, ouvert hors de lui : selon les données, le bloc disparaît ou se répète, et la page sort mal imbriquée", block, tag)
                    };
                    (Severity::Warning, message, tr!("Début du bloc `{}`", block))
                }
            };
            let (line, col) = line_col(text, p.range.start);
            let (end_line, end_col) = line_col(text, p.range.end);
            let related = p.related.as_ref().filter(|_| !label.is_empty()).map(|r| vec![related(text, r, label.clone())]).unwrap_or_default();
            Diagnostic { line, col, end_line, end_col, severity, message: format!("{message} [{}]", p.code), source: SOURCE, related }
        })
        .collect()
}

/// Les constats de html-validate sur un gabarit : un `id` répété dans deux blocs différents
/// (deux variantes, deux sections du fichier, dont une seule sort) n'est pas un doublon.
pub fn refine(root: &Path, path: &Path, text: &str, list: &mut Vec<Diagnostic>) {
    let Some(syntax) = syntax_for(root, path) else { return };
    let markers = htmltpl::markers(text, &syntax);
    let line_starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let offset = |line: usize, col: usize| {
        let start = line_starts.get(line).copied().unwrap_or(text.len());
        start + text[start..].chars().take(col).map(char::len_utf8).sum::<usize>()
    };
    list.retain(|d| {
        if !d.message.ends_with("[no-dup-id]") {
            return true;
        }
        let Some(id) = d.message.split('"').nth(1) else { return true };
        let at = offset(d.line, d.col);
        let here = htmltpl::enclosing(&markers, at);
        let Ok(re) = regex::Regex::new(&format!(r#"\bid\s*=\s*["']?{}(?:["'\s>/]|$)"#, regex::escape(id))) else { return true };
        // Une autre occurrence (pas celle signalée) dans les mêmes blocs : un vrai doublon.
        re.find_iter(text).filter(|m| !(m.start()..m.end()).contains(&at)).any(|m| htmltpl::enclosing(&markers, m.start()) == here)
    });
}

/// Le texte que lit le validateur HTML : les marqueurs neutralisés si `path` est un gabarit.
pub fn masked(root: &Path, path: &Path, text: &str) -> Option<String> {
    syntax_for(root, path).map(|s| htmltpl::analyze(text, &s).masked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        let m = |g: &str, p: &str| glob(g).unwrap().is_match(p);
        assert!(m("layout/**/*.htm", "layout/a.htm"));
        assert!(m("layout/**/*.htm", "layout/x/y/a.htm"));
        assert!(!m("layout/**/*.htm", "other/layout/a.htm"));
        assert!(!m("layout/*.htm", "layout/x/a.htm"));
        assert!(m("*.tpl", "deep/dir/a.tpl"));
        assert!(!m("*.tpl", "a.tpl.php"));
    }

    #[test]
    fn declared_files_and_messages() {
        let dir = std::env::temp_dir().join(format!("tenet-pagetpl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".tenet")).unwrap();
        std::fs::write(dir.join(".tenet/inspections.json"), r#"{ "templates": [{ "files": "layout/**/*.htm", "syntax": "braces" }] }"#).unwrap();
        assert!(syntax_for(&dir, &dir.join("layout/a.htm")).is_some());
        assert!(syntax_for(&dir, &dir.join("public/a.htm")).is_none());
        let d = diagnostics("<div>\n{rows}<p>{a}</p>{/rows}{/b}\n{x}<i>{y}</i>{/x}{/y}", &Syntax::Braces);
        assert_eq!(d.len(), 2);
        assert!(d[0].message.ends_with("[template-stray-close]") && d[0].line == 1, "{:?}", d[0]);
        assert!(d[1].message.ends_with("[template-crossed-close]") && d[1].line == 2);
        assert_eq!(d[1].related.len(), 1);
        assert_eq!((d[1].related[0].line, d[1].related[0].col), (2, 6));
        // Le même id dans deux blocs : écarté ; deux fois dans le même : gardé.
        std::fs::create_dir_all(dir.join("layout")).unwrap();
        let page = "{a}<div id=\"x\"></div>{/a}\n{b}<div id=\"x\"></div><p id=\"y\"></p><p id=\"y\"></p>{/b}";
        let dup = |line: usize, col: usize, id: &str| Diagnostic { line, col, end_line: line, end_col: col + 1, severity: Severity::Warning, message: format!("Duplicate ID \"{id}\" [no-dup-id]"), source: "html-validate", related: Vec::new() };
        let mut list = vec![dup(1, 12, "x"), dup(1, 43, "y")];
        refine(&dir, &dir.join("layout/p.htm"), page, &mut list);
        assert_eq!(list.len(), 1);
        assert!(list[0].message.contains("\"y\""));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
