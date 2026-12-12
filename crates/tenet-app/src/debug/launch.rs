//! Ce que `Maj-F9` lance, sans fichier de configuration : le langage du fichier, son
//! interpréteur (venv Python, node du projet, php local ou du conteneur), le test sous le
//! curseur, et la configuration de lancement de l'adaptateur DAP qui va avec.
//!
//! Tout ici peut être lent (docker, `python -c`, `php -m`) : appelé sur le fil de la session.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::i18n::{t, tr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Python,
    Js,
    Php,
    Rust,
}

pub fn lang_of(path: &Path) -> Option<Lang> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "py" | "pyw" => Lang::Python,
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" => Lang::Js,
        "php" | "phtml" | "inc" => Lang::Php,
        "rs" => Lang::Rust,
        _ => return None,
    })
}

/// Les adaptateurs (un par famille de langages).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adapter {
    Debugpy,
    JsDebug,
    PhpDebug,
    CodeLldb,
}

impl Adapter {
    /// L'outil de `tools.rs` qui le fournit.
    pub fn tool(self) -> &'static str {
        match self {
            Adapter::Debugpy => "debugpy",
            Adapter::JsDebug => "js-debug",
            Adapter::PhpDebug => "php-debug",
            Adapter::CodeLldb => "codelldb",
        }
    }

    /// `adapterID` de `initialize`.
    pub fn id(self) -> &'static str {
        match self {
            Adapter::Debugpy => "debugpy",
            Adapter::JsDebug => "pwa-node",
            Adapter::PhpDebug => "php",
            Adapter::CodeLldb => "lldb",
        }
    }

    pub fn why(self) -> &'static str {
        match self {
            Adapter::Debugpy => "Déboguer le Python",
            Adapter::JsDebug => "Déboguer le JavaScript et le TypeScript",
            Adapter::PhpDebug => "Déboguer le PHP (Xdebug)",
            Adapter::CodeLldb => "Déboguer le Rust",
        }
    }
}

/// Compiler avant de déboguer (Rust) : `cargo build` ou `cargo test --no-run`, puis prendre le
/// programme dans les messages JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct Build {
    pub dir: PathBuf,
    pub args: Vec<String>,
    /// Le fichier débogué : choisit le binaire quand il y en a plusieurs.
    pub file: PathBuf,
    pub test: bool,
}

/// Un débogage prêt à partir.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub label: String,
    pub adapter: Adapter,
    /// « launch » ou « attach ».
    pub request: String,
    pub config: Value,
    pub root: PathBuf,
    pub build: Option<Build>,
    /// Python : l'interpréteur (lance aussi l'adaptateur).
    pub python: Option<PathBuf>,
    /// PHP : la commande qui dit si Xdebug est chargé (`php -m`), lancée avant.
    pub xdebug_check: Option<Vec<String>>,
    /// PHP : attendre les connexions d'Xdebug (requêtes web) au lieu de lancer un script.
    pub listen: bool,
    /// Remarques écrites dans la console au départ (correspondances de chemins…).
    pub notes: Vec<String>,
}

impl Plan {
    fn new(label: String, adapter: Adapter, config: Value, root: &Path) -> Plan {
        Plan { label, adapter, request: "launch".into(), config, root: root.to_path_buf(), build: None, python: None, xdebug_check: None, listen: false, notes: Vec::new() }
    }
}

/// Le facultatif `.tenet/debug.json`.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct DebugJson {
    pub configurations: Vec<Value>,
    pub php: PhpOptions,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PhpOptions {
    /// Le service compose où tourne PHP.
    pub service: Option<String>,
    /// L'adresse de Tenet vue du conteneur (xdebug.client_host).
    pub client_host: Option<String>,
    /// Port d'écoute des requêtes web (9003).
    pub port: Option<u16>,
    /// Ne pas utiliser Docker même si un conteneur tourne.
    pub local: bool,
}

pub fn debug_json(root: &Path) -> Result<DebugJson, String> {
    let p = root.join(".tenet/debug.json");
    match std::fs::read_to_string(&p) {
        Ok(text) => serde_json::from_str(&strip_comments(&text)).map_err(|e| tr!(".tenet/debug.json illisible : {}", e)),
        Err(_) => Ok(DebugJson::default()),
    }
}

/// Retire les commentaires `//` et `/* */` (hors chaînes) : launch.json en a souvent.
fn strip_comments(s: &str) -> String {
    let (mut out, mut it) = (String::with_capacity(s.len()), s.chars().peekable());
    let mut in_str = false;
    while let Some(c) = it.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                out.extend(it.next());
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
            out.push(c);
        } else if c == '/' && it.peek() == Some(&'/') {
            for d in it.by_ref() {
                if d == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && it.peek() == Some(&'*') {
            it.next();
            let mut prev = ' ';
            for d in it.by_ref() {
                if prev == '*' && d == '/' {
                    break;
                }
                prev = d;
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Ce qu'on demande à déboguer : le fichier de l'onglet, la ligne du curseur, son texte.
#[derive(Clone, Debug)]
pub struct Request {
    pub root: PathBuf,
    pub file: Option<PathBuf>,
    pub line: usize,
    pub text: String,
    /// Écouter les connexions Xdebug plutôt que lancer.
    pub listen: bool,
}

/// Trouve quoi lancer.
pub fn plan(req: &Request) -> Result<Plan, String> {
    let root = &req.root;
    let cfg = debug_json(root)?;
    if req.listen {
        return php_listen(root, &cfg.php);
    }
    let Some(file) = req.file.as_deref() else {
        return first_configuration(root, None, &cfg).unwrap_or_else(|| Err(t("Ouvrez le fichier à déboguer (Python, JavaScript, TypeScript, PHP ou Rust).").into()));
    };
    let Some(lang) = lang_of(file) else {
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name == "package.json"
            && let Some(s) = crate::scripts::scripts_in(file, &req.text, root).into_iter().rev().find(|s| s.line <= req.line)
        {
            return Ok(node_script(root, &s));
        }
        return first_configuration(root, Some(file), &cfg).unwrap_or_else(|| Err(tr!("Tenet ne sait pas déboguer « {} » : Python, JavaScript, TypeScript, PHP et Rust seulement (ou une configuration dans .tenet/debug.json).", name)));
    };
    // Le test sous le curseur (les ▶ de la gouttière).
    let test = test_at(file, &req.text, req.line);
    match lang {
        Lang::Python => python(root, file, test.as_ref()),
        Lang::Js => node(root, file, test.as_ref()),
        Lang::Php => php(root, file, test.as_ref(), &cfg.php),
        Lang::Rust => rust(root, file, test.as_ref()),
    }
}

/// Le test (ou la classe de tests) qui contient la ligne.
#[derive(Clone, Debug, PartialEq)]
pub struct Test {
    pub name: String,
    pub suite: bool,
    pub parent: Option<String>,
    pub module: String,
}

pub fn test_at(file: &Path, text: &str, line: usize) -> Option<Test> {
    if lang_of(file) == Some(Lang::Python) {
        return python_test_at(file, text, line);
    }
    if !crate::testrun::candidate(file) {
        return None;
    }
    let marks = crate::testrun::scan(file, text);
    // Le dernier test qui commence au-dessus ; une suite seulement si on est sur sa ligne
    // ou qu'aucun test ne précède.
    let m = marks.iter().rev().find(|m| m.line <= line && (!m.suite || m.line == line)).or_else(|| marks.iter().rev().find(|m| m.line <= line))?;
    Some(Test { name: m.name.clone(), suite: m.suite, parent: m.parent.clone(), module: m.module.clone() })
}

/// pytest : `def test_…` (et sa classe `Test…`) au-dessus du curseur, dans un fichier de tests.
fn python_test_at(file: &Path, text: &str, line: usize) -> Option<Test> {
    let name = file.file_name()?.to_str()?;
    if !(name.starts_with("test_") || name.ends_with("_test.py")) {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut func: Option<(usize, String, usize)> = None;
    for l in (0..=line.min(lines.len().saturating_sub(1))).rev() {
        let s = lines[l];
        let indent = s.len() - s.trim_start().len();
        let tr = s.trim_start();
        let def = tr.strip_prefix("async def ").or_else(|| tr.strip_prefix("def "));
        if func.is_none()
            && let Some(rest) = def
        {
            let n: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if n.starts_with("test") {
                func = Some((l, n, indent));
                if indent == 0 {
                    break;
                }
                continue;
            }
        }
        if let Some((_, _, fi)) = &func
            && indent < *fi
            && let Some(rest) = tr.strip_prefix("class ")
        {
            let c: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            return func.map(|(_, n, _)| Test { name: n, suite: false, parent: Some(c), module: String::new() });
        }
        if func.is_none()
            && indent == 0
            && let Some(rest) = tr.strip_prefix("class ")
        {
            let c: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            return c.starts_with("Test").then(|| Test { name: c, suite: true, parent: None, module: String::new() });
        }
    }
    func.map(|(_, n, _)| Test { name: n, suite: false, parent: None, module: String::new() })
}

fn file_label(file: &Path) -> String {
    file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn label(file: &Path, test: Option<&Test>) -> String {
    match test {
        Some(t) => format!("{} › {}", file_label(file), t.name),
        None => file_label(file),
    }
}

// ---------------------------------------------------------------- Python

/// L'interpréteur du projet : son venv, `$VIRTUAL_ENV`, sinon celui du système.
pub fn python_for(root: &Path) -> Option<PathBuf> {
    let rel = if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" };
    for venv in [".venv", "venv", "env", ".env"] {
        let p = root.join(venv).join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(v) = std::env::var_os("VIRTUAL_ENV").map(PathBuf::from).map(|v| v.join(rel)).filter(|p| p.is_file()) {
        return Some(v);
    }
    ["python3", "python", "py"].iter().find_map(|n| crate::platform::which(n))
}

fn python(root: &Path, file: &Path, test: Option<&Test>) -> Result<Plan, String> {
    let py = python_for(root).ok_or_else(|| t("Aucun interpréteur Python : créez un venv (python3 -m venv .venv) ou installez Python.").to_string())?;
    let mut config = json!({
        "type": "python",
        "name": label(file, test),
        "python": py,
        "cwd": root,
        "console": "internalConsole",
        "redirectOutput": true,
        "justMyCode": true,
        "subProcess": false,
        "showReturnValue": true,
    });
    match test {
        Some(t) => {
            let mut id = file.to_string_lossy().into_owned();
            if let Some(p) = &t.parent {
                id.push_str("::");
                id.push_str(p);
            }
            id.push_str("::");
            id.push_str(&t.name);
            config["module"] = json!("pytest");
            config["args"] = json!([id, "-q", "-p", "no:cacheprovider"]);
        }
        None => {
            config["program"] = json!(file);
        }
    }
    let mut plan = Plan::new(label(file, test), Adapter::Debugpy, config, root);
    plan.python = Some(py);
    Ok(plan)
}

// ---------------------------------------------------------------- JavaScript

fn js_base(name: String, cwd: &Path) -> Value {
    json!({
        "type": "pwa-node",
        "name": name,
        "cwd": cwd,
        "console": "internalConsole",
        "outputCapture": "std",
        "sourceMaps": true,
        "skipFiles": ["<node_internals>/**"],
    })
}

fn node(root: &Path, file: &Path, test: Option<&Test>) -> Result<Plan, String> {
    let cwd = crate::testrun::nearest(root, file, &["package.json"]).unwrap_or_else(|| root.to_path_buf());
    let mut config = js_base(label(file, test), &cwd);
    match test {
        Some(test) => {
            let pkg = std::fs::read_to_string(cwd.join("package.json")).unwrap_or_default();
            let vitest = cwd.join("node_modules/vitest/vitest.mjs");
            let jest = cwd.join("node_modules/jest/bin/jest.js");
            let pattern = if test.suite { regex::escape(&test.name) } else { format!("{}$", regex::escape(&test.name)) };
            if vitest.is_file() && (pkg.contains("vitest") || !jest.is_file()) {
                config["program"] = json!(vitest);
                config["args"] = json!(["run", "--no-file-parallelism", "-t", pattern, file]);
            } else if jest.is_file() {
                config["program"] = json!(jest);
                config["args"] = json!(["--runInBand", "--watchAll=false", "-t", pattern, file]);
            } else {
                return Err(t("Ni Jest ni Vitest dans node_modules : npm install ?").into());
            }
        }
        None => {
            config["program"] = json!(file);
            // TypeScript : tsx du projet s'il y est ; sinon Node (23.6 et plus) retire les types.
            let ts = matches!(file.extension().and_then(|e| e.to_str()), Some("ts" | "mts" | "cts" | "tsx"));
            let tsx = cwd.join("node_modules/.bin").join(if cfg!(windows) { "tsx.cmd" } else { "tsx" });
            if ts && tsx.is_file() {
                config["runtimeExecutable"] = json!(tsx);
            }
        }
    }
    Ok(Plan::new(label(file, test), Adapter::JsDebug, config, root))
}

fn node_script(root: &Path, s: &crate::scripts::Script) -> Plan {
    let mut config = js_base(format!("{} run {}", s.tool, s.name), &s.dir);
    config["runtimeExecutable"] = json!(s.tool);
    config["runtimeArgs"] = json!(["run", s.name]);
    Plan::new(format!("{} run {}", s.tool, s.name), Adapter::JsDebug, config, root)
}

// ---------------------------------------------------------------- PHP

/// Les réglages d'Xdebug passés en ligne de commande : rien à écrire dans php.ini.
fn xdebug_args(client_host: &str) -> Vec<String> {
    vec!["-dxdebug.mode=debug".into(), "-dxdebug.start_with_request=yes".into(), format!("-dxdebug.client_host={client_host}"), "-dxdebug.client_port=${port}".into()]
}

/// PHPUnit / Pest sous le curseur : les arguments après le programme.
fn php_test_args(cwd: &Path, file: &str, test: &Test) -> Option<(String, Vec<String>)> {
    let (bin, pest) = if cwd.join("vendor/bin/pest").exists() {
        ("vendor/bin/pest", true)
    } else if cwd.join("vendor/bin/phpunit").exists() {
        ("vendor/bin/phpunit", false)
    } else {
        return None;
    };
    let mut args = vec!["--colors=never".to_string()];
    if !test.suite {
        args.push("--filter".into());
        args.push(if pest { format!("{}$", regex::escape(&test.name)) } else { format!("/::{}\\b/", regex::escape(&test.name)) });
    }
    args.push(file.to_string());
    Some((bin.to_string(), args))
}

fn php(root: &Path, file: &Path, test: Option<&Test>, opts: &PhpOptions) -> Result<Plan, String> {
    let docker = if opts.local { None } else { crate::debug::phpdocker::detect(root, opts.service.as_deref())? };
    let cwd = crate::testrun::nearest(root, file, &["composer.json"]).unwrap_or_else(|| root.to_path_buf());
    let mut config = json!({
        "type": "php",
        "name": label(file, test),
        "port": 0,
        "stopOnEntry": false,
        "xdebugSettings": { "max_children": 200, "max_data": 4096, "max_depth": 1 },
    });
    let mut plan = Plan::new(label(file, test), Adapter::PhpDebug, Value::Null, root);
    match docker {
        Some(d) => {
            let host = opts.client_host.clone().unwrap_or_else(|| d.client_host.clone());
            let remote_file = d.to_remote(file).ok_or_else(|| tr!("« {} » n'est pas monté dans le conteneur {} : aucune correspondance de chemin ne le couvre.", file.display(), d.service))?;
            let remote_cwd = d.to_remote(&cwd).unwrap_or_else(|| d.workdir.clone());
            let mut args: Vec<String> = vec!["compose".into(), "--project-directory".into(), d.project_dir.to_string_lossy().into_owned(), "exec".into(), "-T".into(), "-w".into(), remote_cwd.clone(), d.service.clone(), "php".into()];
            args.extend(xdebug_args(&host));
            match test.and_then(|t| php_test_args(&cwd, &remote_file, t)) {
                Some((bin, rest)) => {
                    args.push(bin);
                    args.extend(rest);
                }
                None => args.push(remote_file),
            }
            config["runtimeExecutable"] = json!("docker");
            config["runtimeArgs"] = json!(args);
            config["hostname"] = json!(d.listen_host);
            config["pathMappings"] = d.path_mappings();
            plan.xdebug_check = Some(vec!["docker".into(), "compose".into(), "--project-directory".into(), d.project_dir.to_string_lossy().into_owned(), "exec".into(), "-T".into(), d.service.clone(), "php".into(), "-m".into()]);
            plan.notes = d.notes();
        }
        None => {
            if crate::platform::which("php").is_none() {
                return Err(t("php est introuvable dans le PATH (ni conteneur Docker du projet qui tourne).").into());
            }
            let mut args = xdebug_args("127.0.0.1");
            config["cwd"] = json!(cwd);
            config["hostname"] = json!("127.0.0.1");
            match test.and_then(|t| php_test_args(&cwd, &file.to_string_lossy(), t)) {
                Some((bin, rest)) => {
                    args.push(bin);
                    args.extend(rest);
                }
                None => config["program"] = json!(file),
            }
            config["runtimeExecutable"] = json!("php");
            config["runtimeArgs"] = json!(args);
            plan.xdebug_check = Some(vec!["php".into(), "-m".into()]);
        }
    }
    plan.config = config;
    Ok(plan)
}

/// Écouter les connexions d'Xdebug (requêtes web), comme le combiné de PhpStorm.
fn php_listen(root: &Path, opts: &PhpOptions) -> Result<Plan, String> {
    let docker = if opts.local { None } else { crate::debug::phpdocker::detect(root, opts.service.as_deref()).unwrap_or(None) };
    let port = opts.port.unwrap_or(9003);
    let mut config = json!({
        "type": "php",
        "name": "Xdebug",
        "port": port,
        "hostname": "127.0.0.1",
        "xdebugSettings": { "max_children": 200, "max_data": 4096, "max_depth": 1 },
    });
    let mut plan = Plan::new(tr!("Écoute Xdebug (port {})", port), Adapter::PhpDebug, Value::Null, root);
    plan.listen = true;
    if let Some(d) = docker {
        config["hostname"] = json!(d.listen_host);
        config["pathMappings"] = d.path_mappings();
        plan.notes = d.notes();
        plan.notes.push(tr!("Xdebug doit se connecter à {}:{} (xdebug.client_host, xdebug.client_port).", opts.client_host.as_deref().unwrap_or(&d.client_host), port));
        plan.xdebug_check = Some(vec!["docker".into(), "compose".into(), "--project-directory".into(), d.project_dir.to_string_lossy().into_owned(), "exec".into(), "-T".into(), d.service.clone(), "php".into(), "-m".into()]);
    }
    plan.config = config;
    Ok(plan)
}

/// Que faire quand `php -m` ne cite pas Xdebug.
pub fn xdebug_missing_help(in_docker: bool) -> String {
    if in_docker {
        [
            t("Xdebug n'est pas installé dans le conteneur. Tenet ne modifie pas vos fichiers ; à ajouter vous-même :"),
            "",
            t("# Dockerfile (cible de développement ; PHP 8.5 demande Xdebug 3.5 ou plus)"),
            "RUN pecl install xdebug && docker-php-ext-enable xdebug",
            "",
            t("Puis reconstruire l'image (docker compose build). Pour les requêtes web, dans un php.ini de développement :"),
            "xdebug.mode = debug",
            "xdebug.start_with_request = yes",
            "xdebug.client_port = 9003",
            "xdebug.log_level = 0",
            t("et xdebug.client_host comme indiqué plus haut."),
        ]
        .join("\n")
    } else {
        let how = if cfg!(target_os = "macos") {
            "pecl install xdebug   (ou : brew install shivammathur/extensions/xdebug@8.4)"
        } else if cfg!(windows) {
            "https://xdebug.org/wizard"
        } else {
            "sudo apt install php-xdebug   ·   sudo pacman -S xdebug   ·   pecl install xdebug"
        };
        format!("{}\n{}\n{}", t("Xdebug n'est pas chargé par php (php -m ne le cite pas). Pour l'installer :"), how, t("puis vérifier avec php -m. Aucun réglage dans php.ini n'est nécessaire pour les scripts : Tenet passe les siens."))
    }
}

// ---------------------------------------------------------------- Rust

fn rust(root: &Path, file: &Path, test: Option<&Test>) -> Result<Plan, String> {
    let dir = crate::testrun::nearest(root, file, &["Cargo.toml"]).ok_or_else(|| t("Pas de Cargo.toml au-dessus du fichier").to_string())?;
    let mut config = json!({
        "type": "lldb",
        "name": label(file, test),
        "cwd": dir,
        "terminal": "console",
        "args": [],
    });
    let mut args = vec!["--message-format=json".to_string()];
    match test {
        Some(t) => {
            let (target, module) = crate::testrun::rust_target(&dir, file);
            args.splice(0..0, ["test".to_string(), "--no-run".to_string()]);
            args.extend(target);
            let inner = if t.module.is_empty() { t.name.clone() } else { format!("{}::{}", t.module, t.name) };
            let path = if module.is_empty() { inner } else { format!("{module}::{inner}") };
            config["args"] = if t.suite { json!([path, "--nocapture", "--test-threads=1"]) } else { json!([path, "--exact", "--nocapture"]) };
        }
        None => args.insert(0, "build".into()),
    }
    let mut plan = Plan::new(label(file, test), Adapter::CodeLldb, config, root);
    plan.build = Some(Build { dir, args, file: file.to_path_buf(), test: test.is_some() });
    Ok(plan)
}

/// Le programme compilé, d'après les messages de `cargo --message-format=json` : celui du
/// fichier s'il en est la racine, sinon le seul (ou le premier) binaire ; pour un test, la cible
/// de test.
pub fn cargo_executable(messages: &str, build: &Build) -> Option<PathBuf> {
    let mut found: Vec<(PathBuf, PathBuf, bool)> = Vec::new(); // (exécutable, src_path, est un bin)
    for line in messages.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v.get("reason").and_then(Value::as_str) != Some("compiler-artifact") {
            continue;
        }
        let Some(exe) = v.get("executable").and_then(Value::as_str) else { continue };
        if v.pointer("/profile/test").and_then(Value::as_bool).unwrap_or(false) != build.test {
            continue;
        }
        let src = v.pointer("/target/src_path").and_then(Value::as_str).unwrap_or("");
        let is_bin = v.pointer("/target/kind").and_then(Value::as_array).is_some_and(|k| k.iter().any(|x| x == "bin"));
        found.push((PathBuf::from(exe), PathBuf::from(src), is_bin));
    }
    if let Some(f) = found.iter().find(|f| f.1 == build.file) {
        return Some(f.0.clone());
    }
    if build.test {
        // Un module de la bibliothèque : la cible de test de lib.rs.
        return found.iter().find(|f| f.1.ends_with("src/lib.rs")).or(found.first()).map(|f| f.0.clone());
    }
    found.iter().find(|f| f.2).map(|f| f.0.clone())
}

// ---------------------------------------------------------------- .tenet/debug.json

/// La première configuration de `.tenet/debug.json`, variables remplacées.
fn first_configuration(root: &Path, file: Option<&Path>, cfg: &DebugJson) -> Option<Result<Plan, String>> {
    let c = cfg.configurations.first()?;
    Some(from_configuration(root, file, c))
}

pub fn from_configuration(root: &Path, file: Option<&Path>, c: &Value) -> Result<Plan, String> {
    let mut c = substitute(c, root, file);
    let ty = c.get("type").and_then(Value::as_str).unwrap_or("").to_string();
    let adapter = match ty.as_str() {
        "python" | "debugpy" => Adapter::Debugpy,
        "node" | "pwa-node" | "node-terminal" | "chrome" | "pwa-chrome" | "msedge" | "pwa-msedge" => Adapter::JsDebug,
        "php" | "xdebug" => Adapter::PhpDebug,
        "lldb" | "codelldb" | "rust" => Adapter::CodeLldb,
        other => return Err(tr!(".tenet/debug.json : type « {} » inconnu (python, node, chrome, php, lldb).", other)),
    };
    if adapter == Adapter::JsDebug {
        let pwa = match ty.as_str() {
            "chrome" => "pwa-chrome",
            "msedge" => "pwa-msedge",
            "node" | "node-terminal" => "pwa-node",
            t => t,
        };
        c["type"] = json!(pwa);
        if c.get("console").is_none() {
            c["console"] = json!("internalConsole");
        }
    }
    if adapter == Adapter::Debugpy && c.get("console").is_none() {
        c["console"] = json!("internalConsole");
    }
    let name = c.get("name").and_then(Value::as_str).unwrap_or(&ty).to_string();
    let mut plan = Plan::new(name, adapter, c.clone(), root);
    plan.request = c.get("request").and_then(Value::as_str).unwrap_or("launch").to_string();
    if adapter == Adapter::Debugpy {
        plan.python = c.get("python").and_then(Value::as_str).map(PathBuf::from).or_else(|| python_for(root));
    }
    if adapter == Adapter::PhpDebug && c.get("program").is_none() && c.get("runtimeArgs").is_none() {
        plan.listen = true;
    }
    Ok(plan)
}

/// `${workspaceFolder}`, `${file}`, `${fileDirname}`, `${env:NOM}` dans toutes les chaînes.
fn substitute(v: &Value, root: &Path, file: Option<&Path>) -> Value {
    match v {
        Value::String(s) => {
            let mut s = s.replace("${workspaceFolder}", &root.to_string_lossy()).replace("${workspaceRoot}", &root.to_string_lossy());
            if let Some(f) = file {
                s = s.replace("${fileDirname}", &f.parent().unwrap_or(root).to_string_lossy()).replace("${file}", &f.to_string_lossy());
            }
            while let Some(i) = s.find("${env:") {
                let Some(j) = s[i..].find('}') else { break };
                let name = s[i + 6..i + j].to_string();
                s.replace_range(i..i + j + 1, &std::env::var(&name).unwrap_or_default());
            }
            Value::String(s)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| substitute(x, root, file)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), substitute(x, root, file))).collect()),
        other => other.clone(),
    }
}

// ---------------------------------------------------------------- les adaptateurs eux-mêmes

/// Comment lancer l'adaptateur : la commande, et l'adresse TCP s'il en est un serveur.
pub struct AdapterCommand {
    pub cmd: Command,
    pub tcp: Option<SocketAddr>,
}

/// Ce qui manque pour lancer l'adaptateur.
#[derive(Clone, Debug, PartialEq)]
pub enum Missing {
    /// Un outil de Tenet à installer (proposé par la fenêtre des outils).
    Tool(&'static str),
    Message(String),
}

/// Python : debugpy du venv s'il y est, sinon celui de Tenet.
fn python_has_debugpy(py: &Path) -> bool {
    crate::platform::command(py).args(["-c", "import debugpy"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
}

pub fn adapter_command(plan: &Plan) -> Result<AdapterCommand, Missing> {
    match plan.adapter {
        Adapter::Debugpy => {
            let py = plan.python.clone().or_else(|| python_for(&plan.root)).ok_or_else(|| Missing::Message(t("Aucun interpréteur Python : créez un venv (python3 -m venv .venv) ou installez Python.").into()))?;
            let mut cmd = crate::platform::command(&py);
            if let Some(entry) = crate::tools::adapter_entry("debugpy") {
                // Le dossier du paquet (debugpy/adapter) : python le lance par son __main__.
                cmd.arg(entry.parent().unwrap_or(&entry));
            } else if python_has_debugpy(&py) {
                cmd.args(["-m", "debugpy.adapter"]);
            } else {
                return Err(Missing::Tool("debugpy"));
            }
            Ok(AdapterCommand { cmd, tcp: None })
        }
        Adapter::JsDebug | Adapter::PhpDebug => {
            let entry = crate::tools::adapter_entry(plan.adapter.tool()).ok_or(Missing::Tool(plan.adapter.tool()))?;
            let node = crate::platform::which("node").ok_or(Missing::Tool("node"))?;
            let mut cmd = crate::platform::command(node);
            cmd.arg(&entry);
            if plan.adapter == Adapter::JsDebug {
                let port = crate::debug::dap::free_port().ok_or_else(|| Missing::Message(t("aucun port TCP libre").into()))?;
                cmd.args([port.to_string(), "127.0.0.1".into()]);
                Ok(AdapterCommand { cmd, tcp: Some(SocketAddr::from(([127, 0, 0, 1], port))) })
            } else {
                Ok(AdapterCommand { cmd, tcp: None })
            }
        }
        Adapter::CodeLldb => {
            let entry = crate::tools::adapter_entry("codelldb").ok_or(Missing::Tool("codelldb"))?;
            let mut cmd = crate::platform::command(entry);
            cmd.args(["--settings", r#"{"sourceLanguages":["rust"]}"#]);
            Ok(AdapterCommand { cmd, tcp: None })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages() {
        assert_eq!(lang_of(Path::new("a.py")), Some(Lang::Python));
        assert_eq!(lang_of(Path::new("a.TS")), Some(Lang::Js));
        assert_eq!(lang_of(Path::new("a.php")), Some(Lang::Php));
        assert_eq!(lang_of(Path::new("main.rs")), Some(Lang::Rust));
        assert_eq!(lang_of(Path::new("a.md")), None);
    }

    #[test]
    fn pytest_under_the_cursor() {
        let text = "import x\n\nclass TestA:\n    def test_one(self):\n        assert 1\n\n    def helper(self):\n        pass\n\ndef test_two():\n    x = 1\n";
        let f = Path::new("/p/tests/test_a.py");
        assert_eq!(test_at(f, text, 4).map(|t| (t.name, t.parent)), Some(("test_one".into(), Some("TestA".into()))));
        assert_eq!(test_at(f, text, 10).map(|t| (t.name, t.parent)), Some(("test_two".into(), None)));
        assert_eq!(test_at(f, text, 2).map(|t| (t.name, t.suite)), Some(("TestA".into(), true)));
        assert_eq!(test_at(f, text, 0), None);
        assert_eq!(test_at(Path::new("/p/a.py"), text, 4), None);
    }

    #[test]
    fn python_plans_a_file_or_a_pytest_id() {
        let dir = std::env::temp_dir().join(format!("tenet-dbg-py-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join(if cfg!(windows) { ".venv/Scripts" } else { ".venv/bin" });
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(if cfg!(windows) { "python.exe" } else { "python" }), "").unwrap();
        let file = dir.join("test_x.py");
        let req = |line| Request { root: dir.clone(), file: Some(file.clone()), line, text: "def test_a():\n    pass\n".into(), listen: false };
        let p = plan(&req(1)).unwrap();
        assert_eq!(p.adapter, Adapter::Debugpy);
        assert!(p.python.as_ref().unwrap().starts_with(dir.join(".venv")));
        assert_eq!(p.config["module"], "pytest");
        assert!(p.config["args"][0].as_str().unwrap().ends_with("test_x.py::test_a"));
        std::fs::write(dir.join("run.py"), "").unwrap();
        let p = plan(&Request { file: Some(dir.join("run.py")), ..req(0) }).unwrap();
        assert_eq!(p.config["program"], json!(dir.join("run.py")));
        assert_eq!(p.config["console"], "internalConsole");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn javascript_and_package_scripts() {
        let dir = std::env::temp_dir().join(format!("tenet-dbg-js-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("node_modules/jest/bin")).unwrap();
        std::fs::write(dir.join("node_modules/jest/bin/jest.js"), "").unwrap();
        let pkg = "{\n  \"scripts\": {\n    \"dev\": \"node server.js\"\n  },\n  \"devDependencies\": {\"jest\": \"1\"}\n}\n";
        std::fs::write(dir.join("package.json"), pkg).unwrap();
        let p = plan(&Request { root: dir.clone(), file: Some(dir.join("a.js")), line: 0, text: String::new(), listen: false }).unwrap();
        assert_eq!((p.adapter, p.config["type"].as_str()), (Adapter::JsDebug, Some("pwa-node")));
        let text = "describe('maths', () => {\n  it('adds', () => {\n    expect(1).toBe(1)\n  })\n})\n";
        let p = plan(&Request { root: dir.clone(), file: Some(dir.join("a.test.js")), line: 2, text: text.into(), listen: false }).unwrap();
        assert!(p.config["program"].as_str().unwrap().ends_with("jest.js"));
        assert_eq!(p.config["args"][3], "adds$");
        let p = plan(&Request { root: dir.clone(), file: Some(dir.join("package.json")), line: 2, text: pkg.into(), listen: false }).unwrap();
        assert_eq!(p.config["runtimeArgs"], json!(["run", "dev"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rust_builds_then_picks_the_executable() {
        let b = Build { dir: "/p".into(), args: vec![], file: "/p/src/bin/tool.rs".into(), test: false };
        let msgs = [
            r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"src_path":"/p/src/lib.rs"},"profile":{"test":false},"executable":null}"#,
            r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"src_path":"/p/src/main.rs"},"profile":{"test":false},"executable":"/p/target/debug/p"}"#,
            r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"src_path":"/p/src/bin/tool.rs"},"profile":{"test":false},"executable":"/p/target/debug/tool"}"#,
            r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"src_path":"/p/src/lib.rs"},"profile":{"test":true},"executable":"/p/target/debug/deps/p-123"}"#,
            r#"{"reason":"build-finished","success":true}"#,
        ]
        .join("\n");
        assert_eq!(cargo_executable(&msgs, &b), Some("/p/target/debug/tool".into()));
        let main = Build { file: "/p/src/other.rs".into(), ..b.clone() };
        assert_eq!(cargo_executable(&msgs, &main), Some("/p/target/debug/p".into()));
        let test = Build { file: "/p/src/util.rs".into(), test: true, ..b };
        assert_eq!(cargo_executable(&msgs, &test), Some("/p/target/debug/deps/p-123".into()));
    }

    #[test]
    fn debug_json_configurations() {
        let text = "{\n // commentaire\n \"configurations\": [{\"type\": \"node\", \"request\": \"launch\", \"name\": \"API\", \"program\": \"${workspaceFolder}/a.js\"}],\n \"php\": {\"service\": \"php\", \"clientHost\": \"10.0.0.1\"}\n}";
        let cfg: DebugJson = serde_json::from_str(&strip_comments(text)).unwrap();
        assert_eq!(cfg.php.service.as_deref(), Some("php"));
        assert_eq!(cfg.php.client_host.as_deref(), Some("10.0.0.1"));
        let p = from_configuration(Path::new("/w"), None, &cfg.configurations[0]).unwrap();
        assert_eq!(p.adapter, Adapter::JsDebug);
        assert_eq!(p.config["type"], "pwa-node");
        assert_eq!(p.config["program"], "/w/a.js");
        assert_eq!(p.label, "API");
        assert_eq!(strip_comments(r#"{"a": "http://x/*y*/"} /* z */"#), r#"{"a": "http://x/*y*/"} "#);
    }
}
