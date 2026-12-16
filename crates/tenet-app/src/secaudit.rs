//! « Audit de sécurité du projet » : des outils externes lancés à la demande, en arrière-plan,
//! leurs rapports (SARIF, JSON de ZAP) lus par `sarif.rs`.
//!
//! - Psalm (`--taint-analysis`) : une entrée de la requête qui atteint SQL, shell, HTML,
//!   fichiers… Sans configuration dans le projet, Tenet en écrit une dans `.tenet/psalm.xml`
//!   (rien ailleurs dans le projet ; cache de Psalm dans les données de Tenet), et lance Psalm
//!   depuis `.tenet/` quand `vendor/` manque (sinon Psalm refuse : pas d'autoloader).
//! - Gitleaks : secrets dans tout l'historique git (valeurs masquées par `--redact`, extraits
//!   jamais lus). Un secret encore présent dans HEAD (git blame : la ligne vient du commit du
//!   constat) va aussi dans les problèmes ; les autres ne sont que dans l'historique.
//! - Trivy (`config`) : Dockerfile, docker-compose, Kubernetes, Terraform.
//! - Opengrep : les règles de Tenet (assets/secaudit/opengrep.yaml, MIT) et celles du projet.
//! - ZAP (baseline, passif) : seulement une adresse locale (localhost, 127.0.0.1, ::1),
//!   confirmée par l'utilisateur, par l'image Docker zaproxy/zap-stable.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::i18n::{t, tr};
use crate::sarif::{self, Finding};
use crate::tools::{self, Phase, Status};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Which {
    Psalm,
    Gitleaks,
    Trivy,
    Opengrep,
    Zap,
}

pub const ALL: [Which; 5] = [Which::Psalm, Which::Gitleaks, Which::Trivy, Which::Opengrep, Which::Zap];

impl Which {
    /// Nom affiché, et source des diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            Which::Psalm => "Psalm",
            Which::Gitleaks => "Gitleaks",
            Which::Trivy => "Trivy",
            Which::Opengrep => "Opengrep",
            Which::Zap => "ZAP",
        }
    }

    pub fn purpose(self) -> &'static str {
        match self {
            Which::Psalm => "PHP : entrées de la requête qui atteignent SQL, shell, HTML, fichiers (analyse de propagation)",
            Which::Gitleaks => "Secrets (clés, mots de passe) dans tout l'historique git",
            Which::Trivy => "Dockerfile, docker-compose, Kubernetes, Terraform mal configurés",
            Which::Opengrep => "Motifs dangereux en PHP, JavaScript, Python (règles libres de Tenet et du projet)",
            Which::Zap => "Application en marche, analyse passive des réponses (Docker, adresse locale seulement)",
        }
    }

    /// L'outil de tools.rs qui le fournit (ZAP : l'image Docker).
    pub fn tool_id(self) -> Option<&'static str> {
        match self {
            Which::Psalm => Some("psalm"),
            Which::Gitleaks => Some("gitleaks"),
            Which::Trivy => Some("trivy"),
            Which::Opengrep => Some("opengrep"),
            Which::Zap => None,
        }
    }

    /// A-t-il quelque chose à voir dans ce projet ? (coché par défaut)
    pub fn applies(self, root: &Path) -> bool {
        match self {
            Which::Psalm => root.join("composer.json").is_file() || has_ext(root, "php"),
            Which::Gitleaks => root.join(".git").exists(),
            Which::Trivy => ["Dockerfile", "docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"].iter().any(|f| root.join(f).is_file()),
            Which::Opengrep => true,
            Which::Zap => false,
        }
    }
}

/// Un fichier `*.ext` à la racine ou un niveau en dessous (sans parcourir tout le projet).
fn has_ext(root: &Path, ext: &str) -> bool {
    let is = |p: &Path| p.extension().is_some_and(|e| e == ext);
    let Ok(rd) = std::fs::read_dir(root) else { return false };
    for e in rd.flatten() {
        let p = e.path();
        if is(&p) {
            return true;
        }
        if p.is_dir() && !e.file_name().to_string_lossy().starts_with('.') && e.file_name() != "vendor" && e.file_name() != "node_modules" {
            if std::fs::read_dir(&p).into_iter().flatten().flatten().any(|f| is(&f.path())) {
                return true;
            }
        }
    }
    false
}

/// Où en est un outil.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Waiting,
    Installing(String),
    Running,
    Done(usize),
    Failed(String),
    Cancelled,
}

impl Step {
    pub fn finished(&self) -> bool {
        matches!(self, Step::Done(_) | Step::Failed(_) | Step::Cancelled)
    }
}

/// Une analyse en cours (ou finie) : suivie par la fenêtre.
pub struct Audit {
    pub root: PathBuf,
    pub steps: Mutex<Vec<(Which, Step, Option<Instant>, Option<Duration>)>>,
    pub findings: Mutex<Vec<Finding>>,
    pub cancel: AtomicBool,
    /// Nombre d'outils finis (un résultat nouveau à publier dans les problèmes).
    pub generation: std::sync::atomic::AtomicUsize,
}

impl Audit {
    pub fn finished(&self) -> bool {
        self.steps.lock().map(|s| s.iter().all(|(_, st, ..)| st.finished())).unwrap_or(true)
    }

    fn set(&self, ctx: &egui::Context, w: Which, step: Step) {
        if let Ok(mut s) = self.steps.lock()
            && let Some(e) = s.iter_mut().find(|e| e.0 == w)
        {
            if step == Step::Running {
                e.2 = Some(Instant::now());
            }
            if step.finished() {
                e.3 = e.2.map(|t| t.elapsed());
            }
            e.1 = step;
        }
        ctx.request_repaint();
    }
}

/// Le dossier de travail de l'audit d'un projet (rapports, cache de Psalm), hors du projet.
pub fn work_dir(root: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut h);
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    crate::platform::data_dir().join("secaudit").join(format!("{name}-{:016x}", h.finish()))
}

/// Lance l'audit : un fil par outil, rien n'attend sur le fil de l'interface.
pub fn start(ctx: &egui::Context, root: &Path, which: &[Which], zap_target: Option<String>) -> Arc<Audit> {
    let audit = Arc::new(Audit {
        root: root.to_path_buf(),
        steps: Mutex::new(which.iter().map(|w| (*w, Step::Waiting, None, None)).collect()),
        findings: Mutex::new(Vec::new()),
        cancel: AtomicBool::new(false),
        generation: Default::default(),
    });
    for &w in which {
        let (a, ctx, target) = (audit.clone(), ctx.clone(), zap_target.clone());
        let _ = std::thread::Builder::new().name(format!("tenet-audit-{}", w.name())).spawn(move || {
            let result = run_one(&ctx, &a, w, target.as_deref());
            let step = match result {
                Ok(mut found) => {
                    let n = found.len();
                    if let Ok(mut f) = a.findings.lock() {
                        f.append(&mut found);
                    }
                    Step::Done(n)
                }
                Err(_) if a.cancel.load(Ordering::Relaxed) => Step::Cancelled,
                Err(e) => Step::Failed(e),
            };
            a.set(&ctx, w, step);
            a.generation.fetch_add(1, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }
    audit
}

/// Installe l'outil s'il manque (téléchargement épinglé, empreinte vérifiée), puis rend son
/// chemin.
fn ensure(ctx: &egui::Context, audit: &Audit, w: Which) -> Result<PathBuf, String> {
    let id = w.tool_id().ok_or("?")?;
    let tool = tools::tool(id).ok_or("?")?;
    if let Status::Tenet(p) | Status::System(p) = tools::status(tool) {
        return Ok(p);
    }
    let job = tools::install(ctx, tool);
    loop {
        if audit.cancel.load(Ordering::Relaxed) {
            job.cancel.store(true, Ordering::Relaxed);
        }
        match job.phase() {
            Phase::Done => break,
            Phase::Failed(e) => return Err(e),
            Phase::Cancelled => return Err(t("annulé").to_string()),
            Phase::Download { got, total } => audit.set(ctx, w, Step::Installing(tr!("téléchargement {} %", (got * 100).checked_div(total).unwrap_or(0)))),
            _ => audit.set(ctx, w, Step::Installing(t("installation").to_string())),
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    tools::refresh();
    match tools::status(tool) {
        Status::Tenet(p) | Status::System(p) => Ok(p),
        Status::Missing => Err(tr!("{} introuvable après l'installation", tool.name)),
    }
}

/// Lance `cmd` (sortie standard jetée, erreurs dans `log`) jusqu'au bout ou à l'annulation.
fn run_cmd(audit: &Audit, mut cmd: Command, log: &Path) -> Result<(), String> {
    let err = std::fs::File::create(log).map_err(|e| e.to_string())?;
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(err);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    loop {
        if audit.cancel.load(Ordering::Relaxed) {
            // L'enfant lancé ici, et lui seul.
            let _ = child.kill();
            let _ = child.wait();
            return Err(t("annulé").to_string());
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Les dernières lignes utiles d'un journal (message d'erreur d'un outil).
fn tail(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(4)..].join("\n");
    let tail: String = tail.chars().take(600).collect();
    if tail.is_empty() { t("l'outil n'a pas écrit de rapport").to_string() } else { tail }
}

/// Le rapport `out` lu en constats, ou l'erreur de l'outil.
fn read_report(out: &Path, log: &Path, root: &Path, tool: &'static str) -> Result<Vec<Finding>, String> {
    let text = std::fs::read_to_string(out).map_err(|_| tail(log))?;
    sarif::parse(&text, root, tool)
}

fn read_report_in(out: &Path, log: &Path, base: &Path, root: &Path, tool: &'static str) -> Result<Vec<Finding>, String> {
    let text = std::fs::read_to_string(out).map_err(|_| tail(log))?;
    sarif::parse_in(&text, base, root, tool)
}

fn run_one(ctx: &egui::Context, audit: &Audit, w: Which, zap_target: Option<&str>) -> Result<Vec<Finding>, String> {
    let root = audit.root.clone();
    let dir = work_dir(&root);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{} : {e}", dir.display()))?;
    let out = dir.join(format!("{}.sarif", w.name().to_lowercase()));
    let log = dir.join(format!("{}.log", w.name().to_lowercase()));
    let _ = std::fs::remove_file(&out);
    match w {
        Which::Psalm => {
            let (mut cmd, cwd) = psalm_command(ctx, audit, &root, &dir)?;
            audit.set(ctx, w, Step::Running);
            cmd.current_dir(&cwd).arg("--taint-analysis").arg("--output-format=compact").arg(format!("--report={}", out.display())).arg("--no-progress").arg(format!("--threads={}", threads()));
            run_cmd(audit, cmd, &log)?;
            let found = read_report_in(&out, &log, &cwd, &root, "Psalm")?;
            Ok(dedup(found.into_iter().filter(|f| f.rule.starts_with("Tainted")).collect()))
        }
        Which::Gitleaks => {
            let exe = ensure(ctx, audit, w)?;
            audit.set(ctx, w, Step::Running);
            let mut cmd = crate::platform::command(&exe);
            let git = root.join(".git").exists();
            cmd.arg(if git { "git" } else { "dir" }).arg(&root).args(["--report-format", "sarif", "--redact", "--no-banner", "--exit-code", "0", "--log-level", "error", "--report-path"]).arg(&out);
            run_cmd(audit, cmd, &log)?;
            let mut found = read_report(&out, &log, &root, "Gitleaks")?;
            // Les rapports gardent la valeur masquée : on les efface quand même.
            let _ = std::fs::remove_file(&out);
            if git {
                still_in_head(&root, &mut found);
            }
            for f in &mut found {
                f.level = sarif::Level::High;
                f.message = mask(&f.message);
            }
            Ok(found)
        }
        Which::Trivy => {
            let exe = ensure(ctx, audit, w)?;
            audit.set(ctx, w, Step::Running);
            let mut cmd = crate::platform::command(&exe);
            cmd.current_dir(&root).args(["config", "--format", "sarif", "--quiet", "--skip-dirs", "vendor,node_modules,.git", "--cache-dir"]).arg(dir.join("trivy-cache")).arg("--output").arg(&out).arg(".");
            run_cmd(audit, cmd, &log)?;
            read_report(&out, &log, &root, "Trivy")
        }
        Which::Opengrep => {
            let exe = ensure(ctx, audit, w)?;
            audit.set(ctx, w, Step::Running);
            let rules = dir.join("opengrep-tenet.yaml");
            std::fs::write(&rules, include_str!("../assets/secaudit/opengrep.yaml")).map_err(|e| e.to_string())?;
            let mut cmd = crate::platform::command(&exe);
            cmd.current_dir(&root).arg("scan").arg("--config").arg(&rules);
            for own in project_rules(&root) {
                cmd.arg("--config").arg(own);
            }
            cmd.args(["--sarif", "--quiet", "--exclude", "vendor", "--exclude", "node_modules", "--exclude", "*.min.js", "--output"]).arg(&out).arg(".");
            run_cmd(audit, cmd, &log)?;
            read_report(&out, &log, &root, "Opengrep")
        }
        Which::Zap => {
            let target = check_zap_target(zap_target.unwrap_or(""))?;
            if crate::platform::which("docker").is_none() {
                return Err(t("Docker introuvable : ZAP tourne dans l'image zaproxy/zap-stable").to_string());
            }
            audit.set(ctx, w, Step::Running);
            let wrk = dir.join("zap");
            let _ = std::fs::remove_dir_all(&wrk);
            std::fs::create_dir_all(&wrk).map_err(|e| e.to_string())?;
            // L'image tourne sous l'utilisateur « zap » : le dossier monté doit lui être ouvert.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&wrk, std::fs::Permissions::from_mode(0o777));
            }
            let args = zap_args(&target, &wrk, cfg!(target_os = "linux"));
            let mut cmd = crate::platform::command(&args[0]);
            cmd.args(&args[1..]);
            run_cmd(audit, cmd, &log)?;
            let text = std::fs::read_to_string(wrk.join("zap.json")).map_err(|_| tail(&log))?;
            sarif::parse_zap(&text)
        }
    }
}

fn threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).max(1))
}

/// Un constat par (règle, fichier, ligne) : Psalm en répète un par chemin de propagation.
fn dedup(mut v: Vec<Finding>) -> Vec<Finding> {
    let mut seen = std::collections::HashSet::new();
    v.retain(|f| seen.insert((f.rule.clone(), f.path.clone(), f.line)));
    v
}

/// Les règles d'Opengrep (ou de Semgrep) du projet, s'il en a.
fn project_rules(root: &Path) -> Vec<PathBuf> {
    [".opengrep.yml", ".opengrep.yaml", ".semgrep.yml", ".semgrep.yaml", ".semgrep", ".opengrep"].iter().map(|f| root.join(f)).filter(|p| p.exists()).collect()
}

/// Psalm : celui du projet (vendor/bin/psalm, avec sa configuration) s'il est complet ; sinon
/// psalm.phar de Tenet (ou du PATH), lancé par php, avec la configuration de `.tenet/`.
fn psalm_command(ctx: &egui::Context, audit: &Audit, root: &Path, dir: &Path) -> Result<(Command, PathBuf), String> {
    let vendor = root.join("vendor/autoload.php").is_file();
    let own_config = ["psalm.xml", "psalm.xml.dist"].iter().map(|f| root.join(f)).find(|p| p.is_file());
    if vendor
        && own_config.is_some()
        && let Some(p) = crate::platform::find_in([root.join("vendor/bin")], "psalm")
    {
        return Ok((crate::platform::command(p), root.to_path_buf()));
    }
    let config = write_psalm_config(root, &dir.join("psalm-cache"), vendor)?;
    let cwd = config.parent().unwrap_or(root).to_path_buf();
    let exe = match crate::platform::find_in([root.join("vendor/bin")], "psalm") {
        Some(p) if vendor => p,
        _ => ensure(ctx, audit, Which::Psalm)?,
    };
    let mut cmd = if exe.extension().is_some_and(|e| e == "phar") {
        let php = crate::platform::which("php").ok_or_else(|| t("PHP introuvable : Psalm est un programme PHP").to_string())?;
        let mut c = crate::platform::command(php);
        c.arg("-d").arg("memory_limit=-1").arg(exe);
        c
    } else {
        crate::platform::command(exe)
    };
    cmd.arg("-c").arg(&config);
    Ok((cmd, cwd))
}

const PSALM_MARK: &str = "Écrit par Tenet";

/// La configuration minimale de `.tenet/psalm.xml` (réécrite tant qu'elle porte la marque de
/// Tenet : une configuration retouchée à la main est gardée). Chemins relatifs à `.tenet/`.
pub fn psalm_config(cache: &Path, vendor: bool) -> String {
    let autoload = if vendor { " autoloader=\"../vendor/autoload.php\"" } else { "" };
    let cache = cache.display().to_string().replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
    format!(
        r#"<?xml version="1.0"?>
<!-- {PSALM_MARK} pour l'audit de sécurité (analyse de propagation de Psalm). Retirer cette ligne pour garder ses retouches. -->
<psalm errorLevel="8" resolveFromConfigFile="true" findUnusedCode="false" findUnusedBaselineEntry="false" cacheDirectory="{cache}"{autoload}>
  <projectFiles>
    <directory name=".." />
    <ignoreFiles allowMissingFiles="true">
      <directory name="../vendor" />
      <directory name="../node_modules" />
      <directory name="../.git" />
      <directory name="." />
    </ignoreFiles>
  </projectFiles>
</psalm>
"#
    )
}

fn write_psalm_config(root: &Path, cache: &Path, vendor: bool) -> Result<PathBuf, String> {
    let dir = root.join(".tenet");
    let path = dir.join("psalm.xml");
    let current = std::fs::read_to_string(&path).ok();
    if current.as_deref().is_none_or(|c| c.contains(PSALM_MARK)) {
        let text = psalm_config(cache, vendor);
        if current.as_deref() != Some(text.as_str()) {
            std::fs::create_dir_all(&dir).map_err(|e| format!("{} : {e}", dir.display()))?;
            std::fs::write(&path, text).map_err(|e| format!("{} : {e}", path.display()))?;
        }
    }
    Ok(path)
}

/// Gitleaks : un constat est « encore dans HEAD » quand git blame attribue sa ligne au commit
/// du constat ; seuls ceux-là vont dans les problèmes, et le dit.
fn still_in_head(root: &Path, found: &mut [Finding]) {
    let mut by_file: std::collections::BTreeMap<PathBuf, Vec<usize>> = Default::default();
    for (i, f) in found.iter().enumerate() {
        if let Some(p) = &f.path
            && p.is_file()
        {
            by_file.entry(p.clone()).or_default().push(i);
        }
    }
    for f in found.iter_mut() {
        f.in_problems = false;
    }
    for (path, idx) in by_file.into_iter().take(400) {
        let Ok(rel) = path.strip_prefix(root) else { continue };
        let mut cmd = crate::platform::command("git");
        cmd.current_dir(root).args(["blame", "--porcelain"]);
        let mut lines: Vec<usize> = idx.iter().map(|&i| found[i].line + 1).collect();
        lines.sort_unstable();
        lines.dedup();
        for l in &lines {
            cmd.arg("-L").arg(format!("{l},{l}"));
        }
        cmd.arg("HEAD").arg("--").arg(rel);
        let Ok(out) = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output() else { continue };
        let owners = blame_owners(&String::from_utf8_lossy(&out.stdout));
        // Gitleaks se trompe parfois de ligne (« } ») : la ligne doit encore porter un mot
        // qui ressemble à un secret. Le texte n'est lu que pour ce test, jamais montré.
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let mut claimed: std::collections::HashSet<(String, usize)> = Default::default();
        for &i in &idx {
            let f = &mut found[i];
            if let (Some(c), Some(owner)) = (&f.commit, owners.get(&(f.line + 1))) {
                let span = lines.get(f.line..=f.end_line.min(f.line + 60).min(lines.len().saturating_sub(1))).unwrap_or(&[]);
                f.in_problems = owner == c && span.iter().any(|l| looks_secret(l)) && claimed.insert((f.rule.clone(), f.line));
            }
        }
        // Une règle précise (clé OpenAI, Stripe, Google…) dont la ligne a bougé : le même
        // genre de clé encore dans le fichier y est montré, une fois par ligne.
        for &i in &idx {
            let f = &mut found[i];
            if f.in_problems {
                continue;
            }
            if let Some(n) = relocate(&f.rule, &lines, &claimed) {
                claimed.insert((f.rule.clone(), n));
                (f.line, f.col, f.end_line, f.end_col) = (n, 0, n, 0);
                f.in_problems = true;
            }
        }
    }
    for f in found.iter_mut() {
        let short: String = f.commit.as_deref().unwrap_or("").chars().take(8).collect();
        f.detail = Some(if f.in_problems { tr!("encore dans HEAD (commit {}) : changer ce secret, puis le retirer", short) } else { tr!("dans l'historique seulement (commit {}) : changer ce secret s'il sert encore", short) });
    }
}

/// La ligne (la première pas encore prise) où le fichier porte encore une clé du genre de
/// `rule`, pour les règles assez précises pour ne pas se tromper.
fn relocate(rule: &str, lines: &[&str], claimed: &std::collections::HashSet<(String, usize)>) -> Option<usize> {
    use std::sync::LazyLock;
    static RULES: LazyLock<Vec<(&str, regex::Regex)>> = LazyLock::new(|| {
        [
            ("anthropic-api-key", r"sk-ant-[A-Za-z0-9_\-]{20,}"),
            ("openai-api-key", r"\bsk-(?:proj-)?[A-Za-z0-9_\-]{20,}"),
            ("stripe-access-token", r"\b[sr]k_(?:live|test)_[A-Za-z0-9]{10,}"),
            ("gcp-api-key", r"AIza[0-9A-Za-z_\-]{35}"),
            ("private-key", r"-----BEGIN[ A-Z0-9]*PRIVATE KEY"),
            ("jwt", r"\beyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\."),
            ("github-pat", r"\bghp_[A-Za-z0-9]{36}"),
            ("aws-access-token", r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b"),
            ("slack-bot-token", r"\bxoxb-[0-9A-Za-z\-]{20,}"),
        ]
        .into_iter()
        .map(|(r, re)| (r, regex::Regex::new(re).unwrap()))
        .collect()
    });
    let re = &RULES.iter().find(|(r, _)| *r == rule)?.1;
    lines.iter().enumerate().find(|(n, l)| re.is_match(l) && !(rule == "openai-api-key" && l.contains("sk-ant-")) && !claimed.contains(&(rule.to_string(), *n))).map(|(n, _)| n)
}

/// Une ligne qui porte un mot long mêlant lettres et chiffres (clé, jeton, mot de passe).
fn looks_secret(line: &str) -> bool {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"[A-Za-z0-9_\-+/=.]{16,}").unwrap());
    RE.find_iter(line).any(|m| {
        let s = m.as_str();
        s.bytes().any(|b| b.is_ascii_digit()) && s.bytes().any(|b| b.is_ascii_alphabetic()) && !(s.contains('/') && s.contains('.'))
    }) || line.contains("PRIVATE KEY")
}

/// `git blame --porcelain` : ligne finale → commit.
fn blame_owners(text: &str) -> std::collections::HashMap<usize, String> {
    let mut map = std::collections::HashMap::new();
    for l in text.lines() {
        let mut it = l.split(' ');
        let (Some(sha), Some(_orig), Some(fin)) = (it.next(), it.next(), it.next()) else { continue };
        if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            if let Ok(n) = fin.parse::<usize>() {
                map.insert(n, sha.to_string());
            }
        }
    }
    map
}

/// Masque ce qui ressemble à un secret dans un texte affiché (au cas où un outil en laisse
/// passer) : un mot long, mêlant lettres et chiffres, garde ses 4 premiers caractères.
pub fn mask(text: &str) -> String {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"[A-Za-z0-9_\-+/=]{24,}").unwrap());
    RE.replace_all(text, |c: &regex::Captures| {
        let s = &c[0];
        let digits = s.bytes().any(|b| b.is_ascii_digit());
        let letters = s.bytes().any(|b| b.is_ascii_alphabetic());
        // Un chemin (a/b/c) ou un commit entier (40 hexadécimaux) reste lisible.
        if !(digits && letters) || s.contains('/') && !s.contains('+') || (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
            return s.to_string();
        }
        format!("{}…", &s[..4])
    })
    .into_owned()
}

// ------------------------------------------------------------------------ ZAP

/// La cible de ZAP : http(s) sur localhost, 127.0.0.1 ou ::1 seulement.
pub fn check_zap_target(url: &str) -> Result<String, String> {
    let url = url.trim();
    let refuse = || Err(t("ZAP : seule une adresse locale est permise (http://localhost:…, http://127.0.0.1:…)").to_string());
    let Some(rest) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) else { return refuse() };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return refuse();
    }
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, port)| if port.bytes().all(|b| b.is_ascii_digit()) { h } else { authority })
    };
    let port_ok = authority.rsplit_once(':').is_none_or(|(_, p)| p.ends_with(']') || p.parse::<u16>().is_ok());
    if !matches!(host.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "::1") || !port_ok {
        return refuse();
    }
    Ok(url.to_string())
}

/// La commande Docker de ZAP baseline (passif : araignée, puis lecture des réponses).
/// Sous Linux, le réseau de l'hôte (localhost y est l'hôte) ; ailleurs, Docker Desktop
/// atteint l'hôte par host.docker.internal.
pub fn zap_args(target: &str, wrk: &Path, linux: bool) -> Vec<String> {
    let mut v: Vec<String> = ["docker", "run", "--rm"].map(String::from).to_vec();
    let target = if linux {
        v.extend(["--network", "host"].map(String::from));
        target.to_string()
    } else {
        target.replacen("localhost", "host.docker.internal", 1).replacen("127.0.0.1", "host.docker.internal", 1).replacen("[::1]", "host.docker.internal", 1)
    };
    v.push("-v".into());
    v.push(format!("{}:/zap/wrk:rw", wrk.display()));
    v.extend(["zaproxy/zap-stable", "zap-baseline.py", "-t"].map(String::from));
    v.push(target);
    v.extend(["-J", "zap.json", "-I", "-m", "2"].map(String::from));
    v
}

/// L'adresse locale de l'application d'après docker-compose : le premier port publié d'un
/// service web (port 80, 443, 8080, 8000, 3000 ou 5000 dans le conteneur).
pub fn zap_default_target(root: &Path) -> Option<String> {
    for f in ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml", "docker-compose.dev.yml", "docker-compose.override.yml"] {
        let Ok(text) = std::fs::read_to_string(root.join(f)) else { continue };
        if let Some(u) = compose_web_port(&text) {
            return Some(u);
        }
    }
    None
}

/// Les ports publiés (« 8080:80 », « 127.0.0.1:${PORT:-8080}:80 ») d'un docker-compose.
pub fn compose_web_port(text: &str) -> Option<String> {
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r#"^\s*-\s*["']?(?:(?:127\.0\.0\.1|0\.0\.0\.0|localhost):)?(\$\{[A-Za-z_][A-Za-z0-9_]*:-(\d+)\}|\d+):(\d+)(?:/tcp)?["']?\s*$"#).unwrap());
    for l in text.lines() {
        let Some(c) = RE.captures(l) else { continue };
        let host = c.get(2).or(c.get(1)).map(|m| m.as_str()).unwrap_or("");
        let inside = &c[3];
        if matches!(inside, "80" | "443" | "8080" | "8000" | "3000" | "5000") && host.bytes().all(|b| b.is_ascii_digit()) {
            let scheme = if inside == "443" { "https" } else { "http" };
            return Some(format!("{scheme}://localhost:{host}"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zap_only_local() {
        assert!(check_zap_target("http://localhost:8080").is_ok());
        assert!(check_zap_target("http://127.0.0.1/app").is_ok());
        assert!(check_zap_target("https://[::1]:8443/").is_ok());
        assert!(check_zap_target("http://LOCALHOST").is_ok());
        for bad in ["http://example.com", "http://localhost.evil.com", "http://localhost@evil.com", "http://evil.com/?x=localhost", "ftp://localhost", "localhost:8080", "http://127.0.0.2", "http://10.0.0.1:8080", "http://localhost:99999", "http://user:pw@127.0.0.1"] {
            assert!(check_zap_target(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn zap_command() {
        let a = zap_args("http://localhost:8080", Path::new("/tmp/w"), true);
        assert_eq!(a[..5], ["docker", "run", "--rm", "--network", "host"]);
        assert!(a.contains(&"/tmp/w:/zap/wrk:rw".to_string()));
        assert!(a.contains(&"zaproxy/zap-stable".to_string()) && a.contains(&"zap-baseline.py".to_string()));
        let t = a.iter().position(|x| x == "-t").unwrap();
        assert_eq!(a[t + 1], "http://localhost:8080");
        assert!(a.windows(2).any(|w| w == ["-J", "zap.json"]));
        let mac = zap_args("http://127.0.0.1:8080/x", Path::new("/w"), false);
        assert!(!mac.contains(&"--network".to_string()));
        assert!(mac.contains(&"http://host.docker.internal:8080/x".to_string()));
    }

    #[test]
    fn compose_ports() {
        let text = "services:\n  db:\n    ports:\n      - \"127.0.0.1:${DB:-23306}:3306\"\n  web:\n    ports:\n      - \"${CRM_HTTP_PORT:-8080}:80\"\n";
        assert_eq!(compose_web_port(text).as_deref(), Some("http://localhost:8080"));
        assert_eq!(compose_web_port("    ports:\n      - 8443:443\n").as_deref(), Some("https://localhost:8443"));
        assert_eq!(compose_web_port("    ports:\n      - \"3306:3306\"\n"), None);
    }

    #[test]
    fn masks_secrets_not_paths() {
        let m = mask("generic-api-key has detected secret AKIAZZ9Y8X7W6V5U4T3S2R1Q for file config/app.php at commit 0123456789abcdef0123456789abcdef01234567.");
        assert!(!m.contains("AKIAZZ9Y8X7W6V5U4T3S2R1Q"));
        assert!(m.contains("AKIA…"));
        assert!(m.contains("config/app.php"));
        assert!(m.contains("0123456789abcdef0123456789abcdef01234567"));
    }

    #[test]
    fn relocates_precise_keys() {
        let lines = ["<?php", "// openai", "$k = 'sk-proj-ABCDEFGHIJKLMNOPQRSTUVWX';", "$a = 'sk-ant-ABCDEFGHIJKLMNOPQRSTUVWX';"];
        let mut claimed = std::collections::HashSet::new();
        assert_eq!(relocate("openai-api-key", &lines, &claimed), Some(2));
        assert_eq!(relocate("anthropic-api-key", &lines, &claimed), Some(3));
        claimed.insert(("openai-api-key".to_string(), 2));
        assert_eq!(relocate("openai-api-key", &lines, &claimed), None);
        assert_eq!(relocate("generic-api-key", &lines, &claimed), None);
    }

    #[test]
    fn secret_looking_lines() {
        assert!(looks_secret("private string $api_key = '37Fabc9d8e7f6a5b4c3d2e1';"));
        assert!(looks_secret("-----BEGIN RSA PRIVATE KEY-----"));
        assert!(!looks_secret("}"));
        assert!(!looks_secret("SIMULATE = False"));
        assert!(!looks_secret("    'recipients' => $recipients,"));
        assert!(!looks_secret("url = https://cdn.example.com/a1b2c3d4e5f6"));
    }

    #[test]
    fn blame_porcelain() {
        let text = "0123456789abcdef0123456789abcdef01234567 12 35 1\nauthor x\n\tline\n89abcdef0123456789abcdef0123456789abcdef 3 40\n\tother\n";
        let m = blame_owners(text);
        assert_eq!(m.get(&35).map(String::as_str), Some("0123456789abcdef0123456789abcdef01234567"));
        assert_eq!(m.get(&40).map(String::as_str), Some("89abcdef0123456789abcdef0123456789abcdef"));
    }

    #[test]
    fn psalm_config_relative_to_tenet_dir() {
        let c = psalm_config(Path::new("/données/cache"), false);
        assert!(c.contains("<directory name=\"..\" />"));
        assert!(c.contains("cacheDirectory=\"/données/cache\""));
        assert!(!c.contains("autoloader"));
        assert!(c.contains(PSALM_MARK));
        // Pas de « -- » dans un commentaire XML : Psalm refuserait le fichier.
        let comment = &c[c.find("<!--").unwrap() + 4..c.find("-->").unwrap()];
        assert!(!comment.contains("--"));
        assert!(psalm_config(Path::new("/c"), true).contains("autoloader=\"../vendor/autoload.php\""));
    }

    /// Un vrai projet : `TENET_AUDIT_ROOT=… TENET_AUDIT_TOOLS=psalm,gitleaks,trivy,opengrep
    /// cargo test --profile fast -p tenet-app secaudit_real -- --ignored --nocapture`
    /// (outils pris dans le PATH ; Psalm écrit `.tenet/psalm.xml` : sur une copie).
    #[test]
    #[ignore]
    fn secaudit_real() {
        let Some(root) = std::env::var_os("TENET_AUDIT_ROOT").map(PathBuf::from) else { return };
        let wanted = std::env::var("TENET_AUDIT_TOOLS").unwrap_or_else(|_| "gitleaks,trivy,opengrep".into());
        let which: Vec<Which> = ALL.iter().copied().filter(|w| wanted.split(',').any(|x| x.eq_ignore_ascii_case(w.name()))).collect();
        let ctx = egui::Context::default();
        let audit = start(&ctx, &root, &which, None);
        while !audit.finished() {
            std::thread::sleep(Duration::from_millis(300));
        }
        for (w, step, _, d) in audit.steps.lock().unwrap().iter() {
            println!("{} : {:?} en {:?}", w.name(), step, d);
        }
        let found = audit.findings.lock().unwrap();
        let mut counts: std::collections::BTreeMap<(&str, String, bool), usize> = Default::default();
        for f in found.iter() {
            *counts.entry((f.tool, format!("{:?} {}", f.level, f.rule), f.in_problems)).or_default() += 1;
        }
        for ((tool, rule, inp), n) in counts {
            println!("{tool:9} {rule:45} problèmes={inp:5} {n}");
        }
    }

    /// Les règles de Tenet : YAML valide, identifiants sans point, chacune avec sa gravité.
    #[test]
    fn opengrep_rules_shape() {
        let text = include_str!("../assets/secaudit/opengrep.yaml");
        let ids: Vec<&str> = text.lines().filter_map(|l| l.trim().strip_prefix("- id: ")).collect();
        assert!(ids.len() >= 15, "{ids:?}");
        let mut seen = std::collections::HashSet::new();
        for id in &ids {
            assert!(!id.contains('.'), "{id}");
            assert!(seen.insert(*id), "en double : {id}");
        }
        assert_eq!(text.matches("security-severity:").count(), ids.len());
    }
}
