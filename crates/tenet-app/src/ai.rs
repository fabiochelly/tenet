//! Autocomplétion par un modèle local (llama.cpp, `llama-server`, point d'accès `/infill`), ou
//! par une IA distante (Gemini, Claude : voir `aicloud`) selon `ai_completion_provider`.
//!
//! Un fil de travail envoie la dernière demande seulement (les plus anciennes sont abandonnées,
//! la connexion coupée : le serveur arrête de générer) et publie le texte au fil de l'eau.
//! tenet démarre lui-même le serveur s'il n'y en a pas déjà un qui répond ; il s'arrête
//! avec tenet.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---- Traces de llama-server ------------------------------------------------------------------
// Le serveur a planté plusieurs fois (SIGSEGV) à des endroits différents. Tout est consigné dans
// ~/.local/state/tenet/llama-server.log : la sortie du serveur (horodatée), chaque demande de
// Tenet (point d'accès, tailles, durée, issue) et l'arrêt du serveur avec son signal. La dernière
// demande envoyée est gardée telle quelle (llama-last-request.json) ; après un plantage, elle
// est copiée dans llama-crash-<heure>.json pour pouvoir la rejouer avec curl.

fn trace_dir() -> Option<PathBuf> {
    let d = crate::platform::state_dir()?.join("tenet");
    let _ = std::fs::create_dir_all(&d);
    Some(d)
}

pub fn trace_path() -> Option<PathBuf> {
    trace_dir().map(|d| d.join("llama-server.log"))
}

/// L'heure locale, « 2026-12-10 01:12:45.123 ».
pub(crate) fn now_text() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    #[cfg(unix)]
    {
        let secs = now.as_secs() as libc::time_t;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        unsafe { libc::localtime_r(&secs, &mut tm) };
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec, now.subsec_millis())
    }
    #[cfg(not(unix))]
    format!("{}.{:03}", now.as_secs(), now.subsec_millis())
}

/// Une ligne dans le journal (ajout atomique : plusieurs fils, plusieurs Tenet).
pub fn trace(msg: &str) {
    let Some(p) = trace_path() else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let _ = writeln!(f, "{} [tenet {}] {msg}", now_text(), std::process::id());
    }
}

fn keep_last_request(path: &str, body: &str) {
    if let Some(d) = trace_dir() {
        let _ = std::fs::write(d.join("llama-last-request.json"), format!("{{\"endpoint\":\"{path}\",\"at\":\"{}\",\"body\":{body}}}", now_text()));
    }
}

/// Le serveur s'est arrêté : son code ou son signal, et la demande en cours gardée à part.
fn trace_exit(status: std::process::ExitStatus) {
    #[cfg(unix)]
    let how = {
        use std::os::unix::process::ExitStatusExt;
        match (status.code(), status.signal()) {
            (_, Some(11)) => "signal 11 (SIGSEGV, plantage mémoire)".to_string(),
            (_, Some(6)) => "signal 6 (SIGABRT)".to_string(),
            (_, Some(9)) => "signal 9 (SIGKILL : tué, manque de mémoire ?)".to_string(),
            (_, Some(n)) => format!("signal {n}"),
            (Some(c), None) => format!("code {c}"),
            _ => "inconnu".to_string(),
        }
    };
    #[cfg(not(unix))]
    let how = format!("{status}");
    let crash = !status.success();
    let mut kept = String::new();
    if crash && let Some(d) = trace_dir() {
        let name = format!("llama-crash-{}.json", now_text().replace([' ', ':'], "-"));
        if std::fs::copy(d.join("llama-last-request.json"), d.join(&name)).is_ok() {
            kept = format!(" ; dernière demande gardée dans {name}");
        }
    }
    trace(&format!("llama-server arrêté : {how}{kept} (pile : coredumpctl info llama-server)"));
}

pub struct Request {
    pub id: u64,
    pub prefix: String,
    pub suffix: String,
    /// Nombre de lignes au plus.
    pub max_lines: usize,
    /// Chemin relatif et langage du fichier (pour l'IA distante).
    pub path: String,
    pub lang: String,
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
    /// IA distante : son fournisseur et l'état partagé avec son fil (aucun : le modèle local).
    cloud: Option<(crate::aicloud::Provider, Arc<crate::aicloud::Shared>)>,
}

pub fn default_model() -> PathBuf {
    crate::tools::models_dir().join("qwen2.5-coder-1.5b-q8_0.gguf")
}

impl Ai {
    pub fn new(ctx: &egui::Context, settings: &crate::settings::Settings) -> Self {
        let (addr, model) = (settings.ai_server.as_str(), settings.ai_model.as_str());
        let (tx, rx) = channel::<Request>();
        let latest = Arc::new(AtomicU64::new(0));
        let answer = Arc::new(Mutex::new(None));
        // IA distante : son fil à elle, pas de serveur local.
        if let Some(cfg) = crate::aicloud::Config::from_settings(settings) {
            let shared = Arc::new(crate::aicloud::Shared::default());
            let provider = cfg.provider();
            {
                let (latest, answer, ctx, shared) = (latest.clone(), answer.clone(), ctx.clone(), shared.clone());
                std::thread::Builder::new().name("tenet-ai-cloud".into()).spawn(move || crate::aicloud::worker(rx, latest, answer, ctx, shared, cfg)).ok();
            }
            return Self { tx, latest, answer, next_id: 0, server: None, started: true, failed: false, addr: String::new(), model: PathBuf::new(), problem: None, cloud: Some((provider, shared)) };
        }
        let addr = if addr.trim().is_empty() { "127.0.0.1:8012".to_string() } else { addr.trim().trim_start_matches("http://").trim_end_matches('/').to_string() };
        {
            let (latest, answer, ctx, addr) = (latest.clone(), answer.clone(), ctx.clone(), addr.clone());
            std::thread::Builder::new().name("tenet-ai".into()).spawn(move || worker(rx, latest, answer, ctx, addr)).ok();
        }
        let model = if model.trim().is_empty() { default_model() } else { PathBuf::from(model.trim()) };
        Self { tx, latest, answer, next_id: 0, server: None, started: false, failed: false, addr, model, problem: None, cloud: None }
    }

    /// Le fournisseur distant actif (aucun : le modèle local).
    pub fn remote(&self) -> Option<crate::aicloud::Provider> {
        self.cloud.as_ref().map(|c| c.0)
    }

    /// Une demande distante attend sa réponse.
    pub fn busy(&self) -> bool {
        self.cloud.as_ref().is_some_and(|c| c.1.busy.load(Ordering::SeqCst))
    }

    /// Pourquoi l'autocomplétion est indisponible, une seule fois.
    pub fn take_problem(&mut self) -> Option<String> {
        self.problem.take().or_else(|| self.cloud.as_ref().and_then(|c| c.1.take_problem()))
    }

    fn reachable(&self) -> bool {
        let Some(a) = self.addr.to_socket_addrs().ok().and_then(|mut it| it.next()) else { return false };
        TcpStream::connect_timeout(&a, Duration::from_millis(30)).is_ok()
    }

    /// Démarre le serveur s'il ne répond pas déjà (une seule tentative).
    fn ensure_server(&mut self) {
        // Notre serveur s'est arrêté : on le relancera.
        if let Some(c) = &mut self.server
            && let Some(status) = c.try_wait().ok().flatten()
        {
            trace_exit(status);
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
            if self.model == default_model() {
                crate::tools::want("model-fim", crate::i18n::t("Autocomplétion par l'IA locale"));
            }
            self.problem = Some(format!("{} : {}", crate::i18n::t("Modèle introuvable"), self.model.display()));
            self.failed = true;
            return;
        }
        let port = self.addr.rsplit(':').next().unwrap_or("8012").to_string();
        // Le serveur s'arrête avec tenet, même après un plantage.
        let mut cmd = crate::platform::tied_command("llama-server");
        cmd.args(["-m", &self.model.to_string_lossy(), "--host", "127.0.0.1", "--port", &port])
            // Tout sur le GPU ; l'attention « flash » n'existe pas partout en Vulkan (sinon
            // elle repasse sur le processeur, plus lente). Lot logique large : le préfixe
            // envoyé n'est jamais tronqué par le serveur, son cache resservant d'une frappe
            // à l'autre.
            .args(["-ngl", "99", "-fa", "off", "-c", "8192", "-b", "4096", "-ub", "1024", "--cache-reuse", "256", "--no-webui"])
            .args(["--log-timestamps", "--log-prefix", "--log-colors", "off"])
            .stdin(Stdio::null());
        // Sa sortie va dans le journal (remis à zéro au-delà de 8 Mo, l'ancien gardé en .old).
        let log = trace_path().and_then(|p| {
            if std::fs::metadata(&p).is_ok_and(|m| m.len() > 8 << 20) {
                let _ = std::fs::rename(&p, p.with_extension("log.old"));
            }
            std::fs::OpenOptions::new().create(true).append(true).open(p).ok()
        });
        match log.as_ref().and_then(|f| Some((f.try_clone().ok()?, f.try_clone().ok()?))) {
            Some((out, err)) => {
                cmd.stdout(out).stderr(err);
            }
            None => {
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
            }
        }
        trace(&format!("lancement de llama-server ({}, port {port})", self.model.display()));
        match cmd.spawn() {
            Ok(child) => {
                crate::platform::adopt(&child);
                trace(&format!("llama-server démarré, pid {}", child.id()));
                self.server = Some(child);
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    crate::tools::want("llama", crate::i18n::t("Autocomplétion par l'IA locale"));
                }
                self.problem = Some(format!("llama-server : {e}"));
                self.failed = true;
            }
        }
    }

    /// Envoie une demande ; les précédentes sont abandonnées. Renvoie son numéro.
    pub fn request(&mut self, prefix: String, suffix: String, max_lines: usize, path: String, lang: String) -> Option<u64> {
        match &self.cloud {
            // Après un échec : plus rien ne part pendant un moment.
            Some((_, shared)) if shared.blocked() => {
                self.cancel();
                return None;
            }
            Some(_) => {}
            None => self.ensure_server(),
        }
        if self.failed {
            return None;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.latest.store(id, Ordering::SeqCst);
        // La demande distante en cours ne sert plus : son processus est arrêté.
        if let Some((_, shared)) = &self.cloud {
            shared.cancel();
        }
        self.tx.send(Request { id, prefix, suffix, max_lines, path, lang }).ok()?;
        Some(id)
    }

    /// Abandonne la demande en cours.
    pub fn cancel(&mut self) {
        self.next_id += 1;
        self.latest.store(self.next_id, Ordering::SeqCst);
        if let Some((_, shared)) = &self.cloud {
            shared.cancel();
        }
    }

    /// Le dernier texte reçu pour cette demande.
    pub fn answer(&self, id: u64) -> Option<(String, bool)> {
        let a = self.answer.lock().ok()?;
        a.as_ref().filter(|a| a.0 == id).map(|a| (a.1.clone(), a.2))
    }
}

impl Drop for Ai {
    fn drop(&mut self) {
        // Réserve et demande de Claude arrêtées tout de suite (le fil finit de lui-même).
        if let Some((_, shared)) = &self.cloud {
            shared.shutdown();
        }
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
    });
    // Arrêtée par nous (assez de lignes) : ce qui est déjà écrit reste la proposition.
    (!out.is_empty()).then_some(out)
}

/// Une demande POST au serveur, réponse en flux d'événements `data: {…}` : chacun est passé à
/// `on_event`, qui renvoie faux pour arrêter. `[DONE]` termine.
pub fn post_sse(addr: SocketAddr, path: &str, body: &serde_json::Value, timeout: Duration, on_event: &mut dyn FnMut(&serde_json::Value) -> bool) -> Option<()> {
    let sizes = ["input_prefix", "input_suffix", "prompt"].iter().filter_map(|k| body[*k].as_str().map(|v| format!("{k}={}", v.len()))).collect::<Vec<_>>().join(" ");
    let body = body.to_string();
    keep_last_request(path, &body);
    let started = Instant::now();
    let mut outcome = "erreur";
    let r = post_sse_inner(addr, path, &body, timeout, on_event, &mut outcome);
    trace(&format!("{path} {sizes} octets={} → {} en {} ms", body.len(), if r.is_some() { outcome } else { "échec (connexion, lecture ou réponse)" }, started.elapsed().as_millis()));
    r
}

fn post_sse_inner(addr: SocketAddr, path: &str, body: &str, timeout: Duration, on_event: &mut dyn FnMut(&serde_json::Value) -> bool, outcome: &mut &'static str) -> Option<()> {
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    let _ = s.set_nodelay(true);
    let _ = s.set_read_timeout(Some(timeout));
    let head = format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    s.write_all(head.as_bytes()).ok()?;
    s.write_all(body.as_bytes()).ok()?;
    let mut r = BufReader::new(s);
    let mut status = String::new();
    r.read_line(&mut status).ok()?;
    if !status.contains(" 200") {
        trace(&format!("{path} : réponse {}", status.trim()));
    }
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
                *outcome = "terminée";
                return Some(false);
            }
            let v: serde_json::Value = serde_json::from_str(json).ok()?;
            if !on_event(&v) {
                *outcome = "abandonnée (plus utile)";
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
    if *outcome == "erreur" {
        *outcome = "terminée";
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
    spawn_server_with(model, ctx_size, &[])
}

/// L'aide de llama-server (`--help`), lue une fois : elle dit quelles options il connaît.
fn server_help() -> &'static str {
    static HELP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HELP.get_or_init(|| {
        let out = crate::platform::command("llama-server").arg("--help").stdin(Stdio::null()).stderr(Stdio::null()).output().map(|o| o.stdout).unwrap_or_default();
        String::from_utf8_lossy(&out).into_owned()
    })
}

/// L'option de llama-server qui lit le modèle sans le projeter en mémoire : `--load-mode none`
/// depuis que `--no-mmap` a été retiré (un serveur plus ancien ne connaît que `--no-mmap`, et
/// chacun s'arrête aussitôt sur l'option de l'autre).
fn load_mode_args(help: &str) -> &'static [&'static str] {
    if help.contains("--load-mode") { &["--load-mode", "none"] } else { &["--no-mmap"] }
}

/// Les options du serveur de l'agent : appels d'outils, chargement sans projection, une seule
/// conversation, pas de réserve d'anciennes conversations (8 Go de RAM par défaut) et réflexion
/// plafonnée (sans plafond, le modèle réfléchit parfois sans jamais agir). Un serveur ancien
/// s'arrête sur une option inconnue : celles qu'il n'a pas dans son aide ne sont pas passées.
pub fn agent_args() -> Vec<&'static str> {
    agent_args_for(server_help())
}

fn agent_args_for(help: &str) -> Vec<&'static str> {
    // `-fa auto` : l'attention « flash » quand la puce la prend en charge (plus rapide).
    let mut args = vec!["--jinja", "-np", "1", "-fa", "auto"];
    args.extend(load_mode_args(help));
    if help.contains("--cache-ram") {
        args.extend(["--cache-ram", "0"]);
    }
    if help.contains("--reasoning-budget-message") {
        args.extend(["--reasoning-budget", "2000", "--reasoning-budget-message", "I have reasoned enough. I must act now: call a tool or give the final answer."]);
    }
    args
}

/// `spawn_server` avec des options en plus (`--jinja` pour les appels d'outils de l'agent).
pub fn spawn_server_with(model: &std::path::Path, ctx_size: usize, extra: &[&str]) -> Result<(Child, SocketAddr), String> {
    let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
    let mut cmd = crate::platform::tied_command("llama-server");
    cmd.args(["-m", &model.to_string_lossy(), "--host", "127.0.0.1", "--port", &port.to_string()])
        .args(["-ngl", "99", "-fa", "off", "-c", &ctx_size.to_string(), "--no-webui"])
        .args(extra)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            crate::tools::want("llama", crate::i18n::t("Messages de commit écrits par l'IA locale"));
        }
        format!("llama-server : {e}")
    })?;
    crate::platform::adopt(&child);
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

    /// Un llama-server récent n'accepte plus --no-mmap ; un ancien ne connaît pas --load-mode.
    #[test]
    fn load_mode_follows_the_server_version() {
        assert_eq!(load_mode_args("-lm,   --load-mode MODE   model loading mode (default: auto)"), &["--load-mode", "none"]);
        assert_eq!(load_mode_args("--no-mmap   do not memory-map model"), &["--no-mmap"]);
        // Les options de l'agent absentes de l'aide ne sont pas passées.
        assert_eq!(agent_args_for("--no-mmap"), ["--jinja", "-np", "1", "-fa", "auto", "--no-mmap"]);
        let recent = agent_args_for("--load-mode MODE --cache-ram N --reasoning-budget N --reasoning-budget-message MESSAGE");
        assert!(recent.windows(2).any(|w| w == ["--cache-ram", "0"]) && recent.windows(2).any(|w| w == ["--reasoning-budget", "2000"]));
    }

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
