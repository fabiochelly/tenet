//! Essais : un allocateur qui compte les octets vivants, pour le relevé de la mémoire (banc
//! `bench_memoire`). C'est mimalloc, comme dans l'application ; seulement si TENET_BENCH_MEM
//! est posée au lancement du processus de test, il compte en plus la taille utile de chaque
//! bloc (`mi_usable_size`) et la bibliothèque C de Tree-sitter alloue elle aussi par mimalloc,
//! en comptant (comme dans l'application, voir `tree_sitter_allocator`). Sans la variable : un
//! booléen lu à chaque allocation, rien d'autre.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::alloc::{GlobalAlloc, Layout};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

static ON: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

unsafe extern "C" {
    fn mi_usable_size(p: *const c_void) -> usize;
    fn mi_malloc(size: usize) -> *mut c_void;
    fn mi_calloc(count: usize, size: usize) -> *mut c_void;
    fn mi_realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn mi_free(p: *mut c_void);
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn getenv(name: *const std::ffi::c_char) -> *const std::ffi::c_char;
}

/// Lu avant `main` (et avant toute allocation de Rust) : le compte commence au premier bloc.
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static INIT: extern "C" fn() = {
    extern "C" fn init() {
        // SAFETY: lecture de l'environnement avant tout fil ; aucune allocation.
        // SAFETY: idem.
        let v = unsafe { getenv(c"TENET_BENCH_MEM".as_ptr()) };
        if !v.is_null() {
            ON.store(true, Ordering::Relaxed);
            // SAFETY: chaîne terminée par un zéro, rendue par getenv.
            if unsafe { std::ffi::CStr::from_ptr(v) }.to_bytes() == b"profil" {
                SAMPLING.store(true, Ordering::Relaxed);
            }
            // SAFETY: aucune allocation de Tree-sitter n'existe encore.
            unsafe {
                tree_sitter::set_allocator(Some(tree_sitter::Allocator { malloc: ts_malloc, calloc: ts_calloc, realloc: ts_realloc, free: ts_free }));
            }
        } else {
            // Sans compte, Tree-sitter alloue par mimalloc comme dans l'application (voir
            // `tree_sitter_allocator`) : sinon le malloc de glibc garde dans ses arènes, une
            // par fil, ce que les analyses ont libéré, et la mémoire résidente des bancs
            // n'est pas celle de l'application.
            // SAFETY: fonctions de mimalloc compatibles avec malloc/calloc/realloc/free ; aucune
            // allocation de Tree-sitter n'existe encore.
            unsafe {
                tree_sitter::set_allocator(Some(tree_sitter::Allocator { malloc: mi_malloc, calloc: mi_calloc, realloc: mi_realloc, free: mi_free }));
            }
        }
    }
    init
};

fn add(p: *const c_void, n: usize) {
    let live = LIVE.fetch_add(n as isize, Ordering::Relaxed) + n as isize;
    PEAK.fetch_max(live, Ordering::Relaxed);
    if SAMPLING.load(Ordering::Relaxed) {
        sample(p, n);
    }
}

fn sub(p: *const c_void, n: usize) {
    LIVE.fetch_sub(n as isize, Ordering::Relaxed);
    if SAMPLING.load(Ordering::Relaxed) {
        unsample(p);
    }
}

/// TENET_BENCH_MEM=profil : un bloc tiré au sort tous les `INTERVAL` octets alloués (en
/// moyenne, par fil) garde la pile de son allocation tant qu'il vit ; [`profile`] range les
/// blocs vivants par pile, chacun pesant `INTERVAL` octets (ou sa taille s'il est plus gros).
static SAMPLING: AtomicBool = AtomicBool::new(false);
const INTERVAL: isize = 256 << 10;

thread_local! {
    /// Dans le relevé d'un bloc : ses propres allocations ne sont pas relevées.
    static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static COUNTDOWN: std::cell::Cell<isize> = const { std::cell::Cell::new(INTERVAL) };
}

type Samples = std::collections::HashMap<usize, (usize, std::backtrace::Backtrace)>;
static SAMPLES: std::sync::Mutex<Option<Samples>> = std::sync::Mutex::new(None);

fn sample(p: *const c_void, n: usize) {
    let Ok(due) = COUNTDOWN.try_with(|c| {
        let left = c.get() - n as isize;
        if left > 0 {
            c.set(left);
            return false;
        }
        c.set(left.rem_euclid(INTERVAL) + 1);
        true
    }) else { return };
    if !due || BUSY.try_with(|b| b.replace(true)).unwrap_or(true) {
        return;
    }
    let bt = std::backtrace::Backtrace::force_capture();
    if let Ok(mut g) = SAMPLES.lock() {
        g.get_or_insert_with(Default::default).insert(p as usize, (n, bt));
    }
    let _ = BUSY.try_with(|b| b.set(false));
}

fn unsample(p: *const c_void) {
    if BUSY.try_with(|b| b.replace(true)).unwrap_or(true) {
        return;
    }
    let gone = SAMPLES.lock().ok().and_then(|mut g| g.as_mut()?.remove(&(p as usize)));
    drop(gone);
    let _ = BUSY.try_with(|b| b.set(false));
}

/// Les blocs vivants relevés, rangés par pile (les `depth` premières fonctions de tenet), les
/// plus lourds d'abord : (Mo estimés, pile).
pub fn profile(depth: usize, top: usize) -> Vec<(f64, String)> {
    let _ = BUSY.try_with(|b| b.set(true));
    let guard = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
    let mut by: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    for (n, bt) in guard.iter().flat_map(|m| m.values()) {
        let text = bt.to_string();
        let frames: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with("at "))
            .map(|l| l.split_once(": ").map_or(l, |x| x.1))
            // Les fonctions de la bibliothèque standard sont sautées, pas celles qui la citent
            // dans leurs paramètres de type (décodage serde, fermetures appelées par rayon).
            .filter(|l| {
                let f = l.trim_start_matches('<');
                let skip = ["alloc::", "core::", "std::", "bincode::", "serde", "hashbrown::", "u8 as", "__rustc::"];
                !l.contains("memcount") && !skip.iter().any(|x| f.starts_with(x)) && !l.contains("backtrace")
            })
            .take(depth)
            .map(|l| l.get(..l.char_indices().nth(140).map_or(l.len(), |c| c.0)).unwrap_or(l))
            .collect();
        // Rien de reconnu : la pile entière (sans le relevé lui-même).
        let frames: Vec<&str> = if frames.iter().all(|f| *f == "<unknown>") {
            text.lines().map(str::trim).filter(|l| !l.starts_with("at ")).map(|l| l.split_once(": ").map_or(l, |x| x.1)).filter(|l| !l.contains("memcount") && !l.contains("backtrace")).take(depth).map(|l| l.get(..l.char_indices().nth(100).map_or(l.len(), |c| c.0)).unwrap_or(l)).collect()
        } else {
            frames
        };
        *by.entry(frames.join(" < ")).or_default() += n.max(&(INTERVAL as usize)).to_owned() as f64 / (1024.0 * 1024.0);
    }
    let mut v: Vec<(f64, String)> = by.into_iter().map(|(k, w)| (w, k)).collect();
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    v.truncate(top);
    drop(guard);
    let _ = BUSY.try_with(|b| b.set(false));
    v
}

/// Le compte est-il tenu (TENET_BENCH_MEM posée au lancement) ?
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Les piles des blocs sont-elles relevées (TENET_BENCH_MEM=profil) ?
pub fn sampling() -> bool {
    SAMPLING.load(Ordering::Relaxed)
}

/// Octets vivants (taille utile des blocs de mimalloc, Rust et Tree-sitter).
pub fn live() -> usize {
    LIVE.load(Ordering::Relaxed).max(0) as usize
}

/// Le plus haut depuis la dernière remise à zéro (ou le lancement).
pub fn peak() -> usize {
    PEAK.load(Ordering::Relaxed).max(0) as usize
}

pub fn reset_peak() {
    PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
}

/// SAFETY (pour les quatre) : les contrats de malloc, calloc, realloc et free de mimalloc.
unsafe extern "C" fn ts_malloc(size: usize) -> *mut c_void {
    unsafe {
        let p = mi_malloc(size);
        if !p.is_null() {
            add(p, mi_usable_size(p));
        }
        p
    }
}

unsafe extern "C" fn ts_calloc(count: usize, size: usize) -> *mut c_void {
    unsafe {
        let p = mi_calloc(count, size);
        if !p.is_null() {
            add(p, mi_usable_size(p));
        }
        p
    }
}

unsafe extern "C" fn ts_realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    unsafe {
        let old = if ptr.is_null() { 0 } else { mi_usable_size(ptr) };
        let p = mi_realloc(ptr, size);
        if !p.is_null() {
            sub(ptr, old);
            add(p, mi_usable_size(p));
        }
        p
    }
}

unsafe extern "C" fn ts_free(ptr: *mut c_void) {
    unsafe {
        if !ptr.is_null() {
            sub(ptr, mi_usable_size(ptr));
        }
        mi_free(ptr);
    }
}

/// mimalloc, qui compte s'il le faut.
pub struct Counting;

// SAFETY: tout est délégué à mimalloc ; le compte ne touche pas aux blocs.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe {
            let p = mimalloc::MiMalloc.alloc(layout);
            if on() && !p.is_null() {
                add(p.cast(), mi_usable_size(p.cast()));
            }
            p
        }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe {
            let p = mimalloc::MiMalloc.alloc_zeroed(layout);
            if on() && !p.is_null() {
                add(p.cast(), mi_usable_size(p.cast()));
            }
            p
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe {
            if on() {
                sub(ptr.cast(), mi_usable_size(ptr.cast()));
            }
            mimalloc::MiMalloc.dealloc(ptr, layout)
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        unsafe {
            let old = if on() { mi_usable_size(ptr.cast()) } else { 0 };
            let p = mimalloc::MiMalloc.realloc(ptr, layout, new_size);
            if on() && !p.is_null() {
                sub(ptr.cast(), old);
                add(p.cast(), mi_usable_size(p.cast()));
            }
            p
        }
    }
}
