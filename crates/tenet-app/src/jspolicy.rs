//! Les alertes d'oxlint et de typescript-language-server sur JavaScript et TypeScript
//! réduites à ce qui signale un vrai bug.
//!
//! Mesuré sur le JavaScript et le TypeScript de l'utilisateur (60 000 lignes : scripts d'un
//! CRM qui partagent l'espace global, une application Nuxt) et sur des bibliothèques mûres
//! (eslint, acorn, semver… 43 000 lignes), avec 434 bugs injectés un à un (variable, fonction
//! ou propriété mal tapée, import supprimé, argument en trop ou manquant, `=` au lieu de `===`,
//! `this` perdu, `await` oublié). Sans tri, le serveur TypeScript signalait 97 erreurs pour
//! 1 000 lignes du CRM (`checkJs` : le DOM vu comme `Element`, les globaux posés par le PHP ou
//! par des `<script>`) ; avec ces règles, moins d'une, pour 201 bugs attrapés sur 434 (40 avec
//! oxlint seul). Les globaux du projet (déclarations de premier niveau des scripts qui ne sont
//! pas des modules, `<script>` des pages PHP et HTML, bibliothèques chargées par `<script>`)
//! sont déclarés à oxlint : `no-undef` ne signale plus que les noms vraiment inconnus.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;

use crate::editor::{Diagnostic, Severity};

/// Règles d'oxlint retirées : aucun bug attrapé, du bruit sur les bibliothèques (tables
/// Unicode, échappements inutiles, style).
const OXLINT_OFF: &[&str] = &[
    "eslint(no-misleading-character-class)",
    "eslint(no-useless-escape)",
    "unicorn(no-new-array)",
    "unicorn(prefer-string-starts-ends-with)",
    "unicorn(no-useless-length-check)",
    "unicorn(no-empty-file)",
];

/// Codes de TypeScript retirés : suggestions de conversion, types implicites « mieux
/// déduits », fichiers de déclarations absents.
const TS_OFF: &[&str] = &["80001", "80002", "80004", "80005", "80006", "80007", "7016", "7043", "7044", "7045", "7046", "7047", "7048", "7049", "7050"];

/// Codes de TypeScript au premier plan, même en JavaScript : variable avant sa déclaration,
/// affectation à une fonction, à une constante ou à une importation, nombre d'arguments, `this`
/// implicite, déclaration en double, export introuvable.
const TS_SURE: &[&str] = &["2448", "2630", "2629", "2588", "2540", "2554", "2683", "2593", "2300", "2305", "2724"];

/// « Did you mean » : au premier plan si la suggestion est à une faute de frappe près.
const TS_DID_YOU_MEAN: &[&str] = &["2551", "2552", "2570"];

/// Codes de TypeScript discrets : non utilisé, peut-être non défini, types implicites,
/// `require` ou `process` sans les types de Node, réglage du projet.
const TS_WEAK: &[&str] = &["6133", "6196", "6198", "6138", "6385", "6387", "2568", "2454", "2591", "2580", "2582", "7006", "7031", "7005", "7034", "7053", "7018", "7019", "2792"];

/// Un fichier JavaScript (pas TypeScript).
pub fn is_js(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()), Some("js" | "mjs" | "cjs" | "jsx"))
}

/// Un module (ES ou CommonJS) : ses noms ne viennent pas de l'espace global partagé.
fn is_module(text: &str) -> bool {
    text.contains("require(") || text.contains("module.exports") || text.lines().any(|l| {
        let l = l.trim_start();
        l.starts_with("import ") || l.starts_with("import{") || l.starts_with("export ")
    })
}

/// Distance de Damerau-Levenshtein (transpositions voisines comprises).
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// `a` est une faute de frappe de `b` : une faute (deux au-delà de 5 lettres), pas une simple
/// différence de casse.
fn typo_of(a: &str, b: &str, max: usize) -> bool {
    !a.eq_ignore_ascii_case(b) && a.chars().count().abs_diff(b.chars().count()) <= max && distance(a, b) <= max
}

static IDENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z_$][\w$]*").unwrap());

/// Combien de fois `name` figure dans `text` comme nom (pas comme propriété après un point).
fn uses(text: &str, name: &str) -> usize {
    let b = text.as_bytes();
    text.match_indices(name)
        .filter(|&(i, _)| {
            let before = i.checked_sub(1).map(|j| b[j]);
            let after = b.get(i + name.len()).copied();
            !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c == b'.') && !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'$')
        })
        .count()
}

/// Un nom inconnu qui ressemble à une faute de frappe : employé une ou deux fois, voisin
/// d'un identifiant du fichier. Un nom employé partout est voulu (global fourni ailleurs).
fn looks_like_typo(name: &str, text: &str) -> bool {
    if name.len() < 4 || uses(text, name) > 2 {
        return false;
    }
    let max = if name.chars().count() > 5 { 2 } else { 1 };
    let ids: HashSet<&str> = IDENT.find_iter(text).map(|m| m.as_str()).collect();
    ids.iter().any(|i| *i != name && typo_of(name, i, max))
}

/// Les noms cités entre apostrophes droites, comme les cite oxlint et TypeScript.
fn quoted(s: &str) -> Vec<&str> {
    s.split('\'').skip(1).step_by(2).collect()
}

/// Le code d'un message (`… [eslint(no-undef)]`, `… [2551]`), sur sa première ligne.
fn code_of(message: &str) -> &str {
    let first = message.lines().next().unwrap_or("").trim_end();
    match first.strip_suffix(']').and_then(|f| f.rsplit_once('[')) {
        Some((_, c)) if !c.contains(' ') => c,
        _ => "",
    }
}

/// Les constats d'oxlint sur `text` (le fichier `path`) : règles bruyantes retirées ;
/// `no-undef` au premier plan dans un module ou sur une faute de frappe, discret sinon.
pub fn oxlint(list: &mut Vec<Diagnostic>, path: &Path, text: &str) {
    let js = is_js(path);
    list.retain(|d| {
        let code = code_of(&d.message);
        !OXLINT_OFF.contains(&code) && (js || code != "eslint(no-undef)")
    });
    // Un fichier minifié (bundle généré) : rien à y corriger à la main.
    if path.to_str().is_some_and(|p| p.ends_with(".min.js")) || crate::usagesearch::minified(text) {
        list.clear();
        return;
    }
    let module = is_module(text);
    let line_after = |d: &Diagnostic| text.lines().nth(d.line).and_then(|l| l.get(d.col..)).unwrap_or("");
    list.retain_mut(|d| {
        let code = code_of(&d.message);
        if code == "eslint(no-undef)" && d.severity >= Severity::Warning {
            let first = d.message.lines().next().unwrap_or("");
            let name = quoted(first).first().copied().unwrap_or("");
            // Un nom dont le code teste l'existence (`typeof define === 'function'`, en-tête
            // UMD) est un global facultatif voulu.
            let guarded = !name.is_empty() && Regex::new(&format!(r"\btypeof\s*\(?\s*{}\b", regex::escape(name))).is_ok_and(|r| r.is_match(text));
            d.severity = if !guarded && (module || looks_like_typo(name, text)) { Severity::Warning } else { Severity::Weak };
        } else if code == "eslint(no-cond-assign)" && d.severity >= Severity::Warning {
            // `while (m = re.exec(s))`, `if (el = list[i])`, `while (n = n.parentNode)` : on
            // garde la valeur calculée pour la tester, tournure voulue. Un nom ou une constante
            // seuls (`if (a = b)`, `if (x = 0)`) sont la faute de frappe de `==`.
            let rhs = line_after(d).strip_prefix('=').unwrap_or("").trim_start();
            if !COND_PLAIN.is_match(rhs) {
                d.severity = Severity::Weak;
            }
        } else if code == "unicorn(no-thenable)" {
            // `then: 1`, `"then": "…"` (table de mots-clés) : une valeur qui n'est pas une fonction
            // ne rend pas l'objet « thenable ».
            let after = line_after(d);
            let value = after.trim_start_matches(['"', '\'', '`']).strip_prefix("then").map(|v| v.trim_start_matches(['"', '\'', '`']).trim_start());
            if value.and_then(|v| v.strip_prefix(':')).is_some_and(|v| NOT_CALLABLE.is_match(v.trim_start())) {
                return false;
            }
        }
        true
    });
}

/// La valeur affectée dans une condition : un nom ou une constante seuls, puis la fin de la
/// condition.
static COND_PLAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^(?:[A-Za-z_$][\w$]*|\d[\w.]*|'[^']*'|"[^"]*"|`[^`]*`)\s*(?:\)|&&|\|\||;|$)"#).unwrap());
/// Une valeur littérale qu'on ne peut pas appeler.
static NOT_CALLABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^(?:-?\d|'|"|`|true\b|false\b|null\b|undefined\b|\[|\{)"#).unwrap());

/// Un paquet installé à côté du package.json le plus proche : sans node_modules, les types
/// des dépendances manquent et leurs erreurs sont des doutes.
fn has_node_modules(path: &Path) -> bool {
    let mut dir = path.parent();
    while let Some(d) = dir {
        if d.join("package.json").is_file() {
            return d.join("node_modules").is_dir();
        }
        dir = d.parent();
    }
    true
}

static CALLEE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^.\w$])([A-Za-z_$][\w$]*)\s*\(").unwrap());

/// En JavaScript, un mauvais nombre d'arguments n'est sûr que pour une fonction déclarée une
/// fois pour toutes (`function f`, `const f =`) : une méthode (`this._upload`, surchargée
/// ailleurs), une variable réaffectée (`let onUpdate = () => {}`) ou du code minifié
/// trompent l'inférence.
fn fixed_callee(text: &str, line: usize, col: usize) -> bool {
    let Some(l) = text.lines().nth(line) else { return false };
    if l.len() > 300 {
        return false;
    }
    let before: String = l.chars().take(col).collect();
    let Some(name) = CALLEE.captures_iter(&before).last().map(|c| c[1].to_string()) else { return false };
    let declared = |pat: &str| Regex::new(&format!(r"(?m)^\s*{pat}\b")).is_ok_and(|r| r.is_match(text));
    let n = regex::escape(&name);
    (declared(&format!(r"(?:async\s+)?function\s*{n}")) || declared(&format!(r"(?:export\s+)?const\s+{n}"))) && !declared(&format!(r"(?:let|var)\s+{n}"))
}

/// Les constats de typescript-language-server sur le fichier `path` (de texte `text`).
pub fn typescript(list: &mut Vec<Diagnostic>, path: &Path, text: &str) {
    let js = is_js(path);
    let modules = js || has_node_modules(path);
    let sure = if js { Severity::Warning } else { Severity::Error };
    list.retain_mut(|d| {
        let code = code_of(&d.message);
        let first = d.message.lines().next().unwrap_or("");
        // Syntaxe : telle quelle.
        if code.len() == 4 && code.starts_with('1') && code != "1345" {
            return true;
        }
        if TS_OFF.contains(&code) {
            return false;
        }
        let severity = if TS_WEAK.contains(&code) {
            Severity::Weak
        } else if code == "2554" && js && !fixed_callee(text, d.line, d.col) {
            Severity::Weak
        } else if TS_SURE.contains(&code) {
            sure
        } else if TS_DID_YOU_MEAN.contains(&code) {
            // `window` sert de sac à globaux posés ailleurs.
            let q = quoted(first);
            let near = q.len() >= 2 && typo_of(q[0], q[q.len() - 1], 1);
            if near && !first.contains("'Window & typeof globalThis'") { sure } else if js { Severity::Weak } else { d.severity }
        } else if code == "2307" {
            // Module introuvable : un chemin relatif est une faute ; un paquet, l'environnement.
            if quoted(first).first().is_some_and(|m| m.starts_with('.')) { sure } else { Severity::Weak }
        } else if js {
            // JavaScript : les autres erreurs sémantiques (propriété inconnue d'un `Element`,
            // nom fourni par le PHP, types déduits) sont des doutes trop nombreux : retirées.
            return d.severity < Severity::Warning;
        } else if !modules && d.severity >= Severity::Warning {
            Severity::Weak
        } else {
            d.severity
        };
        d.severity = severity;
        true
    });
}

/// Fichiers de configuration d'oxlint : le projet qui en a un garde ses règles.
fn has_oxlint_config(root: &Path) -> bool {
    [".oxlintrc.json", ".oxlintrc.jsonc", "oxlint.config.json", "oxlint.config.ts", "oxlint.config.js", "oxlint.config.mjs"].iter().any(|f| root.join(f).is_file())
}

static TOP_LEVEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)|^(?:var|let|const|class)\s+([A-Za-z_$][\w$]*)|^window\.([A-Za-z_$][\w$]*)\s*=|^([A-Za-z_$][\w$]*)\s*=[^=]").unwrap()
});
static ON_GLOBAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:window|self|globalThis|global|root|[a-zA-Z])\.([A-Za-z_$][\w$]{2,})\s*=[^=]").unwrap());
static IN_PAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:function\s+|\b(?:var|let|const)\s+|window\.)([A-Za-z_$][\w$]*)").unwrap());

/// Les globaux d'un projet : déclarations de premier niveau de ses scripts qui ne sont pas
/// des modules, propriétés posées sur l'objet global par ses bibliothèques, noms de ses
/// fichiers .js (`dayjs`), noms déclarés dans les `<script>` de ses pages PHP et HTML.
fn project_globals(root: &Path) -> Vec<String> {
    let mut out: HashSet<String> = HashSet::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(true)
        .git_ignore(false)
        .filter_entry(|e| !matches!(e.file_name().to_str(), Some("node_modules" | "vendor" | ".git" | "target")))
        .build();
    for entry in walker.flatten().take(20_000) {
        let p = entry.path();
        let Some(ext) = p.extension().and_then(|e| e.to_str()) else { continue };
        if !matches!(ext, "js" | "php" | "html" | "htm" | "phtml") || entry.metadata().is_ok_and(|m| m.len() > 4_000_000) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(p) else { continue };
        if ext == "js" {
            if let Some(stem) = p.file_name().and_then(|n| n.to_str()).and_then(|n| n.split('.').next()) {
                out.insert(stem.replace('-', "_"));
            }
            for c in ON_GLOBAL.captures_iter(&text) {
                out.insert(c[1].to_string());
            }
            if !is_module(&text) {
                for c in TOP_LEVEL.captures_iter(&text) {
                    if let Some(m) = c.iter().skip(1).flatten().next() {
                        out.insert(m.as_str().to_string());
                    }
                }
            }
        } else if text.contains("<script") {
            for c in IN_PAGE.captures_iter(&text) {
                out.insert(c[1].to_string());
            }
        }
    }
    let mut v: Vec<String> = out.into_iter().filter(|n| !n.is_empty()).collect();
    v.sort();
    v
}

/// La configuration d'oxlint que Tenet passe pour un projet qui n'en a pas : les règles de
/// correction, `no-undef` en JavaScript avec les globaux du projet, les règles bruyantes
/// retirées. Recalculée au plus une fois par minute.
pub fn oxlint_config(root: &Path) -> Option<PathBuf> {
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, (Instant, PathBuf)>>> = LazyLock::new(Default::default);
    if has_oxlint_config(root) {
        return None;
    }
    if let Ok(c) = CACHE.lock()
        && let Some((at, file)) = c.get(root)
        && at.elapsed() < Duration::from_secs(60)
        && file.is_file()
    {
        return Some(file.clone());
    }
    let globals: serde_json::Map<String, serde_json::Value> = project_globals(root).into_iter().map(|g| (g, "writable".into())).collect();
    let mut rules = serde_json::Map::new();
    rules.insert("no-undef".into(), "warn".into());
    // Failles : `setTimeout('code')`, `new Function(…)`, liens `javascript:` (`eval` est déjà
    // dans « correctness »).
    rules.insert("no-implied-eval".into(), "warn".into());
    rules.insert("no-script-url".into(), "warn".into());
    for r in OXLINT_OFF {
        let name = r.strip_prefix("eslint(").map_or_else(|| r.replace('(', "/").trim_end_matches(')').to_string(), |n| n.trim_end_matches(')').to_string());
        rules.insert(name, "off".into());
    }
    let config = serde_json::json!({
        "env": { "browser": true, "node": true, "es2024": true, "webextensions": true, "serviceworker": true, "worker": true },
        "categories": { "correctness": "warn" },
        "globals": globals,
        "rules": rules,
        "overrides": [{ "files": ["**/*.ts", "**/*.tsx", "**/*.mts", "**/*.cts"], "rules": { "no-undef": "off" } }],
    });
    let dir = crate::remote::cache_root().with_file_name("oxlint");
    std::fs::create_dir_all(&dir).ok()?;
    let hash = root.to_string_lossy().bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3));
    let file = dir.join(format!("{hash:016x}.json"));
    std::fs::write(&file, serde_json::to_vec_pretty(&config).ok()?).ok()?;
    if let Ok(mut c) = CACHE.lock() {
        c.insert(root.to_path_buf(), (Instant::now(), file.clone()));
    }
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(sev: Severity, message: &str) -> Diagnostic {
        Diagnostic { line: 0, col: 0, end_line: 0, end_col: 1, severity: sev, message: message.to_string(), source: "x", related: Vec::new() }
    }

    #[test]
    fn oxlint_undefined_names() {
        let path = Path::new("/p/main.js");
        // Global fourni ailleurs, employé partout : discret.
        let text = "srvcall(1);\nsrvcall(2);\nsrvcall(3);\n";
        let mut l = vec![diag(Severity::Warning, "'srvcall' is not defined. [eslint(no-undef)]")];
        oxlint(&mut l, path, text);
        assert_eq!(l[0].severity, Severity::Weak);
        // Faute de frappe isolée : au premier plan.
        let text = "let total = 0;\ntotla += 1;\n";
        let mut l = vec![diag(Severity::Warning, "'totla' is not defined. [eslint(no-undef)]")];
        oxlint(&mut l, path, text);
        assert_eq!(l[0].severity, Severity::Warning);
        // Module : tout nom inconnu compte.
        let mut l = vec![diag(Severity::Warning, "'helper' is not defined. [eslint(no-undef)]")];
        oxlint(&mut l, path, "import x from './x';\nhelper();\nhelper();\nhelper();\n");
        assert_eq!(l[0].severity, Severity::Warning);
        // Règle bruyante : retirée.
        let mut l = vec![diag(Severity::Warning, "Unnecessary escape [eslint(no-useless-escape)]")];
        oxlint(&mut l, path, "");
        assert!(l.is_empty());
        // Global facultatif testé par `typeof` (en-tête UMD) : discret, même dans un module.
        let mut l = vec![diag(Severity::Warning, "'define' is not defined. [eslint(no-undef)]")];
        oxlint(&mut l, path, "if (typeof define === 'function' && define.amd) define([], f);\nelse module.exports = f();\n");
        assert_eq!(l[0].severity, Severity::Weak);
        // Bundle minifié : rien.
        let mut l = vec![diag(Severity::Warning, "'helper' is not defined. [eslint(no-undef)]")];
        oxlint(&mut l, path, &"var a=1;".repeat(2000));
        assert!(l.is_empty());
    }

    #[test]
    fn oxlint_assignment_in_condition_and_thenable() {
        let path = Path::new("/p/main.js");
        let at = |text: &str, code: &str, needle: &str| {
            let line = text.lines().position(|l| l.contains(needle)).unwrap();
            let col = text.lines().nth(line).unwrap().find(needle).unwrap();
            let mut l = vec![Diagnostic { line, col, ..diag(Severity::Warning, &format!("x [{code}]")) }];
            oxlint(&mut l, path, text);
            l.first().map(|d| d.severity)
        };
        let cond = "eslint(no-cond-assign)";
        assert_eq!(at("while (m = re.exec(s)) {}", cond, "= re"), Some(Severity::Weak));
        assert_eq!(at("for (var i = 0, it; it = items[i]; i++) {}", cond, "= items"), Some(Severity::Weak));
        assert_eq!(at("while (n = n.parentNode) {}", cond, "= n."), Some(Severity::Weak));
        assert_eq!(at("if (a = b) { go(); }", cond, "= b"), Some(Severity::Warning));
        assert_eq!(at("if (x = 0 && y) {}", cond, "= 0"), Some(Severity::Warning));
        let then = "unicorn(no-thenable)";
        assert_eq!(at("var kw = {\n  \"then\": 1,\n};", then, "\"then\""), None);
        assert_eq!(at("var o = { then: 'x' };", then, "then"), None);
        assert_eq!(at("var o = { then: function (r) { r(1); } };", then, "then"), Some(Severity::Warning));
        assert_eq!(at("var o = { then: run };", then, "then"), Some(Severity::Warning));
    }

    #[test]
    fn typescript_codes_by_file_kind() {
        let js = Path::new("/nonexistent/a.js");
        let ts = Path::new("/nonexistent/a.ts");
        let run = |p: &Path, m: &str| {
            let mut l = vec![diag(Severity::Error, m)];
            typescript(&mut l, p, "");
            l.first().map(|d| d.severity)
        };
        // Propriété inconnue d'un Element en JS : retirée ; en TS : erreur.
        let m = "Property 'dataset' does not exist on type 'Element'. [2339]";
        assert_eq!(run(js, m), None);
        assert_eq!(run(ts, m), Some(Severity::Error));
        // « Did you mean » à une faute : avertissement en JS ; loin, ou sur window : discret.
        assert_eq!(run(js, "Cannot find name 'totla'. Did you mean 'total'? [2552]"), Some(Severity::Warning));
        assert_eq!(run(js, "Property 'select' does not exist on type 'Element'. Did you mean 'onselect'? [2551]"), Some(Severity::Weak));
        assert_eq!(run(js, "Property 'qpopover' does not exist on type 'Window & typeof globalThis'. Did you mean 'cpopover'? [2551]"), Some(Severity::Weak));
        // Nombre d'arguments : sûr pour une fonction déclarée ; discret pour une méthode ou
        // une variable réaffectée.
        let arity = |text: &str, line: usize, col: usize| {
            let mut l = vec![Diagnostic { line, col, ..diag(Severity::Error, "Expected 0 arguments, but got 1. [2554]") }];
            typescript(&mut l, js, text);
            l[0].severity
        };
        assert_eq!(arity("function affect_status() {}\naffect_status(0);\n", 1, 14), Severity::Warning);
        assert_eq!(arity("const f = (a) => a;\nf(1, 2);\n", 1, 5), Severity::Warning);
        assert_eq!(arity("let onUpdate = () => void 0;\nonUpdate(toString());\n", 1, 9), Severity::Weak);
        assert_eq!(arity("x = { _upload: function(id){} };\nthis._upload(id, p);\n", 1, 17), Severity::Weak);
        // Paquet non installé : discret ; chemin relatif : sûr.
        assert_eq!(run(ts, "Cannot find module 'pusher-js' or its corresponding type declarations. [2307]"), Some(Severity::Weak));
        assert_eq!(run(ts, "Cannot find module './helpers' or its corresponding type declarations. [2307]"), Some(Severity::Error));
        // « Implicit any, a better type may be inferred » : retiré.
        assert_eq!(run(js, "Parameter 'x' implicitly has an 'any' type, but a better type may be inferred from usage. [7044]"), None);
        // Syntaxe : telle quelle.
        assert_eq!(run(js, "';' expected. [1005]"), Some(Severity::Error));
    }

    #[test]
    fn project_globals_and_config() {
        let dir = std::env::temp_dir().join(format!("tenet-jsglobals-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("func6.js"), "function srvcall(a) {}\nvar popupmenu = 1;\nwindow.intl = {};\n").unwrap();
        std::fs::write(dir.join("mod.js"), "import x from 'y';\nexport function hidden() {}\n").unwrap();
        std::fs::write(dir.join("page.php"), "<script>\nfunction getstr(k) {}\n</script>\n").unwrap();
        let g = project_globals(&dir);
        for n in ["srvcall", "popupmenu", "intl", "getstr", "func6"] {
            assert!(g.iter().any(|x| x == n), "{n} : {g:?}");
        }
        assert!(!g.iter().any(|x| x == "hidden"));
        let cfg = oxlint_config(&dir).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
        assert_eq!(v["rules"]["no-useless-escape"], "off");
        assert_eq!(v["rules"]["unicorn/no-new-array"], "off");
        assert_eq!(v["globals"]["srvcall"], "writable");
        std::fs::write(dir.join(".oxlintrc.json"), "{}").unwrap();
        assert!(oxlint_config(&dir).is_none(), "le projet a sa configuration");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(cfg);
    }
}
