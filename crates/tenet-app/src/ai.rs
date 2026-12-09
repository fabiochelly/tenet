//! Autocomplétion par un modèle local (llama.cpp, `llama-server`, point d'accès `/infill`).
//!
//! Un fil de travail envoie la dernière demande seulement (les plus anciennes sont abandonnées,
//! la connexion coupée : le serveur arrête de générer) et publie le texte au fil de l'eau.
//! tenet démarre lui-même le serveur s'il n'y en a pas déjà un qui répond ; il s'arrête
//! avec tenet.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Request {
    pub id: u64,
    pub prefix: String,
    pub suffix: String,
    /// Nombre de lignes au plus.
    pub max_lines: usize,
}

/// Le texte reçu pour une demande : (id, texte, terminé).
pub type Answer = (u64, String, bool);

pub struct Ai {
    tx: Sender<Request>,
    latest: Arc<AtomicU64>,
    answer: Arc<Mutex<Option<Answer>>>,
    next_id: u64,
    server: Option<Child>,
    started: bool,
    /// Démarrage impossible (modèle ou programme absent) : on ne réessaie pas.
    failed: bool,
    addr: String,
    model: PathBuf,
    /// Pourquoi l'autocomplétion est indisponible (affiché une fois).
    pub problem: Option<String>,
}

pub fn default_model() -> PathBuf {
    crate::platform::home().unwrap_or_default().join(".local/share/tenet/models/qwen2.5-coder-1.5b-q8_0.gguf")
}

impl Ai {
    pub fn new(ctx: &egui::Context, addr: &str, model: &str) -> Self {
        let (tx, rx) = channel::<Request>();
        let latest = Arc::new(AtomicU64::new(0));
        let answer = Arc::new(Mutex::new(None));
        let addr = if addr.trim().is_empty() { "127.0.0.1:8012".to_string() } else { addr.trim().trim_start_matches("http://").trim_end_matches('/').to_string() };
        {
            let (latest, answer, ctx, addr) = (latest.clone(), answer.clone(), ctx.clone(), addr.clone());
            std::thread::Builder::new().name("tenet-ai".into()).spawn(move || worker(rx, latest, answer, ctx, addr)).ok();
        }
        let model = if model.trim().is_empty() { default_model() } else { PathBuf::from(model.trim()) };
        Self { tx, latest, answer, next_id: 0, server: None, started: false, failed: false, addr, model, problem: None }
    }

    fn reachable(&self) -> bool {
        let Some(a) = self.addr.to_socket_addrs().ok().and_then(|mut it| it.next()) else { return false };
        TcpStream::connect_timeout(&a, Duration::from_millis(30)).is_ok()
    }

    /// Démarre le serveur s'il ne répond pas déjà (une seule tentative).
    fn ensure_server(&mut self) {
        // Notre serveur s'est arrêté : on le relancera.
        if let Some(c) = &mut self.server
            && c.try_wait().ok().flatten().is_some()
        {
            self.server = None;
            self.started = false;
        }
        if self.started && (self.server.is_some() || self.failed || self.reachable()) {
            return;
        }
        self.started = true;
        if self.reachable() {
            return;
        }
        if !self.model.exists() {
            self.problem = Some(format!("{} : {}", crate::i18n::t("Modèle introuvable"), self.model.display()));
            self.failed = true;
            return;
        }
        let port = self.addr.rsplit(':').next().unwrap_or("8012").to_string();
        let mut cmd = Command::new("llama-server");
        cmd.args(["-m", &self.model.to_string_lossy(), "--host", "127.0.0.1", "--port", &port])
            // Tout sur le GPU ; l'attention « flash » n'existe pas partout en Vulkan (sinon
            // elle repasse sur le processeur, plus lente). Lot logique large : le préfixe
            // envoyé n'est jamais tronqué par le serveur, son cache resservant d'une frappe
            // à l'autre.
            .args(["-ngl", "99", "-fa", "off", "-c", "8192", "-b", "4096", "-ub", "1024", "--cache-reuse", "256", "--no-webui"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            // Le serveur s'arrête avec tenet, même après un plantage.
            unsafe {
                cmd.pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                    Ok(())
                });
            }
        }
        match cmd.spawn() {
            Ok(child) => self.server = Some(child),
            Err(e) => {
                self.problem = Some(format!("llama-server : {e}"));
                self.failed = true;
            }
        }
    }

    /// Envoie une demande ; les précédentes sont abandonnées. Renvoie son numéro.
    pub fn request(&mut self, prefix: String, suffix: String, max_lines: usize) -> Option<u64> {
        self.ensure_server();
        if self.failed {
            return None;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.latest.store(id, Ordering::SeqCst);
        self.tx.send(Request { id, prefix, suffix, max_lines }).ok()?;
        Some(id)
    }

    /// Abandonne la demande en cours.
    pub fn cancel(&mut self) {
        self.next_id += 1;
        self.latest.store(self.next_id, Ordering::SeqCst);
    }

    /// Le dernier texte reçu pour cette demande.
    pub fn answer(&self, id: u64) -> Option<(String, bool)> {
        let a = self.answer.lock().ok()?;
        a.as_ref().filter(|a| a.0 == id).map(|a| (a.1.clone(), a.2))
    }
}

impl Drop for Ai {
    fn drop(&mut self) {
        if let Some(mut c) = self.server.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn worker(rx: Receiver<Request>, latest: Arc<AtomicU64>, answer: Arc<Mutex<Option<Answer>>>, ctx: egui::Context, addr: String) {
    let mut warmed = false;
    while let Ok(mut req) = rx.recv() {
        // Seulement la plus récente.
        while let Ok(r) = rx.try_recv() {
            req = r;
        }
        if req.id != latest.load(Ordering::SeqCst) {
            continue;
        }
        let Some(sock) = wait_for(&addr, &latest, req.id) else { continue };
        if !warmed {
            // Premier appel : le GPU prépare ses calculs (près d'une seconde) ; autant le
            // faire sur une petite demande.
            let _ = stream(sock, "", "", 1, &|_| true);
            warmed = true;
        }
        let publish = |text: &str, done: bool| {
            if let Ok(mut a) = answer.lock() {
                *a = Some((req.id, text.to_string(), done));
            }
            ctx.request_repaint();
        };
        let max = req.max_lines;
        // Chaque morceau : publié aussitôt (les lignes s'affichent pendant la génération) ;
        // arrêt dès qu'une demande plus récente arrive ou que les lignes suffisent.
        let full = stream(sock, &req.prefix, &req.suffix, 256, &|so_far| {
            if latest.load(Ordering::SeqCst) != req.id {
                return false;
            }
            publish(&cut_lines(so_far, max), false);
            so_far.matches('\n').count() < max
        });
        if latest.load(Ordering::SeqCst) == req.id {
            publish(&cut_lines(&full.unwrap_or_default(), max), true);
        }
    }
}

/// Attend que le serveur réponde (au démarrage, le chargement du modèle prend 2 à 5 s).
fn wait_for(addr: &str, latest: &AtomicU64, id: u64) -> Option<SocketAddr> {
    let a = addr.to_socket_addrs().ok()?.next()?;
    for _ in 0..100 {
        if latest.load(Ordering::SeqCst) != id {
            return None;
        }
        if let Ok(mut s) = TcpStream::connect_timeout(&a, Duration::from_millis(50)) {
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = s.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
            let mut head = String::new();
            let _ = s.read_to_string(&mut head);
            if head.starts_with("HTTP/1.1 200") {
                return Some(a);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

/// Une demande `/infill` en flux. `on_piece` reçoit chaque morceau et renvoie faux pour
/// abandonner. Renvoie le texte complet.
fn stream(addr: SocketAddr, prefix: &str, suffix: &str, n_predict: usize, on_piece: &dyn Fn(&str) -> bool) -> Option<String> {
    let body = serde_json::json!({
        "input_prefix": prefix,
        "input_suffix": suffix,
        "input_extra": [],
        "n_predict": n_predict,
        "temperature": 0.0,
        "top_k": 40,
        "top_p": 0.99,
        // Pas de « samplers » : llama-server (build 12359) a planté en décodant cette liste, et à
        // température nulle la chaîne par défaut donne le même résultat.
        "stream": true,
        "cache_prompt": true,
        "t_max_predict_ms": 4000,
    });
    let mut out = String::new();
    post_sse(addr, "/infill", &body, Duration::from_secs(10), &mut |v| {
        if let Some(c) = v.get("content").and_then(|c| c.as_str())
            && !c.is_empty()
        {
            out.push_str(c);
            if !on_piece(&out) {
                return false;
            }
        }
        v.get("stop").and_then(|s| s.as_bool()) != Some(true)
    })?;
    Some(out)
}

/// Une demande POST au serveur, réponse en flux d'événements `data: {…}` : chacun est passé à
/// `on_event`, qui renvoie faux pour arrêter. `[DONE]` termine.
pub fn post_sse(addr: SocketAddr, path: &str, body: &serde_json::Value, timeout: Duration, on_event: &mut dyn FnMut(&serde_json::Value) -> bool) -> Option<()> {
    let body = body.to_string();
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    let _ = s.set_nodelay(true);
    let _ = s.set_read_timeout(Some(timeout));
    let head = format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    s.write_all(head.as_bytes()).ok()?;
    s.write_all(body.as_bytes()).ok()?;
    let mut r = BufReader::new(s);
    // En-têtes
    let mut chunked = false;
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        }
    }
    // Corps : événements « data: {...} », éventuellement découpés en blocs (chunked).
    let mut pending = Vec::<u8>::new();
    let mut handle = |bytes: &[u8]| -> Option<bool> {
        pending.extend_from_slice(bytes);
        while let Some(nl) = pending.iter().position(|&b| b == b'\n') {
            let ev: Vec<u8> = pending.drain(..=nl).collect();
            let ev = String::from_utf8_lossy(&ev);
            let Some(json) = ev.trim().strip_prefix("data:").map(str::trim) else { continue };
            if json == "[DONE]" {
                return Some(false);
            }
            let v: serde_json::Value = serde_json::from_str(json).ok()?;
            if !on_event(&v) {
                return Some(false);
            }
        }
        Some(true)
    };
    if chunked {
        loop {
            line.clear();
            if r.read_line(&mut line).ok()? == 0 {
                break;
            }
            let size = usize::from_str_radix(line.trim(), 16).ok()?;
            if size == 0 {
                break;
            }
            let mut buf = vec![0; size + 2];
            r.read_exact(&mut buf).ok()?;
            if !handle(&buf[..size])? {
                break;
            }
        }
    } else {
        let mut buf = [0u8; 4096];
        loop {
            let n = r.read(&mut buf).ok()?;
            if n == 0 || !handle(&buf[..n])? {
                break;
            }
        }
    }
    Some(())
}

/// Le serveur répond-il (GET /health → 200) ?
pub fn healthy(addr: SocketAddr) -> bool {
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(100)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = s.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    let mut head = String::new();
    let _ = s.read_to_string(&mut head);
    head.starts_with("HTTP/1.1 200")
}

/// Un serveur llama.cpp lancé pour `model` sur un port libre, arrêté avec tenet.
pub fn spawn_server(model: &std::path::Path, ctx_size: usize) -> Result<(Child, SocketAddr), String> {
    let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
    let mut cmd = Command::new("llama-server");
    cmd.args(["-m", &model.to_string_lossy(), "--host", "127.0.0.1", "--port", &port.to_string()])
        .args(["-ngl", "99", "-fa", "off", "-c", &ctx_size.to_string(), "--no-webui"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
    }
    let child = cmd.spawn().map_err(|e| format!("llama-server : {e}"))?;
    Ok((child, SocketAddr::from(([127, 0, 0, 1], port))))
}

/// Coupe la proposition à `max` lignes.
pub fn cut_lines(text: &str, max: usize) -> String {
    match text.match_indices('\n').nth(max.saturating_sub(1)) {
        Some((i, _)) => text[..i].to_string(),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_to_lines() {
        assert_eq!(cut_lines("a\nb\nc", 2), "a\nb");
        assert_eq!(cut_lines("a", 3), "a");
    }

    /// Contre un `llama-server` qui tourne sur 127.0.0.1:8012 :
    /// `cargo test -p tenet-app live_server -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_server() {
        let addr = "127.0.0.1:8012".to_socket_addrs().unwrap().next().unwrap();
        let pieces = std::cell::Cell::new(0);
        let t = std::time::Instant::now();
        let first = std::cell::Cell::new(None);
        let out = stream(addr, "<?php\nfunction add(int $a, int $b): int {\n    ", "\n}\n", 64, &|_| {
            pieces.set(pieces.get() + 1);
            if first.get().is_none() {
                first.set(Some(t.elapsed()));
            }
            true
        })
        .unwrap();
        println!("{out:?} — {} morceaux, premier après {:?}, total {:?}", pieces.get(), first.get(), t.elapsed());
        assert!(out.contains("return"));
    }
}
