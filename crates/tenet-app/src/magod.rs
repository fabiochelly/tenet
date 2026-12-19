//! Mago résident (`tenet-mago`) : le projet PHP reste analysé en mémoire, chaque modification est
//! réanalysée en quelques millisecondes avec les fichiers qui en dépendent.
//!
//! Absent (binaire introuvable, planté), on retombe sur `mago` lancé fichier par fichier (lint.rs).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use serde_json::Value;

use crate::editor::{Diagnostic, Related, Severity};
use crate::settings::Settings;

/// Clé des résultats : la même que pour Mago lancé fichier par fichier, que ceux-ci remplacent.
pub const SOURCE: &str = "mago";
/// Nom affiché sur les fiches.
const LABEL: &str = "Mago";

/// Vrai tant qu'un Mago résident sert le projet : le Mago lancé par fichier est alors inutile.
pub static RUNNING: AtomicBool = AtomicBool::new(false);

pub enum Event {
    /// Premier passage fini : fichiers du projet, durée.
    Ready(usize, u64),
    /// Nouveaux constats d'un fichier (vide : plus rien).
    File(PathBuf, Vec<Diagnostic>),
    /// Réanalyse finie, en millisecondes.
    Done(u64),
    Error(String),
}

#[derive(Default)]
pub struct Daemon {
    child: Option<Child>,
    /// Les messages pour le programme, écrits par un fil à part : un gros fichier (des
    /// centaines de Ko à chaque frappe) ne bloque pas l'interface le temps que Mago le lise.
    stdin: Option<Sender<Value>>,
    rx: Option<Receiver<Event>>,
    root: PathBuf,
    /// Dernier texte envoyé par fichier : un texte identique ne repart pas.
    sent: HashMap<PathBuf, u64>,
    /// Lancement raté ou programme arrêté : pas de nouvel essai pour ce projet.
    failed: bool,
    pub ready: bool,
    started: Option<Instant>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Codes que Mago classe en erreur et qui le sont sûrement à l'exécution. Le reste (types déduits,
/// valeurs peut-être nulles…) n'est qu'un avertissement.
pub const SURE_ERRORS: &[&str] = &[
    "syntax",
    "parse",
    "non-existent-function",
    "non-existent-method",
    "non-existent-class",
    "non-existent-class-like",
    "non-existent-constant",
    "non-existent-class-constant",
    "non-existent-property",
    "too-few-arguments",
    "too-many-arguments",
    "undefined-variable",
    "abstract-instantiation",
    "interface-instantiation",
    "duplicate-definition",
];

fn binary() -> Option<PathBuf> {
    // À côté de tenet (tenet-mago.exe sous Windows ; dans Tenet.app/Contents/MacOS sous macOS).
    let here = std::env::current_exe().ok()?.parent()?.join(format!("tenet-mago{}", std::env::consts::EXE_SUFFIX));
    if here.is_file() {
        return Some(here);
    }
    std::env::var_os("PATH").and_then(|p| crate::platform::find_in(std::env::split_paths(&p), "tenet-mago"))
}

/// Exclusions et version de PHP du projet, lues dans `mago.toml` et `phpstan.neon` (copies générées,
/// caches…), sans quoi Mago analyserait des doublons.
pub(crate) fn project_args(root: &Path) -> Vec<String> {
    let mut args = Vec::new();
    for name in ["phpstan.neon", "phpstan.neon.dist", "phpstan.dist.neon"] {
        let Ok(text) = std::fs::read_to_string(root.join(name)) else { continue };
        let mut in_excludes = false;
        let mut indent = 0;
        for line in text.lines() {
            let t = line.trim();
            let ind = line.len() - line.trim_start().len();
            if t.starts_with("excludePaths:") {
                in_excludes = true;
                indent = ind;
                continue;
            }
            if in_excludes && !t.is_empty() && !t.starts_with('#') && ind <= indent {
                in_excludes = false;
            }
            if in_excludes && let Some(item) = t.strip_prefix("- ") {
                let item = item.trim().trim_end_matches("(?)").trim().trim_matches(['\'', '"']).trim_end_matches('/');
                // vendor sert à connaître les classes : il reste chargé (sans être signalé).
                if !item.is_empty() && item != "vendor" && !item.contains('*') {
                    args.extend(["--exclude".to_string(), item.trim_start_matches("./").to_string()]);
                }
            }
            if let Some(v) = t.strip_prefix("phpVersion:")
                && let Ok(id) = v.trim().parse::<u32>()
            {
                args.extend(["--php".to_string(), format!("{}.{}", id / 10000, id / 100 % 100)]);
            }
        }
        break;
    }
    if let Ok(text) = std::fs::read_to_string(root.join("mago.toml")) {
        let mut in_source = false;
        for line in text.lines() {
            let t = line.trim();
            if t.starts_with('[') {
                in_source = t == "[source]";
            } else if in_source && t.starts_with("excludes") {
                for item in t.split('"').skip(1).step_by(2) {
                    args.extend(["--exclude".to_string(), item.trim_end_matches('/').to_string()]);
                }
            } else if let Some(v) = t.strip_prefix("php-version").or_else(|| t.strip_prefix("php_version")) {
                let v = v.trim_start_matches([' ', '=']).trim().trim_matches('"');
                args.extend(["--php".to_string(), v.to_string()]);
            }
        }
    }
    args
}

pub(crate) fn diagnostics(issues: &[Value]) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = issues
        .iter()
        .filter_map(|d| {
            let n = |k: &str| d.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
            let code = d.get("code").and_then(Value::as_str).unwrap_or("");
            let (severity, message) = message(d, code, SURE_ERRORS.contains(&code))?;
            Some(Diagnostic { line: n("line"), col: n("col"), end_line: n("end_line"), end_col: n("end_col"), severity, message, source: LABEL, related: related(d) })
        })
        .collect();
    // Docblock contre signature : les deux types soulignés, celui du docblock aussi.
    let twins: Vec<Diagnostic> = out
        .iter()
        .filter(|d| d.message.lines().next().is_some_and(|l| l.ends_with("[docblock-type-mismatch]")))
        .filter_map(|d| {
            let r = d.related.first()?;
            (r.path.is_none() && r.line != d.line).then(|| Diagnostic { line: r.line, col: r.col, end_line: r.end_line, end_col: r.end_col, related: Vec::new(), ..d.clone() })
        })
        .collect();
    out.extend(twins);
    crate::phpmsg::mago_dedupe(&mut out);
    out
}

/// Les étapes d'un constat de Mago (ses annotations secondaires), libellés traduits.
fn related(d: &Value) -> Vec<Related> {
    d.get("related")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|r| {
            let n = |k: &str| r.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
            let label = r.get("label").and_then(Value::as_str).unwrap_or("");
            Related { path: r.get("path").and_then(Value::as_str).map(PathBuf::from), line: n("line"), col: n("col"), end_line: n("end_line"), end_col: n("end_col"), label: crate::phpmsg::mago_label(label) }
        })
        .collect()
}

/// Gravité et texte d'un constat de Mago (`None` : bruit écarté). La phrase claire remplace le
/// message anglais et ses notes, gardé en dernière note.
/// Note de tenet-mago : membre déclaré seulement par un sous-type (suivie de son nom).
const SUBTYPE_NOTE: &str = "declared-by-subtype:";

pub fn message(d: &Value, code: &str, sure_error: bool) -> Option<(Severity, String)> {
    let original = d.get("message").and_then(Value::as_str).unwrap_or("");
    let crate::phpmsg::MagoVerdict::Keep { clear, info } = crate::phpmsg::mago(code, original) else { return None };
    let severity = match d.get("level").and_then(Value::as_str).map(str::to_ascii_lowercase).as_deref() {
        // Inutilisés : du ménage, pas un bogue.
        _ if matches!(code, "unused-parameter" | "unused-method" | "unused-property" | "write-only-property") => Severity::Weak,
        _ if info => Severity::Info,
        Some("error") if sure_error => Severity::Error,
        Some("error" | "warning") => Severity::Warning,
        _ => Severity::Info,
    };
    // Fichier en strict_types=1 (note de tenet-mago) : l'écart de type lève une TypeError.
    let strict = d.get("notes").and_then(Value::as_array).is_some_and(|n| n.iter().any(|n| n.as_str() == Some("strict_types=1")));
    let mut strict_note = if strict { format!("\n→ {}", crate::i18n::t("declare(strict_types=1) : PHP ne convertit pas, il lève une TypeError ici")) } else { String::new() };
    // Membre absent du type déclaré mais déclaré par un sous-type (note de tenet-mago) : l'appel
    // marche quand l'objet est de ce sous-type ; un doute, faible.
    let subtype = d.get("notes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).find_map(|n| n.strip_prefix(SUBTYPE_NOTE));
    let severity = if let Some(sub) = subtype {
        strict_note.push_str(&format!("\n→ {} `{sub}`", crate::i18n::t("déclaré seulement par un sous-type :")));
        severity.min(Severity::Weak)
    } else {
        severity
    };
    if let Some(c) = clear {
        return Some((severity, format!("{c} [{code}]{strict_note}\n→ Mago : {original}")));
    }
    let mut message = format!("{original} [{code}]{strict_note}");
    for n in d.get("notes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).filter(|n| *n != "strict_types=1" && !n.starts_with(SUBTYPE_NOTE)).take(2) {
        message = format!("{message}\n→ {n}");
    }
    if let Some(h) = d.get("help").and_then(Value::as_str) {
        message = format!("{message}\n→ {h}");
    }
    Some((severity, message))
}

fn hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

impl Daemon {
    /// Lance Mago pour ce projet s'il le faut (projet PHP, réglage actif, pas déjà lancé).
    pub fn ensure(&mut self, ctx: &egui::Context, root: &Path, settings: &Settings, has_php: bool) {
        if self.child.is_some() || self.failed || !has_php || !settings.linter("mago") {
            return;
        }
        self.root = root.to_path_buf();
        let Some(bin) = binary() else {
            self.failed = true;
            return;
        };
        let mut cmd = crate::platform::tied_command(bin);
        cmd.arg(root).args(["--ignore", &crate::lint::MAGO_IGNORED.join(",")]).args(project_args(root));
        // vendor/ ne sert qu'à connaître classes et signatures ; en stub (`stubs_only`) : seuls
        // ses fichiers que le projet atteint sont chargés (des centaines de Mo de moins).
        cmd.args(["--vendor", &crate::deps::composer_vendor(root)]);
        if crate::deps::vendor_stubs(root, settings) {
            cmd.args(["--vendor-reach", "1"]);
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let Ok(mut child) = cmd.spawn() else {
            self.failed = true;
            return;
        };
        crate::platform::adopt(&child);
        let stdout = child.stdout.take().unwrap();
        self.stdin = child.stdin.take().map(|mut stdin| {
            let (tx, rx) = channel::<Value>();
            std::thread::spawn(move || {
                for v in rx {
                    if writeln!(stdin, "{v}").and_then(|_| stdin.flush()).is_err() {
                        break;
                    }
                }
            });
            tx
        });
        self.child = Some(child);
        self.started = Some(Instant::now());
        let (tx, rx) = channel();
        self.rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let parse = |line: &str| -> Option<Event> {
                let v = serde_json::from_str::<Value>(line).ok()?;
                if std::env::var_os("TENET_MAGO_DEBUG").is_some() {
                    let codes: Vec<String> = v.get("issues").and_then(Value::as_array).into_iter().flatten().map(|i| format!("{}:{}", i["line"].as_u64().unwrap_or(0) + 1, i["code"].as_str().unwrap_or(""))).collect();
                    eprintln!("magod ← {} {}", v.get("path").and_then(Value::as_str).map_or_else(|| line.chars().take(80).collect(), String::from), codes.join(" "));
                }
                Some(if let Some(n) = v.get("ready").and_then(Value::as_u64) {
                    crate::prof::startup("mago résident : prêt");
                    Event::Ready(n as usize, v.get("ms").and_then(Value::as_u64).unwrap_or(0))
                } else if let Some(p) = v.get("path").and_then(Value::as_str) {
                    Event::File(PathBuf::from(p), diagnostics(v.get("issues").and_then(Value::as_array).map_or(&[][..], Vec::as_slice)))
                } else if let Some(ms) = v.get("done").and_then(Value::as_u64) {
                    Event::Done(ms)
                } else if let Some(e) = v.get("error").and_then(Value::as_str) {
                    Event::Error(e.to_string())
                } else {
                    return None;
                })
            };
            let mut unseen = false;
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if let Some(event) = parse(line.trim_end_matches(['\n', '\r'])) {
                    if tx.send(event).is_err() {
                        break;
                    }
                    unseen = true;
                }
                // Une réanalyse envoie ses constats d'un trait (un message par fichier, puis
                // « done ») : l'interface est réveillée une fois, quand tout ce qui est arrivé est
                // lu. Les événements sont lus au début de l'image (`poll_magod`) : une image suffit.
                if unseen && reader.buffer().is_empty() {
                    unseen = false;
                    crate::platform::wake_once(&ctx);
                }
            }
            RUNNING.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    pub fn stop(&mut self) {
        self.stdin = None;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if self.ready {
            RUNNING.store(false, Ordering::Relaxed);
        }
        self.ready = false;
    }

    /// Texte d'un éditeur, enregistré ou non.
    pub fn text(&mut self, path: &Path, text: &str) {
        if std::env::var_os("TENET_MAGO_DEBUG").is_some() {
            eprintln!("magod text {} ready={} déjà={}", path.display(), self.ready, self.sent.get(path) == Some(&hash(text)));
        }
        if !self.ready {
            return;
        }
        let h = hash(text);
        if self.sent.get(path) == Some(&h) {
            return;
        }
        self.sent.insert(path.to_path_buf(), h);
        self.write(serde_json::json!({"path": path, "text": text}));
    }

    /// Le disque fait foi à nouveau pour ce fichier (onglet fermé sans enregistrer, fichier remplacé).
    pub fn reload(&mut self, path: &Path) {
        self.sent.remove(path);
        self.write(serde_json::json!({"path": path}));
    }

    /// Fichier ou dossier supprimé : ses fichiers sortent de l'analyse, même ceux dont un onglet
    /// avait envoyé le texte (le disque ne faisait plus foi pour eux).
    pub fn delete(&mut self, path: &Path) {
        self.sent.retain(|p, _| !p.starts_with(path));
        if !self.ready {
            return;
        }
        if let Some(w) = &self.stdin
            && w.send(serde_json::json!({"delete": path})).is_err()
        {
            self.stdin = None;
        }
    }

    fn write(&mut self, v: Value) {
        if std::env::var_os("TENET_MAGO_DEBUG").is_some() {
            eprintln!("magod → {} ready={} {}", v.get("path").and_then(Value::as_str).unwrap_or(""), self.ready, v.get("text").is_some());
        }
        if !self.ready || !path_is_php(&v) {
            return;
        }
        if let Some(w) = &self.stdin
            && w.send(v).is_err()
        {
            self.stdin = None;
        }
    }

    /// Événements reçus depuis le dernier appel. Un programme arrêté n'est pas relancé.
    pub fn poll(&mut self) -> Vec<Event> {
        let Some(rx) = &self.rx else { return Vec::new() };
        let events: Vec<Event> = rx.try_iter().collect();
        for e in &events {
            if let Event::Ready(..) = e {
                self.ready = true;
                RUNNING.store(true, Ordering::Relaxed);
            }
        }
        if let Some(c) = &mut self.child
            && matches!(c.try_wait(), Ok(Some(_)))
        {
            self.child = None;
            self.stdin = None;
            self.failed = true;
            self.ready = false;
            RUNNING.store(false, Ordering::Relaxed);
        }
        events
    }
}

fn path_is_php(v: &Value) -> bool {
    v.get("path").and_then(Value::as_str).is_some_and(|p| p.ends_with(".php"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_declared_by_a_subtype_is_weak() {
        let d = serde_json::json!({"level": "error", "message": "Method `body` does not exist on type `App\\Result`.", "notes": ["declared-by-subtype:App\\Raw"]});
        let (sev, msg) = message(&d, "non-existent-method", true).unwrap();
        assert_eq!(sev, Severity::Weak);
        assert!(msg.contains("`App\\Raw`") && !msg.contains("declared-by-subtype"), "{msg}");
        // Sans la note : l'erreur sûre.
        let d = serde_json::json!({"level": "error", "message": "Method `body` does not exist on type `App\\Result`."});
        assert_eq!(message(&d, "non-existent-method", true).unwrap().0, Severity::Error);
    }
}
