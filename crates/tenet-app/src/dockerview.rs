//! La vue Docker (palette ou Outils › Docker) : les conteneurs groupés par projet compose, leur
//! état, leurs ports, leur consommation (CPU, mémoire), et de quoi les démarrer, les arrêter,
//! les mettre en pause, les supprimer, suivre leurs journaux, y ouvrir un shell ou les
//! inspecter ; en onglets secondaires, les images, les volumes et les réseaux, avec leur
//! nettoyage.
//!
//! Tout appel à docker passe par un fil, avec un délai maximal : l'interface ne l'attend
//! jamais. La liste est relue toutes les 2,5 s, et les statistiques aussi, seulement quand la
//! vue est affichée (c'est son dessin qui les relance).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::text::{LayoutJob, TextWrapping};
use egui::{Align2, Color32, CursorIcon, FontId, Id, Key, Modifiers, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use serde_json::Value;

use crate::docker::{Kind, shell_quote};
use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::{theme, widgets};

const REFRESH: Duration = Duration::from_millis(2500);
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
const STATS_TIMEOUT: Duration = Duration::from_secs(20);
const ACTION_TIMEOUT: Duration = Duration::from_secs(120);
/// `compose up` peut tirer des images : plus long.
const UP_TIMEOUT: Duration = Duration::from_secs(900);
const ROW_H: f32 = 34.0;
const LOG_LINES: usize = 5000;

// ---------------------------------------------------------------- données

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum State {
    Running,
    /// En marche, mais son contrôle de santé échoue.
    Unhealthy,
    /// En marche, contrôle de santé pas encore passé.
    Starting,
    Restarting,
    Paused,
    Created,
    Exited,
    Dead,
    Other,
}

impl State {
    fn of(state: &str, health: &str) -> State {
        match state {
            "running" => match health {
                "unhealthy" => State::Unhealthy,
                "starting" => State::Starting,
                _ => State::Running,
            },
            "restarting" => State::Restarting,
            "paused" => State::Paused,
            "created" => State::Created,
            "exited" => State::Exited,
            "dead" => State::Dead,
            _ => State::Other,
        }
    }

    pub fn is_up(self) -> bool {
        matches!(self, State::Running | State::Unhealthy | State::Starting | State::Restarting)
    }

    fn color(self) -> Color32 {
        match self {
            State::Running => theme::SUCCESS,
            State::Unhealthy | State::Dead => theme::DANGER,
            State::Starting | State::Restarting => theme::WARNING,
            State::Paused => theme::ACCENT_TEXT,
            State::Created | State::Exited | State::Other => theme::FAINT,
        }
    }

    fn label(self) -> &'static str {
        match self {
            State::Running => t("En marche"),
            State::Unhealthy => t("Défaillant"),
            State::Starting => t("Démarrage"),
            State::Restarting => t("Redémarre"),
            State::Paused => t("En pause"),
            State::Created => t("Créé"),
            State::Exited => t("Arrêté"),
            State::Dead => t("Mort"),
            State::Other => t("Inconnu"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    /// Port publié sur l'hôte ; None : seulement exposé.
    pub host: Option<u16>,
    pub container: u16,
    pub proto: String,
}

#[derive(Clone, Debug, Default)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: Option<State>,
    /// « Up 13 hours (healthy) », « Exited (0) 2 hours ago »…
    pub status: String,
    pub ports: Vec<Port>,
    pub project: Option<String>,
    pub service: String,
    pub working_dir: String,
    pub config_files: Vec<String>,
    pub networks: Vec<String>,
}

impl Container {
    pub fn state(&self) -> State {
        self.state.unwrap_or(State::Other)
    }

    /// Code de sortie d'un conteneur arrêté (« Exited (137) … »).
    pub fn exit_code(&self) -> Option<i32> {
        let rest = self.status.strip_prefix("Exited (")?;
        rest[..rest.find(')')?].parse().ok()
    }
}

/// Les étiquettes de `docker ps` : « k=v,k=v ». Une valeur peut contenir des virgules (les
/// dépendances compose) : un morceau sans « clé= » continue la valeur précédente.
pub fn parse_labels(s: &str) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    let mut last: Option<String> = None;
    for piece in s.split(',') {
        match piece.split_once('=') {
            Some((k, v)) if !k.is_empty() && !k.contains(' ') => {
                out.insert(k.to_string(), v.to_string());
                last = Some(k.to_string());
            }
            _ => {
                if let Some(v) = last.as_ref().and_then(|k| out.get_mut(k)) {
                    v.push(',');
                    v.push_str(piece);
                }
            }
        }
    }
    out
}

/// « 0.0.0.0:8080->80/tcp, [::]:8080->80/tcp, 9000/tcp » ; les doublons IPv4 / IPv6 en moins,
/// les plages (« 8000-8002->8000-8002/tcp ») dépliées.
pub fn parse_ports(s: &str) -> Vec<Port> {
    fn range(s: &str) -> Option<(u16, u16)> {
        match s.split_once('-') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => s.parse().ok().map(|p| (p, p)),
        }
    }
    let mut out: Vec<Port> = Vec::new();
    for item in s.split(", ").map(str::trim).filter(|i| !i.is_empty()) {
        let (spec, proto) = item.rsplit_once('/').unwrap_or((item, "tcp"));
        let (host, cont) = match spec.split_once("->") {
            Some((h, c)) => (Some(h.rsplit_once(':').map_or(h, |(_, p)| p)), c),
            None => (None, spec),
        };
        let Some((c0, c1)) = range(cont) else { continue };
        let h0 = host.and_then(range).map(|r| r.0);
        for k in 0..=(c1.saturating_sub(c0)).min(15) {
            let p = Port { host: h0.map(|h| h + k), container: c0 + k, proto: proto.to_string() };
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Une sortie JSON de docker : un tableau, un objet, ou un objet par ligne.
fn json_values(out: &str) -> Vec<Value> {
    match serde_json::from_str::<Value>(out.trim()) {
        Ok(Value::Array(a)) => a,
        Ok(v @ Value::Object(_)) => vec![v],
        _ => out.lines().filter_map(|l| serde_json::from_str(l.trim()).ok()).collect(),
    }
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_string()
}

fn list(v: &str) -> Vec<String> {
    v.split(',').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect()
}

/// `docker ps -a --no-trunc --format json`.
pub fn parse_containers(out: &str) -> Vec<Container> {
    json_values(out)
        .iter()
        .map(|v| {
            let labels = parse_labels(&s(v, "Labels"));
            let status = s(v, "Status");
            // HealthStatus n'existe que dans les versions récentes : sinon, lu dans Status.
            let mut health = s(v, "HealthStatus");
            if health.is_empty() || health == "none" {
                health = if status.contains("(unhealthy)") {
                    "unhealthy".into()
                } else if status.contains("(health: starting)") {
                    "starting".into()
                } else {
                    String::new()
                };
            }
            Container {
                id: s(v, "ID"),
                name: s(v, "Names").split(',').next().unwrap_or("").trim_start_matches('/').to_string(),
                image: s(v, "Image"),
                state: Some(State::of(&s(v, "State"), &health)),
                ports: parse_ports(&s(v, "Ports")),
                project: labels.get("com.docker.compose.project").filter(|p| !p.is_empty()).cloned(),
                service: labels.get("com.docker.compose.service").cloned().unwrap_or_default(),
                working_dir: labels.get("com.docker.compose.project.working_dir").cloned().unwrap_or_default(),
                config_files: labels.get("com.docker.compose.project.config_files").map(|f| list(f)).unwrap_or_default(),
                networks: list(&s(v, "Networks")),
                status,
            }
        })
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    /// En pour cent d'un cœur (peut dépasser 100).
    pub cpu: f32,
    pub mem: u64,
    pub mem_perc: f32,
}

/// `docker stats --no-stream --format json`, par nom de conteneur.
pub fn parse_stats(out: &str) -> HashMap<String, Stats> {
    let perc = |x: String| x.trim().trim_end_matches('%').trim().parse::<f32>().unwrap_or(0.0);
    json_values(out)
        .iter()
        .map(|v| {
            let usage = s(v, "MemUsage");
            let mem = parse_size(usage.split(" / ").next().unwrap_or("")).unwrap_or(0);
            (s(v, "Name"), Stats { cpu: perc(s(v, "CPUPerc")), mem, mem_perc: perc(s(v, "MemPerc")) })
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct Image {
    pub id: String,
    pub repo: String,
    pub tag: String,
    pub size: u64,
    /// « 13 hours ago ».
    pub created_since: String,
    pub created: String,
    pub in_use: bool,
}

impl Image {
    pub fn dangling(&self) -> bool {
        self.repo == "<none>" || self.repo.is_empty()
    }

    /// Ce qui la désigne pour `docker rmi` : le nom et l'étiquette (n'enlève que ce nom si
    /// l'image en a plusieurs), sinon l'identifiant.
    pub fn reference(&self) -> String {
        if self.dangling() || self.tag == "<none>" { self.id.clone() } else { format!("{}:{}", self.repo, self.tag) }
    }
}

/// `docker images --format json`. Utilisée : le compte « Containers » s'il est donné, sinon un
/// conteneur qui porte son nom ou son identifiant.
pub fn parse_images(out: &str, containers: &[Container]) -> Vec<Image> {
    json_values(out)
        .iter()
        .map(|v| {
            let mut img = Image {
                id: s(v, "ID").trim_start_matches("sha256:").to_string(),
                repo: s(v, "Repository"),
                tag: s(v, "Tag"),
                size: parse_size(&s(v, "Size")).unwrap_or(0),
                created_since: s(v, "CreatedSince"),
                created: s(v, "CreatedAt"),
                in_use: false,
            };
            img.in_use = match s(v, "Containers").parse::<u32>() {
                Ok(n) => n > 0,
                Err(_) => containers.iter().any(|c| {
                    let r = img.reference();
                    c.image == r || (img.tag == "latest" && c.image == img.repo) || (!img.id.is_empty() && c.image.trim_start_matches("sha256:").starts_with(&img.id))
                }),
            };
            img
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct Volume {
    pub name: String,
    pub driver: String,
    pub project: String,
    pub anonymous: bool,
    pub in_use: bool,
}

/// `docker volume ls --format json`, et la liste (un nom par ligne) des volumes sans conteneur
/// (`--filter dangling=true`).
pub fn parse_volumes(out: &str, dangling: &str) -> Vec<Volume> {
    let unused: HashSet<&str> = dangling.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    json_values(out)
        .iter()
        .map(|v| {
            let labels = parse_labels(&s(v, "Labels"));
            let name = s(v, "Name");
            Volume {
                in_use: !unused.contains(name.as_str()),
                driver: s(v, "Driver"),
                project: labels.get("com.docker.compose.project").cloned().unwrap_or_default(),
                anonymous: labels.contains_key("com.docker.volume.anonymous"),
                name,
            }
        })
        .collect()
}

#[derive(Clone, Debug, Default)]
pub struct Network {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
    pub project: String,
    pub in_use: bool,
}

impl Network {
    /// bridge, host, none : ceux de docker, qu'on ne supprime pas.
    pub fn builtin(&self) -> bool {
        matches!(self.name.as_str(), "bridge" | "host" | "none")
    }
}

/// `docker network ls --format json` ; utilisé : un conteneur y est branché.
pub fn parse_networks(out: &str, containers: &[Container]) -> Vec<Network> {
    json_values(out)
        .iter()
        .map(|v| {
            let labels = parse_labels(&s(v, "Labels"));
            let name = s(v, "Name");
            Network {
                id: s(v, "ID"),
                in_use: containers.iter().any(|c| c.networks.contains(&name)),
                driver: s(v, "Driver"),
                scope: s(v, "Scope"),
                project: labels.get("com.docker.compose.project").cloned().unwrap_or_default(),
                name,
            }
        })
        .collect()
}

/// « 461MB », « 1.75GB », « 6.887MiB », « 0B » : en octets (unités décimales ou binaires).
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().ok()?;
    let mult: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "b" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        "kib" => 1024.0,
        "mib" => 1024.0 * 1024.0,
        "gib" => 1024.0 * 1024.0 * 1024.0,
        "tib" => 1024.0f64.powi(4),
        _ => return None,
    };
    Some((n * mult).round() as u64)
}

/// En unités décimales, comme docker : « 512 o », « 6,9 Mo », « 461 Mo », « 1,8 Go ».
pub fn fmt_size(bytes: u64) -> String {
    let units = [t("o"), t("Ko"), t("Mo"), t("Go"), t("To")];
    if bytes < 1000 {
        return format!("{bytes} {}", units[0]);
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 999.5 && u + 1 < units.len() {
        v /= 1000.0;
        u += 1;
    }
    if v < 9.95 { format!("{:.1} {}", v, units[u]).replace('.', t(",")) } else { format!("{:.0} {}", v, units[u]) }
}

/// Les durées de docker (« 13 hours », « About a minute », « Less than a second »), en
/// secondes.
pub fn parse_duration(s: &str) -> Option<u64> {
    let s = s.trim().trim_end_matches(" ago").trim();
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("less than a second") {
        return Some(0);
    }
    let (n, unit) = match lower.split_once(' ') {
        Some(("about", rest)) => (1, rest.trim_start_matches("an ").trim_start_matches("a ").to_string()),
        Some((n, rest)) => (n.parse::<u64>().ok()?, rest.to_string()),
        None => return None,
    };
    let unit = unit.split_whitespace().next()?.trim_end_matches('s');
    let secs = match unit {
        "second" => 1,
        "minute" => 60,
        "hour" => 3600,
        "day" => 86_400,
        "week" => 7 * 86_400,
        "month" => 30 * 86_400,
        "year" => 365 * 86_400,
        _ => return None,
    };
    Some(n * secs)
}

/// « 40 s », « 5 min », « 13 h », « 3 j ».
pub fn fmt_duration(secs: u64) -> String {
    if secs < 60 {
        tr!("{} s", secs)
    } else if secs < 3600 {
        tr!("{} min", secs / 60)
    } else if secs < 86_400 {
        tr!("{} h", secs / 3600)
    } else {
        tr!("{} j", secs / 86_400)
    }
}

/// Depuis quand il tourne (« Up 13 hours (healthy) ») ou depuis quand il est arrêté
/// (« Exited (0) 2 hours ago ») : (secondes, en marche).
pub fn since(status: &str) -> Option<(u64, bool)> {
    if let Some(rest) = status.strip_prefix("Up ") {
        let rest = rest.split(" (").next().unwrap_or(rest);
        return parse_duration(rest).map(|d| (d, true));
    }
    let rest = status.split_once(") ").map(|(_, r)| r)?;
    parse_duration(rest).map(|d| (d, false))
}

/// Les conteneurs d'un projet compose, ou les autres (`project` None, en dernier).
#[derive(Clone, Debug, Default)]
pub struct Group {
    pub project: Option<String>,
    pub dir: String,
    pub files: Vec<String>,
    pub members: Vec<usize>,
    pub running: usize,
}

pub fn groups(cs: &[Container]) -> Vec<Group> {
    let mut by: Vec<Group> = Vec::new();
    for (i, c) in cs.iter().enumerate() {
        let k = match by.iter().position(|g| g.project == c.project) {
            Some(k) => k,
            None => {
                by.push(Group { project: c.project.clone(), ..Default::default() });
                by.len() - 1
            }
        };
        let g = &mut by[k];
        g.members.push(i);
        if c.state().is_up() {
            g.running += 1;
        }
        if g.dir.is_empty() {
            g.dir = c.working_dir.clone();
        }
        if g.files.is_empty() {
            g.files = c.config_files.clone();
        }
    }
    by.sort_by(|a, b| match (&a.project, &b.project) {
        (Some(x), Some(y)) => x.to_lowercase().cmp(&y.to_lowercase()),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    by
}

/// Pourquoi docker ne répond pas.
#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    Missing,
    Daemon(String),
    Permission(String),
    Timeout(String, u64),
    Other(String),
}

/// La dernière ligne utile de la sortie d'erreur, classée.
pub fn classify(stderr: &str) -> Problem {
    let line = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("docker").trim().to_string();
    let low = stderr.to_ascii_lowercase();
    if low.contains("permission denied") && (low.contains("docker.sock") || low.contains("docker daemon socket") || low.contains("docker api")) {
        Problem::Permission(line)
    } else if low.contains("cannot connect to the docker daemon") || low.contains("is the docker daemon running") || low.contains("error during connect") {
        Problem::Daemon(line)
    } else {
        Problem::Other(line)
    }
}

impl Problem {
    pub fn title(&self) -> &'static str {
        match self {
            Problem::Missing => t("Docker est introuvable"),
            Problem::Daemon(_) => t("Le démon Docker ne répond pas"),
            Problem::Permission(_) => t("Accès refusé au socket Docker"),
            Problem::Timeout(..) => t("Docker ne répond pas"),
            Problem::Other(_) => t("Erreur de docker"),
        }
    }

    /// Le conseil, et une commande à copier.
    pub fn hint(&self) -> (&'static str, &'static str) {
        match self {
            Problem::Missing => (t("Installez Docker (Docker Engine ou Docker Desktop), puis vérifiez que la commande docker est dans le PATH."), ""),
            Problem::Daemon(_) => (t("Démarrez le service Docker (ou Docker Desktop), puis réessayez."), "sudo systemctl start docker"),
            Problem::Permission(_) => (t("Ajoutez votre compte au groupe docker, puis fermez et rouvrez votre session."), "sudo usermod -aG docker $USER"),
            Problem::Timeout(..) | Problem::Other(_) => ("", ""),
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Problem::Missing => String::new(),
            Problem::Daemon(d) | Problem::Permission(d) | Problem::Other(d) => d.clone(),
            Problem::Timeout(cmd, secs) => tr!("docker {} : pas de réponse après {} s", cmd, secs),
        }
    }

    /// Une ligne, pour la barre d'état.
    pub fn short(&self) -> String {
        match self {
            Problem::Other(d) => d.clone(),
            Problem::Timeout(..) => self.detail(),
            p => p.title().to_string(),
        }
    }
}

// ---------------------------------------------------------------- le Docker du projet

/// Le fichier Docker le plus parlant du projet, comme si on l'ouvrait : un compose à la racine
/// (compose.yaml, compose.yml, docker-compose.yml, docker-compose.yaml, puis les autres), sinon
/// le compose le moins profond, sinon un Dockerfile, le moins profond. Quatre niveaux au plus,
/// sans node_modules, vendor, .git, les dossiers exclus ni les noms de `skip`.
pub fn find_docker_file(root: &Path, skip: &[String], excluded: &[PathBuf]) -> Option<(PathBuf, Kind)> {
    const PREFERRED: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yml", "docker-compose.yaml"];
    let mut best: Option<((u8, usize, usize, PathBuf), Kind)> = None;
    let mut level = vec![root.to_path_buf()];
    let mut seen = 0usize;
    for depth in 0..=4usize {
        let mut next = Vec::new();
        for dir in &level {
            let Ok(rd) = std::fs::read_dir(dir) else { continue };
            let mut entries: Vec<_> = rd.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                seen += 1;
                if seen > 50_000 {
                    break;
                }
                let path = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    let skipped = matches!(name.as_str(), ".git" | "node_modules" | "vendor") || skip.iter().any(|s| s == &name) || excluded.iter().any(|x| x == &path);
                    if !skipped && depth < 4 {
                        next.push(path);
                    }
                } else if let Some(kind) = crate::docker::kind_of(&path) {
                    let lower = name.to_ascii_lowercase();
                    let rank = match kind {
                        Kind::Compose => PREFERRED.iter().position(|p| *p == lower).unwrap_or(PREFERRED.len()),
                        Kind::Dockerfile => usize::from(lower != "dockerfile"),
                    };
                    let key = (u8::from(kind == Kind::Dockerfile), depth, rank, path.clone());
                    if best.as_ref().is_none_or(|(b, _)| key < *b) {
                        best = Some((key, kind));
                    }
                }
            }
        }
        // Un compose trouvé à ce niveau : plus profond ne peut pas faire mieux.
        if best.as_ref().is_some_and(|(_, k)| *k == Kind::Compose) {
            break;
        }
        level = next;
    }
    best.map(|((_, _, _, p), k)| (p, k))
}

/// Le nom de projet que compose donne à un dossier : en minuscules, sans ce qui n'est ni
/// lettre, ni chiffre, ni « - », ni « _ ».
pub fn compose_project_name(dir: &Path) -> String {
    let name = dir.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let clean: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    clean.trim_start_matches(['-', '_']).to_string()
}

/// Ce groupe est-il le projet compose de ce fichier ? Son dossier de travail, l'un de ses
/// fichiers, ou à défaut le nom que compose donne au dossier.
pub fn matches_project(g: &Group, file: &Path) -> bool {
    let Some(project) = &g.project else { return false };
    let dir = file.parent().unwrap_or(Path::new(""));
    let same = |a: &Path, b: &Path| a == b || std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok()).is_some_and(|(x, y)| x == y);
    (!g.dir.is_empty() && same(Path::new(&g.dir), dir)) || g.files.iter().any(|f| same(Path::new(f), file)) || (g.dir.is_empty() && *project == compose_project_name(dir))
}

/// Ce qui dit à l'application s'il faut l'icône Docker : le fichier du projet, et des
/// conteneurs du projet en marche.
#[derive(Clone, Debug, Default)]
pub struct Hint {
    pub file: Option<(PathBuf, Kind)>,
    pub running: bool,
}

/// À lancer dans un fil (lit le disque, et docker si aucun fichier n'est trouvé).
pub fn probe(root: &Path, skip: &[String], excluded: &[PathBuf]) -> Hint {
    let file = find_docker_file(root, skip, excluded);
    let running = file.is_none()
        && run_docker(&sv(&["ps", "--no-trunc", "--format", "json"]), None, Duration::from_secs(5))
            .map(|o| parse_containers(&o).iter().any(|c| !c.working_dir.is_empty() && Path::new(&c.working_dir).starts_with(root)))
            .unwrap_or(false);
    Hint { file, running }
}

// ---------------------------------------------------------------- docker en arrière-plan

#[cfg(unix)]
fn own_group(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

#[cfg(not(unix))]
fn own_group(_cmd: &mut std::process::Command) {}

/// Arrête un processus lancé ici, et ce qu'il a lancé (le greffon compose) : son groupe.
fn stop_child(child: &mut Child) {
    #[cfg(unix)]
    // SAFETY: le groupe du processus est le sien (process_group(0)) : seulement ce qu'on a lancé.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGTERM);
    }
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn docker_cmd(args: &[String], cwd: Option<&Path>) -> std::process::Command {
    let mut cmd = crate::platform::tied_command("docker");
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(d) = cwd.filter(|d| d.is_dir()) {
        cmd.current_dir(d);
    }
    own_group(&mut cmd);
    cmd
}

/// Lance docker et attend sa sortie, au plus `timeout`. À n'appeler que hors du fil de
/// l'interface.
pub fn run_docker(args: &[String], cwd: Option<&Path>, timeout: Duration) -> Result<String, Problem> {
    let mut child = docker_cmd(args, cwd).spawn().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { Problem::Missing } else { Problem::Other(e.to_string()) })?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let ro = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut b);
        }
        b
    });
    let re = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_end(&mut b);
        }
        b
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if start.elapsed() > timeout => {
                stop_child(&mut child);
                // Les fils de lecture finiront seuls : on ne les attend pas.
                return Err(Problem::Timeout(args.first().cloned().unwrap_or_default(), timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(e) => return Err(Problem::Other(e.to_string())),
        }
    };
    let (o, e) = (ro.join().unwrap_or_default(), re.join().unwrap_or_default());
    if status.success() { Ok(String::from_utf8_lossy(&o).into_owned()) } else { Err(classify(&String::from_utf8_lossy(&e))) }
}

fn sv(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    Containers,
    Images,
    Volumes,
    Networks,
}

const SECTIONS: [Section; 4] = [Section::Containers, Section::Images, Section::Volumes, Section::Networks];

impl Section {
    fn label(self) -> &'static str {
        match self {
            Section::Containers => t("Conteneurs"),
            Section::Images => t("Images"),
            Section::Volumes => t("Volumes"),
            Section::Networks => t("Réseaux"),
        }
    }
}

enum ListData {
    None,
    Images(Vec<Image>),
    Volumes(Vec<Volume>),
    Networks(Vec<Network>),
}

struct Loaded {
    containers: Vec<Container>,
    list: ListData,
    version: Option<String>,
}

fn load(want: Section, version: bool) -> Result<Loaded, Problem> {
    let ps = run_docker(&sv(&["ps", "-a", "--no-trunc", "--format", "json"]), None, LIST_TIMEOUT)?;
    let containers = parse_containers(&ps);
    let list = match want {
        Section::Containers => ListData::None,
        Section::Images => ListData::Images(parse_images(&run_docker(&sv(&["images", "--format", "json"]), None, LIST_TIMEOUT)?, &containers)),
        Section::Volumes => {
            let all = run_docker(&sv(&["volume", "ls", "--format", "json"]), None, LIST_TIMEOUT)?;
            let dangling = run_docker(&sv(&["volume", "ls", "-q", "--filter", "dangling=true"]), None, LIST_TIMEOUT)?;
            ListData::Volumes(parse_volumes(&all, &dangling))
        }
        Section::Networks => ListData::Networks(parse_networks(&run_docker(&sv(&["network", "ls", "--format", "json"]), None, LIST_TIMEOUT)?, &containers)),
    };
    let version = if version { run_docker(&sv(&["version", "--format", "{{.Server.Version}}"]), None, LIST_TIMEOUT).ok().map(|v| v.trim().to_string()) } else { None };
    Ok(Loaded { containers, list, version })
}

type Slot<T> = Arc<Mutex<Option<T>>>;

/// Une commande docker lancée depuis la vue.
#[derive(Clone)]
struct Job {
    /// Le conteneur, le projet ou l'objet concerné : une seule commande à la fois pour lui.
    key: String,
    label: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    timeout: Duration,
}

struct Confirm {
    title: String,
    detail: String,
    button: &'static str,
    job: Job,
}

/// Une sortie suivie ligne à ligne (`docker logs -f`).
#[derive(Default)]
struct LogBuf {
    lines: VecDeque<String>,
    open: u8,
    error: Option<String>,
}

struct LogStream {
    title: String,
    /// Pour l'ouvrir dans un terminal : (nom, commande).
    term: (String, String),
    buf: Arc<Mutex<LogBuf>>,
    child: Option<Child>,
    follow: bool,
}

impl LogStream {
    fn spawn(ctx: &egui::Context, title: String, args: Vec<String>, cwd: Option<PathBuf>, term: (String, String)) -> Self {
        let buf: Arc<Mutex<LogBuf>> = Default::default();
        let child = match docker_cmd(&args, cwd.as_deref()).spawn() {
            Ok(mut c) => {
                let outs: Vec<Box<dyn Read + Send>> = [c.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>), c.stderr.take().map(|e| Box::new(e) as Box<dyn Read + Send>)].into_iter().flatten().collect();
                buf.lock().unwrap().open = outs.len() as u8;
                for o in outs {
                    let (buf, ctx) = (buf.clone(), ctx.clone());
                    std::thread::spawn(move || {
                        let mut r = BufReader::new(o);
                        let mut line = Vec::new();
                        while r.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
                            let text = strip_ansi(String::from_utf8_lossy(&line).trim_end_matches(['\n', '\r']));
                            line.clear();
                            let mut b = buf.lock().unwrap();
                            b.lines.push_back(text);
                            if b.lines.len() > LOG_LINES {
                                b.lines.pop_front();
                            }
                            drop(b);
                            ctx.request_repaint_after(Duration::from_millis(50));
                        }
                        buf.lock().unwrap().open -= 1;
                        ctx.request_repaint();
                    });
                }
                Some(c)
            }
            Err(e) => {
                buf.lock().unwrap().error = Some(if e.kind() == std::io::ErrorKind::NotFound { Problem::Missing.title().to_string() } else { e.to_string() });
                None
            }
        };
        Self { title, term, buf, child, follow: true }
    }
}

impl Drop for LogStream {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            // Hors du fil de l'interface : l'arrêt peut prendre une demi-seconde.
            std::thread::spawn(move || stop_child(&mut c));
        }
    }
}

/// Retire les séquences de couleur (ESC [ … lettre).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

enum Panel {
    Logs(LogStream),
    Inspect { title: String, slot: Slot<Result<String, String>>, text: Option<Result<String, String>> },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Col {
    Name,
    Image,
    State,
    Cpu,
    Mem,
    Ports,
    Uptime,
    Tag,
    Id,
    Size,
    Created,
    Usage,
    Driver,
    Scope,
    Project,
    Actions,
}

impl Col {
    fn label(self, section: Section) -> &'static str {
        match self {
            Col::Name if section == Section::Images => t("Dépôt"),
            Col::Name => t("Nom"),
            Col::Image => t("Image"),
            Col::State => t("État"),
            Col::Cpu => "CPU",
            Col::Mem => t("Mémoire"),
            Col::Ports => t("Ports"),
            Col::Uptime => t("Depuis"),
            Col::Tag => t("Étiquette"),
            Col::Id => "ID",
            Col::Size => t("Taille"),
            Col::Created => t("Créée"),
            Col::Usage => t("Usage"),
            Col::Driver => t("Pilote"),
            Col::Scope => t("Portée"),
            Col::Project => t("Projet"),
            Col::Actions => "",
        }
    }

    fn sortable(self) -> bool {
        !matches!(self, Col::Ports | Col::Actions)
    }

    fn right(self) -> bool {
        matches!(self, Col::Cpu | Col::Mem | Col::Size)
    }
}

/// Les colonnes de chaque onglet : (colonne, largeur fixe, part de la place restante).
fn columns(section: Section) -> &'static [(Col, f32, f32)] {
    match section {
        // Pas de colonne d'actions : elles viennent en surimpression au survol.
        Section::Containers => &[(Col::Name, 0.0, 1.3), (Col::Image, 0.0, 1.0), (Col::State, 96.0, 0.0), (Col::Cpu, 62.0, 0.0), (Col::Mem, 74.0, 0.0), (Col::Ports, 116.0, 0.0), (Col::Uptime, 48.0, 0.0)],
        Section::Images => &[(Col::Name, 0.0, 1.4), (Col::Tag, 0.0, 0.8), (Col::Id, 116.0, 0.0), (Col::Size, 84.0, 0.0), (Col::Created, 110.0, 0.0), (Col::Usage, 110.0, 0.0), (Col::Actions, 70.0, 0.0)],
        Section::Volumes => &[(Col::Name, 0.0, 1.4), (Col::Driver, 90.0, 0.0), (Col::Project, 0.0, 0.7), (Col::Usage, 110.0, 0.0), (Col::Actions, 70.0, 0.0)],
        Section::Networks => &[(Col::Name, 0.0, 1.2), (Col::Driver, 90.0, 0.0), (Col::Scope, 80.0, 0.0), (Col::Project, 0.0, 0.7), (Col::Usage, 110.0, 0.0), (Col::Actions, 70.0, 0.0)],
    }
}

/// Les colonnes qui tiennent dans `width` : les moins utiles s'effacent quand la place manque
/// (l'image passe alors sous le nom du conteneur), pour que les colonnes souples gardent au
/// moins 90 px par unité de poids.
fn fit(section: Section, width: f32) -> Vec<(Col, f32, f32)> {
    let mut cols: Vec<(Col, f32, f32)> = columns(section).to_vec();
    let drop = [Col::Image, Col::Ports, Col::Created, Col::Id, Col::Scope, Col::Mem, Col::Driver, Col::Cpu, Col::Uptime, Col::Project, Col::Tag];
    for d in drop {
        let fixed: f32 = cols.iter().map(|c| c.1 + GAP).sum();
        let weights: f32 = cols.iter().map(|c| c.2).sum();
        if width - fixed >= weights * 90.0 {
            break;
        }
        cols.retain(|c| c.0 != d);
    }
    place(&cols, width)
}

const GAP: f32 = 10.0;

/// La place de chaque colonne dans `width` : (x, largeur), en partant de 0.
fn place(cols: &[(Col, f32, f32)], width: f32) -> Vec<(Col, f32, f32)> {
    let gap = GAP;
    let fixed: f32 = cols.iter().map(|c| c.1).sum::<f32>() + gap * cols.len() as f32;
    let weights: f32 = cols.iter().map(|c| c.2).sum();
    let free = (width - fixed).max(weights * 60.0);
    let mut x = 0.0;
    cols.iter()
        .map(|&(c, w, f)| {
            let w = if f > 0.0 { free * f / weights } else { w };
            let r = (c, x, w);
            x += w + gap;
            r
        })
        .collect()
}

/// Ce qu'une rangée ou un bouton demande ; appliqué après le dessin.
enum Intent {
    Run(Job),
    Confirm(Confirm),
    Logs { title: String, args: Vec<String>, cwd: Option<PathBuf>, term: (String, String) },
    Inspect { kind: &'static str, name: String },
    Terminal(String, String),
    Toggle(String),
    Select(String),
    Sort(Col),
    Section(Section),
    Refresh,
}

#[derive(Clone, Copy)]
enum Row {
    Group(usize),
    Item(usize),
}

pub struct DockerTab {
    section: Section,
    containers: Vec<Container>,
    images: Vec<Image>,
    volumes: Vec<Volume>,
    networks: Vec<Network>,
    seen: [bool; 4],
    version: Option<String>,
    problem: Option<Problem>,
    loaded_once: bool,
    load: Slot<(Section, Result<Loaded, Problem>)>,
    loading: bool,
    last_load: Option<Instant>,
    stats: HashMap<String, Stats>,
    stats_slot: Slot<Result<HashMap<String, Stats>, Problem>>,
    stats_running: bool,
    last_stats: Option<Instant>,
    filter: String,
    sort: (Col, bool),
    collapsed: HashSet<String>,
    busy: HashMap<String, String>,
    done: Arc<Mutex<Vec<(String, String, Result<String, String>)>>>,
    message: Option<(String, bool, Instant)>,
    confirm: Option<Confirm>,
    panel: Option<Panel>,
    panel_h: f32,
    /// La rangée choisie (clic ou flèches) : ses actions restent affichées. Clé : nom du
    /// conteneur, ou « project:nom ».
    selected: Option<String>,
    /// Le fichier Docker du projet (icône du pied de page) : son groupe passe en tête, déplié.
    focus: Option<(PathBuf, Kind)>,
    focus_applied: bool,
    /// Faire défiler jusqu'à la rangée choisie (après une flèche).
    reveal: std::cell::Cell<bool>,
    /// Demande à l'application : un terminal (nom, commande).
    pub terminal_request: Option<(String, String)>,
}

impl Default for DockerTab {
    fn default() -> Self {
        Self::new()
    }
}

impl DockerTab {
    pub fn new() -> Self {
        Self {
            section: Section::Containers,
            containers: Vec::new(),
            images: Vec::new(),
            volumes: Vec::new(),
            networks: Vec::new(),
            seen: [false; 4],
            version: None,
            problem: None,
            loaded_once: false,
            load: Default::default(),
            loading: false,
            last_load: None,
            stats: HashMap::new(),
            stats_slot: Default::default(),
            stats_running: false,
            last_stats: None,
            filter: String::new(),
            sort: (Col::Name, false),
            collapsed: HashSet::new(),
            busy: HashMap::new(),
            done: Default::default(),
            message: None,
            confirm: None,
            panel: None,
            panel_h: 260.0,
            selected: None,
            focus: None,
            focus_applied: false,
            reveal: Default::default(),
            terminal_request: None,
        }
    }

    pub fn title(&self) -> String {
        "Docker".into()
    }

    /// Centrer la vue sur le fichier Docker du projet.
    pub fn focus(&mut self, file: PathBuf, kind: Kind) {
        if self.focus.as_ref().map(|f| &f.0) != Some(&file) {
            self.focus_applied = false;
        }
        self.focus = Some((file, kind));
        self.section = Section::Containers;
        self.reload();
    }

    /// Relire tout de suite (à l'ouverture, après une action).
    pub fn reload(&mut self) {
        self.last_load = None;
        self.last_stats = None;
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some((section, r)) = self.load.lock().unwrap().take() {
            self.loading = false;
            self.last_load = Some(Instant::now());
            match r {
                Ok(l) => {
                    self.problem = None;
                    self.loaded_once = true;
                    self.containers = l.containers;
                    self.seen[0] = true;
                    if l.version.is_some() {
                        self.version = l.version;
                    }
                    match l.list {
                        ListData::None => {}
                        ListData::Images(v) => {
                            self.images = v;
                            self.seen[1] = true;
                        }
                        ListData::Volumes(v) => {
                            self.volumes = v;
                            self.seen[2] = true;
                        }
                        ListData::Networks(v) => {
                            self.networks = v;
                            self.seen[3] = true;
                        }
                    }
                    let _ = section;
                    // Première lecture centrée sur le projet : son groupe déplié et choisi, les
                    // autres repliés.
                    if let Some((file, Kind::Compose)) = self.focus.clone().filter(|_| !self.focus_applied) {
                        self.focus_applied = true;
                        for g in groups(&self.containers) {
                            let Some(p) = g.project.clone() else { continue };
                            if matches_project(&g, &file) {
                                self.collapsed.remove(&p);
                                self.selected = Some(format!("project:{p}"));
                            } else {
                                self.collapsed.insert(p);
                            }
                        }
                    }
                }
                Err(p) => {
                    self.problem = Some(p);
                    self.version = None;
                }
            }
        }
        if let Some(r) = self.stats_slot.lock().unwrap().take() {
            self.stats_running = false;
            self.last_stats = Some(Instant::now());
            if let Ok(s) = r {
                self.stats = s;
            }
        }
        let finished: Vec<_> = std::mem::take(&mut *self.done.lock().unwrap());
        for (key, label, r) in finished {
            self.busy.remove(&key);
            self.message = Some(match r {
                Ok(_) => (tr!("{} : terminé", label.trim_end_matches('…')), false, Instant::now()),
                Err(e) => (e, true, Instant::now()),
            });
            self.reload();
        }
        if let Some(Panel::Inspect { slot, text, .. }) = &mut self.panel
            && let Some(r) = slot.lock().unwrap().take()
        {
            *text = Some(r);
        }

        let due = |last: Option<Instant>| last.is_none_or(|t| t.elapsed() >= REFRESH);
        if !self.loading && due(self.last_load) {
            self.loading = true;
            let (slot, ctx2, section, version) = (self.load.clone(), ctx.clone(), self.section, self.version.is_none());
            std::thread::spawn(move || {
                let r = load(section, version);
                *slot.lock().unwrap() = Some((section, r));
                ctx2.request_repaint();
            });
        }
        let want_stats = self.section == Section::Containers && self.problem.is_none() && self.containers.iter().any(|c| c.state().is_up());
        if want_stats && !self.stats_running && due(self.last_stats) {
            self.stats_running = true;
            let (slot, ctx2) = (self.stats_slot.clone(), ctx.clone());
            std::thread::spawn(move || {
                let r = run_docker(&sv(&["stats", "--no-stream", "--format", "json"]), None, STATS_TIMEOUT).map(|o| parse_stats(&o));
                *slot.lock().unwrap() = Some(r);
                ctx2.request_repaint();
            });
        }
        // Seulement tant que la vue est dessinée : cachée, plus rien n'est relu.
        ctx.request_repaint_after(REFRESH);
    }

    fn launch(&mut self, ctx: &egui::Context, job: Job) {
        if self.busy.contains_key(&job.key) {
            return;
        }
        self.busy.insert(job.key.clone(), job.label.clone());
        self.message = Some((job.label.clone(), false, Instant::now()));
        let (done, ctx) = (self.done.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = run_docker(&job.args, job.cwd.as_deref(), job.timeout).map_err(|p| match p {
                Problem::Other(d) => d,
                p => format!("{} — {}", p.title(), p.detail()).trim_end_matches(" — ").to_string(),
            });
            done.lock().unwrap().push((job.key, job.label, r));
            ctx.request_repaint();
        });
    }

    fn apply(&mut self, ctx: &egui::Context, intent: Intent) {
        match intent {
            Intent::Run(job) => self.launch(ctx, job),
            Intent::Confirm(c) => self.confirm = Some(c),
            Intent::Logs { title, args, cwd, term } => self.panel = Some(Panel::Logs(LogStream::spawn(ctx, title, args, cwd, term))),
            Intent::Inspect { kind, name } => {
                let slot: Slot<Result<String, String>> = Default::default();
                let (s2, ctx2, n2) = (slot.clone(), ctx.clone(), name.clone());
                std::thread::spawn(move || {
                    let r = run_docker(&sv(&["inspect", "--type", kind, &n2]), None, LIST_TIMEOUT).map_err(|p| p.short()).map(|o| pretty_json(&o));
                    *s2.lock().unwrap() = Some(r);
                    ctx2.request_repaint();
                });
                self.panel = Some(Panel::Inspect { title: tr!("Inspecter : {}", name), slot, text: None });
            }
            Intent::Terminal(name, cmd) => self.terminal_request = Some((name, cmd)),
            Intent::Select(k) => self.selected = Some(k),
            Intent::Toggle(p) => {
                if !self.collapsed.remove(&p) {
                    self.collapsed.insert(p);
                }
            }
            Intent::Sort(c) => {
                self.sort = if self.sort.0 == c { (c, !self.sort.1) } else { (c, matches!(c, Col::Cpu | Col::Mem | Col::Size | Col::Created)) };
            }
            Intent::Section(s) => {
                if self.section != s {
                    self.section = s;
                    self.sort = (Col::Name, false);
                    self.reload();
                }
            }
            Intent::Refresh => self.reload(),
        }
    }

    // ------------------------------------------------------------ dessin

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        let mut intents: Vec<Intent> = Vec::new();
        let full = ui.available_rect_before_wrap();
        ui.allocate_rect(full, Sense::hover());
        let pad = 12.0;
        let painter = ui.painter().clone();

        // ---- barre du haut : titre, onglets, filtre, nettoyage, relire
        let bar = Rect::from_min_size(pos2(full.min.x + pad, full.min.y + pad), vec2(full.width() - 2.0 * pad, 32.0));
        icons::paint_color(&painter, Icon::IjDocker, Rect::from_center_size(pos2(bar.min.x + 11.0, bar.center().y), vec2(20.0, 20.0)));
        let title = painter.layout_no_wrap("Docker".into(), widgets::semibold(15.0), theme::TEXT);
        let tx = bar.min.x + 28.0;
        painter.galley(pos2(tx, bar.center().y - title.size().y / 2.0), title.clone(), theme::TEXT);
        let mut x = tx + title.size().x + 18.0;
        // Onglets secondaires, en contrôle segmenté.
        let seg_h = 28.0;
        let mut seg_items = Vec::new();
        for s in SECTIONS {
            let n = match s {
                Section::Containers => self.seen[0].then_some(self.containers.len()),
                Section::Images => self.seen[1].then_some(self.images.len()),
                Section::Volumes => self.seen[2].then_some(self.volumes.len()),
                Section::Networks => self.seen[3].then_some(self.networks.len()),
            };
            let label = painter.layout_no_wrap(s.label().into(), widgets::medium(12.5), theme::TEXT);
            let count = n.map(|n| painter.layout_no_wrap(n.to_string(), FontId::proportional(11.0), theme::FAINT));
            let w = label.size().x + count.as_ref().map_or(0.0, |c| c.size().x + 16.0) + 22.0;
            seg_items.push((s, label, count, w));
        }
        let seg_w: f32 = seg_items.iter().map(|i| i.3).sum::<f32>() + 6.0;
        let seg = Rect::from_min_size(pos2(x, bar.center().y - seg_h / 2.0 - 1.0), vec2(seg_w, seg_h + 2.0));
        painter.rect(seg, 8.0, theme::FIELD, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let mut sx = seg.min.x + 3.0;
        for (s, label, count, w) in seg_items {
            let r = Rect::from_min_size(pos2(sx, seg.min.y + 3.0), vec2(w, seg_h - 4.0));
            let resp = ui.interact(r, Id::unique(("docker-seg", s as u8)), Sense::click());
            let on = self.section == s;
            let h = widgets::ease(&ctx, resp.id, resp.hovered());
            if on {
                painter.rect(r, 6.0, theme::RAISE_2, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
            } else if h > 0.0 {
                painter.rect_filled(r, 6.0, theme::RAISE.gamma_multiply(h));
            }
            let color = if on { theme::TEXT } else { theme::mix(theme::MUTED, theme::TEXT, h) };
            painter.galley_with_override_text_color(pos2(r.min.x + 11.0, r.center().y - label.size().y / 2.0), label.clone(), color);
            if let Some(c) = count {
                let cr = Rect::from_min_size(pos2(r.min.x + 11.0 + label.size().x + 6.0, r.center().y - 8.0), vec2(c.size().x + 10.0, 16.0));
                painter.rect_filled(cr, 8.0, if on { widgets::alpha(theme::ACCENT, 0.2) } else { theme::RAISE });
                painter.galley_with_override_text_color(pos2(cr.min.x + 5.0, cr.center().y - c.size().y / 2.0), c, if on { theme::ACCENT_TEXT } else { theme::FAINT });
            }
            if resp.hovered() {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            if resp.clicked() {
                intents.push(Intent::Section(s));
            }
            sx += w;
        }
        x = seg.max.x + 12.0;
        // À droite : relire, nettoyer, filtre.
        let mut right = bar.max.x;
        let rr = Rect::from_min_size(pos2(right - 30.0, bar.center().y - 15.0), vec2(30.0, 30.0));
        let refresh = widgets::icon_button(ui, rr, Id::unique("docker-refresh"), Icon::RotateCw, 15.0, self.loading && self.last_load.is_none());
        if refresh.on_hover_text(t("Relire")).clicked() {
            intents.push(Intent::Refresh);
        }
        right = rr.min.x - 6.0;
        let (prune_label, prune_job) = self.prune_job();
        let pg = painter.layout_no_wrap(prune_label.to_string(), widgets::medium(12.5), theme::TEXT);
        let pr = Rect::from_min_size(pos2(right - pg.size().x - 38.0, bar.center().y - 15.0), vec2(pg.size().x + 38.0, 30.0));
        if pr.min.x > x + 160.0 {
            let resp = ui.interact(pr, Id::unique("docker-prune"), Sense::click());
            let h = widgets::ease(&ctx, resp.id, resp.hovered());
            painter.rect(pr, 7.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
            icons::paint(&painter, Icon::Clean, Rect::from_center_size(pos2(pr.min.x + 17.0, pr.center().y), vec2(14.0, 14.0)), theme::mix(theme::MUTED, theme::TEXT, h));
            painter.galley_with_override_text_color(pos2(pr.min.x + 29.0, pr.center().y - pg.size().y / 2.0), pg, theme::TEXT);
            if resp.hovered() {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            if resp.clicked() {
                intents.push(Intent::Confirm(prune_job));
            }
            right = pr.min.x - 10.0;
        }
        let fw = (right - x).clamp(0.0, 280.0);
        if fw > 80.0 {
            let fr = Rect::from_min_size(pos2(right - fw, bar.center().y - 15.0), vec2(fw, 30.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(fr));
            child.add(egui::TextEdit::singleline(&mut self.filter).hint_text(t("Filtrer…")).desired_width(fr.width()).margin(vec2(8.0, 6.0)));
        }

        // ---- barre d'état
        let status = Rect::from_min_max(pos2(full.min.x, full.max.y - 26.0), full.max);
        painter.rect_filled(status, 0.0, theme::SOLID);
        painter.hline(status.x_range(), status.min.y + 0.5, Stroke::new(1.0, theme::BORDER));
        self.status_bar(&painter, status);

        // ---- corps : la liste, et le panneau des journaux ou de l'inspection
        let body = Rect::from_min_max(pos2(full.min.x + pad, bar.max.y + 10.0), pos2(full.max.x - pad, status.min.y - 8.0));
        let (list_rect, panel_rect) = if self.panel.is_some() && body.height() > 260.0 {
            let h = self.panel_h.clamp(120.0, body.height() - 120.0);
            let split = body.max.y - h;
            let handle = Rect::from_min_max(pos2(body.min.x, split - 6.0), pos2(body.max.x, split + 2.0));
            let resp = ui.interact(handle, Id::unique("docker-split"), Sense::drag());
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(CursorIcon::ResizeVertical);
            }
            if resp.dragged() {
                self.panel_h = (self.panel_h - resp.drag_delta().y).clamp(120.0, body.height() - 120.0);
            }
            (Rect::from_min_max(body.min, pos2(body.max.x, split - 4.0)), Some(Rect::from_min_max(pos2(body.min.x, split + 4.0), body.max)))
        } else {
            (body, None)
        };
        painter.rect(list_rect, 8.0, theme::EDITOR_BG, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);

        if let Some(p) = self.problem.clone().filter(|_| !self.loaded_once || self.containers.is_empty()) {
            self.problem_card(ui, list_rect, &p, &mut intents);
        } else if !self.loaded_once || !self.seen[SECTIONS.iter().position(|s| *s == self.section).unwrap_or(0)] {
            egui::Spinner::new().size(18.0).paint_at(ui, Rect::from_center_size(list_rect.center() - vec2(0.0, 14.0), vec2(18.0, 18.0)));
            painter.text(list_rect.center() + vec2(0.0, 14.0), Align2::CENTER_CENTER, t("Lecture de docker…"), FontId::proportional(12.5), theme::FAINT);
        } else {
            self.list(ui, list_rect, &mut intents);
        }
        if let Some(pr) = panel_rect {
            self.panel_ui(ui, pr, &mut intents);
        }
        self.confirm_ui(&ctx, &mut intents);
        for i in intents {
            self.apply(&ctx, i);
        }
    }

    fn prune_job(&self) -> (&'static str, Confirm) {
        let job = |key: &str, label: &str, args: &[&str]| Job { key: key.into(), label: label.into(), args: sv(args), cwd: None, timeout: ACTION_TIMEOUT };
        match self.section {
            Section::Containers => {
                let n = self.containers.iter().filter(|c| matches!(c.state(), State::Exited | State::Created | State::Dead)).count();
                (t("Supprimer les arrêtés"), Confirm { title: t("Supprimer les conteneurs arrêtés ?").into(), detail: tr!("{} conteneur(s) arrêté(s) seront supprimés, avec leurs données hors volumes.", n), button: t("Supprimer"), job: job("prune:containers", t("Suppression des conteneurs arrêtés…"), &["container", "prune", "-f"]) })
            }
            Section::Images => {
                let n = self.images.iter().filter(|i| !i.in_use).count();
                let size: u64 = self.images.iter().filter(|i| !i.in_use).map(|i| i.size).sum();
                (t("Nettoyer les inutilisées"), Confirm { title: t("Supprimer les images inutilisées ?").into(), detail: tr!("{} image(s) sans conteneur seront supprimées ({}). Il faudra les retélécharger ou les reconstruire.", n, fmt_size(size)), button: t("Supprimer"), job: job("prune:images", t("Nettoyage des images…"), &["image", "prune", "-a", "-f"]) })
            }
            Section::Volumes => {
                let n = self.volumes.iter().filter(|v| !v.in_use).count();
                (t("Nettoyer les inutilisés"), Confirm { title: t("Supprimer les volumes inutilisés ?").into(), detail: tr!("{} volume(s) sans conteneur seront supprimés, avec leurs données. C'est irréversible.", n), button: t("Supprimer"), job: job("prune:volumes", t("Nettoyage des volumes…"), &["volume", "prune", "-a", "-f"]) })
            }
            Section::Networks => {
                let n = self.networks.iter().filter(|v| !v.in_use && !v.builtin()).count();
                (t("Nettoyer les inutilisés"), Confirm { title: t("Supprimer les réseaux inutilisés ?").into(), detail: tr!("{} réseau(x) sans conteneur seront supprimés.", n), button: t("Supprimer"), job: job("prune:networks", t("Nettoyage des réseaux…"), &["network", "prune", "-f"]) })
            }
        }
    }

    fn status_bar(&self, painter: &Painter, r: Rect) {
        let cy = r.center().y;
        let (color, text) = match (&self.problem, &self.version) {
            (Some(p), _) => (theme::DANGER, p.short()),
            (None, Some(v)) => (theme::SUCCESS, tr!("Docker {}", v)),
            (None, None) if self.loaded_once => (theme::SUCCESS, "Docker".to_string()),
            (None, None) => (theme::FAINT, t("Connexion à docker…").to_string()),
        };
        painter.circle_filled(pos2(r.min.x + 16.0, cy), 6.0, widgets::alpha(color, 0.18));
        painter.circle_filled(pos2(r.min.x + 16.0, cy), 3.5, color);
        let g = painter.layout_no_wrap(text, FontId::proportional(12.0), theme::MUTED);
        let mut x = r.min.x + 28.0;
        painter.galley(pos2(x, cy - g.size().y / 2.0), g.clone(), theme::MUTED);
        x += g.size().x;
        if self.loaded_once {
            let up = self.containers.iter().filter(|c| c.state().is_up()).count();
            let txt = format!("  ·  {}", tr!("{} en marche sur {}", up, self.containers.len()));
            let g = painter.layout_no_wrap(txt, FontId::proportional(12.0), theme::FAINT);
            painter.galley(pos2(x, cy - g.size().y / 2.0), g, theme::FAINT);
        }
        if let Some((m, err, at)) = &self.message
            && (*err || at.elapsed() < Duration::from_secs(10) || !self.busy.is_empty())
        {
            let color = if *err { theme::DANGER } else if self.busy.is_empty() { theme::SUCCESS } else { theme::MUTED };
            let g = painter.layout_job(single_line(m, FontId::proportional(12.0), color, (r.width() * 0.55).max(80.0)));
            painter.galley(pos2(r.max.x - 12.0 - g.size().x, cy - g.size().y / 2.0), g, color);
        }
    }

    fn problem_card(&self, ui: &mut Ui, area: Rect, p: &Problem, intents: &mut Vec<Intent>) {
        let card = Rect::from_center_size(area.center(), vec2(area.width().min(520.0) - 24.0, 190.0));
        let painter = ui.painter();
        painter.rect(card, 10.0, theme::SOLID, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
        icons::paint(painter, Icon::Warning, Rect::from_center_size(pos2(card.min.x + 30.0, card.min.y + 32.0), vec2(20.0, 20.0)), theme::WARNING);
        painter.text(pos2(card.min.x + 52.0, card.min.y + 32.0), Align2::LEFT_CENTER, p.title(), widgets::semibold(15.0), theme::TEXT);
        let mut y = card.min.y + 58.0;
        let (hint, command) = p.hint();
        let inner = card.width() - 72.0;
        for (text, color, font) in [(hint.to_string(), theme::MUTED, FontId::proportional(13.0)), (p.detail(), theme::FAINT, FontId::monospace(11.5))] {
            if text.is_empty() {
                continue;
            }
            let g = painter.layout(text, font, color, inner);
            let h = g.size().y;
            painter.galley(pos2(card.min.x + 52.0, y), g, color);
            y += h + 8.0;
        }
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(card.min.x + 52.0, card.max.y - 46.0), pos2(card.max.x - 16.0, card.max.y - 10.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        if !command.is_empty() {
            child.label(egui::RichText::new(command).monospace().color(theme::ACCENT_TEXT));
            if widgets::action_button(&mut child, t("Copier"), false).clicked() {
                child.ctx().copy_text(command.to_string());
            }
        }
        if widgets::action_button(&mut child, t("Réessayer"), false).clicked() {
            intents.push(Intent::Refresh);
        }
    }

    fn list(&mut self, ui: &mut Ui, area: Rect, intents: &mut Vec<Intent>) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter().clone();
        let head = Rect::from_min_size(area.min, vec2(area.width(), 30.0));
        painter.hline(head.x_range(), head.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        let indent = if self.section == Section::Containers { 26.0 } else { 0.0 };
        let inner_w = area.width() - 28.0 - indent - 10.0;
        let cols = fit(self.section, inner_w);
        let x0 = area.min.x + 14.0 + indent;
        for &(c, cx, w) in &cols {
            let label = c.label(self.section);
            if label.is_empty() {
                continue;
            }
            let r = Rect::from_min_size(pos2(x0 + cx, head.min.y), vec2(w, head.height()));
            let on = self.sort.0 == c;
            let arrow = if on { if self.sort.1 { " ↓" } else { " ↑" } } else { "" };
            let resp = c.sortable().then(|| ui.interact(r, Id::unique(("docker-col", c as u8)), Sense::click()));
            let hover = resp.as_ref().is_some_and(|r| r.hovered());
            let color = if on || hover { theme::TEXT } else { theme::FAINT };
            let (pos, align) = if c.right() { (pos2(r.max.x, r.center().y), Align2::RIGHT_CENTER) } else { (pos2(r.min.x, r.center().y), Align2::LEFT_CENTER) };
            painter.text(pos, align, format!("{label}{arrow}"), widgets::medium(11.5), color);
            if let Some(resp) = resp {
                if hover {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    intents.push(Intent::Sort(c));
                }
            }
        }
        let mut rows_rect = Rect::from_min_max(pos2(area.min.x + 1.0, head.max.y + 2.0), pos2(area.max.x - 1.0, area.max.y - 2.0));
        if self.section == Section::Containers && self.focus_banner(ui, Rect::from_min_size(rows_rect.min, vec2(rows_rect.width(), 50.0)), intents) {
            rows_rect.min.y += 50.0;
        }
        let rows = self.rows();
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rows_rect).id_salt(("docker-rows", self.section as u8)));
        child.set_clip_rect(rows_rect);
        if rows.is_empty() {
            let msg = if self.filter.trim().is_empty() { t("Rien à afficher") } else { t("Aucun résultat pour ce filtre") };
            painter.text(rows_rect.center(), Align2::CENTER_CENTER, msg, FontId::proportional(13.0), theme::FAINT);
            return;
        }
        child.spacing_mut().item_spacing = vec2(0.0, 0.0);
        // Flèches : la rangée choisie (quand aucun champ n'a le clavier).
        if self.section == Section::Containers && ctx.memory(|m| m.focused().is_none()) && self.confirm.is_none() {
            let (up, down) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown)));
            if up || down {
                let keys: Vec<String> = rows.iter().map(|r| self.row_key(*r)).collect();
                let at = self.selected.as_ref().and_then(|s| keys.iter().position(|k| k == s));
                let next = match (at, down) {
                    (None, _) => 0,
                    (Some(a), true) => (a + 1).min(keys.len() - 1),
                    (Some(a), false) => a.saturating_sub(1),
                };
                self.selected = keys.get(next).cloned();
                self.reveal.set(true);
            }
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(&mut child, ROW_H, rows.len(), |ui, range| {
            for k in range {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                let hovered = ui.rect_contains_pointer(r);
                if hovered {
                    ui.painter().rect_filled(r.shrink2(vec2(4.0, 1.0)), 6.0, theme::mix(theme::EDITOR_BG, theme::RAISE_2, 0.55));
                }
                let x0 = r.min.x + 13.0;
                let selected = self.section == Section::Containers && self.selected.as_deref() == Some(self.row_key(rows[k]).as_str());
                if selected {
                    ui.painter().rect_stroke(r.shrink2(vec2(4.0, 1.0)), 6.0, Stroke::new(1.0, widgets::alpha(theme::ACCENT, 0.6)), StrokeKind::Inside);
                    if self.reveal.take() {
                        ui.scroll_to_rect(r, None);
                    }
                }
                match rows[k] {
                    Row::Group(g) => self.group_row(ui, r, g, hovered || selected, intents),
                    Row::Item(i) => match self.section {
                        Section::Containers => self.container_row(ui, r, x0 + indent, i, &cols, hovered || selected, intents),
                        Section::Images => self.image_row(ui, r, x0, i, &cols, intents),
                        Section::Volumes => self.volume_row(ui, r, x0, i, &cols, intents),
                        Section::Networks => self.network_row(ui, r, x0, i, &cols, intents),
                    },
                }
            }
        });
    }

    fn row_key(&self, r: Row) -> String {
        match r {
            Row::Group(g) => format!("project:{}", self.groups().get(g).and_then(|g| g.project.clone()).unwrap_or_default()),
            Row::Item(i) => self.containers.get(i).map(|c| c.name.clone()).unwrap_or_default(),
        }
    }

    fn matches(&self, fields: &[&str]) -> bool {
        let q = self.filter.trim().to_lowercase();
        q.is_empty() || q.split_whitespace().all(|w| fields.iter().any(|f| f.to_lowercase().contains(w)))
    }

    fn rows(&self) -> Vec<Row> {
        let (col, desc) = self.sort;
        let ord = |o: std::cmp::Ordering| if desc { o.reverse() } else { o };
        let lc = |a: &str, b: &str| a.to_lowercase().cmp(&b.to_lowercase());
        let fcmp = |a: f32, b: f32| a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal);
        match self.section {
            Section::Containers => {
                let mut out = Vec::new();
                for (gi, g) in self.groups().iter().enumerate() {
                    let project = g.project.clone().unwrap_or_default();
                    let pmatch = g.project.is_some() && !self.filter.trim().is_empty() && self.matches(&[&project]);
                    let mut members: Vec<usize> = g
                        .members
                        .iter()
                        .copied()
                        .filter(|&i| {
                            let c = &self.containers[i];
                            let ports: String = c.ports.iter().filter_map(|p| p.host.map(|h| h.to_string())).collect::<Vec<_>>().join(" ");
                            pmatch || self.matches(&[&c.name, &c.image, &c.service, &project, c.state().label(), &c.status, &ports, &c.id[..c.id.len().min(12)]])
                        })
                        .collect();
                    if members.is_empty() {
                        continue;
                    }
                    let st = |i: usize| self.stats.get(&self.containers[i].name).cloned().unwrap_or_default();
                    members.sort_by(|&a, &b| {
                        let (x, y) = (&self.containers[a], &self.containers[b]);
                        ord(match col {
                            Col::Image => lc(&x.image, &y.image),
                            Col::State => x.state().cmp(&y.state()),
                            Col::Cpu => fcmp(st(a).cpu, st(b).cpu),
                            Col::Mem => st(a).mem.cmp(&st(b).mem),
                            Col::Uptime => since(&x.status).map(|s| (s.1, s.0)).cmp(&since(&y.status).map(|s| (s.1, s.0))),
                            _ => lc(&x.name, &y.name),
                        })
                    });
                    out.push(Row::Group(gi));
                    if !self.collapsed.contains(&project) {
                        out.extend(members.into_iter().map(Row::Item));
                    }
                }
                out
            }
            Section::Images => {
                let mut v: Vec<usize> = (0..self.images.len()).filter(|&i| self.matches(&[&self.images[i].repo, &self.images[i].tag, &self.images[i].id])).collect();
                v.sort_by(|&a, &b| {
                    let (x, y) = (&self.images[a], &self.images[b]);
                    ord(match col {
                        Col::Tag => lc(&x.tag, &y.tag),
                        Col::Id => x.id.cmp(&y.id),
                        Col::Size => x.size.cmp(&y.size),
                        Col::Created => x.created.cmp(&y.created),
                        Col::Usage => x.in_use.cmp(&y.in_use),
                        _ => lc(&x.repo, &y.repo).then(lc(&x.tag, &y.tag)),
                    })
                });
                v.into_iter().map(Row::Item).collect()
            }
            Section::Volumes => {
                let mut v: Vec<usize> = (0..self.volumes.len()).filter(|&i| self.matches(&[&self.volumes[i].name, &self.volumes[i].project, &self.volumes[i].driver])).collect();
                v.sort_by(|&a, &b| {
                    let (x, y) = (&self.volumes[a], &self.volumes[b]);
                    ord(match col {
                        Col::Driver => lc(&x.driver, &y.driver),
                        Col::Project => lc(&x.project, &y.project),
                        Col::Usage => x.in_use.cmp(&y.in_use),
                        // Les volumes nommés avant les anonymes (de longs identifiants).
                        _ => x.anonymous.cmp(&y.anonymous).then(lc(&x.name, &y.name)),
                    })
                });
                v.into_iter().map(Row::Item).collect()
            }
            Section::Networks => {
                let mut v: Vec<usize> = (0..self.networks.len()).filter(|&i| self.matches(&[&self.networks[i].name, &self.networks[i].project, &self.networks[i].driver])).collect();
                v.sort_by(|&a, &b| {
                    let (x, y) = (&self.networks[a], &self.networks[b]);
                    ord(match col {
                        Col::Driver => lc(&x.driver, &y.driver),
                        Col::Scope => lc(&x.scope, &y.scope),
                        Col::Project => lc(&x.project, &y.project),
                        Col::Usage => x.in_use.cmp(&y.in_use),
                        _ => lc(&x.name, &y.name),
                    })
                });
                v.into_iter().map(Row::Item).collect()
            }
        }
    }

    /// Les groupes, celui du projet en tête.
    fn groups(&self) -> Vec<Group> {
        let mut g = groups(&self.containers);
        if let Some((file, Kind::Compose)) = &self.focus {
            g.sort_by_key(|x| !matches_project(x, file));
        }
        g
    }

    /// Le bandeau en tête de liste : le compose du projet sans conteneur (le démarrer), ou un
    /// Dockerfile seul (le construire, le lancer).
    fn focus_banner(&self, ui: &mut Ui, r: Rect, intents: &mut Vec<Intent>) -> bool {
        let Some((file, kind)) = &self.focus else { return false };
        if *kind == Kind::Compose && self.groups().iter().any(|g| matches_project(g, file)) {
            return false;
        }
        let pt = ui.painter().clone();
        let card = r.shrink2(vec2(8.0, 5.0));
        pt.rect(card, 7.0, widgets::alpha(theme::ACCENT, 0.08), Stroke::new(1.0, widgets::alpha(theme::ACCENT, 0.35)), StrokeKind::Inside);
        let cy = card.center().y;
        icons::paint(&pt, Icon::Docker, Rect::from_center_size(pos2(card.min.x + 20.0, cy), vec2(16.0, 16.0)), theme::ACCENT_TEXT);
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let rel = short_home(&file.to_string_lossy());
        let text = match kind {
            Kind::Compose => tr!("{} : aucun conteneur pour ce projet", name),
            Kind::Dockerfile => tr!("{} : pas encore d'image ni de conteneur", name),
        };
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(card.min.x + 300.0, card.min.y + 4.0), pos2(card.max.x - 8.0, card.max.y - 4.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
        child.spacing_mut().item_spacing.x = 6.0;
        let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
        let fq = shell_quote(&file.to_string_lossy());
        match kind {
            Kind::Compose => {
                if small_button(&mut child, t("Démarrer (up -d)")).clicked() {
                    intents.push(Intent::Run(Job { key: format!("file:{}", file.display()), label: tr!("docker compose up -d : {}…", name), args: vec!["compose".into(), "-f".into(), file.to_string_lossy().into_owned(), "up".into(), "-d".into()], cwd: Some(dir), timeout: UP_TIMEOUT }));
                }
            }
            Kind::Dockerfile => {
                let image = crate::docker::image_name(file);
                let build = format!("docker build -t {image} -f {fq} {}", shell_quote(&dir.to_string_lossy()));
                if small_button(&mut child, t("Construire et lancer")).clicked() {
                    intents.push(Intent::Terminal(image.clone(), format!("{build} && docker run --rm -it {image}")));
                }
                if small_button(&mut child, t("Construire")).clicked() {
                    intents.push(Intent::Terminal(tr!("Construction de {}", image), build));
                }
            }
        }
        let busy = self.busy.contains_key(&format!("file:{}", file.display()));
        let tw = (child.min_rect().min.x - card.min.x - 44.0).max(40.0);
        pt.galley(pos2(card.min.x + 36.0, cy - 15.0), pt.layout_job(single_line(&text, widgets::medium(12.5), theme::TEXT, tw)), theme::TEXT);
        pt.galley(pos2(card.min.x + 36.0, cy + 1.0), pt.layout_job(single_line(if busy { t("En cours…") } else { &rel }, FontId::proportional(11.0), theme::FAINT, tw)), theme::FAINT);
        true
    }

    fn group_row(&self, ui: &mut Ui, r: Rect, gi: usize, active: bool, intents: &mut Vec<Intent>) {
        let Some(g) = self.groups().into_iter().nth(gi) else { return };
        let pt = ui.painter().clone();
        let cy = r.center().y;
        let x = r.min.x + 12.0;
        let key = g.project.clone().unwrap_or_default();
        let open = !self.collapsed.contains(&key);
        let click = ui.interact(r, Id::unique(("docker-group", &key)), Sense::click());
        if click.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if click.clicked() {
            intents.push(Intent::Toggle(key.clone()));
            intents.push(Intent::Select(format!("project:{key}")));
        }
        icons::paint(&pt, if open { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::from_center_size(pos2(x + 6.0, cy), vec2(12.0, 12.0)), theme::DECOR);
        icons::paint(&pt, Icon::Layers, Rect::from_center_size(pos2(x + 26.0, cy), vec2(15.0, 15.0)), if g.project.is_some() { theme::ACCENT_TEXT } else { theme::DECOR });
        let name = g.project.clone().unwrap_or_else(|| t("Autres conteneurs").to_string());
        let ng = pt.layout_no_wrap(name, widgets::semibold(13.5), theme::TEXT);
        let mut nx = x + 42.0;
        pt.galley(pos2(nx, cy - ng.size().y / 2.0), ng.clone(), theme::TEXT);
        nx += ng.size().x + 10.0;
        // n / m en marche, en pastille.
        let all_up = g.running == g.members.len();
        let color = if g.running == 0 { theme::FAINT } else if all_up { theme::SUCCESS } else { theme::WARNING };
        let cg = pt.layout_no_wrap(format!("{}/{}", g.running, g.members.len()), widgets::medium(11.0), color);
        let pill = Rect::from_min_size(pos2(nx, cy - 9.0), vec2(cg.size().x + 14.0, 18.0));
        pt.rect(pill, 9.0, widgets::alpha(color, 0.12), Stroke::new(1.0, widgets::alpha(color, 0.35)), StrokeKind::Inside);
        pt.galley(pos2(pill.min.x + 7.0, cy - cg.size().y / 2.0), cg, color);
        nx = pill.max.x + 12.0;
        if !g.dir.is_empty() {
            let w = (r.max.x - 16.0 - nx).max(0.0);
            pt.galley(pos2(nx, cy - 7.0), pt.layout_job(single_line(&short_home(&g.dir), FontId::proportional(11.5), theme::FAINT, w)), theme::FAINT);
        }
        // Actions du projet.
        let Some(project) = g.project.clone() else { return };
        let busy = self.busy.contains_key(&format!("project:{project}"));
        let pkey = format!("project:{project}");
        if busy {
            egui::Spinner::new().size(13.0).paint_at(ui, Rect::from_center_size(pos2(r.max.x - 24.0, cy), vec2(13.0, 13.0)));
            return;
        }
        let more_id = Id::unique(("docker-more", &pkey));
        if !active && !egui::Popup::is_id_open(ui.ctx(), more_id.with("popup")) {
            return;
        }
        let compose = |sub: &[&str]| compose_args(&project, &g.dir, &g.files, sub);
        let job = |sub: &[&str], label: String, timeout| {
            let (args, cwd) = compose(sub);
            Job { key: pkey.clone(), label, args, cwd, timeout }
        };
        let down = || {
            Intent::Confirm(Confirm {
                title: tr!("Arrêter le projet {} ?", project),
                detail: t("docker compose down arrête les conteneurs du projet et les supprime, avec ses réseaux. Les volumes nommés sont gardés.").into(),
                button: t("Arrêter"),
                job: job(&["down"], tr!("docker compose down : {}…", project), ACTION_TIMEOUT),
            })
        };
        let up = || Intent::Run(job(&["up", "-d"], tr!("docker compose up -d : {}…", project), UP_TIMEOUT));
        let bx = overlay(ui, r, 4);
        let id = |s: &str| Id::unique(("docker-pact", &project, s));
        let running = g.running > 0;
        let (icon, tip) = if running { (Icon::Stop, t("Arrêter et supprimer les conteneurs du projet (down)")) } else { (Icon::Play, t("Démarrer le projet (up -d)")) };
        if act_button(ui, pos2(bx, cy), id("main"), icon, tip, false).clicked() {
            intents.push(if running { down() } else { up() });
        }
        if act_button(ui, pos2(bx + 28.0, cy), id("restart"), Icon::RotateCw, t("Redémarrer le projet"), false).clicked() {
            intents.push(Intent::Run(job(&["restart"], tr!("Redémarrage de {}…", project), ACTION_TIMEOUT)));
        }
        if act_button(ui, pos2(bx + 56.0, cy), id("logs"), Icon::FileText, t("Journaux du projet"), false).clicked() {
            let (args, cwd) = compose(&["logs", "-f", "--tail", "500"]);
            let term_cmd = format!("docker {}", args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" "));
            intents.push(Intent::Logs { title: tr!("Journaux : {}", project), args, cwd, term: (tr!("Journaux de {}", project), term_cmd) });
        }
        let more = act_button(ui, pos2(bx + 84.0, cy), more_id, Icon::Kebab, t("Autres actions"), false);
        egui::Popup::menu(&more).frame(widgets::menu_frame()).show(|ui| {
            widgets::width(ui, 240.0);
            if menu_item(ui, t("Démarrer le projet (up -d)"), Icon::Play) {
                intents.push(up());
            }
            if menu_item(ui, t("Arrêter et supprimer les conteneurs du projet (down)"), Icon::Stop) {
                intents.push(down());
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn container_row(&self, ui: &mut Ui, r: Rect, x0: f32, i: usize, cols: &[(Col, f32, f32)], active: bool, intents: &mut Vec<Intent>) {
        let c = &self.containers[i];
        let pt = ui.painter().clone();
        let cy = r.center().y;
        let state = c.state();
        let busy = self.busy.get(&c.name);
        let stats = self.stats.get(&c.name).filter(|_| state.is_up() || state == State::Paused);
        let image_shown = cols.iter().any(|c| c.0 == Col::Image);
        if ui.interact(r, Id::unique(("docker-row", &c.id)), Sense::click()).clicked() {
            intents.push(Intent::Select(c.name.clone()));
        }
        for &(col, cx, w) in cols {
            let cell = Rect::from_min_size(pos2(x0 + cx, r.min.y), vec2(w, r.height()));
            match col {
                Col::Name => {
                    let dot = pos2(cell.min.x - 13.0, cy);
                    if busy.is_some() {
                        egui::Spinner::new().size(11.0).color(theme::ACCENT_TEXT).paint_at(ui, Rect::from_center_size(dot, vec2(11.0, 11.0)));
                    } else {
                        status_dot(&pt, dot, state.color(), state.is_up());
                    }
                    // Dans un projet : le service en principal (le projet est dans l'en-tête du
                    // groupe) ; le nom complet en dessous seulement s'il sort de l'ordinaire.
                    // Sans colonne Image, l'image passe en dessous.
                    let (main, mut sub) = match (&c.project, c.service.is_empty()) {
                        (Some(p), false) => (c.service.clone(), if is_default_name(&c.name, p, &c.service) { String::new() } else { c.name.clone() }),
                        _ => (c.name.clone(), String::new()),
                    };
                    if sub.is_empty() && !image_shown {
                        sub = short_image(&c.image);
                    }
                    let hover = ui.interact(cell, Id::unique(("docker-name", &c.id)), Sense::hover());
                    hover.on_hover_text(format!("{}\n{}", c.name, c.image));
                    let g = pt.layout_job(single_line(&main, widgets::medium(13.0), theme::TEXT, w));
                    if sub.is_empty() {
                        pt.galley(pos2(cell.min.x, cy - g.size().y / 2.0), g, theme::TEXT);
                    } else {
                        pt.galley(pos2(cell.min.x, cy - g.size().y + 1.0), g, theme::TEXT);
                        pt.galley(pos2(cell.min.x, cy + 1.0), pt.layout_job(single_line(&sub, FontId::proportional(11.0), theme::FAINT, w)), theme::FAINT);
                    }
                }
                Col::Image => {
                    pt.galley(pos2(cell.min.x, cy - 8.0), pt.layout_job(single_line(&short_image(&c.image), FontId::proportional(12.5), theme::MUTED, w)), theme::MUTED);
                    ui.interact(cell, Id::unique(("docker-image", &c.id)), Sense::hover()).on_hover_text(&c.image);
                }
                Col::State => {
                    let (label, color) = match (busy, c.exit_code()) {
                        (Some(_), _) => (t("En cours…").to_string(), theme::ACCENT_TEXT),
                        (None, Some(code)) if state == State::Exited => (tr!("Arrêté ({})", code), if code == 0 { theme::FAINT } else { theme::mix(theme::FAINT, theme::DANGER, 0.7) }),
                        _ => (state.label().to_string(), state.color()),
                    };
                    let g = pt.layout_no_wrap(label, widgets::medium(11.5), color);
                    let pill = Rect::from_min_size(pos2(cell.min.x, cy - 10.0), vec2((g.size().x + 16.0).min(w), 20.0));
                    pt.rect(pill, 10.0, widgets::alpha(color, 0.12), Stroke::NONE, StrokeKind::Inside);
                    pt.galley(pos2(pill.min.x + 8.0, cy - g.size().y / 2.0), g, color);
                }
                Col::Cpu => {
                    if let Some(s) = stats {
                        meter(&pt, cell, &format!("{:.1} %", s.cpu).replace('.', t(",")), (s.cpu / 100.0).clamp(0.0, 1.0), theme::ACCENT);
                    } else {
                        dash(&pt, cell);
                    }
                }
                Col::Mem => {
                    if let Some(s) = stats {
                        meter(&pt, cell, &fmt_size(s.mem), (s.mem_perc / 100.0).clamp(0.0, 1.0), theme::SQL_SPINE_TOP);
                    } else {
                        dash(&pt, cell);
                    }
                }
                Col::Ports => {
                    let mut px = cell.min.x;
                    let published: Vec<&Port> = c.ports.iter().filter(|p| p.host.is_some()).collect();
                    if published.is_empty() {
                        let exposed: Vec<String> = c.ports.iter().map(|p| p.container.to_string()).collect();
                        let text = if exposed.is_empty() { "—".to_string() } else { exposed.join(", ") };
                        pt.galley(pos2(px, cy - 7.0), pt.layout_job(single_line(&text, FontId::monospace(11.0), theme::FAINT, w)), theme::FAINT);
                    }
                    let mut shown_hosts: Vec<u16> = Vec::new();
                    for (k, p) in published.iter().enumerate() {
                        let host = p.host.unwrap_or(0);
                        if shown_hosts.contains(&host) {
                            continue;
                        }
                        let label = if host == p.container { host.to_string() } else { format!("{host}→{}", p.container) };
                        let g = pt.layout_no_wrap(label, FontId::monospace(11.0), theme::ACCENT_TEXT);
                        let chip = Rect::from_min_size(pos2(px, cy - 10.0), vec2(g.size().x + 22.0, 20.0));
                        if chip.max.x > cell.max.x {
                            let rest = published.len() - k;
                            pt.text(pos2(px, cy), Align2::LEFT_CENTER, format!("+{rest}"), FontId::proportional(11.0), theme::FAINT);
                            break;
                        }
                        shown_hosts.push(host);
                        let resp = ui.interact(chip, Id::unique(("docker-port", &c.id, host)), Sense::click());
                        let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
                        pt.rect(chip, 5.0, theme::mix(widgets::alpha(theme::ACCENT, 0.12), widgets::alpha(theme::ACCENT, 0.3), h), Stroke::new(1.0, widgets::alpha(theme::ACCENT, 0.35 + 0.3 * h)), StrokeKind::Inside);
                        pt.galley(pos2(chip.min.x + 6.0, cy - g.size().y / 2.0), g, theme::ACCENT_TEXT);
                        icons::paint(&pt, Icon::ExternalLink, Rect::from_center_size(pos2(chip.max.x - 9.0, cy), vec2(10.0, 10.0)), theme::ACCENT_TEXT);
                        let url = format!("http://localhost:{host}");
                        if resp.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                        if resp.on_hover_text(&url).clicked() {
                            let _ = crate::platform::open_url(&url);
                        }
                        px = chip.max.x + 5.0;
                    }
                }
                Col::Uptime => match since(&c.status) {
                    Some((d, true)) => {
                        pt.text(pos2(cell.min.x, cy), Align2::LEFT_CENTER, fmt_duration(d), FontId::proportional(12.0), theme::MUTED);
                    }
                    Some((d, false)) => {
                        pt.text(pos2(cell.min.x, cy), Align2::LEFT_CENTER, fmt_duration(d), FontId::proportional(12.0), theme::FAINT);
                    }
                    None => dash(&pt, cell),
                },
                _ => {}
            }
        }
        if busy.is_none() {
            self.container_actions(ui, r, c, active, intents);
        }
    }

    /// Les actions d'un conteneur, en surimpression à droite de sa rangée : démarrer ou arrêter,
    /// redémarrer, journaux, et « ⋯ » pour le reste.
    fn container_actions(&self, ui: &mut Ui, r: Rect, c: &Container, active: bool, intents: &mut Vec<Intent>) {
        let more_id = Id::unique(("docker-more", &c.name));
        if !active && !egui::Popup::is_id_open(ui.ctx(), more_id.with("popup")) {
            return;
        }
        let state = c.state();
        let cy = r.center().y;
        let job = |verb: &str, label: String| Job { key: c.name.clone(), label, args: sv(&[verb, &c.name]), cwd: None, timeout: ACTION_TIMEOUT };
        let id = |s: &str| Id::unique(("docker-act", &c.name, s));
        let bx = overlay(ui, r, 4);
        let (icon, tip, verb, label) = match state {
            State::Paused => (Icon::Play, t("Reprendre"), "unpause", tr!("Reprise de {}…", c.name)),
            s if s.is_up() => (Icon::Stop, t("Arrêter"), "stop", tr!("Arrêt de {}…", c.name)),
            _ => (Icon::Play, t("Démarrer"), "start", tr!("Démarrage de {}…", c.name)),
        };
        if act_button(ui, pos2(bx, cy), id("main"), icon, tip, false).clicked() {
            intents.push(Intent::Run(job(verb, label)));
        }
        if act_button(ui, pos2(bx + 28.0, cy), id("restart"), Icon::RotateCw, t("Redémarrer"), false).clicked() {
            intents.push(Intent::Run(job("restart", tr!("Redémarrage de {}…", c.name))));
        }
        if act_button(ui, pos2(bx + 56.0, cy), id("logs"), Icon::FileText, t("Journaux"), false).clicked() {
            let term = (tr!("Journaux de {}", c.name), format!("docker logs -f --tail 500 {}", shell_quote(&c.name)));
            intents.push(Intent::Logs { title: tr!("Journaux : {}", c.name), args: sv(&["logs", "-f", "--tail", "500", &c.name]), cwd: None, term });
        }
        let more = act_button(ui, pos2(bx + 84.0, cy), more_id, Icon::Kebab, t("Autres actions"), false);
        egui::Popup::menu(&more).frame(widgets::menu_frame()).show(|ui| {
            widgets::width(ui, 200.0);
            if state.is_up() && menu_item(ui, t("Mettre en pause"), Icon::Pause) {
                intents.push(Intent::Run(job("pause", tr!("Mise en pause de {}…", c.name))));
            }
            if state == State::Paused && menu_item(ui, t("Arrêter"), Icon::Stop) {
                intents.push(Intent::Run(job("stop", tr!("Arrêt de {}…", c.name))));
            }
            if matches!(state, State::Running | State::Unhealthy | State::Starting) && menu_item(ui, t("Ouvrir un shell"), Icon::Terminal) {
                let cmd = format!("docker exec -it {} sh -c 'command -v bash >/dev/null && exec bash || exec sh'", shell_quote(&c.name));
                intents.push(Intent::Terminal(tr!("Shell : {}", c.name), cmd));
            }
            if menu_item(ui, t("Inspecter"), Icon::Info) {
                intents.push(Intent::Inspect { kind: "container", name: c.name.clone() });
            }
            widgets::sep(ui);
            if menu_item(ui, t("Supprimer…"), Icon::Trash) {
                let running = state.is_up() || state == State::Paused;
                let mut args = sv(&["rm"]);
                if running {
                    args.push("-f".into());
                }
                args.push(c.name.clone());
                intents.push(Intent::Confirm(Confirm {
                    title: tr!("Supprimer le conteneur {} ?", c.name),
                    detail: if running { t("Il est en marche : il sera arrêté de force. Ses données hors volumes seront perdues.").into() } else { t("Ses données hors volumes seront perdues.").into() },
                    button: t("Supprimer"),
                    job: Job { key: c.name.clone(), label: tr!("Suppression de {}…", c.name), args, cwd: None, timeout: ACTION_TIMEOUT },
                }));
            }
        });
    }

    fn image_row(&self, ui: &mut Ui, r: Rect, x0: f32, i: usize, cols: &[(Col, f32, f32)], intents: &mut Vec<Intent>) {
        let img = &self.images[i];
        let pt = ui.painter().clone();
        let cy = r.center().y;
        let busy = self.busy.contains_key(&format!("image:{}", img.id));
        for &(col, cx, w) in cols {
            let cell = Rect::from_min_size(pos2(x0 + cx, r.min.y), vec2(w, r.height()));
            match col {
                Col::Name => {
                    let (text, color) = if img.dangling() { ("<none>".to_string(), theme::FAINT) } else { (short_image(&img.repo), theme::TEXT) };
                    pt.galley(pos2(cell.min.x, cy - 8.0), pt.layout_job(single_line(&text, widgets::medium(13.0), color, w)), color);
                    if !img.dangling() {
                        ui.interact(cell, Id::unique(("docker-repo", &img.id, &img.tag)), Sense::hover()).on_hover_text(img.reference());
                    }
                }
                Col::Tag => {
                    pt.galley(pos2(cell.min.x, cy - 8.0), pt.layout_job(single_line(&img.tag, FontId::proportional(12.5), theme::MUTED, w)), theme::MUTED);
                }
                Col::Id => {
                    pt.text(pos2(cell.min.x, cy), Align2::LEFT_CENTER, &img.id[..img.id.len().min(12)], FontId::monospace(11.5), theme::FAINT);
                }
                Col::Size => {
                    pt.text(pos2(cell.max.x, cy), Align2::RIGHT_CENTER, fmt_size(img.size), FontId::proportional(12.0), theme::MUTED);
                }
                Col::Created => match parse_duration(&img.created_since) {
                    Some(d) => {
                        pt.text(pos2(cell.min.x, cy), Align2::LEFT_CENTER, tr!("il y a {}", fmt_duration(d)), FontId::proportional(12.0), theme::FAINT);
                    }
                    None => dash(&pt, cell),
                },
                Col::Usage => {
                    let (label, color) = if img.in_use {
                        (t("utilisée"), theme::SUCCESS)
                    } else if img.dangling() {
                        (t("orpheline"), theme::WARNING)
                    } else {
                        (t("inutilisée"), theme::FAINT)
                    };
                    usage_pill(&pt, cell, cy, label, color);
                }
                Col::Actions => {
                    if busy {
                        egui::Spinner::new().size(12.0).paint_at(ui, Rect::from_center_size(pos2(cell.min.x + 13.0, cy), vec2(12.0, 12.0)));
                        continue;
                    }
                    if row_button(ui, pos2(cell.min.x + 13.0, cy), ("img-inspect", &img.id), Icon::Info, t("Inspecter"), false) {
                        intents.push(Intent::Inspect { kind: "image", name: img.reference() });
                    }
                    if row_button(ui, pos2(cell.min.x + 41.0, cy), ("img-rm", &img.id), Icon::Trash, t("Supprimer"), true) {
                        let r = img.reference();
                        intents.push(Intent::Confirm(Confirm {
                            title: tr!("Supprimer l'image {} ?", r),
                            detail: if img.in_use { t("Des conteneurs l'utilisent : docker refusera tant qu'ils existent.").into() } else { t("Il faudra la retélécharger ou la reconstruire.").into() },
                            button: t("Supprimer"),
                            job: Job { key: format!("image:{}", img.id), label: tr!("Suppression de {}…", r), args: sv(&["rmi", &r]), cwd: None, timeout: ACTION_TIMEOUT },
                        }));
                    }
                }
                _ => {}
            }
        }
    }

    fn volume_row(&self, ui: &mut Ui, r: Rect, x0: f32, i: usize, cols: &[(Col, f32, f32)], intents: &mut Vec<Intent>) {
        let v = &self.volumes[i];
        let pt = ui.painter().clone();
        let cy = r.center().y;
        let busy = self.busy.contains_key(&format!("volume:{}", v.name));
        for &(col, cx, w) in cols {
            let cell = Rect::from_min_size(pos2(x0 + cx, r.min.y), vec2(w, r.height()));
            match col {
                Col::Name => {
                    let (font, color) = if v.anonymous { (FontId::monospace(11.5), theme::MUTED) } else { (widgets::medium(13.0), theme::TEXT) };
                    pt.galley(pos2(cell.min.x, cy - 8.0), pt.layout_job(single_line(&v.name, font, color, w)), color);
                }
                Col::Driver => {
                    pt.text(pos2(cell.min.x, cy), Align2::LEFT_CENTER, &v.driver, FontId::proportional(12.0), theme::MUTED);
                }
                Col::Project => {
                    pt.galley(pos2(cell.min.x, cy - 8.0), pt.layout_job(single_line(if v.project.is_empty() { "—" } else { &v.project }, FontId::proportional(12.5), theme::MUTED, w)), theme::MUTED);
                }
                Col::Usage => {
                    let (label, color) = if v.in_use { (t("utilisé"), theme::SUCCESS) } else { (t("inutilisé"), theme::FAINT) };
                    usage_pill(&pt, cell, cy, label, color);
                }
                Col::Actions => {
                    if busy {
                        egui::Spinner::new().size(12.0).paint_at(ui, Rect::from_center_size(pos2(cell.min.x + 13.0, cy), vec2(12.0, 12.0)));
                        continue;
                    }
                    if row_button(ui, pos2(cell.min.x + 13.0, cy), ("vol-inspect", &v.name), Icon::Info, t("Inspecter"), false) {
                        intents.push(Intent::Inspect { kind: "volume", name: v.name.clone() });
                    }
                    if row_button(ui, pos2(cell.min.x + 41.0, cy), ("vol-rm", &v.name), Icon::Trash, t("Supprimer"), true) {
                        intents.push(Intent::Confirm(Confirm {
                            title: tr!("Supprimer le volume {} ?", short_id(&v.name)),
                            detail: t("Ses données seront perdues. C'est irréversible.").into(),
                            button: t("Supprimer"),
                            job: Job { key: format!("volume:{}", v.name), label: tr!("Suppression de {}…", short_id(&v.name)), args: sv(&["volume", "rm", &v.name]), cwd: None, timeout: ACTION_TIMEOUT },
                        }));
                    }
                }
                _ => {}
            }
        }
    }

    fn network_row(&self, ui: &mut Ui, r: Rect, x0: f32, i: usize, cols: &[(Col, f32, f32)], intents: &mut Vec<Intent>) {
        let n = &self.networks[i];
        let pt = ui.painter().clone();
        let cy = r.center().y;
        let busy = self.busy.contains_key(&format!("network:{}", n.name));
        for &(col, cx, w) in cols {
            let cell = Rect::from_min_size(pos2(x0 + cx, r.min.y), vec2(w, r.height()));
            match col {
                Col::Name => {
                    pt.galley(pos2(cell.min.x, cy - 8.0), pt.layout_job(single_line(&n.name, widgets::medium(13.0), theme::TEXT, w)), theme::TEXT);
                }
                Col::Driver => {
                    pt.text(pos2(cell.min.x, cy), Align2::LEFT_CENTER, &n.driver, FontId::proportional(12.0), theme::MUTED);
                }
                Col::Scope => {
                    pt.text(pos2(cell.min.x, cy), Align2::LEFT_CENTER, &n.scope, FontId::proportional(12.0), theme::FAINT);
                }
                Col::Project => {
                    pt.galley(pos2(cell.min.x, cy - 8.0), pt.layout_job(single_line(if n.project.is_empty() { "—" } else { &n.project }, FontId::proportional(12.5), theme::MUTED, w)), theme::MUTED);
                }
                Col::Usage => {
                    let (label, color) = if n.builtin() {
                        (t("intégré"), theme::ACCENT_TEXT)
                    } else if n.in_use {
                        (t("utilisé"), theme::SUCCESS)
                    } else {
                        (t("inutilisé"), theme::FAINT)
                    };
                    usage_pill(&pt, cell, cy, label, color);
                }
                Col::Actions => {
                    if busy {
                        egui::Spinner::new().size(12.0).paint_at(ui, Rect::from_center_size(pos2(cell.min.x + 13.0, cy), vec2(12.0, 12.0)));
                        continue;
                    }
                    if row_button(ui, pos2(cell.min.x + 13.0, cy), ("net-inspect", &n.id), Icon::Info, t("Inspecter"), false) {
                        intents.push(Intent::Inspect { kind: "network", name: n.name.clone() });
                    }
                    if !n.builtin() && row_button(ui, pos2(cell.min.x + 41.0, cy), ("net-rm", &n.id), Icon::Trash, t("Supprimer"), true) {
                        intents.push(Intent::Confirm(Confirm {
                            title: tr!("Supprimer le réseau {} ?", n.name),
                            detail: t("Les conteneurs qui y sont branchés doivent d'abord être arrêtés.").into(),
                            button: t("Supprimer"),
                            job: Job { key: format!("network:{}", n.name), label: tr!("Suppression de {}…", n.name), args: sv(&["network", "rm", &n.name]), cwd: None, timeout: ACTION_TIMEOUT },
                        }));
                    }
                }
                _ => {}
            }
        }
    }

    fn panel_ui(&mut self, ui: &mut Ui, r: Rect, intents: &mut Vec<Intent>) {
        let painter = ui.painter().clone();
        painter.rect(r, 8.0, theme::FIELD, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let head = Rect::from_min_size(r.min, vec2(r.width(), 34.0));
        painter.hline(head.x_range(), head.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        let cy = head.center().y;
        let mut close = false;
        let mut copy: Option<String> = None;
        let (title, icon) = match &self.panel {
            Some(Panel::Logs(l)) => (l.title.clone(), Icon::FileText),
            Some(Panel::Inspect { title, .. }) => (title.clone(), Icon::Info),
            None => return,
        };
        icons::paint(&painter, icon, Rect::from_center_size(pos2(head.min.x + 18.0, cy), vec2(14.0, 14.0)), theme::MUTED);
        painter.text(pos2(head.min.x + 34.0, cy), Align2::LEFT_CENTER, &title, widgets::medium(12.5), theme::TEXT);
        // À droite : fermer, puis les boutons propres au panneau.
        let xr = Rect::from_center_size(pos2(head.max.x - 18.0, cy), vec2(26.0, 26.0));
        if widgets::icon_button(ui, xr, Id::unique("docker-panel-close"), Icon::Cross, 13.0, false).on_hover_text(t("Fermer")).clicked() {
            close = true;
        }
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(head.min.x + 260.0, head.min.y + 2.0), pos2(xr.min.x - 6.0, head.max.y - 2.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
        child.spacing_mut().item_spacing.x = 6.0;
        let body = Rect::from_min_max(pos2(r.min.x + 1.0, head.max.y + 1.0), pos2(r.max.x - 1.0, r.max.y - 1.0));
        match &mut self.panel {
            Some(Panel::Logs(l)) => {
                if small_button(&mut child, t("Ouvrir dans un terminal")).clicked() {
                    intents.push(Intent::Terminal(l.term.0.clone(), l.term.1.clone()));
                }
                if small_button(&mut child, t("Effacer")).clicked() {
                    l.buf.lock().unwrap().lines.clear();
                }
                child.checkbox(&mut l.follow, t("Suivre"));
                let (lines, open, error) = {
                    let b = l.buf.lock().unwrap();
                    (b.lines.iter().cloned().collect::<Vec<String>>(), b.open, b.error.clone())
                };
                if open == 0 && l.child.is_some() {
                    painter.text(pos2(head.min.x + 44.0 + painter.layout_no_wrap(title.clone(), widgets::medium(12.5), theme::TEXT).size().x, cy), Align2::LEFT_CENTER, t("(terminé)"), FontId::proportional(11.5), theme::FAINT);
                }
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body.shrink2(vec2(10.0, 4.0))).id_salt("docker-logs"));
                c.set_clip_rect(body);
                if let Some(e) = error {
                    c.label(egui::RichText::new(e).color(theme::DANGER));
                } else if lines.is_empty() {
                    c.label(egui::RichText::new(t("Aucune ligne pour l'instant.")).color(theme::FAINT).size(12.0));
                } else {
                    let font = FontId::monospace(12.0);
                    let lh = c.fonts_mut(|f| f.row_height(&font)) + 2.0;
                    egui::ScrollArea::both().auto_shrink([false, false]).stick_to_bottom(l.follow).show_rows(&mut c, lh, lines.len(), |ui, range| {
                        for line in &lines[range] {
                            let color = if looks_error(line) { theme::mix(theme::CODE_TEXT, theme::DANGER, 0.6) } else { theme::CODE_TEXT };
                            ui.add(egui::Label::new(egui::RichText::new(line).font(font.clone()).color(color)).extend());
                        }
                    });
                }
            }
            Some(Panel::Inspect { text, .. }) => {
                if let Some(Ok(t_)) = text
                    && small_button(&mut child, t("Copier")).clicked()
                {
                    copy = Some(t_.clone());
                }
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body.shrink2(vec2(10.0, 4.0))).id_salt("docker-inspect"));
                c.set_clip_rect(body);
                match text {
                    None => {
                        egui::Spinner::new().size(16.0).paint_at(&c, Rect::from_center_size(body.center(), vec2(16.0, 16.0)));
                    }
                    Some(Err(e)) => {
                        c.label(egui::RichText::new(e.as_str()).color(theme::DANGER));
                    }
                    Some(Ok(json)) => {
                        egui::ScrollArea::both().auto_shrink([false, false]).show(&mut c, |ui| {
                            let job = json_job(json);
                            ui.add(egui::Label::new(job).selectable(true).extend());
                        });
                    }
                }
            }
            None => {}
        }
        if let Some(s) = copy {
            ui.ctx().copy_text(s);
            self.message = Some((t("Copié").into(), false, Instant::now()));
        }
        if close || ui.input(|i| i.key_pressed(Key::Escape)) && self.confirm.is_none() && ui.memory(|m| m.focused().is_none()) {
            self.panel = None;
        }
    }

    fn confirm_ui(&mut self, ctx: &egui::Context, intents: &mut Vec<Intent>) {
        let Some(c) = &self.confirm else { return };
        let (mut go, mut cancel) = (false, false);
        let modal = egui::Modal::new(Id::unique("docker-confirm")).frame(widgets::menu_frame().inner_margin(18)).backdrop_color(Color32::from_black_alpha(110)).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Warning, r, theme::WARNING);
                ui.label(egui::RichText::new(&c.title).font(widgets::medium(15.0)).color(theme::TEXT));
            });
            ui.add_space(2.0);
            ui.label(egui::RichText::new(&c.detail).size(13.0).color(theme::MUTED));
            ui.label(egui::RichText::new(format!("docker {}", c.job.args.join(" "))).monospace().size(11.5).color(theme::FAINT));
            ui.add_space(10.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::action_button(ui, c.button, true).clicked() {
                    go = true;
                }
                if widgets::action_button(ui, t("Annuler"), false).clicked() {
                    cancel = true;
                }
            });
        });
        let free = widgets::enter_is_free(ctx);
        let enter = free && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        if modal.should_close() || cancel {
            self.confirm = None;
        } else if go || enter {
            if let Some(c) = self.confirm.take() {
                intents.push(Intent::Run(c.job));
            }
        }
    }
}

/// `docker compose -p projet [-f fichiers] sous-commande`, lancé dans le dossier du projet.
fn compose_args(project: &str, dir: &str, files: &[String], sub: &[&str]) -> (Vec<String>, Option<PathBuf>) {
    let mut args = sv(&["compose", "-p", project]);
    let existing: Vec<&String> = files.iter().filter(|f| Path::new(f).is_file()).collect();
    if !existing.is_empty() && existing.len() == files.len() {
        for f in existing {
            args.push("-f".into());
            args.push(f.clone());
        }
    }
    if !dir.is_empty() && Path::new(dir).is_dir() {
        args.push("--project-directory".into());
        args.push(dir.into());
    }
    args.extend(sub.iter().map(|s| s.to_string()));
    let cwd = (!dir.is_empty()).then(|| PathBuf::from(dir)).filter(|d| d.is_dir());
    (args, cwd)
}

/// La fin utile d'une image : « registre/org/app:1.2 » → « app:1.2 » (sans empreinte).
pub fn short_image(image: &str) -> String {
    let image = image.split('@').next().unwrap_or(image);
    image.rsplit('/').next().unwrap_or(image).to_string()
}

/// « projet-service-1 » (ou « projet_service_1 », compose v1) : le nom que compose donne.
pub fn is_default_name(name: &str, project: &str, service: &str) -> bool {
    ['-', '_'].iter().any(|sep| name.strip_prefix(&format!("{project}{sep}{service}{sep}")).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())))
}

fn short_home(dir: &str) -> String {
    match crate::platform::home() {
        Some(h) if Path::new(dir).starts_with(&h) => format!("~{}{}", std::path::MAIN_SEPARATOR, Path::new(dir).strip_prefix(&h).unwrap_or(Path::new(dir)).display()),
        _ => dir.to_string(),
    }
}

fn short_id(s: &str) -> String {
    if s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()) { s[..12].to_string() } else { s.to_string() }
}

fn pretty_json(out: &str) -> String {
    match serde_json::from_str::<Value>(out.trim()) {
        Ok(Value::Array(mut a)) if a.len() == 1 => serde_json::to_string_pretty(&a.remove(0)).unwrap_or_else(|_| out.to_string()),
        Ok(v) => serde_json::to_string_pretty(&v).unwrap_or_else(|_| out.to_string()),
        Err(_) => out.to_string(),
    }
}

/// Du JSON indenté, coloré : clés, chaînes, nombres et littéraux.
fn json_job(text: &str) -> LayoutJob {
    let font = FontId::monospace(12.0);
    let mut job = LayoutJob::default();
    let fmt = |c: Color32| egui::TextFormat { font_id: font.clone(), color: c, ..Default::default() };
    let pal = (theme::ACCENT_TEXT, theme::SUCCESS, theme::GOLD, theme::MUTED);
    for line in text.lines() {
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        job.append(indent, 0.0, fmt(theme::MUTED));
        if trimmed.starts_with('"')
            && let Some(end) = key_end(trimmed)
            && trimmed[end..].starts_with(':')
        {
            job.append(&trimmed[..end], 0.0, fmt(pal.0));
            let rest = &trimmed[end..];
            job.append(":", 0.0, fmt(pal.3));
            value_part(&mut job, &rest[1..], &fmt, pal);
        } else {
            value_part(&mut job, trimmed, &fmt, pal);
        }
        job.append("\n", 0.0, fmt(pal.3));
    }
    job
}

fn key_end(s: &str) -> Option<usize> {
    let mut esc = false;
    for (i, c) in s.char_indices().skip(1) {
        match c {
            '\\' if !esc => esc = true,
            '"' if !esc => return Some(i + 1),
            _ => esc = false,
        }
    }
    None
}

fn value_part(job: &mut LayoutJob, v: &str, fmt: &dyn Fn(Color32) -> egui::TextFormat, pal: (Color32, Color32, Color32, Color32)) {
    let core = v.trim().trim_end_matches(',');
    let color = if core.starts_with('"') {
        pal.1
    } else if core.parse::<f64>().is_ok() || matches!(core, "true" | "false" | "null") {
        pal.2
    } else {
        pal.3
    };
    job.append(v, 0.0, fmt(color));
}

fn looks_error(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("error") || l.contains("fatal") || l.contains("panic") || l.contains("exception")
}

/// Un texte sur une ligne, coupé par « … » à `width`.
fn single_line(text: &str, font: FontId, color: Color32, width: f32) -> LayoutJob {
    let mut job = LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = TextWrapping { max_width: width.max(1.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    job
}

/// La pastille d'état, avec un halo quand le conteneur tourne.
fn status_dot(pt: &Painter, c: Pos2, color: Color32, glow: bool) {
    if glow {
        pt.circle_filled(c, 7.5, widgets::alpha(color, 0.16));
    }
    pt.circle_filled(c, 4.0, color);
}

fn dash(pt: &Painter, cell: Rect) {
    pt.text(pos2(cell.max.x, cell.center().y), Align2::RIGHT_CENTER, "—", FontId::proportional(12.0), theme::FAINT);
}

/// Valeur alignée à droite, avec une jauge fine en dessous.
fn meter(pt: &Painter, cell: Rect, text: &str, frac: f32, color: Color32) {
    let cy = cell.center().y;
    pt.text(pos2(cell.max.x, cy - 3.0), Align2::RIGHT_CENTER, text, FontId::proportional(12.0), theme::MUTED);
    let w = (cell.width() - 10.0).max(10.0);
    let track = Rect::from_min_size(pos2(cell.max.x - w, cy + 7.0), vec2(w, 3.0));
    pt.rect_filled(track, 1.5, theme::RAISE);
    if frac > 0.0 {
        pt.rect_filled(Rect::from_min_size(track.min, vec2((w * frac).max(2.0), 3.0)), 1.5, color);
    }
}

fn usage_pill(pt: &Painter, cell: Rect, cy: f32, label: &str, color: Color32) {
    let g = pt.layout_no_wrap(label.to_string(), widgets::medium(11.0), color);
    let pill = Rect::from_min_size(pos2(cell.min.x, cy - 9.5), vec2(g.size().x + 14.0, 19.0));
    pt.rect(pill, 9.5, widgets::alpha(color, 0.1), Stroke::new(1.0, widgets::alpha(color, 0.3)), StrokeKind::Inside);
    pt.galley(pos2(pill.min.x + 7.0, cy - g.size().y / 2.0), g, color);
}

/// Le fond opaque des actions, à droite de la rangée (il masque ce qui est dessous) : renvoie
/// le centre du premier bouton.
fn overlay(ui: &Ui, r: Rect, buttons: usize) -> f32 {
    let w = buttons as f32 * 28.0 + 10.0;
    let bg = Rect::from_min_max(pos2(r.max.x - 6.0 - w, r.min.y + 3.0), pos2(r.max.x - 6.0, r.max.y - 3.0));
    let fill = theme::mix(theme::EDITOR_BG, theme::RAISE_2, 0.85);
    let pt = ui.painter();
    // Un fondu à gauche, pour ne pas couper le texte net.
    for k in 0..8 {
        let x = bg.min.x - 16.0 + k as f32 * 2.0;
        pt.rect_filled(Rect::from_min_max(pos2(x, bg.min.y), pos2(x + 2.0, bg.max.y)), 0.0, widgets::alpha(fill, (k as f32 + 1.0) / 9.0));
    }
    pt.rect(bg, 7.0, fill, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
    bg.min.x + 5.0 + 14.0
}

fn menu_item(ui: &mut Ui, label: &str, icon: Icon) -> bool {
    let c = widgets::Item::new(label).icon(Some(icon)).show(ui).clicked();
    if c {
        ui.close();
    }
    c
}

fn act_button(ui: &mut Ui, c: Pos2, id: Id, icon: Icon, tip: &str, danger: bool) -> egui::Response {
    let rect = Rect::from_center_size(c, vec2(26.0, 26.0));
    let resp = ui.interact(rect, id, Sense::click());
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
    if h > 0.0 {
        ui.painter().rect_filled(rect, 6.0, if danger { widgets::alpha(theme::DANGER, 0.18 * h) } else { theme::RAISE.gamma_multiply(h) });
    }
    icons::paint(ui.painter(), icon, Rect::from_center_size(c, vec2(14.0, 14.0)), theme::mix(theme::MUTED, if danger { theme::DANGER } else { theme::TEXT }, h));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.on_hover_text(tip)
}

fn row_button(ui: &mut Ui, c: Pos2, id: impl std::hash::Hash + std::fmt::Debug, icon: Icon, tip: &str, danger: bool) -> bool {
    let rect = Rect::from_center_size(c, vec2(26.0, 26.0));
    let resp = ui.interact(rect, Id::unique(id), Sense::click());
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
    if h > 0.0 {
        ui.painter().rect_filled(rect, 6.0, if danger { widgets::alpha(theme::DANGER, 0.18 * h) } else { theme::RAISE_2.gamma_multiply(h) });
    }
    icons::paint(ui.painter(), icon, Rect::from_center_size(c, vec2(14.0, 14.0)), theme::mix(theme::MUTED, if danger { theme::DANGER } else { theme::TEXT }, h));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.on_hover_text(tip).clicked()
}

fn small_button(ui: &mut Ui, text: &str) -> egui::Response {
    let g = ui.painter().layout_no_wrap(text.to_string(), widgets::medium(12.0), theme::TEXT);
    let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 18.0, 24.0), Sense::click());
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
    ui.painter().rect(r, 6.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
    ui.painter().galley(pos2(r.min.x + 9.0, r.center().y - g.size().y / 2.0), g, theme::TEXT);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sorties réelles de docker 29 (noms et chemins rendus anonymes).
    const PS: &str = r#"{"Command":"\"/docker-entrypoint.sh nginx -g 'daemon off;'\"","CreatedAt":"2026-12-12 00:10:49 +0100 CET","HealthStatus":"healthy","ID":"7474a77a960874dd76fb51021c1285f645bada49afcaa0e482e4d4e91eade8c1","Image":"registry.example.com/shop/shop-web:71c528e0","Labels":"com.docker.compose.config-hash=d9953aca,com.docker.compose.container-number=1,com.docker.compose.depends_on=app:service_started:false,com.docker.compose.oneoff=False,com.docker.compose.project.config_files=/home/user/shop/docker-compose.yml,com.docker.compose.project.working_dir=/home/user/shop,com.docker.compose.project=shop,com.docker.compose.service=web,com.docker.compose.version=5.8.1,maintainer=NGINX Docker Maintainers <docker-maint@nginx.com>","LocalVolumes":"0","Mounts":"","Names":"shop-web-1","Networks":"shop_back,shop_front","Platform":{"architecture":"amd64","os":"linux"},"Ports":"0.0.0.0:8080->80/tcp, [::]:8080->80/tcp","RunningFor":"13 hours ago","Size":"0B","State":"running","Status":"Up 13 hours (healthy)"}
{"Command":"\"/usr/local/bin/entrypoint.sh /usr/local/bin/cron\"","CreatedAt":"2026-12-12 00:10:49 +0100 CET","HealthStatus":"none","ID":"07c8410d5b44997272230099531b5370b8f4098dad2710525a475dd6999a1662","Image":"registry.example.com/shop/shop-app:71c528e0","Labels":"com.docker.compose.depends_on=dns:service_started:false,mailpit:service_started:false,mysql:service_healthy:false,com.docker.compose.project.config_files=/home/user/shop/docker-compose.yml,/home/user/shop/docker-compose.override.yml,com.docker.compose.project.working_dir=/home/user/shop,com.docker.compose.project=shop,com.docker.compose.service=cron","LocalVolumes":"0","Mounts":"/home/user/shop/my.cnf","Names":"shop-cron-1","Networks":"shop_back","Platform":{"architecture":"amd64","os":"linux"},"Ports":"9000/tcp","RunningFor":"13 hours ago","Size":"0B","State":"exited","Status":"Exited (137) 2 hours ago"}
{"Command":"\"sleep 3600\"","CreatedAt":"2026-12-12 10:00:00 +0100 CET","ID":"aa11","Image":"alpine","Labels":"","LocalVolumes":"0","Mounts":"","Names":"seul","Networks":"bridge","Ports":"","RunningFor":"5 minutes ago","Size":"0B","State":"running","Status":"Up About a minute (unhealthy)"}"#;

    const STATS: &str = r#"{"BlockIO":"16.3MB / 9.11MB","CPUPerc":"0.05%","Container":"7474a77a960874dd76fb51021c1285f645bada49afcaa0e482e4d4e91eade8c1","ID":"7474a77a9608","MemPerc":"0.02%","MemUsage":"6.887MiB / 30.9GiB","Name":"shop-web-1","NetIO":"2.18MB / 2.2MB","PIDs":"17"}
{"BlockIO":"1.41GB / 49.2kB","CPUPerc":"112.40%","Container":"07c8410d5b44997272230099531b5370b8f4098dad2710525a475dd6999a1662","ID":"07c8410d5b44","MemPerc":"0.11%","MemUsage":"36MiB / 30.9GiB","Name":"shop-cron-1","NetIO":"4.13MB / 510kB","PIDs":"2"}"#;

    const IMAGES: &str = r#"{"Containers":"1","CreatedAt":"2026-12-12 00:10:13 +0100 CET","CreatedSince":"13 hours ago","Digest":"<none>","ID":"6303ce4970c1","Repository":"registry.example.com/shop/shop-web","SharedSize":"N/A","Size":"461MB","Tag":"71c528e0","UniqueSize":"N/A"}
{"Containers":"0","CreatedAt":"2026-12-11 23:55:46 +0100 CET","CreatedSince":"2 days ago","Digest":"<none>","ID":"2146ba0c7c96","Repository":"search","SharedSize":"N/A","Size":"1.75GB","Tag":"20261211-2354","UniqueSize":"N/A"}
{"Containers":"N/A","CreatedAt":"2026-10-01 10:00:00 +0200 CEST","CreatedSince":"2 months ago","Digest":"<none>","ID":"b2c3d4e5f6a7","Repository":"alpine","SharedSize":"N/A","Size":"8.83MB","Tag":"latest","UniqueSize":"N/A"}
{"Containers":"0","CreatedAt":"2026-10-01 10:00:00 +0200 CEST","CreatedSince":"2 months ago","Digest":"<none>","ID":"c0ffee000000","Repository":"<none>","SharedSize":"N/A","Size":"120MB","Tag":"<none>","UniqueSize":"N/A"}"#;

    const VOLUMES: &str = r#"{"Availability":"N/A","Driver":"local","Group":"N/A","Labels":"com.docker.volume.anonymous=","Links":"N/A","Mountpoint":"/var/lib/docker/volumes/0d3ca763eea28328181581d6b0da52f4af489bf4de97a7e3a13a7117f2f9132e/_data","Name":"0d3ca763eea28328181581d6b0da52f4af489bf4de97a7e3a13a7117f2f9132e","Scope":"local","Size":"N/A","Status":"N/A"}
{"Availability":"N/A","Driver":"local","Group":"N/A","Labels":"com.docker.compose.project=shop,com.docker.compose.version=5.6.1,com.docker.compose.volume=mysql","Links":"N/A","Mountpoint":"/var/lib/docker/volumes/shop_mysql/_data","Name":"shop_mysql","Scope":"local","Size":"N/A","Status":"N/A"}"#;

    const NETWORKS: &str = r#"{"CreatedAt":"2026-12-11 11:55:37.380967403 +0100 CET","Driver":"bridge","ID":"294f5f4a3d8a","IPv4":"true","IPv6":"false","Internal":"false","Labels":"","Name":"bridge","Scope":"local"}
{"CreatedAt":"2026-11-14 03:04:21.936984389 +0100 CET","Driver":"bridge","ID":"bbb1a3ea33bb","IPv4":"true","IPv6":"false","Internal":"true","Labels":"com.docker.compose.config-hash=9710de70,com.docker.compose.network=back,com.docker.compose.project=shop,com.docker.compose.version=5.6.1","Name":"shop_back","Scope":"local"}
{"CreatedAt":"2026-11-14 03:04:21.936984389 +0100 CET","Driver":"bridge","ID":"ccc1a3ea33bb","IPv4":"true","IPv6":"false","Internal":"false","Labels":"","Name":"vieux","Scope":"local"}"#;

    #[test]
    fn containers_from_ps() {
        let cs = parse_containers(PS);
        assert_eq!(cs.len(), 3);
        let web = &cs[0];
        assert_eq!(web.name, "shop-web-1");
        assert_eq!(web.state(), State::Running);
        assert_eq!(web.project.as_deref(), Some("shop"));
        assert_eq!(web.service, "web");
        assert_eq!(web.working_dir, "/home/user/shop");
        assert_eq!(web.ports, vec![Port { host: Some(8080), container: 80, proto: "tcp".into() }]);
        assert_eq!(web.networks, vec!["shop_back", "shop_front"]);
        let cron = &cs[1];
        assert_eq!(cron.state(), State::Exited);
        assert_eq!(cron.exit_code(), Some(137));
        assert_eq!(cron.config_files, vec!["/home/user/shop/docker-compose.yml", "/home/user/shop/docker-compose.override.yml"]);
        assert_eq!(cron.ports, vec![Port { host: None, container: 9000, proto: "tcp".into() }]);
        // Sans HealthStatus : la santé lue dans Status.
        assert_eq!(cs[2].state(), State::Unhealthy);
        assert_eq!(cs[2].project, None);
        // Le même en tableau JSON.
        assert_eq!(parse_containers(&format!("[{}]", PS.replace('\n', ","))).len(), 3);
    }

    #[test]
    fn labels_with_commas_and_ports_ranges() {
        let l = parse_labels("a=1,deps=x:ok,y:ok,b=,m=Jo Doe <j@d>");
        assert_eq!(l["deps"], "x:ok,y:ok");
        assert_eq!(l["b"], "");
        assert_eq!(l["m"], "Jo Doe <j@d>");
        let p = parse_ports("127.0.0.1:8000-8002->8000-8002/tcp, 53/udp");
        assert_eq!(p.len(), 4);
        assert_eq!(p[2], Port { host: Some(8002), container: 8002, proto: "tcp".into() });
        assert_eq!(p[3], Port { host: None, container: 53, proto: "udp".into() });
        assert!(parse_ports("").is_empty());
    }

    #[test]
    fn stats_images_volumes_networks() {
        let s = parse_stats(STATS);
        assert_eq!(s["shop-web-1"].cpu, 0.05);
        assert_eq!(s["shop-web-1"].mem, (6.887 * 1024.0 * 1024.0f64).round() as u64);
        assert_eq!(s["shop-cron-1"].cpu, 112.4);
        assert_eq!(s["shop-cron-1"].mem_perc, 0.11);

        let cs = parse_containers(PS);
        let imgs = parse_images(IMAGES, &cs);
        assert_eq!(imgs.len(), 4);
        assert!(imgs[0].in_use);
        assert_eq!(imgs[0].size, 461_000_000);
        assert!(!imgs[1].in_use);
        assert_eq!(imgs[1].size, 1_750_000_000);
        // « Containers » absent : un conteneur lancé depuis « alpine » l'utilise.
        assert!(imgs[2].in_use);
        assert!(imgs[3].dangling());
        assert_eq!(imgs[3].reference(), "c0ffee000000");
        assert_eq!(imgs[1].reference(), "search:20261211-2354");

        let vols = parse_volumes(VOLUMES, "0d3ca763eea28328181581d6b0da52f4af489bf4de97a7e3a13a7117f2f9132e\n");
        assert_eq!(vols.len(), 2);
        assert!(vols[0].anonymous && !vols[0].in_use);
        assert_eq!(vols[1].project, "shop");
        assert!(vols[1].in_use);

        let nets = parse_networks(NETWORKS, &cs);
        assert!(nets[0].builtin() && nets[0].in_use);
        assert!(nets[1].in_use);
        assert_eq!(nets[1].project, "shop");
        assert!(!nets[2].in_use && !nets[2].builtin());
    }

    #[test]
    fn compose_groups() {
        let cs = parse_containers(PS);
        let g = groups(&cs);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].project.as_deref(), Some("shop"));
        assert_eq!(g[0].members, vec![0, 1]);
        assert_eq!(g[0].running, 1);
        assert_eq!(g[0].dir, "/home/user/shop");
        // Les conteneurs hors projet en dernier.
        assert_eq!(g[1].project, None);
        assert_eq!(g[1].members, vec![2]);
        let (args, _) = compose_args("shop", "/nulle/part", &["/nulle/part/compose.yml".into()], &["up", "-d"]);
        assert_eq!(args, vec!["compose", "-p", "shop", "up", "-d"]);
    }

    #[test]
    fn sizes_and_durations() {
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("49.2kB"), Some(49_200));
        assert_eq!(parse_size("30.9GiB"), Some((30.9 * 1024.0 * 1024.0 * 1024.0f64).round() as u64));
        assert_eq!(parse_size("N/A"), None);
        assert_eq!(fmt_size(512), "512 o");
        assert_eq!(fmt_size(6_887_000), "6,9 Mo");
        assert_eq!(fmt_size(461_000_000), "461 Mo");
        assert_eq!(fmt_size(1_750_000_000), "1,8 Go");
        assert_eq!(parse_duration("13 hours"), Some(13 * 3600));
        assert_eq!(parse_duration("About an hour"), Some(3600));
        assert_eq!(parse_duration("About a minute ago"), Some(60));
        assert_eq!(parse_duration("Less than a second"), Some(0));
        assert_eq!(parse_duration("2 weeks"), Some(14 * 86_400));
        assert_eq!(parse_duration("bientôt"), None);
        assert_eq!(since("Up 13 hours (healthy)"), Some((13 * 3600, true)));
        assert_eq!(since("Up 2 minutes (Paused)"), Some((120, true)));
        assert_eq!(since("Exited (0) 2 hours ago"), Some((7200, false)));
        assert_eq!(since("Created"), None);
        assert_eq!(fmt_duration(40), "40 s");
        assert_eq!(fmt_duration(300), "5 min");
        assert_eq!(fmt_duration(13 * 3600), "13 h");
        assert_eq!(fmt_duration(3 * 86_400 + 5), "3 j");
    }

    #[test]
    fn problems_are_recognised() {
        assert!(matches!(classify("permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock: Get \"http://%2Fvar%2Frun%2Fdocker.sock/v1.47/containers/json\": dial unix /var/run/docker.sock: connect: permission denied"), Problem::Permission(_)));
        assert!(matches!(classify("Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?"), Problem::Daemon(_)));
        assert_eq!(classify("Error response from daemon: No such container: x"), Problem::Other("Error response from daemon: No such container: x".into()));
        assert_eq!(strip_ansi("\u{1b}[32mok\u{1b}[0m fin"), "ok fin");
        assert_eq!(short_image("rg.fr-par.scw.cloud/org/app:71c528e0"), "app:71c528e0");
        assert_eq!(short_image("rustfs/rustfs:latest"), "rustfs:latest");
        assert_eq!(short_image("mysql:8.4"), "mysql:8.4");
        assert_eq!(short_image("nginx@sha256:abc"), "nginx");
        assert!(is_default_name("shop-web-1", "shop", "web"));
        assert!(is_default_name("shop_web_12", "shop", "web"));
        assert!(!is_default_name("mon-web", "shop", "web"));
        // Rien ne déborde : les colonnes tiennent dans la largeur, à 960 comme à 1440 px.
        for w in [500.0, 700.0, 872.0, 1350.0] {
            for sec in SECTIONS {
                let c = fit(sec, w);
                let last = c.last().unwrap();
                assert!(last.1 + last.2 <= w + 0.5, "{sec:?} {w}");
                assert!(c.iter().all(|c| c.2 > 0.0));
            }
        }
        assert!(fit(Section::Containers, 1350.0).iter().any(|c| c.0 == Col::Image));
        // Fenêtre de 960 px (liste d'environ 600 px) : tout sauf l'image, passée sous le nom.
        let narrow: Vec<Col> = fit(Section::Containers, 600.0).iter().map(|c| c.0).collect();
        assert_eq!(narrow, vec![Col::Name, Col::State, Col::Cpu, Col::Mem, Col::Ports, Col::Uptime]);
        assert_eq!(short_id("0d3ca763eea28328181581d6b0da52f4af489bf4de97a7e3a13a7117f2f9132e"), "0d3ca763eea2");
        assert_eq!(pretty_json("[{\"a\":1}]"), "{\n  \"a\": 1\n}");
    }

    #[test]
    fn the_most_relevant_docker_file() {
        let root = std::env::temp_dir().join(format!("tenet-docker-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mk = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "services: {}\n").unwrap();
        };
        let find = || find_docker_file(&root, &[], &[]).map(|(p, k)| (p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"), k));
        assert_eq!(find(), None);
        mk("node_modules/x/docker-compose.yml");
        mk("vendor/y/compose.yaml");
        mk("a/b/c/d/e/compose.yaml");
        assert_eq!(find(), None, "dossiers ignorés, et trop profond");
        mk("Dockerfile.dev");
        mk("app/Dockerfile");
        assert_eq!(find(), Some(("Dockerfile.dev".into(), Kind::Dockerfile)));
        mk("Dockerfile");
        assert_eq!(find(), Some(("Dockerfile".into(), Kind::Dockerfile)));
        mk("deploy/prod/docker-compose.yml");
        mk("deploy/compose.yml");
        assert_eq!(find(), Some(("deploy/compose.yml".into(), Kind::Compose)), "le compose le moins profond passe avant un Dockerfile");
        mk("docker-compose.dev.yml");
        assert_eq!(find(), Some(("docker-compose.dev.yml".into(), Kind::Compose)));
        mk("docker-compose.yml");
        assert_eq!(find(), Some(("docker-compose.yml".into(), Kind::Compose)));
        mk("compose.yaml");
        assert_eq!(find(), Some(("compose.yaml".into(), Kind::Compose)));
        // Un dossier exclu n'est pas parcouru.
        let _ = std::fs::remove_file(root.join("compose.yaml"));
        let _ = std::fs::remove_file(root.join("docker-compose.yml"));
        let _ = std::fs::remove_file(root.join("docker-compose.dev.yml"));
        assert_eq!(find_docker_file(&root, &[], &[root.join("deploy")]).map(|f| f.1), Some(Kind::Dockerfile));
        assert_eq!(find_docker_file(&root, &["deploy".into()], &[]).map(|f| f.1), Some(Kind::Dockerfile));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compose_project_of_a_folder() {
        let cs = parse_containers(PS);
        let g = groups(&cs);
        assert!(matches_project(&g[0], Path::new("/home/user/shop/docker-compose.yml")));
        assert!(matches_project(&g[0], Path::new("/home/user/shop/compose.yaml")), "même dossier de travail");
        assert!(!matches_project(&g[0], Path::new("/home/user/other/docker-compose.yml")));
        assert!(!matches_project(&g[1], Path::new("/x/docker-compose.yml")), "hors projet");
        // Sans dossier connu : le nom que compose donne au dossier.
        let bare = Group { project: Some("mon_app-2".into()), ..Default::default() };
        assert!(matches_project(&bare, Path::new("/w/Mon_App-2/compose.yml")));
        assert_eq!(compose_project_name(Path::new("/w/Mon Projet.v2")), "monprojetv2");
    }

    /// Essai réel (`cargo test -- --ignored docker_for_real`) : un conteneur à soi, manipulé
    /// puis supprimé ; rien d'autre n'est touché. Demande docker et l'image alpine.
    #[test]
    #[ignore]
    fn docker_for_real() {
        let name = format!("tenet-essai-{}", std::process::id());
        let d = |args: &[&str]| run_docker(&sv(args), None, Duration::from_secs(60));
        d(&["run", "-d", "--name", &name, "-p", "127.0.0.1::80", "alpine", "sleep", "300"]).unwrap();
        let result = std::panic::catch_unwind(|| {
            let l = load(Section::Images, true).unwrap();
            assert!(l.version.is_some_and(|v| !v.is_empty()));
            let c = l.containers.iter().find(|c| c.name == name).expect("conteneur listé");
            assert_eq!(c.state(), State::Running);
            assert!(c.ports.iter().any(|p| p.host.is_some() && p.container == 80));
            assert!(since(&c.status).is_some_and(|s| s.1));
            let ListData::Images(imgs) = l.list else { panic!() };
            assert!(imgs.iter().any(|i| i.repo == "alpine" && i.in_use));
            let stats = parse_stats(&d(&["stats", "--no-stream", "--format", "json", &name]).unwrap());
            assert!(stats.contains_key(&name));
            for (verb, want) in [("pause", State::Paused), ("unpause", State::Running), ("stop", State::Exited), ("start", State::Running)] {
                d(&[verb, &name]).unwrap();
                let cs = parse_containers(&d(&["ps", "-a", "--no-trunc", "--format", "json", "--filter", &format!("name=^{name}$")]).unwrap());
                assert_eq!(cs[0].state(), want, "{verb}");
            }
            assert!(pretty_json(&d(&["inspect", "--type", "container", &name]).unwrap()).contains("\"Name\""));
            assert_eq!(d(&["inspect", "--type", "container", "tenet-absent-xyz"]).map(|_| ()).unwrap_err().short(), "Error response from daemon: No such container: tenet-absent-xyz");
        });
        d(&["rm", "-f", &name]).unwrap();
        result.unwrap();
    }

}
