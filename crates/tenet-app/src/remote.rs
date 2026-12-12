//! Serveur distant : parcourir et éditer directement les fichiers d'un déploiement (SFTP).
//!
//! Le cœur est écrit contre `RemoteFs`, une abstraction du système de fichiers distant : SFTP
//! (russh, la pile de deploy.rs) en vrai, une implémentation en mémoire dans les tests. Un
//! fichier ouvert est téléchargé dans un cache local (~/.cache/tenet/remote/<déploiement>/<chemin>)
//! et ouvert dans l'éditeur ; à l'enregistrement il repart sur le serveur, de façon atomique
//! (fichier temporaire, droits d'origine, puis renommage), sauf si le fichier distant a changé
//! depuis le téléchargement (date ou taille) : c'est alors un conflit, à trancher.
//!
//! Tout le réseau tourne dans un fil à part (`Worker`), une session gardée par déploiement,
//! rouverte d'elle-même quand elle est tombée.

use std::collections::HashMap;
#[cfg(test)]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use crate::deploy::Deployment;
use crate::i18n::tr;
use tenet_db::config::{Sealed, SshAuth};

pub type Res<T> = Result<T, String>;

/// Ce qu'on sait d'un fichier distant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stat {
    pub size: u64,
    /// Secondes depuis l'époque Unix.
    pub mtime: u64,
    /// Droits (les 12 bits bas : rwx, setuid…).
    pub perms: u32,
    pub dir: bool,
    pub link: bool,
}

impl Stat {
    /// Même version du fichier (pour les conflits) : même date et même taille.
    pub fn same_version(&self, other: &Stat) -> bool {
        self.size == other.size && self.mtime == other.mtime
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub stat: Stat,
}

/// Le système de fichiers distant.
pub trait RemoteFs {
    /// Le chemin absolu de `path` (« . » : le dossier de connexion).
    fn realpath(&mut self, path: &str) -> Res<String>;
    /// Le contenu d'un dossier, sans « . » ni « .. ».
    fn list(&mut self, dir: &str) -> Res<Vec<Entry>>;
    /// None : absent.
    fn stat(&mut self, path: &str) -> Res<Option<Stat>>;
    fn read(&mut self, path: &str) -> Res<Vec<u8>>;
    fn write(&mut self, path: &str, data: &[u8]) -> Res<()>;
    /// Renomme ; `replace` : la destination existante est remplacée d'un coup.
    fn rename(&mut self, from: &str, to: &str, replace: bool) -> Res<()>;
    fn remove_file(&mut self, path: &str) -> Res<()>;
    fn remove_dir(&mut self, path: &str) -> Res<()>;
    fn mkdir(&mut self, path: &str) -> Res<()>;
    fn chmod(&mut self, path: &str, perms: u32) -> Res<()>;
}

// ---- Chemins ----

pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() || dir == "/" { format!("/{name}") } else { format!("{}/{name}", dir.trim_end_matches('/')) }
}

pub fn parent(path: &str) -> String {
    let p = path.trim_end_matches('/');
    match p.rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((d, _)) => d.into(),
    }
}

pub fn name(path: &str) -> &str {
    let p = path.trim_end_matches('/');
    p.rsplit_once('/').map_or(p, |(_, n)| n)
}

/// Un nom de fichier ou de dossier acceptable (pas de « / », ni « . », ni « .. »).
pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && !n.contains('/') && !n.contains('\0')
}

/// Le dossier du cache des fichiers distants : ~/.cache/tenet/remote (XDG_CACHE_HOME respecté).
pub fn cache_root() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| crate::platform::home().unwrap_or_else(std::env::temp_dir).join(".cache"));
    base.join("tenet").join("remote")
}

/// Le fichier du cache d'un fichier distant : `<racine>/<déploiement>/<chemin>`. Les morceaux
/// sont assainis : rien ne sort de `root` (« .. » devient « _ »).
pub fn cache_path(root: &Path, deploy: &str, remote: &str) -> PathBuf {
    let clean = |s: &str| -> String {
        let s: String = s.chars().map(|c| if c == '/' || c == '\\' || c == '\0' || c == ':' { '_' } else { c }).collect();
        if s.is_empty() || s == "." || s == ".." { "_".into() } else { s }
    };
    let mut p = root.join(clean(deploy));
    for part in remote.split('/').filter(|s| !s.is_empty()) {
        p.push(clean(part));
    }
    p
}

/// `rwxr-xr-x`, précédé de `d` ou `l`.
pub fn perms_string(s: &Stat) -> String {
    let kind = if s.link { 'l' } else if s.dir { 'd' } else { '-' };
    let mut out = String::from(kind);
    for shift in [6, 3, 0] {
        let b = (s.perms >> shift) & 7;
        out.push(if b & 4 != 0 { 'r' } else { '-' });
        out.push(if b & 2 != 0 { 'w' } else { '-' });
        out.push(if b & 1 != 0 { 'x' } else { '-' });
    }
    out
}

pub fn size_string(n: u64) -> String {
    match n {
        n if n < 1024 => format!("{n} o"),
        n if n < 1024 * 1024 => format!("{:.1} Ko", n as f64 / 1024.0),
        n if n < 1024 * 1024 * 1024 => format!("{:.1} Mo", n as f64 / 1048576.0),
        n => format!("{:.1} Go", n as f64 / 1073741824.0),
    }
}

/// `AAAA-MM-JJ HH:MM` (UTC).
pub fn date_string(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    // Jours → date civile (Howard Hinnant).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

/// Le chemin local correspondant à un chemin distant (l'inverse de `Deployment::remote_of`) :
/// la correspondance distante la plus précise qui le contient.
pub fn local_of(d: &Deployment, remote: &str) -> Option<PathBuf> {
    let m = d
        .mappings
        .iter()
        .filter(|m| {
            let r = m.remote.trim_end_matches('/');
            !r.is_empty() && (remote == r || remote.starts_with(&format!("{r}/")))
        })
        .max_by_key(|m| m.remote.trim_end_matches('/').len())?;
    let rest = remote[m.remote.trim_end_matches('/').len()..].trim_start_matches('/');
    Some(if rest.is_empty() { m.local.clone() } else { m.local.join(rest) })
}

/// Le dossier distant de départ : la correspondance du dossier le moins profond, sinon le
/// dossier de connexion (« »).
pub fn start_dir(d: &Deployment) -> String {
    d.mappings.iter().filter(|m| !m.remote.is_empty()).min_by_key(|m| m.local.components().count()).map(|m| m.remote.trim_end_matches('/').to_string()).filter(|r| !r.is_empty()).unwrap_or_default()
}

// ---- Opérations ----

/// Télécharge `remote` dans `local` (dossiers créés) ; rend sa version distante.
pub fn download(fs: &mut dyn RemoteFs, remote: &str, local: &Path) -> Res<Stat> {
    let stat = fs.stat(remote)?.ok_or_else(|| format!("{remote} : introuvable"))?;
    if stat.dir {
        return Err(format!("{remote} : dossier"));
    }
    let data = fs.read(remote)?;
    if let Some(dir) = local.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{} : {e}", dir.display()))?;
    }
    std::fs::write(local, &data).map_err(|e| format!("{} : {e}", local.display()))?;
    Ok(stat)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PutOutcome {
    /// Envoyé ; la nouvelle version distante.
    Sent(Stat),
    /// Le fichier distant a changé depuis `expected` (None dedans : il a disparu).
    Conflict(Option<Stat>),
}

/// Le nom du fichier temporaire d'un envoi, à côté de la cible (même système de fichiers).
fn temp_of(remote: &str) -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    join(&parent(remote), &format!(".{}.tenet-{}-{nanos}.tmp", name(remote), std::process::id()))
}

/// Envoie `data` à `remote` de façon atomique : écrit un fichier temporaire à côté, lui donne
/// les droits de l'original, puis le renomme par-dessus. Si `expected` (la version
/// téléchargée) ne correspond plus au fichier distant et que `force` est faux : conflit, rien
/// n'est écrit.
pub fn put(fs: &mut dyn RemoteFs, remote: &str, data: &[u8], expected: Option<&Stat>, force: bool) -> Res<PutOutcome> {
    let now = fs.stat(remote)?;
    if !force && let Some(exp) = expected {
        match &now {
            Some(n) if n.same_version(exp) => {}
            other => return Ok(PutOutcome::Conflict(*other)),
        }
    }
    if now.is_some_and(|n| n.dir) {
        return Err(format!("{remote} : dossier"));
    }
    let tmp = temp_of(remote);
    let r = (|| {
        fs.write(&tmp, data)?;
        if let Some(n) = &now {
            fs.chmod(&tmp, n.perms & 0o7777)?;
        }
        fs.rename(&tmp, remote, true)
    })();
    if let Err(e) = r {
        let _ = fs.remove_file(&tmp);
        return Err(e);
    }
    let after = fs.stat(remote)?.unwrap_or_default();
    Ok(PutOutcome::Sent(after))
}

/// Supprime un fichier, ou un dossier et tout son contenu.
pub fn remove_all(fs: &mut dyn RemoteFs, path: &str) -> Res<()> {
    let st = fs.stat(path)?.ok_or_else(|| format!("{path} : introuvable"))?;
    if !st.dir || st.link {
        return fs.remove_file(path);
    }
    for e in fs.list(path)? {
        let p = join(path, &e.name);
        if e.stat.dir && !e.stat.link { remove_all(fs, &p)? } else { fs.remove_file(&p)? }
    }
    fs.remove_dir(path)
}

/// Les entrées triées : dossiers d'abord, puis par nom (sans la casse).
pub fn sort_entries(v: &mut [Entry]) {
    v.sort_by(|a, b| b.stat.dir.cmp(&a.stat.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
}

// ---- En mémoire (tests) ----

#[cfg(test)]
#[derive(Clone, Debug)]
pub struct MemNode {
    pub data: Vec<u8>,
    pub perms: u32,
    pub mtime: u64,
    pub dir: bool,
}

/// Un système de fichiers distant en mémoire : chemins absolus, horloge qui avance à chaque
/// écriture.
#[cfg(test)]
#[derive(Default)]
pub struct MemFs {
    pub nodes: BTreeMap<String, MemNode>,
    pub clock: u64,
    /// Fait échouer le prochain renommage (pour vérifier le nettoyage).
    pub fail_rename: bool,
}

#[cfg(test)]
impl MemFs {
    pub fn new() -> Self {
        let mut fs = Self { clock: 1000, ..Default::default() };
        fs.nodes.insert("/".into(), MemNode { data: Vec::new(), perms: 0o755, mtime: 0, dir: true });
        fs
    }

    pub fn put_file(&mut self, path: &str, data: &[u8], perms: u32) {
        self.clock += 1;
        self.nodes.insert(path.into(), MemNode { data: data.to_vec(), perms, mtime: self.clock, dir: false });
    }

    fn parent_ok(&self, path: &str) -> Res<()> {
        if self.nodes.get(&parent(path)).is_some_and(|n| n.dir) { Ok(()) } else { Err(format!("{path} : dossier parent absent")) }
    }
}

#[cfg(test)]
impl RemoteFs for MemFs {
    fn realpath(&mut self, path: &str) -> Res<String> {
        Ok(if path == "." || path.is_empty() { "/".into() } else { path.into() })
    }
    fn list(&mut self, dir: &str) -> Res<Vec<Entry>> {
        if !self.nodes.get(dir).is_some_and(|n| n.dir) {
            return Err(format!("{dir} : pas un dossier"));
        }
        let mut out: Vec<Entry> = self
            .nodes
            .iter()
            .filter(|(p, _)| p.as_str() != dir && parent(p) == dir)
            .map(|(p, n)| Entry { name: name(p).into(), stat: Stat { size: n.data.len() as u64, mtime: n.mtime, perms: n.perms, dir: n.dir, link: false } })
            .collect();
        sort_entries(&mut out);
        Ok(out)
    }
    fn stat(&mut self, path: &str) -> Res<Option<Stat>> {
        Ok(self.nodes.get(path).map(|n| Stat { size: n.data.len() as u64, mtime: n.mtime, perms: n.perms, dir: n.dir, link: false }))
    }
    fn read(&mut self, path: &str) -> Res<Vec<u8>> {
        self.nodes.get(path).filter(|n| !n.dir).map(|n| n.data.clone()).ok_or_else(|| format!("{path} : introuvable"))
    }
    fn write(&mut self, path: &str, data: &[u8]) -> Res<()> {
        self.parent_ok(path)?;
        self.clock += 1;
        let perms = self.nodes.get(path).map_or(0o644, |n| n.perms);
        self.nodes.insert(path.into(), MemNode { data: data.to_vec(), perms, mtime: self.clock, dir: false });
        Ok(())
    }
    fn rename(&mut self, from: &str, to: &str, replace: bool) -> Res<()> {
        if std::mem::take(&mut self.fail_rename) {
            return Err("rename : échec simulé".into());
        }
        if !replace && self.nodes.contains_key(to) {
            return Err(format!("{to} : existe déjà"));
        }
        self.parent_ok(to)?;
        let moved: Vec<String> = self.nodes.keys().filter(|p| p.as_str() == from || p.starts_with(&format!("{from}/"))).cloned().collect();
        if moved.is_empty() {
            return Err(format!("{from} : introuvable"));
        }
        for p in moved {
            let n = self.nodes.remove(&p).expect("nœud");
            self.nodes.insert(format!("{to}{}", &p[from.len()..]), n);
        }
        Ok(())
    }
    fn remove_file(&mut self, path: &str) -> Res<()> {
        match self.nodes.get(path) {
            Some(n) if !n.dir => {
                self.nodes.remove(path);
                Ok(())
            }
            _ => Err(format!("{path} : pas un fichier")),
        }
    }
    fn remove_dir(&mut self, path: &str) -> Res<()> {
        if self.nodes.keys().any(|p| p.starts_with(&format!("{path}/"))) {
            return Err(format!("{path} : dossier non vide"));
        }
        self.nodes.remove(path).map(|_| ()).ok_or_else(|| format!("{path} : introuvable"))
    }
    fn mkdir(&mut self, path: &str) -> Res<()> {
        self.parent_ok(path)?;
        if self.nodes.contains_key(path) {
            return Err(format!("{path} : existe déjà"));
        }
        self.clock += 1;
        self.nodes.insert(path.into(), MemNode { data: Vec::new(), perms: 0o755, mtime: self.clock, dir: true });
        Ok(())
    }
    fn chmod(&mut self, path: &str, perms: u32) -> Res<()> {
        self.nodes.get_mut(path).map(|n| n.perms = perms).ok_or_else(|| format!("{path} : introuvable"))
    }
}

// ---- SFTP ----

struct Conn {
    deploy: Deployment,
    _ssh: russh::client::Handle<tenet_db::ssh::Client>,
    sftp: russh_sftp::client::SftpSession,
}

/// `RemoteFs` sur une session SFTP, appelé depuis le fil du `Worker` (hors de tout runtime).
struct SftpFs<'a> {
    rt: &'a tokio::runtime::Runtime,
    sftp: &'a russh_sftp::client::SftpSession,
}

fn stat_of(a: &russh_sftp::protocol::FileAttributes) -> Stat {
    let mode = a.permissions.unwrap_or(0);
    Stat { size: a.size.unwrap_or(0), mtime: a.mtime.unwrap_or(0) as u64, perms: mode & 0o7777, dir: a.is_dir(), link: a.is_symlink() }
}

fn not_found(e: &russh_sftp::client::error::Error) -> bool {
    matches!(e, russh_sftp::client::error::Error::Status(s) if s.status_code == russh_sftp::protocol::StatusCode::NoSuchFile)
}

impl RemoteFs for SftpFs<'_> {
    fn realpath(&mut self, path: &str) -> Res<String> {
        let p = if path.is_empty() { "." } else { path };
        self.rt.block_on(self.sftp.canonicalize(p.to_string())).map(|s| s.to_string()).map_err(|e| format!("{p} : {e}"))
    }
    fn list(&mut self, dir: &str) -> Res<Vec<Entry>> {
        let entries = self.rt.block_on(self.sftp.read_dir(dir.to_string())).map_err(|e| format!("{dir} : {e}"))?;
        let mut out = Vec::new();
        for e in entries {
            let n = e.file_name().to_string();
            if n == "." || n == ".." {
                continue;
            }
            let mut stat = stat_of(&e.metadata());
            // Un lien vers un dossier se parcourt comme un dossier.
            if stat.link
                && let Ok(t) = self.rt.block_on(self.sftp.metadata(join(dir, &n)))
            {
                stat.dir = t.is_dir();
            }
            out.push(Entry { name: n, stat });
        }
        sort_entries(&mut out);
        Ok(out)
    }
    fn stat(&mut self, path: &str) -> Res<Option<Stat>> {
        match self.rt.block_on(self.sftp.metadata(path.to_string())) {
            Ok(a) => Ok(Some(stat_of(&a))),
            Err(e) if not_found(&e) => Ok(None),
            Err(e) => Err(format!("{path} : {e}")),
        }
    }
    fn read(&mut self, path: &str) -> Res<Vec<u8>> {
        self.rt.block_on(self.sftp.read(path.to_string())).map_err(|e| format!("{path} : {e}"))
    }
    fn write(&mut self, path: &str, data: &[u8]) -> Res<()> {
        self.rt.block_on(self.sftp.write(path.to_string(), data)).map_err(|e| format!("{path} : {e}"))
    }
    fn rename(&mut self, from: &str, to: &str, replace: bool) -> Res<()> {
        if replace {
            // posix-rename d'OpenSSH : remplacement atomique.
            match self.rt.block_on(self.sftp.posix_rename(from.to_string(), to.to_string())) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(e) => return Err(format!("{to} : {e}")),
            }
            // Sans l'extension : l'ancien de côté, le nouveau à sa place, l'ancien supprimé.
            if self.stat(to)?.is_some() {
                let old = format!("{to}.tenet-old");
                self.rt.block_on(self.sftp.rename(to.to_string(), old.clone())).map_err(|e| format!("{to} : {e}"))?;
                if let Err(e) = self.rt.block_on(self.sftp.rename(from.to_string(), to.to_string())) {
                    let _ = self.rt.block_on(self.sftp.rename(old, to.to_string()));
                    return Err(format!("{to} : {e}"));
                }
                let _ = self.rt.block_on(self.sftp.remove_file(old));
                return Ok(());
            }
        } else if self.stat(to)?.is_some() {
            return Err(format!("{to} : existe déjà"));
        }
        self.rt.block_on(self.sftp.rename(from.to_string(), to.to_string())).map_err(|e| format!("{to} : {e}"))
    }
    fn remove_file(&mut self, path: &str) -> Res<()> {
        self.rt.block_on(self.sftp.remove_file(path.to_string())).map_err(|e| format!("{path} : {e}"))
    }
    fn remove_dir(&mut self, path: &str) -> Res<()> {
        self.rt.block_on(self.sftp.remove_dir(path.to_string())).map_err(|e| format!("{path} : {e}"))
    }
    fn mkdir(&mut self, path: &str) -> Res<()> {
        self.rt.block_on(self.sftp.create_dir(path.to_string())).map_err(|e| format!("{path} : {e}"))
    }
    fn chmod(&mut self, path: &str, perms: u32) -> Res<()> {
        let attrs = russh_sftp::protocol::FileAttributes { permissions: Some(perms), ..Default::default() };
        self.rt.block_on(self.sftp.set_metadata(path.to_string(), attrs)).map_err(|e| format!("{path} : {e}"))
    }
}

async fn open_conn(d: &Deployment) -> Res<Conn> {
    let unseal = |s: &Option<Sealed>| -> Res<Option<String>> {
        match s.as_ref().filter(|s| !s.is_empty()) {
            Some(s) => Ok(Some(crate::deploy::unseal(s)?)),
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
    Ok(Conn { deploy: d.clone(), _ssh: ssh, sftp })
}

// ---- Le fil du réseau ----

#[derive(Clone, Debug)]
pub enum Op {
    /// Ouvre (ou rouvre) la session ; rend le dossier de départ absolu.
    Connect,
    Disconnect,
    List(String),
    /// Télécharge dans le cache, pour l'éditer.
    Open { remote: String, cache: PathBuf },
    /// Renvoie le fichier du cache.
    Put { remote: String, local: PathBuf, expected: Option<Stat>, force: bool },
    /// Le texte distant (comparaison).
    Fetch(String),
    Rename { from: String, to: String },
    Delete(String),
    NewFile(String),
    NewDir(String),
    /// Vers le disque local (fichier seulement).
    Download { remote: String, local: PathBuf },
    /// Un fichier local vers le serveur.
    Upload { local: PathBuf, remote: String },
}

#[derive(Debug)]
pub enum Event {
    Connected { id: String, result: Res<String> },
    Listed { id: String, dir: String, result: Res<Vec<Entry>> },
    Opened { id: String, remote: String, cache: PathBuf, result: Res<Stat> },
    Put { id: String, remote: String, local: PathBuf, result: Res<PutOutcome>, ms: u64 },
    Fetched { id: String, remote: String, result: Res<String> },
    /// Une action finie ; `refresh` : les dossiers à relire.
    Done { id: String, message: String, result: Res<()>, refresh: Vec<String> },
}

struct Job {
    deploy: Deployment,
    op: Op,
}

pub struct Worker {
    tx: Sender<Job>,
    rx: Receiver<Event>,
    pub busy: usize,
}

impl Worker {
    pub fn new(ctx: &egui::Context) -> Self {
        let (tx, jobs) = channel::<Job>();
        let (events, rx) = channel::<Event>();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("tenet-remote".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                let mut conns: HashMap<String, Conn> = HashMap::new();
                for job in jobs {
                    let ev = run(&rt, &mut conns, job);
                    if events.send(ev).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            })
            .ok();
        Self { tx, rx, busy: 0 }
    }

    pub fn start(&mut self, deploy: &Deployment, op: Op) {
        if self.tx.send(Job { deploy: deploy.clone(), op }).is_ok() {
            self.busy += 1;
        }
    }

    pub fn poll(&mut self) -> Vec<Event> {
        let out: Vec<Event> = self.rx.try_iter().collect();
        self.busy = self.busy.saturating_sub(out.len());
        out
    }
}

/// Exécute `f` sur la session du déploiement ; une session tombée (ou une fiche modifiée) est
/// rouverte, et `f` réessayé une fois.
fn with_fs<T>(rt: &tokio::runtime::Runtime, conns: &mut HashMap<String, Conn>, d: &Deployment, mut f: impl FnMut(&mut dyn RemoteFs) -> Res<T>) -> Res<T> {
    let mut last = Err(String::new());
    for fresh in [false, true] {
        if fresh || conns.get(&d.id).is_some_and(|c| c.deploy != *d) {
            conns.remove(&d.id);
        }
        if !conns.contains_key(&d.id) {
            let c = rt.block_on(open_conn(d))?;
            conns.insert(d.id.clone(), c);
        }
        let c = conns.get(&d.id).expect("session ouverte");
        let mut fs = SftpFs { rt, sftp: &c.sftp };
        last = f(&mut fs);
        // Une erreur de chemin n'est pas une session tombée : nouvel essai seulement si la
        // session ne répond plus.
        let dead = last.is_err() && !fresh && rt.block_on(c.sftp.canonicalize(".".to_string())).is_err();
        if !dead {
            return last;
        }
    }
    last
}

fn run(rt: &tokio::runtime::Runtime, conns: &mut HashMap<String, Conn>, job: Job) -> Event {
    let d = job.deploy;
    let id = d.id.clone();
    match job.op {
        Op::Connect => {
            conns.remove(&id);
            let start = start_dir(&d);
            let result = with_fs(rt, conns, &d, |fs| fs.realpath(if start.is_empty() { "." } else { &start }));
            Event::Connected { id, result }
        }
        Op::Disconnect => {
            conns.remove(&id);
            Event::Done { id, message: tr!("Déconnecté de {}", d.name), result: Ok(()), refresh: Vec::new() }
        }
        Op::List(dir) => {
            let result = with_fs(rt, conns, &d, |fs| fs.list(&dir));
            Event::Listed { id, dir, result }
        }
        Op::Open { remote, cache } => {
            let result = with_fs(rt, conns, &d, |fs| download(fs, &remote, &cache));
            Event::Opened { id, remote, cache, result }
        }
        Op::Put { remote, local, expected, force } => {
            let started = Instant::now();
            let result = std::fs::read(&local).map_err(|e| format!("{} : {e}", local.display())).and_then(|data| with_fs(rt, conns, &d, |fs| put(fs, &remote, &data, expected.as_ref(), force)));
            Event::Put { id, remote, local, result, ms: started.elapsed().as_millis() as u64 }
        }
        Op::Fetch(remote) => {
            let result = with_fs(rt, conns, &d, |fs| fs.read(&remote)).map(|b| String::from_utf8_lossy(&b).into_owned());
            Event::Fetched { id, remote, result }
        }
        Op::Rename { from, to } => {
            let result = with_fs(rt, conns, &d, |fs| fs.rename(&from, &to, false));
            let mut refresh = vec![parent(&from)];
            if parent(&to) != parent(&from) {
                refresh.push(parent(&to));
            }
            Event::Done { id, message: tr!("Renommé : {}", name(&to)), result, refresh }
        }
        Op::Delete(path) => {
            let result = with_fs(rt, conns, &d, |fs| remove_all(fs, &path));
            Event::Done { id, message: tr!("Supprimé : {}", path), result, refresh: vec![parent(&path)] }
        }
        Op::NewFile(path) => {
            let result = with_fs(rt, conns, &d, |fs| match fs.stat(&path)? {
                Some(_) => Err(format!("{path} : existe déjà")),
                None => fs.write(&path, b""),
            });
            Event::Done { id, message: tr!("Créé : {}", path), result, refresh: vec![parent(&path)] }
        }
        Op::NewDir(path) => {
            let result = with_fs(rt, conns, &d, |fs| fs.mkdir(&path));
            Event::Done { id, message: tr!("Créé : {}", path), result, refresh: vec![parent(&path)] }
        }
        Op::Download { remote, local } => {
            let result = with_fs(rt, conns, &d, |fs| download(fs, &remote, &local)).map(|_| ());
            Event::Done { id, message: tr!("Téléchargé : {}", local.display()), result, refresh: Vec::new() }
        }
        Op::Upload { local, remote } => {
            let result = std::fs::read(&local).map_err(|e| format!("{} : {e}", local.display())).and_then(|data| with_fs(rt, conns, &d, |fs| put(fs, &remote, &data, None, true))).map(|_| ());
            Event::Done { id, message: tr!("Envoyé : {}", remote), result, refresh: vec![parent(&remote)] }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fs() -> MemFs {
        let mut fs = MemFs::new();
        fs.nodes.insert("/var".into(), MemNode { data: vec![], perms: 0o755, mtime: 1, dir: true });
        fs.nodes.insert("/var/www".into(), MemNode { data: vec![], perms: 0o755, mtime: 1, dir: true });
        fs.put_file("/var/www/index.php", b"<?php echo 1;\n", 0o640);
        fs
    }

    #[test]
    fn paths() {
        assert_eq!(join("/var/www", "a.php"), "/var/www/a.php");
        assert_eq!(join("/var/www/", "a.php"), "/var/www/a.php");
        assert_eq!(join("/", "etc"), "/etc");
        assert_eq!(parent("/var/www/a.php"), "/var/www");
        assert_eq!(parent("/etc"), "/");
        assert_eq!(name("/var/www/a.php"), "a.php");
        assert!(valid_name("a.php") && !valid_name("a/b") && !valid_name("..") && !valid_name(""));
        assert_eq!(perms_string(&Stat { perms: 0o754, dir: true, ..Default::default() }), "drwxr-xr--");
        assert_eq!(date_string(0), "1970-01-01 00:00");
        assert_eq!(date_string(1_700_000_000), "2023-11-14 22:13");
    }

    #[test]
    fn cache_stays_inside_its_root() {
        let root = Path::new("/c/remote");
        assert_eq!(cache_path(root, "Prod", "/var/www/a.php"), Path::new("/c/remote/Prod/var/www/a.php"));
        assert_eq!(cache_path(root, "a/b", "/x/../../etc/passwd"), Path::new("/c/remote/a_b/x/_/_/etc/passwd"));
        assert!(cache_path(root, "..", "/..").starts_with(root));
    }

    #[test]
    fn local_and_remote_paths_mirror() {
        let mut d = Deployment::new("x");
        d.mappings = vec![crate::deploy::Mapping { local: "/p".into(), remote: "/var/www/crm/".into() }, crate::deploy::Mapping { local: "/p/conf.prod.php".into(), remote: "/var/www/crm/conf.php".into() }];
        assert_eq!(local_of(&d, "/var/www/crm/classes/a.php"), Some(PathBuf::from("/p/classes/a.php")));
        assert_eq!(local_of(&d, "/var/www/crm/conf.php"), Some(PathBuf::from("/p/conf.prod.php")));
        assert_eq!(local_of(&d, "/var/www/crm"), Some(PathBuf::from("/p")));
        assert_eq!(local_of(&d, "/var/www/crmx/a"), None);
        assert_eq!(start_dir(&d), "/var/www/crm");
    }

    #[test]
    fn download_then_put_atomically_keeping_permissions() {
        let mut fs = fs();
        let dir = std::env::temp_dir().join(format!("tenet-remote-test-{}", std::process::id()));
        let cache = cache_path(&dir, "prod", "/var/www/index.php");
        let stat = download(&mut fs, "/var/www/index.php", &cache).unwrap();
        assert_eq!(std::fs::read(&cache).unwrap(), b"<?php echo 1;\n");
        std::fs::write(&cache, "<?php echo 2;\n").unwrap();
        let data = std::fs::read(&cache).unwrap();
        let out = put(&mut fs, "/var/www/index.php", &data, Some(&stat), false).unwrap();
        let PutOutcome::Sent(new) = out else { panic!("{out:?}") };
        assert_eq!(fs.read("/var/www/index.php").unwrap(), b"<?php echo 2;\n");
        assert_eq!(new.perms, 0o640, "droits d'origine gardés");
        // Aucun fichier temporaire ne reste.
        assert_eq!(fs.list("/var/www").unwrap().len(), 1);
        // La version envoyée devient l'attendue : un second envoi passe.
        assert!(matches!(put(&mut fs, "/var/www/index.php", b"3", Some(&new), false).unwrap(), PutOutcome::Sent(_)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_changed_remote_file_is_a_conflict() {
        let mut fs = fs();
        let stat = fs.stat("/var/www/index.php").unwrap().unwrap();
        fs.put_file("/var/www/index.php", b"<?php echo 'autre';\n", 0o640);
        let out = put(&mut fs, "/var/www/index.php", b"mine", Some(&stat), false).unwrap();
        assert!(matches!(out, PutOutcome::Conflict(Some(_))));
        assert_eq!(fs.read("/var/www/index.php").unwrap(), b"<?php echo 'autre';\n", "rien d'écrit");
        // Écraser : forcé.
        assert!(matches!(put(&mut fs, "/var/www/index.php", b"mine", Some(&stat), true).unwrap(), PutOutcome::Sent(_)));
        assert_eq!(fs.read("/var/www/index.php").unwrap(), b"mine");
        // Disparu : conflit aussi.
        fs.remove_file("/var/www/index.php").unwrap();
        assert_eq!(put(&mut fs, "/var/www/index.php", b"x", Some(&stat), false).unwrap(), PutOutcome::Conflict(None));
    }

    #[test]
    fn a_failed_rename_leaves_the_original_and_no_temp() {
        let mut fs = fs();
        fs.fail_rename = true;
        assert!(put(&mut fs, "/var/www/index.php", b"new", None, true).is_err());
        assert_eq!(fs.read("/var/www/index.php").unwrap(), b"<?php echo 1;\n");
        assert_eq!(fs.list("/var/www").unwrap().len(), 1);
    }

    #[test]
    fn rename_delete_and_create() {
        let mut fs = fs();
        fs.mkdir("/var/www/lib").unwrap();
        fs.write("/var/www/lib/a.php", b"a").unwrap();
        fs.rename("/var/www/lib", "/var/www/src", false).unwrap();
        assert_eq!(fs.read("/var/www/src/a.php").unwrap(), b"a");
        assert!(fs.rename("/var/www/src", "/var/www/index.php", false).is_err());
        let names: Vec<String> = fs.list("/var/www").unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["src", "index.php"], "dossiers d'abord");
        remove_all(&mut fs, "/var/www/src").unwrap();
        assert_eq!(fs.stat("/var/www/src").unwrap(), None);
    }

    /// Contre un sshd jetable lancé par le test (sshd, ssh-keygen et sftp-server requis), sur
    /// 127.0.0.1 : lister, télécharger, modifier, renvoyer, renommer, supprimer.
    #[test]
    #[ignore]
    fn sftp_against_a_throwaway_sshd() {
        let Some(server) = crate::remote::test_sshd::Sshd::start() else {
            eprintln!("sshd indisponible : test sauté");
            return;
        };
        let base = server.dir.join("site");
        std::fs::create_dir_all(base.join("sub")).unwrap();
        std::fs::write(base.join("a.php"), "<?php echo 1;\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(base.join("a.php"), std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        let remote = base.to_string_lossy().into_owned();
        let mut d = Deployment::new("test");
        d.ssh = server.ssh();
        d.mappings = vec![crate::deploy::Mapping { local: server.dir.join("local"), remote: remote.clone() }];
        let ctx = egui::Context::default();
        let mut w = Worker::new(&ctx);
        let wait = |w: &mut Worker, d: &Deployment, op: Op| {
            w.start(d, op);
            loop {
                if let Some(e) = w.poll().into_iter().next() {
                    return e;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        match wait(&mut w, &d, Op::Connect) {
            Event::Connected { result, .. } => assert_eq!(result.unwrap(), remote),
            e => panic!("{e:?}"),
        }
        match wait(&mut w, &d, Op::List(remote.clone())) {
            Event::Listed { result, .. } => {
                let names: Vec<String> = result.unwrap().into_iter().map(|e| e.name).collect();
                assert_eq!(names, ["sub", "a.php"]);
            }
            e => panic!("{e:?}"),
        }
        let cache = cache_path(&server.dir.join("cache"), &d.name, &format!("{remote}/a.php"));
        let stat = match wait(&mut w, &d, Op::Open { remote: format!("{remote}/a.php"), cache: cache.clone() }) {
            Event::Opened { result, .. } => result.unwrap(),
            e => panic!("{e:?}"),
        };
        assert_eq!(std::fs::read_to_string(&cache).unwrap(), "<?php echo 1;\n");
        std::fs::write(&cache, "<?php echo 2;\n").unwrap();
        match wait(&mut w, &d, Op::Put { remote: format!("{remote}/a.php"), local: cache.clone(), expected: Some(stat), force: false }) {
            Event::Put { result, .. } => assert!(matches!(result.unwrap(), PutOutcome::Sent(_))),
            e => panic!("{e:?}"),
        }
        assert_eq!(std::fs::read_to_string(base.join("a.php")).unwrap(), "<?php echo 2;\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(base.join("a.php")).unwrap().permissions().mode() & 0o777, 0o640);
        }
        // Modifié sur le serveur entre-temps : conflit.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(base.join("a.php"), "<?php echo 'serveur';\n").unwrap();
        match wait(&mut w, &d, Op::Put { remote: format!("{remote}/a.php"), local: cache.clone(), expected: Some(stat), force: false }) {
            Event::Put { result, .. } => assert!(matches!(result.unwrap(), PutOutcome::Conflict(Some(_)))),
            e => panic!("{e:?}"),
        }
        match wait(&mut w, &d, Op::Rename { from: format!("{remote}/a.php"), to: format!("{remote}/b.php") }) {
            Event::Done { result, .. } => result.unwrap(),
            e => panic!("{e:?}"),
        }
        assert!(base.join("b.php").exists() && !base.join("a.php").exists());
        match wait(&mut w, &d, Op::NewDir(format!("{remote}/sub/new"))) {
            Event::Done { result, .. } => result.unwrap(),
            e => panic!("{e:?}"),
        }
        match wait(&mut w, &d, Op::Delete(format!("{remote}/sub"))) {
            Event::Done { result, .. } => result.unwrap(),
            e => panic!("{e:?}"),
        }
        assert!(!base.join("sub").exists());
        match wait(&mut w, &d, Op::Delete(format!("{remote}/b.php"))) {
            Event::Done { result, .. } => result.unwrap(),
            e => panic!("{e:?}"),
        }
        assert!(!base.join("b.php").exists());
    }
}

/// Un sshd jetable en espace utilisateur, pour les tests d'intégration.
#[cfg(test)]
pub mod test_sshd {
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};

    pub struct Sshd {
        pub dir: PathBuf,
        pub port: u16,
        child: Child,
    }

    impl Sshd {
        pub fn start() -> Option<Self> {
            let sshd = ["/usr/bin/sshd", "/usr/sbin/sshd"].into_iter().find(|p| std::path::Path::new(p).exists())?;
            let sftp = ["/usr/lib/ssh/sftp-server", "/usr/lib/openssh/sftp-server", "/usr/libexec/openssh/sftp-server", "/usr/libexec/sftp-server"].into_iter().find(|p| std::path::Path::new(p).exists())?;
            let dir = std::env::temp_dir().join(format!("tenet-sshd-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos()));
            std::fs::create_dir_all(&dir).ok()?;
            for k in ["host", "user"] {
                let ok = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(dir.join(k)).status().ok()?.success();
                if !ok {
                    return None;
                }
            }
            std::fs::copy(dir.join("user.pub"), dir.join("authorized_keys")).ok()?;
            let port = std::net::TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok()?.port();
            let cfg = format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {d}/host\nAuthorizedKeysFile {d}/authorized_keys\nPidFile {d}/pid\nStrictModes no\nUsePAM no\nPasswordAuthentication no\nSubsystem sftp {sftp}\n",
                d = dir.display()
            );
            std::fs::write(dir.join("sshd_config"), cfg).ok()?;
            let child = Command::new(sshd).arg("-D").arg("-e").arg("-f").arg(dir.join("sshd_config")).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
            // Prêt quand le port répond.
            for _ in 0..100 {
                if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    return Some(Self { dir, port, child });
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            None
        }

        pub fn ssh(&self) -> tenet_db::config::Ssh {
            tenet_db::config::Ssh {
                host: "127.0.0.1".into(),
                port: self.port,
                user: std::env::var("USER").unwrap_or_default(),
                auth: tenet_db::config::SshAuth::Key { path: self.dir.join("user").to_string_lossy().into_owned().into(), passphrase: None },
                label: String::new(),
            }
        }
    }

    impl Drop for Sshd {
        fn drop(&mut self) {
            // Seulement le processus lancé par le test, par son identifiant.
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}
