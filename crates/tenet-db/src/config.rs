//! Everything le module base de données remembers, in one JSON file: `~/.config/tenet/db/connections.json`. Passwords are
//! in it too, but sealed (see `vault`): the file can be copied, synced or versioned as is.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Mysql,
    Mariadb,
}

impl Engine {
    pub fn label(self) -> &'static str {
        match self {
            Engine::Mysql => "MySQL",
            Engine::Mariadb => "MariaDB",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tls {
    /// No TLS: through a tunnel, or on a trusted network.
    #[default]
    Off,
    /// TLS, server certificate checked.
    Required,
    /// TLS without checking the certificate (self-signed servers).
    Unverified,
}

/// A password sealed by the vault: `enc:v1:<base64 nonce‖ciphertext>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sealed(pub String);

impl Sealed {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SshAuth {
    /// A private key file, with its passphrase if it has one.
    Key {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        passphrase: Option<Sealed>,
    },
    Password {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<Sealed>,
    },
    /// The keys of the running ssh-agent.
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ssh {
    pub host: String,
    #[serde(default = "ssh_port")]
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
    /// A name for the tunnel (IntelliJ's), shown in the dialog.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
}

fn ssh_port() -> u16 {
    22
}

fn mysql_port() -> u16 {
    3306
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    #[serde(default)]
    pub engine: Engine,
    pub host: String,
    #[serde(default = "mysql_port")]
    pub port: u16,
    #[serde(default)]
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Sealed>,
    /// The database opened at connection (USE).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// The databases shown in the tree; empty: all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schemas: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<Ssh>,
    #[serde(default)]
    pub tls: Tls,
    /// Refuses anything but reads, unless unlocked for the session.
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
    /// Production: a green badge, and confirmation before any write.
    #[serde(default, skip_serializing_if = "is_false")]
    pub production: bool,
    /// Where it came from: "intellij:<uuid>".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub origin: String,
    /// Changed in Tenet after it was imported: a new import from IntelliJ leaves it alone.
    #[serde(default, skip_serializing_if = "is_false")]
    pub edited: bool,
    /// A SQLite file instead of a server: host, port, user, password, SSH and TLS are then
    /// unused, and `engine` stays as it was (an older Tenet still reads the file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlite: Option<SqliteFile>,
}

/// A SQLite database file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqliteFile {
    /// Absolute, or starting with `~/`.
    pub path: String,
    /// Opened read-only by SQLite itself (not unlockable, unlike `Connection::read_only`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only_file: bool,
}

impl SqliteFile {
    /// The path with `~/` expanded.
    pub fn resolved(&self) -> PathBuf {
        match self.path.strip_prefix("~/") {
            Some(rest) => home_dir().join(rest),
            None => PathBuf::from(&self.path),
        }
    }
}

impl Connection {
    pub fn new(name: &str) -> Self {
        Self {
            id: new_id(),
            name: name.to_string(),
            group: String::new(),
            engine: Engine::Mysql,
            host: "127.0.0.1".into(),
            port: 3306,
            user: String::new(),
            password: None,
            database: None,
            schemas: Vec::new(),
            ssh: None,
            tls: Tls::Off,
            read_only: false,
            production: false,
            origin: String::new(),
            edited: false,
            sqlite: None,
        }
    }

    /// A connection to a SQLite file, named after it.
    pub fn new_sqlite(path: &str) -> Self {
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string());
        Self { host: String::new(), port: 0, sqlite: Some(SqliteFile { path: path.to_string(), read_only_file: false }), ..Self::new(&name) }
    }

    /// A copy under its own id, passwords included. Not tied to the import the original came from.
    pub fn duplicate(&self, name: String) -> Self {
        Self { id: new_id(), name, origin: String::new(), edited: false, ..self.clone() }
    }

    pub fn is_sqlite(&self) -> bool {
        self.sqlite.is_some()
    }

    /// What the list shows under the name: the file for SQLite, `summary` otherwise.
    pub fn target(&self) -> String {
        match &self.sqlite {
            Some(f) => f.path.clone(),
            None => self.summary(),
        }
    }

    /// `user@host:port`, through the tunnel if there is one.
    pub fn summary(&self) -> String {
        let target = format!("{}@{}:{}", self.user, self.host, self.port);
        match &self.ssh {
            Some(ssh) => format!("{target} via {}@{}", ssh.user, ssh.host),
            None => target,
        }
    }
}

/// `Name (copie)`, then `Name (copie 2)`…: the first one not taken.
pub fn copy_name<'a>(name: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    (1..)
        .map(|n| if n == 1 { format!("{name} (copie)") } else { format!("{name} (copie {n})") })
        .find(|candidate| !taken.clone().any(|t| t == candidate))
        .unwrap()
}

/// A random id: 128 bits in hex.
pub fn new_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn getrandom(buf: &mut [u8]) {
    // The system's generator (getrandom(2), SecRandomCopyBytes, ProcessPrng).
    getrandom::fill(buf).expect("no random source");
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub font_size: f32,
    pub code_font: String,
    /// LIMIT given to a SELECT that has none: the size of a page.
    pub page_size: u32,
    /// Parallel connections for dumps and loads.
    pub workers: u32,
    /// Rows per INSERT in dumps.
    pub insert_rows: u32,
    /// Ask before running a write on a production connection.
    pub confirm_production_writes: bool,
    pub last_connection: Option<String>,
    pub tree_width: f32,
    pub editor_height: f32,
    /// Trackpad scroll multiplier (egui divides by the screen scale, Hyprland by its scroll_factor).
    pub trackpad_speed: f32,
    /// Mouse wheel: points per notch.
    pub wheel_speed: f32,
    /// The databases last ticked for a run on several bases: `connection id\tdatabase`.
    pub multi_targets: Vec<String>,
    /// Connections opened in parallel per server for a run on several bases.
    pub multi_workers: u32,
    /// Format of Ctrl+C in the grid: tsv, csv, insert, markdown or json.
    pub copy_format: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_size: 14.0,
            code_font: String::new(),
            page_size: 500,
            workers: 6,
            insert_rows: 1000,
            confirm_production_writes: true,
            last_connection: None,
            tree_width: 280.0,
            editor_height: 320.0,
            trackpad_speed: 3.0,
            wheel_speed: 90.0,
            multi_targets: Vec::new(),
            multi_workers: 10,
            copy_format: "tsv".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub version: u32,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub connections: Vec<Connection>,
    /// Object storages (S3 and compatible), apart: nothing that speaks SQL ever sees them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub s3: Vec<S3Account>,
}

/// An S3 storage: AWS, or anything that speaks its protocol (Scaleway, OVH, R2, MinIO…).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3Account {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// `https://s3.fr-par.scw.cloud`; empty: AWS, from the region.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub endpoint: String,
    #[serde(default)]
    pub region: String,
    pub access_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Sealed>,
    /// The only bucket shown: for keys that may not list the buckets.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub bucket: String,
    /// `https://bucket.host/key` instead of `https://host/bucket/key`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub virtual_host: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub production: bool,
}

impl S3Account {
    pub fn new(name: &str) -> Self {
        Self {
            id: new_id(),
            name: name.to_string(),
            group: String::new(),
            endpoint: String::new(),
            region: "eu-west-3".into(),
            access_key: String::new(),
            secret: None,
            bucket: String::new(),
            virtual_host: false,
            read_only: false,
            production: false,
        }
    }

    /// The host, and the bucket if there is only one.
    pub fn summary(&self) -> String {
        let host = if self.endpoint.trim().is_empty() { format!("AWS {}", self.region) } else { self.endpoint.trim().trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/').to_string() };
        if self.bucket.is_empty() { host } else { format!("{host}/{}", self.bucket) }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self { version: 1, settings: Settings::default(), connections: Vec::new(), s3: Vec::new() }
    }
}

/// Le dossier personnel (`%USERPROFILE%` sous Windows).
pub fn home_dir() -> PathBuf {
    #[cfg(windows)]
    let h = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let h = std::env::var_os("HOME");
    h.map(PathBuf::from).filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| PathBuf::from("."))
}

/// Le décalage de l'heure locale sur UTC, en secondes (heure d'été comprise).
pub fn local_offset_secs() -> i64 {
    #[cfg(unix)]
    // SAFETY: localtime_r écrit dans le tm fourni.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&now, &mut tm).is_null() {
            return tm.tm_gmtoff;
        }
        0
    }
    #[cfg(windows)]
    // SAFETY: GetTimeZoneInformation remplit la structure fournie.
    unsafe {
        use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        let mut tz: TIME_ZONE_INFORMATION = std::mem::zeroed();
        let bias = match GetTimeZoneInformation(&mut tz) {
            2 => tz.Bias + tz.DaylightBias,
            0xFFFF_FFFF => return 0,
            _ => tz.Bias + tz.StandardBias,
        };
        -(bias as i64) * 60
    }
    #[cfg(not(any(unix, windows)))]
    0
}

/// Les réglages : `~/.config` (XDG) sous Linux, `~/Library/Application Support` sous macOS,
/// `%APPDATA%` sous Windows (comme Tenet).
fn config_home() -> PathBuf {
    #[cfg(target_os = "macos")]
    return home_dir().join("Library/Application Support");
    #[cfg(windows)]
    return std::env::var_os("APPDATA").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home_dir().join("AppData/Roaming"));
    #[cfg(not(any(windows, target_os = "macos")))]
    return std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home_dir().join(".config"));
}

/// `~/.config/tenet/db` : connexions, historique des requêtes, brouillons SQL.
pub fn config_dir() -> PathBuf {
    let dir = config_home().join("tenet").join("db");
    migrate_legacy(&dir);
    dir
}

pub fn default_path() -> PathBuf {
    config_dir().join("connections.json")
}

/// Une fois : reprend les connexions, l'historique et les brouillons de l'ancien outil de base de
/// données autonome (copiés, l'ancien dossier reste intact).
fn migrate_legacy(dir: &Path) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let old = config_home().join(LEGACY_NAME);
        if dir.join("connections.json").exists() || !old.join(format!("{LEGACY_NAME}.json")).is_file() {
            return;
        }
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::copy(old.join(format!("{LEGACY_NAME}.json")), dir.join("connections.json"));
        for sub in ["history", "scratch"] {
            copy_dir(&old.join(sub), &dir.join(sub));
        }
    });
}

/// Nom de l'ancien outil autonome : seulement pour retrouver ses fichiers et sa clé.
pub(crate) const LEGACY_NAME: &str = concat!("bio", "db");

fn copy_dir(from: &Path, to: &Path) {
    let Ok(rd) = std::fs::read_dir(from) else { return };
    let _ = std::fs::create_dir_all(to);
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            let _ = std::fs::copy(&p, to.join(e.file_name()));
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{} : {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{} : {e}", path.display())),
        }
    }

    /// Written whole to a temporary file, then renamed: never half a file.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let mut json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        json.push(b'\n');
        let tmp = path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut f = options.open(&tmp).map_err(|e| e.to_string())?;
            f.write_all(&json).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    pub fn connection(&self, id: &str) -> Option<&Connection> {
        self.connections.iter().find(|c| c.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_is_independent() {
        let mut c = Connection::new("prod");
        c.password = Some(Sealed("enc:v1:abc".into()));
        c.origin = "intellij:1".into();
        c.edited = true;
        let d = c.duplicate(copy_name(&c.name, ["prod", "prod (copie)"].into_iter()));
        assert_eq!(d.name, "prod (copie 2)");
        assert_ne!(d.id, c.id);
        assert_eq!(d.password, c.password);
        assert!(d.origin.is_empty() && !d.edited);
    }

    #[test]
    fn round_trip() {
        let mut c = Config::default();
        let mut conn = Connection::new("prod");
        conn.ssh = Some(Ssh { host: "h".into(), port: 22, user: "root".into(), auth: SshAuth::Key { path: "~/.ssh/k".into(), passphrase: None }, label: String::new() });
        conn.password = Some(Sealed("enc:v1:abc".into()));
        conn.production = true;
        c.connections.push(conn);
        let dir = std::env::temp_dir().join(format!("tenet-db-test-{}", new_id()));
        let path = dir.join("connections.json");
        c.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), c);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"type\": \"key\""));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A file written before SQLite support (sealed passwords, SSH, every field) reads back
    /// and writes out byte for byte, and without any `sqlite` key.
    #[test]
    fn current_config_reads_back_unchanged() {
        let json = r#"{
  "version": 1,
  "settings": {
    "font_size": 14.0,
    "code_font": "",
    "page_size": 500,
    "workers": 6,
    "insert_rows": 1000,
    "confirm_production_writes": true,
    "last_connection": "0123456789abcdef0123456789abcdef",
    "tree_width": 280.0,
    "editor_height": 320.0,
    "trackpad_speed": 3.0,
    "wheel_speed": 90.0,
    "multi_targets": [],
    "multi_workers": 10,
    "copy_format": "tsv"
  },
  "connections": [
    {
      "id": "0123456789abcdef0123456789abcdef",
      "name": "prod",
      "group": "clients",
      "engine": "mariadb",
      "host": "10.0.0.5",
      "port": 3307,
      "user": "app",
      "password": "enc:v1:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
      "database": "crm",
      "ssh": {
        "host": "bastion.example",
        "port": 22,
        "user": "root",
        "auth": {
          "type": "key",
          "path": "~/.ssh/id_ed25519",
          "passphrase": "enc:v1:ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8="
        }
      },
      "tls": "off",
      "production": true,
      "origin": "intellij:abc"
    },
    {
      "id": "fedcba9876543210fedcba9876543210",
      "name": "local",
      "engine": "mysql",
      "host": "127.0.0.1",
      "port": 3306,
      "user": "root",
      "tls": "required"
    }
  ]
}
"#;
        let c: Config = serde_json::from_str(json).unwrap();
        assert!(c.connections.iter().all(|c| !c.is_sqlite()));
        assert_eq!(c.connections[0].password, Some(Sealed("enc:v1:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=".into())));
        let mut out = serde_json::to_string_pretty(&c).unwrap();
        out.push('\n');
        assert_eq!(out, json);
        assert!(!out.contains("sqlite"));
    }

    #[test]
    fn s3_account_round_trip() {
        let mut c = Config::default();
        assert!(!serde_json::to_string(&c).unwrap().contains("s3"));
        let mut a = S3Account::new("sauvegardes");
        a.endpoint = "https://s3.fr-par.scw.cloud/".into();
        a.bucket = "crm".into();
        a.secret = Some(Sealed("enc:v1:abc".into()));
        assert_eq!(a.summary(), "s3.fr-par.scw.cloud/crm");
        c.s3.push(a);
        let back: Config = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn sqlite_connection_round_trip() {
        let mut c = Config::default();
        c.connections.push(Connection::new_sqlite("~/data/chinook.db"));
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains(r#""sqlite":{"path":"~/data/chinook.db"}"#), "{json}");
        let back: Config = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c);
        let conn = &back.connections[0];
        assert!(conn.is_sqlite());
        assert_eq!(conn.name, "chinook.db");
        assert_eq!(conn.target(), "~/data/chinook.db");
        assert!(conn.sqlite.as_ref().unwrap().resolved().is_absolute());
    }
}
