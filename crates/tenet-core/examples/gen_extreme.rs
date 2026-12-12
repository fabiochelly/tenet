//! Écrit le corpus extrême (tests/extreme/corpus.rs) dans un dossier, pour l'ouvrir à la main
//! dans Tenet : fichiers, fichiers spéciaux, arborescence, dépôts git.
//!
//!   cargo run --release -p tenet-core --example gen_extreme -- /tmp/extreme [fichiers|speciaux|projet|git]…
//!   TENET_EXTREME_HEAVY=1 … : l'échelle lourde (centaines de Mo, un million de fichiers).
//!
//! Les fichiers sans droits sont rendus lisibles par
//! `… -- /tmp/extreme --unlock`, avant de le supprimer.

#[path = "../tests/extreme/corpus.rs"]
mod corpus;

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(dir) = args.next().map(std::path::PathBuf::from) else {
        eprintln!("usage : gen_extreme DOSSIER [fichiers|speciaux|projet|git|--unlock]…");
        std::process::exit(2);
    };
    let parts: Vec<String> = args.collect();
    #[cfg(unix)]
    if parts.iter().any(|p| p == "--unlock") {
        corpus::unlock(&dir);
        corpus::unlock(&dir.join("projet"));
        return;
    }
    let want = |p: &str| parts.is_empty() || parts.iter().any(|x| x == p);
    let scale = corpus::Scale::from_env();
    let t = std::time::Instant::now();
    if want("fichiers") {
        for case in corpus::file_cases(scale) {
            match case.write_to(&dir.join("fichiers")) {
                Ok(p) => println!("{:>12} o  {:<45} {}", case.approx, case.name, p.display()),
                Err(e) => eprintln!("{} : {e}", case.name),
            }
        }
    }
    #[cfg(unix)]
    if want("speciaux") {
        for (name, p) in corpus::special_files(&dir) {
            println!("{name:<45} {}", p.display());
        }
    }
    if want("projet") {
        let n = corpus::project_tree(&dir.join("projet"), scale);
        println!("arborescence : {n} fichiers dans {}", dir.join("projet/tree").display());
    }
    if want("git") {
        for (name, p) in corpus::git_repos(&dir, scale) {
            println!("{name:<45} {}", p.display());
        }
    }
    println!("fait en {:.1} s", t.elapsed().as_secs_f64());
}
