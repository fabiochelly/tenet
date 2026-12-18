//! Analyse PHP de Mago gardée en mémoire pour un projet.
//!
//! Lancement : `tenet-mago <racine> [--ignore code,…] [--exclude dossier]… [--php 8.4]`. Les fichiers ignorés par git
//! sont exclus d'office. Le projet entier (avec `vendor/`) est chargé
//! une fois, puis chaque fichier modifié n'est réanalysé qu'avec ce qui en dépend.
//!
//! Entrée, une ligne JSON par message :
//! - `{"path": "/abs/x.php", "text": "…"}` : contenu d'un éditeur, même non enregistré ;
//! - `{"path": "/abs/x.php"}` : relire le fichier sur le disque ;
//! - `{"delete": "/abs/x.php"}`.
//!
//! Sortie, une ligne JSON par message :
//! - `{"ready": fichiers, "ms": durée}` après la première analyse, avant ses constats ;
//! - `{"path": "/abs/x.php", "issues": [{level, code, message, notes, help, line, col, end_line, end_col}]}`
//!   (lignes depuis 0, colonnes en caractères), pour chaque
//!   fichier dont les constats ont changé (tous ceux qui en ont, au départ) ;
//! - `{"done": ms}` après chaque réanalyse ;
//! - `{"error": "…"}`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Instant;

use mago_database::file::{File, FileId, FileType};
use mago_analyzer::plugin::{HookResult, IssueFilterDecision, IssueFilterHook, Provider, ProviderMeta};
use mago_database::DatabaseReader;
use mago_orchestrator::config::OrchestratorConfiguration;
use mago_orchestrator::service::incremental_analysis::IncrementalAnalysisService;
use mago_orchestrator::Orchestrator;
use mago_php_version::PHPVersion;
use mago_prelude::Prelude;
use mago_reporting::{Issue, Level};
use serde_json::{json, Value};

/// jemalloc sous Linux : sur Laravel (3 222 fichiers), la première analyse et les réanalyses prennent
/// 5 à 10 % de processeur de moins qu'avec le malloc de glibc, et la mémoire libérée par les fils
/// d'analyse est rendue au fil de l'eau (glibc la gardait : ~150 Mo de plus au repos).
#[cfg(target_os = "linux")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

/// Rend au système, une fois, ce que la première analyse a libéré (arbres syntaxiques, résultats
/// intermédiaires) : sans cela, jemalloc ne le rend qu'au fil des allocations suivantes, donc jamais
/// si aucun fichier ne change. Pas après chaque réanalyse : la suivante devrait de nouveau obtenir
/// ces pages du système (défauts de page, temps de réponse).
fn release_after_first_analysis() {
    #[cfg(target_os = "linux")]
    {
        let ctl = |name: &std::ffi::CStr| {
            // SAFETY: commandes de jemalloc sans argument ni résultat (pointeurs nuls, longueur 0).
            unsafe { tikv_jemalloc_sys::mallctl(name.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) };
        };
        // Les petits blocs gardés en réserve par chaque fil d'analyse retournent à leur zone…
        rayon::broadcast(|_| ctl(c"thread.tcache.flush"));
        ctl(c"thread.tcache.flush");
        // … puis les pages libres de toutes les zones (4096 : MALLCTL_ARENAS_ALL) sont rendues.
        ctl(c"arena.4096.purge");
    }
}

/// Constats que tenet n'affiche pas (codes passés par `--ignore`, notes et aides) : Mago les écarte
/// dès l'analyse de chaque fichier, au lieu de les garder en mémoire jusqu'à la prochaine. Sur
/// Laravel, 75 000 des 104 000 constats (surtout `mixed-*`), ~30 Mo. Le rapport trie de même ce qui
/// lui parvient : les constats de structure (héritage, déclarations) ne passent pas par ce filtre.
/// (Un filtre fait compter Mago comme « avec greffon » : il garde les types des expressions de
/// chaque fichier le temps de son analyse et ne raccourcit plus les boucles par convergence ;
/// mesuré sans effet sur les constats ni sur le temps.)
struct Hidden(Arc<HashSet<String>>);

impl Hidden {
    fn hides(&self, i: &Issue) -> bool {
        matches!(i.level, Level::Note | Level::Help) || i.code.as_deref().is_some_and(|c| self.0.contains(c))
    }
}

impl Provider for Hidden {
    fn meta() -> &'static ProviderMeta {
        static META: ProviderMeta = ProviderMeta::new("tenet-hidden", "Tenet", "Constats masqués par Tenet");
        &META
    }
}

impl IssueFilterHook for Hidden {
    fn filter_issue(&self, _: &File, issue: &Issue) -> HookResult<IssueFilterDecision> {
        Ok(if self.hides(issue) { IssueFilterDecision::Remove } else { IssueFilterDecision::Keep })
    }
}

static PRELUDE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/prelude.bin"));

fn prelude() -> Prelude {
    let (size, packed) = PRELUDE.split_at(size_of::<usize>());
    let size = usize::from_le_bytes(size.try_into().unwrap());
    let bytes = zstd::bulk::decompress(packed, size).expect("prélude Mago");
    Prelude::decode(&bytes).expect("prélude Mago")
}

fn send(v: Value) {
    send_raw(&v.to_string());
}

fn send_raw(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Un constat converti, prêt à envoyer : son fichier, sa position (ligne, colonne) pour le tri, son texte JSON.
struct Ready {
    file: FileId,
    at: (Option<u64>, Option<u64>),
    json: Box<str>,
}

enum Msg {
    Text(PathBuf, Option<String>),
    Delete(PathBuf),
}

fn level(l: Level) -> &'static str {
    match l {
        Level::Error => "error",
        Level::Warning => "warning",
        Level::Note | Level::Help => "info",
    }
}

/// Ligne (depuis 0) et colonne en caractères d'un décalage en octets.
fn line_col(f: &File, offset: u32) -> (u32, u32) {
    let offset = offset.min(f.size);
    let line = f.line_number(offset);
    let start = f.lines[line as usize] as usize;
    let col = String::from_utf8_lossy(&f.contents[start..offset as usize]).chars().count() as u32;
    (line, col)
}

fn issue_json(db: &mago_database::ReadDatabase, i: &Issue) -> Option<(FileId, Value)> {
    let a = i.annotations.iter().find(|a| a.is_primary()).or(i.annotations.first())?;
    let s = a.span;
    let f = db.get_ref(&s.file_id).ok()?;
    let (line, col) = line_col(f, s.start.offset);
    let (end_line, end_col) = line_col(f, s.end.offset.max(s.start.offset + 1));
    // Les autres annotations : d'où vient la valeur, la déclaration en cause… (étapes du constat).
    let related: Vec<Value> = i
        .annotations
        .iter()
        .filter(|o| !std::ptr::eq(*o, a) && o.span != s)
        .filter_map(|o| {
            let of = db.get_ref(&o.span.file_id).ok()?;
            let (line, col) = line_col(of, o.span.start.offset);
            let (end_line, end_col) = line_col(of, o.span.end.offset.max(o.span.start.offset + 1));
            let path = (o.span.file_id != s.file_id).then(|| of.path.clone()).flatten();
            Some(json!({"path": path, "line": line, "col": col, "end_line": end_line, "end_col": end_col, "label": o.message.as_deref().unwrap_or("")}))
        })
        .take(8)
        .collect();
    Some((
        s.file_id,
        json!({
            "level": level(i.level),
            "code": i.code,
            "message": i.message,
            "notes": i.notes,
            "help": i.help,
            "line": line, "col": col, "end_line": end_line, "end_col": end_col,
            "related": related,
        }),
    ))
}

/// Dossiers et fichiers ignorés par git (journaux, caches, copies locales), chemins relatifs à la racine.
fn git_ignored(root: &Path) -> Vec<String> {
    let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "--no-empty-directory"])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        // Un fichier PHP ignoré seul (secrets.php, config.local.php) est chargé par le code : ses
        // constantes et fonctions existent. Seuls les dossiers ignorés (copies, caches) sont écartés.
        .filter(|l| l.ends_with('/') || !l.ends_with(".php"))
        .map(|l| l.trim_end_matches('/'))
        // vendor/ est souvent ignoré par git, mais ses symboles servent à l'analyse.
        .filter(|l| !l.is_empty() && *l != "vendor" && !l.starts_with("vendor/"))
        .map(str::to_owned)
        .collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(root) = args.next() else {
        eprintln!("usage : tenet-mago <racine> [--ignore codes,…] [--exclude dossier]…");
        std::process::exit(2);
    };
    let canonical = std::fs::canonicalize(&root).unwrap_or_else(|_| PathBuf::from(&root));
    // Windows : « C:\… » comme Tenet, pas « \\?\C:\… ».
    let canonical = match canonical.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => canonical,
    };
    let root: &'static Path = Box::leak(canonical.into_boxed_path());
    let mut ignored: HashSet<String> = HashSet::new();
    let mut php = PHPVersion::LATEST;
    let mut excludes: Vec<String> = ["node_modules", ".git", ".venv", ".tenet"].map(String::from).to_vec();
    while let Some(a) = args.next() {
        let v = args.next().unwrap_or_default();
        match a.as_str() {
            "--ignore" => ignored.extend(v.split(',').filter(|s| !s.is_empty()).map(str::to_owned)),
            "--exclude" => excludes.push(v),
            "--php" => php = v.parse().unwrap_or(php),
            _ => {}
        }
    }
    excludes.extend(git_ignored(root));
    let excludes: Vec<&'static str> = excludes.into_iter().map(|e| &*Box::leak(e.into_boxed_str())).collect();

    // Lecture de l'entrée sur un fil à part : les messages arrivés pendant une analyse sont regroupés.
    let (tx, rx) = mpsc::channel::<Msg>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let msg = if let Some(p) = v["delete"].as_str() {
                Msg::Delete(PathBuf::from(p))
            } else if let Some(p) = v["path"].as_str() {
                Msg::Text(PathBuf::from(p), v["text"].as_str().map(str::to_owned))
            } else {
                continue;
            };
            if tx.send(msg).is_err() {
                break;
            }
        }
        // tenet fermé : on s'arrête.
        std::process::exit(0);
    });

    let started = Instant::now();
    let mut settings = mago_analyzer::settings::Settings::new(php);
    settings.find_unused_definitions = false;
    settings.find_unused_parameters = false;
    settings.find_unused_expressions = false;
    settings.use_colors = false;
    let config = OrchestratorConfiguration {
        php_version: php,
        paths: vec![root.to_string_lossy().into_owned()],
        includes: vec!["vendor".into()],
        patches: vec![],
        excludes,
        extensions: vec!["php"],
        glob: Default::default(),
        parser_settings: Default::default(),
        analyzer_settings: settings.clone(),
        linter_settings: Default::default(),
        guard_settings: Default::default(),
        formatter_settings: Default::default(),
        disable_default_analyzer_plugins: false,
        analyzer_plugins: vec![],
        use_progress_bars: false,
        use_colors: false,
    };
    let orchestrator = Orchestrator::new(config);
    let Prelude { database: prelude_db, metadata, symbol_references } = prelude();
    let mut db = match orchestrator.load_database(root, true, Some(prelude_db), None) {
        Ok(db) => db,
        Err(e) => {
            send(json!({"error": e.to_string()}));
            std::process::exit(1);
        }
    };
    if std::env::var_os("TENET_MAGO_DEBUG").is_some() {
        for f in db.files().filter(|f| f.file_type == FileType::Host).take(3) {
            eprintln!("{:?} {:?}", String::from_utf8_lossy(&f.name), f.path);
        }
    }
    // Le service de l'orchestrateur, avec en plus le filtre des constats masqués (voir `Hidden`).
    let mut registry = mago_analyzer::plugin::create_registry_with_plugins(&[], false);
    let hidden = Hidden(Arc::new(ignored));
    registry.register_issue_filter_hook(Hidden(Arc::clone(&hidden.0)));
    let mut service = IncrementalAnalysisService::new(db.read_only(), metadata, symbol_references, settings, Default::default(), Arc::new(registry));

    // Les constats sont rangés par Mago en groupes partagés (par fichier, analyse ou structure) : un groupe
    // inchangé garde le même pointeur, seuls les groupes neufs sont convertis. Chaque constat est gardé
    // déjà écrit en JSON (une chaîne, pas un arbre `Value` : bien plus petit pour des dizaines de milliers).
    let mut groups: HashMap<(Option<FileId>, bool), (usize, Vec<Ready>)> = HashMap::new();
    // Constats déjà envoyés, par fichier : seuls les changements repartent. Seule leur empreinte est
    // gardée (xxh3 sur 128 bits du texte envoyé), avec le chemin pour annoncer un fichier supprimé.
    let mut sent: HashMap<FileId, (PathBuf, u128)> = HashMap::new();
    let mut report = |db: &mago_database::ReadDatabase, service: &IncrementalAnalysisService| {
        let mut touched: HashSet<FileId> = HashSet::new();
        let mut alive: HashSet<(Option<FileId>, bool)> = HashSet::new();
        for (owner, codebase, issues) in service.shared_issue_collections() {
            let key = (owner, codebase);
            alive.insert(key);
            let ptr = Arc::as_ptr(issues) as usize;
            if groups.get(&key).is_some_and(|(p, _)| *p == ptr) {
                continue;
            }
            let list: Vec<Ready> = issues
                .iter()
                .filter(|i| !hidden.hides(i))
                .filter_map(|i| issue_json(db, i))
                .map(|(file, v)| Ready { file, at: (v["line"].as_u64(), v["col"].as_u64()), json: v.to_string().into_boxed_str() })
                .collect();
            if let Some((_, old)) = groups.get(&key) {
                touched.extend(old.iter().map(|r| r.file));
            }
            touched.extend(list.iter().map(|r| r.file));
            groups.insert(key, (ptr, list));
        }
        groups.retain(|k, (_, old)| {
            let keep = alive.contains(k);
            if !keep {
                touched.extend(old.iter().map(|r| r.file));
            }
            keep
        });
        if touched.is_empty() {
            return;
        }
        let mut now: HashMap<FileId, Vec<&Ready>> = HashMap::new();
        for (_, list) in groups.values() {
            for r in list {
                if touched.contains(&r.file) {
                    now.entry(r.file).or_default().push(r);
                }
            }
        }
        for id in touched {
            let mut new = now.remove(&id).unwrap_or_default();
            new.sort_by_key(|r| r.at);
            let issues = new.iter().map(|r| &*r.json).collect::<Vec<_>>().join(",");
            let print = xxhash_rust::xxh3::xxh3_128(issues.as_bytes());
            if sent.get(&id).map_or(new.is_empty(), |(_, old)| *old == print) {
                continue;
            }
            // Un fichier supprimé n'est plus dans la base : son chemin vient des envois précédents.
            let path = match db.get_ref(&id) {
                Ok(f) if f.file_type == FileType::Host => f.path.clone(),
                Ok(_) => None,
                Err(_) => sent.get(&id).map(|(p, _)| p.clone()),
            };
            let Some(path) = path else { continue };
            // Mêmes octets que `json!({"path": …, "issues": […]})` (serde_json garde l'ordre des clés).
            send_raw(&format!("{{\"path\":{},\"issues\":[{issues}]}}", Value::from(path.to_string_lossy())));
            if new.is_empty() {
                sent.remove(&id);
            } else {
                sent.insert(id, (path, print));
            }
        }
    };

    match service.analyze_without_collecting() {
        Ok(()) => {
            let read = db.read_only();
            let n = read.files_with_type(FileType::Host).count();
            // « ready » d'abord : tenet efface alors les anciens résultats, puis reçoit les nouveaux.
            send(json!({"ready": n, "ms": started.elapsed().as_millis() as u64}));
            report(&read, &service);
            release_after_first_analysis();
        }
        Err(e) => {
            send(json!({"error": e.to_string()}));
            std::process::exit(1);
        }
    }

    // Fichiers dont le texte vient d'un éditeur : le disque ne fait plus foi pour eux.
    let mut edited: HashSet<PathBuf> = HashSet::new();
    let mut stamps: HashMap<PathBuf, std::time::SystemTime> = HashMap::new();
    let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    for f in db.read_only().files_with_type(FileType::Host) {
        if let Some(p) = &f.path
            && let Some(t) = stamp(p)
        {
            stamps.insert(p.clone(), t);
        }
    }
    loop {
        let received = rx.recv_timeout(std::time::Duration::from_secs(2));
        // Relecture du disque sur minuterie : rien à répondre si rien n'a changé.
        let timer = received.is_err();
        let first = match received {
            Ok(m) => vec![m],
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            // Calme : les fichiers changés hors de tenet (git, autre éditeur) sont relus.
            Err(mpsc::RecvTimeoutError::Timeout) => stamps
                .iter_mut()
                .filter(|(p, _)| !edited.contains(*p))
                .filter_map(|(p, t)| match stamp(p) {
                    Some(now) if now != *t => {
                        *t = now;
                        Some(Msg::Text(p.clone(), None))
                    }
                    Some(_) => None,
                    None => Some(Msg::Delete(p.clone())),
                })
                .collect(),
        };
        if first.is_empty() {
            continue;
        }
        let t = Instant::now();
        let mut changed = Vec::new();
        for msg in first.into_iter().chain(rx.try_iter()) {
            match msg {
                Msg::Text(path, text) => {
                    if text.is_some() {
                        edited.insert(path.clone());
                    } else {
                        edited.remove(&path);
                        if let Some(t) = stamp(&path) {
                            stamps.insert(path.clone(), t);
                        }
                    }
                    let contents = match text {
                        Some(t) => t.into_bytes(),
                        None => match std::fs::read(&path) {
                            Ok(b) => b,
                            Err(_) => continue,
                        },
                    };
                    let id = match db.get_by_path(&path) {
                        Ok(f) => {
                            if f.contents.as_ref() == contents.as_slice() {
                                continue;
                            }
                            db.update(f.id, Cow::Owned(contents));
                            f.id
                        }
                        Err(_) => {
                            let Ok(rel) = path.strip_prefix(root) else { continue };
                            let name = rel.as_os_str().as_encoded_bytes().to_owned();
                            db.add(File::new(Cow::Owned(name), FileType::Host, Some(path.clone()), Cow::Owned(contents)))
                        }
                    };
                    changed.push(id);
                }
                Msg::Delete(path) => {
                    stamps.remove(&path);
                    edited.remove(&path);
                    if let Ok(f) = db.get_by_path(&path) {
                        db.delete(f.id);
                        changed.push(f.id);
                    }
                }
            }
        }
        if changed.is_empty() {
            if !timer {
                send(json!({"done": 0, "analysis": 0}));
            }
            continue;
        }
        let read = db.read_only();
        service.update_database(db.read_only());
        let analysis = service.analyze_incremental_without_collecting(Some(&changed));
        let analysed = t.elapsed().as_millis() as u64;
        match analysis {
            Ok(()) => report(&read, &service),
            Err(e) => send(json!({"error": e.to_string()})),
        }
        send(json!({"done": t.elapsed().as_millis() as u64, "analysis": analysed}));
    }
}
