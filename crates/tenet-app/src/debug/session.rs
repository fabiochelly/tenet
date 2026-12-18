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

/// Une expression évaluée hors de la console : survol de l'éditeur, fenêtre « Évaluer ».
#[derive(Clone, Debug, PartialEq)]
pub struct Eval {
    pub expr: String,
    /// La valeur (`name` : l'expression ; `reference` non nulle : dépliable), ou l'erreur.
    pub result: Result<Var, String>,
}

/// Où va le résultat d'une évaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Survol de l'éditeur (contexte DAP `hover` : sans effet de bord).
    Hover,
    /// Fenêtre « Évaluer l'expression » (contexte `repl` : instructions permises).
    Dialog,
}

/// Un filtre de points d'arrêt sur exception proposé par l'adaptateur
/// (`exceptionBreakpointFilters` : « raised », « uncaught »…).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExFilter {
    pub filter: String,
    pub label: String,
    pub description: String,
    pub on: bool,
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
    /// Survol de l'éditeur et fenêtre « Évaluer » : la dernière évaluation de chacun.
    pub hover: Option<Eval>,
    pub inspect: Option<Eval>,
    /// Points d'arrêt sur exception : les filtres de l'adaptateur, cochés ou non.
    pub exceptions: Vec<ExFilter>,
    /// L'adaptateur sait changer la valeur d'une variable (`setVariable`).
    pub can_set_variable: bool,
    /// « Exécuter jusqu'au curseur » : le point d'arrêt temporaire, jusqu'à l'arrêt suivant.
    pub run_to: Option<(PathBuf, usize)>,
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
            hover: None,
            inspect: None,
            exceptions: Vec::new(),
            can_set_variable: false,
            run_to: None,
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
    /// Exécuter jusqu'à cette ligne (comptée depuis 0) : point d'arrêt temporaire, puis
    /// continuer ; il est retiré à l'arrêt suivant, quel qu'il soit.
    RunToCursor(PathBuf, usize),
    /// Évaluer pour le survol ou la fenêtre « Évaluer ».
    Inspect(Slot, String),
    /// Changer la valeur d'une variable : (référence de son conteneur, nom, nouvelle valeur).
    SetVariable(i64, String, String),
    /// Les filtres d'exception cochés.
    Exceptions(Vec<String>),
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
    /// `exceptions` : les filtres d'exception choisis, par adaptateur (absent : ceux de
    /// l'adaptateur par défaut).
    pub fn start(ctx: &egui::Context, request: launch::Request, breakpoints: Vec<Breakpoint>, watches: Vec<String>, exceptions: ExChoice) -> Session {
        let state = Arc::new(Mutex::new(State { listen: request.listen, status: Status::Starting(t("Préparation…").into()), ..State::default() }));
        let (tx, rx) = channel();
        let w = Worker::new(ctx, state.clone(), tx.clone(), rx, breakpoints, watches, exceptions);
        let req = request.clone();
        std::thread::Builder::new().name("tenet-debug".into()).spawn(move || w.run(req)).ok();
        Session { tx, state, request }
    }

    /// Une session sur un adaptateur déjà là (tests : le faux adaptateur en mémoire), vu comme
    /// debugpy, lancé par un `launch` vide.
    #[cfg(test)]
    pub fn with_adapter(ctx: &egui::Context, reader: Box<dyn std::io::Read + Send>, writer: Box<dyn std::io::Write + Send>, breakpoints: Vec<Breakpoint>, watches: Vec<String>, exceptions: ExChoice) -> Session {
        let state = Arc::new(Mutex::new(State { status: Status::Starting(String::new()), adapter: Some(Adapter::Debugpy), ..State::default() }));
        let (tx, rx) = channel();
        let mut w = Worker::new(ctx, state.clone(), tx.clone(), rx, breakpoints, watches, exceptions);
        std::thread::spawn(move || {
            let t2 = w.tx.clone();
            let client = Client::new(reader, writer, move |i| {
                let _ = t2.send(Msg::Dap(0, i));
            });
            w.conns.push(Conn { client: Arc::new(client), caps: Value::Null, initialized: false, terminated: false });
            w.adapter = Some(Adapter::Debugpy);
            match w.handshake(0, Adapter::Debugpy, "launch", json!({})) {
                Ok(()) => {
                    if !w.ended && !w.state.lock().is_ok_and(|s| s.paused()) {
                        w.status(Status::Running);
                    }
                    w.event_loop();
                }
                Err(e) => w.status(Status::Ended(Some(e))),
            }
            w.shutdown();
        });
        Session { tx, state, request: launch::Request { root: PathBuf::new(), file: None, line: 0, text: String::new(), listen: false } }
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

/// Filtres d'exception choisis, par adaptateur (`Adapter::id`).
pub type ExChoice = std::collections::BTreeMap<String, Vec<String>>;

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
    adapter: Option<Adapter>,
    /// Filtres d'exception choisis (par adaptateur) ; ceux de cette session une fois connue.
    ex_choice: ExChoice,
    /// « Exécuter jusqu'au curseur » en cours : la ligne du point d'arrêt temporaire.
    run_to: Option<(PathBuf, usize)>,
    /// Le point temporaire pas encore posé chez le débogueur (php-debug répond à
    /// setBreakpoints avant de l'avoir envoyé à Xdebug) : son id, attendu avant de reprendre.
    run_to_wait: Option<i64>,
}

const SHORT: Duration = Duration::from_secs(10);

impl Worker {
    fn new(ctx: &egui::Context, state: Arc<Mutex<State>>, tx: Sender<Msg>, rx: Receiver<Msg>, breakpoints: Vec<Breakpoint>, watches: Vec<String>, ex_choice: ExChoice) -> Worker {
        Worker {
            ctx: ctx.clone(),
            state,
            tx,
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
            adapter: None,
            ex_choice,
            run_to: None,
            run_to_wait: None,
        }
    }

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
        self.adapter = Some(adapter);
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
                let mut reason = body.get("reason").and_then(Value::as_str).unwrap_or("").to_string();
                let description = body.get("text").or_else(|| body.get("description")).and_then(Value::as_str).unwrap_or("").to_string();
                let can_set = self.conns.get(i).is_some_and(|c| c.caps.get("supportsSetVariable").and_then(Value::as_bool).unwrap_or(false));
                self.with(|s| {
                    s.thread = thread.or(s.thread);
                    s.can_set_variable = can_set;
                });
                // La pile d'abord : l'interface voit la pause avec ses cadres et ses variables.
                self.refresh_stack();
                // « Exécuter jusqu'au curseur » : le point d'arrêt temporaire s'en va, quel que
                // soit l'arrêt (un autre point d'arrêt, une exception, une pause).
                if let Some((path, line)) = self.run_to.take() {
                    let here = self.state.lock().ok().and_then(|s| s.current_frame().map(|f| (f.path.clone(), f.line)));
                    if here == Some((Some(path.clone()), line)) && reason == "breakpoint" && !self.breakpoints.iter().any(|b| b.path == path && b.line == line && !b.disabled) {
                        reason = "cursor".into();
                    }
                    self.with(|s| s.run_to = None);
                    self.resend_breakpoints(&path);
                }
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
                if self.run_to_wait.is_some() && body.pointer("/breakpoint/id").and_then(Value::as_i64) == self.run_to_wait {
                    self.run_to_wait = None;
                }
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
            s.hover = None;
            s.inspect = None;
        });
    }

    /// Les points d'arrêt d'un fichier, renvoyés à toutes les connexions prêtes.
    fn resend_breakpoints(&mut self, path: &Path) {
        for i in 0..self.conns.len() {
            if self.conns[i].initialized && !self.conns[i].terminated {
                self.set_breakpoints(i, path);
            }
        }
    }

    /// Les filtres d'exception cochés de cette session : le choix de l'utilisateur pour cet
    /// adaptateur s'il y en a un, sinon ceux que l'adaptateur active par défaut.
    fn exception_filters(&self, caps: &Value) -> Option<Vec<ExFilter>> {
        let filters = caps.get("exceptionBreakpointFilters").and_then(Value::as_array)?;
        let choice = self.adapter.and_then(|a| self.ex_choice.get(a.id()));
        Some(
            filters
                .iter()
                .filter_map(|f| {
                    let filter = f.get("filter").and_then(Value::as_str)?.to_string();
                    let on = match choice {
                        Some(c) => c.contains(&filter),
                        None => f.get("default").and_then(Value::as_bool).unwrap_or(false),
                    };
                    Some(ExFilter { label: f.get("label").and_then(Value::as_str).unwrap_or(&filter).to_string(), description: f.get("description").and_then(Value::as_str).unwrap_or("").to_string(), filter, on })
                })
                .collect(),
        )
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
        // Les filtres choisis, sinon ceux actifs par défaut (debugpy : exceptions non attrapées).
        // Envoyé même vide quand l'adaptateur annonce des filtres.
        if let Some(filters) = self.exception_filters(&caps) {
            let on: Vec<&str> = filters.iter().filter(|f| f.on).map(|f| f.filter.as_str()).collect();
            let _ = c.request("setExceptionBreakpoints", json!({ "filters": on }), SHORT);
            // js-debug : la coquille et la fille annoncent les mêmes ; la première liste suffit.
            self.with(|s| {
                if s.exceptions.is_empty() {
                    s.exceptions = filters;
                }
            });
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
        let mut bps = bps;
        let mut lines: Vec<usize> = list.iter().map(|b| b.line).collect();
        // « Exécuter jusqu'au curseur » : un point d'arrêt de plus, sauf s'il y en a déjà un.
        let temp = self.run_to.as_ref().filter(|(p, l)| p == path && !lines.contains(l)).map(|r| r.1);
        if let Some(l) = temp {
            bps.push(json!({ "line": l + 1 }));
            lines.push(l);
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let r = c.request("setBreakpoints", json!({ "source": { "path": path, "name": name }, "breakpoints": bps, "sourceModified": false }), SHORT);
        self.sent.insert(path.to_path_buf());
        let Ok(body) = r else { return };
        let answers = body.get("breakpoints").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut rejected = Vec::new();
        for (k, a) in answers.iter().enumerate() {
            let Some(&line) = lines.get(k) else { break };
            if temp == Some(line) {
                // Pas encore vérifié, sans refus : l'adaptateur le pose plus tard (événement).
                if a.get("verified").and_then(Value::as_bool) == Some(false) && a.get("message").and_then(Value::as_str).is_none_or(str::is_empty) {
                    self.run_to_wait = a.get("id").and_then(Value::as_i64);
                }
                // Le point temporaire n'a pas de pastille : un refus va dans la console.
                if a.get("verified").and_then(Value::as_bool) == Some(false)
                    && let Some(m) = a.get("message").and_then(Value::as_str).filter(|m| !m.is_empty())
                {
                    self.log(LineKind::Error, &tr!("Exécuter jusqu'au curseur, ligne {} : {}", line + 1, m));
                }
                continue;
            }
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
                self.resend_breakpoints(&path);
            }
            Order::RunToCursor(path, line) => {
                // Un autre « jusqu'au curseur » en cours : il est remplacé.
                if let Some((old, _)) = self.run_to.take()
                    && old != path
                {
                    self.resend_breakpoints(&old);
                }
                self.run_to = Some((path.clone(), line));
                self.with(|s| s.run_to = Some((path.clone(), line)));
                self.run_to_wait = None;
                self.resend_breakpoints(&path);
                // Le point temporaire posé avant de reprendre (sinon la reprise passe devant).
                if self.run_to_wait.is_some() {
                    let _ = self.pump(Duration::from_millis(1500), |s| s.run_to_wait.is_none().then_some(()));
                    self.run_to_wait = None;
                }
                let paused = self.state.lock().is_ok_and(|s| s.paused());
                if paused
                    && let Some(c) = c
                    && let Some(thread) = self.thread()
                {
                    self.running();
                    let _ = c.send("continue", json!({ "threadId": thread }));
                }
            }
            Order::Inspect(slot, expr) => {
                let Some(c) = c else { return };
                let frame = self.state.lock().ok().and_then(|s| s.current_frame().map(|f| f.id));
                if frame.is_none() {
                    return;
                }
                let context = match slot {
                    Slot::Hover => "hover",
                    Slot::Dialog => "repl",
                };
                let result = evaluate_var(&c, &expr, frame, context);
                // Une valeur dépliable : son premier niveau tout de suite (l'arbre s'ouvre déplié).
                let kids = result.as_ref().ok().filter(|v| v.reference != 0).map(|v| (v.reference, variables(&c, v.reference)));
                let e = Eval { expr, result };
                self.with(|s| {
                    if let Some((r, vars)) = kids {
                        s.children.insert(r, vars);
                    }
                    match slot {
                        Slot::Hover => s.hover = Some(e),
                        Slot::Dialog => s.inspect = Some(e),
                    }
                });
            }
            Order::SetVariable(parent, name, value) => {
                let Some(c) = c else { return };
                match c.request("setVariable", json!({ "variablesReference": parent, "name": name, "value": value }), SHORT) {
                    Ok(_) => {
                        // Le conteneur relu (les valeurs liées changent avec), puis la surveillance.
                        let vars = variables(&c, parent);
                        self.with(|s| {
                            s.children.insert(parent, vars);
                        });
                        self.eval_watches();
                    }
                    Err(e) => self.log(LineKind::Error, &tr!("{} : {}", name, e)),
                }
            }
            Order::Exceptions(list) => {
                if let Some(a) = self.adapter {
                    self.ex_choice.insert(a.id().to_string(), list.clone());
                }
                self.with(|s| {
                    for f in &mut s.exceptions {
                        f.on = list.contains(&f.filter);
                    }
                });
                for i in 0..self.conns.len() {
                    let conn = &self.conns[i];
                    if !conn.initialized || conn.terminated {
                        continue;
                    }
                    let Some(filters) = self.exception_filters(&conn.caps) else { continue };
                    let on: Vec<&str> = filters.iter().filter(|f| f.on).map(|f| f.filter.as_str()).collect();
                    let _ = conn.client.request("setExceptionBreakpoints", json!({ "filters": on }), SHORT);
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
    evaluate_var(c, expr, frame, context).map(|v| (v.value, v.reference))
}

/// Évalue : la valeur, son type et sa référence (non nulle : des enfants).
fn evaluate_var(c: &Client, expr: &str, frame: Option<i64>, context: &str) -> Result<Var, String> {
    let mut args = json!({ "expression": expr, "context": context });
    if let Some(f) = frame {
        args["frameId"] = json!(f);
    }
    let b = c.request("evaluate", args, SHORT)?;
    Ok(Var {
        name: expr.to_string(),
        value: clip(b.get("result").and_then(Value::as_str).unwrap_or(""), 4000),
        ty: b.get("type").and_then(Value::as_str).unwrap_or("").to_string(),
        reference: b.get("variablesReference").and_then(Value::as_i64).unwrap_or(0),
    })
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
pub mod tests {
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

    /// Le faux adaptateur des tests : un programme de 10 lignes dans /p/prog.py, qui s'arrête
    /// aux points d'arrêt reçus (dans l'ordre des lignes), avec x, obj (dépliable) et lst.
    #[derive(Default)]
    pub struct Fake {
        /// Lignes (comptées depuis 1) des points d'arrêt reçus.
        bps: Vec<u64>,
        line: u64,
        x: String,
        /// Toutes les requêtes reçues.
        log: Vec<Value>,
    }

    fn fake_session(exceptions: ExChoice, bps: Vec<usize>, watches: Vec<String>) -> (Session, Arc<Mutex<Fake>>) {
        fake_session_on(Path::new("/p/prog.py"), exceptions, bps, watches)
    }

    /// Le faux adaptateur, pour le programme `path` (banc de l'application).
    pub fn fake_session_on(path: &Path, exceptions: ExChoice, bps: Vec<usize>, watches: Vec<String>) -> (Session, Arc<Mutex<Fake>>) {
        let src = path.to_path_buf();
        use super::super::dap::tests::{fake_adapter, ok};
        let fake = Arc::new(Mutex::new(Fake { x: "1".into(), ..Default::default() }));
        let f = fake.clone();
        let (r, w) = fake_adapter(move |req, send| {
            let mut st = f.lock().unwrap();
            st.log.push(req.clone());
            let args = &req["arguments"];
            let stop = |st: &mut Fake, send: &mut dyn FnMut(Value)| {
                let next = st.bps.iter().copied().filter(|&l| l > st.line).min();
                match next {
                    Some(l) => {
                        st.line = l;
                        send(json!({"type": "event", "event": "stopped", "body": {"reason": "breakpoint", "threadId": 1}}));
                    }
                    None => send(json!({"type": "event", "event": "terminated"})),
                }
            };
            match req["command"].as_str().unwrap_or("") {
                "initialize" => {
                    send(ok(req, json!({
                        "supportsConfigurationDoneRequest": true,
                        "supportsSetVariable": true,
                        "exceptionBreakpointFilters": [
                            {"filter": "raised", "label": "Raised Exceptions", "default": false},
                            {"filter": "uncaught", "label": "Uncaught Exceptions", "default": true, "description": "non attrapées"}
                        ]
                    })));
                    send(json!({"type": "event", "event": "initialized"}));
                }
                "launch" => {}
                "setBreakpoints" => {
                    st.bps = args["breakpoints"].as_array().unwrap().iter().map(|b| b["line"].as_u64().unwrap()).collect();
                    let answers: Vec<Value> = st.bps.iter().enumerate().map(|(k, l)| json!({"id": k + 1, "verified": true, "line": l})).collect();
                    send(ok(req, json!({"breakpoints": answers})));
                }
                "configurationDone" => {
                    send(ok(req, Value::Null));
                    send(ok(&json!({"seq": 2, "command": "launch"}), Value::Null));
                    stop(&mut st, send);
                }
                "threads" => send(ok(req, json!({"threads": [{"id": 1, "name": "main"}]}))),
                "stackTrace" => send(ok(req, json!({"stackFrames": [{"id": 7, "name": "f", "line": st.line, "column": 1, "source": {"path": src}}]}))),
                "scopes" => send(ok(req, json!({"scopes": [{"name": "Locals", "variablesReference": 10}]}))),
                "variables" => {
                    let vars = match args["variablesReference"].as_i64() {
                        Some(10) => json!([{"name": "x", "value": st.x, "type": "int"}, {"name": "obj", "value": "Obj()", "type": "Obj", "variablesReference": 11}]),
                        Some(11) => json!([{"name": "a", "value": "1"}]),
                        Some(12) => json!([{"name": "0", "value": "'u'"}, {"name": "1", "value": "'v'"}]),
                        _ => json!([]),
                    };
                    send(ok(req, json!({"variables": vars})));
                }
                "evaluate" => {
                    let body = match args["expression"].as_str().unwrap_or("") {
                        "x" => Some(json!({"result": st.x, "type": "int", "variablesReference": 0})),
                        "obj" => Some(json!({"result": "Obj()", "type": "Obj", "variablesReference": 11})),
                        "lst" => Some(json!({"result": "['u', 'v']", "type": "list", "variablesReference": 12})),
                        _ => None,
                    };
                    match body {
                        Some(b) => send(ok(req, b)),
                        None => send(json!({"type": "response", "request_seq": req["seq"], "command": "evaluate", "success": false, "body": {"error": {"format": "nom inconnu"}}})),
                    }
                }
                "setVariable" => {
                    if args["name"] == "x" && args["variablesReference"] == 10 {
                        st.x = args["value"].as_str().unwrap_or("").to_string();
                        send(ok(req, json!({"value": st.x})));
                    } else {
                        send(json!({"type": "response", "request_seq": req["seq"], "command": "setVariable", "success": false, "message": "lecture seule"}));
                    }
                }
                "continue" => {
                    send(ok(req, json!({"allThreadsContinued": true})));
                    stop(&mut st, send);
                }
                _ => send(ok(req, Value::Null)),
            }
        });
        let ctx = egui::Context::default();
        let bps = bps.into_iter().map(|l| Breakpoint { path: path.to_path_buf(), line: l, ..Default::default() }).collect();
        (Session::with_adapter(&ctx, r, w, bps, watches, exceptions), fake)
    }

    fn wait_for(s: &Session, what: &str, cond: impl Fn(&State) -> bool) -> State {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let st = s.snapshot();
            if cond(&st) {
                return st;
            }
            assert!(Instant::now() < until, "{what} : {:?}\n{:?}", st.status, st.console);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Les requêtes d'un nom reçues par le faux adaptateur.
    fn sent(fake: &Arc<Mutex<Fake>>, command: &str) -> Vec<Value> {
        fake.lock().unwrap().log.iter().filter(|r| r["command"] == command).map(|r| r["arguments"].clone()).collect()
    }

    #[test]
    fn run_to_cursor_sets_a_temporary_breakpoint_removed_at_the_next_stop() {
        let (s, fake) = fake_session(ExChoice::new(), vec![2], vec![]);
        let st = wait_for(&s, "arrêt au point d'arrêt", |st| st.paused());
        assert_eq!(st.current_frame().map(|f| f.line), Some(2));
        s.send(Order::RunToCursor("/p/prog.py".into(), 6));
        let st = wait_for(&s, "arrêt au curseur", |st| st.paused() && st.current_frame().is_some_and(|f| f.line == 6));
        assert_eq!(st.status, Status::Paused { reason: "cursor".into(), description: String::new() });
        // Le point temporaire est parti avec le point d'arrêt de l'utilisateur, puis retiré.
        let st = wait_for(&s, "point retiré", |st| st.run_to.is_none());
        assert!(st.paused());
        let lines: Vec<Vec<u64>> = sent(&fake, "setBreakpoints").iter().map(|a| a["breakpoints"].as_array().unwrap().iter().map(|b| b["line"].as_u64().unwrap()).collect()).collect();
        assert_eq!(lines, vec![vec![3], vec![3, 7], vec![3]]);
        assert_eq!(sent(&fake, "continue").len(), 1);
        // Pendant une pause sur un autre arrêt : le point temporaire est retiré aussi.
        s.send(Order::RunToCursor("/p/prog.py".into(), 9));
        let _ = wait_for(&s, "arrêt suivant", |st| st.paused() && st.current_frame().is_some_and(|f| f.line == 9));
        s.send(Order::Continue);
        let st = wait_for(&s, "fin", |st| st.ended());
        assert_eq!(st.status, Status::Ended(None));
    }

    #[test]
    fn hover_and_dialog_evaluations_with_their_tree() {
        let (s, fake) = fake_session(ExChoice::new(), vec![2], vec![]);
        wait_for(&s, "arrêt", |st| st.paused());
        s.send(Order::Inspect(Slot::Hover, "obj".into()));
        let st = wait_for(&s, "survol", |st| st.hover.is_some());
        let v = st.hover.as_ref().unwrap().result.clone().unwrap();
        assert_eq!((v.name.as_str(), v.value.as_str(), v.ty.as_str(), v.reference), ("obj", "Obj()", "Obj", 11));
        // Le premier niveau de l'arbre est déjà là.
        assert_eq!(st.children.get(&11).map(|c| c[0].name.as_str()), Some("a"));
        s.send(Order::Inspect(Slot::Dialog, "lst".into()));
        let st = wait_for(&s, "fenêtre", |st| st.inspect.is_some());
        assert_eq!(st.inspect.as_ref().unwrap().result.as_ref().unwrap().reference, 12);
        assert_eq!(st.children.get(&12).map(Vec::len), Some(2));
        s.send(Order::Inspect(Slot::Dialog, "nope".into()));
        let st = wait_for(&s, "erreur", |st| st.inspect.as_ref().is_some_and(|e| e.expr == "nope"));
        assert_eq!(st.inspect.unwrap().result, Err("nom inconnu".into()));
        let ctxs: Vec<String> = sent(&fake, "evaluate").iter().map(|a| a["context"].as_str().unwrap().to_string()).collect();
        assert_eq!(ctxs, ["hover", "repl", "repl"]);
        assert!(sent(&fake, "evaluate").iter().all(|a| a["frameId"] == 7));
        // Reprendre efface les évaluations (les références ne valent plus).
        s.send(Order::Continue);
        let st = wait_for(&s, "fin", |st| st.ended());
        assert!(st.hover.is_none() && st.inspect.is_none());
    }

    #[test]
    fn set_variable_updates_the_panel_and_the_watches() {
        let (s, fake) = fake_session(ExChoice::new(), vec![2], vec!["x".into()]);
        let st = wait_for(&s, "arrêt", |st| st.paused() && st.watches.first().is_some_and(|w| w.1.is_ok()));
        assert!(st.can_set_variable);
        assert_eq!(st.watches[0].1.as_deref(), Ok("1"));
        s.send(Order::SetVariable(10, "x".into(), "41 + 1".into()));
        // Le conteneur relu, puis la surveillance réévaluée : deux mises à jour de l'état, un
        // instantané pris entre les deux (machine chargée) voyait encore l'ancienne valeur
        // surveillée. Les deux sont attendues.
        let st = wait_for(&s, "nouvelle valeur", |st| st.children.get(&10).is_some_and(|v| v[0].value == "41 + 1") && st.watches.first().is_some_and(|w| w.1.as_deref() == Ok("41 + 1")));
        assert_eq!(st.watches[0].1.as_deref(), Ok("41 + 1"));
        assert_eq!(sent(&fake, "setVariable")[0], json!({"variablesReference": 10, "name": "x", "value": "41 + 1"}));
        // Un refus va dans la console.
        s.send(Order::SetVariable(11, "a".into(), "2".into()));
        let st = wait_for(&s, "refus", |st| st.console.iter().any(|l| l.0 == LineKind::Error));
        assert!(st.console.iter().any(|l| l.1.contains("lecture seule")), "{:?}", st.console);
    }

    #[test]
    fn exception_filters_follow_the_adapter_and_the_choice() {
        // Par défaut : ceux de l'adaptateur.
        let (s, fake) = fake_session(ExChoice::new(), vec![2], vec![]);
        let st = wait_for(&s, "arrêt", |st| st.paused());
        assert_eq!(st.exceptions.iter().map(|f| (f.filter.as_str(), f.on)).collect::<Vec<_>>(), [("raised", false), ("uncaught", true)]);
        assert_eq!(st.exceptions[1].description, "non attrapées");
        assert_eq!(sent(&fake, "setExceptionBreakpoints"), [json!({"filters": ["uncaught"]})]);
        s.send(Order::Exceptions(vec!["raised".into()]));
        let st = wait_for(&s, "coché", |st| st.exceptions[0].on);
        assert!(!st.exceptions[1].on);
        wait_for(&s, "envoyé", |_| sent(&fake, "setExceptionBreakpoints").len() == 2);
        assert_eq!(sent(&fake, "setExceptionBreakpoints")[1], json!({"filters": ["raised"]}));
        drop(s);
        // Le choix retenu pour debugpy part dès la poignée de main.
        let mut choice = ExChoice::new();
        choice.insert("debugpy".into(), vec!["raised".into(), "uncaught".into()]);
        let (s, fake) = fake_session(choice, vec![2], vec![]);
        let st = wait_for(&s, "arrêt", |st| st.paused());
        assert!(st.exceptions.iter().all(|f| f.on));
        assert_eq!(sent(&fake, "setExceptionBreakpoints"), [json!({"filters": ["raised", "uncaught"]})]);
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
        let s = Session::start(&ctx, req, bps, vec![var.to_string()], ExChoice::new());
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

    /// debugpy : exécuter jusqu'au curseur, puis évaluer au survol et dans la fenêtre.
    #[test]
    #[ignore]
    fn dap_real_python_run_to_cursor_and_evaluate() {
        let dir = std::env::temp_dir().join(format!("tenet-dbg-cursor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("prog.py");
        let code = "def f(n):\n    total = n * 2\n    items = [total, n]\n    return total\n\nprint(f(21))\n";
        std::fs::write(&file, code).unwrap();
        let ctx = egui::Context::default();
        let bps = vec![Breakpoint { path: file.clone(), line: 1, ..Default::default() }];
        let req = launch::Request { root: dir.clone(), file: Some(file.clone()), line: 0, text: code.into(), listen: false };
        let s = Session::start(&ctx, req, bps, vec![], ExChoice::new());
        let wait = |what: &str, cond: &dyn Fn(&State) -> bool| {
            let until = Instant::now() + Duration::from_secs(90);
            loop {
                let st = s.snapshot();
                if cond(&st) {
                    return st;
                }
                assert!(Instant::now() < until && !st.ended(), "{what} : {:?}\n{:?}", st.status, st.console);
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let st = wait("arrêt", &|st| st.paused());
        assert_eq!(st.current_frame().map(|f| f.line), Some(1));
        assert!(st.exceptions.iter().any(|f| f.filter == "uncaught" && f.on), "{:?}", st.exceptions);
        s.send(Order::RunToCursor(file.clone(), 3));
        let st = wait("curseur", &|st| st.paused() && st.current_frame().is_some_and(|f| f.line == 3) && st.run_to.is_none());
        assert_eq!(st.status, Status::Paused { reason: "cursor".into(), description: String::new() });
        s.send(Order::Inspect(Slot::Hover, "items".into()));
        let st = wait("survol", &|st| st.hover.is_some());
        let v = st.hover.clone().unwrap().result.unwrap();
        assert_eq!(v.value, "[42, 21]");
        assert!(v.reference != 0);
        assert!(st.children.get(&v.reference).is_some_and(|c| c.iter().any(|x| x.value == "42")), "{:?}", st.children.get(&v.reference));
        s.send(Order::Inspect(Slot::Dialog, "total + 1".into()));
        let st = wait("fenêtre", &|st| st.inspect.is_some());
        assert_eq!(st.inspect.unwrap().result.map(|v| v.value), Ok("43".to_string()));
        // La valeur modifiée vaut pour la suite du programme.
        if st.can_set_variable {
            let locals = st.scopes.first().map(|sc| sc.reference).unwrap();
            s.send(Order::SetVariable(locals, "total".into(), "100".into()));
            wait("setVariable", &|st| st.children.get(&locals).is_some_and(|c| c.iter().any(|v| v.name == "total" && v.value == "100")));
        }
        s.send(Order::Continue);
        let until = Instant::now() + Duration::from_secs(30);
        while !s.snapshot().ended() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        let st = s.snapshot();
        let out: String = st.console.iter().map(|l| l.1.as_str()).collect();
        assert!(out.contains("100"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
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
        let s = Session::start(&ctx, launch::Request { root: dir.clone(), file: None, line: 0, text: String::new(), listen: true }, vec![], vec![], ExChoice::new());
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

