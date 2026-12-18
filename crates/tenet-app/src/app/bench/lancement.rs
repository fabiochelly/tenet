//! Relevé du lancement standard : la mémoire et le processeur dans le temps, de l'ouverture du
//! projet (index repris du cache disque, résultats des inspections et des références gardés)
//! au repos.
//!
//!   TENET_BENCH_MEM=1 TENET_BENCH_PROJECT=<projet> TENET_BENCH_ENV=<dossier gardé> \
//!   TENET_BENCH_OPEN=<fichier du projet> cargo test --profile fast -p tenet-app \
//!     bench_lancement -- --ignored --nocapture --test-threads=1
//!
//! Le projet est ouvert tel quel (pas de copie : les dates des fichiers restent celles que le
//! cache a vues) ; TENET_BENCH_ENV tient l'état (caches de l'index, des inspections et des
//! références) d'un lancement à l'autre du même exécutable d'essai : le premier lancement les
//! écrit, les suivants sont des lancements standard. Un fil relève toutes les 10 ms les octets
//! vivants (allocateur des essais) et la mémoire résidente ; le relevé donne le pic et le moment
//! de chaque étape (index prêt, inspections du projet finies), le temps de processeur du
//! processus et la durée des images. TENET_BENCH_MEM=profil : les piles d'allocation des blocs
//! vivants au plus haut ; TENET_BENCH_THREADS=1 : le temps de processeur de chaque fil.
//!
//! Le compte des octets vivants (TENET_BENCH_MEM) passe par un compteur commun à tous les fils :
//! sur seize fils qui allouent ensemble (décodage du cache de l'index), il coûte à lui seul plus
//! d'une seconde de processeur. Les temps et le processeur se mesurent sans lui.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::Harness;

const MB: f64 = 1024.0 * 1024.0;

fn status(key: &str) -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find_map(|l| l.strip_prefix(key)).and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok()).map_or(0.0, |k| k / 1024.0)
}

/// Temps de processeur du processus (utilisateur + système), en ms.
fn cpu_ms() -> f64 {
    // SAFETY: getrusage écrit dans la structure, sur la pile.
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
    let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
    tv(r.ru_utime) + tv(r.ru_stime)
}

/// Le temps de processeur de chaque fil vivant : tid → (nom, ms utilisateur, ms système).
fn thread_cpu(into: &mut std::collections::HashMap<u32, (String, f64, f64)>) {
    // SAFETY: lecture d'une constante du système.
    let tick = 1000.0 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    for e in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
        let Ok(tid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { continue };
        let Some((head, rest)) = stat.rsplit_once(')') else { continue };
        let name = head.split_once('(').map_or("", |x| x.1).to_string();
        let f: Vec<&str> = rest.split_whitespace().collect();
        let field = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) * tick;
        into.insert(tid, (name, field(11), field(12)));
    }
}

/// Un relevé : (ms depuis le début, octets vivants, résident en Mo).
type Point = (f64, f64, f64);

#[test]
#[ignore]
fn bench_lancement() {
    let Some(root) = std::env::var_os("TENET_BENCH_PROJECT").map(PathBuf::from) else { return };
    let Some(env) = std::env::var_os("TENET_BENCH_ENV").map(PathBuf::from) else { return };
    let root = root.canonicalize().unwrap();
    super::isolate(&env);
    // SAFETY : au début du test, seul, avant tout fil de l'application.
    unsafe { std::env::set_var("TENET_BENCH_DISK", "1") };
    let open = std::env::var_os("TENET_BENCH_OPEN").map(|f| root.join(f));
    let t0 = Instant::now();
    let cpu0 = cpu_ms();
    let stop = Arc::new(AtomicBool::new(false));
    let points: Arc<Mutex<Vec<Point>>> = Default::default();
    let at_peak: Arc<Mutex<(f64, Vec<(f64, String)>)>> = Default::default();
    let threads: Arc<Mutex<std::collections::HashMap<u32, (String, f64, f64)>>> = Default::default();
    let sampler = {
        let (stop, points, at_peak, threads) = (stop.clone(), points.clone(), at_peak.clone(), threads.clone());
        std::thread::spawn(move || {
            let mut best = 0.0;
            let mut k = 0;
            while !stop.load(Ordering::Relaxed) {
                k += 1;
                if k % 5 == 0 {
                    thread_cpu(&mut threads.lock().unwrap());
                }
                let live = crate::memcount::live() as f64 / MB;
                points.lock().unwrap().push((t0.elapsed().as_secs_f64() * 1000.0, live, status("VmRSS:")));
                if crate::memcount::sampling() && live > best + 20.0 {
                    best = live;
                    *at_peak.lock().unwrap() = (live, crate::memcount::profile(std::env::var("TENET_BENCH_DEPTH").ok().and_then(|v| v.parse().ok()).unwrap_or(6), 25));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    };
    let mut h = Harness::new(&root, open.as_deref());
    let (mut index_ms, mut inspect_ms, mut counts_ms) = (None, None, None);
    // Les messages du pied de fenêtre, dans l'ordre où ils s'affichent.
    let mut shown: Vec<(f64, String)> = Vec::new();
    let until = Instant::now() + Duration::from_secs(120);
    while Instant::now() < until {
        h.frame(Vec::new());
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let now = h.app.message.as_ref().map(|(m, e)| format!("{}{}", if *e { "[erreur] " } else { "" }, m.lines().next().unwrap_or(""))).unwrap_or_default();
        if shown.last().map(|s| &s.1) != Some(&now) {
            shown.push((ms, now));
        }
        if index_ms.is_none() && h.app.indexer.current().is_some() && !h.app.indexer.is_busy() {
            index_ms = Some(ms);
        }
        if inspect_ms.is_none() && h.app.inspector.project_done() {
            inspect_ms = Some(ms);
        }
        // Les compteurs d'usages de l'onglet actif (avec l'index courant).
        let ptr = h.app.indexer.current().map(|i| Arc::as_ptr(&i) as usize);
        if counts_ms.is_none() && h.app.editor().is_some_and(|t| t.nav.counts_job.is_none() && Some(t.nav.counts.0) == ptr) {
            counts_ms = Some(ms);
        }
        if inspect_ms.zip(counts_ms).is_some_and(|(a, b)| ms > a.max(b) + 5000.0) {
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    h.settle(Duration::from_secs(10));
    let cpu = cpu_ms() - cpu0;
    let wall = t0.elapsed().as_secs_f64() * 1000.0;
    std::thread::sleep(Duration::from_secs(2));
    stop.store(true, Ordering::Relaxed);
    let _ = sampler.join();
    let pts = points.lock().unwrap().clone();
    let peak_live = pts.iter().map(|p| p.1).fold(0.0, f64::max);
    let peak_rss = pts.iter().map(|p| p.2).fold(0.0, f64::max);
    let last = pts.last().copied().unwrap_or_default();
    let frames: Vec<f64> = h.report.frames.iter().map(|f| f.1).collect();
    let worst = frames.iter().copied().fold(0.0, f64::max);
    let slow = frames.iter().filter(|&&f| f > 16.0).count();
    // La fin en détail : part anonyme et part des fichiers du résident, mémoire proportionnelle.
    let rollup = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let pss = rollup.lines().find_map(|l| l.strip_prefix("Pss:")).and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok()).map_or(0.0, |k| k / 1024.0);
    let detail = format!("fin : anonyme {:.1} Mo, fichiers {:.1} Mo, proportionnelle (PSS) {pss:.1} Mo", status("RssAnon:"), status("RssFile:"));
    let mut lines = vec![format!(
        "pic vivant {peak_live:.1} Mo, pic résident {peak_rss:.1} Mo (VmHWM {:.1}) · fin : vivant {:.1} Mo, résident {:.1} Mo · processeur {cpu:.0} ms (durée {wall:.0} ms) · index prêt {:.0} ms, inspections finies {:.0} ms, compteurs d'usages {:.0} ms · images {} (pire {worst:.1} ms, {slow} > 16 ms)",
        status("VmHWM:"),
        last.1,
        last.2,
        index_ms.unwrap_or(f64::NAN),
        inspect_ms.unwrap_or(f64::NAN),
        counts_ms.unwrap_or(f64::NAN),
        frames.len(),
    )];
    lines.push(detail);
    // La courbe, toutes les 100 ms jusqu'à 3 s après les inspections, puis à la fin.
    let mut next = 0.0;
    let end = inspect_ms.zip(counts_ms).map_or(wall, |(a, b)| a.max(b)) + 3000.0;
    for p in &pts {
        if p.0 >= next && p.0 <= end {
            lines.push(format!("   {:>7.0} ms  vivant {:>6.1} Mo  résident {:>6.1} Mo", p.0, p.1, p.2));
            next = p.0 + 100.0;
        }
    }
    if std::env::var_os("TENET_BENCH_THREADS").is_some() {
        let mut each: Vec<(u32, String, f64)> = threads.lock().unwrap().iter().map(|(t, (n, u, s))| (*t, n.clone(), u + s)).collect();
        each.sort_by(|a, b| b.2.total_cmp(&a.2));
        lines.push(format!("fils : {}", each.iter().take(24).map(|(t, n, ms)| format!("{t} {n} {ms:.0}")).collect::<Vec<_>>().join(", ")));
    }
    let mut by: std::collections::HashMap<String, (f64, f64)> = Default::default();
    for (name, user, sys) in threads.lock().unwrap().values() {
        let e = by.entry(name.trim_end_matches(char::is_numeric).to_string()).or_default();
        e.0 += user;
        e.1 += sys;
    }
    let mut by: Vec<(String, (f64, f64))> = by.into_iter().filter(|x| x.1.0 + x.1.1 >= 10.0).collect();
    by.sort_by(|a, b| (b.1.0 + b.1.1).total_cmp(&(a.1.0 + a.1.1)));
    lines.push(format!("processeur par fil, utilisateur + système en ms (relevé toutes les 50 ms) : {}", by.iter().map(|(n, (u, s))| format!("{n} {u:.0}+{s:.0}")).collect::<Vec<_>>().join(", ")));
    let (live, prof) = at_peak.lock().unwrap().clone();
    if !prof.is_empty() {
        lines.push(format!("profil au plus haut relevé ({live:.1} Mo vivants) :"));
        for (mb, stack) in prof {
            lines.push(format!("   {mb:>7.2} Mo  {stack}"));
        }
    }
    if crate::memcount::sampling() {
        let depth = std::env::var("TENET_BENCH_DEPTH").ok().and_then(|v| v.parse().ok()).unwrap_or(6);
        lines.push(format!("profil à la fin ({:.1} Mo vivants) :", crate::memcount::live() as f64 / MB));
        for (mb, stack) in crate::memcount::profile(depth, 40) {
            lines.push(format!("   {mb:>7.2} Mo  {stack}"));
        }
    }
    lines.push(format!("messages du pied ({}) :", shown.len()));
    for (ms, m) in &shown {
        lines.push(format!("   {ms:>7.0} ms  {}", if m.is_empty() { "(aucun)" } else { m }));
    }
    println!("\n== lancement\n{}", lines.join("\n"));
    if let Ok(f) = std::env::var("TENET_BENCH_OUT") {
        let _ = std::fs::write(f, lines.join("\n"));
    }
}
