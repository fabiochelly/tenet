//! Banc de tenet-mago, lancé comme le fait l'IDE (mêmes arguments, même protocole) : mémoire,
//! temps de la première analyse, temps de réponse à une modification, processeur et défauts de page.
//!
//!   TENET_BENCH_ROOT=/chemin/projet TENET_MAGO_BINS=/a/tenet-mago,/b/tenet-mago \
//!     cargo test --profile fast -p tenet-app mago_bench -- --ignored --nocapture
//!
//! Variables :
//! - TENET_MAGO_BINS : un ou plusieurs programmes, séparés par des virgules, lancés à tour de rôle
//!   à chaque passe (la charge de la machine pèse ainsi autant sur chacun) ;
//! - TENET_BENCH_ROUNDS : nombre de passes (3 par défaut) ; le rapport donne les médianes ;
//! - TENET_BENCH_EDITS : fichiers modifiés, relatifs à la racine, séparés par des virgules (défaut :
//!   trois fichiers de Laravel, l'un très utilisé, un moyen, un test) ;
//! - TENET_BENCH_PAUSE : pause avant chaque modification, en ms (3000 par défaut : tenet-mago
//!   est alors au calme, comme entre deux frappes espacées) ;
//! - TENET_BENCH_KIND : la modification faite à chaque fichier : `signature` (défaut, une méthode
//!   publique ajoutée), `body` (une ligne ajoutée dans le corps de la dernière méthode : une frappe
//!   qui ne change aucune signature) ou `broken` (la même ligne inachevée, `strlen(` : le texte ne
//!   se lit plus, comme au milieu d'une frappe) ;
//! - TENET_BENCH_OUT : dossier où écrire, par programme et par passe, tous les constats reçus
//!   (au départ, puis après chaque modification), triés : deux programmes équivalents y écrivent
//!   les mêmes fichiers.
//!
//! Chaque modification ajoute une méthode publique avant la dernière accolade du fichier (la
//! signature de la classe change, ses dépendants sont réanalysés), puis le texte d'origine est
//! renvoyé. Le projet n'est que lu : les textes passent par l'entrée de tenet-mago, comme ceux d'un
//! éditeur.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Pss et Rss (Kio) d'un processus, d'après /proc/<pid>/smaps_rollup.
fn smaps(pid: u32) -> Option<(u64, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    let field = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)).and_then(|v| v.split_whitespace().next()?.parse().ok());
    Some((field("Pss:")?, field("Rss:")?))
}

/// Temps de processeur (user + sys, ms), défauts de page mineurs et majeurs.
fn stat(pid: u32) -> (u64, u64, u64) {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    // Après le nom entre parenthèses : état (3), … minflt (10), majflt (12), utime (14), stime (15).
    let rest = text.rsplit_once(')').map_or("", |(_, r)| r);
    let f: Vec<u64> = rest.split_whitespace().map(|v| v.parse().unwrap_or(0)).collect();
    let tick = 1000 / 100;
    let get = |n: usize| f.get(n - 3).copied().unwrap_or(0);
    ((get(14) + get(15)) * tick, get(10), get(12))
}

#[derive(Default, Clone)]
struct Run {
    ready_ms: f64,
    first_ms: f64,
    first_cpu: u64,
    first_minflt: u64,
    edit_ms: Vec<f64>,
    edits_cpu: u64,
    idle_cpu: u64,
    total_cpu: u64,
    minflt: u64,
    majflt: u64,
    peak_pss: u64,
    peak_rss: u64,
    rest_pss: u64,
    rest_rss: u64,
    ready_pss: u64,
    first_pss: u64,
    edits_pss: u64,
}

/// Les constats reçus, par chemin : le dernier envoi d'un fichier remplace le précédent.
type State = BTreeMap<String, Vec<Value>>;

fn dump(state: &State) -> String {
    let mut out = String::new();
    for (path, issues) in state {
        let mut lines: Vec<String> = issues.iter().map(|i| i.to_string()).collect();
        lines.sort();
        for l in lines {
            out.push_str(path);
            out.push('\t');
            out.push_str(&l);
            out.push('\n');
        }
    }
    out
}

fn run(bin: &Path, root: &Path, edits: &[String], pause: u64, out: Option<(PathBuf, String)>) -> Run {
    let mut child = std::process::Command::new(bin)
        .arg(root)
        .args(["--ignore", &crate::lint::MAGO_IGNORED.join(",")])
        .args(crate::magod::project_args(root))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("tenet-mago");
    let started = Instant::now();
    let pid = child.id();
    let mut stdin = child.stdin.take().unwrap();
    let (tx, rx) = mpsc::channel::<Value>();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            if tx.send(v).is_err() {
                break;
            }
        }
    });
    // Relevé de la mémoire toutes les 20 ms : le pic.
    let stop = Arc::new(AtomicBool::new(false));
    let peak_pss = Arc::new(AtomicU64::new(0));
    let peak_rss = Arc::new(AtomicU64::new(0));
    let sampler = {
        let (stop, peak_pss, peak_rss) = (stop.clone(), peak_pss.clone(), peak_rss.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Some((pss, rss)) = smaps(pid) {
                    peak_pss.fetch_max(pss, Ordering::Relaxed);
                    peak_rss.fetch_max(rss, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    let mut state = State::new();
    let mut dumps = String::new();
    let mut r = Run::default();
    // Attend « done » (ou « ready ») en rangeant les constats reçus.
    let wait = |rx: &mpsc::Receiver<Value>, state: &mut State, key: &str| -> Value {
        loop {
            let v = rx.recv_timeout(Duration::from_secs(600)).expect("tenet-mago muet");
            if let Some(p) = v.get("path").and_then(Value::as_str) {
                let issues = v["issues"].as_array().cloned().unwrap_or_default();
                if issues.is_empty() {
                    state.remove(p);
                } else {
                    state.insert(p.to_string(), issues);
                }
            } else if v.get("error").is_some() {
                panic!("tenet-mago : {v}");
            } else if v.get(key).is_some() {
                return v;
            }
        }
    };
    let send = |stdin: &mut std::process::ChildStdin, v: Value| {
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    };
    wait(&rx, &mut state, "ready");
    r.ready_ms = started.elapsed().as_secs_f64() * 1000.0;
    r.ready_pss = smaps(pid).map_or(0, |m| m.0);
    // Une relecture sans changement : « done » arrive après tous les constats du premier passage.
    let first = root.join(&edits[0]);
    send(&mut stdin, json!({"path": first}));
    wait(&rx, &mut state, "done");
    r.first_ms = started.elapsed().as_secs_f64() * 1000.0;
    (r.first_cpu, r.first_minflt, _) = stat(pid);
    r.first_pss = smaps(pid).map_or(0, |m| m.0);
    dumps.push_str("== départ\n");
    dumps.push_str(&dump(&state));
    for rel in edits {
        let path = root.join(rel);
        let text = std::fs::read_to_string(&path).expect("fichier à modifier");
        let cut = text.rfind('}').expect("accolade");
        let kind = std::env::var("TENET_BENCH_KIND").unwrap_or_default();
        let changed = if kind == "body" || kind == "broken" {
            // Avant l'accolade qui ferme la dernière méthode.
            let cut = text[..cut].rfind('}').expect("accolade de méthode");
            let line = if kind == "body" { "strlen(1);" } else { "strlen(" };
            format!("{}    $tenetBenchProbe = {line}\n    {}", &text[..cut], &text[cut..])
        } else {
            format!("{}\n    public function tenetBenchProbe(): int\n    {{\n        return strlen(1);\n    }}\n{}", &text[..cut], &text[cut..])
        };
        for (label, body) in [("modifié", changed), ("rétabli", text)] {
            std::thread::sleep(Duration::from_millis(pause));
            let t = Instant::now();
            send(&mut stdin, json!({"path": path, "text": body}));
            wait(&rx, &mut state, "done");
            r.edit_ms.push(t.elapsed().as_secs_f64() * 1000.0);
            dumps.push_str(&format!("== {rel} {label}\n"));
            dumps.push_str(&dump(&state));
        }
    }
    let (cpu, _, _) = stat(pid);
    r.edits_pss = smaps(pid).map_or(0, |m| m.0);
    r.edits_cpu = cpu - r.first_cpu;
    // Au repos : 6 s (trois relectures des dates sur minuterie).
    std::thread::sleep(Duration::from_secs(6));
    (r.total_cpu, r.minflt, r.majflt) = stat(pid);
    r.idle_cpu = r.total_cpu - cpu;
    (r.rest_pss, r.rest_rss) = smaps(pid).unwrap_or_default();
    stop.store(true, Ordering::Relaxed);
    sampler.join().unwrap();
    r.peak_pss = peak_pss.load(Ordering::Relaxed);
    r.peak_rss = peak_rss.load(Ordering::Relaxed);
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    if let Some((dir, name)) = out {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), dumps).unwrap();
    }
    r
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    if v.is_empty() { 0.0 } else { v[v.len() / 2] }
}

#[test]
#[ignore]
fn mago_bench() {
    let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from) else { return };
    let root = root.canonicalize().unwrap();
    let bins: Vec<PathBuf> = std::env::var("TENET_MAGO_BINS").expect("TENET_MAGO_BINS").split(',').map(PathBuf::from).collect();
    let rounds: usize = std::env::var("TENET_BENCH_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(3);
    let edits: Vec<String> = std::env::var("TENET_BENCH_EDITS")
        .unwrap_or_else(|_| "src/Illuminate/Support/Str.php,src/Illuminate/Mail/Mailable.php,tests/Support/SupportStrTest.php".into())
        .split(',')
        .map(str::to_owned)
        .collect();
    let pause: u64 = std::env::var("TENET_BENCH_PAUSE").ok().and_then(|r| r.parse().ok()).unwrap_or(3000);
    let out = std::env::var_os("TENET_BENCH_OUT").map(PathBuf::from);
    let mut runs: Vec<Vec<Run>> = vec![Vec::new(); bins.len()];
    for round in 0..rounds {
        for (i, bin) in bins.iter().enumerate() {
            let r = run(bin, &root, &edits, pause, out.clone().map(|d| (d, format!("{i}-{round}.txt"))));
            println!(
                "passe {round} programme {i} : prêt {:.0} ms, premier passage {:.0} ms ({} ms CPU), modifications {:?} ms, pic {} Mo PSS, repos {} Mo PSS",
                r.ready_ms,
                r.first_ms,
                r.first_cpu,
                r.edit_ms.iter().map(|m| m.round() as u64).collect::<Vec<_>>(),
                r.peak_pss / 1024,
                r.rest_pss / 1024
            );
            runs[i].push(r);
        }
    }
    println!("\nMédianes sur {rounds} passes ({})", root.display());
    for (i, bin) in bins.iter().enumerate() {
        let rs = &runs[i];
        let m = |f: &dyn Fn(&Run) -> f64| median(rs.iter().map(f).collect());
        let edit = |k: usize| median(rs.iter().map(|r| r.edit_ms.get(k).copied().unwrap_or(0.0)).collect());
        println!("[{i}] {}", bin.display());
        println!("  prêt {:.0} ms ; premier passage complet {:.0} ms ; processeur du premier passage {:.0} ms", m(&|r| r.ready_ms), m(&|r| r.first_ms), m(&|r| r.first_cpu as f64));
        println!(
            "  réponses (modifié, rétabli par fichier) : {:?} ms ; processeur des modifications {:.0} ms ; au repos 6 s {:.0} ms",
            (0..edits.len() * 2).map(|k| edit(k).round() as u64).collect::<Vec<_>>(),
            m(&|r| r.edits_cpu as f64),
            m(&|r| r.idle_cpu as f64)
        );
        println!(
            "  mémoire (Mo) : PSS au « prêt » {:.0}, après le premier passage {:.0}, après les modifications {:.0}, pic PSS {:.0} / RSS {:.0}, repos PSS {:.0} / RSS {:.0}",
            m(&|r| r.ready_pss as f64) / 1024.0,
            m(&|r| r.first_pss as f64) / 1024.0,
            m(&|r| r.edits_pss as f64) / 1024.0,
            m(&|r| r.peak_pss as f64) / 1024.0,
            m(&|r| r.peak_rss as f64) / 1024.0,
            m(&|r| r.rest_pss as f64) / 1024.0,
            m(&|r| r.rest_rss as f64) / 1024.0
        );
        println!("  défauts de page : premier passage {:.0}, en tout {:.0} (majeurs {:.0}) ; processeur total {:.0} ms", m(&|r| r.first_minflt as f64), m(&|r| r.minflt as f64), m(&|r| r.majflt as f64), m(&|r| r.total_cpu as f64));
    }
}
