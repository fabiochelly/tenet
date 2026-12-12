//! Client du Debug Adapter Protocol (DAP), indépendant de l'interface : messages JSON précédés
//! d'un en-tête `Content-Length`, sur les flux d'un processus (stdio) ou une connexion TCP.
//!
//! Un fil lit les messages de l'adaptateur : les réponses vont à la requête qui les attend
//! (par leur `request_seq`), les événements et les requêtes inverses (`runInTerminal`,
//! `startDebugging`) au rappel donné à la création. Envoyer une requête ne bloque pas :
//! [`Client::send`] rend une [`Pending`] qu'on attend plus tard (debugpy ne répond au `launch`
//! qu'après `configurationDone`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Ce que l'adaptateur envoie de lui-même.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    /// Un événement : `stopped`, `output`, `initialized`, `terminated`…
    Event { event: String, body: Value },
    /// Une requête inverse (`runInTerminal`, `startDebugging`) : y répondre par
    /// [`Client::respond`].
    Request { seq: i64, command: String, arguments: Value },
    /// La connexion est fermée (fin du processus, erreur de lecture).
    Closed(String),
}

/// La réponse à une requête.
#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub success: bool,
    pub message: String,
    pub body: Value,
}

impl Response {
    pub fn into_result(self, command: &str) -> Result<Value, String> {
        if self.success {
            Ok(self.body)
        } else {
            // Le message humain de l'adaptateur (`body.error.format`) vaut mieux que « failed ».
            let detail = self.body.pointer("/error/format").and_then(Value::as_str).map(String::from);
            Err(detail.filter(|d| !d.is_empty()).unwrap_or(if self.message.is_empty() { format!("{command} : échec") } else { self.message }))
        }
    }
}

/// Une réponse attendue.
pub struct Pending {
    command: String,
    rx: Receiver<Response>,
}

impl Pending {
    pub fn wait(self, timeout: Duration) -> Result<Value, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(r) => r.into_result(&self.command),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(crate::i18n::tr!("l'adaptateur ne répond pas à « {} »", self.command)),
            Err(_) => Err(crate::i18n::tr!("l'adaptateur s'est arrêté pendant « {} »", self.command)),
        }
    }

    /// La réponse, si elle est arrivée.
    pub fn try_get(&self) -> Option<Result<Value, String>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r.into_result(&self.command)),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err(crate::i18n::tr!("l'adaptateur s'est arrêté pendant « {} »", self.command))),
        }
    }
}

/// Écrit un message avec son en-tête.
pub fn encode(v: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(v).unwrap_or_default();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend(body);
    out
}

/// Lit un message : les en-têtes (seul `Content-Length` compte), une ligne vide, le corps.
/// `Ok(None)` : fin du flux.
pub fn read_message(r: &mut impl BufRead) -> std::io::Result<Option<Value>> {
    let mut len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let l = line.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            if len.is_some() {
                break;
            }
            // Lignes vides avant l'en-tête : ignorées.
            continue;
        }
        if let Some((k, v)) = l.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse().ok();
        }
    }
    let n = len.unwrap_or(0);
    if n > 256 * 1024 * 1024 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "message DAP trop long"));
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf)?;
    serde_json::from_slice(&buf).map(Some).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

type Waiters = Arc<Mutex<HashMap<i64, (String, Sender<Response>)>>>;

/// Une connexion à un adaptateur.
pub struct Client {
    writer: Mutex<Box<dyn Write + Send>>,
    seq: AtomicI64,
    waiters: Waiters,
    alive: Arc<AtomicBool>,
    /// Le processus de l'adaptateur, s'il a été lancé par ce client.
    child: Mutex<Option<Child>>,
    /// Les dernières lignes de sa sortie d'erreur (messages des échecs).
    stderr: Arc<Mutex<String>>,
    /// TCP : de quoi couper la lecture à la fermeture.
    socket: Option<TcpStream>,
}

impl Client {
    /// Sur deux flux quelconques (tests : flux en mémoire).
    pub fn new(reader: Box<dyn Read + Send>, writer: Box<dyn Write + Send>, on: impl Fn(Incoming) + Send + 'static) -> Client {
        let waiters: Waiters = Arc::default();
        let alive = Arc::new(AtomicBool::new(true));
        let (w, a) = (waiters.clone(), alive.clone());
        std::thread::Builder::new()
            .name("dap-lecture".into())
            .spawn(move || {
                let mut r = BufReader::new(reader);
                let why = loop {
                    match read_message(&mut r) {
                        Ok(Some(msg)) => dispatch(msg, &w, &on),
                        Ok(None) => break String::new(),
                        Err(e) => break e.to_string(),
                    }
                };
                a.store(false, Ordering::Relaxed);
                // Les requêtes en attente échouent tout de suite (leurs Sender sont lâchés).
                w.lock().map(|mut m| m.clear()).ok();
                on(Incoming::Closed(why));
            })
            .ok();
        Client { writer: Mutex::new(writer), seq: AtomicI64::new(1), waiters, alive, child: Mutex::new(None), stderr: Arc::default(), socket: None }
    }

    /// Lance l'adaptateur et lui parle sur ses entrée et sortie standard.
    pub fn spawn(mut cmd: Command, on: impl Fn(Incoming) + Send + 'static) -> std::io::Result<Client> {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        crate::platform::tie_to_parent(&mut cmd);
        let mut child = cmd.spawn()?;
        crate::platform::adopt(&child);
        let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("stdout"))?;
        let stderr = child.stderr.take();
        let mut c = Client::new(Box::new(stdout), Box::new(stdin), on);
        if let Some(e) = stderr {
            c.stderr = collect_stderr(e);
        }
        *c.child.lock().unwrap() = Some(child);
        Ok(c)
    }

    /// Lance l'adaptateur (serveur TCP), puis s'y connecte : il lui faut le temps d'ouvrir son
    /// port, on réessaie jusqu'à `timeout`.
    pub fn spawn_tcp(mut cmd: Command, addr: SocketAddr, timeout: Duration, on: impl Fn(Incoming) + Send + 'static) -> std::io::Result<Client> {
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        crate::platform::tie_to_parent(&mut cmd);
        let mut child = cmd.spawn()?;
        crate::platform::adopt(&child);
        let stderr = child.stderr.take().map(collect_stderr).unwrap_or_default();
        let started = Instant::now();
        loop {
            match TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
                Ok(s) => {
                    let mut c = Client::tcp(s, on)?;
                    c.stderr = stderr;
                    *c.child.lock().unwrap() = Some(child);
                    return Ok(c);
                }
                Err(e) => {
                    if let Ok(Some(status)) = child.try_wait() {
                        std::thread::sleep(Duration::from_millis(50));
                        let err = stderr.lock().map(|s| s.clone()).unwrap_or_default();
                        return Err(std::io::Error::other(if err.trim().is_empty() { format!("adaptateur arrêté ({status})") } else { err.trim().to_string() }));
                    }
                    if started.elapsed() > timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(e);
                    }
                    std::thread::sleep(Duration::from_millis(60));
                }
            }
        }
    }

    /// Sur une connexion TCP déjà ouverte (session fille de js-debug).
    pub fn tcp(stream: TcpStream, on: impl Fn(Incoming) + Send + 'static) -> std::io::Result<Client> {
        stream.set_nodelay(true).ok();
        let reader = stream.try_clone()?;
        let writer = stream.try_clone()?;
        let mut c = Client::new(Box::new(reader), Box::new(writer), on);
        c.socket = Some(stream);
        Ok(c)
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// Les dernières lignes d'erreur de l'adaptateur.
    pub fn stderr_tail(&self) -> String {
        self.stderr.lock().map(|s| s.trim().to_string()).unwrap_or_default()
    }

    fn write(&self, v: &Value) -> Result<(), String> {
        let bytes = encode(v);
        let mut w = self.writer.lock().map_err(|_| "dap".to_string())?;
        w.write_all(&bytes).and_then(|()| w.flush()).map_err(|e| e.to_string())
    }

    /// Envoie une requête ; la réponse s'attend par [`Pending::wait`].
    pub fn send(&self, command: &str, arguments: Value) -> Pending {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        let pending = Pending { command: command.to_string(), rx };
        if !self.alive() {
            return pending;
        }
        if let Ok(mut w) = self.waiters.lock() {
            w.insert(seq, (command.to_string(), tx));
        }
        let mut msg = json!({ "seq": seq, "type": "request", "command": command });
        if !arguments.is_null() {
            msg["arguments"] = arguments;
        }
        if self.write(&msg).is_err()
            && let Ok(mut w) = self.waiters.lock()
        {
            w.remove(&seq);
        }
        pending
    }

    /// Envoie et attend la réponse.
    pub fn request(&self, command: &str, arguments: Value, timeout: Duration) -> Result<Value, String> {
        self.send(command, arguments).wait(timeout)
    }

    /// Répond à une requête inverse.
    pub fn respond(&self, request_seq: i64, command: &str, success: bool, body: Value) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let mut msg = json!({ "seq": seq, "type": "response", "request_seq": request_seq, "command": command, "success": success });
        if !body.is_null() {
            msg["body"] = body;
        }
        let _ = self.write(&msg);
    }

    /// Ferme la connexion et arrête le processus de l'adaptateur (le nôtre seulement).
    pub fn close(&self) {
        if let Some(s) = &self.socket {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        if let Ok(mut c) = self.child.lock()
            && let Some(mut child) = c.take()
        {
            // Un instant pour s'arrêter de lui-même après `disconnect`.
            let until = Instant::now() + Duration::from_millis(800);
            while Instant::now() < until {
                if let Ok(Some(_)) = child.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if let Some(s) = &self.socket {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        if let Ok(mut c) = self.child.lock()
            && let Some(mut child) = c.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn dispatch(msg: Value, waiters: &Waiters, on: &impl Fn(Incoming)) {
    match msg.get("type").and_then(Value::as_str) {
        Some("response") => {
            let seq = msg.get("request_seq").and_then(Value::as_i64).unwrap_or(-1);
            let waiter = waiters.lock().ok().and_then(|mut w| w.remove(&seq));
            if let Some((_, tx)) = waiter {
                let _ = tx.send(Response {
                    success: msg.get("success").and_then(Value::as_bool).unwrap_or(false),
                    message: msg.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
                    body: msg.get("body").cloned().unwrap_or(Value::Null),
                });
            }
        }
        Some("event") => on(Incoming::Event {
            event: msg.get("event").and_then(Value::as_str).unwrap_or("").to_string(),
            body: msg.get("body").cloned().unwrap_or(Value::Null),
        }),
        Some("request") => on(Incoming::Request {
            seq: msg.get("seq").and_then(Value::as_i64).unwrap_or(0),
            command: msg.get("command").and_then(Value::as_str).unwrap_or("").to_string(),
            arguments: msg.get("arguments").cloned().unwrap_or(Value::Null),
        }),
        _ => {}
    }
}

/// Garde les 8 derniers Ko de la sortie d'erreur d'un processus.
pub fn collect_stderr(e: impl Read + Send + 'static) -> Arc<Mutex<String>> {
    let out: Arc<Mutex<String>> = Arc::default();
    let o = out.clone();
    std::thread::Builder::new()
        .name("dap-stderr".into())
        .spawn(move || {
            let mut r = BufReader::new(e);
            let mut line = String::new();
            while r.read_line(&mut line).is_ok_and(|n| n > 0) {
                if let Ok(mut s) = o.lock() {
                    s.push_str(&line);
                    if s.len() > 8192 {
                        let cut = s.len() - 8192;
                        let cut = (cut..s.len()).find(|&i| s.is_char_boundary(i)).unwrap_or(0);
                        s.drain(..cut);
                    }
                }
                line.clear();
            }
        })
        .ok();
    out
}

/// Un port TCP libre sur 127.0.0.1 (l'adaptateur l'ouvrira juste après).
pub fn free_port() -> Option<u16> {
    std::net::TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok().map(|a| a.port())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Un flux en mémoire : un tube qu'on écrit d'un côté et lit de l'autre.
    pub struct Pipe {
        rx: Receiver<Vec<u8>>,
        buf: Vec<u8>,
        pos: usize,
    }

    pub struct PipeWriter(Sender<Vec<u8>>);

    pub fn pipe() -> (PipeWriter, Pipe) {
        let (tx, rx) = channel();
        (PipeWriter(tx), Pipe { rx, buf: Vec::new(), pos: 0 })
    }

    impl Read for Pipe {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.pos >= self.buf.len() {
                match self.rx.recv() {
                    Ok(b) => {
                        self.buf = b;
                        self.pos = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let n = out.len().min(self.buf.len() - self.pos);
            out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    impl Write for PipeWriter {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.send(b.to_vec()).map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Un faux adaptateur, sur son fil : il répond à chaque requête par `answer` (qui peut
    /// aussi envoyer des événements), jusqu'à la fin du flux.
    pub fn fake_adapter(answer: impl Fn(&Value, &mut dyn FnMut(Value)) + Send + 'static) -> (Box<dyn Read + Send>, Box<dyn Write + Send>) {
        let (to_adapter, adapter_in) = pipe();
        let (adapter_out, from_adapter) = pipe();
        std::thread::spawn(move || {
            let mut r = BufReader::new(adapter_in);
            let mut out = adapter_out;
            let mut seq = 1000;
            while let Ok(Some(req)) = read_message(&mut r) {
                let mut send = |mut v: Value| {
                    seq += 1;
                    v["seq"] = json!(seq);
                    let _ = out.write_all(&encode(&v));
                };
                answer(&req, &mut send);
            }
        });
        (Box::new(from_adapter), Box::new(to_adapter))
    }

    pub fn ok(req: &Value, body: Value) -> Value {
        json!({ "type": "response", "request_seq": req["seq"], "command": req["command"], "success": true, "body": body })
    }

    #[test]
    fn messages_are_framed_and_read_back() {
        let a = json!({"seq": 1, "type": "event", "event": "output", "body": {"output": "é\n"}});
        let b = json!({"seq": 2, "type": "event", "event": "stopped"});
        let mut bytes = b"\r\n".to_vec();
        bytes.extend(encode(&a));
        // Un en-tête de plus, ignoré, et la casse du nom.
        bytes.extend(b"content-length: ");
        let body = serde_json::to_vec(&b).unwrap();
        bytes.extend(format!("{}\r\nContent-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n", body.len()).as_bytes());
        bytes.extend(body);
        let mut r = BufReader::new(&bytes[..]);
        assert_eq!(read_message(&mut r).unwrap(), Some(a));
        assert_eq!(read_message(&mut r).unwrap(), Some(b));
        assert_eq!(read_message(&mut r).unwrap(), None);
    }

    #[test]
    fn responses_find_their_request_and_events_the_callback() {
        let (r, w) = fake_adapter(|req, send| {
            let cmd = req["command"].as_str().unwrap_or("");
            match cmd {
                "initialize" => {
                    send(ok(req, json!({"supportsConfigurationDoneRequest": true})));
                    send(json!({"type": "event", "event": "initialized"}));
                }
                "launch" => {} // répond plus tard (comme debugpy) : après configurationDone
                "configurationDone" => {
                    send(ok(req, Value::Null));
                    send(ok(&json!({"seq": 2, "command": "launch"}), Value::Null));
                    send(json!({"type": "request", "command": "runInTerminal", "arguments": {"args": ["x"]}}));
                }
                "evaluate" => send(json!({"type": "response", "request_seq": req["seq"], "command": "evaluate", "success": false, "message": "x", "body": {"error": {"format": "nom inconnu"}}})),
                _ => send(ok(req, json!({"echo": req["arguments"]}))),
            }
        });
        let (tx, rx) = channel();
        let c = Client::new(r, w, move |i| {
            let _ = tx.send(i);
        });
        let caps = c.request("initialize", json!({"adapterID": "x"}), Duration::from_secs(5)).unwrap();
        assert_eq!(caps["supportsConfigurationDoneRequest"], true);
        let launch = c.send("launch", json!({}));
        assert!(launch.try_get().is_none());
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Incoming::Event { event: "initialized".into(), body: Value::Null });
        c.request("configurationDone", Value::Null, Duration::from_secs(5)).unwrap();
        launch.wait(Duration::from_secs(5)).unwrap();
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            Incoming::Request { command, arguments, .. } => {
                assert_eq!(command, "runInTerminal");
                assert_eq!(arguments["args"][0], "x");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(c.request("evaluate", json!({}), Duration::from_secs(5)), Err("nom inconnu".to_string()));
        assert_eq!(c.request("threads", json!({"a": 1}), Duration::from_secs(5)).unwrap()["echo"]["a"], 1);
    }

    #[test]
    fn a_closed_adapter_fails_the_waiting_requests() {
        let (r, w) = fake_adapter(|_, _| {});
        let (tx, rx) = channel();
        let c = Client::new(r, w, move |i| {
            let _ = tx.send(i);
        });
        let p = c.send("launch", json!({}));
        drop(c); // ferme l'entrée du faux adaptateur : il s'arrête, la lecture voit la fin.
        assert!(matches!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Incoming::Closed(_)));
        assert!(p.wait(Duration::from_secs(5)).is_err());
    }

    #[test]
    fn tcp_transport() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut w = s;
            while let Ok(Some(req)) = read_message(&mut r) {
                let _ = w.write_all(&encode(&ok(&req, json!({"threads": [{"id": 1, "name": "main"}]}))));
            }
        });
        let c = Client::tcp(TcpStream::connect(addr).unwrap(), |_| {}).unwrap();
        let v = c.request("threads", Value::Null, Duration::from_secs(5)).unwrap();
        assert_eq!(v["threads"][0]["name"], "main");
        c.close();
    }
}
