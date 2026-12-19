//! ty résident (`ty server`) pour l'analyse à l'enregistrement : le projet reste chargé en
//! mémoire, chaque enregistrement ne revérifie que ce qui a changé. Mesuré sur Django
//! (`django/db/models/query.py`, `tests/admin_views/tests.py`) : `ty check` relancé coûte
//! 300 à 870 ms et 350 à 600 ms de processeur par enregistrement ; le serveur déjà chargé,
//! 100 à 220 ms et 120 à 200 ms de processeur, pour les mêmes constats.
//!
//! Le serveur ne surveille pas le disque lui-même (le client doit le faire) : les fichiers Python
//! du projet sont surveillés par inotify et chaque changement lui est signalé avant la
//! vérification suivante. Un changement qu'on ne sait pas décrire fichier par fichier (dossier
//! créé ou supprimé, configuration, paquets du venv, file d'événements débordée) relance le
//! serveur. Ailleurs que sous Linux, ou si la surveillance est refusée, `ty check` reste lancé à
//! chaque fois (lint.rs).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

/// Les règles imposées à `ty check` en ligne de commande (lint.rs), données au serveur : les
/// variables et attributs peut-être absents, désactivés par défaut, sont des bugs fréquents.
pub const RULES: &[(&str, &str)] = &[("possibly-unresolved-reference", "error"), ("possibly-missing-attribute", "warn"), ("possibly-missing-import", "warn")];

/// Délai de réponse au-delà duquel le serveur est abandonné (puis ty relancé en ligne de commande).
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Au-delà, la surveillance coûterait plus qu'elle ne rapporte (un projet d'un autre langage avec
/// un script Python) : `ty check` à chaque fois.
const MAX_DIRS: usize = 20_000;

/// Les constats LSP de ty au format « gitlab » de `ty check` (lu par `parse_ty`) : mêmes codes,
/// mêmes positions (colonnes en caractères, à partir de 1), première ligne du message (la
/// ligne de commande n'en donne pas plus), sévérités `major`/`minor`/`info`. Les indications
/// (code inaccessible, variable inutilisée, sans code), absentes de la ligne de commande, sont
/// écartées.
pub fn to_gitlab(items: &[Value]) -> Value {
    let pos = |p: &Value| json!({ "line": p["line"].as_u64().unwrap_or(0) + 1, "column": p["character"].as_u64().unwrap_or(0) + 1 });
    Value::Array(
        items
            .iter()
            .filter_map(|d| {
                let severity = match d["severity"].as_u64().unwrap_or(1) {
                    1 => "major",
                    2 => "minor",
                    3 => "info",
                    _ => return None,
                };
                let code = d["code"].as_str()?;
                let message = d["message"].as_str().unwrap_or("").lines().next().unwrap_or("");
                Some(json!({
                    "check_name": code,
                    "description": format!("{code}: {message}"),
                    "severity": severity,
                    "location": { "positions": { "begin": pos(&d["range"]["start"]), "end": pos(&d["range"]["end"]) } },
                }))
            })
            .collect(),
    )
}

/// Les serveurs ty, un par (dossier du projet, venv).
#[derive(Default)]
pub struct Pool {
    servers: Mutex<HashMap<(PathBuf, Option<PathBuf>), Arc<imp::Server>>>,
    /// Lancement raté (ty trop ancien, surveillance refusée) : pas de nouvel essai.
    failed: Mutex<std::collections::HashSet<(PathBuf, Option<PathBuf>)>>,
}

impl Pool {
    /// Les constats de ty pour ce fichier (tel qu'il est sur le disque), au format de `ty check
    /// --output-format gitlab`. `None` : pas de serveur possible ici, ou serveur tombé ;
    /// `ty check` prend le relais.
    pub fn check(&self, exe: &Path, root: &Path, path: &Path) -> Option<Value> {
        if !imp::SUPPORTED {
            return None;
        }
        let (project, venv) = match crate::lint::python_env(path, root) {
            Some((p, v)) => (p, Some(v)),
            // Un venv d'un autre système : le serveur le trouverait seul et n'analyserait rien ;
            // ligne de commande, avec le Python installé ici.
            None if crate::lint::foreign_venv(path, root).is_some() => return None,
            None => (root.to_path_buf(), None),
        };
        // Hors du projet (fichier ouvert d'ailleurs, copie d'un fichier distant) : ligne de commande.
        if !path.starts_with(&project) {
            return None;
        }
        // Un texte qui n'est pas de l'UTF-8 (vieux script en Latin-1) ne s'envoie pas au serveur :
        // ligne de commande, sans arrêter le serveur.
        let text = String::from_utf8(std::fs::read(path).ok()?).ok()?;
        let key = (project, venv);
        if self.failed.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) {
            return None;
        }
        let server = {
            let mut servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
            if servers.get(&key).is_some_and(|s| s.stale()) {
                servers.remove(&key);
            }
            match servers.get(&key) {
                Some(s) => Arc::clone(s),
                None => match imp::Server::start(exe, &key.0, key.1.as_deref()) {
                    Some(s) => {
                        let s = Arc::new(s);
                        servers.insert(key.clone(), Arc::clone(&s));
                        s
                    }
                    None => {
                        self.failed.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
                        return None;
                    }
                },
            }
        };
        let out = server.check(path, text);
        if out.is_none() {
            // Tombé ou muet : remplacé à la prochaine vérification.
            let mut servers = self.servers.lock().unwrap_or_else(|e| e.into_inner());
            if servers.get(&key).is_some_and(|s| Arc::ptr_eq(s, &server)) {
                servers.remove(&key);
            }
        }
        out
    }

    /// Un serveur tourne-t-il ?
    pub fn running(&self) -> bool {
        !self.servers.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Arrête tous les serveurs ; ils se relancent à la vérification suivante. Une vérification
    /// en cours garde le sien jusqu'à sa fin.
    pub fn release(&self) {
        self.servers.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Nombre de serveurs vivants (bancs, tests).
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.servers.lock().unwrap().len()
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::*;

    pub const SUPPORTED: bool = false;

    pub struct Server;

    impl Server {
        pub fn start(_: &Path, _: &Path, _: Option<&Path>) -> Option<Self> {
            None
        }
        pub fn stale(&self) -> bool {
            true
        }
        pub fn check(&self, _: &Path, _: String) -> Option<Value> {
            None
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use std::collections::HashSet;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdin, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc::{Sender, channel};

    pub const SUPPORTED: bool = true;

    /// Fichiers de configuration du projet : un changement relance le serveur.
    const CONFIG: &[&str] = &["pyproject.toml", "ty.toml", "setup.py", "setup.cfg", ".python-version"];

    pub struct Server {
        child: Mutex<Child>,
        stdin: Arc<Mutex<ChildStdin>>,
        waiting: Arc<Mutex<HashMap<u64, Sender<Value>>>>,
        next: AtomicU64,
        dead: Arc<AtomicBool>,
        watch: Mutex<Watch>,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn write(stdin: &Mutex<ChildStdin>, msg: &Value) -> bool {
        let body = msg.to_string();
        let mut w = stdin.lock().unwrap_or_else(|e| e.into_inner());
        w.write_all(format!("Content-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).and_then(|_| w.flush()).is_ok()
    }

    fn read(r: &mut impl BufRead) -> Option<Value> {
        let mut len = None;
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).ok()? == 0 {
                return None;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':')
                && k.eq_ignore_ascii_case("content-length")
            {
                len = v.trim().parse::<usize>().ok();
            }
        }
        let mut buf = vec![0; len?];
        r.read_exact(&mut buf).ok()?;
        serde_json::from_slice(&buf).ok()
    }

    impl Server {
        pub fn start(exe: &Path, project: &Path, venv: Option<&Path>) -> Option<Self> {
            // Surveillance d'abord : un changement pendant que le serveur lit le projet est signalé.
            let watch = Watch::new(project, venv)?;
            let mut cmd = crate::platform::command(exe);
            cmd.arg("server").current_dir(project).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
            // Comme `ty check --python <venv>` : le venv du script, devant celui de l'environnement.
            if let Some(v) = venv {
                cmd.env("VIRTUAL_ENV", v);
            }
            let mut child = cmd.spawn().ok()?;
            let stdin = Arc::new(Mutex::new(child.stdin.take()?));
            let stdout = child.stdout.take()?;
            let waiting: Arc<Mutex<HashMap<u64, Sender<Value>>>> = Arc::default();
            let dead = Arc::new(AtomicBool::new(false));
            {
                let (stdin, waiting, dead) = (Arc::clone(&stdin), Arc::clone(&waiting), Arc::clone(&dead));
                std::thread::Builder::new()
                    .name("ty résident".into())
                    .spawn(move || {
                        let mut r = BufReader::new(stdout);
                        while let Some(msg) = read(&mut r) {
                            match (msg.get("id"), msg.get("method")) {
                                // Une demande du serveur (enregistrement de capacités…) : rien à fournir.
                                (Some(id), Some(_)) => {
                                    write(&stdin, &json!({ "jsonrpc": "2.0", "id": id, "result": null }));
                                }
                                (Some(id), None) => {
                                    if let Some(tx) = id.as_u64().and_then(|id| waiting.lock().unwrap_or_else(|e| e.into_inner()).remove(&id)) {
                                        let _ = tx.send(msg);
                                    }
                                }
                                _ => {}
                            }
                        }
                        dead.store(true, Ordering::Relaxed);
                        // Les vérifications en attente échouent tout de suite.
                        waiting.lock().unwrap_or_else(|e| e.into_inner()).clear();
                    })
                    .ok()?;
            }
            let s = Self { child: Mutex::new(child), stdin, waiting, next: AtomicU64::new(1), dead, watch: Mutex::new(watch) };
            let root_uri = crate::lsp::uri(project);
            let rules: serde_json::Map<String, Value> = RULES.iter().map(|(r, l)| (r.to_string(), Value::from(*l))).collect();
            let init = s.request(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootUri": root_uri,
                    "workspaceFolders": [{ "uri": root_uri, "name": "projet" }],
                    "clientInfo": { "name": "tenet" },
                    // Diagnostics demandés (pas poussés), colonnes en caractères (comme `ty check`).
                    "capabilities": { "textDocument": { "diagnostic": {} }, "general": { "positionEncodings": ["utf-32"] } },
                    // Les diagnostics seulement : complétion, survol… viennent du serveur de langage.
                    "initializationOptions": { "configuration": { "rules": rules }, "disableLanguageServices": true },
                }),
                std::time::Duration::from_secs(30),
            )?;
            // Sans colonnes en caractères, les soulignements seraient décalés : ligne de commande.
            if init.pointer("/result/capabilities/positionEncoding").and_then(Value::as_str) != Some("utf-32") {
                return None;
            }
            s.notify("initialized", json!({}));
            Some(s)
        }

        fn notify(&self, method: &str, params: Value) -> bool {
            write(&self.stdin, &json!({ "jsonrpc": "2.0", "method": method, "params": params }))
        }

        fn request(&self, method: &str, params: Value, timeout: std::time::Duration) -> Option<Value> {
            let id = self.next.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = channel();
            self.waiting.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
            if self.dead.load(Ordering::Relaxed) || !write(&self.stdin, &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })) {
                self.waiting.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                return None;
            }
            let out = rx.recv_timeout(timeout).ok();
            if out.is_none() {
                self.dead.store(true, Ordering::Relaxed);
            }
            out.filter(|m| m.get("error").is_none())
        }

        /// Arrêté, ou un changement sur le disque qu'il ne saurait pas suivre : à relancer.
        pub fn stale(&self) -> bool {
            self.dead.load(Ordering::Relaxed) || self.watch.lock().unwrap_or_else(|e| e.into_inner()).poll()
        }

        pub fn check(&self, path: &Path, text: String) -> Option<Value> {
            // Les fichiers changés depuis la dernière vérification, signalés d'abord.
            let changes = std::mem::take(&mut self.watch.lock().unwrap_or_else(|e| e.into_inner()).changes);
            if !changes.is_empty() {
                let list: Vec<Value> = changes.into_iter().map(|(p, kind)| json!({ "uri": crate::lsp::uri(&p), "type": kind })).collect();
                self.notify("workspace/didChangeWatchedFiles", json!({ "changes": list }));
            }
            let uri = crate::lsp::uri(path);
            // Ouvert le temps de la vérification, puis fermé : le serveur relit ensuite le disque
            // (le fichier peut changer hors de tenet).
            self.notify("textDocument/didOpen", json!({ "textDocument": { "uri": uri, "languageId": "python", "version": 1, "text": text } }));
            let out = self.request("textDocument/diagnostic", json!({ "textDocument": { "uri": uri } }), TIMEOUT);
            self.notify("textDocument/didClose", json!({ "textDocument": { "uri": uri } }));
            let items = out?.pointer("/result/items")?.as_array()?.clone();
            Some(to_gitlab(&items))
        }
    }

    /// Les dossiers du projet surveillés par inotify (sans lecture bloquante : les événements
    /// attendent dans le noyau et sont relevés avant chaque vérification).
    pub struct Watch {
        inotify: inotify::Inotify,
        dirs: HashMap<inotify::WatchDescriptor, PathBuf>,
        root: PathBuf,
        /// Les paquets du venv : tout changement relance le serveur.
        packages: HashSet<inotify::WatchDescriptor>,
        /// Fichiers Python changés : chemin → type LSP (1 créé, 2 modifié, 3 supprimé).
        pub changes: Vec<(PathBuf, u8)>,
        restart: bool,
    }

    const MASK: inotify::WatchMask = inotify::WatchMask::CLOSE_WRITE
        .union(inotify::WatchMask::CREATE)
        .union(inotify::WatchMask::DELETE)
        .union(inotify::WatchMask::MOVED_FROM)
        .union(inotify::WatchMask::MOVED_TO)
        .union(inotify::WatchMask::DELETE_SELF)
        .union(inotify::WatchMask::MOVE_SELF);

    /// Dossiers jamais importés : cachés (.git, .venv…), caches, dépendances JavaScript.
    pub fn skipped(name: &str) -> bool {
        name.starts_with('.') || matches!(name, "__pycache__" | "node_modules" | "target")
    }

    /// Deux événements d'un même fichier en un : créé puis écrit reste « créé » (un module inconnu
    /// du serveur, qu'un simple « modifié » ne lui ferait pas découvrir) ; supprimé puis recréé
    /// devient « modifié ».
    pub fn merge(before: Option<u8>, now: u8) -> u8 {
        match (before, now) {
            (Some(1), 2) => 1,
            (Some(3), 1) => 2,
            _ => now,
        }
    }

    fn python(name: &str) -> bool {
        name.ends_with(".py") || name.ends_with(".pyi")
    }

    impl Watch {
        pub fn new(root: &Path, venv: Option<&Path>) -> Option<Self> {
            let inotify = inotify::Inotify::init().ok()?;
            let mut w = Self { inotify, dirs: HashMap::new(), root: root.to_path_buf(), packages: HashSet::new(), changes: Vec::new(), restart: false };
            let mut stack = vec![root.to_path_buf()];
            while let Some(dir) = stack.pop() {
                if w.dirs.len() >= MAX_DIRS {
                    return None;
                }
                let wd = w.inotify.watches().add(&dir, MASK).ok()?;
                for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                    let name = e.file_name();
                    let name = name.to_string_lossy();
                    if e.file_type().is_ok_and(|t| t.is_dir()) && !skipped(&name) && !e.path().join("pyvenv.cfg").exists() {
                        stack.push(e.path());
                    }
                }
                w.dirs.insert(wd, dir);
            }
            // Les paquets installés : lib/python3.x/site-packages.
            if let Some(v) = venv {
                for e in std::fs::read_dir(v.join("lib")).into_iter().flatten().flatten() {
                    let sp = e.path().join("site-packages");
                    if sp.is_dir()
                        && let Ok(wd) = w.inotify.watches().add(&sp, MASK)
                    {
                        w.packages.insert(wd);
                    }
                }
            }
            Some(w)
        }

        /// Relève les événements arrivés ; vrai : le serveur est à relancer.
        pub fn poll(&mut self) -> bool {
            use inotify::EventMask as M;
            let mut buffer = [0u8; 16 * 1024];
            while !self.restart {
                let events = match self.inotify.read_events(&mut buffer) {
                    Ok(ev) => ev,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        self.restart = true;
                        break;
                    }
                };
                let mut any = false;
                for e in events {
                    any = true;
                    if e.mask == M::IGNORED {
                        continue;
                    }
                    if self.packages.contains(&e.wd) || e.mask.intersects(M::Q_OVERFLOW | M::DELETE_SELF | M::MOVE_SELF) {
                        self.restart = true;
                        continue;
                    }
                    let (Some(dir), Some(name)) = (self.dirs.get(&e.wd), e.name) else {
                        self.restart = true;
                        continue;
                    };
                    let name = name.to_string_lossy();
                    if e.mask.contains(M::ISDIR) {
                        // Un dossier créé, supprimé ou renommé : de nouveaux modules à découvrir.
                        if !skipped(&name) {
                            self.restart = true;
                        }
                        continue;
                    }
                    if *dir == self.root && CONFIG.contains(&name.as_ref()) {
                        self.restart = true;
                        continue;
                    }
                    if !python(&name) {
                        continue;
                    }
                    let kind = if e.mask.intersects(M::DELETE | M::MOVED_FROM) {
                        3
                    } else if e.mask.intersects(M::CREATE | M::MOVED_TO) {
                        1
                    } else {
                        2
                    };
                    let path = dir.join(name.as_ref());
                    let before = self.changes.iter().position(|(p, _)| *p == path).map(|i| self.changes.remove(i).1);
                    let kind = merge(before, kind);
                    self.changes.push((path, kind));
                }
                if !any {
                    break;
                }
            }
            self.restart
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsp_items_become_gitlab_like_ty_check() {
        let items = vec![
            json!({ "code": "unresolved-attribute", "severity": 1, "message": "Module `b` has no member `g`\n\ninfo: rule `unresolved-attribute` is enabled by default",
                    "range": { "start": { "line": 2, "character": 0 }, "end": { "line": 2, "character": 3 } } }),
            json!({ "code": "possibly-missing-attribute", "severity": 2, "message": "Attribute `y` may be missing on class `A`",
                    "range": { "start": { "line": 8, "character": 0 }, "end": { "line": 8, "character": 3 } } }),
            json!({ "code": "revealed-type", "severity": 3, "message": "Revealed type: `Literal[1]`", "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } } }),
            // Indications du serveur (code inaccessible) : absentes de la ligne de commande.
            json!({ "severity": 4, "message": "Code is unreachable", "tags": [1], "range": { "start": { "line": 5, "character": 4 }, "end": { "line": 6, "character": 0 } } }),
        ];
        let v = to_gitlab(&items);
        let list = v.as_array().unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0]["check_name"], "unresolved-attribute");
        assert_eq!(list[0]["description"], "unresolved-attribute: Module `b` has no member `g`");
        assert_eq!(list[0]["severity"], "major");
        assert_eq!(list[0]["location"]["positions"]["begin"], json!({ "line": 3, "column": 1 }));
        assert_eq!(list[0]["location"]["positions"]["end"], json!({ "line": 3, "column": 4 }));
        assert_eq!(list[1]["severity"], "minor");
        assert_eq!(list[2]["severity"], "info");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn events_of_one_file_merge() {
        assert_eq!(imp::merge(None, 2), 2);
        assert_eq!(imp::merge(Some(1), 2), 1);
        assert_eq!(imp::merge(Some(3), 1), 2);
        assert_eq!(imp::merge(Some(1), 3), 3);
        assert_eq!(imp::merge(Some(2), 3), 3);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn watch_reports_python_files_and_asks_restart_for_dirs_and_config() {
        let dir = std::env::temp_dir().join(format!("tenet-tyd-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pkg/__pycache__")).unwrap();
        std::fs::create_dir_all(dir.join(".venv")).unwrap();
        std::fs::write(dir.join(".venv/pyvenv.cfg"), "").unwrap();
        std::fs::write(dir.join("pkg/b.py"), "x = 1\n").unwrap();
        let mut w = imp::Watch::new(&dir, None).unwrap();
        assert!(!w.poll());
        std::fs::write(dir.join("pkg/b.py"), "x = 2\n").unwrap();
        std::fs::write(dir.join("pkg/c.py"), "").unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        // Cache de Python et venv : pas surveillés.
        std::fs::write(dir.join("pkg/__pycache__/b.cpython-313.pyc"), "").unwrap();
        std::fs::write(dir.join(".venv/x.py"), "").unwrap();
        std::fs::remove_file(dir.join("pkg/c.py")).unwrap();
        assert!(!w.poll());
        let changes = std::mem::take(&mut w.changes);
        assert_eq!(changes, vec![(dir.join("pkg/b.py"), 2), (dir.join("pkg/c.py"), 3)]);
        // Un nouveau dossier : relance.
        std::fs::create_dir(dir.join("pkg/sub")).unwrap();
        assert!(w.poll());
        let mut w = imp::Watch::new(&dir, None).unwrap();
        std::fs::write(dir.join("pyproject.toml"), "[tool.ty]\n").unwrap();
        assert!(w.poll());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Les fichiers changés hors de tenet (autre module modifié, module créé, paquet créé dans un
    /// nouveau dossier, configuration) : le serveur les voit comme `ty check`. Sans ty installé,
    /// rien à vérifier.
    #[cfg(target_os = "linux")]
    #[test]
    fn resident_follows_disk_changes_like_ty_check() {
        let dir = std::env::temp_dir().join(format!("tenet-tyd-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = crate::settings::Settings::default();
        let Some(exe) = crate::lint::find_tool("ty", &dir, &settings) else { return };
        let pool = Pool::default();
        let a = dir.join("a.py");
        std::fs::write(&a, "import b\nimport c\nimport pkg.d\nb.g()\nprint(c.X, pkg.d.Y)\n").unwrap();
        std::fs::write(dir.join("b.py"), "def f():\n    return 1\n").unwrap();
        let codes = |v: &Value| {
            let mut c: Vec<String> = v.as_array().unwrap().iter().map(|d| format!("{} {}", d["check_name"].as_str().unwrap(), d["location"]["positions"]["begin"]["line"])).collect();
            c.sort();
            c
        };
        let cli = || {
            let out = std::process::Command::new(&exe).current_dir(&dir).args(["check", "--output-format", "gitlab", "--no-progress"]).arg(&a).output().unwrap();
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        let check = |step: &str| {
            let r = pool.check(&exe, &dir, &a).expect("ty résident");
            assert_eq!(codes(&r), codes(&cli()), "{step}");
            codes(&r)
        };
        assert_eq!(check("départ").len(), 3);
        std::fs::write(dir.join("b.py"), "def f():\n    return 1\ndef g():\n    return 2\n").unwrap();
        assert_eq!(check("b modifié").len(), 2);
        std::fs::write(dir.join("c.py"), "X = 1\n").unwrap();
        assert_eq!(check("c créé").len(), 1);
        std::fs::create_dir_all(dir.join("pkg")).unwrap();
        std::fs::write(dir.join("pkg/__init__.py"), "").unwrap();
        std::fs::write(dir.join("pkg/d.py"), "Y = 1\n").unwrap();
        assert_eq!(check("paquet créé").len(), 0);
        std::fs::remove_file(dir.join("c.py")).unwrap();
        assert_eq!(check("c supprimé").len(), 1);
        // Configuration du projet : la règle des imports introuvables coupée.
        std::fs::write(dir.join("pyproject.toml"), "[tool.ty.rules]\nimport-not-found = \"ignore\"\n").unwrap();
        assert_eq!(check("configuration").len(), 0);
        assert_eq!(pool.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Temps de processeur (ms) des processus enfants vivants (le serveur ty) et des enfants finis.
    #[cfg(target_os = "linux")]
    fn children_cpu() -> f64 {
        // SAFETY: sysconf et getrusage n'écrivent que dans la structure, sur la pile.
        let tick = 1000.0 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        let me = std::process::id().to_string();
        let mut live = 0.0;
        for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { continue };
            let Some((_, rest)) = stat.rsplit_once(')') else { continue };
            let f: Vec<&str> = rest.split_whitespace().collect();
            if f.get(1) == Some(&me.as_str()) {
                live += (f[11].parse::<f64>().unwrap_or(0.0) + f[12].parse::<f64>().unwrap_or(0.0)) * tick;
            }
        }
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut ru) };
        live + (ru.ru_utime.tv_sec as f64 + ru.ru_stime.tv_sec as f64) * 1000.0 + (ru.ru_utime.tv_usec as f64 + ru.ru_stime.tv_usec as f64) / 1000.0
    }

    /// ty résident contre `ty check` : mêmes constats, temps et processeur par enregistrement.
    ///
    ///   TENET_BENCH_PY=<copie modifiable d'un projet> TENET_BENCH_PY_FILES=a.py,b/c.py \
    ///   cargo test --profile fast -p tenet-app bench_ty -- --ignored --nocapture
    ///
    /// Chaque fichier est modifié (une ligne ajoutée à la fin, cinq fois) puis remis tel quel.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn bench_ty_resident_vs_cli() {
        let root = PathBuf::from(std::env::var("TENET_BENCH_PY").expect("TENET_BENCH_PY"));
        let files = std::env::var("TENET_BENCH_PY_FILES").expect("TENET_BENCH_PY_FILES");
        let settings = crate::settings::Settings::default();
        let exe = crate::lint::find_tool("ty", &root, &settings).expect("ty");
        let pool = Pool::default();
        let cli = |path: &Path| {
            let (t, c) = (std::time::Instant::now(), children_cpu());
            let out = crate::lint::run_tool("ty", &exe, &root, path, None, "1G").unwrap();
            (out, t.elapsed().as_secs_f64() * 1000.0, children_cpu() - c)
        };
        let resident = |path: &Path| {
            let (t, c) = (std::time::Instant::now(), children_cpu());
            let Some(v) = pool.check(&exe, &root, path) else {
                return (Vec::new(), -1.0, 0.0);
            };
            let mut list = crate::lint::parse_ty_for_tests(&v);
            crate::pypolicy::apply(&mut list, &std::fs::read_to_string(path).unwrap_or_default(), crate::pypolicy::pyright_configured(path, &root));
            (list, t.elapsed().as_secs_f64() * 1000.0, children_cpu() - c)
        };
        let key = |l: &[crate::editor::Diagnostic]| {
            let mut v: Vec<String> = l.iter().map(|d| format!("{}:{}-{}:{} {:?} {}", d.line, d.col, d.end_line, d.end_col, d.severity, d.message)).collect();
            v.sort();
            v
        };
        for f in files.split(',') {
            let path = root.join(f);
            let original = std::fs::read(&path).unwrap();
            let (c0, cms, ccpu) = cli(&path);
            let (r0, rms, rcpu) = resident(&path);
            if rms < 0.0 {
                println!("{f} : pas en UTF-8, ty check seulement ({cms:.0} ms)");
                continue;
            }
            assert_eq!(key(&c0), key(&r0), "{f} : constats différents");
            println!("{f} : {} constats ; ty check {cms:.0} ms ({ccpu:.0} ms proc.) ; résident, premier {rms:.0} ms ({rcpu:.0} ms proc.)", c0.len());
            let (mut sum_c, mut sum_cc, mut sum_r, mut sum_rc) = (0.0, 0.0, 0.0, 0.0);
            for i in 0..5 {
                // Une modification qui change les constats : un nom inconnu de plus.
                std::fs::write(&path, [original.as_slice(), format!("\nbench_{i} = undefined_name_{i}\n").as_bytes()].concat()).unwrap();
                let (r, rms, rcpu) = resident(&path);
                let (c, cms, ccpu) = cli(&path);
                assert_eq!(key(&c), key(&r), "{f} : constats différents après la modification {i}");
                (sum_c, sum_cc, sum_r, sum_rc) = (sum_c + cms, sum_cc + ccpu, sum_r + rms, sum_rc + rcpu);
            }
            std::fs::write(&path, &original).unwrap();
            println!("  par enregistrement (moyenne de 5) : ty check {:.0} ms ({:.0} ms proc.) ; résident {:.0} ms ({:.0} ms proc.)", sum_c / 5.0, sum_cc / 5.0, sum_r / 5.0, sum_rc / 5.0);
        }
        assert_eq!(pool.len(), 1);
    }
}
