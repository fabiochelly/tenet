//! Banc de la recherche et de la navigation, opération par opération, sur un vrai projet (lu
//! seulement) : recherche de texte, usages (Alt-F7) à froid et à chaud, compteurs d'usages,
//! déclarations (Ctrl-B), classement des fichiers (Ctrl-Maj-N) et des symboles (Ctrl-N).
//! Chaque mesure : médiane de TENET_BENCH_ROUNDS passes (5 par défaut), en instructions
//! exécutées (fils lancés par l'opération compris : stables quelle que soit la charge de la
//! machine), en temps de processeur de tous les fils, et en temps écoulé ; avec une empreinte des
//! résultats, à comparer avant et après une optimisation.
//!
//!   TENET_BENCH_ROOT=/chemin/projet cargo test --profile fast -p tenet-app nav_bench -- --ignored --nocapture
//!
//! TENET_BENCH_STEPS=usages,grep,… : seulement ces étapes.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use tenet_core::hierarchy::Family;
use tenet_core::usages::{MemberFilter, Want};

use crate::project::ProjectIndex;
use crate::search::Hit;
use crate::settings::Settings;
use crate::usagesearch::{RefCache, Target};

/// Les instructions exécutées par ce fil et les fils qu'il lance ensuite (comptées à leur fin),
/// en espace utilisateur, d'après les compteurs du processeur (un par type de cœur).
pub(crate) struct Instructions(Vec<i32>);

impl Instructions {
    pub(crate) fn open() -> Self {
        let pmus: Vec<u64> = ["cpu", "cpu_core", "cpu_atom"].iter().filter_map(|d| std::fs::read_to_string(format!("/sys/bus/event_source/devices/{d}/type")).ok()?.trim().parse().ok()).collect();
        let fds = pmus
            .into_iter()
            .filter_map(|pmu| {
                // perf_event_attr : PERF_TYPE_HARDWARE, taille, (type du cœur << 32) |
                // PERF_COUNT_HW_INSTRUCTIONS ; drapeaux inherit, exclude_kernel, exclude_hv.
                let mut attr = [0u8; 128];
                attr[4..8].copy_from_slice(&128u32.to_ne_bytes());
                attr[8..16].copy_from_slice(&((pmu << 32) | 1).to_ne_bytes());
                attr[40..48].copy_from_slice(&((1u64 << 1) | (1u64 << 5) | (1u64 << 6)).to_ne_bytes());
                let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, -1, -1, 0u64) } as i32;
                (fd >= 0).then_some(fd)
            })
            .collect();
        Instructions(fds)
    }

    /// En millions, depuis l'ouverture.
    pub(crate) fn now(&self) -> f64 {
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

/// Le temps de processeur du processus (tous ses fils), en ms.
fn cpu_ms() -> f64 {
    unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
        tv(u.ru_utime) + tv(u.ru_stime)
    }
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// Mesure `f` `rounds` fois : (millions d'instructions, ms de processeur, ms écoulées), médianes,
/// et l'empreinte rendue (la même à chaque passe, sinon signalée).
pub(crate) fn measure(what: &str, rounds: usize, instr: &Instructions, f: &mut dyn FnMut() -> u64) {
    let (mut mi, mut cpu, mut wall) = (Vec::new(), Vec::new(), Vec::new());
    let mut prints = std::collections::BTreeSet::new();
    for _ in 0..rounds {
        let (i0, c0, t0) = (instr.now(), cpu_ms(), Instant::now());
        prints.insert(f());
        wall.push(t0.elapsed().as_secs_f64() * 1000.0);
        // Les fils lancés comptent à leur fin.
        std::thread::sleep(Duration::from_millis(20));
        mi.push(instr.now() - i0);
        cpu.push(cpu_ms() - c0);
    }
    let print = if prints.len() == 1 { format!("{:016x}", prints.first().unwrap()) } else { format!("VARIABLE ({} empreintes)", prints.len()) };
    println!("{:>9.1} M instr. {:>8.1} ms proc. {:>8.1} ms  {what}  [{print}]", median(mi), median(cpu), median(wall));
}

fn hits_print(hits: &[Hit]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    hits.len().hash(&mut h);
    for x in hits {
        (&x.path, x.line, x.col, &x.text, &x.ranges, &x.repl, x.group).hash(&mut h);
    }
    h.finish()
}

fn wait<T>(job: &crate::search::Job<T>) {
    while !job.shared.lock().unwrap().done {
        std::thread::sleep(Duration::from_micros(300));
    }
}

/// Les fonctions et méthodes PHP du projet les plus citées (par nombre de fichiers dont l'index
/// note une référence au nom) : (classe, nom, fichiers).
fn most_cited(index: &ProjectIndex, n: usize) -> Vec<(Option<String>, String, usize)> {
    let mut files_by_name: HashMap<&str, usize> = HashMap::new();
    for f in index.files.values() {
        for (name, _) in f.refs.iter() {
            *files_by_name.entry(name).or_default() += 1;
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<(Option<String>, String, usize)> = index
        .symbols
        .iter()
        .filter(|s| s.path.extension().is_some_and(|e| e == "php") && matches!(s.kind, tenet_core::index::SymbolKind::Function | tenet_core::index::SymbolKind::Method))
        .filter(|s| s.name.len() > 2 && seen.insert((s.container.clone(), s.name.clone())))
        .map(|s| (s.container.as_deref().map(String::from), s.name.to_string(), files_by_name.get(s.name.to_ascii_lowercase().as_str()).copied().unwrap_or(0)))
        .collect();
    out.sort_by(|a, b| b.2.cmp(&a.2).then(a.1.cmp(&b.1)).then(a.0.cmp(&b.0)));
    // Une fonction et des méthodes.
    let mut picked: Vec<(Option<String>, String, usize)> = out.iter().filter(|x| x.0.is_none()).take(1).cloned().collect();
    picked.extend(out.into_iter().filter(|x| x.0.is_some()).take(n.saturating_sub(1)));
    picked
}

fn target(index: &ProjectIndex, class: Option<&str>, name: &str) -> Target {
    let family = Family::Php;
    let h = &index.hierarchy;
    match class {
        Some(c) => {
            let decl = h.find_one(family, c, None).and_then(|id| h.resolve_method(id, name));
            let filter = Some(MemberFilter::new(h, family, name, decl, Some(c)));
            Target { want: Want::Member { name: name.to_string(), decl, class: Some(c.to_string()) }, family, filter }
        }
        None => Target { want: Want::Function { name: name.to_string() }, family, filter: None },
    }
}

#[test]
#[ignore]
fn nav_bench() {
    let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from) else { return };
    let root = root.canonicalize().unwrap();
    let rounds: usize = std::env::var("TENET_BENCH_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(5);
    let steps: Vec<String> = std::env::var("TENET_BENCH_STEPS").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
    let on = |s: &str| steps.is_empty() || steps.iter().any(|x| x == s);
    let settings = Settings::default();
    let instr = Instructions::open();
    let t = Instant::now();
    let index = Arc::new(crate::project::build(&root, &settings));
    println!("index : {} fichiers, {} symboles en {:.0} ms", index.files.len(), index.symbols.len(), t.elapsed().as_secs_f64() * 1000.0);

    if on("remplacer") {
        // « Tout remplacer » sur des milliers de fichiers (une copie des fichiers PHP et JS du
        // projet, refaite à chaque passe) : un fil (comme avant) puis plusieurs.
        let mut rels: Vec<&PathBuf> = index.files.keys().collect();
        rels.sort();
        let copy = std::env::temp_dir().join(format!("tenet-nav-bench-replace-{}", std::process::id()));
        let q = crate::search::Query { text: "function".into(), ..Default::default() };
        let re = q.build().unwrap();
        let fresh = || {
            let _ = std::fs::remove_dir_all(&copy);
            rels.iter()
                .map(|r| {
                    let to = copy.join(r);
                    let _ = std::fs::create_dir_all(to.parent().unwrap());
                    let _ = std::fs::copy(root.join(r), &to);
                    to
                })
                .collect::<Vec<PathBuf>>()
        };
        for (label, parallel) in [("un fil", false), ("plusieurs fils", true)] {
            let (mut mi, mut cpu, mut wall, mut prints) = (Vec::new(), Vec::new(), Vec::new(), std::collections::BTreeSet::new());
            let mut n = 0;
            for _ in 0..rounds {
                let paths = fresh();
                n = paths.len();
                let (i0, c0, t0) = (instr.now(), cpu_ms(), Instant::now());
                let got: Vec<Result<usize, ()>> = if parallel { crate::search::replace_on_disk(&paths, &re, &q, "fn") } else { paths
                        .iter()
                        .map(|path| {
                            // La boucle d'avant, fichier par fichier sur ce fil.
                            let text = std::fs::read_to_string(path).map_err(|_| ())?;
                            let n = re.find_iter(&text).count();
                            if n == 0 {
                                return Ok(0);
                            }
                            let new = re.replace_all(&text, |c: &regex::Captures| q.expand(c, "fn")).into_owned();
                            let tmp = path.with_extension("tenet-tmp");
                            let perms = std::fs::metadata(path).map(|m| m.permissions()).ok();
                            let ok = std::fs::write(&tmp, new).is_ok() && perms.is_none_or(|p| std::fs::set_permissions(&tmp, p).is_ok()) && std::fs::rename(&tmp, path).is_ok();
                            if ok { Ok(n) } else { Err(()) }
                        })
                        .collect() };
                wall.push(t0.elapsed().as_secs_f64() * 1000.0);
                std::thread::sleep(Duration::from_millis(20));
                mi.push(instr.now() - i0);
                cpu.push(cpu_ms() - c0);
                let mut h = std::collections::hash_map::DefaultHasher::new();
                got.hash(&mut h);
                for p in &paths {
                    std::fs::read(p).ok().hash(&mut h);
                }
                prints.insert(h.finish());
            }
            println!("{:>9.1} M instr. {:>8.1} ms proc. {:>8.1} ms  remplacer « function » dans {n} fichiers ({label})  [{} empreinte(s) {:x?}]", median(mi), median(cpu), median(wall), prints.len(), prints.first());
        }
        let _ = std::fs::remove_dir_all(&copy);
    }

    if on("familles") {
        let paths: Vec<&PathBuf> = index.files.keys().collect();
        measure(&format!("Language::from_path de {} chemins", paths.len()), rounds, &instr, &mut || paths.iter().filter(|p| Family::of(tenet_core::Language::from_path(p)) == Some(Family::Php)).count() as u64);
        measure(&format!("stamp de {} chemins", paths.len()), rounds, &instr, &mut || paths.iter().filter(|p| index.stamp(p).is_some()).count() as u64);
    }

    if on("filtre") {
        let (seen, missed) = crate::usagesearch::check_mentions(&index, &root);
        println!("filtre des noms cités : {seen} références, {} manquées {:?}", missed.len(), missed.iter().take(10).collect::<Vec<_>>());
    }

    if on("analyse") {
        // Le coût de l'analyse d'un fichier pour ses usages, étape par étape, sur un fil : arbre
        // (texte en corde, analyse), puis références.
        let mut rels: Vec<&PathBuf> = index.files.keys().filter(|p| p.extension().is_some_and(|e| e == "php")).collect();
        rels.sort();
        let texts: Vec<(PathBuf, String)> = rels.iter().filter_map(|r| Some(((*r).clone(), std::fs::read_to_string(root.join(r)).ok()?))).collect();
        let lang = tenet_core::Language::Php;
        let thread_instr = || {
            // Ce fil seulement.
            let i = Instructions::open();
            i
        };
        let ti = thread_instr();
        let (mut rope_i, mut parse_i, mut refs_i) = (0.0, 0.0, 0.0);
        let mut worst: Vec<(f64, PathBuf, usize)> = Vec::new();
        let mut all = std::collections::hash_map::DefaultHasher::new();
        // TENET_BENCH_REFS_OUT=<fichier> : les empreintes de chaque fichier.
        let dump_to = std::env::var_os("TENET_BENCH_REFS_OUT");
        let mut dump = dump_to.as_ref().map(|_| String::new());
        for (rel, text) in &texts {
            let a = ti.now();
            let rope = tenet_core::Rope::from_str(text);
            let b = ti.now();
            let syntax = tenet_core::syntax::Syntax::new(lang, &rope).unwrap();
            let c = ti.now();
            let fns = |n: &str| index.function_ret(n);
            let types = tenet_core::hierarchy::ProjectTypes { h: &index.hierarchy, family: Family::Php, fn_ret: &fns };
            let refs = std::hint::black_box(tenet_core::usages::file_refs(lang, syntax.tree().unwrap().root_node(), text.as_bytes(), &types));
            let d = ti.now();
            // L'empreinte des références (hors mesure), fichier par fichier : à comparer avant et
            // après un changement de l'inférence.
            let mut h = std::collections::hash_map::DefaultHasher::new();
            format!("{refs:?}").hash(&mut h);
            let fp = h.finish();
            fp.hash(&mut all);
            if let Some(out) = dump.as_mut() {
                out.push_str(&format!("{} {fp:016x}\n", rel.display()));
            }
            rope_i += b - a;
            parse_i += c - b;
            refs_i += d - c;
            worst.push((d - c, rel.clone(), text.len()));
        }
        worst.sort_by(|a, b| b.0.total_cmp(&a.0));
        println!("analyse de {} fichiers PHP : corde {rope_i:.0} M instr., arbre {parse_i:.0} M, références {refs_i:.0} M [{:016x}] ; les pires : {:?}", texts.len(), all.finish(), &worst[..worst.len().min(8)]);
        if let (Some(to), Some(text)) = (dump_to, dump) {
            std::fs::write(to, text).unwrap();
        }
    }

    if on("usages") {
        let cited = most_cited(&index, 3);
        for (class, name, files) in &cited {
            let label = match class {
                Some(c) => format!("{c}::{name}"),
                None => format!("{name}()"),
            };
            let mut n = 0;
            measure(&format!("usages à froid de {label} (cité dans {files} fichiers)"), rounds, &instr, &mut || {
                let v = crate::usagesearch::search(index.clone(), RefCache::default(), root.clone(), target(&index, class.as_deref(), name), HashMap::new(), &[], &AtomicBool::new(false));
                n = v.len();
                hits_print(&v)
            });
            println!("          {n} usages");
            let warm = RefCache::default();
            let _ = crate::usagesearch::search(index.clone(), warm.clone(), root.clone(), target(&index, class.as_deref(), name), HashMap::new(), &[], &AtomicBool::new(false));
            measure(&format!("usages à chaud de {label}"), rounds, &instr, &mut || {
                let v = crate::usagesearch::search(index.clone(), warm.clone(), root.clone(), target(&index, class.as_deref(), name), HashMap::new(), &[], &AtomicBool::new(false));
                hits_print(&v)
            });
        }
    }

    if on("compteurs") {
        // Les compteurs d'usages d'un fichier aux nombreuses méthodes (le plus gros fichier PHP).
        let biggest = index.files.iter().filter(|(p, _)| p.extension().is_some_and(|e| e == "php")).max_by_key(|(p, f)| (f.symbols.len(), (*p).clone())).map(|(p, _)| p.clone());
        if let Some(rel) = biggest {
            let decls = || -> Vec<crate::usagesearch::Counted> {
                index.files[&rel]
                    .symbols
                    .iter()
                    .filter(|s| matches!(s.kind, tenet_core::index::SymbolKind::Method | tenet_core::index::SymbolKind::Function))
                    .map(|s| crate::usagesearch::Counted { key: (s.container.clone(), s.name.clone()), target: target(&index, s.container.as_deref(), &s.name) })
                    .collect()
            };
            let n = decls().len();
            measure(&format!("compteurs d'usages à froid de {} ({n} déclarations)", rel.display()), rounds, &instr, &mut || {
                let c = crate::usagesearch::count(index.clone(), RefCache::default(), root.clone(), decls(), &[], &AtomicBool::new(false));
                let mut v: Vec<_> = c.into_iter().collect();
                v.sort();
                let mut h = std::collections::hash_map::DefaultHasher::new();
                v.hash(&mut h);
                h.finish()
            });
            // Les références du seul fichier (ce qu'un enregistrement fait recalculer) : lecture,
            // analyse, puis parcours de l'arbre seul.
            let text = std::fs::read_to_string(root.join(&rel)).unwrap();
            let lang = tenet_core::Language::from_path(&rel);
            measure(&format!("références de {} (lecture + analyse + parcours)", rel.display()), rounds, &instr, &mut || {
                crate::usagesearch::RefCache::default().get(&index, &root, &rel, None).map_or(0, |p| {
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    format!("{:?}", p.refs).hash(&mut h);
                    h.finish()
                })
            });
            measure(&format!("analyse seule de {}", rel.display()), rounds, &instr, &mut || {
                let rope = tenet_core::Rope::from_str(&text);
                tenet_core::syntax::Syntax::new(lang, &rope).and_then(|s| s.tree().map(|t| t.root_node().child_count() as u64)).unwrap_or(0)
            });
            {
                let rope = tenet_core::Rope::from_str(&text);
                let syntax = tenet_core::syntax::Syntax::new(lang, &rope).unwrap();
                let tree = syntax.tree().unwrap();
                let fns = |n: &str| index.function_ret(n);
                let types = tenet_core::hierarchy::ProjectTypes { h: &index.hierarchy, family: Family::Php, fn_ret: &fns };
                measure(&format!("parcours seul de {}", rel.display()), rounds, &instr, &mut || {
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    format!("{:?}", tenet_core::usages::file_refs(lang, tree.root_node(), text.as_bytes(), &types)).hash(&mut h);
                    h.finish()
                });
            }
            // À chaud : les références de tous les fichiers déjà gardées (le recalcul après un
            // enregistrement, à un fichier près).
            let warm = RefCache::default();
            let _ = crate::usagesearch::count(index.clone(), warm.clone(), root.clone(), decls(), &[], &AtomicBool::new(false));
            measure(&format!("compteurs d'usages à chaud de {} ({n} déclarations)", rel.display()), rounds, &instr, &mut || {
                let c = crate::usagesearch::count(index.clone(), warm.clone(), root.clone(), decls(), &[], &AtomicBool::new(false));
                let mut v: Vec<_> = c.into_iter().collect();
                v.sort();
                let mut h = std::collections::hash_map::DefaultHasher::new();
                v.hash(&mut h);
                h.finish()
            });
        }
    }

    if on("grep") {
        let ctx = egui::Context::default();
        let queries: Vec<String> = std::env::var("TENET_BENCH_QUERIES").map(|q| q.split(',').map(str::to_string).collect()).unwrap_or_else(|_| ["function", "e", "load_clients", "zzqqxxnotfound"].map(String::from).to_vec());
        for q in &queries {
            for (label, query, replace) in [
                ("texte", crate::search::Query { text: q.clone(), ..Default::default() }, None),
                ("regex+remplacement", crate::search::Query { text: format!("{}(.)", regex::escape(q)), regex: true, ..Default::default() }, Some("<$1>")),
            ] {
                let mut n = 0;
                measure(&format!("recherche « {q} » {label}"), rounds, &instr, &mut || {
                    let job = crate::search::grep_query(&ctx, &root, &query, replace, None, &settings, &[]);
                    wait(&job);
                    let s = job.shared.lock().unwrap();
                    n = s.items.len();
                    hits_print(&s.items)
                });
                println!("          {n} résultats");
            }
        }
    }

    if on("declaration") {
        // Ctrl-B : les déclarations de chaque nom de symbole distinct (un sur cinquante).
        let names: Vec<String> = index.symbols.iter().step_by(50).map(|s| s.name.to_string()).collect();
        measure(&format!("lookup de {} noms", names.len()), rounds, &instr, &mut || {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for n in &names {
                for s in index.lookup(n) {
                    (&s.name, &s.path, s.line).hash(&mut h);
                }
            }
            h.finish()
        });
        measure(&format!("lookup (parcours) de {} noms", names.len()), rounds, &instr, &mut || {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for n in &names {
                for s in index.lookup_linear(n) {
                    (&s.name, &s.path, s.line).hash(&mut h);
                }
            }
            h.finish()
        });
        measure(&format!("declared de {} noms", names.len()), rounds, &instr, &mut || {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for n in &names {
                for s in index.declared(n) {
                    (&s.name, &s.path, s.line).hash(&mut h);
                }
            }
            h.finish()
        });
    }

    if on("fichiers") {
        // Ctrl-Maj-N : la liste des fichiers, puis le classement de chaque requête tapée.
        let ctx = egui::Context::default();
        let mut files: Vec<String> = Vec::new();
        measure("liste des fichiers", rounds, &instr, &mut || {
            let job = crate::search::list_files(&ctx, &root, &settings, &[]);
            wait(&job);
            files = job.shared.lock().unwrap().items.clone();
            files.len() as u64
        });
        files.sort();
        for q in ["c", "cl", "client", "clientsphp", "zzqq"] {
            measure(&format!("classement de {} fichiers pour « {q} »", files.len()), rounds, &instr, &mut || {
                let mut scored: Vec<(i64, usize)> = files.iter().enumerate().filter_map(|(k, p)| crate::search::fuzzy_score(p, q).map(|s| (s, k))).collect();
                scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                scored.truncate(200);
                let mut h = std::collections::hash_map::DefaultHasher::new();
                scored.hash(&mut h);
                h.finish()
            });
        }
    }

    if on("symboles") {
        for q in ["g", "get", "getcl", "zzqq"] {
            measure(&format!("Ctrl-N : {} symboles pour « {q} »", index.symbols.len()), rounds, &instr, &mut || {
                let mut scored: Vec<(i64, usize)> = index.symbols.iter().enumerate().filter_map(|(i, s)| crate::search::symbol_score(&s.name, q).map(|sc| (sc, i))).collect();
                scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                scored.truncate(200);
                let mut h = std::collections::hash_map::DefaultHasher::new();
                scored.hash(&mut h);
                h.finish()
            });
            // La requête préparée une fois, comme dans Ctrl-N : même empreinte.
            measure(&format!("Ctrl-N (requête préparée) : {} symboles pour « {q} »", index.symbols.len()), rounds, &instr, &mut || {
                let sq = crate::search::SymbolQuery::new(q);
                let mut scored: Vec<(i64, usize)> = index.symbols.iter().enumerate().filter_map(|(i, s)| sq.score(&s.name).map(|sc| (sc, i))).collect();
                scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                scored.truncate(200);
                let mut h = std::collections::hash_map::DefaultHasher::new();
                scored.hash(&mut h);
                h.finish()
            });
        }
    }
    let _ = Path::new("");
}

/// Les compteurs d'usages au-dessus des déclarations de fichiers donnés, comme l'éditeur les
/// calcule à l'ouverture (`app/nav.rs`) : la structure du fichier, les cibles (héritage, filtre
/// des receveurs), puis le compte sur tout le projet, cache des références vide. Une passe
/// par fichier : instructions (tous les fils), processeur, temps écoulé, et l'empreinte des
/// comptes ; TENET_BENCH_OUT : chaque compte, pour comparer avant et après.
///
///   TENET_BENCH_ROOT=/chemin/projet TENET_BENCH_FILES=a.py,b/c.py cargo test --profile fast -p tenet-app counts_bench -- --ignored --nocapture
#[test]
#[ignore]
fn counts_bench() {
    use tenet_core::outline::ItemKind;
    let (Some(root), Ok(files)) = (std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from), std::env::var("TENET_BENCH_FILES")) else { return };
    let root = root.canonicalize().unwrap();
    let t = Instant::now();
    let index = Arc::new(crate::project::build(&root, &Settings::default()));
    println!("index : {} fichiers en {} ms", index.files.len(), t.elapsed().as_millis());
    let instr = Instructions::open();
    let mut out = String::new();
    for rel in files.split(',').map(PathBuf::from) {
        let text = std::fs::read_to_string(root.join(&rel)).unwrap();
        let lang = tenet_core::Language::from_path(&rel);
        let Some(family) = Family::of(lang) else { continue };
        let rope = tenet_core::Rope::from_str(&text);
        let syntax = tenet_core::syntax::Syntax::new(lang, &rope).unwrap();
        let outline = tenet_core::outline::outline(&syntax, &rope);
        // Comme `app::nav::outline_items`.
        let mut items: Vec<(bool, String, Option<String>)> = Vec::new();
        let mut classes: Vec<(String, usize)> = Vec::new();
        for it in &outline {
            while classes.last().is_some_and(|(_, d)| *d >= it.depth) {
                classes.pop();
            }
            let container = classes.last().map(|(n, _)| n.clone());
            match it.kind {
                ItemKind::Class => {
                    items.push((true, it.name.clone(), None));
                    classes.push((it.name.clone(), it.depth));
                }
                ItemKind::Method => items.push((false, it.name.clone(), container)),
                _ => {}
            }
        }
        let free: Vec<String> = outline.iter().filter(|i| i.kind == ItemKind::Function && i.depth == 0).map(|i| i.name.clone()).collect();
        let decls = || {
            let h = &index.hierarchy;
            let mut decls = Vec::new();
            for (is_class, name, container) in &items {
                let target = if *is_class {
                    Target { want: Want::Class { name: name.clone() }, family, filter: None }
                } else if let Some(c) = container {
                    let id = h.find_one(family, c, Some(rel.as_path()));
                    let decl = id.and_then(|id| h.resolve_method(id, name));
                    let filter = Some(MemberFilter::new(h, family, name, decl, Some(c)));
                    Target { want: Want::Member { name: name.clone(), decl, class: Some(c.clone()) }, family, filter }
                } else {
                    continue;
                };
                decls.push(crate::usagesearch::Counted { key: (container.clone(), name.clone()), target });
            }
            for name in &free {
                decls.push(crate::usagesearch::Counted { key: (None, name.clone()), target: Target { want: Want::Function { name: name.clone() }, family, filter: None } });
            }
            decls
        };
        let n = decls().len();
        measure(&format!("cibles de {} ({n} déclarations)", rel.display()), 1, &instr, &mut || decls().len() as u64);
        let mut counts = Vec::new();
        measure(&format!("compteurs d'usages de {}", rel.display()), 1, &instr, &mut || {
            let c = crate::usagesearch::count(index.clone(), RefCache::default(), root.clone(), decls(), &[], &AtomicBool::new(false));
            counts = c.into_iter().collect::<Vec<_>>();
            counts.sort();
            let mut h = std::collections::hash_map::DefaultHasher::new();
            counts.hash(&mut h);
            h.finish()
        });
        for ((c, name), k) in &counts {
            out.push_str(&format!("{} {}::{name} {k}\n", rel.display(), c.as_deref().unwrap_or("")));
        }
    }
    if let Some(o) = std::env::var_os("TENET_BENCH_OUT") {
        std::fs::write(o, out).unwrap();
    }
}
