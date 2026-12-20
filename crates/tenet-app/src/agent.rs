//! L'agent local : une demande libre (« corrige… », « ajoute… », « optimise… ») traitée par un
//! gros modèle local (Qwen3.6-35B-A3B par défaut) avec des outils (chercher, lire, modifier,
//! vérifier la syntaxe), dans un cadre qui l'empêche de casser le code :
//!
//! 1. **Plan**, en lecture seule : constats (fichier, lignes, preuve) et modifications prévues,
//!    chacune avec les fichiers qu'elle touche.
//! 2. **Critique** du plan par le même modèle, dans un contexte neuf : chaque modification est
//!    acceptée ou rejetée. Les fichiers des modifications acceptées forment le périmètre.
//! 3. **Application** : les modifications n'ont lieu qu'en mémoire (jamais sur le disque ni dans
//!    les onglets), et seulement dans le périmètre.
//! 4. **Contrôles** automatiques sur chaque fichier modifié : syntaxe (`php -l`, `node --check`),
//!    variable encore lue mais plus calculée, clé retirée d'un tableau renvoyé, fonction
//!    supprimée ou renommée mais encore appelée ailleurs, suppressions massives.
//! 5. **Relecture** du diff, contexte neuf : tout changement de comportement est relevé.
//!
//! Un contrôle ou une relecture en échec donne une seule chance de correction ; ensuite tout
//! est abandonné. Le résultat est une proposition par fichier, que l'utilisateur relit dans
//! une comparaison et applique (dans l'onglet du fichier, annulable).
//!
//! Le cadre a été mis au point sur un banc d'essai (7 tâches réelles) : sans lui, le modèle
//! cassait une page en « optimisant » et corrigeait une autre fonction que celle demandée.
//!
//! Le serveur (`llama-server --jinja`, pour les appels d'outils) est lancé à la première
//! demande et arrêté après 10 minutes sans demande : le modèle occupe environ 18 Go.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::i18n::{t, tr};

/// Arrêt du serveur après ce délai sans demande.
const IDLE: Duration = Duration::from_secs(600);
/// Contexte du serveur, en jetons.
const CTX: usize = 32_768;
/// Plafond d'une réponse, réflexion comprise : au-delà, le modèle tourne en rond.
const STEP_TOKENS: u64 = 3_000;
/// Plafond d'une réponse sans réflexion (un plan, une relecture) : elle n'a que la réponse à écrire.
const DIRECT_TOKENS: u64 = 8_000;
/// Durée maximale d'une demande.
const BUDGET: Duration = Duration::from_secs(30 * 60);
/// Taille maximale d'un fichier lu ou cherché.
const MAX_FILE: u64 = 2_000_000;

// ---------------------------------------------------------------- état partagé

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Phase {
    #[default]
    Waiting,
    Loading,
    Plan,
    Critique,
    Apply,
    Checks,
    Review,
    Done,
}

/// Un constat ou une modification du plan, avec l'avis de la critique.
#[derive(Clone, Default, Debug)]
pub struct Item {
    pub id: i64,
    pub text: String,
    pub detail: String,
    /// « fichier:lignes » (constats) ou fichiers touchés (modifications).
    pub place: String,
    pub severity: String,
    pub verdict: Option<bool>,
    pub reason: String,
}

/// Un fichier modifié par l'agent : son texte au départ et le texte proposé.
#[derive(Clone, Debug)]
pub struct Proposal {
    pub path: PathBuf,
    pub rel: String,
    pub original: String,
    pub proposed: String,
    pub added: usize,
    pub removed: usize,
}

#[derive(Clone, Debug)]
pub enum End {
    /// Des modifications ont passé les contrôles et la relecture : `State::proposals`.
    Proposed,
    /// Rien à changer, ou rien de modifié (la raison).
    NoChange(String),
    /// Le plan a été rejeté par la critique.
    Refused,
    /// Contrôles ou relecture toujours en échec après la correction : tout est abandonné.
    Abandoned,
    Error(String),
}

#[derive(Default)]
pub struct State {
    pub phase: Phase,
    /// Les dernières actions (lecture, recherche, modification…), la plus récente à la fin.
    pub activity: Vec<String>,
    /// Caractères de réflexion de la réponse en cours (le modèle « pense » avant d'agir).
    pub thinking: usize,
    pub findings: Vec<Item>,
    pub changes: Vec<Item>,
    /// Problèmes relevés par les contrôles ou la relecture, au dernier passage.
    pub problems: Vec<String>,
    /// La correction après un premier refus a eu lieu.
    pub retried: bool,
    pub end: Option<End>,
    pub proposals: Vec<Proposal>,
    /// Le résumé final du modèle.
    pub summary: String,
    /// Ce que la critique juge oublié par le plan (non traité : signalé à l'utilisateur).
    pub missed: String,
    pub gen_tokens: u64,
    pub load_ms: u64,
}

/// Une demande en cours ou finie.
pub struct Job {
    pub shared: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
    pub started: Instant,
    pub model: String,
}

impl Job {
    /// Arrête la demande et libère le modèle : le serveur est tué tout de suite (sinon il
    /// finirait de lire la demande, parfois des minutes), le fil le constate et ne le relance
    /// qu'à la prochaine demande.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        let pid = SERVER_PID.load(Ordering::SeqCst);
        if pid != 0 && !self.done() {
            // SAFETY: un signal à notre propre processus llama-server (pid noté au lancement).
            #[cfg(unix)]
            unsafe {
                libc::kill(pid as i32, libc::SIGTERM);
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).creation_flags(0x0800_0000).status();
            }
            alog("demande arrêtée : modèle libéré");
        }
    }
    pub fn done(&self) -> bool {
        self.shared.lock().map(|s| s.end.is_some()).unwrap_or(true)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// Le curseur au moment de la demande : la fonction qui l'entoure (lignes à partir de 1).
#[derive(Clone, Debug)]
pub struct Cursor {
    /// Une sélection de l'utilisateur, plutôt que la fonction autour du curseur.
    pub selection: bool,
    pub rel: String,
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// Ce qu'il faut pour traiter une demande.
pub struct Request {
    pub root: PathBuf,
    pub task: String,
    pub cursor: Option<Cursor>,
    /// Le texte des onglets ouverts (modifications non enregistrées comprises), par chemin.
    pub buffers: HashMap<PathBuf, String>,
}

/// L'état du modèle de l'agent, pour l'icône IA du pied de page : 0 déchargé, 1 en
/// chargement, 2 prêt.
static MODEL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
/// Le pid du llama-server de l'agent (0 : aucun), pour l'arrêter depuis l'interface.
static SERVER_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// L'adresse du llama-server de l'agent quand il tourne, pour qu'une courte demande (tri d'une
/// alerte par l'IA) profite du gros modèle déjà chargé, sans jamais le charger elle-même.
static SERVER_ADDR: Mutex<Option<std::net::SocketAddr>> = Mutex::new(None);

/// Le serveur du gros modèle, seulement s'il est déjà chargé et prêt.
pub fn ready_server() -> Option<std::net::SocketAddr> {
    if model_state() != ModelState::Ready || SERVER_PID.load(Ordering::SeqCst) == 0 {
        return None;
    }
    *SERVER_ADDR.lock().ok()?
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModelState {
    Off,
    Loading,
    Ready,
}

pub fn model_state() -> ModelState {
    match MODEL.load(Ordering::Relaxed) {
        1 => ModelState::Loading,
        2 => ModelState::Ready,
        _ => ModelState::Off,
    }
}

/// La mémoire disponible (Linux) : MemAvailable, plus ce que le pilote graphique garde en
/// réserve et rend à la demande (GPUReclaim).
fn available_memory() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name: &str| info.lines().find_map(|l| l.strip_prefix(name)).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok()).map(|kb| kb * 1024);
    Some(field("MemAvailable:")? + field("GPUReclaim:").unwrap_or(0))
}

/// Libère la mémoire du modèle tout de suite (sinon : après 10 min sans demande). Sans effet
/// pendant une demande : le fil la termine d'abord.
pub fn unload() {
    if let Ok(tx) = worker().lock() {
        let _ = tx.send(Msg::Unload);
    }
}

enum Msg {
    Work(Box<Work>),
    Unload,
}

struct Work {
    req: Request,
    model: PathBuf,
    shared: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
    ctx: egui::Context,
}

// ---------------------------------------------------------------- modèle et serveur

/// Le modèle de l'agent : le réglage `agent_model`, sinon le plus gros .gguf du dossier des
/// modèles (l'agent a besoin du plus capable).
pub fn model(setting: &str) -> Option<PathBuf> {
    let s = setting.trim();
    if !s.is_empty() {
        let p = match s.strip_prefix("~/") {
            Some(r) => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(r),
            None => PathBuf::from(s),
        };
        return p.is_file().then_some(p);
    }
    let dir = crate::ai::default_model().parent()?.to_path_buf();
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "gguf"))
        .max_by_key(|p| std::fs::metadata(p).map_or(0, |m| m.len()))
}

/// Envoie une demande ; `Err` si aucun modèle n'est installé.
pub fn start(ctx: &egui::Context, model_setting: &str, req: Request) -> Result<Job, String> {
    let model = model(model_setting).ok_or_else(|| {
        let dir = crate::ai::default_model().parent().map(|d| d.display().to_string()).unwrap_or_default();
        tr!("Aucun modèle pour l'agent : placez un .gguf dans {} (ou réglage agent_model)", dir)
    })?;
    let name = model.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let shared = Arc::new(Mutex::new(State::default()));
    let cancel = Arc::new(AtomicBool::new(false));
    let work = Work { req, model, shared: shared.clone(), cancel: cancel.clone(), ctx: ctx.clone() };
    worker().lock().map_err(|e| e.to_string())?.send(Msg::Work(Box::new(work))).map_err(|e| e.to_string())?;
    Ok(Job { shared, cancel, started: Instant::now(), model: name })
}

/// Le fil du serveur : il le lance, le garde, l'arrête quand il ne sert plus.
fn worker() -> &'static Mutex<Sender<Msg>> {
    static W: OnceLock<Mutex<Sender<Msg>>> = OnceLock::new();
    W.get_or_init(|| {
        let (tx, rx) = channel::<Msg>();
        std::thread::Builder::new()
            .name("tenet-agent".into())
            .spawn(move || {
                let mut server: Option<(Child, std::net::SocketAddr, PathBuf)> = None;
                let mut last = Instant::now();
                loop {
                    match rx.recv_timeout(Duration::from_secs(30)) {
                        Ok(Msg::Work(w)) => {
                            serve(&w, &mut server);
                            // Demande arrêtée : le modèle est libéré, pas gardé 10 min.
                            if w.cancel.load(Ordering::SeqCst)
                                && let Some((mut c, _, _)) = server.take()
                            {
                                let _ = c.kill();
                                let _ = c.wait();
                                crate::ai::trace("modèle de l'agent libéré (demande arrêtée)");
                            }
                            if server.is_none() {
                                SERVER_PID.store(0, Ordering::SeqCst);
                            }
                            MODEL.store(if server.is_some() { 2 } else { 0 }, Ordering::Relaxed);
                            w.ctx.request_repaint();
                            last = Instant::now();
                        }
                        Ok(Msg::Unload) => {
                            SERVER_PID.store(0, Ordering::SeqCst);
                            if let Some((mut c, _, _)) = server.take() {
                                let _ = c.kill();
                                let _ = c.wait();
                                crate::ai::trace("modèle de l'agent déchargé (demandé)");
                            }
                            MODEL.store(0, Ordering::Relaxed);
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            if last.elapsed() > IDLE
                                && let Some((mut c, _, _)) = server.take()
                            {
                                let _ = c.kill();
                                let _ = c.wait();
                                crate::ai::trace("modèle de l'agent arrêté (inutilisé)");
                            }
                            if server.is_none() {
                                SERVER_PID.store(0, Ordering::SeqCst);
                                MODEL.store(0, Ordering::Relaxed);
                            }
                        }
                        Err(_) => break,
                    }
                }
                if let Some((mut c, _, _)) = server.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            })
            .expect("fil de l'agent");
        Mutex::new(tx)
    })
}

fn serve(w: &Work, server: &mut Option<(Child, std::net::SocketAddr, PathBuf)>) {
    let finish = |end: End| {
        if let Ok(mut s) = w.shared.lock() {
            s.phase = Phase::Done;
            s.end = Some(end);
        }
        w.ctx.request_repaint();
    };
    if w.cancel.load(Ordering::SeqCst) {
        return finish(End::Error(t("annulé").into()));
    }
    if let Some((c, _, m)) = server.as_mut()
        && (!matches!(c.try_wait(), Ok(None)) || *m != w.model)
    {
        let _ = c.kill();
        let _ = c.wait();
        *server = None;
    }
    let started = Instant::now();
    if server.is_none() {
        // Mémoire : la puce graphique intégrée prend ses tampons dans la RAM ; sans assez de
        // place, le chargement fait swapper toute la machine. On refuse plutôt.
        let need = std::fs::metadata(&w.model).map_or(0, |m| m.len()) + (3 << 30);
        if let Some(free) = available_memory()
            && free < need
        {
            return finish(End::Error(tr!("mémoire insuffisante : {} Go libres, il en faut environ {} (fermez des applications, ou déchargez le modèle de complétion)", free >> 30, need.div_ceil(1 << 30))));
        }
        set(w, |s| s.phase = Phase::Loading);
        MODEL.store(1, Ordering::Relaxed);
        w.ctx.request_repaint();
        // Sans projection : le fichier est lu puis copié dans les tampons graphiques, sans rester
        // projeté en mémoire en plus (avec la projection, 18 Go de fichier + 18 Go de tampons
        // dans 31 Go de RAM : la machine swappait pendant le chargement).
        let args: Vec<&str> = std::iter::once("--jinja").chain(crate::ai::no_mmap_args().iter().copied()).collect();
        let (child, addr) = match crate::ai::spawn_server_with(&w.model, CTX, &args) {
            Ok(x) => x,
            Err(e) => return finish(End::Error(e)),
        };
        // Priorité basse : la machine reste réactive pendant le chargement et la génération.
        // SAFETY: setpriority sur notre propre processus enfant.
        #[cfg(unix)]
        unsafe {
            libc::setpriority(libc::PRIO_PROCESS, child.id(), 10);
        }
        SERVER_PID.store(child.id(), Ordering::SeqCst);
        if let Ok(mut a) = SERVER_ADDR.lock() {
            *a = Some(addr);
        }
        *server = Some((child, addr, w.model.clone()));
        let until = Instant::now() + Duration::from_secs(240);
        while !crate::ai::healthy(addr) {
            if w.cancel.load(Ordering::SeqCst) {
                return finish(End::Error(t("annulé").into()));
            }
            if Instant::now() > until || server.as_mut().is_some_and(|(c, _, _)| !matches!(c.try_wait(), Ok(None))) {
                *server = None;
                return finish(End::Error(t("le modèle ne démarre pas (llama-server)").into()));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    let load_ms = started.elapsed().as_millis() as u64;
    MODEL.store(2, Ordering::Relaxed);
    set(w, |s| s.load_ms = load_ms);
    let Some((_, addr, _)) = server.as_ref() else { return };
    let mut run = Run { w, addr: *addr, t0: Instant::now(), overlay: BTreeMap::new(), originals: BTreeMap::new(), scope: BTreeSet::new(), tmp: None };
    let end = run.main().unwrap_or_else(End::Error);
    if let Some(d) = &run.tmp {
        let _ = std::fs::remove_dir_all(d);
    }
    crate::ai::trace(&format!("agent : {:?} en {} s", end, run.t0.elapsed().as_secs()));
    finish(end);
}

/// Le journal de l'agent, pour comprendre une demande ratée : ~/.local/state/tenet/agent.log
/// (chaque réponse du modèle, chaque outil). Remis à zéro à chaque demande.
fn alog(msg: &str) {
    let Some(dir) = crate::ai::trace_path().and_then(|p| p.parent().map(Path::to_path_buf)) else { return };
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("agent.log")) {
        use std::io::Write;
        let _ = writeln!(f, "{msg}");
    }
}

fn alog_reset(task: &str) {
    if let Some(dir) = crate::ai::trace_path().and_then(|p| p.parent().map(Path::to_path_buf)) {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("agent.log"), format!("demande : {task}\n"));
    }
}

fn set(w: &Work, f: impl FnOnce(&mut State)) {
    if let Ok(mut s) = w.shared.lock() {
        f(&mut s);
    }
    w.ctx.request_repaint();
}

// ---------------------------------------------------------------- une demande

struct Run<'a> {
    w: &'a Work,
    addr: std::net::SocketAddr,
    t0: Instant,
    /// Les fichiers modifiés (chemin relatif → texte), jamais écrits sur le disque.
    overlay: BTreeMap<String, String>,
    /// Leur texte avant la première modification.
    originals: BTreeMap<String, String>,
    /// Les fichiers que l'application a le droit de modifier.
    scope: BTreeSet<String>,
    /// Dossier des copies passées à `php -l` / `node --check`.
    tmp: Option<PathBuf>,
}

const RULES: &str = "Hard rules:
- Observable behavior must stay the same except for what the task asks: same return values and keys, same displayed output, same side effects.
- Never remove a computation whose result is used later (returned, displayed, passed on). Check every use before removing or moving anything.
- Only report a problem you can point to in the code (file, line, evidence). If you are not sure, say so instead of changing code.
- Prefer the smallest change that does the job. Reuse helpers that already exist in the project.
- For a rename or signature change, find every use in the whole project (search) and change them all.";

fn tool(name: &str, desc: &str, props: Value, req: &[&str]) -> Value {
    json!({"type": "function", "function": {"name": name, "description": desc, "parameters": {"type": "object", "properties": props, "required": req}}})
}

fn tools(names: &[&str]) -> Value {
    let all = [
        tool("search", "Search the project with a regular expression. file:line: text, at most 40 results.", json!({"pattern": {"type": "string"}, "glob": {"type": "string", "description": "optional file glob, e.g. *.php"}}), &["pattern"]),
        tool("read", "Read lines of a file with line numbers, at most 200 lines per call.", json!({"path": {"type": "string"}, "start": {"type": "integer"}, "end": {"type": "integer"}}), &["path"]),
        tool("edit", "Replace an exact, unique piece of text in a file of the approved scope.", json!({"path": {"type": "string"}, "old_text": {"type": "string"}, "new_text": {"type": "string"}}), &["path", "old_text", "new_text"]),
        tool("check", "Check the syntax of a PHP or JavaScript file.", json!({"path": {"type": "string"}}), &["path"]),
    ];
    Value::Array(all.into_iter().filter(|t| names.contains(&t["function"]["name"].as_str().unwrap_or(""))).collect())
}

/// Le premier objet JSON d'une réponse (le modèle l'entoure parfois de texte ou de ```).
fn parse_json(text: &str) -> Option<Value> {
    let (a, b) = (text.find('{')?, text.rfind('}')?);
    serde_json::from_str(text.get(a..=b)?).ok()
}

fn numbered(lines: &[&str], first: usize) -> String {
    lines.iter().enumerate().map(|(i, l)| format!("{:5}| {l}", first + i)).collect::<Vec<_>>().join("\n")
}

fn s(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Array(a) => a.iter().map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect::<Vec<_>>().join(", "),
        x => x.to_string(),
    }
}

impl Run<'_> {
    fn cancelled(&self) -> bool {
        self.w.cancel.load(Ordering::SeqCst)
    }

    fn phase(&self, p: Phase) {
        alog(&format!("=== {p:?} ({} s)", self.t0.elapsed().as_secs()));
        set(self.w, |s| s.phase = p);
    }

    fn note(&self, line: String) {
        set(self.w, |s| {
            s.activity.push(line);
            let n = s.activity.len();
            if n > 40 {
                s.activity.drain(..n - 40);
            }
        });
    }

    // ---- fichiers : modifications de l'agent, puis onglets ouverts, puis disque

    fn rel(&self, p: &str) -> Result<String, String> {
        let root = &self.w.req.root;
        let joined = root.join(p.trim_start_matches("./"));
        let mut parts = Vec::new();
        for c in joined.strip_prefix(root).map_err(|_| "path outside project".to_string())?.components() {
            match c {
                std::path::Component::Normal(x) => parts.push(x.to_string_lossy().into_owned()),
                std::path::Component::ParentDir => {
                    parts.pop().ok_or("path outside project")?;
                }
                std::path::Component::CurDir => {}
                _ => return Err("path outside project".into()),
            }
        }
        if parts.is_empty() {
            return Err("not a file".into());
        }
        Ok(parts.join("/"))
    }

    fn text(&self, rel: &str) -> Option<String> {
        if let Some(t) = self.overlay.get(rel) {
            return Some(t.clone());
        }
        let abs = self.w.req.root.join(rel);
        if let Some(t) = self.w.req.buffers.get(&abs) {
            return Some(t.clone());
        }
        if std::fs::metadata(&abs).ok()?.len() > MAX_FILE {
            return None;
        }
        std::fs::read_to_string(&abs).ok()
    }

    fn t_read(&self, a: &Value) -> String {
        let rel = match self.rel(&s(a, "path")) {
            Ok(r) => r,
            Err(e) => return format!("error: {e}"),
        };
        let Some(text) = self.text(&rel) else { return format!("error: cannot read {rel}") };
        let lines: Vec<&str> = text.split('\n').collect();
        let start = a["start"].as_u64().unwrap_or(1).max(1) as usize;
        let end = (a["end"].as_u64().unwrap_or(start as u64 + 199) as usize).min(lines.len()).min(start + 199);
        self.note(tr!("Lit {} ({}–{})", rel, start, end));
        if start > lines.len() {
            return format!("{rel} has only {} lines", lines.len());
        }
        numbered(&lines[start - 1..end.max(start)], start)
    }

    /// Les lignes du projet qui correspondent à `re`, dans les fichiers de `globs` (tous si vide).
    fn grep(&self, re: &regex::Regex, globs: &[String], max: usize) -> (Vec<String>, usize) {
        let root = &self.w.req.root;
        let mut ob = ignore::overrides::OverrideBuilder::new(root);
        for g in globs {
            let _ = ob.add(g);
        }
        let mut wb = ignore::WalkBuilder::new(root);
        wb.hidden(true).git_ignore(true);
        if let Ok(o) = ob.build() {
            wb.overrides(o);
        }
        let mut out = Vec::new();
        let mut total = 0;
        let mut seen = BTreeSet::new();
        let scan = |rel: &str, text: &str, out: &mut Vec<String>, total: &mut usize| {
            for (i, l) in text.split('\n').enumerate() {
                if re.is_match(l) {
                    *total += 1;
                    if out.len() < max {
                        let l: String = l.chars().take(200).collect();
                        out.push(format!("{rel}:{}: {}", i + 1, l.trim_end()));
                    }
                }
            }
        };
        for e in wb.build().flatten() {
            if !e.file_type().is_some_and(|f| f.is_file()) {
                continue;
            }
            let Ok(rel) = e.path().strip_prefix(root) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            seen.insert(rel.clone());
            let Some(text) = self.text(&rel) else { continue };
            if text.as_bytes().iter().take(4096).any(|&b| b == 0) {
                continue;
            }
            scan(&rel, &text, &mut out, &mut total);
        }
        // Fichiers créés par l'agent : absents du disque.
        for (rel, text) in &self.overlay {
            if !seen.contains(rel) && (globs.is_empty() || globs.iter().any(|g| glob_match(g, rel))) {
                scan(rel, text, &mut out, &mut total);
            }
        }
        (out, total)
    }

    fn t_search(&self, a: &Value) -> String {
        let pattern = s(a, "pattern");
        let re = match regex::Regex::new(&pattern) {
            Ok(r) => r,
            Err(_) => match regex::Regex::new(&regex::escape(&pattern)) {
                Ok(r) => r,
                Err(e) => return format!("error: {e}"),
            },
        };
        let glob = s(a, "glob");
        self.note(if glob.is_empty() { tr!("Cherche « {} »", pattern) } else { tr!("Cherche « {} » dans {}", pattern, glob) });
        let globs: Vec<String> = if glob.is_empty() { Vec::new() } else { vec![glob] };
        let (hits, total) = self.grep(&re, &globs, 40);
        if hits.is_empty() {
            return "no match".into();
        }
        let more = if total > hits.len() { format!("\n({} more)", total - hits.len()) } else { String::new() };
        hits.join("\n") + &more
    }

    fn t_edit(&mut self, a: &Value) -> String {
        let rel = match self.rel(&s(a, "path")) {
            Ok(r) => r,
            Err(e) => return format!("error: {e}"),
        };
        if !self.scope.contains(&rel) {
            let scope: Vec<&str> = self.scope.iter().map(|s| s.as_str()).collect();
            self.note(tr!("Modification refusée : {} hors du périmètre", rel));
            return format!("refused: {rel} is not in the approved scope ({}). Only edit the files of the plan.", scope.join(", "));
        }
        let (old, new) = (s(a, "old_text"), s(a, "new_text"));
        let src = self.text(&rel).unwrap_or_default();
        let n = if old.is_empty() { 0 } else { src.matches(old.as_str()).count() };
        if n != 1 {
            return format!("error: old_text found {n} times, it must be exactly once");
        }
        self.originals.entry(rel.clone()).or_insert_with(|| src.clone());
        self.overlay.insert(rel.clone(), src.replacen(old.as_str(), &new, 1));
        self.note(tr!("Modifie {}", rel));
        "ok".into()
    }

    /// Erreur de syntaxe du fichier (texte modifié compris), ou "" s'il est valide ou non vérifiable.
    fn syntax(&mut self, rel: &str) -> String {
        let cmd = if rel.ends_with(".php") {
            ("php", vec!["-l"])
        } else if rel.ends_with(".js") || rel.ends_with(".mjs") {
            ("node", vec!["--check"])
        } else {
            return String::new();
        };
        let Some(text) = self.text(rel) else { return String::new() };
        if self.tmp.is_none() {
            let d = std::env::temp_dir().join(format!("tenet-agent-{}", std::process::id()));
            let _ = std::fs::create_dir_all(&d);
            self.tmp = Some(d);
        }
        let name = Path::new(rel).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let f = self.tmp.as_ref().unwrap().join(name);
        if std::fs::write(&f, text).is_err() {
            return String::new();
        }
        let Ok(o) = crate::platform::command(cmd.0).args(&cmd.1).arg(&f).output() else { return String::new() };
        if o.status.success() {
            return String::new();
        }
        let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        out.replace(&f.to_string_lossy().into_owned(), rel).trim().chars().take(600).collect()
    }

    fn t_check(&mut self, a: &Value) -> String {
        let rel = match self.rel(&s(a, "path")) {
            Ok(r) => r,
            Err(e) => return format!("error: {e}"),
        };
        self.note(tr!("Vérifie la syntaxe de {}", rel));
        let e = self.syntax(&rel);
        if e.is_empty() { "no syntax errors".into() } else { e }
    }

    // ---- le modèle

    /// Une réponse du modèle (en flux, pour pouvoir l'interrompre et montrer qu'il réfléchit).
    /// `think` faux : sans réflexion préalable (après une réflexion coupée faute de place, le
    /// modèle tournait en rond : il doit alors répondre directement).
    fn chat(&self, msgs: &[Value], tools: Option<&Value>, json_mode: bool, think: bool) -> Result<(Value, String), String> {
        if self.cancelled() {
            return Err(t("annulé").into());
        }
        if self.t0.elapsed() > BUDGET {
            return Err(t("délai dépassé (30 min)").into());
        }
        let mut body = json!({"messages": msgs, "temperature": 0.6, "top_p": 0.95, "top_k": 20, "max_tokens": if think { STEP_TOKENS } else { DIRECT_TOKENS }, "cache_prompt": true, "stream": true});
        if let Some(t) = tools {
            body["tools"] = t.clone();
        }
        if json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }
        if !think {
            body["chat_template_kwargs"] = json!({"enable_thinking": false});
        }
        set(self.w, |s| s.thinking = 0);
        let (mut content, mut reasoning, mut finish) = (String::new(), String::new(), String::new());
        let mut calls: BTreeMap<u64, (String, String, String)> = BTreeMap::new();
        let mut predicted = 0u64;
        let mut last_shown = Instant::now();
        let ok = crate::ai::post_sse(self.addr, "/v1/chat/completions", &body, Duration::from_secs(300), &mut |v| {
            let c = &v["choices"][0];
            let d = &c["delta"];
            if let Some(x) = d["content"].as_str() {
                content.push_str(x);
            }
            if let Some(x) = d["reasoning_content"].as_str() {
                reasoning.push_str(x);
            }
            if let Some(tc) = d["tool_calls"].as_array() {
                for call in tc {
                    let e = calls.entry(call["index"].as_u64().unwrap_or(0)).or_default();
                    if let Some(id) = call["id"].as_str() {
                        e.0 = id.to_string();
                    }
                    if let Some(n) = call["function"]["name"].as_str() {
                        e.1.push_str(n);
                    }
                    if let Some(a) = call["function"]["arguments"].as_str() {
                        e.2.push_str(a);
                    }
                }
            }
            if let Some(f) = c["finish_reason"].as_str() {
                finish = f.to_string();
            }
            if let Some(n) = v["timings"]["predicted_n"].as_u64() {
                predicted = n;
            }
            if last_shown.elapsed() > Duration::from_millis(300) {
                last_shown = Instant::now();
                let th = reasoning.len() + content.len();
                if let Ok(mut s) = self.w.shared.lock() {
                    s.thinking = th;
                }
                self.w.ctx.request_repaint_after(Duration::from_millis(300));
            }
            !self.w.cancel.load(Ordering::SeqCst)
        });
        if self.cancelled() {
            return Err(t("annulé").into());
        }
        ok.ok_or_else(|| t("le modèle n'a pas répondu").to_string())?;
        set(self.w, |s| {
            s.gen_tokens += predicted;
            s.thinking = 0;
        });
        alog(&format!("réponse : fin={finish}, {predicted} jetons, réflexion {} car., texte {} car., {} appel(s) d'outil{}", reasoning.len(), content.len(), calls.len(), if calls.is_empty() && !content.is_empty() { format!("\n{content}") } else { String::new() }));
        let mut m = json!({"role": "assistant", "content": content, "_reasoning": reasoning});
        if !calls.is_empty() {
            m["tool_calls"] = Value::Array(
                calls.into_values().enumerate().map(|(i, (id, name, args))| json!({"id": if id.is_empty() { format!("call{i}") } else { id }, "type": "function", "function": {"name": name, "arguments": args}})).collect(),
            );
        }
        Ok((m, finish))
    }

    /// Une réponse JSON (critique, relecture) : avec réflexion, puis sans si la réflexion a été
    /// coupée ou si la réponse est illisible.
    fn ask_json(&self, msgs: &[Value]) -> Result<Option<Value>, String> {
        let (m, finish) = self.chat(msgs, None, true, true)?;
        if finish != "length"
            && let Some(v) = parse_json(m["content"].as_str().unwrap_or("")).or_else(|| parse_json(m["_reasoning"].as_str().unwrap_or("")))
        {
            return Ok(Some(v));
        }
        self.note(t("Réflexion trop longue : réponse directe demandée").into());
        let (m, _) = self.chat(msgs, None, true, false)?;
        Ok(parse_json(m["content"].as_str().unwrap_or("")))
    }

    /// La boucle d'outils : jusqu'à une réponse sans appel d'outil (son texte), ou `None`.
    fn agent_loop(&mut self, msgs: &mut Vec<Value>, names: &[&str], max_steps: usize) -> Result<Option<String>, String> {
        let tl = tools(names);
        let mut think = true;
        for _ in 0..max_steps {
            let (mut m, finish) = self.chat(msgs, Some(&tl), false, think)?;
            let reasoning = m.as_object_mut().and_then(|o| o.remove("_reasoning")).and_then(|r| r.as_str().map(String::from)).unwrap_or_default();
            let direct = !think;
            think = true;
            msgs.push(m.clone());
            let calls = m["tool_calls"].as_array().cloned().unwrap_or_default();
            if calls.is_empty() {
                if finish == "length" {
                    // Réflexion trop longue : la réponse suivante se fait sans réflexion.
                    msgs.pop();
                    msgs.push(json!({"role": "user", "content": "Your reasoning was too long and was cut off. Act now: call a tool or give your answer directly."}));
                    think = false;
                    self.note(t("Réflexion trop longue : réponse directe demandée").into());
                    continue;
                }
                let content = m["content"].as_str().unwrap_or("").trim().to_string();
                if !content.is_empty() {
                    return Ok(Some(content));
                }
                // Réponse vide : elle est parfois restée dans la réflexion.
                if parse_json(&reasoning).is_some() {
                    return Ok(Some(reasoning));
                }
                if direct {
                    return Ok(None);
                }
                msgs.pop();
                msgs.push(json!({"role": "user", "content": "Your answer was empty. Give your final answer now, as asked."}));
                think = false;
                continue;
            }
            for c in calls {
                let name = c["function"]["name"].as_str().unwrap_or("").to_string();
                let args: Value = serde_json::from_str(c["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(json!({}));
                let res = if !names.contains(&name.as_str()) {
                    format!("tool {name} not available now")
                } else {
                    match name.as_str() {
                        "search" => self.t_search(&args),
                        "read" => self.t_read(&args),
                        "edit" => self.t_edit(&args),
                        "check" => self.t_check(&args),
                        _ => format!("unknown tool {name}"),
                    }
                };
                let res: String = res.chars().take(12_000).collect();
                alog(&format!("{name} {} → {}", args.to_string().chars().take(300).collect::<String>(), res.chars().take(300).collect::<String>()));
                msgs.push(json!({"role": "tool", "tool_call_id": c["id"], "content": res}));
            }
        }
        Ok(None)
    }

    fn cursor_text(&self) -> String {
        match &self.w.req.cursor {
            Some(c) => {
                let lines: Vec<&str> = c.text.split('\n').collect();
                let what = if c.selection { "The user selected" } else { "The user's cursor is in" };
                format!("\n\n{what} {}, lines {}-{} (a starting point, not a limit):\n\n{}", c.rel, c.start, c.end, numbered(&lines, c.start))
            }
            None => String::new(),
        }
    }

    fn main(&mut self) -> Result<End, String> {
        let task = self.w.req.task.clone();
        alog_reset(&task);
        let cursor = self.cursor_text();
        let lang = crate::aiask::answer_language();
        // 1. Plan
        self.phase(Phase::Plan);
        let mut msgs = vec![
            json!({"role": "system", "content": format!("You are a careful senior developer. You analyse code and propose a plan; you cannot edit in this phase.\n{RULES}\nWrite the text values of the JSON in the user's language ({lang})")}),
            json!({"role": "user", "content": format!("{task}{cursor}\n\nSearch and read the project as needed, including how the code you would change is used elsewhere. Then answer with JSON only:\n{}",
                r#"{"findings":[{"id":1,"where":"file:lines","problem":"...","evidence":"...","severity":"low|medium|high","cost_estimate":"(for performance: how many times it runs and what it costs)"}],"changes":[{"id":1,"finding":1,"files":["path"],"what":"precise change","behavior_impact":"what changes for the user or caller, or none"}]}"#)}),
        ];
        let plan_text = self.agent_loop(&mut msgs, &["search", "read"], 20)?;
        let Some(plan) = plan_text.as_deref().and_then(parse_json) else {
            return Ok(End::NoChange(match plan_text {
                Some(t) if !t.trim().is_empty() => t.trim().chars().take(1500).collect(),
                _ => t("le modèle n'a pas produit de plan").into(),
            }));
        };
        let findings: Vec<Item> = plan["findings"].as_array().cloned().unwrap_or_default().iter().map(|f| Item { id: f["id"].as_i64().unwrap_or(0), text: s(f, "problem"), detail: s(f, "evidence"), place: s(f, "where"), severity: s(f, "severity"), ..Default::default() }).collect();
        let changes: Vec<Item> = plan["changes"].as_array().cloned().unwrap_or_default().iter().map(|c| Item { id: c["id"].as_i64().unwrap_or(0), text: s(c, "what"), detail: s(c, "behavior_impact"), place: s(c, "files"), ..Default::default() }).collect();
        set(self.w, |s| {
            s.findings = findings.clone();
            s.changes = changes.clone();
        });
        if changes.is_empty() {
            return Ok(End::NoChange(if findings.is_empty() { t("Rien à changer.").into() } else { t("Constats seulement : aucune modification proposée.").into() }));
        }
        // 2. Critique, dans un contexte neuf
        self.phase(Phase::Critique);
        let crit_msgs = [
            json!({"role": "system", "content": format!("You are a strict code reviewer. You reject any change that breaks behavior or is not justified by the code. Write the reasons in the user's language ({lang})")}),
            json!({"role": "user", "content": format!("Task given to a developer: {task}{cursor}\n\nTheir findings and plan:\n{}\n\nFor each change: (a) is the problem real, as shown by the evidence? (b) would the change remove or alter something still used, or change behavior beyond what the task asks? (c) are the files listed all those that need to change, and only those? (d) for performance, is it really the most costly part, given how many times each part runs?\nAnswer JSON only: {}",
                serde_json::to_string_pretty(&plan).unwrap_or_default(), r#"{"verdicts":[{"id":1,"approve":true,"reason":"..."}],"missed":"important problem the plan missed, or empty"}"#)}),
        ];
        let crit = self.ask_json(&crit_msgs)?.unwrap_or(json!({"verdicts": []}));
        let missed = s(&crit, "missed");
        let missed = if matches!(missed.trim().trim_matches('.').to_lowercase().as_str(), "" | "empty" | "none" | "n/a" | "rien" | "aucun" | "vide" | "nada" | "ninguno") { String::new() } else { missed.trim().to_string() };
        set(self.w, |st| st.missed = missed);
        let verdicts: Vec<(i64, bool, String)> = crit["verdicts"].as_array().cloned().unwrap_or_default().iter().map(|v| (v["id"].as_i64().unwrap_or(-1), v["approve"].as_bool().unwrap_or(false), s(v, "reason"))).collect();
        let approved: Vec<Value> = plan["changes"].as_array().cloned().unwrap_or_default().into_iter().filter(|c| verdicts.iter().any(|(id, ok, _)| *ok && Some(*id) == c["id"].as_i64())).collect();
        set(self.w, |s| {
            for c in s.changes.iter_mut() {
                if let Some((_, ok, why)) = verdicts.iter().find(|(id, _, _)| *id == c.id) {
                    c.verdict = Some(*ok);
                    c.reason = why.clone();
                } else {
                    c.verdict = Some(false);
                }
            }
        });
        if approved.is_empty() {
            return Ok(End::Refused);
        }
        for c in &approved {
            for f in c["files"].as_array().cloned().unwrap_or_default() {
                if let Some(f) = f.as_str()
                    && let Ok(r) = self.rel(f)
                {
                    self.scope.insert(r);
                }
            }
        }
        // 3. Application, en mémoire, dans le périmètre
        self.phase(Phase::Apply);
        let scope: Vec<String> = self.scope.iter().cloned().collect();
        let approved_json = serde_json::to_string_pretty(&approved).unwrap_or_default();
        let mut app = vec![
            json!({"role": "system", "content": format!("You are a careful developer applying an approved plan.\n{RULES}\n- You may only edit these files: {}. Run check on each file you edit. When done, reply with a one-line summary ({lang}) and no tool call.", scope.join(", "))}),
            json!({"role": "user", "content": format!("Task: {task}{cursor}\n\nApply exactly these approved changes, nothing more:\n{approved_json}\n\nReviewer remarks: {}", serde_json::to_string(&crit["verdicts"]).unwrap_or_default())}),
        ];
        for attempt in 0..2 {
            self.phase(Phase::Apply);
            let summary = self.agent_loop(&mut app, &["read", "edit", "check", "search"], 25)?;
            if let Some(sm) = summary {
                set(self.w, |s| s.summary = sm.trim().to_string());
            }
            if self.changed().is_empty() {
                return Ok(End::NoChange(t("Le modèle n'a rien modifié.").into()));
            }
            // 4. Contrôles automatiques
            self.phase(Phase::Checks);
            let mut problems = self.guards();
            // 5. Relecture du diff, dans un contexte neuf
            if problems.is_empty() {
                self.phase(Phase::Review);
                let diff: String = self.diff().chars().take(40_000).collect();
                let rev_msgs = [
                    json!({"role": "system", "content": format!("You are a strict code reviewer. Your job is to catch changes that break things. Write the problems in the user's language ({lang})")}),
                    json!({"role": "user", "content": format!("Task: {task}\n\nThe intended changes:\n{approved_json}\n\nThe diff:\n{diff}\n\nList every observable behavior change in this diff (return values, output, side effects, error handling, order, edge cases such as empty or failing data). Is each one intended by the task and correct? Is anything still needed removed? Is a use left unchanged elsewhere?\nAnswer JSON only: {}", r#"{"ok":true,"problems":["..."]}"#)}),
                ];
                let rev = self.ask_json(&rev_msgs)?.unwrap_or(json!({"ok": false, "problems": ["unreadable review"]}));
                let listed: Vec<String> = rev["problems"].as_array().cloned().unwrap_or_default().iter().filter_map(|p| p.as_str().map(String::from)).filter(|p| !p.trim().is_empty()).collect();
                if rev["ok"].as_bool() == Some(true) {
                    // Les remarques d'une relecture favorable restent visibles.
                    set(self.w, |s| s.problems = listed);
                    return Ok(self.propose());
                }
                problems = if listed.is_empty() { vec![t("la relecture a refusé la modification").to_string()] } else { listed };
            }
            set(self.w, |s| s.problems = problems.clone());
            if attempt == 0 {
                set(self.w, |s| s.retried = true);
                self.note(t("Contrôles en échec : une correction est demandée").into());
                app.push(json!({"role": "user", "content": format!("Automatic checks rejected your change:\n- {}\nFix it (or undo the part that is wrong), then reply with a one-line summary.", problems.join("\n- "))}));
            } else {
                return Ok(End::Abandoned);
            }
        }
        unreachable!()
    }

    /// Les fichiers dont le texte diffère de l'origine.
    fn changed(&self) -> Vec<(String, String, String)> {
        self.originals.iter().filter_map(|(rel, old)| self.overlay.get(rel).filter(|new| *new != old).map(|new| (rel.clone(), old.clone(), new.clone()))).collect()
    }

    fn diff(&self) -> String {
        let mut out = String::new();
        for (rel, old, new) in self.changed() {
            out.push_str(&format!("--- a/{rel}\n+++ b/{rel}\n"));
            let (a, b): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
            for ch in tenet_core::diff::line_changes(&a, &b) {
                let (o0, n0) = (ch.old.start.saturating_sub(3), ch.lines.start.saturating_sub(3));
                let (o1, n1) = ((ch.old.end + 3).min(a.len()), (ch.lines.end + 3).min(b.len()));
                out.push_str(&format!("@@ -{},{} +{},{} @@\n", o0 + 1, o1 - o0, n0 + 1, n1 - n0));
                for l in &a[o0..ch.old.start] {
                    out.push_str(&format!(" {l}\n"));
                }
                for l in &a[ch.old.clone()] {
                    out.push_str(&format!("-{l}\n"));
                }
                for l in &b[ch.lines.clone()] {
                    out.push_str(&format!("+{l}\n"));
                }
                for l in &b[ch.lines.end..n1] {
                    out.push_str(&format!(" {l}\n"));
                }
            }
        }
        out
    }

    fn propose(&self) -> End {
        let proposals: Vec<Proposal> = self
            .changed()
            .into_iter()
            .map(|(rel, original, proposed)| {
                let (removed, added) = counts(&original, &proposed);
                Proposal { path: self.w.req.root.join(&rel), rel, original, proposed, added, removed }
            })
            .collect();
        set(self.w, |s| s.proposals = proposals);
        End::Proposed
    }

    // ---- garde-fous

    fn guards(&mut self) -> Vec<String> {
        let mut problems = Vec::new();
        let (mut rem, mut add) = (0, 0);
        for (rel, old, new) in self.changed() {
            self.note(tr!("Contrôle {}", rel));
            let e = self.syntax(&rel);
            if !e.is_empty() {
                problems.push(format!("{rel}: syntax error: {e}"));
            }
            let (fo, fnw) = (functions(&old), functions(&new));
            if rel.ends_with(".php") {
                for (name, body) in &fnw {
                    let Some(before) = fo.get(name) else { continue };
                    let used = php_vars(body);
                    let (a_old, a_new) = (php_assigned(before), php_assigned(body));
                    for v in a_old.difference(&a_new).filter(|v| used.contains(*v)) {
                        problems.push(format!("{rel}, {name}(): {v} is still used but is no longer computed (its assignment was removed)"));
                    }
                    let lost: Vec<String> = return_keys(before).difference(&return_keys(body)).cloned().collect();
                    if !lost.is_empty() {
                        problems.push(format!("{rel}, {name}(): keys removed from the returned array: {}", lost.join(", ")));
                    }
                }
            }
            for name in fo.keys().filter(|n| !fnw.contains_key(*n)) {
                let Ok(re) = regex::Regex::new(&format!(r"\b{}\b", regex::escape(name))) else { continue };
                let (hits, _) = self.grep(&re, &["*.php".into(), "*.js".into(), "*.ts".into(), "*.py".into()], 5);
                if !hits.is_empty() {
                    problems.push(format!("{rel}: function {name} was removed or renamed but is still referenced: {}", hits.join("; ")));
                }
            }
            let (r, a) = counts(&old, &new);
            rem += r;
            add += a;
        }
        if rem > 8 && rem > 2 * add {
            problems.push(format!("the change deletes {rem} lines and adds only {add}: check that nothing still needed was removed, or explain why each removal is safe"));
        }
        problems
    }
}

/// Lignes non vides supprimées et ajoutées entre deux textes.
fn counts(old: &str, new: &str) -> (usize, usize) {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    let mut r = (0, 0);
    for ch in tenet_core::diff::line_changes(&a, &b) {
        r.0 += a[ch.old.clone()].iter().filter(|l| !l.trim().is_empty()).count();
        r.1 += b[ch.lines.clone()].iter().filter(|l| !l.trim().is_empty()).count();
    }
    r
}

/// Un motif de fichier simple (`*.php`, `dossier/*.js`, chemin exact) appliqué à un chemin relatif.
fn glob_match(glob: &str, rel: &str) -> bool {
    let re = format!("^(.*/)?{}$", regex::escape(glob).replace(r"\*\*", ".*").replace(r"\*", "[^/]*").replace(r"\?", "."));
    regex::Regex::new(&re).is_ok_and(|r| r.is_match(rel))
}

fn re(p: &str) -> &'static fancy_regex::Regex {
    static CACHE: OnceLock<Mutex<HashMap<String, &'static fancy_regex::Regex>>> = OnceLock::new();
    let mut m = CACHE.get_or_init(Default::default).lock().unwrap();
    m.entry(p.to_string()).or_insert_with(|| Box::leak(Box::new(fancy_regex::Regex::new(p).expect("motif de l'agent"))))
}

fn caps(p: &str, text: &str, group: usize) -> Vec<String> {
    re(p).captures_iter(text).flatten().filter_map(|c| c.get(group).map(|m| m.as_str().to_string())).collect()
}

/// Les fonctions d'un fichier (PHP, JS) : nom → texte jusqu'à la fonction suivante.
fn functions(src: &str) -> BTreeMap<String, String> {
    let r = re(r"(?m)^\s*(?:(?:public|private|protected|static|final|abstract|async|export)\s+)*function\s*\*?\s*&?(\w+)\s*\(");
    let ms: Vec<(usize, String)> = r.captures_iter(src).flatten().filter_map(|c| Some((c.get(0)?.start(), c.get(1)?.as_str().to_string()))).collect();
    let mut out = BTreeMap::new();
    for (i, (at, name)) in ms.iter().enumerate() {
        let end = ms.get(i + 1).map_or(src.len(), |n| n.0);
        out.entry(name.clone()).or_insert_with(|| src[*at..end].to_string());
    }
    out
}

fn php_vars(code: &str) -> BTreeSet<String> {
    caps(r"\$[A-Za-z_]\w*", code, 0).into_iter().collect()
}

/// Les variables PHP qui reçoivent une valeur dans `code` (affectation, foreach, paramètres,
/// liste, preg_match, global/static).
fn php_assigned(code: &str) -> BTreeSet<String> {
    let mut s: BTreeSet<String> = caps(r"(\$[A-Za-z_]\w*)\s*(?:\[[^\]]*\]\s*)*(?:=(?![=>])|\.=|\+=|-=|\?\?=|\*=)", code, 1).into_iter().collect();
    s.extend(caps(r"as\s+(?:\$\w+\s*=>\s*)?(\$\w+)", code, 1));
    s.extend(caps(r"as\s+(\$\w+)\s*=>", code, 1));
    for g in caps(r"\[([^\[\]]*)\]\s*=(?![=>])", code, 1).into_iter().chain(caps(r"as\s+(?:\$\w+\s*=>\s*)?\[([^\]]*)\]", code, 1)) {
        s.extend(php_vars(&g));
    }
    for g in caps(r"function\s*&?\w*\s*\(([^)]*)\)", code, 1).into_iter().chain(caps(r"fn\s*\(([^)]*)\)", code, 1)).chain(caps(r"use\s*\(([^)]*)\)", code, 1)) {
        s.extend(php_vars(&g));
    }
    s.extend(caps(r"preg_match\w*\([^;]*?,\s*[^;]*?,\s*(\$\w+)", code, 1));
    s.extend(caps(r"(?:global|static)\s+(\$\w+)", code, 1));
    s.extend(caps(r"catch\s*\([^)]*?(\$\w+)\s*\)", code, 1));
    s
}

/// Les clés du dernier `return [...]` d'une fonction PHP.
fn return_keys(code: &str) -> BTreeSet<String> {
    match code.rfind("return [") {
        Some(i) => caps(r"'(\w+)'\s*=>", &code[i..], 1).into_iter().collect(),
        None => BTreeSet::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = "    public function data(array $args): array {
        $events = db::rows('x') ?: [];
        $worst = [];
        foreach ($events as $e) {
            if ($e[2] > 0) $worst[$e[3]] = max($worst[$e[3]] ?? 0, $e[2]);
        }
        $doms = [];
        foreach (self::DOMAINS as $d => [$icon, $color]) {
            $doms[] = [$d, $icon, $color, (int)($worst[$d] ?? 0)];
        }
        return [
            'status'  => 1,
            'doms'    => $doms,
            'events'  => $events,
        ];
    }
";

    /// L'« optimisation » qui avait cassé la page : le calcul de $doms supprimé, $doms renvoyé.
    #[test]
    fn catches_removed_computation() {
        let broken = DATA.replace("        $doms = [];\n        foreach (self::DOMAINS as $d => [$icon, $color]) {\n            $doms[] = [$d, $icon, $color, (int)($worst[$d] ?? 0)];\n        }\n", "");
        let (fo, fnw) = (functions(DATA), functions(&broken));
        let (a, b) = (php_assigned(&fo["data"]), php_assigned(&fnw["data"]));
        let used = php_vars(&fnw["data"]);
        let lost: Vec<&String> = a.difference(&b).filter(|v| used.contains(*v)).collect();
        assert_eq!(lost, vec!["$doms"]);
        // Sans cette suppression, rien n'est signalé.
        let b = php_assigned(&fo["data"]);
        assert!(a.difference(&b).next().is_none());
    }

    #[test]
    fn catches_removed_return_key() {
        let broken = DATA.replace("            'doms'    => $doms,\n", "");
        assert_eq!(return_keys(DATA).difference(&return_keys(&broken)).cloned().collect::<Vec<_>>(), vec!["doms"]);
    }

    #[test]
    fn finds_functions() {
        let js = "function a() {\n}\nasync function b(x) {\n}\nexport function c() {}\n";
        assert_eq!(functions(js).keys().cloned().collect::<Vec<_>>(), vec!["a", "b", "c"]);
        assert!(functions(DATA).contains_key("data"));
    }

    #[test]
    fn globs() {
        assert!(glob_match("*.php", "classes/db.php"));
        assert!(glob_match("assets/src/main.js", "assets/src/main.js"));
        assert!(!glob_match("*.php", "assets/main.js"));
        assert!(glob_match("assets/**/*.js", "assets/src/x/main.js"));
    }

    #[test]
    fn json_in_text() {
        assert_eq!(parse_json("Voici :\n```json\n{\"a\": 1}\n```").unwrap()["a"], 1);
        assert!(parse_json("rien").is_none());
    }

    /// L'agent de bout en bout contre un `llama-server --jinja` qui tourne déjà, sur une copie
    /// de projet (rien n'est écrit : la proposition est affichée) :
    /// `TENET_AGENT_ADDR=127.0.0.1:18080 TENET_AGENT_ROOT=dossier TENET_AGENT_TASK="…"
    ///  cargo test -p tenet-app live_agent -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_agent() {
        let addr: std::net::SocketAddr = std::env::var("TENET_AGENT_ADDR").unwrap_or("127.0.0.1:18080".into()).parse().unwrap();
        let root = PathBuf::from(std::env::var("TENET_AGENT_ROOT").expect("TENET_AGENT_ROOT"));
        let task = std::env::var("TENET_AGENT_TASK").expect("TENET_AGENT_TASK");
        let w = Work {
            req: Request { root, task, cursor: None, buffers: HashMap::new() },
            model: PathBuf::new(),
            shared: Arc::new(Mutex::new(State::default())),
            cancel: Arc::new(AtomicBool::new(false)),
            ctx: egui::Context::default(),
        };
        let mut run = Run { w: &w, addr, t0: Instant::now(), overlay: BTreeMap::new(), originals: BTreeMap::new(), scope: BTreeSet::new(), tmp: None };
        let end = run.main();
        let s = w.shared.lock().unwrap();
        for a in &s.activity {
            println!("· {a}");
        }
        for f in &s.findings {
            println!("CONSTAT [{}] {} — {}", f.severity, f.place, f.text);
        }
        for c in &s.changes {
            println!("MODIF {:?} {} ({}) — critique : {}", c.verdict, c.text, c.place, c.reason);
        }
        println!("oublié selon la critique : {}", s.missed);
        println!("problèmes : {:?}", s.problems);
        println!("fin : {end:?} en {} s, {} jetons", run.t0.elapsed().as_secs(), s.gen_tokens);
        println!("{}", run.diff());
    }

    #[test]
    fn counts_lines() {
        assert_eq!(counts("a\nb\nc\n", "a\nc\nd\n"), (1, 1));
    }
}
