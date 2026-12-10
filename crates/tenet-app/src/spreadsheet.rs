//! Tableurs (.csv, .tsv, .xlsx…) : ouverts dans csvfab, programme à part, dans sa propre
//! fenêtre. Un très gros fichier y a sa mémoire à lui : s'il sature ou tombe, l'IDE et ses
//! fichiers non enregistrés n'en souffrent pas.

use std::path::{Path, PathBuf};

const EXTENSIONS: &[&str] = &["csv", "tsv", "tab", "psv", "xlsx", "xlsm", "xlsb", "xls", "ods", "parquet"];

pub fn is_spreadsheet(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Le programme réglé : un chemin, ou un nom cherché dans le PATH puis à côté de tenet.
/// `None` : réglage vide, ou programme introuvable (le fichier s'ouvre alors comme texte).
pub fn app(setting: &str) -> Option<PathBuf> {
    let name = setting.trim();
    if name.is_empty() {
        return None;
    }
    let runnable = crate::platform::is_executable;
    if name.contains(['/', '\\']) {
        let p = PathBuf::from(shellexpand(name));
        return runnable(&p).then_some(p);
    }
    let in_path = std::env::var_os("PATH").into_iter().flat_map(|v| std::env::split_paths(&v).collect::<Vec<_>>());
    let beside = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from));
    crate::platform::find_in(in_path.chain(beside), name)
}

fn shellexpand(s: &str) -> String {
    match (s.strip_prefix("~/"), crate::platform::home()) {
        (Some(rest), Some(home)) => home.join(rest).to_string_lossy().into_owned(),
        _ => s.to_string(),
    }
}

/// Lance le programme, détaché : il survit à l'IDE, et son attente se fait à part (pas de zombie).
pub fn launch(bin: &Path, file: &Path) -> std::io::Result<()> {
    crate::platform::spawn_detached(crate::platform::command(bin).arg(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_spreadsheets() {
        assert!(is_spreadsheet(Path::new("a/b.CSV")));
        assert!(is_spreadsheet(Path::new("x.xlsx")));
        assert!(!is_spreadsheet(Path::new("x.php")));
        assert!(app("").is_none());
        assert!(app("/nonexistent/csvfab").is_none());
        #[cfg(unix)]
        assert!(app("sh").is_some());
    }
}
