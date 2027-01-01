//! Déploiements : une connexion SSH (SFTP) et des correspondances « chemin local → chemin
//! distant », en une seule fiche. Une liste pour tous les projets (deployments.json, à côté des
//! réglages), chaque projet en utilisant un ou plusieurs. Les envois se font à la demande :
//! fichier, dossier ou fichiers non commités ; jamais automatiquement.
//!
//! Le transfert passe par russh (comme les tunnels du module base de données) : une session gardée ouverte par
//! déploiement, dans un fil à part ; les mots de passe sont scellés par le trousseau du module base de données.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use tenet_db::config::{Sealed, Ssh, SshAuth};
use serde::{Deserialize, Serialize};

use crate::i18n::tr;

/// Une correspondance : un fichier ou un dossier local, et son chemin sur le serveur.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Mapping {
    pub local: PathBuf,
    pub remote: String,
}

/// Par le texte du chemin : `Path` tient `/home/x` et `/home/x/` pour égaux, et la fiche, qui
/// cherche ce qui a changé, refusait donc le « / » qu'on y tapait.
impl PartialEq for Mapping {
    fn eq(&self, other: &Self) -> bool {
        self.local.as_os_str() == other.local.as_os_str() && self.remote == other.remote
    }
}

impl Eq for Mapping {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deployment {
    pub id: String,
    pub name: String,
    pub ssh: Ssh,
    #[serde(default)]
    pub mappings: Vec<Mapping>,
    /// D'où il vient (« intellij:<uuid> »), pour ne pas l'importer deux fois.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub origin: String,
}

impl Deployment {
    pub fn new(name: &str) -> Self {
        Self {
            id: tenet_db::config::new_id(),
            name: name.to_string(),
            ssh: Ssh { host: String::new(), port: 22, user: String::new(), auth: SshAuth::Agent, label: String::new() },
            mappings: Vec::new(),
            origin: String::new(),
        }
    }

    /// Le chemin distant d'un fichier local : la correspondance la plus précise qui le contient.
    pub fn remote_of(&self, local: &Path) -> Option<String> {
        let m = self.mappings.iter().filter(|m| !m.remote.is_empty() && local.starts_with(&m.local)).max_by_key(|m| m.local.as_os_str().len())?;
        let rel = local.strip_prefix(&m.local).ok()?;
        let rel = rel.to_string_lossy().replace('\\', "/");
        Some(if rel.is_empty() { m.remote.clone() } else { format!("{}/{}", m.remote.trim_end_matches('/'), rel) })
    }

    pub fn covers(&self, local: &Path) -> bool {
        self.remote_of(local).is_some()
    }

    /// `user@hôte:port`, pour l'affichage.
    pub fn address(&self) -> String {
        let port = if self.ssh.port == 22 { String::new() } else { format!(":{}", self.ssh.port) };
        if self.ssh.user.is_empty() { format!("{}{port}", self.ssh.host) } else { format!("{}@{}{port}", self.ssh.user, self.ssh.host) }
    }
}

/// deployments.json : les déploiements, et ceux de chaque projet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub deployments: Vec<Deployment>,
    /// Racine du projet → identifiants de ses déploiements.
    pub projects: BTreeMap<PathBuf, Vec<String>>,
}

fn file() -> Option<PathBuf> {
    Some(crate::settings::path()?.parent()?.join("deployments.json"))
}

impl Config {
    pub fn load() -> Self {
        file().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let p = file().ok_or("dossier de configuration introuvable")?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self).unwrap_or_default() + "\n").map_err(|e| e.to_string())?;
        // Des mots de passe scellés : lisible par l'utilisateur seul.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
    }

    /// Les déploiements du projet, dans l'ordre de la liste.
    pub fn of_project(&self, root: &Path) -> Vec<&Deployment> {
        let ids = self.projects.get(root).cloned().unwrap_or_default();
        self.deployments.iter().filter(|d| ids.contains(&d.id)).collect()
    }

    pub fn uses(&self, root: &Path, id: &str) -> bool {
        self.projects.get(root).is_some_and(|ids| ids.iter().any(|i| i == id))
    }

    pub fn set_used(&mut self, root: &Path, id: &str, on: bool) {
        let ids = self.projects.entry(root.to_path_buf()).or_default();
        ids.retain(|i| i != id);
        if on {
            ids.push(id.to_string());
        }
        if ids.is_empty() {
            self.projects.remove(root);
        }
    }

    pub fn remove(&mut self, id: &str) {
        self.deployments.retain(|d| d.id != id);
        for ids in self.projects.values_mut() {
            ids.retain(|i| i != id);
        }
        self.projects.retain(|_, ids| !ids.is_empty());
    }
}

/// Une entrée de ~/.ssh/config (sans jokers) : de quoi préremplir une connexion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshHost {
    pub alias: String,
    pub ssh: Ssh,
}

/// Les hôtes de ~/.ssh/config (et des fichiers qu'il inclut), puis les connexions SSH
/// d'IntelliJ qui n'y sont pas.
pub fn system_hosts() -> Vec<SshHost> {
    let home = crate::platform::home().unwrap_or_default();
    let mut out = Vec::new();
    parse_ssh_config(&home.join(".ssh/config"), &home, &mut out, 0);
    for (ssh, _) in tenet_db::intellij::ssh_connections() {
        if !out.iter().any(|h| h.ssh.host == ssh.host && h.ssh.user == ssh.user && h.ssh.port == ssh.port) {
            let alias = if ssh.label.is_empty() { ssh.host.clone() } else { ssh.label.clone() };
            out.push(SshHost { alias: format!("{alias} (IntelliJ)"), ssh });
        }
    }
    out
}

fn parse_ssh_config(path: &Path, home: &Path, out: &mut Vec<SshHost>, depth: usize) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    parse_ssh_text(&text, home, out, depth);
}

fn parse_ssh_text(text: &str, home: &Path, out: &mut Vec<SshHost>, depth: usize) {
    let expand = |p: &str| if let Some(rest) = p.strip_prefix("~/") { home.join(rest).to_string_lossy().into_owned() } else { p.to_string() };
    let mut current: Vec<usize> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once(|c: char| c.is_whitespace() || c == '=') {
            Some((k, v)) => (k.to_ascii_lowercase(), v.trim().trim_start_matches('=').trim().trim_matches('"').to_string()),
            None => continue,
        };
        match key.as_str() {
            "host" => {
                current.clear();
                for alias in value.split_whitespace().filter(|a| !a.contains(['*', '?', '!'])) {
                    out.push(SshHost { alias: alias.to_string(), ssh: Ssh { host: alias.to_string(), port: 22, user: String::new(), auth: SshAuth::Agent, label: alias.to_string() } });
                    current.push(out.len() - 1);
                }
            }
            "match" => current.clear(),
            "include" if depth < 4 => {
                for pattern in value.split_whitespace() {
                    let p = expand(pattern);
                    let p = if Path::new(&p).is_absolute() { PathBuf::from(p) } else { home.join(".ssh").join(p) };
                    let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    if name.contains('*') {
                        let (pre, post) = name.split_once('*').unwrap_or((&name, ""));
                        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|f| f.file_name().is_some_and(|n| n.to_string_lossy().starts_with(pre) && n.to_string_lossy().ends_with(post))).collect();
                        files.sort();
                        for f in files {
                            parse_ssh_config(&f, home, out, depth + 1);
                        }
                    } else {
                        parse_ssh_config(&p, home, out, depth + 1);
                    }
                }
            }
            _ => {
                for &i in &current {
                    let s = &mut out[i].ssh;
                    match key.as_str() {
                        "hostname" => s.host = value.clone(),
                        "user" => s.user = value.clone(),
                        "port" => s.port = value.parse().unwrap_or(22),
                        "identityfile" if !matches!(s.auth, SshAuth::Key { .. }) => s.auth = SshAuth::Key { path: expand(&value), passphrase: None },
                        _ => {}
                    }
                }
            }
        }
    }
}

/// Ce qu'a donné un import d'IntelliJ.
#[derive(Clone, Debug, Default)]
pub struct Imported {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    /// Correspondances sans chemin distant, à compléter.
    pub incomplete: Vec<String>,
}

/// Le trousseau du module base de données (ouvert une fois).
fn vault() -> Result<Arc<tenet_db::vault::Vault>, String> {
    static VAULT: std::sync::Mutex<Option<Arc<tenet_db::vault::Vault>>> = std::sync::Mutex::new(None);
    let mut slot = VAULT.lock().map_err(|_| "trousseau indisponible")?;
    if let Some(v) = slot.as_ref() {
        return Ok(v.clone());
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let v = Arc::new(rt.block_on(tenet_db::vault::Vault::open())?);
    *slot = Some(v.clone());
    Ok(v)
}

/// Scelle un secret saisi dans la fiche.
pub fn seal(plain: &str) -> Result<Sealed, String> {
    Ok(vault()?.seal(plain))
}

/// Ouvre un secret scellé (mot de passe, phrase de passe).
pub fn unseal(s: &Sealed) -> Result<String, String> {
    vault()?.unseal(s)
}

/// Importe les déploiements SFTP d'IntelliJ (projets sous ~/Work, ~/IdeaProjects…, plus
/// `project`), avec leurs mots de passe du trousseau ; chacun est rattaché à son projet.
pub fn import_intellij(config: &mut Config, project: &Path) -> Result<Imported, String> {
    let home = crate::platform::home().unwrap_or_default();
    let roots: Vec<PathBuf> = ["Work", "IdeaProjects", "PhpstormProjects", "Projects", "dev", "src"].iter().map(|d| home.join(d)).filter(|d| d.is_dir()).collect();
    let found = tenet_db::intellij::discover_deployments(&roots, &[project.to_path_buf()]);
    let services: Vec<String> = found.iter().filter_map(|f| f.ssh_secret.clone()).collect();
    let passwords = if services.is_empty() {
        HashMap::new()
    } else {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
        rt.block_on(tenet_db::intellij::ssh_passwords(&services))
    };
    let mut report = Imported::default();
    for f in found {
        let origin = format!("intellij:{}:{}", f.project.display(), f.id);
        let mut ssh = f.ssh.clone();
        if let Some(pw) = f.ssh_secret.as_ref().and_then(|s| passwords.get(s)) {
            match &mut ssh.auth {
                SshAuth::Password { password } => *password = Some(seal(pw)?),
                SshAuth::Key { passphrase, .. } => *passphrase = Some(seal(pw)?),
                SshAuth::Agent => {}
            }
        }
        let mappings: Vec<Mapping> = f.mappings.iter().map(|(l, r)| Mapping { local: l.clone(), remote: r.clone() }).collect();
        if mappings.iter().any(|m| m.remote.is_empty()) {
            report.incomplete.push(f.name.clone());
        }
        let id = match config.deployments.iter_mut().find(|d| d.origin == origin) {
            Some(d) => {
                d.ssh = ssh;
                d.mappings = mappings;
                report.updated.push(f.name.clone());
                d.id.clone()
            }
            None => {
                let mut d = Deployment::new(&f.name);
                d.ssh = ssh;
                d.mappings = mappings;
                d.origin = origin;
                let id = d.id.clone();
                config.deployments.push(d);
                report.added.push(f.name.clone());
                id
            }
        };
        if !config.uses(&f.project, &id) {
            config.set_used(&f.project, &id, true);
        }
    }
    Ok(report)
}

// ---- Transferts ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Fichiers ou dossiers locaux vers le serveur.
    Upload(Vec<PathBuf>),
    /// Fichiers ou dossiers du serveur vers le disque local (remplacés).
    Download(Vec<PathBuf>),
    /// Le contenu distant d'un fichier, pour le comparer.
    Fetch(PathBuf),
    /// Connexion et chemins distants vérifiés.
    Test,
    /// Les sous-dossiers d'un dossier distant (vide : le dossier de connexion), pour choisir le
    /// chemin d'une correspondance.
    Browse(String),
}

pub enum Event {
    /// Un transfert fini : (déploiement, envoi ?, fichiers transférés, erreurs, ms).
    Done { deploy: String, upload: bool, files: Vec<PathBuf>, errors: Vec<String>, ms: u64 },
    /// Le contenu distant (ou l'erreur) d'un fichier.
    Fetched { deploy: String, path: PathBuf, remote: String, text: Result<String, String> },
    /// Résultat d'un test de connexion.
    Tested { id: String, result: Result<String, String> },
    /// Avancement : (déploiement, fait, total).
    Progress { deploy: String, done: usize, total: usize },
    /// Un dossier distant parcouru : son chemin absolu et ses sous-dossiers (triés), ou l'erreur.
    Listed { id: String, asked: String, result: Result<(String, Vec<String>), String> },
}

struct Job {
    deploy: Deployment,
    op: Op,
}

pub struct Worker {
    tx: Sender<Job>,
    rx: Receiver<Event>,
    /// Transferts en cours.
    pub busy: usize,
    /// Dernier avancement : (déploiement, fait, total).
    pub progress: Option<(String, usize, usize)>,
}

impl Worker {
    pub fn new(ctx: &egui::Context) -> Self {
        let (tx, jobs) = channel::<Job>();
        let (events, rx) = channel::<Event>();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("tenet-deploy".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                let mut sessions: HashMap<String, Session> = HashMap::new();
                for job in jobs {
                    rt.block_on(run(job, &mut sessions, &events, &ctx));
                    ctx.request_repaint();
                }
            })
            .ok();
        Self { tx, rx, busy: 0, progress: None }
    }

    pub fn start(&mut self, deploy: &Deployment, op: Op) {
        if self.tx.send(Job { deploy: deploy.clone(), op }).is_ok() {
            self.busy += 1;
        }
    }

    pub fn poll(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        for e in self.rx.try_iter() {
            match &e {
                Event::Progress { deploy, done, total } => {
                    self.progress = Some((deploy.clone(), *done, *total));
                    continue;
                }
                _ => {
                    self.busy = self.busy.saturating_sub(1);
                    if self.busy == 0 {
                        self.progress = None;
                    }
                }
            }
            out.push(e);
        }
        out
    }
}

struct Session {
    /// La fiche qui a ouvert la session : une fiche modifiée en rouvre une.
    deploy: Deployment,
    _ssh: russh::client::Handle<tenet_db::ssh::Client>,
    sftp: russh_sftp::client::SftpSession,
    /// Dossiers distants déjà vus ou créés.
    dirs: HashSet<String>,
}

async fn open(d: &Deployment) -> Result<Session, String> {
    let unseal = |s: &Option<Sealed>| -> Result<Option<String>, String> {
        match s.as_ref().filter(|s| !s.is_empty()) {
            Some(s) => Ok(Some(vault()?.unseal(s)?)),
            None => Ok(None),
        }
    };
    let secrets = match &d.ssh.auth {
        SshAuth::Password { password } => tenet_db::ssh::SshSecrets { password: unseal(password)?, passphrase: None },
        SshAuth::Key { passphrase, .. } => tenet_db::ssh::SshSecrets { password: None, passphrase: unseal(passphrase)? },
        SshAuth::Agent => tenet_db::ssh::SshSecrets::default(),
    };
    if d.ssh.host.is_empty() {
        return Err(crate::i18n::t("hôte SSH manquant").to_string());
    }
    let ssh = tenet_db::ssh::connect(&d.ssh, &secrets).await?;
    let channel = ssh.channel_open_session().await.map_err(|e| format!("SSH : {e}"))?;
    channel.request_subsystem(true, "sftp").await.map_err(|e| format!("SFTP : {e}"))?;
    let sftp = russh_sftp::client::SftpSession::new(channel.into_stream()).await.map_err(|e| format!("SFTP : {e}"))?;
    Ok(Session { deploy: d.clone(), _ssh: ssh, sftp, dirs: HashSet::new() })
}

async fn session<'a>(sessions: &'a mut HashMap<String, Session>, d: &Deployment, fresh: bool) -> Result<&'a mut Session, String> {
    if fresh || sessions.get(&d.id).is_some_and(|s| s.deploy != *d) {
        sessions.remove(&d.id);
    }
    if !sessions.contains_key(&d.id) {
        let s = open(d).await?;
        sessions.insert(d.id.clone(), s);
    }
    Ok(sessions.get_mut(&d.id).expect("session ouverte"))
}

/// Les fichiers d'un dossier local, sans ce que git ignore ni les dossiers d'outils.
fn local_files(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = ignore::WalkBuilder::new(dir)
        .hidden(false)
        .git_ignore(true)
        .filter_entry(|e| !matches!(e.file_name().to_str(), Some(".git" | ".idea" | ".tenet" | "node_modules" | "target" | ".venv")))
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(|e| e.into_path())
        .collect();
    out.sort();
    out
}

async fn mkdirs(s: &mut Session, remote_file: &str) -> Result<(), String> {
    let Some((parent, _)) = remote_file.rsplit_once('/') else { return Ok(()) };
    if parent.is_empty() || s.dirs.contains(parent) {
        return Ok(());
    }
    // Du plus profond existant vers le bas.
    let mut missing = Vec::new();
    let mut cur = parent.to_string();
    loop {
        if s.dirs.contains(&cur) || s.sftp.try_exists(cur.clone()).await.unwrap_or(false) {
            s.dirs.insert(cur.clone());
            break;
        }
        missing.push(cur.clone());
        match cur.rsplit_once('/') {
            Some((p, _)) if !p.is_empty() => cur = p.to_string(),
            _ => break,
        }
    }
    for dir in missing.into_iter().rev() {
        s.sftp.create_dir(dir.clone()).await.map_err(|e| format!("{dir} : {e}"))?;
        s.dirs.insert(dir);
    }
    Ok(())
}

/// Les fichiers d'un dossier distant, récursivement : (chemin distant, chemin relatif).
async fn remote_files(s: &Session, root: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let mut stack = vec![(root.trim_end_matches('/').to_string(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let entries = s.sftp.read_dir(dir.clone()).await.map_err(|e| format!("{dir} : {e}"))?;
        for e in entries {
            let name = e.file_name().to_string();
            if name == "." || name == ".." || name == ".git" {
                continue;
            }
            let path = format!("{dir}/{name}");
            let rel = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if e.file_type().is_dir() {
                stack.push((path, rel));
            } else if e.file_type().is_file() {
                out.push((path, rel));
            }
        }
    }
    Ok(out)
}

async fn run(job: Job, sessions: &mut HashMap<String, Session>, events: &Sender<Event>, ctx: &egui::Context) {
    let d = job.deploy;
    let started = Instant::now();
    let name = d.name.clone();
    match job.op {
        Op::Test => {
            let result = async {
                let s = session(sessions, &d, true).await?;
                let home = s.sftp.canonicalize(".".to_string()).await.map(|p| p.to_string()).unwrap_or_default();
                let mut missing = Vec::new();
                for m in d.mappings.iter().filter(|m| !m.remote.is_empty()) {
                    if !s.sftp.try_exists(m.remote.clone()).await.unwrap_or(false) {
                        missing.push(m.remote.clone());
                    }
                }
                if missing.is_empty() {
                    Ok(tr!("Connexion réussie ({} ms) — dossier personnel : {}", started.elapsed().as_millis(), home))
                } else {
                    Err(tr!("Connecté, mais introuvable sur le serveur : {}", missing.join(", ")))
                }
            }
            .await;
            let _ = events.send(Event::Tested { id: d.id.clone(), result });
        }
        Op::Browse(dir) => {
            let mut result = Err(String::new());
            // La session gardée d'abord (navigation rapide), une neuve si elle est tombée.
            for fresh in [false, true] {
                result = async {
                    let s = session(sessions, &d, fresh).await?;
                    let asked = if dir.trim().is_empty() { ".".to_string() } else { dir.clone() };
                    let abs = s.sftp.canonicalize(asked.clone()).await.map_err(|e| format!("{asked} : {e}"))?.to_string();
                    let entries = s.sftp.read_dir(abs.clone()).await.map_err(|e| format!("{abs} : {e}"))?;
                    let mut dirs: Vec<String> = Vec::new();
                    for e in entries {
                        let name = e.file_name().to_string();
                        if name == "." || name == ".." {
                            continue;
                        }
                        // Un lien vers un dossier compte comme un dossier.
                        let is_dir = e.file_type().is_dir() || (e.file_type().is_symlink() && s.sftp.metadata(format!("{}/{name}", abs.trim_end_matches('/'))).await.is_ok_and(|m| m.is_dir()));
                        if is_dir {
                            dirs.push(name);
                        }
                    }
                    dirs.sort_by_key(|n| (n.starts_with('.'), n.to_lowercase()));
                    Ok::<_, String>((abs, dirs))
                }
                .await;
                if result.is_ok() {
                    break;
                }
            }
            let _ = events.send(Event::Listed { id: d.id.clone(), asked: dir, result });
        }
        Op::Fetch(path) => {
            let remote = d.remote_of(&path).unwrap_or_default();
            let mut text = Err(crate::i18n::t("hors des correspondances du déploiement").to_string());
            if !remote.is_empty() {
                for fresh in [false, true] {
                    let r = async {
                        let s = session(sessions, &d, fresh).await?;
                        let bytes = s.sftp.read(remote.clone()).await.map_err(|e| format!("{remote} : {e}"))?;
                        Ok::<_, String>(String::from_utf8_lossy(&bytes).into_owned())
                    }
                    .await;
                    let retry = r.is_err() && !fresh;
                    text = r;
                    if !retry {
                        break;
                    }
                }
            }
            let _ = events.send(Event::Fetched { deploy: name, path, remote, text });
        }
        Op::Upload(paths) => {
            // Les dossiers sont développés ; chaque fichier va à son chemin distant.
            let mut files: Vec<(PathBuf, String)> = Vec::new();
            let mut errors = Vec::new();
            for p in paths {
                let list = if p.is_dir() { local_files(&p) } else { vec![p.clone()] };
                for f in list {
                    match d.remote_of(&f) {
                        Some(r) => files.push((f, r)),
                        None => errors.push(tr!("{} : hors des correspondances", f.display())),
                    }
                }
            }
            let total = files.len();
            let mut sent = Vec::new();
            for (i, (local, remote)) in files.into_iter().enumerate() {
                let data = match std::fs::read(&local) {
                    Ok(b) => b,
                    Err(e) => {
                        errors.push(format!("{} : {e}", local.display()));
                        continue;
                    }
                };
                let mut ok = false;
                for fresh in [false, true] {
                    let r = async {
                        let s = session(sessions, &d, fresh).await?;
                        mkdirs(s, &remote).await?;
                        s.sftp.write(remote.clone(), &data).await.map_err(|e| format!("{remote} : {e}"))
                    }
                    .await;
                    match r {
                        Ok(()) => {
                            ok = true;
                            break;
                        }
                        Err(e) if fresh => errors.push(e),
                        Err(_) => {}
                    }
                }
                if ok {
                    sent.push(local);
                }
                if total > 3 && (i % 8 == 0 || i + 1 == total) {
                    let _ = events.send(Event::Progress { deploy: name.clone(), done: i + 1, total });
                    ctx.request_repaint();
                }
            }
            let _ = events.send(Event::Done { deploy: name, upload: true, files: sent, errors, ms: started.elapsed().as_millis() as u64 });
        }
        Op::Download(paths) => {
            let mut got = Vec::new();
            let mut errors = Vec::new();
            let mut todo: Vec<(String, PathBuf)> = Vec::new();
            for p in paths {
                let Some(remote) = d.remote_of(&p) else {
                    errors.push(tr!("{} : hors des correspondances", p.display()));
                    continue;
                };
                let listing = async {
                    let s = session(sessions, &d, false).await?;
                    let meta = s.sftp.metadata(remote.clone()).await.map_err(|e| format!("{remote} : {e}"))?;
                    if meta.is_dir() { remote_files(s, &remote).await } else { Ok(vec![(remote.clone(), String::new())]) }
                }
                .await;
                match listing {
                    Ok(list) => todo.extend(list.into_iter().map(|(r, rel)| (r, if rel.is_empty() { p.clone() } else { p.join(rel) }))),
                    Err(e) => errors.push(e),
                }
            }
            let total = todo.len();
            for (i, (remote, local)) in todo.into_iter().enumerate() {
                let r = async {
                    let s = session(sessions, &d, false).await?;
                    s.sftp.read(remote.clone()).await.map_err(|e| format!("{remote} : {e}"))
                }
                .await;
                match r {
                    Ok(bytes) => {
                        if let Some(dir) = local.parent() {
                            let _ = std::fs::create_dir_all(dir);
                        }
                        // L'ancienne version reste dans l'historique local.
                        if let Ok(old) = std::fs::read_to_string(&local)
                            && old.as_bytes() != bytes.as_slice()
                        {
                            crate::history::record(&local, old);
                        }
                        match std::fs::write(&local, &bytes) {
                            Ok(()) => got.push(local),
                            Err(e) => errors.push(format!("{} : {e}", local.display())),
                        }
                    }
                    Err(e) => errors.push(e),
                }
                if total > 3 && (i % 8 == 0 || i + 1 == total) {
                    let _ = events.send(Event::Progress { deploy: name.clone(), done: i + 1, total });
                    ctx.request_repaint();
                }
            }
            let _ = events.send(Event::Done { deploy: name, upload: false, files: got, errors, ms: started.elapsed().as_millis() as u64 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths_follow_the_most_precise_mapping() {
        let mut d = Deployment::new("x");
        d.mappings = vec![
            Mapping { local: "/p".into(), remote: "/var/www/crm/".into() },
            Mapping { local: "/p/config.inc-prod.php".into(), remote: "/var/www/crm/config.inc.php".into() },
            Mapping { local: "/p/todo".into(), remote: String::new() },
        ];
        assert_eq!(d.remote_of(Path::new("/p/classes/a.php")).as_deref(), Some("/var/www/crm/classes/a.php"));
        assert_eq!(d.remote_of(Path::new("/p/config.inc-prod.php")).as_deref(), Some("/var/www/crm/config.inc.php"));
        assert_eq!(d.remote_of(Path::new("/p")).as_deref(), Some("/var/www/crm/"));
        // Une correspondance inachevée ne couvre rien ; le parent prend le relais.
        assert_eq!(d.remote_of(Path::new("/p/todo/x")).as_deref(), Some("/var/www/crm/todo/x"));
        assert_eq!(d.remote_of(Path::new("/other/a.php")), None);
    }

    #[test]
    fn ssh_config_hosts() {
        let text = "Host *\n  ServerAliveInterval 30\nHost prod web1\n  HostName 203.0.113.7\n  User deploy\n  Port 2222\n  IdentityFile ~/.ssh/id_prod\n\nHost dev\n  Hostname dev.example\n";
        let mut out = Vec::new();
        parse_ssh_text(text, Path::new("/home/u"), &mut out, 0);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].alias, "prod");
        assert_eq!(out[0].ssh.host, "203.0.113.7");
        assert_eq!(out[0].ssh.user, "deploy");
        assert_eq!(out[0].ssh.port, 2222);
        let key = Path::new("/home/u").join(".ssh/id_prod");
        assert_eq!(out[0].ssh.auth, SshAuth::Key { path: key.to_string_lossy().into_owned().into(), passphrase: None });
        assert_eq!(out[1].ssh.host, "203.0.113.7");
        assert_eq!(out[2].ssh.host, "dev.example");
        assert_eq!(out[2].ssh.auth, SshAuth::Agent);
    }

    /// Contre un sshd jetable : `TENET_SFTP_TEST=port:clé:dossier_local:dossier_distant`.
    #[test]
    #[ignore]
    fn sftp_round_trip() {
        let Ok(spec) = std::env::var("TENET_SFTP_TEST") else { return };
        let v: Vec<&str> = spec.split(':').collect();
        let (local, remote) = (PathBuf::from(v[2]), v[3].to_string());
        std::fs::create_dir_all(local.join("sub")).unwrap();
        std::fs::write(local.join("a.php"), "<?php echo 1;\n").unwrap();
        std::fs::write(local.join("sub/b.txt"), "b\n").unwrap();
        let mut d = Deployment::new("test");
        d.ssh = Ssh { host: "127.0.0.1".into(), port: v[0].parse().unwrap(), user: std::env::var("USER").unwrap(), auth: SshAuth::Key { path: v[1].into(), passphrase: None }, label: String::new() };
        d.mappings = vec![Mapping { local: local.clone(), remote: format!("{remote}/site") }];
        let ctx = egui::Context::default();
        let mut w = Worker::new(&ctx);
        let wait = |w: &mut Worker| loop {
            let ev = w.poll();
            if let Some(e) = ev.into_iter().next() {
                return e;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        w.start(&d, Op::Test);
        match wait(&mut w) {
            Event::Tested { result, .. } => assert!(result.is_err(), "le dossier distant n'existe pas encore"),
            _ => panic!(),
        }
        // Parcours : le dossier de connexion, puis le dossier distant de test et son parent.
        w.start(&d, Op::Browse(String::new()));
        match wait(&mut w) {
            Event::Listed { result, .. } => assert!(result.unwrap().0.starts_with('/')),
            _ => panic!(),
        }
        std::fs::create_dir_all(format!("{remote}/un-dossier")).unwrap();
        w.start(&d, Op::Browse(remote.clone()));
        match wait(&mut w) {
            Event::Listed { asked, result, .. } => {
                assert_eq!(asked, remote);
                let (dir, dirs) = result.unwrap();
                assert_eq!(dir, remote);
                assert!(dirs.contains(&"un-dossier".to_string()), "{dirs:?}");
            }
            _ => panic!(),
        }
        w.start(&d, Op::Browse(format!("{remote}/absent")));
        match wait(&mut w) {
            Event::Listed { result, .. } => assert!(result.is_err()),
            _ => panic!(),
        }
        w.start(&d, Op::Upload(vec![local.clone()]));
        match wait(&mut w) {
            Event::Done { files, errors, .. } => {
                assert!(errors.is_empty(), "{errors:?}");
                assert_eq!(files.len(), 2);
            }
            _ => panic!(),
        }
        assert_eq!(std::fs::read_to_string(format!("{remote}/site/sub/b.txt")).unwrap(), "b\n");
        std::fs::write(format!("{remote}/site/a.php"), "<?php echo 2;\n").unwrap();
        w.start(&d, Op::Fetch(local.join("a.php")));
        match wait(&mut w) {
            Event::Fetched { text, .. } => assert_eq!(text.unwrap(), "<?php echo 2;\n"),
            _ => panic!(),
        }
        w.start(&d, Op::Download(vec![local.clone()]));
        match wait(&mut w) {
            Event::Done { files, errors, .. } => {
                assert!(errors.is_empty(), "{errors:?}");
                assert_eq!(files.len(), 2);
            }
            _ => panic!(),
        }
        assert_eq!(std::fs::read_to_string(local.join("a.php")).unwrap(), "<?php echo 2;\n");
    }

    #[test]
    fn project_assignment() {
        let mut c = Config::default();
        let d = Deployment::new("a");
        let id = d.id.clone();
        c.deployments.push(d);
        c.set_used(Path::new("/p"), &id, true);
        assert_eq!(c.of_project(Path::new("/p")).len(), 1);
        c.remove(&id);
        assert!(c.projects.is_empty());
    }
}
