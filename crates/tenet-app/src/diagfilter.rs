//! Ce que l'éditeur montre des diagnostics de tous les analyseurs, à la manière des profils
//! d'inspection d'IntelliJ :
//! - la gravité est revue par code : les avertissements qui, sur du PHP dynamique (statiques,
//!   globales, `$_SESSION`, tableaux sans forme), tombent presque toujours à côté deviennent
//!   « faibles » (un pointillé gris), réglable par code et par projet ;
//! - un même problème signalé par plusieurs analyseurs (tenet, Mago, PHPStan, intelephense)
//!   n'est montré qu'une fois ;
//! - le niveau d'affichage (réglage `diagnostics_level`) cache ce qui ne compte pas.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use crate::editor::{Diagnostic, Severity};
use crate::suppress::code_of;

/// Le niveau d'affichage choisi (réglage `diagnostics_level`, et par analyseur
/// `diagnostics_level_by_source`), du plus laxiste au plus sévère.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Plus rien, sauf la syntaxe.
    None,
    /// Les erreurs seulement.
    Errors,
    /// Erreurs et avertissements ; les faibles et les informations cachés tout à fait.
    Warnings,
    /// En plus, les avertissements faibles en pointillé discret, sans les compter (le défaut ;
    /// ancien nom : « important »).
    Weak,
    /// Tout, jusqu’aux informations, faibles comptés.
    All,
}

impl Level {
    pub const ALL: [Level; 5] = [Level::None, Level::Errors, Level::Warnings, Level::Weak, Level::All];

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Self::None,
            "errors" | "error" => Self::Errors,
            "warnings" | "warning" => Self::Warnings,
            "weak" | "important" => Self::Weak,
            _ => Self::All,
        }
    }

    /// Le mot du réglage.
    pub fn key(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Errors => "errors",
            Self::Warnings => "warnings",
            Self::Weak => "weak",
            Self::All => "all",
        }
    }

    /// Le niveau qui s'arrête à cette gravité (« error » : Errors…).
    pub fn up_to(severity: &str) -> Self {
        match severity {
            "off" => Self::None,
            "error" => Self::Errors,
            "warning" => Self::Warnings,
            "weak" => Self::Weak,
            _ => Self::All,
        }
    }

    /// Ce diagnostic est-il montré ? La syntaxe l'est toujours.
    pub fn admits(self, d: &Diagnostic) -> bool {
        d.breaks_syntax()
            || match self {
                Self::None => false,
                Self::Errors => d.severity == Severity::Error,
                Self::Warnings => d.severity >= Severity::Warning,
                Self::Weak => d.severity >= Severity::Weak,
                Self::All => true,
            }
    }

    /// Ce diagnostic compte-t-il (pastille, barre de défilement, panneau, F2) ? Les faibles
    /// montrés en pointillé ne comptent qu'au niveau « all ».
    pub fn counts(self, d: &Diagnostic) -> bool {
        self.admits(d)
            && match self {
                Self::None | Self::Errors => true,
                Self::Warnings | Self::Weak => d.severity >= Severity::Warning,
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
    "possibly-undefined-string-array-index",
    "possibly-false-array-access",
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

/// Codes au moins « avertissement » (comptés dans Problèmes et F2), quoi qu'en disent les
/// règles qui rendent faible : des défauts certains, quelle que soit la donnée (`null` passé tel
/// quel, accès à une valeur toujours `null`, condition toujours vraie ou fausse). Tous vrais à la
/// relecture une à une des alertes faibles de deux projets PHP (décembre 2026). Un défaut qui ne
/// survient que si une valeur vaut false ou null (« peut-être ») reste faible : il dépend d'un
/// cas qui n'arrivera peut-être jamais.
const WARNING_FLOOR: &[&str] = &["null-argument", "null-array-access", "paradoxical-condition"];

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

/// PHP (Mago, PHPStan, intelephense) : ce qui reste au premier plan. Mesuré sur 250 000
/// lignes de PHP éprouvé et 499 bugs injectés un à un : les noms inconnus, l'arité, les
/// variables non définies et les `return` manquants attrapent 482 bugs pour ~0,1 constat par
/// 1 000 lignes saines ; tout le reste (inférence de types, gardes « impossibles », cascades
/// de paquets absents) n'en attrape aucun et fait le bruit : en discret.
const PHP_FOREGROUND: &[&str] = &[
    "non-existent-class", "non-existent-class-like", "non-existent-method", "non-existent-function", "non-existent-property",
    "non-existent-class-constant", "non-existent-constant", "non-existent-attribute-class", "undefined-variable",
    "too-few-arguments", "too-many-arguments", "missing-return-statement",
    // Docblock contredit par la signature : l'un des deux ment, aux lecteurs comme aux analyseurs.
    "docblock-type-mismatch",
    "abstract-instantiation", "interface-instantiation", "non-static-method-call", "invalid-named-argument", "invalid-static-method-call",
    "duplicate-named-argument", "named-argument-not-allowed", "invalid-callable",
    "class.notfound", "interface.notfound", "attribute.notfound", "method.notfound", "staticmethod.notfound", "function.notfound",
    "property.notfound", "staticproperty.notfound", "classconstant.notfound", "constant.notfound", "variable.undefined",
    "arguments.count", "return.missing", "new.abstract", "new.interface", "staticmethod.nonstatic", "argument.unknown",
    "method.private", "method.protected", "property.private", "property.protected", "staticmethod.private", "staticmethod.protected",
    "p1005", "p1008", "p1009", "p1010", "p1011", "p1012", "p1013", "p1014", "p1075", "p1119",
    // Erreurs que PHP lève à coup sûr (corpus de bogues `tests/bugzoo`, vus en faible avant) :
    // méthode d'interface ou abstraite non écrite (fatale au chargement), `match` qui oublie un
    // cas d'une énumération (`UnhandledMatchError`), classe d'exception inconnue dans un `catch`
    // (4 vrais bogues sur crmchelly : `AwsException` sans `use`), membre privé ou protégé appelé
    // du dehors, propriété `readonly` réécrite (intelephense).
    // Pas la valeur « toujours null » de Mago seule : sur crmchelly, 13 constats, tous faux
    // (bibliothèque fpdi, statiques remplies ailleurs) ; elle remonte par accord (`agree`).
    "unimplemented-abstract-method", "unimplemented-abstract-property-hook", "p1037", "match-not-exhaustive",
    "non-existent-catch-type", "p1080", "p1056",
];

/// Erreurs fatales dès que PHP charge le fichier (vérifiées avec php 8.5) : le fichier entier
/// est cassé, comme par une erreur de syntaxe (rouge dans l'explorateur et sur l'onglet). Celles
/// de tenet (`phpcheck`, types natifs seulement) ; de Mago, l'arité d'une redéfinition (ses
/// types de redéfinition mêlent les docblocs, que PHP ne lit pas) et les méthodes abstraites
/// non écrites ; d'intelephense, ces dernières.
pub const LOAD_FATAL: &[&str] = &[
    "abstract-missing",
    "incompatible-override",
    "extends-final",
    "duplicate-member",
    "default-type-mismatch",
    "incompatible-parameter-count",
    "unimplemented-abstract-method",
    "unimplemented-abstract-property-hook",
    "p1037",
];

/// Ce code (en minuscules) casse-t-il le chargement du fichier ? Pas le constructeur : PHP ne
/// compare un constructeur qu'à un constructeur abstrait, ce que le message de Mago ne dit pas.
pub fn load_fatal(code: &str, first_line: &str) -> bool {
    LOAD_FATAL.contains(&code) && !(code == "incompatible-parameter-count" && first_line.contains("::__construct()"))
}

/// Codes de Mago au premier plan seulement quand le message dit l'erreur sûre : visibilité
/// (« Cannot access private method… ») ou `readonly` ; sinon (valeur peut-être `false`, union)
/// ce sont des doutes d'inférence, faibles comme avant.
fn php_certain_by_message(code: &str, first: &str) -> bool {
    let visibility = || (first.contains("Cannot access private") || first.contains("Cannot access protected")) && !names_union(first);
    match code {
        "invalid-method-access" | "invalid-property-access" => visibility(),
        "invalid-property-write" => first.contains("readonly") || visibility(),
        _ => false,
    }
}

/// Un nombre à virgule écrit en dur là où un entier est attendu (`sleep(0.1)`) : PHP le tronque
/// (`sleep(0)`, aucune pause) et émet un Deprecated à chaque appel. Tous de vrais défauts à la
/// relecture de trois projets (6 sur 6). `expected `int`, but found `float(0.1)``.
fn float_literal_to_int(message: &str) -> bool {
    let Some(at) = message.find("but found `float(") else { return false };
    let lit = &message[at + "but found `float(".len()..];
    let lit = &lit[..lit.find(')').unwrap_or(0)];
    let fraction = lit.parse::<f64>().is_ok_and(|x| x.fract() != 0.0);
    let expected = message[..at].rsplit("expected `").next().and_then(|e| e.split('`').next()).unwrap_or("");
    let int_only = expected.contains("int") && !["float", "mixed", "string", "numeric", "scalar"].iter().any(|t| expected.contains(t));
    fraction && int_only
}

/// PHP : erreurs de type au premier plan seulement quand un tableau ou un objet est opposé à
/// un scalaire (une TypeError sûre, pas une coercition : arguments échangés, 39 sur 40).
const PHP_TYPE_CERTAIN: &[&str] = &["invalid-argument", "argument.type", "p1006", "invalid-return-statement", "return.type"];

/// PHP : retirés par défaut, aucun bug attrapé (hygiène).
const PHP_OFF_BY_DEFAULT: &[&str] = &["invalid-operand", "p1132", "method.unused", "property.onlywritten", "property.unused", "throws.notthrowable"];

/// Un analyseur PHP dont la gravité est revue par [`PHP_FOREGROUND`].
fn php_source(source: &str) -> bool {
    matches!(source, "Mago" | "PHPStan" | "intelephense")
}

/// Docblock contre signature : les deux types ne peuvent jamais coïncider (`string` contre
/// `float`), l'un des deux ment. Un docblock seulement plus vague ou plus précis (`mixed`,
/// `bool` pour `false`, une classe, un tableau détaillé) n'est pas une contradiction.
fn docblock_disjoint(first: &str) -> bool {
    let types: Vec<&str> = first.split('`').skip(1).step_by(2).filter(|t| !t.starts_with('$')).collect();
    let (Some(doc), Some(native)) = (types.first(), types.last()) else { return false };
    if types.len() < 2 {
        return false;
    }
    let atoms = |t: &str| -> Option<Vec<&'static str>> {
        let mut out = Vec::new();
        for a in t.split('|') {
            let a = a.trim();
            if a.starts_with('?') {
                out.push("null");
            }
            let a = a.trim_start_matches('?');
            let base = a.split(['<', '{']).next().unwrap_or(a).to_ascii_lowercase();
            out.push(match base.as_str() {
                "string" | "non-empty-string" | "numeric-string" | "class-string" | "lowercase-string" | "literal-string" => "string",
                "int" | "positive-int" | "negative-int" | "non-negative-int" | "non-positive-int" | "non-zero-int" => "int",
                "float" => "float",
                "bool" | "true" | "false" => "bool",
                "null" | "void" => "null",
                "array" | "list" | "non-empty-array" | "non-empty-list" => "array",
                _ => return None,
            });
        }
        Some(out)
    };
    let (Some(a), Some(b)) = (atoms(doc), atoms(native)) else { return false };
    !a.iter().any(|x| b.contains(x))
}

/// Le message oppose un tableau ou un objet à un scalaire (type attendu contre type reçu),
/// sans union ni « peut-être ».
fn opposes_array_or_object(first: &str) -> bool {
    if first.contains('|') || first.contains("peut être") || first.contains("might") {
        return false;
    }
    let between = |start: &str, end: char| first.split_once(start).and_then(|(_, r)| r.split_once(end)).map(|(t, _)| t);
    let expected = between("attend `", '`').or_else(|| between("Expected type '", '\'')).or_else(|| between("renvoyer `", '`'));
    let got = between("reçoit `", '`').or_else(|| between("Found '", '\'')).or_else(|| between("renvoie ici `", '`'));
    match (expected.and_then(type_kind), got.and_then(type_kind)) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

/// La sorte d'un type cité par un analyseur PHP : `s` scalaire (y compris les sous-types de Mago :
/// `non-negative-int`, `float(0.1)`, `lowercase-string`, `int<0, 10>`…), `a` tableau, `o` objet
/// ou ressource ; `None` : indécis (`mixed`, `null`, `callable`…).
fn type_kind(t: &str) -> Option<char> {
    let t = t.trim().to_lowercase();
    let base = t.split(['<', '(']).next().unwrap_or("").trim();
    let scalar_word = |w: &str| matches!(w, "string" | "int" | "integer" | "float" | "double" | "bool" | "boolean" | "vrai" | "faux" | "true" | "false" | "numeric" | "scalar" | "array-key");
    if scalar_word(base) || base.ends_with("-string") || base.ends_with("-int") || base.ends_with("-float") || base.starts_with("class-string") || base.starts_with("literal-") {
        Some('s')
    } else if ["array", "list", "non-empty-array", "non-empty-list"].iter().any(|a| t.starts_with(a)) {
        Some('a')
    } else if matches!(t.as_str(), "null" | "mixed" | "object" | "iterable" | "void" | "never") || t.starts_with("callable") || t.starts_with("closure") || t.starts_with("unknown-ref") {
        None
    } else {
        Some('o')
    }
}

/// `false` passé là où il faut un tableau, un objet ou une ressource (`fclose($fp)` juste après
/// `if (!$fp)`) : une TypeError sûre, que PHP ne convertit jamais. Le type attendu est le dernier
/// cité, dans toutes les langues du message.
fn false_where_object_needed(code: &str, first: &str) -> bool {
    code == "false-argument" && first.split('`').skip(1).step_by(2).last().is_some_and(|t| !t.contains('|') && matches!(type_kind(t), Some('a' | 'o')))
}

/// `match` sans `default` sur un sujet ouvert (`string`, `int`, `mixed`) : aucun ensemble de cas
/// ne peut l'épuiser, l'`UnhandledMatchError` des autres valeurs est voulue (une action inconnue
/// refusée). Une énumération, un booléen ou une union de littéraux, eux, s'épuisent : un cas
/// oublié y est un vrai bogue.
fn open_match_subject(first: &str) -> bool {
    let Some(t) = first.split_once("of type `").and_then(|(_, r)| r.split_once('`')).map(|(t, _)| t.trim()) else { return false };
    if t.contains('|') || t.contains('(') || t.contains('\'') || t.contains('"') || matches!(t, "bool" | "true" | "false") {
        return false;
    }
    t == "mixed" || type_kind(t) == Some('s')
}

/// Un paramètre de gabarit de docblock (`TKey`, `T`) pris pour une classe.
fn template_name(t: &str) -> bool {
    !t.contains('\\') && ((t.len() == 1 && t.chars().all(|c| c.is_ascii_uppercase())) || (t.len() > 1 && t.starts_with('T') && t[1..].starts_with(|c: char| c.is_ascii_uppercase()) && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')))
}

/// Un type entre accents graves qui est une union (`a|b`).
/// Codes Python (ty, basedpyright) qui ne visent qu'une partie d'une union ou un « peut-être ».
const PY_MAYBE: &[&str] = &[
    "missing-union-attribute",
    "possibly-missing-attribute",
    "possibly-unbound-attribute",
    "possibly-missing-import",
    "possibly-unbound-import",
    "possibly-unresolved-reference",
    "reportoptionalmemberaccess",
    "reportoptionalsubscript",
    "reportoptionaliterable",
    "reportoptionalcall",
];

/// Le message parle d'une union qui contient `Any` ou `Unknown` : le type réel est inconnu.
fn union_with_any(line: &str) -> bool {
    line.split('`').skip(1).step_by(2).any(|t| t.contains('|') && t.split('|').any(|m| matches!(m.trim(), "Any" | "Unknown")))
}

fn names_union(line: &str) -> bool {
    line.split('`').skip(1).step_by(2).any(|t| t.contains('|'))
}

/// La gravité par défaut d'un avertissement (`code` en minuscules) : faible pour les codes
/// bruyants, les unions, et ce qui découle d'un type `never` (déjà une erreur ailleurs).
fn default_weak(code: &str, first_line: &str) -> bool {
    WEAK_BY_DEFAULT.contains(&code) || (WEAK_ON_UNION.contains(&code) && names_union(first_line)) || first_line.contains("`never`")
}

/// Les préfixes d'espaces de noms des classes de paquets Composer, en minuscules, et les noms de
/// fichiers de leurs `classmap` (TCPDF…) : ceux des paquets de composer.lock absents de vendor/
/// (installés ailleurs, dans un conteneur), puis ceux des paquets installés quand vendor/ n'est
/// qu'un stub (`stubs_only`) : Mago n'en charge que ce que le projet atteint.
fn vendor_prefixes(root: &Path, unloaded: bool) -> (Vec<String>, Vec<String>) {
    let vendor = root.join(crate::deps::composer_vendor(root));
    let (mut missing, mut present) = (Vec::new(), Vec::new());
    for p in crate::deps::composer_packages(root) {
        let Some(name) = p.get("name").and_then(|v| v.as_str()) else { continue };
        let out = if !vendor.join(name).is_dir() {
            &mut missing
        } else if unloaded {
            &mut present
        } else {
            continue;
        };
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
            } else if !f.ends_with(".php") {
                // Un dossier chargé par classmap (PHPUnit) : l'espace de noms du paquet.
                if let Some(vendor) = name.split('/').next().filter(|v| v.len() > 2) {
                    out.push(format!("{vendor}\\"));
                }
            }
        }
    }
    (missing, present)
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
    // PHPStan.
    "class.notfound",
    "method.notfound",
    "staticmethod.notfound",
    "property.notfound",
    "staticproperty.notfound",
    "classconstant.notfound",
    "non-existent-attribute-class",
    "attribute.notfound",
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
    /// Classes des paquets de composer.lock absents de vendor/ (voir `vendor_prefixes`).
    pub missing_vendor: Vec<String>,
    /// Classes des paquets installés quand vendor/ n'est qu'un stub : celles que Mago n'a pas
    /// chargées (nommées autrement que le projet ne le laisse voir) existent pourtant.
    pub unloaded_vendor: Vec<String>,
    /// Seuil propre à un analyseur (source en minuscules : « mago », « tenet »…).
    pub by_source: HashMap<String, Level>,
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
    diagnostics_level_by_source: BTreeMap<String, String>,
    inspection_levels: BTreeMap<String, String>,
    disabled_inspections: Vec<String>,
}

pub fn project_file(root: &Path) -> std::path::PathBuf {
    root.join(".tenet").join("inspections.json")
}

impl Rules {
    /// Les réglages, puis le fichier du projet par-dessus.
    pub fn new(settings: &crate::settings::Settings, root: Option<&Path>) -> Self {
        let mut r = Rules::light(settings);
        (r.missing_vendor, r.unloaded_vendor) = root.map(|r| vendor_prefixes(r, crate::deps::vendor_stubs(r, settings))).unwrap_or_default();
        r.add(&settings.inspection_levels, &[]);
        if let Some(text) = root.and_then(|root| std::fs::read_to_string(project_file(root)).ok())
            && let Ok(p) = serde_json::from_str::<ProjectFile>(&text)
        {
            if let Some(l) = &p.diagnostics_level {
                r.level = Some(Level::parse(l));
            }
            r.add(&p.inspection_levels, &p.disabled_inspections);
            for (src, l) in &p.diagnostics_level_by_source {
                r.by_source.insert(src.trim().to_lowercase(), Level::parse(l));
            }
        }
        r
    }

    /// Les seuils des réglages seulement, sans lire de fichier.
    pub fn light(settings: &crate::settings::Settings) -> Self {
        let mut r = Rules { level: Some(Level::parse(&settings.diagnostics_level)), ..Default::default() };
        r.add(&settings.inspection_levels, &[]);
        for (src, l) in &settings.diagnostics_level_by_source {
            r.by_source.insert(src.trim().to_lowercase(), Level::parse(l));
        }
        r
    }

    /// Le seuil d'un analyseur : le plus laxiste du global et du sien.
    pub fn level_for(&self, source: &str) -> Level {
        let g = self.level();
        self.by_source.get(&source.to_lowercase()).map_or(g, |l| (*l).min(g))
    }

    /// Ce diagnostic compte-t-il, au seuil de son analyseur ?
    pub fn counts(&self, d: &Diagnostic) -> bool {
        self.level_for(d.source).counts(d)
    }

    /// Les diagnostics montrés : doublons retirés, chacun au seuil de son analyseur.
    pub fn shown(&self, mut list: Vec<Diagnostic>) -> Vec<Diagnostic> {
        corroborate(&mut list);
        agree(&mut list);
        dedupe_db_row(&mut list);
        dedupe_sources(&mut list);
        list.retain(|d| self.level_for(d.source).admits(d));
        list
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
        cites(&self.missing_vendor, first_line)
    }
}

/// Le message cite-t-il une classe dont l'espace de noms (ou le nom de fichier) est dans `prefixes` ?
fn cites(prefixes: &[String], first_line: &str) -> bool {
        !prefixes.is_empty()
            && quoted(first_line).chain(first_line.split_whitespace().filter(|w| w.contains('\\')).map(|w| w.trim_matches(|c: char| ".,;:()".contains(c)))).any(|t| {
                let t = t.trim_start_matches('\\').trim_end_matches("()").to_lowercase();
                prefixes.iter().any(|p| if p.ends_with('\\') { t.starts_with(p.as_str()) } else { t == *p })
            })
}

impl Rules {
    pub fn level(&self) -> Level {
        self.level.unwrap_or(Level::All)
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
                        // Python (ty, pyright) : un attribut absent d'UN des types d'une union
                        // n'est qu'un « peut-être ». Faible si l'union contient Any / Unknown
                        // (`sys.stdout` : `TextIO | Any`, `.reconfigure()` est pourtant normal),
                        // avertissement sinon, jamais une erreur rouge.
                        if PY_MAYBE.contains(&code) && d.severity >= Severity::Warning {
                            d.severity = if union_with_any(first) { Severity::Weak } else { Severity::Warning };
                        }
                        // Une fonction de PHP (extension que le serveur de langage ignore : gmp…).
                        if d.severity >= Severity::Warning && UNKNOWN_FUNCTION.contains(&code) && quoted(first).any(|t| tenet_core::phpcheck::is_native_function(t.trim_end_matches("()"))) {
                            d.severity = Severity::Weak;
                            d.message.push_str(&format!("\n→ {}", crate::i18n::t("fonction de PHP (extension) : connue de tenet et de Mago")));
                        }
                        // PHP : seuls les noms inconnus, l'arité, les variables et les `return`
                        // manquants restent au premier plan.
                        if php_source(d.source) && d.severity >= Severity::Warning {
                            if PHP_OFF_BY_DEFAULT.contains(&code) {
                                return None;
                            }
                            // strict_types=1 : un écart de type lève une TypeError, conversion ou non.
                            let strict = d.message.contains("strict_types=1") && matches!(code, "invalid-return-statement" | "invalid-argument" | "null-argument" | "invalid-property-assignment-value");
                            let keep = strict || PHP_FOREGROUND.contains(&code) || php_certain_by_message(code, first) || (PHP_TYPE_CERTAIN.contains(&code) && opposes_array_or_object(first)) || false_where_object_needed(code, first);
                            // Mago dit « `null` ne s'appelle pas » pour la part `null` d'un `?Closure` :
                            // un « peut-être », comme les autres valeurs peut-être null.
                            let maybe = (code == "invalid-callable" && first.contains("`null`"))
                                || (code == "docblock-type-mismatch" && !docblock_disjoint(first))
                                || (code == "variable.undefined" && (first.contains("might not") || first.contains("peut-être")))
                                || (matches!(code, "non-existent-class-like" | "class.notfound" | "p1009") && quoted(first).any(template_name))
                                || (code == "match-not-exhaustive" && open_match_subject(first));
                            if !keep || maybe {
                                d.severity = Severity::Weak;
                            }
                            // Le fichier ne se chargerait pas : une erreur, quelle que soit la gravité de
                            // l'analyseur.
                            if load_fatal(code, first) {
                                d.severity = Severity::Error;
                            }
                        }
                        if (WARNING_FLOOR.contains(&code) || (matches!(code, "invalid-argument" | "argument.type") && float_literal_to_int(&d.message))) && d.severity < Severity::Warning && d.severity >= Severity::Weak {
                            d.severity = Severity::Warning;
                        }
                        // Une classe d'un paquet installé que Mago n'a pas chargée (vendor/ en
                        // stub) : il ne la connaît pas, elle existe.
                        if d.source == crate::magod::SOURCE && (UNKNOWN_NAME.contains(&code) || UNKNOWN_FUNCTION.contains(&code)) && cites(&self.unloaded_vendor, first) {
                            return None;
                        }
                        // Une classe d'un paquet non installé ici : pas une faute du code.
                        if d.severity >= Severity::Warning && (UNKNOWN_NAME.contains(&code) || UNKNOWN_FUNCTION.contains(&code)) && self.from_missing_vendor(first) {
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

/// Les diagnostics montrés au niveau `level` : doublons retirés, puis ceux que le niveau admet.
pub fn shown(mut list: Vec<Diagnostic>, level: Level) -> Vec<Diagnostic> {
    corroborate(&mut list);
    agree(&mut list);
    dedupe_db_row(&mut list);
    dedupe_sources(&mut list);
    list.retain(|d| level.admits(d));
    list
}

/// PHPStan et intelephense voient des noms inconnus là où les dépendances ne sont pas
/// installées (PHPUnit et ses `assertSame`, Redis, apcu) : quand Mago ou tenet ont lu le
/// fichier, un nom inconnu qu'aucun des deux ne signale sur la même ligne passe en
/// information ; confirmé, il prend au plus leur gravité.
pub fn corroborate(list: &mut [Diagnostic]) {
    let local = |s: &str| s == "Mago" || s == crate::inspect::SOURCE;
    if !list.iter().any(|d| local(d.source)) {
        return;
    }
    let mut seen: HashMap<(usize, &'static str), Option<Severity>> = HashMap::new();
    for d in list.iter().filter(|d| local(d.source)) {
        if let Some(f) = family(d) {
            let e = seen.entry((d.line, f)).or_insert(None);
            if d.severity >= Severity::Warning {
                *e = Some(e.map_or(d.severity, |s| s.max(d.severity)));
            }
        }
    }
    for d in list.iter_mut().filter(|d| matches!(d.source, "PHPStan" | "intelephense") && d.severity >= Severity::Warning) {
        let Some(f) = family(d) else { continue };
        match seen.get(&(d.line, f)) {
            None => d.severity = Severity::Info,
            Some(Some(s)) => d.severity = d.severity.min(*s),
            // Mago ne le soupçonne qu'en faible (`__call`, variable peut-être définie) : tel quel.
            Some(None) => {}
        }
    }
}

/// La famille d'un problème, commune aux analyseurs : un même nom inconnu, un même appel au
/// mauvais nombre d'arguments… (codes de tenet, Mago, PHPStan, intelephense s'il est configuré).
fn family(d: &Diagnostic) -> Option<&'static str> {
    let code = code_of(d)?;
    Some(match code {
        "unknown-function" | "non-existent-function" | "function.notFound" | "P1010" => "function",
        "unknown-method" | "non-existent-method" | "method.notFound" | "staticMethod.notFound" | "P1013" | "non-documented-method" => "method",
        "unknown-class" | "non-existent-class" | "non-existent-class-like" | "class.notFound" | "P1009" | "non-existent-attribute-class" | "attribute.notFound" | "non-existent-catch-type" => "class",
        "unimplemented-abstract-method" | "P1037" | "abstract-missing" => "abstract-impl",
        // Redéfinition incompatible avec le parent : tenet et Mago.
        "incompatible-override" | "incompatible-parameter-count" | "incompatible-parameter-type" | "incompatible-return-type" => "override",
        "unknown-constant" | "non-existent-class-constant" | "classConstant.notFound" | "P1012" => "constant",
        "non-existent-constant" | "constant.notFound" | "P1011" => "global-constant",
        "non-existent-property" | "property.notFound" | "staticProperty.notFound" | "P1014" | "non-documented-property" => "property",
        "undefined-variable" | "variable.undefined" | "P1008" | "possibly-undefined-variable" => "variable",
        "missing-return-statement" | "return.missing" | "P1075" => "return",
        "too-few-args" | "too-few-arguments" | "arguments.count" | "P1005" => "arity",
        "too-many-args" | "too-many-arguments" | "P1119" => "arity",
        "static-call-instance" | "non-static-method-call" | "method.staticCall" => "static",
        "deprecated" | "deprecated-function" | "deprecated-method" | "deprecated-class" | "P1007" => "deprecated",
        // Méthode ou propriété privée inutilisée : tenet et Mago.
        "unused-private" | "unused-method" | "unused-property" | "method.unused" | "property.unused" => "unused-member",
        "instantiate-abstract" | "abstract-instantiation" | "interface-instantiation" | "P1001" => "abstract",
        "unreachable" | "unreachable-code" | "deadCode.unreachable" | "eslint(no-unreachable)" | "7027" => "unreachable",
        "eslint(no-undef)" | "2304" | "2552" | "2570" => "name",
        "eslint(no-func-assign)" | "2630" => "assign-fn",
        "2554" => "arity",
        // Python : ruff et ty lisent avec le même analyseur syntaxique et voient les mêmes noms
        // inconnus.
        "F821" | "unresolved-reference" => "py-name",
        "invalid-syntax" | "E999" => "py-syntax",
        _ => return None,
    })
}

/// Codes de types sûrs (ni union ni « peut-être ») que Mago, PHPStan et intelephense donnent
/// chacun à leur façon : seuls, ils restent faibles (inférence souvent à côté sur du PHP
/// dynamique, voir [`PHP_FOREGROUND`]) ; deux analyseurs indépendants d'accord sur une ligne,
/// c'est presque toujours un vrai bogue.
const PHP_TYPE_AGREEMENT: &[&str] = &["invalid-argument", "invalid-return-statement", "null-argument", "argument.type", "return.type", "p1006", "null-property-access", "method-access-on-null", "null-array-access"];

/// Le genre de problème sur lequel deux analyseurs peuvent s'accorder (voir [`agree`]) : les
/// codes de chacun, mis en correspondance un à un. Python : ty, basedpyright, ruff ; JS / TS :
/// typescript-language-server et oxlint. Les codes d'hygiène (non utilisé, style) n'y sont
/// pas : deux outils d'accord sur une variable inutilisée ne font pas un bogue.
fn agree_family(d: &Diagnostic) -> Option<&'static str> {
    let code = code_of(d)?.to_ascii_lowercase();
    if php_source(d.source) {
        return PHP_TYPE_AGREEMENT.contains(&code.as_str()).then_some("php-type");
    }
    Some(match code.as_str() {
        // Python : attribut, indice, itération ou appel sur une valeur qui peut être None.
        "missing-union-attribute" | "possibly-missing-attribute" | "reportoptionalmemberaccess" | "reportoptionalsubscript" | "reportoptionaliterable" | "reportoptionalcall" | "reportoptionaloperand" => "py-none",
        // Python : valeur renvoyée du mauvais type, ou `return` manquant sur un chemin.
        "invalid-return-type" | "invalid-explicit-return" | "invalid-implicit-return" | "reportreturntype" => "py-return",
        // Python : argument du mauvais type, manquant, en trop ou inconnu.
        "invalid-argument-type" | "missing-argument" | "too-many-positional-arguments" | "unknown-argument" | "reportargumenttype" | "reportcallissue" => "py-arg",
        // Python : attribut inconnu.
        "unresolved-attribute" | "missing-attribute" | "possibly-unbound-attribute" | "reportattributeaccessissue" => "py-attr",
        // Python : nom inconnu ou peut-être non défini.
        "unresolved-reference" | "possibly-unresolved-reference" | "possibly-unbound" | "reportundefinedvariable" | "reportpossiblyunbound" | "reportpossiblyunboundvariable" | "f821" => "py-name",
        // JS / TS.
        "eslint(no-undef)" | "2304" | "2552" => "js-name",
        "eslint(no-unreachable)" | "7027" => "js-unreachable",
        "eslint(no-dupe-keys)" | "1117" => "js-dupe-key",
        "eslint(no-const-assign)" | "2588" => "js-const",
        "eslint(no-use-before-define)" | "2448" => "js-tdz",
        _ => return None,
    })
}

/// Promotion par accord : un constat faible que deux analyseurs différents font sur la même
/// ligne, pour le même genre de problème ([`agree_family`]), remonte en avertissement. Le plus
/// clair reste, les autres sont fondus dedans (« aussi signalé par »). Prudence : jamais
/// au-delà de l'avertissement.
/// - PHP : seulement les codes de [`PHP_TYPE_AGREEMENT`], sans union ni doute dans le message
///   (les « possibly- » ne votent pas) ;
/// - Python, JS / TS : une union qui contient `Any` ou `Unknown` ne vote pas (le type réel est
///   inconnu) ; un « peut-être None » vote, puisque l'autre outil doit l'avoir vu aussi.
pub fn agree(list: &mut Vec<Diagnostic>) {
    let votes = |d: &Diagnostic| -> Option<&'static str> {
        let first = d.message.lines().next().unwrap_or("");
        let fam = agree_family(d)?;
        let ok = if fam == "php-type" {
            d.severity == Severity::Weak && !names_union(first) && !first.contains('|') && !first.contains("peut être") && !first.contains("might") && !first.contains("`never`")
        } else {
            matches!(d.severity, Severity::Weak | Severity::Warning) && !union_with_any(first) && !first.contains("`never`")
        };
        ok.then_some(fam)
    };
    let mut groups: HashMap<(usize, &'static str), Vec<usize>> = HashMap::new();
    for (i, d) in list.iter().enumerate() {
        if let Some(f) = votes(d) {
            groups.entry((d.line, f)).or_default().push(i);
        }
    }
    let mut drop = vec![false; list.len()];
    let mut any = false;
    for ids in groups.values() {
        let mut sources: Vec<&str> = ids.iter().map(|&i| list[i].source).collect();
        sources.sort_unstable();
        sources.dedup();
        if sources.len() < 2 {
            continue;
        }
        // Le plus grave d'abord, puis le plus clair.
        let best = *ids.iter().min_by_key(|&&i| (std::cmp::Reverse(list[i].severity), rank(list[i].source), list[i].source)).unwrap();
        let others: Vec<&str> = sources.into_iter().filter(|s| *s != list[best].source).collect();
        list[best].severity = list[best].severity.max(Severity::Warning);
        list[best].message.push_str(&format!("\n→ {}", crate::i18n::tr!("aussi signalé par {}", others.join(", "))));
        let dropped: Vec<usize> = ids.iter().copied().filter(|&i| list[i].source != list[best].source).collect();
        for i in dropped {
            drop[i] = true;
            any = true;
            take_steps(list, best, i);
        }
    }
    if any {
        let mut k = 0;
        list.retain(|_| {
            k += 1;
            !drop[k - 1]
        });
    }
}

/// Le constat gardé (`best`) sans étapes prend celles du doublon écarté (`dropped`) : le message
/// le plus clair, et le chemin le plus complet.
fn take_steps(list: &mut [Diagnostic], best: usize, dropped: usize) {
    if list[best].related.is_empty() && !list[dropped].related.is_empty() {
        list[best].related = list[dropped].related.clone();
    }
}

/// L'analyseur dont on garde le message quand plusieurs disent la même chose : le plus clair.
fn rank(source: &str) -> u8 {
    match source {
        crate::inspect::SOURCE => 0,
        "Mago" => 1,
        "PHPStan" => 2,
        _ => 3,
    }
}

/// Un même problème, au même endroit, signalé par plusieurs analyseurs : un seul reste (le
/// plus grave, puis le plus clair), avec les autres sources en note. Deux constats d'un même
/// analyseur ne se fondent jamais (deux méthodes inconnues sur une ligne restent deux).
pub fn dedupe_sources(list: &mut Vec<Diagnostic>) {
    // Même ligne, même famille, analyseurs différents, colonnes qui se chevauchent (ou une
    // ligne entière : PHPStan ne donne pas de colonne). Appelé à chaque image : les familles
    // sont lues une fois, et seuls les constats d'une même ligne sont comparés.
    let fam: Vec<Option<&'static str>> = list.iter().map(family).collect();
    let mut groups: HashMap<(usize, &'static str), Vec<usize>> = HashMap::new();
    for (i, f) in fam.iter().enumerate() {
        if let Some(f) = f {
            groups.entry((list[i].line, f)).or_default().push(i);
        }
    }
    let mut drop = vec![false; list.len()];
    let mut also: HashMap<usize, Vec<&'static str>> = HashMap::new();
    let mut steps: Vec<(usize, usize)> = Vec::new();
    let whole = |d: &Diagnostic| d.end_col <= d.col && d.end_line == d.line;
    let overlap = |a: &Diagnostic, b: &Diagnostic| whole(a) || whole(b) || (a.col < b.end_col.max(b.col + 1) && b.col < a.end_col.max(a.col + 1));
    // À égalité, le nom de l'analyseur départage : le constat gardé ne dépend pas de l'ordre
    // d'arrivée des analyseurs (ty ou basedpyright, l'un ou l'autre selon le plus rapide).
    let better = |a: &Diagnostic, b: &Diagnostic| (std::cmp::Reverse(a.severity), rank(a.source), a.source) < (std::cmp::Reverse(b.severity), rank(b.source), b.source);
    for ids in groups.values().filter(|g| g.len() > 1) {
        for &i in ids {
            let best = ids.iter().copied().filter(|&j| j == i || (list[j].source != list[i].source && overlap(&list[i], &list[j]))).fold(i, |b, j| if better(&list[j], &list[b]) { j } else { b });
            if best != i {
                drop[i] = true;
                also.entry(best).or_default().push(list[i].source);
                steps.push((best, i));
            }
        }
    }
    if !drop.contains(&true) {
        return;
    }
    for (best, i) in steps {
        take_steps(list, best, i);
    }
    for (i, mut srcs) in also {
        srcs.sort_unstable();
        srcs.dedup();
        list[i].message.push_str(&format!("\n→ {}", crate::i18n::tr!("aussi signalé par {}", srcs.join(", "))));
    }
    let mut k = 0;
    list.retain(|_| {
        k += 1;
        !drop[k - 1]
    });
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
        Diagnostic { line, col: 0, end_line: line, end_col: 3, severity: sev, message: format!("m [{code}]"), source, related: Vec::new() }
    }

    #[test]
    fn a_float_literal_for_an_int_is_a_warning() {
        assert!(float_literal_to_int("Invalid argument type for argument #1 of `sleep`: expected `non-negative-int`, but found `float(0.1)`."));
        assert!(!float_literal_to_int("expected `int`, but found `float(2.0)`."));
        assert!(!float_literal_to_int("expected `float|int`, but found `float(0.5)`."));
        assert!(!float_literal_to_int("expected `int`, but found `float`."));
    }

    #[test]
    fn same_problem_from_several_tools_is_shown_once() {
        let list = vec![
            d(3, Severity::Error, "non-existent-method", "Mago"),
            d(3, Severity::Error, "unknown-method", crate::inspect::SOURCE),
            d(3, Severity::Error, "P1013", "intelephense"),
            d(4, Severity::Error, "unknown-method", crate::inspect::SOURCE),
            d(3, Severity::Warning, "possibly-null-array-access", "Mago"),
        ];
        let out = shown(list, Level::All);
        assert_eq!(out.len(), 3, "{out:?}");
        let kept = out.iter().find(|x| x.line == 3 && x.severity == Severity::Error).unwrap();
        assert_eq!(kept.source, crate::inspect::SOURCE);
        assert!(kept.message.contains("Mago") && kept.message.contains("intelephense"), "{}", kept.message);
        // Le plus grave l'emporte sur le plus clair.
        let out = shown(vec![d(1, Severity::Warning, "unknown-class", crate::inspect::SOURCE), d(1, Severity::Error, "non-existent-class", "Mago")], Level::All);
        assert_eq!((out.len(), out[0].source), (1, "Mago"));
        // Python : ruff et ty sur le même nom inconnu, la même erreur de syntaxe.
        let out = shown(vec![d(2, Severity::Error, "F821", "ruff"), d(2, Severity::Error, "unresolved-reference", "ty"), d(5, Severity::Error, "invalid-syntax", "ty"), d(5, Severity::Error, "invalid-syntax", "ruff")], Level::All);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(out.iter().all(|x| x.source == "ruff" && x.message.contains("ty")), "{out:?}");
    }

    #[test]
    fn levels_and_user_overrides() {
        let list = || vec![d(1, Severity::Error, "x", "Mago"), d(2, Severity::Warning, "y", "Mago"), d(3, Severity::Weak, "z", "Mago")];
        assert_eq!(shown(list(), Level::None).len(), 0);
        assert_eq!(shown(list(), Level::Errors).len(), 1);
        // « warnings » : les faibles ne sont même plus dans la liste (ni pointillé, ni compte).
        assert_eq!(shown(list(), Level::Warnings).len(), 2);
        let weak = shown(list(), Level::Weak);
        assert_eq!((weak.len(), weak.iter().filter(|x| Level::Weak.counts(x)).count()), (3, 2));
        assert_eq!(shown(list(), Level::All).into_iter().filter(|x| Level::All.counts(x)).count(), 3);
        assert_eq!(Level::parse("important"), Level::Weak);
        assert_eq!(Level::parse("none"), Level::None);
        assert_eq!(Level::parse(""), Level::All);
        // Par analyseur : le plus laxiste des deux.
        let mut s = crate::settings::Settings::default();
        s.diagnostics_level_by_source.insert("Mago".into(), "errors".into());
        let r = Rules::light(&s);
        assert_eq!((r.level_for("mago"), r.level_for("tenet")), (Level::Errors, Level::Weak));
        let mixed = vec![d(1, Severity::Warning, "a", "Mago"), d(2, Severity::Warning, "b", "tenet")];
        assert_eq!(r.shown(mixed).iter().map(|x| x.source).collect::<Vec<_>>(), vec!["tenet"]);
        s.diagnostics_level = "none".into();
        assert_eq!(Rules::light(&s).level_for("mago"), Level::None);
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
        Diagnostic { line, col: 0, end_line: line, end_col: 3, severity: sev, message: text.into(), source, related: Vec::new() }
    }

    /// PHPStan et intelephense seuls sur un nom inconnu (dépendances absentes) : information ;
    /// confirmés par Mago, à sa gravité.
    #[test]
    fn unknown_names_need_a_local_witness() {
        let mut l = vec![
            msg(1, Severity::Warning, "Call to an undefined method T::assertSame(). [method.notFound]", "PHPStan"),
            msg(2, Severity::Error, "Undefined method 'zap'. [P1013]", "intelephense"),
            msg(2, Severity::Warning, "Méthode inconnue `zap` [non-existent-method]", "Mago"),
        ];
        corroborate(&mut l);
        assert_eq!(l.iter().map(|d| d.severity).collect::<Vec<_>>(), [Severity::Info, Severity::Warning, Severity::Warning]);
        // Sans constat de Mago ni de tenet (fichier non lu) : rien ne change.
        let mut l = vec![msg(1, Severity::Warning, "x [method.notFound]", "PHPStan")];
        corroborate(&mut l);
        assert_eq!(l[0].severity, Severity::Warning);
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
        // Type sûr mais sans bug mesuré (inférence) : faible aussi.
        assert_eq!(sev(msg(1, Severity::Warning, "`ival()` appelée sur `int` [invalid-method-access]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Warning, "`f()` doit renvoyer `array`, renvoie ici `array|false` [invalid-return-statement]", "Mago")), Some(Severity::Weak));
        // Scalaire contre scalaire (coercition) : faible ; tableau contre scalaire : sûr.
        assert_eq!(sev(msg(1, Severity::Warning, "`f()` doit renvoyer `int`, renvoie ici `faux` [invalid-return-statement]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Warning, "`f()` doit renvoyer `string`, renvoie ici `array` [invalid-return-statement]", "Mago")), Some(Severity::Warning));
        assert_eq!(sev(msg(1, Severity::Warning, "Parameter #1 $s of function planning_where expects string. Expected type 'string'. Found 'array'. [P1006]", "intelephense")), Some(Severity::Warning));
        // Hygiène : retirée ; gabarit de docblock : faible ; « might not be defined » : faible.
        assert_eq!(sev(msg(1, Severity::Warning, "Opérande invalide [invalid-operand]", "Mago")), None);
        assert_eq!(sev(msg(1, Severity::Error, "Class `TKey` not found [non-existent-class-like]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Warning, "Variable $argv might not be defined. [variable.undefined]", "PHPStan")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Warning, "Variable $x is not defined. [variable.undefined]", "PHPStan")), Some(Severity::Warning));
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
            {"name": "php-di/php-di", "autoload": {"psr-4": {"DI\\": "src/"}}},
            {"name": "tecnickcom/tcpdf", "autoload": {"classmap": ["tcpdf.php", "include"]}}],
            "packages-dev": [{"name": "phpunit/phpunit", "autoload": {"classmap": ["src/"]}}]}"#).unwrap();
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
        // Paquet de développement chargé par classmap, nom sans guillemets, fonction d'un paquet.
        let out = r.classify(vec![
            msg(1, Severity::Warning, "Call to static method assertSame() on an unknown class PHPUnit\\Framework\\Assert. [class.notFound]", "PHPStan"),
            msg(2, Severity::Error, "Fonction `DI\\autowire` introuvable [non-existent-function]", "Mago"),
        ]);
        assert_eq!(out.iter().map(|x| x.severity).collect::<Vec<_>>(), vec![Severity::Weak, Severity::Weak]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_python_union_maybe_is_never_red() {
        let s = crate::settings::Settings::default();
        let r = Rules::new(&s, None);
        let sev = |m: &str, sev| r.classify(vec![msg(1, sev, m, "ty")]).pop().map(|x| x.severity);
        // sys.stdout.reconfigure(...) : `TextIO | Any`.
        assert_eq!(sev("Attribute `reconfigure` is not defined on `TextIO` in union `TextIO | Any` [missing-union-attribute]", Severity::Error), Some(Severity::Weak));
        assert_eq!(sev("Attribute `x` is not defined on `None` in union `A | None` [missing-union-attribute]", Severity::Error), Some(Severity::Warning));
        // Une vraie erreur reste rouge.
        assert_eq!(sev("Name `foo` used when not defined [unresolved-reference]", Severity::Error), Some(Severity::Error));
    }

    /// Ce que PHP lève à coup sûr reste au premier plan ; le même code sur un doute (union,
    /// valeur peut-être `false`) reste faible.
    #[test]
    fn certain_php_errors_stay_in_front() {
        let r = Rules::default();
        let sev = |m: Diagnostic| r.classify(vec![m]).pop().map(|x| x.severity);
        assert_eq!(sev(msg(1, Severity::Error, "Class `App\\Repo` does not implement the abstract method `all`. [unimplemented-abstract-method]", "Mago")), Some(Severity::Error));
        assert_eq!(sev(msg(1, Severity::Error, "'App\\Repo' does not implement method 'all' [P1037]", "intelephense")), Some(Severity::Error));
        assert_eq!(sev(msg(1, Severity::Warning, "Non-exhaustive `match` expression: subject of type `enum(App\\Status)` is not fully handled. [match-not-exhaustive]", "Mago")), Some(Severity::Warning));
        // Sujet ouvert (une chaîne, un entier) : aucun ensemble de cas ne l'épuise, l'erreur des
        // autres valeurs est voulue.
        for t in ["string", "int", "mixed", "non-empty-string"] {
            let m = format!("Non-exhaustive `match` expression: subject of type `{t}` is not fully handled. [match-not-exhaustive]");
            assert_eq!(sev(msg(1, Severity::Warning, &m, "Mago")), Some(Severity::Weak), "{t}");
        }
        // Union de littéraux ou booléen : épuisable, un cas oublié reste signalé.
        assert_eq!(sev(msg(1, Severity::Warning, "Non-exhaustive `match` expression: subject of type `'a'|'b'` is not fully handled. [match-not-exhaustive]", "Mago")), Some(Severity::Warning));
        assert_eq!(sev(msg(1, Severity::Warning, "Non-exhaustive `match` expression: subject of type `bool` is not fully handled. [match-not-exhaustive]", "Mago")), Some(Severity::Warning));
        // Le null « certain » de Mago, seul : faible (faux sur des bibliothèques, voir plus haut).
        assert_eq!(sev(msg(1, Severity::Warning, "Accès à une propriété d'une valeur toujours null [null-property-access]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Error, "Attempting to catch an undefined class or interface: `App\\Nope`. [non-existent-catch-type]", "Mago")), Some(Severity::Error));
        assert_eq!(sev(msg(1, Severity::Error, "Cannot access private method `App\\User::secret`. [invalid-method-access]", "Mago")), Some(Severity::Error));
        assert_eq!(sev(msg(1, Severity::Error, "Cannot initialize readonly property `App\\User::$id` from within `App\\Service`. [invalid-property-write]", "Mago")), Some(Severity::Error));
        assert_eq!(sev(msg(1, Severity::Error, "Cannot access private method App\\User::secret() from Service scope. [P1080]", "intelephense")), Some(Severity::Error));
        // Le même code sur un doute : faible.
        assert_eq!(sev(msg(1, Severity::Warning, "`fetchColumn()` appelée sur une valeur qui peut être `faux` (type `PDOStatement|false`) : vérifiez-la avant [invalid-method-access]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Warning, "Écriture invalide dans `$x` [invalid-property-write]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Warning, "Accès à une propriété d'une valeur qui peut être null [possibly-null-property-access]", "Mago")), Some(Severity::Weak));
        // Deux scalaires (coercition) : faible, même pour les sous-types de Mago ; un tableau
        // contre un scalaire : une TypeError sûre.
        assert_eq!(sev(msg(1, Severity::Error, "`sleep()` : l'argument 1 attend `non-negative-int`, reçoit `float(0.1)` [invalid-argument]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Error, "`str_pad()` : l'argument 1 attend `string`, reçoit `positive-int` [invalid-argument]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Error, "`f()` : l'argument 1 attend `string`, reçoit `array<array-key, mixed>` [invalid-argument]", "Mago")), Some(Severity::Error));
        // Le type d'une classe absente (`unknown-ref`) : une conséquence, pas une faute sûre.
        assert_eq!(sev(msg(1, Severity::Error, "`f()` : l'argument 1 attend `unknown-ref(Vendor\\Node)`, reçoit `string` [invalid-argument]", "Mago")), Some(Severity::Weak));
        // `false` là où il faut une ressource ou un objet : TypeError sûre ; un scalaire : coercition.
        assert_eq!(sev(msg(1, Severity::Error, "`fclose()` : l'argument 1 vaut toujours `faux` alors qu'il faut `resource` [false-argument]", "Mago")), Some(Severity::Error));
        assert_eq!(sev(msg(1, Severity::Error, "`fclose()`: argument 1 is always `false` but `resource` is required [false-argument]", "Mago")), Some(Severity::Error));
        assert_eq!(sev(msg(1, Severity::Error, "`f()` : l'argument 2 vaut toujours `faux` alors qu'il faut `string` [false-argument]", "Mago")), Some(Severity::Weak));
        // Appeler la part `null` d'un `?Closure` : un doute.
        assert_eq!(sev(msg(1, Severity::Error, "Expression of type `null` cannot be called as a function or method. [invalid-callable]", "Mago")), Some(Severity::Weak));
        assert_eq!(sev(msg(1, Severity::Error, "Expression of type `int` cannot be called as a function or method. [invalid-callable]", "Mago")), Some(Severity::Error));
    }

    /// Deux analyseurs PHP d'accord sur un type sûr : un avertissement, une seule fois ; un
    /// seul analyseur, ou une union : faible, tel quel.
    #[test]
    fn two_php_analysers_agreeing_on_a_type() {
        let r = Rules::default();
        let both = r.classify(vec![
            msg(4, Severity::Warning, "`App\\Service::aa()` doit renvoyer `int`, renvoie ici `string` [invalid-return-statement]", "Mago"),
            msg(4, Severity::Error, "Expected type 'int'. Found 'string'. [P1006]", "intelephense"),
        ]);
        let out = shown(both, Level::All);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!((out[0].source, out[0].severity), ("Mago", Severity::Warning));
        assert!(out[0].message.contains("intelephense"));
        // Seul : reste faible.
        let alone = shown(r.classify(vec![msg(4, Severity::Warning, "`f()` doit renvoyer `int`, renvoie ici `string` [invalid-return-statement]", "Mago")]), Level::All);
        assert_eq!(alone[0].severity, Severity::Weak);
        // Une union d'un côté : pas d'accord.
        let maybe = shown(
            r.classify(vec![
                msg(4, Severity::Warning, "`f()` doit renvoyer `string`, renvoie ici `null|string` [invalid-return-statement]", "Mago"),
                msg(4, Severity::Error, "Expected type 'string'. Found 'string|null'. [P1006]", "intelephense"),
            ]),
            Level::All,
        );
        assert!(maybe.iter().all(|d| d.severity == Severity::Weak), "{maybe:?}");
        // Deux constats du même analyseur ne s'accordent pas entre eux.
        let same = shown(r.classify(vec![msg(4, Severity::Warning, "a `int` b `string` [invalid-argument]", "Mago"), msg(4, Severity::Warning, "c `int` d `string` [invalid-argument]", "Mago")]), Level::All);
        assert!(same.iter().all(|d| d.severity == Severity::Weak));
    }

    #[test]
    fn python_and_js_analysers_agreeing() {
        // Python : ty et basedpyright voient tous deux `.name` sur un Optional.
        let none = shown(
            vec![
                msg(16, Severity::Weak, "Attribute `name` is not defined on `None` in union `User | None` [missing-union-attribute]", "ty"),
                msg(16, Severity::Weak, "\"name\" is not a known attribute of \"None\" [reportOptionalMemberAccess]", "basedpyright"),
            ],
            Level::All,
        );
        assert_eq!(none.len(), 1, "{none:?}");
        assert_eq!(none[0].severity, Severity::Warning);
        assert!(none[0].message.contains("aussi signalé par"));
        // Une union avec Any : pas de vote.
        let any = shown(
            vec![
                msg(3, Severity::Weak, "Attribute `x` is not defined on `None` in union `Any | None` [missing-union-attribute]", "ty"),
                msg(3, Severity::Weak, "\"x\" is not a known attribute of \"None\" [reportOptionalMemberAccess]", "basedpyright"),
            ],
            Level::All,
        );
        assert!(any.iter().all(|d| d.severity == Severity::Weak), "{any:?}");
        // Deux genres différents sur une ligne : pas d'accord.
        let apart = shown(vec![msg(5, Severity::Weak, "x [missing-union-attribute]", "ty"), msg(5, Severity::Weak, "y [reportReturnType]", "basedpyright")], Level::All);
        assert!(apart.iter().all(|d| d.severity == Severity::Weak), "{apart:?}");
        // Seul : reste faible.
        let alone = shown(vec![msg(5, Severity::Weak, "x [reportOptionalMemberAccess]", "basedpyright")], Level::All);
        assert_eq!(alone[0].severity, Severity::Weak);
        // JS : oxlint et TypeScript sur un nom inconnu.
        let js = shown(vec![msg(9, Severity::Weak, "'totl' is not defined. [eslint(no-undef)]", "oxlint"), msg(9, Severity::Weak, "Cannot find name 'totl'. [2304]", "typescript-language-server")], Level::All);
        assert_eq!(js.len(), 1, "{js:?}");
        assert_eq!(js[0].severity, Severity::Warning);
        // Hygiène : deux outils d'accord sur une variable inutilisée ne la font pas remonter.
        let unused = shown(vec![msg(2, Severity::Weak, "'x' is declared but its value is never read. [6133]", "typescript-language-server"), msg(2, Severity::Weak, "Variable 'x' is declared but never used. [eslint(no-unused-vars)]", "oxlint")], Level::All);
        assert!(unused.iter().all(|d| d.severity == Severity::Weak), "{unused:?}");
    }

    #[test]
    fn syntax_keeps_its_severity() {
        let mut s = crate::settings::Settings::default();
        s.inspection_levels.insert("syntax".into(), "off".into());
        let out = Rules::new(&s, None).classify(vec![d(1, Severity::Error, "syntax", "Mago")]);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn docblock_contradiction_only_when_types_never_meet() {
        assert!(docblock_disjoint("Le docblock annonce `string` (@return), la signature `float` : mettez-les d'accord [docblock-type-mismatch]"));
        assert!(docblock_disjoint("Le docblock annonce `int` pour `$n` (@param), la signature `?string` : mettez-les d'accord [docblock-type-mismatch]"));
        for vague in ["`mixed` (@return), la signature `bool`", "`bool|string` pour `$r` (@param), la signature `false|string`", "`Foo` (@return), la signature `string`", "`array<int, string>` (@return), la signature `array`"] {
            assert!(!docblock_disjoint(&format!("Le docblock annonce {vague} : mettez-les d'accord")), "{vague}");
        }
    }
}
