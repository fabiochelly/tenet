//! Les messages des analyseurs (PHPStan, Mago, ty, ruff), réécrits en phrases courtes comme
//! ceux d'IntelliJ : ce qui est en cause d'abord (la méthode, la variable), puis le problème et
//! quoi faire, les noms et les types en code. Le message d'origine reste en note sous la
//! phrase, pour qui veut le détail.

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

fn compiled() -> &'static Compiled {
    static R: OnceLock<Compiled> = OnceLock::new();
    R.get_or_init(|| Compiled::new(&rules(), "motif PHPStan"))
}

/// Les motifs d'une liste de règles. Chacun ancré au début du message commence par un texte
/// fixe (« Attempting to call method `… ») : seuls les motifs dont un début possible est celui
/// du message sont essayés, dans l'ordre, chacun compilé à son premier essai. Un ensemble de
/// tous les motifs (RegexSet) répondait en un passage, mais ses caches (un par fil qui lisait
/// des messages) et ceux des motifs compilés d'avance gardaient une quarantaine de Mo pour les
/// seuls motifs de Mago (`\w` en Unicode, `.+` : des automates énormes).
struct Compiled {
    rules: Vec<Rule>,
    what: &'static str,
}

struct Rule {
    pattern: &'static str,
    /// Les débuts possibles d'une correspondance (None : n'importe lequel).
    starts: Option<Vec<Vec<u8>>>,
    re: OnceLock<Regex>,
}

impl Compiled {
    fn new(rules: &[(&'static str, &'static str)], what: &'static str) -> Self {
        let rules = rules.iter().map(|&(pattern, _)| Rule { pattern, starts: starts(pattern), re: OnceLock::new() }).collect();
        Compiled { rules, what }
    }

    /// Le motif de la règle `i`, compilé à son premier usage.
    fn re(&self, i: usize) -> &Regex {
        let r = &self.rules[i];
        r.re.get_or_init(|| Regex::new(r.pattern).expect(self.what))
    }

    /// La première règle (dans l'ordre) dont le motif correspond au message, et ses groupes.
    fn first<'m>(&self, message: &'m str) -> Option<(usize, regex::Captures<'m>)> {
        self.rules.iter().enumerate().filter(|(_, r)| r.starts.as_ref().is_none_or(|s| s.iter().any(|lit| message.as_bytes().starts_with(lit)))).find_map(|(i, _)| Some((i, self.re(i).captures(message)?)))
    }
}

/// Les débuts possibles d'une correspondance d'un motif ancré au début du texte (`^`) : un
/// message qui ne commence par aucun ne peut pas lui correspondre. None : motif non ancré, ou
/// début quelconque.
fn starts(pattern: &str) -> Option<Vec<Vec<u8>>> {
    use regex_syntax::hir::{HirKind, Look, literal::{ExtractKind, Extractor}};
    let hir = regex_syntax::parse(pattern).ok()?;
    let anchored = match hir.kind() {
        HirKind::Concat(parts) => parts.first().is_some_and(|h| matches!(h.kind(), HirKind::Look(Look::Start))),
        _ => false,
    };
    if !anchored {
        return None;
    }
    let seq = Extractor::new().kind(ExtractKind::Prefix).extract(&hir);
    Some(seq.literals()?.iter().map(|l| l.as_bytes().to_vec()).collect())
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
    rewrite(rules, compiled(), message)
}

/// Le message réécrit par la première règle dont le motif y correspond. Les règles (leurs
/// phrases traduites) ne sont refaites que pour un message qui en a une.
fn rewrite(rules: fn() -> Vec<(&'static str, &'static str)>, res: &Compiled, message: &str) -> Option<String> {
    let message = message.trim();
    let (i, c) = res.first(message)?;
    let caps: Vec<String> = c.iter().skip(1).map(|m| arg(m.map_or("", |m| m.as_str()))).collect();
    Some(numbered(rules()[i].1, &caps))
}

// ---------------------------------------------------------------- Mago (PHP)

fn mago_rules() -> Vec<(&'static str, &'static str)> {
    vec![
        // Valeurs peut-être null ou false
        (r"^Cannot perform array access on possibly `null` value\.$", t("Lecture d'une clé sur une valeur qui peut être null : vérifiez-la avant (if, `??`, isset)")),
        (r"^Cannot perform array access on possibly `false` value\.$", t("Lecture d'une clé sur une valeur qui peut valoir false (aucun résultat, échec) : vérifiez-la avant")),
        (r"^Cannot perform array access on `null`\.$", t("Lecture d'une clé sur une valeur toujours null")),
        (r"^Attempting to call a method on `null`\.$", t("Appel de méthode sur une valeur qui peut être null : vérifiez-la avant (ou `?->`)")),
        (r"^Attempting to access a property on a possibly `null` value\.$", t("Accès à une propriété d'une valeur qui peut être null : vérifiez-la avant (ou `?->`)")),
        (r"^Attempting to access a property on an expression that is always `null`\.$", t("Accès à une propriété d'une valeur toujours null")),
        (r"^Attempting to call method `(\w+)\(?\)?` on type `(.+)`, which can be `(.+)`\.$", t("`{1}()` appelée sur une valeur qui peut être `{3}` (type `{2}`) : vérifiez-la avant")),
        (r"^Attempting to access a method on type `(.+)`, which can be `(.+)`\.$", t("Appel de méthode sur une valeur qui peut être `{2}` (type `{1}`)")),
        (r"^Attempting to call method `(\w+)\(?\)?` on a non-object type \(`(.+)`\)\.$", t("`{1}()` appelée sur `{2}`, qui n'est pas un objet")),
        (r"^Attempting to access property `(\$?\w+)` on type `(.+)`, which can be `(.+)`\.$", t("Accès à `{1}` sur une valeur qui peut être `{3}` (type `{2}`)")),
        (r"^Attempting to access property `(\$?\w+)` on a non-object type \(`(.+)`\)\.$", t("Accès à `{1}` sur `{2}`, qui n'est pas un objet")),
        (r"^Argument #(\d+) of (?:function|method|closure) `([^`]+)` is possibly `false`, but parameter type `(.+)` does not accept it\.$", t("`{2}()` : l'argument {1} peut valoir false (échec de la fonction qui l'a produit) alors qu'il faut `{3}`")),
        (r"^Argument #(\d+) of (?:function|method|closure) `([^`]+)` is possibly `null`, but parameter type `(.+)` does not accept it\.$", t("`{2}()` : l'argument {1} peut être null alors qu'il faut `{3}`")),
        (r"^Argument #(\d+) of (?:function|method|closure) `([^`]+)` is `(null|false)`, but parameter type `(.+)` does not accept it\.$", t("`{2}()` : l'argument {1} vaut toujours `{3}` alors qu'il faut `{4}`")),
        (r"^The first argument for `(\w+)` might be `(false|null)`\.$", t("`{1}()` peut recevoir `{2}` (la fonction qui produit la valeur a pu échouer)")),
        (r"^Expression being iterated \(type `(.+)`\) might be `(false|null)` at runtime\.$", t("foreach sur une valeur qui peut valoir `{2}` : la boucle ne ferait rien (avec un avertissement PHP)")),
        (r"^Possibly (false|null) (left|right|middle) operand used in string concatenation \(type `(.+)`\)\.$", t("Peut valoir `{1}` dans la concaténation : devient une chaîne vide")),
        (r"^(Left|Right) operand in arithmetic operation might be `(false|null)` \(type `(.+)`\)\.$", t("Calcul avec une valeur qui peut valoir `{2}` (comptée comme 0)")),
        (r"^(Left|Right) operand in `(.+)` comparison might be `(false|null)` \(type `(.+)`\)\.$", t("Comparaison `{2}` avec une valeur qui peut valoir `{3}`")),
        (r"^Possibly using `null` as an array index.*$", t("Clé peut-être null (elle devient '')")),
        // Clés de tableau
        (r"^Possibly undefined array key ('[^']*'|`[^`]*`|\d+) accessed on `.+`\.$", t("Clé {} peut-être absente de ce tableau : `?? valeur` ou isset()")),
        (r"^Possibly undefined array key accessed on `.+`\.$", t("Clé peut-être absente de ce tableau (elle ne l'est pas dans tous les cas) : `?? valeur` ou isset()")),
        (r"^Undefined list index `(\d+)` accessed on `(.+)`\.$", t("Index {1} absent de cette liste ({2})")),
        (r"^Cannot apply `unset` to an offset of non-array type `(.+)`\.$", t("unset() d'une clé sur une valeur qui peut être `{}` et non un tableau")),
        // Types
        (r"^Docblock return type `(.+)` is incompatible with native return type `(.+)`\.$", t("Le docblock annonce `{1}` (@return), la signature `{2}` : mettez-les d'accord")),
        (r"^Docblock type `(.+)` for parameter `(\$\w+)` is incompatible with native type `(.+)`\.$", t("Le docblock annonce `{1}` pour `{2}` (@param), la signature `{3}` : mettez-les d'accord")),
        (r"^Docblock type `(.+)` is incompatible with native parameter type `(.+)`\.$", t("Le docblock annonce `{1}` (@param), la signature `{2}` : mettez-les d'accord")),
        (r"^Docblock type `(.+)` for property `([^`]+)` is incompatible with native type `(.+)`\.$", t("Le docblock annonce `{1}` pour `{2}` (@var), la déclaration `{3}` : mettez-les d'accord")),
        (r"^Invalid return type for function `([^`]+)`: expected `(.+)`, but found `(.+)`\.$", t("`{1}()` doit renvoyer `{2}`, renvoie ici `{3}`")),
        (r"^Function `([^`]+)` is declared to return `(.+)` but possibly returns 'false' \(inferred as `(.+)`\)\.$", t("`{1}()` doit renvoyer `{2}` mais peut renvoyer false")),
        (r"^Function `([^`]+)` is declared to return `(.+)` but possibly returns a nullable value \(inferred as `(.+)`\)\.$", t("`{1}()` doit renvoyer `{2}` mais peut renvoyer null")),
        (r"^Invalid argument type for argument #(\d+) of `([^`]+)`: expected `(.+)`, but found `(.+)`\.$", t("`{2}()` : l'argument {1} attend `{3}`, reçoit `{4}`")),
        (r"^Cannot unpack argument of type `(.+)` because it is not an iterable type\.$", t("`...` sur `{}`, qui n'est pas un tableau")),
        (r"^Invalid type for property `(\$\w+)`: expected `(.+)`, but got `(.+)`\.$", t("La propriété `{1}` attend `{2}`, reçoit `{3}`")),
        (r"^The expression provided to `foreach` is not iterable\. It resolved to type `(.+)`, which is not iterable\.$", t("foreach sur `{}`, qui n'est pas un tableau")),
        (r"^Invalid type for (left|right) operand\.$", t("Opérande {} d'un type invalide pour cette opération")),
        (r"^Invalid type `(.+)` for (?:left|right|middle) operand in string concatenation\.$", t("`{}` ne peut pas être mis dans une chaîne")),
        (r"^Potentially casting `array` to `string`\.$", t("Peut être un tableau (par exemple `?x[]=` dans l'URL) : en texte, il donnerait « Array »")),
        (r"^Potential array in (?:left|right|middle) operand of string concatenation\.$", t("Peut être un tableau dans la concaténation : il donnerait « Array »")),
        (r"^Casting an array to int instead of counting its elements\.$", t("Un tableau converti en entier vaut 0 ou 1 : count() pour compter ses éléments ?")),
        (r"^Invalid destructuring assignment: Cannot unpack type `(.+)` into variables\.$", t("[…] = sur `{}`, qui n'est pas un tableau")),
        // Noms inconnus
        (r"^Method `(\w+)` does not exist on type `(.+)`\.$", t("Méthode `{1}()` inconnue dans `{2}`")),
        (r"^Class `(.+)` not found\.$", t("Classe `{}` introuvable")),
        (r"^Cannot find class, interface, enum, or type alias `(.+)`\.$", t("Classe ou type `{}` introuvable")),
        (r"^Class, (?:I|i)nterface,? (?:enum, )?or (?:T|t)rait `(.+)` (?:does not exist|not found)\.$", t("Classe `{}` introuvable")),
        (r"^Undefined constant: `(.+)`\.$", t("Constante `{}` non définie")),
        (r"^Static property `(\$\w+)` does not exist on class `(.+)`\.$", t("Propriété statique `{1}` inconnue dans `{2}`")),
        (r"^Property `(\$\w+)` does not exist on class `(.+)`\.$", t("Propriété `{1}` inconnue dans `{2}`")),
        (r"^Too many arguments provided for (?:method|function) `(.+)`\.$", t("`{}()` : trop d'arguments")),
        (r"^Missing return statement in function `(.+)`$", t("`{}()` : il manque un return")),
        (r"^Variable `(\$\w+)` might not have been defined on all execution paths leading to this point\.$", t("`{}` peut ne pas être définie ici (affectée seulement dans certains cas)")),
        (r"^Variable `(\$\w+)` might be undefined here because its assignment occurs within a `(\w+)` block\.$", t("`{1}` peut ne pas être définie ici : elle n'est affectée que dans le bloc `{2}`")),
        (r"^Call to deprecated function: `(\w+)`\.$", t("`{}()` est dépréciée")),
        (r"^Call to deprecated method: `(.+)`\.$", t("`{}()` est dépréciée")),
        // Logique
        (r"^This condition \(type `(.+)`\) will always evaluate to (true|false)\.$", t("Condition toujours {2}")),
        (r"^This loop condition \(type `(.+)`\) will always evaluate to (true|false)\.$", t("Condition de boucle toujours {2}")),
        (r"^Redundant ternary operator: condition is always (falsy|truthy)\.$", t("Ternaire inutile : condition toujours la même")),
        (r"^Impossible condition: variable `(\$\w+)` \(type `(.+)`\) can never be `(.+)`\.$", t("Condition impossible : `{1}` (`{2}`) n'est jamais `{3}`")),
        (r"^Duplicate array key `(.+)` detected\.$", t("Clé {} en double : la valeur précédente est perdue")),
    ]
}

fn mago_compiled() -> &'static Compiled {
    static R: OnceLock<Compiled> = OnceLock::new();
    R.get_or_init(|| Compiled::new(&mago_rules(), "motif Mago"))
}

/// Ce que tenet fait d'un constat de Mago.
#[derive(Debug, PartialEq)]
pub enum MagoVerdict {
    /// Bruit : jamais montré.
    Drop,
    /// Montré, avec sa phrase claire s'il y en a une ; `info` : rétrogradé en remarque discrète.
    Keep { clear: Option<String>, info: bool },
}

/// Codes de Mago écartés en plus de `lint::MAGO_IGNORED` : inférences sur des types trop vagues,
/// conséquences d'une autre erreur (`never`), et préférences de style.
pub const MAGO_NOISE: &[&str] = &[
    "ambiguous-object-property-access", "ambiguous-object-method-access", "ambiguous-instantiation-target", "string-member-selector", "unknown-class-instantiation",
    "implicit-to-string-cast", "redundant-condition-given-docblock-type", "docblock-type-contradiction", "property-type-coercion", "impossible-assignment", "no-value",
    "never-return", "avoid-catching-error", "mismatched-array-index", "non-iterable-object-iteration", "generic-object-iteration", "invalid-member-selector",
    "unknown-iterator-type", "non-documented-constant", "reference-constraint-violation", "invalid-param-tag",
];

/// Codes rétrogradés en remarque : rarement un bug (false devient '' dans une chaîne…).
const MAGO_INFO: &[&str] = &[
    "possibly-false-operand", "possibly-null-operand", "array-to-string-conversion", "array-to-int-cast", "deprecated-function", "deprecated-method", "deprecated-class",
    "possibly-false-iterator", "possibly-null-iterator", "possibly-null-array-index", "impossible-condition", "redundant-ternary",
];

/// Le libellé d'une annotation secondaire de Mago (une étape du constat) en phrase claire ; les
/// libellés inconnus restent tels quels.
pub fn mago_label(label: &str) -> String {
    let label = label.trim().trim_end_matches('.');
    if label.is_empty() {
        return t("Voir aussi").to_string();
    }
    static RULES: OnceLock<Vec<Regex>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        [
            r"^In class (`[^`]+`)$",
            r"^(`[^`]+`) called here$",
            r"^(?:This|This expression) has (?:the general )?type (`[^`]+`)$",
            r"^This may be an array \(type (`[^`]+`)\)$",
            r"^(?:Called )?[Oo]n (?:an )?(?:instance of )?(?:final )?(?:class )?(`[^`]+`)$",
            r"^(`[^`]+`) (?:was )?marked (?:as )?deprecated here$",
            r"^(`[^`]+`) defined here$",
            r"^(`[^`]+`) is declared 'final' here$",
        ]
        .into_iter()
        .filter_map(|re| Regex::new(re).ok())
        .collect()
    });
    for (i, re) in rules.iter().enumerate() {
        if let Some(c) = re.captures(label) {
            let fr = match i {
                0 => t("Dans la classe {}"),
                1 => t("{} appelé ici"),
                2 => t("Cette expression est de type {}"),
                3 => t("Peut être un tableau (type {})"),
                4 => t("Sur un objet {}"),
                5 => t("{} est marqué obsolète ici"),
                6 => t("{} déclaré ici"),
                _ => t("{} est déclaré final ici"),
            };
            return fill(fr, &[&c[1].to_string() as &dyn std::fmt::Display]);
        }
    }
    match label {
        "Property declared here" => t("Propriété déclarée ici"),
        "Original function defined here" => t("Déclaration d'origine de la fonction"),
        "the same case value first appears here" | "an earlier case has the same value" => t("Première occurrence de cette valeur"),
        "For this function call" => t("Dans cet appel"),
        "In this match expression" => t("Dans ce `match`"),
        "Property is defined as `readonly` here" | "Property is `readonly` here" => t("Propriété en lecture seule (`readonly`) ici"),
        "This `foreach` will not be executed" => t("Ce `foreach` ne s'exécute jamais"),
        "This `foreach` might not be executed" => t("Ce `foreach` peut ne pas s'exécuter"),
        "...but this path can end without a `return`" => t("…mais ce chemin peut finir sans `return`"),
        "This property needs initialization" => t("Cette propriété doit être initialisée"),
        "Constant accessed here" => t("Constante lue ici"),
        "This right-hand side will never be evaluated" => t("Cette partie droite n'est jamais évaluée"),
        _ => return label.to_string(),
    }
    .to_string()
}

pub fn mago(code: &str, message: &str) -> MagoVerdict {
    if MAGO_NOISE.contains(&code) {
        return MagoVerdict::Drop;
    }
    // Types que Mago n'a pas su déduire (`mixed`, `nonnull`, classe de vendor/ non résolue) :
    // ce qu'il en conclut n'est que du bruit.
    let vague = ["`mixed`", "`nonnull`", "truthy-mixed", "unknown-ref(", "(`mixed`)", "`array-key`"].iter().any(|v| message.contains(v));
    if vague && (code.starts_with("invalid-") || code.starts_with("possibly-invalid")) {
        return MagoVerdict::Drop;
    }
    // `$tableau && $x` : un tableau dans une condition est parfaitement valable en PHP.
    if code == "invalid-operand" && regex_logical().is_match(message) {
        return MagoVerdict::Drop;
    }
    MagoVerdict::Keep { clear: rewrite(mago_rules, mago_compiled(), message), info: MAGO_INFO.contains(&code) }
}

fn regex_logical() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^(?:Left|Right) operand in `(?:&&|\|\||and|or|xor|!)` operation").unwrap())
}

/// Plusieurs constats de Mago pour un même `return` (type invalide, peut renvoyer false, peut
/// renvoyer null) : seul le premier reste.
pub fn mago_dedupe(list: &mut Vec<crate::editor::Diagnostic>) {
    let returns: std::collections::HashSet<usize> = list.iter().filter(|d| d.message.lines().next().is_some_and(|l| l.ends_with("[invalid-return-statement]"))).map(|d| d.line).collect();
    list.retain(|d| {
        let first = d.message.lines().next().unwrap_or("");
        !((first.ends_with("[falsable-return-statement]") || first.ends_with("[nullable-return-statement]")) && returns.contains(&d.line))
    });
}

// ---------------------------------------------------------------- ty (Python)

fn ty_rules() -> Vec<(&'static str, &'static str)> {
    vec![
        (r"^Attribute `([^`]+)` is not defined on (.+) in union `([^`]+)`$", t("`.{1}` n'existe pas quand la valeur est {2} (elle peut être `{3}`) : vérifiez son type avant")),
        (r"^Attribute `([^`]+)` may be missing on object of type `([^`]+)`$", t("`.{1}` peut manquer sur `{2}`")),
        (r"^Argument to (?:function|bound method|constructor|class) `([^`]+)` is incorrect: Expected `([^`]+)`, found `([^`]+ \| None|None \| [^`]+|None)`$", t("`{1}()` attend `{2}` mais la valeur peut être None (`{3}`) : vérifiez-la avant l'appel")),
        (r"^Argument to (?:function|bound method|constructor|class) `([^`]+)` is incorrect: Expected `([^`]+)`, found `([^`]+)`$", t("`{1}()` attend `{2}`, reçoit `{3}`")),
        (r"^Object of type `([^`]+)` has no attribute `([^`]+)`$", t("`{1}` n'a pas d'attribut `{2}`")),
        (r"^Object of type `([^`]+)` is not assignable to `([^`]+)`$", t("Affectation : `{1}` ne correspond pas au type déclaré `{2}`")),
        (r"^Function can implicitly return `None`, which is not assignable to return type `([^`]+)`$", t("La fonction peut finir sans return (elle renvoie alors None) alors qu'elle doit renvoyer `{}`")),
        (r"^Return type does not match returned value: expected `([^`]+)`, found `([^`]+)`$", t("Renvoie `{2}` alors que la fonction doit renvoyer `{1}`")),
        (r"^Object of type `None` is not callable$", t("Appel d'une valeur qui peut être None : vérifiez-la avant")),
        (r"^Object of type `([^`]+)` is not callable$", t("`{}` n'est pas une fonction : elle ne peut pas être appelée")),
        (r"^Object of type `([^`]+)` may not be iterable$", t("Boucle sur une valeur qui n'est pas toujours itérable (`{}`)")),
        (r"^Object of type `([^`]+)` is not iterable$", t("`{}` n'est pas itérable : la boucle plante")),
        (r"^Cannot resolve imported module `([^`]+)`$", t("Module `{}` introuvable dans l'environnement Python (venv, dépendance à installer ?)")),
        (r"^Module `([^`]+)` has no member `([^`]+)`$", t("Le module `{1}` n'a pas de `{2}`")),
        (r"^Name `([^`]+)` used when not defined$", t("`{}` n'est pas défini")),
        (r"^Name `([^`]+)` used when possibly not defined$", t("`{}` peut ne pas être défini ici (affecté seulement dans certains cas)")),
        (r"^No argument provided for required parameter `([^`]+)`(?: of (?:function|bound method) `([^`]+)`)?$", t("Argument `{1}` manquant")),
        (r"^Too many positional arguments to (?:function|bound method|constructor) `([^`]+)`: expected (\d+), got (\d+)$", t("`{1}()` : {3} arguments donnés, {2} attendus")),
        (r"^Operator `([^`]+)` is unsupported between objects of type `([^`]+)` and `([^`]+)`$", t("Opération `{1}` impossible entre `{2}` et `{3}`")),
        (r"^Method `([^`]+)` of type `([^`]+)` is possibly unbound$", t("`{1}` peut ne pas exister sur `{2}`")),
    ]
}

fn ty_compiled() -> &'static Compiled {
    static R: OnceLock<Compiled> = OnceLock::new();
    R.get_or_init(|| Compiled::new(&ty_rules(), "motif ty"))
}

/// La phrase claire pour un message de ty, ou `None`.
pub fn humanize_ty(message: &str) -> Option<String> {
    rewrite(ty_rules, ty_compiled(), message)
}

/// Codes de ty qui plantent sûrement à l'exécution : des erreurs. Le reste (types déduits,
/// valeurs peut-être None, modules introuvables) n'est qu'un avertissement.
pub fn ty_sure_error(code: &str) -> bool {
    matches!(code, "invalid-syntax" | "unresolved-reference" | "missing-argument" | "too-many-positional-arguments" | "unknown-argument" | "parameter-already-assigned" | "invalid-return-type-outside-function")
}

// ---------------------------------------------------------------- ruff (Python)

/// Gravité choisie par tenet pour un code de ruff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuffLevel {
    Error,
    Warning,
    /// Un doute ou une préférence (`subprocess.run` sans `check=`, `except:` nu…) : pointillé.
    Weak,
    /// Style pur : discret.
    Info,
}

/// Seuls la syntaxe et les noms inconnus plantent sûrement : erreurs. Au premier plan,
/// les règles qui signalent un bug réel (mesuré sur 900 000 lignes de Python éprouvé et 309
/// bugs injectés : expressions sans effet, `await` oublié, formats faux, comparaisons
/// impossibles, redéfinitions) ; le reste (préférences, prudence, `check=`…) est un doute.
pub fn ruff_level(code: &str) -> RuffLevel {
    let style = ["I0", "UP", "EXE", "ISC", "COM", "Q0", "D", "E50", "W29", "W39", "FURB", "SIM", "PLR", "C4", "RET", "PIE", "LOG", "TRY", "EM", "ERA", "N8", "BLE", "S110", "S112", "F541", "PERF", "T20"];
    let sure = [
        "F501", "F502", "F503", "F504", "F505", "F506", "F507", "F508", "F509", "F521", "F522", "F523", "F524", "F525",
        "F601", "F602", "F621", "F622", "F631", "F632", "F633", "F701", "F702", "F707", "F811", "F901",
        "B002", "B003", "B015", "B018", "B025", "B033", "PLE",
    ];
    // Syntaxe : sans code dans les anciennes versions de ruff, `invalid-syntax` depuis.
    if code.is_empty() || code == "invalid-syntax" || code.starts_with("E9") || matches!(code, "F821" | "F822" | "F823" | "F704" | "F706") {
        RuffLevel::Error
    } else if sure.iter().any(|s| code.starts_with(s)) {
        RuffLevel::Warning
    } else if style.iter().any(|s| code.starts_with(s)) {
        RuffLevel::Info
    } else {
        RuffLevel::Weak
    }
}

/// La phrase claire pour un message de ruff (selon son code), ou `None`.
pub fn humanize_ruff(code: &str, message: &str) -> Option<String> {
    let q = |i: usize| message.split('`').nth(i).unwrap_or("").to_string();
    Some(match code {
        "F401" => crate::i18n::tr!("`{}` est importé mais jamais utilisé", q(1)),
        "F841" => crate::i18n::tr!("La variable `{}` reçoit une valeur jamais lue", q(1)),
        "F821" => crate::i18n::tr!("`{}` n'est pas défini : NameError à l'exécution", q(1)),
        "F811" => crate::i18n::tr!("`{}` est redéfini avant d'avoir servi", q(1)),
        "F541" => t("f-string sans {…} : le f est inutile").to_string(),
        "E722" => t("`except:` nu attrape aussi Ctrl-C et sys.exit() : écrivez `except Exception:`").to_string(),
        "E711" => t("Comparaison à None : écrivez `is None` / `is not None`").to_string(),
        "E712" => t("Comparaison à True/False : testez la valeur directement").to_string(),
        "BLE001" => t("`except Exception` attrape tout, bugs compris : attrapez l'exception attendue").to_string(),
        "S110" => t("`except … : pass` cache l'erreur : journalisez-la au moins").to_string(),
        "S112" => t("`except … : continue` cache l'erreur : journalisez-la au moins").to_string(),
        "SIM115" => t("open() sans `with` : le fichier peut rester ouvert en cas d'erreur").to_string(),
        "SIM102" => t("Deux `if` imbriqués peuvent n'en faire qu'un (`and`)").to_string(),
        "PLW1510" => t("`subprocess.run` sans `check=` : une commande qui échoue passe inaperçue (check=True, ou testez returncode)").to_string(),
        "PLW0602" => crate::i18n::tr!("`global {}` inutile : la fonction ne l'affecte pas", q(1)),
        "PLW0603" => crate::i18n::tr!("`global {}` : la fonction modifie une variable globale", q(1)),
        "PLR1722" => t("`exit()` est fait pour l'interpréteur interactif : utilisez `sys.exit()`").to_string(),
        "EXE001" => t("Ligne #! présente mais le fichier n'est pas exécutable (chmod +x)").to_string(),
        "EXE002" => t("Fichier exécutable sans ligne #!").to_string(),
        "I001" => t("Imports dans le désordre (ruff check --fix les trie)").to_string(),
        "UP017" => t("Écrivez `datetime.UTC` (plus court que timezone.utc)").to_string(),
        "UP032" => t("`.format()` : une f-string serait plus lisible").to_string(),
        "ISC004" => t("Deux chaînes collées dans une liste : virgule oubliée ? (sinon, entourez-les de parenthèses)").to_string(),
        "TRY002" => t("Exception générique : créez une classe d'exception propre").to_string(),
        "LOG015" => crate::i18n::tr!("`{}` sur le journal racine : utilisez logging.getLogger(__name__)", q(1)),
        "FURB188" => t("Utilisez str.removeprefix() / removesuffix()").to_string(),
        "B006" => t("Valeur par défaut modifiable (liste, dict) : partagée entre les appels ; utilisez None").to_string(),
        "B008" => t("Appel de fonction dans une valeur par défaut : évalué une seule fois, à la définition").to_string(),
        "S608" => t("Requête SQL construite par concaténation : injection SQL possible ; utilisez des paramètres").to_string(),
        "S602" | "S604" | "S605" => t("Commande lancée par le shell : injection possible si une donnée externe y entre").to_string(),
        "S105" | "S106" | "S107" => t("Mot de passe écrit dans le code : mettez-le dans la configuration ou l'environnement").to_string(),
        "S324" => t("Hachage faible (md5, sha1) : à ne pas utiliser pour la sécurité").to_string(),
        _ => return None,
    })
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
        for (c, n) in [(compiled(), rules().len()), (mago_compiled(), mago_rules().len()), (ty_compiled(), ty_rules().len())] {
            assert_eq!(c.rules.len(), n);
            for i in 0..n {
                let _ = c.re(i);
            }
        }
    }


    #[test]
    fn rewrites_mago_ty_and_ruff() {
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        let keep = |code: &str, m: &str| match mago(code, m) {
            MagoVerdict::Keep { clear, info } => (clear.unwrap_or_default(), info),
            MagoVerdict::Drop => ("<écarté>".into(), false),
        };
        assert_eq!(keep("invalid-method-access", "Attempting to call method `set()` on type `Redis|bool|null`, which can be `bool`.").0, "`set()` appelée sur une valeur qui peut être `bool` (type `Redis|bool|null`) : vérifiez-la avant");
        assert_eq!(keep("possibly-false-argument", "Argument #1 of function `base64_encode` is possibly `false`, but parameter type `string` does not accept it.").0, "`base64_encode()` : l'argument 1 peut valoir false (échec de la fonction qui l'a produit) alors qu'il faut `string`");
        assert_eq!(keep("possibly-undefined-string-array-index", "Possibly undefined array key 'tmp_name' accessed on `array{'error'?: int}`.").0, "Clé 'tmp_name' peut-être absente de ce tableau : `?? valeur` ou isset()");
        assert_eq!(keep("possibly-false-operand", "Possibly false right operand used in string concatenation (type `false|string`).").1, true);
        // Bruit : types inconnus, opérateurs logiques sur un tableau.
        assert_eq!(keep("invalid-iterator", "The expression provided to `foreach` is not iterable. It resolved to type `mixed`, which is not iterable.").0, "<écarté>");
        assert_eq!(keep("invalid-operand", "Right operand in `||` operation is an `array`.").0, "<écarté>");
        assert_eq!(keep("string-member-selector", "This member selector uses a non-literal string type (`string`).").0, "<écarté>");
        assert_eq!(humanize_ty("Argument to function `die` is incorrect: Expected `str`, found `str | None`").unwrap(), "`die()` attend `str` mais la valeur peut être None (`str | None`) : vérifiez-la avant l'appel");
        assert_eq!(humanize_ty("Attribute `startswith` is not defined on `int`, `float*` in union `str | float`").unwrap(), "`.startswith` n'existe pas quand la valeur est `int`, `float*` (elle peut être `str | float`) : vérifiez son type avant");
        assert!(!ty_sure_error("invalid-argument-type") && ty_sure_error("unresolved-reference"));
        assert_eq!(humanize_ruff("F401", "`os` imported but unused").unwrap(), "`os` est importé mais jamais utilisé");
        assert_eq!(ruff_level("I001"), RuffLevel::Info);
        assert_eq!(ruff_level("F841"), RuffLevel::Weak);
        assert_eq!(ruff_level("PLW1510"), RuffLevel::Weak);
        assert_eq!(ruff_level("B018"), RuffLevel::Warning);
        assert_eq!(ruff_level("PLE1142"), RuffLevel::Warning);
        assert_eq!(ruff_level("F821"), RuffLevel::Error);
        assert_eq!(ruff_level("invalid-syntax"), RuffLevel::Error);
    }

    /// Bilan sur une sortie de tenet-mago (une ligne JSON par fichier) :
    /// TENET_MAGO_AUDIT=fichier.jsonl cargo test -p tenet-app mago_audit -- --ignored --nocapture
    #[test]
    #[ignore]
    fn mago_audit() {
        let Some(path) = std::env::var_os("TENET_MAGO_AUDIT") else { return };
        let (mut total, mut dropped, mut clear, mut info) = (0, 0, 0, 0);
        let mut unknown: std::collections::BTreeMap<String, usize> = Default::default();
        for line in std::fs::read_to_string(path).unwrap().lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            for i in v["issues"].as_array().into_iter().flatten() {
                total += 1;
                let (code, m) = (i["code"].as_str().unwrap_or(""), i["message"].as_str().unwrap_or(""));
                match mago(code, m) {
                    MagoVerdict::Drop => dropped += 1,
                    MagoVerdict::Keep { clear: c, info: f } => {
                        info += usize::from(f);
                        if c.is_some() {
                            clear += 1;
                        } else {
                            *unknown.entry(code.to_string()).or_default() += 1;
                        }
                    }
                }
            }
        }
        println!("constats {total} ; écartés {dropped} ; réécrits {clear} ; en remarque {info} ; sans règle {:?}", unknown);
    }
}
