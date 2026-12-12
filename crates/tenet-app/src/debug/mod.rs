//! Le débogueur : client DAP ([`dap`]), devinettes du lancement ([`launch`]), PHP dans Docker
//! ([`phpdocker`]), sessions ([`session`]) et interface ([`view`]). Voir docs/debugger.md.

pub mod check;
pub mod checkview;
pub mod dap;
pub mod firewall;
pub mod launch;
pub mod phpdocker;
pub mod session;
pub mod view;
pub mod xdebugver;

use std::path::{Path, PathBuf};

/// Un point d'arrêt, rangé avec la session du projet.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Breakpoint {
    pub path: PathBuf,
    /// Ligne, comptée depuis 0.
    pub line: usize,
    /// Le texte de la ligne (sans les blancs autour), pour la retrouver si le fichier a bougé.
    pub text: String,
    /// Condition (« $i > 3 ») ; vide : aucune.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub condition: String,
    /// Point de trace : ce message est écrit au lieu de s'arrêter (« x = {x} »).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub log: String,
    pub disabled: bool,
}

/// Les fichiers où un point d'arrêt a un sens (ceux d'un adaptateur connu).
pub fn debuggable(path: &Path) -> bool {
    launch::lang_of(path).is_some()
}

/// Pose ou retire le point d'arrêt de la ligne.
pub fn toggle(list: &mut Vec<Breakpoint>, path: &Path, line: usize, text: &str) {
    if let Some(i) = list.iter().position(|b| b.path == path && b.line == line) {
        list.remove(i);
    } else {
        list.push(Breakpoint { path: path.to_path_buf(), line, text: text.trim().to_string(), ..Default::default() });
    }
}

/// Les points d'arrêt d'un fichier, remis sur leur ligne si le texte a bougé (comme les
/// signets) : `line_text(l)` donne le texte de la ligne l, `n` le nombre de lignes.
/// Vrai si l'un d'eux a changé de ligne.
pub fn relocate(list: &mut [Breakpoint], path: &Path, n: usize, line_text: impl Fn(usize) -> String) -> bool {
    let mut moved = false;
    for b in list.iter_mut().filter(|b| b.path == path) {
        if b.text.is_empty() || (b.line < n && line_text(b.line).trim() == b.text) {
            continue;
        }
        let found = (1..400).flat_map(|d| [b.line.checked_sub(d), Some(b.line + d)]).flatten().find(|&l| l < n && line_text(l).trim() == b.text);
        if let Some(l) = found {
            b.line = l;
            moved = true;
        } else if b.line >= n {
            b.line = n.saturating_sub(1);
            moved = true;
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoints_toggle_and_follow_their_line() {
        let p = Path::new("/p/a.py");
        let mut list = Vec::new();
        toggle(&mut list, p, 2, "  x = 1  ");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].text, "x = 1");
        // Deux lignes insérées au-dessus : il suit.
        let lines = ["import os", "", "", "", "x = 1"];
        assert!(relocate(&mut list, p, lines.len(), |l| lines[l].to_string()));
        assert_eq!(list[0].line, 4);
        assert!(!relocate(&mut list, p, lines.len(), |l| lines[l].to_string()));
        toggle(&mut list, p, 4, "x = 1");
        assert!(list.is_empty());
    }

    #[test]
    fn breakpoints_survive_a_round_trip_in_the_session_file() {
        let b = Breakpoint { path: "/p/a.php".into(), line: 3, text: "echo 1;".into(), condition: "$i > 2".into(), ..Default::default() };
        let s = serde_json::to_string(&b).unwrap();
        assert!(!s.contains("\"log\""));
        assert_eq!(serde_json::from_str::<Breakpoint>(&s).unwrap(), b);
    }
}
