//! Conventions apprises du projet, à la manière de « Bugs as Deviant Behavior » (Engler et al.,
//! SOSP 2001) : sans connaître la vérité, si le code fait une chose dans la quasi-totalité des
//! cas et pas ici, l'exception est probablement un bogue. Rien n'est écrit pour un projet
//! précis : tout est compté dans le projet lui-même.
//!
//! - `learned-unchecked-return` : le résultat d'une fonction ou d'une méthode du projet, presque
//!   toujours vérifié (`if (!$x)`, `=== false`, `??`, `isset`…) avant d'être lu, est lu ici sans
//!   vérification ;
//! - `learned-missing-guard` : un point d'entrée (méthode publique marquée d'un attribut comme
//!   `#[ajax]` ou `#[Route]`) sans aucun contrôle de droits, quand presque tous ceux de sa classe
//!   en ont un (appel `authorized`, `have_rights`, `role`, `csrf`…, ou une méthode qui en fait) ;
//! - `learned-unclosed` : une ouverture (`begin`, `ob_start`, `fopen`, `lock`…) sans sa fermeture
//!   dans la même fonction, quand le projet la referme presque toujours ;
//! - `learned-raw-sql` : une donnée de la requête (superglobale, ou paramètre d'un point d'entrée)
//!   placée telle quelle dans du SQL, quand le projet la passe presque toujours par un cast ou un
//!   échappement.
//!
//! Deux temps :
//! 1. [`facts`] : la collecte d'un fichier, pure (son texte seul), sérialisable, mise en cache
//!    avec l'index et calculée en parallèle ;
//! 2. [`Norms::build`] : l'agrégation du projet (comptes, seuils), légère ; puis [`check`]
//!    compare un fichier aux normes.
//!
//! Seuils prudents : une norme ne vaut qu'au-delà de [`MIN_CASES`] cas et [`MIN_RATIO`].

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use tree_sitter::Node;

use crate::flat::{Flat, field, kind};
use crate::phpcheck::{Finding, Level, Note, Place};

/// Une norme n'existe qu'à partir de ce nombre de cas conformes…
pub const MIN_CASES: u32 = 8;
/// … et de cette part de cas conformes.
pub const MIN_RATIO: f64 = 0.9;
/// Contrôles d'accès : par classe, des groupes plus petits (au moins 5 points d'entrée, 80 %).
const MIN_GUARD_CASES: u32 = 5;
const MIN_GUARD_RATIO: f64 = 0.8;
/// Paires ouverture / fermeture : plus rares (transactions), 5 fonctions suffisent.
const MIN_PAIR_CASES: u32 = 5;

/// Ce qu'un fichier apprend au projet : des comptes, sans position (le cache ne dépend que du
/// texte du fichier).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Facts {
    /// Appelé → (résultats vérifiés, résultats lus sans vérification).
    pub returns: Vec<(String, u32, u32)>,
    /// Ouverture → (fonctions qui la referment, fonctions qui ne la referment pas).
    pub pairs: Vec<(String, u32, u32)>,
    /// Données de la requête dans du SQL : (passées par un cast ou un échappement, brutes).
    pub sql: (u32, u32),
    /// Points d'entrée : (classe, attribut, contrôle direct, méthodes appelées sur la classe).
    pub entries: Vec<EntryFact>,
    /// Méthodes et fonctions (minuscules) qui font elles-mêmes un contrôle de droits.
    pub guard_methods: Vec<String>,
    /// Un cas qui suit la convention, par norme (`r` + appelé, `p` + ouverture, `s`, `g` +
    /// classe/attribut) : la ligne (depuis 0) du premier du fichier. Montré à côté d'un écart.
    pub examples: Vec<(String, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EntryFact {
    pub class: String,
    pub attr: String,
    pub guarded: bool,
    pub calls: Vec<String>,
    /// Sa ligne (depuis 0) : un point d'entrée contrôlé sert d'exemple à côté d'un écart.
    pub line: u32,
}

/// Les normes du projet, tirées des faits de tous ses fichiers. `PartialEq` : pour les essais
/// (l'index mis à jour fichier par fichier égale l'index reconstruit).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Norms {
    returns: HashMap<String, (u32, u32)>,
    pairs: HashMap<String, (u32, u32)>,
    sql: (u32, u32),
    /// Méthodes qui contrôlent les droits.
    guard_methods: HashSet<String>,
    /// (classe, attribut) → (points d'entrée contrôlés, total).
    classes: HashMap<(String, String), (u32, u32)>,
    /// Le nom seul (après `::` ou `->`) des appelés qui ont une norme de résultat active (sauf
    /// `db::row`) : un appel d'un autre nom n'a pas à être identifié.
    ret_names: HashSet<String>,
    /// Norme active → un cas du projet qui la suit (fichier, ligne depuis 0).
    examples: HashMap<String, (PathBuf, u32)>,
    /// L'empreinte des normes actives : quand elle change, tout le projet est revérifié.
    pub print: u64,
    /// L'empreinte de tout le reste (comptes, exemples) : ce que citent les constats `learned-*`,
    /// à revérifier quand elle change.
    pub detail: u64,
}

fn ratio(ok: u32, bad: u32) -> f64 {
    if ok + bad == 0 { 0.0 } else { ok as f64 / (ok + bad) as f64 }
}

impl Norms {
    /// Les normes de tous les fichiers du projet (chemin, faits).
    pub fn build<'a>(all: impl Iterator<Item = (&'a Path, &'a Facts)>) -> Self {
        let mut n = Norms::default();
        let mut entries: Vec<(&Path, &EntryFact)> = Vec::new();
        let mut examples: HashMap<String, (&Path, u32)> = HashMap::new();
        for (path, f) in all {
            for (k, line) in &f.examples {
                // Le même exemple d'un lancement à l'autre : le plus petit chemin.
                let e = examples.entry(k.clone()).or_insert((path, *line));
                if (path, *line) < *e {
                    *e = (path, *line);
                }
            }
            for (k, a, b) in &f.returns {
                let e = n.returns.entry(k.clone()).or_default();
                e.0 += a;
                e.1 += b;
            }
            for (k, a, b) in &f.pairs {
                let e = n.pairs.entry(k.clone()).or_default();
                e.0 += a;
                e.1 += b;
            }
            n.sql.0 += f.sql.0;
            n.sql.1 += f.sql.1;
            n.guard_methods.extend(f.guard_methods.iter().cloned());
            entries.extend(f.entries.iter().map(|e| (path, e)));
        }
        for (path, e) in entries {
            let ok = e.guarded || e.calls.iter().any(|c| n.guard_methods.contains(c));
            let t = n.classes.entry((e.class.to_lowercase(), e.attr.to_lowercase())).or_default();
            t.1 += 1;
            if ok {
                t.0 += 1;
                // Contrôlé directement ou par une méthode qui contrôle : un exemple.
                let k = format!("g{}/{}", e.class.to_lowercase(), e.attr.to_lowercase());
                let ex = examples.entry(k).or_insert((path, e.line));
                if (path, e.line) < *ex {
                    *ex = (path, e.line);
                }
            }
        }
        n.examples = examples
            .into_iter()
            .filter(|(k, _)| match (k.get(..1), k.get(1..)) {
                (Some("r"), Some(c)) => n.returns.get(c).is_some_and(|v| n.return_norm(v)),
                (Some("p"), Some(o)) => n.pairs.get(o).is_some_and(pair_norm),
                (Some("s"), _) => sql_norm(n.sql),
                (Some("g"), Some(g)) => g.split_once('/').and_then(|(c, a)| n.classes.get(&(c.to_string(), a.to_string()))).is_some_and(guard_norm),
                _ => false,
            })
            .map(|(k, (p, l))| (k, (p.to_path_buf(), l)))
            .collect();
        // Seules les normes actives comptent pour l'empreinte : un compte qui bouge sans
        // franchir un seuil ne fait pas tout revérifier.
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let mut keys: Vec<String> = n.returns.iter().filter(|(_, v)| n.return_norm(v)).map(|(k, _)| format!("r{k}")).collect();
        keys.extend(n.pairs.iter().filter(|(_, v)| pair_norm(v)).map(|(k, _)| format!("p{k}")));
        keys.extend(n.classes.iter().filter(|(_, v)| guard_norm(v)).map(|((c, a), _)| format!("g{c}/{a}")));
        let mut g: Vec<&String> = n.guard_methods.iter().collect();
        g.sort();
        keys.extend(g.into_iter().map(|m| format!("m{m}")));
        keys.sort();
        keys.hash(&mut h);
        sql_norm(n.sql).hash(&mut h);
        n.print = h.finish();
        n.ret_names = n.returns.iter().filter(|(k, v)| *k != "db::row" && n.return_norm(v)).map(|(k, _)| k.rsplit([':', '>']).next().unwrap_or(k).to_string()).collect();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for m in [&n.returns, &n.pairs] {
            let mut v: Vec<(&String, &(u32, u32))> = m.iter().collect();
            v.sort_unstable();
            v.hash(&mut h);
        }
        n.sql.hash(&mut h);
        let mut g: Vec<&String> = n.guard_methods.iter().collect();
        g.sort_unstable();
        g.hash(&mut h);
        let mut c: Vec<_> = n.classes.iter().collect();
        c.sort_unstable();
        c.hash(&mut h);
        let mut e: Vec<_> = n.examples.iter().collect();
        e.sort_unstable();
        e.hash(&mut h);
        n.detail = h.finish();
        n
    }

    /// L'étape « ailleurs, le projet le fait » d'une norme.
    fn example(&self, key: &str) -> Vec<Note> {
        self.examples.get(key).map(|(p, l)| Note { at: Place::Line(Some(p.clone()), *l as usize), what: "example", arg: String::new() }).into_iter().collect()
    }

    fn return_norm(&self, v: &(u32, u32)) -> bool {
        v.0 >= MIN_CASES && ratio(v.0, v.1) >= MIN_RATIO
    }
}

fn pair_norm(v: &(u32, u32)) -> bool {
    v.0 >= MIN_PAIR_CASES && ratio(v.0, v.1) >= MIN_RATIO
}

fn guard_norm(v: &(u32, u32)) -> bool {
    v.1 >= MIN_GUARD_CASES && ratio(v.0, v.1 - v.0) >= MIN_GUARD_RATIO
}

fn sql_norm(v: (u32, u32)) -> bool {
    v.0 >= MIN_CASES && ratio(v.0, v.1) >= MIN_RATIO
}

// ---------------------------------------------------------------- observations

/// Une observation d'un fichier, avec sa position : la matière des faits et des constats.
#[derive(Debug)]
enum Obs {
    Ret { callee: String, checked: bool, at: Range<usize> },
    Pair { opener: String, closed: bool, at: Range<usize> },
    Sql { escaped: bool, superglobal: bool, at: Range<usize>, what: String },
    Entry { class: String, attr: String, method: String, guarded: bool, calls: Vec<String>, at: Range<usize>, sensitive: bool },
    Guard(String),
}

/// Ce que cherche un parcours : tout ce que le fichier montre (la collecte des faits), ou
/// seulement ce qui peut s'écarter des normes du projet (la vérification) : un appel sans norme
/// sur son résultat, une ouverture sans norme de fermeture, du SQL quand le projet n'a pas de
/// norme d'échappement, un point d'entrée d'une classe sans norme de contrôle n'y sont pas
/// examinés de près, et les cas conformes ne sont pas notés.
#[derive(Clone, Copy)]
enum Want<'a> {
    All,
    Deviations { norms: &'a Norms, pairs: bool, sql: bool },
}

impl<'a> Want<'a> {
    fn deviations(norms: &'a Norms) -> Self {
        Want::Deviations { norms, pairs: norms.pairs.values().any(pair_norm), sql: sql_norm(norms.sql) }
    }

    fn all(self) -> bool {
        matches!(self, Want::All)
    }

    /// Un résultat de `callee` lu sans vérification peut faire un constat.
    fn ret(self, callee: &str) -> bool {
        match self {
            Want::All => true,
            Want::Deviations { norms, .. } => callee != "db::row" && norms.returns.get(callee).is_some_and(|v| norms.return_norm(v)),
        }
    }

    /// L'appel `n` peut-il être celui d'un appelé pour lequel [`Self::ret`] répond oui ? Son nom
    /// seul, tel que [`callee`] l'écrit, comparé avant de chercher l'appelé entier.
    fn may_ret(self, n: Node, src: &[u8]) -> bool {
        let Want::Deviations { norms, .. } = self else { return true };
        if norms.ret_names.is_empty() {
            return false;
        }
        let name = match kind(n) {
            "function_call_expression" => field(n, "function").filter(|f| matches!(kind(*f), "name" | "qualified_name")).map(|f| short(text(f, src))),
            "scoped_call_expression" | "member_call_expression" => field(n, "name").map(|m| text(m, src).to_lowercase()),
            _ => None,
        };
        name.is_some_and(|m| norms.ret_names.contains(&m))
    }

    /// Une ouverture `opener` sans sa fermeture peut faire un constat.
    fn pair(self, opener: &str) -> bool {
        match self {
            Want::All => true,
            Want::Deviations { norms, .. } => norms.pairs.get(opener).is_some_and(pair_norm),
        }
    }

    /// Le point d'entrée d'une classe et d'un attribut peut faire un constat.
    fn entry(self, class: &str, attr: &str) -> bool {
        match self {
            Want::All => true,
            Want::Deviations { norms, .. } => norms.classes.get(&(class.to_lowercase(), attr.to_lowercase())).is_some_and(guard_norm),
        }
    }
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

fn is_function_kind(k: &str) -> bool {
    matches!(k, "function_definition" | "method_declaration" | "anonymous_function" | "arrow_function")
}

/// Les nœuds de la fonction `f` (rang dans le relevé) dans l'ordre du texte, sans entrer dans
/// les fonctions et classes imbriquées ; à côté, la sorte de chacun, lue dans le relevé.
fn body_nodes<'t>(flat: &Flat<'t>, f: usize) -> (Vec<Node<'t>>, Vec<&'t str>) {
    let Some(body) = field(flat.node(f), "body") else { return Default::default() };
    let Some(b) = flat.children(f).find(|&k| flat.node(k).id() == body.id()) else { return Default::default() };
    flat.preorder(b, |k| is_function_kind(k) || matches!(k, "class_declaration" | "anonymous_class")).map(|(i, n)| (n, flat.kind_at(i))).unzip()
}

/// La classe qui contient ce nœud (ancêtres lus dans le relevé : `Node::parent` redescend
/// depuis la racine à chaque pas).
fn class_of(flat: &Flat, n: Node, src: &[u8]) -> Option<String> {
    let p = flat.ancestors(n).find(|p| matches!(kind(p), "class_declaration" | "trait_declaration" | "enum_declaration"))?;
    field(p, "name").map(|x| text(x, src).to_string())
}

/// Dernier segment d'un nom qualifié, en minuscules.
fn short(s: &str) -> String {
    s.trim().trim_start_matches('\\').rsplit('\\').next().unwrap_or("").to_lowercase()
}

/// Le nom d'un appel (minuscules) : `f`, `classe::m`, `classe->m` (sur `$this`) ; None si le
/// receveur est inconnu (un autre objet, `parent::`).
fn callee(flat: &Flat, n: Node, src: &[u8]) -> Option<String> {
    match kind(n) {
        "function_call_expression" => {
            let f = field(n, "function")?;
            matches!(kind(f), "name" | "qualified_name").then(|| short(text(f, src)))
        }
        "scoped_call_expression" => {
            let scope = text(field(n, "scope")?, src);
            let name = text(field(n, "name")?, src).to_lowercase();
            let class = match scope.to_lowercase().as_str() {
                "self" | "static" => class_of(flat, n, src)?.to_lowercase(),
                "parent" => return None,
                s if s.starts_with('$') => return None,
                _ => short(scope),
            };
            Some(format!("{class}::{name}"))
        }
        "member_call_expression" => {
            let obj = field(n, "object")?;
            if text(obj, src) != "$this" {
                return None;
            }
            let name = text(field(n, "name")?, src).to_lowercase();
            Some(format!("{}->{name}", class_of(flat, n, src)?.to_lowercase()))
        }
        _ => None,
    }
}

fn is_call(n: Node) -> bool {
    is_call_kind(kind(n))
}

fn is_call_kind(k: &str) -> bool {
    matches!(k, "function_call_expression" | "scoped_call_expression" | "member_call_expression" | "nullsafe_member_call_expression")
}

/// Le nom seul d'un appel (sans receveur), en minuscules.
fn call_name(n: Node, src: &[u8]) -> Option<String> {
    let f = match kind(n) {
        "function_call_expression" => field(n, "function")?,
        _ => field(n, "name")?,
    };
    Some(short(text(f, src)))
}

// ---------------------------------------------------------------- résultats vérifiés

/// Une condition, une comparaison, `??`, `isset`/`empty`, `is_*` : la valeur est vérifiée.
fn checks(flat: &Flat, mention: Node, src: &[u8]) -> bool {
    let mut n = mention;
    while let Some(p) = flat.parent(n) {
        match kind(p) {
            "parenthesized_expression" => {
                if flat.parent(p).is_some_and(|g| matches!(kind(g), "if_statement" | "while_statement" | "else_if_clause" | "switch_statement")) {
                    return true;
                }
            }
            "unary_op_expression" if text(p, src).trim_start().starts_with('!') => return true,
            "binary_expression" => {
                let op = op_of(p, src);
                if matches!(op, "===" | "!==" | "==" | "!=" | "??" | "<>" | "&&" | "||" | "and" | "or") {
                    return true;
                }
                return false;
            }
            "conditional_expression" => return field(p, "condition").is_some_and(|c| c.id() == n.id()) || text(p, src).contains("?:"),
            "function_call_expression" => {
                let name = field(p, "function").map(|f| text(f, src).to_lowercase()).unwrap_or_default();
                return name == "isset" || name == "empty" || name.starts_with("is_") || name == "count" || name == "assert";
            }
            "arguments" | "argument" => {}
            _ => return false,
        }
        n = p;
    }
    false
}

fn op_of<'a>(n: Node, src: &'a [u8]) -> &'a str {
    match (field(n, "left"), field(n, "right")) {
        (Some(l), Some(r)) => std::str::from_utf8(&src[l.end_byte()..r.start_byte()]).unwrap_or("").trim(),
        _ => "",
    }
}

/// Une lecture sous `isset`, `empty`, à gauche de `??`, ou `@` : sans danger.
fn guarded_read<'t>(flat: &Flat<'t>, mut n: Node<'t>, src: &[u8]) -> bool {
    while let Some(p) = flat.parent(n) {
        match kind(p) {
            "function_call_expression" if field(p, "function").is_some_and(|f| matches!(text(f, src).to_ascii_lowercase().as_str(), "isset" | "empty")) => return true,
            "binary_expression" if field(p, "left").is_some_and(|l| l.id() == n.id()) && op_of(p, src) == "??" => return true,
            "error_suppression_expression" => return true,
            "expression_statement" | "compound_statement" | "return_statement" | "echo_statement" => return false,
            _ => {}
        }
        n = p;
    }
    false
}

/// Une lecture de la valeur comme tableau ou objet (`$x['a']`, `$x->a`, `$x->m()`) : None si la
/// mention n'en est pas une, Some(vrai) si elle est protégée.
fn deref<'t>(flat: &Flat<'t>, mention: Node<'t>, src: &[u8]) -> Option<(Node<'t>, bool)> {
    let p = flat.parent(mention)?;
    // La sorte du parent d'abord : la plupart des mentions ne sont pas lues ainsi.
    if !matches!(kind(p), "subscript_expression" | "member_access_expression" | "member_call_expression" | "nullsafe_member_access_expression" | "nullsafe_member_call_expression") {
        return None;
    }
    let first = p.named_child(0).is_some_and(|o| o.id() == mention.id()) || field(p, "object").is_some_and(|o| o.id() == mention.id());
    if !first {
        return None;
    }
    match kind(p) {
        "subscript_expression" => {
            // Une clé calculée (`$t[$k]`) : une table de correspondance, dont on lit une entrée
            // peut-être absente ; ce n'est pas le résultat entier qui est en cause.
            let index = p.named_child(1);
            if index.is_some_and(|i| !matches!(kind(i), "string" | "integer" | "encapsed_string")) {
                return None;
            }
            // Une écriture ($x['a'] = …) n'est pas une lecture.
            if flat.parent(p).is_some_and(|g| {
                matches!(kind(g), "assignment_expression" | "augmented_assignment_expression" | "reference_assignment_expression") && field(g, "left").is_some_and(|l| l.id() == p.id())
            }) {
                return None;
            }
            Some((p, guarded_read(flat, p, src)))
        }
        "member_access_expression" | "member_call_expression" => Some((p, guarded_read(flat, p, src))),
        "nullsafe_member_access_expression" | "nullsafe_member_call_expression" => Some((p, true)),
        _ => None,
    }
}

/// Les appels dont on apprend le résultat : fonctions et méthodes du projet et des
/// bibliothèques, pas les fonctions natives (leurs usages mêlent trop de cas : `array_map`
/// n'échoue jamais, un tableau vide est testé sans être une erreur).
fn learned_callee(flat: &Flat, n: Node, src: &[u8]) -> Option<String> {
    let k = callee(flat, n, src)?;
    (k.contains(':') || k.contains('>') || !crate::phpcheck::is_native_function(&k)).then_some(k)
}

fn returns(flat: &Flat, nodes: &[Node], kinds: &[&str], src: &[u8], want: Want, out: &mut Vec<Obs>) {
    // L'appelé (son nom entier, fabriqué) n'est cherché qu'une fois sûr qu'une observation sera
    // notée : la plupart des appels ne sont ni lus comme tableau ou objet, ni rangés dans une
    // variable relue ensuite.
    for (i, a) in nodes.iter().enumerate() {
        // Lecture directe du résultat : `f()['a']`, `f()->m()`.
        if is_call_kind(kinds[i]) {
            if want.may_ret(*a, src)
                && let Some((d, safe)) = deref(flat, *a, src)
                && let Some(k) = learned_callee(flat, *a, src)
                && want.ret(&k)
            {
                out.push(Obs::Ret { callee: k, checked: safe, at: d.byte_range() });
            }
            continue;
        }
        if kinds[i] != "assignment_expression" {
            continue;
        }
        let (Some(left), Some(right)) = (field(a, "left"), field(a, "right")) else { continue };
        if kind(left) != "variable_name" || !is_call(right) || !want.may_ret(right, src) {
            continue;
        }
        let callee = || learned_callee(flat, right, src).filter(|k| want.ret(k));
        // L'affectation dans une condition (`if ($x = f())`, `if (!$x = f())`) : vérifiée.
        if flat.parent(a).is_some_and(|p| kind(p) != "expression_statement") {
            if want.all()
                && checks(flat, *a, src)
                && let Some(k) = callee()
            {
                out.push(Obs::Ret { callee: k, checked: true, at: right.byte_range() });
            }
            continue;
        }
        let var = text(left, src);
        let end = a.end_byte();
        let Some((next, _)) = nodes[i + 1..].iter().zip(&kinds[i + 1..]).find(|(n, k)| **k == "variable_name" && n.start_byte() >= end && text(**n, src) == var) else { continue };
        // Réaffectée avant toute lecture : rien à dire.
        if flat.parent(next).is_some_and(|p| kind(p) == "assignment_expression" && field(p, "left").is_some_and(|l| l.id() == next.id())) {
            continue;
        }
        if let Some((d, safe)) = deref(flat, *next, src) {
            if let Some(k) = callee() {
                out.push(Obs::Ret { callee: k, checked: safe, at: d.byte_range() });
            }
        } else if want.all()
            && checks(flat, *next, src)
            && let Some(k) = callee()
        {
            out.push(Obs::Ret { callee: k, checked: true, at: right.byte_range() });
        }
    }
}

// ---------------------------------------------------------------- ouvertures et fermetures

/// Les verbes d'ouverture et leurs fermetures possibles.
const PAIRS: &[(&str, &[&str])] = &[
    ("begin", &["commit", "rollback", "end", "rollback_transaction", "commit_transaction"]),
    ("start", &["stop", "end", "finish", "clean", "get_clean", "end_clean", "end_flush", "get_flush"]),
    ("open", &["close"]),
    ("lock", &["unlock", "release"]),
    ("acquire", &["release"]),
    ("connect", &["disconnect", "close"]),
];

/// Les fermetures attendues pour une ouverture (`ob_start` → `ob_get_clean`…), ou None.
fn closers(name: &str) -> Option<Vec<String>> {
    let (scope, base) = match name.rfind([':', '>']) {
        Some(i) => name.split_at(i + 1),
        None => ("", name),
    };
    for (verb, ends) in PAIRS {
        let Some(at) = base.find(verb) else { continue };
        let (pre, post) = (&base[..at], &base[at + verb.len()..]);
        // Le verbe forme un mot : `begin`, `ob_start`, `fopen`, `begin_transaction`, pas `opening`.
        if !(post.is_empty() || post.starts_with('_')) || (at > 0 && !pre.ends_with('_') && pre != "f") {
            continue;
        }
        let mut v = Vec::new();
        for e in *ends {
            v.push(format!("{scope}{pre}{e}{post}"));
            v.push(format!("{scope}{pre}{e}"));
        }
        return Some(v);
    }
    None
}

/// Le nom de l'appel `n` peut-il être une ouverture de [`PAIRS`] ou une de leurs fermetures ?
/// Le nom que lui donnent [`callee`] et [`call_name`] finit par le texte de son nom (fonction
/// ou méthode) mis en minuscules, et une ouverture comme une fermeture y contiennent un des
/// mots ci-dessous : sans aucun d'eux (casse ignorée), l'appel n'a pas à être identifié. Un nom
/// non ASCII (dont les minuscules peuvent donner des lettres ASCII) l'est toujours.
fn may_pair(n: Node, src: &[u8]) -> bool {
    const WORDS: [&str; 15] = ["begin", "start", "open", "lock", "acquire", "connect", "commit", "rollback", "end", "stop", "finish", "clean", "flush", "close", "release"];
    let name = match kind(n) {
        "function_call_expression" => field(n, "function"),
        _ => field(n, "name"),
    };
    let Some(name) = name else { return false };
    let t = text(name, src);
    if !t.is_ascii() {
        return true;
    }
    let b = t.as_bytes();
    WORDS.iter().any(|w| b.windows(w.len()).any(|x| x.eq_ignore_ascii_case(w.as_bytes())))
}

fn pairs(flat: &Flat, f: Node, nodes: &[Node], kinds: &[&str], src: &[u8], want: Want, out: &mut Vec<Obs>) {
    if let Want::Deviations { pairs: false, .. } = want {
        return;
    }
    let own = field(f, "name").map(|n| text(n, src).to_lowercase()).unwrap_or_default();
    let names: Vec<(Node, String)> = nodes.iter().zip(kinds).filter(|(n, k)| is_call_kind(k) && may_pair(**n, src)).filter_map(|(n, _)| Some((*n, callee(flat, *n, src).or_else(|| call_name(*n, src))?))).collect();
    let mut seen = HashSet::new();
    for (n, name) in &names {
        let Some(ends) = closers(name) else { continue };
        if !seen.insert(name.clone()) || !want.pair(name) {
            continue;
        }
        // Une fonction qui ouvre pour les autres (`begin()`, `open_file()`) : rien à dire.
        let verb = PAIRS.iter().find(|(v, _)| name.contains(v)).map_or("", |(v, _)| *v);
        if !verb.is_empty() && own.contains(verb) {
            continue;
        }
        // Le résultat (une ressource) part ailleurs : rendu, rangé dans une propriété, ou passé
        // tel quel à un appel (sans variable, rien ne pourrait le refermer ici ; PHP libère la
        // ressource à la fin de l'appel).
        if let Some(p) = flat.parent(n)
            && (matches!(kind(p), "return_statement" | "argument") || (kind(p) == "assignment_expression" && field(p, "left").is_some_and(|l| kind(l) != "variable_name")))
        {
            continue;
        }
        // Rangée d'abord dans une variable, puis rendue ou confiée à une propriété :
        // `$s = fopen(…); … $this->stream = $s;`.
        if let Some(p) = flat.parent(n).filter(|p| kind(p) == "assignment_expression")
            && let Some(v) = field(p, "left").filter(|l| kind(l) == "variable_name").map(|l| text(l, src))
        {
            let handed = nodes.iter().zip(kinds).any(|(x, k)| match *k {
                "return_statement" => x.named_child(0).is_some_and(|e| text(e, src) == v),
                "assignment_expression" => field(*x, "right").is_some_and(|r| text(r, src) == v) && field(*x, "left").is_some_and(|l| kind(l) != "variable_name"),
                _ => false,
            });
            if handed {
                continue;
            }
        }
        let closed = names.iter().any(|(_, m)| ends.contains(m));
        out.push(Obs::Pair { opener: name.clone(), closed, at: n.byte_range() });
    }
}

// ---------------------------------------------------------------- SQL

fn looks_sql(s: &str) -> bool {
    let t = s.trim_start_matches(['"', '\'', ' ', '(']);
    // Le début comparé sans la casse avant de mettre le texte en majuscules : la plupart des
    // chaînes et concaténations n'ont rien d'une requête.
    let starts = ["SELECT ", "UPDATE ", "INSERT ", "DELETE ", "REPLACE "].iter().any(|k| t.as_bytes().get(..k.len()).is_some_and(|b| b.eq_ignore_ascii_case(k.as_bytes())));
    if !starts {
        return false;
    }
    let u = t.to_ascii_uppercase();
    [" FROM ", " SET ", " INTO ", " WHERE ", " VALUES"].iter().any(|k| u.contains(k))
}

/// Une valeur sûre dans du SQL : cast numérique, fonction d'échappement ou de conversion,
/// littéral.
fn escaped_expr(n: Node, src: &[u8]) -> Option<bool> {
    match kind(n) {
        "cast_expression" => {
            let t = text(n, src).to_lowercase();
            Some(["(int", "(integer", "(float", "(double", "(bool"].iter().any(|c| t.starts_with(c)))
        }
        "integer" | "float" | "boolean" | "null" | "string" => Some(true),
        "function_call_expression" | "scoped_call_expression" | "member_call_expression" => {
            let name = call_name(n, src).unwrap_or_default();
            let safe = ["esc", "quote", "intval", "floatval", "boolval", "int", "float", "addslashes", "number_format", "round", "abs", "count", "strlen", "date", "time", "md5", "sha1", "hash", "implode_ids", "ids"].iter().any(|w| name.contains(w));
            safe.then_some(true)
        }
        _ => None,
    }
}

/// Une donnée venue de la requête : superglobale, ou paramètre d'un point d'entrée, lue telle
/// quelle (`$args['id']`, `$_GET['q']`). Rend aussi « c'est une superglobale ».
fn request_data(n: Node, src: &[u8], params: &[String]) -> Option<bool> {
    let base = match kind(n) {
        "subscript_expression" => n.named_child(0)?,
        "variable_name" => n,
        _ => return None,
    };
    if kind(base) != "variable_name" {
        return None;
    }
    let v = text(base, src);
    if matches!(v, "$_GET" | "$_POST" | "$_REQUEST" | "$_COOKIE") {
        return Some(true);
    }
    (kind(n) == "subscript_expression" && params.iter().any(|p| p == v)).then_some(false)
}

/// Les valeurs placées dans un texte SQL : variables interpolées, ou morceaux concaténés.
fn sql_values<'t>(n: Node<'t>, out: &mut Vec<Node<'t>>) {
    match kind(n) {
        "encapsed_string" => {
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                match kind(ch) {
                    "string_content" | "string_value" | "escape_sequence" | "text" => {}
                    "dynamic_variable_name" => {}
                    _ => out.push(ch),
                }
            }
        }
        "binary_expression" => {
            if let (Some(l), Some(r)) = (field(n, "left"), field(n, "right")) {
                for x in [l, r] {
                    if matches!(kind(x), "binary_expression" | "encapsed_string" | "string") {
                        sql_values(x, out);
                    } else {
                        out.push(x);
                    }
                }
            }
        }
        _ => {}
    }
}

/// Une valeur vérifiée avant le SQL : passée à un appel dans une condition
/// (`preg_match('/^\d+$/', $ids)`, `csrf::verify("x::$field", …)`, `is_valid_date($d)`) ou à un
/// appel seul qui arrête la requête s'il échoue (`csrf::check($args, "…$field")`), ou clé d'une
/// liste blanche (`$this->fields[$field]`).
fn validated(flat: &Flat, name: &str, before: usize, nodes: &[Node], kinds: &[&str], src: &[u8]) -> bool {
    // `$args[k]` (dans une chaîne) et `$args['k']` sont la même valeur, et une variable qui en a
    // reçu la copie (`$k = $args['k']`) aussi.
    let norm = |t: &str| t.chars().filter(|c| !matches!(c, '\'' | '"' | '{' | '}' | ' ')).collect::<String>();
    let target = norm(name);
    let mut names = vec![target.clone()];
    for (a, _) in nodes.iter().zip(kinds).filter(|(a, k)| **k == "assignment_expression" && a.end_byte() <= before) {
        if let (Some(l), Some(r)) = (field(a, "left"), field(a, "right"))
            && kind(l) == "variable_name"
            && norm(text(r, src)) == target
        {
            names.push(text(l, src).to_string());
        }
    }
    nodes.iter().zip(kinds).filter(|(m, k)| matches!(**k, "variable_name" | "subscript_expression") && m.end_byte() <= before && names.contains(&norm(text(**m, src)))).any(|(m, _)| {
        if flat.parent(m).is_some_and(|p| kind(p) == "subscript_expression" && p.named_child(1).is_some_and(|i| i.id() == m.id())) {
            return true;
        }
        let mut n = *m;
        while let Some(p) = flat.parent(n) {
            if is_call(p) {
                let name = call_name(p, src).unwrap_or_default();
                if matches!(name.as_str(), "isset" | "empty" | "trim" | "strlen" | "count") {
                    return false;
                }
                return in_condition(flat, p, src) || flat.parent(p).is_some_and(|s| kind(s) == "expression_statement");
            }
            if matches!(kind(p), "expression_statement" | "compound_statement" | "assignment_expression" | "return_statement") {
                return false;
            }
            n = p;
        }
        false
    })
}

fn sql(flat: &Flat, nodes: &[Node], kinds: &[&str], src: &[u8], params: &[String], want: Want, out: &mut Vec<Obs>) {
    if let Want::Deviations { sql: false, .. } = want {
        return;
    }
    for (n, k) in nodes.iter().zip(kinds) {
        if !matches!(*k, "encapsed_string" | "binary_expression") {
            continue;
        }
        // Le texte entier seulement (pas chaque morceau d'une concaténation).
        if flat.parent(n).is_some_and(|p| kind(p) == "binary_expression") {
            continue;
        }
        let whole = text(*n, src);
        if whole.len() < 12 || !looks_sql(whole.trim_start_matches(['"', '\''])) {
            continue;
        }
        let mut vals = Vec::new();
        sql_values(*n, &mut vals);
        let mut seen = HashSet::new();
        for v in vals {
            let v = if kind(v) == "parenthesized_expression" { v.named_child(0).unwrap_or(v) } else { v };
            // Une variable : sa dernière affectation dans la fonction, avant le SQL.
            let resolved = if kind(v) == "variable_name" {
                let name = text(v, src);
                nodes
                    .iter()
                    .zip(kinds)
                    .rev()
                    .filter(|(a, k)| **k == "assignment_expression" && a.end_byte() <= n.start_byte())
                    .find(|(a, _)| field(a, "left").is_some_and(|l| text(l, src) == name))
                    .and_then(|(a, _)| field(a, "right"))
            } else {
                None
            };
            let target = resolved.unwrap_or(v);
            if let Some(sg) = request_data(target, src, params) {
                // Une fois par valeur et par requête ; une valeur vérifiée avant n'est pas brute.
                if !seen.insert(text(v, src))
                    || validated(flat, text(v, src), n.start_byte(), nodes, kinds, src)
                    || (target.id() != v.id() && validated(flat, text(target, src), n.start_byte(), nodes, kinds, src))
                {
                    continue;
                }
                out.push(Obs::Sql { escaped: false, superglobal: sg, at: v.byte_range(), what: text(v, src).to_string() });
            } else if want.all() && escaped_expr(target, src) == Some(true) && (resolved.is_some() || kind(v) != "variable_name") {
                // Une valeur sûre ne compte que si elle vient visiblement de la requête :
                // `(int)$args['id']`, ou une variable affectée ainsi.
                let mut c = target.walk();
                let from_request = target.named_children(&mut c).chain(std::iter::once(target)).any(|x| {
                    let mut stack = vec![x];
                    while let Some(y) = stack.pop() {
                        if request_data(y, src, params).is_some() {
                            return true;
                        }
                        let mut cc = y.walk();
                        stack.extend(y.named_children(&mut cc));
                    }
                    false
                });
                if from_request {
                    out.push(Obs::Sql { escaped: true, superglobal: false, at: v.byte_range(), what: String::new() });
                }
            }
        }
    }
}

// ---------------------------------------------------------------- contrôles d'accès

/// Un appel qui contrôle des droits, d'après son nom : `authorized`, `have_rights`, `role`,
/// `csrf`, `check_access`, `can_edit`, `is_admin`, `verify_token`…
fn guard_name(name: &str) -> bool {
    const WORDS: [&str; 21] = ["auth", "right", "role", "perm", "csrf", "access", "allow", "grant", "admin", "godmode", "login", "token", "verify", "deny", "forbid", "guard", "acl", "privilege", "hash", "signature", "hmac"];
    let n = name.rsplit([':', '>']).next().unwrap_or(name);
    // Un mot de la liste contenu dans le nom (`str::contains` de chacun) : cherché en un passage,
    // seulement aux octets par lesquels commence un des mots.
    let b = n.as_bytes();
    (0..b.len()).any(|i| matches!(b[i], b'a' | b'r' | b'p' | b'c' | b'g' | b'l' | b't' | b'v' | b'd' | b'f' | b'h' | b's') && WORDS.iter().any(|w| b[i..].starts_with(w.as_bytes())))
        || n.starts_with("can_")
        || n.starts_with("check")
}

/// [`guard_name`] de `s` en minuscules, sans le recopier quand il est court et ASCII (pour
/// l'ASCII, les minuscules de Unicode sont celles de l'ASCII).
fn guard_name_of(s: &str) -> bool {
    let mut buf = [0u8; 64];
    if s.is_ascii() && s.len() <= buf.len() {
        let b = &mut buf[..s.len()];
        b.copy_from_slice(s.as_bytes());
        b.make_ascii_lowercase();
        guard_name(std::str::from_utf8(b).unwrap_or(""))
    } else {
        guard_name(&s.to_lowercase())
    }
}

/// [`call_name`] sans les minuscules (le dernier segment du nom, tel qu'écrit).
fn call_name_raw<'a>(n: Node, src: &'a [u8]) -> Option<&'a str> {
    let f = match kind(n) {
        "function_call_expression" => field(n, "function")?,
        _ => field(n, "name")?,
    };
    Some(text(f, src).trim().trim_start_matches('\\').rsplit('\\').next().unwrap_or(""))
}

/// Les attributs d'une méthode (`#[ajax, public_access]` → ["ajax", "public_access"]).
pub(crate) fn attributes(m: Node, src: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut c = m.walk();
    for ch in m.named_children(&mut c).filter(|c| kind(c) == "attribute_list") {
        let t = text(ch, src);
        for group in t.split("#[").skip(1) {
            let mut depth = 0;
            let mut cur = String::new();
            for ch in group.chars() {
                match ch {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    ',' | ']' if depth == 0 => {
                        out.push(short(cur.trim()));
                        cur.clear();
                        if ch == ']' {
                            break;
                        }
                        continue;
                    }
                    _ if depth == 0 => cur.push(ch),
                    _ => {}
                }
            }
        }
    }
    out.retain(|a| !a.is_empty());
    out
}

/// Un nœud dans une condition (`if`, `?:`, `&&`, `||`).
fn in_condition<'t>(flat: &Flat<'t>, mut n: Node<'t>, src: &[u8]) -> bool {
    while let Some(p) = flat.parent(n) {
        match kind(p) {
            "if_statement" | "else_if_clause" | "while_statement" => return field(p, "condition").is_some_and(|c| c.id() == n.id()),
            "conditional_expression" => return field(p, "condition").is_some_and(|c| c.id() == n.id()),
            "binary_expression" if matches!(op_of(p, src), "&&" | "||" | "and" | "or") => return true,
            "expression_statement" | "compound_statement" | "return_statement" | "assignment_expression" => return false,
            _ => {}
        }
        n = p;
    }
    false
}

/// Un point d'entrée qui fait quelque chose : du SQL, ou un appel qui écrit, efface, exporte…
/// Ceux qui ne font que rendre des constantes (listes, textes d'aide) n'ont pas besoin de
/// contrôle, même dans une classe qui contrôle tout.
fn sensitive(nodes: &[Node], kinds: &[&str], src: &[u8]) -> bool {
    const VERBS: [&str; 14] = ["save", "delete", "update", "insert", "remove", "write", "drop", "exec", "toggle", "enable", "disable", "export", "import", "unlink"];
    nodes.iter().zip(kinds).any(|(n, k)| match *k {
        "string" | "encapsed_string" => looks_sql(text(*n, src).trim_start_matches(['"', '\''])),
        _ if is_call_kind(k) => call_name(*n, src).is_some_and(|c| VERBS.iter().any(|v| c.contains(v))),
        _ => false,
    })
}

fn entry(flat: &Flat, f: Node, nodes: &[Node], kinds: &[&str], src: &[u8], want: Want, out: &mut Vec<Obs>) -> Vec<String> {
    // Un contrôle : un appel au nom de contrôle (`authorized()`, `have_rights()`, `csrf::verify()`,
    // `hash_equals()`), la session, ou une condition sur un jeton (`$token`, `$signature`).
    let direct = || {
        nodes.iter().zip(kinds).any(|(n, k)| {
            (is_call_kind(k) && call_name_raw(*n, src).is_some_and(guard_name_of))
                || (*k == "variable_name" && (text(*n, src) == "$_SESSION" || (guard_name_of(text(*n, src)) && in_condition(flat, *n, src))))
        })
    };
    let own = field(f, "name").map(|n| text(n, src).to_lowercase()).unwrap_or_default();
    // La vérification ne se sert pas des méthodes qui contrôlent : cherché seulement pour un
    // point d'entrée qui peut s'écarter de la norme de sa classe.
    let mut guarded = None;
    if want.all() {
        let d = direct();
        if d && !own.is_empty() {
            out.push(Obs::Guard(own.clone()));
        }
        guarded = Some(d);
    }
    if kind(f) != "method_declaration" {
        return Vec::new();
    }
    let attrs = attributes(f, src);
    let public = {
        let mut c = f.walk();
        let vis = f.named_children(&mut c).find(|c| kind(c) == "visibility_modifier").map(|v| text(v, src).to_lowercase());
        vis.is_none_or(|v| v == "public")
    };
    let params: Vec<String> = f
        .child_by_field_name("parameters")
        .map(|p| {
            let mut c = p.walk();
            p.named_children(&mut c).filter_map(|x| field(x, "name").map(|n| text(n, src).to_string())).collect()
        })
        .unwrap_or_default();
    // Hors des points d'entrée ouverts à tous (`public_access`, `AllowAnonymous`…).
    let open = attrs.iter().any(|a| a.contains("public") || a.contains("anonymous") || a.contains("noauth"));
    let Some(attr) = attrs.iter().find(|a| !matches!(a.as_str(), "override" | "deprecated" | "returntypewillchange" | "pure" | "noreturn" | "sensitiveparameter")) else { return Vec::new() };
    if !public || open {
        return params;
    }
    // Un corps d'une seule instruction (`tools::kill(…)`, une délégation) : rien à apprendre.
    let statements = field(f, "body").map_or(0, |b| {
        let mut c = b.walk();
        b.named_children(&mut c).filter(|s| kind(s) != "comment").count()
    });
    if statements <= 1 {
        return params;
    }
    let class = class_of(flat, f, src).unwrap_or_default();
    if !want.entry(&class, attr) {
        return params;
    }
    let calls: Vec<String> = nodes
        .iter()
        .zip(kinds)
        .filter(|(_, k)| matches!(**k, "member_call_expression" | "scoped_call_expression"))
        .map(|(n, _)| n)
        .filter(|n| {
            let recv = field(n, "object").or_else(|| field(n, "scope")).map(|r| text(r, src).to_lowercase()).unwrap_or_default();
            matches!(recv.as_str(), "$this" | "self" | "static" | "parent")
        })
        .filter_map(|n| call_name(*n, src))
        .collect();
    let at = field(f, "name").map_or(f.byte_range(), |n| n.byte_range());
    let sensitive = sensitive(nodes, kinds, src);
    out.push(Obs::Entry { class, attr: attr.clone(), method: own, guarded: guarded.unwrap_or_else(direct), calls, at, sensitive });
    params
}

/// Ce qu'un fichier montre (tout, ou ce que cherche `want`).
fn observe(flat: &Flat, src: &[u8], want: Want) -> Vec<Obs> {
    let mut out = Vec::new();
    flat.walk(0, |i, n, k| {
        if matches!(k, "function_definition" | "method_declaration") {
            let (nodes, kinds) = body_nodes(flat, i);
            let params = entry(flat, n, &nodes, &kinds, src, want, &mut out);
            returns(flat, &nodes, &kinds, src, want, &mut out);
            pairs(flat, n, &nodes, &kinds, src, want, &mut out);
            sql(flat, &nodes, &kinds, src, &params, want, &mut out);
        }
        true
    });
    out
}

/// La collecte d'un fichier PHP : pure, ne dépend que de son texte.
pub fn facts(root: Node, src: &[u8]) -> Facts {
    facts_flat(&Flat::new(root), src)
}

/// [`facts`] sur les nœuds déjà relevés du fichier.
pub fn facts_flat(flat: &Flat, src: &[u8]) -> Facts {
    let mut f = Facts::default();
    let mut returns: HashMap<String, (u32, u32)> = HashMap::new();
    let mut pairs: HashMap<String, (u32, u32)> = HashMap::new();
    let mut examples: HashMap<String, u32> = HashMap::new();
    // La ligne d'une position : les retours à la ligne relevés une fois (les compter depuis le
    // début du texte à chaque exemple relisait tout le fichier des centaines de fois).
    let newlines: Vec<usize> = memchr::memchr_iter(b'\n', src).collect();
    let line = |at: &Range<usize>| newlines.partition_point(|&i| i < at.start.min(src.len())) as u32;
    let mut example = |key: String, at: &Range<usize>| {
        examples.entry(key).or_insert_with(|| line(at));
    };
    for o in observe(flat, src, Want::All) {
        match o {
            Obs::Ret { callee, checked, at } => {
                if checked {
                    example(format!("r{callee}"), &at);
                }
                let e = returns.entry(callee).or_default();
                if checked { e.0 += 1 } else { e.1 += 1 }
            }
            Obs::Pair { opener, closed, at } => {
                if closed {
                    example(format!("p{opener}"), &at);
                }
                let e = pairs.entry(opener).or_default();
                if closed { e.0 += 1 } else { e.1 += 1 }
            }
            Obs::Sql { escaped, at, .. } => {
                if escaped {
                    example("s".into(), &at);
                    f.sql.0 += 1
                } else {
                    f.sql.1 += 1
                }
            }
            Obs::Entry { class, attr, guarded, calls, at, .. } => f.entries.push(EntryFact { class, attr, guarded, calls, line: line(&at) }),
            Obs::Guard(m) => f.guard_methods.push(m),
        }
    }
    f.examples = examples.into_iter().collect();
    f.examples.sort();
    f.returns = returns.into_iter().map(|(k, (a, b))| (k, a, b)).collect();
    f.returns.sort();
    f.pairs = pairs.into_iter().map(|(k, (a, b))| (k, a, b)).collect();
    f.pairs.sort();
    f.guard_methods.sort();
    f.guard_methods.dedup();
    f
}

/// Les écarts d'un fichier aux normes du projet.
pub fn check(root: Node, src: &[u8], norms: &Norms, out: &mut Vec<Finding>) {
    check_flat(&Flat::new(root), src, norms, out);
}

/// [`check`] sur les nœuds déjà relevés du fichier.
pub fn check_flat(flat: &Flat, src: &[u8], norms: &Norms, out: &mut Vec<Finding>) {
    for o in observe(flat, src, Want::deviations(norms)) {
        match o {
            Obs::Ret { callee, checked: false, at } => {
                // `db::row` a son inspection, plus fine (requêtes qui trouvent toujours une ligne).
                if callee == "db::row" {
                    continue;
                }
                if let Some(v) = norms.returns.get(&callee).filter(|v| norms.return_norm(v)) {
                    let shown = callee.rsplit([':', '>']).next().unwrap_or(&callee).to_string();
                    out.push(Finding { range: at, level: Level::Warning, code: "learned-unchecked-return", args: vec![shown, v.0.to_string(), (v.0 + v.1).to_string()], notes: norms.example(&format!("r{callee}")) });
                }
            }
            Obs::Pair { opener, closed: false, at } => {
                if let Some(v) = norms.pairs.get(&opener).filter(|v| pair_norm(v)) {
                    let shown = opener.rsplit([':', '>']).next().unwrap_or(&opener).to_string();
                    out.push(Finding { range: at, level: Level::Warning, code: "learned-unclosed", args: vec![shown, v.0.to_string(), (v.0 + v.1).to_string()], notes: norms.example(&format!("p{opener}")) });
                }
            }
            Obs::Sql { escaped: false, superglobal: false, at, what } if sql_norm(norms.sql) => {
                out.push(Finding { range: at, level: Level::Warning, code: "learned-raw-sql", args: vec![what, norms.sql.0.to_string(), (norms.sql.0 + norms.sql.1).to_string()], notes: norms.example("s") });
            }
            Obs::Entry { class, attr, method, guarded, calls, at, sensitive } => {
                if guarded || !sensitive || calls.iter().any(|c| norms.guard_methods.contains(c)) {
                    continue;
                }
                if let Some(v) = norms.classes.get(&(class.to_lowercase(), attr.to_lowercase())).filter(|v| guard_norm(v)) {
                    out.push(Finding { range: at, level: Level::Warning, code: "learned-missing-guard", args: vec![method, class.clone(), attr.clone(), v.0.to_string(), v.1.to_string()], notes: norms.example(&format!("g{}/{}", class.to_lowercase(), attr.to_lowercase())) });
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Les noms de contrôle : les mêmes que la recherche de chaque mot par `str::contains`.
    #[test]
    fn guard_names_as_by_contains() {
        let words = ["auth", "right", "role", "perm", "csrf", "access", "allow", "grant", "admin", "godmode", "login", "token", "verify", "deny", "forbid", "guard", "acl", "privilege", "hash", "signature", "hmac"];
        let slow = |name: &str| {
            let n = name.rsplit([':', '>']).next().unwrap_or(name);
            words.iter().any(|w| n.contains(w)) || n.starts_with("can_") || n.starts_with("check")
        };
        for name in ["", "a", "authorized", "have_rights", "users::is_admin", "x->can_edit", "checkout", "save", "deny", "hmac_ok", "denial", "aaclx", "é_acl", "créer", "self->r", "tok", "token", "ver", "p", "permissions", "s::m", "acc", "access"] {
            assert_eq!(guard_name(name), slow(name), "{name}");
        }
    }

    fn tree(src: &str) -> tree_sitter::Tree {
        let mut p = tree_sitter::Parser::new();
        p.set_language(&tree_sitter_php::LANGUAGE_PHP.into()).unwrap();
        p.parse(src, None).unwrap()
    }

    /// Les constats d'un fichier, avec les normes tirées de `learn` (et de lui-même).
    fn run(learn: &[&str], src: &str) -> Vec<(&'static str, String)> {
        let mut all: Vec<Facts> = learn.iter().map(|s| facts(tree(s).root_node(), s.as_bytes())).collect();
        all.push(facts(tree(src).root_node(), src.as_bytes()));
        let norms = Norms::build(all.iter().enumerate().map(|(i, f)| (Path::new(["a.php", "b.php", "c.php", "d.php"][i.min(3)]), f)));
        let mut out = Vec::new();
        check(tree(src).root_node(), src.as_bytes(), &norms, &mut out);
        out.into_iter().map(|f| (f.code, src[f.range].to_string())).collect()
    }

    fn many(body: &str, n: usize) -> String {
        let mut s = String::from("<?php\n");
        for i in 0..n {
            s.push_str(&body.replace("#", &i.to_string()));
        }
        s
    }

    #[test]
    fn unchecked_return_against_the_norm() {
        let learn = many("function f#() { $c = load_client(#); if (!$c) return; echo $c['name']; }\n", 10);
        let src = "<?php\nfunction g() { $c = load_client(1); echo $c['name']; }\nfunction h() { $c = load_client(2); return $c['name'] ?? ''; }\n";
        assert_eq!(run(&[&learn], src), vec![("learned-unchecked-return", "$c['name']".to_string())]);
        // Sans norme (la moitié des appels ne vérifient pas) : rien.
        let mixed = many("function f#() { $c = load_client(#); echo $c['name']; }\n", 10);
        assert!(run(&[&learn, &mixed], src).is_empty());
        // Trop peu de cas : rien.
        let few = many("function f#() { $c = load_client(#); if (!$c) return; echo $c['name']; }\n", 3);
        assert!(run(&[&few], src).is_empty());
    }

    #[test]
    fn checked_forms_count_as_checks() {
        let forms = "<?php\nfunction a() { $x = get_it(); if ($x === false) return; return $x['a']; }\nfunction b() { if ($x = get_it()) echo $x['a']; }\nfunction c() { $x = get_it(); return $x['a'] ?? 0; }\nfunction d() { $x = get_it(); return isset($x['a']); }\nfunction e() { $x = get_it(); return $x?->a; }\n";
        let f = facts(tree(forms).root_node(), forms.as_bytes());
        assert_eq!(f.returns, vec![("get_it".to_string(), 5, 0)]);
    }

    #[test]
    fn missing_guard_in_a_guarded_class() {
        let mut learn = String::from("<?php\nclass Ops {\n  protected function authorized(): bool { return users::have_rights(3); }\n");
        for i in 0..8 {
            learn.push_str(&format!("  #[ajax]\n  public function a{i}(array $args): array {{\n    if (!$this->authorized()) die();\n    return [];\n  }}\n"));
        }
        // Contrôlée par une méthode qui contrôle elle-même : pas d'alerte.
        learn.push_str("  #[ajax]\n  public function viaHelper(array $args): array {\n    $this->authorized();\n    return [];\n  }\n");
        learn.push_str("  #[ajax]\n  public function naked(array $args): array {\n    $id = (int)$args['id'];\n    return db::rows(\"SELECT * FROM t WHERE id=$id\");\n  }\n");
        learn.push_str("  #[ajax, public_access]\n  public function out__open(array $args): array {\n    $x = 1;\n    return [];\n  }\n");
        learn.push_str("  #[ajax]\n  public function quicktab(array $args): never {\n    tools::kill($args);\n  }\n");
        // Ne rend que des constantes : pas besoin de contrôle.
        learn.push_str("  #[ajax]\n  public function labels(array $args): array {\n    $x = ['a' => 1];\n    return $x;\n  }\n");
        // Contrôlé par un jeton.
        learn.push_str("  #[ajax]\n  public function accept(array $args): array {\n    $token = $args['t'];\n    if (!$token) die();\n    db::query(\"DELETE FROM t WHERE a=1\");\n    return [];\n  }\n}\n");
        let found = run(&[], &learn);
        assert_eq!(found, vec![("learned-missing-guard", "naked".to_string())]);
        // L'écart montre un point d'entrée contrôlé de la classe (le premier : sa méthode, ligne 4).
        let all = [facts(tree(&learn).root_node(), learn.as_bytes())];
        let norms = Norms::build(all.iter().map(|f| (Path::new("ops.php"), f)));
        let mut out = Vec::new();
        check(tree(&learn).root_node(), learn.as_bytes(), &norms, &mut out);
        assert_eq!(out[0].notes, vec![Note { at: Place::Line(Some(PathBuf::from("ops.php")), 4), what: "example", arg: String::new() }]);
    }

    #[test]
    fn unclosed_pair_against_the_norm() {
        let learn = many("function f#() { db::begin(); db::query('x'); db::commit(); }\n", 10);
        let src = "<?php\nfunction g() { db::begin(); db::query('x'); }\nfunction h() { ob_start(); echo 1; }\nfunction begin_all() { db::begin(); }\n";
        assert_eq!(run(&[&learn], src), vec![("learned-unclosed", "db::begin()".to_string())]);
        // La ressource confiée ailleurs (propriété, rendue, passée à un appel) : pas à fermer ici.
        let learn = many("function f#($p) { $h = fopen($p, 'r'); fread($h, 1); fclose($h); }\n", 10);
        let src = "<?php\nclass Z {\n  function a() { $s = fopen('php://memory', 'w+b'); $this->stream = $s; }\n  function b() { $s = fopen('x', 'r'); return $s; }\n  function c($t) { file_put_contents($t, fopen('php://input', 'rb')); }\n  function d() { $h = fopen('y', 'r'); fread($h, 1); }\n}\n";
        assert_eq!(run(&[&learn], src), vec![("learned-unclosed", "fopen('y', 'r')".to_string())]);
        assert!(closers("ob_start").unwrap().contains(&"ob_get_clean".to_string()));
        assert!(closers("fopen").unwrap().contains(&"fclose".to_string()));
        assert!(closers("opening").is_none());
        assert!(closers("db::begin_transaction").unwrap().contains(&"db::commit".to_string()));
    }

    #[test]
    fn raw_request_data_in_sql_against_the_norm() {
        let mut learn = String::from("<?php\nclass A {\n");
        for i in 0..20 {
            learn.push_str(&format!("  #[ajax]\n  public function a{i}(array $args): array {{\n    $id = (int)$args['id'];\n    return db::rows(\"SELECT * FROM t WHERE id=$id\");\n  }}\n"));
        }
        learn.push_str("}\n");
        let src = "<?php\nclass B {\n  #[ajax]\n  public function b(array $args): array {\n    $name = $args['name'];\n    db::query(\"UPDATE t SET n='\" . db::esc($args['n']) . \"' WHERE id=\" . $args['id']);\n    return db::rows(\"SELECT * FROM t WHERE name='$name'\");\n  }\n}\n";
        let found = run(&[&learn], src);
        assert_eq!(found, vec![("learned-raw-sql", "$args['id']".to_string()), ("learned-raw-sql", "$name".to_string())]);
        // Sans norme du projet : rien.
        assert!(run(&[], src).is_empty());
        // Vérifiée avant : par une expression régulière, une liste blanche, un contrôle CSRF.
        let checked = "<?php\nclass C {\n  #[ajax]\n  public function c(array $args): array {\n    $ids = $args['ids'];\n    if (!preg_match('/^(\\d+,)*\\d+$/', $ids)) die();\n    $f = $args['f'];\n    $def = $this->fields[$f] ?? false;\n    $g = $args['g'];\n    csrf::check($args, \"x|$g\");\n    return db::rows(\"SELECT $f, $g FROM t WHERE id IN ($ids)\");\n  }\n}\n";
        assert!(run(&[&learn], checked).is_empty());
    }
}

