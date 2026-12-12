//! Une session de débogage, sur son fil : trouver quoi lancer ([`launch::plan`]), vérifier
//! Xdebug, compiler (Rust), lancer l'adaptateur, la poignée de main DAP, puis les événements
//! (arrêts, sortie, fin) et les ordres de l'interface. L'état est publié dans un
//! `Arc<Mutex<State>>` que l'interface lit à chaque image ; rien ne bloque l'interface.
//!
//! js-debug : la première connexion n'est qu'une coquille, l'adaptateur demande des sessions
//! filles (`startDebugging`) ; chacune est une nouvelle connexion TCP au même port, et c'est
//! elle qui s'arrête aux points d'arrêt. Toutes passent par le même canal, avec leur numéro.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::Breakpoint;
use super::dap::{Client, Incoming};
use super::launch::{self, Adapter, Missing, Plan};
use crate::i18n::{t, tr};

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// En préparation (le texte dit quoi : compilation, lancement…).
    Starting(String),
    Running,
    Paused { reason: String, description: String },
    /// Fini ; avec l'erreur s'il y en a une.
    Ended(Option<String>),
    /// L'adaptateur (outil de Tenet) manque : proposé à l'installation.
    NeedTool(&'static str),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub id: i64,
    pub name: String,
    pub path: Option<PathBuf>,
    /// Ligne et colonne, comptées depuis 0.
    pub line: usize,
    pub column: usize,
    /// Cadre d'une bibliothèque, de Node… (atténué).
    pub faint: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Var {
    pub name: String,
    pub value: String,
    pub ty: String,
    /// Non nul : a des enfants (à demander au dépliage).
    pub reference: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scope {
    pub name: String,
    pub reference: i64,
    pub expensive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Out,
    Err,
    /// Messages de Tenet et de l'adaptateur.
    Info,
    /// Une expression tapée dans la console, et son résultat.
    Input,
    Result,
    Error,
}

/// Ce que l'interface affiche.
#[derive(Clone, Debug)]
pub struct State {
    pub label: String,
    pub status: Status,
    pub threads: Vec<(i64, String)>,
    pub thread: Option<i64>,
    pub frames: Vec<Frame>,
    /// Le cadre choisi (rang dans `frames`).
    pub frame: usize,
    pub scopes: Vec<Scope>,
    /// Les variables déjà demandées, par référence (portées et nœuds dépliés).
    pub children: HashMap<i64, Vec<Var>>,
    pub console: Vec<(LineKind, String)>,
    /// Expressions surveillées et leur valeur.
    pub watches: Vec<(String, Result<String, String>)>,
    /// Points d'arrêt refusés par l'adaptateur : (fichier, ligne) → raison.
    pub rejected: HashMap<(PathBuf, usize), String>,
    /// Écoute des connexions Xdebug.
    pub listen: bool,
    /// Augmente à chaque arrêt : l'interface ouvre alors le fichier.
    pub stops: u64,
    pub adapter: Option<Adapter>,
}

impl Default for State {
    fn default() -> Self {
        State {
            label: String::new(),
            status: Status::Starting(String::new()),
            threads: Vec::new(),
            thread: None,
            frames: Vec::new(),
            frame: 0,
            scopes: Vec::new(),
            children: HashMap::new(),
            console: Vec::new(),
            watches: Vec::new(),
            rejected: HashMap::new(),
            listen: false,
            stops: 0,
            adapter: None,
        }
    }
}

impl State {
    pub fn paused(&self) -> bool {
        matches!(self.status, Status::Paused { .. })
    }

    pub fn ended(&self) -> bool {
        matches!(self.status, Status::Ended(_) | Status::NeedTool(_))
    }

    pub fn current_frame(&self) -> Option<&Frame> {
        self.frames.get(self.frame)
    }

    fn log(&mut self, kind: LineKind, text: &str) {
        // La sortie arrive par morceaux : un morceau sans fin de ligne complète la ligne d'avant.
        let mut parts = text.split('\n').peekable();
        if let Some(first) = parts.next() {
            match self.console.last_mut() {
                Some((k, last)) if *k == kind && !last.ends_with('\n') && matches!(kind, LineKind::Out | LineKind::Err) => last.push_str(first),
                _ => self.console.push((kind, first.to_string())),
            }
        }
        for p in parts {
            if let Some((_, last)) = self.console.last_mut() {
                last.push('\n');
            }
            if !p.is_empty() {
                self.console.push((kind, p.to_string()));
            }
        }
        if !matches!(kind, LineKind::Out | LineKind::Err)
            && let Some((_, last)) = self.console.last_mut()
            && !last.ends_with('\n')
        {
            last.push('\n');
        }
        if self.console.len() > 5000 {
            self.console.drain(..1000);
        }
    }
}

/// Les ordres de l'interface.
#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    Continue,
    Next,
    StepIn,
    StepOut,
    Pause,
    Stop,
    /// Les points d'arrêt d'un fichier ont changé.
    Breakpoints(PathBuf, Vec<Breakpoint>),
    Frame(usize),
    Thread(i64),
    /// Demander les enfants d'une variable.
    Expand(i64),
    /// Une expression de la console.
    Evaluate(String),
    Watches(Vec<String>),
}

enum Msg {
    Order(Order),
    Dap(usize, Incoming),
    Output(LineKind, String),
}

/// La session vue de l'interface.
pub struct Session {
    tx: Sender<Msg>,
    pub state: Arc<Mutex<State>>,
    pub request: launch::Request,
}

impl Session {
    pub fn start(ctx: &egui::Context, request: launch::Request, breakpoints: Vec<Breakpoint>, watches: Vec<String>) -> Session {
        let state = Arc::new(Mutex::new(State { listen: request.listen, status: Status::Starting(t("Préparation…").into()), ..State::default() }));
        let (tx, rx) = channel();
        let w = Worker {
            ctx: ctx.clone(),
            state: state.clone(),
            tx: tx.clone(),
            rx,
            conns: Vec::new(),
            active: 0,
            tcp: None,
            breakpoints,
            sent: HashSet::new(),
            bp_ids: HashMap::new(),
            watches,
            ended: false,
            children: Vec::new(),
            plan: None,
        };
        let req = request.clone();
        std::thread::Builder::new().name("tenet-debug".into()).spawn(move || w.run(req)).ok();
        Session { tx, state, request }
    }

    pub fn send(&self, o: Order) {
        let _ = self.tx.send(Msg::Order(o));
    }

    pub fn snapshot(&self) -> State {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Order(Order::Stop));
    }
}

struct Conn {
    client: Arc<Client>,
    caps: Value,
    initialized: bool,
    terminated: bool,
}

struct Worker {
    ctx: egui::Context,
    state: Arc<Mutex<State>>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    conns: Vec<Conn>,
    /// La connexion qui s'est arrêtée la dernière (celle des ordres).
    active: usize,
    /// js-debug : le port de l'adaptateur, pour les sessions filles.
    tcp: Option<SocketAddr>,
    breakpoints: Vec<Breakpoint>,
    /// Les fichiers dont les points d'arrêt ont été envoyés (une liste vide les retire).
    sent: HashSet<PathBuf>,
    /// Numéro d'un point d'arrêt chez l'adaptateur → (fichier, ligne).
    bp_ids: HashMap<i64, (PathBuf, usize)>,
    watches: Vec<String>,
    ended: bool,
    /// Les programmes lancés pour l'adaptateur (`runInTerminal`) : les nôtres, arrêtés à la fin.
    children: Vec<Child>,
    plan: Option<Plan>,
}

const SHORT: Duration = Duration::from_secs(10);

impl Worker {
    fn with(&self, f: impl FnOnce(&mut State)) {
        if let Ok(mut s) = self.state.lock() {
            f(&mut s);
        }
        self.ctx.request_repaint();
    }

    fn log(&self, kind: LineKind, text: &str) {
        self.with(|s| s.log(kind, text));
    }

    fn status(&self, st: Status) {
        self.with(|s| s.status = st);
    }

    fn run(mut self, req: launch::Request) {
        let result = self.prepare_and_launch(req);
        match result {
            Ok(()) => self.event_loop(),
            Err(e) => {
                if !matches!(self.state.lock().map(|s| s.status.clone()), Ok(Status::NeedTool(_))) {
                    self.status(Status::Ended(Some(e)));
                }
            }
        }
        self.shutdown();
    }

    fn prepare_and_launch(&mut self, req: launch::Request) -> Result<(), String> {
        let mut plan = launch::plan(&req)?;
        self.with(|s| {
            s.label = plan.label.clone();
            s.listen = plan.listen;
            s.adapter = Some(plan.adapter);
        });
        for n in &plan.notes {
            self.log(LineKind::Info, n);
        }
        if let Some(check) = &plan.xdebug_check {
            self.status(Status::Starting(t("Vérification d'Xdebug…").into()));
            self.check_xdebug(check)?;
        }
        if let Some(build) = plan.build.clone() {
            self.status(Status::Starting(t("Compilation…").into()));
            let program = self.cargo(&build)?;
            plan.config["program"] = json!(program);
        }
        self.status(Status::Starting(t("Lancement de l'adaptateur…").into()));
        let ac = match launch::adapter_command(&plan) {
            Ok(c) => c,
            Err(Missing::Tool(id)) => {
                self.status(Status::NeedTool(id));
                return Err(String::new());
            }
            Err(Missing::Message(m)) => return Err(m),
        };
        let tx = self.tx.clone();
        let on = move |i: Incoming| {
            let _ = tx.send(Msg::Dap(0, i));
        };
        let client = match ac.tcp {
            Some(addr) => {
                self.tcp = Some(addr);
                Client::spawn_tcp(ac.cmd, addr, Duration::from_secs(15), on)
            }
            None => Client::spawn(ac.cmd, on),
        }
        .map_err(|e| tr!("L'adaptateur {} ne démarre pas : {}", plan.adapter.tool(), e))?;
        self.conns.push(Conn { client: Arc::new(client), caps: Value::Null, initialized: false, terminated: false });
        let (request, config) = (plan.request.clone(), plan.config.clone());
        let adapter = plan.adapter;
        let listen = plan.listen;
        self.plan = Some(plan);
        self.handshake(0, adapter, &request, config)?;
        if listen {
            let host = self.plan.as_ref().and_then(|p| p.config.get("hostname").and_then(Value::as_str).map(String::from)).unwrap_or_default();
            let port = self.plan.as_ref().and_then(|p| p.config.get("port").and_then(Value::as_u64)).unwrap_or(9003);
            self.log(LineKind::Info, &tr!("En attente des connexions Xdebug sur {}:{}…", host, port));
        }
        if !self.ended {
            self.status(Status::Running);
        }
        Ok(())
    }

    /// `php -m` (local ou dans le conteneur) doit citer Xdebug.
    fn check_xdebug(&self, cmd: &[String]) -> Result<(), String> {
        let out = crate::platform::command(&cmd[0]).args(&cmd[1..]).stdin(Stdio::null()).output().map_err(|e| tr!("{} : {}", cmd[0], e))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let docker = cmd[0] == "docker";
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if docker { tr!("Le conteneur ne répond pas ({}) : docker compose up -d ?", err) } else { err });
        }
        if !text.lines().any(|l| l.trim().eq_ignore_ascii_case("xdebug")) {
            return Err(launch::xdebug_missing_help(docker));
        }
        Ok(())
    }

    /// `cargo build` / `cargo test --no-run` : la progression dans la console, le programme
    /// dans les messages JSON.
    fn cargo(&self, b: &launch::Build) -> Result<PathBuf, String> {
        self.log(LineKind::Info, &format!("$ cargo {}", b.args.join(" ")));
        let mut child = crate::platform::command("cargo")
            .args(&b.args)
            .current_dir(&b.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| tr!("cargo : {}", e))?;
        let tx = self.tx.clone();
        let err = child.stderr.take().map(|e| {
            std::thread::spawn(move || {
                for l in BufReader::new(e).lines().map_while(Result::ok) {
                    let _ = tx.send(Msg::Output(LineKind::Info, l + "\n"));
                }
            })
        });
        let mut json = String::new();
        if let Some(o) = child.stdout.take() {
            for l in BufReader::new(o).lines().map_while(Result::ok) {
                // Pendant la compilation, la console avance (les lignes de cargo passent par le canal).
                while let Ok(Msg::Output(k, s)) = self.rx.try_recv() {
                    self.log(k, &s);
                }
                json.push_str(&l);
                json.push('\n');
            }
        }
        let status = child.wait().map_err(|e| e.to_string())?;
        if let Some(h) = err {
            let _ = h.join();
        }
        while let Ok(m) = self.rx.try_recv() {
            if let Msg::Output(k, s) = m {
                self.log(k, &s);
            }
        }
        if !status.success() {
            return Err(t("La compilation a échoué (voir la console).").into());
        }
        launch::cargo_executable(&json, b).ok_or_else(|| t("Aucun programme dans la sortie de cargo (une bibliothèque sans binaire ?)").to_string())
    }

    fn client(&self, i: usize) -> Option<Arc<Client>> {
        self.conns.get(i).map(|c| c.client.clone())
    }

    /// initialize, puis launch / attach envoyé sans attendre `initialized` (debugpy et
    /// js-debug n'envoient `initialized` qu'après lui) ; les points d'arrêt partent à
    /// `initialized` (voir `on_event`), la réponse au launch arrive après configurationDone.
    fn handshake(&mut self, i: usize, adapter: Adapter, request: &str, config: Value) -> Result<(), String> {
        let c = self.client(i).ok_or("dap")?;
        let caps = c
            .request(
                "initialize",
                json!({
                    "clientID": "tenet",
                    "clientName": "Tenet",
                    "adapterID": adapter.id(),
                    "locale": "fr",
                    "pathFormat": "path",
                    "linesStartAt1": true,
                    "columnsStartAt1": true,
                    "supportsVariableType": true,
                    "supportsVariablePaging": false,
                    "supportsRunInTerminalRequest": true,
                    "supportsStartDebuggingRequest": true,
                    "supportsProgressReporting": false,
                    "supportsInvalidatedEvent": false,
                    "supportsArgsCanBeInterpretedByShell": false,
                }),
                Duration::from_secs(20),
            )
            .map_err(|e| self.with_stderr(i, e))?;
        if let Some(conn) = self.conns.get_mut(i) {
            conn.caps = caps;
        }
        let pending = c.send(request, config);
        let r = self.pump(Duration::from_secs(120), |_| pending.try_get());
        match r {
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(self.with_stderr(i, e)),
            None if self.ended => Ok(()),
            None => Err(self.with_stderr(i, tr!("l'adaptateur ne répond pas à « {} »", request))),
        }
    }

    /// Une erreur, avec les dernières lignes d'erreur de l'adaptateur.
    fn with_stderr(&self, i: usize, e: String) -> String {
        let tail = self.conns.get(i).map(|c| c.client.stderr_tail()).unwrap_or_default();
        let tail: Vec<&str> = tail.lines().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect();
        if tail.is_empty() { e } else { format!("{e}\n{}", tail.join("\n")) }
    }

    /// Traite les messages jusqu'à ce que `check` rende quelque chose (ou la fin, ou le délai).
    fn pump<T>(&mut self, timeout: Duration, mut check: impl FnMut(&mut Self) -> Option<T>) -> Option<T> {
        let until = Instant::now() + timeout;
        loop {
            if let Some(v) = check(self) {
                return Some(v);
            }
            if self.ended || Instant::now() > until {
                return None;
            }
            match self.rx.recv_timeout(Duration::from_millis(30)) {
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    fn event_loop(&mut self) {
        while !self.ended {
            match self.rx.recv_timeout(Duration::from_millis(500)) {
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }

    fn handle(&mut self, m: Msg) {
        match m {
            Msg::Order(o) => self.order(o),
            Msg::Output(k, s) => self.log(k, &s),
            Msg::Dap(i, Incoming::Event { event, body }) => self.on_event(i, &event, &body),
            Msg::Dap(i, Incoming::Request { seq, command, arguments }) => self.on_reverse(i, seq, &command, &arguments),
            Msg::Dap(i, Incoming::Closed(why)) => {
                if let Some(c) = self.conns.get_mut(i) {
                    c.terminated = true;
                }
                if i == 0 {
                    let starting = matches!(self.state.lock().map(|s| s.status.clone()), Ok(Status::Starting(_)));
                    let err = if starting {
                        let tail = self.conns.first().map(|c| c.client.stderr_tail()).unwrap_or_default();
                        Some(if tail.is_empty() { if why.is_empty() { t("L'adaptateur s'est arrêté.").to_string() } else { why } } else { tail })
                    } else {
                        None
                    };
                    self.end(err);
                }
            }
        }
    }

    fn end(&mut self, err: Option<String>) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.with(|s| {
            s.status = Status::Ended(err);
            s.frames.clear();
            s.scopes.clear();
            s.children.clear();
        });
    }

    fn on_event(&mut self, i: usize, event: &str, body: &Value) {
        match event {
            "initialized" => {
                if let Some(c) = self.conns.get_mut(i) {
                    c.initialized = true;
                }
                self.configure(i);
            }
            "stopped" => {
                self.active = i;
                let thread = body.get("threadId").and_then(Value::as_i64);
                let reason = body.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
                let description = body.get("text").or_else(|| body.get("description")).and_then(Value::as_str).unwrap_or("").to_string();
                self.with(|s| s.thread = thread.or(s.thread));
                // La pile d'abord : l'interface voit la pause avec ses cadres et ses variables.
                self.refresh_stack();
                // Arrêté sur un point d'arrêt : il est vérifié, quoi qu'ait dit l'adaptateur.
                if reason == "breakpoint" {
                    self.with(|s| {
                        if let Some(at) = s.frames.iter().find(|f| f.path.is_some() && !f.faint).and_then(|f| Some((f.path.clone()?, f.line))) {
                            s.rejected.remove(&at);
                        }
                    });
                }
                self.with(|s| {
                    s.status = Status::Paused { reason: reason.clone(), description: description.clone() };
                    s.stops += 1;
                });
            }
            "continued" => {
                if i == self.active {
                    self.running();
                }
            }
            "output" => {
                let cat = body.get("category").and_then(Value::as_str).unwrap_or("console");
                let text = body.get("output").and_then(Value::as_str).unwrap_or("");
                let kind = match cat {
                    "telemetry" => return,
                    "stdout" => LineKind::Out,
                    "stderr" => LineKind::Err,
                    _ => LineKind::Info,
                };
                self.log(kind, text);
            }
            "exited" => {
                let code = body.get("exitCode").and_then(Value::as_i64).unwrap_or(0);
                self.log(LineKind::Info, &tr!("Le programme s'est terminé (code {}).", code));
            }
            "terminated" => {
                if let Some(c) = self.conns.get_mut(i) {
                    c.terminated = true;
                }
                // La session principale finit, ou la dernière fille de js-debug.
                let all_children_done = self.conns.len() > 1 && self.conns.iter().skip(1).all(|c| c.terminated);
                if i == 0 || all_children_done {
                    self.end(None);
                } else if i == self.active {
                    self.running();
                }
            }
            "breakpoint" => {
                let bp = body.get("breakpoint").cloned().unwrap_or(Value::Null);
                if let Some(id) = bp.get("id").and_then(Value::as_i64)
                    && let Some(at) = self.bp_ids.get(&id).cloned()
                {
                    let verified = bp.get("verified").and_then(Value::as_bool).unwrap_or(true);
                    let msg = bp.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                    // Non vérifié SANS message : « pas encore résolu » (php-debug le dit à chaque
                    // requête tant que Xdebug n'a pas chargé le fichier), pas un refus.
                    self.with(|s| {
                        if verified || msg.is_empty() {
                            s.rejected.remove(&at);
                        } else {
                            s.rejected.insert(at, msg);
                        }
                    });
                }
            }
            _ => {}
        }
    }

    fn running(&self) {
        self.with(|s| {
            s.status = Status::Running;
            s.frames.clear();
            s.scopes.clear();
            s.children.clear();
        });
    }

    /// Les points d'arrêt de tous les fichiers, les exceptions, configurationDone.
    fn configure(&mut self, i: usize) {
        let files: Vec<PathBuf> = {
            let mut f: Vec<PathBuf> = self.breakpoints.iter().map(|b| b.path.clone()).collect();
            f.sort();
            f.dedup();
            f
        };
        for f in files {
            self.set_breakpoints(i, &f);
        }
        let Some(c) = self.client(i) else { return };
        let caps = self.conns[i].caps.clone();
        if let Some(filters) = caps.get("exceptionBreakpointFilters").and_then(Value::as_array) {
            // Les filtres actifs par défaut (debugpy : exceptions non attrapées).
            let on: Vec<Value> = filters.iter().filter(|f| f.get("default").and_then(Value::as_bool).unwrap_or(false)).filter_map(|f| f.get("filter").cloned()).collect();
            let _ = c.request("setExceptionBreakpoints", json!({ "filters": on }), SHORT);
        }
        if caps.get("supportsConfigurationDoneRequest").and_then(Value::as_bool).unwrap_or(false) {
            let _ = c.request("configurationDone", Value::Null, SHORT);
        }
    }

    fn set_breakpoints(&mut self, i: usize, path: &Path) {
        let Some(c) = self.client(i) else { return };
        let list: Vec<&Breakpoint> = self.breakpoints.iter().filter(|b| b.path == path && !b.disabled).collect();
        let bps: Vec<Value> = list
            .iter()
            .map(|b| {
                let mut v = json!({ "line": b.line + 1 });
                if !b.condition.trim().is_empty() {
                    v["condition"] = json!(b.condition);
                }
                if !b.log.trim().is_empty() {
                    v["logMessage"] = json!(b.log);
                }
                v
            })
            .collect();
        let lines: Vec<usize> = list.iter().map(|b| b.line).collect();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let r = c.request("setBreakpoints", json!({ "source": { "path": path, "name": name }, "breakpoints": bps, "sourceModified": false }), SHORT);
        self.sent.insert(path.to_path_buf());
        let Ok(body) = r else { return };
        let answers = body.get("breakpoints").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut rejected = Vec::new();
        for (k, a) in answers.iter().enumerate() {
            let Some(&line) = lines.get(k) else { break };
            if let Some(id) = a.get("id").and_then(Value::as_i64) {
                self.bp_ids.insert(id, (path.to_path_buf(), line));
            }
            if a.get("verified").and_then(Value::as_bool) == Some(false) {
                let msg = a.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                // « en attente » (fichier pas encore chargé) n'est pas un refus.
                if !msg.is_empty() {
                    rejected.push(((path.to_path_buf(), line), msg));
                }
            }
        }
        let p = path.to_path_buf();
        self.with(|s| {
            s.rejected.retain(|k, _| k.0 != p);
            s.rejected.extend(rejected);
        });
    }

    /// Requêtes inverses : lancer un programme, ouvrir une session fille.
    fn on_reverse(&mut self, i: usize, seq: i64, command: &str, args: &Value) {
        let Some(c) = self.client(i) else { return };
        match command {
            "runInTerminal" => match self.spawn_for_adapter(args) {
                Ok(pid) => c.respond(seq, command, true, json!({ "processId": pid })),
                Err(e) => {
                    self.log(LineKind::Error, &e);
                    c.respond(seq, command, false, Value::Null);
                }
            },
            "startDebugging" => {
                c.respond(seq, command, true, Value::Null);
                let request = args.get("request").and_then(Value::as_str).unwrap_or("launch").to_string();
                let config = args.get("configuration").cloned().unwrap_or(Value::Null);
                if let Err(e) = self.start_child(&request, config) {
                    self.log(LineKind::Error, &e);
                }
            }
            _ => c.respond(seq, command, false, Value::Null),
        }
    }

    fn spawn_for_adapter(&mut self, args: &Value) -> Result<u32, String> {
        let argv: Vec<String> = args.get("args").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        let Some(program) = argv.first() else { return Err("runInTerminal : rien à lancer".into()) };
        let mut cmd = crate::platform::command(program);
        cmd.args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some(cwd) = args.get("cwd").and_then(Value::as_str).filter(|c| !c.is_empty()) {
            cmd.current_dir(cwd);
        }
        if let Some(env) = args.get("env").and_then(Value::as_object) {
            for (k, v) in env {
                match v.as_str() {
                    Some(v) => cmd.env(k, v),
                    None => cmd.env_remove(k),
                };
            }
        }
        crate::platform::tie_to_parent(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("{program} : {e}"))?;
        crate::platform::adopt(&child);
        for (stream, kind) in [(child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>), LineKind::Out), (child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>), LineKind::Err)] {
            let Some(s) = stream else { continue };
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                for l in BufReader::new(s).lines().map_while(Result::ok) {
                    let _ = tx.send(Msg::Output(kind, l + "\n"));
                }
            });
        }
        let pid = child.id();
        self.children.push(child);
        Ok(pid)
    }

    /// Session fille (js-debug) : nouvelle connexion au même port, poignée de main complète.
    fn start_child(&mut self, request: &str, config: Value) -> Result<(), String> {
        let addr = self.tcp.ok_or_else(|| t("startDebugging sans adaptateur TCP").to_string())?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| e.to_string())?;
        let idx = self.conns.len();
        let tx = self.tx.clone();
        let client = Client::tcp(stream, move |m| {
            let _ = tx.send(Msg::Dap(idx, m));
        })
        .map_err(|e| e.to_string())?;
        self.conns.push(Conn { client: Arc::new(client), caps: Value::Null, initialized: false, terminated: false });
        self.active = idx;
        let adapter = self.plan.as_ref().map(|p| p.adapter).unwrap_or(Adapter::JsDebug);
        self.handshake(idx, adapter, request, config)
    }

    fn thread(&self) -> Option<i64> {
        self.state.lock().ok().and_then(|s| s.thread.or_else(|| s.threads.first().map(|t| t.0)))
    }

    fn order(&mut self, o: Order) {
        let c = self.client(self.active);
        match o {
            Order::Continue | Order::Next | Order::StepIn | Order::StepOut => {
                let Some(c) = c else { return };
                let Some(thread) = self.thread() else { return };
                let cmd = match o {
                    Order::Continue => "continue",
                    Order::Next => "next",
                    Order::StepIn => "stepIn",
                    _ => "stepOut",
                };
                self.running();
                // La réponse n'apprend rien : l'arrêt suivant arrive en événement.
                let _ = c.send(cmd, json!({ "threadId": thread }));
            }
            Order::Pause => {
                if let (Some(c), Some(thread)) = (c, self.thread().or(Some(0))) {
                    let _ = c.send("pause", json!({ "threadId": thread }));
                }
            }
            Order::Stop => self.stop(),
            Order::Breakpoints(path, list) => {
                self.breakpoints.retain(|b| b.path != path);
                self.breakpoints.extend(list);
                for i in 0..self.conns.len() {
                    if self.conns[i].initialized && !self.conns[i].terminated {
                        self.set_breakpoints(i, &path);
                    }
                }
            }
            Order::Frame(k) => self.select_frame(k),
            Order::Thread(t) => {
                self.with(|s| s.thread = Some(t));
                self.refresh_stack();
            }
            Order::Expand(r) => {
                let known = self.state.lock().map(|s| s.children.contains_key(&r)).unwrap_or(true);
                if !known && let Some(c) = c {
                    let vars = variables(&c, r);
                    self.with(|s| {
                        s.children.insert(r, vars);
                    });
                }
            }
            Order::Evaluate(expr) => {
                let Some(c) = c else { return };
                self.log(LineKind::Input, &format!("› {expr}"));
                let frame = self.state.lock().ok().and_then(|s| s.current_frame().map(|f| f.id));
                match evaluate(&c, &expr, frame, "repl") {
                    Ok((v, r)) => {
                        self.log(LineKind::Result, &v);
                        if r != 0 {
                            let vars = variables(&c, r);
                            let lines: Vec<String> = vars.iter().take(50).map(|v| format!("  {} = {}", v.name, v.value)).collect();
                            if !lines.is_empty() {
                                self.log(LineKind::Result, &lines.join("\n"));
                            }
                        }
                    }
                    Err(e) => self.log(LineKind::Error, &e),
                }
            }
            Order::Watches(list) => {
                self.watches = list;
                self.eval_watches();
            }
        }
    }

    fn stop(&mut self) {
        let listen = self.plan.as_ref().is_some_and(|p| p.listen);
        for i in (0..self.conns.len()).rev() {
            let c = self.conns[i].client.clone();
            if !c.alive() || self.conns[i].terminated && i != 0 {
                continue;
            }
            let terminate = !listen && self.conns[i].caps.get("supportsTerminateRequest").and_then(Value::as_bool).unwrap_or(false);
            if terminate && c.request("terminate", Value::Null, Duration::from_secs(3)).is_ok() {
                // L'adaptateur envoie `terminated` ; on n'attend pas plus : disconnect suit.
            }
            let _ = c.request("disconnect", json!({ "restart": false, "terminateDebuggee": true }), Duration::from_secs(3));
        }
        self.end(None);
    }

    fn shutdown(&mut self) {
        for c in &self.conns {
            c.client.close();
        }
        for mut ch in self.children.drain(..) {
            let _ = ch.kill();
            let _ = ch.wait();
        }
        self.ctx.request_repaint();
    }

    /// Fils, pile d'appels, et les variables du premier cadre qui a un fichier.
    fn refresh_stack(&mut self) {
        let Some(c) = self.client(self.active) else { return };
        if let Ok(b) = c.request("threads", Value::Null, SHORT) {
            let threads: Vec<(i64, String)> = b.get("threads").and_then(Value::as_array).map(|a| a.iter().filter_map(|t| Some((t.get("id")?.as_i64()?, t.get("name").and_then(Value::as_str).unwrap_or("").to_string()))).collect()).unwrap_or_default();
            self.with(|s| {
                if s.thread.is_none_or(|t| !threads.iter().any(|x| x.0 == t)) {
                    s.thread = threads.first().map(|t| t.0);
                }
                s.threads = threads;
            });
        }
        let Some(thread) = self.thread() else { return };
        let frames: Vec<Frame> = match c.request("stackTrace", json!({ "threadId": thread, "startFrame": 0, "levels": 64 }), SHORT) {
            Ok(b) => b.get("stackFrames").and_then(Value::as_array).map(|a| a.iter().map(frame_of).collect()).unwrap_or_default(),
            Err(e) => {
                self.log(LineKind::Error, &e);
                Vec::new()
            }
        };
        let first = frames.iter().position(|f| f.path.is_some() && !f.faint).or_else(|| frames.iter().position(|f| f.path.is_some())).unwrap_or(0);
        self.with(|s| s.frames = frames);
        self.select_frame(first);
    }

    fn select_frame(&mut self, k: usize) {
        let Some(c) = self.client(self.active) else { return };
        let Some(id) = self.state.lock().ok().and_then(|s| s.frames.get(k).map(|f| f.id)) else {
            self.with(|s| {
                s.scopes.clear();
                s.children.clear();
            });
            return;
        };
        let scopes: Vec<Scope> = c
            .request("scopes", json!({ "frameId": id }), SHORT)
            .ok()
            .and_then(|b| b.get("scopes").and_then(Value::as_array).cloned())
            .unwrap_or_default()
            .iter()
            .map(|s| Scope {
                name: s.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                reference: s.get("variablesReference").and_then(Value::as_i64).unwrap_or(0),
                expensive: s.get("expensive").and_then(Value::as_bool).unwrap_or(false),
            })
            .collect();
        // Les portées bon marché tout de suite (les deux premières) : variables et valeurs en ligne.
        let mut children = HashMap::new();
        for s in scopes.iter().filter(|s| !s.expensive && s.reference != 0).take(2) {
            children.insert(s.reference, variables(&c, s.reference));
        }
        self.with(|st| {
            st.frame = k;
            st.scopes = scopes;
            st.children = children;
        });
        self.eval_watches();
    }

    fn eval_watches(&mut self) {
        let Some(c) = self.client(self.active) else { return };
        // Pendant une pause, il y a un cadre (la pile est lue avant d'annoncer la pause).
        let frame = self.state.lock().ok().and_then(|s| s.current_frame().map(|f| f.id));
        let paused = frame.is_some();
        let results: Vec<(String, Result<String, String>)> = self
            .watches
            .iter()
            .map(|w| {
                let r = if paused { evaluate(&c, w, frame, "watch").map(|v| v.0) } else { Err(String::new()) };
                (w.clone(), r)
            })
            .collect();
        self.with(|s| s.watches = results);
    }
}

fn frame_of(f: &Value) -> Frame {
    let src = f.get("source");
    let path = src.and_then(|s| s.get("path")).and_then(Value::as_str).filter(|p| !p.is_empty() && !p.starts_with("<")).map(PathBuf::from);
    let hint = f.get("presentationHint").and_then(Value::as_str).unwrap_or("");
    let src_hint = src.and_then(|s| s.get("presentationHint")).and_then(Value::as_str).unwrap_or("");
    Frame {
        id: f.get("id").and_then(Value::as_i64).unwrap_or(0),
        name: f.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        line: (f.get("line").and_then(Value::as_u64).unwrap_or(1) as usize).saturating_sub(1),
        column: (f.get("column").and_then(Value::as_u64).unwrap_or(1) as usize).saturating_sub(1),
        faint: hint == "subtle" || hint == "label" || src_hint == "deemphasize" || path.as_ref().is_some_and(|p| p.components().any(|c| matches!(c.as_os_str().to_str(), Some("node_modules" | "vendor" | "site-packages")))),
        path,
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "…" }
}

pub fn variables(c: &Client, reference: i64) -> Vec<Var> {
    c.request("variables", json!({ "variablesReference": reference }), SHORT)
        .ok()
        .and_then(|b| b.get("variables").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .iter()
        .take(500)
        .map(|v| Var {
            name: v.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
            value: clip(v.get("value").and_then(Value::as_str).unwrap_or(""), 2000),
            ty: v.get("type").and_then(Value::as_str).unwrap_or("").to_string(),
            reference: v.get("variablesReference").and_then(Value::as_i64).unwrap_or(0),
        })
        .collect()
}

fn evaluate(c: &Client, expr: &str, frame: Option<i64>, context: &str) -> Result<(String, i64), String> {
    let mut args = json!({ "expression": expr, "context": context });
    if let Some(f) = frame {
        args["frameId"] = json!(f);
    }
    let b = c.request("evaluate", args, SHORT)?;
    Ok((clip(b.get("result").and_then(Value::as_str).unwrap_or(""), 4000), b.get("variablesReference").and_then(Value::as_i64).unwrap_or(0)))
}

/// Les valeurs à montrer en fin de ligne pendant une pause (comme IntelliJ) : les variables du
/// cadre (premier niveau des portées chargées) dont le nom apparaît sur les lignes au-dessus de
/// l'arrêt, dans la même fonction (au plus `span` lignes). `line_text(l)` : le texte de la ligne.
pub fn inline_values(state: &State, path: &Path, span: usize, line_text: impl Fn(usize) -> Option<String>) -> Vec<(usize, String)> {
    let Some(f) = state.current_frame() else { return Vec::new() };
    if f.path.as_deref() != Some(path) {
        return Vec::new();
    }
    // nom (sans le $ de PHP) → valeur
    let mut values: HashMap<String, String> = HashMap::new();
    for s in &state.scopes {
        for v in state.children.get(&s.reference).into_iter().flatten() {
            let name = v.name.trim_start_matches('$').to_string();
            if name.is_empty() || name.starts_with("special ") || name.starts_with("function ") || name.starts_with("class ") {
                continue;
            }
            values.entry(name).or_insert_with(|| clip(v.value.lines().next().unwrap_or(""), 60));
        }
    }
    if values.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for l in (f.line.saturating_sub(span)..=f.line).rev() {
        let Some(text) = line_text(l) else { continue };
        let t = text.trim_start();
        // La ligne de la fonction : on s'arrête après elle.
        let header = ["def ", "async def ", "function ", "fn ", "pub fn ", "public function ", "private function ", "protected function ", "static function ", "public static function ", "async function "].iter().any(|k| t.starts_with(k));
        let mut parts = Vec::new();
        for word in identifiers(&text) {
            if parts.len() >= 4 {
                break;
            }
            if let Some(v) = values.get(word)
                && seen.insert(word.to_string())
            {
                parts.push(format!("{word}: {v}"));
            }
        }
        if !parts.is_empty() {
            out.push((l, parts.join("   ")));
        }
        if header {
            break;
        }
    }
    out
}

/// Les identifiants d'une ligne (hors chaînes et commentaires simples).
fn identifiers(line: &str) -> Vec<&str> {
    let code = line.split("//").next().unwrap_or(line);
    let code = if code.trim_start().starts_with('#') { "" } else { code };
    let mut out = Vec::new();
    let b = code.as_bytes();
    let (mut i, mut quote) = (0, 0u8);
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' {
                i += 1;
            } else if c == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if c == b'"' || c == b'\'' || c == b'`' {
            quote = c;
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            // Pas un membre (`a.b`, `$a->b`) ni un appel de méthode : seulement les noms nus.
            let member = start > 0 && (b[start - 1] == b'.' || (start > 1 && &b[start - 2..start] == b"->"));
            if !member {
                out.push(&code[start..i]);
            }
            continue;
        }
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_output_is_joined_by_line() {
        let mut s = State::default();
        s.log(LineKind::Out, "a");
        s.log(LineKind::Out, "b\nc\n");
        s.log(LineKind::Err, "e\n");
        s.log(LineKind::Info, "info");
        assert_eq!(s.console, vec![(LineKind::Out, "ab\n".into()), (LineKind::Out, "c\n".into()), (LineKind::Err, "e\n".into()), (LineKind::Info, "info\n".into())]);
    }

    #[test]
    fn inline_values_like_intellij() {
        let lines = ["def f(n):", "    total = n * 2  # n", "    name = \"total\"", "    obj.total = 3", "    return total"];
        let mut s = State::default();
        s.frames = vec![Frame { id: 1, name: "f".into(), path: Some("/p/a.py".into()), line: 4, ..Default::default() }];
        s.scopes = vec![Scope { name: "Locals".into(), reference: 7, expensive: false }];
        s.children.insert(7, vec![Var { name: "n".into(), value: "21".into(), ..Default::default() }, Var { name: "total".into(), value: "42".into(), ..Default::default() }, Var { name: "name".into(), value: "'total'".into(), ..Default::default() }]);
        let v = inline_values(&s, Path::new("/p/a.py"), 30, |l| lines.get(l).map(|x| x.to_string()));
        // Chaque variable une fois, sur la ligne la plus proche de l'arrêt.
        assert_eq!(v, vec![(4, "total: 42".to_string()), (2, "name: 'total'".to_string()), (1, "n: 21".to_string())]);
        assert!(inline_values(&s, Path::new("/p/b.py"), 30, |l| lines.get(l).map(|x| x.to_string())).is_empty());
        // PHP : le $ des noms.
        assert_eq!(identifiers("$x = $this->y + $z; // w"), vec!["x", "this", "z"]);
    }

    /// Un vrai adaptateur : s'arrêter sur un point d'arrêt et lire une variable.
    /// `TENET_DEBUG_ADAPTERS=<dossier>` : les adaptateurs dépaquetés (debugpy/, js-debug/,
    /// php-debug/, codelldb/), comme dans le dossier des outils de Tenet.
    fn real(ext: &str, code: &str, bp_line: usize, var: &str, want: &str) {
        let dir = std::env::temp_dir().join(format!("tenet-dbg-real-{ext}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = if ext == "rs" {
            std::fs::create_dir_all(dir.join("src")).unwrap();
            std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"prog\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n").unwrap();
            dir.join("src/main.rs")
        } else {
            dir.join(format!("prog.{ext}"))
        };
        std::fs::write(&file, code).unwrap();
        let ctx = egui::Context::default();
        let bps = vec![Breakpoint { path: file.clone(), line: bp_line, ..Default::default() }];
        let req = launch::Request { root: dir.clone(), file: Some(file.clone()), line: 0, text: code.into(), listen: false };
        let s = Session::start(&ctx, req, bps, vec![var.to_string()]);
        let wait = |cond: &dyn Fn(&State) -> bool| {
            let until = Instant::now() + Duration::from_secs(90);
            loop {
                let st = s.snapshot();
                if cond(&st) || Instant::now() > until {
                    return st;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let st = wait(&|st| st.paused() || st.ended());
        assert!(st.paused(), "pas d'arrêt : {:?}\n{:?}", st.status, st.console);
        let f = st.current_frame().unwrap_or_else(|| panic!("pas de cadre : {:?} {:?} {:?}", st.status, st.threads, st.console));
        assert_eq!((f.path.as_deref(), f.line), (Some(file.as_path()), bp_line), "{:?}", st.frames);
        let found = st.scopes.iter().flat_map(|sc| st.children.get(&sc.reference).into_iter().flatten()).find(|v| v.name.trim_start_matches('$') == var).map(|v| v.value.clone());
        assert_eq!(found.as_deref(), Some(want), "{:?}", st.children);
        // Les valeurs en ligne et la surveillance.
        let inline = inline_values(&st, &file, 30, |l| code.lines().nth(l).map(String::from));
        assert!(inline.iter().any(|(_, t)| t.contains(&format!("{var}: {want}"))), "{inline:?}");
        let st = wait(&|st| st.watches.first().is_some_and(|w| w.1.is_ok()));
        assert_eq!(st.watches[0].1.as_deref(), Ok(want));
        // Une ligne peut avoir plusieurs emplacements (macros en Rust) : continuer jusqu'au bout.
        let mut st = st;
        for _ in 0..5 {
            s.send(Order::Continue);
            std::thread::sleep(Duration::from_millis(200));
            st = wait(&|st| st.ended() || st.paused());
            if st.ended() {
                break;
            }
        }
        assert!(matches!(st.status, Status::Ended(None)), "{:?}", st.status);
        let out: String = st.console.iter().map(|l| l.1.as_str()).collect();
        assert!(out.contains("42"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore]
    fn dap_real_python_debugpy() {
        real("py", "def f(n):\n    total = n * 2\n    return total\n\nprint(f(21))\n", 2, "total", "42");
    }

    #[test]
    #[ignore]
    fn dap_real_node_js_debug() {
        real("js", "function f(n) {\n  const total = n * 2;\n  return total;\n}\nconsole.log(f(21));\n", 2, "total", "42");
    }

    #[test]
    #[ignore]
    fn dap_real_rust_codelldb() {
        real("rs", "fn f(n: i32) -> i32 {\n    let total = n * 2;\n    eprintln!(\"{}\", total);\n    total\n}\n\nfn main() {\n    println!(\"{}\", f(21));\n}\n", 2, "total", "42");
    }

    #[test]
    #[ignore]
    fn dap_real_php_xdebug() {
        let has = std::process::Command::new("php").arg("-m").output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.trim().eq_ignore_ascii_case("xdebug")));
        if !has {
            eprintln!("php avec Xdebug absent : test sauté");
            return;
        }
        real("php", "<?php\nfunction f($n) {\n    $total = $n * 2;\n    return $total;\n}\necho f(21), \"\\n\";\n", 3, "total", "42");
    }

    /// « Écouter les connexions Xdebug » : vscode-php-debug écoute bien sur le port demandé.
    #[test]
    #[ignore]
    fn dap_real_php_listen() {
        let dir = std::env::temp_dir().join(format!("tenet-dbg-listen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".tenet")).unwrap();
        let port = crate::debug::dap::free_port().unwrap();
        std::fs::write(dir.join(".tenet/debug.json"), format!("{{\"php\": {{\"local\": true, \"port\": {port}}}}}")).unwrap();
        let ctx = egui::Context::default();
        let s = Session::start(&ctx, launch::Request { root: dir.clone(), file: None, line: 0, text: String::new(), listen: true }, vec![], vec![]);
        let until = Instant::now() + Duration::from_secs(30);
        while !matches!(s.snapshot().status, Status::Running | Status::Ended(_) | Status::NeedTool(_)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        let st = s.snapshot();
        assert_eq!(st.status, Status::Running, "{:?}", st.console);
        assert!(st.listen);
        assert!(TcpStream::connect(("127.0.0.1", port)).is_ok(), "rien n'écoute sur {port}");
        s.send(Order::Stop);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

