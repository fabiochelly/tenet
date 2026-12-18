//! Banc du serveur de langage Python (basedpyright), piloté comme le fait l'IDE (`lsp::Lsp`) :
//! mémoire (Pss) et processeur du serveur au démarrage, à l'ouverture d'un fichier et pendant
//! la frappe ; volume envoyé ; temps de réponse de la complétion et du survol.
//!
//!   TENET_BENCH_ROOT=/chemin/django cargo test --profile fast -p tenet-app pyright_bench \
//!     -- --ignored --nocapture
//!
//! Variables :
//! - TENET_BENCH_ROOT : le projet (Django par défaut, s'il est là) ;
//! - TENET_BENCH_FILE : le fichier ouvert, relatif à la racine (`django/db/models/query.py`) ;
//! - TENET_BENCH_AFTER : la ligne après laquelle on tape (`    def filter(self`) ;
//! - TENET_LSP_PYTHON : le serveur (`basedpyright-langserver` de ~/.local/share/tenet/servers) ;
//! - TENET_BENCH_KEY_MS : intervalle entre deux frappes (70 ms) ;
//! - TENET_BENCH_LEGACY : l'ancien client, pour comparer (texte complet à chaque frappe,
//!   requêtes remplacées jamais annulées, réglages d'origine) ;
//! - TENET_BENCH_PYANALYSIS : objet JSON ajouté aux réglages `analysis` envoyés ;
//! - TENET_BENCH_VERBOSE : la ligne tapée et les premières propositions.
//!
//! Le projet n'est que lu : le texte modifié ne passe que par le protocole.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tenet_core::{Document, Language};

use crate::lsp::{Event, Lsp};

/// Pss (Kio) d'un processus et de ses descendants.
fn pss(pid: u32) -> u64 {
    let own = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("Pss:")).and_then(|v| v.split_whitespace().next()?.parse().ok()))
        .unwrap_or(0);
    own + children(pid).into_iter().map(pss).sum::<u64>()
}

fn children(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
        let t = std::fs::read_to_string(e.path().join("children")).unwrap_or_default();
        out.extend(t.split_whitespace().filter_map(|v| v.parse::<u32>().ok()));
    }
    out
}

/// Processeur consommé (user + sys, ms), descendants compris (vivants).
fn cpu(pid: u32) -> u64 {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let rest = text.rsplit_once(')').map_or("", |(_, r)| r);
    let f: Vec<u64> = rest.split_whitespace().map(|v| v.parse().unwrap_or(0)).collect();
    let get = |n: usize| f.get(n - 3).copied().unwrap_or(0);
    (get(14) + get(15)) * 10 + children(pid).into_iter().map(cpu).sum::<u64>()
}

struct Probe {
    peak: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Probe {
    fn new(pid: u32) -> Self {
        let (peak, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (p, s) = (peak.clone(), stop.clone());
        std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                p.fetch_max(pss(pid), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Self { peak, stop }
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Attend que le serveur ne consomme plus rien (pas un tick en `calm`), au plus `max`.
fn settle(lsp: &mut Lsp, pid: u32, calm: Duration, max: Duration, events: &mut Vec<Event>) {
    let until = Instant::now() + max;
    let (mut last, mut since) = (cpu(pid), Instant::now());
    while Instant::now() < until {
        events.extend(lsp.poll());
        std::thread::sleep(Duration::from_millis(20));
        let c = cpu(pid);
        if c != last {
            (last, since) = (c, Instant::now());
        } else if since.elapsed() >= calm {
            return;
        }
    }
}

fn mib(k: u64) -> f64 {
    k as f64 / 1024.0
}

#[test]
#[ignore]
fn pyright_bench() {
    let root = PathBuf::from(std::env::var("TENET_BENCH_ROOT").unwrap_or_else(|_| "/tmp/claude-1000/s/800971345232/scratchpad/django".into()));
    if !root.is_dir() {
        eprintln!("pas de projet : TENET_BENCH_ROOT");
        return;
    }
    let file = root.join(std::env::var("TENET_BENCH_FILE").unwrap_or_else(|_| "django/db/models/query.py".into()));
    let after = std::env::var("TENET_BENCH_AFTER").unwrap_or_else(|_| "    def filter(self".into());
    let key_ms: u64 = std::env::var("TENET_BENCH_KEY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(70);
    // Les essais n'ont pas le dossier de données de l'utilisateur : celui par défaut, nommé.
    let bin = std::env::var("TENET_LSP_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share/tenet/servers/node_modules/.bin/basedpyright-langserver"));
    let mut overrides = BTreeMap::new();
    overrides.insert("python".to_string(), vec![bin.to_string_lossy().into_owned(), "--stdio".into()]);
    let ctx = egui::Context::default();

    // Démarrage.
    let t0 = Instant::now();
    let mut lsp = Lsp::new(&root, &overrides);
    lsp.prestart([Language::Python]);
    let spawn = t0.elapsed();
    let pid = lsp.bench_info().first().map(|i| i.0).expect("serveur lancé");
    let probe = Probe::new(pid);
    let mut events = Vec::new();
    while lsp.status().iter().any(|s| s.1.as_deref() == Some("")) && t0.elapsed() < Duration::from_secs(60) {
        events.extend(lsp.poll());
        std::thread::sleep(Duration::from_millis(5));
    }
    let ready = t0.elapsed();
    settle(&mut lsp, pid, Duration::from_millis(1500), Duration::from_secs(20), &mut events);
    let (init_cpu, init_pss) = (cpu(pid), pss(pid));
    println!("démarrage : lancé en {:.1} ms, prêt en {:.0} ms ; au calme : {} ms de processeur, Pss {:.0} Mio", spawn.as_secs_f64() * 1e3, ready.as_secs_f64() * 1e3, init_cpu, mib(init_pss));

    // Ouverture.
    let text = std::fs::read_to_string(&file).expect("fichier");
    let mut doc = Document::new(&text, Language::Python);
    doc.path = Some(file.clone());
    let t1 = Instant::now();
    let c1 = cpu(pid);
    lsp.sync(&ctx, &[(&file, &doc)]);
    let mut first = None;
    while first.is_none() && t1.elapsed() < Duration::from_secs(120) {
        for e in lsp.poll() {
            if let Event::Diagnostics { path, list, .. } = &e
                && *path == file
            {
                first = Some((t1.elapsed(), list.len()));
            }
            events.push(e);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let (first_t, first_n) = first.expect("diagnostics");
    let first_cpu = cpu(pid) - c1;
    settle(&mut lsp, pid, Duration::from_millis(2000), Duration::from_secs(120), &mut events);
    let open_cpu = cpu(pid) - c1;
    let open_pss = pss(pid);
    println!(
        "ouverture : diagnostics en {:.0} ms ({first_n} constats, {first_cpu} ms de processeur) ; jusqu'au calme {open_cpu} ms ({:.1} s) ; Pss {:.0} Mio, pic {:.0} Mio",
        first_t.as_secs_f64() * 1e3,
        t1.elapsed().as_secs_f64(),
        mib(open_pss),
        mib(probe.peak.load(Ordering::Relaxed))
    );

    // Survol et complétion au calme.
    let line = text.lines().position(|l| l.starts_with(&after)).expect("ligne de frappe");
    let hover_at = doc.pos(line, after.len() - 2);
    let th = Instant::now();
    lsp.hover(&ctx, &file, &doc, hover_at);
    let mut hover = None;
    while hover.is_none() && th.elapsed() < Duration::from_secs(20) {
        for e in lsp.poll() {
            if let Event::Hover { text, .. } = e {
                hover = Some((th.elapsed(), text));
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    if let Some((t, h)) = &hover {
        println!("survol : {:.1} ms « {} »", t.as_secs_f64() * 1e3, h.lines().find(|l| !l.starts_with("```")).unwrap_or(""));
    }

    // Frappe : une ligne tapée au début du corps de la méthode, comme l'éditeur (une image
    // toutes les 8 ms, une complétion à chaque lettre ou après un point).
    let c2 = cpu(pid);
    let s2 = lsp.bench_info()[0].1;
    let typed = "qs = self.filter(pk=1).order_by(\"name\").exclude(id=2)";
    let start = doc.line_end(line);
    doc.set_cursor(start, false);
    doc.type_text("\n        ");
    let t2 = Instant::now();
    let (mut asked, mut answered, mut lat) = (0usize, 0usize, Vec::new());
    let mut wanted: Option<Instant> = None;
    let mut next_key = Instant::now();
    let mut chars = typed.chars();
    let mut done_typing = false;
    let mut last_diag = None;
    // Le temps passé sur le fil de l'interface (sync + poll, à chaque image).
    let (mut ui_total, mut ui_max) = (Duration::ZERO, Duration::ZERO);
    loop {
        if !done_typing && Instant::now() >= next_key {
            match chars.next() {
                Some(c) => {
                    doc.type_text(&c.to_string());
                    next_key += Duration::from_millis(key_ms);
                    if c.is_alphanumeric() || c == '_' || c == '.' {
                        let trigger = (c == '.').then_some('.');
                        let head = doc.primary().head;
                        lsp.sync(&ctx, &[(&file, &doc)]);
                        if lsp.completion(&ctx, &file, &doc, head, trigger) {
                            asked += 1;
                            wanted = Some(Instant::now());
                        }
                    }
                }
                None => {
                    done_typing = true;
                }
            }
        }
        let tp = Instant::now();
        lsp.sync(&ctx, &[(&file, &doc)]);
        let polled = lsp.poll();
        let d = tp.elapsed();
        (ui_total, ui_max) = (ui_total + d, ui_max.max(d));
        for e in polled {
            match &e {
                Event::Completion { version, .. } if *version == doc.version() => {
                    answered += 1;
                    if let Some(w) = wanted.take() {
                        lat.push(w.elapsed().as_secs_f64() * 1e3);
                    }
                }
                Event::Completion { .. } => answered += 1,
                Event::Diagnostics { path, .. } if *path == file && done_typing => last_diag = Some(t2.elapsed()),
                _ => {}
            }
        }
        if done_typing && last_diag.is_some() && wanted.is_none() {
            break;
        }
        if t2.elapsed() > Duration::from_secs(60) {
            break;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    let typing = t2.elapsed();
    if std::env::var_os("TENET_BENCH_VERBOSE").is_some() {
        println!("   tapé : {:?}", doc.line_text(line + 1));
    }
    settle(&mut lsp, pid, Duration::from_millis(1500), Duration::from_secs(60), &mut events);
    let s3 = lsp.bench_info()[0].1;
    let type_cpu = cpu(pid) - c2;
    lat.sort_by(f64::total_cmp);
    let med = lat.get(lat.len() / 2).copied().unwrap_or(f64::NAN);
    let max = lat.last().copied().unwrap_or(f64::NAN);
    println!(
        "frappe : {} caractères en {:.1} s ; {asked} complétions demandées, {answered} réponses, à jour : médiane {med:.0} ms, max {max:.0} ms ; {} didChange, {:.0} Kio envoyés ({:.0} Kio au total) ; processeur {type_cpu} ms ; Pss {:.0} Mio, pic {:.0} Mio",
        typed.chars().count(),
        typing.as_secs_f64(),
        s3.did_change - s2.did_change,
        (s3.did_change_bytes - s2.did_change_bytes) as f64 / 1024.0,
        (s3.bytes - s2.bytes) as f64 / 1024.0,
        mib(pss(pid)),
        mib(probe.peak.load(Ordering::Relaxed))
    );
    println!("interface : sync + poll {:.1} ms au total, {:.2} ms au pire", ui_total.as_secs_f64() * 1e3, ui_max.as_secs_f64() * 1e3);
    // Complétions au calme : membres après un point, noms du fichier et de ses imports.
    for (typed, want) in [("\n        self.fil", "filter"), ("\n        x = chai", "chain"), ("\n        y = Prefe", "Prefetch"), ("\n        z = copy.dee", "deepcopy")] {
        doc.type_text(typed);
        let head = doc.primary().head;
        let (c, tc) = (cpu(pid), Instant::now());
        lsp.completion(&ctx, &file, &doc, head, None);
        let mut got = None;
        while got.is_none() && tc.elapsed() < Duration::from_secs(30) {
            for e in lsp.poll() {
                if let Event::Completion { items, .. } = e {
                    got = Some(items);
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let t = tc.elapsed().as_secs_f64() * 1e3;
        let items = got.unwrap_or_default();
        println!(
            "complétion « {} » : {t:.0} ms, {} ms de processeur, {} propositions, « {want} » {}",
            typed.trim(),
            cpu(pid) - c,
            items.len(),
            if items.iter().any(|i| i.label == want) { "présent" } else { "ABSENT" }
        );
        if std::env::var_os("TENET_BENCH_VERBOSE").is_some() {
            println!("   ligne {:?} ; {:?}", doc.line_text(doc.line_of(head)), items.iter().take(12).map(|i| i.label.as_str()).collect::<Vec<_>>());
        }
        settle(&mut lsp, pid, Duration::from_millis(1000), Duration::from_secs(30), &mut events);
    }
    println!("total : processeur {} ms ; Pss {:.0} Mio, pic {:.0} Mio", cpu(pid), mib(pss(pid)), mib(probe.peak.load(Ordering::Relaxed)));
    drop(probe);
    drop(lsp);
    std::thread::sleep(Duration::from_millis(1200));
}
