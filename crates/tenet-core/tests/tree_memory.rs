//! Mémoire des arbres Tree-sitter d'un fichier PHP d'environ 10 Mo : analyse complète, contre
//! la fenêtre que garde la syntaxe d'un gros fichier (voir `window`). Les allocations de la
//! bibliothèque C passent par un allocateur qui compte les octets vivants (une en-tête de 16
//! octets garde la taille de chaque bloc). Processus à part : l'allocateur est global, et doit
//! être posé avant la première allocation de Tree-sitter.
//!
//!   cargo test --profile fast -p tenet-core --test tree_memory -- --ignored --nocapture

use std::alloc::{Layout, alloc, alloc_zeroed, dealloc, realloc};
use std::ffi::c_void;
use std::fmt::Write;
use std::sync::atomic::{AtomicUsize, Ordering};

use tenet_core::{Document, Language};

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

const HEADER: usize = 16;

fn layout(size: usize) -> Layout {
    Layout::from_size_align(size + HEADER, HEADER).unwrap()
}

fn grew(size: usize) {
    let live = LIVE.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

/// SAFETY (pour les quatre) : les contrats de malloc, calloc, realloc et free ; chaque bloc
/// rendu est précédé de sa taille.
unsafe extern "C" fn ts_malloc(size: usize) -> *mut c_void {
    unsafe {
        let p = alloc(layout(size));
        if p.is_null() {
            return p.cast();
        }
        p.cast::<usize>().write(size);
        grew(size);
        p.add(HEADER).cast()
    }
}

unsafe extern "C" fn ts_calloc(count: usize, size: usize) -> *mut c_void {
    unsafe {
        let n = count * size;
        let p = alloc_zeroed(layout(n));
        if p.is_null() {
            return p.cast();
        }
        p.cast::<usize>().write(n);
        grew(n);
        p.add(HEADER).cast()
    }
}

unsafe extern "C" fn ts_realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    unsafe {
        if ptr.is_null() {
            return ts_malloc(size);
        }
        let base = ptr.cast::<u8>().sub(HEADER);
        let old = base.cast::<usize>().read();
        let p = realloc(base, layout(old), size + HEADER);
        if p.is_null() {
            return p.cast();
        }
        p.cast::<usize>().write(size);
        LIVE.fetch_sub(old, Ordering::Relaxed);
        grew(size);
        p.add(HEADER).cast()
    }
}

unsafe extern "C" fn ts_free(ptr: *mut c_void) {
    unsafe {
        if ptr.is_null() {
            return;
        }
        let base = ptr.cast::<u8>().sub(HEADER);
        let old = base.cast::<usize>().read();
        LIVE.fetch_sub(old, Ordering::Relaxed);
        dealloc(base, layout(old));
    }
}

/// Un fichier PHP d'au moins `bytes` octets : la même classe, renommée.
fn php_file(bytes: usize) -> String {
    let mut s = String::from("<?php\n\nnamespace App\\Generated;\n\nuse App\\Base\\{Repository, Clock};\n\n");
    let mut n = 0;
    while s.len() < bytes {
        let _ = write!(
            s,
            "/**\n * Service {n}.\n */\nfinal class Service{n} extends Base{n} implements Contract\n{{\n    public const LIMIT = {n};\n    protected array $items = ['alpha' => 1, 'beta' => [1, 2, 3]];\n\n    public function find{n}(int $a, string $b = 'x'): ?array\n    {{\n        $sql = \"SELECT id, name FROM users_{n} WHERE id = $a\";\n        $html = <<<HTML\n<div class=\"row-{n}\">{{$b}}</div>\nHTML;\n        $f = function ($x) use ($a) {{ return $x * $a; }};\n        foreach ($this->items as $k => $v) {{\n            if ($k === '{n}') {{\n                $a += match (true) {{ $v > 10 => 2, default => 3 }};\n            }}\n        }}\n        try {{\n            $r = $this->repo?->load($a) ?? throw new \\RuntimeException(\"no {n}\");\n        }} catch (\\RuntimeException $e) {{\n            return null;\n        }}\n        return [$sql, $html, $f(2), self::LIMIT];\n    }}\n\n    public static function make{n}(): static\n    {{\n        return new static(new SystemClock(), 1, 2, 3);\n    }}\n}}\n\nfunction helper_{n}(array $rows): array\n{{\n    return array_map(fn($r) => $r['id'] ?? {n}, $rows);\n}}\n\n"
        );
        n += 1;
    }
    s
}

/// Mémoire résidente du processus, en Mo (Linux).
fn rss_mb() -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find_map(|l| l.strip_prefix("VmRSS:")).and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok()).map_or(0.0, |k| k / 1024.0)
}

fn mb(b: usize) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}

/// Attend que les analyses sur d'autres fils (fenêtre, parcours du fichier) soient reprises.
fn settle(doc: &mut Document) {
    while doc.syntax_pending() {
        doc.poll_syntax();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
#[ignore]
fn tree_bytes_full_vs_window() {
    // SAFETY : aucune allocation de Tree-sitter n'existe encore dans ce processus.
    unsafe {
        tree_sitter::set_allocator(Some(tree_sitter::Allocator { malloc: ts_malloc, calloc: ts_calloc, realloc: ts_realloc, free: ts_free }));
    }
    let text = php_file(10 << 20);
    println!("fichier : {:.1} Mo, {} lignes", mb(text.len()), text.lines().count());

    // Le document : la fenêtre du début.
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let t = std::time::Instant::now();
    let mut doc = Document::new(&text, Language::Php);
    let covered = doc.syntax_covered().unwrap();
    println!(
        "fenêtre à l'ouverture : {:.0} Ko de texte, arbre et analyseur {:.1} Mo, pic {:.1} Mo, {:.0} ms",
        covered.len() as f64 / 1024.0,
        mb(LIVE.load(Ordering::Relaxed) - base),
        mb(PEAK.load(Ordering::Relaxed) - base),
        t.elapsed().as_secs_f64() * 1000.0
    );

    // Le parcours du fichier entier (structure, erreurs), morceau par morceau.
    PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
    let t = std::time::Instant::now();
    settle(&mut doc);
    println!(
        "parcours du fichier : {} éléments de structure, pic {:.1} Mo, {:.2} s, ensuite {:.1} Mo",
        doc.outline().len(),
        mb(PEAK.load(Ordering::Relaxed) - base),
        t.elapsed().as_secs_f64(),
        mb(LIVE.load(Ordering::Relaxed) - base)
    );

    // La vue saute au milieu, puis à la fin.
    for (label, frac) in [("milieu", 0.5), ("fin", 1.0)] {
        PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
        let line = ((doc.len_lines() as f64 * frac) as usize).min(doc.len_lines() - 1);
        let t = std::time::Instant::now();
        doc.set_view_lines(line.saturating_sub(60)..line);
        settle(&mut doc);
        // L'ancien arbre est libéré sur un autre fil.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let covered = doc.syntax_covered().unwrap();
        println!(
            "fenêtre au {label} : {:.0} Ko de texte, {:.1} Mo, pic {:.1} Mo, {:.0} ms",
            covered.len() as f64 / 1024.0,
            mb(LIVE.load(Ordering::Relaxed) - base),
            mb(PEAK.load(Ordering::Relaxed) - base),
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
    let window = LIVE.load(Ordering::Relaxed) - base;
    println!("mémoire résidente du processus (texte, document, fenêtre, structure) : {:.0} Mo", rss_mb());
    drop(doc);

    // L'analyse complète, comme avant la fenêtre.
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let t = std::time::Instant::now();
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tenet_core::syntax::ts_language(Language::Php).unwrap()).unwrap();
    let tree = parser.parse(&text, None).unwrap();
    drop(parser);
    let full = LIVE.load(Ordering::Relaxed) - base;
    println!(
        "analyse complète : arbre {:.1} Mo ({:.0} octets par octet de source), pic {:.1} Mo, {:.2} s",
        mb(full),
        full as f64 / text.len() as f64,
        mb(PEAK.load(Ordering::Relaxed) - base),
        t.elapsed().as_secs_f64()
    );
    drop(tree);
    println!("mémoire résidente du processus après l'analyse complète : {:.0} Mo", rss_mb());
    println!("complet / fenêtre : {:.1} Mo / {:.1} Mo (÷{:.0})", mb(full), mb(window), full as f64 / window as f64);
    assert!(window * 5 < full);
}
