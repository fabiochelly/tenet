//! Les tests, comme dans IntelliJ : ▶ dans la gouttière des classes et méthodes de test
//! (PHPUnit, Pest, Jest, Vitest, cargo test), exécution sur un fil à part avec les outils du
//! projet (vendor/bin, node_modules/.bin, cargo), et panneau de résultats en bas : arbre des
//! suites, durées, message d'échec, attendu / obtenu, pile d'appels cliquable, sortie brute.
//!
//! Rien au démarrage : la recherche de l'outil (vendor/bin/phpunit, package.json…) ne se fait
//! qu'au lancement d'un test, sur le fil du test. La gouttière ne lit que le texte de l'onglet.
//!
//! Sorties lues : PHPUnit et Pest en `--teamcity` (sur la sortie standard, donc aussi à travers
//! `docker compose exec`), Jest `--json`, Vitest `--reporter=json`, cargo test en texte.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2};

use crate::i18n::{t, tr};
use crate::{theme, widgets};

// ---------------------------------------------------------------- gouttière

/// Une classe, un `describe`, un module de tests (suite) ou un test, dans le texte.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub line: usize,
    pub suite: bool,
    pub name: String,
    /// La classe, le `describe` ou le module qui l'entoure (le plus proche).
    pub parent: Option<String>,
    /// Rust : le chemin des modules dans le fichier (« tests », « tests::inner »).
    pub module: String,
}

/// L'état d'une marque, d'après la dernière exécution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestState {
    Idle,
    Running,
    Passed,
    Failed,
    /// Ignoré (arbre des résultats seulement).
    Skipped,
}

fn ext(path: &Path) -> &str {
    path.extension().and_then(|e| e.to_str()).unwrap_or("")
}

fn file_name(path: &Path) -> &str {
    path.file_name().and_then(|e| e.to_str()).unwrap_or("")
}

/// Un fichier JavaScript / TypeScript de tests : `*.test.*`, `*.spec.*`, ou sous `__tests__`.
fn js_test_file(path: &Path) -> bool {
    let n = file_name(path);
    matches!(ext(path), "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts") && (n.contains(".test.") || n.contains(".spec.") || path.components().any(|c| c.as_os_str() == "__tests__"))
}

/// Peut contenir des tests (d'après le nom seul ; Rust et PHP : le texte décide).
pub fn candidate(path: &Path) -> bool {
    match ext(path) {
        "php" | "rs" => true,
        _ => js_test_file(path),
    }
}

/// Les classes et méthodes de test du texte.
pub fn scan(path: &Path, text: &str) -> Vec<Mark> {
    match ext(path) {
        "php" => scan_php(path, text),
        "rs" => scan_rust(text),
        _ if js_test_file(path) => scan_js(text),
        _ => Vec::new(),
    }
}

/// Le premier littéral de chaîne d'un appel `name(…)` en début de ligne (`it('…'`, `test("…"`).
fn call_title(line: &str, names: &[&str]) -> Option<(usize, String)> {
    let l = line.trim_start();
    for (k, n) in names.iter().enumerate() {
        let Some(rest) = l.strip_prefix(n) else { continue };
        // it.only(, test.skip(, describe.each([…])(
        let rest = rest.strip_prefix(".only").or_else(|| rest.strip_prefix(".skip")).or_else(|| rest.strip_prefix(".concurrent")).unwrap_or(rest);
        let rest = rest.trim_start().strip_prefix('(')?.trim_start();
        let q = rest.chars().next()?;
        if !matches!(q, '\'' | '"' | '`') {
            return None;
        }
        let body = &rest[1..];
        let mut out = String::new();
        let mut esc = false;
        for c in body.chars() {
            if esc {
                out.push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == q {
                return Some((k, out));
            } else {
                out.push(c);
            }
        }
        return None;
    }
    None
}

fn scan_js(text: &str) -> Vec<Mark> {
    let mut out = Vec::new();
    // Les describe ouverts : (indentation, nom).
    let mut stack: Vec<(usize, String)> = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let indent = line.len() - line.trim_start().len();
        if line.trim().is_empty() {
            continue;
        }
        while stack.last().is_some_and(|(d, _)| *d >= indent) {
            stack.pop();
        }
        if let Some((k, title)) = call_title(line, &["describe", "it", "test"]) {
            let parent = stack.last().map(|(_, n)| n.clone());
            if k == 0 {
                out.push(Mark { line: i, suite: true, name: title.clone(), parent, module: String::new() });
                stack.push((indent, title));
            } else {
                out.push(Mark { line: i, suite: false, name: title, parent, module: String::new() });
            }
        }
    }
    out
}

/// Le nom de la classe déclarée sur la ligne (`final class FooTest extends TestCase`).
fn php_class(line: &str) -> Option<(String, bool)> {
    let mut words = line.split_whitespace().peekable();
    let mut is_abstract = false;
    while let Some(w) = words.next() {
        match w {
            "abstract" => is_abstract = true,
            "final" | "readonly" => {}
            "class" => {
                let name: String = words.next()?.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                let extends = words.next() == Some("extends");
                return (!name.is_empty()).then_some((name, extends && !is_abstract));
            }
            _ => return None,
        }
    }
    None
}

fn scan_php(path: &Path, text: &str) -> Vec<Mark> {
    let named = file_name(path).ends_with("Test.php");
    let in_tests = path.components().any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "test" | "Tests")));
    if !named && !text.contains("TestCase") && !(in_tests && (text.contains("test(") || text.contains("it("))) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut class: Option<String> = None;
    let mut attr_test = false;
    for (i, line) in text.lines().enumerate() {
        let l = line.trim();
        if let Some((name, extends)) = php_class(l) {
            let test_class = extends && (named || name.ends_with("Test") || text.contains("TestCase"));
            if test_class {
                out.push(Mark { line: i, suite: true, name: name.clone(), parent: None, module: String::new() });
                class = Some(name);
            } else {
                class = None;
            }
            continue;
        }
        if l.starts_with("#[Test") || l.starts_with("#[\\PHPUnit\\Framework\\Attributes\\Test") || l.contains("@test") && (l.starts_with('*') || l.starts_with("/**")) {
            attr_test = true;
            continue;
        }
        if let Some(c) = &class {
            if let Some(pos) = l.find("function ") {
                let name: String = l[pos + 9..].trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                let public = !l.contains("private ") && !l.contains("protected ");
                if public && !l.contains("static ") && (name.starts_with("test") || attr_test) && !name.is_empty() {
                    out.push(Mark { line: i, suite: false, name, parent: Some(c.clone()), module: String::new() });
                }
                attr_test = false;
            } else if !l.starts_with("#[") && !l.starts_with('*') && !l.starts_with("/*") && !l.starts_with("//") && !l.is_empty() {
                attr_test = false;
            }
        } else if in_tests || named {
            // Pest : test('…'), it('…'), describe('…') au premier niveau.
            if let Some((k, title)) = call_title(line, &["describe", "it", "test"]) {
                let name = if k == 1 { format!("it {title}") } else { title };
                out.push(Mark { line: i, suite: k == 0, name, parent: None, module: String::new() });
            }
        }
    }
    out
}

fn scan_rust(text: &str) -> Vec<Mark> {
    if !text.contains("test]") {
        return Vec::new();
    }
    let mut out = Vec::new();
    // Modules ouverts : (profondeur d'accolades à l'intérieur, nom).
    let mut mods: Vec<(i32, String)> = Vec::new();
    let mut depth = 0i32;
    let mut pending = false;
    for (i, line) in text.lines().enumerate() {
        let l = line.trim();
        if l.starts_with("//") {
            continue;
        }
        if l.starts_with("#[test]") || l.starts_with("#[tokio::test") || l.starts_with("#[rstest") || l.starts_with("#[test_case") {
            pending = true;
        } else if let Some(rest) = l.strip_prefix("mod ").or_else(|| l.strip_prefix("pub mod ")).or_else(|| l.strip_prefix("pub(crate) mod ")) {
            let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if rest.contains('{') && !name.is_empty() {
                let module = mods.iter().map(|m| m.1.as_str()).collect::<Vec<_>>().join("::");
                out.push(Mark { line: i, suite: true, name: name.clone(), parent: None, module });
                mods.push((depth + 1, name));
            }
        } else if pending && let Some(pos) = l.find("fn ") {
            let name: String = l[pos + 3..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            let module = mods.iter().map(|m| m.1.as_str()).collect::<Vec<_>>().join("::");
            out.push(Mark { line: i, suite: false, name, parent: mods.last().map(|m| m.1.clone()), module });
            pending = false;
        } else if pending && !l.starts_with("#[") && !l.starts_with("///") && !l.is_empty() {
            pending = false;
        }
        // Les accolades, hors chaînes et caractères (à peu près).
        let mut in_str = false;
        let mut prev = ' ';
        for c in line.chars() {
            match c {
                '"' if prev != '\\' => in_str = !in_str,
                '{' if !in_str => depth += 1,
                '}' if !in_str => {
                    depth -= 1;
                    while mods.last().is_some_and(|m| m.0 > depth) {
                        mods.pop();
                    }
                }
                _ => {}
            }
            prev = c;
        }
    }
    out
}

// ---------------------------------------------------------------- résultats

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Passed,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TestResult {
    /// La classe (PHPUnit), les `describe` (Jest, « a › b »), le module (cargo).
    pub suite: String,
    pub name: String,
    /// Le nom complet, pour relancer : « Classe::méthode », « a b titre », « mod::test ».
    pub full: String,
    pub status: Status,
    pub ms: Option<f64>,
    pub message: String,
    pub details: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
}

impl TestResult {
    fn new(suite: &str, name: &str, full: String) -> Self {
        TestResult { suite: suite.into(), name: name.into(), full, status: Status::Running, ms: None, message: String::new(), details: String::new(), expected: None, actual: None, file: None, line: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framework {
    PhpUnit,
    Pest,
    Jest,
    Vitest,
    Cargo,
}

impl Framework {
    pub fn name(self) -> &'static str {
        match self {
            Framework::PhpUnit => "PHPUnit",
            Framework::Pest => "Pest",
            Framework::Jest => "Jest",
            Framework::Vitest => "Vitest",
            Framework::Cargo => "cargo test",
        }
    }
}

/// Ce qu'on lance : un fichier entier, une classe ou un test, ou les échecs d'avant.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    File,
    Only(Mark),
    Failed(Vec<TestResult>),
}

#[derive(Clone, Debug)]
pub struct Request {
    pub root: PathBuf,
    pub file: PathBuf,
    pub scope: Scope,
    /// Réglage test_command du projet (PHP) : remplace vendor/bin/phpunit.
    pub command: Option<String>,
}

impl Request {
    fn label(&self) -> String {
        let f = file_name(&self.file).to_string();
        match &self.scope {
            Scope::File => f,
            Scope::Only(m) => format!("{f} › {}", m.name),
            Scope::Failed(v) => tr!("{} : {} échec(s)", f, v.len()),
        }
    }
}

/// Une exécution, partagée avec son fil.
pub struct Run {
    pub request: Request,
    pub label: String,
    pub framework: Option<Framework>,
    pub command_line: String,
    pub cwd: PathBuf,
    pub results: Vec<TestResult>,
    pub raw: String,
    pub running: bool,
    pub started: Instant,
    pub elapsed: Option<Duration>,
    /// Nombre de tests annoncé (PHPUnit, cargo), pour la progression.
    pub total: Option<usize>,
    pub error: Option<String>,
    pub pid: Option<u32>,
    pub stopped: bool,
    pub exit: Option<i32>,
    /// État du lecteur de cargo : (test dont on lit la sortie, ses lignes).
    cargo: Option<(String, String)>,
    /// PHPUnit : suites ouvertes.
    suites: Vec<String>,
}

const RAW_MAX: usize = 4 * 1024 * 1024;

impl Run {
    fn new(request: Request) -> Self {
        Run {
            label: request.label(),
            cwd: request.root.clone(),
            request,
            framework: None,
            command_line: String::new(),
            results: Vec::new(),
            raw: String::new(),
            running: true,
            started: Instant::now(),
            elapsed: None,
            total: None,
            error: None,
            pid: None,
            stopped: false,
            exit: None,
            cargo: None,
            suites: Vec::new(),
        }
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let mut c = (0, 0, 0);
        for r in &self.results {
            match r.status {
                Status::Passed => c.0 += 1,
                Status::Failed => c.1 += 1,
                Status::Skipped => c.2 += 1,
                Status::Running => {}
            }
        }
        c
    }

    fn push_raw(&mut self, line: &str) {
        if self.raw.len() < RAW_MAX {
            self.raw.push_str(&strip_ansi(line));
            self.raw.push('\n');
        }
    }

    /// Une ligne de la sortie standard.
    fn feed(&mut self, line: &str) {
        self.push_raw(line);
        match self.framework {
            Some(Framework::PhpUnit | Framework::Pest) => {
                if let Some((ev, attrs)) = parse_teamcity(line) {
                    self.teamcity(&ev, &attrs);
                }
            }
            Some(Framework::Cargo) => self.cargo_line(line),
            _ => {}
        }
    }

    fn teamcity(&mut self, ev: &str, attrs: &[(String, String)]) {
        let get = |k: &str| attrs.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        let name = get("name").unwrap_or("").to_string();
        match ev {
            "testCount" => {
                let n: usize = get("count").and_then(|c| c.parse().ok()).unwrap_or(0);
                // Le premier compte est le total ; les suivants, des sous-suites.
                if self.total.is_none() {
                    self.total = Some(n);
                }
            }
            "testSuiteStarted" => self.suites.push(name),
            "testSuiteFinished" => {
                self.suites.pop();
            }
            "testStarted" => {
                let (file, class, _) = location(get("locationHint").unwrap_or(""));
                let suite = class.or_else(|| self.suites.iter().rev().find(|s| !s.contains("::") && !s.ends_with(".php")).cloned()).unwrap_or_default();
                let full = if suite.is_empty() { name.clone() } else { format!("{suite}::{name}") };
                let mut r = TestResult::new(&suite, &name, full);
                r.file = file;
                self.results.push(r);
            }
            "testFinished" => {
                let ms = get("duration").and_then(|d| d.parse::<f64>().ok());
                if let Some(r) = self.results.iter_mut().rev().find(|r| r.name == name) {
                    if r.status == Status::Running {
                        r.status = Status::Passed;
                    }
                    r.ms = ms;
                }
            }
            "testFailed" | "testIgnored" => {
                let failed = ev == "testFailed";
                let r = match self.results.iter().rposition(|r| r.name == name) {
                    Some(i) => &mut self.results[i],
                    None => {
                        let suite = self.suites.last().cloned().unwrap_or_default();
                        self.results.push(TestResult::new(&suite, &name, name.clone()));
                        self.results.last_mut().unwrap()
                    }
                };
                r.status = if failed { Status::Failed } else { Status::Skipped };
                r.message = get("message").unwrap_or("").to_string();
                r.details = get("details").unwrap_or("").trim().to_string();
                if get("type") == Some("comparisonFailure") || get("expected").is_some() {
                    r.expected = get("expected").map(str::to_string);
                    r.actual = get("actual").map(str::to_string);
                }
            }
            _ => {}
        }
    }

    fn cargo_line(&mut self, line: &str) {
        let l = line.trim_end();
        if let Some(n) = l.strip_prefix("running ").and_then(|r| r.strip_suffix(" tests").or_else(|| r.strip_suffix(" test"))).and_then(|n| n.parse::<usize>().ok()) {
            self.total = Some(self.total.unwrap_or(0) + n);
            return;
        }
        if let Some(rest) = l.strip_prefix("test ")
            && let Some((full, outcome)) = rest.rsplit_once(" ... ")
        {
            let full = full.trim_end_matches(" - should panic").to_string();
            let (suite, name) = full.rsplit_once("::").map_or((String::new(), full.clone()), |(a, b)| (a.to_string(), b.to_string()));
            let mut r = TestResult::new(&suite, &name, full);
            r.status = if outcome.starts_with("ok") {
                Status::Passed
            } else if outcome.starts_with("FAILED") {
                Status::Failed
            } else {
                Status::Skipped
            };
            self.results.push(r);
            return;
        }
        if let Some(name) = l.strip_prefix("---- ").and_then(|r| r.strip_suffix(" stdout ----")) {
            self.cargo_flush();
            self.cargo = Some((name.to_string(), String::new()));
            return;
        }
        if l == "failures:" || l.starts_with("test result:") {
            self.cargo_flush();
            return;
        }
        if let Some((_, buf)) = &mut self.cargo {
            buf.push_str(l);
            buf.push('\n');
        }
    }

    fn cargo_flush(&mut self) {
        let Some((full, text)) = self.cargo.take() else { return };
        let p = parse_panic(&text);
        if let Some(r) = self.results.iter_mut().rev().find(|r| r.full == full) {
            r.message = p.message;
            r.expected = p.right;
            r.actual = p.left;
            r.file = p.file;
            r.line = p.line;
            r.details = text.trim_end().to_string();
        }
    }

    /// Jest et Vitest : le fichier JSON écrit à la fin.
    fn json(&mut self, text: &str) {
        let parsed = parse_jest_json(text);
        match parsed {
            Ok((results, problems)) => {
                self.results = results;
                if self.results.is_empty() && !problems.is_empty() {
                    self.error = Some(problems);
                }
            }
            Err(e) => self.error = Some(e),
        }
    }
}

// ---------------------------------------------------------------- lecteurs

/// Retire les séquences de couleur ANSI.
pub fn strip_ansi(s: &str) -> String {
    if !s.contains('\u{1b}') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Une ligne `##teamcity[testFailed name='x' message='…']` : l'événement et ses attributs.
pub fn parse_teamcity(line: &str) -> Option<(String, Vec<(String, String)>)> {
    let start = line.find("##teamcity[")? + "##teamcity[".len();
    let body = &line[start..];
    let ev_end = body.find(|c: char| c.is_whitespace() || c == ']').unwrap_or(body.len());
    let ev = body[..ev_end].to_string();
    let mut attrs = Vec::new();
    let mut chars = body[ev_end..].chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' || c == ']' || c.is_whitespace() {
                break;
            }
            key.push(c);
            chars.next();
        }
        if key.is_empty() || chars.next() != Some('=') || chars.next() != Some('\'') {
            break;
        }
        let mut val = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\'' => break,
                '|' => match chars.next() {
                    Some('n') => val.push('\n'),
                    Some('r') => val.push('\r'),
                    Some('0') if chars.peek() == Some(&'x') => {
                        chars.next();
                        let hex: String = (0..4).filter_map(|_| chars.next()).collect();
                        if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                            val.push(ch);
                        }
                    }
                    Some(o) => val.push(o),
                    None => {}
                },
                c => val.push(c),
            }
        }
        attrs.push((key, val));
    }
    Some((ev, attrs))
}

/// `php_qn:///app/tests/FooTest.php::\App\FooTest::testBar` : fichier, classe, test.
fn location(hint: &str) -> (Option<PathBuf>, Option<String>, Option<String>) {
    let Some((_, rest)) = hint.split_once("://") else { return (None, None, None) };
    let parts: Vec<&str> = rest.split("::").collect();
    let file = parts.first().filter(|f| !f.is_empty()).map(PathBuf::from);
    match parts.len() {
        3.. => (file, Some(parts[1].trim_start_matches('\\').to_string()), Some(parts[2..].join("::"))),
        2 if parts[1].starts_with('\\') => (file, Some(parts[1].trim_start_matches('\\').to_string()), None),
        2 => (file, None, Some(parts[1].to_string())),
        _ => (file, None, None),
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Panic {
    pub message: String,
    pub left: Option<String>,
    pub right: Option<String>,
    pub file: Option<PathBuf>,
    pub line: Option<usize>,
}

/// La sortie d'un test Rust qui a paniqué.
pub fn parse_panic(text: &str) -> Panic {
    let mut p = Panic::default();
    let mut lines = text.lines().peekable();
    while let Some(l) = lines.next() {
        if let Some(at) = l.find("panicked at ") {
            let rest = &l[at + "panicked at ".len()..];
            // Ancien format : panicked at 'message', src/lib.rs:3:5
            let (msg, loc) = match rest.strip_prefix('\'').and_then(|r| r.rsplit_once("', ")) {
                Some((m, loc)) => (Some(m.to_string()), loc),
                None => (None, rest.trim_end_matches(':')),
            };
            let mut it = loc.rsplitn(3, ':');
            let (_col, line, file) = (it.next(), it.next(), it.next());
            if let (Some(f), Some(n)) = (file, line.and_then(|n| n.parse::<usize>().ok())) {
                p.file = Some(PathBuf::from(f));
                p.line = Some(n.saturating_sub(1));
            }
            p.message = msg.unwrap_or_else(|| lines.peek().map(|s| s.trim().to_string()).unwrap_or_default());
        } else if let Some(v) = l.trim_start().strip_prefix("left:") {
            p.left = Some(v.trim().to_string());
        } else if let Some(v) = l.trim_start().strip_prefix("right:") {
            p.right = Some(v.trim().to_string());
        }
    }
    p
}

/// Attendu / obtenu dans un message de Jest (`Expected: 3` / `Received: 4`) ou de Vitest
/// (`- Expected` / `+ Received` puis les lignes `-` et `+`).
fn expect_received(msg: &str) -> (Option<String>, Option<String>) {
    let mut exp = None;
    let mut rec = None;
    for l in msg.lines() {
        let t = l.trim();
        if let Some(v) = t.strip_prefix("Expected:") {
            exp.get_or_insert(v.trim().to_string());
        } else if let Some(v) = t.strip_prefix("Received:") {
            rec.get_or_insert(v.trim().to_string());
        }
    }
    if exp.is_some() || rec.is_some() {
        return (exp, rec);
    }
    if let Some(at) = msg.find("- Expected") {
        let (mut e, mut r) = (Vec::new(), Vec::new());
        for l in msg[at..].lines().skip(1) {
            let t = l.trim_start();
            if t.starts_with("+ Received") || t.is_empty() {
                continue;
            }
            if let Some(v) = t.strip_prefix("- ").or_else(|| t.strip_prefix('-')) {
                e.push(v.to_string());
            } else if let Some(v) = t.strip_prefix("+ ").or_else(|| t.strip_prefix('+')) {
                r.push(v.to_string());
            } else if t.starts_with("at ") || t.starts_with("❯") {
                break;
            }
        }
        if !e.is_empty() || !r.is_empty() {
            return (Some(e.join("\n")), Some(r.join("\n")));
        }
    }
    (None, None)
}

/// Le JSON de Jest (`--json`) ou de Vitest (`--reporter=json`, même forme) : les tests, et les
/// erreurs des fichiers qui n'ont pas pu tourner.
pub fn parse_jest_json(text: &str) -> Result<(Vec<TestResult>, String), String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| tr!("Résultats illisibles : {}", e))?;
    let mut out = Vec::new();
    let mut problems = String::new();
    for file in v.get("testResults").and_then(|r| r.as_array()).into_iter().flatten() {
        let path = file.get("name").and_then(|n| n.as_str()).map(PathBuf::from);
        let asserts = file.get("assertionResults").and_then(|a| a.as_array());
        if asserts.is_none_or(|a| a.is_empty())
            && let Some(m) = file.get("message").and_then(|m| m.as_str()).filter(|m| !m.trim().is_empty())
        {
            problems.push_str(&strip_ansi(m));
            problems.push('\n');
        }
        for a in asserts.into_iter().flatten() {
            let s = |k: &str| a.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let ancestors: Vec<String> = a.get("ancestorTitles").and_then(|x| x.as_array()).into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect();
            let title = s("title");
            let full = {
                let f = s("fullName");
                if f.is_empty() { ancestors.iter().chain([&title]).cloned().collect::<Vec<_>>().join(" ") } else { f }
            };
            let mut r = TestResult::new(&ancestors.join(" › "), &title, full);
            r.status = match s("status").as_str() {
                "passed" => Status::Passed,
                "failed" => Status::Failed,
                _ => Status::Skipped,
            };
            r.ms = a.get("duration").and_then(|d| d.as_f64());
            let failures: Vec<String> = a.get("failureMessages").and_then(|x| x.as_array()).into_iter().flatten().filter_map(|x| x.as_str().map(strip_ansi)).collect();
            let details = failures.join("\n\n");
            r.message = details.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
            let (e, act) = expect_received(&details);
            r.expected = e;
            r.actual = act;
            r.details = details;
            r.file = path.clone();
            r.line = a.get("location").and_then(|l| l.get("line")).and_then(|l| l.as_u64()).map(|l| (l as usize).saturating_sub(1));
            out.push(r);
        }
    }
    Ok((out, problems))
}

/// Les emplacements `fichier:ligne` d'une pile d'appels, dans l'ordre.
pub fn frames(text: &str) -> Vec<(String, usize)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"((?:[A-Za-z]:)?[\w./\\@~+-]*\.(?:php|phpt|js|jsx|ts|tsx|mjs|cjs|mts|cts|rs|vue|svelte))(?:\((\d+)\)|:(\d+))").unwrap());
    let mut out: Vec<(String, usize)> = Vec::new();
    for c in re.captures_iter(text) {
        let n: usize = c.get(2).or(c.get(3)).and_then(|m| m.as_str().parse().ok()).unwrap_or(1);
        let f = c[1].trim_start_matches("file://").to_string();
        let item = (f, n.saturating_sub(1));
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Un chemin de la sortie (absolu, relatif, ou du conteneur : /var/www/app/src/X.php) sur le
/// disque : le plus long suffixe qui existe sous la racine.
pub fn map_path(root: &Path, cwd: &Path, p: &str) -> Option<PathBuf> {
    let path = Path::new(p);
    if path.is_absolute() && path.exists() {
        return Some(path.to_path_buf());
    }
    if !path.is_absolute() {
        for base in [cwd, root] {
            let q = base.join(path);
            if q.exists() {
                return Some(q);
            }
        }
    }
    let comps: Vec<_> = path.components().filter(|c| matches!(c, std::path::Component::Normal(_))).collect();
    (0..comps.len()).map(|i| comps[i..].iter().collect::<PathBuf>()).map(|s| root.join(s)).find(|q| q.is_file())
}

/// La ligne où un test est déclaré dans son fichier.
pub fn find_def(path: &Path, r: &TestResult) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    let marks = scan(path, &text);
    let base = r.name.split(" with data set").next().unwrap_or(&r.name);
    marks.iter().find(|m| !m.suite && (m.name == base || m.name == r.name)).map(|m| m.line)
}

// ---------------------------------------------------------------- lancement

/// Le dossier parent le plus proche qui contient l'un de ces fichiers : dans le projet, puis
/// au-dessus (un fichier ouvert seul a pour racine son dossier), sans dépasser le dossier
/// personnel.
pub(crate) fn nearest(_root: &Path, file: &Path, markers: &[&str]) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for d in file.ancestors().skip(1) {
        if home.as_deref().is_some_and(|h| d == h) {
            break;
        }
        if markers.iter().any(|m| d.join(m).exists()) {
            return Some(d.to_path_buf());
        }
    }
    None
}

fn quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn rel(base: &Path, p: &Path) -> String {
    p.strip_prefix(base).unwrap_or(p).to_string_lossy().into_owned()
}

/// Rust : le chemin de module d'un fichier de src/ (src/a/b.rs → a::b), ou la cible
/// d'intégration (tests/x.rs → --test x).
pub(crate) fn rust_target(krate: &Path, file: &Path) -> (Vec<String>, String) {
    let r = file.strip_prefix(krate).unwrap_or(file);
    let parts: Vec<String> = r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    match parts.first().map(String::as_str) {
        Some("tests") if parts.len() == 2 => (vec!["--test".into(), parts[1].trim_end_matches(".rs").into()], String::new()),
        Some("src") => {
            let mut m: Vec<String> = parts[1..].to_vec();
            if let Some(last) = m.pop() {
                let stem = last.trim_end_matches(".rs");
                if !matches!(stem, "lib" | "main" | "mod") {
                    m.push(stem.to_string());
                }
            }
            let target = if krate.join("src/lib.rs").exists() { "--lib" } else { "--bins" };
            (vec![target.into()], m.join("::"))
        }
        _ => (Vec::new(), String::new()),
    }
}

struct Plan {
    framework: Framework,
    cwd: PathBuf,
    program: String,
    args: Vec<String>,
    /// Commande du réglage test_command : lancée par sh -c, les arguments ajoutés.
    shell: Option<String>,
    json: Option<PathBuf>,
}

fn plan(req: &Request) -> Result<Plan, String> {
    let root = &req.root;
    let file = &req.file;
    let names = |pick: &dyn Fn(&TestResult) -> String| -> Vec<String> {
        match &req.scope {
            Scope::Failed(v) => v.iter().map(pick).collect::<BTreeSet<_>>().into_iter().collect(),
            _ => Vec::new(),
        }
    };
    match ext(file) {
        "php" => {
            let cwd = nearest(root, file, &["phpunit.xml", "phpunit.xml.dist", "phpunit.dist.xml", "composer.json"]).unwrap_or_else(|| root.clone());
            let cmd = req.command.clone().filter(|c| !c.trim().is_empty());
            let (framework, program) = match &cmd {
                Some(c) => (if c.contains("pest") { Framework::Pest } else { Framework::PhpUnit }, String::new()),
                None if cwd.join("vendor/bin/pest").exists() => (Framework::Pest, cwd.join("vendor/bin/pest").to_string_lossy().into_owned()),
                None if cwd.join("vendor/bin/phpunit").exists() => (Framework::PhpUnit, cwd.join("vendor/bin/phpunit").to_string_lossy().into_owned()),
                None => return Err(t("PHPUnit introuvable : pas de vendor/bin/phpunit ni de vendor/bin/pest (composer install), ni de réglage test_command pour ce projet").into()),
            };
            let mut args = vec!["--teamcity".to_string(), "--colors=never".to_string()];
            match &req.scope {
                Scope::File => {}
                Scope::Only(m) if m.suite && framework == Framework::Pest => args.extend(["--filter".into(), regex::escape(&m.name)]),
                Scope::Only(m) if m.suite => {}
                Scope::Only(m) if framework == Framework::Pest => args.extend(["--filter".into(), format!("{}$", regex::escape(&m.name))]),
                Scope::Only(m) => args.extend(["--filter".into(), format!("/::{}\\b/", regex::escape(&m.name))]),
                Scope::Failed(_) => {
                    let n = names(&|r| regex::escape(r.name.split(" with data set").next().unwrap_or(&r.name)));
                    let f = if framework == Framework::Pest { format!("^(?:{})$", n.join("|")) } else { format!("/::(?:{})\\b/", n.join("|")) };
                    args.extend(["--filter".into(), f]);
                }
            }
            args.push(rel(&cwd, file));
            Ok(Plan { framework, cwd, program, args, shell: cmd, json: None })
        }
        "rs" => {
            let cwd = nearest(root, file, &["Cargo.toml"]).ok_or_else(|| t("Pas de Cargo.toml au-dessus du fichier").to_string())?;
            let (target, module) = rust_target(&cwd, file);
            let mut args = vec!["test".to_string(), "--color".into(), "never".into()];
            args.extend(target);
            args.push("--".into());
            let prefix = |m: &str| if module.is_empty() { m.to_string() } else if m.is_empty() { module.clone() } else { format!("{module}::{m}") };
            match &req.scope {
                Scope::File => {
                    if !module.is_empty() {
                        args.push(format!("{module}::"));
                    }
                }
                Scope::Only(m) if m.suite => args.push(format!("{}::", prefix(&if m.module.is_empty() { m.name.clone() } else { format!("{}::{}", m.module, m.name) }))),
                Scope::Only(m) => {
                    args.push(prefix(&if m.module.is_empty() { m.name.clone() } else { format!("{}::{}", m.module, m.name) }));
                    args.push("--exact".into());
                }
                Scope::Failed(_) => {
                    args.extend(names(&|r| r.full.clone()));
                    args.push("--exact".into());
                }
            }
            args.extend(["--color".into(), "never".into()]);
            Ok(Plan { framework: Framework::Cargo, cwd, program: "cargo".into(), args, shell: None, json: None })
        }
        _ => {
            let cwd = nearest(root, file, &["package.json"]).ok_or_else(|| t("Pas de package.json au-dessus du fichier").to_string())?;
            let pkg = std::fs::read_to_string(cwd.join("package.json")).unwrap_or_default();
            let bin = |n: &str| cwd.join("node_modules/.bin").join(n);
            let framework = if pkg.contains("\"vitest\"") || pkg.contains("vitest ") || (bin("vitest").exists() && !pkg.contains("\"jest\"")) {
                Framework::Vitest
            } else if pkg.contains("\"jest\"") || pkg.contains("jest ") || bin("jest").exists() {
                Framework::Jest
            } else {
                return Err(t("Ni Jest ni Vitest dans package.json").into());
            };
            let name = if framework == Framework::Vitest { "vitest" } else { "jest" };
            if !bin(name).exists() {
                return Err(tr!("{} n'est pas installé : node_modules/.bin/{} absent (npm install)", framework.name(), name));
            }
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let json = std::env::temp_dir().join(format!("tenet-tests-{}-{}.json", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
            let mut args = match framework {
                Framework::Vitest => vec!["run".into(), "--reporter=default".into(), "--reporter=json".into(), format!("--outputFile.json={}", json.display())],
                _ => vec!["--json".into(), format!("--outputFile={}", json.display()), "--testLocationInResults".into(), "--watchAll=false".into()],
            };
            let pattern = match &req.scope {
                Scope::File => None,
                Scope::Only(m) if m.suite => Some(regex::escape(&m.name)),
                Scope::Only(m) => Some(format!("{}$", regex::escape(&m.name))),
                Scope::Failed(_) => Some(format!("^(?:{})$", names(&|r| regex::escape(&r.full)).join("|"))),
            };
            if let Some(p) = pattern {
                args.extend(["-t".into(), p]);
            }
            args.push(rel(&cwd, file));
            let program = bin(name).to_string_lossy().into_owned();
            Ok(Plan { framework, cwd, program, args, shell: None, json: Some(json) })
        }
    }
}

fn execute(ctx: egui::Context, run: Arc<Mutex<Run>>) {
    let req = run.lock().unwrap().request.clone();
    let plan = match plan(&req) {
        Ok(p) => p,
        Err(e) => {
            let mut r = run.lock().unwrap();
            r.error = Some(e);
            r.running = false;
            r.elapsed = Some(r.started.elapsed());
            ctx.request_repaint();
            return;
        }
    };
    let mut cmd = match &plan.shell {
        Some(sh) => {
            let line = format!("{sh} {}", plan.args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "));
            let mut c = crate::platform::command("sh");
            c.arg("-c").arg(&line);
            run.lock().unwrap().command_line = line;
            c
        }
        None => {
            let mut c = crate::platform::command(&plan.program);
            c.args(&plan.args);
            run.lock().unwrap().command_line = std::iter::once(rel(&plan.cwd, Path::new(&plan.program))).chain(plan.args.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ");
            c
        }
    };
    cmd.current_dir(&plan.cwd).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    cmd.env("NO_COLOR", "1").env("FORCE_COLOR", "0").env("CI", "1").env("CARGO_TERM_COLOR", "never");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    crate::platform::tie_to_parent(&mut cmd);
    {
        let mut r = run.lock().unwrap();
        r.framework = Some(plan.framework);
        r.cwd = plan.cwd.clone();
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let mut r = run.lock().unwrap();
            r.error = Some(tr!("Lancement impossible : {}", e));
            r.running = false;
            r.elapsed = Some(r.started.elapsed());
            ctx.request_repaint();
            return;
        }
    };
    run.lock().unwrap().pid = Some(child.id());
    ctx.request_repaint();
    let err_reader = child.stderr.take().map(|e| {
        let (run, ctx) = (run.clone(), ctx.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(e).lines().map_while(Result::ok) {
                run.lock().unwrap().push_raw(&line);
                ctx.request_repaint();
            }
        })
    });
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            run.lock().unwrap().feed(&line);
            ctx.request_repaint();
        }
    }
    let status = child.wait().ok();
    if let Some(h) = err_reader {
        let _ = h.join();
    }
    let mut r = run.lock().unwrap();
    r.cargo_flush();
    if let Some(p) = &plan.json {
        match std::fs::read_to_string(p) {
            Ok(text) => r.json(&text),
            Err(_) if r.stopped => {}
            Err(_) => r.error = Some(t("Aucun résultat : le lanceur n'a pas écrit son rapport (voir la sortie brute)").into()),
        }
        let _ = std::fs::remove_file(p);
    }
    let stopped = r.stopped;
    for res in &mut r.results {
        if res.status == Status::Running {
            res.status = if stopped { Status::Skipped } else { Status::Failed };
        }
    }
    r.exit = status.and_then(|s| s.code());
    if r.results.is_empty() && r.error.is_none() && !stopped {
        let tail: Vec<&str> = r.raw.lines().rev().filter(|l| !l.trim().is_empty()).take(1).collect();
        r.error = Some(if r.exit == Some(0) { t("Aucun test trouvé").to_string() } else { tail.first().map_or_else(|| t("Échec du lanceur de tests").to_string(), |l| l.to_string()) });
    }
    r.running = false;
    r.pid = None;
    r.elapsed = Some(r.started.elapsed());
    ctx.request_repaint();
}

// ---------------------------------------------------------------- état de l'application

/// Ce que le panneau ou le menu demande à l'application.
pub enum Action {
    Open(PathBuf, usize),
    Rerun,
    RerunFailed,
    Stop,
    Close,
}

/// Au-delà, les marques de tests se lisent sur un autre fil.
const ASYNC_SCAN_BYTES: usize = 512 * 1024;

#[derive(Default)]
pub struct Tests {
    pub run: Option<Arc<Mutex<Run>>>,
    pub last: Option<Request>,
    pub panel: bool,
    pub height: f32,
    selected: Option<usize>,
    raw: bool,
    collapsed: BTreeSet<String>,
    /// Marques par fichier : (version du texte, quand, marques).
    cache: HashMap<PathBuf, (u64, Instant, Vec<Mark>)>,
    /// Gros texte : la lecture en cours sur un autre fil (fichier, version, résultat).
    scanning: Option<(PathBuf, u64, Arc<Mutex<Option<Vec<Mark>>>>)>,
    /// Menu du ▶ de la gouttière : fichier, marque, position, image d'ouverture.
    menu: Option<(PathBuf, Mark, Pos2, u64)>,
    /// La dernière exécution n'était pas finie à l'image précédente.
    was_running: bool,
    /// Les résultats des exécutions précédentes : les marques des tests non relancés gardent
    /// leur ✓ / ✗ (relance d'un seul test, des échecs).
    previous: Vec<TestResult>,
}

impl Tests {
    pub fn start(&mut self, ctx: &egui::Context, req: Request) {
        self.stop();
        if let Some(old) = self.run.take() {
            let old = old.lock().unwrap();
            let done: Vec<TestResult> = old.results.iter().filter(|r| r.status != Status::Running).cloned().collect();
            self.previous.retain(|p| !done.iter().any(|d| d.full == p.full && d.file == p.file));
            self.previous.extend(done);
            if self.previous.len() > 5000 {
                let cut = self.previous.len() - 5000;
                self.previous.drain(..cut);
            }
        }
        self.last = Some(req.clone());
        let run = Arc::new(Mutex::new(Run::new(req)));
        self.run = Some(run.clone());
        self.selected = None;
        self.panel = true;
        self.was_running = true;
        let ctx = ctx.clone();
        std::thread::Builder::new().name("tests".into()).spawn(move || execute(ctx, run)).ok();
    }

    pub fn stop(&mut self) {
        if let Some(run) = &self.run {
            let mut r = run.lock().unwrap();
            if let Some(pid) = r.pid.filter(|_| r.running) {
                r.stopped = true;
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGTERM);
                }
                #[cfg(not(unix))]
                {
                    let _ = crate::platform::command("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).status();
                }
            }
        }
    }

    /// Les tests en échec de la dernière exécution.
    pub fn failed(&self) -> Vec<TestResult> {
        self.run.as_ref().map(|r| r.lock().unwrap().results.iter().filter(|r| r.status == Status::Failed).cloned().collect()).unwrap_or_default()
    }

    /// Une fois par image : la fin d'une exécution sélectionne le premier échec.
    pub fn poll(&mut self) {
        let Some(run) = self.run.as_ref() else { return };
        let r = run.lock().unwrap();
        if self.was_running && !r.running {
            self.was_running = false;
            self.selected = r.results.iter().position(|x| x.status == Status::Failed);
            if r.error.is_some() && r.results.is_empty() {
                self.raw = true;
            }
        }
    }

    /// Le texte de la barre d'état : « Tests : 12 ✓ 1 ✗ ».
    pub fn status(&self) -> Option<(String, Color32)> {
        let run = self.run.as_ref()?;
        let r = run.lock().unwrap();
        let (ok, ko, _) = r.counts();
        if r.running {
            let done = ok + ko;
            return Some((
                match r.total {
                    Some(n) if n > 0 => tr!("Tests : {}/{}…", done, n),
                    _ => tr!("Tests : {}…", done),
                },
                theme::ACCENT_TEXT,
            ));
        }
        if r.results.is_empty() && r.error.is_some() {
            return Some((t("Tests : erreur").into(), theme::DANGER));
        }
        let text = if ko > 0 { tr!("Tests : {} ✓ {} ✗", ok, ko) } else { tr!("Tests : {} ✓", ok) };
        Some((text, if ko > 0 { theme::DANGER } else { theme::SUCCESS }))
    }

    /// Les marques du fichier, recalculées au plus toutes les 300 ms pendant la frappe.
    pub fn marks(&mut self, ctx: &egui::Context, path: &Path, version: u64, rope: &tenet_core::Rope) -> Vec<Mark> {
        if !candidate(path) {
            return Vec::new();
        }
        // Lecture d'un gros texte finie : reprise.
        let done = self.scanning.as_ref().and_then(|(p, v, slot)| Some((p.clone(), *v, slot.lock().unwrap().take()?)));
        if let Some((p, v, marks)) = done {
            self.cache.insert(p, (v, Instant::now(), marks));
            self.scanning = None;
        }
        let stale = match self.cache.get(path) {
            Some((v, _, _)) if *v == version => false,
            Some((_, at, _)) if at.elapsed() < Duration::from_millis(300) => {
                ctx.request_repaint_after(Duration::from_millis(320));
                false
            }
            _ => true,
        };
        if stale && rope.len_bytes() > ASYNC_SCAN_BYTES {
            // Copier et lire 10 Mo coûtait 30 à 40 ms, à chaque frappe (au plus toutes les
            // 300 ms) : sur un autre fil, les marques précédentes restant affichées.
            if self.scanning.is_none() {
                let slot: Arc<Mutex<Option<Vec<Mark>>>> = Default::default();
                let (out, rope, owned, ctx) = (slot.clone(), rope.clone(), path.to_path_buf(), ctx.clone());
                std::thread::Builder::new()
                    .name("tests-marques".into())
                    .spawn(move || {
                        *out.lock().unwrap() = Some(scan(&owned, &rope.to_string()));
                        ctx.request_repaint();
                    })
                    .ok();
                self.scanning = Some((path.to_path_buf(), version, slot));
            }
        } else if stale {
            let marks = scan(path, &rope.to_string());
            if self.cache.len() > 64 {
                self.cache.clear();
            }
            self.cache.insert(path.to_path_buf(), (version, Instant::now(), marks));
        }
        self.cache.get(path).map(|c| c.2.clone()).unwrap_or_default()
    }

    /// L'état de chaque marque d'après la dernière exécution.
    pub fn states(&self, path: &Path, marks: &[Mark]) -> Vec<(usize, TestState)> {
        let run = self.run.as_ref().map(|r| r.lock().unwrap());
        marks
            .iter()
            .map(|m| {
                let now = run.as_ref().map_or(TestState::Idle, |r| state_of(m, path, &r.results));
                // Une suite relancée en partie : ses autres tests comptent aussi.
                let before = state_of(m, path, &self.previous);
                let st = match (now, before) {
                    (TestState::Idle, b) => b,
                    (TestState::Passed, TestState::Failed) if m.suite => {
                        let rerun = run.as_ref().map(|r| r.results.as_slice()).unwrap_or_default();
                        let still = self.previous.iter().any(|p| p.status == Status::Failed && !rerun.iter().any(|x| x.full == p.full) && state_of(m, path, std::slice::from_ref(p)) == TestState::Failed);
                        if still { TestState::Failed } else { TestState::Passed }
                    }
                    (n, _) => n,
                };
                (m.line, st)
            })
            .collect()
    }

    pub fn open_menu(&mut self, ctx: &egui::Context, path: PathBuf, mark: Mark, at: Pos2) {
        self.menu = Some((path, mark, at, ctx.cumulative_frame_nr()));
    }

    /// Le menu du ▶ : lancer le fichier, ou seulement ce test.
    pub fn menu_ui(&mut self, ctx: &egui::Context) -> Option<(PathBuf, Scope)> {
        let (path, mark, at, opened) = self.menu.clone()?;
        let mut pick = None;
        let only = if mark.suite { tr!("Lancer seulement « {} »", mark.name) } else { tr!("Lancer seulement ce test : {}", mark.name) };
        let resp = egui::Area::new(egui::Id::unique("tenet-test-menu")).order(egui::Order::Foreground).fixed_pos(at).show(ctx, |ui| {
            widgets::menu_frame().show(ui, |ui| {
                widgets::width(ui, 330.0);
                let e = crate::commands::entry(crate::commands::Cmd::RunTestsFile);
                if widgets::Item::new(t("Lancer les tests du fichier")).icon(Some(crate::icons::Icon::Bolt)).keys(e.keys()).show(ui).clicked() {
                    pick = Some(Scope::File);
                }
                if widgets::Item::new(&only).icon(Some(crate::icons::Icon::Bolt)).show(ui).clicked() {
                    pick = Some(Scope::Only(mark.clone()));
                }
            });
        });
        let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !resp.response.rect.contains(p)));
        let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if pick.is_some() || escape || (outside && ctx.cumulative_frame_nr() > opened) {
            self.menu = None;
        }
        pick.map(|s| (path, s))
    }

    /// Le panneau des résultats.
    pub fn panel_ui(&mut self, ui: &mut Ui, root: &Path) -> Option<Action> {
        let mut action = None;
        let Some(run) = self.run.clone() else {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(t("TESTS")).size(11.5).color(theme::MUTED).strong());
                ui.label(egui::RichText::new(t("Aucun test lancé — Ctrl-Maj-F10 lance ceux du fichier")).size(12.0).color(theme::FAINT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tool(ui, "close", ToolGlyph::Close, t("Fermer"), true) {
                        action = Some(Action::Close);
                    }
                });
            });
            return action;
        };
        let r = run.lock().unwrap();
        let (ok, ko, skip) = r.counts();
        // ---- en-tête
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.label(egui::RichText::new(t("TESTS")).size(11.5).color(theme::MUTED).strong());
            ui.label(egui::RichText::new(&r.label).size(12.5).color(theme::TEXT));
            if let Some(f) = r.framework {
                ui.label(egui::RichText::new(f.name()).size(12.0).color(theme::FAINT));
            }
            for (n, state, tip) in [(ok, TestState::Passed, t("réussis")), (ko, TestState::Failed, t("en échec"))] {
                let (rect, resp) = ui.allocate_exact_size(vec2(14.0, 18.0), Sense::hover());
                paint_state(ui.painter(), rect.center(), 6.0, state);
                resp.on_hover_text(tip);
                ui.label(egui::RichText::new(n.to_string()).size(12.5).color(if state == TestState::Failed && n > 0 { theme::DANGER } else { theme::TEXT }));
            }
            if skip > 0 {
                ui.label(egui::RichText::new(tr!("{} ignoré(s)", skip)).size(12.0).color(theme::FAINT));
            }
            let elapsed = r.elapsed.unwrap_or_else(|| r.started.elapsed());
            ui.label(egui::RichText::new(format!("{:.1} s", elapsed.as_secs_f64())).size(12.0).color(theme::FAINT));
            if r.running {
                // Progression : avancée sur le total annoncé, sinon une barre qui patiente.
                let (rect, _) = ui.allocate_exact_size(vec2(160.0, 6.0), Sense::hover());
                let p = ui.painter();
                p.rect_filled(rect, 3.0, theme::RAISE_2);
                let done = (ok + ko + skip) as f32;
                let frac = match r.total {
                    Some(n) if n > 0 => (done / n as f32).min(1.0),
                    _ => ((r.started.elapsed().as_secs_f32() * 0.6).fract()).max(0.08),
                };
                p.rect_filled(Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height())), 3.0, if ko > 0 { theme::DANGER } else { theme::ACCENT });
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if tool(ui, "close", ToolGlyph::Close, t("Fermer"), true) {
                    action = Some(Action::Close);
                }
                if tool(ui, "raw", ToolGlyph::Raw(self.raw), t("Sortie brute"), true) {
                    self.raw = !self.raw;
                }
                if tool(ui, "stop", ToolGlyph::Stop, t("Arrêter"), r.running) {
                    action = Some(Action::Stop);
                }
                if tool(ui, "failed", ToolGlyph::RerunFailed, t("Relancer les échecs"), !r.running && ko > 0) {
                    action = Some(Action::RerunFailed);
                }
                if tool(ui, "rerun", ToolGlyph::Rerun, t("Relancer (Maj-F10)"), !r.running) {
                    action = Some(Action::Rerun);
                }
            });
        });
        ui.add_space(4.0);
        if self.raw || (r.results.is_empty() && r.error.is_some()) {
            if let Some(e) = &r.error {
                ui.label(egui::RichText::new(e).size(12.5).color(theme::DANGER));
            }
            if !r.command_line.is_empty() {
                ui.label(egui::RichText::new(format!("$ {}", r.command_line)).monospace().size(12.0).color(theme::FAINT));
            }
            egui::ScrollArea::both().id_salt("tests-raw").auto_shrink([false, false]).stick_to_bottom(r.running).show(ui, |ui| {
                let raw = if r.raw.len() > 200_000 { &r.raw[r.raw.len() - 200_000..] } else { r.raw.as_str() };
                ui.add(egui::Label::new(egui::RichText::new(raw).monospace().size(12.0).color(theme::MUTED)).selectable(true));
            });
            return action;
        }
        // ---- arbre (gauche) et détail (droite)
        let groups = group(&r.results);
        let full = ui.available_rect_before_wrap();
        let left_w = (full.width() * 0.42).clamp(260.0, 640.0);
        let left = Rect::from_min_size(full.min, vec2(left_w, full.height()));
        let right = Rect::from_min_max(pos2(left.right() + 10.0, full.top()), full.max);
        ui.allocate_rect(full, Sense::hover());
        ui.painter().vline(left.right() + 4.5, full.y_range(), Stroke::new(1.0, theme::BORDER));
        let mut rows: Vec<(Option<usize>, usize)> = Vec::new(); // (test, groupe)
        for (g, (suite, idx)) in groups.iter().enumerate() {
            rows.push((None, g));
            if !self.collapsed.contains(suite) {
                rows.extend(idx.iter().map(|&i| (Some(i), g)));
            }
        }
        let mut open = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(left), |ui| {
            egui::ScrollArea::vertical().id_salt("tests-tree").auto_shrink([false, false]).show_rows(ui, 22.0, rows.len(), |ui, range| {
                for &(test, g) in &rows[range] {
                    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
                    let selected = test.is_some() && test == self.selected;
                    if selected {
                        ui.painter().rect_filled(rect, 4.0, theme::mix(theme::FIELD, theme::ACCENT, 0.22));
                    } else if resp.hovered() {
                        ui.painter().rect_filled(rect, 4.0, theme::RAISE);
                    }
                    let p = ui.painter_at(rect);
                    let cy = rect.center().y;
                    match test {
                        None => {
                            let (suite, idx) = &groups[g];
                            let collapsed = self.collapsed.contains(suite);
                            crate::icons::paint(&p, if collapsed { crate::icons::Icon::ChevronRight } else { crate::icons::Icon::ChevronDown }, Rect::from_center_size(pos2(rect.left() + 10.0, cy), vec2(12.0, 12.0)), theme::FAINT);
                            let st = group_state(idx.iter().map(|&i| r.results[i].status));
                            paint_state(&p, pos2(rect.left() + 27.0, cy), 5.5, st);
                            let name = if suite.is_empty() { file_name(&r.request.file).to_string() } else { suite.clone() };
                            let g2 = p.text(pos2(rect.left() + 40.0, cy), Align2::LEFT_CENTER, name, widgets::medium(12.5), theme::TEXT);
                            let ms: f64 = idx.iter().filter_map(|&i| r.results[i].ms).sum();
                            let fails = idx.iter().filter(|&&i| r.results[i].status == Status::Failed).count();
                            let info = if fails > 0 { tr!("{} / {} en échec", fails, idx.len()) } else { tr!("{} tests", idx.len()) };
                            p.text(pos2(g2.right() + 10.0, cy), Align2::LEFT_CENTER, info, FontId::proportional(11.5), theme::FAINT);
                            if ms > 0.0 {
                                p.text(pos2(rect.right() - 8.0, cy), Align2::RIGHT_CENTER, duration(ms), FontId::proportional(11.5), theme::FAINT);
                            }
                            if resp.clicked() {
                                if collapsed {
                                    self.collapsed.remove(suite);
                                } else {
                                    self.collapsed.insert(suite.clone());
                                }
                            }
                        }
                        Some(i) => {
                            let t = &r.results[i];
                            paint_state(&p, pos2(rect.left() + 34.0, cy), 5.5, state(t.status));
                            let color = if t.status == Status::Skipped { theme::FAINT } else { theme::TEXT };
                            p.text(pos2(rect.left() + 47.0, cy), Align2::LEFT_CENTER, &t.name, FontId::proportional(12.5), color);
                            if let Some(ms) = t.ms {
                                p.text(pos2(rect.right() - 8.0, cy), Align2::RIGHT_CENTER, duration(ms), FontId::proportional(11.5), theme::FAINT);
                            }
                            if resp.clicked() {
                                self.selected = Some(i);
                            }
                            if resp.double_clicked() {
                                open = Some(i);
                            }
                        }
                    }
                }
            });
        });
        if let Some(i) = open {
            let t = &r.results[i];
            let file = t.file.as_ref().and_then(|f| map_path(root, &r.cwd, &f.to_string_lossy())).unwrap_or_else(|| r.request.file.clone());
            let line = t.line.filter(|_| t.file.is_some() && r.framework != Some(Framework::Cargo)).or_else(|| find_def(&file, t)).unwrap_or(0);
            action = Some(Action::Open(file, line));
        }
        // ---- détail du test choisi
        ui.scope_builder(egui::UiBuilder::new().max_rect(right), |ui| {
            let Some(res) = self.selected.and_then(|i| r.results.get(i)) else {
                ui.label(egui::RichText::new(if r.running { t("En cours…") } else { t("Choisissez un test pour voir son détail (double clic : aller au test)") }).size(12.5).color(theme::FAINT));
                return;
            };
            egui::ScrollArea::vertical().id_salt("tests-detail").auto_shrink([false, false]).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 18.0), Sense::hover());
                    paint_state(ui.painter(), rect.center(), 6.0, state(res.status));
                    let title = if res.suite.is_empty() { res.name.clone() } else { format!("{} › {}", res.suite, res.name) };
                    ui.label(egui::RichText::new(title).size(13.0).color(theme::TEXT).strong());
                    if let Some(ms) = res.ms {
                        ui.label(egui::RichText::new(duration(ms)).size(12.0).color(theme::FAINT));
                    }
                });
                if !res.message.is_empty() {
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(&res.message).size(12.5).color(if res.status == Status::Failed { theme::DANGER } else { theme::MUTED }));
                }
                if res.expected.is_some() || res.actual.is_some() {
                    ui.add_space(6.0);
                    diff_box(ui, res.expected.as_deref().unwrap_or(""), res.actual.as_deref().unwrap_or(""));
                }
                let mut fr = frames(&res.details);
                if let (Some(f), Some(l)) = (&res.file, res.line)
                    && r.framework == Some(Framework::Cargo)
                {
                    fr.insert(0, (f.to_string_lossy().into_owned(), l));
                    fr.dedup();
                }
                if !fr.is_empty() {
                    ui.add_space(6.0);
                    ui.label(egui::RichText::new(t("Pile d'appels")).size(11.5).color(theme::MUTED).strong());
                    for (f, l) in fr.iter().take(40) {
                        let mapped = map_path(root, &r.cwd, f);
                        let shown = mapped.as_ref().map_or_else(|| f.clone(), |m| m.strip_prefix(root).unwrap_or(m).to_string_lossy().into_owned());
                        let vendor = shown.contains("vendor/") || shown.contains("node_modules/") || shown.starts_with("/rustc/");
                        let color = if mapped.is_none() || vendor { theme::FAINT } else { theme::ACCENT_TEXT };
                        let resp = ui.add(egui::Label::new(egui::RichText::new(format!("{shown}:{}", l + 1)).monospace().size(12.0).color(color)).sense(Sense::click()));
                        if let Some(m) = mapped {
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                action = Some(Action::Open(m, *l));
                            }
                        }
                    }
                }
                if !res.details.is_empty() {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(egui::RichText::new(&res.details).monospace().size(12.0).color(theme::MUTED)).selectable(true));
                }
            });
        });
        action
    }
}

/// L'état d'une marque d'après les résultats.
fn state_of(m: &Mark, path: &Path, results: &[TestResult]) -> TestState {
    let fname = file_name(path);
    let same_file = |r: &TestResult| r.file.as_ref().is_none_or(|f| file_name(f) == fname);
    let suite_has = |suite: &str, s: &str| suite == s || suite.ends_with(&format!("\\{s}")) || suite.ends_with(&format!("::{s}")) || suite.ends_with(&format!(" › {s}")) || suite.starts_with(&format!("{s} › ")) || suite.contains(&format!(" › {s} › "));
    let matching: Vec<Status> = results
        .iter()
        .filter(|r| same_file(r))
        .filter(|r| {
            if m.suite {
                suite_has(&r.suite, &m.name)
            } else {
                let base = r.name.split(" with data set").next().unwrap_or(&r.name);
                (base == m.name || r.name == m.name) && m.parent.as_deref().is_none_or(|p| r.suite.is_empty() || suite_has(&r.suite, p))
            }
        })
        .map(|r| r.status)
        .collect();
    if matching.is_empty() {
        return TestState::Idle;
    }
    group_state(matching.into_iter())
}

fn group_state(it: impl Iterator<Item = Status>) -> TestState {
    let mut s = TestState::Idle;
    for st in it {
        match st {
            Status::Failed => return TestState::Failed,
            Status::Running => s = TestState::Running,
            Status::Passed if s == TestState::Idle => s = TestState::Passed,
            _ => {}
        }
    }
    s
}

fn state(s: Status) -> TestState {
    match s {
        Status::Running => TestState::Running,
        Status::Passed => TestState::Passed,
        Status::Failed => TestState::Failed,
        Status::Skipped => TestState::Skipped,
    }
}

/// Les résultats groupés par suite, dans l'ordre d'arrivée.
fn group(results: &[TestResult]) -> Vec<(String, Vec<usize>)> {
    let mut out: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, r) in results.iter().enumerate() {
        match out.iter_mut().find(|g| g.0 == r.suite) {
            Some(g) => g.1.push(i),
            None => out.push((r.suite.clone(), vec![i])),
        }
    }
    out
}

fn duration(ms: f64) -> String {
    if ms >= 1000.0 { format!("{:.2} s", ms / 1000.0) } else { format!("{} ms", ms.round() as u64) }
}

/// Attendu et obtenu côte à côte, les lignes différentes teintées.
fn diff_box(ui: &mut Ui, expected: &str, actual: &str) {
    let (e, a): (Vec<&str>, Vec<&str>) = (expected.lines().collect(), actual.lines().collect());
    let w = (ui.available_width() - 12.0) / 2.0;
    ui.horizontal_top(|ui| {
        for (title, lines, other, tint) in [(t("Attendu"), &e, &a, theme::SUCCESS), (t("Obtenu"), &a, &e, theme::DANGER)] {
            egui::Frame::new().fill(theme::SOLID).stroke(Stroke::new(1.0, theme::BORDER)).corner_radius(6).inner_margin(8).show(ui, |ui| {
                ui.set_width(w - 18.0);
                ui.label(egui::RichText::new(title).size(11.5).color(tint).strong());
                for (k, l) in lines.iter().enumerate() {
                    let differs = other.get(k) != Some(l);
                    let text = egui::RichText::new(if l.is_empty() { " " } else { l }).monospace().size(12.0);
                    let text = if differs { text.color(theme::TEXT).background_color(widgets::alpha(tint, 0.18)) } else { text.color(theme::MUTED) };
                    ui.add(egui::Label::new(text).wrap());
                }
            });
        }
    });
}

#[derive(Clone, Copy)]
enum ToolGlyph {
    Rerun,
    RerunFailed,
    Stop,
    Raw(bool),
    Close,
}

/// Un petit bouton d'outil dessiné (24×22).
fn tool(ui: &mut Ui, id: &str, glyph: ToolGlyph, tip: &str, enabled: bool) -> bool {
    let r = ui.allocate_exact_size(vec2(26.0, 22.0), Sense::hover()).0;
    let resp = ui.interact(r, ui.scope_id().with(("tests-tool", id)), if enabled { Sense::click() } else { Sense::hover() });
    let h = widgets::ease(ui.ctx(), resp.id, enabled && resp.hovered());
    let p = ui.painter();
    let on = matches!(glyph, ToolGlyph::Raw(true));
    if on {
        p.rect_filled(r, 5.0, theme::mix(theme::FIELD, theme::ACCENT, 0.24));
    } else if h > 0.0 {
        p.rect_filled(r, 5.0, theme::RAISE.gamma_multiply(h));
    }
    let base = if !enabled { theme::FAINT.gamma_multiply(0.6) } else { theme::mix(theme::MUTED, theme::TEXT, h) };
    let c = r.center();
    let stroke = Stroke::new(1.6, base);
    match glyph {
        ToolGlyph::Rerun | ToolGlyph::RerunFailed => {
            let color = if !enabled {
                base
            } else if matches!(glyph, ToolGlyph::RerunFailed) {
                theme::DANGER
            } else {
                theme::SUCCESS
            };
            run_triangle(p, c - vec2(1.0, 0.0), 5.0, color);
            if matches!(glyph, ToolGlyph::RerunFailed) {
                p.circle_filled(c + vec2(6.0, 5.0), 2.6, color);
            }
        }
        ToolGlyph::Stop => {
            p.rect_filled(Rect::from_center_size(c, vec2(9.0, 9.0)), 1.5, if enabled { theme::DANGER } else { base });
        }
        ToolGlyph::Raw(_) => {
            for k in 0..3 {
                let y = c.y - 4.0 + k as f32 * 4.0;
                p.line_segment([pos2(c.x - 6.0, y), pos2(c.x + if k == 2 { 2.0 } else { 6.0 }, y)], stroke);
            }
        }
        ToolGlyph::Close => widgets::close_cross(p, c, 4.0, base),
    }
    resp.on_hover_text(tip).clicked() && enabled
}

pub fn run_triangle(p: &egui::Painter, c: Pos2, h: f32, color: Color32) {
    p.add(Shape::convex_polygon(vec![pos2(c.x - h * 0.75, c.y - h), pos2(c.x + h, c.y), pos2(c.x - h * 0.75, c.y + h)], color, Stroke::NONE));
}

/// ▶ (pas encore lancé), ✓ vert, ✗ rouge, ou un anneau pendant l'exécution.
pub fn paint_state(p: &egui::Painter, c: Pos2, r: f32, s: TestState) {
    match s {
        TestState::Idle => run_triangle(p, c, r * 0.9, theme::SUCCESS),
        TestState::Skipped => {
            p.circle_stroke(c, r * 0.8, Stroke::new(1.3, theme::FAINT));
            p.line_segment([c - vec2(r * 0.4, 0.0), c + vec2(r * 0.4, 0.0)], Stroke::new(1.3, theme::FAINT));
        }
        TestState::Running => {
            p.circle_stroke(c, r * 0.85, Stroke::new(1.6, widgets::alpha(theme::ACCENT_TEXT, 0.35)));
            let pts: Vec<Pos2> = (0..=8).map(|k| {
                let a = -std::f32::consts::FRAC_PI_2 + k as f32 * 0.25;
                c + vec2(a.cos(), a.sin()) * r * 0.85
            }).collect();
            p.add(Shape::line(pts, Stroke::new(1.8, theme::ACCENT_TEXT)));
        }
        TestState::Passed => {
            let st = Stroke::new(r * 0.36, theme::SUCCESS);
            p.add(Shape::line(vec![c + vec2(-r * 0.8, 0.0), c + vec2(-r * 0.2, r * 0.6), c + vec2(r * 0.85, -r * 0.65)], st));
        }
        TestState::Failed => {
            let st = Stroke::new(r * 0.36, theme::DANGER);
            let d = r * 0.65;
            p.line_segment([c + vec2(-d, -d), c + vec2(d, d)], st);
            p.line_segment([c + vec2(-d, d), c + vec2(d, -d)], st);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teamcity_lines() {
        let (ev, a) = parse_teamcity("##teamcity[testFailed name='testAdd' message='Failed asserting that 3 is identical to 4.' details=' /app/tests/MathTest.php:12|n' expected='4' actual='3' type='comparisonFailure' flowId='42']").unwrap();
        assert_eq!(ev, "testFailed");
        assert_eq!(a.iter().find(|x| x.0 == "details").unwrap().1, " /app/tests/MathTest.php:12\n");
        assert_eq!(a.iter().find(|x| x.0 == "expected").unwrap().1, "4");
        let (_, a) = parse_teamcity("##teamcity[testStarted name='it |'quotes|' |[x|]' flowId='1']").unwrap();
        assert_eq!(a[0].1, "it 'quotes' [x]");
        assert!(parse_teamcity("PHPUnit 11.0").is_none());
    }

    #[test]
    fn phpunit_run() {
        let out = "\
##teamcity[testCount count='3' flowId='1']
##teamcity[testSuiteStarted name='/app/phpunit.xml' flowId='1']
##teamcity[testSuiteStarted name='App\\MathTest' locationHint='php_qn:///app/tests/MathTest.php::\\App\\MathTest' flowId='1']
##teamcity[testStarted name='testAdd' locationHint='php_qn:///app/tests/MathTest.php::\\App\\MathTest::testAdd' flowId='1']
##teamcity[testFinished name='testAdd' duration='3' flowId='1']
##teamcity[testStarted name='testSub' locationHint='php_qn:///app/tests/MathTest.php::\\App\\MathTest::testSub' flowId='1']
##teamcity[testFailed name='testSub' message='Failed asserting that 1 matches expected 2.' details='/app/tests/MathTest.php:17|n' duration='1' type='comparisonFailure' actual='1' expected='2' flowId='1']
##teamcity[testFinished name='testSub' duration='1' flowId='1']
##teamcity[testStarted name='testSkip' locationHint='php_qn:///app/tests/MathTest.php::\\App\\MathTest::testSkip' flowId='1']
##teamcity[testIgnored name='testSkip' message='later' duration='0' flowId='1']
##teamcity[testFinished name='testSkip' duration='0' flowId='1']
##teamcity[testSuiteFinished name='App\\MathTest' flowId='1']";
        let mut run = Run::new(Request { root: "/app".into(), file: "/app/tests/MathTest.php".into(), scope: Scope::File, command: None });
        run.framework = Some(Framework::PhpUnit);
        for l in out.lines() {
            run.feed(l);
        }
        assert_eq!(run.total, Some(3));
        assert_eq!(run.counts(), (1, 1, 1));
        let f = &run.results[1];
        assert_eq!((f.suite.as_str(), f.full.as_str()), ("App\\MathTest", "App\\MathTest::testSub"));
        assert_eq!((f.expected.as_deref(), f.actual.as_deref()), (Some("2"), Some("1")));
        assert_eq!(frames(&f.details), vec![("/app/tests/MathTest.php".to_string(), 16)]);
        assert_eq!(run.results[0].ms, Some(3.0));
        // Les marques de la gouttière suivent les résultats.
        let marks = scan(Path::new("/app/tests/MathTest.php"), "<?php\nnamespace App;\nfinal class MathTest extends TestCase\n{\n    public function testAdd(): void {}\n    #[Test]\n    public function sub(): void {}\n    public function testSub(): void {}\n    private function helper() {}\n}\n");
        let names: Vec<&str> = marks.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["MathTest", "testAdd", "sub", "testSub"]);
        let st = Tests { run: Some(Arc::new(Mutex::new(run))), ..Default::default() }.states(Path::new("/app/tests/MathTest.php"), &marks);
        assert_eq!(st.iter().map(|s| s.1).collect::<Vec<_>>(), [TestState::Failed, TestState::Passed, TestState::Idle, TestState::Failed]);
    }

    #[test]
    fn cargo_run() {
        let out = "\
   Compiling demo v0.1.0
running 3 tests
test tests::adds ... ok
test tests::fails ... FAILED
test tests::later ... ignored

failures:

---- tests::fails stdout ----

thread 'tests::fails' panicked at src/lib.rs:14:9:
assertion `left == right` failed
  left: 3
 right: 4
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace


failures:
    tests::fails

test result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s";
        let mut run = Run::new(Request { root: "/c".into(), file: "/c/src/lib.rs".into(), scope: Scope::File, command: None });
        run.framework = Some(Framework::Cargo);
        for l in out.lines() {
            run.feed(l);
        }
        assert_eq!(run.total, Some(3));
        assert_eq!(run.counts(), (1, 1, 1));
        let f = &run.results[1];
        assert_eq!((f.suite.as_str(), f.name.as_str()), ("tests", "fails"));
        assert_eq!(f.message, "assertion `left == right` failed");
        assert_eq!((f.expected.as_deref(), f.actual.as_deref()), (Some("4"), Some("3")));
        assert_eq!((f.file.as_deref(), f.line), (Some(Path::new("src/lib.rs")), Some(13)));
        let old = parse_panic("thread 'x' panicked at 'boom', src/a.rs:3:5");
        assert_eq!((old.message.as_str(), old.line), ("boom", Some(2)));
    }

    #[test]
    fn jest_and_vitest_json() {
        let json = r#"{"numTotalTests":2,"testResults":[{"name":"/p/sum.test.js","status":"failed","message":"","assertionResults":[
            {"ancestorTitles":["sum"],"title":"adds","fullName":"sum adds","status":"passed","duration":2,"failureMessages":[],"location":{"line":3,"column":3}},
            {"ancestorTitles":["sum"],"title":"breaks","fullName":"sum breaks","status":"failed","duration":5,"failureMessages":["Error: \u001b[2mexpect(\u001b[22mreceived).toBe(expected)\n\nExpected: \u001b[32m4\u001b[39m\nReceived: \u001b[31m3\u001b[39m\n    at Object.<anonymous> (/p/sum.test.js:7:15)"],"location":{"line":6,"column":3}}]},
            {"name":"/p/broken.test.js","status":"failed","message":"SyntaxError: Unexpected token","assertionResults":[]}]}"#;
        let (r, problems) = parse_jest_json(json).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!((r[1].suite.as_str(), r[1].full.as_str(), r[1].line), ("sum", "sum breaks", Some(5)));
        assert_eq!((r[1].expected.as_deref(), r[1].actual.as_deref()), (Some("4"), Some("3")));
        assert_eq!(frames(&r[1].details), vec![("/p/sum.test.js".to_string(), 6)]);
        assert!(problems.contains("SyntaxError"));
        let (e, a) = expect_received("AssertionError: expected 3 to be 4 // Object.is equality\n\n- Expected\n+ Received\n\n- 4\n+ 3\n\n ❯ sum.test.js:7:15");
        assert_eq!((e.as_deref(), a.as_deref()), (Some("4"), Some("3")));
    }

    #[test]
    fn gutter_marks() {
        let js = "describe('sum', () => {\n  it('adds', () => {});\n  test.skip(\"later\", () => {});\n});\ntest('top', () => {});\n";
        let m = scan(Path::new("/p/sum.test.ts"), js);
        assert_eq!(m.iter().map(|m| (m.line, m.suite, m.name.as_str(), m.parent.as_deref())).collect::<Vec<_>>(), [(0, true, "sum", None), (1, false, "adds", Some("sum")), (2, false, "later", Some("sum")), (4, false, "top", None)]);
        assert!(scan(Path::new("/p/sum.ts"), js).is_empty());
        let rs = "fn a() {}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() {\n        assert_eq!(1, 1);\n    }\n    mod inner {\n        #[test]\n        #[should_panic]\n        fn deep() {}\n    }\n}\n";
        let m = scan(Path::new("/c/src/lib.rs"), rs);
        assert_eq!(m.iter().map(|m| (m.line, m.suite, m.name.as_str(), m.module.as_str())).collect::<Vec<_>>(), [(2, true, "tests", ""), (5, false, "adds", "tests"), (8, true, "inner", "tests"), (11, false, "deep", "tests::inner")]);
        let pest = "<?php\n\ntest('sums', function () {\n    expect(1)->toBe(1);\n});\n\nit('works', fn () => true);\n";
        let m = scan(Path::new("/p/tests/Unit/SumTest.php"), pest);
        assert_eq!(m.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["sums", "it works"]);
        assert!(scan(Path::new("/p/src/Model.php"), "<?php\nclass Model extends Base {\n public function testX() {}\n}\n").is_empty());
    }

    #[test]
    fn plans() {
        let dir = std::env::temp_dir().join(format!("tenet-plan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/net")).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname='x'\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "").unwrap();
        let mark = Mark { line: 0, suite: false, name: "adds".into(), parent: Some("tests".into()), module: "tests".into() };
        let p = plan(&Request { root: dir.clone(), file: dir.join("src/net/http.rs"), scope: Scope::Only(mark), command: None }).unwrap();
        assert_eq!(p.args, ["test", "--color", "never", "--lib", "--", "net::http::tests::adds", "--exact", "--color", "never"]);
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("composer.json"), "{}").unwrap();
        let p = plan(&Request { root: dir.clone(), file: dir.join("tests/FooTest.php"), scope: Scope::File, command: Some("docker compose exec -T php vendor/bin/phpunit".into()) }).unwrap();
        assert_eq!((p.framework, p.shell.is_some()), (Framework::PhpUnit, true));
        assert_eq!(p.args.last().unwrap(), "tests/FooTest.php");
        assert!(plan(&Request { root: dir.clone(), file: dir.join("tests/FooTest.php"), scope: Scope::File, command: None }).is_err());
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(map_path(Path::new(env!("CARGO_MANIFEST_DIR")), Path::new("/"), "/var/www/app/src/testrun.rs"), Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testrun.rs")));
    }
}
