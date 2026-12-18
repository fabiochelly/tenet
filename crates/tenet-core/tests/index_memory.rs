//! Mémoire de l'index d'un projet, champ par champ de `FileIndex` : chaque fichier PHP, Python
//! et JavaScript du projet est indexé, puis chaque champ libéré à son tour, les octets rendus
//! comptés par l'allocateur (mimalloc, la taille utile de chaque bloc). Processus à part :
//! l'allocateur est global.
//!
//!   TENET_BENCH_ROOT=<projet> cargo test --profile fast -p tenet-core --test index_memory -- --ignored --nocapture

use std::alloc::{GlobalAlloc, Layout};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};

use tenet_core::Language;
use tenet_core::index::{FileIndex, index_text};

static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe extern "C" {
    fn mi_usable_size(p: *const c_void) -> usize;
}

struct Counting;

// SAFETY: tout est délégué à mimalloc.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        unsafe {
            let p = mimalloc::MiMalloc.alloc(l);
            if !p.is_null() {
                LIVE.fetch_add(mi_usable_size(p.cast()) as isize, Ordering::Relaxed);
            }
            p
        }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe {
            LIVE.fetch_sub(mi_usable_size(p.cast()) as isize, Ordering::Relaxed);
            mimalloc::MiMalloc.dealloc(p, l)
        }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        unsafe {
            let old = mi_usable_size(p.cast()) as isize;
            let q = mimalloc::MiMalloc.realloc(p, l, n);
            if !q.is_null() {
                LIVE.fetch_add(mi_usable_size(q.cast()) as isize - old, Ordering::Relaxed);
            }
            q
        }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn live() -> f64 {
    LIVE.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0)
}

fn files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !name.starts_with('.') && name != "vendor" && name != "node_modules" {
                    stack.push(p);
                }
            } else if matches!(p.extension().and_then(|x| x.to_str()), Some("php" | "py" | "js" | "ts")) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

#[test]
#[ignore]
fn index_bytes_by_field() {
    let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from) else { return };
    let paths = files(&root);
    let mut source = 0;
    let base = live();
    let mut all: Vec<FileIndex> = Vec::new();
    for p in &paths {
        let Ok(text) = std::fs::read_to_string(p) else { continue };
        source += text.len();
        all.push(index_text(Language::from_path(p), &text));
    }
    let total = live() - base;
    println!("{} fichiers, {:.1} Mo de source, index {total:.2} Mo", all.len(), source as f64 / 1048576.0);
    // Durée des références (noms cités) de tous les fichiers, sur ce fil : la meilleure de 5.
    let texts: Vec<String> = paths.iter().filter_map(|p| std::fs::read_to_string(p).ok()).collect();
    let mut best = f64::MAX;
    for _ in 0..5 {
        let t = std::time::Instant::now();
        for x in &texts {
            std::hint::black_box(tenet_core::index::references(x).len());
        }
        best = best.min(t.elapsed().as_secs_f64() * 1000.0);
    }
    println!("references : {best:.1} ms (meilleur de 5)");
    drop(texts);
    // TENET_BENCH_DISK=1 : l'index tel que relu du cache sur disque (vecteurs à leur taille).
    if std::env::var_os("TENET_BENCH_DISK").is_some() {
        let file = std::env::temp_dir().join(format!("tenet-index-bench-{}.bin", std::process::id()));
        let key = tenet_core::index_cache::Key::current();
        let stamp = tenet_core::index_cache::Stamp { secs: 1, nanos: 0, size: 1 };
        let names: Vec<String> = (0..all.len()).map(|i| format!("f{i}.php")).collect();
        tenet_core::index_cache::save(&file, &key, names.iter().zip(&all).map(|(n, r)| (Path::new(n.as_str()), stamp, r))).unwrap();
        drop(std::mem::take(&mut all));
        let b = live();
        let loaded = tenet_core::index_cache::load(&file, &key).unwrap();
        println!("relu du disque : {:.2} Mo (table des chemins comprise)", live() - b);
        all = loaded.into_values().map(|(_, f)| f).collect();
        let _ = std::fs::remove_file(&file);
    }
    let mut field = |name: &str, f: &mut dyn FnMut(&mut FileIndex)| {
        let b = live();
        for x in all.iter_mut() {
            f(x);
        }
        println!("   {:>7.2} Mo  {name}", b - live());
    };
    field("symbols", &mut |x| x.symbols = Vec::new());
    field("defines", &mut |x| x.defines = Vec::new());
    field("sigs", &mut |x| x.sigs = Vec::new());
    field("php (déclarations)", &mut |x| x.php = Default::default());
    field("refs", &mut |x| x.refs = Default::default());
    field("types (hiérarchie)", &mut |x| x.types = Vec::new());
    field("phpt (types)", &mut |x| x.phpt = Default::default());
    field("beliefs (faits)", &mut |x| x.beliefs = Default::default());
    let b = live();
    drop(all);
    println!("   {:>7.2} Mo  le reste (FileIndex eux-mêmes)", b - live());
}

/// Les références de chaque fichier (`usages::file_refs`, gardées par la recherche d'usages et
/// les compteurs) : octets par site, et la part des noms.
#[test]
#[ignore]
fn file_refs_bytes() {
    use tenet_core::usages::{RefTarget, file_refs};
    let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from) else { return };
    let mut all = Vec::new();
    let mut spent = 0.0;
    let base = live();
    for p in files(&root) {
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        let lang = Language::from_path(&p);
        let rope = tenet_core::Rope::from_str(&text);
        let Some(syntax) = tenet_core::syntax::Syntax::new(lang, &rope) else { continue };
        let Some(tree) = syntax.tree() else { continue };
        let t = std::time::Instant::now();
        let refs = file_refs(lang, tree.root_node(), text.as_bytes(), &tenet_core::typeinfer::NoTypes);
        spent += t.elapsed().as_secs_f64() * 1000.0;
        drop(syntax);
        all.push(refs);
    }
    let total = live() - base;
    let sites: usize = all.iter().map(|r| r.sites.len()).sum();
    let cap: usize = all.iter().map(|r| r.sites.capacity()).sum();
    let callables: usize = all.iter().map(|r| r.callables.len()).sum();
    let names: std::collections::HashSet<&str> = all.iter().flat_map(|r| r.sites.iter().map(|s| r.name(s.name))).collect();
    let classes = all.iter().flat_map(|r| r.sites.iter()).filter(|s| matches!(s.target, RefTarget::Member(Some(_)))).count();
    println!("file_refs : {spent:.0} ms en tout (hors analyse)");
    println!(
        "{} fichiers : {total:.2} Mo, {sites} sites (capacité {cap}, {} octets chacun), {callables} fonctions, {} noms distincts, {classes} classes de receveur ; {:.0} octets par site",
        all.len(),
        std::mem::size_of::<tenet_core::usages::RefSite>(),
        names.len(),
        total * 1048576.0 / sites.max(1) as f64
    );
    // Relues du disque comme au lancement (cache des références) : mémoire et durée du décodage.
    let file = std::env::temp_dir().join(format!("tenet-refs-bench-{}.bin", std::process::id()));
    let key = tenet_core::index_cache::Key::current();
    let stamp = tenet_core::index_cache::Stamp { secs: 1, nanos: 0, size: 1 };
    let names: Vec<String> = (0..all.len()).map(|i| format!("f{i}.php")).collect();
    tenet_core::index_cache::save_tagged(&file, b"TENETREF", &key, 0, names.iter().zip(&all).map(|(n, r)| (Path::new(n.as_str()), stamp, r))).unwrap();
    drop(all);
    let (mut times, mut sizes) = (Vec::new(), Vec::new());
    for _ in 0..9 {
        let before = live();
        let t = std::time::Instant::now();
        let loaded = tenet_core::index_cache::load_tagged::<tenet_core::usages::FileRefs>(&file, b"TENETREF", &key, false).unwrap();
        times.push(t.elapsed().as_secs_f64() * 1000.0);
        sizes.push(live() - before);
        assert_eq!(loaded.1.len(), names.len());
        drop(loaded);
    }
    let _ = std::fs::remove_file(&file);
    times.sort_by(f64::total_cmp);
    println!("relues du disque : {:.2} Mo, décodage médian {:.1} ms (minimum {:.1})", sizes[0], times[4], times[0]);
}
