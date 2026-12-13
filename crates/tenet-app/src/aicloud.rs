//! Autocomplétion par une IA distante (réglage `ai_completion_provider`) : Gemini (clé de l'API)
//! ou Claude (programme `claude`, abonnement de l'utilisateur, sans clé).
//!
//! Seul un court extrait part : quelques dizaines de lignes avant le curseur, une quinzaine
//! après, le chemin relatif et le langage ; jamais le fichier entier. Le message système est
//! fixe (le cache de prompt du fournisseur resservant d'une demande à l'autre).
//!
//! Claude : lancer `claude -p` coûte environ 1,5 s ; un processus déjà démarré, qui attend sa
//! demande sur l'entrée standard (`--input-format stream-json`), répond en 1,1 s. Un processus
//! de réserve attend donc toujours ; chaque demande prend la réserve (un processus par demande :
//! le contexte ne s'accumule pas) et une nouvelle se prépare aussitôt. Une frappe pendant la
//! demande tue le processus qui répond. Tous sont des enfants de tenet, tués avec lui.
//!
//! Un échec (clé absente, programme introuvable, quota) est signalé une fois, puis plus aucune
//! demande ne part pendant un moment ; jamais de repli silencieux vers un autre fournisseur.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::ai::{Answer, Request};
use crate::i18n::{t, tr};

/// Modèle Claude par défaut : le plus rapide.
pub const DEFAULT_CLAUDE_MODEL: &str = "haiku";

/// Bornes de l'extrait envoyé : avant le curseur, après.
const PREFIX_LINES: usize = 60;
const PREFIX_CHARS: usize = 4000;
const SUFFIX_LINES: usize = 15;
const SUFFIX_CHARS: usize = 1000;
/// Marqueur du curseur dans l'extrait.
const CURSOR: &str = "<CURSOR>";

/// Le message système : court, fixe, en anglais (le nombre de lignes est dans la demande).
pub const SYSTEM: &str = "You are a code completion engine. The user sends an excerpt of a file with a <CURSOR> marker. Reply with only the code to insert at <CURSOR>: no markdown, no explanation, never repeat the code before or after the cursor, keep the file's indentation, at most the number of lines asked. If nothing fits, reply with nothing.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Local,
    Gemini,
    Claude,
}

impl Provider {
    /// La valeur du réglage ; inconnue ou vide : le modèle local.
    pub fn from_setting(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "gemini" => Self::Gemini,
            "claude" => Self::Claude,
            _ => Self::Local,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Local => "Tenet",
            Self::Gemini => "Gemini",
            Self::Claude => "Claude",
        }
    }
}

/// Le fournisseur distant et son modèle.
#[derive(Clone, Debug)]
pub enum Config {
    Gemini(crate::gemini::Config),
    Claude(String),
}

impl Config {
    /// Celui des réglages (aucun : l'autocomplétion est locale).
    pub fn from_settings(s: &crate::settings::Settings) -> Option<Self> {
        let or = |v: &str, d: &str| if v.trim().is_empty() { d.to_string() } else { v.trim().to_string() };
        match Provider::from_setting(&s.ai_completion_provider) {
            Provider::Local => None,
            Provider::Gemini => {
                let key = if s.gemini_key.trim().is_empty() { std::env::var("GEMINI_API_KEY").unwrap_or_default() } else { s.gemini_key.trim().to_string() };
                Some(Self::Gemini(crate::gemini::Config { key, model: or(&s.gemini_completion_model, crate::gemini::DEFAULT_MODEL) }))
            }
            Provider::Claude => Some(Self::Claude(or(&s.claude_completion_model, DEFAULT_CLAUDE_MODEL))),
        }
    }

    pub fn provider(&self) -> Provider {
        match self {
            Self::Gemini(_) => Provider::Gemini,
            Self::Claude(_) => Provider::Claude,
        }
    }
}

// ---- Extrait envoyé et nettoyage de la réponse --------------------------------------------------

/// La fin du préfixe : au plus `PREFIX_LINES` lignes et `PREFIX_CHARS` caractères, coupée en
/// début de ligne quand c'est possible.
pub fn bound_prefix(prefix: &str) -> &str {
    let mut start = prefix.rmatch_indices('\n').nth(PREFIX_LINES).map_or(0, |(i, _)| i + 1);
    if prefix.len() - start > PREFIX_CHARS {
        let mut min = prefix.len() - PREFIX_CHARS;
        while !prefix.is_char_boundary(min) {
            min += 1;
        }
        // Le premier début de ligne dans la borne ; sinon (ligne géante) au caractère.
        start = prefix[min..].find('\n').map_or(min, |j| min + j + 1);
    }
    &prefix[start..]
}

/// Le début du suffixe : au plus `SUFFIX_LINES` lignes et `SUFFIX_CHARS` caractères.
pub fn bound_suffix(suffix: &str) -> &str {
    let mut end = suffix.len();
    if let Some((i, _)) = suffix.match_indices('\n').nth(SUFFIX_LINES - 1) {
        end = i;
    }
    if end > SUFFIX_CHARS {
        let mut max = SUFFIX_CHARS;
        while !suffix.is_char_boundary(max) {
            max -= 1;
        }
        // La dernière fin de ligne dans la borne ; sinon (ligne géante) au caractère.
        end = suffix[..max].rfind('\n').filter(|&i| i > 0).unwrap_or(max);
    }
    &suffix[..end]
}

/// La demande : chemin, langage, lignes au plus, puis l'extrait avec le marqueur du curseur.
pub fn prompt(path: &str, lang: &str, prefix: &str, suffix: &str, max_lines: usize) -> String {
    let path = if path.is_empty() { "untitled" } else { path };
    format!("{path} ({lang}), max {max_lines} lines\n{prefix}{CURSOR}{suffix}")
}

/// Une ligne « parlante » : au moins trois lettres ou chiffres (pas une accolade seule).
fn telling(s: &str) -> bool {
    s.chars().filter(|c| c.is_alphanumeric()).count() >= 3
}

/// La réponse reprend la fin de la ligne déjà écrite avant le curseur (`return $this->get` →
/// `$this->getName();`) : l'octet de la réponse où commence le texte nouveau. La plus longue
/// reprise, partant du début d'un mot de la ligne, d'au moins deux caractères, comparée sans
/// tenir compte des espaces (`$total=` pour `$total = `).
fn line_overlap(before: &str, reply: &str) -> Option<usize> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let body_at = reply.len() - reply.trim_start().len();
    let starts = before.char_indices().filter(|&(i, c)| !c.is_whitespace() && before[..i].chars().next_back().is_none_or(|p| !ident(p) || !ident(c)));
    for (s, _) in starts {
        let tail = &before[s..];
        if tail.chars().filter(|c| !c.is_whitespace()).count() < 2 {
            break;
        }
        let mut want = tail.chars().filter(|c| !c.is_whitespace()).peekable();
        let mut end = None;
        for (i, c) in reply[body_at..].char_indices() {
            if c.is_whitespace() {
                continue;
            }
            match want.next() {
                Some(w) if w == c => {
                    if want.peek().is_none() {
                        end = Some(body_at + i + c.len_utf8());
                        break;
                    }
                }
                _ => break,
            }
        }
        if let Some(end) = end {
            // Les espaces tapés à la fin de la ligne ne sont pas redonnés.
            let mut cut = end;
            if tail.ends_with([' ', '\t']) {
                cut += reply[end..].len() - reply[end..].trim_start_matches([' ', '\t']).len();
            }
            return Some(cut);
        }
    }
    None
}

/// La réponse, prête à proposer : sans clôtures ```, sans ce qui recopie la fin du préfixe ni
/// le début du suffixe, `max_lines` lignes au plus. Vide : pas de proposition.
pub fn clean_reply(reply: &str, prefix: &str, suffix: &str, max_lines: usize) -> String {
    let mut text = reply.replace("\r\n", "\n").replace(CURSOR, "");
    // Clôtures Markdown, malgré la consigne.
    if text.trim_start().starts_with("```") {
        let t = text.trim_start();
        text = t.find('\n').map(|i| t[i + 1..].to_string()).unwrap_or_default();
    }
    // Réponse entre accents graves, à la Markdown (`…`) : le code seul.
    {
        let t = text.trim();
        if t.len() >= 2 && t.starts_with('`') && t.ends_with('`') && !t.starts_with("``") && t.matches('`').count() == 2 {
            text = t[1..t.len() - 1].to_string();
        }
    }
    let trimmed = text.trim_end();
    if trimmed.ends_with("```") {
        text = trimmed[..trimmed.len() - 3].trim_end_matches([' ', '\t']).trim_end_matches('\n').to_string();
    }
    // La ligne du curseur, déjà écrite avant lui.
    let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
    let before = &prefix[line_start..];
    // Recopie de la fin du préfixe (des lignes entières, ou le début de la ligne du curseur) :
    // la plus longue reprise, comparée sans l'indentation.
    let starts: Vec<usize> = std::iter::once(0).chain(prefix.match_indices('\n').map(|(i, _)| i + 1)).filter(|&s| s >= prefix.len().saturating_sub(PREFIX_CHARS)).collect();
    let mut stripped = false;
    for &s in starts.iter().rev().take(12).collect::<Vec<_>>().iter().rev() {
        let tail = prefix[*s..].trim_start();
        if tail.trim().is_empty() || !(telling(tail) || tail.contains('\n')) {
            continue;
        }
        let body = text.trim_start();
        if let Some(rest) = body.strip_prefix(tail) {
            text = rest.to_string();
            stripped = true;
            break;
        }
    }
    // Reprise d'une partie seulement de la ligne du curseur, ou avec d'autres espaces.
    if !stripped && let Some(cut) = line_overlap(before, &text) {
        text = text[cut..].to_string();
    }
    // Curseur après l'indentation seule : la réponse ne la redonne pas.
    if before.chars().all(|c| c == ' ' || c == '\t') && !before.is_empty() {
        let lead = text.len() - text.trim_start_matches([' ', '\t']).len();
        text.drain(..lead);
    }
    // Le reste de la ligne du curseur, déjà là après lui (« ) », « ); », « } ») : retiré de la fin.
    let rest = suffix.split('\n').next().unwrap_or("").trim();
    if !rest.is_empty() {
        let end = text.trim_end();
        if let Some(cut) = end.strip_suffix(rest) {
            text = cut.trim_end_matches([' ', '\t']).to_string();
        }
    }
    // Les lignes suivantes, recopiées à la fin de la réponse : retirées.
    let next: Vec<&str> = suffix.split('\n').skip(1).map(str::trim).filter(|l| !l.is_empty()).take(SUFFIX_LINES).collect();
    let mut lines: Vec<&str> = text.split('\n').collect();
    while lines.len() > 1 && lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let mut best = 0;
    for m in 1..=next.len().min(lines.len().saturating_sub(1)) {
        let tail = &lines[lines.len() - m..];
        if tail.iter().zip(&next[..m]).all(|(a, b)| a.trim() == *b) && (m >= 2 || telling(next[0])) {
            best = m;
        }
    }
    lines.truncate(lines.len() - best);
    let text = crate::ai::cut_lines(&lines.join("\n"), max_lines.max(1));
    let text = text.trim_end();
    if text.trim().is_empty() { String::new() } else { text.to_string() }
}

// ---- Claude : sortie stream-json ---------------------------------------------------------------

/// Ce qu'une ligne de `--output-format stream-json` apprend.
#[derive(Debug, PartialEq)]
pub enum Line {
    /// Le message final : le texte, ou l'erreur.
    Result(Result<String, String>),
    Other,
}

pub fn parse_line(line: &str) -> Line {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { return Line::Other };
    if v.get("type").and_then(|t| t.as_str()) != Some("result") {
        return Line::Other;
    }
    let text = v.get("result").and_then(|r| r.as_str()).unwrap_or("").to_string();
    let error = v.get("is_error").and_then(|e| e.as_bool()) == Some(true) || v.get("subtype").and_then(|s| s.as_str()).is_some_and(|s| s != "success");
    if error {
        let status = v.get("api_error_status").and_then(|s| s.as_u64());
        let why = if text.is_empty() { v.get("subtype").and_then(|s| s.as_str()).unwrap_or("erreur").to_string() } else { text };
        return Line::Result(Err(match status {
            Some(s) => format!("{why} ({s})"),
            None => why,
        }));
    }
    Line::Result(Ok(text))
}

/// La ligne JSON d'une demande (`--input-format stream-json`).
pub fn user_line(text: &str) -> String {
    serde_json::json!({ "type": "user", "message": { "role": "user", "content": text } }).to_string()
}

/// Un processus `claude` lancé, sa sortie d'erreur lue à côté.
struct Proc {
    child: Child,
    err: Arc<Mutex<String>>,
    born: Instant,
}

fn spawn_claude(model: &str) -> Result<Proc, String> {
    // Un dossier vide à part : aucun CLAUDE.md ni réglage de projet.
    let dir = std::env::temp_dir().join("tenet-claude-complete");
    let _ = std::fs::create_dir_all(&dir);
    let mut cmd = crate::platform::command("claude");
    // Pas de --bare : il interdit la connexion par l'abonnement.
    cmd.args(["-p", "--model", model, "--tools", "", "--no-session-persistence", "--strict-mcp-config", "--setting-sources", "", "--disable-slash-commands", "--effort", "low"])
        .args(["--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--system-prompt", SYSTEM])
        // Ni télémétrie ni vérification de mise à jour : rien d'autre ne part que la demande.
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::platform::tie_to_parent(&mut cmd);
    let mut child =
        cmd.spawn().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { t("Claude : programme « claude » introuvable (Claude Code)").to_string() } else { format!("claude : {e}") })?;
    crate::platform::adopt(&child);
    // La sortie d'erreur lue à part (un tuyau plein bloquerait le processus) ; la fin gardée.
    let err = Arc::new(Mutex::new(String::new()));
    if let Some(mut e) = child.stderr.take() {
        let err = err.clone();
        let _ = std::thread::Builder::new().name("tenet-claude-err".into()).spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = e.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if let Ok(mut s) = err.lock() {
                    s.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if s.len() > 4096 {
                        let cut = s.len() - 2048;
                        let cut = (cut..s.len()).find(|&i| s.is_char_boundary(i)).unwrap_or(s.len());
                        s.drain(..cut);
                    }
                }
            }
        });
    }
    Ok(Proc { child, err, born: Instant::now() })
}

fn stop(mut p: Proc) {
    let _ = p.child.kill();
    let _ = p.child.wait();
}

// ---- État partagé avec l'interface --------------------------------------------------------------

#[derive(Default)]
struct Procs {
    /// La réserve : lancée, elle attend sa demande.
    spare: Option<Proc>,
    /// Celui qui répond à la demande en cours.
    running: Option<Proc>,
}

#[derive(Default)]
pub struct Shared {
    procs: Mutex<Procs>,
    /// Une demande part ou attend sa réponse.
    pub busy: AtomicBool,
    /// Plus de demande avant cet instant (après un échec).
    blocked: Mutex<Option<Instant>>,
    /// L'échec à afficher (une fois).
    problem: Mutex<Option<String>>,
    /// Plus rien à lancer : tenet ferme l'autocomplétion.
    closed: AtomicBool,
    /// Numéro de la dernière demande à Claude, et de la dernière arrêtée faute de réponse.
    asked: AtomicU64,
    timed_out: AtomicU64,
}

impl Shared {
    pub fn blocked(&self) -> bool {
        self.blocked.lock().map(|b| b.is_some_and(|until| Instant::now() < until)).unwrap_or(false)
    }

    pub fn take_problem(&self) -> Option<String> {
        self.problem.lock().ok()?.take()
    }

    fn fail(&self, msg: String, pause: Duration) {
        crate::ai::trace(&format!("autocomplétion distante : {msg} (pause de {} s)", pause.as_secs()));
        if let Ok(mut b) = self.blocked.lock() {
            *b = Some(Instant::now() + pause);
        }
        if let Ok(mut p) = self.problem.lock() {
            *p = Some(msg);
        }
    }

    /// Tue le processus qui répond (la demande ne sert plus) ; le fil qui le lit le voit finir.
    pub fn cancel(&self) {
        if let Ok(mut p) = self.procs.lock()
            && let Some(r) = p.running.as_mut()
        {
            let _ = r.child.kill();
        }
    }

    /// Arrête tout : réserve et demande en cours.
    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let (spare, running) = match self.procs.lock() {
            Ok(mut p) => (p.spare.take(), p.running.take()),
            Err(_) => (None, None),
        };
        spare.into_iter().chain(running).for_each(stop);
    }

    /// Une réserve prête (relancée si elle s'est arrêtée ou si elle a trop attendu).
    fn ensure_spare(&self, model: &str) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let old = {
            let mut p = self.procs.lock().map_err(|e| e.to_string())?;
            let stale = p.spare.as_mut().is_some_and(|s| s.child.try_wait().ok().flatten().is_some() || s.born.elapsed() > Duration::from_secs(30 * 60));
            if p.spare.is_some() && !stale {
                return Ok(());
            }
            p.spare.take()
        };
        if let Some(o) = old {
            stop(o);
        }
        let fresh = spawn_claude(model)?;
        let mut p = self.procs.lock().map_err(|e| e.to_string())?;
        if self.closed.load(Ordering::SeqCst) {
            drop(p);
            stop(fresh);
        } else {
            p.spare = Some(fresh);
        }
        Ok(())
    }
}

/// Pourquoi une demande distante n'a rien donné.
enum Fail {
    /// Abandonnée (frappe, Échap) : rien à signaler.
    Cancelled,
    /// À signaler, et plus de demande pendant cette durée.
    Error(String, Duration),
}

/// La pause après un échec : longue pour un quota ou une clé, courte sinon.
fn pause_for(status: u16, msg: &str) -> Duration {
    let m = msg.to_lowercase();
    if status == 429 || m.contains("limit") || m.contains("quota") {
        Duration::from_secs(10 * 60)
    } else if matches!(status, 401 | 403) || m.contains("introuvable") || m.contains("not found") || m.contains("log in") || m.contains("login") {
        Duration::from_secs(60 * 60)
    } else {
        Duration::from_secs(60)
    }
}

/// Une demande à Claude : la réserve la reçoit, une nouvelle réserve se prépare pendant qu'elle
/// répond, puis le processus est arrêté.
fn ask_claude(shared: &Arc<Shared>, model: &str, user: &str, cancelled: &dyn Fn() -> bool) -> Result<String, Fail> {
    let err = |e: String| Fail::Error(e.clone(), pause_for(0, &e));
    shared.ensure_spare(model).map_err(err)?;
    let mut proc = shared.procs.lock().ok().and_then(|mut p| p.spare.take()).ok_or(Fail::Cancelled)?;
    let stdout: Option<ChildStdout> = proc.child.stdout.take();
    if let Some(mut stdin) = proc.child.stdin.take() {
        // Entrée fermée après la demande : le processus s'arrête de lui-même après sa réponse.
        let _ = stdin.write_all(format!("{}\n", user_line(user)).as_bytes());
    }
    let err_text = proc.err.clone();
    if let Ok(mut p) = shared.procs.lock() {
        p.running = Some(proc);
    }
    // Pas de réponse en 20 s : le processus est arrêté (la lecture ne s'interrompt pas seule).
    let n = shared.asked.fetch_add(1, Ordering::SeqCst) + 1;
    let watch = Arc::downgrade(shared);
    let _ = std::thread::Builder::new().name("tenet-claude-watch".into()).spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        if let Some(s) = watch.upgrade()
            && s.asked.load(Ordering::SeqCst) == n
            && s.procs.lock().is_ok_and(|p| p.running.is_some())
        {
            s.timed_out.store(n, Ordering::SeqCst);
            s.cancel();
        }
    });
    let mut outcome = None;
    if !cancelled()
        && let Some(out) = stdout
    {
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            if let Line::Result(r) = parse_line(&line) {
                outcome = Some(r);
                break;
            }
        }
    }
    if let Some(p) = shared.procs.lock().ok().and_then(|mut p| p.running.take()) {
        stop(p);
    }
    // La suivante se prépare après la réponse : lancée pendant, elle la ralentissait (processeur
    // partagé : 1,7 à 2,8 s au lieu de 1,1 s).
    let _ = shared.ensure_spare(model);
    match outcome {
        Some(Ok(text)) => Ok(text),
        Some(Err(e)) => {
            let e = tr!("Claude : {}", e);
            Err(Fail::Error(e.clone(), pause_for(0, &e)))
        }
        None if shared.timed_out.load(Ordering::SeqCst) == n => Err(Fail::Error(t("Claude n'a pas répondu à temps").into(), Duration::from_secs(60))),
        None if cancelled() => Err(Fail::Cancelled),
        None => {
            let why = err_text.lock().map(|s| s.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").to_string()).unwrap_or_default();
            let e = tr!("Claude : {}", if why.is_empty() { t("aucune réponse").to_string() } else { why });
            Err(Fail::Error(e.clone(), pause_for(0, &e)))
        }
    }
}

/// Le fil des demandes distantes : la plus récente seulement, réponse publiée d'un coup.
pub fn worker(rx: Receiver<Request>, latest: Arc<AtomicU64>, answer: Arc<Mutex<Option<Answer>>>, ctx: egui::Context, shared: Arc<Shared>, cfg: Config) {
    if let Config::Claude(model) = &cfg
        && let Err(e) = shared.ensure_spare(model)
    {
        shared.fail(e.clone(), pause_for(0, &e));
        ctx.request_repaint();
    }
    // Les dernières réponses, par extrait (préfixe, suffixe).
    let mut cache: VecDeque<((String, String), String)> = VecDeque::new();
    loop {
        let mut req = match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => {
                // Une réserve trop ancienne est remplacée en attendant.
                if let Config::Claude(model) = &cfg
                    && !shared.blocked()
                {
                    let _ = shared.ensure_spare(model);
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        while let Ok(r) = rx.try_recv() {
            req = r;
        }
        if req.id != latest.load(Ordering::SeqCst) || shared.closed.load(Ordering::SeqCst) {
            continue;
        }
        let id = req.id;
        let publish = |text: String| {
            if latest.load(Ordering::SeqCst) == id
                && let Ok(mut a) = answer.lock()
            {
                *a = Some((id, text, true));
            }
            ctx.request_repaint();
        };
        let (prefix, suffix) = (bound_prefix(&req.prefix).to_string(), bound_suffix(&req.suffix).to_string());
        let key = (prefix, suffix);
        if let Some((_, hit)) = cache.iter().find(|(k, _)| *k == key) {
            publish(crate::ai::cut_lines(hit, req.max_lines));
            continue;
        }
        let user = prompt(&req.path, &req.lang, &key.0, &key.1, req.max_lines);
        let cancelled = || latest.load(Ordering::SeqCst) != id;
        shared.busy.store(true, Ordering::SeqCst);
        ctx.request_repaint();
        let t0 = Instant::now();
        let reply = match &cfg {
            Config::Gemini(g) => match crate::gemini::complete(g, SYSTEM, &user, 64 + 24 * req.max_lines.min(10), &cancelled) {
                Ok(Some(text)) => Ok(text),
                Ok(None) => Err(Fail::Cancelled),
                Err((status, msg)) => Err(Fail::Error(msg.clone(), pause_for(status, &msg))),
            },
            Config::Claude(model) => ask_claude(&shared, model, &user, &cancelled),
        };
        shared.busy.store(false, Ordering::SeqCst);
        let who = cfg.provider().name();
        match reply {
            Ok(text) => {
                let clean = clean_reply(&text, &key.0, &key.1, req.max_lines);
                crate::ai::trace(&format!("{who} : extrait {} octets → {} octets en {} ms", user.len(), clean.len(), t0.elapsed().as_millis()));
                cache.push_front((key, clean.clone()));
                cache.truncate(64);
                publish(clean);
            }
            Err(Fail::Cancelled) => {
                crate::ai::trace(&format!("{who} : demande abandonnée après {} ms", t0.elapsed().as_millis()));
                ctx.request_repaint();
            }
            Err(Fail::Error(msg, pause)) => {
                shared.fail(msg, pause);
                publish(String::new());
            }
        }
    }
    shared.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_is_bounded() {
        let long: String = (0..200).map(|i| format!("line {i}\n")).collect::<String>() + "    let x = ";
        let p = bound_prefix(&long);
        assert!(p.ends_with("    let x = "));
        assert_eq!(p.matches('\n').count(), PREFIX_LINES);
        assert!(p.starts_with("line "), "coupé en début de ligne : {p:?}");
        // Lignes très longues : la borne en caractères l'emporte.
        let wide: String = (0..50).map(|_| format!("{}\n", "x".repeat(200))).collect::<String>() + "y";
        let p = bound_prefix(&wide);
        assert!(p.len() <= PREFIX_CHARS && p.ends_with('y') && p.starts_with('x'));
        // Une seule ligne géante, avec des caractères sur plusieurs octets.
        let one = "é".repeat(5000);
        assert!(bound_prefix(&one).len() <= PREFIX_CHARS);
        assert_eq!(bound_prefix("short\nprefix"), "short\nprefix");
        let s: String = (0..100).map(|i| format!("after {i}\n")).collect();
        let b = bound_suffix(&s);
        assert_eq!(b.matches('\n').count(), SUFFIX_LINES - 1);
        assert!(b.starts_with("after 0"));
        let wide: String = (0..12).map(|_| format!("{}\n", "z".repeat(150))).collect();
        assert!(bound_suffix(&wide).len() <= SUFFIX_CHARS);
        assert_eq!(bound_suffix(&"ü".repeat(800)).len() <= SUFFIX_CHARS, true);
        let q = prompt("src/a.php", "PHP", "<?php\n$a = ", ";\n", 5);
        assert_eq!(q, "src/a.php (PHP), max 5 lines\n<?php\n$a = <CURSOR>;\n");
    }

    #[test]
    fn replies_are_cleaned() {
        // Clôtures Markdown.
        assert_eq!(clean_reply("```php\nreturn $a + $b;\n```", "function f() {\n    ", "\n}", 5), "return $a + $b;");
        // Indentation redonnée après une indentation déjà tapée.
        assert_eq!(clean_reply("   return a + b", "def add(a, b):\n    ", "", 5), "return a + b");
        // Début de la ligne du curseur recopié.
        assert_eq!(clean_reply("    $total = $a + $b;", "function f() {\n    $total = ", "\n}", 5), "$a + $b;");
        // Lignes précédentes recopiées.
        assert_eq!(clean_reply("function add($a, $b) {\n    return $a + $b;", "<?php\nfunction add($a, $b) {\n    ", "\n}", 5), "return $a + $b;");
        // Accents graves autour de la réponse.
        assert_eq!(clean_reply("`!$uid && $mine_only) return ['1=0'];`", "    if (", ")\n", 5), "!$uid && $mine_only) return ['1=0'];");
        // Fin de la ligne du curseur recopiée en partie, ou avec d'autres espaces.
        assert_eq!(clean_reply("$this->getName();", "function f() {\n    return $this->get", "\n}", 5), "Name();");
        assert_eq!(clean_reply("$total=$a + $b;", "function f() {\n    $total = ", "\n}", 5), "$a + $b;");
        assert_eq!(clean_reply("in_array($x, $list)) {", "    if (in_arr", "\n}", 5), "ay($x, $list)) {");
        assert_eq!(clean_reply("getName();", "    return $this->get", "", 5), "Name();");
        // Une suite qui ne recopie rien reste entière.
        assert_eq!(clean_reply("Name();", "    return $this->get", "", 5), "Name();");
        assert_eq!(clean_reply("s[0];", "    $x = $item", "", 5), "s[0];");
        // Fin de la ligne du curseur déjà là.
        assert_eq!(clean_reply("$a, $b);", "foo(", ");\n", 5), "$a, $b");
        // Lignes suivantes recopiées.
        assert_eq!(clean_reply("$x = 1;\n    return $x;\n}", "function f() {\n    ", "\n    return $x;\n}\n", 5), "$x = 1;");
        // Une accolade seule n'est pas une recopie (le bloc intérieur se ferme).
        assert_eq!(clean_reply("if ($a) {\n        go();\n    }", "    ", "\n}\n", 5), "if ($a) {\n        go();\n    }");
        // Lignes au plus.
        assert_eq!(clean_reply("a\nb\nc\nd", "", "", 2), "a\nb");
        // Rien d'utile.
        assert_eq!(clean_reply("```\n```", "x", "", 3), "");
        assert_eq!(clean_reply("  \n ", "x", "", 3), "");
        assert_eq!(clean_reply("", "x", "", 3), "");
    }

    #[test]
    fn stream_json_result() {
        let out = r#"{"type":"system","subtype":"init","tools":[]}
{"type":"assistant","message":{"content":[{"type":"text","text":"return a + b"}]}}
{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}
{"duration_ms":913,"is_error":false,"subtype":"success","result":"return a + b","type":"result"}"#;
        let found: Vec<Line> = out.lines().map(parse_line).filter(|l| *l != Line::Other).collect();
        assert_eq!(found, vec![Line::Result(Ok("return a + b".into()))]);
        match parse_line(r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached","api_error_status":429}"#) {
            Line::Result(Err(e)) => assert!(e.contains("limit") && e.contains("429")),
            other => panic!("{other:?}"),
        }
        assert!(matches!(parse_line(r#"{"type":"result","subtype":"error_during_execution","is_error":true}"#), Line::Result(Err(_))));
        assert_eq!(parse_line("pas du JSON"), Line::Other);
        let l: serde_json::Value = serde_json::from_str(&user_line("a\n\"b\"")).unwrap();
        assert_eq!(l["message"]["content"], "a\n\"b\"");
        assert_eq!(l["type"], "user");
    }

    #[test]
    fn old_settings_stay_local() {
        let s: crate::settings::Settings = serde_json::from_str(r#"{"ai_completion": true, "ai_delay_ms": 200}"#).unwrap();
        assert_eq!(Provider::from_setting(&s.ai_completion_provider), Provider::Local);
        assert!(Config::from_settings(&s).is_none());
        assert_eq!(Provider::from_setting(" Claude "), Provider::Claude);
        assert_eq!(Provider::from_setting("autre"), Provider::Local);
        let s: crate::settings::Settings = serde_json::from_str(r#"{"ai_completion_provider": "claude"}"#).unwrap();
        assert!(matches!(Config::from_settings(&s), Some(Config::Claude(m)) if m == "haiku"));
        let s: crate::settings::Settings = serde_json::from_str(r#"{"ai_completion_provider": "gemini", "gemini_completion_model": "gemini-2.5-flash-lite"}"#).unwrap();
        assert!(matches!(Config::from_settings(&s), Some(Config::Gemini(g)) if g.model == "gemini-2.5-flash-lite"));
    }

    const LIVE_PREFIX: &str = "<?php\nfunction add(int $a, int $b): int\n{\n    ";
    const LIVE_SUFFIX: &str = "\n}\n";

    /// Avec l'abonnement : `cargo test -p tenet-app claude_complete_live -- --ignored --nocapture`.
    /// Mesure à froid (processus lancé à la demande) puis avec la réserve préchauffée.
    #[test]
    #[ignore]
    fn claude_complete_live() {
        let shared = Arc::new(Shared::default());
        let user = prompt("src/math.php", "PHP", LIVE_PREFIX, LIVE_SUFFIX, 5);
        let t0 = Instant::now();
        let cold = ask_claude(&shared, DEFAULT_CLAUDE_MODEL, &user, &|| false);
        let cold_ms = t0.elapsed().as_millis();
        // La réserve lancée pendant la première demande a eu le temps de se préparer.
        std::thread::sleep(Duration::from_secs(3));
        let mut warm = Vec::new();
        for _ in 0..3 {
            let t0 = Instant::now();
            let r = ask_claude(&shared, DEFAULT_CLAUDE_MODEL, &user, &|| false);
            warm.push(t0.elapsed().as_millis());
            let text = match r {
                Ok(t) => t,
                Err(Fail::Error(e, _)) => panic!("{e}"),
                Err(Fail::Cancelled) => panic!("annulée"),
            };
            println!("réponse : {:?} → {:?}", text, clean_reply(&text, LIVE_PREFIX, LIVE_SUFFIX, 5));
            std::thread::sleep(Duration::from_secs(3));
        }
        println!("à froid : {cold_ms} ms ({}), préchauffé : {warm:?} ms", if cold.is_ok() { "ok" } else { "échec" });
        shared.shutdown();
    }

    /// Avec une clé : `GEMINI_API_KEY=… cargo test -p tenet-app gemini_complete_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn gemini_complete_live() {
        let cfg = crate::gemini::Config { key: std::env::var("GEMINI_API_KEY").unwrap_or_default(), model: crate::gemini::DEFAULT_MODEL.into() };
        let user = prompt("src/math.php", "PHP", LIVE_PREFIX, LIVE_SUFFIX, 5);
        for _ in 0..3 {
            let t0 = Instant::now();
            let r = crate::gemini::complete(&cfg, SYSTEM, &user, 184, &|| false);
            println!("{:?} en {} ms", r.map(|t| t.map(|t| clean_reply(&t, LIVE_PREFIX, LIVE_SUFFIX, 5))), t0.elapsed().as_millis());
        }
    }
}
