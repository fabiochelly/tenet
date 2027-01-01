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
//!
//! Un modèle d'un autre langage (un PHP qui sert à générer du PHP…) se déclare de même : ce
//! que signalent les analyseurs sur ses marqueurs est tu, le reste du fichier reste vérifié.
//!
//! ```json
//! "templates": [{ "files": "layout/*_tpl.php", "syntax": "__[A-Z_]+__" }]
//! ```
//!
//! `"checks": false` coupe tous les contrôles des fichiers de la règle (la coloration reste) ;
//! `"syntax": "none"` déclare un fichier sans marqueurs (tous ses contrôles, malgré une règle
//! plus large qui suit). La première règle qui vaut pour un fichier l'emporte. Le clic droit
//! sur un fichier écrit ces règles (voir [`set_checks`]).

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
    #[serde(default = "yes")]
    checks: bool,
}

fn yes() -> bool {
    true
}

/// Une règle lue : ses fichiers, la syntaxe de leurs marqueurs (aucune : contrôles coupés
/// seulement), et si les contrôles y restent.
struct Parsed {
    files: regex::Regex,
    syntax: Option<Arc<Syntax>>,
    checks: bool,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct File {
    templates: Vec<Rule>,
}

type Rules = Arc<Vec<Parsed>>;

/// Les règles des projets lues dans `.tenet/inspections.json`.
static RULES: crate::offdisk::Cache<PathBuf, Rules> = crate::offdisk::Cache::new(|root| read_rules(root));

/// Le projet d'un dossier : son parent le plus proche qui a un `.tenet/inspections.json`.
static PROJECTS: crate::offdisk::Cache<PathBuf, Option<PathBuf>> = crate::offdisk::Cache::new(|dir| dir.ancestors().find(|a| crate::diagfilter::project_file(a).is_file()).map(Path::to_path_buf));

fn rules(root: &Path) -> Rules {
    RULES.get(&root.to_path_buf())
}

fn project_of(path: &Path) -> Option<PathBuf> {
    PROJECTS.get(&path.parent()?.to_path_buf())
}

/// Les règles qui touchent `path` sont-elles lues ? Sinon elles le seront sur un autre fil, et
/// une image suivra : à demander sur le fil de l'interface avant [`syntax_for`] ou [`has_rule`].
pub fn known(ctx: Option<&egui::Context>, root: &Path, path: &Path) -> bool {
    let project = match path.parent() {
        Some(dir) => PROJECTS.peek(&dir.to_path_buf(), ctx),
        None => Some(None),
    };
    let rules = RULES.peek(&root.to_path_buf(), ctx).is_some();
    rules && project.is_some_and(|p| p.is_none_or(|p| RULES.peek(&p, ctx).is_some()))
}

/// `.tenet/inspections.json` a changé : tout sera relu.
pub fn forget() {
    RULES.forget();
    PROJECTS.forget();
}

fn read_rules(root: &Path) -> Rules {
    let file = crate::diagfilter::project_file(root);
    let parsed: File = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let list: Vec<Parsed> = parsed
        .templates
        .iter()
        .filter_map(|r| {
            if r.syntax.trim().eq_ignore_ascii_case("none") {
                return Some(Parsed { files: glob(&r.files)?, syntax: None, checks: r.checks });
            }
            let syntax = Syntax::parse(&r.syntax).map(Arc::new);
            // Une syntaxe illisible ne compte que si la règle coupe les contrôles.
            (syntax.is_some() || !r.checks).then_some(())?;
            Some(Parsed { files: glob(&r.files)?, syntax: if r.syntax.trim().is_empty() && !r.checks { None } else { syntax }, checks: r.checks })
        })
        .collect();
    Arc::new(list)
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
    rules(root).iter().find(|r| r.files.is_match(&rel)).and_then(|r| r.syntax.clone())
}

/// Les contrôles d'un fichier, tels que le clic droit les propose.
#[derive(Clone, Debug, PartialEq)]
pub enum Checks {
    /// Tous (aucune règle, ou une règle sans marqueurs).
    All,
    /// Tous, sauf ce qui tombe sur les marqueurs de cette syntaxe.
    Markers(String),
    /// Aucun : la coloration seule.
    Off,
}

/// Les contrôles de `path` (la première règle qui vaut pour lui).
pub fn checks_of(root: &Path, path: &Path) -> Checks {
    let Ok(rel) = path.strip_prefix(root) else { return Checks::All };
    let rel = rel.to_string_lossy().replace('\\', "/");
    let file: File = std::fs::read_to_string(crate::diagfilter::project_file(root)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    match file.templates.iter().find(|r| glob(&r.files).is_some_and(|g| g.is_match(&rel))) {
        Some(r) if !r.checks => Checks::Off,
        Some(r) if !r.syntax.trim().eq_ignore_ascii_case("none") && Syntax::parse(&r.syntax).is_some() => Checks::Markers(if r.syntax.trim().is_empty() { "braces".into() } else { r.syntax.clone() }),
        _ => Checks::All,
    }
}

/// La syntaxe des marqueurs que `text` semble utiliser, et comment la nommer dans le menu.
pub fn guess_syntax(text: &str) -> Option<(String, String)> {
    static UPPER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"__[A-Z][A-Z0-9_]*__").unwrap());
    static BRACES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"\{[A-Za-z_][A-Za-z0-9_.]*\}").unwrap());
    // Les constantes magiques de PHP ne sont pas des marqueurs.
    let magic = ["__LINE__", "__FILE__", "__DIR__", "__FUNCTION__", "__CLASS__", "__TRAIT__", "__METHOD__", "__NAMESPACE__", "__PROPERTY__", "__COMPILER_HALT_OFFSET__"];
    if UPPER.find_iter(text).any(|m| !magic.contains(&m.as_str())) {
        return Some((r"__[A-Z][A-Z0-9_]*__".into(), "__NOM__".into()));
    }
    if text.contains("{{") && text.contains("}}") {
        return Some(("mustache".into(), "{{…}}".into()));
    }
    if text.contains("{%") {
        return Some(("jinja".into(), "{% … %}".into()));
    }
    BRACES.is_match(text).then(|| ("braces".into(), "{nom}".into()))
}

/// Écrit dans `.tenet/inspections.json` les contrôles de `path` : une règle pour ce fichier
/// seul, en tête de la liste (elle l'emporte sur les motifs plus larges) ; les autres clés et
/// règles restent.
pub fn set_checks(root: &Path, path: &Path, checks: &Checks) -> Result<(), String> {
    let rel = path.strip_prefix(root).map_err(|_| tr!("Hors du projet : {}", path.display()))?.to_string_lossy().replace('\\', "/");
    let file = crate::diagfilter::project_file(root);
    let mut doc: serde_json::Value = match std::fs::read_to_string(&file) {
        Ok(t) if !t.trim().is_empty() => serde_json::from_str(&t).map_err(|e| tr!("{} illisible : {}", file.display(), e))?,
        _ => serde_json::json!({}),
    };
    let obj = doc.as_object_mut().ok_or_else(|| tr!("{} : un objet JSON est attendu", file.display()))?;
    let list = obj.entry("templates").or_insert_with(|| serde_json::json!([]));
    let arr = list.as_array_mut().ok_or_else(|| tr!("{} : « templates » doit être une liste", file.display()))?;
    arr.retain(|r| r.get("files").and_then(|f| f.as_str()) != Some(rel.as_str()));
    // Une règle plus large vaut-elle encore pour lui ?
    let wider = arr.iter().filter_map(|r| r.get("files")?.as_str()).any(|f| glob(f).is_some_and(|g| g.is_match(&rel)));
    let rule = match checks {
        Checks::All if wider => Some(serde_json::json!({ "files": rel, "syntax": "none" })),
        Checks::All => None,
        Checks::Markers(s) => Some(serde_json::json!({ "files": rel, "syntax": s })),
        Checks::Off => Some(serde_json::json!({ "files": rel, "checks": false })),
    };
    if let Some(r) = rule {
        arr.insert(0, r);
    }
    if arr.is_empty() {
        obj.remove("templates");
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())? + "\n";
    std::fs::write(&file, text).map_err(|e| tr!("{} : {}", file.display(), e))
}

/// Ce qui est tu dans `path` (voir [`crate::suppress::Scopes`]) : tout le fichier si une règle
/// y coupe les contrôles ; sinon, pour un modèle qui n'est pas du HTML, chacun de ses marqueurs.
/// Le projet est le dossier parent le plus proche qui a un `.tenet/inspections.json`.
/// Le projet du fichier déclare-t-il une règle qui le couvre (voir [`quiet`]) ?
pub fn has_rule(path: &Path) -> bool {
    let Some(root) = project_of(path) else {
        return false;
    };
    let Ok(rel) = path.strip_prefix(&root) else { return false };
    let rel = rel.to_string_lossy().replace('\\', "/");
    rules(&root).iter().any(|r| r.files.is_match(&rel))
}

pub fn quiet(path: &Path, text: &str) -> crate::suppress::Scopes {
    let Some(root) = project_of(path) else {
        return Vec::new();
    };
    let Ok(rel) = path.strip_prefix(&root) else { return Vec::new() };
    let rel = rel.to_string_lossy().replace('\\', "/");
    let rules = rules(&root);
    let Some(rule) = rules.iter().find(|r| r.files.is_match(&rel)) else { return Vec::new() };
    let all = || vec!["all".to_string()];
    if !rule.checks {
        return vec![(0, usize::MAX, Some((0, usize::MAX)), all())];
    }
    // Les gabarits HTML ont leurs propres vérifications (blocs, validateur sur le texte
    // neutralisé) : leurs marqueurs n'ont rien à taire.
    if matches!(tenet_core::Language::from_path(path), tenet_core::Language::Html) {
        return Vec::new();
    }
    let Some(syntax) = rule.syntax.clone() else { return Vec::new() };
    let lines = Lines::new(text);
    htmltpl::markers(text, &syntax)
        .iter()
        .map(|m| {
            let (line, col) = lines.line_col(m.range.start);
            let (end_line, end_col) = lines.line_col(m.range.end);
            // Sur plusieurs lignes : chacune entière.
            if end_line == line { (line, line, Some((col, end_col)), all()) } else { (line, end_line, Some((0, usize::MAX)), all()) }
        })
        .collect()
}

/// Les débuts de ligne d'un texte, relevés une fois : la ligne et la colonne de chaque
/// marqueur s'y lisent par dichotomie. Les recompter depuis le début du texte pour chacun
/// coûtait le carré de la taille d'un gros gabarit (17 s sur le fil de l'interface pour
/// 800 Ko et 44 000 marqueurs).
struct Lines<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn new(text: &'a str) -> Self {
        Lines { text, starts: std::iter::once(0).chain(memchr::memchr_iter(b'\n', text.as_bytes()).map(|i| i + 1)).collect() }
    }

    /// (ligne, colonne en caractères) d'un octet.
    fn line_col(&self, at: usize) -> (usize, usize) {
        let at = at.min(self.text.len());
        let line = self.starts.partition_point(|&s| s <= at) - 1;
        (line, self.text[self.starts[line]..at].chars().count())
    }

    fn related(&self, r: &Range<usize>, label: String) -> Related {
        let (line, col) = self.line_col(r.start);
        let (end_line, end_col) = self.line_col(r.end);
        Related { path: None, line, col, end_line, end_col, label }
    }
}

/// Les fautes du gabarit `text`, en diagnostics.
pub fn diagnostics(text: &str, syntax: &Syntax) -> Vec<Diagnostic> {
    let lines = Lines::new(text);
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
            let (line, col) = lines.line_col(p.range.start);
            let (end_line, end_col) = lines.line_col(p.range.end);
            let related = p.related.as_ref().filter(|_| !label.is_empty()).map(|r| vec![lines.related(r, label.clone())]).unwrap_or_default();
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

    /// Un modèle PHP : ce qui tombe sur un marqueur est tu (même une erreur de syntaxe), le
    /// reste du fichier reste vérifié ; une règle `"checks": false` tait tout le fichier.
    #[test]
    fn markers_of_a_php_template_are_quiet() {
        let dir = std::env::temp_dir().join(format!("tenet-tplphp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".tenet")).unwrap();
        std::fs::create_dir_all(dir.join("layout")).unwrap();
        std::fs::write(
            dir.join(".tenet/inspections.json"),
            r#"{ "templates": [{ "files": "layout/*_tpl.php", "syntax": "__[A-Z_]+__" }, { "files": "gen/*.php", "checks": false }] }"#,
        )
        .unwrap();
        let text = "<?php\nclass customtable__ID__ extends form {\n    function f() { return g(__ID__) + $x; }\n}\n";
        let path = dir.join("layout/customtable_tpl.php");
        let diag = |line: usize, col: usize, end_col: usize, message: &str, severity: Severity| Diagnostic { line, col, end_line: line, end_col, severity, message: message.into(), source: "Mago", related: Vec::new() };
        let list = vec![
            diag(2, 28, 34, "Constante `__ID__` non définie [non-existent-constant]", Severity::Error),
            diag(2, 38, 40, "Variable `$x` non définie [undefined-variable]", Severity::Warning),
            diag(1, 17, 23, "Erreur de syntaxe [syntax]", Severity::Error),
            diag(3, 0, 1, "Erreur de syntaxe [syntax]", Severity::Error),
        ];
        let scopes = crate::suppress::scopes_of_file(&path, text, tenet_core::Language::Php);
        let kept: Vec<String> = crate::suppress::filter_with(&scopes, list.clone(), &[]).into_iter().map(|d| d.message).collect();
        assert_eq!(kept, vec!["Variable `$x` non définie [undefined-variable]".to_string(), "Erreur de syntaxe [syntax]".to_string()]);
        // Hors de la règle : tout reste.
        let other = crate::suppress::scopes_of_file(&dir.join("classes/a.php"), text, tenet_core::Language::Php);
        assert_eq!(crate::suppress::filter_with(&other, list.clone(), &[]).len(), 4);
        // Contrôles coupés : rien, syntaxe comprise.
        let off = crate::suppress::scopes_of_file(&dir.join("gen/a.php"), text, tenet_core::Language::Php);
        assert!(crate::suppress::filter_with(&off, list, &[]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Le clic droit écrit une règle pour le fichier seul, en tête, sans toucher aux autres ;
    /// « tous les contrôles » sous un motif plus large écrit une exception.
    #[test]
    fn checks_written_for_one_file() {
        let dir = std::env::temp_dir().join(format!("tenet-checks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".tenet")).unwrap();
        std::fs::write(dir.join(".tenet/inspections.json"), r#"{ "diagnostics_level": "all", "templates": [{ "files": "layout/**/*.htm", "syntax": "braces" }] }"#).unwrap();
        let tpl = dir.join("layout/a_tpl.php");
        assert_eq!(checks_of(&dir, &tpl), Checks::All);
        set_checks(&dir, &tpl, &Checks::Markers("__[A-Z]+__".into())).unwrap();
        assert_eq!(checks_of(&dir, &tpl), Checks::Markers("__[A-Z]+__".into()));
        set_checks(&dir, &tpl, &Checks::Off).unwrap();
        assert_eq!(checks_of(&dir, &tpl), Checks::Off);
        set_checks(&dir, &tpl, &Checks::All).unwrap();
        assert_eq!(checks_of(&dir, &tpl), Checks::All);
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join(".tenet/inspections.json")).unwrap()).unwrap();
        assert_eq!(v["diagnostics_level"], "all");
        assert_eq!(v["templates"].as_array().unwrap().len(), 1);
        // Sous un motif qui coupe tout : une exception pour ce fichier.
        std::fs::write(dir.join(".tenet/inspections.json"), r#"{ "templates": [{ "files": "layout/*.php", "checks": false }] }"#).unwrap();
        assert_eq!(checks_of(&dir, &tpl), Checks::Off);
        set_checks(&dir, &tpl, &Checks::All).unwrap();
        assert_eq!(checks_of(&dir, &tpl), Checks::All);
        assert_eq!(checks_of(&dir, &dir.join("layout/b.php")), Checks::Off);
        assert!(quiet(&tpl, "<?php\n").is_empty());
        assert_eq!(quiet(&dir.join("layout/b.php"), "<?php\n").len(), 1);
        // Les marqueurs devinés.
        assert_eq!(guess_syntax("class t__ID__ {}").map(|g| g.1), Some("__NOM__".into()));
        assert_eq!(guess_syntax("echo __DIR__;"), None);
        assert_eq!(guess_syntax("<p>{{ name }}</p>").map(|g| g.0), Some("mustache".into()));
        let _ = std::fs::remove_dir_all(&dir);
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
