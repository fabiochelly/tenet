//! AI help on SQL: explain and fix an error, explain or optimize a query, write one from a French
//! request. Two providers: Claude through the local Claude Code CLI (the user's subscription, no
//! key), and Gemini through its REST API (key in a header, never in a URL nor in a message).
//! Answers stream as `AiEvent`s; a job can be cancelled. Only the structure of the base (DDL) is
//! ever sent, never data.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

pub const CLAUDE_DEFAULT_MODEL: &str = "sonnet";
/// Aliases the CLI understands.
pub const CLAUDE_MODELS: [&str; 3] = ["sonnet", "opus", "haiku"];
pub const GEMINI_DEFAULT_MODEL: &str = "gemini-2.5-flash";
const GEMINI_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";

/// Bytes of DDL sent at most; the rest is cut with a note.
pub const SCHEMA_MAX_BYTES: usize = 48 * 1024;

// ---------------------------------------------------------------- Tasks and prompts

/// What is asked. `schema`: CREATE statements of the tables involved (structure only).
#[derive(Clone, Debug, PartialEq)]
pub enum Task {
    /// `known_tables`: names of the base's tables, given when the query names one that does
    /// not exist (names only).
    ExplainError { sql: String, error: String, server_version: String, schema_ddl: Vec<String>, known_tables: Vec<String> },
    ExplainQuery { sql: String, schema: Vec<String> },
    Optimize { sql: String, explain_rows: String, schema: Vec<String> },
    FromFrench { request: String, schema: Vec<String> },
}

impl Task {
    pub fn label(&self) -> &'static str {
        match self {
            Task::ExplainError { .. } => "Expliquer et corriger l'erreur",
            Task::ExplainQuery { .. } => "Expliquer la requête",
            Task::Optimize { .. } => "Optimiser la requête",
            Task::FromFrench { .. } => "Écrire la requête",
        }
    }
}

/// A system prompt and the user's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub system: String,
    pub user: String,
}

const SYSTEM: &str = "Tu es un expert MySQL et MariaDB intégré à Tenet, un éditeur de code avec client SQL. \
Réponds toujours en français, de façon concise et précise, sans formule de politesse. \
Structure de ta réponse : d'abord une explication courte (quelques phrases ou une courte liste), \
puis exactement un seul bloc de code ```sql contenant la requête complète, prête à exécuter. \
N'ajoute aucun autre bloc de code. \
Seule la structure de la base (instructions CREATE) t'est fournie, jamais les données : \
ne suppose rien sur le contenu des tables. \
Si une information manque pour répondre avec certitude, dis-le en une phrase.";

fn push_schema(out: &mut String, ddl: &[String]) {
    let ddl: Vec<&str> = ddl.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if ddl.is_empty() {
        out.push_str("\n\nStructure : non fournie.");
        return;
    }
    out.push_str("\n\nStructure des tables concernées (structure uniquement, aucune donnée) :\n```sql\n");
    let mut used = 0;
    let mut cut = 0;
    for (i, d) in ddl.iter().enumerate() {
        if used + d.len() > SCHEMA_MAX_BYTES && i > 0 {
            cut = ddl.len() - i;
            break;
        }
        let d = if d.len() > SCHEMA_MAX_BYTES {
            let mut k = SCHEMA_MAX_BYTES;
            while !d.is_char_boundary(k) {
                k -= 1;
            }
            &d[..k]
        } else {
            d
        };
        out.push_str(d);
        if !d.ends_with(';') {
            out.push(';');
        }
        out.push_str("\n\n");
        used += d.len();
    }
    out.push_str("```");
    if cut > 0 {
        out.push_str(&format!("\n({cut} autre(s) table(s) omise(s) pour rester court.)"));
    }
}

fn push_sql(out: &mut String, title: &str, sql: &str) {
    out.push_str(title);
    out.push_str(" :\n```sql\n");
    out.push_str(sql.trim());
    out.push_str("\n```");
}

const FRENCH: &str = "Réponds toujours en français, de façon concise";

/// The prompt of a task, its answer in another language than French: `answer_language` is an
/// instruction such as "Answer in English.".
pub fn build_prompt_in(task: &Task, answer_language: &str) -> Prompt {
    let mut p = build_prompt(task);
    if !answer_language.trim().is_empty() && !answer_language.contains("français") {
        p.system = p.system.replacen(FRENCH, "Réponds de façon concise", 1);
        p.system.push(' ');
        p.system.push_str(answer_language.trim());
    }
    p
}

/// The tables a statement names (FROM, JOIN, UPDATE, INTO, TABLE), once each, without the
/// names of its WITH clauses: (database if written, table).
pub fn referenced_tables(sql: &str) -> Vec<(Option<String>, String)> {
    use crate::sql::lexer::{Kind, significant, unquote};
    let tokens = significant(sql);
    // `WITH a AS (…), b AS (…)`: a and b are not tables.
    let mut ctes: Vec<String> = Vec::new();
    for (i, t) in tokens.iter().enumerate() {
        if t.kind == Kind::Punct || !tokens.get(i + 1).is_some_and(|n| n.text(sql).eq_ignore_ascii_case("AS")) || !tokens.get(i + 2).is_some_and(|n| n.text(sql) == "(") {
            continue;
        }
        let before = i.checked_sub(1).map(|k| tokens[k].text(sql).to_ascii_uppercase());
        if matches!(before.as_deref(), Some("WITH" | "RECURSIVE" | ",")) {
            ctes.push(unquote(t.text(sql)).to_lowercase());
        }
    }
    let mut out: Vec<(Option<String>, String)> = Vec::new();
    for r in crate::sql::complete::table_refs(&tokens, sql) {
        if r.table.is_empty() || (r.db.is_none() && ctes.contains(&r.table.to_lowercase())) {
            continue;
        }
        let same = |o: &(Option<String>, String)| o.1.eq_ignore_ascii_case(&r.table) && o.0.as_deref().map(str::to_lowercase) == r.db.as_deref().map(str::to_lowercase);
        if !out.iter().any(same) {
            out.push((r.db, r.table));
        }
    }
    out
}

/// A CREATE statement as sent: the AUTO_INCREMENT counter (a hint of how many rows) taken out.
pub fn structure_only(create: &str) -> String {
    let mut out = String::with_capacity(create.len());
    let mut rest = create;
    while let Some(k) = rest.find(" AUTO_INCREMENT=") {
        out.push_str(&rest[..k]);
        let after = &rest[k + " AUTO_INCREMENT=".len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            out.push_str(" AUTO_INCREMENT=");
        }
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

/// The prompt of a task.
pub fn build_prompt(task: &Task) -> Prompt {
    let mut u = String::new();
    match task {
        Task::ExplainError { sql, error, server_version, schema_ddl, known_tables } => {
            u.push_str("Cette requête a échoué.");
            if !server_version.trim().is_empty() {
                u.push_str(&format!(" Serveur : {}.", server_version.trim()));
            }
            u.push_str("\n\n");
            push_sql(&mut u, "Requête", sql);
            u.push_str("\n\nErreur renvoyée par le serveur :\n```\n");
            u.push_str(error.trim());
            u.push_str("\n```");
            push_schema(&mut u, schema_ddl);
            if !known_tables.is_empty() {
                let mut names = String::new();
                for n in known_tables {
                    if names.len() + n.len() > 4000 {
                        names.push_str(", …");
                        break;
                    }
                    if !names.is_empty() {
                        names.push_str(", ");
                    }
                    names.push_str(n);
                }
                u.push_str(&format!("\n\nTables existantes de la base (noms seulement) : {names}"));
            }
            u.push_str("\n\nExplique la cause de l'erreur en quelques phrases, puis donne la requête corrigée dans un seul bloc ```sql.");
        }
        Task::ExplainQuery { sql, schema } => {
            push_sql(&mut u, "Requête", sql);
            push_schema(&mut u, schema);
            u.push_str("\n\nExplique ce que fait cette requête, étape par étape et brièvement, et signale ses pièges éventuels. \
                Termine par la requête, mise en forme et commentée si utile, dans un seul bloc ```sql.");
        }
        Task::Optimize { sql, explain_rows, schema } => {
            push_sql(&mut u, "Requête", sql);
            if !explain_rows.trim().is_empty() {
                u.push_str("\n\nRésultat de EXPLAIN :\n```\n");
                u.push_str(explain_rows.trim());
                u.push_str("\n```");
            }
            push_schema(&mut u, schema);
            u.push_str("\n\nPropose une version plus rapide de cette requête, au résultat identique. Explique brièvement les gains attendus \
                et les index utiles. Dans le bloc ```sql unique, mets d'abord les éventuels CREATE INDEX, puis la requête optimisée.");
        }
        Task::FromFrench { request, schema } => {
            u.push_str("Demande : ");
            u.push_str(request.trim());
            push_schema(&mut u, schema);
            u.push_str("\n\nÉcris la requête MySQL qui répond à cette demande. Explique-la en une ou deux phrases, puis donne-la dans un seul bloc ```sql.");
        }
    }
    Prompt { system: SYSTEM.to_string(), user: u }
}

/// The last ```sql (or ```mysql, ```mariadb) block of an answer, trimmed; None if there is none
/// or it is still open.
pub fn extract_sql(answer: &str) -> Option<String> {
    let mut last = None;
    let mut open: Option<(bool, String)> = None;
    for line in answer.lines() {
        let t = line.trim();
        match &mut open {
            None => {
                if let Some(lang) = t.strip_prefix("```") {
                    let lang = lang.trim().to_ascii_lowercase();
                    open = Some((matches!(lang.as_str(), "sql" | "mysql" | "mariadb"), String::new()));
                }
            }
            Some((is_sql, body)) => {
                if t.starts_with("```") && t.trim_start_matches('`').trim().is_empty() {
                    if *is_sql && !body.trim().is_empty() {
                        last = Some(body.trim().to_string());
                    }
                    open = None;
                } else {
                    body.push_str(line);
                    body.push('\n');
                }
            }
        }
    }
    last
}

// ---------------------------------------------------------------- Jobs and events

/// What a running answer reports. Exactly one `Done` or `Error` ends it (a cancel gives `Done`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiEvent {
    Delta(String),
    Done,
    Error(String),
}

type Sink = Arc<dyn Fn(AiEvent) + Send + Sync>;

#[derive(Default)]
struct JobInner {
    cancelled: AtomicBool,
    notify: tokio::sync::Notify,
    child: Mutex<Option<Child>>,
}

/// A running answer; `cancel` stops it (kills the CLI, drops the HTTP stream).
#[derive(Clone, Default)]
pub struct AiJob(Arc<JobInner>);

impl AiJob {
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        self.0.notify.notify_one();
        if let Ok(mut c) = self.0.child.lock()
            && let Some(child) = c.as_mut()
        {
            let _ = child.kill();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }
}

/// Who answers. `Debug` hides the key.
#[derive(Clone, PartialEq, Eq)]
pub enum Provider {
    Claude { model: String },
    Gemini { key: String, model: String },
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Provider::Claude { model } => write!(f, "Claude({model})"),
            Provider::Gemini { model, .. } => write!(f, "Gemini({model}, clé masquée)"),
        }
    }
}

impl Provider {
    pub fn label(&self) -> String {
        match self {
            Provider::Claude { model } => format!("Claude ({model}, abonnement Claude Code)"),
            Provider::Gemini { model, .. } => format!("Gemini ({model})"),
        }
    }
}

/// Runs a task; events arrive on `on_event` from another thread. Gemini runs on `rt`.
pub fn run(provider: &Provider, task: &Task, rt: &tokio::runtime::Handle, on_event: impl Fn(AiEvent) + Send + Sync + 'static) -> Result<AiJob, String> {
    let prompt = build_prompt(task);
    match provider {
        Provider::Claude { model } => run_claude(model, &prompt, on_event),
        Provider::Gemini { key, model } => run_gemini(rt, key, model, &prompt, on_event),
    }
}

// ---------------------------------------------------------------- Claude Code CLI

/// The `claude` executable: in PATH, else where the installer puts it.
pub fn find_claude() -> Option<PathBuf> {
    // Windows : claude.exe (installeur natif) ou claude.cmd (npm).
    let names: &[&str] = if cfg!(windows) { &["claude.exe", "claude.cmd"] } else { &["claude"] };
    let in_path = std::env::var_os("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>());
    let h = crate::config::home_dir();
    let usual = [h.join(".local/bin"), h.join(".claude/local"), h.join(".npm-global/bin")];
    in_path.chain(usual).flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| is_executable(p))
}

fn is_executable(p: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    p.is_file()
}

pub const CLAUDE_MISSING: &str = "Claude Code est introuvable : installez-le (commande « claude ») et connectez-vous avec votre abonnement, \
ou choisissez Gemini dans les réglages.";

/// The arguments of a one-shot, tool-less, unsaved answer streamed as JSON lines.
pub fn claude_args(model: &str, system: &str) -> Vec<String> {
    let model = if model.trim().is_empty() { CLAUDE_DEFAULT_MODEL } else { model.trim() };
    [
        "-p",
        "--no-session-persistence",
        "--tools",
        "",
        "--strict-mcp-config",
        "--model",
        model,
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--system-prompt",
        system,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Reads the CLI's stream-json lines.
#[derive(Default)]
pub struct ClaudeStream {
    streamed: bool,
    finished: bool,
}

impl ClaudeStream {
    /// Events of one line (unknown lines give none). After a `result`, `finished()` is true.
    pub fn feed(&mut self, line: &str) -> Vec<AiEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { return Vec::new() };
        match v["type"].as_str() {
            Some("stream_event") => {
                let ev = &v["event"];
                if ev["type"] == "content_block_delta" && ev["delta"]["type"] == "text_delta"
                    && let Some(t) = ev["delta"]["text"].as_str()
                    && !t.is_empty()
                {
                    self.streamed = true;
                    return vec![AiEvent::Delta(t.to_string())];
                }
                Vec::new()
            }
            // The whole message: only when no partial ones came.
            Some("assistant") if !self.streamed => {
                let text: String = v["message"]["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "text").filter_map(|c| c["text"].as_str()).collect();
                if text.is_empty() {
                    return Vec::new();
                }
                self.streamed = true;
                vec![AiEvent::Delta(text)]
            }
            Some("result") => {
                self.finished = true;
                let text = v["result"].as_str().unwrap_or_default();
                let failed = v["is_error"].as_bool().unwrap_or(false) || v["subtype"].as_str().is_some_and(|s| s != "success");
                if failed {
                    let why = if text.is_empty() { v["subtype"].as_str().unwrap_or("erreur inconnue") } else { text };
                    return vec![AiEvent::Error(format!("Claude : {why}"))];
                }
                let mut out = Vec::new();
                if !self.streamed && !text.is_empty() {
                    out.push(AiEvent::Delta(text.to_string()));
                }
                out.push(AiEvent::Done);
                out
            }
            _ => Vec::new(),
        }
    }

    pub fn finished(&self) -> bool {
        self.finished
    }
}

/// Starts `claude` on the prompt; events come from a reader thread.
pub fn run_claude(model: &str, prompt: &Prompt, on_event: impl Fn(AiEvent) + Send + Sync + 'static) -> Result<AiJob, String> {
    let bin = find_claude().ok_or_else(|| CLAUDE_MISSING.to_string())?;
    let mut cmd = Command::new(&bin);
    cmd.args(claude_args(model, &prompt.system))
        // Not a nested Claude Code session, whoever launched Tenet.
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        // No project instructions (CLAUDE.md) picked up from where Tenet was started.
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => CLAUDE_MISSING.to_string(),
        _ => format!("Impossible de lancer Claude Code ({}) : {e}", bin.display()),
    })?;
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let job = AiJob::default();
    *job.0.child.lock().unwrap() = Some(child);
    let sink: Sink = Arc::new(on_event);
    let user = prompt.user.clone();
    std::thread::spawn(move || {
        if let Some(mut s) = stdin.take() {
            let _ = s.write_all(user.as_bytes());
        }
    });
    let err_text = Arc::new(Mutex::new(String::new()));
    if let Some(mut e) = stderr {
        let err_text = err_text.clone();
        std::thread::spawn(move || {
            let mut s = String::new();
            let _ = e.read_to_string(&mut s);
            *err_text.lock().unwrap() = s;
        });
    }
    let j = job.clone();
    std::thread::spawn(move || {
        let mut parser = ClaudeStream::default();
        let mut ended = false;
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                for ev in parser.feed(&line) {
                    if j.is_cancelled() {
                        break;
                    }
                    ended |= matches!(ev, AiEvent::Done | AiEvent::Error(_));
                    sink(ev);
                }
            }
        }
        let child = j.0.child.lock().unwrap().take();
        let status = child.map(|mut c| c.wait());
        if ended {
            return;
        }
        if j.is_cancelled() {
            sink(AiEvent::Done);
            return;
        }
        // Give the stderr reader a moment to finish.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let err = err_text.lock().unwrap().trim().to_string();
        let tail: String = err.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
        let msg = match status {
            Some(Ok(s)) if !tail.is_empty() => format!("Claude Code s'est arrêté ({s}) : {tail}"),
            Some(Ok(s)) => format!("Claude Code s'est arrêté sans réponse ({s})."),
            Some(Err(e)) => format!("Claude Code : {e}"),
            None => "Claude Code s'est arrêté sans réponse.".to_string(),
        };
        sink(AiEvent::Error(msg));
    });
    Ok(job)
}

// ---------------------------------------------------------------- Gemini

/// A Gemini model that can generate content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeminiModel {
    /// Id for the URL, without "models/" (e.g. "gemini-2.5-flash").
    pub id: String,
    pub display_name: String,
    pub description: String,
}

fn gemini_model_id(model: &str) -> Result<String, String> {
    let m = model.trim().trim_start_matches("models/");
    let m = if m.is_empty() { GEMINI_DEFAULT_MODEL } else { m };
    if m.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')) {
        Ok(m.to_string())
    } else {
        Err(format!("Nom de modèle Gemini invalide : {m}"))
    }
}

fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Client HTTP : {e}"))
}

/// The JSON body of a streamed generation.
pub fn gemini_body(prompt: &Prompt) -> Value {
    serde_json::json!({
        "systemInstruction": { "parts": [{ "text": prompt.system }] },
        "contents": [{ "role": "user", "parts": [{ "text": prompt.user }] }],
        "generationConfig": { "temperature": 0.2 }
    })
}

/// A Gemini error, key scrubbed in case the server echoes it.
fn gemini_error(status: reqwest::StatusCode, body: &str, key: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let e = if v.is_array() { &v[0]["error"] } else { &v["error"] };
    let msg = e["message"].as_str().map(str::to_string).unwrap_or_else(|| body.chars().take(300).collect());
    let msg = match status.as_u16() {
        400 if msg.contains("API key") => format!("clé d'API refusée ({msg})"),
        401 | 403 => format!("accès refusé, vérifiez la clé d'API ({msg})"),
        404 => format!("modèle introuvable ({msg})"),
        429 => format!("quota dépassé, réessayez plus tard ({msg})"),
        _ => msg,
    };
    scrub(&format!("Gemini : {msg} [HTTP {}]", status.as_u16()), key)
}

fn scrub(s: &str, key: &str) -> String {
    if key.len() >= 4 { s.replace(key, "***") } else { s.to_string() }
}

/// Reads the `data:` lines of the SSE stream, whatever the chunk boundaries.
#[derive(Default)]
pub struct GeminiStream {
    buf: Vec<u8>,
}

impl GeminiStream {
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<AiEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=nl).collect();
            out.extend(Self::line(&String::from_utf8_lossy(&line)));
        }
        out
    }

    /// What is left when the stream ends.
    pub fn finish(&mut self) -> Vec<AiEvent> {
        let rest = String::from_utf8_lossy(&std::mem::take(&mut self.buf)).to_string();
        Self::line(&rest)
    }

    fn line(line: &str) -> Vec<AiEvent> {
        let Some(data) = line.trim_end_matches(['\r', '\n']).strip_prefix("data:") else { return Vec::new() };
        let Ok(v) = serde_json::from_str::<Value>(data.trim()) else { return Vec::new() };
        if let Some(m) = v["error"]["message"].as_str() {
            return vec![AiEvent::Error(format!("Gemini : {m}"))];
        }
        if let Some(r) = v["promptFeedback"]["blockReason"].as_str() {
            return vec![AiEvent::Error(format!("Gemini a refusé la demande ({r})."))];
        }
        let cand = &v["candidates"][0];
        let text: String = cand["content"]["parts"].as_array().into_iter().flatten().filter(|p| p["thought"] != true).filter_map(|p| p["text"].as_str()).collect();
        let mut out = Vec::new();
        if !text.is_empty() {
            out.push(AiEvent::Delta(text));
        }
        if let Some(r) = cand["finishReason"].as_str()
            && matches!(r, "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII")
        {
            out.push(AiEvent::Error(format!("Gemini a interrompu la réponse ({r}).")));
        }
        out
    }
}

/// Streams an answer from Gemini on `rt`.
pub fn run_gemini(rt: &tokio::runtime::Handle, key: &str, model: &str, prompt: &Prompt, on_event: impl Fn(AiEvent) + Send + Sync + 'static) -> Result<AiJob, String> {
    if key.trim().is_empty() {
        return Err("Aucune clé d'API Gemini : renseignez-la dans les réglages.".into());
    }
    let model = gemini_model_id(model)?;
    let key = key.trim().to_string();
    let body = gemini_body(prompt);
    let job = AiJob::default();
    let j = job.clone();
    let sink: Sink = Arc::new(on_event);
    rt.spawn(async move {
        let work = gemini_stream(&key, &model, &body, &sink);
        let result = tokio::select! {
            r = work => r,
            _ = j.0.notify.notified() => Ok(()),
        };
        match result {
            _ if j.is_cancelled() => sink(AiEvent::Done),
            Ok(()) => sink(AiEvent::Done),
            Err(e) => sink(AiEvent::Error(scrub(&e, &key))),
        }
    });
    Ok(job)
}

/// The stream itself: Ok when it ended normally; an in-stream error is returned as Err.
async fn gemini_stream(key: &str, model: &str, body: &Value, sink: &Sink) -> Result<(), String> {
    let url = format!("{GEMINI_BASE}/models/{model}:streamGenerateContent?alt=sse");
    let mut resp = client()?
        .post(&url)
        .header("x-goog-api-key", key)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| format!("Gemini injoignable : {}", e.without_url()))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(gemini_error(status, &text, key));
    }
    let mut parser = GeminiStream::default();
    let emit = |events: Vec<AiEvent>| -> Result<(), String> {
        for ev in events {
            match ev {
                AiEvent::Error(e) => return Err(e),
                other => sink(other),
            }
        }
        Ok(())
    };
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => emit(parser.feed(&chunk))?,
            Ok(None) => break,
            Err(e) => return Err(format!("Gemini : flux interrompu ({})", e.without_url())),
        }
    }
    emit(parser.finish())
}

/// Models of the key that support generateContent, by name.
pub async fn list_models(key: &str) -> Result<Vec<GeminiModel>, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Aucune clé d'API Gemini.".into());
    }
    let client = client()?;
    let mut out = Vec::new();
    let mut page: Option<String> = None;
    for _ in 0..20 {
        let mut url = format!("{GEMINI_BASE}/models?pageSize=1000");
        if let Some(p) = &page {
            // Tokens are URL-safe base64; anything else is encoded.
            url.push_str("&pageToken=");
            for b in p.bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    url.push(b as char);
                } else {
                    url.push_str(&format!("%{b:02X}"));
                }
            }
        }
        let req = client.get(url).header("x-goog-api-key", key);
        let resp = req.send().await.map_err(|e| scrub(&format!("Gemini injoignable : {}", e.without_url()), key))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| scrub(&format!("Gemini : {}", e.without_url()), key))?;
        if !status.is_success() {
            return Err(gemini_error(status, &text, key));
        }
        let (models, next) = parse_models(&text)?;
        out.extend(models);
        match next {
            Some(n) => page = Some(n),
            None => break,
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// One page of GET /models: the models supporting generateContent, and the next page token.
pub fn parse_models(json: &str) -> Result<(Vec<GeminiModel>, Option<String>), String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("Gemini : réponse illisible ({e})"))?;
    let models = v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["supportedGenerationMethods"].as_array().is_some_and(|a| a.iter().any(|x| x == "generateContent")))
        .filter_map(|m| {
            let id = m["name"].as_str()?.trim_start_matches("models/").to_string();
            Some(GeminiModel {
                display_name: m["displayName"].as_str().unwrap_or(&id).to_string(),
                description: m["description"].as_str().unwrap_or_default().to_string(),
                id,
            })
        })
        .collect();
    let next = v["nextPageToken"].as_str().filter(|s| !s.is_empty()).map(str::to_string);
    Ok((models, next))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_explain_error() {
        let t = Task::ExplainError {
            sql: "SELEC * FROM clients".into(),
            error: "You have an error in your SQL syntax".into(),
            server_version: "8.0.36".into(),
            schema_ddl: vec!["CREATE TABLE `clients` (`id` int)".into(), "  ".into()],
            known_tables: vec![],
        };
        let p = build_prompt(&t);
        assert!(p.system.contains("français"));
        assert!(p.system.contains("exactement un seul bloc de code ```sql"));
        assert!(p.system.contains("jamais les données"));
        assert!(p.user.contains("Serveur : 8.0.36."));
        assert!(p.user.contains("```sql\nSELEC * FROM clients\n```"));
        assert!(p.user.contains("You have an error in your SQL syntax"));
        assert!(p.user.contains("CREATE TABLE `clients` (`id` int);"));
        assert!(p.user.contains("aucune donnée"));
        // The prompt has no answer block to extract.
        assert_eq!(extract_sql(&p.user).as_deref(), Some("CREATE TABLE `clients` (`id` int);"));
    }

    #[test]
    fn prompt_explain_error_with_tables_and_language() {
        let sql = "SELECT c.nom, f.total FROM clients c JOIN shop.factures AS f ON f.client = c.id WHERE c.id IN (SELECT client FROM `avoirs`)";
        let tables = referenced_tables(sql);
        assert_eq!(tables, vec![(None, "clients".to_string()), (Some("shop".to_string()), "factures".to_string()), (None, "avoirs".to_string())]);
        // WITH names are not tables; a table named twice comes once.
        let with = "WITH r AS (SELECT * FROM ventes), s AS (SELECT 1) SELECT * FROM r JOIN ventes v ON 1 JOIN Ventes w ON 1";
        assert_eq!(referenced_tables(with), vec![(None, "ventes".to_string())]);
        assert_eq!(referenced_tables("UPDATE stock SET n = 1"), vec![(None, "stock".to_string())]);
        assert_eq!(referenced_tables("INSERT INTO log (a) VALUES (1)"), vec![(None, "log".to_string())]);
        assert!(referenced_tables("SELECT 1").is_empty());
        let t = Task::ExplainError {
            sql: sql.into(),
            error: "Table 'shop.avoirs' doesn't exist".into(),
            server_version: "11.4.2-MariaDB".into(),
            schema_ddl: vec![structure_only("CREATE TABLE `clients` (\n  `id` int NOT NULL AUTO_INCREMENT\n) ENGINE=InnoDB AUTO_INCREMENT=4521 DEFAULT CHARSET=utf8mb4")],
            known_tables: vec!["clients".into(), "factures".into(), "avoir".into()],
        };
        let p = build_prompt_in(&t, "Answer in English.");
        assert!(p.system.ends_with("Answer in English."));
        assert!(!p.system.contains("en français"));
        assert!(p.user.contains("Serveur : 11.4.2-MariaDB."));
        assert!(p.user.contains("Table 'shop.avoirs' doesn't exist"));
        assert!(p.user.contains("`id` int NOT NULL AUTO_INCREMENT\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;"), "{}", p.user);
        assert!(!p.user.contains("4521"));
        assert!(p.user.contains("(noms seulement) : clients, factures, avoir"));
        // French stays French.
        assert!(build_prompt_in(&t, "Réponds en français.").system.contains("Réponds toujours en français"));
    }

    #[test]
    fn prompt_other_tasks() {
        let p = build_prompt(&Task::ExplainQuery { sql: "SELECT 1".into(), schema: vec![] });
        assert!(p.user.contains("Structure : non fournie."));
        let p = build_prompt(&Task::Optimize { sql: "SELECT * FROM t WHERE a = 1".into(), explain_rows: "1 SIMPLE t ALL".into(), schema: vec!["CREATE TABLE t (a int);".into()] });
        assert!(p.user.contains("Résultat de EXPLAIN"));
        assert!(p.user.contains("CREATE INDEX"));
        assert!(!p.user.contains(";;"));
        let p = build_prompt(&Task::FromFrench { request: "les 10 derniers clients".into(), schema: vec![] });
        assert!(p.user.starts_with("Demande : les 10 derniers clients"));
        // Large schemas are cut.
        let big: Vec<String> = (0..100).map(|i| format!("CREATE TABLE t{i} ({})", "c int, ".repeat(200))).collect();
        let p = build_prompt(&Task::ExplainQuery { sql: "SELECT 1".into(), schema: big });
        assert!(p.user.len() < SCHEMA_MAX_BYTES + 2000);
        assert!(p.user.contains("omise(s)"));
    }

    #[test]
    fn extracts_last_sql_block() {
        let a = "Explication.\n```sql\nSELECT 1;\n```\nPuis :\n```SQL\nSELECT *\nFROM t;\n```\nFin.";
        assert_eq!(extract_sql(a).as_deref(), Some("SELECT *\nFROM t;"));
        assert_eq!(extract_sql("```\nnot sql\n```"), None);
        assert_eq!(extract_sql("```sql\nSELECT 1"), None, "still open");
        assert_eq!(extract_sql("```mysql\n  SELECT 2  \n```"), Some("SELECT 2".into()));
        assert_eq!(extract_sql("```sql\n```"), None);
        assert_eq!(extract_sql("```sql\nSELECT 1;\n```\n```text\nx\n```"), Some("SELECT 1;".into()));
        assert_eq!(extract_sql("rien"), None);
    }

    #[test]
    fn claude_stream_json() {
        let mut p = ClaudeStream::default();
        assert!(p.feed(r#"{"type":"system","subtype":"init","model":"sonnet"}"#).is_empty());
        assert_eq!(
            p.feed(r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Bon"}}}"#),
            vec![AiEvent::Delta("Bon".into())]
        );
        assert!(p.feed(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Bonjour"}]}}"#).is_empty(), "already streamed");
        assert_eq!(p.feed(r#"{"type":"result","subtype":"success","is_error":false,"result":"Bonjour"}"#), vec![AiEvent::Done]);
        assert!(p.finished());
        // Without partial messages: the whole message.
        let mut p = ClaudeStream::default();
        assert_eq!(p.feed(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"A"},{"type":"text","text":"B"}]}}"#), vec![AiEvent::Delta("AB".into())]);
        // Only a result.
        let mut p = ClaudeStream::default();
        assert_eq!(p.feed(r#"{"type":"result","subtype":"success","result":"X"}"#), vec![AiEvent::Delta("X".into()), AiEvent::Done]);
        let mut p = ClaudeStream::default();
        assert_eq!(p.feed(r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in"}"#), vec![AiEvent::Error("Claude : Not logged in".into())]);
        assert!(p.feed("pas du json").is_empty());
    }

    #[test]
    fn claude_arguments() {
        let a = claude_args("", "SYS");
        let pos = |s: &str| a.iter().position(|x| x == s).unwrap();
        assert_eq!(a[pos("--model") + 1], "sonnet");
        assert_eq!(a[pos("--tools") + 1], "");
        assert_eq!(a[pos("--output-format") + 1], "stream-json");
        assert_eq!(a[pos("--system-prompt") + 1], "SYS");
        assert!(a.contains(&"--verbose".to_string()) && a.contains(&"--no-session-persistence".to_string()) && a.contains(&"-p".to_string()));
    }

    #[test]
    fn gemini_sse() {
        let mut s = GeminiStream::default();
        let ev1 = r#"data: {"candidates":[{"content":{"parts":[{"text":"Bon"}],"role":"model"}}]}"#;
        let ev2 = r#"data: {"candidates":[{"content":{"parts":[{"text":"jour é"}]},"finishReason":"STOP"}]}"#;
        let all = format!("{ev1}\r\n\r\n{ev2}\r\n\r\n");
        let bytes = all.as_bytes();
        let mut got = Vec::new();
        // Chunks cut anywhere, even inside a UTF-8 character.
        for chunk in bytes.chunks(7) {
            got.extend(s.feed(chunk));
        }
        got.extend(s.finish());
        assert_eq!(got, vec![AiEvent::Delta("Bon".into()), AiEvent::Delta("jour é".into())]);
        let mut s = GeminiStream::default();
        assert_eq!(s.feed(b"data: {\"promptFeedback\":{\"blockReason\":\"SAFETY\"}}\n"), vec![AiEvent::Error("Gemini a refusé la demande (SAFETY).".into())]);
        let mut s = GeminiStream::default();
        assert!(s.feed(b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"reflexion\",\"thought\":true}]}}]}\n").is_empty());
    }

    #[test]
    fn gemini_models_and_errors() {
        let page = r#"{"models":[
            {"name":"models/gemini-2.5-flash","displayName":"Gemini 2.5 Flash","supportedGenerationMethods":["generateContent","countTokens"]},
            {"name":"models/text-embedding-004","supportedGenerationMethods":["embedContent"]}
        ],"nextPageToken":"abc"}"#;
        let (m, next) = parse_models(page).unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].id, "gemini-2.5-flash");
        assert_eq!(m[0].display_name, "Gemini 2.5 Flash");
        assert_eq!(next.as_deref(), Some("abc"));
        assert_eq!(gemini_model_id("models/gemini-2.5-pro").unwrap(), "gemini-2.5-pro");
        assert_eq!(gemini_model_id("").unwrap(), GEMINI_DEFAULT_MODEL);
        assert!(gemini_model_id("x/../y?key=1").is_err());
        let key = "AIzaSECRETKEY123";
        let e = gemini_error(reqwest::StatusCode::BAD_REQUEST, &format!(r#"{{"error":{{"code":400,"message":"API key not valid: {key}","status":"INVALID_ARGUMENT"}}}}"#), key);
        assert!(!e.contains(key) && e.contains("clé d'API refusée") && e.contains("HTTP 400"), "{e}");
        let dbg = format!("{:?}", Provider::Gemini { key: key.into(), model: "m".into() });
        assert!(!dbg.contains(key));
        let body = gemini_body(&Prompt { system: "S".into(), user: "U".into() });
        assert_eq!(body["contents"][0]["parts"][0]["text"], "U");
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "S");
    }

    #[test]
    fn gemini_without_key() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let err = run_gemini(rt.handle(), " ", "", &Prompt { system: String::new(), user: String::new() }, |_| {}).err().unwrap();
        assert!(err.contains("clé"));
    }

    /// One real, tiny call through the user's subscription: `cargo test -- --ignored claude_live`.
    #[test]
    #[ignore]
    fn claude_live() {
        let (tx, rx) = std::sync::mpsc::channel();
        let prompt = Prompt { system: "Réponds en un mot.".into(), user: "Quel mot-clé SQL lit des lignes ? Un seul mot.".into() };
        let _job = run_claude("haiku", &prompt, move |ev| {
            let _ = tx.send(ev);
        })
        .unwrap();
        let mut text = String::new();
        loop {
            match rx.recv_timeout(std::time::Duration::from_secs(120)).unwrap() {
                AiEvent::Delta(d) => text.push_str(&d),
                AiEvent::Done => break,
                AiEvent::Error(e) => panic!("{e}"),
            }
        }
        eprintln!("réponse : {text}");
        assert!(text.to_uppercase().contains("SELECT"), "{text}");
    }
}
