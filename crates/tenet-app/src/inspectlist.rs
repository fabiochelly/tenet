//! Les inspections connues, pour l'éditeur visuel de `inspection_levels` : code, analyseur,
//! gravité par défaut et une phrase claire sur ce qu'elles signalent. Les codes viennent des
//! inspections de tenet (tenet-core : phpcheck, phpflow ; sqlcheck), des listes de diagfilter.rs
//! et des codes les plus fréquents des autres analyseurs.

use std::collections::BTreeMap;

use crate::i18n::t;

/// Les gravités qu'on peut choisir, dans l'ordre des boutons.
pub const LEVELS: [&str; 5] = ["error", "warning", "weak", "info", "off"];

/// Le nom d'une gravité, traduit.
pub fn level_label(l: &str) -> &'static str {
    match l {
        "error" => t("Erreur"),
        "warning" => t("Avertissement"),
        "weak" => t("Faible"),
        "info" => t("Info"),
        _ => t("Désactivé"),
    }
}

/// Codes de syntaxe : toujours montrés, jamais dans la liste.
const SYNTAX: &[&str] = &["syntax", "syntax-error", "invalid-syntax", "parse", "phpstan.parse", "e999"];

/// Erreurs sûres signalées par défaut en erreur, mais qui relèvent du style ou du typage
/// (déplaçables vers le bas).
fn soft_error(code: &str) -> bool {
    code.starts_with("missingtype.") || code.starts_with("deadcode.") || matches!(code, "argument.type" | "return.type" | "p1006")
}

/// Un « peut-être » : null ou false possibles, union, attribut ou nom peut-être absent.
fn maybe(code: &str, default: &str) -> bool {
    default == "weak" || code.contains("possibly") || code.contains("possible-") || crate::diagfilter::WEAK_BY_DEFAULT.contains(&code)
}

/// Les gravités qui ont un sens pour ce code, de « aucun » au plus sévère dans l'ordre du
/// curseur (off, error, warning, weak, info) : une erreur sûre n'a que aucun / erreur, un
/// « peut-être » ni erreur, la syntaxe rien du tout (elle n'est pas dans la liste).
pub fn allowed_levels(code: &str) -> Vec<&'static str> {
    let code = code.to_lowercase();
    if SYNTAX.contains(&code.as_str()) {
        return Vec::new();
    }
    let default = find(&code).map(|k| k.default);
    let keep: &[&str] = match default {
        None => &LEVELS,
        Some(d) if maybe(&code, d) => &["off", "warning", "weak", "info"],
        Some("error") if !soft_error(&code) => &["off", "error"],
        Some("info") => &["off", "warning", "weak", "info"],
        Some(_) => &LEVELS,
    };
    ["off", "error", "warning", "weak", "info"].into_iter().filter(|l| keep.contains(l)).collect()
}

/// Le groupe (analyseur) d'une ligne : la clé de `diagnostics_level_by_source`, c'est-à-dire
/// la source des diagnostics en minuscules.
pub fn group_key(tool: &str) -> String {
    match tool {
        "Tenet · PHP" => "tenet".into(),
        "Tenet · SQL" => "sql".into(),
        t => t.to_lowercase(),
    }
}

/// Les gravités qu'un analyseur produit réellement, reclassements de Tenet compris (lint.rs,
/// diagfilter.rs) ; la syntaxe, toujours montrée, n'en fait pas partie.
pub fn group_levels(key: &str) -> &'static [&'static str] {
    match key {
        "tenet" | "intelephense" | "ruff" => &["error", "warning", "info"],
        "sql" => &["error", "warning"],
        // PHPStan ne classe en erreur que la syntaxe : le reste est un avertissement.
        "phpstan" => &["warning"],
        _ => &["error", "warning", "weak", "info"],
    }
}

/// Une inspection connue.
#[derive(Debug, Clone, Copy)]
pub struct Known {
    pub tool: &'static str,
    pub code: &'static str,
    /// Gravité par défaut (une de LEVELS).
    pub default: &'static str,
    /// Ce qu'elle signale (en français ; `t` pour la traduction).
    pub doc: &'static str,
}

const fn k(tool: &'static str, code: &'static str, default: &'static str, doc: &'static str) -> Known {
    Known { tool, code, default, doc }
}

pub const KNOWN: &[Known] = &[
    // tenet : PHP
    k("Tenet · PHP", "unknown-function", "error", "Appel d'une fonction qui n'existe nulle part."),
    k("Tenet · PHP", "unknown-class", "warning", "Classe inconnue du projet et de vendor/."),
    k("Tenet · PHP", "unknown-method", "error", "Méthode absente de la classe et de ses parents."),
    k("Tenet · PHP", "unknown-constant", "error", "Constante de classe inconnue."),
    k("Tenet · PHP", "too-few-args", "error", "Appel avec moins d'arguments que de paramètres obligatoires."),
    k("Tenet · PHP", "named-arg-unknown", "error", "Argument nommé que la fonction n'a pas."),
    k("Tenet · PHP", "swapped-args", "warning", "Deux arguments croisés : chacun porte le nom de l'autre paramètre."),
    k("Tenet · PHP", "private-access", "error", "Membre privé utilisé hors de sa classe."),
    k("Tenet · PHP", "protected-access", "error", "Membre protégé utilisé hors de sa famille de classes."),
    k("Tenet · PHP", "static-call-instance", "error", "Méthode d'instance appelée en statique (Classe::m())."),
    k("Tenet · PHP", "instantiate-abstract", "error", "new sur une classe abstraite ou une interface."),
    k("Tenet · PHP", "abstract-missing", "error", "Méthode abstraite du parent non écrite dans la classe."),
    k("Tenet · PHP", "incompatible-override", "error", "Méthode qui redéfinit celle d'un parent sans accepter les mêmes appels : le fichier ne se charge pas."),
    k("Tenet · PHP", "arg-type-mismatch", "error", "Valeur littérale que le type natif du paramètre refuse : TypeError à l'appel."),
    k("Tenet · PHP", "extends-final", "error", "Classe qui étend une classe final : le fichier ne se charge pas."),
    k("Tenet · PHP", "duplicate-member", "error", "Méthode, constante ou propriété déclarée deux fois : le fichier ne se charge pas."),
    k("Tenet · PHP", "default-type-mismatch", "error", "Valeur par défaut contraire au type natif : le fichier ne se charge pas."),
    k("Tenet · PHP", "duplicate-key", "warning", "Même clé écrite deux fois dans un tableau."),
    k("Tenet · PHP", "duplicate-case", "warning", "Même case deux fois dans un switch."),
    k("Tenet · PHP", "assign-in-condition", "warning", "Affectation (=) là où une comparaison (==) était sans doute voulue."),
    k("Tenet · PHP", "self-compare", "warning", "Valeur comparée à elle-même."),
    k("Tenet · PHP", "optional-before-required", "warning", "Paramètre facultatif placé avant un obligatoire."),
    k("Tenet · PHP", "unchecked-db-row", "warning", "Résultat de db::row() utilisé sans vérifier qu'une ligne a été trouvée."),
    k("Tenet · PHP", "unreachable", "warning", "Code jamais atteint, après un return, throw, exit ou break."),
    k("Tenet · PHP", "loose-numeric-string", "warning", "== avec une chaîne comme '0123', que PHP compare comme un nombre."),
    k("Tenet · PHP", "position-as-bool", "warning", "strpos(), array_search()… lus comme un booléen : la position ou la clé 0 passe pour « pas trouvé »."),
    k("Tenet · PHP", "learned-unchecked-return", "warning", "Résultat lu sans vérification alors que le projet le vérifie presque toujours (convention apprise)."),
    k("Tenet · PHP", "learned-missing-guard", "warning", "Point d'entrée sans contrôle de droits alors que ceux de sa classe en ont presque tous un (convention apprise)."),
    k("Tenet · PHP", "learned-unclosed", "warning", "Ouverture (begin, ob_start, fopen, lock…) sans fermeture dans la fonction, contre l'habitude du projet."),
    k("Tenet · PHP", "learned-raw-sql", "warning", "Donnée de la requête mise telle quelle dans du SQL alors que le projet la caste ou l'échappe presque toujours."),
    k("Tenet · PHP", "loop-off-by-one", "warning", "Boucle for jusqu'à <= count($a) qui lit $a[$i] : une case de trop."),
    k("Tenet · PHP", "switch-fallthrough", "warning", "case qui continue dans le suivant sans break ni commentaire « fall through »."),
    k("Tenet · PHP", "sprintf-args", "warning", "sprintf() ou printf() avec plus ou moins d'arguments que le format n'en demande."),
    k("Tenet · PHP", "bool-strict-compare", "warning", "Fonction qui renvoie un booléen comparée par === à un nombre ou une chaîne : toujours faux."),
    k("Tenet · PHP", "division-by-zero", "warning", "Division ou modulo par le littéral 0."),
    // tenet : connaissance des API de PHP (data/php-api.json)
    k("Tenet · PHP", "unchecked-failure", "warning", "Fonction qui renvoie false ou null en cas d'échec (DateTime::createFromFormat, getimagesize, mysqli_fetch_assoc…) dont le résultat est employé sans vérification."),
    k("Tenet · PHP", "unchecked-match", "warning", "Résultat de preg_match() ignoré, puis $m[1] lu : sans correspondance, $m est vide."),
    k("Tenet · PHP", "in-place-result", "warning", "Résultat de sort(), usort(), shuffle()… (true) pris pour le tableau ; $a = array_push($a, …)."),
    k("Tenet · PHP", "date-format", "warning", "Format de date faux : H:m (m est le mois), Y-i-d, H:i:S, Y-m-D, %Y-%m-%d, YYYY."),
    k("Tenet · PHP", "implode-order", "warning", "implode($liste, ',') : ancien ordre des arguments, retiré de PHP 8."),
    k("Tenet · PHP", "datetime-alias", "warning", "$fin = $debut->modify(…) sur un DateTime : les deux variables sont le même objet."),
    k("Tenet · PHP", "mailer-unchecked", "weak", "PHPMailer sans exceptions : résultat de send() ignoré, un courriel non parti passe inaperçu."),
    k("Tenet · PHP", "code-injection", "warning", "eval(), assert() ou create_function() d'une donnée de la requête HTTP."),
    k("Tenet · PHP", "object-injection", "warning", "unserialize() d'une donnée de la requête HTTP (injection d'objets PHP)."),
    k("Tenet · PHP", "file-inclusion", "warning", "include ou require d'un chemin venu de la requête HTTP."),
    k("Tenet · PHP", "open-redirect", "warning", "Redirection (header Location) vers une adresse venue de la requête HTTP."),
    k("Tenet · PHP", "ssrf", "warning", "Adresse venue de la requête HTTP passée à curl, file_get_contents ou un client HTTP."),
    k("Tenet · PHP", "header-injection", "warning", "En-têtes de mail() venus de la requête HTTP."),
    k("Tenet · PHP", "mass-assignment", "warning", "extract() de la requête HTTP : chaque paramètre devient une variable."),
    k("Tenet · PHP", "loose-hash-compare", "warning", "== ou != sur un hash, un jeton ou une signature : hash_equals()."),
    k("Tenet · PHP", "weak-random", "warning", "rand(), mt_rand(), uniqid()… pour un jeton, un mot de passe ou un sel."),
    k("Tenet · PHP", "weak-password-hash", "warning", "md5() ou sha1() d'un mot de passe au lieu de password_hash()."),
    k("Tenet · PHP", "insecure-cookie", "warning", "Cookie de session ou de connexion posé sans httponly."),
    k("Tenet · PHP", "unchecked-upload", "warning", "move_uploaded_file() avec le nom de l'utilisateur, sans contrôle de l'extension."),
    k("Tenet · PHP", "hardcoded-secret", "warning", "Mot de passe, clé d'API ou jeton écrit en dur dans le code."),
    k("Tenet · PHP", "xxe", "warning", "XML lu avec LIBXML_NOENT : entités externes résolues (XXE)."),
    k("Tenet · PHP", "dom-xss", "warning", "JavaScript : donnée de l'adresse (location, URLSearchParams) écrite par innerHTML, document.write ou .html()."),
    k("Tenet · PHP", "message-origin", "warning", "JavaScript : écouteur « message » de la fenêtre qui ne vérifie jamais event.origin."),
    k("Tenet · PHP", "unused-private", "info", "Méthode ou propriété privée jamais utilisée."),
    k("Tenet · PHP", "unused-variable", "weak", "Variable locale affectée mais jamais lue."),
    k("Tenet · PHP", "deprecated", "info", "Fonction ou méthode marquée @deprecated."),
    // tenet : SQL
    k("Tenet · SQL", "sql-syntax", "error", "Requête SQL mal écrite."),
    k("Tenet · SQL", "sql-no-where", "warning", "UPDATE ou DELETE sans WHERE : toute la table est touchée."),
    k("Tenet · SQL", "sql-values-count", "error", "INSERT avec plus ou moins de valeurs que de colonnes."),
    k("Tenet · SQL", "sql-injection", "warning", "Variable collée dans une requête : risque d'injection SQL."),
    k("Tenet · SQL", "sql-unknown-table", "error", "Table absente de la base."),
    k("Tenet · SQL", "sql-unknown-column", "error", "Colonne absente de la table."),
    // Mago
    k("Mago", "possibly-null-array-access", "weak", "Lecture d'une clé sur une valeur qui peut être null."),
    k("Mago", "possibly-false-array-access", "weak", "Lecture d'une clé sur une valeur qui peut valoir false."),
    k("Mago", "possibly-null-argument", "weak", "Argument qui peut être null alors que le paramètre ne l'accepte pas."),
    k("Mago", "possibly-false-argument", "weak", "Argument qui peut valoir false alors que le paramètre ne l'accepte pas."),
    k("Mago", "possibly-undefined-string-array-index", "weak", "Clé texte peut-être absente du tableau."),
    k("Mago", "possibly-undefined-int-array-index", "weak", "Indice numérique peut-être absent du tableau."),
    k("Mago", "possible-method-access-on-null", "weak", "Appel de méthode sur une valeur qui peut être null."),
    k("Mago", "possibly-null-property-access", "weak", "Accès à une propriété d'une valeur qui peut être null."),
    k("Mago", "possibly-undefined-variable", "weak", "Variable peut-être pas encore définie à cet endroit."),
    k("Mago", "no-valid-catch-type-found", "weak", "catch d'un type d'exception inconnu."),
    k("Mago", "invalid-argument", "warning", "Argument d'un type que le paramètre n'accepte pas."),
    k("Mago", "invalid-return-statement", "warning", "Valeur renvoyée d'un autre type que celui déclaré."),
    k("Mago", "invalid-method-access", "warning", "Appel de méthode sur une valeur qui n'est pas un objet."),
    k("Mago", "invalid-property-access", "warning", "Accès à une propriété d'une valeur qui n'est pas un objet."),
    k("Mago", "invalid-array-access", "warning", "Lecture d'une clé sur une valeur qui n'est pas un tableau."),
    k("Mago", "invalid-iterator", "warning", "foreach sur une valeur qui n'est pas itérable."),
    k("Mago", "non-existent-class", "error", "Classe inconnue."),
    k("Mago", "non-existent-method", "error", "Méthode inconnue."),
    k("Mago", "non-existent-function", "error", "Fonction inconnue."),
    k("Mago", "non-existent-property", "error", "Propriété inconnue."),
    // PHPStan
    k("PHPStan", "function.notfound", "error", "Fonction inconnue."),
    k("PHPStan", "class.notfound", "error", "Classe inconnue."),
    k("PHPStan", "method.notfound", "error", "Méthode inconnue."),
    k("PHPStan", "property.notfound", "error", "Propriété inconnue."),
    k("PHPStan", "argument.type", "error", "Argument d'un type que le paramètre n'accepte pas."),
    k("PHPStan", "return.type", "error", "Valeur renvoyée d'un autre type que celui déclaré."),
    k("PHPStan", "missingtype.return", "error", "Fonction sans type de retour déclaré."),
    k("PHPStan", "missingtype.parameter", "error", "Paramètre sans type déclaré."),
    k("PHPStan", "missingtype.iterablevalue", "error", "Type des éléments d'un tableau non précisé."),
    k("PHPStan", "deadcode.unreachable", "error", "Code jamais atteint."),
    // intelephense
    k("intelephense", "p1009", "error", "Type inconnu."),
    k("intelephense", "p1010", "error", "Fonction inconnue."),
    k("intelephense", "p1013", "error", "Méthode inconnue."),
    k("intelephense", "p1014", "error", "Propriété inconnue."),
    k("intelephense", "p1006", "error", "Valeur d'un type autre que celui attendu."),
    // Python
    k("ty", "unresolved-reference", "error", "Nom jamais défini."),
    k("ty", "unresolved-import", "error", "Module importé introuvable."),
    k("ty", "unresolved-attribute", "error", "Attribut inconnu de cet objet."),
    k("ty", "invalid-argument-type", "error", "Argument d'un type que le paramètre n'accepte pas."),
    k("ty", "missing-union-attribute", "weak", "Attribut absent d'une partie seulement des types possibles."),
    k("ty", "possibly-missing-attribute", "weak", "Attribut peut-être absent."),
    k("ty", "possibly-unresolved-reference", "weak", "Nom peut-être pas encore défini à cet endroit."),
    k("ty", "possibly-missing-import", "weak", "Nom importé peut-être absent du module."),
    k("ruff", "f401", "warning", "Import jamais utilisé."),
    k("ruff", "f841", "warning", "Variable affectée mais jamais lue."),
    k("ruff", "e501", "warning", "Ligne trop longue."),
    k("ruff", "f821", "error", "Nom jamais défini."),
    // JavaScript, TypeScript
    k("oxlint", "eslint(no-unused-vars)", "weak", "Variable, fonction ou paramètre jamais utilisé."),
    k("oxlint", "eslint(no-unused-expressions)", "weak", "Expression calculée sans effet."),
    k("oxlint", "eslint(no-useless-escape)", "weak", "Barre oblique inverse inutile dans une chaîne."),
    k("oxlint", "eslint(no-debugger)", "warning", "Instruction debugger oubliée."),
    k("oxlint", "eslint(no-undef)", "error", "Variable jamais déclarée."),
    k("oxlint", "eslint(no-eval)", "warning", "eval() : exécute du texte comme du code."),
    k("oxlint", "eslint(no-implied-eval)", "warning", "setTimeout('code'), new Function(…) : du texte exécuté comme du code."),
    k("oxlint", "eslint(no-script-url)", "warning", "Lien javascript: dans le code."),
    // Gabarits (pages modèles déclarées dans .tenet/inspections.json)
    k("Template", "template-stray-close", "error", "Fermeture de bloc sans ouverture : le moteur la laisse telle quelle dans la page."),
    k("Template", "template-crossed-close", "error", "Blocs croisés : la fermeture sort telle quelle dans la page."),
    k("Template", "template-crossed", "error", "Bloc fermé après un bloc ouvert avant lui."),
    k("Template", "template-unclosed", "error", "Bloc jamais fermé."),
    k("Template", "template-block-html", "warning", "Bloc qui ouvre une balise sans la fermer, ou ferme une balise ouverte hors de lui."),
    // html-validate
    k("html-validate", "close-order", "error", "Balise fermée dans le mauvais ordre, ou jamais fermée."),
    k("html-validate", "no-dup-id", "warning", "Même id sur deux éléments."),
    k("html-validate", "no-dup-attr", "error", "Même attribut deux fois sur un élément."),
    k("html-validate", "element-permitted-content", "warning", "Élément interdit à cet endroit (un bloc dans un élément de texte…)."),
    k("html-validate", "element-name", "warning", "Nom d'élément inconnu."),
    k("html-validate", "attribute-allowed-values", "warning", "Valeur d'attribut invalide."),
    k("html-validate", "unrecognized-char-ref", "error", "Entité HTML inconnue ou sans point-virgule."),
];

/// Les groupes, dans l'ordre de la liste.
#[cfg(test)]
pub fn tools() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = Vec::new();
    for k in KNOWN {
        if !v.contains(&k.tool) {
            v.push(k.tool);
        }
    }
    v
}

pub fn find(code: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|k| k.code.eq_ignore_ascii_case(code))
}

/// La gravité en vigueur pour `code` (minuscules) d'après les réglages : celle de
/// `inspection_levels`, « off » si désactivée, sinon None (défaut).
pub fn chosen(levels: &BTreeMap<String, String>, disabled: &[String], code: &str) -> Option<String> {
    if disabled.iter().any(|d| d.eq_ignore_ascii_case(code)) {
        return Some("off".into());
    }
    levels.iter().find(|(c, _)| c.eq_ignore_ascii_case(code)).map(|(_, v)| match crate::diagfilter::parse_severity(v) {
        Some(Some(crate::editor::Severity::Error)) => "error".into(),
        Some(Some(crate::editor::Severity::Warning)) => "warning".into(),
        Some(Some(crate::editor::Severity::Weak)) => "weak".into(),
        Some(Some(_)) => "info".into(),
        Some(None) => "off".into(),
        None => v.clone(),
    })
}

/// Une ligne de l'éditeur : un code connu ou seulement rencontré, combien de fois il est signalé
/// dans les fichiers ouverts.
#[derive(Debug, Clone)]
pub struct Row {
    pub code: String,
    pub tool: String,
    pub default: &'static str,
    pub doc: String,
    pub count: usize,
    pub current: Option<String>,
}

/// Les lignes à montrer : d'abord les codes signalés (les plus nombreux d'abord), puis les
/// autres par analyseur ; `filter` (code, analyseur ou phrase) et `only_changed` restreignent.
pub fn rows(levels: &BTreeMap<String, String>, disabled: &[String], seen: &BTreeMap<String, (String, usize)>, filter: &str, only_changed: bool) -> Vec<Row> {
    let mut out: Vec<Row> = KNOWN
        .iter()
        .map(|k| Row { code: k.code.into(), tool: k.tool.into(), default: k.default, doc: t(k.doc).into(), count: 0, current: chosen(levels, disabled, k.code) })
        .collect();
    // Les codes rencontrés ou réglés mais pas connus.
    let extra = seen.iter().map(|(c, (tool, _))| (c.clone(), tool.clone())).chain(levels.keys().chain(disabled.iter()).map(|c| (c.to_lowercase(), String::new())));
    for (code, tool) in extra {
        if !out.iter().any(|r| r.code.eq_ignore_ascii_case(&code)) {
            let current = chosen(levels, disabled, &code);
            out.push(Row { tool: if tool.is_empty() { t("Autres").into() } else { tool }, default: "warning", doc: String::new(), count: 0, current, code });
        }
    }
    for r in &mut out {
        r.count = seen.get(&r.code.to_lowercase()).map_or(0, |s| s.1);
    }
    let f = filter.trim().to_lowercase();
    out.retain(|r| !allowed_levels(&r.code).is_empty());
    out.retain(|r| (!only_changed || r.current.is_some()) && (f.is_empty() || r.code.to_lowercase().contains(&f) || r.tool.to_lowercase().contains(&f) || r.doc.to_lowercase().contains(&f)));
    // Tri stable : les signalés en tête.
    out.sort_by_key(|r| std::cmp::Reverse(r.count));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_covers_every_known_code() {
        for c in crate::diagfilter::WEAK_BY_DEFAULT {
            assert_eq!(find(c).map(|k| k.default), Some("weak"), "{c}");
        }
        for c in ["unknown-function", "unchecked-db-row", "sql-no-where", "possibly-missing-attribute", "p1010", "function.notfound"] {
            assert!(find(c).is_some(), "{c}");
        }
        assert!(KNOWN.iter().all(|k| LEVELS.contains(&k.default) && !k.doc.is_empty()));
        assert!(tools().starts_with(&["Tenet · PHP", "Tenet · SQL", "Mago"]));
        // Pas de doublon.
        let mut codes: Vec<_> = KNOWN.iter().map(|k| k.code).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), KNOWN.len());
    }

    #[test]
    fn only_meaningful_levels_are_offered() {
        assert_eq!(allowed_levels("unknown-function"), vec!["off", "error"]);
        assert_eq!(allowed_levels("possibly-null-array-access"), vec!["off", "warning", "weak", "info"]);
        assert_eq!(allowed_levels("missing-union-attribute"), vec!["off", "warning", "weak", "info"]);
        assert_eq!(allowed_levels("unknown-class"), vec!["off", "error", "warning", "weak", "info"]);
        assert_eq!(allowed_levels("missingtype.return"), vec!["off", "error", "warning", "weak", "info"]);
        assert_eq!(allowed_levels("unused-private"), vec!["off", "warning", "weak", "info"]);
        assert!(allowed_levels("syntax").is_empty() && allowed_levels("E999").is_empty());
        assert_eq!(allowed_levels("my-own-rule").len(), 5);
        // Chaque défaut est proposé.
        for k in KNOWN {
            assert!(allowed_levels(k.code).contains(&k.default), "{}", k.code);
        }
        assert_eq!(group_key("Tenet · SQL"), "sql");
        assert_eq!(group_levels("phpstan"), &["warning"]);
    }

    #[test]
    fn seen_codes_come_first_and_filters_apply() {
        let mut levels = BTreeMap::new();
        levels.insert("unknown-class".to_string(), "weak".to_string());
        let disabled = vec!["sql-injection".to_string()];
        let mut seen = BTreeMap::new();
        seen.insert("unreachable".to_string(), ("tenet".to_string(), 3));
        seen.insert("my-rule".to_string(), ("Mago".to_string(), 1));
        let r = rows(&levels, &disabled, &seen, "", false);
        assert_eq!((r[0].code.as_str(), r[0].count), ("unreachable", 3));
        assert_eq!(r[1].code, "my-rule");
        let changed = rows(&levels, &disabled, &seen, "", true);
        let codes: Vec<_> = changed.iter().map(|r| (r.code.as_str(), r.current.as_deref())).collect();
        assert_eq!(codes, vec![("unknown-class", Some("weak")), ("sql-injection", Some("off"))]);
        assert_eq!(rows(&levels, &disabled, &seen, "where", false).len(), 1);
    }
}
