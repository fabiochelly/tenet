//! Mesure du coût des opérations faites à l'ouverture et à l'affichage d'un fichier.
//! Lancer : TENET_BENCH_FILE=/chemin/fichier.php cargo test --profile fast -p tenet-core
//! --test bench_open -- --ignored --nocapture

use std::time::Instant;
use tenet_core::document::Document;

fn time<T>(label: &str, n: u32, mut f: impl FnMut() -> T) -> T {
    let mut out = None;
    let t = Instant::now();
    for _ in 0..n {
        out = Some(f());
    }
    eprintln!("{label:<34} {:>9.3} ms", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
    out.unwrap()
}

#[test]
#[ignore]
fn bench_open() {
    let Ok(path) = std::env::var("TENET_BENCH_FILE") else { return };
    let path = std::path::PathBuf::from(path);
    time("Document::open (1re, requêtes compilées)", 1, || Document::open(&path).unwrap());
    let mut doc = time("Document::open", 5, || Document::open(&path).unwrap());
    eprintln!("  ({} lignes)", doc.len_lines());
    time("rope.to_string", 20, || doc.rope.to_string());
    time("outline (froid)", 1, || doc.outline().len());
    time("outline (cache)", 100, || doc.outline().len());
    time("syntax_errors", 5, || doc.syntax_errors().len());
    time("separator_lines", 5, || doc.separator_lines().len());
    time("member_at", 100, || doc.member_at(2000));
    time("highlight_lines 120", 5, || doc.highlight_lines(1000..1120).len());
    time("local_marks (froid)", 1, || doc.local_marks().unused.len());
    time("calls_in_lines 60", 20, || doc.calls_in_lines(1000..1060).len());
    time("signatures", 5, || doc.signatures().len());
    time("sql_strings", 5, || doc.sql_strings().len());
    time("fold_range x60", 5, || (1000..1060).filter(|&l| doc.fold_range(l).is_some()).count());
    let lines: Vec<String> = time("lines collect (git)", 5, || doc.rope.lines().map(|l| l.to_string().trim_end_matches('\n').to_string()).collect());
    let mut base = lines.clone();
    base[100] = "changé".into();
    base.insert(2000, "ajout".into());
    time("diff::line_changes", 5, || tenet_core::diff::line_changes(&base, &lines).len());
    let re = regex::Regex::new(r"\$this\b").unwrap();
    // Après une frappe : ce qui est recalculé par version.
    let p = doc.line_start(2000);
    time("frappe (apply + reparse)", 1, || doc.apply(vec![(p..p, " ".into())], tenet_core::history::Kind::Other));
    time("outline après frappe", 1, || doc.outline().len());
    time("local_marks après frappe", 1, || doc.local_marks().unused.len());
    time("separator_lines après frappe", 1, || doc.separator_lines().len());
    time("find_all $this", 5, || doc.find_all(&re, usize::MAX).len());
}
