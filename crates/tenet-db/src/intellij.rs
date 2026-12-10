//! Import of IntelliJ / DataGrip data sources: the IDE's global ones and those of projects
//! (`.idea/dataSources*.xml`), with their SSH tunnels (`options/sshConfigs.xml`). Passwords are
//! in the session keyring under "IntelliJ Platform DB — <uuid>" and "IntelliJ Platform
//! SshConfigPassword — <host>:<port> <uuid>": `secret_services` lists what to fetch.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::config::{Connection, Engine, Ssh, SshAuth};

#[derive(Clone, Debug, Default)]
struct Element {
    name: String,
    attrs: HashMap<String, String>,
    text: String,
    children: Vec<Element>,
}

impl Element {
    fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }

    fn text_of(&self, name: &str) -> Option<&str> {
        self.child(name).map(|c| c.text.trim()).filter(|t| !t.is_empty())
    }

    fn walk<'a>(&'a self, name: &str, out: &mut Vec<&'a Element>) {
        for c in &self.children {
            if c.name == name {
                out.push(c);
            }
            c.walk(name, out);
        }
    }

    fn all(&self, name: &str) -> Vec<&Element> {
        let mut out = Vec::new();
        self.walk(name, &mut out);
        out
    }
}

fn parse(xml: &str) -> Result<Element, String> {
    let mut reader = Reader::from_str(xml);
    let mut stack = vec![Element::default()];
    // `normalized_value` : `unescape_value` disparaît quand quick-xml a sa fonction `encoding`
    // (que demande calamine, du moteur des tableaux).
    let attrs_of = |e: &quick_xml::events::BytesStart| -> HashMap<String, String> {
        e.attributes()
            .flatten()
            .map(|a| (a.key.as_ref().to_string(), a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map(|v| v.into_owned()).unwrap_or_default()))
            .collect()
    };
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(e) => stack.push(Element { name: e.name().as_ref().to_string(), attrs: attrs_of(&e), ..Default::default() }),
            Event::Empty(e) => {
                let el = Element { name: e.name().as_ref().to_string(), attrs: attrs_of(&e), ..Default::default() };
                stack.last_mut().unwrap().children.push(el);
            }
            Event::Text(t) => {
                let raw: &str = &t;
                let s = quick_xml::escape::unescape(raw).map(|c| c.into_owned()).unwrap_or_else(|_| raw.to_string());
                stack.last_mut().unwrap().text.push_str(&s);
            }
            Event::GeneralRef(r) => {
                let name: &str = &r;
                let s = match name {
                    "amp" => "&",
                    "lt" => "<",
                    "gt" => ">",
                    "quot" => "\"",
                    "apos" => "'",
                    _ => "",
                };
                stack.last_mut().unwrap().text.push_str(s);
            }
            Event::End(_) => {
                let el = stack.pop().unwrap();
                match stack.last_mut() {
                    Some(parent) => parent.children.push(el),
                    None => return Ok(el),
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    while stack.len() > 1 {
        let el = stack.pop().unwrap();
        stack.last_mut().unwrap().children.push(el);
    }
    Ok(stack.pop().unwrap())
}

fn read(path: &Path) -> Option<Element> {
    std::fs::read_to_string(path).ok().and_then(|s| parse(&s).ok())
}

/// One data source found, before secrets are fetched.
#[derive(Clone, Debug)]
pub struct Found {
    pub connection: Connection,
    /// Keyring service of the database password.
    pub db_secret: String,
    /// Keyring service of the SSH password, if the tunnel uses one.
    pub ssh_secret: Option<String>,
    /// Where it was declared.
    pub source: PathBuf,
}

#[derive(Clone, Debug)]
struct SshConfig {
    host: String,
    port: u16,
    user: String,
    auth: SshAuth,
    label: String,
    password_service: Option<String>,
}

fn home() -> PathBuf {
    crate::config::home_dir()
}

/// `$USER_HOME$/kdrive/.ssh/k` → an existing path, `kdrive` moved to `biodrive` if needed.
fn key_path(raw: &str) -> String {
    let home = home();
    let p = raw.replace("$USER_HOME$", &home.to_string_lossy());
    if Path::new(&p).exists() {
        return p;
    }
    for (from, to) in [("/kdrive/", "/biodrive/")] {
        let alt = p.replace(from, to);
        if Path::new(&alt).exists() {
            return alt;
        }
    }
    p
}

fn ssh_configs(options: &Path) -> HashMap<String, SshConfig> {
    let mut out = HashMap::new();
    let Some(root) = read(&options.join("sshConfigs.xml")) else { return out };
    for c in root.all("sshConfig") {
        let a = &c.attrs;
        let Some(id) = a.get("id") else { continue };
        let host = a.get("host").cloned().unwrap_or_default();
        let port: u16 = a.get("port").and_then(|p| p.parse().ok()).unwrap_or(22);
        let (auth, password_service) = match (a.get("authType").map(String::as_str), a.get("keyPath")) {
            (Some("PASSWORD"), _) => (SshAuth::Password { password: None }, Some(format!("IntelliJ Platform SshConfigPassword — {host}:{port} {id}"))),
            (_, Some(k)) => (SshAuth::Key { path: key_path(k), passphrase: None }, None),
            _ => (SshAuth::Agent, None),
        };
        out.insert(
            id.clone(),
            SshConfig { host, port, user: a.get("username").cloned().unwrap_or_default(), auth, label: a.get("customName").cloned().unwrap_or_default(), password_service },
        );
    }
    out
}

/// `jdbc:mariadb://host:3306/db?x=y` → (engine, host, port, database).
fn parse_url(url: &str) -> Option<(Engine, String, u16, Option<String>)> {
    let rest = url.strip_prefix("jdbc:")?;
    let (scheme, rest) = rest.split_once("://")?;
    let engine = if scheme.starts_with("mariadb") { Engine::Mariadb } else { Engine::Mysql };
    let rest = rest.split(['?', ';']).next().unwrap_or("");
    let (hostport, db) = match rest.split_once('/') {
        Some((h, d)) => (h, Some(d.to_string()).filter(|d| !d.is_empty())),
        None => (rest, None),
    };
    let hostport = hostport.split(',').next().unwrap_or("");
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || true => (h.to_string(), p.parse().unwrap_or(3306)),
        _ => (hostport.to_string(), 3306),
    };
    let host = if host.parse::<std::net::Ipv4Addr>().is_err() && host.starts_with("127.") { "127.0.0.1".to_string() } else { host };
    Some((engine, host, port, db))
}

/// The data sources of one `dataSources.xml` and its `dataSources.local.xml` sibling.
fn read_pair(shared: &Path, local: &Path, group: &str, ssh: &HashMap<String, SshConfig>, out: &mut Vec<Found>) {
    let Some(root) = read(shared) else { return };
    let local_root = read(local);
    let locals: HashMap<String, &Element> = local_root
        .as_ref()
        .map(|r| r.all("data-source").into_iter().filter_map(|d| Some((d.attrs.get("uuid")?.clone(), d))).collect())
        .unwrap_or_default();
    for ds in root.all("data-source") {
        let Some(uuid) = ds.attrs.get("uuid").cloned() else { continue };
        let name = ds.attrs.get("name").cloned().unwrap_or_else(|| uuid.clone());
        let Some(url) = ds.text_of("jdbc-url") else { continue };
        let Some((mut engine, host, port, database)) = parse_url(url) else { continue };
        if ds.text_of("driver-ref").is_some_and(|d| d.starts_with("mariadb")) {
            engine = Engine::Mariadb;
        }
        let local = locals.get(&uuid);
        let user = local.and_then(|l| l.text_of("user-name")).unwrap_or("").to_string();
        let schemas: Vec<String> = local
            .and_then(|l| l.child("schema-mapping"))
            .map(|m| m.all("name").into_iter().filter_map(|n| n.attrs.get("qname").cloned()).filter(|q| q != "@" && !q.is_empty()).collect())
            .unwrap_or_default();
        let mut found_ssh = None;
        let tunnel = local.and_then(|l| l.child("ssh-properties")).filter(|p| p.text_of("enabled") == Some("true")).and_then(|p| p.text_of("ssh-config-id")).and_then(|id| ssh.get(id));
        let ssh_conf = tunnel.map(|t| {
            found_ssh = t.password_service.clone();
            Ssh { host: t.host.clone(), port: t.port, user: t.user.clone(), auth: t.auth.clone(), label: t.label.clone() }
        });
        let mut c = Connection::new(&name);
        c.group = group.to_string();
        c.engine = engine;
        c.host = host;
        c.port = port;
        c.user = user;
        c.database = database;
        c.schemas = schemas;
        c.ssh = ssh_conf;
        c.origin = format!("intellij:{uuid}");
        out.push(Found { connection: c, db_secret: format!("IntelliJ Platform DB — {uuid}"), ssh_secret: found_ssh, source: shared.to_path_buf() });
    }
}

/// The newest IntelliJ-family config dirs (`~/.config/JetBrains/<Product><Version>`), newest first.
fn ide_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = home().join("Library/Application Support/JetBrains");
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| home().join("AppData/Roaming")).join("JetBrains");
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = home().join(".config/JetBrains");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&base)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("options").is_dir())
        .collect();
    dirs.sort_by_key(|p| std::fs::metadata(p.join("options")).and_then(|m| m.modified()).ok());
    dirs.reverse();
    dirs
}

/// Every data source: the newest IDE's global ones, then those of the projects under `roots`
/// (one level deep: `<root>/<project>/.idea`). Duplicates (same uuid) are kept once.
pub fn discover(roots: &[PathBuf]) -> Vec<Found> {
    let mut out = Vec::new();
    let mut ssh = HashMap::new();
    // Older IDEs first, so the newest wins for each SSH config.
    for dir in ide_dirs().iter().rev() {
        ssh.extend(ssh_configs(&dir.join("options")));
    }
    if let Some(newest) = ide_dirs().first() {
        let o = newest.join("options");
        read_pair(&o.join("dataSources.xml"), &o.join("dataSources.local.xml"), "IntelliJ", &ssh, &mut out);
    }
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        let mut projects: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.join(".idea").is_dir()).collect();
        projects.sort();
        for p in projects {
            let idea = p.join(".idea");
            let group = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            read_pair(&idea.join("dataSources.xml"), &idea.join("dataSources.local.xml"), &group, &ssh, &mut out);
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|f| seen.insert(f.connection.origin.clone()));
    out
}

/// An IntelliJ deployment (`.idea/deployment.xml` + `webServers.xml`), SFTP only.
#[derive(Clone, Debug)]
pub struct FoundDeployment {
    /// The web server's uuid.
    pub id: String,
    pub name: String,
    pub ssh: Ssh,
    /// Keyring service of the SSH password (or key passphrase), if any.
    pub ssh_secret: Option<String>,
    /// (local absolute path, remote absolute path).
    pub mappings: Vec<(PathBuf, String)>,
    /// The project that declares it.
    pub project: PathBuf,
}

/// Every SSH connection of the IntelliJ installs (`options/sshConfigs.xml`), newest IDE winning:
/// (connection, keyring service of its password).
pub fn ssh_connections() -> Vec<(Ssh, Option<String>)> {
    let mut ssh = HashMap::new();
    for dir in ide_dirs().iter().rev() {
        ssh.extend(ssh_configs(&dir.join("options")));
    }
    let mut out: Vec<(Ssh, Option<String>)> = ssh
        .into_values()
        .map(|t| (Ssh { host: t.host, port: t.port, user: t.user, auth: t.auth, label: t.label }, t.password_service))
        .collect();
    out.sort_by(|a, b| (&a.0.label, &a.0.host).cmp(&(&b.0.label, &b.0.host)));
    out
}

/// The SFTP deployments of the projects under `roots` (one level deep) and of `extra` projects.
pub fn discover_deployments(roots: &[PathBuf], extra: &[PathBuf]) -> Vec<FoundDeployment> {
    let mut ssh = HashMap::new();
    let mut global_servers = Vec::new();
    for dir in ide_dirs().iter().rev() {
        ssh.extend(ssh_configs(&dir.join("options")));
    }
    if let Some(newest) = ide_dirs().first()
        && let Some(root) = read(&newest.join("options/webServers.xml"))
    {
        global_servers = root.all("webServer").into_iter().cloned().collect();
    }
    let mut projects: Vec<PathBuf> = extra.iter().filter(|p| p.join(".idea").is_dir()).cloned().collect();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else { continue };
        let mut found: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.join(".idea/deployment.xml").is_file()).collect();
        found.sort();
        projects.extend(found);
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for project in projects {
        let Ok(project) = project.canonicalize() else { continue };
        if !seen.insert(project.clone()) {
            continue;
        }
        let idea = project.join(".idea");
        let Some(deploy) = read(&idea.join("deployment.xml")) else { continue };
        let mut servers = global_servers.clone();
        if let Some(local) = read(&idea.join("webServers.xml")) {
            servers.extend(local.all("webServer").into_iter().cloned());
        }
        for paths in deploy.all("paths") {
            let Some(name) = paths.attrs.get("name") else { continue };
            let Some(server) = servers.iter().rev().find(|w| w.attrs.get("name") == Some(name)) else { continue };
            let Some(ft) = server.child("fileTransfer") else { continue };
            if ft.attrs.get("accessType").is_some_and(|a| a != "SFTP") {
                continue;
            }
            let root_folder = ft.attrs.get("rootFolder").cloned().unwrap_or_default();
            let (conn, secret) = match ft.attrs.get("sshConfigId").and_then(|id| ssh.get(id)) {
                Some(t) => (Ssh { host: t.host.clone(), port: t.port, user: t.user.clone(), auth: t.auth.clone(), label: t.label.clone() }, t.password_service.clone()),
                None => {
                    let host = ft.attrs.get("host").cloned().unwrap_or_default();
                    if host.is_empty() {
                        continue;
                    }
                    let port = ft.attrs.get("port").and_then(|p| p.parse().ok()).unwrap_or(22);
                    (Ssh { host, port, user: ft.attrs.get("username").cloned().unwrap_or_default(), auth: SshAuth::Agent, label: String::new() }, None)
                }
            };
            let mut mappings = Vec::new();
            for m in paths.all("mapping") {
                let (Some(local), Some(remote)) = (m.attrs.get("local"), m.attrs.get("deploy")) else { continue };
                let local = PathBuf::from(local.replace("$PROJECT_DIR$", &project.to_string_lossy()));
                // Relatif au dossier racine du serveur (même s'il commence par « / »).
                let joined = format!("{}/{}", root_folder.trim_end_matches('/'), remote.trim_start_matches('/'));
                // Vide : correspondance inachevée dans IntelliJ, à compléter.
                let remote = if remote.trim().is_empty() {
                    String::new()
                } else if joined.len() > 1 {
                    joined.trim_end_matches('/').to_string()
                } else {
                    joined
                };
                mappings.push((local, remote));
            }
            out.push(FoundDeployment { id: server.attrs.get("id").cloned().unwrap_or_else(|| name.clone()), name: name.clone(), ssh: conn, ssh_secret: secret, mappings, project: project.clone() });
        }
    }
    out
}

/// Keyring passwords of IntelliJ SSH connections, by keyring service.
pub async fn ssh_passwords(services: &[String]) -> HashMap<String, String> {
    crate::vault::intellij_credentials(services).await.map(|m| m.into_iter().map(|(k, (_, pw))| (k, pw)).filter(|(_, pw)| !pw.is_empty()).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(parse_url("jdbc:mariadb://h.example:3307/db?x=1"), Some((Engine::Mariadb, "h.example".into(), 3307, Some("db".into()))));
        assert_eq!(parse_url("jdbc:mysql://127.0.01:13306/"), Some((Engine::Mysql, "127.0.0.1".into(), 13306, None)));
        assert_eq!(parse_url("jdbc:mysql://203.0.113.10:21180"), Some((Engine::Mysql, "203.0.113.10".into(), 21180, None)));
    }

    #[test]
    fn data_source_with_tunnel() {
        let dir = std::env::temp_dir().join(format!("tenet-ij-{}", crate::config::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("dataSources.xml"),
            r#"<project><component name="DataSourceManagerImpl"><data-source source="LOCAL" name="SCW &amp; co" uuid="u1"><driver-ref>mysql.8</driver-ref><jdbc-url>jdbc:mysql://127.0.0.1:3306/?a=1&amp;b=2</jdbc-url></data-source></component></project>"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("dataSources.local.xml"),
            r#"<project><component><data-source name="x" uuid="u1"><user-name>fabio</user-name><schema-mapping><introspection-scope><node kind="schema"><name qname="@" /><name qname="cc_dev" /></node></introspection-scope></schema-mapping><ssh-properties><enabled>true</enabled><ssh-config-id>s1</ssh-config-id></ssh-properties></data-source></component></project>"#,
        )
        .unwrap();
        let ssh = HashMap::from([("s1".to_string(), SshConfig { host: "1.2.3.4".into(), port: 22, user: "root".into(), auth: SshAuth::Agent, label: "box".into(), password_service: None })]);
        let mut out = Vec::new();
        read_pair(&dir.join("dataSources.xml"), &dir.join("dataSources.local.xml"), "g", &ssh, &mut out);
        assert_eq!(out.len(), 1);
        let c = &out[0].connection;
        assert_eq!(c.name, "SCW & co");
        assert_eq!(c.user, "fabio");
        assert_eq!(c.schemas, vec!["cc_dev"]);
        assert_eq!(c.ssh.as_ref().unwrap().host, "1.2.3.4");
        assert_eq!(out[0].db_secret, "IntelliJ Platform DB — u1");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// What an import did.
#[derive(Clone, Debug, Default)]
pub struct Imported {
    pub added: usize,
    pub updated: usize,
    /// Changed in Tenet since the last import: left as they are.
    pub kept: usize,
    pub with_password: usize,
    pub without_password: Vec<String>,
}

/// Finds IntelliJ's data sources, fetches their passwords from the keyring and merges them into
/// `config`, sealed. A connection already imported (same origin) is refreshed, keeping its id
/// and the database module's own flags (read-only, production); a password left empty in IntelliJ keeps the
/// one Tenet has.
pub async fn import(config: &mut crate::config::Config, roots: &[PathBuf], vault: &crate::vault::Vault) -> Result<Imported, String> {
    let found = discover(roots);
    let mut services: Vec<String> = found.iter().map(|f| f.db_secret.clone()).collect();
    services.extend(found.iter().filter_map(|f| f.ssh_secret.clone()));
    let creds = crate::vault::intellij_credentials(&services).await?;
    let mut report = Imported::default();
    for f in found {
        let mut c = f.connection;
        match creds.get(&f.db_secret) {
            Some((user, pw)) if !pw.is_empty() => {
                if c.user.is_empty() && !user.is_empty() {
                    c.user = user.clone();
                }
                c.password = Some(vault.seal(pw));
                report.with_password += 1;
            }
            _ => report.without_password.push(c.name.clone()),
        }
        if let (Some(ssh), Some(service)) = (c.ssh.as_mut(), f.ssh_secret.as_ref())
            && let Some((_, pw)) = creds.get(service).filter(|(_, p)| !p.is_empty())
        {
            match &mut ssh.auth {
                SshAuth::Password { password } => *password = Some(vault.seal(pw)),
                SshAuth::Key { passphrase, .. } => *passphrase = Some(vault.seal(pw)),
                SshAuth::Agent => {}
            }
        }
        match config.connections.iter_mut().find(|old| old.origin == c.origin) {
            // Changed here since: the database module's settings win (a new password, a new host).
            Some(old) if old.edited => {
                report.kept += 1;
            }
            Some(old) => {
                c.id = old.id.clone();
                c.read_only = old.read_only;
                c.production = old.production;
                if c.password.is_none() {
                    c.password = old.password.take();
                }
                *old = c;
                report.updated += 1;
            }
            None => {
                config.connections.push(c);
                report.added += 1;
            }
        }
    }
    Ok(report)
}
