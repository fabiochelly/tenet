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
    // Un fichier de plus de 5 Mo s'ouvre en fenêtre ; son arbre complet arrive d'un autre fil.
    time("arbre complet (autre fil)", 1, || {
        while doc.syntax_pending() {
            doc.poll_syntax();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    });
    eprintln!("  ({})", if doc.windowed() { "fenêtre" } else { "arbre complet" });
    // Le texte décodé (un fichier en Latin-1, comme tcpdf.php, n'est pas de l'UTF-8).
    let text = doc.rope.to_string();
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tenet_core::syntax::ts_language(doc.language).unwrap()).unwrap();
    time("analyse seule (texte contigu)", 5, || parser.parse(&text, None).is_some());
    time("Rope::from_str", 5, || ropey::Rope::from_str(&text).len_bytes());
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
    // Un fichier de données a parfois moins de cent lignes (cid0jp.php : 17).
    let n = base.len();
    base[100.min(n - 1)] = "changé".into();
    base.insert(2000.min(n), "ajout".into());
    time("diff::line_changes", 5, || tenet_core::diff::line_changes(&base, &lines).len());
    let re = regex::Regex::new(r"\$this\b").unwrap();
    // Après une frappe : ce qui est recalculé par version.
    let p = doc.line_start(2000.min(doc.len_lines() - 1));
    time("frappe (apply + reparse)", 1, || doc.apply(vec![(p..p, " ".into())], tenet_core::history::Kind::Other));
    time("outline après frappe", 1, || doc.outline().len());
    time("local_marks après frappe", 1, || doc.local_marks().unused.len());
    time("separator_lines après frappe", 1, || doc.separator_lines().len());
    time("find_all $this", 5, || doc.find_all(&re, usize::MAX).len());
    // Une ligne tapée caractère par caractère, puis Entrée : le coût moyen par touche de ce que
    // l'éditeur recalcule à chaque version.
    let line = doc.len_lines() / 2;
    let p = doc.line_start(line);
    doc.set_cursor(p, false);
    let typed = "$total = $this->compute($client, 42) + strlen('abc');\n";
    let (mut t_type, mut t_outline, mut t_hl60, mut t_hl120, mut t_calls, mut t_sep) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let mut worst_outline: f64 = 0.0;
    for c in typed.chars() {
        let t = Instant::now();
        doc.type_text(&c.to_string());
        t_type += ms(t);
        let t = Instant::now();
        doc.outline();
        let o = ms(t);
        worst_outline = worst_outline.max(o);
        t_outline += o;
        let t = Instant::now();
        let _ = doc.highlight_lines(line.saturating_sub(30)..line + 30);
        t_hl60 += ms(t);
        let t = Instant::now();
        let _ = doc.highlight_lines(line.saturating_sub(60)..line + 60);
        t_hl120 += ms(t);
        let t = Instant::now();
        let _ = doc.calls_in_lines(line.saturating_sub(30)..line + 30);
        t_calls += ms(t);
        let t = Instant::now();
        let _ = doc.separator_lines();
        t_sep += ms(t);
    }
    let n = typed.chars().count() as f64;
    eprintln!("par touche ({n} touches) : frappe {:.3} · outline {:.3} (pire {worst_outline:.3}) · coloration 60 l. {:.3} · 120 l. {:.3} · appels {:.3} · séparateurs {:.3} ms", t_type / n, t_outline / n, t_hl60 / n, t_hl120 / n, t_calls / n, t_sep / n);
}

/// Ouverture de plusieurs fichiers (rétablissement de la session) : l'un après l'autre, puis en
/// parallèle. TENET_BENCH_FILES=a.php:b.php:…
#[test]
#[ignore]
fn bench_open_many() {
    let Ok(paths) = std::env::var("TENET_BENCH_FILES") else { return };
    let paths: Vec<std::path::PathBuf> = paths.split(':').filter(|p| !p.is_empty()).map(Into::into).collect();
    tenet_core::syntax::warm(tenet_core::Language::from_path(&paths[0]));
    for _ in 0..2 {
        time("l'un après l'autre", 1, || paths.iter().filter_map(|p| Document::open(p).ok()).count());
        time("en parallèle", 1, || {
            std::thread::scope(|s| paths.iter().map(|p| s.spawn(move || Document::open(p).ok())).collect::<Vec<_>>().into_iter().filter_map(|h| h.join().ok().flatten()).count())
        });
    }
}
