//! Les messages de PHPStan, réécrits en phrases courtes comme ceux d'IntelliJ : ce qui est en
//! cause d'abord (la méthode, la variable), puis le problème, les noms et les types en code.
//! Le message d'origine reste en note sous la phrase, pour qui veut le détail.

use crate::i18n::{fill, t};
use regex::Regex;
use std::sync::OnceLock;

/// Les règles : motif du message anglais de PHPStan, phrase (les `{}` reçoivent les groupes
/// capturés, dans l'ordre). La première qui correspond l'emporte : les plus précises d'abord.
fn rules() -> Vec<(&'static str, &'static str)> {
    vec![
        // Variables
        (r"^Undefined variable: (\$\w+)$", t("Variable `{}` non définie")),
        (r"^Variable (\$\w+) might not be defined\.$", t("Variable `{}` peut-être non définie ici")),
        (r"^Variable (\$\w+) in isset\(\) always exists and is not nullable\.$", t("`{}` existe toujours et n'est jamais null : isset() est inutile")),
        (r"^Variable (\$\w+) in empty\(\) always exists and is not falsy\.$", t("`{}` existe toujours et n'est jamais vide : empty() est inutile")),
        // Classes, méthodes, propriétés, constantes, fonctions inconnues
        (r"^Call to an undefined static method ([\w\\]+)::(\w+)\(\)\.$", t("Méthode statique `{2}()` inconnue dans `{1}`")),
        (r"^Call to an undefined method ([^:]+)::(\w+)\(\)\.$", t("Méthode `{2}()` inconnue dans `{1}`")),
        (r"^Access to an undefined property ([^:]+)::(\$\w+)\.$", t("Propriété `{2}` inconnue dans `{1}`")),
        (r"^Access to undefined constant ([\w\\]+)::(\w+)\.$", t("Constante `{2}` inconnue dans `{1}`")),
        (r"^Call to static method (\w+)\(\) on an unknown class ([\w\\]+)\.$", t("Classe `{2}` introuvable (appel de `{1}()`)")),
        (r"^Call to method (\w+)\(\) on an unknown class ([\w\\]+)\.$", t("Classe `{2}` introuvable (appel de `{1}()`)")),
        (r"^Instantiated class ([\w\\]+) not found\.$", t("Classe `{}` introuvable")),
        (r"^Class ([\w\\]+) not found\.$", t("Classe `{}` introuvable")),
        (r"^Function ([\w\\]+) not found\.$", t("Fonction `{}()` introuvable")),
        (r"^Constant ([\w\\]+) not found\.$", t("Constante `{}` introuvable")),
        // Arguments
        (r"^Parameter #(\d+) (\$\w+) of (?:static )?(?:method|function) ([\w\\:]+?)(?:\(\))? expects (.+), (.+) given\.$", t("`{3}()` : l'argument {1} (`{2}`) attend `{4}`, reçoit `{5}`")),
        (r"^Parameter #(\d+) (\$\w+) of class ([\w\\]+) constructor expects (.+), (.+) given\.$", t("`new {3}` : l'argument {1} (`{2}`) attend `{4}`, reçoit `{5}`")),
        (r"^(?:Static )?(?:Method|Function) ([\w\\:]+?)(?:\(\))? invoked with (\d+) parameters?, (.+) required\.$", t("`{1}()` appelée avec {2} argument(s), {3} attendu(s)")),
        (r"^Class ([\w\\]+) constructor invoked with (\d+) parameters?, (.+) required\.$", t("`new {1}` avec {2} argument(s), {3} attendu(s)")),
        // Retours
        (r"^(?:Method|Function) ([\w\\:]+?)(?:\(\))? should return (.+) but return statement is missing\.$", t("`{1}()` doit renvoyer `{2}` : il manque un return")),
        (r"^(?:Method|Function) ([\w\\:]+?)(?:\(\))? should return (.+) but returns (.+)\.$", t("`{1}()` doit renvoyer `{2}`, renvoie `{3}`")),
        (r"^(?:Method|Function) ([\w\\:]+?)(?:\(\))? with return type void returns (.+) but should not return anything\.$", t("`{1}()` est void mais renvoie `{2}`")),
        // Types manquants
        (r"^(?:Method|Function) ([\w\\:]+?)(?:\(\))? has no return type specified\.$", t("`{1}()` : type de retour non déclaré")),
        (r"^(?:Method|Function) ([\w\\:]+?)(?:\(\))? has parameter (\$\w+) with no type specified\.$", t("`{1}()` : le paramètre `{2}` n'a pas de type")),
        (r"^(?:Method|Function) ([\w\\:]+?)(?:\(\))? return type has no value type specified in iterable type (\w+)\.$", t("`{1}()` : type des éléments du `{2}` renvoyé non précisé")),
        (r"^(?:Method|Function) ([\w\\:]+?)(?:\(\))? has parameter (\$\w+) with no value type specified in iterable type (\w+)\.$", t("`{1}()` : type des éléments de `{2}` non précisé")),
        (r"^Property ([\w\\]+)::(\$\w+) has no type specified\.$", t("La propriété `{2}` n'a pas de type")),
        (r"^Property ([\w\\]+)::(\$\w+) type has no value type specified in iterable type (\w+)\.$", t("La propriété `{2}` : type des éléments non précisé")),
        // Propriétés, objets, tableaux
        (r"^Property ([\w\\]+)::(\$\w+) \((.+)\) does not accept (.+)\.$", t("La propriété `{2}` (`{3}`) n'accepte pas `{4}`")),
        (r"^Cannot call method (\w+)\(\) on (.+)\.$", t("Appel de `{1}()` sur `{2}`, qui n'est pas toujours un objet")),
        (r"^Cannot access property (\$\w+) on (.+)\.$", t("Accès à `{1}` sur `{2}`, qui n'est pas toujours un objet")),
        (r"^Cannot access offset (.+) on (.+)\.$", t("Accès à la clé `{1}` sur `{2}`, qui n'est pas un tableau")),
        (r"^Offset (.+) does not exist on (.+)\.$", t("Clé `{1}` absente de `{2}`")),
        (r"^Offset (.+) might not exist on (.+)\.$", t("Clé `{1}` peut-être absente de `{2}`")),
        // Logique
        (r"^Unreachable statement - code above always terminates\.$", t("Code jamais atteint : ce qui précède se termine toujours")),
        (r"^If condition is always (true|false)\.$", t("Condition du if : toujours {}")),
        (r"^Elseif condition is always (true|false)\.$", t("Condition du elseif : toujours {}")),
        (r"^Ternary operator condition is always (true|false)\.$", t("Condition du ternaire : toujours {}")),
        (r"^(Left|Right) side of (&&|\|\|) is always (true|false)\.$", t("Côté {1} de `{2}` : toujours {3}")),
        (r"^Negated boolean expression is always (true|false)\.$", t("Négation : toujours {}")),
        (r"^Strict comparison using (===|!==) between (.+) and (.+) will always evaluate to (true|false)\.$", t("`{1}` entre `{2}` et `{3}` : toujours {4}")),
        (r"^Comparison operation .(.+). between (.+) and (.+) is always (true|false)\.$", t("`{1}` entre `{2}` et `{3}` : toujours {4}")),
        (r#"^Binary operation "(.+)" between (.+) and (.+) results in an error\.$"#, t("Opération `{1}` impossible entre `{2}` et `{3}`")),
        (r"^Result of (?:method|function) ([\w\\:]+?)(?:\(\))? \(void\) is used\.$", t("`{1}()` ne renvoie rien (void) : son résultat est utilisé")),
        (r"^Call to function (\w+)\(\) with (.+) will always evaluate to (true|false)\.$", t("`{1}()` avec `{2}` : toujours {3}")),
        (r"^Dead catch - (.+) is never thrown in the try block\.$", t("catch inutile : `{}` n'est jamais levée dans le try")),
    ]
}

fn compiled() -> &'static Vec<Regex> {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    R.get_or_init(|| rules().iter().map(|(p, _)| Regex::new(p).expect("motif PHPStan")).collect())
}

/// Un type trop long (array{…} détaillé) est abrégé ; vrai/faux dans la langue.
fn arg(s: &str) -> String {
    match s {
        "true" => t("vrai").to_string(),
        "false" => t("faux").to_string(),
        "Left" => t("gauche").to_string(),
        "Right" => t("droit").to_string(),
        _ if s.chars().count() > 60 => format!("{}…", s.chars().take(57).collect::<String>()),
        _ => s.to_string(),
    }
}

/// La phrase claire pour un message de PHPStan, ou `None` s'il n'a pas de règle.
pub fn humanize(message: &str) -> Option<String> {
    let message = message.trim();
    let rules = rules();
    for (re, (_, template)) in compiled().iter().zip(rules.iter()) {
        if let Some(c) = re.captures(message) {
            let caps: Vec<String> = c.iter().skip(1).map(|m| arg(m.map_or("", |m| m.as_str()))).collect();
            return Some(numbered(template, &caps));
        }
    }
    None
}

/// `{2}` reçoit le 2e groupe ; `{}` les prend dans l'ordre.
fn numbered(template: &str, caps: &[String]) -> String {
    if !template.contains("{1}") && !template.contains("{2}") {
        let args: Vec<&dyn std::fmt::Display> = caps.iter().map(|c| c as &dyn std::fmt::Display).collect();
        return fill(template, &args);
    }
    let mut out = template.to_string();
    for (i, c) in caps.iter().enumerate().rev() {
        out = out.replace(&format!("{{{}}}", i + 1), c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_common_messages() {
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(humanize("Parameter #1 $needle of function str_contains expects string, int given.").unwrap(), "`str_contains()` : l'argument 1 (`$needle`) attend `string`, reçoit `int`");
        assert_eq!(humanize("Call to an undefined method App\\Foo::bar().").unwrap(), "Méthode `bar()` inconnue dans `App\\Foo`");
        assert_eq!(humanize("Variable $x might not be defined.").unwrap(), "Variable `$x` peut-être non définie ici");
        assert_eq!(humanize("Method Foo::bar() should return int but returns string.").unwrap(), "`Foo::bar()` doit renvoyer `int`, renvoie `string`");
        assert_eq!(humanize("If condition is always true.").unwrap(), "Condition du if : toujours vrai");
        assert_eq!(humanize("Left side of && is always false.").unwrap(), "Côté gauche de `&&` : toujours faux");
        assert_eq!(humanize("Function foo invoked with 3 parameters, 1-2 required.").unwrap(), "`foo()` appelée avec 3 argument(s), 1-2 attendu(s)");
        assert!(humanize("Something PHPStan says that we do not know.").is_none());
        // Tous les motifs se compilent.
        assert_eq!(compiled().len(), rules().len());
    }
}
