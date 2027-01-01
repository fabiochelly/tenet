//! Erreurs d'exécution PHP : celles que le code a vraiment levées, lues dans le journal
//! d'erreurs, ramenées à leur ligne dans le projet. Elles disent « cette ligne a planté »,
//! ce qu'aucune analyse statique ne sait.
//!
//! La source, choisie une fois par projet :
//! - le fichier du réglage `runtime_log`, ou un journal PHP du projet (`error_log`,
//!   `php_errors.log`, `log/php_errors.log`…), relu à mesure qu'il grandit ;
//! - sinon les journaux des conteneurs Docker du projet (`docker logs -f`, ceux dont le dossier
//!   de travail compose est la racine), cherchés à nouveau tant qu'aucun ne tourne.
//!
//! Le chemin du serveur ou du conteneur devient un fichier local par les volumes des
//! docker-compose (`.:/var/www/crm`), les correspondances des déploiements, ou à défaut le plus
//! long suffixe commun avec un fichier du projet.
//!
//! Tout tourne sur des fils à part ; l'interface relève les nouveautés à chaque image
//! ([`Runtime::poll`]).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use regex::Regex;

use crate::editor::{Diagnostic, Severity};
use crate::i18n::tr;

/// La source des diagnostics (et la marque de la gouttière).
pub const SOURCE: &str = "exécution";
/// Leur code d'inspection.
pub const CODE: &str = "php-runtime";
/// L'entrée d'Alt-Entrée qui oublie l'erreur de la ligne (sans modification du texte).
pub const FORGET: &str = "Oublier cette erreur d'exécution";
/// Erreurs gardées au plus (les plus anciennes partent).
const MAX_HITS: usize = 300;
/// Au premier branchement sur un journal : les dernières 24 h, ou le dernier Mo d'un fichier.
const BACKLOG_BYTES: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Deprecated,
    Notice,
    Warning,
    Fatal,
}

impl Level {
    fn of(word: &str) -> Option<Self> {
        let w = word.to_ascii_lowercase();
        Some(if w.contains("fatal") || w.contains("parse") || w.ends_with("error") {
            Self::Fatal
        } else if w.contains("warning") {
            Self::Warning
        } else if w.contains("notice") || w.contains("strict") {
            Self::Notice
        } else if w.contains("deprecated") {
            Self::Deprecated
        } else {
            return None;
        })
    }

    fn severity(self) -> Severity {
        match self {
            Self::Fatal => Severity::Error,
            Self::Warning => Severity::Warning,
            Self::Notice | Self::Deprecated => Severity::Weak,
        }
    }
}

/// Une erreur lue dans le journal, telle que PHP l'écrit (chemin du serveur, ligne depuis 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Raw {
    pub level: Level,
    pub message: String,
    pub path: String,
    pub line: usize,
    /// Heure locale de l'erreur (« 14:02 »), si le journal la donne.
    pub when: Option<String>,
}

static RE_LEVEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\]\s*|PHP\s+|said into std(?:err|out):\s*.?)(?:PHP\s+)?(Fatal error|Parse error|Recoverable fatal error|Warning|Notice|Deprecated|Strict Standards|User Warning|User Notice|User Deprecated|User Error)\s*:\s+(.*)$").unwrap()
});
static RE_WHERE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+in\s+(/?[^\s:()]+\.(?:php|phtml|inc))(?::(\d+)| on line (\d+))").unwrap());
static RE_FRAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(?:PHP\s+)?\s*#\d+\s+(/?[^\s()]+\.(?:php|phtml|inc))\((\d+)\)").unwrap());
static RE_DOCKER_TS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{4}-\d\d-\d\dT(\d\d):(\d\d):\d\d(?:\.\d+)?Z\s*").unwrap());
static RE_PHP_TS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\d{1,2}-[A-Za-z]{3}-\d{4} (\d\d):(\d\d):\d\d(?: [^\]]*)?\]").unwrap());

/// Lit les lignes d'un journal une à une. Une fatale « Uncaught » dont le lieu n'est pas dans le
/// projet (vendor/) est aussi rapportée au premier appel du projet de sa pile.
#[derive(Default)]
pub struct Parser {
    /// Fatale en attente de sa pile : le premier cadre du projet la reçoit.
    trace_for: Option<Raw>,
}

impl Parser {
    pub fn feed(&mut self, line: &str, local: &dyn Fn(&str) -> bool) -> Vec<Raw> {
        let line = line.trim_end_matches(['\r', '\n']);
        let mut out = Vec::new();
        // L'heure : celle que PHP écrit (locale), sinon celle de docker (UTC).
        let mut when = RE_PHP_TS.captures(line).map(|c| format!("{}:{}", &c[1], &c[2]));
        let mut rest = line;
        if let Some(c) = RE_DOCKER_TS.captures(line) {
            if when.is_none() {
                let (h, m): (i64, i64) = (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0));
                let mins = (h * 60 + m + crate::platform::local_offset_secs() / 60).rem_euclid(24 * 60);
                when = Some(format!("{:02}:{:02}", mins / 60, mins % 60));
            }
            rest = &line[c.get(0).unwrap().end()..];
        }
        if let Some(c) = RE_FRAME.captures(rest) {
            if let Some(raw) = &self.trace_for
                && local(&c[1])
            {
                out.push(Raw { path: c[1].to_string(), line: c[2].parse().unwrap_or(1), message: tr!("{} (appel depuis le projet)", raw.message), ..raw.clone() });
                self.trace_for = None;
            }
            return out;
        }
        let Some(c) = RE_LEVEL.captures(rest) else {
            if !rest.contains("Stack trace") && !rest.trim_start().starts_with("thrown in") && !rest.trim().is_empty() {
                self.trace_for = None;
            }
            return out;
        };
        let Some(level) = Level::of(&c[1]) else { return out };
        // php-fpm « décoré » : la ligne de PHP est entre guillemets, parfois coupée (« ... »).
        let body = c[2].trim().trim_end_matches("...").trim_end_matches('"').trim();
        let Some(w) = RE_WHERE.captures_iter(body).last() else { return out };
        let at = w.get(0).unwrap().start();
        let mut message = body[..at].trim().to_string();
        if let Some(m) = message.strip_prefix("Uncaught ") {
            message = m.to_string();
        }
        let num = w.get(2).or(w.get(3)).and_then(|n| n.as_str().parse().ok()).unwrap_or(1);
        let raw = Raw { level, message, path: w[1].to_string(), line: num, when };
        self.trace_for = (level == Level::Fatal && !local(&raw.path)).then(|| raw.clone());
        out.push(raw);
        out
    }
}

/// Du chemin du serveur au fichier local.
#[derive(Clone, Debug, Default)]
pub struct Mapper {
    pub root: PathBuf,
    /// (préfixe du serveur ou du conteneur, dossier local), les plus longs d'abord.
    pub prefixes: Vec<(String, PathBuf)>,
}

impl Mapper {
    /// Les volumes des docker-compose de la racine (`- ./src:/var/www/app`) et les
    /// correspondances des déploiements du projet.
    pub fn for_project(root: &Path) -> Self {
        let mut prefixes = Vec::new();
        if let Ok(rd) = std::fs::read_dir(root) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if (name.starts_with("docker-compose") || name.starts_with("compose")) && (name.ends_with(".yml") || name.ends_with(".yaml"))
                    && let Ok(text) = std::fs::read_to_string(e.path())
                {
                    prefixes.extend(compose_volumes(&text, root));
                }
            }
        }
        let config = crate::deploy::Config::load();
        for d in config.of_project(root) {
            for m in &d.mappings {
                let remote = m.remote.trim().trim_end_matches('/');
                if !remote.is_empty() && !m.local.as_os_str().is_empty() {
                    prefixes.push((remote.to_string(), m.local.clone()));
                }
            }
        }
        Self::new(root, prefixes)
    }

    pub fn new(root: &Path, mut prefixes: Vec<(String, PathBuf)>) -> Self {
        prefixes.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        prefixes.dedup();
        Self { root: root.to_path_buf(), prefixes }
    }

    /// Le fichier local, s'il existe dans le projet.
    pub fn map(&self, server: &str) -> Option<PathBuf> {
        let inside = |p: PathBuf| (p.starts_with(&self.root) && p.is_file()).then_some(p);
        for (prefix, local) in &self.prefixes {
            if let Some(rest) = server.strip_prefix(prefix.as_str())
                && (rest.is_empty() || rest.starts_with('/'))
                && let Some(p) = inside(local.join(rest.trim_start_matches('/')))
            {
                return Some(p);
            }
        }
        // Déjà un chemin local (journal écrit sur ce poste).
        if let Some(p) = inside(PathBuf::from(server)) {
            return Some(p);
        }
        // Le plus long suffixe qui existe dans le projet (au moins un dossier et le fichier).
        let parts: Vec<&str> = server.split('/').filter(|s| !s.is_empty()).collect();
        (0..parts.len().saturating_sub(1)).find_map(|k| inside(self.root.join(parts[k..].join("/"))))
    }
}

/// Les volumes liés (`source:cible`) d'un fichier compose dont la source est un chemin de
/// l'hôte : (cible dans le conteneur, dossier local).
fn compose_volumes(text: &str, root: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let l = line.trim().trim_start_matches('-').trim().trim_matches(['"', '\'']);
        let mut parts = l.split(':');
        let (Some(src), Some(dst)) = (parts.next(), parts.next()) else { continue };
        if !(src.starts_with('.') || src.starts_with('/') || src.starts_with('~')) || !dst.starts_with('/') {
            continue;
        }
        let local = if src.starts_with('/') { PathBuf::from(src) } else { root.join(src) };
        let local = crate::platform::canonical(&local);
        if local.is_dir() {
            out.push((dst.trim_end_matches('/').to_string(), local));
        }
    }
    out
}

/// Une erreur gardée, dans le projet.
#[derive(Clone, Debug)]
pub struct Hit {
    pub path: PathBuf,
    /// Ligne, depuis 0.
    pub line: usize,
    pub level: Level,
    pub message: String,
    pub count: u32,
    pub when: Option<String>,
    /// Le texte de la ligne au moment de l'erreur : changé, l'erreur est oubliée (ou suivie
    /// si la ligne a seulement bougé).
    pub text: String,
    /// Rang d'arrivée (le plus grand : la plus récente).
    pub seq: u64,
}

/// Ce que les fils de lecture partagent avec l'interface.
#[derive(Default)]
struct Shared {
    raws: Vec<Raw>,
    /// La source suivie, pour l'afficher (« docker logs crmchelly-app-1 »…).
    source: Option<String>,
}

/// Les erreurs d'exécution d'un projet.
#[derive(Default)]
pub struct Runtime {
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    /// Fait par le fil du suivi (il lit les fichiers compose du projet).
    mapper: Arc<std::sync::OnceLock<Arc<Mapper>>>,
    pub hits: Vec<Hit>,
    seq: u64,
    /// (fichier, ligne, message) oubliés : ne reviennent pas, même relus.
    forgotten: Vec<(PathBuf, usize, String)>,
    /// Le projet et le réglage `runtime_log` suivis (None : arrêté).
    started: Option<(PathBuf, String)>,
    announced: bool,
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Runtime {
    /// Commence à suivre le journal du projet (`log` : réglage `runtime_log`, vide : cherché).
    pub fn start(&mut self, ctx: &egui::Context, root: &Path, log: &str) {
        self.stop.store(true, Ordering::Relaxed);
        *self = Self::default();
        let slot = self.mapper.clone();
        let (shared, stop, ctx, root) = (self.shared.clone(), self.stop.clone(), ctx.clone(), root.to_path_buf());
        let log = log.trim().to_string();
        let _ = std::thread::Builder::new().name("tenet-runtime".into()).spawn(move || {
            crate::platform::background_thread();
            let mapper = Arc::new(Mapper::for_project(&root));
            let _ = slot.set(mapper.clone());
            let file = if log.is_empty() { find_log_file(&root) } else { Some(if Path::new(&log).is_absolute() { PathBuf::from(&log) } else { root.join(&log) }) };
            let local = |p: &str| mapper.map(p).is_some();
            match file {
                Some(f) => follow_file(&f, &shared, &stop, &ctx, &local),
                None => follow_docker(&root, &shared, &stop, &ctx, &mapper),
            }
        });
    }

    /// Démarre, redémarre (autre projet, autre journal) ou arrête le suivi.
    pub fn ensure(&mut self, ctx: &egui::Context, root: &Path, enabled: bool, log: &str) {
        let want = enabled.then(|| (root.to_path_buf(), log.trim().to_string()));
        if want == self.started {
            return;
        }
        match &want {
            Some((r, l)) => self.start(ctx, r, l),
            None => self.stop(),
        }
        self.started = want;
    }

    /// Des erreurs pour ce fichier ?
    pub fn has(&self, path: &Path) -> bool {
        self.hits.iter().any(|h| h.path == path)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.hits.clear();
    }

    /// La source suivie, une seule fois, dès qu'elle est trouvée (pour la faire savoir).
    pub fn announce(&mut self) -> Option<String> {
        if self.announced {
            return None;
        }
        let s = self.shared.lock().unwrap().source.clone()?;
        self.announced = true;
        Some(s)
    }

    /// Les nouvelles erreurs : rangées par fichier et ligne. Renvoie les fichiers touchés.
    pub fn poll(&mut self) -> Vec<PathBuf> {
        let raws = std::mem::take(&mut self.shared.lock().unwrap().raws);
        let Some(mapper) = self.mapper.get().cloned() else { return Vec::new() };
        let mut touched = Vec::new();
        let mut lines: HashMap<PathBuf, Vec<String>> = HashMap::new();
        for r in raws {
            let Some(path) = mapper.map(&r.path) else { continue };
            let line = r.line.saturating_sub(1);
            if self.forgotten.iter().any(|(p, l, m)| *p == path && *l == line && *m == r.message) {
                continue;
            }
            self.seq += 1;
            let seq = self.seq;
            if let Some(h) = self.hits.iter_mut().find(|h| h.path == path && h.line == line && h.message == r.message) {
                h.count += 1;
                h.seq = seq;
                h.when = r.when.or(h.when.take());
                h.level = h.level.max(r.level);
            } else {
                let text = lines.entry(path.clone()).or_insert_with(|| std::fs::read_to_string(&path).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default()).get(line).cloned().unwrap_or_default();
                self.hits.push(Hit { path: path.clone(), line, level: r.level, message: r.message, count: 1, when: r.when, text, seq });
            }
            if !touched.contains(&path) {
                touched.push(path);
            }
        }
        if self.hits.len() > MAX_HITS {
            self.hits.sort_by_key(|h| std::cmp::Reverse(h.seq));
            for h in self.hits.drain(MAX_HITS..) {
                if !touched.contains(&h.path) {
                    touched.push(h.path);
                }
            }
        }
        touched
    }

    /// Suit le texte d'un fichier modifié : une erreur dont la ligne a bougé la suit (texte
    /// retrouvé à 50 lignes près) ; une ligne réécrite l'efface. Vrai si quelque chose a changé.
    pub fn follow_text(&mut self, path: &Path, line_text: &dyn Fn(usize) -> Option<String>) -> bool {
        let mut changed = false;
        self.hits.retain_mut(|h| {
            if h.path != path || line_text(h.line).as_deref() == Some(h.text.as_str()) {
                return true;
            }
            changed = true;
            let found = (1..=50).flat_map(|d| [h.line.checked_sub(d), Some(h.line + d)]).flatten().find(|&l| line_text(l).as_deref() == Some(h.text.as_str()));
            match found {
                Some(l) => {
                    h.line = l;
                    true
                }
                None => false,
            }
        });
        changed
    }

    /// Oublie les erreurs d'une ligne (Alt-Entrée) ; elles ne reviennent plus.
    pub fn forget(&mut self, path: &Path, line: usize) -> bool {
        let before = self.hits.len();
        for h in self.hits.iter().filter(|h| h.path == path && h.line == line) {
            self.forgotten.push((h.path.clone(), h.line, h.message.clone()));
        }
        self.hits.retain(|h| !(h.path == path && h.line == line));
        self.hits.len() != before
    }

    /// Les diagnostics d'un fichier, les plus récents d'abord.
    pub fn diagnostics(&self, path: &Path) -> Vec<Diagnostic> {
        let mut list: Vec<&Hit> = self.hits.iter().filter(|h| h.path == path).collect();
        list.sort_by_key(|h| std::cmp::Reverse(h.seq));
        list.into_iter()
            .map(|h| {
                let times = if h.count > 1 { tr!("{} fois", h.count) } else { tr!("1 fois") };
                let when = h.when.as_ref().map(|w| tr!(", dernière à {}", w)).unwrap_or_default();
                let col = h.text.chars().take_while(|c| c.is_whitespace()).count();
                let end = h.text.chars().count().max(col + 1);
                Diagnostic {
                    line: h.line,
                    col,
                    end_line: h.line,
                    end_col: end,
                    severity: h.level.severity(),
                    message: format!("{} ({}{}) [{CODE}]", tr!("Erreur survenue à l'exécution : {}", h.message), times, when),
                    source: SOURCE, related: Vec::new()
                }
            })
            .collect()
    }
}

/// Un journal PHP écrit dans le projet.
fn find_log_file(root: &Path) -> Option<PathBuf> {
    ["error_log", "php_errors.log", "php_error.log", "php-errors.log", "log/php_errors.log", "log/php_error.log", "logs/php_errors.log", "logs/php_error.log", "storage/logs/php_errors.log", "var/log/php_errors.log"].iter().map(|f| root.join(f)).find(|p| p.is_file())
}

fn push(shared: &Mutex<Shared>, ctx: &egui::Context, raws: Vec<Raw>) {
    if raws.is_empty() {
        return;
    }
    shared.lock().unwrap().raws.extend(raws);
    ctx.request_repaint();
}

/// Relit le fichier à mesure qu'il grandit (recommence s'il est vidé ou remplacé).
fn follow_file(path: &Path, shared: &Mutex<Shared>, stop: &AtomicBool, ctx: &egui::Context, local: &dyn Fn(&str) -> bool) {
    shared.lock().unwrap().source = Some(path.display().to_string());
    let mut parser = Parser::default();
    let mut pos = std::fs::metadata(path).map_or(0, |m| m.len().saturating_sub(BACKLOG_BYTES));
    let mut partial = String::new();
    let mut first = pos > 0;
    while !stop.load(Ordering::Relaxed) {
        let len = std::fs::metadata(path).map_or(0, |m| m.len());
        if len < pos {
            pos = 0;
            partial.clear();
        }
        if len > pos
            && let Ok(mut f) = std::fs::File::open(path)
            && f.seek(SeekFrom::Start(pos)).is_ok()
        {
            let mut buf = Vec::new();
            if f.take(len - pos).read_to_end(&mut buf).is_ok() {
                pos += buf.len() as u64;
                partial.push_str(&String::from_utf8_lossy(&buf));
                let mut raws = Vec::new();
                while let Some(i) = partial.find('\n') {
                    let line: String = partial.drain(..=i).collect();
                    // Reprise au milieu du fichier : la première ligne est sans doute coupée.
                    if std::mem::take(&mut first) {
                        continue;
                    }
                    raws.extend(parser.feed(&line, local));
                }
                push(shared, ctx, raws);
            }
        }
        std::thread::sleep(Duration::from_millis(700));
    }
}

/// Les conteneurs Docker du projet (dossier de travail compose = la racine).
fn project_containers(root: &Path) -> Vec<String> {
    let label = format!("label=com.docker.compose.project.working_dir={}", root.display());
    let out = crate::platform::command("docker").args(["ps", "--filter", &label, "--format", "{{.Names}}"]).stdin(Stdio::null()).stderr(Stdio::null()).output();
    out.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default()
}

/// Suit les journaux des conteneurs du projet ; en cherche à nouveau toutes les 30 s (un
/// conteneur démarré, redémarré ou arrêté).
fn follow_docker(root: &Path, shared: &Arc<Mutex<Shared>>, stop: &Arc<AtomicBool>, ctx: &egui::Context, mapper: &Arc<Mapper>) {
    if crate::platform::which("docker").is_none() {
        return;
    }
    let mut followed: HashMap<String, Arc<AtomicBool>> = HashMap::new();
    while !stop.load(Ordering::Relaxed) {
        let names = project_containers(root);
        // Les suivis dont le conteneur a disparu s'arrêtent (leur `docker logs` finit seul).
        followed.retain(|n, done| names.contains(n) && !done.load(Ordering::Relaxed));
        for name in names {
            if followed.contains_key(&name) {
                continue;
            }
            let done = Arc::new(AtomicBool::new(false));
            followed.insert(name.clone(), done.clone());
            let (shared, stop, ctx, mapper) = (shared.clone(), stop.clone(), ctx.clone(), mapper.clone());
            let _ = std::thread::Builder::new().name("tenet-runtime-docker".into()).spawn(move || {
                follow_container(&name, &shared, &stop, &ctx, &mapper);
                done.store(true, Ordering::Relaxed);
            });
        }
        {
            let mut s = shared.lock().unwrap();
            s.source = (!followed.is_empty()).then(|| {
                let mut n: Vec<&String> = followed.keys().collect();
                n.sort();
                format!("docker logs {}", n.into_iter().map(String::as_str).collect::<Vec<_>>().join(", "))
            });
        }
        for _ in 0..60 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

/// `docker logs -f` d'un conteneur : ses deux sorties (PHP écrit sur celle d'erreur).
fn follow_container(name: &str, shared: &Arc<Mutex<Shared>>, stop: &Arc<AtomicBool>, ctx: &egui::Context, mapper: &Arc<Mapper>) {
    let mut cmd = crate::platform::tied_command("docker");
    cmd.args(["logs", "-f", "--timestamps", "--since", "24h", name]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let Ok(mut child) = cmd.spawn() else { return };
    let mut readers = Vec::new();
    for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)].into_iter().flatten() {
        let (shared, stop, ctx, mapper) = (shared.clone(), stop.clone(), ctx.clone(), mapper.clone());
        readers.push(std::thread::spawn(move || {
            let mut parser = Parser::default();
            let local = |p: &str| mapper.map(p).is_some();
            for line in BufReader::new(pipe).lines() {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(line) = line else { break };
                push(&shared, &ctx, parser.feed(&line, &local));
            }
        }));
    }
    while !stop.load(Ordering::Relaxed) && readers.iter().any(|r| !r.is_finished()) {
        std::thread::sleep(Duration::from_millis(500));
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(lines: &[&str]) -> Vec<Raw> {
        let mut p = Parser::default();
        let local = |s: &str| !s.contains("/vendor/");
        lines.iter().flat_map(|l| p.feed(l, &local)).collect()
    }

    #[test]
    fn reads_php_error_lines() {
        let r = feed(&["[16-Dec-2026 14:02:11 Europe/Paris] PHP Warning:  Undefined variable $total in /var/www/crm/classes/invoice.php on line 42"]);
        assert_eq!(r, vec![Raw { level: Level::Warning, message: "Undefined variable $total".into(), path: "/var/www/crm/classes/invoice.php".into(), line: 42, when: Some("14:02".into()) }]);
        let r = feed(&["PHP Deprecated:  strlen(): Passing null to parameter #1 ($string) of type string is deprecated in /var/www/crm/a.php on line 7"]);
        assert_eq!((r[0].level, r[0].line), (Level::Deprecated, 7));
        let r = feed(&["PHP Parse error:  syntax error, unexpected token \"}\" in /var/www/crm/b.php on line 3"]);
        assert_eq!((r[0].level, r[0].path.as_str()), (Level::Fatal, "/var/www/crm/b.php"));
        // Sans « PHP » (CLI), et rien pour une ligne étrangère.
        assert_eq!(feed(&["Notice: Undefined index: id in /app/x.php on line 9"])[0].level, Level::Notice);
        assert!(feed(&["GET /index.php 200", "nginx: warning something in /etc/nginx.conf"]).is_empty());
    }

    #[test]
    fn uncaught_exception_and_its_stack() {
        let r = feed(&[
            "2026-12-16T13:02:11.123456789Z PHP Fatal error:  Uncaught TypeError: f(): Argument #1 ($n) must be of type int, string given in /var/www/crm/classes/a.php:12",
            "2026-12-16T13:02:11.123456789Z Stack trace:",
            "2026-12-16T13:02:11.123456789Z #0 /var/www/crm/index.php(5): f('x')",
        ]);
        assert_eq!(r.len(), 1, "lieu dans le projet : la pile n'ajoute rien");
        assert_eq!((r[0].level, r[0].line, r[0].message.starts_with("TypeError: f()")), (Level::Fatal, 12, true));
        // Lieu dans vendor/ : le premier cadre du projet reçoit aussi l'erreur.
        let r = feed(&[
            "PHP Fatal error:  Uncaught Exception: boom in /var/www/crm/vendor/lib/x.php:88",
            "Stack trace:",
            "#0 /var/www/crm/vendor/lib/y.php(10): x()",
            "#1 /var/www/crm/classes/c.php(31): y()",
            "#2 {main}",
            "  thrown in /var/www/crm/vendor/lib/x.php on line 88",
        ]);
        assert_eq!(r.len(), 2, "{r:?}");
        assert_eq!((r[1].path.as_str(), r[1].line), ("/var/www/crm/classes/c.php", 31));
    }

    #[test]
    fn decorated_fpm_output() {
        let r = feed(&["[16-Dec-2026 14:02:11] WARNING: [pool www] child 12 said into stderr: \"PHP Warning:  Division by zero in /var/www/crm/d.php on line 4\""]);
        assert_eq!((r[0].level, r[0].line, r[0].message.as_str()), (Level::Warning, 4, "Division by zero"));
    }

    #[test]
    fn maps_server_paths_to_project_files() {
        let root = std::env::temp_dir().join(format!("tenet-runtime-map-{}", std::process::id()));
        std::fs::create_dir_all(root.join("classes")).unwrap();
        std::fs::write(root.join("classes/invoice.php"), "<?php\n").unwrap();
        std::fs::write(root.join("docker-compose.dev.yml"), "services:\n  app:\n    volumes:\n      - .:/var/www/crm\n      - vendor:/var/www/crm/vendor\n      - ./docker/x.ini:/etc/x.ini:ro\n").unwrap();
        let root = crate::platform::canonical(&root);
        let m = Mapper::for_project(&root);
        assert_eq!(m.map("/var/www/crm/classes/invoice.php"), Some(root.join("classes/invoice.php")));
        // Sans volume connu : le suffixe commun.
        let bare = Mapper::new(&root, Vec::new());
        assert_eq!(bare.map("/srv/other/classes/invoice.php"), Some(root.join("classes/invoice.php")));
        assert_eq!(bare.map("/srv/other/vendor/lib/x.php"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hits_count_follow_moves_and_forget() {
        let root = std::env::temp_dir().join(format!("tenet-runtime-hits-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.php"), "<?php\n$x = 1;\necho $y;\n").unwrap();
        let root = crate::platform::canonical(&root);
        let file = root.join("a.php");
        let mut rt = Runtime::default();
        let _ = rt.mapper.set(Arc::new(Mapper::new(&root, vec![("/var/www".into(), root.clone())])));
        let raw = Raw { level: Level::Warning, message: "Undefined variable $y".into(), path: "/var/www/a.php".into(), line: 3, when: Some("10:00".into()) };
        rt.shared.lock().unwrap().raws = vec![raw.clone(), Raw { when: Some("10:05".into()), ..raw.clone() }];
        assert_eq!(rt.poll(), vec![file.clone()]);
        let d = rt.diagnostics(&file);
        assert_eq!((d.len(), d[0].line, d[0].severity), (1, 2, Severity::Warning));
        assert!(d[0].message.contains("2 fois") && d[0].message.contains("10:05") && d[0].message.ends_with("[php-runtime]"), "{}", d[0].message);
        // Une ligne ajoutée au-dessus : l'erreur suit ; la ligne réécrite : elle part.
        let moved = ["<?php", "// note", "$x = 1;", "echo $y;"];
        assert!(rt.follow_text(&file, &|l| moved.get(l).map(|s| s.to_string())));
        assert_eq!(rt.hits[0].line, 3);
        let fixed = ["<?php", "// note", "$x = 1;", "echo $x;"];
        assert!(rt.follow_text(&file, &|l| fixed.get(l).map(|s| s.to_string())));
        assert!(rt.hits.is_empty());
        // Oubliée : ne revient pas.
        rt.shared.lock().unwrap().raws = vec![raw.clone()];
        rt.poll();
        assert!(rt.forget(&file, 2));
        rt.shared.lock().unwrap().raws = vec![raw];
        rt.poll();
        assert!(rt.hits.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
