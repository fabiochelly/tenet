//! PHP dans Docker, sans configuration : le conteneur du projet qui fait tourner PHP, les
//! correspondances de chemins (conteneur → poste) tirées de ses montages, et l'adresse où
//! Xdebug doit joindre Tenet. Tout est lu (`docker ps`, `docker inspect`, `docker network
//! inspect`) : rien n'est modifié, ni les fichiers du projet ni les conteneurs.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::i18n::{t, tr};

const COMPOSE_FILES: [&str; 4] = ["compose.yaml", "compose.yml", "docker-compose.yaml", "docker-compose.yml"];

/// Le conteneur PHP du projet, et ce qu'il faut pour y déboguer.
#[derive(Clone, Debug, PartialEq)]
pub struct Docker {
    pub service: String,
    /// Le dossier du projet compose (`com.docker.compose.project.working_dir`).
    pub project_dir: PathBuf,
    /// Le dossier de travail du conteneur.
    pub workdir: String,
    /// Chemin dans le conteneur → chemin sur le poste, les plus longs d'abord.
    pub mappings: Vec<(String, PathBuf)>,
    /// xdebug.client_host : Tenet vu du conteneur.
    pub client_host: String,
    /// L'adresse où vscode-php-debug écoute.
    pub listen_host: String,
    /// Le code vient de l'image (`COPY . .`), pas d'un montage : les lignes ne correspondent
    /// que si l'image est à jour.
    pub code_in_image: bool,
    /// Les réseaux du conteneur.
    pub networks: Vec<String>,
}

impl Docker {
    /// Le chemin d'un fichier du poste dans le conteneur.
    pub fn to_remote(&self, local: &Path) -> Option<String> {
        self.mappings.iter().filter_map(|(r, l)| local.strip_prefix(l).ok().map(|rest| (r, l, rest))).max_by_key(|(_, l, _)| l.components().count()).map(|(r, _, rest)| {
            let rest = rest.to_string_lossy().replace('\\', "/");
            if rest.is_empty() { r.clone() } else { format!("{}/{}", r.trim_end_matches('/'), rest) }
        })
    }

    /// `pathMappings` de vscode-php-debug.
    pub fn path_mappings(&self) -> Value {
        let mut m = serde_json::Map::new();
        for (r, l) in &self.mappings {
            m.insert(r.clone(), json!(l));
        }
        Value::Object(m)
    }

    /// Ce qu'on écrit dans la console au départ.
    pub fn notes(&self) -> Vec<String> {
        let mut out = vec![tr!("Docker : service « {} », Xdebug joindra Tenet à {}.", self.service, self.client_host)];
        for (r, l) in &self.mappings {
            out.push(format!("  {r}  →  {}", l.display()));
        }
        if self.code_in_image {
            out.push(t("Le code vient de l'image (COPY . .), pas d'un montage : les lignes ne correspondent que si l'image a été reconstruite après vos modifications.").into());
        }
        out
    }
}

pub fn compose_file(root: &Path) -> Option<PathBuf> {
    COMPOSE_FILES.iter().map(|f| root.join(f)).find(|p| p.is_file())
}

/// Un montage du conteneur (`docker inspect`, `Mounts`).
#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    pub source: PathBuf,
    pub destination: String,
}

/// Les correspondances de chemins : montages de dossiers du projet tels quels ; un fichier
/// monté (`./config.inc.php:/var/www/crm/config.inc.php`) révèle le dossier par le suffixe
/// commun ; à défaut, `WORKDIR` + `COPY . .` du Dockerfile.
pub fn mappings(root: &Path, mounts: &[Mount], is_dir: impl Fn(&Path) -> bool, workdir: &str, copies_all: bool) -> (Vec<(String, PathBuf)>, bool) {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    fn add(out: &mut Vec<(String, PathBuf)>, r: String, l: PathBuf) {
        let r = if r.len() > 1 { r.trim_end_matches('/').to_string() } else { r };
        if !out.iter().any(|(a, _)| *a == r) {
            out.push((r, l));
        }
    }
    for m in mounts {
        let Ok(rel) = m.source.strip_prefix(root) else { continue };
        if is_dir(&m.source) {
            add(&mut out, m.destination.clone(), m.source.clone());
        } else {
            // Même suffixe des deux côtés : le reste est la racine du projet dans le conteneur.
            let rel = rel.to_string_lossy().replace('\\', "/");
            if let Some(base) = m.destination.strip_suffix(&rel).map(|b| b.trim_end_matches('/'))
                && base.starts_with('/')
                && !base.is_empty()
            {
                add(&mut out, base.to_string(), root.to_path_buf());
            }
        }
    }
    if !out.iter().any(|(_, l)| l == root) && copies_all && workdir.starts_with('/') {
        add(&mut out, workdir.to_string(), root.to_path_buf());
    }
    // Sans montage du dossier du projet, le code vient de l'image (un fichier de
    // configuration monté ne fait que révéler où).
    let from_image = !out.is_empty() && !mounts.iter().any(|m| root.starts_with(&m.source) && is_dir(&m.source));
    // Les plus précis d'abord : `/var/www/crm/vendor` passe devant `/var/www/crm`.
    out.sort_by_key(|(r, _)| std::cmp::Reverse(r.len()));
    (out, from_image)
}

/// Le Dockerfile copie-t-il tout le projet (`COPY . .`, `COPY --chown=x . /app`) ?
pub fn copies_all(dockerfile: &str) -> bool {
    dockerfile.lines().any(|l| {
        let toks: Vec<&str> = l.split_whitespace().filter(|t| !t.starts_with("--")).collect();
        toks.first().is_some_and(|c| c.eq_ignore_ascii_case("COPY") || c.eq_ignore_ascii_case("ADD")) && toks.len() == 3 && matches!(toks[1], "." | "./")
    })
}

/// Le service le plus probable pour PHP parmi ceux qui tournent : (nom, image, commande).
pub fn pick_service<'a>(running: &'a [(String, String, String)], wanted: Option<&str>) -> Option<&'a (String, String, String)> {
    if let Some(w) = wanted {
        return running.iter().find(|s| s.0 == w);
    }
    let phpish = |s: &(String, String, String)| s.0.contains("php") || s.1.contains("php") || s.2.contains("php");
    let rank = |n: &str| ["php", "php-fpm", "fpm", "app", "backend", "api", "web", "laravel", "symfony"].iter().position(|p| *p == n).unwrap_or(99);
    running.iter().filter(|s| phpish(s)).min_by_key(|s| (rank(&s.0), s.0.clone()))
}

fn docker(args: &[&str]) -> Result<String, String> {
    let out = crate::platform::command("docker").args(args).stdin(std::process::Stdio::null()).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Le conteneur PHP du projet, s'il y a un fichier compose et qu'un de ses services PHP
/// tourne. `Ok(None)` : pas de Docker ici (PHP local).
pub fn detect(root: &Path, wanted: Option<&str>) -> Result<Option<Docker>, String> {
    if compose_file(root).is_none() || crate::platform::which("docker").is_none() {
        return Ok(None);
    }
    let canon = crate::platform::canonical(root);
    let filter = format!("label=com.docker.compose.project.working_dir={}", canon.display());
    let Ok(ps) = docker(&["ps", "--no-trunc", "--filter", &filter, "--format", "{{.ID}}\t{{.Label \"com.docker.compose.service\"}}\t{{.Image}}\t{{.Command}}"]) else {
        // Docker installé mais injoignable (démon arrêté, droits) : PHP local.
        return Ok(None);
    };
    let rows: Vec<(String, (String, String, String))> = ps
        .lines()
        .filter_map(|l| {
            let mut it = l.split('\t');
            Some((it.next()?.to_string(), (it.next()?.to_string(), it.next().unwrap_or("").to_string(), it.next().unwrap_or("").to_string())))
        })
        .collect();
    let services: Vec<(String, String, String)> = rows.iter().map(|r| r.1.clone()).collect();
    let Some(chosen) = pick_service(&services, wanted) else {
        if let Some(w) = wanted {
            return Err(tr!("Le service « {} » ne tourne pas : docker compose up -d {}", w, w));
        }
        return Ok(None);
    };
    let id = rows.iter().find(|r| r.1 == *chosen).map(|r| r.0.clone()).unwrap_or_default();
    let inspect: Value = serde_json::from_str(&docker(&["inspect", &id])?).map_err(|e| e.to_string())?;
    let c = inspect.get(0).cloned().unwrap_or(Value::Null);
    let mounts: Vec<Mount> = c
        .get("Mounts")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|m| m.get("Type").and_then(Value::as_str) == Some("bind"))
                .filter_map(|m| Some(Mount { source: PathBuf::from(m.get("Source")?.as_str()?), destination: m.get("Destination")?.as_str()?.to_string() }))
                .collect()
        })
        .unwrap_or_default();
    let workdir = c.pointer("/Config/WorkingDir").and_then(Value::as_str).unwrap_or("").to_string();
    let project_dir = c.pointer("/Config/Labels/com.docker.compose.project.working_dir").and_then(Value::as_str).map(PathBuf::from).unwrap_or_else(|| root.to_path_buf());
    let networks: Vec<String> = c.pointer("/NetworkSettings/Networks").and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default();
    let dockerfile = std::fs::read_to_string(root.join("Dockerfile")).unwrap_or_default();
    // Les montages sont relatifs au dossier canonique : on les rapporte à la racine ouverte.
    let mounts: Vec<Mount> = mounts.into_iter().map(|m| Mount { source: m.source.strip_prefix(&canon).map(|r| root.join(r)).unwrap_or(m.source), ..m }).collect();
    let (maps, code_in_image) = mappings(root, &mounts, |p| p.is_dir(), &workdir, copies_all(&dockerfile));
    if maps.is_empty() {
        return Err(tr!("Le conteneur du service « {} » ne monte pas le projet et son Dockerfile ne le copie pas : impossible de faire correspondre les chemins. Ajoutez « pathMappings » dans .tenet/debug.json.", chosen.0));
    }
    let (client_host, listen_host) = if cfg!(target_os = "linux") {
        // La passerelle du réseau du conteneur est une adresse du poste, joignable même sur un
        // réseau « internal » ; Tenet n'écoute que là.
        let gw = networks.iter().find_map(|n| docker(&["network", "inspect", n, "--format", "{{range .IPAM.Config}}{{.Gateway}} {{end}}"]).ok().and_then(|s| s.split_whitespace().find(|g| g.contains('.')).map(String::from)));
        let gw = gw.unwrap_or_else(|| "172.17.0.1".into());
        (gw.clone(), gw)
    } else {
        ("host.docker.internal".into(), "127.0.0.1".into())
    };
    Ok(Some(Docker { service: chosen.0.clone(), project_dir, workdir, mappings: maps, client_host, listen_host, code_in_image, networks }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le cas de crmchelly : en mode « image », seuls des fichiers de configuration sont
    /// montés ; en mode dev, le projet entier, et vendor dans un volume.
    #[test]
    fn mappings_from_file_mounts_dir_mounts_and_the_dockerfile() {
        let root = Path::new("/home/u/crm");
        let m = |s: &str, d: &str| Mount { source: PathBuf::from(s), destination: d.into() };
        let image = [m("/home/u/crm/config.inc.php", "/var/www/crm/config.inc.php"), m("/home/u/crm/docker/local/my.cnf", "/root/.my.cnf"), m("/home/u/crm/docker/local/config.local.php", "/var/www/crm/config.local.php")];
        let dirs = |p: &Path| p == root;
        let (maps, from_image) = mappings(root, &image, dirs, "/var/www/crm", true);
        assert_eq!(maps, vec![("/var/www/crm".to_string(), root.to_path_buf())]);
        assert!(from_image);
        let dev = [m("/home/u/crm", "/var/www/crm"), m("/home/u/crm/docker/local/php-dev.ini", "/usr/local/etc/php/conf.d/99-zz-dev.ini")];
        let (maps, from_image) = mappings(root, &dev, dirs, "/var/www/crm", true);
        assert_eq!(maps, vec![("/var/www/crm".to_string(), root.to_path_buf())]);
        assert!(!from_image);
        // Rien de monté : WORKDIR et COPY . . du Dockerfile.
        let (maps, from_image) = mappings(root, &[], dirs, "/var/www/crm", true);
        assert_eq!(maps, vec![("/var/www/crm".to_string(), root.to_path_buf())]);
        assert!(from_image);
        assert!(mappings(root, &[], dirs, "/var/www/crm", false).0.is_empty());
        let d = Docker { service: "app".into(), project_dir: root.into(), workdir: "/var/www/crm".into(), mappings: maps, client_host: "172.30.53.1".into(), listen_host: "172.30.53.1".into(), code_in_image: true, networks: vec![] };
        assert_eq!(d.to_remote(&root.join("classes/a.php")).as_deref(), Some("/var/www/crm/classes/a.php"));
        assert_eq!(d.to_remote(root).as_deref(), Some("/var/www/crm"));
        assert_eq!(d.to_remote(Path::new("/etc/x")), None);
        assert_eq!(d.path_mappings(), json!({"/var/www/crm": "/home/u/crm"}));
    }

    #[test]
    fn the_dockerfile_copy_and_the_php_service() {
        assert!(copies_all("FROM php\nWORKDIR /app\nCOPY --chown=www-data:www-data . .\n"));
        assert!(copies_all("COPY ./ /app"));
        assert!(!copies_all("COPY composer.json composer.lock ./\nCOPY src ./src"));
        let s = |n: &str, i: &str, c: &str| (n.to_string(), i.to_string(), c.to_string());
        let running = vec![s("web", "crmchelly-web", "/docker-entrypoint.sh nginx"), s("worker", "crmchelly-app", "entrypoint.sh crm-worker"), s("app", "crmchelly-app", "/usr/local/bin/entrypoint.sh php-fpm"), s("mysql", "mysql:8", "mysqld")];
        assert_eq!(pick_service(&running, None).map(|s| s.0.as_str()), Some("app"));
        assert_eq!(pick_service(&running, Some("worker")).map(|s| s.0.as_str()), Some("worker"));
        assert_eq!(pick_service(&running[3..], None), None);
    }

    /// Lecture seule d'un vrai projet compose (docker ps / inspect) : TENET_DEBUG_DOCKER_ROOT.
    #[test]
    #[ignore]
    fn real_compose_project() {
        let Some(root) = std::env::var_os("TENET_DEBUG_DOCKER_ROOT") else { return };
        let d = detect(Path::new(&root), None).unwrap();
        eprintln!("{d:#?}");
        assert!(d.is_some());
    }
}

