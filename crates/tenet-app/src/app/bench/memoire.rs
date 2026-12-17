//! Relevé de la mémoire : à qui elle va, sur un vrai projet, après l'ouverture puis après un
//! long usage simulé (des dizaines d'onglets ouverts et fermés, recherches, Ctrl-N, usages,
//! changements de projet), et ce qui reste retenu par l'allocateur une fois libéré.
//!
//!   TENET_BENCH_MEM=1 TENET_BENCH_PROJECT=<projet> cargo test --profile fast -p tenet-app \
//!     bench_memoire -- --ignored --nocapture --test-threads=1
//!
//! TENET_BENCH_MEM=1 fait compter les octets vivants par l'allocateur des essais (voir
//! `memcount`), Tree-sitter compris. Chaque relevé donne : les octets vivants (« vivant »), la
//! mémoire résidente du processus et sa part anonyme, ce que mimalloc a engagé, et le tas de
//! glibc (ce qui ne passe pas par mimalloc : scanners des grammaires, bibliothèques C). À la
//! fin, la répartition : chaque partie de l'application est libérée l'une après l'autre, et
//! les octets rendus sont comptés (une partie partagée avec une autre compte chez la dernière
//! libérée). TENET_BENCH_TOURS=n : tours d'usage (3 par défaut) ; la croissance d'un tour à
//! l'autre signale une fuite. TENET_BENCH_OTHER=dossier : l'autre projet (défaut : les sources
//! de tenet-core, copiées).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Key, Modifiers};

use super::{Harness, Tab};
use crate::commands::Cmd;

unsafe extern "C" {
    fn mi_process_info(elapsed: *mut usize, user: *mut usize, system: *mut usize, rss: *mut usize, peak_rss: *mut usize, commit: *mut usize, peak_commit: *mut usize, faults: *mut usize);
    fn mi_collect(force: bool);
}

const MB: f64 = 1024.0 * 1024.0;

fn status(key: &str) -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find_map(|l| l.strip_prefix(key)).and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok()).map_or(0.0, |k| k / 1024.0)
}

/// Les fils du processus par nom, les plus nombreux d'abord.
fn threads() -> String {
    let mut by: std::collections::BTreeMap<String, usize> = Default::default();
    for e in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
        let name = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default();
        *by.entry(name.trim().to_string()).or_default() += 1;
    }
    let mut v: Vec<(String, usize)> = by.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v.iter().map(|(n, k)| format!("{n} ×{k}")).collect::<Vec<_>>().join(", ")
}

/// La mémoire résidente par sorte de projection (/proc/self/smaps) : fichiers, tas de glibc,
/// piles, projections anonymes rangées par taille réservée (les zones de mimalloc sont grandes).
fn smaps() -> String {
    let text = std::fs::read_to_string("/proc/self/smaps").unwrap_or_default();
    let mut by: std::collections::BTreeMap<String, (f64, usize)> = Default::default();
    let mut kind = String::new();
    for l in text.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.first().is_some_and(|a| a.contains('-') && a.chars().all(|c| c.is_ascii_hexdigit() || c == '-')) {
            let (a, b) = f[0].split_once('-').unwrap_or(("0", "0"));
            let size = usize::from_str_radix(b, 16).unwrap_or(0).saturating_sub(usize::from_str_radix(a, 16).unwrap_or(0));
            kind = match f.get(5) {
                Some(n) if n.starts_with('/') => "fichiers".into(),
                Some(n) => (*n).to_string(),
                None if size >= 64 << 20 => "anonyme ≥ 64 Mo".into(),
                None if size >= 8 << 20 => "anonyme 8 à 64 Mo".into(),
                None if size >= 1 << 20 => "anonyme 1 à 8 Mo".into(),
                None => "anonyme < 1 Mo".into(),
            };
            by.entry(kind.clone()).or_default().1 += 1;
        } else if let Some(v) = l.strip_prefix("Rss:") {
            by.entry(kind.clone()).or_default().0 += v.trim().trim_end_matches("kB").trim().parse::<f64>().unwrap_or(0.0) / 1024.0;
        }
    }
    let mut v: Vec<(String, (f64, usize))> = by.into_iter().filter(|x| x.1.0 >= 0.5).collect();
    v.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    v.iter().map(|(k, (mb, n))| format!("{k} {mb:.0} Mo ({n})")).collect::<Vec<_>>().join(", ")
}

/// Une ligne de relevé.
fn snap(label: &str) -> String {
    let (mut commit, mut z) = (0usize, 0usize);
    // SAFETY: mimalloc écrit dans ces entiers.
    unsafe { mi_process_info(&mut z, &mut z, &mut z, &mut z, &mut z, &mut commit, &mut z, &mut z) };
    // SAFETY: lecture des compteurs de glibc.
    let mi = unsafe { libc::mallinfo2() };
    let line = format!(
        "{label:<46} vivant {:>6.1} Mo (pic {:>6.1}) · résident {:>6.1} Mo (anonyme {:>6.1}) · mimalloc engagé {:>6.1} Mo · glibc utilisé {:>5.1} Mo, libre gardé {:>5.1} Mo · {:.0} fils",
        crate::memcount::live() as f64 / MB,
        crate::memcount::peak() as f64 / MB,
        status("VmRSS:"),
        status("RssAnon:"),
        commit as f64 / MB,
        (mi.uordblks + mi.hblkhd) as f64 / MB,
        mi.fordblks as f64 / MB,
        status("Threads:") * 1024.0,
    );
    crate::memcount::reset_peak();
    line
}

/// Des images jusqu'à `cond` (au plus `max`), puis jusqu'au calme.
fn wait(h: &mut Harness, max: Duration, cond: impl Fn(&mut Harness) -> bool) {
    let until = Instant::now() + max;
    while !cond(h) && Instant::now() < until {
        h.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(8));
    }
    h.settle(Duration::from_secs(10));
}

fn copy(src: &Path, dst: &Path) {
    let _ = std::fs::remove_dir_all(dst);
    let ok = std::process::Command::new("cp").arg("-a").arg(src).arg(dst).status().is_ok_and(|s| s.success());
    assert!(ok, "copie de {} impossible", src.display());
}

/// Les fichiers de code du projet (PHP et JS), les plus gros d'abord.
fn code_files(root: &Path) -> Vec<PathBuf> {
    let mut v: Vec<(u64, PathBuf)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
                    stack.push(p);
                }
            } else if p.extension().is_some_and(|x| x == "php" || x == "js") && !p.to_string_lossy().contains(".min.") {
                v.push((p.metadata().map_or(0, |m| m.len()), p));
            }
        }
    }
    v.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    v.into_iter().map(|x| x.1).collect()
}

fn editor_tabs(h: &Harness) -> usize {
    h.app.tabs.iter().filter(|t| matches!(t, Tab::Editor(_))).count()
}

/// Un tour d'usage : `n` fichiers ouverts (dix onglets au plus, les plus anciens fermés), un
/// peu de frappe, recherches dans le projet, Ctrl-N, usages, puis l'autre projet et retour.
fn round(h: &mut Harness, files: &[PathBuf], root: &Path, other: &Path) {
    let p = h.editor_point();
    for (k, f) in files.iter().enumerate() {
        h.act("ouvrir");
        h.open(f);
        h.settle(Duration::from_secs(5));
        if k % 4 == 0 {
            h.act("frappe");
            h.move_to(p);
            h.click(p);
            h.text("$x = 1;");
            h.keys(Key::Z, Modifiers::COMMAND, 2);
        }
        while editor_tabs(h) > 10 {
            h.act("fermer");
            h.app.active = h.app.tabs.iter().position(|t| matches!(t, Tab::Editor(_))).unwrap_or(0);
            h.cmd(Cmd::CloseTab);
            h.settle(Duration::from_secs(2));
        }
    }
    for q in ["function", "client", "SELECT"] {
        h.act("recherche");
        h.cmd(Cmd::FindInProject);
        h.text(q);
        wait(h, Duration::from_secs(30), |h| matches!(&h.app.overlay, super::Overlay::FindFiles(f) if f.done() && f.count() > 0));
        h.key(Key::Escape, Modifiers::NONE);
    }
    // Un onglet de résultats (Ctrl-Entrée), puis fermé.
    h.act("onglet de résultats");
    h.cmd(Cmd::FindInProject);
    h.text("return");
    wait(h, Duration::from_secs(30), |h| matches!(&h.app.overlay, super::Overlay::FindFiles(f) if f.done() && f.count() > 0));
    h.key(Key::Enter, Modifiers::COMMAND);
    h.settle(Duration::from_secs(5));
    if matches!(h.app.tabs.get(h.app.active), Some(Tab::Search(_))) {
        h.cmd(Cmd::CloseTab);
    }
    h.act("Ctrl-N");
    h.cmd(Cmd::GotoSymbol);
    h.text("client");
    h.settle(Duration::from_secs(3));
    h.key(Key::Escape, Modifiers::NONE);
    // Les usages du mot sous le curseur, dans le premier fichier.
    h.act("usages");
    let ctx = h.ctx.clone();
    h.app.open(&ctx, &files[0], Some((10, 12)));
    h.frame(Vec::new());
    h.cmd(Cmd::FindUsages);
    wait(h, Duration::from_secs(30), |h| match h.app.tabs.get(h.app.active) {
        Some(Tab::Search(s)) => s.job.shared.lock().unwrap().done,
        _ => true,
    });
    if matches!(h.app.tabs.get(h.app.active), Some(Tab::Search(_))) {
        h.cmd(Cmd::CloseTab);
    }
    for to in [other, root] {
        h.act("changer de projet");
        h.app.pending_project = Some(to.to_path_buf());
        h.frame(Vec::new());
        wait(h, Duration::from_secs(60), |h| h.app.indexer.current().is_some() && !h.app.indexer.is_busy());
    }
}

/// Libère une partie de l'application : les octets rendus.
fn part(out: &mut Vec<(String, f64)>, label: &str, f: impl FnOnce()) {
    let before = crate::memcount::live() as f64;
    f();
    out.push((label.to_string(), (before - crate::memcount::live() as f64) / MB));
}

/// La répartition de la mémoire vivante : l'application défaite morceau par morceau.
fn census(mut h: Harness, lines: &mut Vec<String>) {
    let total = crate::memcount::live() as f64 / MB;
    let mut out: Vec<(String, f64)> = Vec::new();
    let app = &mut h.app;
    // Les onglets, un par un : l'éditeur (vue et caches) puis son document.
    let tabs = std::mem::take(&mut app.tabs);
    let (mut views, mut docs, mut rest, mut other) = (0.0, 0.0, 0.0, 0.0);
    let mut n = 0;
    for t in tabs {
        match t {
            Tab::Editor(mut e) => {
                n += 1;
                let b = crate::memcount::live() as f64;
                e.timeline = None;
                e.blame = None;
                e.git_base = None;
                e.git_changes = Default::default();
                e.git_job = None;
                e.syntax = Default::default();
                e.sigs = Default::default();
                e.sigs_job = None;
                e.scopes = Default::default();
                let a = crate::memcount::live() as f64;
                rest += (b - a) / MB;
                let doc = std::mem::replace(&mut e.doc, tenet_core::Document::new("", tenet_core::Language::Plain));
                drop(e);
                let b = crate::memcount::live() as f64;
                views += (a - b) / MB;
                drop(doc);
                docs += (b - crate::memcount::live() as f64) / MB;
            }
            t => {
                let b = crate::memcount::live() as f64;
                drop(t);
                other += (b - crate::memcount::live() as f64) / MB;
            }
        }
    }
    out.push((format!("onglets d'éditeur ({n}) : vues (caches de mise en page, coloration, marques)"), views));
    out.push(("onglets d'éditeur : documents (texte, arbre, historique, structure)".into(), docs));
    out.push(("onglets d'éditeur : diagnostics, signatures, git, historique local".into(), rest));
    out.push(("autres onglets".into(), other));
    part(&mut out, "documents préchargés", || app.preloaded.clear());
    if let Some(ix) = app.indexer.current() {
        lines.push(format!("index : {} références à la version courante, {} fichiers", Arc::strong_count(&ix) - 1, ix.files.len()));
    }
    part(&mut out, "index du projet", || {
        *app.indexer.index.lock().unwrap() = None;
    });
    part(&mut out, "inspections (résultats par fichier)", || drop(std::mem::take(&mut app.inspector)));
    part(&mut out, "complétion intelligente (smart)", || drop(std::mem::take(&mut app.smart)));
    part(&mut out, "diagnostics des outils", || {
        app.tool_diags = Default::default();
        app.raw_diags.clear();
        *app.active_diags.borrow_mut() = None;
        app.problems_order = None;
    });
    part(&mut out, "@noinspection des fichiers non ouverts", || app.disk_scopes.clear());
    lines.push(format!("cache des usages : {} références", Arc::strong_count(&app.ref_cache.0)));
    part(&mut out, "cache des usages (filtres des mots)", || app.ref_cache = Default::default());
    part(&mut out, "explorateur", || app.tree = Default::default());
    part(&mut out, "git (état, marques, modifications)", || {
        app.git_marks = Default::default();
        app.changes_model = None;
    });
    part(&mut out, "terminaux", || app.terminals.clear());
    part(&mut out, "journal des messages", || app.message_log.clear());
    part(&mut out, "fenêtre (overlay), recherche", || {
        app.overlay = super::Overlay::None;
        app.last_find = None;
    });
    let Harness { ctx, app, .. } = h;
    part(&mut out, "le reste de l'application", || drop(app));
    part(&mut out, "egui (polices, atlas des glyphes, mises en page gardées)", || drop(ctx));
    let left = crate::memcount::live() as f64 / MB;
    lines.push(format!("répartition de {total:.1} Mo vivants :"));
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (l, v) in &out {
        lines.push(format!("   {v:>7.2} Mo  {l}"));
    }
    lines.push(format!("   {left:>7.2} Mo  restant (statiques : grammaires, requêtes compilées, tables, fils)"));
}

/// TENET_BENCH_MEM=profil : les blocs vivants relevés, par pile d'allocation.
fn profile(lines: &mut Vec<String>, when: &str) {
    if std::env::var("TENET_BENCH_MEM").is_ok_and(|v| v == "profil") {
        let depth = std::env::var("TENET_BENCH_DEPTH").ok().and_then(|v| v.parse().ok()).unwrap_or(5);
        lines.push(format!("profil ({when}) :"));
        for (mb, stack) in crate::memcount::profile(depth, 40) {
            lines.push(format!("   {mb:>7.2} Mo  {stack}"));
        }
    }
}

#[test]
#[ignore]
fn bench_memoire() {
    assert!(crate::memcount::on(), "TENET_BENCH_MEM=1 : l'allocateur des essais ne compte pas");
    let Some(src) = std::env::var_os("TENET_BENCH_PROJECT").map(PathBuf::from) else { return };
    let base = std::env::temp_dir().join(format!("tenet-bench-mem-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&base);
    super::isolate(&base.join("env"));
    let root = base.join("projet");
    copy(&src, &root);
    let other = base.join("autre");
    let other_src = std::env::var_os("TENET_BENCH_OTHER").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tenet-core/src"));
    copy(&other_src, &other);
    let tours: usize = std::env::var("TENET_BENCH_TOURS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let mut lines = vec![snap("avant l'application")];
    let mut h = Harness::new(&root, None);
    wait(&mut h, Duration::from_secs(60), |h| h.app.indexer.current().is_some() && !h.app.indexer.is_busy());
    h.settle(Duration::from_secs(20));
    lines.push(snap("projet ouvert, index prêt"));
    let files = code_files(&root);
    for f in files.iter().take(6) {
        h.open(f);
        h.settle(Duration::from_secs(15));
    }
    h.settle(Duration::from_secs(20));
    lines.push(snap("6 onglets (les plus gros fichiers)"));
    for k in 0..tours {
        // Des fichiers différents à chaque tour (40), les six premiers toujours ouverts.
        let pick: Vec<PathBuf> = files.iter().skip(6 + k * 40).take(40).cloned().collect();
        let pick = if pick.is_empty() { files.clone() } else { pick };
        round(&mut h, &pick, &root, &other);
        h.settle(Duration::from_secs(20));
        lines.push(snap(&format!("après le tour d'usage {} ({} onglets)", k + 1, h.app.tabs.len())));
    }
    h.act("repos");
    // Au repos, des images seulement à la demande ; pas en relevé des piles (le repos lit la
    // pile de chaque demande d'image, sous le verrou des piles que l'allocateur prendrait aussi).
    if crate::memcount::sampling() {
        h.settle(Duration::from_secs(5));
        std::thread::sleep(Duration::from_secs(5));
    } else {
        h.idle(Duration::from_secs(5));
    }
    lines.push(snap("au repos"));
    lines.push(format!("fils : {}", threads()));
    lines.push(format!("résident par projection : {}", smaps()));
    // SAFETY: rend au système la mémoire libre gardée par les deux allocateurs.
    unsafe {
        mi_collect(true);
        libc::malloc_trim(0);
    }
    lines.push(snap("après mi_collect et malloc_trim"));
    // SAFETY: idem, sur chaque fil de rayon (leurs tas gardent les pages libérées par d'autres).
    rayon::broadcast(|_| unsafe { mi_collect(true) });
    lines.push(snap("après mi_collect sur les fils de rayon"));
    profile(&mut lines, "au repos");
    census(h, &mut lines);
    lines.push(snap("tout libéré"));
    lines.push(format!("fils : {}", threads()));
    std::thread::sleep(Duration::from_secs(4));
    lines.push(snap("tout libéré, 4 s après"));
    profile(&mut lines, "tout libéré, 4 s après");
    println!("\n== mémoire\n{}", lines.join("\n"));
    if let Ok(f) = std::env::var("TENET_BENCH_OUT") {
        let _ = std::fs::write(f, lines.join("\n"));
    }
    let _ = std::fs::remove_dir_all(&base);
}
