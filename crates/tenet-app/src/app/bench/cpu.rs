//! Le processeur (la batterie) d'un projet ouvert comme chez l'utilisateur : le lancement
//! standard (caches présents), le repos, la frappe puis l'enregistrement ; par phase, le temps de
//! processeur de chaque fil (/proc/self/task), celui des enfants (Mago résident…) et le nombre
//! d'images dessinées, avec qui les a demandées.
//!
//!   TENET_BENCH_PROJECT=<projet> TENET_BENCH_ENV=<dossier gardé> PATH=<dossier de tenet-mago>:$PATH \
//!   cargo test --profile fast -p tenet-app bench_cpu -- --ignored --nocapture --test-threads=1
//!
//! Le projet est copié une fois dans TENET_BENCH_ENV (dates gardées, dépôt git créé s'il n'en a
//! pas) : le banc y écrit, jamais dans l'original. Les caches (index, inspections, références)
//! restent d'un passage à l'autre : le premier les écrit, les suivants sont des lancements
//! standard. Le fichier modifié par la frappe est remis tel quel (contenu et date) au début de
//! chaque passage. TENET_BENCH_IDLE=s : la durée du repos (20 s par défaut).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{Key, Modifiers};

use super::Harness;
use crate::commands::Cmd;

/// Le temps de processeur de chaque fil vivant : tid → (nom, ms). Lu dans `schedstat` (à la
/// nanoseconde ; `stat` compte en tops de 10 ms, et un fil de quelques ms y vaut 0).
fn threads() -> HashMap<u32, (String, f64)> {
    let mut out = HashMap::new();
    for e in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
        let Ok(tid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(sched) = std::fs::read_to_string(e.path().join("schedstat")) else { continue };
        let Some(ns) = sched.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) else { continue };
        let name = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default().trim().to_string();
        out.insert(tid, (name, ns / 1e6));
    }
    out
}

/// Le temps de processeur des descendants vivants (et de leurs enfants finis) : pid → (nom, ms).
fn children() -> HashMap<u32, (String, f64)> {
    // SAFETY: idem.
    let tick = 1000.0 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    let mut all: Vec<(u32, u32, String, f64)> = Vec::new();
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { continue };
        let Some((head, rest)) = stat.rsplit_once(')') else { continue };
        let name = head.split_once('(').map_or("", |x| x.1).to_string();
        let f: Vec<&str> = rest.split_whitespace().collect();
        let field = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) * tick;
        let ppid = f.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
        all.push((pid, ppid, name, field(11) + field(12) + field(13) + field(14)));
    }
    let mut mine = vec![std::process::id()];
    let mut out = HashMap::new();
    while let Some(p) = mine.pop() {
        for (pid, ppid, name, ms) in &all {
            if *ppid == p && !out.contains_key(pid) {
                out.insert(*pid, (name.clone(), *ms));
                mine.push(*pid);
            }
        }
    }
    out
}

/// Un relevé : fils, enfants, temps de processeur des enfants finis (RUSAGE_CHILDREN).
struct Snap {
    at: Instant,
    threads: HashMap<u32, (String, f64)>,
    children: HashMap<u32, (String, f64)>,
    reaped: f64,
    /// Le processus entier, fils finis compris.
    total: f64,
    frames: usize,
    /// Les instructions du fil de l'interface depuis le début, en millions (compteurs du
    /// processeur : stables sur une machine chargée, contrairement aux temps).
    ui_instr: f64,
}

fn rusage_ms(who: libc::c_int) -> f64 {
    // SAFETY: getrusage écrit dans la structure, sur la pile.
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(who, &mut r) };
    let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
    tv(r.ru_utime) + tv(r.ru_stime)
}

/// Chaque fil vu depuis le début, avec son dernier temps relevé : un relevé toutes les 3 ms
/// garde la trace des fils de courte vie (vérification d'un fichier, signatures…), sans quoi
/// leur temps n'aurait pas de nom. Le fil de l'interface (celui du banc) est nommé « interface »,
/// les fils sans nom qu'il lance héritent du nom du banc : « fil sans nom ».
static SEEN: std::sync::Mutex<Option<HashMap<u32, (String, f64)>>> = std::sync::Mutex::new(None);
const SAMPLER: &str = "banc-releve";

fn merge_seen() -> HashMap<u32, (String, f64)> {
    let ui = UI_TID.load(std::sync::atomic::Ordering::Relaxed);
    let now = threads();
    let mut g = SEEN.lock().unwrap();
    let seen = g.get_or_insert_with(HashMap::new);
    for (tid, (name, ms)) in now {
        let name = if tid == ui {
            "interface".to_string()
        } else if name.starts_with("app::bench") {
            "fil sans nom".to_string()
        } else {
            name
        };
        seen.insert(tid, (name, ms));
    }
    seen.clone()
}

static UI_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn start_sampler() {
    // SAFETY: gettid n'a pas d'effet de bord.
    UI_TID.store(unsafe { libc::gettid() } as u32, std::sync::atomic::Ordering::Relaxed);
    std::thread::Builder::new()
        .name(SAMPLER.into())
        .spawn(|| {
            loop {
                merge_seen();
                std::thread::sleep(Duration::from_millis(3));
            }
        })
        .unwrap();
}

fn snap(h: &Harness) -> Snap {
    Snap { at: Instant::now(), threads: merge_seen(), children: children(), reaped: rusage_ms(libc::RUSAGE_CHILDREN), total: rusage_ms(libc::RUSAGE_SELF), frames: h.report.frames.len(), ui_instr: h.report.instr.iter().sum() }
}

/// Ce qui s'est passé entre deux relevés : une ligne par phase, le détail par fil (groupé par
/// nom, chiffres finaux retirés).
fn delta(label: &str, a: &Snap, b: &Snap) -> String {
    let mut by: HashMap<String, f64> = HashMap::new();
    let mut live = 0.0;
    for (tid, (name, ms)) in &b.threads {
        let d = ms - a.threads.get(tid).map_or(0.0, |x| x.1);
        live += d;
        *by.entry(name.trim_end_matches(char::is_numeric).to_string()).or_default() += d;
    }
    // Le relevé lui-même n'est pas compté.
    let own = by.remove(SAMPLER).unwrap_or(0.0);
    let total = b.total - a.total - own;
    live -= own;
    // Les fils finis entre deux relevés (moins de 3 ms de vie).
    *by.entry("(fils non vus)".into()).or_default() += total - live;
    let mut kids: HashMap<String, f64> = HashMap::new();
    let mut kids_total = b.reaped - a.reaped;
    for (pid, (name, ms)) in &b.children {
        let d = ms - a.children.get(pid).map_or(0.0, |x| x.1);
        kids_total += d;
        *kids.entry(name.clone()).or_default() += d;
    }
    let secs = b.at.duration_since(a.at).as_secs_f64();
    let mut by: Vec<_> = by.into_iter().filter(|x| x.1 >= 1.0).collect();
    by.sort_by(|x, y| y.1.total_cmp(&x.1));
    let mut kids: Vec<_> = kids.into_iter().filter(|x| x.1 >= 1.0).collect();
    kids.sort_by(|x, y| y.1.total_cmp(&x.1));
    format!(
        "== {label} : {secs:.1} s · tenet {total:.0} ms ({:.1} %) · enfants {kids_total:.0} ms · images {} · interface {:.0} M instr.\n   fils : {}\n   enfants : {}",
        total / secs / 10.0,
        b.frames - a.frames,
        b.ui_instr - a.ui_instr,
        by.iter().map(|(n, ms)| format!("{n} {ms:.0}")).collect::<Vec<_>>().join(", "),
        kids.iter().map(|(n, ms)| format!("{n} {ms:.0}")).collect::<Vec<_>>().join(", "),
    )
}

/// Le projet copié dans le dossier du banc (une fois), avec un dépôt git.
fn project_copy(src: &Path, env: &Path) -> PathBuf {
    let dst = env.join("projet");
    if !dst.is_dir() {
        let ok = std::process::Command::new("cp").arg("-a").arg(src).arg(&dst).status().is_ok_and(|s| s.success());
        assert!(ok, "copie du projet");
        if !dst.join(".git").exists() {
            let git = |args: &[&str]| std::process::Command::new("git").args(args).current_dir(&dst).output();
            let _ = git(&["init", "-q"]);
            let _ = git(&["add", "-A"]);
            let _ = git(&["-c", "user.name=banc", "-c", "user.email=banc@localhost", "commit", "-qm", "banc"]);
        }
    }
    dst
}

fn files_to_open(root: &Path) -> Vec<PathBuf> {
    let mut php: Vec<(u64, PathBuf)> = std::fs::read_dir(root.join("classes"))
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "php")).filter_map(|p| Some((p.metadata().ok()?.len(), p))).collect())
        .unwrap_or_default();
    php.sort_by(|a, b| b.0.cmp(&a.0));
    php.into_iter().take(6).map(|p| p.1).collect()
}

#[test]
#[ignore]
fn bench_cpu() {
    let Some(src) = std::env::var_os("TENET_BENCH_PROJECT").map(PathBuf::from) else { return };
    let Some(env) = std::env::var_os("TENET_BENCH_ENV").map(PathBuf::from) else { return };
    let _ = std::fs::create_dir_all(&env);
    let env = env.canonicalize().unwrap();
    super::isolate(&env);
    // SAFETY : au début du test, seul, avant tout fil de l'application.
    unsafe { std::env::set_var("TENET_BENCH_DISK", "1") };
    let root = project_copy(&src.canonicalize().unwrap(), &env);
    let files = files_to_open(&root);
    let typed = files.first().cloned().expect("un fichier PHP dans classes/");
    // Le fichier modifié par le passage précédent, remis comme dans l'original.
    let orig = src.join(typed.strip_prefix(&root).unwrap());
    let _ = std::process::Command::new("cp").arg("-a").arg(&orig).arg(&typed).status();
    let idle: u64 = std::env::var("TENET_BENCH_IDLE").ok().and_then(|v| v.parse().ok()).unwrap_or(20);

    let session = crate::settings::ProjectSession {
        files: files.iter().map(|p| crate::settings::FileSession { path: p.clone(), cursor: 0, scroll: 0.0, folds: Vec::new(), soft_wrap: None }).collect(),
        active: files.first().cloned(),
        expanded: ["assets", "classes", "layout"].iter().map(|d| root.join(d)).collect(),
        main: Some("php".into()),
        ..Default::default()
    };
    let mut state = crate::settings::State::default();
    state.recent_projects = vec![root.clone()];
    state.sessions.insert(root.clone(), session);

    let mut lines = Vec::new();
    start_sampler();
    let s0 = Snap { at: Instant::now(), threads: merge_seen(), children: HashMap::new(), reaped: rusage_ms(libc::RUSAGE_CHILDREN), total: rusage_ms(libc::RUSAGE_SELF), frames: 0, ui_instr: 0.0 };
    let mut h = Harness::with_state(&root, None, state);
    h.app.show_tree = true;
    // Le lancement : jusqu'à l'index prêt, les inspections du projet finies et les compteurs
    // d'usages de l'onglet actif, puis 3 s de calme ; les images seulement quand l'application
    // en demande (la vraie boucle d'événements), relevé tous les 100 ms.
    h.act("lancement");
    let keep = h.report.notes.len();
    let until = Instant::now() + Duration::from_secs(120);
    let mut done_at = None;
    while Instant::now() < until {
        h.idle(Duration::from_millis(100));
        let ptr = h.app.indexer.current().map(|i| std::sync::Arc::as_ptr(&i) as usize);
        let done = h.app.indexer.current().is_some() && !h.app.indexer.is_busy() && h.app.inspector.project_done() && h.app.editor().is_some_and(|t| t.nav.counts_job.is_none() && Some(t.nav.counts.0) == ptr);
        if done && done_at.is_none() {
            done_at = Some(s0.at.elapsed());
        }
        if done_at.is_some_and(|d| s0.at.elapsed() > d + Duration::from_secs(3)) {
            break;
        }
    }
    h.report.notes.truncate(keep);
    let s1 = snap(&h);
    lines.push(format!("{} (tout prêt à {:.0} ms)", delta("lancement", &s0, &s1), done_at.map_or(f64::NAN, |d| d.as_secs_f64() * 1000.0)));

    // Le repos : seulement les images que l'application demande.
    h.act("repos");
    h.idle(Duration::from_secs(idle));
    let s2 = snap(&h);
    lines.push(delta("repos", &s1, &s2));

    // La frappe : une ligne tapée dans l'onglet actif, une touche toutes les 120 ms (entre deux,
    // les images que l'application demande), puis le repos (analyses relancées après la frappe).
    h.act("frappe");
    // Dans le corps de la première méthode (une instruction ajoutée, aucune déclaration ne
    // change) : après la première ligne qui finit par « ; » sous le premier « function ».
    let p = h.editor_point();
    h.click(p);
    if let Some(t) = h.app.editor() {
        let n = t.doc.len_lines();
        let f = (0..n).find(|&l| t.doc.line_text(l).contains("function ")).unwrap_or(0);
        let l = (f..n).find(|&l| t.doc.line_text(l).trim_end().ends_with(';')).unwrap_or(f);
        let end = t.doc.line_text(l).trim_end_matches(['\n', '\r']).chars().count();
        let at = t.doc.pos(l, end);
        t.doc.set_cursor(at, false);
    }
    h.key(Key::Enter, Modifiers::NONE);
    let keep = h.report.notes.len();
    for c in "$total = $this->compute($client, 42);".chars() {
        h.text(&c.to_string());
        h.idle(Duration::from_millis(120));
    }
    // Les réveils des 39 attentes, additionnés par demandeur.
    let mut wakes: HashMap<String, usize> = HashMap::new();
    for n in h.report.notes.drain(keep..) {
        if let Some((k, who)) = n.trim().strip_prefix("réveil × ").and_then(|r| r.split_once(" : ")) {
            *wakes.entry(who.to_string()).or_default() += k.parse::<usize>().unwrap_or(0);
        }
    }
    let mut wakes: Vec<_> = wakes.into_iter().collect();
    wakes.sort_by(|a, b| b.1.cmp(&a.1));
    h.report.notes.push("pendant la frappe (39 attentes de 120 ms, réveils additionnés) :".into());
    for (who, n) in wakes.into_iter().take(16) {
        h.report.notes.push(format!("   réveil × {n} : {who}"));
    }
    if let Some(t) = h.app.editor() {
        let l = (0..t.doc.len_lines()).find(|&l| t.doc.line_text(l).contains("$total = ")).unwrap_or(usize::MAX);
        h.report.notes.push(format!("ligne tapée : {}", l.wrapping_add(1)));
    }
    let s3 = snap(&h);
    lines.push(delta("frappe (39 touches)", &s2, &s3));
    h.act("après la frappe");
    h.idle(Duration::from_secs(10));
    let s4 = snap(&h);
    lines.push(delta("après la frappe", &s3, &s4));

    // L'enregistrement, puis le repos.
    h.act("enregistrement");
    h.cmd(Cmd::Save);
    h.idle(Duration::from_secs(10));
    let s5 = snap(&h);
    lines.push(delta("enregistrement + 10 s", &s4, &s5));

    // Le fichier rendu tel qu'il était.
    let _ = std::process::Command::new("cp").arg("-a").arg(&orig).arg(&typed).status();
    let notes: Vec<String> = h.report.notes.clone();
    println!("\n{}\n{}", lines.join("\n"), notes.join("\n"));
    if let Ok(f) = std::env::var("TENET_BENCH_OUT") {
        let _ = std::fs::write(f, format!("{}\n{}", lines.join("\n"), notes.join("\n")));
    }
}
