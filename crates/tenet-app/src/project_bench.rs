//! Mesure de l'indexation et du balayage des inspections, étape par étape, sur un vrai projet
//! (lu seulement ; aucun cache n'est écrit hors d'un dossier temporaire).
//!
//!   TENET_BENCH_ROOT=/chemin/projet cargo test --profile fast -p tenet-app index_bench -- --ignored --nocapture
//!
//! Trois cas : premier lancement (sans cache), relance (cache relu), un fichier enregistré.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use super::*;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

#[test]
#[ignore]
fn index_bench() {
    let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from) else { return };
    let root = root.canonicalize().unwrap();
    let settings = Settings::default();
    let tmp = std::env::temp_dir().join(format!("tenet-index-bench-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let cache = tmp.join("index.bin");
    let key = index_cache::Key::current();
    println!("Projet {}", root.display());

    // ---- premier lancement : tout analyser
    let t = Instant::now();
    let listed = list_code_files(&root, &settings);
    println!("{:>9.1} ms  liste des fichiers ({})", ms(t), listed.len());
    let t = Instant::now();
    let stamped = stamp_files(&root, listed.clone());
    println!("{:>9.1} ms  dates et tailles", ms(t));
    let todo: Vec<PathBuf> = stamped.iter().map(|(p, _)| p.clone()).collect();
    // Premier lancement, répété (TENET_BENCH_ROUNDS, 1 par défaut) : le meilleur temps écoulé, et
    // le temps de processeur de chaque essai (peu sensible à la charge de la machine).
    let rounds: usize = std::env::var("TENET_BENCH_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(1);
    let (mut best, mut cpu) = (f64::MAX, Vec::new());
    let mut parsed = Vec::new();
    for _ in 0..rounds {
        let (t, c) = (Instant::now(), cpu_ms());
        parsed = analyse_files(&root, &todo, false);
        best = best.min(ms(t));
        cpu.push(cpu_ms() - c);
    }
    cpu.sort_by(f64::total_cmp);
    println!("{best:>9.1} ms  analyse de {} fichiers (tous les cœurs ; meilleur de {rounds}, processeur médian {:.0} ms)", parsed.len(), cpu[cpu.len() / 2]);
    let mut rebuild_best = f64::MAX;
    for _ in 0..rounds.max(3) {
        let mut ix = ProjectIndex { files: parsed.iter().map(|(p, _, f)| (p.clone(), Arc::new(f.clone()))).collect(), ..Default::default() };
        let t = Instant::now();
        ix.rebuild();
        rebuild_best = rebuild_best.min(ms(t));
    }
    println!("{rebuild_best:>9.1} ms  tables seules (rebuild, meilleur de {})", rounds.max(3));
    let t = Instant::now();
    let mut index = ProjectIndex::default();
    for (rel, stamp, idx) in parsed {
        index.stamps.insert(rel.clone(), stamp);
        index.files.insert(rel, Arc::new(idx));
    }
    index.rebuild();
    println!("{:>9.1} ms  tables (rebuild)", ms(t));
    println!("          empreinte de l'index : {:016x}", index_digest(&index));
    let t = Instant::now();
    save_cache(&cache, &index);
    println!("{:>9.1} ms  cache écrit ({} Ko)", ms(t), std::fs::metadata(&cache).map_or(0, |m| m.len() / 1024));

    // Détail (TENET_BENCH_DETAIL) : les fichiers les plus lents à analyser, seuls, et le temps
    // de chaque passe.
    let detail = std::env::var_os("TENET_BENCH_DETAIL").is_some();
    let mut slow: Vec<(f64, PathBuf, u64)> = todo
        .iter()
        .filter(|_| detail)
        .filter_map(|rel| {
            let t = Instant::now();
            index_file(&root.join(rel))?;
            Some((ms(t), rel.clone(), std::fs::metadata(root.join(rel)).map_or(0, |m| m.len())))
        })
        .collect();
    let serial: f64 = slow.iter().map(|s| s.0).sum();
    slow.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!("          analyse fichier par fichier sur un seul fil : {serial:.0} ms ; les plus lents :");
    for (t, p, size) in slow.iter().take(5) {
        println!("          {t:>7.1} ms  {} ({} Ko)", p.display(), size / 1024);
    }

    // Détail de l'analyse d'un fichier PHP, par étape, sur tous les fichiers PHP.
    if detail {
        phase_detail(&root, &todo);
    }

    // ---- relance : cache relu
    let t = Instant::now();
    let cached = index_cache::load(&cache, &key).unwrap();
    println!("{:>9.1} ms  relance : cache relu ({} entrées)", ms(t), cached.len());
    let t = Instant::now();
    let stamped2 = stamp_files(&root, list_code_files(&root, &settings));
    let (reused, files) = index_cache::split(cached, stamped2);
    println!("{:>9.1} ms  relance : liste + dates + partage ({} repris, {} à analyser)", ms(t), reused.len(), files.len());
    for f in files.iter().take(6) {
        println!("          à réanalyser : {}", f.display());
    }
    let t = Instant::now();
    let mut again = ProjectIndex::default();
    for (rel, stamp, idx) in reused {
        again.stamps.insert(rel.clone(), stamp);
        again.files.insert(rel, Arc::new(idx));
    }
    again.rebuild();
    println!("{:>9.1} ms  relance : tables", ms(t));

    // ---- inspections : tout le projet
    let index = Arc::new(index);
    let php: Vec<PathBuf> = index.files.keys().filter(|p| p.extension().is_some_and(|e| e == "php")).map(|p| root.join(p)).collect();
    let (t, c) = (Instant::now(), cpu_ms());
    let found = crate::inspect::check_files(&index, &php);
    println!("{:>9.1} ms  (processeur {:.0} ms) inspections de {} fichiers PHP ({} constats)", ms(t), cpu_ms() - c, php.len(), found.iter().map(|f| f.1.len()).sum::<usize>());
    let t = Instant::now();
    let print = crate::inspect::decls_print_for_bench(&index);
    println!("{:>9.1} ms  empreinte des déclarations ({print:x})", ms(t));

    // ---- un fichier enregistré : le plus gros fichier PHP
    let big = index.files.keys().filter(|p| p.extension().is_some_and(|e| e == "php")).max_by_key(|p| std::fs::metadata(root.join(p)).map_or(0, |m| m.len())).cloned();
    if let Some(rel) = big {
        let t = Instant::now();
        let (stamp, idx) = index_file(&root.join(&rel)).unwrap();
        let one = ms(t);
        let t = Instant::now();
        let mut next = ProjectIndex { files: index.files.clone(), stamps: index.stamps.clone(), vendor: index.vendor.clone(), ..Default::default() };
        next.files.insert(rel.clone(), Arc::new(idx));
        next.stamps.insert(rel.clone(), stamp);
        next.rebuild();
        let rebuild = ms(t);
        let t = Instant::now();
        let _ = crate::inspect::check_files(&Arc::new(next), &[root.join(&rel)]);
        println!("{one:>9.1} ms  enregistrement de {} : analyse ; {rebuild:.1} ms tables ; {:.1} ms inspections du fichier", rel.display(), ms(t));
        let t = Instant::now();
        save_cache(&cache, &index);
        println!("{:>9.1} ms  enregistrement : cache réécrit (en différé, hors interface)", ms(t));
    }

    // ---- une déclaration changée (une méthode ajoutée à une classe) : avant, tout le projet était
    // revérifié ; maintenant, les fichiers qui demandent cette classe.
    let classes: Vec<(PathBuf, String)> = index.files.iter().filter(|(p, _)| p.extension().is_some_and(|e| e == "php")).flat_map(|(p, f)| f.php.classes.iter().map(move |c| (p.clone(), c.name.clone()))).collect();
    let most = classes.iter().max_by_key(|(p, c)| (index.ref_count(c), std::cmp::Reverse(p.clone()))).cloned();
    let biggest = classes.iter().max_by_key(|(p, c)| (std::fs::metadata(root.join(p)).map_or(0, |m| m.len()), c.clone())).cloned();
    let (checked, reused, t) = crate::inspect::resweep_for_bench(&index, &index, &root, cpu_ms);
    println!("          (processeur {t:.0} ms) rien de changé, tout le projet revu : {checked} fichiers revérifiés, {reused} repris");
    for (what, picked) in [("la classe la plus citée", most), ("la classe du plus gros fichier", biggest)] {
        let Some((rel, class)) = picked else { continue };
        let mut next = ProjectIndex { files: index.files.clone(), stamps: index.stamps.clone(), vendor: index.vendor.clone(), ..Default::default() };
        let mut f = (*index.files[&rel]).clone();
        if let Some(c) = f.php.classes.iter_mut().find(|c| c.name == class) {
            c.methods.push(tenet_core::phpcheck::MethodInfo { f: tenet_core::phpcheck::FnInfo { name: "ajoutee_par_le_banc".into(), ..Default::default() }, ..Default::default() });
        }
        next.files.insert(rel.clone(), Arc::new(f));
        if let Some(s) = next.stamps.get_mut(&rel) {
            s.nanos = s.nanos.wrapping_add(1);
        }
        next.rebuild();
        let (checked, reused, t) = crate::inspect::resweep_for_bench(&index, &next, &root, cpu_ms);
        println!("          (processeur {t:.0} ms) méthode ajoutée à {class} ({what}, {}) : {checked} fichiers revérifiés, {reused} repris", rel.display());
    }
    std::fs::remove_dir_all(&tmp).ok();
}

/// Le temps de chaque passe de `index_text`, sommé sur les fichiers PHP (un seul fil).
fn phase_detail(root: &Path, files: &[PathBuf]) {
    use tenet_core::Language;
    let mut t_read = 0.0;
    let mut t_all = 0.0;
    let mut t_refs = 0.0;
    let mut n = 0;
    tenet_core::index::time_phases(true);
    let ext = std::env::var("TENET_BENCH_DETAIL").ok().filter(|e| e.len() > 1).unwrap_or_else(|| "php".into());
    let mut by_dir: std::collections::BTreeMap<String, f64> = Default::default();
    for rel in files.iter().filter(|p| p.extension().is_some_and(|e| *e == *ext)) {
        let t = Instant::now();
        let Ok(text) = std::fs::read_to_string(root.join(rel)) else { continue };
        t_read += ms(t);
        let t = Instant::now();
        let _ = tenet_core::index::index_text(Language::from_path(rel), &text);
        let one = ms(t);
        let dir: Vec<String> = rel.components().take(2).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        *by_dir.entry(dir.join("/")).or_default() += one;
        t_all += ms(t);
        let t = Instant::now();
        let _ = tenet_core::index::references(&text);
        t_refs += ms(t);
        n += 1;
    }
    let mut dirs: Vec<(f64, String)> = by_dir.into_iter().map(|(d, t)| (t, d)).collect();
    dirs.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (t, d) in dirs.iter().take(6) {
        println!("          {t:>7.0} ms  {d}/");
    }
    println!("          {ext} ({n} fichiers, un fil) : lecture {t_read:.0} ms, index_text {t_all:.0} ms dont références {t_refs:.0} ms");
    tenet_core::index::time_phases(false);
    tenet_core::index::phase_report();
    traversal_costs(root, files);
}

/// Le coût d'un parcours complet de l'arbre, selon la manière (fichiers PHP, un fil).
fn traversal_costs(root: &Path, files: &[PathBuf]) {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tenet_core::syntax::php_language()).unwrap();
    let trees: Vec<(String, tree_sitter::Tree)> = files
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "php"))
        .filter_map(|p| {
            let text = std::fs::read_to_string(root.join(p)).ok()?;
            let tree = parser.parse(&text, None)?;
            Some((text, tree))
        })
        .collect();
    let t = Instant::now();
    let mut n1 = 0usize;
    for (_, tree) in &trees {
        let mut stack = vec![tree.root_node()];
        while let Some(n) = stack.pop() {
            n1 += 1;
            let mut c = n.walk();
            stack.extend(n.named_children(&mut c));
        }
    }
    let a = ms(t);
    let t = Instant::now();
    let mut n2 = 0usize;
    for (_, tree) in &trees {
        let mut c = tree.walk();
        let mut stack = vec![tree.root_node()];
        while let Some(n) = stack.pop() {
            n2 += 1;
            stack.extend(n.named_children(&mut c));
        }
    }
    let b = ms(t);
    let t = Instant::now();
    let mut n3 = 0usize;
    for (_, tree) in &trees {
        let mut c = tree.walk();
        'outer: loop {
            if c.node().is_named() {
                n3 += 1;
            }
            if c.goto_first_child() {
                continue;
            }
            while !c.goto_next_sibling() {
                if !c.goto_parent() {
                    break 'outer;
                }
            }
        }
    }
    let d = ms(t);
    println!("          parcours complet ({n1} nœuds nommés) : curseur par nœud {a:.0} ms, curseur partagé {b:.0} ms ({n2}), curseur seul {d:.0} ms ({n3})");
}

/// Le temps de processeur du programme (tous fils), en ms, d'après /proc/self/stat.
fn cpu_ms() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after = stat.rsplit_once(')').map_or("", |(_, r)| r);
    let f: Vec<f64> = after.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    // Champs 14 et 15 (utime, stime), en centièmes de seconde ; l'état (champ 3) n'est pas un nombre.
    (f.get(10).copied().unwrap_or(0.0) + f.get(11).copied().unwrap_or(0.0)) * 10.0
}

/// Empreinte de tout ce que l'index contient (analyses par fichier, symboles, références, tables
/// des types) : identique avant et après une optimisation.
fn index_digest(ix: &ProjectIndex) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut paths: Vec<&PathBuf> = ix.files.keys().collect();
    paths.sort();
    for p in paths {
        p.hash(&mut h);
        tenet_core::index_cache::encoded(&*ix.files[p]).hash(&mut h);
    }
    for s in ix.symbols.iter() {
        (&s.name, &s.path, s.line, &s.container).hash(&mut h);
    }
    let mut refs: Vec<_> = ix.refs.iter().collect();
    refs.sort();
    refs.hash(&mut h);
    for t in [&ix.sig_names, &ix.php_fns, &ix.php_classes, &ix.types_classes, &ix.types_fns] {
        let mut v: Vec<_> = t.iter().map(|(k, l)| (k, { let mut l = l.clone(); l.sort(); l })).collect();
        v.sort();
        v.hash(&mut h);
    }
    h.finish()
}

/// Le temps de processeur du fil courant, en ms : moins sensible à la charge de la machine que le
/// temps écoulé (d'autres compilations sur les mêmes cœurs), sans en être à l'abri.
fn thread_cpu_ms() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1e6
}

/// Les instructions exécutées par le fil courant (espace utilisateur), d'après les compteurs du
/// processeur : la mesure stable d'un banc sur une machine chargée. Un compteur par type de
/// cœur (processeurs hybrides : `cpu_core` et `cpu_atom`), additionnés ; aucun si le noyau les
/// refuse (`perf_event_paranoid`).
struct Instructions(Vec<i32>);

impl Instructions {
    fn open() -> Self {
        let pmus: Vec<u64> = ["cpu", "cpu_core", "cpu_atom"].iter().filter_map(|d| std::fs::read_to_string(format!("/sys/bus/event_source/devices/{d}/type")).ok()?.trim().parse().ok()).collect();
        let fds = pmus
            .into_iter()
            .filter_map(|pmu| {
                // perf_event_attr : type PERF_TYPE_HARDWARE (0), taille, config (type du cœur << 32
                // | PERF_COUNT_HW_INSTRUCTIONS), drapeaux exclude_kernel et exclude_hv.
                let mut attr = [0u8; 128];
                attr[4..8].copy_from_slice(&128u32.to_ne_bytes());
                attr[8..16].copy_from_slice(&((pmu << 32) | 1).to_ne_bytes());
                attr[40..48].copy_from_slice(&((1u64 << 5) | (1u64 << 6)).to_ne_bytes());
                let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, -1, -1, 0u64) } as i32;
                (fd >= 0).then_some(fd)
            })
            .collect();
        Instructions(fds)
    }

    /// En millions, depuis l'ouverture.
    fn now(&self) -> f64 {
        self.0
            .iter()
            .map(|fd| {
                let mut v = 0u64;
                unsafe { libc::read(*fd, &mut v as *mut u64 as *mut libc::c_void, 8) };
                v
            })
            .sum::<u64>() as f64
            / 1e6
    }
}

/// La médiane d'une série de mesures.
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// Une étape mesurée : (temps de processeur, millions d'instructions), médianes.
fn measure(rounds: usize, instr: &Instructions, f: &mut dyn FnMut()) -> (f64, f64) {
    let (mut t, mut i) = (Vec::new(), Vec::new());
    for _ in 0..rounds {
        let (t0, i0) = (thread_cpu_ms(), instr.now());
        f();
        t.push(thread_cpu_ms() - t0);
        i.push(instr.now() - i0);
    }
    (median(t), median(i))
}

fn report(what: &str, (ms, mi): (f64, f64)) {
    println!("{ms:>9.1} ms {mi:>9.0} M instr.  {what}");
}

/// Le coût de l'analyse de code, étape par étape, sur un vrai projet (lu seulement) : tables de
/// l'index, conventions apprises, collecte des faits, chaque famille d'inspections sur un fil,
/// le balayage du projet sur tous les cœurs, et le filtre des diagnostics fait à chaque image.
/// Médiane de TENET_BENCH_ROUNDS passes (7 par défaut), en temps de processeur du fil et en
/// instructions (stables quelle que soit la charge de la machine) ; le balayage sur tous les
/// cœurs, en temps écoulé. TENET_AUDIT_EXCLUDED=1 : sans les
/// dossiers exclus de la session ; TENET_BENCH_OUT : fichier où écrire chaque constat (avec ses
/// étapes), pour comparer avant et après une optimisation.
///
///   TENET_BENCH_ROOT=/chemin/projet cargo test --profile fast -p tenet-app analysis_bench -- --ignored --nocapture
#[test]
#[ignore]
fn analysis_bench() {
    use tenet_core::{apiknow, beliefs, phpcheck, phpflow, phplogic, phpsec};
    let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from) else { return };
    let root = root.canonicalize().unwrap();
    let rounds: usize = std::env::var("TENET_BENCH_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(7);
    let excluded: Vec<PathBuf> = if std::env::var_os("TENET_AUDIT_EXCLUDED").is_some() {
        let file = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".local/state/tenet/state.json");
        let state: crate::settings::State = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        state.sessions.get(&root).map(|s| s.excluded.clone()).unwrap_or_default()
    } else {
        Vec::new()
    };
    let settings = Settings::default();
    let t = Instant::now();
    let mut index = build_without(&root, &settings, &excluded);
    println!("{:>9.1} ms  index ({} fichiers)", ms(t), index.files.len());
    let instr = Instructions::open();
    report("rebuild", measure(rounds, &instr, &mut || index.rebuild()));
    report(
        "Norms::build",
        measure(rounds, &instr, &mut || {
            std::hint::black_box(beliefs::Norms::build(index.files.iter().map(|(p, f)| (p.as_path(), &f.beliefs))));
        }),
    );
    report(
        "empreinte des déclarations",
        measure(rounds, &instr, &mut || {
            std::hint::black_box(crate::inspect::decls_print_for_bench(&index));
        }),
    );

    let mut rels: Vec<PathBuf> = index.files.keys().filter(|p| p.extension().is_some_and(|e| e == "php")).cloned().collect();
    rels.sort();
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tenet_core::syntax::php_language()).unwrap();
    let trees: Vec<(PathBuf, String, tree_sitter::Tree)> = rels
        .iter()
        .filter_map(|rel| {
            let text = std::fs::read_to_string(root.join(rel)).ok()?;
            let tree = parser.parse(&text, None)?;
            Some((rel.clone(), text, tree))
        })
        .collect();
    println!("          {} fichiers PHP, {} Ko", trees.len(), trees.iter().map(|t| t.1.len()).sum::<usize>() / 1024);
    report(
        "beliefs::facts (un fil)",
        measure(rounds, &instr, &mut || {
            for (_, text, tree) in &trees {
                std::hint::black_box(beliefs::facts(tree.root_node(), text.as_bytes()));
            }
        }),
    );
    // Les autres passes PHP de l'index, faites avec `beliefs::facts` sur chaque fichier.
    report(
        "phpcheck::declarations (un fil)",
        measure(rounds, &instr, &mut || {
            for (_, text, tree) in &trees {
                std::hint::black_box(phpcheck::declarations(tree.root_node(), text.as_bytes()));
            }
        }),
    );
    report(
        "phptypes::extract (un fil)",
        measure(rounds, &instr, &mut || {
            for (_, text, tree) in &trees {
                std::hint::black_box(tenet_core::phptypes::extract(tree.root_node(), text.as_bytes()));
            }
        }),
    );
    report(
        "déclarations et faits, un relevé pour les deux (index_text)",
        measure(rounds, &instr, &mut || {
            for (_, text, tree) in &trees {
                let flat = tenet_core::flat::Flat::new(tree.root_node());
                std::hint::black_box(phpcheck::declarations_flat(&flat, text.as_bytes()));
                std::hint::black_box(beliefs::facts_flat(&flat, text.as_bytes()));
            }
        }),
    );
    let index = Arc::new(index);
    crate::inspect::with_view(&index, |look| {
        let each = |f: &dyn Fn(tree_sitter::Node, &[u8], &mut Vec<phpcheck::Finding>)| {
            measure(rounds, &instr, &mut || {
                for (_, text, tree) in &trees {
                    let mut out = Vec::new();
                    f(tree.root_node(), text.as_bytes(), &mut out);
                    std::hint::black_box(out);
                }
            })
        };
        report("phpcheck::check (un fil), dont, chacune seule (relevé des nœuds compris) :", each(&|r, s, o| o.extend(phpcheck::check(r, s, look))));
        report("  phpflow", each(&|r, s, o| phpflow::check(r, s, true, o)));
        report("  phplogic", each(&|r, s, o| phplogic::check(r, s, o)));
        report("  apiknow", each(&|r, s, o| apiknow::check(r, s, o)));
        let norms = look.norms().unwrap();
        report("  beliefs::check", each(&|r, s, o| beliefs::check(r, s, norms, o)));
        report("  phpsec", each(&|r, s, o| phpsec::check(r, s, o)));
        report(
            "  relevé des nœuds",
            each(&|r, _, _| {
                std::hint::black_box(tenet_core::flat::Flat::new(r));
            }),
        );
        let abs: Vec<PathBuf> = rels.iter().map(|r| root.join(r)).collect();
        let wall = median(
            (0..rounds)
                .map(|_| {
                    let t = Instant::now();
                    std::hint::black_box(phpcheck::check_all(&abs, look));
                    ms(t)
                })
                .collect(),
        );
        println!("{wall:>9.1} ms  check_all (tous les cœurs, temps écoulé, lecture et analyse comprises)");
        if let Some(out) = std::env::var_os("TENET_BENCH_OUT") {
            let mut lines = Vec::new();
            for (rel, text, tree) in &trees {
                lines.push(format!("{}\tfaits\t{:?}", rel.display(), beliefs::facts(tree.root_node(), text.as_bytes())));
                for f in phpcheck::check(tree.root_node(), text.as_bytes(), look) {
                    lines.push(format!("{}\t{:?}\t{:?}\t{}\t{:?}\t{:?}", rel.display(), f.range, f.level, f.code, f.args, f.notes));
                }
            }
            std::fs::write(&out, lines.join("\n")).unwrap();
            println!("          {} constats écrits", lines.len());
        }
    });

    // Le filtre de l'affichage, refait à chaque image sur les diagnostics du fichier affiché :
    // tenet et Mago (s'il est là), classés comme dans l'IDE.
    let abs: Vec<PathBuf> = rels.iter().map(|r| root.join(r)).collect();
    let mut per: std::collections::HashMap<PathBuf, Vec<crate::editor::Diagnostic>> = crate::inspect::check_files(&index, &abs).into_iter().collect();
    if let Ok(mago) = crate::diagaudit::mago(&root) {
        for (p, d) in mago {
            if let Some(l) = per.get_mut(&p) {
                l.extend(d);
            }
        }
    }
    let rules = crate::diagfilter::Rules::new(&settings, Some(&root));
    let lists: Vec<Vec<crate::editor::Diagnostic>> = per.into_values().map(|l| rules.classify(l)).filter(|l| !l.is_empty()).collect();
    let n: usize = lists.iter().map(Vec::len).sum();
    let biggest = lists.iter().max_by_key(|l| l.len()).cloned().unwrap_or_default();
    report(
        &format!("Rules::classify, {n} diagnostics de {} fichiers", lists.len()),
        measure(rounds, &instr, &mut || {
            for l in &lists {
                std::hint::black_box(rules.classify(l.clone()));
            }
        }),
    );
    report(
        "Rules::shown, les mêmes",
        measure(rounds, &instr, &mut || {
            for l in &lists {
                std::hint::black_box(rules.shown(l.clone()));
            }
        }),
    );
    let (ms, mi) = measure(rounds, &instr, &mut || {
        for _ in 0..1000 {
            std::hint::black_box(rules.shown(biggest.clone()));
        }
    });
    report(&format!("Rules::shown, une image du plus chargé ({} diagnostics), pour 1000 images", biggest.len()), (ms, mi));
}

/// Le coût de l'analyse de code sur de gros fichiers PHP, un par un, étape par étape : de quoi
/// voir ce qui ne croît pas comme la taille du fichier. Chaque fichier est lu comme l'index le
/// lit (UTF-8 avec remplacement), indexé seul, puis vérifié comme le fichier affiché (ses
/// déclarations lues dans son texte). Médiane de TENET_BENCH_ROUNDS passes (3 par défaut), en
/// instructions du fil ; TENET_BENCH_OUT : les constats et les faits de chaque fichier. Un
/// dossier de la liste : ses fichiers PHP (3 Mo au plus, comme l'index). TENET_BENCH_ONLY :
/// les étapes à mesurer (début de leur nom, séparés par des virgules).
///
///   TENET_BENCH_FILES=a.php:b.php cargo test --profile fast -p tenet-app bigfile_bench -- --ignored --nocapture
#[test]
#[ignore]
fn bigfile_bench() {
    use tenet_core::{Language, apiknow, beliefs, flat::Flat, phpcheck, phpflow, phplogic, phpsec};
    let Some(files) = std::env::var_os("TENET_BENCH_FILES") else { return };
    let rounds: usize = std::env::var("TENET_BENCH_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(3);
    let only: Option<String> = std::env::var("TENET_BENCH_ONLY").ok();
    let want = |what: &str| only.as_deref().is_none_or(|o| o.split(',').any(|w| what.starts_with(w)));
    let instr = Instructions::open();
    let mut lines = Vec::new();
    // Un dossier : ses fichiers PHP, sous-dossiers compris, dans l'ordre des chemins.
    let mut paths = Vec::new();
    for p in std::env::split_paths(&files) {
        if p.is_dir() {
            let mut found = Vec::new();
            let mut todo = vec![p];
            while let Some(d) = todo.pop() {
                for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                    let q = e.path();
                    if q.is_dir() {
                        todo.push(q);
                    } else if q.extension().is_some_and(|x| x == "php") && e.metadata().is_ok_and(|m| m.len() <= 3 << 20) {
                        found.push(q);
                    }
                }
            }
            found.sort();
            paths.extend(found);
        } else {
            paths.push(p);
        }
    }
    for path in paths {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let src = text.as_bytes();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        println!("--- {name} ({} Ko, {} lignes)", text.len() / 1024, text.lines().count());
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&tenet_core::syntax::php_language()).unwrap();
        let tree = parser.parse(&text, None).unwrap();
        let flat = Flat::new(tree.root_node());
        println!("          {} nœuds nommés", flat.len());
        let step = |what: &str, f: &mut dyn FnMut()| {
            if want(what) {
                report(what, measure(rounds, &instr, f));
            }
        };
        step("analyse (Tree-sitter)", &mut || {
            std::hint::black_box(parser.parse(&text, None));
        });
        step("relevé des nœuds", &mut || {
            std::hint::black_box(Flat::new(tree.root_node()));
        });
        step("index_text", &mut || {
            std::hint::black_box(tenet_core::index::index_text(Language::Php, &text));
        });
        step("  phpcheck::declarations", &mut || {
            std::hint::black_box(phpcheck::declarations_flat(&flat, src));
        });
        step("  phptypes::extract", &mut || {
            std::hint::black_box(tenet_core::phptypes::extract_flat(&flat, src));
        });
        step("  beliefs::facts", &mut || {
            std::hint::black_box(beliefs::facts_flat(&flat, src));
        });
        step("  signatures", &mut || {
            std::hint::black_box(tenet_core::signature::signatures_flat_rets(Language::Php, &flat, src));
        });
        step("  types déclarés", &mut || {
            std::hint::black_box(tenet_core::hierarchy::type_decls_flat_with(&flat, src, None));
        });
        step("  références", &mut || {
            std::hint::black_box(tenet_core::index::references(&text));
        });
        let fi = tenet_core::index::index_text(Language::Php, &text);
        let rel = PathBuf::from(&name);
        let mut index = ProjectIndex::default();
        index.files.insert(rel.clone(), Arc::new(fi.clone()));
        if want("rebuild") {
            let t = Instant::now();
            index.rebuild();
            println!("{:>9.1} ms (écoulé)  rebuild", ms(t));
        } else {
            index.rebuild();
        }
        step("Norms::build", &mut || {
            std::hint::black_box(beliefs::Norms::build(index.files.iter().map(|(p, f)| (p.as_path(), &f.beliefs))));
        });
        let decls = fi.php.clone();
        crate::inspect::with_live_view(&index, &rel, &decls, |look| {
            let mut found = Vec::new();
            step("phpcheck::check (fichier affiché)", &mut || {
                found = phpcheck::check_flat(&flat, src, look);
            });
            step("phpcheck::check (balayage)", &mut || {
                crate::inspect::with_view(&index, |look| std::hint::black_box(phpcheck::check_flat(&flat, src, look)));
            });
            let mut each = |what: &str, f: &dyn Fn(&mut Vec<phpcheck::Finding>)| {
                step(what, &mut || {
                    let mut out = Vec::new();
                    f(&mut out);
                    std::hint::black_box(out);
                })
            };
            each("  phpflow", &|o| phpflow::check_flat(&flat, src, true, o));
            each("  phplogic", &|o| phplogic::check_flat(&flat, src, o));
            each("  apiknow", &|o| apiknow::check_flat(&flat, src, o));
            each("  beliefs::check", &|o| beliefs::check_flat(&flat, src, look.norms().unwrap(), o));
            each("  phpsec", &|o| phpsec::check_flat(&flat, src, o));
            step("diagnostics", &mut || {
                std::hint::black_box(crate::inspect::diagnostics_for_bench(&found, &text));
            });
            println!("          {} constats", found.len());
            lines.push(format!("{name}\tfaits\t{:?}", beliefs::facts_flat(&flat, src)));
            for f in &found {
                lines.push(format!("{name}\t{:?}\t{:?}\t{}\t{:?}\t{:?}", f.range, f.level, f.code, f.args, f.notes));
            }
            lines.push(format!("{name}\tindex\t{:x}", index_digest(&index)));
        });
    }
    if let Some(out) = std::env::var_os("TENET_BENCH_OUT") {
        std::fs::write(&out, lines.join("\n")).unwrap();
        println!("          {} lignes écrites", lines.len());
    }
}

/// Le coût des vérifications des gabarits (marqueurs `{nom}`, `{{…}}`, `{% … %}`…) sur les
/// fichiers d'un projet qui en déclare (`.tenet/inspections.json`), un par un : marqueurs,
/// analyse (blocs, HTML neutralisé), ce qui est tu (fait sur le fil de l'interface quand les
/// résultats d'un fichier ouvert arrivent), diagnostics. TENET_BENCH_OUT : ce que rend chaque
/// étape, pour comparer avant et après.
///
///   TENET_BENCH_TEMPLATES=/chemin/projet cargo test --profile fast -p tenet-app template_bench -- --ignored --nocapture
#[test]
#[ignore]
fn template_bench() {
    let Some(root) = std::env::var_os("TENET_BENCH_TEMPLATES").map(PathBuf::from) else { return };
    let root = root.canonicalize().unwrap();
    let rounds: usize = std::env::var("TENET_BENCH_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(3);
    let instr = Instructions::open();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&root).unwrap().filter_map(|e| Some(e.ok()?.path())).filter(|p| p.is_file()).collect();
    files.sort();
    let mut lines = Vec::new();
    for path in files {
        let Some(syntax) = crate::pagetpl::syntax_for(&root, &path) else { continue };
        let text = std::fs::read_to_string(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let markers = tenet_core::htmltpl::markers(&text, &syntax);
        println!("--- {name} ({} Ko, {} marqueurs)", text.len() / 1024, markers.len());
        report("htmltpl::markers", measure(rounds, &instr, &mut || {
            std::hint::black_box(tenet_core::htmltpl::markers(&text, &syntax));
        }));
        report("htmltpl::analyze", measure(rounds, &instr, &mut || {
            std::hint::black_box(tenet_core::htmltpl::analyze(&text, &syntax));
        }));
        report("pagetpl::quiet (fil de l'interface)", measure(rounds, &instr, &mut || {
            std::hint::black_box(crate::pagetpl::quiet(&path, &text));
        }));
        report("pagetpl::diagnostics", measure(rounds, &instr, &mut || {
            std::hint::black_box(crate::pagetpl::diagnostics(&text, &syntax));
        }));
        let a = tenet_core::htmltpl::analyze(&text, &syntax);
        lines.push(format!("{name}\t{:?}\t{:?}", a.markers, a.problems));
        lines.push(format!("{name}\t{}", a.masked));
        lines.push(format!("{name}\t{:?}", crate::pagetpl::quiet(&path, &text)));
        lines.push(format!("{name}\t{:?}", crate::pagetpl::diagnostics(&text, &syntax)));
    }
    if let Some(out) = std::env::var_os("TENET_BENCH_OUT") {
        std::fs::write(&out, lines.join("\n")).unwrap();
    }
}

/// Le coût de chaque table de `rebuild`, seule, sur un fil (temps de processeur du fil et
/// instructions, médianes de TENET_BENCH_ROUNDS passes, 7 par défaut).
///
///   TENET_BENCH_ROOT=/chemin/projet cargo test --profile fast -p tenet-app rebuild_parts_bench -- --ignored --nocapture
#[test]
#[ignore]
fn rebuild_parts_bench() {
    let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from) else { return };
    let rounds: usize = std::env::var("TENET_BENCH_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(7);
    let mut index = build(&root, &Settings::default());
    println!("{} fichiers, {} symboles, {} types", index.files.len(), index.symbols.len(), index.hierarchy.types.len());
    let instr = Instructions::open();
    report("rebuild (tous les fils)", measure(rounds, &instr, &mut || index.rebuild()));
    let files = &index.files;
    report("sorted_files", measure(rounds, &instr, &mut || drop(std::hint::black_box(sorted_files(files)))));
    let sorted = sorted_files(files);
    report("symbols", measure(rounds, &instr, &mut || drop(std::hint::black_box(build_symbols(&sorted)))));
    let symbols = build_symbols(&sorted);
    report("names", measure(rounds, &instr, &mut || drop(std::hint::black_box(names_of(&symbols)))));
    report("hierarchy", measure(rounds, &instr, &mut || drop(std::hint::black_box(build_hierarchy(files)))));
    report("sig_names", measure(rounds, &instr, &mut || drop(std::hint::black_box(build_sig_names(&sorted)))));
    report("php", measure(rounds, &instr, &mut || drop(std::hint::black_box(build_php(&sorted)))));
    report("types", measure(rounds, &instr, &mut || drop(std::hint::black_box(build_types(&sorted)))));
    report("refs", measure(rounds, &instr, &mut || drop(std::hint::black_box(build_refs(files)))));
    report("norms", measure(rounds, &instr, &mut || drop(std::hint::black_box(build_norms(files)))));
    report("clone files + stamps", measure(rounds, &instr, &mut || drop(std::hint::black_box((index.files.clone(), index.stamps.clone())))));
}

/// Un enregistrement, côté index : la nouvelle version de l'index après la réanalyse du plus
/// gros fichier PHP (la réanalyse elle-même, la même dans les deux cas, est mesurée à part).
/// A : copie des analyses et reconstruction de toutes les tables (`rebuild`, sur six fils, la
/// voie d'avant) ; B : mise à jour (`with_files`). En alternance A B A B, médianes de
/// TENET_BENCH_ROUNDS passes (11 par défaut) : temps de processeur du programme (tous les fils,
/// getrusage), temps écoulé, et le temps de libérer la version remplacée. TENET_BENCH_MEM=1 :
/// la mémoire que la nouvelle version ne partage pas avec l'ancienne.
///
///   TENET_BENCH_ROOT=/chemin/projet cargo test --profile fast -p tenet-app save_bench -- --ignored --nocapture
#[test]
#[ignore]
fn save_bench() {
    let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from) else { return };
    let rounds: usize = std::env::var("TENET_BENCH_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(11);
    let index = build(&root, &Settings::default());
    let rusage = || {
        // SAFETY: getrusage écrit dans la structure, sur la pile.
        let mut r: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
        let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
        tv(r.ru_utime) + tv(r.ru_stime)
    };
    let mem = crate::memcount::on();
    let rel = index.files.keys().filter(|p| p.extension().is_some_and(|e| e == "php")).max_by_key(|p| (std::fs::metadata(root.join(p)).map_or(0, |m| m.len()), (*p).clone())).cloned().expect("un fichier PHP");
    let text = std::fs::read_to_string(root.join(&rel)).unwrap();
    let stamp = index.stamps[&rel];
    println!("{} fichiers, {} symboles ; fichier enregistré : {} ({} Ko)", index.files.len(), index.symbols.len(), rel.display(), text.len() / 1024);
    let t = Instant::now();
    let _ = index_text(tenet_core::Language::Php, &text);
    println!("{:>9.1} ms  réanalyse du fichier (la même avant et après)", ms(t));
    let head = text.find("<?php").map_or(0, |i| i + 5);
    let scenarios: Vec<(&str, String)> = vec![
        ("texte inchangé", text.clone()),
        ("une ligne ajoutée en tête (lignes décalées)", format!("{}\n{}", &text[..head], &text[head..])),
        ("un appel ajouté à la fin (références)", format!("{text}\nappel_ajoute_par_le_banc();\n")),
        ("une fonction ajoutée (noms, signatures)", format!("{text}\nfunction ajoutee_par_le_banc() {{}}\n")),
        ("une classe ajoutée (hiérarchie)", format!("{text}\nclass AjouteeParLeBanc extends Exception {{ function run() {{}} }}\n")),
    ];
    for (what, text) in scenarios {
        let f = index_text(tenet_core::Language::Php, &text);
        let (mut a, mut b) = ((Vec::new(), Vec::new(), Vec::new(), Vec::new()), (Vec::new(), Vec::new(), Vec::new(), Vec::new()));
        for _ in 0..rounds {
            for incremental in [false, true] {
                let input = f.clone();
                let (live0, c0, t0) = (crate::memcount::live(), rusage(), Instant::now());
                let next = if incremental {
                    index.with_files(vec![(rel.clone(), Some((stamp, input)))])
                } else {
                    let mut next = ProjectIndex { files: index.files.clone(), stamps: index.stamps.clone(), vendor: index.vendor.clone(), ..Default::default() };
                    next.files.insert(rel.clone(), Arc::new(input));
                    next.stamps.insert(rel.clone(), stamp);
                    next.rebuild();
                    next
                };
                let (wall, cpu, extra) = (ms(t0), rusage() - c0, crate::memcount::live() as f64 - live0 as f64);
                let c1 = rusage();
                drop(next);
                let free = rusage() - c1;
                let out = if incremental { &mut b } else { &mut a };
                out.0.push(cpu);
                out.1.push(wall);
                out.2.push(free);
                out.3.push(extra / 1048576.0);
            }
        }
        println!("  {what} :");
        for (label, v) in [("A rebuild    ", a), ("B with_files ", b)] {
            let m = if mem { format!(", {:.1} Mo non partagés", median(v.3)) } else { String::new() };
            println!("    {label} processeur {:>7.2} ms, écoulé {:>7.2} ms, libération {:>6.2} ms{m}", median(v.0), median(v.1), median(v.2));
        }
    }
}
