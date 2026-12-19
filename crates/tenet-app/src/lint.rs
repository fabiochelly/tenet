//! Analyse du code par des outils externes, lancés en arrière-plan : PHPStan pour PHP, ruff et
//! basedpyright pour Python. Les erreurs de syntaxe (tous langages) viennent de Tree-sitter,
//! dans l'application, sans outil.
//!
//! Les outils sont cherchés dans les réglages, le projet (vendor/bin, node_modules/.bin, .venv),
//! le PATH, puis là où Mason (Neovim) et Zed les ont installés.

use crate::i18n::{t, tr};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use tenet_core::Language;
use serde_json::Value;

use crate::editor::{Diagnostic, Severity};
use crate::settings::Settings;

fn home() -> PathBuf {
    crate::platform::home().unwrap_or_default()
}

fn is_exe(p: &Path) -> bool {
    crate::platform::is_executable(p)
}

static CACHE: OnceLock<Mutex<HashMap<String, Option<PathBuf>>>> = OnceLock::new();

/// Oublie les outils cherchés (un outil vient d'être installé).
pub fn forget_tools() {
    if let Some(c) = CACHE.get() {
        c.lock().unwrap().clear();
    }
}

/// Le chemin d'un outil, ou None. Résultat gardé en cache (hors réglages et projet).
pub fn find_tool(name: &str, root: &Path, settings: &Settings) -> Option<PathBuf> {
    if let Some(p) = settings.tools.get(name) {
        return Some(PathBuf::from(p));
    }
    // Windows : l'environnement virtuel range ses programmes dans .venv\Scripts.
    let venv = if cfg!(windows) { ".venv/Scripts" } else { ".venv/bin" };
    if let Some(p) = crate::platform::find_in(["vendor/bin", "node_modules/.bin", venv].map(|d| root.join(d)), name) {
        return Some(p);
    }
    let cache = CACHE.get_or_init(Default::default);
    if let Some(found) = cache.lock().unwrap().get(name) {
        return found.clone();
    }
    let found = (|| {
        // Les outils installés par Tenet, puis le PATH.
        if let Some(p) = crate::platform::which(name) {
            return Some(p);
        }
        let h = home();
        // Outils installés par cargo install (mago…) ou uv tool install (ty), souvent hors PATH.
        if let Some(p) = crate::platform::find_in([".cargo/bin", ".local/bin"].map(|d| h.join(d)), name) {
            return Some(p);
        }
        let mason = h.join(".local/share/nvim/mason");
        for p in [mason.join("bin").join(name), mason.join("packages").join(name).join(name)] {
            if is_exe(&p) {
                return Some(p);
            }
        }
        let zed = h.join(".local/share/zed/languages").join(name);
        let bin = zed.join("node_modules/.bin").join(name);
        if is_exe(&bin) {
            return Some(bin);
        }
        // Zed range les binaires par version (ruff-0.17.6/…/ruff) : le plus récent.
        let mut found: Vec<PathBuf> = Vec::new();
        let mut stack = vec![(zed, 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() && depth < 3 && p.file_name().is_some_and(|n| n != "node_modules") {
                    stack.push((p, depth + 1));
                } else if p.file_name().is_some_and(|n| n == name) && is_exe(&p) {
                    found.push(p);
                }
            }
        }
        found.sort();
        found.pop()
    })();
    cache.lock().unwrap().insert(name.to_string(), found.clone());
    found
}

pub struct LintResult {
    pub path: PathBuf,
    pub source: &'static str,
    pub diagnostics: Vec<Diagnostic>,
    pub error: Option<String>,
    pub ms: u64,
}

pub struct Linter {
    tx: Sender<LintResult>,
    rx: Receiver<LintResult>,
    /// Analyses en cours : (fichier, outil) → début.
    pub running: HashMap<(PathBuf, &'static str), Instant>,
    /// Une analyse demandée pendant qu'une autre tournait sur le même fichier : relancée après.
    pending: HashMap<(PathBuf, &'static str), Option<String>>,
    /// ruff : empreinte du dernier texte analysé par fichier. Le même texte n'est pas réanalysé
    /// (l'enregistrement qui suit une pause dans la frappe : ruff vient de le lire).
    sent: HashMap<PathBuf, u64>,
    /// ty résident, un par projet (ligne de commande s'il ne peut pas servir).
    tyd: std::sync::Arc<crate::tyd::Pool>,
}

impl Default for Linter {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { tx, rx, running: HashMap::new(), pending: HashMap::new(), sent: HashMap::new(), tyd: Default::default() }
    }
}

fn text_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Ouverture ou enregistrement : tous les outils.
    Save,
    /// Pendant la frappe : seulement les outils rapides qui lisent le texte en mémoire (ruff).
    Edit,
}

impl Linter {
    /// Un ty résident tourne-t-il ?
    pub fn ty_running(&self) -> bool {
        self.tyd.running()
    }

    /// Arrête les ty résidents (plus aucun onglet Python dans un projet d'une autre techno).
    pub fn release_ty(&self) {
        self.tyd.release();
    }

    pub fn request(&mut self, ctx: &egui::Context, root: &Path, path: &Path, lang: Language, text: &str, trigger: Trigger, settings: &Settings) {
        let mut jobs: Vec<&'static str> = Vec::new();
        match lang {
            Language::Php => {
                // Mago (Rust, ~0,1 s par fichier) lit le texte en mémoire : aussi pendant la frappe.
                // Mago résident : il suit déjà ce fichier.
                if settings.linter("mago") && !crate::magod::RUNNING.load(std::sync::atomic::Ordering::Relaxed) {
                    jobs.push("mago");
                }
                if trigger == Trigger::Save && settings.linter("phpstan") {
                    jobs.push("phpstan");
                }
            }
            Language::Python => {
                if settings.linter("ruff") {
                    jobs.push("ruff");
                }
                if trigger == Trigger::Save && settings.linter("ty") {
                    jobs.push("ty");
                }
                if trigger == Trigger::Save && settings.linter("basedpyright") {
                    jobs.push("basedpyright");
                }
            }
            Language::JavaScript | Language::TypeScript | Language::Tsx if trigger == Trigger::Save && settings.linter("oxlint") => jobs.push("oxlint"),
            // Node démarre en ~0,3 s : à l'enregistrement seulement. Les blocs d'un gabarit
            // sont vérifiés pendant la frappe par pagetpl.
            Language::Html if trigger == Trigger::Save && settings.linter("html-validate") => jobs.push("html-validate"),
            _ => {}
        }
        for tool in jobs {
            let key = (path.to_path_buf(), tool);
            if self.running.contains_key(&key) {
                self.pending.insert(key, reads_text(tool).then(|| text.to_string()));
                continue;
            }
            // ruff ne dépend que du texte (et de la configuration) : déjà analysé, rien à refaire.
            if tool == "ruff" && self.sent.get(path) == Some(&text_hash(text)) {
                continue;
            }
            self.spawn(ctx, root, path, tool, reads_text(tool).then(|| text.to_string()), settings);
        }
    }

    /// Oublie les textes déjà analysés de ce fichier : la prochaine demande relance tout (F9).
    pub fn forget(&mut self, path: &Path) {
        self.sent.remove(path);
    }

    fn spawn(&mut self, ctx: &egui::Context, root: &Path, path: &Path, tool: &'static str, text: Option<String>, settings: &Settings) {
        let Some(exe) = find_tool(tool, root, settings) else {
            crate::tools::want_exe(tool, t("Analyse du code"));
            let _ = self.tx.send(LintResult {
                path: path.to_path_buf(),
                source: tool,
                diagnostics: Vec::new(),
                error: Some(tr!("{} introuvable (réglage « tools » pour indiquer son chemin)", tool)),
                ms: 0,
            });
            return;
        };
        self.running.insert((path.to_path_buf(), tool), Instant::now());
        if tool == "ruff"
            && let Some(t) = &text
        {
            self.sent.insert(path.to_path_buf(), text_hash(t));
        }
        let (tx, ctx, root, path) = (self.tx.clone(), ctx.clone(), root.to_path_buf(), path.to_path_buf());
        let memory = settings.phpstan_memory.clone();
        let tyd = (tool == "ty").then(|| std::sync::Arc::clone(&self.tyd));
        std::thread::spawn(move || {
            let started = Instant::now();
            // ty résident d'abord : la ligne de commande s'il ne peut pas servir.
            let resident = tyd.and_then(|pool| pool.check(&exe, &root, &path)).map(|v| Ok(finish_ty(&v, &path, &root, text.as_deref())));
            let out = resident.unwrap_or_else(|| run_tool(tool, &exe, &root, &path, text.as_deref(), &memory));
            let (diagnostics, error) = match out {
                Ok(d) => (d, None),
                Err(e) => (Vec::new(), Some(e)),
            };
            let _ = tx.send(LintResult { path, source: tool, diagnostics, error, ms: started.elapsed().as_millis() as u64 });
            ctx.request_repaint();
        });
    }

    /// Résultats arrivés depuis la dernière image ; relance les analyses en attente.
    pub fn poll(&mut self, ctx: &egui::Context, root: &Path, settings: &Settings) -> Vec<LintResult> {
        let results: Vec<LintResult> = self.rx.try_iter().collect();
        for r in &results {
            crate::prof::startup(&format!("analyse {} : résultat ({} ms)", r.source, r.ms));
        }
        let mut fresh = Vec::with_capacity(results.len());
        for r in results {
            let key = (r.path.clone(), r.source);
            self.running.remove(&key);
            if r.error.is_some() && r.source == "ruff" {
                self.sent.remove(&r.path);
            }
            if let Some(text) = self.pending.remove(&key) {
                self.spawn(ctx, root, &r.path, r.source, text, settings);
                // Le résultat d'un texte déjà dépassé : celui de la relance le remplace bientôt
                // (pas de soulignements décalés entre les deux).
                if r.error.is_none() {
                    continue;
                }
            }
            fresh.push(r);
        }
        fresh
    }
}

/// Outils qui analysent le texte en mémoire (entrée standard), même non enregistré.
fn reads_text(tool: &str) -> bool {
    matches!(tool, "ruff" | "mago" | "html-validate")
}

/// Codes de Mago écartés : les plus stricts (types `mixed`, types moins précis, redondances,
/// annotations manquantes), à la manière d'un niveau moyen de PHPStan. Le reste — `null` ou
/// `false` utilisés sans vérification, appels invalides, noms inconnus — est gardé.
/// Les analyseurs externes, par leur nom dans le réglage `linters` (aussi la clé de leurs résultats).
pub const TOOLS: &[&str] = &["mago", "phpstan", "ruff", "ty", "basedpyright", "oxlint", "html-validate"];

pub const MAGO_IGNORED: &[&str] = &[
    "mixed-argument", "mixed-array-access", "mixed-array-assignment", "mixed-array-index", "mixed-assignment", "mixed-clone", "mixed-destructuring-shape",
    "mixed-method-access", "mixed-operand", "mixed-property-access", "mixed-property-type-coercion", "mixed-return-statement", "less-specific-argument",
    "less-specific-nested-argument-type", "less-specific-nested-return-statement", "less-specific-return-statement", "possibly-invalid-argument",
    "possibly-invalid-array-access", "possibly-invalid-clone", "possibly-invalid-iterator", "possibly-invalid-operand", "possibly-invalid-property-write",
    "redundant-cast", "redundant-comparison", "redundant-condition", "redundant-docblock-type", "redundant-isset-check", "redundant-key-check",
    "redundant-logical-operation", "redundant-nonnull-entry-check", "redundant-nonnull-type-comparison", "redundant-null-coalesce", "redundant-nullsafe-operator",
    "redundant-type-comparison", "unused-method", "unused-parameter", "unused-property", "unused-template-parameter", "missing-api-or-internal",
    "missing-constant-type", "missing-override-attribute", "missing-parameter-type", "missing-property-type", "missing-return-type", "missing-template-parameter",
    "invalid-type-cast", "template-constraint-violation", "duplicate-definition",
];

/// .tenet/mago.toml, régénéré par tenet : tout le projet sert de base de symboles
/// (vendor/ compris, sans y chercher d'erreurs), seuls les codes utiles sont gardés.
fn mago_config(root: &Path) -> PathBuf {
    let path = root.join(".tenet/mago.toml");
    let ignore = MAGO_IGNORED.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ");
    let text = format!(
        "# Généré par tenet pour Mago : ne pas modifier (un mago.toml à la racine du projet prend le dessus).\n\
         [source]\npaths = [\".\"]\nincludes = [\"vendor\"]\nexcludes = [\"vendor\", \"node_modules\", \".git\", \".venv\", \".tenet\"]\n\n\
         [analyzer]\nfind-unused-definitions = false\nignore = [{ignore}]\n"
    );
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        let _ = std::fs::create_dir_all(root.join(".tenet"));
        let _ = std::fs::write(&path, text);
    }
    path
}

/// Règles de html-validate écartées : style d'écriture (`<br/>`, espaces en fin de ligne,
/// `style=`), accessibilité et attributs anciens des courriels HTML (des milliers de constats
/// sur un projet réel, aucun bug). Restent la structure (balises mal fermées ou mal placées),
/// les doublons (`id`, attributs), les attributs et entités invalides, les noms inconnus.
pub const HTML_VALIDATE_OFF: &[&str] = &[
    "no-inline-style", "no-trailing-whitespace", "void-style", "prefer-tbody", "no-self-closing", "no-implicit-input-type", "no-implicit-button-type",
    "attribute-boolean-style", "attribute-empty-style", "attr-case", "attr-quotes", "element-case", "doctype-style", "no-style-tag", "long-title",
    "no-deprecated-attr", "deprecated", "no-conditional-comment", "text-content", "element-required-content", "element-required-attributes",
    "valid-autocomplete", "input-attributes", "presentation-role-style", "no-redundant-role", "no-redundant-for", "aria-allowed-attr",
    "aria-label-misuse", "hidden-focusable", "input-missing-label", "no-autoplay", "prefer-native-element", "prefer-button", "unique-landmark",
    "require-sri", "require-csp-nonce", "autocomplete-password", "no-unknown-elements", "missing-doctype", "tel-non-breaking", "no-utf8-bom", "form-dup-name", "no-implicit-close",
    "wcag/h30", "wcag/h32", "wcag/h36", "wcag/h37", "wcag/h63", "wcag/h67", "wcag/h71",
];

/// .tenet/htmlvalidate.json, régénéré par tenet (un `.htmlvalidate.json` du projet prend le
/// dessus) : la configuration recommandée, moins les règles de [`HTML_VALIDATE_OFF`].
fn html_validate_config(root: &Path) -> PathBuf {
    let path = root.join(".tenet/htmlvalidate.json");
    let rules: serde_json::Map<String, Value> = HTML_VALIDATE_OFF.iter().map(|r| (r.to_string(), Value::from("off"))).collect();
    // Les balises de mPDF (pages imprimées, factures en PDF) : connues, pas d'« élément inconnu ».
    let flow = serde_json::json!({ "flow": true, "void": true });
    let block = serde_json::json!({ "flow": true, "permittedContent": ["@flow"] });
    let mut mpdf = serde_json::Map::new();
    for e in ["pagebreak", "formfeed", "columns", "columnbreak", "column_break", "tocpagebreak", "tocentry", "indexentry", "indexinsert", "sethtmlpageheader", "sethtmlpagefooter", "setpageheader", "setpagefooter", "barcode", "watermarktext", "watermarkimage", "bookmark", "annotation", "dottab", "toc"] {
        mpdf.insert(e.into(), flow.clone());
    }
    for e in ["htmlpageheader", "htmlpagefooter"] {
        mpdf.insert(e.into(), block.clone());
    }
    let text = serde_json::to_string_pretty(&serde_json::json!({ "root": true, "extends": ["html-validate:recommended"], "elements": ["html5", mpdf], "rules": rules })).unwrap_or_default() + "\n";
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        let _ = std::fs::create_dir_all(root.join(".tenet"));
        let _ = std::fs::write(&path, text);
    }
    path
}

/// L'environnement Python d'un fichier : le `.venv` (ou `venv`) le plus proche en remontant
/// vers la racine du projet, sinon celui de `VIRTUAL_ENV`. Rend (dossier du projet, venv).
/// Un venv inutilisable ici (voir [`venv_usable`]) est passé.
pub fn python_env(file: &Path, root: &Path) -> Option<(PathBuf, PathBuf)> {
    if let Some((d, v)) = nearest_venv(file, root).filter(|(_, v)| venv_usable(v)) {
        return Some((d, v));
    }
    let v = PathBuf::from(std::env::var_os("VIRTUAL_ENV")?);
    (v.join("pyvenv.cfg").is_file() && venv_usable(&v)).then(|| (root.to_path_buf(), v))
}

/// Les venv (`.venv`, `venv`) en remontant du fichier vers la racine du projet : le premier
/// utilisable, sinon le plus proche. Rend (dossier du projet, venv).
fn nearest_venv(file: &Path, root: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut first = None;
    let mut dir = file.parent();
    while let Some(d) = dir {
        for name in [".venv", "venv"] {
            let v = d.join(name);
            if v.join("pyvenv.cfg").is_file() {
                if venv_usable(&v) {
                    return Some((d.to_path_buf(), v));
                }
                first.get_or_insert((d.to_path_buf(), v));
            }
        }
        if d == root || !d.starts_with(root) {
            break;
        }
        dir = d.parent();
    }
    first
}

/// Les paquets du venv sont là où Python les cherche sur ce système. Un venv créé sous
/// Windows (`Lib\site-packages`, `Scripts\`) puis synchronisé vers Linux ou macOS n'a pas de
/// `lib/pythonX.Y/site-packages` : ty refuse alors d'analyser tout le projet.
pub fn venv_usable(venv: &Path) -> bool {
    if cfg!(windows) {
        return venv.join("Lib/site-packages").is_dir();
    }
    ["lib", "lib64"].iter().any(|l| {
        std::fs::read_dir(venv.join(l)).is_ok_and(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().starts_with("python") && e.path().join("site-packages").is_dir()))
    })
}

/// Le dossier du projet d'un fichier dont le venv est inutilisable ici (et aucun autre ne
/// sert) : ty le trouverait seul et refuserait tout le projet.
pub fn foreign_venv(file: &Path, root: &Path) -> Option<PathBuf> {
    if python_env(file, root).is_some() {
        return None;
    }
    nearest_venv(file, root).map(|(d, _)| d)
}

/// L'interpréteur d'un venv.
pub fn venv_python(venv: &Path) -> PathBuf {
    let unix = venv.join("bin/python");
    if unix.exists() { unix } else { venv.join("Scripts/python.exe") }
}

pub(crate) fn run_tool(tool: &str, exe: &Path, root: &Path, path: &Path, text: Option<&str>, memory: &str) -> Result<Vec<Diagnostic>, String> {
    let mut cmd = crate::platform::command(exe);
    cmd.current_dir(root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    match tool {
        "phpstan" => {
            cmd.args(["analyse", "--error-format=json", "--no-progress", "--no-interaction"]);
            cmd.arg(format!("--memory-limit={memory}"));
            let cfg = root.join(".tenet/phpstan.neon");
            if cfg.exists() {
                cmd.arg("-c").arg(cfg);
            }
            cmd.arg(path);
        }
        "ruff" => {
            cmd.args(["check", "--output-format=json", "--no-fix", "--quiet", "--stdin-filename"]).arg(path).arg("-");
        }
        "mago" => {
            cmd.arg("--workspace").arg(root);
            if !root.join("mago.toml").exists() {
                cmd.arg("--config").arg(mago_config(root));
            }
            cmd.args(["--colors", "never", "analyze", "--reporting-format", "json", "--stdin-input"]).arg(path.strip_prefix(root).unwrap_or(path));
        }
        "basedpyright" => {
            // Le venv du script (uv, python -m venv) : sinon, tous ses imports sont « introuvables ».
            if let Some((project, venv)) = python_env(path, root) {
                cmd.current_dir(project).arg("--pythonpath").arg(venv_python(&venv));
            }
            cmd.arg("--outputjson").arg(path);
        }
        "ty" => {
            cmd.arg("check");
            // Le venv du script (uv, python -m venv) : sinon, tous ses imports sont « introuvables ».
            if let Some((project, venv)) = python_env(path, root) {
                cmd.current_dir(&project).arg("--project").arg(&project).arg("--python").arg(&venv);
            } else if let Some(project) = foreign_venv(path, root) {
                // Un venv d'un autre système : le Python installé ici à la place (sans les
                // paquets du venv, mais le fichier est analysé).
                if let Some(python) = crate::platform::which("python3").or_else(|| crate::platform::which("python")) {
                    cmd.current_dir(&project).arg("--project").arg(&project).arg("--python").arg(python);
                }
            }
            // Variables et attributs peut-être absents : désactivés par défaut, des bugs fréquents
            // (les mêmes règles que pour ty résident).
            cmd.args(["--output-format", "gitlab", "--no-progress"]);
            for (rule, level) in crate::tyd::RULES {
                cmd.arg(format!("--{level}")).arg(rule);
            }
            cmd.arg(path);
        }
        "oxlint" => {
            // Sans configuration dans le projet : celle de Tenet (globaux du projet, règles
            // bruyantes retirées).
            if let Some(config) = crate::jspolicy::oxlint_config(root) {
                cmd.arg("-c").arg(config);
            }
            cmd.args(["--format", "json"]).arg(path);
        }
        "html-validate" => {
            if !root.join(".htmlvalidate.json").exists() && !root.join(".htmlvalidate.mjs").exists() && !root.join(".htmlvalidate.cjs").exists() {
                cmd.arg("--config").arg(html_validate_config(root));
            }
            cmd.args(["--formatter", "json", "--stdin", "--stdin-filename"]).arg(path);
        }
        _ => return Err(tr!("outil inconnu : {}", tool)),
    }
    // Un gabarit : le validateur lit ses marqueurs neutralisés (mêmes lignes et colonnes).
    let masked = if tool == "html-validate" {
        let disk = if text.is_none() { std::fs::read_to_string(path).ok() } else { None };
        text.or(disk.as_deref()).and_then(|t| crate::pagetpl::masked(root, path, t)).or(disk)
    } else {
        None
    };
    // Seuls ruff, mago et html-validate lisent le texte sur l'entrée standard. Les autres ne la
    // lisent jamais : leur écrire un gros fichier remplissait le tube pendant qu'ils
    // remplissaient le leur (beaucoup de constats), et chacun attendait l'autre pour toujours.
    let input = if matches!(tool, "ruff" | "mago" | "html-validate") { masked.or_else(|| text.map(str::to_string)) } else { None };
    if input.is_none() {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().map_err(|e| format!("{tool} : {e}"))?;
    // Écrit sur un autre fil : la sortie est lue en même temps (un outil peut répondre avant
    // d'avoir tout lu).
    let writer = child.stdin.take().zip(input).map(|(mut stdin, t)| std::thread::spawn(move || drop(stdin.write_all(t.as_bytes()))));
    let out = child.wait_with_output().map_err(|e| format!("{tool} : {e}"))?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    // PHPStan peut écrire des avertissements avant son JSON.
    let json_start = stdout.find(['{', '[']).unwrap_or(0);
    let value: Value = serde_json::from_str(&stdout[json_start..]).map_err(|_| {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.lines().chain(stdout.lines()).find(|l| !l.trim().is_empty()).unwrap_or(t("sortie illisible")).trim().to_string();
        format!("{tool} : {}", msg.chars().take(200).collect::<String>())
    })?;
    Ok(match tool {
        "phpstan" => parse_phpstan(&value),
        "ruff" => {
            let mut list = parse_ruff(&value);
            let disk = if text.is_none() { std::fs::read_to_string(path).ok() } else { None };
            crate::pypolicy::ruff(&mut list, path, text.or(disk.as_deref()).unwrap_or(""));
            list
        }
        "ty" => finish_ty(&value, path, root, text),
        "mago" => parse_mago(&value, text.unwrap_or("")),
        "html-validate" => {
            let mut list = parse_html_validate(&value);
            // `&nbsp` sans point-virgule : « entité inconnue » suffit, sans « & brut » au même endroit.
            let refs: Vec<(usize, usize)> = list.iter().filter(|d| d.message.ends_with("[unrecognized-char-ref]")).map(|d| (d.line, d.col)).collect();
            list.retain(|d| !(d.message.ends_with("[no-raw-characters]") && refs.contains(&(d.line, d.col))));
            let disk = if text.is_none() { std::fs::read_to_string(path).ok() } else { None };
            if let Some(t) = text.or(disk.as_deref()) {
                crate::pagetpl::refine(root, path, t, &mut list);
            }
            list
        }
        "oxlint" => {
            let mut list = parse_oxlint(&value);
            let text = text.map(str::to_string).or_else(|| std::fs::read_to_string(path).ok()).unwrap_or_default();
            crate::jspolicy::oxlint(&mut list, path, &text);
            // Failles devinables : HTML venu de l'adresse, écouteurs « message ».
            list.extend(crate::jssec::check(&text));
            list
        }
        _ => {
            let mut list = parse_pyright(&value);
            py_filter(&mut list, path, root, text);
            list
        }
    })
}

fn parse_phpstan(v: &Value) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if let Some(files) = v.get("files").and_then(Value::as_object) {
        for f in files.values() {
            for m in f.get("messages").and_then(Value::as_array).into_iter().flatten() {
                let line = m.get("line").and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
                let mut message = m.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                let id = m.get("identifier").and_then(Value::as_str).unwrap_or("");
                // Seul ce qui empêche le code de tourner est une erreur (syntaxe) ; le reste
                // (types, propriétés inconnues…) est un avertissement : l'onglet ne rougit pas.
                let severity = if id.starts_with("phpstan.parse") || message.starts_with("Syntax error") { Severity::Error } else { Severity::Warning };
                // Une phrase claire quand on en a une ; l'original reste en note.
                let original = message.clone();
                let clear = crate::phpmsg::humanize(&original);
                if let Some(c) = &clear {
                    message = c.clone();
                }
                if let Some(id) = m.get("identifier").and_then(Value::as_str) {
                    message = format!("{message} [{id}]");
                }
                if let Some(tip) = m.get("tip").and_then(Value::as_str) {
                    message = format!("{message}\n→ {}", tip.replace('💡', "").trim());
                }
                if clear.is_some() {
                    message = format!("{message}\n→ PHPStan : {original}");
                }
                out.push(Diagnostic { line, col: 0, end_line: line, end_col: 0, severity, message, source: "PHPStan", related: Vec::new() });
            }
        }
    }
    for e in v.get("errors").and_then(Value::as_array).into_iter().flatten() {
        if let Some(msg) = e.as_str() {
            out.push(Diagnostic { line: 0, col: 0, end_line: 0, end_col: 0, severity: Severity::Warning, message: msg.to_string(), source: "PHPStan", related: Vec::new() });
        }
    }
    out
}

fn parse_ruff(v: &Value) -> Vec<Diagnostic> {
    let pos = |o: Option<&Value>| {
        let row = o.and_then(|l| l.get("row")).and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
        let col = o.and_then(|l| l.get("column")).and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
        (row, col)
    };
    v.as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let (line, col) = pos(d.get("location"));
            let (end_line, end_col) = pos(d.get("end_location"));
            let code = d.get("code").and_then(Value::as_str).unwrap_or("");
            // Seuls la syntaxe et les noms inconnus plantent ; le style n'est qu'une remarque.
            let severity = match crate::phpmsg::ruff_level(code) {
                crate::phpmsg::RuffLevel::Error => Severity::Error,
                crate::phpmsg::RuffLevel::Warning => Severity::Warning,
                crate::phpmsg::RuffLevel::Weak => Severity::Weak,
                crate::phpmsg::RuffLevel::Info => Severity::Info,
            };
            let original = d.get("message").and_then(Value::as_str).unwrap_or("");
            let message = match crate::phpmsg::humanize_ruff(code, original) {
                Some(clear) => format!("{clear} [{code}]\n→ ruff : {original}"),
                None => format!("{original} [{code}]"),
            };
            Diagnostic { line, col, end_line, end_col, severity, message, source: "ruff", related: Vec::new() }
        })
        .collect()
}

/// Mago : positions en octets dans le texte analysé.
fn parse_mago(v: &Value, text: &str) -> Vec<Diagnostic> {
    let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let pos = |b: usize| {
        let b = b.min(text.len());
        let line = starts.partition_point(|&s| s <= b) - 1;
        (line, text.get(starts[line]..b).map_or(0, |t| t.chars().count()))
    };
    let mut out: Vec<Diagnostic> = v
        .get("issues")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|d| {
            let ann = d.get("annotations").and_then(Value::as_array).and_then(|a| a.iter().find(|x| x.get("kind").and_then(Value::as_str) == Some("Primary")).or(a.first()));
            let span = ann.and_then(|a| a.get("span"))?;
            let a = span.pointer("/start/offset").and_then(Value::as_u64)? as usize;
            let z = span.pointer("/end/offset").and_then(Value::as_u64).map_or(a + 1, |z| z as usize);
            let (line, col) = pos(a);
            let (end_line, end_col) = pos(z.max(a + 1));
            let code = d.get("code").and_then(Value::as_str).unwrap_or("");
            // Mêmes règles que le Mago résident : seules les erreurs sûres restent rouges.
            let (severity, message) = crate::magod::message(d, code, crate::magod::SURE_ERRORS.contains(&code))?;
            Some(Diagnostic { line, col, end_line, end_col, severity, message, source: "Mago", related: Vec::new() })
        })
        .collect();
    crate::phpmsg::mago_dedupe(&mut out);
    out
}

/// Les constats de ty (format « gitlab », de `ty check` ou du serveur résident), filtrés.
fn finish_ty(value: &Value, path: &Path, root: &Path, text: Option<&str>) -> Vec<Diagnostic> {
    let mut list = parse_ty(value);
    py_filter(&mut list, path, root, text);
    let disk = if text.is_none() { std::fs::read_to_string(path).ok() } else { None };
    crate::pypolicy::ty_on_disk(&mut list, path, text.or(disk.as_deref()).unwrap_or(""));
    list
}

/// ty (Astral) : format « gitlab », lignes et colonnes à partir de 1.
fn parse_ty(v: &Value) -> Vec<Diagnostic> {
    let pos = |o: Option<&Value>| {
        let line = o.and_then(|p| p.get("line")).and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
        let col = o.and_then(|p| p.get("column")).and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
        (line, col)
    };
    v.as_array()
        .into_iter()
        .flatten()
        // Les avertissements sur la configuration (règle inconnue dans pyproject.toml) visent ce
        // fichier-là, pas le script (ty résident ne les donne pas).
        .filter(|d| d.pointer("/location/path").and_then(Value::as_str).is_none_or(|p| p.ends_with(".py") || p.ends_with(".pyi")))
        .map(|d| {
            let p = d.pointer("/location/positions");
            let (line, col) = pos(p.and_then(|p| p.get("begin")));
            let (end_line, end_col) = pos(p.and_then(|p| p.get("end")));
            let code = d.get("check_name").and_then(Value::as_str).unwrap_or("");
            let text = d.get("description").and_then(Value::as_str).unwrap_or("");
            let text = text.strip_prefix(&format!("{code}: ")).unwrap_or(text);
            // Seul ce qui plante sûrement est une erreur : les types déduits, les valeurs
            // peut-être None et les modules introuvables (le venv) sont des avertissements.
            let severity = match d.get("severity").and_then(Value::as_str) {
                Some("major" | "critical" | "blocker") if crate::phpmsg::ty_sure_error(code) => Severity::Error,
                Some("major" | "critical" | "blocker" | "minor") => Severity::Warning,
                _ => Severity::Info,
            };
            let message = match crate::phpmsg::humanize_ty(text) {
                Some(clear) => format!("{clear} [{code}]\n→ ty : {text}"),
                None => format!("{text} [{code}]"),
            };
            Diagnostic { line, col, end_line, end_col, severity, message, source: "ty", related: Vec::new() }
        })
        .collect()
}

/// Les règles de html-validate qui signalent une page mal formée (balises mal fermées,
/// attributs cassés) : des erreurs ; le reste, des avertissements.
const HTML_VALIDATE_ERRORS: &[&str] = &["parser-error", "close-order", "close-attr", "no-dup-attr", "attr-delimiter", "no-raw-characters", "unrecognized-char-ref"];

/// html-validate : une liste de fichiers et leurs messages ; ligne et colonne à partir de 1,
/// `size` en caractères.
fn parse_html_validate(v: &Value) -> Vec<Diagnostic> {
    v.as_array()
        .into_iter()
        .flatten()
        .flat_map(|f| f.get("messages").and_then(Value::as_array).into_iter().flatten())
        .map(|m| {
            let line = m.get("line").and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
            let col = m.get("column").and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
            let len = m.get("size").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
            let code = m.get("ruleId").and_then(Value::as_str).unwrap_or("");
            let severity = if HTML_VALIDATE_ERRORS.contains(&code) { Severity::Error } else { Severity::Warning };
            let message = format!("{} [{code}]", m.get("message").and_then(Value::as_str).unwrap_or(""));
            Diagnostic { line, col, end_line: line, end_col: col + len, severity, message, source: "html-validate", related: Vec::new() }
        })
        .collect()
}

/// Oxlint : une étiquette par diagnostic, ligne et colonne à partir de 1, longueur en octets.
fn parse_oxlint(v: &Value) -> Vec<Diagnostic> {
    v.get("diagnostics")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|d| {
            let span = d.pointer("/labels/0/span");
            let line = span.and_then(|s| s.get("line")).and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
            let col = span.and_then(|s| s.get("column")).and_then(Value::as_u64).unwrap_or(1).max(1) as usize - 1;
            let len = span.and_then(|s| s.get("length")).and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
            let code = d.get("code").and_then(Value::as_str).unwrap_or("");
            let severity = match d.get("severity").and_then(Value::as_str) {
                Some("error") => Severity::Error,
                Some("warning") => Severity::Warning,
                _ => Severity::Info,
            };
            let mut message = format!("{} [{code}]", d.get("message").and_then(Value::as_str).unwrap_or(""));
            if let Some(help) = d.get("help").and_then(Value::as_str) {
                message = format!("{message}\n→ {help}");
            }
            Diagnostic { line, col, end_line: line, end_col: col + len, severity, message, source: "oxlint", related: Vec::new() }
        })
        .collect()
}

/// Les constats d'un analyseur de types Python réduits à ce qui signale un vrai bug (voir
/// [`crate::pypolicy`]).
fn py_filter(list: &mut Vec<Diagnostic>, path: &Path, root: &Path, text: Option<&str>) {
    let read;
    let text = match text {
        Some(t) => t,
        None => {
            read = std::fs::read_to_string(path).unwrap_or_default();
            &read
        }
    };
    crate::pypolicy::apply(list, text, crate::pypolicy::pyright_configured(path, root));
}

#[cfg(test)]
pub fn parse_ty_for_tests(v: &Value) -> Vec<Diagnostic> {
    parse_ty(v)
}

#[cfg(test)]
pub fn parse_pyright_for_tests(v: &Value) -> Vec<Diagnostic> {
    parse_pyright(v)
}

fn parse_pyright(v: &Value) -> Vec<Diagnostic> {
    let pos = |o: Option<&Value>| {
        let line = o.and_then(|p| p.get("line")).and_then(Value::as_u64).unwrap_or(0) as usize;
        let col = o.and_then(|p| p.get("character")).and_then(Value::as_u64).unwrap_or(0) as usize;
        (line, col)
    };
    v.get("generalDiagnostics")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|d| {
            let range = d.get("range");
            let (line, col) = pos(range.and_then(|r| r.get("start")));
            let (end_line, end_col) = pos(range.and_then(|r| r.get("end")));
            let severity = match d.get("severity").and_then(Value::as_str) {
                Some("error") => Severity::Error,
                Some("warning") => Severity::Warning,
                _ => Severity::Info,
            };
            let mut message = d.get("message").and_then(Value::as_str).unwrap_or("").to_string();
            if let Some(rule) = d.get("rule").and_then(Value::as_str) {
                message = format!("{message} [{rule}]");
            }
            Diagnostic { line, col, end_line, end_col, severity, message, source: "basedpyright", related: Vec::new() }
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Un faux ruff : lit le texte, attend `delay` secondes, ne trouve rien.
    fn fake_ruff(dir: &Path, delay: &str) -> Settings {
        std::fs::create_dir_all(dir).unwrap();
        let exe = dir.join("ruff");
        std::fs::write(&exe, format!("#!/bin/sh\ncat > /dev/null\nsleep {delay}\necho '[]'\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut s = Settings::default();
        s.linters = vec!["ruff".into()];
        s.tools.insert("ruff".into(), exe.to_string_lossy().into_owned());
        s
    }

    fn wait(l: &mut Linter, ctx: &egui::Context, root: &Path, s: &Settings) -> Vec<LintResult> {
        let mut out = Vec::new();
        let start = Instant::now();
        while (!l.running.is_empty() || out.is_empty()) && start.elapsed() < Duration::from_secs(10) {
            out.extend(l.poll(ctx, root, s));
            std::thread::sleep(Duration::from_millis(5));
        }
        out
    }

    #[test]
    fn ty_config_warnings_stay_off_the_script() {
        let v = serde_json::json!([
            { "check_name": "renamed-rule", "description": "renamed-rule: `unresolved-import` was renamed", "severity": "minor", "location": { "path": "pyproject.toml", "positions": { "begin": { "line": 2, "column": 1 }, "end": { "line": 2, "column": 5 } } } },
            { "check_name": "unresolved-reference", "description": "unresolved-reference: Name `x` used when not defined", "severity": "major", "location": { "path": "a.py", "positions": { "begin": { "line": 1, "column": 1 }, "end": { "line": 1, "column": 2 } } } },
        ]);
        let list = parse_ty(&v);
        assert_eq!(list.len(), 1);
        assert!(list[0].message.contains("unresolved-reference"));
    }

    /// Un venv créé sous Windows dans un dossier synchronisé : inutilisable ici, il n'est pas
    /// donné à ty (qui refuserait tout le projet) ; un venv d'ici l'est.
    #[test]
    fn venv_from_another_system_is_set_aside() {
        // Un venv activé passerait devant.
        if std::env::var_os("VIRTUAL_ENV").is_some() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("tenet-venv-{}", std::process::id()));
        let file = dir.join("src/app.py");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".venv/Lib/site-packages")).unwrap();
        std::fs::create_dir_all(dir.join(".venv/Scripts")).unwrap();
        std::fs::write(dir.join(".venv/pyvenv.cfg"), "home = C:\\Python312\n").unwrap();
        assert_eq!(python_env(&file, &dir), None);
        assert_eq!(foreign_venv(&file, &dir), Some(dir.clone()));
        std::fs::create_dir_all(dir.join(".venv/lib/python3.12/site-packages")).unwrap();
        assert_eq!(python_env(&file, &dir), Some((dir.clone(), dir.join(".venv"))));
        assert_eq!(foreign_venv(&file, &dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ruff_is_not_rerun_on_the_same_text() {
        let dir = std::env::temp_dir().join(format!("tenet-lint-same-{}", std::process::id()));
        let s = fake_ruff(&dir, "0");
        let (ctx, mut l, file) = (egui::Context::default(), Linter::default(), dir.join("a.py"));
        l.request(&ctx, &dir, &file, Language::Python, "x = 1\n", Trigger::Edit, &s);
        assert_eq!(wait(&mut l, &ctx, &dir, &s).len(), 1);
        // L'enregistrement du texte que la frappe vient de faire analyser : rien à relancer.
        l.request(&ctx, &dir, &file, Language::Python, "x = 1\n", Trigger::Save, &s);
        assert!(l.running.is_empty());
        // Un autre texte : relancé.
        l.request(&ctx, &dir, &file, Language::Python, "x = 2\n", Trigger::Edit, &s);
        assert_eq!(l.running.len(), 1);
        assert_eq!(wait(&mut l, &ctx, &dir, &s).len(), 1);
        // Analyse demandée (F9) : relancée même sur le même texte.
        l.forget(&file);
        l.request(&ctx, &dir, &file, Language::Python, "x = 2\n", Trigger::Save, &s);
        assert_eq!(l.running.len(), 1);
        wait(&mut l, &ctx, &dir, &s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_outdated_result_is_dropped_for_the_rerun() {
        let dir = std::env::temp_dir().join(format!("tenet-lint-stale-{}", std::process::id()));
        let s = fake_ruff(&dir, "0.3");
        let (ctx, mut l, file) = (egui::Context::default(), Linter::default(), dir.join("a.py"));
        l.request(&ctx, &dir, &file, Language::Python, "x = 1\n", Trigger::Edit, &s);
        // Pendant l'analyse : deux frappes, une seule relance (le dernier texte).
        l.request(&ctx, &dir, &file, Language::Python, "x = 12\n", Trigger::Edit, &s);
        l.request(&ctx, &dir, &file, Language::Python, "x = 123\n", Trigger::Edit, &s);
        assert_eq!(l.running.len(), 1);
        let mut results = Vec::new();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) && results.is_empty() {
            results.extend(l.poll(&ctx, &dir, &s));
            std::thread::sleep(Duration::from_millis(5));
        }
        // Le premier résultat (texte dépassé) n'est pas rendu : seul celui de la relance arrive.
        assert!(l.running.is_empty());
        assert_eq!(results.len(), 1);
        assert_eq!(l.sent.get(&file), Some(&text_hash("x = 123\n")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
