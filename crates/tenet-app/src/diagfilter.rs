//! Ce que l'éditeur montre des diagnostics de tous les analyseurs, à la manière des profils
//! d'inspection d'IntelliJ :
//! - la gravité est revue par code, réglable par code et par projet ;
//! - le niveau d'affichage (réglage `diagnostics_level`) cache ce qui ne compte pas.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use crate::editor::{Diagnostic, Severity};
use crate::suppress::code_of;

/// Le niveau d'affichage choisi (réglage `diagnostics_level`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Les erreurs seulement.
    Errors,
    /// Erreurs et avertissements ; les avertissements faibles et les informations en discret.
    Important,
    /// Tout, chaque gravité avec son style.
    All,
}

impl Level {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "errors" | "error" => Self::Errors,
            "all" => Self::All,
            _ => Self::Important,
        }
    }

    /// Ce diagnostic compte-t-il (pastille, barre de défilement, panneau, F2) ?
    pub fn counts(self, d: &Diagnostic) -> bool {
        match self {
            Self::Errors => d.severity == Severity::Error,
            Self::Important => d.severity >= Severity::Warning,
            Self::All => true,
        }
    }
}

/// Les règles d'affichage en vigueur : niveau, et gravité choisie par code (None : caché).
#[derive(Clone, Debug, Default)]
pub struct Rules {
    pub level: Option<Level>,
    pub overrides: HashMap<String, Option<Severity>>,
}

/// Une gravité écrite dans les réglages (« error », « warning », « weak », « info », « off »).
pub fn parse_severity(s: &str) -> Option<Option<Severity>> {
    Some(match s.trim().to_ascii_lowercase().as_str() {
        "error" | "erreur" => Some(Severity::Error),
        "warning" | "avertissement" => Some(Severity::Warning),
        "weak" | "weak_warning" | "faible" => Some(Severity::Weak),
        "info" | "information" | "hint" => Some(Severity::Info),
        "off" | "none" | "ignore" => None,
        _ => return None,
    })
}

/// Le fichier de projet `.tenet/inspections.json` : mêmes clés que les réglages
/// (`diagnostics_level`, `inspection_levels`, `disabled_inspections`), qui l'emportent sur eux.
#[derive(serde::Deserialize, Default, Debug)]
#[serde(default)]
struct ProjectFile {
    diagnostics_level: Option<String>,
    inspection_levels: BTreeMap<String, String>,
    disabled_inspections: Vec<String>,
}

pub fn project_file(root: &Path) -> std::path::PathBuf {
    root.join(".tenet").join("inspections.json")
}

impl Rules {
    /// Les réglages, puis le fichier du projet par-dessus.
    pub fn new(settings: &crate::settings::Settings, root: Option<&Path>) -> Self {
        let mut r = Rules { level: Some(Level::parse(&settings.diagnostics_level)), overrides: HashMap::new() };
        r.add(&settings.inspection_levels, &[]);
        if let Some(text) = root.and_then(|root| std::fs::read_to_string(project_file(root)).ok())
            && let Ok(p) = serde_json::from_str::<ProjectFile>(&text)
        {
            if let Some(l) = &p.diagnostics_level {
                r.level = Some(Level::parse(l));
            }
            r.add(&p.inspection_levels, &p.disabled_inspections);
        }
        r
    }

    fn add(&mut self, levels: &BTreeMap<String, String>, off: &[String]) {
        for (code, s) in levels {
            if let Some(sev) = parse_severity(s) {
                self.overrides.insert(code.trim().to_lowercase(), sev);
            }
        }
        for code in off {
            self.overrides.insert(code.trim().to_lowercase(), None);
        }
    }

    pub fn level(&self) -> Level {
        self.level.unwrap_or(Level::Important)
    }

    /// Les diagnostics d'un analyseur, gravité revue selon le choix de l'utilisateur. La
    /// syntaxe garde toujours sa gravité.
    pub fn classify(&self, list: Vec<Diagnostic>) -> Vec<Diagnostic> {
        list.into_iter()
            .filter_map(|mut d| {
                if d.breaks_syntax() {
                    return Some(d);
                }
                let code = code_of(&d).map(str::to_lowercase);
                match code.as_deref().and_then(|c| self.overrides.get(c)) {
                    Some(None) => return None,
                    Some(Some(s)) => d.severity = *s,
                    None => {}
                }
                Some(d)
            })
            .collect()
    }
}

/// Les diagnostics montrés au niveau `level` : doublons retirés ; au niveau « errors », les
/// erreurs seulement (les autres niveaux gardent tout, le style fait la différence).
pub fn shown(mut list: Vec<Diagnostic>, level: Level) -> Vec<Diagnostic> {
    dedupe_db_row(&mut list);
    if level == Level::Errors {
        list.retain(|d| d.severity == Severity::Error);
    }
    list
}

/// `db::row()` lu sans vérification : tenet le dit clairement (`unchecked-db-row`), les constats
/// plus vagues de Mago sur la même ligne (valeur peut-être null ou false, clé peut-être absente)
/// sont retirés.
pub fn dedupe_db_row(list: &mut Vec<Diagnostic>) {
    let lines: HashSet<usize> = list.iter().filter(|d| code_of(d) == Some("unchecked-db-row")).map(|d| d.line).collect();
    if lines.is_empty() {
        return;
    }
    list.retain(|d| {
        !(d.source == "Mago" && lines.contains(&d.line) && code_of(d).is_some_and(|c| matches!(c, "possibly-null-array-access" | "possibly-false-array-access" | "possibly-undefined-string-array-index" | "possibly-undefined-int-array-index")))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(line: usize, sev: Severity, code: &str, source: &'static str) -> Diagnostic {
        Diagnostic { line, col: 0, end_line: line, end_col: 3, severity: sev, message: format!("m [{code}]"), source }
    }

    #[test]
    fn levels_and_user_overrides() {
        let list = || vec![d(1, Severity::Error, "x", "Mago"), d(2, Severity::Warning, "y", "Mago"), d(3, Severity::Weak, "z", "Mago")];
        assert_eq!(shown(list(), Level::Errors).len(), 1);
        let imp: Vec<_> = shown(list(), Level::Important).into_iter().filter(|x| Level::Important.counts(x)).collect();
        assert_eq!(imp.len(), 2);
        assert_eq!(shown(list(), Level::All).into_iter().filter(|x| Level::All.counts(x)).count(), 3);
        let mut s = crate::settings::Settings::default();
        s.inspection_levels.insert("Y".into(), "weak".into());
        s.inspection_levels.insert("x".into(), "off".into());
        s.inspection_levels.insert("z".into(), "error".into());
        let out = Rules::new(&s, None).classify(list());
        assert_eq!(out.iter().map(|x| (x.line, x.severity)).collect::<Vec<_>>(), vec![(2, Severity::Weak), (3, Severity::Error)]);
    }

    #[test]
    fn project_file_overrides_settings() {
        let dir = std::env::temp_dir().join(format!("tenet-diagfilter-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".tenet")).unwrap();
        std::fs::write(project_file(&dir), r#"{"diagnostics_level": "errors", "inspection_levels": {"y": "error"}, "disabled_inspections": ["z"]}"#).unwrap();
        let r = Rules::new(&crate::settings::Settings::default(), Some(&dir));
        assert_eq!(r.level(), Level::Errors);
        let out = r.classify(vec![d(2, Severity::Warning, "y", "Mago"), d(3, Severity::Warning, "z", "Mago")]);
        assert_eq!(out.iter().map(|x| (x.line, x.severity)).collect::<Vec<_>>(), vec![(2, Severity::Error)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn syntax_keeps_its_severity() {
        let mut s = crate::settings::Settings::default();
        s.inspection_levels.insert("syntax".into(), "off".into());
        let out = Rules::new(&s, None).classify(vec![d(1, Severity::Error, "syntax", "Mago")]);
        assert_eq!(out.len(), 1);
    }
}
