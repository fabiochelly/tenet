//! Client LSP : un serveur de langage par famille (intelephense ou phpactor pour PHP,
//! typescript-language-server pour JS / TS, pyright pour Python, rust-analyzer), lancé dès
//! qu'un fichier de ce langage est ouvert, s'il est installé. Il complète l'index maison :
//! diagnostics, complétion, documentation au survol, aller à la déclaration.
//!
//! Tout est asynchrone : les requêtes partent tout de suite, les réponses arrivent par
//! [`Lsp::poll`], appelé à chaque image.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use tenet_core::{Document, Language};
use serde_json::{Value, json};

use crate::editor::{Diagnostic, Related, Severity};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Family {
    Php,
    Script,
    Python,
    Rust,
}

impl Family {
    pub fn of(lang: Language) -> Option<Self> {
        Some(match lang {
            Language::Php => Self::Php,
            Language::JavaScript | Language::TypeScript | Language::Tsx => Self::Script,
            Language::Python => Self::Python,
            Language::Rust => Self::Rust,
            _ => return None,
        })
    }

    /// Clé des réglages (`lsp` dans settings.json).
    /// L'inverse de [`Self::key`].
    pub fn from_key(key: &str) -> Option<Self> {
        [Self::Php, Self::Script, Self::Python, Self::Rust].into_iter().find(|f| f.key() == key)
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Php => "php",
            Self::Script => "typescript",
            Self::Python => "python",
            Self::Rust => "rust",
        }
    }

    /// Les serveurs connus, dans l'ordre de préférence.
    fn candidates(self) -> &'static [(&'static str, &'static [&'static str])] {
        match self {
            Self::Php => &[("intelephense", &["--stdio"]), ("phpactor", &["language-server"])],
            Self::Script => &[("typescript-language-server", &["--stdio"])],
            Self::Python => &[("basedpyright-langserver", &["--stdio"]), ("pyright-langserver", &["--stdio"]), ("pylsp", &[])],
            Self::Rust => &[("rust-analyzer", &[])],
        }
    }
}

fn language_id(lang: Language) -> &'static str {
    match lang {
        Language::Php => "php",
        Language::JavaScript => "javascript",
        Language::TypeScript => "typescript",
        Language::Tsx => "typescriptreact",
        Language::Python => "python",
        Language::Rust => "rust",
        _ => "plaintext",
    }
}

/// Un exécutable : dans le projet (node_modules/.bin, vendor/bin), dans le dossier des
/// serveurs de tenet, puis dans le PATH.
fn find_exe(name: &str, root: &Path) -> Option<PathBuf> {
    let mut dirs = vec![root.join("node_modules/.bin"), root.join("vendor/bin"), servers_dir().join("node_modules/.bin"), servers_dir().join("bin")];
    dirs.extend(crate::tools::bin_dirs());
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    crate::platform::find_in(dirs, name)
}

/// Le dossier où tenet installe ses propres serveurs (`<données>/servers`).
pub fn servers_dir() -> PathBuf {
    crate::tools::servers_dir()
}

// ------------------------------------------------------------------ URI et positions

pub fn uri(path: &Path) -> String {
    let mut out = String::from("file://");
    // Windows : file:///C:/dossier/fichier (barres obliques, une de plus devant le lecteur).
    let text = path.to_string_lossy().replace('\\', "/");
    if !text.starts_with('/') {
        out.push('/');
    }
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn path_of(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len() + 0
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..(i + 3).min(bytes.len())]).unwrap_or(""), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let text = String::from_utf8_lossy(&out).into_owned();
    // Windows : « /C:/x » → « C:\x » (le serveur peut aussi écrire « c%3A »).
    #[cfg(windows)]
    let text = {
        let t = text.strip_prefix('/').filter(|t| t.as_bytes().get(1) == Some(&b':')).unwrap_or(&text);
        t.replace('/', "\\")
    };
    Some(PathBuf::from(text))
}

/// Colonne LSP (unités UTF-16, ou caractères) d'une colonne en caractères.
fn to_lsp_col(line: &str, col: usize, utf32: bool) -> usize {
    if utf32 { col } else { line.chars().take(col).map(char::len_utf16).sum() }
}

/// La réponse à `workspace/configuration` pour une section Python, `probe` étant un fichier du
/// dossier concerné (voir le banc `pyright_bench`).
fn python_configuration(section: &str, probe: &Path, root: &Path) -> Value {
    if section == "python" {
        return match crate::lint::python_env(probe, root) {
            Some((_, venv)) => json!({ "pythonPath": crate::lint::venv_python(&venv).to_string_lossy() }),
            None => Value::Null,
        };
    }
    // basedpyright lit la section « basedpyright » (sinon « pyright »), pyright « python.analysis » ;
    // jamais « basedpyright.analysis », à laquelle seule Tenet répondait : rien ne s'appliquait.
    let nested = match section {
        "basedpyright" | "pyright" => true,
        "python.analysis" | "basedpyright.analysis" => false,
        _ => return Value::Null,
    };
    if bench_legacy() {
        return Value::Null;
    }
    // Une section « analysis » fournie remplace tous ses réglages : `autoSearchPaths` (vrai par
    // défaut) passerait à faux s'il n'y figurait pas.
    //
    // Pas de complétion avec import automatique : Tenet n'applique pas les modifications
    // annexes d'une proposition (`additionalTextEdits`), le nom choisi arrivait sans son
    // import. Et ces propositions sont ruineuses : le serveur parcourt et garde en mémoire tout
    // le projet et ses bibliothèques pour les trouver. Sur Django, en tapant une ligne dans
    // query.py : 20 s de processeur au lieu de 9,5, 1,7 Gio au lieu de 0,7, et la complétion
    // revenait en 11 s au lieu de 1.
    let mut a = json!({ "autoSearchPaths": true, "autoImportCompletions": false });
    // Sans configuration du projet, le mode « standard » de pyright : basedpyright est sinon très
    // strict (« recommended » : types inconnus, résultat d'appel ignoré…), règles que pypolicy
    // retire ensuite mais que le serveur calcule à chaque frappe (query.py de Django : 2 465
    // constats au lieu de 109 ; les quelques erreurs de plus venaient de l'inférence stricte, des
    // faux positifs). Un projet qui configure pyright garde son mode.
    if !crate::pypolicy::pyright_configured(probe, root) {
        a["typeCheckingMode"] = json!("standard");
    }
    if cfg!(test)
        && let Some(extra) = std::env::var("TENET_BENCH_PYANALYSIS").ok().and_then(|t| serde_json::from_str::<serde_json::Map<String, Value>>(&t).ok())
    {
        a.as_object_mut().unwrap().extend(extra);
    }
    if nested { json!({ "analysis": a }) } else { a }
}

/// Banc d'essai (pyright_bench) : `TENET_BENCH_LEGACY` rétablit l'ancien comportement pour
/// comparer (texte complet à chaque frappe, requêtes jamais annulées, réglages d'origine) ;
/// `TENET_BENCH_PYANALYSIS` (objet JSON) s'ajoute aux réglages `analysis` envoyés.
fn bench_legacy() -> bool {
    cfg!(test) && std::env::var_os("TENET_BENCH_LEGACY").is_some()
}

/// La position LSP de l'octet `at` de `text` (ligne, colonne en UTF-16 ou en caractères).
fn lsp_pos(text: &str, at: usize, utf32: bool) -> Value {
    let before = &text[..at];
    let line = before.bytes().filter(|&b| b == b'\n').count();
    let start = before.rfind('\n').map_or(0, |i| i + 1);
    let col = &before[start..];
    let character: usize = if utf32 { col.chars().count() } else { col.chars().map(char::len_utf16).sum() };
    json!({ "line": line, "character": character })
}

/// La modification partielle qui mène de `old` à `new` : la plage remplacée (dans `old`), entre
/// le début et la fin communs, et son nouveau texte.
fn text_change(old: &str, new: &str, utf32: bool) -> Value {
    let (a, b) = (old.as_bytes(), new.as_bytes());
    let mut start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let max = a.len().min(b.len()) - start;
    let mut end = a.iter().rev().zip(b.iter().rev()).take(max).take_while(|(x, y)| x == y).count();
    while !old.is_char_boundary(a.len() - end) || !new.is_char_boundary(b.len() - end) {
        end -= 1;
    }
    // Jamais entre le \r et le \n d'une fin de ligne Windows : la plage s'élargit d'un octet.
    if start > 0 && a[start - 1] == b'\r' {
        start -= 1;
    }
    if end > 0 && a.len() - end > 0 && a[a.len() - end - 1] == b'\r' {
        end -= 1;
    }
    json!({
        "range": { "start": lsp_pos(old, start, utf32), "end": lsp_pos(old, a.len() - end, utf32) },
        "text": &new[start..b.len() - end],
    })
}

/// Colonne en caractères d'une colonne LSP.
fn from_lsp_col(line: &str, col: usize, utf32: bool) -> usize {
    if utf32 {
        return col.min(line.chars().count());
    }
    let mut units = 0;
    for (i, c) in line.chars().enumerate() {
        if units >= col {
            return i;
        }
        units += c.len_utf16();
    }
    line.chars().count()
}

// ------------------------------------------------------------------ messages

#[derive(Clone, Debug)]
pub struct CompletionItem {
    pub label: String,
    pub insert: String,
    pub detail: String,
    /// Le genre LSP (2 méthode, 3 fonction, 5 champ, 6 variable, 7 classe, 14 mot-clé…).
    pub kind: u8,
}

pub enum Event {
    Diagnostics { path: PathBuf, source: &'static str, list: Vec<Diagnostic> },
    Completion { path: PathBuf, pos: usize, version: u64, items: Vec<CompletionItem> },
    Hover { path: PathBuf, pos: usize, text: String },
    /// Aide aux paramètres : les signatures de l'appel ouvert en `anchor` (sa parenthèse),
    /// la plus probable d'abord.
    Signature { path: PathBuf, anchor: usize, sigs: Vec<tenet_core::signature::Signature> },
    /// Cibles (fichier, ligne, colonne en caractères) ; vide : le serveur n'a rien trouvé
    /// (ou n'a pas répondu à temps).
    Definition { path: PathBuf, pos: usize, word: String, targets: Vec<(PathBuf, usize, usize)> },
    /// Un serveur s'est arrêté ou n'a pas pu démarrer.
    Stopped { name: String },
}

enum Req {
    Init,
    Completion { path: PathBuf, pos: usize, version: u64 },
    Hover { path: PathBuf, pos: usize },
    Signature { path: PathBuf, anchor: usize },
    Definition { path: PathBuf, pos: usize, word: String },
}

impl Req {
    fn name(&self) -> &'static str {
        match self {
            Req::Init => "initialize",
            Req::Completion { .. } => "completion",
            Req::Hover { .. } => "hover",
            Req::Signature { .. } => "signatureHelp",
            Req::Definition { .. } => "definition",
        }
    }
}

struct Open {
    /// Version du document envoyée, et la version LSP qui lui correspond.
    sent: u64,
    lsp_version: i64,
    dirty: bool,
    /// Le texte envoyé, pour convertir les positions des diagnostics.
    text: String,
    last_send: Instant,
}

struct Server {
    name: String,
    source: &'static str,
    child: Option<Child>,
    tx: Sender<Vec<u8>>,
    rx: Receiver<Option<Value>>,
    next: i64,
    pending: HashMap<i64, (Req, Instant)>,
    ready: bool,
    utf32: bool,
    /// Le serveur accepte les modifications partielles (`textDocumentSync.change` = 2) : seule
    /// la portion changée part à chaque frappe, pas tout le fichier.
    incremental: bool,
    /// Messages en attente de la fin de l'initialisation.
    queue: Vec<Value>,
    open: HashMap<PathBuf, Open>,
    triggers: Vec<String>,
    progress: BTreeMap<String, String>,
    dead: bool,
    root: PathBuf,
    /// Relevé pour les bancs : messages envoyés, `didChange` et leurs octets.
    stats: Stats,
}

/// Ce qu'un serveur a reçu de Tenet (bancs d'essai).
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub messages: u64,
    pub bytes: u64,
    pub did_change: u64,
    pub did_change_bytes: u64,
}

impl Server {
    fn start(name: &str, cmd: &Path, args: &[String], root: &Path, wake: &Wake) -> std::io::Result<Self> {
        let mut child = crate::platform::command(cmd).args(args).current_dir(root).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        crate::platform::adopt(&child);
        let (tx, wrx) = channel::<Vec<u8>>();
        std::thread::Builder::new().name(format!("lsp-out-{name}")).spawn(move || {
            for msg in wrx {
                let head = format!("Content-Length: {}\r\n\r\n", msg.len());
                if stdin.write_all(head.as_bytes()).and_then(|_| stdin.write_all(&msg)).and_then(|_| stdin.flush()).is_err() {
                    break;
                }
            }
        })?;
        let (rtx, rx) = channel();
        let wake = wake.clone();
        let repaint = move || {
            let ctx = wake.lock().unwrap().clone();
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        };
        std::thread::Builder::new().name(format!("lsp-in-{name}")).spawn(move || {
            let mut r = BufReader::new(stdout);
            loop {
                let mut len = None;
                let mut line = String::new();
                loop {
                    line.clear();
                    match r.read_line(&mut line) {
                        Ok(0) | Err(_) => {
                            let _ = rtx.send(None);
                            repaint();
                            return;
                        }
                        Ok(_) => {}
                    }
                    let l = line.trim_end();
                    if l.is_empty() {
                        break;
                    }
                    if let Some(v) = l.strip_prefix("Content-Length:") {
                        len = v.trim().parse::<usize>().ok();
                    }
                }
                let Some(len) = len else { continue };
                let mut buf = vec![0; len];
                if r.read_exact(&mut buf).is_err() {
                    let _ = rtx.send(None);
                    repaint();
                    return;
                }
                if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
                    if rtx.send(Some(v)).is_err() {
                        return;
                    }
                    repaint();
                }
            }
        })?;
        let source: &'static str = Box::leak(name.to_string().into_boxed_str());
        let mut s = Self { name: name.into(), source, child: Some(child), tx, rx, next: 1, pending: HashMap::new(), ready: false, utf32: false, incremental: false, queue: Vec::new(), open: HashMap::new(), triggers: Vec::new(), progress: BTreeMap::new(), dead: false, root: root.to_path_buf(), stats: Stats::default() };
        let root_uri = uri(root);
        let storage = servers_dir().join("storage");
        let params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "rootPath": root.to_string_lossy(),
            "workspaceFolders": [{ "uri": root_uri, "name": root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }],
            "clientInfo": { "name": "tenet" },
            "initializationOptions": { "storagePath": storage.to_string_lossy(), "globalStoragePath": storage.to_string_lossy() },
            "capabilities": {
                "general": { "positionEncodings": ["utf-32", "utf-16"] },
                "window": { "workDoneProgress": true },
                "workspace": { "configuration": true, "workspaceFolders": true },
                "textDocument": {
                    "synchronization": { "didSave": true, "dynamicRegistration": false },
                    "completion": { "completionItem": { "snippetSupport": false, "documentationFormat": ["plaintext", "markdown"] }, "contextSupport": true },
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "signatureHelp": { "signatureInformation": { "documentationFormat": ["markdown", "plaintext"], "parameterInformation": { "labelOffsetSupport": true } } },
                    "definition": { "linkSupport": false },
                    "publishDiagnostics": { "relatedInformation": true }
                }
            }
        });
        s.send_now(json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": params }));
        s.pending.insert(0, (Req::Init, Instant::now()));
        Ok(s)
    }

    fn send_now(&mut self, v: Value) {
        let bytes = serde_json::to_vec(&v).unwrap_or_default();
        self.stats.messages += 1;
        self.stats.bytes += bytes.len() as u64;
        if v["method"].as_str() == Some("textDocument/didChange") {
            self.stats.did_change += 1;
            self.stats.did_change_bytes += bytes.len() as u64;
        }
        let _ = self.tx.send(bytes);
    }

    fn send(&mut self, v: Value) {
        if self.ready { self.send_now(v) } else { self.queue.push(v) }
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn request(&mut self, method: &str, params: Value, req: Req) {
        let id = self.next;
        self.next += 1;
        self.pending.insert(id, (req, Instant::now()));
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    /// Ouvre ou met à jour un document (texte complet : simple et sûr).
    fn sync_doc(&mut self, path: &Path, doc: &Document, force: bool) {
        let version = doc.version();
        let dirty = doc.is_dirty();
        let u = uri(path);
        match self.open.get_mut(path) {
            None => {
                let text = doc.rope.to_string();
                self.notify("textDocument/didOpen", json!({ "textDocument": { "uri": u, "languageId": language_id(doc.language), "version": 1, "text": text } }));
                self.open.insert(path.to_path_buf(), Open { sent: version, lsp_version: 1, dirty, text, last_send: Instant::now() });
            }
            Some(o) => {
                if o.sent != version && (force || o.last_send.elapsed() > Duration::from_millis(150)) {
                    o.sent = version;
                    o.lsp_version += 1;
                    let text = doc.rope.to_string();
                    o.last_send = Instant::now();
                    // Une frappe : la portion changée seulement (le fichier entier, plus de
                    // 100 Kio pour un gros module, partait à chaque lettre).
                    let change = match self.incremental && !bench_legacy() {
                        true => text_change(&o.text, &text, self.utf32),
                        false => json!({ "text": text }),
                    };
                    o.text = text;
                    let v = o.lsp_version;
                    self.notify("textDocument/didChange", json!({ "textDocument": { "uri": u, "version": v }, "contentChanges": [change] }));
                }
                let o = self.open.get_mut(path).unwrap();
                if o.dirty && !dirty && o.sent == version {
                    o.dirty = false;
                    self.notify("textDocument/didSave", json!({ "textDocument": { "uri": u } }));
                } else if dirty {
                    o.dirty = true;
                }
            }
        }
    }

    /// Abandonne les requêtes en vol de cette sorte : leur réponse ne servirait plus, et le
    /// serveur est prié de ne pas finir le calcul (`$/cancelRequest`).
    fn cancel(&mut self, which: impl Fn(&Req) -> bool) {
        let ids: Vec<i64> = self.pending.iter().filter(|(_, (r, _))| which(r)).map(|(id, _)| *id).collect();
        for id in ids {
            self.pending.remove(&id);
            if !bench_legacy() {
                self.notify("$/cancelRequest", json!({ "id": id }));
            }
        }
    }

    fn position(&self, doc: &Document, pos: usize) -> Value {
        let (line, col) = doc.line_col(pos);
        json!({ "line": line, "character": to_lsp_col(&doc.line_text(line), col, self.utf32) })
    }

    /// Lit les messages reçus ; renvoie les événements pour l'application.
    fn poll(&mut self, out: &mut Vec<Event>) {
        loop {
            let msg = match self.rx.try_recv() {
                Ok(Some(m)) => m,
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if !self.dead {
                        self.dead = true;
                        out.push(Event::Stopped { name: self.name.clone() });
                    }
                    break;
                }
                Err(_) => break,
            };
            let id = msg.get("id").and_then(Value::as_i64);
            match (msg.get("method").and_then(Value::as_str), id) {
                // Requête du serveur : on répond poliment.
                (Some(method), Some(_)) => {
                    let result = match method {
                        "workspace/configuration" => {
                            // Pyright demande la section « python » de chaque dossier : on lui donne
                            // l'interpréteur du venv le plus proche (uv, python -m venv).
                            let items = msg.pointer("/params/items").and_then(Value::as_array).cloned().unwrap_or_default();
                            Value::Array(
                                items
                                    .iter()
                                    .map(|it| {
                                        let section = it["section"].as_str().unwrap_or("");
                                        let scope = it["scopeUri"].as_str().and_then(path_of).unwrap_or_else(|| self.root.clone());
                                        let probe = if scope.is_dir() { scope.join("x.py") } else { scope };
                                        python_configuration(section, &probe, &self.root)
                                    })
                                    .collect(),
                            )
                        }
                        "workspace/workspaceFolders" => Value::Null,
                        _ => Value::Null,
                    };
                    self.send_now(json!({ "jsonrpc": "2.0", "id": msg["id"].clone(), "result": result }));
                }
                (Some(method), None) => self.notification(method, &msg["params"], out),
                (None, Some(id)) => {
                    if let Some((req, at)) = self.pending.remove(&id) {
                        if crate::prof::enabled() {
                            crate::prof::log(&format!("réponse LSP {} en {:.1} ms", req.name(), at.elapsed().as_secs_f64() * 1000.0));
                        }
                        self.response(req, msg.get("result").cloned().unwrap_or(Value::Null), out);
                    }
                }
                _ => {}
            }
        }
        // Sans réponse à temps : la déclaration revient à l'index.
        let late: Vec<i64> = self.pending.iter().filter(|(_, (r, at))| matches!(r, Req::Definition { .. }) && at.elapsed() > Duration::from_millis(2500)).map(|(id, _)| *id).collect();
        for id in late {
            if let Some((Req::Definition { path, pos, word }, _)) = self.pending.remove(&id) {
                out.push(Event::Definition { path, pos, word, targets: Vec::new() });
            }
        }
    }

    fn notification(&mut self, method: &str, params: &Value, out: &mut Vec<Event>) {
        match method {
            "textDocument/publishDiagnostics" => {
                let Some(path) = params["uri"].as_str().and_then(path_of) else { return };
                // Le texte envoyé, celui que décrivent les positions ; lu sur le disque pour un
                // fichier fermé. Emprunté, pas copié : publié à chaque frappe sur le fil de
                // l'interface.
                let read;
                let text: &str = match self.open.get(&path) {
                    Some(o) => &o.text,
                    None => {
                        read = std::fs::read_to_string(&path).unwrap_or_default();
                        &read
                    }
                };
                let lines: Vec<&str> = text.split('\n').collect();
                let col = |l: usize, c: usize| from_lsp_col(lines.get(l).copied().unwrap_or(""), c, self.utf32);
                let list: Vec<Diagnostic> = params["diagnostics"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|d| {
                                let g = |p: &str| d.pointer(p).and_then(Value::as_u64).unwrap_or(0) as usize;
                                let (line, end_line) = (g("/range/start/line"), g("/range/end/line"));
                                Diagnostic {
                                    line,
                                    col: col(line, g("/range/start/character")),
                                    end_line,
                                    end_col: col(end_line, g("/range/end/character")),
                                    // Code inutile ou déprécié (étiquettes LSP 1 et 2) et simples
                                    // indices (gravité 4) : avertissements faibles, comme dans Zed
                                    // où ils sont estompés plutôt que soulignés.
                                    severity: match d["severity"].as_u64() {
                                        _ if d["tags"].as_array().is_some_and(|t| !t.is_empty()) && d["severity"].as_u64() != Some(1) => Severity::Weak,
                                        Some(1) => Severity::Error,
                                        Some(2) => Severity::Warning,
                                        Some(4) => Severity::Weak,
                                        _ => Severity::Info,
                                    },
                                    message: {
                                        let msg = d["message"].as_str().unwrap_or("").trim();
                                        match &d["code"] {
                                            Value::String(c) if !c.contains(' ') => format!("{msg} [{c}]"),
                                            Value::Number(n) => format!("{msg} [{n}]"),
                                            _ => msg.to_string(),
                                        }
                                    },
                                    source: self.source,
                                    related: d["relatedInformation"]
                                        .as_array()
                                        .into_iter()
                                        .flatten()
                                        .take(8)
                                        .filter_map(|r| {
                                            let p = r.pointer("/location/uri").and_then(Value::as_str).and_then(path_of)?;
                                            let g = |k: &str| r.pointer(&format!("/location/range/{k}")).and_then(Value::as_u64).unwrap_or(0) as usize;
                                            let (l, el) = (g("start/line"), g("end/line"));
                                            // Colonnes converties dans le fichier du diagnostic ; ailleurs, prises
                                            // telles quelles (seules les lignes servent à s'y rendre).
                                            let (c, ec) = if p == path { (col(l, g("start/character")), col(el, g("end/character"))) } else { (g("start/character"), g("end/character")) };
                                            let label = r["message"].as_str().unwrap_or("").trim().to_string();
                                            Some(Related { path: (p != path).then_some(p), line: l, col: c, end_line: el, end_col: ec, label })
                                        })
                                        .collect(),
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // Python : les règles strictes de basedpyright retirées, le doute en discret.
                let mut list = list;
                // Les règles lisent le texte que décrivent les diagnostics (celui de l'onglet, même
                // modifié), pas une copie relue sur le disque à chaque publication.
                if self.name.contains("typescript") {
                    crate::jspolicy::typescript(&mut list, &path, text);
                }
                if self.name.contains("pyright") {
                    crate::pypolicy::apply(&mut list, text, crate::pypolicy::pyright_configured(&path, &self.root));
                }
                out.push(Event::Diagnostics { path, source: self.source, list });
            }
            "$/progress" => {
                let token = params["token"].to_string();
                let v = &params["value"];
                match v["kind"].as_str() {
                    Some("begin") => {
                        self.progress.insert(token, v["title"].as_str().unwrap_or("").to_string());
                    }
                    Some("report") => {
                        if let Some(m) = v["message"].as_str()
                            && let Some(p) = self.progress.get_mut(&token)
                        {
                            let title = p.split(" — ").next().unwrap_or("").to_string();
                            *p = format!("{title} — {m}");
                        }
                    }
                    Some("end") => {
                        self.progress.remove(&token);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn response(&mut self, req: Req, result: Value, out: &mut Vec<Event>) {
        match req {
            Req::Init => {
                let caps = &result["capabilities"];
                self.utf32 = caps["positionEncoding"].as_str() == Some("utf-32");
                let sync = &caps["textDocumentSync"];
                self.incremental = sync.as_u64().or_else(|| sync["change"].as_u64()) == Some(2);
                self.triggers = caps.pointer("/completionProvider/triggerCharacters").and_then(Value::as_array).map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect()).unwrap_or_default();
                crate::prof::startup(&format!("LSP {} : initialisé", self.name));
                self.ready = true;
                self.send_now(json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }));
                for m in std::mem::take(&mut self.queue) {
                    self.send_now(m);
                }
            }
            Req::Completion { path, pos, version } => {
                let list = result.get("items").cloned().unwrap_or(result);
                let items = list
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|it| {
                                let label = it["label"].as_str().unwrap_or("").to_string();
                                let insert = it.pointer("/textEdit/newText").and_then(Value::as_str).or_else(|| it["insertText"].as_str()).unwrap_or(&label).to_string();
                                let detail = it["detail"].as_str().or_else(|| it.pointer("/labelDetails/description").and_then(Value::as_str)).unwrap_or("").to_string();
                                CompletionItem { label, insert, detail, kind: it["kind"].as_u64().unwrap_or(0) as u8 }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                out.push(Event::Completion { path, pos, version, items });
            }
            Req::Hover { path, pos } => {
                let c = &result["contents"];
                let text = match c {
                    Value::String(s) => s.clone(),
                    Value::Object(o) => o.get("value").and_then(Value::as_str).unwrap_or("").to_string(),
                    Value::Array(a) => a.iter().map(|v| v.as_str().map(String::from).or_else(|| v["value"].as_str().map(|s| format!("```\n{s}\n```"))).unwrap_or_default()).collect::<Vec<_>>().join("\n\n"),
                    _ => String::new(),
                };
                out.push(Event::Hover { path, pos, text });
            }
            Req::Signature { path, anchor } => {
                let list = result["signatures"].as_array().cloned().unwrap_or_default();
                let first = result["activeSignature"].as_u64().unwrap_or(0) as usize;
                let mut sigs: Vec<tenet_core::signature::Signature> = list.iter().filter_map(signature_info).collect();
                if first < sigs.len() {
                    sigs[..=first].rotate_right(1);
                }
                out.push(Event::Signature { path, anchor, sigs });
            }
            Req::Definition { path, pos, word } => {
                let list = match result {
                    Value::Array(a) => a,
                    Value::Null => Vec::new(),
                    v => vec![v],
                };
                let targets = list
                    .iter()
                    .filter_map(|l| {
                        let u = l["uri"].as_str().or_else(|| l["targetUri"].as_str())?;
                        let p = path_of(u)?;
                        let range = if l.get("range").is_some() { &l["range"] } else { &l["targetSelectionRange"] };
                        let line = range.pointer("/start/line")?.as_u64()? as usize;
                        let end = range.pointer("/end/line").and_then(Value::as_u64).map_or(line, |e| e as usize);
                        let c = range.pointer("/start/character")?.as_u64()? as usize;
                        let text = self.open.get(&p).map(|o| o.text.clone()).or_else(|| std::fs::read_to_string(&p).ok()).unwrap_or_default();
                        let lines: Vec<&str> = text.split('\n').collect();
                        // La plage couvre souvent toute la déclaration (docblock compris) : le
                        // curseur va sur le nom.
                        let name = word.trim_start_matches('$');
                        for (k, l) in lines.iter().enumerate().take(end.min(line + 40) + 1).skip(line) {
                            if let Some(b) = l.find(name).filter(|_| !name.is_empty() && !l.trim_start().starts_with(['*', '/'])) {
                                return Some((p, k, l[..b].chars().count()));
                            }
                        }
                        Some((p, line, from_lsp_col(lines.get(line).copied().unwrap_or(""), c, self.utf32)))
                    })
                    .collect();
                out.push(Event::Definition { path, pos, word, targets });
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if !self.dead {
            self.send_now(json!({ "jsonrpc": "2.0", "id": 999_999, "method": "shutdown" }));
            self.send_now(json!({ "jsonrpc": "2.0", "method": "exit" }));
        }
        // Laisse au serveur une seconde pour sortir proprement, sans bloquer l'interface.
        let Some(mut child) = self.child.take() else { return };
        std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(1);
            while Instant::now() < until {
                if let Ok(Some(_)) = child.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = child.kill();
            let _ = child.wait();
        });
    }
}

/// Les serveurs du projet.
#[derive(Default)]
pub struct Lsp {
    root: PathBuf,
    /// Commandes imposées par les réglages (vide : désactivé).
    overrides: BTreeMap<String, Vec<String>>,
    servers: HashMap<Family, Server>,
    /// Familles sans serveur (absent, désactivé, ou arrêté).
    missing: HashSet<Family>,
    /// La techno principale du projet : son serveur reste chargé. Les autres s'arrêtent quand
    /// aucun onglet de leur langage n'est ouvert depuis [`IDLE_RELEASE`].
    main: Option<Family>,
    /// Depuis quand chaque serveur n'a plus d'onglet ouvert.
    unused: HashMap<Family, Instant>,
    /// L'interface, réveillée à chaque message des serveurs (vide avant la fenêtre).
    wake: Wake,
}

/// Délai avant d'arrêter le serveur d'une techno secondaire dont aucun onglet n'est ouvert.
pub const IDLE_RELEASE: Duration = Duration::from_secs(300);

/// L'interface à réveiller ; vide tant que la fenêtre n'existe pas.
pub type Wake = std::sync::Arc<std::sync::Mutex<Option<egui::Context>>>;

impl Lsp {
    pub fn new(root: &Path, overrides: &BTreeMap<String, Vec<String>>) -> Self {
        Self { root: root.to_path_buf(), overrides: overrides.clone(), ..Default::default() }
    }

    /// L'interface existe : les serveurs déjà lancés la réveilleront.
    pub fn attach(&self, ctx: &egui::Context) {
        let mut w = self.wake.lock().unwrap();
        if w.is_none() {
            *w = Some(ctx.clone());
        }
    }

    /// La techno principale du projet (voir [`Self::main`]).
    pub fn set_main(&mut self, main: Option<Family>) {
        self.main = main;
    }

    /// Lance tout de suite les serveurs de ces langages (au démarrage, avant la fenêtre : ceux
    /// des onglets de la session), sans attendre qu'un document leur soit envoyé.
    pub fn prestart(&mut self, langs: impl IntoIterator<Item = Language>) {
        let families: HashSet<Family> = langs.into_iter().filter_map(Family::of).collect();
        for f in families {
            self.server_for_family(f);
        }
    }

    fn server_for(&mut self, ctx: &egui::Context, family: Family) -> Option<&mut Server> {
        self.attach(ctx);
        self.server_for_family(family)
    }

    fn server_for_family(&mut self, family: Family) -> Option<&mut Server> {
        if self.missing.contains(&family) || self.root.as_os_str().is_empty() {
            return None;
        }
        if !self.servers.contains_key(&family) {
            let found = match self.overrides.get(family.key()) {
                Some(cmd) if cmd.is_empty() => None,
                Some(cmd) => {
                    let exe = if cmd[0].contains(['/', '\\']) { Some(PathBuf::from(&cmd[0])) } else { find_exe(&cmd[0], &self.root) };
                    exe.map(|e| (cmd[0].rsplit(['/', '\\']).next().unwrap_or(&cmd[0]).to_string(), e, cmd[1..].to_vec()))
                }
                None => family.candidates().iter().find_map(|(name, args)| find_exe(name, &self.root).map(|e| (name.to_string(), e, args.iter().map(|a| a.to_string()).collect()))),
            };
            let Some((name, exe, args)) = found else {
                // Aucun serveur : la fenêtre des outils propose de l'installer.
                if !self.overrides.contains_key(family.key()) {
                    crate::tools::want_exe(family.candidates()[0].0, crate::i18n::t("Serveur de langage (complétion, documentation, aller à la déclaration)"));
                }
                self.missing.insert(family);
                return None;
            };
            match Server::start(&name, &exe, &args, &self.root, &self.wake) {
                Ok(s) => {
                    self.servers.insert(family, s);
                }
                Err(_) => {
                    self.missing.insert(family);
                    return None;
                }
            }
        }
        self.servers.get_mut(&family).filter(|s| !s.dead)
    }

    /// Ouvre, met à jour, enregistre et ferme les documents selon les onglets ouverts.
    pub fn sync(&mut self, ctx: &egui::Context, docs: &[(&Path, &Document)]) {
        for (path, doc) in docs {
            if let Some(f) = Family::of(doc.language)
                && let Some(s) = self.server_for(ctx, f)
            {
                s.sync_doc(path, doc, false);
            }
        }
        let open: HashSet<&Path> = docs.iter().map(|(p, _)| *p).collect();
        for s in self.servers.values_mut() {
            let gone: Vec<PathBuf> = s.open.keys().filter(|p| !open.contains(p.as_path())).cloned().collect();
            for p in gone {
                s.open.remove(&p);
                s.notify("textDocument/didClose", json!({ "textDocument": { "uri": uri(&p) } }));
            }
        }
        self.release_unused(ctx);
    }

    /// Arrête le serveur d'une techno secondaire (un fichier Python ouvert dans un projet PHP)
    /// quand plus aucun onglet de son langage n'est ouvert depuis [`IDLE_RELEASE`] : quelques
    /// centaines de Mo rendus. Il se relance au prochain fichier de ce langage.
    fn release_unused(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let mut stop: Vec<Family> = Vec::new();
        for (f, s) in &self.servers {
            if Some(*f) == self.main || !s.open.is_empty() {
                self.unused.remove(f);
                continue;
            }
            let since = *self.unused.entry(*f).or_insert(now);
            match IDLE_RELEASE.checked_sub(now - since) {
                Some(left) if !left.is_zero() => ctx.request_repaint_after(left),
                _ => stop.push(*f),
            }
        }
        for f in stop {
            self.unused.remove(&f);
            // Drop : shutdown puis exit, sans bloquer l'interface.
            self.servers.remove(&f);
        }
    }

    /// Le serveur de cette famille tourne-t-il ? (tests)
    #[cfg(test)]
    pub fn running(&self, f: Family) -> bool {
        self.servers.contains_key(&f)
    }

    pub fn poll(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        for s in self.servers.values_mut() {
            s.poll(&mut out);
        }
        let dead: Vec<Family> = self.servers.iter().filter(|(_, s)| s.dead).map(|(f, _)| *f).collect();
        for f in dead {
            self.servers.remove(&f);
            self.missing.insert(f);
        }
        out
    }

    /// Un serveur prêt pour ce document : le document est d'abord envoyé à jour.
    fn ready(&mut self, ctx: &egui::Context, path: &Path, doc: &Document) -> Option<&mut Server> {
        let s = self.server_for(ctx, Family::of(doc.language)?)?;
        s.sync_doc(path, doc, true);
        Some(s)
    }

    pub fn completion(&mut self, ctx: &egui::Context, path: &Path, doc: &Document, pos: usize, trigger: Option<char>) -> bool {
        let Some(s) = self.ready(ctx, path, doc) else { return false };
        let at = s.position(doc, pos);
        let context = match trigger.filter(|c| s.triggers.iter().any(|t| t.ends_with(*c))) {
            Some(c) => json!({ "triggerKind": 2, "triggerCharacter": c.to_string() }),
            None => json!({ "triggerKind": 1 }),
        };
        // Une seule complétion en vol : la précédente n'a plus d'intérêt.
        s.cancel(|r| matches!(r, Req::Completion { .. }));
        s.request("textDocument/completion", json!({ "textDocument": { "uri": uri(path) }, "position": at, "context": context }), Req::Completion { path: path.to_path_buf(), pos, version: doc.version() });
        true
    }

    pub fn hover(&mut self, ctx: &egui::Context, path: &Path, doc: &Document, pos: usize) -> bool {
        let Some(s) = self.ready(ctx, path, doc) else { return false };
        let at = s.position(doc, pos);
        s.cancel(|r| matches!(r, Req::Hover { .. }));
        s.request("textDocument/hover", json!({ "textDocument": { "uri": uri(path) }, "position": at }), Req::Hover { path: path.to_path_buf(), pos });
        true
    }

    /// Les signatures de l'appel dont la parenthèse est en `anchor`, le curseur en `pos`.
    pub fn signature_help(&mut self, ctx: &egui::Context, path: &Path, doc: &Document, pos: usize, anchor: usize) -> bool {
        let Some(s) = self.ready(ctx, path, doc) else { return false };
        let at = s.position(doc, pos);
        s.cancel(|r| matches!(r, Req::Signature { .. }));
        s.request("textDocument/signatureHelp", json!({ "textDocument": { "uri": uri(path) }, "position": at, "context": { "triggerKind": 1, "isRetrigger": false } }), Req::Signature { path: path.to_path_buf(), anchor });
        true
    }

    pub fn definition(&mut self, ctx: &egui::Context, path: &Path, doc: &Document, pos: usize, word: &str) -> bool {
        let Some(s) = self.ready(ctx, path, doc) else { return false };
        if !s.ready && s.pending.values().any(|(r, at)| matches!(r, Req::Init) && at.elapsed() > Duration::from_secs(5)) {
            return false;
        }
        let at = s.position(doc, pos);
        s.request("textDocument/definition", json!({ "textDocument": { "uri": uri(path) }, "position": at }), Req::Definition { path: path.to_path_buf(), pos, word: word.to_string() });
        true
    }

    /// La demande de déclaration en attente de réponse (la plus ancienne) : depuis combien de
    /// temps, et pour quoi (fichier, position, mot).
    pub fn definition_pending(&self) -> Option<(Duration, PathBuf, usize, String)> {
        self.servers
            .values()
            .flat_map(|s| s.pending.values())
            .filter_map(|(r, at)| match r {
                Req::Definition { path, pos, word } => Some((at.elapsed(), path.clone(), *pos, word.clone())),
                _ => None,
            })
            .max_by_key(|d| d.0)
    }

    /// Abandonne les demandes de déclaration en cours (leur réponse sera ignorée).
    pub fn cancel_definitions(&mut self) {
        for s in self.servers.values_mut() {
            s.cancel(|r| matches!(r, Req::Definition { .. }));
        }
    }

    /// Les serveurs actifs et ce qu'ils font (indexation…), pour la barre d'état.
    pub fn status(&self) -> Vec<(String, Option<String>)> {
        let mut v: Vec<(String, Option<String>)> = self.servers.values().filter(|s| !s.dead).map(|s| (s.name.clone(), if !s.ready { Some(String::new()) } else { s.progress.values().next().cloned() })).collect();
        v.sort();
        v
    }

    /// Les processus des serveurs et ce qu'ils ont reçu (bancs d'essai).
    #[cfg(test)]
    pub fn bench_info(&self) -> Vec<(u32, Stats)> {
        self.servers.values().filter_map(|s| Some((s.child.as_ref()?.id(), s.stats))).collect()
    }

    /// Relance tout (réglages changés).
    pub fn restart(&mut self, overrides: &BTreeMap<String, Vec<String>>) {
        self.servers.clear();
        self.missing.clear();
        self.overrides = overrides.clone();
    }
}

/// Les serveurs installables par npm, dans le dossier de tenet (sans droits administrateur) ;
/// installés par la fenêtre des outils (tools.rs), avec Node.js s'il manque.
pub const NPM_PACKAGES: &[&str] = &["intelephense", "typescript@5", "typescript-language-server", "basedpyright"];

/// Les entités HTML que les serveurs laissent dans leur markdown (basedpyright indente ses
/// paramètres avec `&nbsp;`).
fn entities(s: &str) -> String {
    s.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&")
}

/// Une documentation LSP (chaîne, ou `{ kind, value }`) en texte simple.
fn doc_text(v: &Value) -> String {
    let raw = v.as_str().or_else(|| v["value"].as_str()).unwrap_or("");
    let (code, rest) = split_hover(raw);
    if code.is_empty() || raw.trim_start().starts_with("```") { if rest.is_empty() { code } else { rest } } else { format!("{code}\n{rest}") }
}

/// Une `SignatureInformation` : la signature lue dans son libellé, les descriptions des
/// paramètres et de la fonction.
fn signature_info(v: &Value) -> Option<tenet_core::signature::Signature> {
    let label = v["label"].as_str()?;
    let mut sig = signature_from_label(label).unwrap_or_else(|| tenet_core::signature::Signature { kind: tenet_core::signature::SigKind::Property, name: label.to_string(), ..Default::default() });
    sig.doc = doc_text(&v["documentation"]);
    if let Some(params) = v["parameters"].as_array() {
        // Les paramètres du serveur, dans l'ordre : leur nom dans le libellé, leur description.
        let names: Vec<String> = params
            .iter()
            .map(|p| match &p["label"] {
                Value::String(s) => s.clone(),
                Value::Array(a) => {
                    let (b, e) = (a.first().and_then(Value::as_u64).unwrap_or(0) as usize, a.get(1).and_then(Value::as_u64).unwrap_or(0) as usize);
                    String::from_utf16_lossy(&label.encode_utf16().skip(b).take(e.saturating_sub(b)).collect::<Vec<u16>>())
                }
                _ => String::new(),
            })
            .collect();
        if sig.params.len() != names.len() {
            sig.params = names.iter().filter_map(|n| param_from(n)).collect();
        }
        for (p, v) in sig.params.iter_mut().zip(params) {
            p.doc = doc_text(&v["documentation"]);
        }
    }
    Some(sig)
}

/// Un paramètre écrit à la Python ou TypeScript : `nom: type = défaut`, `*args`, `**kw`.
fn param_from(text: &str) -> Option<tenet_core::signature::Param> {
    let t = text.trim();
    if t.is_empty() || t == "/" || t == "*" {
        return None;
    }
    let (head, default) = match top_level_split(t, '=').as_slice() {
        [h, d, ..] => (h.trim().to_string(), d.trim().to_string()),
        _ => (t.to_string(), String::new()),
    };
    let (name, ty) = match head.split_once(':') {
        Some((n, ty)) => (n.trim().to_string(), ty.trim().to_string()),
        None => (head.clone(), String::new()),
    };
    let variadic = name.starts_with('*');
    let optional = !default.is_empty() || name.ends_with('?');
    Some(tenet_core::signature::Param { name, ty, default, doc: String::new(), variadic, optional })
}

/// Coupe `s` sur `sep` hors des parenthèses, crochets et chaînes.
fn top_level_split(s: &str, sep: char) -> Vec<&str> {
    let (mut depth, mut quote, mut start, mut out) = (0i32, None::<char>, 0, Vec::new());
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth -= 1,
            (None, _) if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Une signature écrite en texte (`(function) def sub(pattern: str, …) -> str`, `len(obj,
/// /) -> int`) : nom, paramètres, retour ; None si ce n'en est pas une.
pub fn signature_from_label(label: &str) -> Option<tenet_core::signature::Signature> {
    use tenet_core::signature::{SigKind, Signature};
    let mut t = label.trim();
    let mut kind = SigKind::Function;
    if let Some(r) = t.strip_prefix('(')
        && let Some((what, rest)) = r.split_once(')')
        && !what.contains('(')
    {
        if what == "method" {
            kind = SigKind::Method;
        }
        t = rest.trim();
    }
    for kw in ["async def ", "def ", "function ", "class "] {
        if let Some(r) = t.strip_prefix(kw) {
            t = r;
        }
    }
    let open = t.find('(')?;
    let name = t[..open].trim();
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.') {
        return None;
    }
    // La parenthèse fermante qui équilibre l'ouvrante.
    let mut depth = 0;
    let mut close = None;
    for (i, c) in t[open..].char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + i);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let params = top_level_split(&t[open + 1..close], ',').into_iter().filter_map(param_from).collect();
    let after = t[close + 1..].trim();
    let ret = after.strip_prefix("->").or_else(|| after.strip_prefix(':')).map(|r| r.trim().trim_end_matches(':').trim().to_string()).unwrap_or_default();
    let (container, name) = match name.rsplit_once('.') {
        Some((c, n)) => (c.to_string(), n.to_string()),
        None => (String::new(), name.to_string()),
    };
    Some(Signature { kind, container, name, params, ret, ..Default::default() })
}

/// Le texte d'une bulle de survol (markdown) : la signature (premier bloc de code) et le reste,
/// en texte simple.
pub fn split_hover(md: &str) -> (String, String) {
    let md = entities(md);
    let md = md.as_str();
    let mut code = String::new();
    let mut rest = Vec::new();
    let mut in_code = false;
    let mut first_done = false;
    for line in md.lines() {
        if line.trim_start().starts_with("```") {
            if in_code {
                first_done = true;
            }
            in_code = !in_code;
            continue;
        }
        if in_code && !first_done {
            let l = line.trim();
            if l != "<?php" && !l.is_empty() {
                if !code.is_empty() {
                    code.push(' ');
                }
                code.push_str(l);
            }
        } else {
            let l = line.replace("__", "").replace("**", "").replace('`', "");
            let l = l.trim_start_matches('_').trim_end_matches('_').to_string();
            if l.trim() == "---" {
                continue;
            }
            rest.push(l);
        }
    }
    let mut doc = rest.join("\n").trim().to_string();
    while doc.contains("\n\n\n") {
        doc = doc.replace("\n\n\n", "\n\n");
    }
    if code.is_empty() {
        let mut it = doc.splitn(2, '\n');
        let first = it.next().unwrap_or("").to_string();
        return (first, it.next().unwrap_or("").trim().to_string());
    }
    (code.trim_end_matches(['{', '}', ' ']).trim().to_string(), doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Les étiquettes de survol de basedpyright deviennent des signatures (bulle de
    /// paramètres, documentation) ; `&nbsp;` est décodé.
    #[test]
    fn python_signatures_from_labels() {
        let s = signature_from_label("(function) def sub(pattern: str, repl: str, string: str, count: int = 0) -> str").unwrap();
        assert_eq!(s.name, "sub");
        assert_eq!(s.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["pattern", "repl", "string", "count"]);
        assert_eq!(s.params[3].default, "0");
        assert_eq!(s.ret, "str");
        let s = signature_from_label("(function) def len(obj: Sized, /) -> int").unwrap();
        assert_eq!(s.params.len(), 1, "le « / » n'est pas un paramètre");
        let s = signature_from_label("(method) def split(self: str, sep: str | None = None, maxsplit: SupportsIndex = -1) -> list[str]").unwrap();
        assert_eq!(s.name, "split");
        assert!(signature_from_label("(variable) x: int").is_none());
        let (_, doc) = split_hover("```python\n(function) def len(obj: Sized, /) -> int\n```\n---\nReturn&nbsp;the number.");
        assert!(doc.contains("Return the number") && !doc.contains("&nbsp;"), "{doc}");
    }

    #[test]
    fn uris_and_columns() {
        let p = Path::new("/home/a b/é.php");
        assert_eq!(uri(p), "file:///home/a%20b/%C3%A9.php");
        assert_eq!(path_of(&uri(p)).as_deref(), Some(p));
        // 😀 compte pour deux unités UTF-16.
        let l = "a😀b";
        assert_eq!(to_lsp_col(l, 2, false), 3);
        assert_eq!(from_lsp_col(l, 3, false), 2);
        assert_eq!(from_lsp_col(l, 2, true), 2);
    }

    /// Avec un vrai serveur : `TENET_LSP_PATH=…/node_modules/.bin cargo test -- --ignored lsp_end_to_end`
    #[test]
    #[ignore]
    fn lsp_end_to_end() {
        let Some(bin) = std::env::var_os("TENET_LSP_PATH") else { return };
        let dir = std::env::temp_dir().join(format!("tenet-lsp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Foo.php"), "<?php\nclass Foo {\n    /** Dit bonjour. */\n    public function bar(int $x): string { return ''; }\n}\n").unwrap();
        let main = dir.join("main.php");
        let text = "<?php\nrequire 'Foo.php';\n$f = new Foo();\n$f->bar(1);\n$f->\nundefined_fn();\n";
        std::fs::write(&main, text).unwrap();
        let mut doc = Document::new(text, Language::Php);
        doc.path = Some(main.clone());
        let ctx = egui::Context::default();
        let mut overrides = BTreeMap::new();
        overrides.insert("php".to_string(), vec![PathBuf::from(bin).join("intelephense").to_string_lossy().into_owned(), "--stdio".into()]);
        let mut lsp = Lsp::new(&dir, &overrides);
        lsp.sync(&ctx, &[(&main, &doc)]);
        let wait = |lsp: &mut Lsp, pred: &dyn Fn(&Event) -> bool| -> Option<Event> {
            let until = Instant::now() + Duration::from_secs(30);
            while Instant::now() < until {
                for e in lsp.poll() {
                    if pred(&e) {
                        return Some(e);
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            None
        };
        // Diagnostics : la fonction inconnue.
        let d = wait(&mut lsp, &|e| matches!(e, Event::Diagnostics { list, .. } if !list.is_empty()));
        assert!(d.is_some(), "pas de diagnostic");
        // Après « $f-> » : bar.
        let after_arrow = doc.pos(4, 4);
        assert!(lsp.completion(&ctx, &main, &doc, after_arrow, Some('>')));
        let Some(Event::Completion { items, .. }) = wait(&mut lsp, &|e| matches!(e, Event::Completion { .. })) else { panic!("pas de complétion") };
        assert!(items.iter().any(|i| i.label == "bar"), "{items:?}");
        // Survol de bar.
        assert!(lsp.hover(&ctx, &main, &doc, doc.pos(3, 6)));
        let Some(Event::Hover { text, .. }) = wait(&mut lsp, &|e| matches!(e, Event::Hover { .. })) else { panic!("pas de survol") };
        assert!(text.contains("bar"), "{text}");
        // Déclaration de bar : dans Foo.php, ligne 3.
        assert!(lsp.definition(&ctx, &main, &doc, doc.pos(3, 6), "bar"));
        let Some(Event::Definition { targets, .. }) = wait(&mut lsp, &|e| matches!(e, Event::Definition { .. })) else { panic!("pas de déclaration") };
        assert_eq!(targets.first().map(|t| (t.0.file_name().unwrap().to_string_lossy().into_owned(), t.1)), Some(("Foo.php".to_string(), 3)));
        drop(lsp);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Applique une modification partielle comme le ferait le serveur (positions LSP).
    fn apply_change(text: &str, change: &Value, utf32: bool) -> String {
        let offset = |p: &Value| {
            let (line, col) = (p["line"].as_u64().unwrap() as usize, p["character"].as_u64().unwrap() as usize);
            let start: usize = text.split('\n').take(line).map(|l| l.len() + 1).sum();
            let l = text[start..].split('\n').next().unwrap();
            start + l.chars().take(from_lsp_col(l, col, utf32)).map(char::len_utf8).sum::<usize>()
        };
        let (a, b) = (offset(&change["range"]["start"]), offset(&change["range"]["end"]));
        format!("{}{}{}", &text[..a], change["text"].as_str().unwrap(), &text[b..])
    }

    /// Pendant la frappe, seule la portion changée part ; appliquée au texte précédent, elle
    /// redonne exactement le nouveau (caractères hors du plan de base, fins de ligne Windows,
    /// répétitions qui rendent le début et la fin communs ambigus).
    #[test]
    fn incremental_changes() {
        let cases = [
            ("def f():\n    pass\n", "def f():\n    x = 1\n    pass\n"),
            ("a😀b\nc", "a😀😀b\nc"),
            ("é😀\n", "é\n"),
            ("aaaa", "aaaaa"),
            ("aaaa", "aa"),
            ("", "x"),
            ("x", ""),
            ("même", "même"),
            ("l1\r\nl2\r\n", "l1\r\nnouvelle\r\nl2\r\n"),
            ("l1\r\nl2", "l1\nl2"),
            ("ab\ncd", "ab\r\ncd"),
        ];
        for (old, new) in cases {
            for utf32 in [false, true] {
                let c = text_change(old, new, utf32);
                assert_eq!(apply_change(old, &c, utf32), new, "{old:?} → {new:?} ({c})");
            }
        }
        // Une lettre tapée au milieu d'un gros fichier : quelques octets, pas le fichier.
        let big = "x = 1\n".repeat(20_000);
        let mut typed = big.clone();
        typed.insert(60_000, 'y');
        let c = text_change(&big, &typed, false);
        assert_eq!(c["text"], "y");
        assert!(c.to_string().len() < 120, "{c}");
    }

    /// basedpyright demande la section « basedpyright » : elle porte le mode standard (sans
    /// configuration du projet), garde la recherche des chemins et coupe l'import automatique.
    #[test]
    fn python_settings() {
        let dir = std::env::temp_dir().join(format!("tenet-pycfg-{}", std::process::id()));
        let (plain, configured) = (dir.join("plain"), dir.join("configured"));
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(&configured).unwrap();
        std::fs::write(configured.join("pyproject.toml"), "[tool.basedpyright]\ntypeCheckingMode = \"strict\"\n").unwrap();
        let v = python_configuration("basedpyright", &plain.join("x.py"), &plain);
        assert_eq!(v["analysis"]["typeCheckingMode"], "standard");
        assert_eq!(v["analysis"]["autoSearchPaths"], true);
        assert_eq!(v["analysis"]["autoImportCompletions"], false);
        assert_eq!(python_configuration("pyright", &plain.join("x.py"), &plain)["analysis"]["typeCheckingMode"], "standard");
        assert_eq!(python_configuration("python.analysis", &plain.join("x.py"), &plain)["typeCheckingMode"], "standard");
        // Le projet configure pyright : son mode s'applique.
        let v = python_configuration("basedpyright", &configured.join("x.py"), &configured);
        assert!(v["analysis"].get("typeCheckingMode").is_none(), "{v}");
        assert_eq!(v["analysis"]["autoImportCompletions"], false);
        // Sans venv : l'interpréteur par défaut ; les autres sections ne sont pas les nôtres.
        assert!(python_configuration("python", &plain.join("x.py"), &plain).is_null());
        assert!(python_configuration("intelephense", &plain.join("x.py"), &plain).is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hover_markdown() {
        let (sig, doc) = split_hover("__Foo::bar__\n\n```php\n<?php\npublic function bar(int $x): string { }\n```\n\nFait une chose.");
        assert_eq!(sig, "public function bar(int $x): string");
        assert!(doc.contains("Foo::bar") && doc.contains("Fait une chose."));
    }
}
