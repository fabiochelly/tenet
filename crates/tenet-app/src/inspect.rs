//! Les inspections de tenet (`tenet_core::phpcheck`) dans l'IDE : le fichier affiché est
//! revérifié 150 ms après chaque modification, sur un fil à part ; le projet entier l'est à
//! chaque mise à jour de l'index, fichier par fichier sur tous les cœurs (rayon). Les
//! résultats rejoignent ceux des autres analyseurs (source « tenet »).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use tenet_core::phpcheck::{self, ClassInfo, Decls, FnInfo, Finding, Level, Lookup, Note, Place, key};

use crate::editor::{Diagnostic, Related, Severity};
use crate::i18n::{t, tr};
use crate::project::ProjectIndex;
use tenet_core::index::FileIndex;

pub const SOURCE: &str = "tenet";

/// L'index vu par les inspections ; `live` remplace les déclarations du fichier `skip`
/// (le texte en cours d'édition, pas encore enregistré).
struct View<'a> {
    index: Option<&'a ProjectIndex>,
    skip: Option<&'a Path>,
    /// Les déclarations du texte en cours d'édition, rangées par clé ([`key`]) une fois pour
    /// toutes, dans leur ordre : les chercher une à une à chaque nom demandé (une clé refaite
    /// pour chaque déclaration) coûtait le carré de leur nombre, des secondes pour un fichier
    /// qui déclare des milliers de fonctions.
    live_functions: HashMap<String, Vec<&'a FnInfo>>,
    live_classes: HashMap<String, Vec<&'a ClassInfo>>,
}

impl<'a> View<'a> {
    fn new(index: Option<&'a ProjectIndex>, skip: Option<&'a Path>, live: Option<&'a Decls>) -> Self {
        let (mut live_functions, mut live_classes): (HashMap<String, Vec<&FnInfo>>, HashMap<String, Vec<&ClassInfo>>) = Default::default();
        if let Some(d) = live {
            for f in &d.functions {
                live_functions.entry(key(&f.name)).or_default().push(f);
            }
            for c in &d.classes {
                live_classes.entry(key(&c.name)).or_default().push(c);
            }
        }
        View { index, skip, live_functions, live_classes }
    }
}

impl Lookup for View<'_> {
    // Les déclarations du texte en cours d'édition prennent la place de celles du fichier dans
    // l'index (rangées par chemin) : avec des homonymes dans d'autres fichiers, la première
    // trouvée (citée par les étapes « déclarée ici ») est la même qu'au balayage du fichier
    // enregistré.
    fn functions(&self, k: &str) -> Vec<&FnInfo> {
        let mut v = self.index.map(|i| i.php_functions(k, self.skip)).unwrap_or_default();
        if let Some(live) = self.live_functions.get(k) {
            let at = self.index.zip(self.skip).map_or(v.len(), |(i, rel)| i.php_rank(false, k, rel));
            v.splice(at..at, live.iter().copied());
        }
        v
    }
    fn classes(&self, k: &str) -> Vec<&ClassInfo> {
        let mut v = self.index.map(|i| i.php_classes(k, self.skip)).unwrap_or_default();
        if let Some(live) = self.live_classes.get(k) {
            let at = self.index.zip(self.skip).map_or(v.len(), |(i, rel)| i.php_rank(true, k, rel));
            v.splice(at..at, live.iter().copied());
        }
        v
    }
    fn in_vendor(&self, k: &str) -> bool {
        k.len() > 3 && self.index.is_some_and(|i| i.vendor.contains(k))
    }
    fn norms(&self) -> Option<&tenet_core::beliefs::Norms> {
        self.index.map(|i| &*i.norms)
    }
    fn class_file(&self, c: &ClassInfo) -> Option<PathBuf> {
        self.index?.php_class_file(c).cloned()
    }
    fn function_file(&self, f: &FnInfo) -> Option<PathBuf> {
        self.index?.php_function_file(f).cloned()
    }
}

/// La phrase d'une étape d'une anomalie.
pub fn note_label(n: &Note) -> String {
    let a = short(&n.arg);
    match n.what {
        "source" => tr!("Entrée de la requête HTTP : `{}`", a),
        "via" => tr!("Copiée dans `{}`", a),
        "assigned" => tr!("`{}` reçoit ici un résultat qui peut manquer", a),
        "declared" => tr!("Déclaration de `{}`", a),
        "searched" => tr!("Classe `{}` : la méthode n'y est pas, ni dans ses parents", a),
        "abstract" => tr!("Méthode abstraite à écrire : `{}`", a),
        "first" => tr!("Première occurrence de `{}`", a),
        "example" => t("Ailleurs dans le projet, la convention est suivie").to_string(),
        other => other.to_string(),
    }
}

fn short(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 60 { format!("{}…", s.chars().take(57).collect::<String>()) } else { s }
}

/// La phrase d'une anomalie, suivie de son code (affiché en pastille).
pub fn message(f: &Finding) -> String {
    let a = |i: usize| f.args.get(i).map(|s| short(s)).unwrap_or_default();
    let m = match f.code {
        "too-few-args" => tr!("`{}` : {} argument(s) donné(s), {} obligatoire(s)", a(0), a(1), a(2)),
        "too-many-args" => tr!("`{}` : {} argument(s) donné(s), {} au plus", a(0), a(1), a(2)),
        "named-arg-unknown" => tr!("`{}` n'a pas de paramètre `{}`", a(0), a(1)),
        "swapped-args" => tr!("`{1}` : `{2}` et `{3}` semblent inversés (paramètres `{4}` puis `{5}`)", a(0), a(1), a(2), a(3), a(4)),
        "unknown-function" => tr!("Fonction `{}` inconnue", a(0)),
        "unknown-class" => tr!("Classe `{}` introuvable", a(0)),
        "unknown-method" => tr!("Méthode `{}()` inconnue dans `{}`", a(0), a(1)),
        "unknown-constant" => tr!("Constante `{}` inconnue dans `{}`", a(0), a(1)),
        "static-call-instance" => tr!("`{}` n'est pas statique : l'appeler avec :: plante en PHP 8", a(0)),
        "private-access" => tr!("`{}` est privée : inaccessible d'ici", a(0)),
        "protected-access" => tr!("`{}` est protégée : inaccessible d'ici", a(0)),
        "instantiate-abstract" => tr!("`{}` est abstraite (ou une interface) : new impossible", a(0)),
        "abstract-missing" => tr!("`{}` doit écrire les méthodes abstraites héritées : {}", a(0), a(1)),
        "incompatible-override" => match f.args.get(2).map(String::as_str) {
            Some("final") => tr!("`{}` est final : `{}` ne peut pas la redéfinir (erreur fatale au chargement du fichier)", a(1), a(0)),
            Some("static") => tr!("`{}` et `{}` : l'une est statique, l'autre non (erreur fatale au chargement du fichier)", a(0), a(1)),
            Some("visibility") => tr!("`{}` est moins visible que `{}` (erreur fatale au chargement du fichier)", a(0), a(1)),
            Some("param-type") => tr!("`{}` : un paramètre a un type plus étroit que dans `{}` (erreur fatale au chargement du fichier)", a(0), a(1)),
            Some("return-type") => tr!("`{}` : type de retour incompatible avec `{}` (erreur fatale au chargement du fichier)", a(0), a(1)),
            _ => tr!("`{}` n'accepte pas les mêmes arguments que `{}` (erreur fatale au chargement du fichier)", a(0), a(1)),
        },
        "arg-type-mismatch" => tr!("`{}` : `{}` refusé par le type `{}` du paramètre (TypeError à l'appel)", a(0), a(1), a(2)),
        "extends-final" => tr!("`{}` étend `{}`, qui est final (erreur fatale au chargement du fichier)", a(0), a(1)),
        "duplicate-member" => tr!("`{}` déclaré deux fois dans la classe (erreur fatale au chargement du fichier)", a(0)),
        "default-type-mismatch" => tr!("Valeur par défaut `{}` contraire au type `{}` (erreur fatale au chargement du fichier)", a(0), a(1)),
        "deprecated" => tr!("`{}` est dépréciée", a(0)),
        "assign-in-condition" => tr!("Affectation dans la condition : `{}` (vouliez-vous == ?)", a(0)),
        "duplicate-key" => tr!("Clé {} en double : la valeur précédente est perdue", a(0)),
        "duplicate-case" => tr!("case {} en double : jamais atteint", a(0)),
        "self-compare" => tr!("Expression comparée à elle-même : `{}`", a(0)),
        "optional-before-required" => tr!("Paramètre `{}` optionnel avant un obligatoire : sa valeur par défaut ne sert jamais", a(0)),
        "unchecked-db-row" => tr!("`{}` vaut false quand db::row() ne trouve aucune ligne : `{}` est lu sans vérification (ajoutez `if (!{}) …` avant)", a(0), a(1), a(0)),
        "unreachable" => tr!("Code jamais exécuté : il suit un `{}`", a(0)),
        "unused-private" => tr!("`{}` est privée et la classe ne s'en sert jamais : à supprimer ?", a(0)),
        "unused-variable" => tr!("`{}` reçoit une valeur que la fonction ne lit jamais", a(0)),
        "loose-numeric-string" => tr!("`{}` compare {} comme un nombre ('0123' == '123', '1e3' == '1000') : utilisez `===`", a(1), a(0)),
        "position-as-bool" => tr!("`{}()` renvoie 0 quand l'élément est en première position : lu comme un booléen, 0 passe pour « pas trouvé » (comparez à false avec `!== false`)", a(0)),
        "learned-unchecked-return" => tr!("Le projet vérifie le résultat de `{}()` avant de s'en servir ({} appels sur {}) : ici, il est lu sans vérification", a(0), a(1), a(2)),
        "learned-missing-guard" => tr!("`{1}` : aucun contrôle de droits, alors que {2} points d'entrée #[{3}] sur {4} de la classe {5} en font un", a(0), a(3), a(2), a(4), a(1)),
        "learned-unclosed" => tr!("`{}()` sans sa fermeture dans la fonction, alors que le projet la referme {} fois sur {}", a(0), a(1), a(2)),
        "learned-raw-sql" => tr!("`{}` vient de la requête et entre tel quel dans le SQL, alors que le projet caste ou échappe ces valeurs {} fois sur {}", a(0), a(1), a(2)),
        "loop-off-by-one" => tr!("`{}` : au dernier tour, `{}` lit une case après la fin du tableau (`<` plutôt que `<=`)", a(0), a(1)),
        "switch-fallthrough" => tr!("Ce case continue dans `{}` faute de break (s'il est voulu, dites-le par un commentaire « fall through »)", a(0)),
        "sprintf-args" => tr!("`{}()` : le format demande {} argument(s), {} donné(s)", a(0), a(1), a(2)),
        "bool-strict-compare" if a(2).is_empty() => tr!("`{}()` renvoie un booléen : `{}` est toujours faux", a(0), a(1)),
        "bool-strict-compare" => tr!("`{}()` renvoie un booléen : `{}` est toujours vrai", a(0), a(1)),
        "division-by-zero" => tr!("Division par zéro (`{}` 0) : DivisionByZeroError", a(0)),
        // Connaissance des API (tenet_core::apiknow).
        "unchecked-failure" => {
            let lang = match crate::i18n::lang() {
                crate::i18n::Lang::Fr => 0,
                crate::i18n::Lang::En => 1,
                crate::i18n::Lang::Es => 2,
            };
            let how = match a(2).as_str() {
                "array" => t("lu comme un tableau"),
                "object" => t("lu comme un objet"),
                _ => t("passé à une autre fonction"),
            };
            tr!("`{}()` renvoie {} en cas d'échec, et son résultat est {} sans vérification : {}", a(0), a(1), how, tenet_core::apiknow::fix(f.args.first().map_or("", String::as_str), lang))
        }
        "unchecked-match" => tr!("Le résultat de `{}()` est ignoré : sans correspondance, `{}` est vide et `{}` n'existe pas", a(0), a(1), a(2)),
        "in-place-result" if matches!(a(0).as_str(), "array_push" | "array_unshift") => tr!("`{}()` renvoie le nombre d'éléments : le tableau est remplacé par un entier", a(0)),
        "in-place-result" => tr!("`{}()` modifie le tableau sur place et renvoie true : son résultat n'est pas le tableau", a(0)),
        "date-format" => match a(1).as_str() {
            "m-minutes" => tr!("Format de date `{}` : après l'heure, `m` est le mois ; les minutes s'écrivent `i`", a(0)),
            "S-secondes" => tr!("Format de date `{}` : `S` est le suffixe anglais du jour (st, nd) ; les secondes s'écrivent `s`", a(0)),
            "i-mois" => tr!("Format de date `{}` : `i` est la minute ; le mois s'écrit `m`", a(0)),
            "D-jour" => tr!("Format de date `{}` : `D` est le nom abrégé du jour (Mon) ; le jour du mois s'écrit `d`", a(0)),
            "strftime" => tr!("Format de date `{}` : les `%` sont ceux de MySQL ou de strftime, que date() recopie tels quels (écrivez `Y-m-d`)", a(0)),
            _ => tr!("Format de date `{}` : en PHP chaque lettre compte (`YYYY` écrit l'année quatre fois) ; `Y` est déjà l'année sur 4 chiffres, `d` le jour, `m` le mois", a(0)),
        },
        "implode-order" => tr!("`{}({}, {})` : ancien ordre des arguments, retiré de PHP 8 (TypeError) ; le séparateur vient en premier", a(0), a(1), a(2)),
        "datetime-alias" => tr!("`{}()` modifie `{}` lui-même et renvoie le même objet : `{}` et `{}` sont la même date, décalée ; clonez d'abord ou utilisez DateTimeImmutable", a(2), a(0), a(1), a(0)),
        "mailer-unchecked" => tr!("`{}->send()` renvoie false quand le courriel ne part pas (PHPMailer sans exceptions) : le résultat est ignoré, l'échec passe inaperçu ; testez-le, ou créez `new PHPMailer(true)`", a(0)),
        "sql-injection" => tr!("Injection SQL possible : `{}` vient de la requête HTTP et entre dans le SQL sans db::esc() ni (int)", a(0)),
        "xss" => tr!("Faille XSS : `{}` vient de la requête HTTP et est affiché sans htmlspecialchars()", a(0)),
        "command-injection" => tr!("Injection de commande : `{}` vient de la requête HTTP ; passez-le par escapeshellarg()", a(0)),
        "path-injection" => tr!("Chemin de fichier venu de la requête HTTP (`{}`) : « ../ » permet d'en sortir ; basename() ou une liste de valeurs permises", a(0)),
        "code-injection" => tr!("Code PHP exécuté depuis une donnée de la requête HTTP (`{}`) : n'importe quel code peut tourner sur le serveur", a(0)),
        "object-injection" => tr!("unserialize() d'une donnée de la requête HTTP (`{}`) : un objet piégé peut exécuter du code ; json_decode() à la place", a(0)),
        "file-inclusion" => tr!("include/require d'un chemin venu de la requête HTTP (`{}`) : n'importe quel fichier peut être exécuté ; une liste de pages permises", a(0)),
        "open-redirect" => tr!("Redirection vers une adresse venue de la requête HTTP (`{}`) : un lien piégé renvoie vers un autre site ; vérifiez que l'adresse reste sur le site", a(0)),
        "ssrf" => tr!("Requête vers une adresse venue de la requête HTTP (`{}`) : le serveur peut être envoyé sur le réseau interne (SSRF) ; vérifiez l'hôte avec parse_url()", a(0)),
        "header-injection" => tr!("En-têtes de mail venus de la requête HTTP (`{}`) : un retour à la ligne y ajoute des destinataires ; filter_var(…, FILTER_VALIDATE_EMAIL)", a(0)),
        "mass-assignment" => tr!("extract() de la requête HTTP (`{}`) : chaque paramètre envoyé devient une variable et peut écraser les vôtres", a(0)),
        "loose-hash-compare" => tr!("`{}` compare un hash ou un jeton de façon laxiste : '0e123' == '0e456' est vrai ; hash_equals()", a(0)),
        "weak-random" => tr!("`{}()` est prévisible : pas pour `{}` ; random_bytes() ou random_int()", a(0), a(1)),
        "weak-password-hash" => tr!("`{}()` ne protège pas un mot de passe (cassé en quelques secondes) : password_hash() et password_verify()", a(0)),
        "insecure-cookie" => tr!("Cookie {} sans httponly : un script injecté dans la page peut le lire ; ajoutez ['httponly' => true, 'secure' => true]", a(0)),
        "unchecked-upload" => tr!("`{}()` garde le nom choisi par l'utilisateur sans contrôle de l'extension : un .php envoyé peut être exécuté", a(0)),
        "hardcoded-secret" => tr!("Secret écrit en dur (`{}`) : il part avec le code (git, sauvegardes) ; lisez-le d'une variable d'environnement ou d'un fichier hors du dépôt", a(0)),
        "xxe" => tr!("`{}` résout les entités externes du XML : un fichier XML piégé lit les fichiers du serveur (XXE)", a(0)),
        other => other.to_string(),
    };
    format!("{m} [{}]", f.code)
}

/// Les anomalies en diagnostics (lignes, colonnes en caractères) ; `root` rend absolus les
/// chemins des étapes, relatifs dans l'index.
fn diagnostics(found: &[Finding], text: &str, root: &Path, file: &Path) -> Vec<Diagnostic> {
    let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let pos = |b: usize| {
        let b = b.min(text.len());
        let line = starts.partition_point(|&s| s <= b) - 1;
        (line, text.get(starts[line]..b).map_or(0, |t| t.chars().count()))
    };
    found
        .iter()
        .map(|f| {
            let (line, col) = pos(f.range.start);
            let (end_line, end_col) = pos(f.range.end.max(f.range.start + 1));
            let severity = match f.level {
                Level::Error => Severity::Error,
                Level::Warning => Severity::Warning,
                Level::Weak => Severity::Weak,
                Level::Info => Severity::Info,
            };
            let related = f
                .notes
                .iter()
                .map(|n| match &n.at {
                    Place::Here(r) => {
                        let (line, col) = pos(r.start);
                        let (end_line, end_col) = pos(r.end.max(r.start + 1));
                        Related { path: None, line, col, end_line, end_col, label: note_label(n) }
                    }
                    Place::Line(p, l) => Related { path: p.as_ref().map(|p| root.join(p)).filter(|p| p != file), line: *l, col: 0, end_line: *l, end_col: 0, label: note_label(n) },
                })
                .collect();
            Diagnostic { line, col, end_line, end_col, severity, message: message(f), source: SOURCE, related }
        })
        .collect()
}

/// Un balayage : les fichiers PHP à revérifier, vérifiés (sur tous les cœurs), et leurs
/// diagnostics avec ceux repris ; rend (fichier, diagnostics) des fichiers à mettre à jour, le
/// nombre de fichiers vérifiés et repris. `only` : après un enregistrement qui ne change la forme
/// d'aucune déclaration, les fichiers modifiés et ceux disparus ; sinon tout le projet est à
/// revoir, mais un fichier dont le résultat connu vaut encore (son texte et les déclarations des
/// noms qu'il a demandés n'ont pas changé, voir [`Deps`]) le garde sans être revérifié : le
/// résultat est celui d'une vérification complète. `first` : au lancement, les résultats connus
/// viennent du disque.
fn sweep(ix: &ProjectIndex, root: &Path, results: &std::sync::Mutex<Results>, only: Option<&(Vec<PathBuf>, Vec<PathBuf>)>, first: bool) -> (Vec<(PathBuf, Vec<Diagnostic>)>, usize, usize) {
    let env = env_print(ix);
    let key = tenet_core::index_cache::Key::current();
    let mut prints = Prints::new(ix);
    let mut reused: Vec<(PathBuf, Vec<Diagnostic>)> = Vec::new();
    // `dropped` : des résultats connus n'ont pas été repris (fichiers disparus, environnement
    // changé) ; avec les fichiers vérifiés, ce qui oblige à réécrire les résultats sur disque.
    let (rels, gone, dropped): (Vec<PathBuf>, Vec<PathBuf>, bool) = match only {
        Some((changed, gone)) => {
            // Les déclarations n'ont changé que de lignes : les résultats qui en citent (étapes
            // « déclarée ici » dans un autre fichier) ou qui citent les conventions apprises sont
            // revus si ce qu'ils citent a bougé.
            let r = results.lock().unwrap();
            let mut todo = changed.clone();
            for (p, (_, (_, deps))) in r.files.iter() {
                if (deps.lines.is_some() || deps.norms.is_some()) && !changed.contains(p) && ix.files.contains_key(p) && !prints.fresh(deps) {
                    todo.push(p.clone());
                }
            }
            (todo, gone.clone(), false)
        }
        None => {
            let mut r = results.lock().unwrap();
            let mut known = std::mem::take(&mut r.files);
            let mut dropped = false;
            if first {
                known = disk_file(root).and_then(|f| tenet_core::index_cache::load_tagged::<Saved>(&f, DISK_MAGIC, &key, false)).filter(|(tag, _)| *tag == env).map(|(_, e)| e).unwrap_or_default();
            } else if r.env != env {
                dropped = !known.is_empty();
                known.clear();
            }
            r.env = env;
            let mut todo = Vec::new();
            for p in ix.files.keys().filter(|p| p.extension().is_some_and(|e| e == "php")) {
                match (known.remove(p), ix.stamp(p)) {
                    (Some((old, saved)), Some(now)) if old == now && prints.fresh(&saved.1) => {
                        reused.push((root.join(p), from_disk(&saved.0)));
                        r.files.insert(p.clone(), (now, saved));
                    }
                    _ => todo.push(p.clone()),
                }
            }
            // Ceux qui restent ne sont plus dans le projet (ou plus en PHP) : leurs résultats
            // s'effacent (dossier exclu, fichier renommé, supprimé).
            dropped |= !known.is_empty();
            (todo, known.into_keys().collect(), dropped)
        }
    };
    let abs: Vec<PathBuf> = rels.iter().map(|r| root.join(r)).collect();
    let view = View::new(Some(ix), None, None);
    let mut by: HashMap<usize, (Vec<Finding>, phpcheck::Asked)> = phpcheck::check_all_asked(&abs, &view).into_iter().map(|(i, f, a)| (i, (f, a))).collect();
    let mut checked: Vec<(PathBuf, Vec<Diagnostic>)> = Vec::with_capacity(abs.len());
    // Gardés pour le prochain balayage et le prochain lancement.
    let mut r = results.lock().unwrap();
    for (i, (p, rel)) in abs.iter().zip(&rels).enumerate() {
        let (f, asked) = by.remove(&i).unwrap_or_default();
        let d = if f.is_empty() { Vec::new() } else { diagnostics(&f, &std::fs::read_to_string(p).unwrap_or_default(), root, p) };
        match ix.stamp(rel) {
            Some(stamp) => r.files.insert(rel.clone(), (stamp, (to_disk(&d), prints.deps(asked, &f)))),
            None => r.files.remove(rel),
        };
        checked.push((p.clone(), d));
    }
    for g in &gone {
        r.files.remove(g);
    }
    // Au lancement, tout repris tel quel du disque : rien à réécrire.
    if (!rels.is_empty() || !gone.is_empty() || dropped)
        && let Some(f) = disk_file(root)
    {
        let _ = tenet_core::index_cache::save_tagged(&f, DISK_MAGIC, &key, r.env, r.files.iter().map(|(p, (s, d))| (p.as_path(), *s, d)));
    }
    drop(r);
    let (n_checked, n_reused) = (checked.len(), reused.len());
    let all = checked.into_iter().chain(reused).chain(gone.iter().map(|r| (root.join(r), Vec::new()))).collect();
    (all, n_checked, n_reused)
}

enum Msg {
    File(PathBuf, (u64, usize), Vec<Diagnostic>),
    Sweep(Swept, Vec<(PathBuf, Vec<Diagnostic>)>, HashMap<PathBuf, DiskScopes>),
}

/// Les commentaires `@noinspection` d'un fichier tel qu'il est sur le disque (date, taille).
pub type DiskScopes = ((std::time::SystemTime, u64), Arc<crate::suppress::Scopes>);

/// Les commentaires `@noinspection` des fichiers qui ont des résultats, lus ici plutôt que par
/// l'interface (des dizaines de fichiers à relire au premier balayage).
fn disk_scopes(all: &[(PathBuf, Vec<Diagnostic>)]) -> HashMap<PathBuf, DiskScopes> {
    all.iter().filter(|(_, d)| !d.is_empty()).filter_map(|(p, _)| Some((p.clone(), disk_scopes_of(p)?))).collect()
}

/// Les commentaires `@noinspection` du fichier `p` sur le disque, avec sa date et sa taille.
pub fn disk_scopes_of(p: &Path) -> Option<DiskScopes> {
    let m = std::fs::metadata(p).ok()?;
    let stamp = (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len());
    let text = std::fs::read_to_string(p).ok()?;
    Some((stamp, Arc::new(crate::suppress::scopes_of_file(p, &text, tenet_core::Language::from_path(p)))))
}

/// L'index avec lequel le projet a été balayé (référence faible : son adresse ne peut pas
/// resservir), et l'analyse de chaque fichier (partagée avec l'index, rien n'est copié) pour
/// savoir ce qui a changé depuis.
struct Swept {
    index: std::sync::Weak<ProjectIndex>,
    generation: u64,
    files: HashMap<PathBuf, Arc<FileIndex>>,
    vendor: Arc<String>,
    /// L'empreinte des conventions apprises (voir `tenet_core::beliefs::Norms::print`).
    norms: u64,
}

/// Les déclarations PHP d'un fichier telles que les vérifications les voient : sans les numéros
/// de ligne (jamais lus par phpcheck), qu'une ligne ajoutée plus haut décale.
fn decl_shape(d: &Decls) -> Decls {
    let mut d = d.clone();
    for c in &mut d.classes {
        c.line = 0;
        for m in &mut c.methods {
            m.f.line = 0;
        }
    }
    for f in &mut d.functions {
        f.line = 0;
    }
    d
}

/// Les fichiers PHP à revérifier quand l'index passe de `prev` à `ix`. Le résultat d'un fichier
/// dépend de son texte et des déclarations PHP de tout le projet : tant que celles-ci ne
/// changent pas (enregistrement d'un fichier sans toucher ses signatures), seuls les fichiers
/// modifiés sont à revérifier ; sinon, tout le projet (None). Aussi : les fichiers disparus.
fn changed_files(prev: &Swept, ix: &ProjectIndex) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    if !Arc::ptr_eq(&prev.vendor, &ix.vendor) && *prev.vendor != *ix.vendor {
        return None;
    }
    // Une convention apprise apparue ou disparue : tous les fichiers peuvent en dépendre.
    if prev.norms != ix.norms.print {
        return None;
    }
    let php = |p: &Path| p.extension().is_some_and(|e| e == "php");
    let has_decls = |f: &FileIndex| !f.php.classes.is_empty() || !f.php.functions.is_empty();
    let mut changed = Vec::new();
    for (p, f) in &ix.files {
        match prev.files.get(p) {
            Some(old) if Arc::ptr_eq(old, f) => {}
            Some(old) => {
                if old.php != f.php && decl_shape(&old.php) != decl_shape(&f.php) {
                    return None;
                }
                if php(p) {
                    changed.push(p.clone());
                }
            }
            None => {
                if has_decls(f) {
                    return None;
                }
                if php(p) {
                    changed.push(p.clone());
                }
            }
        }
    }
    let mut gone = Vec::new();
    for (p, old) in &prev.files {
        if !ix.files.contains_key(p) {
            if has_decls(old) {
                return None;
            }
            gone.push(p.clone());
        }
    }
    Some((changed, gone))
}

/// Les résultats du balayage gardés sur disque d'un lancement à l'autre :
/// `<état>/tenet/index/<empreinte de la racine>-inspect.bin`, par fichier avec sa date et sa
/// taille et ce dont il dépend ([`Deps`]), le tout étiqueté par [`env_print`] : au lancement,
/// un fichier est revérifié s'il a changé, ou si l'une des déclarations qu'il a demandées a
/// changé depuis.
const DISK_MAGIC: &[u8; 8] = b"TENETIN2";

/// Un diagnostic tel que gardé sur disque : lignes, colonnes, gravité, message.
type DiskDiag = (usize, usize, usize, usize, u8, String, Vec<DiskRelated>);
type DiskRelated = (Option<PathBuf>, usize, usize, usize, usize, String);

/// Ce dont dépend le résultat d'un fichier dans le reste du projet : les noms qu'il a demandés
/// à l'index, et l'empreinte de leurs déclarations quand il a été vérifié. Tant qu'elles n'ont
/// pas changé (ni son texte), le revérifier redonnerait exactement le même résultat.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Deps {
    functions: Vec<String>,
    classes: Vec<String>,
    /// Les déclarations de ces noms, sans leurs numéros de ligne.
    shape: u64,
    /// Avec leurs numéros de ligne, quand le résultat en cite (étapes « déclaré ici ») ; sinon
    /// un décalage de lignes ne change rien.
    lines: Option<u64>,
    /// Les comptes et exemples des conventions apprises, quand le résultat en cite (`learned-*`).
    norms: Option<u64>,
}

/// Le résultat d'un fichier gardé : ses diagnostics et ce dont il dépend.
type Saved = (Vec<DiskDiag>, Deps);

/// Les derniers diagnostics de chaque fichier PHP du projet, avec la date et la taille du
/// fichier vérifié, et l'environnement ([`env_print`]) dans lequel ils l'ont été.
#[derive(Default)]
struct Results {
    env: u64,
    files: HashMap<PathBuf, (tenet_core::index_cache::Stamp, Saved)>,
}

fn disk_file(root: &Path) -> Option<PathBuf> {
    // Les tests n'écrivent jamais dans le dossier d'état de l'utilisateur.
    if !crate::platform::disk_caches() {
        return None;
    }
    let f = tenet_core::index_cache::file_for(&crate::platform::state_dir()?.join("tenet").join("index"), root);
    Some(f.with_file_name(format!("{}-inspect.bin", f.file_stem()?.to_str()?)))
}

/// Ce dont dépend le résultat de chaque fichier, hors son texte et les déclarations qu'il
/// demande : composer.lock, les conventions apprises actives, et la langue des messages.
fn env_print(ix: &ProjectIndex) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ix.vendor.hash(&mut h);
    ix.norms.print.hash(&mut h);
    (crate::i18n::lang() as u8).hash(&mut h);
    h.finish()
}

/// Les empreintes des déclarations des noms demandés par les fichiers, chacune calculée une fois
/// par balayage : (sans les lignes, avec les lignes).
struct Prints<'a> {
    ix: &'a ProjectIndex,
    functions: HashMap<String, (u64, u64)>,
    classes: HashMap<String, (u64, u64)>,
}

impl<'a> Prints<'a> {
    fn new(ix: &'a ProjectIndex) -> Self {
        Self { ix, functions: HashMap::new(), classes: HashMap::new() }
    }

    /// Les déclarations d'une fonction (`class` faux) ou d'une classe de cette clé, avec le fichier
    /// qui les déclare (il est cité par les étapes) : ce que l'index répond à qui la demande.
    fn of(&mut self, class: bool, k: &str) -> (u64, u64) {
        use std::hash::{Hash, Hasher};
        let ix = self.ix;
        let table = if class { &mut self.classes } else { &mut self.functions };
        if let Some(p) = table.get(k) {
            return *p;
        }
        let (mut shape, mut lines) = (std::collections::hash_map::DefaultHasher::new(), std::collections::hash_map::DefaultHasher::new());
        let mut add = |path: &PathBuf, flat: Vec<u8>, full: Vec<u8>| {
            path.hash(&mut shape);
            flat.hash(&mut shape);
            path.hash(&mut lines);
            full.hash(&mut lines);
        };
        if class {
            for (path, c) in ix.php_class_decls(k) {
                let d = decl_shape(&Decls { classes: vec![c.clone()], functions: Vec::new() });
                add(path, tenet_core::index_cache::encoded(&d.classes[0]), tenet_core::index_cache::encoded(c));
            }
        } else {
            for (path, f) in ix.php_function_decls(k) {
                let flat = FnInfo { line: 0, ..f.clone() };
                add(path, tenet_core::index_cache::encoded(&flat), tenet_core::index_cache::encoded(f));
            }
        }
        let p = (shape.finish(), lines.finish());
        table.insert(k.to_string(), p);
        p
    }

    /// Les empreintes de tous les noms demandés par un fichier.
    fn asked(&mut self, functions: &[String], classes: &[String]) -> (u64, u64) {
        use std::hash::{Hash, Hasher};
        let (mut shape, mut lines) = (std::collections::hash_map::DefaultHasher::new(), std::collections::hash_map::DefaultHasher::new());
        for (class, list) in [(false, functions), (true, classes)] {
            for k in list {
                let (s, l) = self.of(class, k);
                (class, k, s).hash(&mut shape);
                (class, k, l).hash(&mut lines);
            }
        }
        (shape.finish(), lines.finish())
    }

    /// Ce dont dépend le résultat d'un fichier qui vient d'être vérifié.
    fn deps(&mut self, asked: phpcheck::Asked, found: &[Finding]) -> Deps {
        let (shape, lines) = self.asked(&asked.functions, &asked.classes);
        let cites_lines = found.iter().any(|f| f.notes.iter().any(|n| matches!(n.at, Place::Line(..))));
        let learned = found.iter().any(|f| f.code.starts_with("learned-"));
        Deps { functions: asked.functions, classes: asked.classes, shape, lines: cites_lines.then_some(lines), norms: learned.then_some(self.ix.norms.detail) }
    }

    /// Le résultat gardé d'un fichier vaut-il encore : les déclarations qu'il a demandées n'ont
    /// pas changé (ni leurs lignes s'il en cite, ni les conventions s'il en cite) ?
    fn fresh(&mut self, d: &Deps) -> bool {
        let (shape, lines) = self.asked(&d.functions, &d.classes);
        shape == d.shape && d.lines.is_none_or(|l| l == lines) && d.norms.is_none_or(|n| n == self.ix.norms.detail)
    }
}

/// Ce dont dépend le résultat d'un fichier, hors son texte : les déclarations PHP de tout le
/// projet (sans les lignes), composer.lock, et la langue des messages (banc d'essai).
#[cfg(test)]
fn decls_print(ix: &ProjectIndex) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut paths: Vec<&PathBuf> = ix.files.keys().filter(|p| !ix.files[*p].php.classes.is_empty() || !ix.files[*p].php.functions.is_empty()).collect();
    paths.sort();
    for p in paths {
        p.hash(&mut h);
        tenet_core::index_cache::encoded(&decl_shape(&ix.files[p].php)).hash(&mut h);
    }
    ix.vendor.hash(&mut h);
    ix.norms.print.hash(&mut h);
    (crate::i18n::lang() as u8).hash(&mut h);
    h.finish()
}

fn to_disk(d: &[Diagnostic]) -> Vec<DiskDiag> {
    // Codes fixes (2 erreur, 1 avertissement, 0 info, 3 faible) : indépendants de l'ordre des gravités.
    let code = |s: Severity| match s {
        Severity::Error => 2,
        Severity::Warning => 1,
        Severity::Info => 0,
        Severity::Weak => 3,
    };
    d.iter()
        .map(|d| (d.line, d.col, d.end_line, d.end_col, code(d.severity), d.message.clone(), d.related.iter().map(|r| (r.path.clone(), r.line, r.col, r.end_line, r.end_col, r.label.clone())).collect()))
        .collect()
}

fn from_disk(d: &[DiskDiag]) -> Vec<Diagnostic> {
    d.iter()
        .map(|(line, col, end_line, end_col, sev, message, related)| {
            let severity = match sev {
                2 => Severity::Error,
                1 => Severity::Warning,
                3 => Severity::Weak,
                _ => Severity::Info,
            };
            let related = related.iter().map(|(path, line, col, end_line, end_col, label)| Related { path: path.clone(), line: *line, col: *col, end_line: *end_line, end_col: *end_col, label: label.clone() }).collect();
            Diagnostic { line: *line, col: *col, end_line: *end_line, end_col: *end_col, severity, message: message.clone(), source: SOURCE, related }
        })
        .collect()
}

pub struct Inspector {
    /// Les derniers résultats du balayage (écrits sur disque après chaque balayage).
    results: Arc<std::sync::Mutex<Results>>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    /// Fichier vérifié : version du texte, et index (son numéro, `ProjectIndex::generation`) avec lequel il l'a été.
    pub checked: HashMap<PathBuf, (u64, usize)>,
    pending: Option<(PathBuf, (u64, usize), Instant)>,
    file_running: bool,
    sweep_running: bool,
    /// L'index dont le projet a été balayé.
    swept: Option<Swept>,
}

impl Default for Inspector {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { results: Default::default(), tx, rx, checked: HashMap::new(), pending: None, file_running: false, sweep_running: false, swept: None }
    }
}

/// Ce que l'app reçoit : (fichier, diagnostics, vient du balayage du projet).
pub type Update = (PathBuf, Vec<Diagnostic>, bool);

impl Inspector {
    /// Le projet a été balayé avec l'index courant, et aucun balayage n'est en cours (banc du
    /// lancement).
    #[cfg(test)]
    pub(crate) fn project_done(&self) -> bool {
        self.swept.is_some() && !self.sweep_running
    }

    /// Plus rien à rendre (banc d'essai, `Harness::settle`) : aucun calcul en cours, le projet
    /// balayé avec `index`, et le fichier affiché (`active` : chemin, version) vérifié avec lui.
    /// Sans index, rien ne part encore.
    #[cfg(test)]
    pub(crate) fn settled(&self, index: Option<&Arc<ProjectIndex>>, active: Option<(&Path, u64)>) -> bool {
        let Some(ix) = index else { return true };
        if self.file_running || self.sweep_running || self.swept.as_ref().is_none_or(|s| s.index.as_ptr() != Arc::as_ptr(ix)) {
            return false;
        }
        active.is_none_or(|(p, v)| self.checked.get(p) == Some(&(v, ix.generation as usize)))
    }

    /// À chaque image : résultats arrivés, balayage du projet si l'index a changé, et
    /// vérification du fichier affiché (`active` : chemin, version, arbre, texte) quand il a
    /// changé depuis 150 ms. `scopes` reçoit les commentaires `@noinspection` des fichiers
    /// lus par le balayage.
    pub fn poll(&mut self, ctx: &egui::Context, root: &Path, index: Option<Arc<ProjectIndex>>, active: Option<(&Path, u64, &tenet_core::Document)>, scopes: &mut HashMap<PathBuf, DiskScopes>) -> Vec<Update> {
        let mut out = Vec::new();
        for m in self.rx.try_iter() {
            match m {
                Msg::File(p, v, d) => {
                    self.file_running = false;
                    self.checked.insert(p.clone(), v);
                    out.push((p, d, false));
                }
                Msg::Sweep(swept, all, read) => {
                    self.sweep_running = false;
                    scopes.extend(read);
                    self.swept = Some(swept);
                    out.extend(all.into_iter().map(|(p, d)| (p, d, true)));
                }
            }
        }
        // Le projet entier, sur tous les cœurs.
        if let Some(ix) = index.clone()
            && !self.sweep_running
            && self.swept.as_ref().is_none_or(|s| s.index.as_ptr() != Arc::as_ptr(&ix))
        {
            self.sweep_running = true;
            // Après un enregistrement qui ne change aucune déclaration : les fichiers modifiés
            // seulement (un balayage complet coûte des secondes de processeur).
            let only = self.swept.as_ref().and_then(|prev| changed_files(prev, &ix));
            // Le fichier affiché vient d'être enregistré, seul changement (les déclarations des
            // autres fichiers et la forme des siennes sont les mêmes) : sa vérification en direct,
            // faite sur ce même texte avec ses déclarations en cours, vaut pour le nouvel index,
            // et le balayage en redonne le résultat. Pas de seconde vérification du même texte.
            if let (Some((changed, gone)), Some((path, version, doc)), Some(prev)) = (&only, active, &self.swept)
                && gone.is_empty()
                && !doc.is_dirty()
                && changed.len() == 1
                && root.join(&changed[0]) == path
                && self.checked.get(path) == Some(&(version, prev.generation as usize))
            {
                self.checked.insert(path.to_path_buf(), (version, ix.generation as usize));
            }
            let first = self.swept.is_none();
            let (tx, ctx, root, results) = (self.tx.clone(), ctx.clone(), root.to_path_buf(), self.results.clone());
            std::thread::Builder::new()
                .name("tenet-inspect".into())
                .spawn(move || {
                    let started = Instant::now();
                    let (all, checked, reused) = sweep(&ix, &root, &results, only.as_ref(), first);
                    crate::platform::release_pool_memory();
                    if crate::prof::enabled() {
                        crate::prof::log(&format!("inspections : {checked} fichiers vérifiés, {reused} repris ({}) en {:.0} ms", if only.is_some() { "modifiés" } else { "tout le projet" }, started.elapsed().as_secs_f64() * 1000.0));
                    }
                    let read = disk_scopes(&all);
                    let swept = Swept { index: Arc::downgrade(&ix), generation: ix.generation, files: ix.files.clone(), vendor: ix.vendor.clone(), norms: ix.norms.print };
                    let _ = tx.send(Msg::Sweep(swept, all, read));
                    ctx.request_repaint();
                })
                .ok();
        }
        // Le fichier affiché, avec son texte non enregistré.
        if let Some((path, version, doc)) = active {
            // Sans index du projet, toutes les classes paraîtraient inconnues : on l'attend. Un
            // nouvel index (fichier ajouté, indexation finie) fait revérifier le fichier.
            let Some(ix) = index.as_ref() else { return out };
            let version = (version, ix.generation as usize);
            if self.checked.get(path) == Some(&version) || self.file_running {
                return out;
            }
            let due = match &self.pending {
                Some((p, v, since)) if p == path && *v == version => since.elapsed() >= Duration::from_millis(150),
                _ => {
                    self.pending = Some((path.to_path_buf(), version, Instant::now()));
                    !self.checked.contains_key(path)
                }
            };
            if !due {
                ctx.request_repaint_after(Duration::from_millis(160));
                return out;
            }
            let Some(tree) = doc.tree() else { return out };
            // Gros fichier : l'arbre ne couvre qu'une fenêtre autour de la vue (ses inspections
            // aussi), et ce que déclare le fichier vient de son parcours entier, sans quoi une
            // classe déclarée hors de la fenêtre paraîtrait inconnue. Parcours en cours : attendu.
            let whole = doc.whole_scan();
            if doc.windowed() && whole.as_ref().is_none_or(|w| w.php.is_none()) {
                ctx.request_repaint_after(Duration::from_millis(160));
                return out;
            }
            self.pending = None;
            self.file_running = true;
            // Copiés sur le fil du calcul : 10 Mo de texte et des dizaines de milliers de
            // déclarations coûtaient une image.
            let rope = doc.rope.clone();
            let (tx, ctx, path, rel, root) = (self.tx.clone(), ctx.clone(), path.to_path_buf(), path.strip_prefix(root).unwrap_or(path).to_path_buf(), root.to_path_buf());
            std::thread::spawn(move || {
                let text = rope.to_string();
                // Les nœuds relevés une fois, pour les déclarations et les inspections.
                let flat = tenet_core::flat::Flat::new(tree.root_node());
                let read;
                let live = match whole.as_ref().and_then(|w| w.php.as_ref()) {
                    Some(decls) => decls,
                    None => {
                        read = phpcheck::declarations_flat(&flat, text.as_bytes());
                        &read
                    }
                };
                let view = View::new(index.as_deref(), Some(&rel), Some(live));
                let found = phpcheck::check_flat(&flat, text.as_bytes(), &view);
                let d = diagnostics(&found, &text, &root, &path);
                let _ = tx.send(Msg::File(path, version, d));
                ctx.request_repaint();
            });
        }
        out
    }
}

/// L'empreinte des déclarations (banc d'essai de l'indexation).
#[cfg(test)]
pub(crate) fn decls_print_for_bench(ix: &ProjectIndex) -> u64 {
    decls_print(ix)
}

/// Le balayage qui suit un changement de déclaration (banc d'essai) : `before` balayé en entier,
/// puis `after` comme après un enregistrement ; rend le nombre de fichiers revérifiés et repris
/// par le second, et ce qu'il a coûté selon `clock` (temps de processeur, en ms).
#[cfg(test)]
pub(crate) fn resweep_for_bench(before: &ProjectIndex, after: &ProjectIndex, root: &Path, clock: fn() -> f64) -> (usize, usize, f64) {
    let results = std::sync::Mutex::new(Results::default());
    sweep(before, root, &results, None, false);
    let t = clock();
    let (_, checked, reused) = sweep(after, root, &results, None, false);
    (checked, reused, clock() - t)
}

/// L'index vu par les inspections, sans fichier en cours d'édition (banc d'essai).
#[cfg(test)]
pub(crate) fn with_view<R>(ix: &ProjectIndex, f: impl FnOnce(&dyn Lookup) -> R) -> R {
    f(&View::new(Some(ix), None, None))
}

/// L'index vu par les inspections du fichier affiché `rel`, ses déclarations lues dans son texte
/// (`live`) plutôt que dans l'index (banc d'essai).
#[cfg(test)]
pub(crate) fn with_live_view<R>(ix: &ProjectIndex, rel: &Path, live: &Decls, f: impl FnOnce(&dyn Lookup) -> R) -> R {
    f(&View::new(Some(ix), Some(rel), Some(live)))
}

/// Les diagnostics d'une liste de constats (banc d'essai).
#[cfg(test)]
pub(crate) fn diagnostics_for_bench(found: &[Finding], text: &str) -> Vec<Diagnostic> {
    diagnostics(found, text, Path::new(""), Path::new(""))
}

/// Les inspections de fichiers du disque, avec l'index du projet (audit sans fenêtre).
#[cfg(test)]
pub(crate) fn check_files(ix: &ProjectIndex, files: &[PathBuf]) -> Vec<(PathBuf, Vec<Diagnostic>)> {
    let view = View::new(Some(ix), None, None);
    let mut by: HashMap<usize, Vec<Finding>> = phpcheck::check_all(files, &view).into_iter().collect();
    files.iter().enumerate().map(|(i, p)| (p.clone(), diagnostics(&by.remove(&i).unwrap_or_default(), &std::fs::read_to_string(p).unwrap_or_default(), Path::new(""), p))).collect()
}

/// Le balayage tel que l'app le vit (essai de torture) : les résultats gardés d'un balayage à
/// l'autre, l'index balayé, et les diagnostics que l'app en a reçus, fichier par fichier.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct SweepSim {
    results: std::sync::Mutex<Results>,
    swept: Option<Swept>,
    pub diags: HashMap<PathBuf, Vec<Diagnostic>>,
}

#[cfg(test)]
impl SweepSim {
    /// Un nouvel index : le balayage que lancerait `Inspector::poll`, ses résultats rangés comme
    /// le fait l'app (une liste vide efface ceux du fichier).
    pub(crate) fn step(&mut self, ix: &Arc<ProjectIndex>, root: &Path) {
        let only = self.swept.as_ref().and_then(|prev| changed_files(prev, ix));
        let first = self.swept.is_none();
        let (all, _, _) = sweep(ix, root, &self.results, only.as_ref(), first);
        for (p, d) in all {
            if d.is_empty() {
                self.diags.remove(&p);
            } else {
                self.diags.insert(p, d);
            }
        }
        self.swept = Some(Swept { index: Arc::downgrade(ix), generation: ix.generation, files: ix.files.clone(), vendor: ix.vendor.clone(), norms: ix.norms.print });
    }
}

/// Le balayage complet d'un index, sans rien de gardé : l'oracle des essais.
#[cfg(test)]
pub(crate) fn fresh_sweep(ix: &ProjectIndex, root: &Path) -> HashMap<PathBuf, Vec<Diagnostic>> {
    let results = std::sync::Mutex::new(Results::default());
    sweep(ix, root, &results, None, false).0.into_iter().filter(|(_, d)| !d.is_empty()).collect()
}

/// La vérification du fichier affiché (`Inspector::poll`) sur ce texte, avec cet index.
#[cfg(test)]
pub(crate) fn check_live(ix: &ProjectIndex, root: &Path, path: &Path, text: &str) -> Vec<Diagnostic> {
    let rel = path.strip_prefix(root).unwrap_or(path).to_path_buf();
    let rope = tenet_core::Rope::from_str(text);
    let Some(syntax) = tenet_core::syntax::Syntax::new(tenet_core::Language::Php, &rope) else { return Vec::new() };
    let Some(tree) = syntax.tree() else { return Vec::new() };
    let flat = tenet_core::flat::Flat::new(tree.root_node());
    let live = phpcheck::declarations_flat(&flat, text.as_bytes());
    let view = View::new(Some(ix), Some(&rel), Some(&live));
    let found = phpcheck::check_flat(&flat, text.as_bytes(), &view);
    diagnostics(&found, text, root, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le fichier affiché enregistré, seul changement : le balayage le revérifie, la
    /// vérification en direct (déjà faite sur ce texte) n'est pas relancée pour le nouvel index.
    #[test]
    fn own_save_not_checked_twice() {
        let root = std::env::temp_dir().join(format!("tenet-inspect-own-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.php"), "<?php\nfunction f() { return g() + nope(); }\n").unwrap();
        std::fs::write(root.join("b.php"), "<?php\nfunction g() { return 1; }\n").unwrap();
        let root = root.canonicalize().unwrap();
        let path = root.join("a.php");
        let settings = crate::settings::Settings::default();
        let v1 = Arc::new(crate::project::build(&root, &settings));
        let doc = tenet_core::Document::open(&path).unwrap();
        let ctx = egui::Context::default();
        let mut ins = Inspector::default();
        let mut scopes = HashMap::new();
        let key = |ix: &Arc<ProjectIndex>| (doc.version(), ix.generation as usize);
        let until = Instant::now() + Duration::from_secs(20);
        let mut found = Vec::new();
        while !(ins.project_done() && ins.checked.get(&path) == Some(&key(&v1))) && Instant::now() < until {
            found.extend(ins.poll(&ctx, &root, Some(v1.clone()), Some((&path, doc.version(), &doc)), &mut scopes));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(ins.checked.get(&path), Some(&key(&v1)));
        let live = found.iter().rev().find(|u| u.0 == path && !u.2).map(|u| u.1.clone()).expect("vérification en direct");
        assert!(live.iter().any(|d| d.message.contains("nope")), "{live:?}");
        // a.php enregistré (même texte, nouvelle analyse), b.php inchangé.
        let mut v2 = crate::project::build(&root, &settings);
        for (p, f) in &v1.files {
            if p != Path::new("a.php") {
                v2.files.insert(p.clone(), f.clone());
            }
        }
        let v2 = Arc::new(v2);
        let mut found = ins.poll(&ctx, &root, Some(v2.clone()), Some((&path, doc.version(), &doc)), &mut scopes);
        assert!(!ins.file_running, "pas de seconde vérification du même texte");
        assert_eq!(ins.checked.get(&path), Some(&key(&v2)));
        // Le balayage redonne le même résultat pour le fichier.
        let until = Instant::now() + Duration::from_secs(20);
        while !ins.project_done() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
            found.extend(ins.poll(&ctx, &root, Some(v2.clone()), Some((&path, doc.version(), &doc)), &mut scopes));
        }
        let swept = found.iter().find(|u| u.0 == path && u.2).map(|u| u.1.clone()).expect("balayage");
        assert_eq!(format!("{swept:?}"), format!("{live:?}"));
        assert!(!ins.file_running);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Diagnostics gardés sur disque : relus à l'identique ; l'empreinte des déclarations
    /// ignore les numéros de ligne et suit une signature changée.
    #[test]
    fn disk_results_round_trip_and_print() {
        let d = vec![Diagnostic { line: 3, col: 1, end_line: 3, end_col: 9, severity: Severity::Warning, message: "m [x]".into(), source: SOURCE, related: Vec::new() }];
        let back = from_disk(&to_disk(&d));
        assert_eq!(format!("{back:?}"), format!("{d:?}"));
        let decl = |line: usize, min: usize| FileIndex { php: Decls { functions: vec![FnInfo { name: "f".into(), min, line, ..Default::default() }], classes: Vec::new() }, ..Default::default() };
        let version = |f: FileIndex| {
            let mut ix = ProjectIndex::default();
            ix.files = [(PathBuf::from("a.php"), Arc::new(f)), (PathBuf::from("b.php"), Arc::new(FileIndex::default()))].into_iter().collect();
            ix
        };
        assert_eq!(decls_print(&version(decl(3, 1))), decls_print(&version(decl(9, 1))));
        assert_ne!(decls_print(&version(decl(3, 1))), decls_print(&version(decl(3, 2))));
    }

    /// Une déclaration changée ne fait revérifier que les fichiers qui demandent son nom (et le
    /// fichier modifié) ; le résultat est celui d'une vérification complète. Des lignes décalées
    /// font revérifier les fichiers dont un constat cite la déclaration, pas les autres.
    #[test]
    fn sweep_rechecks_only_files_asking_changed_declarations() {
        let root = std::env::temp_dir().join(format!("tenet-inspect-deps-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("a.php"), "<?php\nfunction f($x) {}\n").unwrap();
        std::fs::write(root.join("b.php"), "<?php\nf(1, 2);\n").unwrap();
        std::fs::write(root.join("c.php"), "<?php\nfunction g() {}\ng(1);\n").unwrap();
        let settings = crate::settings::Settings::default();
        let sorted = |mut v: Vec<(PathBuf, Vec<Diagnostic>)>| {
            v.sort_by(|a, b| a.0.cmp(&b.0));
            format!("{v:?}")
        };
        let complete = |ix: &ProjectIndex| sorted(sweep(ix, &root, &std::sync::Mutex::new(Results::default()), None, false).0);
        let results = std::sync::Mutex::new(Results::default());
        let ix = crate::project::build(&root, &settings);
        let (all, checked, reused) = sweep(&ix, &root, &results, None, true);
        assert_eq!((checked, reused), (3, 0));
        assert_eq!(sorted(all), complete(&ix));
        // f() perd son paramètre : a.php (modifié) et b.php (qui appelle f) seulement.
        std::fs::write(root.join("a.php"), "<?php\nfunction f() {}\n").unwrap();
        let ix = crate::project::build(&root, &settings);
        let (all, checked, reused) = sweep(&ix, &root, &results, None, false);
        assert_eq!((checked, reused), (2, 1));
        assert_eq!(sorted(all), complete(&ix));
        // Une fonction ajoutée au-dessus de f() la décale : b.php cite sa ligne (« déclarée
        // ici ») et c.php appelle une autre fonction.
        std::fs::write(root.join("a.php"), "<?php\nfunction h() {}\nfunction f() {}\n").unwrap();
        let ix = crate::project::build(&root, &settings);
        let (all, checked, reused) = sweep(&ix, &root, &results, None, false);
        assert_eq!((checked, reused), (2, 1));
        assert_eq!(sorted(all), complete(&ix));
        assert!(complete(&ix).contains("too-many-args"));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Après un enregistrement qui ne change aucune déclaration PHP, seuls les fichiers modifiés
    /// sont revérifiés ; une déclaration changée (ou un fichier qui en déclare, ajouté ou
    /// supprimé) fait revérifier tout le projet.
    #[test]
    fn sweep_only_changed_files_when_declarations_unchanged() {
        let decl = |line: usize, min: usize| FileIndex { php: Decls { functions: vec![FnInfo { name: "f".into(), min, line, ..Default::default() }], classes: Vec::new() }, ..Default::default() };
        let version = |files: &[(&str, Arc<FileIndex>)]| {
            let mut ix = ProjectIndex::default();
            ix.files = files.iter().map(|(p, f)| (PathBuf::from(p), f.clone())).collect();
            Arc::new(ix)
        };
        let (a, b) = (Arc::new(decl(3, 1)), Arc::new(FileIndex::default()));
        let v1 = version(&[("a.php", a.clone()), ("b.php", b.clone()), ("c.js", Arc::new(FileIndex::default()))]);
        let prev = Swept { index: Arc::downgrade(&v1), generation: v1.generation, files: v1.files.clone(), vendor: v1.vendor.clone(), norms: v1.norms.print };
        // a.php décalé d'une ligne, b.php enregistré, c.js supprimé : pas de déclaration changée.
        let v2 = version(&[("a.php", Arc::new(decl(4, 1))), ("b.php", Arc::new(FileIndex::default()))]);
        let (mut changed, gone) = changed_files(&prev, &v2).expect("seulement les fichiers modifiés");
        changed.sort();
        assert_eq!(changed, [PathBuf::from("a.php"), PathBuf::from("b.php")]);
        assert_eq!(gone, [PathBuf::from("c.js")]);
        // Le nombre d'arguments obligatoires de f() change : tout le projet.
        let v3 = version(&[("a.php", Arc::new(decl(3, 2))), ("b.php", b.clone())]);
        assert!(changed_files(&prev, &v3).is_none());
        // Un nouveau fichier qui déclare : tout le projet.
        let v4 = version(&[("a.php", a), ("b.php", b), ("d.php", Arc::new(decl(1, 0)))]);
        assert!(changed_files(&prev, &v4).is_none());
    }

    /// Un projet d'essai : (chemin relatif, texte) ; rend sa racine.
    fn project(tag: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("tenet-inspect-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (rel, text) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        root.canonicalize().unwrap()
    }

    fn lines_of(d: &HashMap<PathBuf, Vec<Diagnostic>>, p: &Path) -> Vec<(usize, Vec<usize>)> {
        d.get(p).into_iter().flatten().map(|d| (d.line, d.related.iter().map(|r| r.line).collect())).collect()
    }

    /// Une ligne ajoutée au-dessus d'une fonction (rien d'autre ne change) : l'étape « déclarée
    /// ici » d'un appel erroné dans un autre fichier suit la déclaration. Seul le fichier
    /// modifié était revu : l'étape pointait l'ancienne ligne.
    #[test]
    fn declared_here_follows_lines_of_another_file() {
        let root = project("lines", &[("a.php", "<?php\nfunction f($a, $b) {}\n"), ("b.php", "<?php\nf(1);\n")]);
        let settings = crate::settings::Settings::default();
        let mut sim = SweepSim::default();
        let v1 = Arc::new(crate::project::build(&root, &settings));
        sim.step(&v1, &root);
        assert_eq!(lines_of(&sim.diags, &root.join("b.php")), vec![(1, vec![1])]);
        std::fs::write(root.join("a.php"), "<?php\n\n\nfunction f($a, $b) {}\n").unwrap();
        let v2 = Arc::new(crate::project::reindexed(&v1, &root, vec![PathBuf::from("a.php")]).0);
        sim.step(&v2, &root);
        assert_eq!(lines_of(&sim.diags, &root.join("b.php")), vec![(1, vec![3])]);
        assert_eq!(lines_of(&sim.diags, &root.join("b.php")), lines_of(&fresh_sweep(&v2, &root), &root.join("b.php")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Un fichier sorti du projet (dossier exclu) emporte ses diagnostics, même quand tout le
    /// projet est revu (il déclarait une fonction).
    #[test]
    fn file_leaving_the_index_loses_its_diagnostics() {
        let root = project("leaves", &[("a.php", "<?php\nfunction f() { nope(); }\n"), ("gen/b.php", "<?php\nfunction g() { nope(); }\n")]);
        let settings = crate::settings::Settings::default();
        let mut sim = SweepSim::default();
        let v1 = Arc::new(crate::project::build(&root, &settings));
        sim.step(&v1, &root);
        assert!(sim.diags.contains_key(&root.join("gen/b.php")));
        let v2 = Arc::new(crate::project::build_without(&root, &settings, &[root.join("gen")]));
        sim.step(&v2, &root);
        assert!(!sim.diags.contains_key(&root.join("gen/b.php")), "{:?}", sim.diags.keys().collect::<Vec<_>>());
        assert!(sim.diags.contains_key(&root.join("a.php")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Avec des homonymes dans d'autres fichiers, la vérification du fichier affiché cite la
    /// même déclaration que le balayage du fichier enregistré (les déclarations du texte en
    /// cours prennent la place du fichier parmi celles de l'index, pas la dernière).
    #[test]
    fn live_check_same_as_sweep_with_homonyms() {
        let root = project("homonyms", &[("a.php", "<?php\nclass A { function m() {} }\nA::m(1);\n"), ("z.php", "<?php\nclass A { function m() {} }\n")]);
        let ix = crate::project::build(&root, &crate::settings::Settings::default());
        let path = root.join("a.php");
        let swept = fresh_sweep(&ix, &root);
        let live: HashMap<PathBuf, Vec<Diagnostic>> = [(path.clone(), check_live(&ix, &root, &path, &std::fs::read_to_string(&path).unwrap()))].into();
        assert!(!lines_of(&swept, &path).is_empty());
        assert_eq!(format!("{:?}", live[&path]), format!("{:?}", swept[&path]));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Deux versions de l'index passées pendant que le fichier n'était pas affiché, la
    /// précédente libérée : la nouvelle peut naître à son adresse. Le fichier vérifié avec la
    /// première est revérifié avec la troisième (numéro de version, pas adresse).
    #[test]
    fn index_versions_never_mistaken_for_older_ones() {
        let root = project("aba", &[("a.php", "<?php\nfunction f() { g(); }\n"), ("b.php", "<?php\nfunction g() {}\n")]);
        let path = root.join("a.php");
        let doc = tenet_core::Document::open(&path).unwrap();
        let ctx = egui::Context::default();
        let mut ins = Inspector::default();
        let mut scopes = HashMap::new();
        let v1 = Arc::new(crate::project::build(&root, &crate::settings::Settings::default()));
        let until = Instant::now() + Duration::from_secs(20);
        while !ins.settled(Some(&v1), Some((&path, doc.version()))) && Instant::now() < until {
            ins.poll(&ctx, &root, Some(v1.clone()), Some((&path, doc.version(), &doc)), &mut scopes);
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut seen = vec![v1.generation];
        let mut ix = v1;
        let mut reused = 0;
        for _ in 0..20 {
            let before = Arc::as_ptr(&ix);
            let next = Arc::new(ix.with_files(vec![(PathBuf::from("b.php"), None)]));
            let next = Arc::new(next.with_files(vec![(PathBuf::from("b.php"), None)]));
            reused += usize::from(Arc::as_ptr(&next) == before);
            assert!(!seen.contains(&next.generation));
            seen.push(next.generation);
            ix = next;
        }
        // La version courante n'a jamais servi à vérifier le fichier.
        assert!(ins.checked.get(&path).is_some_and(|c| c.1 != ix.generation as usize));
        eprintln!("adresses réutilisées : {reused} sur 20");
        let _ = std::fs::remove_dir_all(&root);
    }
}
