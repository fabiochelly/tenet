//! La validation du débogage, comme « Web Server Debug Validation » de PhpStorm : une liste
//! d'étapes (PHP trouvé, Xdebug chargé et compatible, réglages, écoute de Tenet, le conteneur
//! qui joint vraiment Tenet…), chacune validée ou manquante, avec de quoi compléter ce qui
//! manque. Tout est lu ou essayé (une écoute temporaire, un `fsockopen` dans le conteneur) :
//! rien n'est modifié ici. Les actions (ouvrir le port…) partent de la fenêtre, sur un clic.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::firewall;
use super::launch::{self, Lang};
use super::phpdocker::{self, Docker};
use super::xdebugver;
use crate::i18n::{t, tr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Ok,
    Missing,
    Warn,
    Pending,
}

/// Une action proposée par une étape.
#[derive(Clone, Debug, PartialEq)]
pub enum Fix {
    /// Lancer cette commande (élevée : pkexec, RunAs), puis revérifier.
    Run { label: String, argv: Vec<String> },
    /// Ouvrir le terminal intégré avec cette ligne (sudo…).
    Terminal { label: String, line: String },
    /// Télécharger ce fichier là (après accord).
    Download { url: String, dest: PathBuf },
    /// Démarrer l'écoute d'Xdebug.
    Listen,
    /// Installer un outil de Tenet (adaptateur).
    Tool(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub title: String,
    pub mark: Mark,
    /// Ce qui a été trouvé : version, chemin, adresse.
    pub detail: String,
    /// Que faire, quand ça manque.
    pub help: String,
    /// Le texte à copier (commande, Dockerfile, ini).
    pub code: String,
    pub fixes: Vec<Fix>,
}

impl Step {
    fn new(title: &str, mark: Mark, detail: impl Into<String>) -> Step {
        Step { title: title.to_string(), mark, detail: detail.into(), help: String::new(), code: String::new(), fixes: Vec::new() }
    }
    fn help(mut self, h: impl Into<String>) -> Step {
        self.help = h.into();
        self
    }
    fn code(mut self, c: impl Into<String>) -> Step {
        self.code = c.into();
        self
    }
    fn fix(mut self, f: Fix) -> Step {
        self.fixes.push(f);
        self
    }
}

// ---------------------------------------------------------------- ce que dit PHP

/// Ce que PHP dit de lui-même (le script [`PROBE`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PhpFacts {
    pub version: String,
    pub zts: bool,
    pub arch: String,
    /// Vide : Xdebug n'est pas chargé.
    pub xdebug: String,
    pub mode: String,
    pub client_host: String,
    pub client_port: String,
    pub start_with_request: String,
    pub discover_client_host: bool,
    pub ini_file: String,
    pub ext_dir: String,
    pub alpine: bool,
}

/// Lancé par `php -r` : une valeur par ligne.
pub const PROBE: &str = r#"$x=phpversion("xdebug");echo "version=",PHP_VERSION,"\nzts=",PHP_ZTS,"\narch=",php_uname("m"),"\nxdebug=",$x===false?"":$x,"\n";foreach(["mode","client_host","client_port","start_with_request","discover_client_host"] as $k)echo $k,"=",ini_get("xdebug.".$k),"\n";echo "ini=",php_ini_loaded_file(),"\nextdir=",ini_get("extension_dir"),"\nalpine=",file_exists("/etc/alpine-release")?1:0,"\n";"#;

pub fn parse_probe(out: &str) -> Option<PhpFacts> {
    let get = |k: &str| out.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('='))).map(|v| v.trim().to_string());
    let on = |v: Option<String>| v.is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "on" | "yes" | "true"));
    Some(PhpFacts {
        version: get("version").filter(|v| !v.is_empty())?,
        zts: on(get("zts")),
        arch: get("arch").unwrap_or_default(),
        xdebug: get("xdebug").unwrap_or_default(),
        mode: get("mode").unwrap_or_default(),
        client_host: get("client_host").unwrap_or_default(),
        client_port: get("client_port").unwrap_or_default(),
        start_with_request: get("start_with_request").unwrap_or_default(),
        discover_client_host: on(get("discover_client_host")),
        ini_file: get("ini").unwrap_or_default(),
        ext_dir: get("extdir").unwrap_or_default(),
        alpine: on(get("alpine")),
    })
}

/// Le résultat du `fsockopen` lancé là où tourne PHP.
#[derive(Clone, Debug, PartialEq)]
pub enum Reach {
    /// Connecté, en tant de millisecondes.
    Connected(u64),
    /// Refusé tout de suite : rien n'écoute.
    Refused,
    /// Rien en retour avant le délai : un pare-feu ignore les paquets.
    Timeout(u64),
    /// Rejeté (hôte inaccessible) : un pare-feu, le plus souvent.
    Unreachable(u64),
    Failed(String),
}

/// Le délai du test de connexion, en secondes.
const REACH_TIMEOUT: u32 = 3;

pub fn reach_script(host: &str, port: u16) -> String {
    format!(r#"$t=microtime(true);$s=@fsockopen("{host}",{port},$n,$m,{REACH_TIMEOUT});printf("%s %d %d %s",$s?"ok":"err",$n,(microtime(true)-$t)*1000,$m);"#)
}

/// « ok 0 2 », « err 111 1 Connection refused », « err 110 3001 Connection timed out ».
pub fn parse_reach(out: &str) -> Reach {
    let mut it = out.trim().splitn(4, ' ');
    let (Some(kind), Some(errno), Some(ms)) = (it.next(), it.next().and_then(|n| n.parse::<i64>().ok()), it.next().and_then(|n| n.parse::<u64>().ok())) else {
        return Reach::Failed(out.trim().to_string());
    };
    let msg = it.next().unwrap_or("").to_ascii_lowercase();
    match (kind, errno) {
        ("ok", _) => Reach::Connected(ms),
        (_, 111 | 61 | 10061) => Reach::Refused,
        _ if msg.contains("refused") => Reach::Refused,
        (_, 110 | 60 | 10060) => Reach::Timeout(ms),
        _ if msg.contains("timed out") => Reach::Timeout(ms),
        (_, 113 | 65 | 10065 | 101) => Reach::Unreachable(ms),
        _ => Reach::Failed(format!("{errno} {msg}").trim().to_string()),
    }
}

/// Le port où Tenet attend Xdebug.
#[derive(Clone, Debug, PartialEq)]
pub enum Listen {
    /// Une écoute de Tenet est ouverte.
    Session,
    /// Libre : Tenet pourra y écouter.
    Free,
    /// Pris par un autre programme.
    Busy,
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Mac,
    Windows,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Mac
        } else {
            Os::Linux
        }
    }
}

/// Le conteneur, vu par la validation.
#[derive(Clone, Debug, PartialEq)]
pub struct DockerSide {
    pub service: String,
    pub client_host: String,
    pub listen_host: String,
    /// Le sous-réseau du réseau dont la passerelle est `client_host`.
    pub subnet: Option<String>,
    pub mappings: Vec<(String, PathBuf)>,
    pub code_in_image: bool,
}

/// Tout ce qu'il faut pour juger les étapes PHP (relevé par [`gather_php`], simulé en test).
#[derive(Clone, Debug, PartialEq)]
pub struct PhpEnv {
    pub os: Os,
    pub docker: Option<DockerSide>,
    /// Le problème avant même PHP (conteneur introuvable…).
    pub docker_error: Option<String>,
    pub port: u16,
    pub adapter: bool,
    pub facts: Result<PhpFacts, String>,
    pub listen: Listen,
    pub reach: Option<Reach>,
    pub firewall: firewall::Kind,
    pub has_pkexec: bool,
    pub os_release: String,
    /// `php -i` (Windows, pour le nom de la DLL).
    pub phpi: String,
}

impl PhpEnv {
    /// L'adresse où Xdebug doit joindre Tenet.
    fn expected_host(&self) -> String {
        self.docker.as_ref().map(|d| d.client_host.clone()).unwrap_or_else(|| "127.0.0.1".into())
    }
    fn listen_host(&self) -> String {
        self.docker.as_ref().map(|d| d.listen_host.clone()).unwrap_or_else(|| "127.0.0.1".into())
    }
}

/// Comment installer Xdebug ici : (aide, code à copier, actions).
fn install_help(env: &PhpEnv, f: &PhpFacts) -> (String, String, Vec<Fix>) {
    let pick = xdebugver::recommended(&f.version);
    let label = pick.as_ref().map(|p| p.label()).unwrap_or_else(|| "?".into());
    let mm = xdebugver::major_minor(&f.version).unwrap_or((8, 0));
    if let Some(d) = &env.docker {
        let pick = pick.unwrap_or(xdebugver::Pick { branch: "3.5", version: Some("3.5.3") });
        let code = format!(
            "# Dockerfile\n{}\n# docker-compose.dev.yml\n{}\n# docker/local/xdebug.ini\n{}",
            xdebugver::dockerfile(&pick, f.alpine),
            xdebugver::compose(&d.service),
            xdebugver::ini(&d.client_host, env.port)
        );
        let help = tr!("PHP {} demande Xdebug {}. Ajoutez une étape « app-dev » au Dockerfile (l'image de production ne change pas), montez le fichier ini, puis : docker compose build {} && docker compose up -d {}", f.version, label, d.service, d.service);
        return (help, code, Vec::new());
    }
    match env.os {
        Os::Linux => (tr!("PHP {} demande Xdebug {}. Installez le paquet de votre distribution, puis vérifiez avec php -m.", f.version, label), xdebugver::linux_package(&env.os_release, mm), Vec::new()),
        Os::Mac => {
            let pecl = pick.map(|p| p.pecl()).unwrap_or_else(|| "xdebug".into());
            (tr!("PHP {} demande Xdebug {}. Avec pecl, ou avec Homebrew :", f.version, label), format!("pecl install {pecl}\nbrew install shivammathur/extensions/xdebug@{}.{}", mm.0, mm.1), Vec::new())
        }
        Os::Windows => {
            let ver = pick.and_then(|p| p.version).unwrap_or("3.5.3");
            match xdebugver::win_build(&env.phpi) {
                Some(b) => {
                    let name = xdebugver::dll_name(ver, &b);
                    let dir = PathBuf::from(&f.ext_dir);
                    let help = tr!("PHP {} ({}, {}, {}) : téléchargez {} sur xdebug.org, placez-la dans {}, puis ajoutez à php.ini ({}) :", f.version, if b.ts { "TS" } else { "NTS" }, b.vs.to_uppercase(), if b.x64 { "x64" } else { "x86" }, name, f.ext_dir, f.ini_file);
                    let code = format!("zend_extension={}\nxdebug.mode=debug\nxdebug.client_port={}", dir.join(&name).display(), env.port);
                    let fixes = if f.ext_dir.is_empty() { Vec::new() } else { vec![Fix::Download { url: xdebugver::dll_url(&name), dest: dir.join(&name) }] };
                    (help, code, fixes)
                }
                None => (t("Le nom de la DLL dépend de la compilation de PHP : collez la sortie de php -i dans l'assistant d'xdebug.org.").into(), "https://xdebug.org/wizard".into(), Vec::new()),
            }
        }
    }
}

/// Les étapes PHP, à partir de ce qui a été relevé.
pub fn php_steps(env: &PhpEnv) -> Vec<Step> {
    let mut out = Vec::new();
    out.push(if env.adapter {
        Step::new(t("Adaptateur vscode-php-debug"), Mark::Ok, t("installé"))
    } else {
        Step::new(t("Adaptateur vscode-php-debug"), Mark::Missing, t("absent")).help(t("Tenet l'installe dans ses outils (Node.js est aussi nécessaire).")).fix(Fix::Tool("php-debug"))
    });
    if let Some(e) = &env.docker_error {
        out.push(Step::new(t("Conteneur PHP"), Mark::Missing, e.clone()));
        return out;
    }
    let where_ = match &env.docker {
        Some(d) => tr!("conteneur « {} »", d.service),
        None => t("local").to_string(),
    };
    let f = match &env.facts {
        Ok(f) => f.clone(),
        Err(e) => {
            let help = if env.docker.is_some() { t("Le conteneur doit tourner : docker compose up -d") } else { t("Installez PHP et mettez-le dans le PATH.") };
            out.push(Step::new(t("PHP trouvé"), Mark::Missing, e.clone()).help(help));
            return out;
        }
    };
    out.push(Step::new(t("PHP trouvé"), Mark::Ok, format!("PHP {} {} {} · {where_}", f.version, if f.zts { "TS" } else { "NTS" }, f.arch)));
    let loaded = !f.xdebug.is_empty();
    if loaded {
        out.push(Step::new(t("Xdebug chargé"), Mark::Ok, format!("Xdebug {}", f.xdebug)));
        let pick = xdebugver::recommended(&f.version).map(|p| p.label()).unwrap_or_default();
        out.push(if xdebugver::compatible(&f.version, &f.xdebug) {
            Step::new(t("Version d'Xdebug compatible avec PHP"), Mark::Ok, tr!("Xdebug {} prend PHP {}", f.xdebug, f.version))
        } else {
            let (help, code, fixes) = install_help(env, &f);
            let mut s = Step::new(t("Version d'Xdebug compatible avec PHP"), Mark::Missing, tr!("Xdebug {} ne prend pas PHP {} : prenez {}", f.xdebug, f.version, pick)).help(help).code(code);
            s.fixes = fixes;
            s
        });
        let ini_where = if f.ini_file.is_empty() { String::new() } else { tr!(" (php.ini : {})", f.ini_file) };
        out.push(if f.mode.split(',').any(|m| m.trim() == "debug") {
            Step::new(t("xdebug.mode contient debug"), Mark::Ok, format!("xdebug.mode={}", f.mode))
        } else {
            Step::new(t("xdebug.mode contient debug"), Mark::Missing, format!("xdebug.mode={}", f.mode)).help(tr!("Pour les requêtes web, ajoutez dans la configuration de PHP{} :", ini_where)).code("xdebug.mode=debug")
        });
        let (want_host, want_port) = (env.expected_host(), env.port.to_string());
        let have = format!("{}:{}", f.client_host, f.client_port);
        let want = format!("{want_host}:{want_port}");
        out.push(if f.discover_client_host {
            Step::new(t("client_host et client_port"), Mark::Warn, tr!("{} ; discover_client_host est actif : Xdebug joint l'adresse du navigateur, pas forcément Tenet ({})", have, want))
        } else if have == want || (env.docker.is_none() && matches!(f.client_host.as_str(), "localhost" | "127.0.0.1") && f.client_port == want_port) {
            Step::new(t("client_host et client_port"), Mark::Ok, tr!("{} (Tenet écoute sur {}:{})", have, env.listen_host(), want_port))
        } else {
            Step::new(t("client_host et client_port"), Mark::Missing, tr!("{} au lieu de {}", have, want)).help(tr!("Corrigez dans la configuration de PHP{} :", ini_where)).code(format!("xdebug.client_host={want_host}\nxdebug.client_port={want_port}"))
        });
    } else {
        let (help, code, fixes) = install_help(env, &f);
        let mut s = Step::new(t("Xdebug chargé"), Mark::Missing, t("php -m ne cite pas Xdebug")).help(help).code(code);
        s.fixes = fixes;
        out.push(s);
    }
    let addr = format!("{}:{}", env.listen_host(), env.port);
    out.push(match &env.listen {
        Listen::Session => Step::new(t("Tenet écoute sur le port"), Mark::Ok, tr!("Tenet écoute sur {}", addr)),
        Listen::Free => Step::new(t("Tenet écoute sur le port"), Mark::Ok, tr!("{} libre : « Écouter les connexions Xdebug » l'ouvre", addr)).fix(Fix::Listen),
        Listen::Busy => Step::new(t("Tenet écoute sur le port"), Mark::Missing, tr!("{} est pris par un autre programme (PhpStorm, un autre Tenet ?)", addr)).help(t("Fermez-le, ou choisissez un autre port (« php »: { « port »: … } dans .tenet/debug.json) et réglez xdebug.client_port pareil.")),
        Listen::Error(e) => Step::new(t("Tenet écoute sur le port"), Mark::Missing, format!("{addr} : {e}")),
    });
    let reach_title = if env.docker.is_some() { t("Le conteneur joint Tenet") } else { t("PHP joint Tenet") };
    if let Some(r) = &env.reach {
        out.push(match r {
            Reach::Connected(ms) => Step::new(reach_title, Mark::Ok, tr!("connexion à {} établie en {} ms", addr, ms)),
            Reach::Refused => Step::new(reach_title, Mark::Missing, tr!("{} refuse la connexion : rien n'y écoute", addr)).fix(Fix::Listen),
            Reach::Timeout(ms) | Reach::Unreachable(ms) => {
                let what = if matches!(r, Reach::Timeout(_)) { tr!("aucune réponse de {} après {} ms : un pare-feu ignore les connexions", addr, ms) } else { tr!("{} rejette la connexion ({} ms) : un pare-feu la bloque", addr, ms) };
                firewall_step(reach_title, what, env)
            }
            Reach::Failed(e) => Step::new(reach_title, Mark::Missing, e.clone()),
        });
    }
    if let Some(d) = &env.docker {
        let maps = d.mappings.iter().map(|(r, l)| format!("{r} → {}", l.display())).collect::<Vec<_>>().join(" · ");
        out.push(if d.code_in_image {
            Step::new(t("Correspondances de chemins"), Mark::Warn, maps).help(t("Le code vient de l'image (COPY . .), pas d'un montage : les lignes ne correspondent que si l'image a été reconstruite après vos modifications."))
        } else {
            Step::new(t("Correspondances de chemins"), Mark::Ok, maps)
        });
    }
    if loaded {
        let swr = f.start_with_request.to_ascii_lowercase();
        out.push(match swr.as_str() {
            "yes" | "1" | "on" => Step::new(t("Déclenchement"), Mark::Ok, t("start_with_request=yes : chaque requête est déboguée")),
            "no" | "0" | "off" => Step::new(t("Déclenchement"), Mark::Missing, format!("start_with_request={swr}")).help(t("Xdebug ne se connecte jamais de lui-même :")).code("xdebug.start_with_request=yes"),
            _ => Step::new(t("Déclenchement"), Mark::Ok, t("trigger : ajoutez XDEBUG_TRIGGER (cookie, GET ou POST), ou l'extension Xdebug Helper du navigateur")),
        });
    }
    out
}

/// Le port est bloqué : la commande du pare-feu, élevée par pkexec, sinon dans le terminal.
fn firewall_step(title: &str, what: String, env: &PhpEnv) -> Step {
    let subnet = env.docker.as_ref().and_then(|d| d.subnet.clone()).unwrap_or_else(|| "127.0.0.1".into());
    let plan = firewall::plan(env.firewall, &subnet, env.port);
    let mut s = Step::new(title, Mark::Missing, what);
    s.help = match env.firewall {
        firewall::Kind::Ufw => tr!("ufw est actif et ignore les connexions de {} vers le port {}. Chaque requête PHP perd le délai de connexion d'Xdebug. Ouvrez le port :", subnet, env.port),
        firewall::Kind::Firewalld => tr!("firewalld bloque les connexions de {} vers le port {}. Ouvrez le port :", subnet, env.port),
        firewall::Kind::Mac => t("Le coupe-feu de macOS bloque Tenet :").into(),
        firewall::Kind::Windows => tr!("Le pare-feu de Windows bloque le port {}. Ouvrez-le (Windows demande l'élévation) :", env.port),
        _ => tr!("Un pare-feu (nftables ou iptables) bloque les connexions de {} vers le port {}. Ajoutez une règle, en root (adaptez-la à votre jeu de règles) :", subnet, env.port),
    };
    s.code = plan.display.clone();
    if let Some(argv) = firewall::elevated(&plan, env.has_pkexec) {
        s.fixes.push(Fix::Run { label: tr!("Ouvrir le port {} pour {}", env.port, subnet), argv });
    } else if let Some(line) = firewall::sudo_line(&plan).filter(|_| plan.argv.is_some()) {
        s.fixes.push(Fix::Terminal { label: t("Ouvrir dans le terminal (sudo)").into(), line });
    }
    s
}

// ---------------------------------------------------------------- relevés réels

fn run(argv: &[String]) -> Result<String, String> {
    let out = crate::platform::command(&argv[0]).args(&argv[1..]).stdin(Stdio::null()).output().map_err(|e| format!("{} : {e}", argv[0]))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_string() } else { err });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn php_cmd(d: Option<&Docker>, args: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = match d {
        Some(d) => ["docker", "compose", "--project-directory"].iter().map(|s| s.to_string()).chain([d.project_dir.to_string_lossy().into_owned(), "exec".into(), "-T".into(), d.service.clone(), "php".into()]).collect(),
        None => vec!["php".into()],
    };
    v.extend(args.iter().map(|s| s.to_string()));
    v
}

/// Le sous-réseau du réseau docker dont la passerelle est `gateway`.
fn subnet_of(networks: &[String], gateway: &str) -> Option<String> {
    networks.iter().find_map(|n| {
        let out = run(&["docker".into(), "network".into(), "inspect".into(), n.clone(), "--format".into(), "{{range .IPAM.Config}}{{.Subnet}}|{{.Gateway}} {{end}}".into()]).ok()?;
        out.split_whitespace().find_map(|p| p.split_once('|').filter(|(_, g)| *g == gateway).map(|(s, _)| s.to_string()))
    })
}

/// Relève tout pour PHP : conteneur, `php -r`, écoute temporaire et `fsockopen`.
pub fn gather_php(root: &Path, listening: bool) -> PhpEnv {
    let cfg = launch::debug_json(root).unwrap_or_default();
    let port = cfg.php.port.unwrap_or(9003);
    let (docker, docker_error) = if cfg.php.local {
        (None, None)
    } else {
        match phpdocker::detect(root, cfg.php.service.as_deref()) {
            Ok(d) => (d, None),
            Err(e) => (None, Some(e)),
        }
    };
    let side = docker.as_ref().map(|d| {
        let host = cfg.php.client_host.clone().unwrap_or_else(|| d.client_host.clone());
        DockerSide { service: d.service.clone(), subnet: subnet_of(&d.networks, &d.listen_host), client_host: host, listen_host: d.listen_host.clone(), mappings: d.mappings.clone(), code_in_image: d.code_in_image }
    });
    let mut env = PhpEnv {
        os: Os::current(),
        docker: side,
        docker_error,
        port,
        adapter: crate::tools::adapter_entry("php-debug").is_some(),
        facts: Err(String::new()),
        listen: Listen::Free,
        reach: None,
        firewall: firewall::Kind::Unknown,
        has_pkexec: crate::platform::which("pkexec").is_some(),
        os_release: std::fs::read_to_string("/etc/os-release").unwrap_or_default(),
        phpi: String::new(),
    };
    if env.docker_error.is_some() {
        return env;
    }
    if docker.is_none() && crate::platform::which("php").is_none() {
        env.facts = Err(t("php est introuvable dans le PATH (ni conteneur Docker du projet qui tourne).").into());
        return env;
    }
    env.facts = run(&php_cmd(docker.as_ref(), &["-r", PROBE])).and_then(|o| parse_probe(&o).ok_or(o));
    if env.os == Os::Windows && docker.is_none() {
        env.phpi = run(&php_cmd(None, &["-i"])).unwrap_or_default();
    }
    if env.facts.is_err() {
        return env;
    }
    // L'écoute temporaire : le noyau accepte la connexion sans qu'on l'attende.
    let host = env.listen_host();
    let listener = match std::net::TcpListener::bind((host.as_str(), port)) {
        Ok(l) => {
            env.listen = if listening { Listen::Session } else { Listen::Free };
            Some(l)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            env.listen = if listening { Listen::Session } else { Listen::Busy };
            None
        }
        Err(e) => {
            env.listen = Listen::Error(e.to_string());
            None
        }
    };
    if !matches!(env.listen, Listen::Error(_)) {
        let script = reach_script(&env.expected_host(), port);
        env.reach = Some(match run(&php_cmd(docker.as_ref(), &["-dxdebug.mode=off", "-r", &script])) {
            Ok(o) => parse_reach(&o),
            Err(e) => Reach::Failed(e),
        });
    }
    drop(listener);
    if matches!(env.reach, Some(Reach::Timeout(_) | Reach::Unreachable(_))) {
        env.firewall = firewall::detect();
    }
    env
}

/// Les étapes des autres langages : adaptateur et interpréteur.
pub fn other_steps(root: &Path, lang: Lang) -> Vec<Step> {
    let version = |argv: &[&str]| run(&argv.iter().map(|s| s.to_string()).collect::<Vec<_>>()).map(|o| o.lines().next().unwrap_or("").trim().to_string());
    let adapter = |tool: &'static str, name: &str| {
        if crate::tools::adapter_entry(tool).is_some() {
            Step::new(name, Mark::Ok, t("installé"))
        } else {
            Step::new(name, Mark::Missing, t("absent")).help(t("Tenet l'installe dans ses outils.")).fix(Fix::Tool(tool))
        }
    };
    let mut out = Vec::new();
    match lang {
        Lang::Python => match launch::python_for(root) {
            Some(py) => {
                let v = version(&[&py.to_string_lossy(), "--version"]).unwrap_or_default();
                out.push(Step::new(t("Interpréteur Python"), Mark::Ok, format!("{v} · {}", py.display())));
                let has = crate::platform::command(&py).args(["-c", "import debugpy"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
                out.push(if has { Step::new(t("Adaptateur debugpy"), Mark::Ok, t("dans l'environnement Python")) } else { adapter("debugpy", t("Adaptateur debugpy")) });
            }
            None => out.push(Step::new(t("Interpréteur Python"), Mark::Missing, t("introuvable")).help(t("Aucun interpréteur Python : créez un venv (python3 -m venv .venv) ou installez Python.")).code("python3 -m venv .venv")),
        },
        Lang::Js => {
            out.push(match version(&["node", "-v"]) {
                Ok(v) => Step::new(t("Node.js"), Mark::Ok, v),
                Err(e) => Step::new(t("Node.js"), Mark::Missing, e).help(t("Installez Node.js (https://nodejs.org) et mettez-le dans le PATH.")).fix(Fix::Tool("node")),
            });
            out.push(adapter("js-debug", t("Adaptateur js-debug")));
        }
        Lang::Rust => {
            out.push(match version(&["cargo", "-V"]) {
                Ok(v) => Step::new(t("Cargo"), Mark::Ok, v),
                Err(e) => Step::new(t("Cargo"), Mark::Missing, e).help(t("Installez Rust avec rustup (https://rustup.rs).")),
            });
            out.push(adapter("codelldb", t("Adaptateur CodeLLDB")));
        }
        Lang::Php => {}
    }
    out
}

/// Toutes les étapes du langage.
pub fn steps(root: &Path, lang: Lang, listening: bool) -> Vec<Step> {
    match lang {
        Lang::Php => php_steps(&gather_php(root, listening)),
        l => other_steps(root, l),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interprets_fsockopen() {
        assert_eq!(parse_reach("ok 0 2 "), Reach::Connected(2));
        assert_eq!(parse_reach("err 111 1 Connection refused"), Reach::Refused);
        assert_eq!(parse_reach("err 110 3002 Connection timed out"), Reach::Timeout(3002));
        assert_eq!(parse_reach("err 113 4 No route to host"), Reach::Unreachable(4));
        assert_eq!(parse_reach("err 0 3001 Operation timed out"), Reach::Timeout(3001));
        assert!(matches!(parse_reach("Fatal error"), Reach::Failed(_)));
        assert!(reach_script("172.30.53.1", 9003).contains(r#"fsockopen("172.30.53.1",9003,"#));
    }

    fn crm(reach: Reach) -> PhpEnv {
        let out = "version=8.5.13\nzts=\narch=x86_64\nxdebug=3.5.3\nmode=debug\nclient_host=172.30.53.1\nclient_port=9003\nstart_with_request=yes\ndiscover_client_host=\nini=\nextdir=/usr/local/lib/php/extensions\nalpine=0\n";
        PhpEnv {
            os: Os::Linux,
            docker: Some(DockerSide { service: "app".into(), client_host: "172.30.53.1".into(), listen_host: "172.30.53.1".into(), subnet: Some("172.30.53.0/24".into()), mappings: vec![("/var/www/crm".into(), PathBuf::from("/home/u/crm"))], code_in_image: false }),
            docker_error: None,
            port: 9003,
            adapter: true,
            facts: Ok(parse_probe(out).unwrap()),
            listen: Listen::Free,
            reach: Some(reach),
            firewall: firewall::Kind::Ufw,
            has_pkexec: true,
            os_release: "ID=arch\n".into(),
            phpi: String::new(),
        }
    }

    #[test]
    fn steps_from_simulated_outputs() {
        let s = php_steps(&crm(Reach::Connected(1)));
        assert!(s.iter().all(|s| s.mark == Mark::Ok), "{s:#?}");
        assert_eq!(s[1].detail, "PHP 8.5.13 NTS x86_64 · conteneur « app »");
        // Le pare-feu : la seule étape rouge, avec pkexec ufw.
        let s = php_steps(&crm(Reach::Timeout(3001)));
        let bad: Vec<&Step> = s.iter().filter(|s| s.mark != Mark::Ok).collect();
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].code, "ufw allow from 172.30.53.0/24 to any port 9003 proto tcp");
        assert!(matches!(&bad[0].fixes[0], Fix::Run { argv, .. } if argv[0] == "pkexec"));
        // Sans pkexec : le terminal, avec sudo.
        let mut e = crm(Reach::Timeout(3001));
        e.has_pkexec = false;
        let s = php_steps(&e);
        assert!(s.iter().any(|s| matches!(&s.fixes[..], [Fix::Terminal { line, .. }] if line.starts_with("sudo ufw allow"))));
        // Xdebug absent : la ligne du Dockerfile, épinglée.
        let mut e = crm(Reach::Connected(1));
        if let Ok(f) = &mut e.facts {
            f.xdebug.clear();
        }
        let s = php_steps(&e);
        let x = s.iter().find(|s| s.mark == Mark::Missing).unwrap();
        assert!(x.code.contains("pecl install xdebug-3.5.3") && x.code.contains("target: app-dev") && x.code.contains("xdebug.client_host=172.30.53.1"), "{}", x.code);
        // Mauvais client_host, Xdebug trop ancien.
        let mut e = crm(Reach::Connected(1));
        if let Ok(f) = &mut e.facts {
            f.client_host = "host.docker.internal".into();
            f.xdebug = "3.4.7".into();
        }
        let s = php_steps(&e);
        assert_eq!(s.iter().filter(|s| s.mark == Mark::Missing).count(), 2);
        // Conteneur arrêté.
        let mut e = crm(Reach::Connected(1));
        e.facts = Err("service \"app\" is not running".into());
        assert_eq!(php_steps(&e).last().unwrap().mark, Mark::Missing);
    }

    #[test]
    fn windows_local_xdebug_missing_offers_the_dll() {
        let mut e = crm(Reach::Connected(1));
        e.os = Os::Windows;
        e.docker = None;
        e.phpi = "PHP Version => 8.5.1\nArchitecture => x64\nPHP Extension Build => API20250925,NTS,VS17\n".into();
        if let Ok(f) = &mut e.facts {
            f.xdebug.clear();
            f.ext_dir = "C:\\php\\ext".into();
        }
        let s = php_steps(&e);
        let x = s.iter().find(|s| s.mark == Mark::Missing).unwrap();
        assert!(x.help.contains("php_xdebug-3.5.3-8.5-vs17-nts-x86_64.dll"));
        assert!(matches!(&x.fixes[0], Fix::Download { url, .. } if url.ends_with("php_xdebug-3.5.3-8.5-vs17-nts-x86_64.dll")));
    }

    /// Lecture seule d'un vrai projet (TENET_DEBUG_DOCKER_ROOT, crmchelly par défaut).
    #[test]
    #[ignore]
    fn real_validation() {
        let root = std::env::var_os("TENET_DEBUG_DOCKER_ROOT").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/home/fabio/Work/crmchelly"));
        for s in steps(&root, Lang::Php, false) {
            let m = match s.mark {
                Mark::Ok => "[ok]",
                Mark::Missing => "[KO]",
                Mark::Warn => "[!!]",
                Mark::Pending => "[..]",
            };
            eprintln!("{m} {} : {}", s.title, s.detail);
            if s.mark != Mark::Ok {
                if !s.help.is_empty() {
                    eprintln!("     {}", s.help);
                }
                for l in s.code.lines() {
                    eprintln!("     $ {l}");
                }
                for f in &s.fixes {
                    eprintln!("     -> {f:?}");
                }
            }
        }
    }
}
