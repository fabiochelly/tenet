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
        (None, _) => (crate::signature::signatures(&syntax, &rope, lang), Default::default()),
    };
    lap(&mut clock, 3);
    let types = match (syntax.tree(), &flat) {
        (_, Some(flat)) => crate::hierarchy::type_decls_flat_with(flat, text.as_bytes(), Some(&rets)),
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
