//! Index d'un fichier pour la recherche de symboles du projet (Ctrl-N, aller à la déclaration)
//! et pour PHPStan : les constantes déclarées par define().

use ropey::Rope;
use tree_sitter::Node;

use crate::Language;
use crate::outline::{ItemKind, outline};
use crate::syntax::Syntax;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// Ligne (à partir de 0) du nom.
    pub line: usize,
    /// Classe contenante, pour une méthode.
    pub container: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SymbolKind {
    Class,
    Method,
    Function,
    Constant,
}

/// `Deserialize` : dans `index_cache` (`guess` est un `&'static str`).
#[derive(Clone, Debug, serde::Serialize)]
pub struct Define {
    pub name: String,
    /// Valeur telle qu'écrite, si c'est un littéral (chaîne, nombre, booléen, null).
    pub literal: Option<String>,
    /// Type déduit de l'expression quand ce n'est pas un littéral (« string », « int »…).
    pub guess: &'static str,
    pub line: usize,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct FileIndex {
    pub symbols: Vec<Symbol>,
    pub defines: Vec<Define>,
    /// Signatures et documentation des fonctions et méthodes du fichier.
    pub sigs: Vec<crate::signature::Signature>,
    /// PHP : classes (héritage, méthodes, constantes) et fonctions, pour les inspections.
    pub php: crate::phpcheck::Decls,
    /// Références à des noms (appels, `->x`, `::x`, `new X`), en minuscules, avec leur nombre :
    /// les compteurs d'usages au-dessus des méthodes.
    pub refs: RefNames,
    /// Classes, interfaces, traits : parents et méthodes (hiérarchie des types).
    /// Partagés avec la hiérarchie du projet (`Hierarchy::build`), qui n'en fait pas de copie.
    pub types: Vec<std::sync::Arc<crate::hierarchy::TypeDecl>>,
    /// PHP : classes avec membres et types, pour l'inférence (complétion après `->`).
    pub phpt: crate::phptypes::FileTypes,
    /// PHP : ce que le fichier apprend des conventions du projet (voir `beliefs`).
    pub beliefs: crate::beliefs::Facts,
}

/// Mesure des passes de [`index_text`] (banc d'essai) : arbre, structure, déclarations PHP,
/// signatures, types, références ; en nanosecondes, cumulées sur tous les fils.
static PHASES: [std::sync::atomic::AtomicU64; 9] = [const { std::sync::atomic::AtomicU64::new(0) }; 9];
static TIMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Active la mesure des passes de [`index_text`] (banc d'essai seulement).
pub fn time_phases(on: bool) {
    TIMING.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Affiche puis remet à zéro le temps de chaque passe de [`index_text`].
pub fn phase_report() {
    let names = ["arbre", "structure", "define()", "signatures", "types", "références", "phpcheck::declarations", "phptypes::extract", "constantes"];
    let parts: Vec<String> = PHASES.iter().zip(names).map(|(a, n)| format!("{n} {:.0} ms", a.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / 1e6)).collect();
    println!("          passes de index_text : {}", parts.join(", "));
}

/// Ajoute le temps écoulé depuis `t` à la passe `i` si la mesure est active ; repart de maintenant.
fn lap(t: &mut Option<std::time::Instant>, i: usize) {
    if let Some(start) = t {
        PHASES[i].fetch_add(start.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        *t = Some(std::time::Instant::now());
    }
}

pub fn index_text(lang: Language, text: &str) -> FileIndex {
    let mut clock = TIMING.load(std::sync::atomic::Ordering::Relaxed).then(std::time::Instant::now);
    let rope = Rope::from_str(text);
    let Some(syntax) = Syntax::new(lang, &rope) else {
        return FileIndex::default();
    };
    lap(&mut clock, 0);
    // PHP : les nœuds relevés une fois pour la structure, les déclarations, les conventions et
    // les types.
    let flat = syntax.tree().filter(|_| lang == Language::Php).map(|t| crate::flat::Flat::new(t.root_node()));
    let items: Vec<(ItemKind, String, usize, usize)> = match &flat {
        Some(flat) => php_outline(flat, text),
        None => outline(&syntax, &rope).into_iter().map(|i| (i.kind, i.name, i.line, i.depth)).collect(),
    };
    let mut symbols = Vec::new();
    let mut class: Option<(String, usize)> = None;
    for (item_kind, name, line, depth) in items {
        let kind = match item_kind {
            ItemKind::Class => SymbolKind::Class,
            ItemKind::Method => SymbolKind::Method,
            ItemKind::Function => SymbolKind::Function,
            ItemKind::Selector | ItemKind::AtRule => SymbolKind::Class,
        };
        if kind == SymbolKind::Class {
            class = Some((name.clone(), depth));
        }
        let container = match (&class, kind) {
            (Some((class_name, class_depth)), SymbolKind::Method) if depth > *class_depth => Some(class_name.clone()),
            _ => None,
        };
        symbols.push(Symbol { name, kind, line, container });
    }
    lap(&mut clock, 1);
    let mut defines = Vec::new();
    let mut php = crate::phpcheck::Decls::default();
    let mut phpt = crate::phptypes::FileTypes::default();
    let mut beliefs = crate::beliefs::Facts::default();
    // PHP : les signatures, faites avant les types qui les reprennent.
    let mut php_sigs = None;
    if let Some(flat) = &flat
        && let Some(tree) = syntax.tree()
    {
        // Pas d'appel `define(` possible dans le texte (la plupart des fichiers : `defined(` et
        // `undefined` ne comptent pas) : un parcours complet de l'arbre de moins.
        if may_call_define(text.as_bytes()) {
            collect_defines(tree.root_node(), text.as_bytes(), &mut defines);
        }
        lap(&mut clock, 2);
        php = crate::phpcheck::declarations_flat(flat, text.as_bytes());
        lap(&mut clock, 6);
        let (sigs, at) = crate::signature::signatures_flat_at(lang, flat, text.as_bytes());
        lap(&mut clock, 3);
        phpt = crate::phptypes::extract_flat_with(flat, text.as_bytes(), Some((&sigs, &at)));
        beliefs = crate::beliefs::facts_flat(flat, text.as_bytes());
        lap(&mut clock, 7);
        php_sigs = Some((sigs, at));
        for d in &defines {
            symbols.push(Symbol { name: d.name.clone(), kind: SymbolKind::Constant, line: d.line, container: None });
        }
        collect_consts(tree.root_node(), text.as_bytes(), &mut symbols);
        lap(&mut clock, 8);
    }
    // PHP : le type de retour de chaque signature resservi à la hiérarchie des types.
    let (sigs, rets) = match (&flat, php_sigs) {
        (Some(_), Some((sigs, at))) => {
            let rets = at.iter().map(|(b, i)| (*b, sigs[*i].ret.clone())).collect();
            (sigs, rets)
        }
        (Some(flat), None) => crate::signature::signatures_flat_rets(lang, flat, text.as_bytes()),
        // Python : les types de retour resservis à la hiérarchie, comme pour PHP.
        (None, _) => match syntax.tree() {
            Some(tree) if lang == Language::Python => crate::signature::signatures_in_rets(lang, tree.root_node(), text.as_bytes()),
            _ => (crate::signature::signatures(&syntax, &rope, lang), Default::default()),
        },
    };
    lap(&mut clock, 3);
    let types = match (syntax.tree(), &flat) {
        (_, Some(flat)) => crate::hierarchy::type_decls_flat_with(flat, text.as_bytes(), Some(&rets)),
        (Some(tree), None) if lang == Language::Python => crate::hierarchy::type_decls_with(lang, tree.root_node(), text.as_bytes(), Some(&rets)),
        (Some(tree), None) if crate::hierarchy::Family::of(lang).is_some() => crate::hierarchy::type_decls(lang, tree.root_node(), text.as_bytes()),
        _ => Vec::new(),
    };
    let types = types.into_iter().map(std::sync::Arc::new).collect();
    lap(&mut clock, 4);
    // ---- Passes par fichier : une nouvelle analyse qui ne dépend que du texte du fichier se
    // place ici, avec `syntax.tree()` déjà construit, et range son résultat dans un champ de
    // `FileIndex` (voir l'en-tête de tenet-app/src/project.rs : parallèle et cache sur disque
    // sans rien de plus ; augmenter `index_cache::SCHEMA`).
    let refs = references(text);
    lap(&mut clock, 5);
    FileIndex { symbols, defines, sigs, php, refs, types, phpt, beliefs }
}

/// La structure d'un fichier PHP telle que l'index la lit de `outline` (sorte, nom, ligne,
/// profondeur), d'après les nœuds déjà relevés : les mêmes déclarations (classes, interfaces,
/// traits, enums, méthodes, fonctions dont le champ `name` est un nœud `name`), dans le même
/// ordre, la profondeur comptée de la même façon (ancêtres `class_declaration` et
/// `declaration_list`, au plus 8), triées par ligne et sans doublon (même ligne, même nom).
fn php_outline(flat: &crate::flat::Flat, text: &str) -> Vec<(ItemKind, String, usize, usize)> {
    let mut items = Vec::new();
    // Pour chaque nœud, le nombre de ses ancêtres qui comptent pour la profondeur : un nœud suit
    // toujours son parent dans le relevé.
    let mut depth: Vec<u32> = Vec::with_capacity(flat.len());
    for i in 0..flat.len() {
        let d = flat.parent_of(i).map_or(0, |p| depth[p] + matches!(flat.kind_at(p), "class_declaration" | "declaration_list") as u32);
        depth.push(d);
        let kind = match flat.kind_at(i) {
            "class_declaration" | "interface_declaration" | "trait_declaration" | "enum_declaration" => ItemKind::Class,
            "method_declaration" => ItemKind::Method,
            "function_definition" => ItemKind::Function,
            _ => continue,
        };
        let n = flat.node(i);
        let Some(name) = crate::flat::field(n, "name").filter(|x| x.is_named() && crate::flat::kind(*x) == "name") else { continue };
        let r = name.byte_range();
        let name_text = text.get(r.start..r.end.min(text.len())).unwrap_or_default().to_string();
        items.push((kind, name_text, name.start_position().row, (d as usize).min(8)));
    }
    items.sort_by_key(|i| i.2);
    items.dedup_by(|a, b| a.2 == b.2 && a.1 == b.1);
    items
}

/// Les noms référencés dans un texte : suivis de `(`, ou précédés de `->`, `?->`, `::`, `.`
/// ou `new`, sauf les déclarations (`function x(`, `def x(`). Un balayage d'octets, sans
/// arbre : quelques ms pour un gros fichier.
///
/// À part, sous leur propre clé, les noms appelés par une chaîne : `x@` pour `'x@Classe'`
/// (appel de méthode par un moteur JS), `'x'` pour un nom seul entre guillemets (rappel
/// `[$this, 'x']`, `call_user_func('x')`). Ils font qu'une méthode n'est pas « inutilisée ».
pub fn references(text: &str) -> RefNames {
    let b = text.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    // Les noms comptés, sous une clé en minuscules faite dans un tampon (une allocation par nom
    // distinct, pas par occurrence) ; le résultat est trié, l'ordre de la table n'y paraît pas.
    let mut counts: std::collections::HashMap<String, u32, std::hash::BuildHasherDefault<WordHasher>> = Default::default();
    let mut key = String::new();
    let mut count = |key: &str| match counts.get_mut(key) {
        Some(n) => *n += 1,
        None => {
            counts.insert(key.to_string(), 1);
        }
    };
    let mut i = 0;
    while i < b.len() {
        if !ident(b[i]) || b[i].is_ascii_digit() || (i > 0 && (ident(b[i - 1]) || b[i - 1] == b'$')) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && ident(b[i]) {
            i += 1;
        }
        let word = &text[start..i];
        if word.len() < 2 {
            continue;
        }
        // Ce qui précède (espaces sautés) et ce qui suit.
        let mut p = start;
        while p > 0 && (b[p - 1] == b' ' || b[p - 1] == b'\t') {
            p -= 1;
        }
        let before = &b[..p];
        let mut n = i;
        while n < b.len() && (b[n] == b' ' || b[n] == b'\t') {
            n += 1;
        }
        let call = n < b.len() && b[n] == b'(';
        let member = before.ends_with(b"->") || before.ends_with(b"::") || (before.ends_with(b".") && !before.ends_with(b".."));
        let new = before.len() >= 3 && before.ends_with(b"new") && (before.len() == 3 || !ident(before[before.len() - 4]));
        let decl = || ["function", "def", "fn", "fun"].iter().any(|k| before.ends_with(k.as_bytes()) && (before.len() == k.len() || !ident(before[before.len() - k.len() - 1])));
        if (call || member || new) && !decl() {
            key.clear();
            key.push_str(word);
            key.make_ascii_lowercase();
            count(&key);
        }
        let quote = |c: u8| c == b'\'' || c == b'"' || c == b'`';
        if i + 1 < b.len() && b[i] == b'@' && ident(b[i + 1]) {
            key.clear();
            key.push_str(word);
            key.make_ascii_lowercase();
            key.push('@');
            count(&key);
        } else if start > 0 && quote(b[start - 1]) && i < b.len() && b[i] == b[start - 1] {
            key.clear();
            key.push('\'');
            key.push_str(word);
            key.make_ascii_lowercase();
            key.push('\'');
            count(&key);
        }
    }
    let mut v: Vec<(String, u32)> = counts.into_iter().collect();
    v.sort_unstable();
    RefNames::new(&v)
}

/// Les noms cités par un fichier ([`references`]), triés, avec leur nombre : écrits bout à
/// bout, sans un bloc par nom (des milliers de noms par gros fichier, gardés par l'index).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RefNames {
    text: Box<str>,
    ends: Box<[u32]>,
    counts: Box<[u32]>,
}

impl RefNames {
    fn new(sorted: &[(String, u32)]) -> Self {
        let mut text = String::with_capacity(sorted.iter().map(|x| x.0.len()).sum());
        let mut ends = Vec::with_capacity(sorted.len());
        for (k, _) in sorted {
            text.push_str(k);
            ends.push(text.len() as u32);
        }
        Self { text: text.into_boxed_str(), ends: ends.into_boxed_slice(), counts: sorted.iter().map(|x| x.1).collect() }
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// (nom, nombre), dans l'ordre des noms.
    pub fn iter(&self) -> impl Iterator<Item = (&str, u32)> + '_ {
        (0..self.ends.len()).map(|i| {
            let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
            (&self.text[start..self.ends[i] as usize], self.counts[i])
        })
    }
}

/// Le hachage des noms de [`references`] : FNV-1a, sans la protection contre les collisions
/// voulues de celui par défaut (des noms tirés du fichier, comptés puis triés), bien plus court
/// pour des mots de quelques lettres.
#[derive(Default)]
struct WordHasher(u64);

impl std::hash::Hasher for WordHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 { 0xcbf2_9ce4_8422_2325 } else { self.0 };
        for &b in bytes {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
    }
}

fn node_text<'a>(node: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[node.byte_range()]).unwrap_or("")
}

/// Le texte contient-il le mot `define` (toute casse) suivi, après des blancs, d'une parenthèse
/// ou d'un commentaire ? Sinon, aucun appel à `define()` n'est possible : l'arbre n'est pas
/// parcouru pour en chercher.
fn may_call_define(src: &[u8]) -> bool {
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80;
    let mut at = 0;
    while let Some(i) = src[at..].windows(6).position(|w| w.eq_ignore_ascii_case(b"define")) {
        let start = at + i;
        let end = start + 6;
        at = start + 1;
        if start > 0 && ident(src[start - 1]) {
            continue;
        }
        match src[end..].iter().find(|b| !b.is_ascii_whitespace()) {
            Some(b'(' | b'/' | b'#') => return true,
            _ => {}
        }
    }
    false
}

fn collect_defines(root: Node, src: &[u8], out: &mut Vec<Define>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "function_call_expression" {
            if let (Some(f), Some(args)) = (node.child_by_field_name("function"), node.child_by_field_name("arguments"))
                && node_text(f, src).trim_start_matches('\\').eq_ignore_ascii_case("define")
            {
                let mut c = args.walk();
                let list: Vec<Node> = args.named_children(&mut c).filter(|n| n.kind() == "argument").collect();
                if let (Some(name), Some(value)) = (list.first(), list.get(1)) {
                    let name_node = name.named_child(0).unwrap_or(*name);
                    let raw = node_text(name_node, src);
                    if matches!(name_node.kind(), "string" | "encapsed_string") && raw.len() >= 2 && !raw.contains('$') {
                        let value = value.named_child(0).unwrap_or(*value);
                        let (literal, guess) = classify(value, src);
                        out.push(Define { name: raw[1..raw.len() - 1].to_string(), literal, guess, line: node.start_position().row });
                    }
                }
            }
            continue;
        }
        let mut c = node.walk();
        let children: Vec<Node> = node.children(&mut c).collect();
        stack.extend(children.into_iter().rev());
    }
}

/// Les constantes `const X = …` hors des classes (niveau du fichier ou d'un espace de noms) :
/// des cibles de « aller à la déclaration » et de l'infobulle de survol. PHPStan les connaît
/// déjà : elles ne vont pas dans `defines`.
fn collect_consts(root: Node, src: &[u8], out: &mut Vec<Symbol>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut c = node.walk();
        for ch in node.named_children(&mut c) {
            match ch.kind() {
                "const_declaration" => {
                    let mut cc = ch.walk();
                    for el in ch.named_children(&mut cc).filter(|e| e.kind() == "const_element") {
                        if let Some(nm) = el.named_child(0) {
                            out.push(Symbol { name: node_text(nm, src).to_string(), kind: SymbolKind::Constant, line: nm.start_position().row, container: None });
                        }
                    }
                }
                "namespace_definition" | "compound_statement" => stack.push(ch),
                _ => {}
            }
        }
    }
}

/// Un littéral recopiable tel quel, sinon le type probable de l'expression.
fn classify(node: Node, src: &[u8]) -> (Option<String>, &'static str) {
    // Les parenthèses sans récursion (`((((…))))` sur des milliers de niveaux).
    let mut node = node;
    while node.kind() == "parenthesized_expression" {
        match node.named_child(0) {
            Some(n) => node = n,
            None => return (None, "mixed"),
        }
    }
    let text = node_text(node, src);
    match node.kind() {
        "string" | "integer" | "float" | "boolean" | "null" => (Some(text.to_string()), ""),
        "encapsed_string" if !text.contains('$') && !text.contains('{') => (Some(text.to_string()), ""),
        "unary_op_expression" if text.trim_start_matches('-').trim().parse::<f64>().is_ok() => (Some(text.to_string()), ""),
        "encapsed_string" | "heredoc" | "nowdoc" => (None, "string"),
        "binary_expression" => {
            let op = node.child_by_field_name("operator").map(|o| node_text(o, src)).unwrap_or("");
            match op {
                "." => (None, "string"),
                "+" | "-" | "*" | "/" | "%" | "**" | "<<" | ">>" | "|" | "&" | "^" => (None, "int|float"),
                "==" | "===" | "!=" | "!==" | "<" | ">" | "<=" | ">=" | "&&" | "||" | "and" | "or" => (None, "bool"),
                _ => (None, "mixed"),
            }
        }
        "array_creation_expression" => (None, "array"),
        _ => (None, "mixed"),
    }
}

#[cfg(test)]
mod refs_tests {
    #[test]
    fn counts_calls_but_not_declarations() {
        let r = super::references("<?php\nclass A { function load() { $this->load(); self::make(); return new Item(); } }\nload ( ); $x->total; $s = 'a'.trim($b);\n");
        let get = |k: &str| r.iter().find(|(n, _)| &**n == k).map(|x| x.1).unwrap_or(0);
        assert_eq!(get("load"), 2);
        assert_eq!(get("make"), 1);
        assert_eq!(get("item"), 1);
        assert_eq!(get("total"), 1);
        assert_eq!(get("trim"), 1);
        assert_eq!(get("function"), 0);
    }

    #[test]
    fn counts_names_called_by_strings() {
        let r = super::references("call('save@Client', x); cb = [$this, 'refresh']; \"mail@example\"; 'two words'");
        let get = |k: &str| r.iter().find(|(n, _)| &**n == k).map(|x| x.1).unwrap_or(0);
        assert_eq!(get("save@"), 1);
        assert_eq!(get("'refresh'"), 1);
        assert_eq!(get("'two'"), 0);
        assert_eq!(get("save"), 0);
    }
}

#[cfg(test)]
mod deep_tests {
    #[test]
    fn deeply_parenthesized_define_does_not_overflow_the_stack() {
        let src = format!("<?php\ndefine('A', {}1{});\n", "(".repeat(20_000), ")".repeat(20_000));
        let index = std::thread::Builder::new().stack_size(256 << 10).spawn(move || super::index_text(crate::Language::Php, &src)).unwrap().join().unwrap();
        assert_eq!(index.defines[0].literal.as_deref(), Some("1"));
    }
}

#[cfg(test)]
mod const_tests {
    #[test]
    fn top_level_consts_are_symbols_but_not_defines() {
        let index = super::index_text(crate::Language::Php, "<?php\nnamespace App {\n    const LIMITS = [1, 2];\n}\nclass A { const B = 1; }\ndefine('C', 2);\n");
        let consts: Vec<(&str, usize)> = index.symbols.iter().filter(|s| s.kind == super::SymbolKind::Constant).map(|s| (s.name.as_str(), s.line)).collect();
        assert_eq!(consts, [("C", 5), ("LIMITS", 2)]);
        assert_eq!(index.defines.len(), 1);
    }
}

#[cfg(test)]
mod prefilter_tests {
    use super::*;

    /// Le filtre du texte avant la recherche des `define()` : jamais un appel manqué.
    #[test]
    fn define_prefilter() {
        for yes in ["define('A', 1);", "\\define('A', 1);", "DEFINE ('A', 1);", "x;define\n('A', 1);", "define/* c */('A', 1);"] {
            assert!(may_call_define(yes.as_bytes()), "{yes}");
        }
        for no in ["if (defined('A')) {}", "$x === undefined", "$redefine('A')", "// on définit", "define_x();"] {
            assert!(!may_call_define(no.as_bytes()), "{no}");
        }
        let php = "<?php\nif (!defined('A')) define('A', 1);\n";
        assert_eq!(index_text(Language::Php, php).defines.len(), 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La structure PHP lue dans le relevé est celle de `outline` (sorte, nom, ligne, profondeur).
    #[test]
    fn php_outline_matches_outline() {
        let src = "<?php\nnamespace A;\n/** doc */\nabstract class K extends P {\n  function a() { $f = function () {}; }\n  /** x */ public static function b(): int { return 1; } function c() {}\n}\ninterface I { function i(); }\ntrait T { function t() { if (1) { function inner() {} } } }\nenum E { case X; function e() {} }\nfunction free() { class Late { function l() {} } }\nif (!function_exists('g')) { function g() {} }\n$o = new class { function anon() {} };\nfunction free() {}\nclass { function broken( }\n";
        let rope = Rope::from_str(src);
        let syntax = Syntax::new(Language::Php, &rope).unwrap();
        let flat = crate::flat::Flat::new(syntax.tree().unwrap().root_node());
        let expected: Vec<(ItemKind, String, usize, usize)> = outline(&syntax, &rope).into_iter().map(|i| (i.kind, i.name, i.line, i.depth)).collect();
        assert!(expected.len() >= 12, "{expected:?}");
        assert_eq!(php_outline(&flat, src), expected);
    }
}

/// Banc : l'analyse de chaque fichier d'un dossier par [`index_text`], sur un fil, une ligne par
/// fichier (chemin, empreinte de chaque champ de l'analyse) ; le temps de chaque passe, par
/// langage ; puis la hiérarchie des types de tout le dossier et son empreinte. De quoi vérifier
/// qu'une optimisation ne change rien et voir ce qu'elle gagne.
///
///   TENET_DIR=<dossier> TENET_OUT=<fichier> cargo test --profile fast -p tenet-core --lib index_dump -- --ignored --nocapture
#[cfg(test)]
mod bench {
    use super::*;

    #[test]
    #[ignore]
    fn index_dump() {
        use std::hash::{Hash, Hasher};
        let (Some(dir), Some(out)) = (std::env::var_os("TENET_DIR"), std::env::var_os("TENET_OUT")) else { return };
        let mut files = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if matches!(Language::from_path(&p), Language::Php | Language::JavaScript | Language::TypeScript | Language::Python) {
                    files.push(p);
                }
            }
        }
        files.sort();
        // TENET_EXT : les seuls fichiers de cette extension.
        if let Ok(ext) = std::env::var("TENET_EXT") {
            files.retain(|p| p.extension().is_some_and(|e| *e == *ext));
        }
        let texts: Vec<(std::path::PathBuf, String)> = files.into_iter().filter_map(|p| Some((p.clone(), std::fs::read_to_string(&p).ok().filter(|s| s.len() <= 3 << 20)?))).collect();
        let mut by_lang: std::collections::BTreeMap<String, (usize, usize, f64)> = Default::default();
        let mut lines = String::new();
        let mut all = Vec::new();
        let hash = |bytes: &[u8]| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut h);
            h.finish()
        };
        time_phases(true);
        let mut slow: Vec<(f64, &std::path::Path)> = Vec::new();
        for (p, src) in &texts {
            let lang = Language::from_path(p);
            let t = std::time::Instant::now();
            let fi = index_text(lang, src);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            slow.push((ms, p));
            let e = by_lang.entry(format!("{lang:?}")).or_default();
            e.0 += 1;
            e.1 += src.len();
            e.2 += ms;
            lines.push_str(&format!(
                "{} sym {:016x} sig {:016x} types {:016x} refs {:016x} tout {:016x}\n",
                p.display(),
                hash(&crate::index_cache::encoded(&fi.symbols)),
                hash(&crate::index_cache::encoded(&fi.sigs)),
                hash(&crate::index_cache::encoded(&fi.types)),
                hash(&crate::index_cache::encoded(&fi.refs)),
                hash(&crate::index_cache::encoded(&fi))
            ));
            all.push((p.clone(), lang, fi));
        }
        time_phases(false);
        for (l, (n, bytes, ms)) in &by_lang {
            eprintln!("{l:>12} : {n} fichiers, {} Ko, {ms:.0} ms ({:.1} µs/Ko)", bytes >> 10, ms * 1000.0 / (*bytes as f64 / 1024.0));
        }
        phase_report();
        slow.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (ms, p) in slow.iter().take(5) {
            eprintln!("          {ms:>7.1} ms  {}", p.display());
        }
        let decls: Vec<(&std::path::Path, crate::hierarchy::Family, Vec<crate::hierarchy::TypeDecl>)> =
            all.iter().filter_map(|(p, l, f)| Some((p.as_path(), crate::hierarchy::Family::of(*l)?, f.types.iter().map(|t| (**t).clone()).collect()))).collect();
        let t = std::time::Instant::now();
        let h = crate::hierarchy::Hierarchy::build(decls.iter().map(|(p, f, d)| (*p, *f, d.as_slice())));
        eprintln!("hiérarchie : {} types en {:.1} ms", h.types.len(), t.elapsed().as_secs_f64() * 1000.0);
        let mut hh = std::collections::hash_map::DefaultHasher::new();
        for (i, ty) in h.types.iter().enumerate() {
            format!("{:?} {} {:?} {:?} {:?}", ty.family, ty.path.display(), ty.decl, h.supers(i), h.subs(i)).hash(&mut hh);
        }
        lines.push_str(&format!("hiérarchie {:016x}\n", hh.finish()));
        // Les marques d'héritage de chaque fichier (sa structure lue dans l'index).
        let t = std::time::Instant::now();
        for (p, l, f) in &all {
            let Some(family) = crate::hierarchy::Family::of(*l) else { continue };
            let items: Vec<crate::hierarchy::Item> = f
                .symbols
                .iter()
                .filter(|s| matches!(s.kind, SymbolKind::Class | SymbolKind::Method))
                .map(|s| crate::hierarchy::Item { is_class: s.kind == SymbolKind::Class, name: &s.name, line: s.line, container: s.container.as_deref() })
                .collect();
            let marks = h.marks(family, Some(p.as_path()), &items);
            lines.push_str(&format!("marques {} {} {:016x}\n", p.display(), marks.len(), hash(format!("{marks:?}").as_bytes())));
        }
        eprintln!("marques d'héritage : {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        // L'inférence à chaque point de chaque fichier (au plus 400 par fichier), avec la
        // hiérarchie de tout le dossier : ce que demandent la complétion et Ctrl-Maj-B.
        // TENET_NO_INFER : sans cette partie.
        if std::env::var_os("TENET_NO_INFER").is_none() {
            let t = std::time::Instant::now();
            let none = |_: &str| None;
            for (p, src) in &texts {
                let lang = Language::from_path(p);
                let Some(family) = crate::hierarchy::Family::of(lang) else { continue };
                let Some(s) = Syntax::new(lang, &Rope::from_str(src)) else { continue };
                let Some(tree) = s.tree() else { continue };
                let types = crate::hierarchy::ProjectTypes { h: &h, family, fn_ret: &none };
                let found: Vec<(usize, Option<String>, Option<crate::typeinfer::Sym>)> = src
                    .match_indices(['.', '>'])
                    .take(400)
                    .map(|(i, _)| {
                        let inf = crate::typeinfer::Infer::new(lang, src.as_bytes(), &types);
                        (i, inf.type_at(tree.root_node(), i), inf.symbol_at(tree.root_node(), i))
                    })
                    .collect();
                lines.push_str(&format!("inférence {} {:016x}\n", p.display(), hash(format!("{found:?}").as_bytes())));
            }
            eprintln!("inférence : {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        }
        std::fs::write(out, lines).unwrap();
    }
}

/// Banc : le coût de chaque analyse d'un fichier, seule, sur les arbres déjà faits de tous les
/// fichiers d'un dossier (TENET_EXT : une extension), en temps de processeur du fil, médiane de
/// TENET_ROUNDS passes (5 par défaut).
///
///   TENET_DIR=<dossier> TENET_EXT=py cargo test --profile fast -p tenet-core --lib passes_bench -- --ignored --nocapture
#[cfg(test)]
mod passes_bench {
    use super::*;

    fn thread_ms() -> f64 {
        let mut t = libc_timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: clock_gettime écrit dans la structure, sur la pile.
        unsafe { clock_gettime(3, &mut t) };
        t.tv_sec as f64 * 1000.0 + t.tv_nsec as f64 / 1e6
    }

    #[repr(C)]
    struct libc_timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }

    unsafe extern "C" {
        fn clock_gettime(clk: i32, tp: *mut libc_timespec) -> i32;
        fn syscall(n: i64, ...) -> i64;
        fn read(fd: i32, buf: *mut std::ffi::c_void, n: usize) -> isize;
    }

    /// Les instructions exécutées par le fil (espace utilisateur), d'après les compteurs du
    /// processeur (comme `Instructions` du banc de tenet-app) : stables sur une machine chargée.
    pub(super) struct Instructions(Vec<i32>);

    impl Instructions {
        pub(super) fn open() -> Self {
            let pmus: Vec<u64> = ["cpu", "cpu_core", "cpu_atom"].iter().filter_map(|d| std::fs::read_to_string(format!("/sys/bus/event_source/devices/{d}/type")).ok()?.trim().parse().ok()).collect();
            Instructions(
                pmus.into_iter()
                    .filter_map(|pmu| {
                        let mut attr = [0u8; 128];
                        attr[4..8].copy_from_slice(&128u32.to_ne_bytes());
                        attr[8..16].copy_from_slice(&((pmu << 32) | 1).to_ne_bytes());
                        attr[40..48].copy_from_slice(&((1u64 << 5) | (1u64 << 6)).to_ne_bytes());
                        // SAFETY: perf_event_open (298 sur x86-64) lit la structure, sur la pile.
                        let fd = unsafe { syscall(298, attr.as_ptr(), 0i32, -1i32, -1i32, 0u64) } as i32;
                        (fd >= 0).then_some(fd)
                    })
                    .collect(),
            )
        }

        /// En millions.
        pub(super) fn now(&self) -> f64 {
            self.0
                .iter()
                .map(|fd| {
                    let mut v = 0u64;
                    // SAFETY: huit octets lus dans `v`.
                    unsafe { read(*fd, &mut v as *mut u64 as *mut std::ffi::c_void, 8) };
                    v
                })
                .sum::<u64>() as f64
                / 1e6
        }
    }

    #[test]
    #[ignore]
    fn passes_bench() {
        let Some(dir) = std::env::var_os("TENET_DIR") else { return };
        let ext = std::env::var("TENET_EXT").unwrap_or_else(|_| "py".into());
        let rounds: usize = std::env::var("TENET_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(5);
        let mut files = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(dir)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|e| *e == *ext) {
                    files.push(p);
                }
            }
        }
        files.sort();
        let parsed: Vec<(Language, String, Rope, Syntax)> = files
            .iter()
            .filter_map(|p| {
                let src = std::fs::read_to_string(p).ok().filter(|s| s.len() <= 3 << 20)?;
                let lang = Language::from_path(p);
                let rope = Rope::from_str(&src);
                let s = Syntax::new(lang, &rope)?;
                Some((lang, src, rope, s))
            })
            .collect();
        let bytes: usize = parsed.iter().map(|p| p.1.len()).sum();
        println!("{} fichiers .{ext}, {} Ko", parsed.len(), bytes >> 10);
        let instr = Instructions::open();
        let measure = |what: &str, f: &dyn Fn(&(Language, String, Rope, Syntax)) -> usize| {
            let (mut v, mut m) = (Vec::new(), Vec::new());
            let mut n = 0;
            for _ in 0..rounds {
                let (t, i) = (thread_ms(), instr.now());
                n = parsed.iter().map(f).sum::<usize>();
                v.push(thread_ms() - t);
                m.push(instr.now() - i);
            }
            v.sort_by(f64::total_cmp);
            m.sort_by(f64::total_cmp);
            println!("{:>9.1} ms {:>8.0} M instr.  {what} ({n})", v[v.len() / 2], m[m.len() / 2]);
        };
        measure("arbre (Rope + Syntax::new)", &|(l, s, _, _)| Syntax::new(*l, &Rope::from_str(s)).map_or(0, |_| 1));
        measure("structure (outline)", &|(_, _, r, s)| outline(s, r).len());
        measure("signatures", &|(l, _, r, s)| crate::signature::signatures(s, r, *l).len());
        measure("types (type_decls)", &|(l, src, _, s)| crate::hierarchy::type_decls(*l, s.tree().unwrap().root_node(), src.as_bytes()).len());
        measure("références (octets)", &|(_, src, _, _)| references(src).len());
        measure("index_text", &|(l, src, _, _)| index_text(*l, src).symbols.len());
        let none = |_: &str| None;
        let decls: Vec<(std::path::PathBuf, crate::hierarchy::Family, Vec<crate::hierarchy::TypeDecl>)> = parsed
            .iter()
            .enumerate()
            .filter_map(|(i, (l, src, _, s))| Some((std::path::PathBuf::from(i.to_string()), crate::hierarchy::Family::of(*l)?, crate::hierarchy::type_decls(*l, s.tree()?.root_node(), src.as_bytes()))))
            .collect();
        let h = crate::hierarchy::Hierarchy::build(decls.iter().map(|(p, f, d)| (p.as_path(), *f, d.as_slice())));
        let t = thread_ms();
        let _ = crate::hierarchy::Hierarchy::build(decls.iter().map(|(p, f, d)| (p.as_path(), *f, d.as_slice())));
        println!("{:>9.1} ms  hiérarchie (build, une fois)", thread_ms() - t);
        let symbols: Vec<Vec<Symbol>> = parsed.iter().map(|(l, src, _, _)| index_text(*l, src).symbols).collect();
        let at = |p: &(Language, String, Rope, Syntax)| parsed.iter().position(|q| std::ptr::eq(q, p)).unwrap();
        measure("marques d'héritage (marks)", &|p| {
            let i = at(p);
            let Some(family) = crate::hierarchy::Family::of(p.0) else { return 0 };
            let items: Vec<crate::hierarchy::Item> = symbols[i]
                .iter()
                .filter(|s| matches!(s.kind, SymbolKind::Class | SymbolKind::Method))
                .map(|s| crate::hierarchy::Item { is_class: s.kind == SymbolKind::Class, name: &s.name, line: s.line, container: s.container.as_deref() })
                .collect();
            h.marks(family, Some(std::path::Path::new(&i.to_string())), &items).len()
        });
        measure("imports (optimize, analyse comprise)", &|(l, src, _, _)| crate::imports::optimize(*l, src, true).map_or(0, |e| e.len()));
        // L'inférence à chaque point d'un fichier (au plus 400 par fichier) : ce que demandent la
        // complétion après `.` / `->` et Ctrl-Maj-B, un nouvel `Infer` à chaque fois.
        measure("inférence (type_at à chaque point)", &|(l, src, _, s)| {
            let Some(family) = crate::hierarchy::Family::of(*l) else { return 0 };
            let types = crate::hierarchy::ProjectTypes { h: &h, family, fn_ret: &none };
            let root = s.tree().unwrap().root_node();
            src.match_indices(['.', '>']).take(400).filter(|(i, _)| crate::typeinfer::Infer::new(*l, src.as_bytes(), &types).type_at(root, *i).is_some()).count()
        });
        measure("relevé des références (file_refs)", &|(l, src, _, s)| {
            let Some(family) = crate::hierarchy::Family::of(*l) else { return 0 };
            let types = crate::hierarchy::ProjectTypes { h: &h, family, fn_ret: &none };
            crate::usages::file_refs(*l, s.tree().unwrap().root_node(), src.as_bytes(), &types).sites.len()
        });
    }
}
