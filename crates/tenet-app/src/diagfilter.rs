//! Ce que l'éditeur montre des diagnostics de tous les analyseurs, à la manière des profils
//! d'inspection d'IntelliJ :
//! - la gravité est revue par code : les avertissements qui, sur du PHP dynamique (statiques,
//!   globales, `$_SESSION`, tableaux sans forme), tombent presque toujours à côté deviennent
//!   « faibles » (un pointillé gris), réglable par code et par projet ;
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

/// Codes ramenés à « faible » par défaut : sur du code PHP ancien et dynamique (statiques
/// initialisées par une autre méthode, globales, `$_SESSION`, tableaux sans forme connue), ils
/// signalent un doute plutôt qu'un bug. Mesuré sur un vrai projet (voir diagaudit.rs) : ce sont
/// les plus nombreux, et presque tous à côté.
pub const WEAK_BY_DEFAULT: &[&str] = &[
    // Mago : « peut-être » null, false ou absent.
    "possibly-false-argument",
    "possibly-null-argument",
    "possibly-null-array-access",
    "possibly-false-array-access",
    "possibly-undefined-string-array-index",
    "possibly-undefined-int-array-index",
    "possible-method-access-on-null",
    "possibly-null-property-access",
    "possibly-undefined-variable",
    // Conséquence d'un type d'exception inconnu (signalé à part).
    "no-valid-catch-type-found",
    // oxlint : fonctions globales appelées depuis le HTML, paramètres de rappel, style.
    "eslint(no-unused-vars)",
    "eslint(no-unused-expressions)",
    "eslint(no-useless-escape)",
];

/// Codes de Mago dont le constat ne vaut que si le type est sûr : sur une union (`bool|dbx`,
/// `Redis|bool|null`), c'est un « peut-être », faible comme les autres.
const WEAK_ON_UNION: &[&str] = &[
    "invalid-return-statement",
    "invalid-argument",
    "invalid-method-access",
    "invalid-property-access",
    "invalid-unset",
    "invalid-destructuring-source",
    "invalid-property-assignment-value",
    "invalid-array-access",
    "invalid-iterator",
];

/// Un type entre accents graves qui est une union (`a|b`).
fn names_union(line: &str) -> bool {
    line.split('`').skip(1).step_by(2).any(|t| t.contains('|'))
}

/// La gravité par défaut d'un avertissement (`code` en minuscules) : faible pour les codes
/// bruyants, les unions, et ce qui découle d'un type `never` (déjà une erreur ailleurs).
fn default_weak(code: &str, first_line: &str) -> bool {
    WEAK_BY_DEFAULT.contains(&code) || (WEAK_ON_UNION.contains(&code) && names_union(first_line)) || first_line.contains("`never`")
}

/// Les paquets de composer.lock absents de vendor/ (dépendances installées ailleurs, dans un
/// conteneur) : les préfixes d'espaces de noms de leurs classes, en minuscules, et les noms
/// de fichiers de leurs `classmap` (TCPDF…).
fn missing_vendor(root: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(root.join("composer.lock")) else { return Vec::new() };
    let Ok(lock) = serde_json::from_str::<serde_json::Value>(&text) else { return Vec::new() };
    let mut out = Vec::new();
    for p in lock.get("packages").and_then(|v| v.as_array()).into_iter().flatten() {
        let Some(name) = p.get("name").and_then(|v| v.as_str()) else { continue };
        if root.join("vendor").join(name).is_dir() {
            continue;
        }
        let auto = p.get("autoload");
        for kind in ["psr-4", "psr-0"] {
            for prefix in auto.and_then(|a| a.get(kind)).and_then(|v| v.as_object()).into_iter().flat_map(|o| o.keys()) {
                let prefix = prefix.trim_start_matches('\\').to_lowercase();
                if prefix.len() > 2 {
                    out.push(prefix);
                }
            }
        }
        for f in auto.and_then(|a| a.get("classmap")).and_then(|v| v.as_array()).into_iter().flatten().filter_map(|v| v.as_str()) {
            if let Some(stem) = f.strip_suffix(".php").filter(|s| !s.contains('/')) {
                out.push(stem.to_lowercase());
            }
        }
    }
    out
}

/// Codes de Mago qui disent qu'un nom est inconnu, ou qui en découlent.
const UNKNOWN_NAME: &[&str] = &[
    "non-existent-class",
    "non-existent-class-like",
    "non-existent-method",
    "non-existent-property",
    "non-existent-class-constant",
    "non-existent-catch-type",
    "invalid-throw",
    // intelephense : type, méthode, propriété inconnus ; type attendu (Throwable…).
    "p1009",
    "p1013",
    "p1014",
    "p1006",
];

/// Codes d'une fonction inconnue (tenet, Mago, PHPStan, intelephense), en minuscules.
const UNKNOWN_FUNCTION: &[&str] = &["unknown-function", "non-existent-function", "function.notfound", "p1010"];

/// Les noms cités dans un message : entre accents graves ou apostrophes droites.
fn quoted(line: &str) -> impl Iterator<Item = &str> {
    line.split(['`', '\'']).skip(1).step_by(2)
}

/// Les règles d'affichage en vigueur : niveau, et gravité choisie par code (None : caché).
#[derive(Clone, Debug, Default)]
pub struct Rules {
    pub level: Option<Level>,
    pub overrides: HashMap<String, Option<Severity>>,
    /// Classes des paquets de composer.lock absents de vendor/ (voir `missing_vendor`).
    pub missing_vendor: Vec<String>,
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
        let mut r = Rules { level: Some(Level::parse(&settings.diagnostics_level)), overrides: HashMap::new(), missing_vendor: root.map(missing_vendor).unwrap_or_default() };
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

    /// Le message cite-t-il une classe d'un paquet absent de vendor/ ?
    fn from_missing_vendor(&self, first_line: &str) -> bool {
        !self.missing_vendor.is_empty()
            && quoted(first_line).any(|t| {
                let t = t.trim_start_matches('\\').to_lowercase();
                self.missing_vendor.iter().any(|p| if p.ends_with('\\') { t.starts_with(p.as_str()) } else { t == *p })
            })
    }

    pub fn level(&self) -> Level {
        self.level.unwrap_or(Level::Important)
    }

    /// Les diagnostics d'un analyseur, gravité revue : choix de l'utilisateur, sinon les codes
    /// faibles par défaut. La syntaxe garde toujours sa gravité.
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
                    None => {
                        let first = d.message.lines().next().unwrap_or("").to_string();
                        let first = first.as_str();
                        let code = code.as_deref().unwrap_or("");
                        if d.severity == Severity::Warning && default_weak(code, first) {
                            d.severity = Severity::Weak;
                        }
                        // Une fonction de PHP (extension que le serveur de langage ignore : gmp…).
                        if d.severity >= Severity::Warning && UNKNOWN_FUNCTION.contains(&code) && quoted(first).any(|t| tenet_core::phpcheck::is_native_function(t.trim_end_matches("()"))) {
                            d.severity = Severity::Weak;
                            d.message.push_str(&format!("\n→ {}", crate::i18n::t("fonction de PHP (extension) : connue de tenet et de Mago")));
                        }
                        // Une classe d'un paquet non installé ici : pas une faute du code.
                        if d.severity >= Severity::Warning && UNKNOWN_NAME.contains(&code) && self.from_missing_vendor(first) {
                            d.severity = Severity::Weak;
                            d.message.push_str(&format!("\n→ {}", crate::i18n::t("paquet de composer.lock absent de vendor/ (composer install)")));
                        }
                    }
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

    fn msg(line: usize, sev: Severity, text: &str, source: &'static str) -> Diagnostic {
        Diagnostic { line, col: 0, end_line: line, end_col: 3, severity: sev, message: text.into(), source }
    }

    /// Les reclassements mesurés sur un vrai projet : « peut-être » et unions en faible, le
    /// type sûr reste un avertissement, les erreurs sûres restent des erreurs.
    #[test]
    fn noisy_codes_become_weak() {
        let r = Rules::default();
        let sev = |m: Diagnostic| r.classify(vec![m]).pop().map(|x| x.severity);
        assert_eq!(sev(d(1, Severity::Warning, "possibly-false-argument", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(d(1, Severity::Warning, "eslint(no-unused-vars)", "oxlint")), Some(Severity::Weak));
        // Union : `bool|dbx` peut être un objet ; un `int` sûr ne l'est jamais.
        assert_eq!(sev(msg(1, Severity::Warning, "`ival()` appelée sur une valeur qui peut être `bool` (type `bool|dbx`) [invalid-method-access]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Warning, "`ival()` appelée sur `int` [invalid-method-access]", "Mago")), Some(Severity::Warning));
        assert_eq!(sev(msg(1, Severity::Warning, "`f()` doit renvoyer `array`, renvoie ici `array|false` [invalid-return-statement]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Warning, "`f()` doit renvoyer `int`, renvoie ici `faux` [invalid-return-statement]", "Mago")), Some(Severity::Warning));
        // Conséquence d'un type `never` (classe inconnue).
        assert_eq!(sev(msg(1, Severity::Warning, "Accès à `$Body` sur `never`, qui n'est pas un objet [invalid-property-access]", "Mago")), Some(Severity::Weak));
        // Les erreurs sûres et les codes de tenet ne bougent pas.
        assert_eq!(sev(d(1, Severity::Error, "non-existent-method", "Mago")), Some(Severity::Error));
        assert_eq!(sev(d(1, Severity::Warning, "unchecked-db-row", crate::inspect::SOURCE)), Some(Severity::Warning));
    }

    /// Fonction d'une extension de PHP que le serveur de langage ne connaît pas (gmp).
    #[test]
    fn native_functions_are_not_errors() {
        let r = Rules::default();
        let out = r.classify(vec![msg(1, Severity::Error, "Undefined function 'gmp_init'. [P1010]", "intelephense"), msg(2, Severity::Error, "Undefined function 'ma_fonction'. [P1010]", "intelephense")]);
        assert_eq!(out.iter().map(|x| x.severity).collect::<Vec<_>>(), vec![Severity::Weak, Severity::Error]);
    }

    /// Classes d'un paquet de composer.lock absent de vendor/ (dépendances installées dans le
    /// conteneur seulement) : faibles, avec la raison ; une classe hors des paquets reste rouge.
    #[test]
    fn classes_of_missing_packages() {
        let dir = std::env::temp_dir().join(format!("tenet-vendor-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("vendor/psr/log")).unwrap();
        std::fs::write(dir.join("composer.lock"), r#"{"packages": [
            {"name": "mpdf/mpdf", "autoload": {"psr-4": {"Mpdf\\": "src/"}}},
            {"name": "psr/log", "autoload": {"psr-4": {"Psr\\Log\\": "src/"}}},
            {"name": "tecnickcom/tcpdf", "autoload": {"classmap": ["tcpdf.php", "include"]}}]}"#).unwrap();
        let r = Rules::new(&crate::settings::Settings::default(), Some(&dir));
        let out = r.classify(vec![
            msg(1, Severity::Error, "Classe `Mpdf\\Mpdf` introuvable [non-existent-class]", "Mago"),
            msg(2, Severity::Error, "Undefined type 'Mpdf\\Config\\FontVariables'. [P1009]", "intelephense"),
            msg(3, Severity::Error, "Classe `TCPDF` introuvable [non-existent-class]", "Mago"),
            msg(4, Severity::Error, "Classe `Psr\\Log\\Nope` introuvable [non-existent-class]", "Mago"),
            msg(5, Severity::Error, "Classe `Smalot\\PdfParser\\Parser` introuvable [non-existent-class]", "Mago"),
        ]);
        assert_eq!(out.iter().map(|x| x.severity).collect::<Vec<_>>(), vec![Severity::Weak, Severity::Weak, Severity::Weak, Severity::Error, Severity::Error]);
        assert!(out[0].message.contains("vendor/"));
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
