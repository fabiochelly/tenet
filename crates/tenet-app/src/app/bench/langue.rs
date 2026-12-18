//! La réactivité de l'éditeur sur les fichiers d'une langue, dans leur vrai projet : ouverture
//! des onglets, défilement, frappe propre à la langue (deux-points et retour à la ligne en
//! Python, accolades en PHP), effacement, suppression et indentation de lignes, changement
//! d'onglet. Pour chaque geste : le temps des images (médiane, p95, pire) et le processeur par
//! touche de tout le processus (fils de fond compris, analyses relancées après la frappe).
//!
//!   TENET_BENCH_LANG_ROOT=projet TENET_BENCH_LANG_FILES=chemin,chemin… TENET_BENCH_ONLY=langue \
//!   TENET_BENCH_BUDGET=0 TENET_BENCH_CPU=1 cargo test --profile fast -p tenet-app bench_app -- --ignored --nocapture --test-threads=1
//!
//! Les fichiers sont relatifs au projet ; le premier reçoit la frappe. Le banc écrit dans le
//! projet (une copie : jamais l'original) seulement si l'application enregistre.

use egui::{Key, Modifiers};

use super::*;
use crate::commands::Cmd;

pub(super) fn scenarios() -> Vec<Scenario> {
    vec![Scenario { name: "langue", run }]
}

fn rusage_ms() -> f64 {
    // SAFETY: getrusage écrit dans la structure, sur la pile.
    let mut r: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
    let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
    tv(r.ru_utime) + tv(r.ru_stime)
}

/// Le temps de processeur de chaque fil vivant, par nom (chiffres finaux retirés), en ms.
fn threads() -> std::collections::HashMap<(u32, String), f64> {
    let mut out = std::collections::HashMap::new();
    for e in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
        let Ok(tid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(sched) = std::fs::read_to_string(e.path().join("schedstat")) else { continue };
        let Some(ns) = sched.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()) else { continue };
        let name = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default().trim().trim_end_matches(char::is_numeric).to_string();
        out.insert((tid, name), ns / 1e6);
    }
    out
}

/// Les fils qui ont calculé entre deux relevés (au moins 20 ms), par nom.
fn busy(a: &std::collections::HashMap<(u32, String), f64>, b: &std::collections::HashMap<(u32, String), f64>) -> String {
    let mut by: std::collections::HashMap<&str, f64> = Default::default();
    for (k, ms) in b {
        *by.entry(k.1.as_str()).or_default() += ms - a.get(k).copied().unwrap_or(0.0);
    }
    let mut v: Vec<_> = by.into_iter().filter(|x| x.1 >= 20.0).collect();
    v.sort_by(|x, y| y.1.total_cmp(&x.1));
    v.iter().map(|(n, ms)| format!("{n} {ms:.0}")).collect::<Vec<_>>().join(", ")
}

/// Les images de `label` : médiane, p95, pire (ms d'horloge) et instructions (moyenne, M).
fn times(h: &Harness, label: &str) -> String {
    let v: Vec<f64> = h.report.frames.iter().filter(|f| f.0 == label).map(|f| f.1).collect();
    let c: Vec<f64> = h.report.frames.iter().zip(&h.report.cpu).filter(|(f, _)| f.0 == label).map(|(_, c)| *c).collect();
    let i: Vec<f64> = h.report.frames.iter().zip(&h.report.instr).filter(|(f, _)| f.0 == label).map(|(_, i)| *i).collect();
    format!(
        "{} images · médiane {:.2} · p95 {:.2} · pire {:.1} ms · processeur interface Σ {:.0} ms · instructions moyenne {:.2} M",
        v.len(),
        Report::pct(v.clone(), 0.5),
        Report::pct(v.clone(), 0.95),
        Report::pct(v, 1.0),
        c.iter().sum::<f64>(),
        i.iter().sum::<f64>() / i.len().max(1) as f64,
    )
}

fn run(_c: &corpus::Corpus) -> Report {
    let Some(root) = std::env::var("TENET_BENCH_LANG_ROOT").ok().map(std::path::PathBuf::from).filter(|p| p.is_dir()) else {
        return Report { name: "langue (TENET_BENCH_LANG_ROOT absent)".into(), ..Default::default() };
    };
    let files: Vec<std::path::PathBuf> = std::env::var("TENET_BENCH_LANG_FILES").unwrap_or_default().split(',').map(|f| root.join(f)).filter(|p| p.is_file()).collect();
    if files.is_empty() {
        return Report { name: "langue (TENET_BENCH_LANG_FILES absent)".into(), ..Default::default() };
    }
    let python = files[0].extension().is_some_and(|e| e == "py");
    play("langue", &root, None, |h| {
        let mut notes = vec![format!("{} · {}", root.display(), files[0].display())];
        h.act("index");
        let until = Instant::now() + Duration::from_secs(180);
        while Instant::now() < until && (h.app.indexer.is_busy() || h.app.indexer.current().is_none()) {
            h.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(20));
        }
        h.settle(Duration::from_secs(20));

        // Les onglets, le premier en dernier (il reçoit la frappe).
        let t = rusage_ms();
        for f in files.iter().skip(1).chain(std::iter::once(&files[0])) {
            h.act("ouvrir");
            h.open(f);
            h.settle(Duration::from_secs(20));
        }
        notes.push(format!("ouvrir : {} · processus {:.0} ms", times(h, "ouvrir"), rusage_ms() - t));
        // TENET_BENCH_LANG_COUNTS=1 : les compteurs d'usages de l'onglet actif attendus (au plus
        // 10 min) avant les gestes : leur premier calcul, sur tout le projet, ne pèse pas sur eux.
        if std::env::var_os("TENET_BENCH_LANG_COUNTS").is_some() {
            h.act("compteurs");
            let (t, th, at) = (rusage_ms(), threads(), Instant::now());
            while at.elapsed() < Duration::from_secs(600) && h.app.editor().is_none_or(|t| t.nav.counts_job.is_some() || t.nav.counts.2.is_empty()) {
                h.idle(Duration::from_millis(500));
            }
            notes.push(format!("compteurs d'usages : {:.1} s · processus {:.0} ms · fils : {}", at.elapsed().as_secs_f64(), rusage_ms() - t, busy(&th, &threads())));
        }

        let p = h.editor_point();
        h.move_to(p);
        // L'atlas des glyphes chaud, comme dans une session qui dure.
        h.act("parcours");
        let pages = h.app.editor().map_or(0, |t| t.doc.len_lines()) / 20 + 1;
        h.keys(Key::PageDown, Modifiers::NONE, pages);
        h.key(Key::Home, Modifiers::COMMAND);
        h.settle(Duration::from_secs(5));

        let mut gesture = |h: &mut Harness, label: &str, keys: usize, f: &dyn Fn(&mut Harness)| {
            let t = rusage_ms();
            let th = threads();
            h.act(label);
            f(h);
            h.act(&format!("{label} (calme)"));
            // Comme la vraie boucle : les images demandées plus tard (analyses après la frappe).
            h.idle(Duration::from_secs(2));
            let cpu = rusage_ms() - t;
            notes.push(format!("{label} : {} · processus {cpu:.0} ms{}", times(h, label), if keys > 0 { format!(" ({:.2} ms par touche)", cpu / keys as f64) } else { String::new() }));
            notes.push(format!("   fils : {}", busy(&th, &threads())));
        };

        gesture(h, "sans événement", 0, &|h| {
            for _ in 0..120 {
                h.frame(Vec::new());
            }
        });
        gesture(h, "molette", 60, &|h| {
            h.wheel(-40);
            h.wheel(20);
        });
        gesture(h, "page suivante", 40, &|h| {
            h.keys(Key::PageDown, Modifiers::NONE, 30);
            h.keys(Key::PageUp, Modifiers::NONE, 10);
        });

        // Dans le corps d'une fonction, vers le tiers du fichier : en fin d'une ligne de code.
        h.act("placer");
        let mut placed = String::new();
        h.click(p);
        if let Some(t) = h.app.editor() {
            let n = t.doc.len_lines();
            let kw = if python { "def " } else { "function " };
            let f = (n / 3..n).find(|&l| t.doc.line_text(l).trim_start().starts_with(kw)).unwrap_or(0);
            let l = (f + 1..n)
                .find(|&l| {
                    let s = t.doc.line_text(l);
                    let s = s.trim_end();
                    if python { !s.trim().is_empty() && !s.ends_with(':') && !s.ends_with(',') && !s.ends_with('(') && !s.trim_start().starts_with(['"', '#', ')']) } else { s.ends_with(';') }
                })
                .unwrap_or(f);
            let end = t.doc.line_text(l).trim_end_matches(['\n', '\r']).chars().count();
            let at = t.doc.pos(l, end);
            t.doc.set_cursor(at, false);
            placed = format!("frappe à la ligne {}", l + 1);
        }
        h.settle(Duration::from_secs(5));

        let line = if python { "total = self.compute(client, 42) + len('abc')" } else { "$total = $this->compute($client, 42) + strlen('abc');" };
        gesture(h, "frappe ligne", line.chars().count() + 1, &|h| {
            h.key(Key::Enter, Modifiers::NONE);
            h.text(line);
        });
        // Un bloc : deux-points (accolade) et retour à la ligne, indentation automatique.
        let block: &[&str] = if python { &["if total > 0:", "for item in items:", "total += item.value", "return total"] } else { &["if ($total > 0) {", "foreach ($items as $item) {", "$total += $item->value;", "return $total;"] };
        gesture(h, "frappe bloc", block.iter().map(|s| s.chars().count() + 1).sum(), &|h| {
            for s in block {
                h.key(Key::Enter, Modifiers::NONE);
                h.text(s);
            }
        });
        gesture(h, "effacer", 40, &|h| {
            h.keys(Key::Backspace, Modifiers::NONE, 40);
        });
        gesture(h, "supprimer lignes", 6, &|h| {
            for _ in 0..6 {
                h.cmd(Cmd::DeleteLine);
            }
        });
        gesture(h, "indenter", 12, &|h| {
            for _ in 0..3 {
                h.keys(Key::ArrowDown, Modifiers::SHIFT, 3);
                h.key(Key::Tab, Modifiers::NONE);
                h.key(Key::Tab, Modifiers::SHIFT);
                h.key(Key::ArrowLeft, Modifiers::NONE);
            }
        });
        gesture(h, "curseur", 90, &|h| {
            h.keys(Key::ArrowDown, Modifiers::NONE, 40);
            h.keys(Key::ArrowRight, Modifiers::NONE, 10);
            h.keys(Key::ArrowUp, Modifiers::NONE, 40);
        });
        gesture(h, "annuler", 20, &|h| {
            h.keys(Key::Z, Modifiers::COMMAND, 20);
        });
        // Près d'appels de constructeurs (`super().__init__(…)` : des centaines de déclarations
        // du même nom dans le projet) : les indications des paramètres se recalculent à chaque
        // frappe.
        let ctor = if python { "super().__init__(" } else { "parent::__construct(" };
        let found = h.app.editor().and_then(|t| {
            let l = (0..t.doc.len_lines()).find(|&l| t.doc.line_text(l).contains(ctor))?;
            let end = t.doc.line_text(l).trim_end_matches(['\n', '\r']).chars().count();
            let at = t.doc.pos(l, end);
            t.doc.set_cursor(at, false);
            Some(l)
        });
        if let Some(l) = found {
            h.settle(Duration::from_secs(5));
            let line = if python { "value = self.compute(name)" } else { "$value = $this->compute($name);" };
            gesture(h, "frappe constructeurs", line.chars().count() + 1, &|h| {
                h.key(Key::Enter, Modifiers::NONE);
                h.text(line);
            });
            placed.push_str(&format!(" · constructeurs à la ligne {}", l + 1));
        }
        gesture(h, "changer d'onglet", 12, &|h| {
            for _ in 0..12 {
                h.cmd(Cmd::NextTab);
            }
        });
        notes.push(placed);
        h.report.notes = notes;
    })
}

/// TENET_BENCH_FILE=fichier TENET_BENCH_LINE=n : le temps de chaque touche d'une ligne tapée
/// en fin de la ligne n (1 = la première), analyse syntaxique comprise.
#[test]
#[ignore]
fn bench_keys() {
    let Some(file) = std::env::var_os("TENET_BENCH_FILE").map(std::path::PathBuf::from) else { return };
    let line: usize = std::env::var("TENET_BENCH_LINE").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let text = std::fs::read_to_string(&file).unwrap();
    let lang = tenet_core::Language::from_path(&file);
    let mut doc = tenet_core::Document::new(&text, lang);
    let l = line - 1;
    let end = doc.line_text(l).trim_end_matches(['\n', '\r']).chars().count();
    let at = doc.pos(l, end);
    doc.set_cursor(at, false);
    let typed = std::env::var("TENET_BENCH_TYPED").unwrap_or_else(|_| "\ntotal = self.compute(client, 42) + len('abc')".into());
    for c in typed.chars() {
        let t = Instant::now();
        doc.type_text(&c.to_string());
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        if ms > 1.0 {
            println!("{c:?} : {ms:.2} ms");
        }
    }
}

/// Pastilles d'usages masquées : un fichier Python (sans inspection du code inutilisé, qui les
/// lit aussi) ne lance aucun compte ; affichées, le compte se fait.
#[test]
fn python_usage_counts_only_when_shown() {
    let dir = std::env::temp_dir().join(format!("tenet-py-counts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a.py");
    std::fs::write(&file, "class A:\n    def run(self):\n        return 1\n\n\ndef helper():\n    return A().run()\n").unwrap();
    std::fs::write(dir.join("b.py"), "from a import A, helper\n\nA().run()\nhelper()\n").unwrap();
    for shown in [false, true] {
        let mut h = Harness::new(&dir, None);
        h.app.settings.usage_counts = shown;
        h.open(&file);
        // L'index prêt, puis deux secondes d'images (ou jusqu'aux compteurs).
        let until = Instant::now() + Duration::from_secs(30);
        let mut ready: Option<Instant> = None;
        let mut launched = false;
        while Instant::now() < until && ready.is_none_or(|r| r.elapsed() < Duration::from_secs(2)) {
            h.frame(Vec::new());
            if ready.is_none() && h.app.indexer.current().is_some() && !h.app.indexer.is_busy() {
                ready = Some(Instant::now());
            }
            let t = h.app.editor().unwrap();
            launched |= t.nav.counts_job.is_some() || !t.nav.counts.2.is_empty();
            if shown && !t.nav.counts.2.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ready.is_some(), "index jamais prêt");
        assert_eq!(launched, shown, "pastilles affichées : {shown}");
        if shown {
            let t = h.app.editor().unwrap();
            assert!(t.nav.counts.2.contains_key(&(Some("A".to_string()), "run".to_string())), "{:?}", t.nav.counts.2);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
