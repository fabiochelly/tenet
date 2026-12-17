//! Mémoire de gros fichiers ouverts ensemble, avec les allocateurs de l'application (mimalloc
//! pour Rust et pour la bibliothèque C de Tree-sitter, zones engagées à la demande) : N
//! documents du même fichier, le dernier affiché, les autres cachés. Rapporte la mémoire
//! résidente du processus, son pic, et les octets vivants des arbres.
//!
//!   TENET_BIG_FILE=/chemin/gros.php TENET_BIG_N=3 cargo test --profile fast -p tenet-core \
//!     --test big_memory -- --ignored --nocapture
//!
//! Processus à part : les allocateurs sont globaux et posés avant toute allocation.

use std::ffi::{c_int, c_long, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tenet_core::Document;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

unsafe extern "C" {
    fn mi_option_set(option: c_int, value: c_long);
    fn mi_malloc(size: usize) -> *mut c_void;
    fn mi_calloc(count: usize, size: usize) -> *mut c_void;
    fn mi_realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn mi_free(p: *mut c_void);
    fn mi_usable_size(p: *const c_void) -> usize;
    fn mi_collect(force: bool);
}

/// Comme l'application : zones de mimalloc engagées à la demande (voir tenet-app/src/main.rs).
#[used]
#[unsafe(link_section = ".init_array")]
static MIMALLOC_OPTIONS: extern "C" fn() = {
    extern "C" fn set() {
        // SAFETY: réglage entier de mimalloc, sans allocation.
        unsafe { mi_option_set(4, 0) };
    }
    set
};

/// Octets vivants alloués par Tree-sitter (arbres, analyseurs, curseurs).
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// SAFETY (pour les quatre) : les contrats de malloc, calloc, realloc et free, délégués à
/// mimalloc ; la taille d'un bloc est relue par `mi_usable_size`.
unsafe extern "C" fn ts_malloc(size: usize) -> *mut c_void {
    unsafe {
        let p = mi_malloc(size);
        if !p.is_null() {
            LIVE.fetch_add(mi_usable_size(p), Ordering::Relaxed);
        }
        p
    }
}

unsafe extern "C" fn ts_calloc(count: usize, size: usize) -> *mut c_void {
    unsafe {
        let p = mi_calloc(count, size);
        if !p.is_null() {
            LIVE.fetch_add(mi_usable_size(p), Ordering::Relaxed);
        }
        p
    }
}

unsafe extern "C" fn ts_realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    unsafe {
        let old = if ptr.is_null() { 0 } else { mi_usable_size(ptr) };
        let p = mi_realloc(ptr, size);
        if !p.is_null() {
            LIVE.fetch_sub(old, Ordering::Relaxed);
            LIVE.fetch_add(mi_usable_size(p), Ordering::Relaxed);
        }
        p
    }
}

unsafe extern "C" fn ts_free(ptr: *mut c_void) {
    unsafe {
        if !ptr.is_null() {
            LIVE.fetch_sub(mi_usable_size(ptr), Ordering::Relaxed);
            mi_free(ptr);
        }
    }
}

fn status_mb(key: &str) -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find_map(|l| l.strip_prefix(key)).and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok()).map_or(0.0, |k| k / 1024.0)
}

fn mb(b: usize) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}

/// Attend la fin des analyses faites sur d'autres fils (fenêtre, parcours, arbre complet).
fn settle(docs: &mut [Document]) {
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        let mut pending = false;
        for d in docs.iter_mut() {
            d.poll_syntax();
            pending |= d.syntax_pending();
        }
        if !pending || Instant::now() > until {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // Les arbres remplacés sont libérés sur d'autres fils.
    std::thread::sleep(Duration::from_millis(300));
}

#[test]
#[ignore]
fn big_files_memory() {
    // SAFETY : aucune allocation de Tree-sitter n'existe encore dans ce processus.
    unsafe {
        tree_sitter::set_allocator(Some(tree_sitter::Allocator { malloc: ts_malloc, calloc: ts_calloc, realloc: ts_realloc, free: ts_free }));
    }
    let Ok(path) = std::env::var("TENET_BIG_FILE") else { return };
    let n: usize = std::env::var("TENET_BIG_N").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let path = std::path::PathBuf::from(path);
    let size = std::fs::metadata(&path).unwrap().len() as usize;
    let rss0 = status_mb("VmRSS:");
    let t = Instant::now();
    let mut docs: Vec<Document> = Vec::new();
    for i in 0..n {
        let d = Document::open(&path).unwrap();
        docs.push(d);
        // Le dernier ouvert est l'onglet affiché ; les autres sont cachés (rangés tout de suite).
        for (k, d) in docs.iter_mut().enumerate() {
            d.set_shown_after(k == i, Duration::ZERO);
        }
        settle(&mut docs);
    }
    for d in &mut docs {
        let _ = d.outline().len();
    }
    settle(&mut docs);
    // SAFETY: rend à l'OS les pages libres de mimalloc, comme il le fait avec le temps.
    unsafe { mi_collect(true) };
    let shown = docs.last().unwrap();
    println!(
        "{n} × {:.1} Mo ({}) : affiché {} ; arbres {:.0} Mo ; résident {:.0} Mo (+{:.0} depuis le départ), pic {:.0} Mo ; {:.1} s",
        mb(size),
        path.file_name().unwrap().to_string_lossy(),
        if shown.windowed() { "en fenêtre" } else { "arbre complet" },
        mb(LIVE.load(Ordering::Relaxed)),
        status_mb("VmRSS:"),
        status_mb("VmRSS:") - rss0,
        status_mb("VmHWM:"),
        t.elapsed().as_secs_f64()
    );
}

/// Remet à zéro le pic de mémoire résidente du processus (VmHWM).
fn reset_peak() {
    let _ = std::fs::write("/proc/self/clear_refs", "5");
}

/// Ce que coûte en mémoire chaque analyse du fichier entier faite sur l'arbre complet de
/// l'onglet affiché (pic au-dessus de la mémoire résidente d'avant, en Mo), et le temps.
///
///   TENET_BIG_FILE=/chemin/gros.php cargo test --profile fast -p tenet-core --test big_memory \
///     big_analyses_memory -- --ignored --nocapture
#[test]
#[ignore]
fn big_analyses_memory() {
    // SAFETY : aucune allocation de Tree-sitter n'existe encore dans ce processus.
    unsafe {
        tree_sitter::set_allocator(Some(tree_sitter::Allocator { malloc: ts_malloc, calloc: ts_calloc, realloc: ts_realloc, free: ts_free }));
    }
    let Ok(path) = std::env::var("TENET_BIG_FILE") else { return };
    let mut docs = vec![Document::open(std::path::Path::new(&path)).unwrap()];
    settle(&mut docs);
    let doc = &mut docs[0];
    // SAFETY: rend à l'OS les pages libres de mimalloc.
    unsafe { mi_collect(true) };
    println!("document : {} ; arbres {:.0} Mo ; résident {:.0} Mo", if doc.windowed() { "en fenêtre" } else { "arbre complet" }, mb(LIVE.load(Ordering::Relaxed)), status_mb("VmRSS:"));
    let step = |label: &str, f: &mut dyn FnMut() -> usize| {
        // SAFETY: comme plus haut.
        unsafe { mi_collect(true) };
        let before = status_mb("VmRSS:");
        reset_peak();
        let t = Instant::now();
        let n = f();
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        println!("{label:<28} pic +{:>5.0} Mo · {ms:>7.1} ms · {n}", status_mb("VmHWM:") - before);
    };
    let snap = doc.snapshot();
    step("local_marks (froid)", &mut || snap.local_marks().unused.len());
    drop(snap);
    // Une frappe au milieu : seule sa portée est refaite.
    let line = doc.len_lines() / 2;
    let p = doc.line_start(line);
    doc.apply(vec![(p..p, "$x = 1;\n".into())], tenet_core::history::Kind::Other);
    settle(&mut docs);
    let doc = &mut docs[0];
    let snap = doc.snapshot();
    step("local_marks (après frappe)", &mut || snap.local_marks().unused.len());
    step("signatures", &mut || snap.signatures().len());
    step("sql_strings", &mut || snap.sql_strings().len());
    step("outline", &mut || doc.outline_sync().len());
    step("syntax_errors", &mut || doc.syntax_errors().len());
    let tree = doc.tree().unwrap();
    let text = doc.rope.to_string();
    step("Flat::new", &mut || tenet_core::flat::Flat::new(tree.root_node()).len());
    step("phpcheck::declarations_flat", &mut || {
        let flat = tenet_core::flat::Flat::new(tree.root_node());
        tenet_core::phpcheck::declarations_flat(&flat, text.as_bytes()).classes.len()
    });
}
