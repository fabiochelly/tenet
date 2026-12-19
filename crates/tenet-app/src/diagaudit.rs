//! Audit des diagnostics sur un vrai projet, sans fenêtre : les analyseurs de Tenet (syntaxe,
//! inspections, Mago résident, oxlint, et en option les serveurs de langage) passent sur les
//! fichiers PHP d'un dossier et un échantillon de JavaScript ; le rapport compte les constats
//! par source, par code et par gravité, avant et après le filtrage de l'affichage.
//!
//! Le projet n'est que lu. Lancement :
//!   TENET_AUDIT_ROOT=/chemin/projet cargo test --profile fast -p tenet-app diag_audit -- --ignored --nocapture
//! Variables :
//! - TENET_AUDIT_PHP : dossiers PHP, relatifs à la racine, séparés par des virgules (défaut : classes) ;
//! - TENET_AUDIT_JS : dossier JavaScript (défaut : assets/src ; sans les .min.js ni bootstrap*) ;
//! - TENET_MAGO_BIN : le programme tenet-mago (défaut : cherché dans target/) ;
//! - TENET_AUDIT_LSP=1 : aussi typescript-language-server (lent), pris dans
//!   TENET_LSP_PATH (défaut : ~/.local/share/tenet/servers/node_modules/.bin) ; pour `devs_audit`,
//!   sur les TENET_AUDIT_LSP_FILES (30) plus gros fichiers PHP de chaque projet ;
//! - TENET_AUDIT_PHP_ONLY=1 (`devs_audit`) : sans les fichiers Python ;
//! - TENET_AUDIT_DISABLED : codes désactivés (comme le réglage `disabled_inspections`) ;
//! - TENET_AUDIT_LEVEL : niveau d'affichage mesuré (errors, important, all ; défaut important) ;
//! - TENET_AUDIT_OUT : fichier où écrire chaque constat (une ligne, avec le code source visé) ;
//! - TENET_AUDIT_EXCLUDED=1 : indexer sans les dossiers exclus de la session du projet.
//!
//! Le zoo de bogues (`tests/bugzoo`) : des fichiers PHP, JS et Python où chaque bogue posé
//! exprès porte un repère `BUG:xx` sur sa ligne, et deux fichiers sains (`Ok.php`, `ok.js`).
//! `bug_zoo` passe toute la chaîne (analyseurs, puis filtre de l'affichage) et note chaque
//! repère : bien visible (erreur, avertissement), faible (pointillé, information) ou manqué ;
//! puis le bruit (constats montrés loin de tout repère).
//!   cargo test --profile fast -p tenet-app bug_zoo -- --ignored --nocapture
//! (TENET_AUDIT_LSP=1 pour y ajouter typescript-language-server.)

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::Value;
use tenet_core::{Document, Language};

use crate::diagfilter::{self, Level};
use crate::editor::{Diagnostic, Severity};
use crate::settings::Settings;

type PerFile = BTreeMap<PathBuf, BTreeMap<&'static str, Vec<Diagnostic>>>;

fn files_in(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if p.is_dir() {
            if !name.starts_with("bootstrap") && name != "node_modules" && name != "vendor" {
                files_in(&p, ext, out);
            }
        } else if name.ends_with(ext) && !name.ends_with(".min.js") {
            out.push(p);
        }
    }
}

fn mago_bin() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("TENET_MAGO_BIN") {
        return Some(PathBuf::from(p));
    }
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    ["fast", "release", "debug"].iter().map(|p| here.join(p).join("tenet-mago")).find(|p| p.is_file())
}

/// Le Mago résident, comme l'IDE le lance : tous les constats du premier passage.
pub(crate) fn mago(root: &Path) -> Result<Vec<(PathBuf, Vec<Diagnostic>)>, String> {
    let bin = mago_bin().ok_or("tenet-mago introuvable (TENET_MAGO_BIN)")?;
    let mut child = std::process::Command::new(bin)
        .arg(root)
        .args(["--ignore", &crate::lint::MAGO_IGNORED.join(",")])
        .args(crate::magod::project_args(root))
        .args(["--vendor", &crate::deps::composer_vendor(root)])
        .args(crate::deps::vendor_stubs(root, &crate::settings::Settings::default()).then_some(["--vendor-reach", "1"]).into_iter().flatten())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().unwrap();
    let mut out = Vec::new();
    let mut ready = false;
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v.get("ready").is_some() {
            ready = true;
        } else if let Some(p) = v.get("path").and_then(Value::as_str) {
            out.push((PathBuf::from(p), crate::magod::diagnostics(v.get("issues").and_then(Value::as_array).map_or(&[][..], Vec::as_slice))));
            continue;
        } else if v.get("done").is_some() || v.get("error").is_some() {
            break;
        }
        if ready {
            // Après le premier passage : une relecture (sans changement) fait répondre « done ».
            let first = out.first().map(|(p, _)| p.clone()).unwrap_or_else(|| root.join("index.php"));
            let _ = writeln!(stdin, "{}", serde_json::json!({ "path": first }));
            let _ = stdin.flush();
        }
    }
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    Ok(out)
}

/// Les serveurs de langage (typescript-language-server) sur quelques fichiers.
fn lsp(root: &Path, files: &[PathBuf], per: &mut PerFile) {
    let ctx = egui::Context::default();
    // Les tests n'ont pas le dossier de données de l'utilisateur : les serveurs sont nommés.
    let bin = std::env::var("TENET_LSP_PATH").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share/tenet/servers/node_modules/.bin"));
    let mut overrides = BTreeMap::new();
    overrides.insert("typescript".to_string(), vec![bin.join("typescript-language-server").to_string_lossy().into_owned(), "--stdio".into()]);
    let mut lsp = crate::lsp::Lsp::new(root, &overrides);
    let docs: Vec<(PathBuf, Document)> = files
        .iter()
        .filter_map(|p| {
            let mut d = Document::new(&std::fs::read_to_string(p).ok()?, Language::from_path(p));
            d.path = Some(p.clone());
            Some((p.clone(), d))
        })
        .collect();
    let refs: Vec<(&Path, &Document)> = docs.iter().map(|(p, d)| (p.as_path(), d)).collect();
    let until = Instant::now() + Duration::from_secs(240);
    let mut seen: HashMap<PathBuf, Instant> = HashMap::new();
    let mut last = Instant::now();
    while Instant::now() < until {
        lsp.sync(&ctx, &refs);
        for e in lsp.poll() {
            if let crate::lsp::Event::Diagnostics { path, source, list } = e {
                seen.insert(path.clone(), Instant::now());
                last = Instant::now();
                per.entry(path).or_default().insert(source, list);
            }
        }
        // Tous les fichiers ont répondu, et plus rien depuis 10 s.
        if seen.len() >= docs.len() && last.elapsed() > Duration::from_secs(10) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!("LSP : {} fichier(s) sur {} ont reçu des diagnostics", seen.len(), docs.len());
}

fn code(d: &Diagnostic) -> String {
    crate::suppress::code_of(d).unwrap_or("-").to_string()
}

fn sev(s: Severity) -> &'static str {
    match s {
        Severity::Error => "erreur",
        Severity::Warning => "avert.",
        Severity::Weak => "faible",
        Severity::Info => "info",
    }
}

fn table(title: &str, rows: &BTreeMap<(String, String, &'static str), usize>, top: usize) {
    let mut v: Vec<_> = rows.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    println!("\n== {title} ({} constats) ==", rows.values().sum::<usize>());
    for ((src, c, s), n) in v.into_iter().take(top) {
        println!("{n:>6}  {src:<10} {s:<7} {c}");
    }
}

/// Tous les constats bruts, fichier par fichier et analyseur par analyseur : syntaxe,
/// inspections de tenet, Mago, oxlint, outils Python, et (TENET_AUDIT_LSP) les serveurs de
/// langage sur les `lsp_php` plus gros fichiers PHP et tout le JS.
fn collect(root: &Path, php: &[PathBuf], js: &[PathBuf], py: &[PathBuf], settings: &Settings, lsp_php: usize) -> PerFile {
    let mut per: PerFile = BTreeMap::new();
    let wanted: std::collections::HashSet<PathBuf> = php.iter().chain(js).cloned().collect();

    // Syntaxe (Tree-sitter), comme l'onglet actif.
    for p in php.iter().chain(js).chain(py) {
        let text = std::fs::read_to_string(p).unwrap_or_default();
        let doc = Document::new(&text, Language::from_path(p));
        let list: Vec<Diagnostic> = doc
            .syntax_errors()
            .into_iter()
            .take(50)
            .map(|(r, _)| {
                let (line, col) = doc.line_col(r.start);
                Diagnostic { line, col, end_line: line, end_col: col + 1, severity: Severity::Error, message: "Erreur de syntaxe".into(), source: "syntaxe", related: Vec::new() }
            })
            .collect();
        per.entry(p.clone()).or_default().insert("syntaxe", list);
    }

    // Inspections de Tenet, avec l'index du projet.
    let t = Instant::now();
    let excluded: Vec<PathBuf> = if std::env::var_os("TENET_AUDIT_EXCLUDED").is_some() {
        // L'état réel de l'utilisateur (les tests ont leur propre dossier d'état).
        let file = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".local/state/tenet/state.json");
        let state: crate::settings::State = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        state.sessions.get(root).map(|s| s.excluded.clone()).unwrap_or_default()
    } else {
        Vec::new()
    };
    let ix = crate::project::build_without(root, settings, &excluded);
    for (p, d) in crate::inspect::check_files(&ix, php) {
        per.entry(p).or_default().insert(crate::inspect::SOURCE, d);
    }
    println!("index ({} fichiers) + inspections : {:.1} s", ix.files.len(), t.elapsed().as_secs_f64());

    // Mago résident.
    let t = Instant::now();
    match mago(root) {
        Ok(all) => {
            for (p, d) in all.into_iter().filter(|(p, _)| wanted.contains(p)) {
                per.entry(p).or_default().insert(crate::magod::SOURCE, d);
            }
            println!("Mago : {:.1} s", t.elapsed().as_secs_f64());
        }
        Err(e) => println!("Mago absent : {e}"),
    }

    // oxlint.
    if let Some(exe) = crate::lint::find_tool("oxlint", root, settings) {
        for p in js {
            match crate::lint::run_tool("oxlint", &exe, root, p, None, "1G") {
                Ok(d) => {
                    per.entry(p.clone()).or_default().insert("oxlint", d);
                }
                Err(e) => println!("oxlint {} : {e}", p.display()),
            }
        }
    }

    // HTML (TENET_AUDIT_HTML : dossiers, séparés par des virgules) : les blocs des gabarits
    // déclarés et html-validate, comme à l'enregistrement.
    if let Ok(dirs) = std::env::var("TENET_AUDIT_HTML") {
        let mut html = Vec::new();
        for d in dirs.split(',') {
            files_in(&root.join(d.trim()), ".htm", &mut html);
        }
        let exe = crate::lint::find_tool("html-validate", root, settings);
        println!("HTML : {} fichiers, html-validate {}", html.len(), if exe.is_some() { "présent" } else { "absent" });
        for p in &html {
            let text = std::fs::read_to_string(p).unwrap_or_default();
            if let Some(syntax) = crate::pagetpl::syntax_for(root, p) {
                per.entry(p.clone()).or_default().insert(crate::pagetpl::SOURCE, crate::pagetpl::diagnostics(&text, &syntax));
            }
            if let Some(exe) = &exe {
                match crate::lint::run_tool("html-validate", exe, root, p, Some(&text), "1G") {
                    Ok(d) => {
                        per.entry(p.clone()).or_default().insert("html-validate", d);
                    }
                    Err(e) => println!("html-validate {} : {e}", p.display()),
                }
            }
        }
    }

    if std::env::var_os("TENET_AUDIT_LSP").is_some() {
        // Les plus gros fichiers PHP et tout le JS de l'échantillon.
        let mut big = php.to_vec();
        big.sort_by_key(|p| std::cmp::Reverse(std::fs::metadata(p).map_or(0, |m| m.len())));
        big.truncate(lsp_php);
        big.extend(js.iter().cloned());
        lsp(root, &big, &mut per);
    }

    // Python : ruff, ty, basedpyright, comme à l'enregistrement.
    for tool in ["ruff", "ty", "basedpyright"] {
        // Audit des projets réels : les seuls analyseurs actifs par défaut.
        if std::env::var_os("TENET_AUDIT_ROOTS").is_some() && !settings.linter(tool) {
            continue;
        }
        let Some(exe) = crate::lint::find_tool(tool, root, settings) else {
            println!("{tool} absent");
            continue;
        };
        for p in py {
            let text = std::fs::read_to_string(p).unwrap_or_default();
            match crate::lint::run_tool(tool, &exe, root, p, Some(&text), "1G") {
                Ok(d) => {
                    per.entry(p.clone()).or_default().insert(tool, d);
                }
                Err(e) => println!("{tool} {} : {e}", p.display()),
            }
        }
    }
    per
}

#[test]
#[ignore]
fn diag_audit() {
    let Some(root) = std::env::var_os("TENET_AUDIT_ROOT").map(PathBuf::from) else { return };
    let root = root.canonicalize().unwrap();
    let env = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    let disabled: Vec<String> = env("TENET_AUDIT_DISABLED", "").split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    let level = Level::parse(&env("TENET_AUDIT_LEVEL", "weak"));
    let mut php = Vec::new();
    for d in env("TENET_AUDIT_PHP", "classes").split(',') {
        files_in(&root.join(d.trim()), ".php", &mut php);
    }
    let mut js = Vec::new();
    files_in(&root.join(env("TENET_AUDIT_JS", "assets/src")), ".js", &mut js);
    println!("Projet {} : {} fichiers PHP, {} JS", root.display(), php.len(), js.len());

    let settings = Settings::default();
    let per = collect(&root, &php, &js, &[], &settings, 12);

    // Comptes : bruts (avant tout filtre), affichés hier, affichés maintenant.
    let rules = diagfilter::Rules::new(&settings, Some(&root));
    println!("paquets absents de vendor/ : {} préfixes", rules.missing_vendor.len());
    let mut raw = BTreeMap::new();
    let mut before = BTreeMap::new();
    let mut after = BTreeMap::new();
    let mut quiet = BTreeMap::new();
    let mut lost = Vec::new();
    let mut lines_out = Vec::new();
    for (p, by) in &per {
        let text = std::fs::read_to_string(p).unwrap_or_default();
        let lang = Language::from_path(p);
        let src_lines: Vec<&str> = text.lines().collect();
        let all: Vec<Diagnostic> = by.values().flatten().cloned().collect();
        for d in &all {
            *raw.entry((d.source.to_string(), code(d), sev(d.severity))).or_insert(0) += 1;
        }
        // Avant : filtre des commentaires et du réglage, doublons db::row, tout est montré.
        let mut old: Vec<Diagnostic> = by.values().flat_map(|l| crate::suppress::filter(Some(&text), lang, l.clone(), &disabled)).collect();
        diagfilter::dedupe_db_row(&mut old);
        for d in &old {
            *before.entry((d.source.to_string(), code(d), sev(d.severity))).or_insert(0) += 1;
        }
        // Après : la chaîne complète de l'affichage.
        let shown = diagfilter::shown(by.values().flat_map(|l| crate::suppress::filter(Some(&text), lang, rules.classify(l.clone()), &disabled)).collect(), level);
        let (shown, faint): (Vec<Diagnostic>, Vec<Diagnostic>) = shown.into_iter().partition(|d| level.counts(d));
        for d in &faint {
            *quiet.entry((d.source.to_string(), code(d), sev(d.severity))).or_insert(0) += 1;
        }
        for d in &shown {
            *after.entry((d.source.to_string(), code(d), sev(d.severity))).or_insert(0) += 1;
        }
        // Aucune erreur d'hier ne doit disparaître.
        for d in old.iter().filter(|d| d.severity == Severity::Error) {
            if !shown.iter().any(|s| s.line == d.line && s.severity == Severity::Error) {
                lost.push(format!("{}:{} {} {}", p.display(), d.line + 1, d.source, d.message.lines().next().unwrap_or("")));
            }
        }
        for d in rules.classify(all) {
            let src = src_lines.get(d.line).map_or("", |l| l.trim());
            let src: String = src.chars().take(140).collect();
            lines_out.push(format!("{}\t{}\t{}\t{}:{}\t{}\t{}", d.source, code(&d), sev(d.severity), p.strip_prefix(&root).unwrap_or(p).display(), d.line + 1, d.message.lines().next().unwrap_or(""), src));
        }
    }
    let by_source = |m: &BTreeMap<(String, String, &'static str), usize>| {
        let mut s: BTreeMap<(String, &'static str), usize> = BTreeMap::new();
        for ((src, _, sv), n) in m {
            *s.entry((src.clone(), sv)).or_insert(0) += n;
        }
        s
    };
    for (title, m) in [("bruts", &raw), ("affichés avant", &before), ("affichés après", &after), ("discrets après (pointillé seul)", &quiet)] {
        println!("\n## {title} : par source et gravité");
        for ((src, sv), n) in by_source(m) {
            println!("{n:>6}  {src:<10} {sv}");
        }
    }
    table("affichés avant, par code", &before, 40);
    table("affichés après, par code", &after, 40);
    println!("\nErreurs d'avant absentes après : {}", lost.len());
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for l in &lost {
        *kinds.entry(l.rsplit('[').next().unwrap_or("").trim_end_matches(']').to_string()).or_insert(0) += 1;
    }
    println!("  par code : {kinds:?}");
    for l in lost.iter().take(12) {
        println!("  {l}");
    }
    if let Ok(out) = std::env::var("TENET_AUDIT_OUT") {
        std::fs::write(&out, lines_out.join("\n")).unwrap();
        println!("détail : {out}");
    }
}

/// Les fichiers PHP et Python d'un projet, sans les dépendances (vendor, environnements
/// virtuels, site-packages) ni les dossiers de construction.
fn project_files(dir: &Path, php: &mut Vec<PathBuf>, py: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if p.is_dir() {
            let skip = name.starts_with('.') || matches!(name.as_str(), "vendor" | "node_modules" | "venv" | "env" | "site-packages" | "__pycache__" | "build" | "dist" | "target");
            if !skip && !p.join("pyvenv.cfg").exists() {
                project_files(&p, php, py);
            }
        } else if name.ends_with(".php") {
            php.push(p);
        } else if name.ends_with(".py") {
            py.push(p);
        }
    }
}

/// Audit de projets réels, PHP et Python : chaque constat que l'éditeur montrerait (chaîne
/// complète : analyseurs, commentaires de suppression, filtre de l'affichage), un par ligne,
/// avec la ligne de code visée. Un fichier TSV par projet dans TENET_AUDIT_OUT_DIR.
///   TENET_AUDIT_ROOTS=/p1,/p2 TENET_AUDIT_OUT_DIR=/tmp/x cargo test --profile fast -p tenet-app devs_audit -- --ignored --nocapture
/// TENET_AUDIT_SKIP : sous-dossiers (relatifs) à ignorer, séparés par des virgules (code tiers recopié).
#[test]
#[ignore]
fn devs_audit() {
    let Ok(roots) = std::env::var("TENET_AUDIT_ROOTS") else { return };
    let out_dir = PathBuf::from(std::env::var("TENET_AUDIT_OUT_DIR").unwrap_or_else(|_| ".".into()));
    let skip: Vec<String> = std::env::var("TENET_AUDIT_SKIP").unwrap_or_default().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let settings = Settings::default();
    for root in roots.split(',').map(|r| PathBuf::from(r.trim())) {
        let Ok(root) = root.canonicalize() else { continue };
        let (mut php, mut py) = (Vec::new(), Vec::new());
        project_files(&root, &mut php, &mut py);
        let keep = |p: &PathBuf| !skip.iter().any(|s| p.strip_prefix(&root).is_ok_and(|r| r.starts_with(s)));
        php.retain(keep);
        py.retain(keep);
        // TENET_AUDIT_LSP=1 : les serveurs de langage sur les TENET_AUDIT_LSP_FILES (30) plus gros fichiers ;
        // TENET_AUDIT_PHP_ONLY=1 : sans Python.
        if std::env::var_os("TENET_AUDIT_PHP_ONLY").is_some() {
            py.clear();
        }
        let lsp_files = std::env::var("TENET_AUDIT_LSP_FILES").ok().and_then(|n| n.parse().ok()).unwrap_or(30);
        let t = Instant::now();
        let per = collect(&root, &php, &[], &py, &settings, lsp_files);
        let rules = diagfilter::Rules::new(&settings, Some(&root));
        let mut lines = Vec::new();
        let mut counts: BTreeMap<(String, String, &'static str), usize> = BTreeMap::new();
        for (p, by) in &per {
            let text = std::fs::read_to_string(p).unwrap_or_default();
            let lang = Language::from_path(p);
            let src_lines: Vec<&str> = text.lines().collect();
            let shown = rules.shown(by.values().flat_map(|l| crate::suppress::filter(Some(&text), lang, rules.classify(l.clone()), &[])).collect());
            for d in shown.iter().filter(|d| d.severity >= Severity::Weak) {
                *counts.entry((d.source.to_string(), code(d), sev(d.severity))).or_insert(0) += 1;
                let src: String = src_lines.get(d.line).map_or("", |l| l.trim()).chars().take(160).collect();
                let msg = d.message.replace('\n', " ⏎ ");
                lines.push(format!("{}\t{}\t{}\t{}:{}:{}\t{}\t{}", d.source, code(d), sev(d.severity), p.strip_prefix(&root).unwrap_or(p).display(), d.line + 1, d.col + 1, msg, src));
            }
        }
        let name = root.file_name().unwrap().to_string_lossy().into_owned();
        std::fs::write(out_dir.join(format!("{name}.tsv")), lines.join("\n")).unwrap();
        println!("\n### {name} : {} PHP, {} Python, {} constats montrés, {:.1} s", php.len(), py.len(), lines.len(), t.elapsed().as_secs_f64());
        table(&name, &counts, 25);
    }
}

/// Tous les fichiers d'un projet hors PHP et Python, sans dépendances ni dossiers cachés.
fn other_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if p.is_symlink() {
            continue;
        }
        if p.is_dir() {
            let skip = name.starts_with('.') || matches!(name.as_str(), "vendor" | "node_modules" | "venv" | "site-packages" | "__pycache__" | "target");
            if !skip && !p.join("pyvenv.cfg").exists() {
                other_files(&p, out);
            }
        } else if !name.ends_with(".php") && !name.ends_with(".py") && Language::from_path(&p) != Language::Plain {
            out.push(p);
        }
    }
}

/// Audit des autres langages des projets réels : erreurs de syntaxe de tout fichier qui a une
/// grammaire (comme à l'ouverture : mode simplifié compris), SQL des chaînes (PHP, JS,
/// Python), et oxlint (+ failles JS) et html-validate sur les fichiers non minifiés (au plus
/// TENET_AUDIT_TOOL_MAX par projet et par outil, défaut 150). Mêmes variables que devs_audit ;
/// un fichier `<projet>.other.tsv`.
#[test]
#[ignore]
fn devs_audit_other() {
    let Ok(roots) = std::env::var("TENET_AUDIT_ROOTS") else { return };
    let out_dir = PathBuf::from(std::env::var("TENET_AUDIT_OUT_DIR").unwrap_or_else(|_| ".".into()));
    let skip: Vec<String> = std::env::var("TENET_AUDIT_SKIP").unwrap_or_default().split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let max: usize = std::env::var("TENET_AUDIT_TOOL_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(150);
    let settings = Settings::default();
    for root in roots.split(',').map(|r| PathBuf::from(r.trim())) {
        let Ok(root) = root.canonicalize() else { continue };
        let t = Instant::now();
        let mut files = Vec::new();
        other_files(&root, &mut files);
        let (mut php, mut py) = (Vec::new(), Vec::new());
        project_files(&root, &mut php, &mut py);
        let keep = |p: &PathBuf| !skip.iter().any(|s| p.strip_prefix(&root).is_ok_and(|r| r.starts_with(s)));
        files.retain(keep);
        php.retain(keep);
        py.retain(keep);
        let mut per: PerFile = BTreeMap::new();
        let mut by_lang: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        let mut simplified = 0;
        for p in &files {
            let Ok(meta) = std::fs::metadata(p) else { continue };
            if meta.len() > 8 << 20 {
                continue;
            }
            let Ok(doc) = Document::open(p) else { continue };
            if doc.simplified.is_some() {
                simplified += 1;
            }
            let list: Vec<Diagnostic> = doc
                .syntax_errors()
                .into_iter()
                .take(50)
                .map(|(r, m)| {
                    let (line, col) = doc.line_col(r.start);
                    Diagnostic { line, col, end_line: line, end_col: col + 1, severity: Severity::Error, message: m, source: "syntaxe", related: Vec::new() }
                })
                .collect();
            let e = by_lang.entry(format!("{:?}", doc.language)).or_default();
            e.0 += 1;
            e.1 += usize::from(!list.is_empty());
            per.entry(p.clone()).or_default().insert("syntaxe", list);
        }
        // SQL dans les chaînes, sans base (comme sans connexion choisie).
        for p in php.iter().chain(&py).chain(files.iter().filter(|p| matches!(Language::from_path(p), Language::JavaScript | Language::TypeScript))) {
            let Ok(doc) = Document::open(p) else { continue };
            if doc.simplified.is_some() {
                continue;
            }
            let d = crate::sqlcheck::diagnostics(&doc, None);
            if !d.is_empty() {
                per.entry(p.clone()).or_default().insert(crate::sqlcheck::SOURCE, d);
            }
        }
        // oxlint et html-validate, sur un échantillon de fichiers non minifiés.
        for (tool, langs) in [("oxlint", &[Language::JavaScript, Language::TypeScript][..]), ("html-validate", &[Language::Html][..])] {
            let Some(exe) = crate::lint::find_tool(tool, &root, &settings) else {
                println!("{tool} absent");
                continue;
            };
            let sample: Vec<&PathBuf> = files
                .iter()
                .filter(|p| langs.contains(&Language::from_path(p)))
                .filter(|p| std::fs::read_to_string(p).is_ok_and(|t| t.len() < 400_000 && tenet_core::document::simplified_reason(&t).is_none()))
                .take(max)
                .collect();
            for p in sample {
                let text = std::fs::read_to_string(p).unwrap_or_default();
                match crate::lint::run_tool(tool, &exe, &root, p, Some(&text), "1G") {
                    Ok(d) => {
                        per.entry(p.clone()).or_default().insert(tool, d);
                    }
                    Err(e) => println!("{tool} {} : {e}", p.display()),
                }
            }
        }
        let rules = diagfilter::Rules::new(&settings, Some(&root));
        let mut lines = Vec::new();
        let mut counts: BTreeMap<(String, String, &'static str), usize> = BTreeMap::new();
        for (p, by) in &per {
            let text = std::fs::read_to_string(p).unwrap_or_default();
            let lang = Language::from_path(p);
            let src_lines: Vec<&str> = text.lines().collect();
            let shown = rules.shown(by.values().flat_map(|l| crate::suppress::filter(Some(&text), lang, rules.classify(l.clone()), &[])).collect());
            for d in shown.iter().filter(|d| d.severity >= Severity::Weak) {
                *counts.entry((d.source.to_string(), code(d), sev(d.severity))).or_insert(0) += 1;
                let src: String = src_lines.get(d.line).map_or("", |l| l.trim()).chars().take(160).collect();
                let msg = d.message.replace('\n', " ⏎ ");
                lines.push(format!("{}\t{}\t{}\t{}:{}:{}\t{:?}\t{}\t{}", d.source, code(d), sev(d.severity), p.strip_prefix(&root).unwrap_or(p).display(), d.line + 1, d.col + 1, lang, msg, src));
            }
        }
        let name = root.file_name().unwrap().to_string_lossy().into_owned();
        std::fs::write(out_dir.join(format!("{name}.other.tsv")), lines.join("\n")).unwrap();
        println!("\n### {name} : {} fichiers ({simplified} simplifiés), {} constats montrés, {:.1} s", files.len(), lines.len(), t.elapsed().as_secs_f64());
        for (l, (n, bad)) in &by_lang {
            println!("   {l:<12} {n:>5} fichiers, {bad:>4} avec erreurs de syntaxe");
        }
        table(&name, &counts, 25);
    }
}

/// La gravité montrée, la meilleure d'abord (pour noter un repère).
fn shown_rank(s: Severity) -> u8 {
    match s {
        Severity::Error => 3,
        Severity::Warning => 2,
        Severity::Weak => 1,
        Severity::Info => 0,
    }
}

/// Le zoo de bogues : chaque repère `BUG:xx` noté bien visible, faible ou manqué, puis le bruit.
#[test]
#[ignore]
fn bug_zoo() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/bugzoo").canonicalize().unwrap();
    let (mut php, mut js, mut py) = (Vec::new(), Vec::new(), Vec::new());
    files_in(&root.join("classes"), ".php", &mut php);
    files_in(&root.join("assets/src"), ".js", &mut js);
    files_in(&root.join("py"), ".py", &mut py);
    let settings = Settings::default();
    let per = collect(&root, &php, &js, &py, &settings, php.len());
    let rules = diagfilter::Rules::new(&settings, Some(&root));

    // (langage, visibles, faibles, manqués)
    let mut score: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    let mut noise = Vec::new();
    println!();
    for p in php.iter().chain(&js).chain(&py) {
        let text = std::fs::read_to_string(p).unwrap();
        let lang = Language::from_path(p);
        let by = per.get(p).cloned().unwrap_or_default();
        let shown = rules.shown(by.values().flat_map(|l| crate::suppress::filter(Some(&text), lang, rules.classify(l.clone()), &[])).collect());
        let marks: Vec<(usize, String)> = text
            .lines()
            .enumerate()
            .filter_map(|(i, l)| l.split_once("BUG:").map(|(_, r)| (i, r.trim().to_string())))
            .collect();
        let kind = match p.extension().and_then(|e| e.to_str()) {
            Some("php") => "PHP",
            Some("js") => "JS",
            _ => "Python",
        };
        let entry = score.entry(kind).or_default();
        for (line, label) in &marks {
            let near: Vec<&Diagnostic> = shown.iter().filter(|d| d.line + 1 >= *line && d.line <= line + 1).collect();
            let best = near.iter().map(|d| shown_rank(d.severity)).max();
            let verdict = match best {
                Some(2..) => {
                    entry.0 += 1;
                    "VISIBLE"
                }
                Some(_) => {
                    entry.1 += 1;
                    "faible "
                }
                None => {
                    entry.2 += 1;
                    "manqué "
                }
            };
            let who: Vec<String> = near.iter().map(|d| format!("{}:{}:{}", d.source, code(d), sev(d.severity))).collect();
            println!("{verdict}  {:<55} {}", label.chars().take(55).collect::<String>(), who.join(" ; "));
        }
        for d in &shown {
            if !marks.iter().any(|(l, _)| d.line + 1 >= *l && d.line <= l + 1) && d.severity >= Severity::Warning {
                noise.push(format!("{}:{}  {} {} {}", p.strip_prefix(&root).unwrap_or(p).display(), d.line + 1, d.source, sev(d.severity), d.message.lines().next().unwrap_or("")));
            }
        }
    }
    println!("\n== score (bien visible / faible / manqué) ==");
    for (k, (v, w, m)) in &score {
        println!("{k:<7} {v:>3} / {w:>3} / {m:>3}   sur {}", v + w + m);
    }
    println!("\n== bruit : avertissements et erreurs loin de tout repère ({}) ==", noise.len());
    for n in &noise {
        println!("  {n}");
    }
}
