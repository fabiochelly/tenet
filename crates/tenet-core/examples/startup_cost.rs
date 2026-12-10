//! Coût, à froid dans un processus neuf, de ce que le démarrage demande au cœur : compilation
//! des requêtes Tree-sitter d'un langage, puis ouverture (analyse) et structure de fichiers.
//! `cargo run --profile fast -p tenet-core --example startup_cost -- fichier…`

use std::time::Instant;

use tenet_core::{Document, Language};

fn main() {
    let paths: Vec<std::path::PathBuf> = std::env::args().skip(1).map(Into::into).collect();
    let mut seen = Vec::new();
    for p in &paths {
        let lang = Language::from_path(p);
        if !seen.contains(&lang) {
            seen.push(lang);
            let t = Instant::now();
            tenet_core::syntax::warm(lang);
            println!("requêtes {lang:?} : {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        }
    }
    for p in &paths {
        let t = Instant::now();
        let Ok(mut doc) = Document::open(p) else { continue };
        let open = t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        let n = doc.outline().len();
        println!("{} : ouverture {open:.1} ms, structure {:.1} ms ({n} éléments, {} lignes)", p.display(), t.elapsed().as_secs_f64() * 1000.0, doc.len_lines());
    }
}
