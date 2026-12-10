//! Docker depuis ses fichiers : au-dessus d'un docker-compose.yml, l'état de chaque service et
//! de quoi les démarrer, les arrêter, les redémarrer, suivre leurs journaux ou y ouvrir un
//! shell ; au-dessus d'un Dockerfile, construire l'image et la lancer.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::git::{Job, JobKind};
use crate::i18n::{t, tr};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Compose,
    Dockerfile,
}

pub fn kind_of(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let yaml = name.ends_with(".yml") || name.ends_with(".yaml");
    if yaml && (name.starts_with("docker-compose") || name.starts_with("compose")) {
        return Some(Kind::Compose);
    }
    if name == "dockerfile" || name.starts_with("dockerfile.") || name.ends_with(".dockerfile") || name == "containerfile" {
        return Some(Kind::Dockerfile);
    }
    None
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Service {
    pub name: String,
    /// « running », « exited », « restarting », « paused », « created »… vide : pas de conteneur.
    pub state: String,
    /// « Up 3 minutes », « Exited (0) 2 hours ago »…
    pub status: String,
    /// « healthy », « unhealthy », « starting », ou vide.
    pub health: String,
    /// Ports publiés : « 8080→80 ».
    pub ports: Vec<String>,
}

/// Les services déclarés dans un fichier compose (clés sous `services:`), avec leur ligne.
pub fn declared(text: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut in_services = false;
    let mut indent: Option<usize> = None;
    for (i, line) in text.lines().enumerate() {
        let trimmed = line.trim_end();
        if trimmed.trim_start().starts_with('#') || trimmed.trim().is_empty() {
            continue;
        }
        let depth = line.len() - line.trim_start().len();
        if depth == 0 {
            in_services = trimmed == "services:";
            indent = None;
            continue;
        }
        if !in_services {
            continue;
        }
        let d = *indent.get_or_insert(depth);
        if depth == d
            && let Some(name) = trimmed.trim().strip_suffix(':')
        {
            out.push((name.trim_matches(['"', '\'']).to_string(), i));
        }
    }
    out
}

/// Lit `docker compose ps` (tableau JSON, ou un objet par ligne selon les versions).
pub fn parse_ps(out: &str) -> Vec<Service> {
    let values: Vec<Value> = match serde_json::from_str::<Value>(out.trim()) {
        Ok(Value::Array(a)) => a,
        Ok(v @ Value::Object(_)) => vec![v],
        _ => out.lines().filter_map(|l| serde_json::from_str(l.trim()).ok()).collect(),
    };
    values
        .iter()
        .map(|v| {
            let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
            let mut ports: Vec<String> = v["Publishers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| {
                            let published = p["PublishedPort"].as_u64().filter(|n| *n > 0)?;
                            Some(format!("{published}→{}", p["TargetPort"].as_u64().unwrap_or(0)))
                        })
                        .collect()
                })
                .unwrap_or_default();
            ports.dedup();
            Service { name: s("Service"), state: s("State"), status: s("Status"), health: s("Health"), ports }
        })
        .collect()
}

fn compose(file: &Path) -> Command {
    let mut c = crate::platform::command("docker");
    c.arg("compose").arg("-f").arg(file);
    if let Some(dir) = file.parent() {
        c.current_dir(dir);
    }
    c.stdin(Stdio::null());
    c
}

/// La ligne de commande, pour un terminal.
pub fn compose_line(file: &Path, args: &str) -> String {
    format!("docker compose -f {} {args}", shell_quote(&file.to_string_lossy()))
}

pub fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-:=@".contains(c)) { s.to_string() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

/// Une image nommée d'après le dossier du Dockerfile.
pub fn image_name(file: &Path) -> String {
    let dir = file.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_else(|| "image".into());
    let clean: String = dir.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '-' }).collect();
    let clean = clean.trim_matches(['-', '.', '_']).to_string();
    if clean.is_empty() { "image".into() } else { clean }
}

/// L'état des services d'un fichier compose, relu toutes les quelques secondes.
pub struct Watch {
    pub file: PathBuf,
    pub services: Vec<Service>,
    pub error: Option<String>,
    pub loaded: bool,
    slot: Arc<Mutex<Option<Result<Vec<Service>, String>>>>,
    running: bool,
    last: Option<Instant>,
}

impl Watch {
    pub fn new(file: &Path) -> Self {
        Self { file: file.to_path_buf(), services: Vec::new(), error: None, loaded: false, slot: Arc::new(Mutex::new(None)), running: false, last: None }
    }

    /// À appeler à chaque image : lance une lecture si la dernière date, récupère le résultat.
    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(r) = self.slot.lock().unwrap().take() {
            self.running = false;
            self.loaded = true;
            match r {
                Ok(s) => {
                    self.services = s;
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
        let due = self.last.is_none_or(|t| t.elapsed() > Duration::from_secs(3));
        if due && !self.running {
            self.refresh(ctx);
        }
        ctx.request_repaint_after(Duration::from_secs(3));
    }

    pub fn refresh(&mut self, ctx: &egui::Context) {
        self.running = true;
        self.last = Some(Instant::now());
        let (slot, file, ctx) = (self.slot.clone(), self.file.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = match compose(&file).args(["ps", "-a", "--format", "json"]).output() {
                Ok(o) if o.status.success() => Ok(parse_ps(&String::from_utf8_lossy(&o.stdout))),
                Ok(o) => Err(String::from_utf8_lossy(&o.stderr).lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("docker").trim().to_string()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(t("docker est introuvable").to_string()),
                Err(e) => Err(e.to_string()),
            };
            *slot.lock().unwrap() = Some(r);
            ctx.request_repaint();
        });
    }

    /// Forcer une relecture rapide (après une action).
    pub fn soon(&mut self) {
        self.last = Instant::now().checked_sub(Duration::from_millis(2500));
    }
}

/// Une commande compose en arrière-plan (`up -d`, `stop`, `restart`, `down`…).
pub fn run(ctx: &egui::Context, file: &Path, args: Vec<String>, label: String) -> Job {
    let file = file.to_path_buf();
    crate::git::spawn(ctx, JobKind::Docker, label, move || {
        let o = compose(&file).args(&args).output().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { t("docker est introuvable").to_string() } else { e.to_string() })?;
        if o.status.success() {
            Ok(tr!("docker compose {} : terminé", args.join(" ")))
        } else {
            let err = String::from_utf8_lossy(&o.stderr);
            Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("docker").trim().to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_services_and_ps() {
        let text = "version: '3'\nservices:\n  web:\n    image: nginx\n    ports:\n      - 8080:80\n  # base\n  db:\n    image: mariadb\nvolumes:\n  data:\n";
        assert_eq!(declared(text), vec![("web".to_string(), 2), ("db".to_string(), 7)]);
        let ps = "{\"Service\":\"web\",\"State\":\"running\",\"Status\":\"Up 2 minutes\",\"Health\":\"\",\"Publishers\":[{\"PublishedPort\":8080,\"TargetPort\":80},{\"PublishedPort\":8080,\"TargetPort\":80}]}\n{\"Service\":\"db\",\"State\":\"exited\",\"Status\":\"Exited (0)\",\"Health\":\"\",\"Publishers\":[]}";
        let s = parse_ps(ps);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].ports, vec!["8080→80"]);
        assert_eq!(s[1].state, "exited");
        assert_eq!(parse_ps(&format!("[{}]", ps.replace('\n', ","))).len(), 2);
        assert_eq!(kind_of(Path::new("/a/docker-compose.dev.yml")), Some(Kind::Compose));
        assert_eq!(kind_of(Path::new("/a/Dockerfile")), Some(Kind::Dockerfile));
        assert_eq!(image_name(Path::new("/x/Mon Projet/Dockerfile")), "mon-projet");
    }
}
