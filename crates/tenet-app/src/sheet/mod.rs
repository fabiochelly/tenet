//! Les onglets de données : un tableau (CSV, TSV, classeur converti…) ou un gros fichier texte,
//! lu par le moteur `tenet-grid-engine` (projection en mémoire, lecture paresseuse, rien de
//! chargé en entier), affiché et modifié dans une grille dessinée à la main.

pub mod app;
pub mod bidi;
pub mod chrome;
pub mod colpanel;
pub mod grid;
pub mod icons;
pub mod job;
pub mod rowcard;
pub mod syntax;
pub mod tab;
pub mod theme;
pub mod tools;
pub mod totals_ui;
pub mod widgets;

pub use app::Sheet;

use std::path::Path;

/// Au-delà de cette taille, un fichier s'ouvre par le moteur, jamais chargé en entier dans
/// l'éditeur, et n'est pas analysé (ni coloration, ni linter, ni serveur de langage, ni index,
/// ni historique local) ; la recherche dans le projet et l'indexation le passent.
pub const BIG_FILE: u64 = 32 * 1024 * 1024;

/// Les tableaux (et les classeurs, convertis en CSV à côté avant d'être ouverts).
const TABLES: &[&str] = &["csv", "tsv", "tab", "psv", "xlsx", "xlsm", "xlsb", "xls", "ods", "parquet"];

pub fn is_table(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| TABLES.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

pub fn is_big(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > BIG_FILE)
}

/// Où s'ouvre `path` : `None` dans l'éditeur, `Some(false)` en grille, `Some(true)` en texte
/// brut par le moteur (un gros fichier). `as_text` : « Ouvrir comme texte » demandé.
pub fn route(path: &Path, as_text: bool) -> Option<bool> {
    match (is_table(path) && !as_text, is_big(path)) {
        (true, _) => Some(false),
        (false, true) => Some(true),
        (false, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_tables_and_big_files() {
        let dir = std::env::temp_dir().join(format!("tenet-sheet-route-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("a.CSV");
        std::fs::write(&small, "a,b\n1,2\n").unwrap();
        let code = dir.join("x.php");
        std::fs::write(&code, "<?php\n").unwrap();
        assert!(is_table(Path::new("x.xlsx")));
        assert!(!is_table(&code));
        assert_eq!(route(&small, false), Some(false));
        assert_eq!(route(&small, true), None);
        assert_eq!(route(&code, false), None);
        // Un gros fichier creux : sa taille compte, pas ce qu'il contient.
        let big = dir.join("big.log");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(BIG_FILE + 1).unwrap();
        assert_eq!(route(&big, false), Some(true));
        assert_eq!(route(&big, true), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
