//! Syntaxe par Tree-sitter : l'arbre est mis à jour à chaque modification (analyse incrémentale),
//! et la coloration ne porte que sur les lignes demandées (celles qui sont à l'écran).

use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

use ropey::Rope;
use tree_sitter::{InputEdit, Node, Parser, Point, Query, QueryCursor, StreamingIterator, TextProvider, Tree};

use crate::language::Language;

/// Catégories de coloration, indépendantes du thème.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Highlight {
    Comment = 1,
    Keyword,
    Modifier,
    String,
    Escape,
    Number,
    Constant,
    ConstantBuiltin,
    Variable,
    VariableBuiltin,
    Parameter,
    Property,
    Function,
    FunctionBuiltin,
    Method,
    Type,
    TypeBuiltin,
    /// Conversion de type : `(int)`, `(string)`.
    TypeCast,
    Namespace,
    Operator,
    Punctuation,
    Bracket,
    Tag,
    Attribute,
    Decorator,
    /// Variable PHP, `$` compris.
    PhpVariable,
    /// `<?php`, `?>`.
    PhpTag,
    /// HTML : nom d'attribut (`class`, `href`).
    HtmlAttribute,
    /// HTML : valeur d'attribut.
    HtmlValue,
    /// HTML : `<`, `>`, `</`, `/>`.
    HtmlDelimiter,
    /// Mot-clé SQL dans une chaîne qui contient une requête.
    SqlKeyword,
    /// Le reste d'une telle chaîne : noms de tables, de colonnes, alias.
    SqlString,
    SqlFunction,
    SqlType,
    /// Chaîne littérale dans la requête ('actif').
    SqlLiteral,
    SqlNumber,
    /// Nom entre accents graves.
    SqlQuoted,
    /// Paramètre : `?`, `:nom`, `@variable`.
    SqlParam,
    SqlComment,
    SqlPunct,
    /// Parenthèse, crochet ou accolade colorés selon leur profondeur (rainbow brackets) : 1er,
    /// 2e, 3e et 4e niveau, puis le cycle reprend.
    Bracket1,
    Bracket2,
    Bracket3,
    Bracket4,
}

impl Highlight {
    /// Une partie d'une requête SQL écrite dans une chaîne.
    pub fn is_sql(self) -> bool {
        (Highlight::SqlKeyword as u8..=Highlight::SqlPunct as u8).contains(&(self as u8))
    }
}

impl Highlight {
    const ALL: [Highlight; 44] = [
        Self::Comment,
        Self::Keyword,
        Self::Modifier,
        Self::String,
        Self::Escape,
        Self::Number,
        Self::Constant,
        Self::ConstantBuiltin,
        Self::Variable,
        Self::VariableBuiltin,
        Self::Parameter,
        Self::Property,
        Self::Function,
        Self::FunctionBuiltin,
        Self::Method,
        Self::Type,
        Self::TypeBuiltin,
        Self::TypeCast,
        Self::Namespace,
        Self::Operator,
        Self::Punctuation,
        Self::Bracket,
        Self::Tag,
        Self::Attribute,
        Self::Decorator,
        Self::PhpVariable,
        Self::PhpTag,
        Self::HtmlAttribute,
        Self::HtmlValue,
        Self::HtmlDelimiter,
        Self::SqlKeyword,
        Self::SqlString,
        Self::SqlFunction,
        Self::SqlType,
        Self::SqlLiteral,
        Self::SqlNumber,
        Self::SqlQuoted,
        Self::SqlParam,
        Self::SqlComment,
        Self::SqlPunct,
        Self::Bracket1,
        Self::Bracket2,
        Self::Bracket3,
        Self::Bracket4,
    ];

    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        Self::ALL.get((v as usize).wrapping_sub(1)).copied()
    }

    /// Nom de capture Tree-sitter → catégorie (le préfixe le plus long l'emporte).
    fn from_capture(name: &str) -> Option<Self> {
        const TABLE: &[(&str, Highlight)] = &[
            ("comment", Highlight::Comment),
            ("html.attribute", Highlight::HtmlAttribute),
            ("html.value", Highlight::HtmlValue),
            ("html.delimiter", Highlight::HtmlDelimiter),
            ("variable.php", Highlight::PhpVariable),
            ("tag.php", Highlight::PhpTag),
            ("keyword.modifier", Highlight::Modifier),
            ("keyword", Highlight::Keyword),
            ("conditional", Highlight::Keyword),
            ("repeat", Highlight::Keyword),
            ("include", Highlight::Keyword),
            ("exception", Highlight::Keyword),
            ("string.escape", Highlight::Escape),
            ("escape", Highlight::Escape),
            ("string", Highlight::String),
            ("character", Highlight::String),
            ("number", Highlight::Number),
            ("float", Highlight::Number),
            ("boolean", Highlight::ConstantBuiltin),
            ("constant.builtin", Highlight::ConstantBuiltin),
            ("constant", Highlight::Constant),
            ("variable.builtin", Highlight::VariableBuiltin),
            ("variable.parameter", Highlight::Parameter),
            ("parameter", Highlight::Parameter),
            ("variable.member", Highlight::Property),
            ("variable", Highlight::Variable),
            ("property", Highlight::Property),
            ("field", Highlight::Property),
            ("function.builtin", Highlight::FunctionBuiltin),
            ("function.method", Highlight::Method),
            ("method", Highlight::Method),
            ("function.macro", Highlight::Decorator),
            ("function", Highlight::Function),
            ("constructor", Highlight::Type),
            ("type.cast", Highlight::TypeCast),
            ("type.builtin", Highlight::TypeBuiltin),
            ("type", Highlight::Type),
            ("namespace", Highlight::Namespace),
            ("module", Highlight::Namespace),
            ("operator", Highlight::Operator),
            ("punctuation.special", Highlight::Operator),
            ("punctuation.bracket", Highlight::Bracket),
            ("punctuation", Highlight::Punctuation),
            ("tag.attribute", Highlight::Attribute),
            ("tag", Highlight::Tag),
            ("attribute", Highlight::Attribute),
            ("label", Highlight::Constant),
            ("embedded", Highlight::Variable),
        ];
        let mut best: Option<(usize, Highlight)> = None;
        for &(prefix, hl) in TABLE {
            let matches = name == prefix || name.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.'));
            if matches && best.is_none_or(|(len, _)| prefix.len() > len) {
                best = Some((prefix.len(), hl));
            }
        }
        best.map(|(_, hl)| hl)
    }
}

/// Grammaire, requête de coloration et requête de structure d'un langage, compilées une fois.
pub(crate) struct LangConfig {
    pub highlights: Query,
    pub(crate) capture_map: Vec<Option<Highlight>>,
    pub outline: Option<Query>,
    /// La grammaire et le texte de la requête de coloration, pour en tirer [`Self::strings`].
    language: tree_sitter::Language,
    highlight_source: String,
    /// La requête de coloration réduite à ses chaînes (voir `sql_strings_in`), compilée à la
    /// première recherche de SQL.
    strings: OnceLock<Option<Query>>,
}

impl LangConfig {
    /// La requête de coloration où seules restent les captures de chaînes (`Highlight::String`)
    /// et les motifs qui en ont : mêmes motifs, mêmes numéros de capture, mêmes chaînes trouvées
    /// dans le même ordre, sans évaluer tout le reste de la coloration sur tout le fichier.
    fn strings(&self) -> Option<&Query> {
        self.strings
            .get_or_init(|| {
                let mut q = Query::new(&self.language, &self.highlight_source).ok()?;
                if q.capture_names().len() != self.capture_map.len() {
                    return None;
                }
                let string = |i: usize| self.capture_map[i] == Some(Highlight::String);
                for p in 0..q.pattern_count() {
                    let has = q.capture_quantifiers(p).iter().enumerate().any(|(i, c)| string(i) && *c != tree_sitter::CaptureQuantifier::Zero);
                    if !has {
                        q.disable_pattern(p);
                    }
                }
                let others: Vec<String> = q.capture_names().iter().enumerate().filter(|(i, _)| !string(*i)).map(|(_, n)| n.to_string()).collect();
                for n in others {
                    q.disable_capture(&n);
                }
                Some(q)
            })
            .as_ref()
    }
}

const PHP_OUTLINE: &str = r#"
(class_declaration name: (name) @name) @class
(interface_declaration name: (name) @name) @class
(trait_declaration name: (name) @name) @class
(enum_declaration name: (name) @name) @class
(method_declaration name: (name) @name) @method
(function_definition name: (name) @name) @function
"#;

const PYTHON_OUTLINE: &str = r#"
(class_definition name: (identifier) @name) @class
(function_definition name: (identifier) @name) @function
"#;

const JS_OUTLINE: &str = r#"
(class_declaration name: (identifier) @name) @class
(method_definition name: (property_identifier) @name) @method
(function_declaration name: (identifier) @name) @function
(generator_function_declaration name: (identifier) @name) @function
"#;

/// Complète la requête de PHP : `$this`, les paramètres, les propriétés déclarées.
const PHP_EXTRA: &str = r#"
((variable_name) @variable.builtin (#eq? @variable.builtin "$this"))
(simple_parameter name: (variable_name) @variable.parameter)
(property_element (variable_name) @property)
"#;

/// La requête de PHP, retouchée : une variable est d'une seule couleur, `$` et `$this` compris ;
/// les balises `<?php` ont leur propre catégorie.
fn php_highlights() -> String {
    let q = tree_sitter_php::HIGHLIGHTS_QUERY
        .replace("(variable_name) @variable\n", "(variable_name) @variable.php\n")
        .replace("\"$\" @operator", "")
        .replace("((name) @variable.builtin\n (#eq? @variable.builtin \"this\"))", "")
        .replace("  (php_end_tag)\n] @tag", "  (php_end_tag)\n] @tag.php")
        .replace("(cast_type) @type.builtin", "(cast_type) @type.cast");
    debug_assert!(q.contains("@variable.php") && q.contains("@tag.php") && q.contains("@type.cast"), "requête PHP inattendue");
    q
}

/// La requête de HTML, avec ses propres catégories pour les attributs, leurs valeurs et les
/// chevrons (que chaque thème peut distinguer), et les entités (`&amp;`).
fn html_highlights() -> String {
    let q = tree_sitter_html::HIGHLIGHTS_QUERY
        .replace("(attribute_name) @attribute", "(attribute_name) @html.attribute")
        .replace("(attribute_value) @string", "(attribute_value) @html.value\n(quoted_attribute_value \"\\\"\" @html.value)\n(quoted_attribute_value \"'\" @html.value)")
        .replace("] @punctuation.bracket", "] @html.delimiter");
    format!("{q}\n(entity) @constant\n\"=\" @html.delimiter\n")
}

/// Une chaîne qui commence par une requête SQL (voir aussi `prose`).
fn sql_start() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        // Le verbe doit être suivi d'un espace (un mot seul, « 'update' », n'est pas une requête) ;
        // UPDATE doit contenir un SET, sauf en morceau de requête concaténée (« "UPDATE " . $t »).
        // WITH, CREATE, ALTER, DROP et EXPLAIN sont aussi des mots de tous les jours (« With
        // duplicates », « Create an instance… », « Drop files here ») : il leur faut la suite
        // que la grammaire exige (`WITH nom AS (`, `CREATE TABLE`, `EXPLAIN SELECT`…).
        const OBJECTS: &str = "TABLE|TEMPORARY|TEMP|VIEW|MATERIALIZED|INDEX|UNIQUE|FULLTEXT|SPATIAL|DATABASE|SCHEMA|TRIGGER|FUNCTION|PROCEDURE|SEQUENCE|TYPE|EXTENSION|USER|ROLE|EVENT|DOMAIN|OR\\s+REPLACE|IF\\s+(?:NOT\\s+)?EXISTS|DEFINER|ALGORITHM|SQL\\s+SECURITY|GLOBAL|LOCAL|UNLOGGED|VIRTUAL|POLICY|RULE|SERVER|TABLESPACE|COLLATION|AGGREGATE|PUBLICATION|SUBSCRIPTION|ONLINE|IGNORE|COLUMN|CONSTRAINT";
        regex::Regex::new(&format!(
            r#"(?i)^[\s'"`]*(?:<<<\s*['"]?\w+['"]?\s*)?(?P<verb>(?:SELECT|INSERT\s+INTO|DELETE\s+FROM|REPLACE\s+INTO|TRUNCATE|SHOW)\s|WITH\s+(?:RECURSIVE\s+)?\S+\s*(?:\([^)]*\)\s*)?AS\s*(?:(?:NOT\s+)?MATERIALIZED\s*)?\(|(?:CREATE|ALTER|DROP)\s+(?:{OBJECTS})\b|EXPLAIN\s+(?:SELECT|WITH|INSERT|UPDATE|DELETE|REPLACE|ANALYZE|FORMAT|EXTENDED|PARTITIONS|VERBOSE|QUERY|\()|UPDATE\s(?:\s*['"`]?\s*$|[\s\S]*\bSET\b))"#
        ))
        .unwrap()
    })
}

/// Une phrase qui commence comme une requête (« Select the file to import », « Delete from
/// schedule ») : verbe écrit comme un mot de phrase (majuscule puis minuscules) et rien
/// d'autre que des mots et une ponctuation de phrase, aucun signe du SQL (`*`, `(`, `=`, `,`,
/// `?`, guillemets inverses…). Une requête écrite ainsi (« Select id from t ») n'est pas lue.
///
/// Un SELECT dont la liste commence par trois mots nus (« Select result of rules… »), ou en
/// aligne trois sans FROM (« Select records that has ids (id => value) »), ou « SELECT … »
/// est aussi une phrase : dans une requête, les expressions sont séparées par des virgules
/// ou des opérateurs.
fn prose(text: &str) -> bool {
    let Some(v) = sql_start().captures(text).and_then(|c| c.name("verb")) else { return false };
    let word: &str = v.as_str().split(|c: char| !c.is_alphabetic()).next().unwrap_or("");
    if word.eq_ignore_ascii_case("SELECT") {
        static FROM: OnceLock<regex::Regex> = OnceLock::new();
        let (_, cb) = string_content(text);
        let list = text[v.start() + word.len()..cb.max(v.start() + word.len())].trim_start();
        if list.starts_with('…') || list.starts_with("...") {
            return true;
        }
        const KEYWORDS: &[&str] = &["FROM", "AS", "IS", "NOT", "NULL", "AND", "OR", "XOR", "DISTINCT", "ALL", "CASE", "WHEN", "THEN", "ELSE", "END", "IN", "LIKE", "BETWEEN", "TRUE", "FALSE", "UNKNOWN", "DIV", "MOD", "REGEXP", "COLLATE", "BINARY", "INTERVAL", "EXISTS"];
        let bare = |w: &str| w.chars().all(char::is_alphabetic) && !KEYWORDS.iter().any(|k| w.eq_ignore_ascii_case(k));
        // Trois mots nus en tête de liste ; sans FROM, n'importe où.
        if list.split_whitespace().take(3).filter(|w| bare(w)).count() == 3 {
            return true;
        }
        if !FROM.get_or_init(|| regex::Regex::new(r"(?i)\bFROM\b").unwrap()).is_match(list) {
            let mut run = 0;
            for w in list.split_whitespace() {
                run = if bare(w) { run + 1 } else { 0 };
                if run >= 3 {
                    return true;
                }
            }
        }
    }
    let mut chars = word.chars();
    if !chars.next().is_some_and(char::is_uppercase) || !chars.all(char::is_lowercase) {
        return false;
    }
    let (_, cb) = string_content(text);
    let rest = &text[v.start()..cb.max(v.start())];
    !rest.contains(|c: char| matches!(c, '*' | '(' | ')' | '=' | '<' | '>' | '?' | ',' | ';' | '@' | '`' | '%' | '$' | '{' | '}' | '[' | ']' | '|' | '+' | '#' | '\\'))
}

/// Une chaîne (texte complet, guillemets compris) qui contient une requête SQL.
fn looks_like_sql(text: &str) -> bool {
    sql_start().is_match(text) && !prose(text)
}

/// Un morceau de requête fait pour être complété (`'INSERT INTO t (a, b) VALUES '`,
/// `'… WHERE'`, `'ALTER TABLE'`) : il finit sur un mot ou un signe qui appelle une suite.
fn dangling(content: &str) -> bool {
    let t = content.trim_end();
    if t.ends_with(['(', ',', '=', '<', '>', '+', '-', '.']) {
        return true;
    }
    // `INSERT INTO t (a, b)` : les colonnes seules, les valeurs viennent ensuite.
    let head = t.trim_start().get(..7).unwrap_or("");
    if t.ends_with(')') && (head.eq_ignore_ascii_case("INSERT ") || head.eq_ignore_ascii_case("REPLACE")) {
        static ROWS: OnceLock<regex::Regex> = OnceLock::new();
        if !ROWS.get_or_init(|| regex::Regex::new(r"(?i)\b(?:VALUES?|SELECT|SET)\b").unwrap()).is_match(t) {
            return true;
        }
    }
    let last = t.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
    const OPEN: &[&str] = &[
        "SELECT", "SHOW", "INTO", "FROM", "TABLE", "INDEX", "VIEW", "WHERE", "SET", "VALUES", "AND", "OR", "JOIN", "ON", "BY", "IN", "NOT", "LIKE",
        "HAVING", "LIMIT", "OFFSET", "UNION", "ALL", "DISTINCT", "AS", "CASE", "WHEN", "THEN", "ELSE", "BETWEEN", "IS", "EXISTS", "USING", "WITH", "EXPLAIN", "TRUNCATE", "CREATE", "ALTER",
        "DROP", "ADD", "MODIFY", "CHANGE", "RENAME", "TO",
    ];
    // Un verbe seul (`'UPDATE '`) attend aussi sa suite ; `FOR UPDATE` finit une requête.
    t.len() == last.len() || OPEN.iter().any(|k| last.eq_ignore_ascii_case(k))
}

/// Les nœuds qui contiennent l'octet `byte`, de la racine au plus profond, par une descente du
/// curseur : itératif, sans `Node::parent` (récursif dans Tree-sitter, il dépasse la pile au fond
/// d'une imbrication de milliers de niveaux et coûte la profondeur à chaque appel).
pub fn path_at(root: Node<'_>, byte: usize) -> Vec<Node<'_>> {
    let mut path = vec![root];
    let mut cursor = root.walk();
    while cursor.goto_first_child_for_byte(byte).is_some() {
        let n = cursor.node();
        if n.start_byte() > byte {
            break;
        }
        path.push(n);
    }
    path
}

/// `node` et ses ancêtres jusqu'à `root` compris, du plus proche au plus lointain, en un
/// seul passage depuis la racine. `Node::parent` repart de la racine à chaque appel : remonter
/// ainsi un arbre profond de milliers de niveaux coûterait un temps quadratique.
pub fn ancestors<'t>(root: Node<'t>, node: Node<'t>) -> Vec<Node<'t>> {
    let mut path = vec![root];
    let mut n = root;
    while n != node {
        match n.child_with_descendant(node) {
            Some(c) => {
                path.push(c);
                n = c;
            }
            None => break,
        }
    }
    path.reverse();
    path
}

/// Le contenu d'une chaîne, sans ses guillemets ni son préfixe (f"", b'', r"""…""") ;
/// pour un heredoc, les lignes entre `<<<NOM` et `NOM`. Positions en octets dans `text`.
pub fn string_content(text: &str) -> (usize, usize) {
    let b = text.as_bytes();
    if text.starts_with("<<<") {
        let s = text.find('\n').map_or(text.len(), |i| i + 1);
        let e = text.rfind('\n').filter(|&e| e >= s).unwrap_or(text.len());
        return (s, e);
    }
    let mut s = b.iter().take_while(|c| c.is_ascii_alphabetic()).count();
    // Chaîne brute de Rust : r#"…"#.
    let hashes = b[s..].iter().take_while(|&&c| c == b'#').count();
    s += hashes;
    let Some(&q) = b.get(s).filter(|q| matches!(q, b'"' | b'\'' | b'`')) else { return (0, text.len()) };
    let n = if b.len() >= s + 6 && b[s..s + 3] == [q, q, q] { 3 } else { 1 };
    s += n;
    let tail = n + hashes;
    let closed = b.len() >= s + tail && b[b.len() - tail..b.len() - hashes].iter().all(|&c| c == q) && b[b.len() - hashes..].iter().all(|&c| c == b'#');
    let e = if closed { b.len() - tail } else { b.len() };
    (s, e.max(s))
}

/// Une requête SQL écrite dans une chaîne du code.
#[derive(Clone, Debug)]
pub struct SqlString {
    /// Le contenu de la chaîne, sans guillemets (octets).
    pub content: Range<usize>,
    /// Les zones interpolées (`$x`, `{$x}`, `${x}`) : à masquer avant analyse.
    pub holes: Vec<Range<usize>>,
    /// Les séquences d'échappement du langage hôte (`\'`, `\n`, `\\`…) : à lire comme le
    /// caractère qu'elles donnent avant analyse.
    pub escapes: Vec<Range<usize>>,
    /// Une partie seulement de la requête (interpolée, concaténée, modèle sprintf).
    pub partial: bool,
}

/// Une chaîne (texte complet, guillemets compris) qui contient une requête SQL.
pub fn is_sql_string(text: &str) -> bool {
    looks_like_sql(text)
}

/// La catégorie de couleur d'un jeton SQL (None : espace).
fn sql_highlight(kind: tenet_sql::sql::lexer::Kind) -> Option<Highlight> {
    use tenet_sql::sql::lexer::Kind;
    Some(match kind {
        Kind::Space => return None,
        Kind::Comment => Highlight::SqlComment,
        Kind::String => Highlight::SqlLiteral,
        Kind::QuotedIdent => Highlight::SqlQuoted,
        Kind::Number => Highlight::SqlNumber,
        Kind::Keyword => Highlight::SqlKeyword,
        Kind::Type => Highlight::SqlType,
        Kind::Function => Highlight::SqlFunction,
        Kind::Ident => Highlight::SqlString,
        Kind::Variable | Kind::Placeholder => Highlight::SqlParam,
        Kind::Operator | Kind::Punct => Highlight::SqlPunct,
    })
}

const TS_OUTLINE: &str = r#"
(class_declaration name: (type_identifier) @name) @class
(interface_declaration name: (type_identifier) @name) @class
(method_definition name: (property_identifier) @name) @method
(function_declaration name: (identifier) @name) @function
"#;

const RUST_OUTLINE: &str = r#"
(struct_item name: (type_identifier) @name) @class
(enum_item name: (type_identifier) @name) @class
(trait_item name: (type_identifier) @name) @class
(impl_item type: (type_identifier) @name) @class
(impl_item type: (generic_type type: (type_identifier) @name)) @class
(mod_item name: (identifier) @name) @class
(function_item name: (identifier) @name) @function
"#;

/// Compile la grammaire d'un langage ; une requête que la version de Tree-sitter refuse rend
/// le fichier sans couleurs plutôt que de faire tomber l'éditeur.
fn try_build(language: tree_sitter::Language, highlights: &str, outline: &str) -> Option<LangConfig> {
    let hq = match Query::new(&language, highlights) {
        Ok(q) => q,
        Err(e) => {
            eprintln!("tenet : requête de coloration refusée ({e})");
            return None;
        }
    };
    let capture_map = hq.capture_names().iter().map(|n| Highlight::from_capture(n)).collect();
    let outline = (!outline.is_empty()).then(|| Query::new(&language, outline).ok()).flatten();
    Some(LangConfig { highlights: hq, capture_map, outline, language, highlight_source: highlights.to_string(), strings: OnceLock::new() })
}

/// Compile d'avance la grammaire et les requêtes d'un langage (plus de 100 ms pour PHP), par
/// exemple sur un autre fil au démarrage.
pub fn warm(lang: Language) {
    config(lang);
}

/// Compile d'avance les expressions qui reconnaissent une requête SQL ou du HTML au début
/// d'une chaîne (une dizaine de ms chacune, insensibles à la casse en Unicode), sur un autre
/// fil au démarrage : la première coloration d'un fichier qui a des chaînes les compilait, et
/// la première ouverture d'un fichier PHP figeait l'image d'une vingtaine de ms.
pub fn warm_strings() {
    let _ = sql_start();
    crate::inject::warm();
}

type ConfigCell = &'static OnceLock<Option<&'static LangConfig>>;

fn config_cell(lang: Language) -> ConfigCell {
    use std::collections::HashMap as Map;
    use std::sync::Mutex;
    static CACHE: OnceLock<Mutex<Map<Language, ConfigCell>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Map::new()));
    // Une cellule par langage : une seule compilation, même demandée par plusieurs fils à la
    // fois (les autres attendent), sans bloquer les autres langages.
    *cache.lock().unwrap().entry(lang).or_insert_with(|| Box::leak(Box::new(OnceLock::new())))
}

pub(crate) fn config(lang: Language) -> Option<&'static LangConfig> {
    *config_cell(lang).get_or_init(|| build_config(lang))
}

/// La grammaire seule, sans compiler les requêtes : de quoi analyser un texte tout de suite.
fn grammar(lang: Language) -> Option<tree_sitter::Language> {
    Some(match lang {
        Language::Php => tree_sitter_php::LANGUAGE_PHP.into(),
        Language::Python => tree_sitter_python::LANGUAGE.into(),
        Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Language::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Language::Css => tree_sitter_css::LANGUAGE.into(),
        Language::Html => tree_sitter_html::LANGUAGE.into(),
        Language::Rust => tree_sitter_rust::LANGUAGE.into(),
        Language::Bash => tree_sitter_bash::LANGUAGE.into(),
        Language::Json => tree_sitter_json::LANGUAGE.into(),
        Language::Yaml => tree_sitter_yaml::LANGUAGE.into(),
        Language::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
        Language::Sql => tree_sitter_sequel::LANGUAGE.into(),
        Language::Xml => tree_sitter_xml::LANGUAGE_XML.into(),
        Language::Ini => tree_sitter_ini::LANGUAGE.into(),
        Language::Properties => tree_sitter_properties::LANGUAGE.into(),
        Language::Nginx => tree_sitter_nginx::LANGUAGE.into(),
        Language::Pascal => tree_sitter_pascal::LANGUAGE.into(),
        Language::Lua => tree_sitter_lua::LANGUAGE.into(),
        Language::Dockerfile | Language::Conf | Language::Markdown | Language::Http | Language::Crontab | Language::Plain => return None,
    })
}

fn build_config(lang: Language) -> Option<&'static LangConfig> {
    let js_ts = |ts: &str| format!("{}\n{}", tree_sitter_javascript::HIGHLIGHT_QUERY, ts);
    let built = match lang {
        Language::Php => try_build(tree_sitter_php::LANGUAGE_PHP.into(), &format!("{}\n{}", php_highlights(), PHP_EXTRA), PHP_OUTLINE),
        Language::Python => try_build(tree_sitter_python::LANGUAGE.into(), tree_sitter_python::HIGHLIGHTS_QUERY, PYTHON_OUTLINE),
        Language::JavaScript => try_build(tree_sitter_javascript::LANGUAGE.into(), tree_sitter_javascript::HIGHLIGHT_QUERY, JS_OUTLINE),
        Language::TypeScript => try_build(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), &js_ts(tree_sitter_typescript::HIGHLIGHTS_QUERY), TS_OUTLINE)
            .or_else(|| try_build(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), tree_sitter_typescript::HIGHLIGHTS_QUERY, TS_OUTLINE)),
        Language::Tsx => try_build(tree_sitter_typescript::LANGUAGE_TSX.into(), &js_ts(tree_sitter_typescript::HIGHLIGHTS_QUERY), TS_OUTLINE)
            .or_else(|| try_build(tree_sitter_typescript::LANGUAGE_TSX.into(), tree_sitter_typescript::HIGHLIGHTS_QUERY, TS_OUTLINE)),
        Language::Css => try_build(tree_sitter_css::LANGUAGE.into(), tree_sitter_css::HIGHLIGHTS_QUERY, ""),
        Language::Html => try_build(tree_sitter_html::LANGUAGE.into(), &html_highlights(), "")
            .or_else(|| try_build(tree_sitter_html::LANGUAGE.into(), tree_sitter_html::HIGHLIGHTS_QUERY, "")),
        Language::Rust => try_build(tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::HIGHLIGHTS_QUERY, RUST_OUTLINE),
        Language::Bash => try_build(tree_sitter_bash::LANGUAGE.into(), tree_sitter_bash::HIGHLIGHT_QUERY, ""),
        Language::Json => try_build(tree_sitter_json::LANGUAGE.into(), tree_sitter_json::HIGHLIGHTS_QUERY, ""),
        Language::Yaml => try_build(tree_sitter_yaml::LANGUAGE.into(), tree_sitter_yaml::HIGHLIGHTS_QUERY, ""),
        Language::Toml => try_build(tree_sitter_toml_ng::LANGUAGE.into(), tree_sitter_toml_ng::HIGHLIGHTS_QUERY, ""),
        Language::Sql => try_build(tree_sitter_sequel::LANGUAGE.into(), tree_sitter_sequel::HIGHLIGHTS_QUERY, ""),
        Language::Xml => try_build(tree_sitter_xml::LANGUAGE_XML.into(), tree_sitter_xml::XML_HIGHLIGHT_QUERY, ""),
        Language::Ini => try_build(tree_sitter_ini::LANGUAGE.into(), tree_sitter_ini::HIGHLIGHTS_QUERY, ""),
        Language::Properties => try_build(tree_sitter_properties::LANGUAGE.into(), tree_sitter_properties::HIGHLIGHTS_QUERY, ""),
        Language::Nginx => try_build(tree_sitter_nginx::LANGUAGE.into(), include_str!("../queries/nginx.scm"), ""),
        Language::Pascal => try_build(tree_sitter_pascal::LANGUAGE.into(), include_str!("../queries/pascal.scm"), ""),
        Language::Lua => try_build(tree_sitter_lua::LANGUAGE.into(), tree_sitter_lua::HIGHLIGHTS_QUERY, ""),
        Language::Dockerfile | Language::Conf | Language::Markdown | Language::Http | Language::Crontab | Language::Plain => None,
    };
    built.map(|c| &*Box::leak(Box::new(c)))
}

/// La grammaire Tree-sitter d'un langage.
pub fn ts_language(lang: Language) -> Option<tree_sitter::Language> {
    grammar(lang)
}

/// Fournit à Tree-sitter le texte d'un nœud, morceau par morceau, sans recopier le document.
pub(crate) struct RopeText<'a>(pub &'a Rope);

pub(crate) struct Chunks<'a>(ropey::iter::Chunks<'a>);

impl<'a> Iterator for Chunks<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(str::as_bytes)
    }
}

impl<'a> TextProvider<&'a [u8]> for RopeText<'a> {
    type I = Chunks<'a>;
    fn text(&mut self, node: Node) -> Self::I {
        let r = node.byte_range();
        let end = r.end.min(self.0.len_bytes());
        Chunks(self.0.byte_slice(r.start.min(end)..end).chunks())
    }
}

/// Temps au plus d'une requête de coloration d'une zone affichée (voir `paint`).
const PAINT_BUDGET: std::time::Duration = std::time::Duration::from_millis(100);

/// Les requêtes SQL des chaînes de l'arbre (voir `Syntax::sql_strings`).
pub(crate) fn sql_strings_in(config: &LangConfig, tree: &Tree, rope: &Rope) -> Vec<SqlString> {
    sql_strings_with(config, config.strings().unwrap_or(&config.highlights), tree, rope)
}

/// [`sql_strings_in`] avec cette requête : celle de coloration, ou sa réduction aux chaînes.
fn sql_strings_with(config: &LangConfig, query: &Query, tree: &Tree, rope: &Rope) -> Vec<SqlString> {
    let mut cursor = QueryCursor::new();
    let mut out: Vec<SqlString> = Vec::new();
    let mut last_end = 0;
    let mut captures = cursor.captures(query, tree.root_node(), RopeText(rope));
    while let Some((m, index)) = captures.next() {
        let cap = m.captures()[*index];
        let r = cap.node.byte_range();
        // Un morceau d'une chaîne déjà vue (le texte d'une chaîne interpolée) n'est pas une
        // chaîne à part : `"$n SELECT * …"` ne commence pas par une requête.
        if config.capture_map[cap.index as usize] != Some(Highlight::String) || r.len() >= 64 * 1024 || r.start < last_end {
            continue;
        }
        last_end = r.end;
        let text = rope.byte_slice(r.clone()).to_string();
        if !looks_like_sql(&text) {
            continue;
        }
        let (ca, cb) = string_content(&text);
        // Les enfants nommés qui ne sont pas du texte : interpolations.
        let mut holes = Vec::new();
        let mut escapes = Vec::new();
        let mut walk = cap.node.walk();
        let text_like = |k: &str| k.contains("content") || k.contains("fragment") || k == "string_value" || k.ends_with("_start") || k.ends_with("_end");
        let mut sort = |c: Node<'_>| {
            if c.kind().contains("escape") {
                escapes.push(c.byte_range());
            } else if !text_like(c.kind()) {
                holes.push(c.byte_range());
            }
        };
        for child in cap.node.named_children(&mut walk) {
            if child.kind().ends_with("_body") {
                let mut w2 = child.walk();
                for c in child.named_children(&mut w2) {
                    sort(c);
                }
            } else {
                sort(child);
            }
        }
        // Chaîne entre apostrophes sans nœuds d'échappement (PHP) : `\'` et `\\` y sont
        // pourtant des échappements. Une chaîne brute (r'…') les garde tels quels.
        if escapes.is_empty() && text.as_bytes().get(ca.wrapping_sub(1)) == Some(&b'\'') && ca == 1 {
            let b = &text.as_bytes()[ca..cb];
            let mut i = 0;
            while i + 1 < b.len() {
                if b[i] == b'\\' {
                    if matches!(b[i + 1], b'\'' | b'\\') {
                        escapes.push(r.start + ca + i..r.start + ca + i + 2);
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
        }
        // Requête incomplète : interpolée, concaténée (`"… WHERE " . $cond`, `$sql .= …`),
        // ou modèle de sprintf : ce qui manque est ailleurs.
        let parent = cap.node.parent().map_or("", |p| p.kind());
        let partial = !holes.is_empty()
            || parent.contains("binary")
            || parent.contains("augmented")
            || parent.contains("concatenated")
            || parent.contains("compound")
            || ["%s", "%d", "%1$"].iter().any(|m| text.contains(m))
            || dangling(&text[ca..cb]);
        out.push(SqlString { content: r.start + ca..r.start + cb, holes, escapes, partial });
    }
    out
}

/// Profondeur (en colonnes de structure de bloc) au-delà de laquelle le texte YAML n'est pas
/// analysé. Le scanner de tree-sitter-yaml 0.7 sérialise sa pile d'indentations (4 octets par
/// niveau) en ne vérifiant la taille du tampon (1 024 octets) qu'avant chaque niveau : dès 254
/// niveaux il déborde, et l'assertion `length <= 1024` de tree-sitter fait avorter le processus
/// entier (SIGABRT, impossible à rattraper). Chaque niveau de bloc commence à une colonne
/// strictement plus grande que le précédent, à la fin du préfixe d'indentation et d'indicateurs
/// (`- `, `? `, `: `) de sa ligne : borner ce préfixe borne la pile.
pub const YAML_MAX_BLOCK_COLUMN: usize = 200;

/// Le texte YAML ferait-il avorter le scanner (voir YAML_MAX_BLOCK_COLUMN) ?
pub fn yaml_too_deep(rope: &Rope) -> bool {
    yaml_too_deep_chunks(rope.chunks().map(str::as_bytes))
}

/// [`yaml_too_deep`] sur un texte d'un seul tenant.
pub fn yaml_text_too_deep(text: &str) -> bool {
    yaml_too_deep_chunks(std::iter::once(text.as_bytes()))
}

pub fn yaml_too_deep_chunks<'a>(chunks: impl Iterator<Item = &'a [u8]>) -> bool {
    let mut prefix = 0usize;
    let mut in_prefix = true;
    for chunk in chunks {
        for &b in chunk {
            if b == b'\n' || b == b'\r' {
                prefix = 0;
                in_prefix = true;
            } else if in_prefix {
                if matches!(b, b' ' | b'\t' | b'-' | b'?' | b':') {
                    prefix += 1;
                    if prefix > YAML_MAX_BLOCK_COLUMN {
                        return true;
                    }
                } else {
                    in_prefix = false;
                }
            }
        }
    }
    false
}

/// L'analyse, sauf pour un texte qui ferait avorter la grammaire (YAML trop profond).
fn parse_lang(lang: Language, parser: &mut Parser, rope: &Rope, old: Option<&Tree>) -> Option<Tree> {
    parse_ranges(lang, parser, rope, old, &[])
}

/// L'analyse du texte entier, arrêtée dès que `cancel` est levé (None alors).
fn parse_cancellable(lang: Language, parser: &mut Parser, rope: &Rope, cancel: &std::sync::atomic::AtomicBool) -> Option<Tree> {
    if lang == Language::Yaml && yaml_too_deep(rope) {
        return None;
    }
    parser.set_included_ranges(&[]).ok()?;
    let bash = lang == Language::Bash;
    let len = rope.len_bytes();
    let mut read = |byte: usize, _: Point| -> std::borrow::Cow<'_, [u8]> {
        if byte >= len {
            return std::borrow::Cow::Borrowed(&[]);
        }
        let (chunk, start, _, _) = rope.chunk_at_byte(byte);
        let bytes = &chunk.as_bytes()[byte - start..];
        if bash { patch_high_planes(bytes) } else { patch_reserved_keys(bytes) }
    };
    let mut stop = |_: &tree_sitter::ParseState| if cancel.load(std::sync::atomic::Ordering::Relaxed) { std::ops::ControlFlow::Break(()) } else { std::ops::ControlFlow::Continue(()) };
    let options = tree_sitter::ParseOptions::new().progress_callback(&mut stop);
    let tree = parser.parse_with_options(&mut read, None, Some(options));
    // Arrêtée, l'analyse reprendrait là au prochain appel : l'analyseur est remis à zéro.
    parser.reset();
    tree
}

/// L'analyse des seules plages `ranges` du texte (vide : tout le texte) ; les nœuds gardent
/// leurs positions dans le texte entier (voir `window`).
pub(crate) fn parse_ranges(lang: Language, parser: &mut Parser, rope: &Rope, old: Option<&Tree>, ranges: &[Range<usize>]) -> Option<Tree> {
    parse_ranges_until(lang, parser, rope, old, ranges, None).unwrap_or(None)
}

/// Comme `parse_ranges`, arrêtée passé `deadline` : Err alors (l'analyseur remis à zéro).
fn parse_ranges_until(lang: Language, parser: &mut Parser, rope: &Rope, old: Option<&Tree>, ranges: &[Range<usize>], deadline: Option<std::time::Instant>) -> Result<Option<Tree>, ()> {
    if lang == Language::Yaml {
        let deep = if ranges.is_empty() { yaml_too_deep(rope) } else { yaml_too_deep_chunks(ranges.iter().flat_map(|r| rope.byte_slice(r.clone()).chunks().map(str::as_bytes))) };
        if deep {
            return Ok(None);
        }
    }
    if parser.set_included_ranges(&crate::window::ts_ranges(rope, ranges)).is_err() {
        return Ok(None);
    }
    let bash = lang == Language::Bash;
    let len = rope.len_bytes();
    let mut read = |byte: usize, _: Point| -> std::borrow::Cow<'_, [u8]> {
        if byte >= len {
            return std::borrow::Cow::Borrowed(&[]);
        }
        let (chunk, start, _, _) = rope.chunk_at_byte(byte);
        let bytes = &chunk.as_bytes()[byte - start..];
        if bash { patch_high_planes(bytes) } else { patch_reserved_keys(bytes) }
    };
    let Some(deadline) = deadline else { return Ok(parser.parse_with_options(&mut read, old, None)) };
    let mut stopped = false;
    let mut stop = |_: &tree_sitter::ParseState| {
        if std::time::Instant::now() > deadline {
            stopped = true;
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    };
    let options = tree_sitter::ParseOptions::new().progress_callback(&mut stop);
    let tree = parser.parse_with_options(&mut read, old, Some(options));
    if stopped {
        // Arrêtée, l'analyse reprendrait là au prochain appel : l'analyseur est remis à zéro.
        parser.reset();
        return Err(());
    }
    Ok(tree)
}

/// Contourne un défaut du scanner de tree-sitter-bash 0.25 : un caractère des plans 4 à 16
/// (U+40000 et au-delà, inutilisés ou privés : octet de tête F1 à F4) après `''{` le fait lire
/// hors de sa mémoire (SIGSEGV, le processus entier tombe ; un binaire ouvert comme script en
/// contient). Le parseur reçoit à la place « 𝕏 » (U+1D54F, une lettre, quatre octets aussi :
/// positions et nœuds inchangés) ; le texte affiché reste le vrai.
fn patch_high_planes(b: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    const X: [u8; 4] = [0xF0, 0x9D, 0x95, 0x8F];
    let mut out: Option<Vec<u8>> = None;
    let mut i = 0;
    while let Some(k) = b[i..].iter().position(|&c| (0xF1..=0xF4).contains(&c)) {
        let at = i + k;
        let end = (at + 4).min(b.len());
        // Un caractère coupé en fin de morceau reste tel quel (le suivant commence ailleurs).
        if end - at == 4 {
            out.get_or_insert_with(|| b.to_vec())[at..end].copy_from_slice(&X);
        }
        i = end;
    }
    match out {
        Some(v) => std::borrow::Cow::Owned(v),
        None => std::borrow::Cow::Borrowed(b),
    }
}

/// Les mots réservés que la grammaire PHP refuse comme clé nue interpolée (« "$a[class]" »,
/// valide en PHP) : vérifié un à un sur tree-sitter-php 0.25.
const RESERVED_KEYS: &[&str] = &[
    "abstract", "and", "as", "break", "callable", "case", "catch", "class", "clone", "const", "continue", "declare",
    "default", "do", "echo", "else", "elseif", "enddeclare", "endfor", "endforeach", "endif", "endswitch", "endwhile",
    "extends", "final", "finally", "fn", "for", "foreach", "function", "global", "goto", "if", "implements", "include",
    "include_once", "instanceof", "insteadof", "interface", "match", "namespace", "new", "or", "print", "private",
    "protected", "public", "readonly", "require", "require_once", "return", "static", "switch", "throw", "trait", "try",
    "use", "var", "while", "xor", "yield",
];

/// Contourne un défaut de la grammaire PHP : dans « $nom[mot] » où `mot` est réservé, le parseur
/// reçoit « _ot » (même longueur, nœud `name` identique) ; le texte affiché et lu reste le vrai.
/// Hors chaîne, ces formes sont de toute façon invalides. Sans motif, aucune copie.
fn patch_reserved_keys(b: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80;
    let mut out: Option<Vec<u8>> = None;
    let mut i = 0;
    while let Some(p) = b[i..].iter().position(|&c| c == b'[') {
        let open = i + p;
        i = open + 1;
        // Avant : $ident
        let mut s = open;
        while s > 0 && ident(b[s - 1]) {
            s -= 1;
        }
        if s == open || s == 0 || b[s - 1] != b'$' {
            continue;
        }
        let Some(len) = b[i..].iter().position(|&c| !ident(c)) else { break };
        if len == 0 || b[i + len] != b']' {
            continue;
        }
        let word = &b[i..i + len];
        if RESERVED_KEYS.iter().any(|k| k.as_bytes().eq_ignore_ascii_case(word)) {
            out.get_or_insert_with(|| b.to_vec())[i] = b'_';
        }
        i += len;
    }
    match out {
        Some(v) => std::borrow::Cow::Owned(v),
        None => std::borrow::Cow::Borrowed(b),
    }
}

/// Au-delà (octets), l'analyse incrémentale qui suit une modification se fait sur un autre fil
/// (plus de 15 ms pour un minifié d'1 Mo) : en attendant, l'ancien arbre, ajusté aux
/// modifications (`Tree::edit`), sert aux couleurs et aux analyses.
pub const ASYNC_REPARSE_BYTES: usize = 512 * 1024;

/// Ce que rend une analyse faite sur un autre fil : l'arbre et, pour une fenêtre (voir
/// `window`), ses plages, les points de reprise connus (ceux trouvés en chemin compris) et,
/// pour un texte qu'on range, le parcours du fichier tiré de son arbre complet.
type Parsed = (Option<Tree>, Option<(crate::window::Span, Vec<crate::window::Restart>, Option<crate::window::Whole>)>);

/// Une analyse en cours sur un autre fil, et les modifications faites depuis son départ (à
/// reporter sur l'arbre qu'elle rendra).
struct Reparse {
    slot: std::sync::Arc<std::sync::Mutex<Option<Parsed>>>,
    edits: Vec<InputEdit>,
    /// La fenêtre d'un texte qu'on range : elle rendra aussi le parcours du fichier.
    seeded: bool,
    /// La durée de l'analyse (µs), écrite par son fil ; u64::MAX : pas mesurée (fenêtre).
    took: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

/// L'arbre complet d'un texte tenu en fenêtre (rangé, ou juste ouvert ; voir `window`), analysé
/// sur un autre fil, et les modifications faites depuis son départ. Abandonné, l'analyse
/// s'arrête (`cancel`).
struct FullJob {
    slot: std::sync::Arc<std::sync::Mutex<Option<Option<Tree>>>>,
    edits: Vec<InputEdit>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// Texte (octets) des éditeurs qui gardent leur arbre complet (ou l'analysent) au-delà de
/// `window::PARK_BYTES` : au-delà de `window::FULL_BUDGET`, un onglet caché est rangé sans
/// attendre `window::PARK_AFTER` (passer d'un fichier de 10 Mo à un autre ne garde pas 1,2 Go
/// d'arbres pendant ce temps).
static FULL_TEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Drop for FullJob {
    fn drop(&mut self) {
        self.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct Syntax {
    parser: Parser,
    tree: Option<Tree>,
    pub(crate) config: &'static LangConfig,
    pub(crate) language: Language,
    job: Option<Reparse>,
    /// Modifié depuis le départ de la dernière analyse sur un autre fil.
    stale: bool,
    /// La dernière analyse sur place a pris plus de SLOW_REPARSE : les suivantes se font sur un
    /// autre fil, même pour un fichier moyen (texte pathologique, grammaire lente).
    slow: bool,
    /// Analyses sur un autre fil rapides de suite (voir FAST_REPARSE) depuis que `slow` est
    /// mis : à FAST_STREAK, les suivantes se refont sur place.
    fast_streak: u8,
    /// Au-delà, l'analyse sur place d'un fichier moyen s'arrête et se refait sur un autre fil
    /// (voir PARSE_BUDGET ; réglable pour les essais).
    budget: std::time::Duration,
    /// Modifications reportées sur l'arbre depuis la dernière analyse lancée.
    edits: usize,
    /// Plus de MAX_TRACKED_EDITS modifications : l'arbre n'est plus tenu à jour, la prochaine
    /// analyse repart de zéro.
    untracked: bool,
    /// Gros texte (au-delà de `window::WINDOW_BYTES`, ou rangé : voir `window`) : l'arbre ne
    /// couvre qu'une fenêtre autour de la vue. None : l'arbre couvre tout le texte.
    window: Option<Box<crate::window::Window>>,
    /// Syntaxe d'un éditeur (voir [`Self::for_editor`]) : passe à la fenêtre quand le texte
    /// dépasse `window::WINDOW_BYTES`, ou quand son onglet reste caché.
    windowable: bool,
    /// L'onglet est affiché (voir [`Self::set_shown`]) : un texte tenu en fenêtre qui tiendrait
    /// entier retrouve son arbre complet.
    shown: bool,
    /// Caché depuis.
    hidden_since: Option<std::time::Instant>,
    /// L'arbre complet en cours d'analyse sur un autre fil (voir `FullJob`).
    full: Option<FullJob>,
    /// Un texte qu'on range (voir `set_shown`) : son arbre complet, à jour, dont la fenêtre
    /// tirera le parcours du fichier et ses points de reprise sans rien réanalyser.
    park_seed: Option<Tree>,
    /// Jamais d'arbre complet pour un texte tenu en fenêtre (mode simplifié, ou analyse
    /// complète impossible).
    window_only: bool,
    /// Sa part de `FULL_TEXT`.
    counted: usize,
}

impl Drop for Syntax {
    fn drop(&mut self) {
        FULL_TEXT.fetch_sub(self.counted, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Au-delà, les modifications d'une même analyse ne sont plus reportées sur l'arbre : chacune
/// parcourt les enfants des nœuds qu'elle touche, et un nœud aux dizaines de milliers d'enfants
/// (docblock PHP non fermé : une erreur par ligne) rendait quadratique une modification de toutes
/// les lignes (commenter 50 000 lignes : plus de 5 minutes). Une analyse complète est linéaire.
const MAX_TRACKED_EDITS: usize = 1000;

/// Au-delà, une analyse ralentirait la frappe.
const SLOW_REPARSE: std::time::Duration = std::time::Duration::from_millis(3);

/// Au-delà, l'analyse sur place d'un fichier moyen (plus de MEDIUM_BYTES) est abandonnée et
/// refaite sur un autre fil, l'arbre ajusté aux modifications servant en attendant (comme
/// après une analyse lente, voir `slow`). En Python, la reprise sur erreur d'un guillemet ou
/// d'une affectation inachevés dans un gros fichier de tests de Django coûtait 15 à 60 ms : une
/// image figée à la frappe ; elle l'est désormais au plus de ce budget.
const PARSE_BUDGET: std::time::Duration = std::time::Duration::from_millis(4);

/// Un fichier moyen : son analyse peut passer sur un autre fil (en deçà, elle reste sur place,
/// une machine chargée ne doit pas la faire basculer).
const MEDIUM_BYTES: usize = 32 * 1024;

/// Un fichier moyen passé sur un autre fil (`slow`) y reste tant que ses analyses ne sont pas
/// redevenues rapides : FAST_STREAK de suite sous FAST_REPARSE, il revient sur place. Sans
/// retour, une seule analyse lente (une parenthèse ouverte au milieu d'un fichier de 2 600
/// lignes : reprise sur erreur de 30 M d'instructions, ou un moment de machine chargée) le
/// laissait sur l'autre fil pour toute la session : chaque frappe faisait alors deux versions
/// du texte (la modification, puis l'arbre adopté), et tout ce qui en dépend (couleurs,
/// structure, erreurs de syntaxe, code inutilisé…) se refaisait deux fois.
const FAST_REPARSE: std::time::Duration = std::time::Duration::from_millis(1);
const FAST_STREAK: u8 = 3;

/// L'arbre d'une fenêtre remplacée (déplacée, ou réanalysée après une frappe) est libéré sur un
/// autre fil : des centaines de milliers de nœuds, plusieurs ms qui figeraient une image.
fn drop_elsewhere(tree: Option<Tree>) {
    if let Some(tree) = tree {
        std::thread::spawn(move || drop(tree));
    }
}

impl Syntax {
    /// L'arbre du texte entier, quelle que soit sa taille : pour une lecture d'un fichier le
    /// temps d'en tirer quelque chose (index, recherche d'usages), dont l'arbre ne reste pas.
    pub fn new(lang: Language, rope: &Rope) -> Option<Self> {
        Self::build(lang, rope, false)
    }

    /// La syntaxe d'un texte ouvert dans un éditeur, qui la garde aussi longtemps que lui : au-delà
    /// de `window::WINDOW_BYTES`, l'arbre ne couvre qu'une fenêtre autour de la vue (voir
    /// `window`).
    pub fn for_editor(lang: Language, rope: &Rope) -> Option<Self> {
        Self::build(lang, rope, true)
    }

    fn build(lang: Language, rope: &Rope, windowable: bool) -> Option<Self> {
        let mut parser = Parser::new();
        parser.set_language(&grammar(lang)?).ok()?;
        // Gros texte : la fenêtre du début seulement (la vue la déplacera) ; l'arbre entier, s'il
        // tient, suivra sur un autre fil (voir `poll`).
        let big = windowable && rope.len_bytes() > crate::window::full_open_bytes();
        let mut window = big.then(|| Box::new(crate::window::Window::new(rope.len_bytes())));
        let mut parse = |parser: &mut Parser| match &mut window {
            Some(w) => {
                w.span = crate::window::window_span(lang, parser, rope, &mut w.known, &w.want.clone());
                parse_ranges(lang, parser, rope, None, &w.span.ranges())
            }
            None => parse_lang(lang, parser, rope, None),
        };
        let (config, tree) = match config_cell(lang).get() {
            Some(config) => (*config, parse(&mut parser)),
            // Premier fichier de ce langage : ses requêtes se compilent (75 ms pour PHP) sur un
            // autre fil pendant que celui-ci analyse le texte, qui n'en a pas besoin.
            None => std::thread::scope(|s| {
                let compiling = s.spawn(|| config(lang));
                let tree = parse(&mut parser);
                (compiling.join().ok().flatten(), tree)
            }),
        };
        let syntax = Self {
            parser,
            tree,
            config: config?,
            language: lang,
            job: None,
            stale: false,
            slow: false,
            fast_streak: 0,
            budget: PARSE_BUDGET,
            edits: 0,
            untracked: false,
            window,
            windowable,
            shown: true,
            hidden_since: None,
            full: None,
            park_seed: None,
            window_only: false,
            counted: 0,
        };
        let mut syntax = syntax;
        syntax.recount(rope.len_bytes());
        if big {
            // Un gros fichier s'ouvre sur un autre fil (voir `Document::open`) : ses premières
            // lignes y sont colorées une fois, ce qui compile les langages injectés qu'elles
            // contiennent (HTML d'un heredoc : 20 à 30 ms) hors de la première image.
            let _ = syntax.highlight_lines(rope, 0..200);
        }
        Some(syntax)
    }

    /// L'arbre : celui du texte entier, ou pour un gros texte celui de la fenêtre (voir
    /// [`Self::covered`]), aux positions du texte entier.
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    pub fn edit(&mut self, edit: &InputEdit) {
        if let Some(w) = &mut self.window {
            w.edit(edit);
        }
        if let Some(f) = &mut self.full
            && f.edits.len() <= MAX_TRACKED_EDITS
        {
            f.edits.push(*edit);
        }
        self.park_seed = None;
        self.edits += 1;
        if self.edits > MAX_TRACKED_EDITS {
            self.untracked = true;
        }
        if self.untracked {
            return;
        }
        if let Some(tree) = &mut self.tree {
            tree.edit(edit);
        }
        if let Some(job) = &mut self.job {
            job.edits.push(*edit);
        }
    }

    /// Analyse incrémentale : seules les zones touchées par les `edit` sont réanalysées. Un
    /// gros texte (ASYNC_REPARSE_BYTES) l'est sur un autre fil : voir `poll`. Une fenêtre (voir
    /// `window`) n'est réanalysée que si les modifications ont touché son texte.
    pub fn reparse(&mut self, rope: &Rope) {
        if self.windowable && self.window.is_none() && rope.len_bytes() > crate::window::window_bytes() {
            // Un collage a fait d'un petit texte un gros : il passe à la fenêtre, refaite sur un
            // autre fil autour de la vue (l'arbre actuel, décalé, sert en attendant).
            let mut w = crate::window::Window::new(rope.len_bytes());
            w.lost = true;
            self.window = Some(Box::new(w));
        }
        if let Some(w) = &mut self.window {
            self.stale |= std::mem::take(&mut w.touched) && !w.lost;
            self.poll(rope);
            return;
        }
        if self.slow || rope.len_bytes() > ASYNC_REPARSE_BYTES {
            self.stale = true;
            self.poll(rope);
            return;
        }
        self.job = None;
        self.stale = false;
        let t = std::time::Instant::now();
        let untracked = self.untracked;
        let base = self.base().cloned();
        let medium = rope.len_bytes() > MEDIUM_BYTES;
        match parse_ranges_until(self.language, &mut self.parser, rope, base.as_ref(), &[], medium.then(|| t + self.budget)) {
            Ok(tree) => self.tree = tree,
            Err(()) => {
                // Trop longue pour une image : refaite sur un autre fil, depuis le même arbre.
                self.untracked = untracked;
                self.slow = true;
                self.fast_streak = 0;
                self.stale = true;
                self.poll(rope);
                return;
            }
        }
        // Un petit fichier reste analysé sur place (une machine chargée ne doit pas le
        // faire basculer).
        self.slow = medium && t.elapsed() > SLOW_REPARSE;
        self.fast_streak = 0;
    }

    /// Reprend l'arbre analysé sur un autre fil (true : il a remplacé l'ancien, ou le parcours
    /// d'un gros fichier est arrivé), et relance une analyse si le texte a changé depuis, ou une
    /// fenêtre si la vue s'approche d'un bord de la fenêtre actuelle. `rope` : le texte actuel.
    pub fn poll(&mut self, rope: &Rope) -> bool {
        let adopted = self.poll_jobs(rope);
        self.recount(rope.len_bytes());
        adopted
    }

    /// [`Self::poll`], sans tenir le compte des arbres complets.
    fn poll_jobs(&mut self, rope: &Rope) -> bool {
        let language = self.language;
        let mut adopted = self.adopt_full();
        let full = self.wants_full();
        if full && self.full.is_none() {
            self.start_full(rope);
        }
        // L'arbre complet en route, ou un texte qu'on range dont l'arbre complet donnera le
        // parcours du fichier : pas de parcours par morceaux.
        let seeding = self.park_seed.is_some() || self.job.as_ref().is_some_and(|j| j.seeded);
        adopted |= self.window.as_mut().is_some_and(|w| w.poll_scan(language, rope, !full && !seeding));
        if let Some(job) = &self.job {
            let Some((tree, win)) = job.slot.lock().unwrap_or_else(|e| e.into_inner()).take() else { return adopted };
            let job = self.job.take().unwrap();
            // Un fichier moyen redevenu rapide à analyser revient sur place (voir FAST_REPARSE).
            let took = job.took.load(std::sync::atomic::Ordering::Relaxed);
            if self.slow && self.window.is_none() && took != u64::MAX {
                self.fast_streak = if took < FAST_REPARSE.as_micros() as u64 { self.fast_streak + 1 } else { 0 };
                if self.fast_streak >= FAST_STREAK && rope.len_bytes() <= ASYNC_REPARSE_BYTES {
                    self.slow = false;
                    self.fast_streak = 0;
                }
            }
            let moved = win.is_some();
            if let Some(mut tree) = tree {
                // Les modifications faites pendant l'analyse : reportées, et à réanalyser (trop
                // nombreuses : l'arbre reste tel quel, la prochaine analyse repart de zéro).
                if !self.untracked {
                    for e in &job.edits {
                        tree.edit(e);
                    }
                }
                let old = self.tree.replace(tree);
                if moved || self.window.is_some() {
                    drop_elsewhere(old);
                }
                adopted = true;
            }
            if let (Some(w), Some((mut span, mut known, whole))) = (&mut self.window, win) {
                let mut broken = false;
                for e in &job.edits {
                    let (s, _, b) = span.shifted(e);
                    (span, broken) = (s, broken || b);
                    known = known.iter().filter_map(|r| r.shifted(e)).collect();
                }
                w.span = span;
                w.lost |= broken;
                w.adopt_known(known);
                // Un texte rangé : le parcours du fichier tiré de son arbre complet, à refaire
                // depuis la première modification faite pendant ce temps.
                if let Some(whole) = whole {
                    w.whole = Some(std::sync::Arc::new(whole));
                    w.dirty = job.edits.iter().map(|e| e.start_byte).min();
                }
                if !job.edits.is_empty() {
                    self.stale = true;
                }
            }
        }
        if self.job.is_some() {
            return adopted;
        }
        let Some(lang) = grammar(self.language) else { return adopted };
        let seed = self.park_seed.take();
        let seeded = seed.is_some();
        let window = self.window.as_mut().filter(|w| !w.covers_view());
        if !self.stale && window.is_none() {
            return adopted;
        }
        let slot: std::sync::Arc<std::sync::Mutex<Option<Parsed>>> = Default::default();
        let took = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        let (out, rope) = (slot.clone(), rope.clone());
        match window {
            // Une nouvelle fenêtre autour de la vue : ses points de reprise d'abord (cherchés au
            // besoin), puis son analyse. L'ancien arbre, décalé, sert en attendant.
            Some(w) => {
                w.lost = false;
                let (mut known, want) = (w.known.clone(), w.want.clone());
                self.stale = false;
                std::thread::spawn(move || {
                    // Un texte qu'on range : son arbre complet donne d'un coup le parcours du
                    // fichier et ses points de reprise, puis il est libéré (ici, sur ce fil).
                    let whole = seed.map(|full| {
                        let whole = crate::window::whole_from_tree(language, &full, &rope);
                        known.extend(whole.restarts());
                        whole
                    });
                    let mut parser = Parser::new();
                    let parsed = parser.set_language(&lang).ok().map(|_| {
                        let span = crate::window::window_span(language, &mut parser, &rope, &mut known, &want);
                        let tree = parse_ranges(language, &mut parser, &rope, None, &span.ranges());
                        (tree, Some((span, known, whole)))
                    });
                    *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(parsed.unwrap_or((None, None)));
                });
            }
            None => {
                self.stale = false;
                let old = self.base().cloned();
                let ranges = self.window.as_ref().map(|w| w.span.ranges()).unwrap_or_default();
                let took = took.clone();
                std::thread::spawn(move || {
                    let mut parser = Parser::new();
                    let t = std::time::Instant::now();
                    let tree = parser.set_language(&lang).ok().and_then(|_| parse_ranges(language, &mut parser, &rope, old.as_ref(), &ranges));
                    took.store(t.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
                    *out.lock().unwrap_or_else(|e| e.into_inner()) = Some((tree, None));
                });
            }
        }
        self.job = Some(Reparse { slot, edits: Vec::new(), seeded, took });
        adopted
    }

    /// L'arbre de départ d'une nouvelle analyse (None : à refaire en entier), et le compte des
    /// modifications remis à zéro.
    fn base(&mut self) -> Option<&Tree> {
        let untracked = std::mem::take(&mut self.untracked);
        self.edits = 0;
        if untracked { None } else { self.tree.as_ref() }
    }

    /// Une analyse est en cours sur un autre fil (ou à lancer) : à redemander bientôt.
    pub fn pending(&self) -> bool {
        self.job.is_some() || self.stale || self.full.is_some() || self.wants_full() || self.window.as_ref().is_some_and(|w| w.scanning() || !w.covers_view())
    }

    /// Met à jour la part de ce texte dans `FULL_TEXT` (`len` : sa longueur).
    fn recount(&mut self, len: usize) {
        let full = self.windowable && (self.full.is_some() || (self.window.is_none() && self.tree.is_some()));
        let now = if full && len > crate::window::park_bytes() { len } else { 0 };
        if now != self.counted {
            FULL_TEXT.fetch_add(now, std::sync::atomic::Ordering::Relaxed);
            FULL_TEXT.fetch_sub(self.counted, std::sync::atomic::Ordering::Relaxed);
            self.counted = now;
        }
    }

    /// Tenu en fenêtre alors que le texte tiendrait entier, et affiché : l'arbre complet est à
    /// analyser (voir `start_full`).
    fn wants_full(&self) -> bool {
        self.shown && !self.window_only && self.window.as_ref().is_some_and(|w| w.len <= crate::window::window_bytes())
    }

    /// Lance l'analyse du texte entier sur un autre fil ; la fenêtre sert en attendant.
    fn start_full(&mut self, rope: &Rope) {
        let Some(lang) = grammar(self.language) else {
            self.window_only = true;
            return;
        };
        let slot: std::sync::Arc<std::sync::Mutex<Option<Option<Tree>>>> = Default::default();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (out, stop, rope, language) = (slot.clone(), cancel.clone(), rope.clone(), self.language);
        std::thread::spawn(move || {
            let mut parser = Parser::new();
            let tree = parser.set_language(&lang).ok().and_then(|_| parse_cancellable(language, &mut parser, &rope, &stop));
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(tree);
        });
        self.full = Some(FullJob { slot, edits: Vec::new(), cancel });
    }

    /// Reprend l'arbre complet analysé sur un autre fil (true : il remplace la fenêtre). Les
    /// modifications faites pendant l'analyse y sont reportées puis réanalysées ; trop
    /// nombreuses, l'analyse est refaite.
    fn adopt_full(&mut self) -> bool {
        let Some(job) = &self.full else { return false };
        let Some(tree) = job.slot.lock().unwrap_or_else(|e| e.into_inner()).take() else { return false };
        let job = self.full.take().unwrap();
        let Some(mut tree) = tree else {
            // Analyse impossible (YAML trop imbriqué…) : la fenêtre reste.
            self.window_only = !job.cancel.load(std::sync::atomic::Ordering::Relaxed);
            return false;
        };
        if job.edits.len() > MAX_TRACKED_EDITS || !self.wants_full() {
            drop_elsewhere(Some(tree));
            return false;
        }
        for e in &job.edits {
            tree.edit(e);
        }
        // Une fenêtre en cours d'analyse n'a plus d'objet ; l'arbre de la fenêtre et le parcours
        // du fichier (des dizaines de milliers d'éléments) sont libérés ailleurs.
        self.job = None;
        drop_elsewhere(self.tree.replace(tree));
        if let Some(w) = self.window.take() {
            std::thread::spawn(move || drop(w));
        }
        self.edits = job.edits.len();
        self.untracked = false;
        self.stale = !job.edits.is_empty();
        true
    }

    /// L'onglet est-il affiché ? Un texte de plus de `window::PARK_BYTES` caché depuis `after`
    /// est rangé en fenêtre autour de `view` (octets) : son arbre complet est libéré (sur un
    /// autre fil, une fois la fenêtre analysée). Affiché, un texte rangé retrouve son arbre
    /// complet (voir `poll`, que `pending` demande). Rend le temps qui reste avant de ranger un
    /// texte caché, s'il doit l'être.
    pub fn set_shown(&mut self, shown: bool, rope: &Rope, view: Range<usize>, after: std::time::Duration) -> Option<std::time::Duration> {
        let left = self.show(shown, rope, view, after);
        self.recount(rope.len_bytes());
        left
    }

    fn show(&mut self, shown: bool, rope: &Rope, view: Range<usize>, after: std::time::Duration) -> Option<std::time::Duration> {
        self.shown = shown;
        if shown {
            self.hidden_since = None;
            return None;
        }
        // Caché : l'arbre complet qui s'analysait n'a plus d'objet.
        self.full = None;
        let len = rope.len_bytes();
        if !self.windowable || self.window_only || self.window.is_some() || len <= crate::window::park_bytes() || len > crate::window::window_bytes() {
            return None;
        }
        let since = *self.hidden_since.get_or_insert_with(std::time::Instant::now);
        let left = after.saturating_sub(since.elapsed());
        let crowded = FULL_TEXT.load(std::sync::atomic::Ordering::Relaxed) > crate::window::FULL_BUDGET;
        if !left.is_zero() && !crowded {
            return Some(left);
        }
        // La fenêtre se fait sur un autre fil (`poll`) ; l'arbre complet sert jusque-là, et la
        // fenêtre en tire tout ce que le parcours du fichier aurait appris, s'il est à jour.
        let mut w = crate::window::Window::new(len);
        w.lost = true;
        w.want = view;
        self.window = Some(Box::new(w));
        self.park_seed = (!self.stale && !self.untracked && self.job.is_none()).then(|| self.tree.clone()).flatten();
        self.stale = false;
        None
    }

    /// Jamais d'arbre complet si le texte est tenu en fenêtre (mode simplifié : seules les
    /// couleurs des morceaux affichés servent).
    pub fn window_only(&mut self) {
        self.window_only = true;
        self.full = None;
    }

    /// Gros texte : le texte (octets) que couvre l'arbre de la fenêtre. None : l'arbre couvre
    /// tout le texte.
    pub fn covered(&self) -> Option<Range<usize>> {
        self.window.as_ref().map(|w| w.body())
    }

    /// Gros texte : la zone affichée (octets). La fenêtre la suivra (voir `poll`).
    pub fn set_view(&mut self, bytes: Range<usize>) {
        if let Some(w) = &mut self.window {
            w.want = bytes;
        }
    }

    /// Gros texte : le dernier parcours du fichier entier (structure, erreurs, déclarations),
    /// fait morceau par morceau sur un autre fil. Il peut dater de quelques modifications.
    pub fn whole(&self) -> Option<&crate::window::Whole> {
        self.window.as_ref()?.whole.as_deref()
    }

    /// [`Self::whole`], partagé (pour un autre fil).
    pub fn whole_shared(&self) -> Option<std::sync::Arc<crate::window::Whole>> {
        self.window.as_ref()?.whole.clone()
    }

    /// Gros texte : un parcours du fichier entier est en cours (ou à lancer).
    pub fn scanning(&self) -> bool {
        self.window.as_ref().is_some_and(|w| w.scanning())
    }

    /// Remplace l'arbre (essais : colorer avec l'arbre d'une analyse complète).
    #[cfg(test)]
    pub(crate) fn replace_tree_for_tests(&mut self, tree: Tree) {
        self.tree = Some(tree);
    }

    /// La fin d'un nœud. Dans une fenêtre, un bloc qui la dépasse y est coupé (son `}` manque) :
    /// sa vraie fin vient du parcours du fichier entier, quand elle y est connue.
    pub fn end_of(&self, node: Node) -> Point {
        if let Some(w) = &self.window
            && (node.end_byte() >= w.body().end || crate::window::ends_missing(node))
            && let Some(end) = w.whole.as_ref().and_then(|whole| whole.close_of(node))
        {
            return end;
        }
        node.end_position()
    }

    /// Les requêtes SQL écrites dans des chaînes du fichier : le contenu de chaque chaîne
    /// (sans guillemets), en octets, et pour chacun les zones qui n'en font pas partie
    /// (variables interpolées, `{$x}`), à masquer avant analyse.
    pub fn sql_strings(&self, rope: &Rope) -> Vec<SqlString> {
        let Some(tree) = &self.tree else { return Vec::new() };
        sql_strings_in(self.config, tree, rope)
    }

    /// Coloration des lignes `lines` : pour chaque ligne, des tranches (début, fin en caractères
    /// dans la ligne, catégorie), triées et sans chevauchement.
    pub fn highlight_lines(&self, rope: &Rope, lines: Range<usize>) -> Vec<Vec<(usize, usize, Highlight)>> {
        let lines = lines.start.min(rope.len_lines())..lines.end.min(rope.len_lines());
        let mut out = vec![Vec::new(); lines.len()];
        let Some(tree) = &self.tree else { return out };
        if lines.is_empty() {
            return out;
        }
        let start_byte = rope.line_to_byte(lines.start);
        let end_byte = if lines.end >= rope.len_lines() { rope.len_bytes() } else { rope.line_to_byte(lines.end) };
        let paint = self.paint(tree.root_node(), rope, start_byte, end_byte);
        // Octets → tranches en caractères, ligne par ligne.
        for (i, line_idx) in lines.clone().enumerate() {
            let line = rope.line(line_idx);
            let base = rope.line_to_byte(line_idx) - start_byte;
            out[i] = spans_of(line.chars(), &paint[base.min(paint.len())..], 0);
        }
        out
    }

    /// Rainbow brackets : dans les tranches de `lines` (celles de `highlight_lines`), chaque
    /// parenthèse, crochet ou accolade de la syntaxe (ni chaîne, ni commentaire) prend la
    /// couleur de sa profondeur. Profondeur : les nœuds, de la racine au signe, qui s'ouvrent
    /// par l'un d'eux ; le signe fermant a celle de son ouvrant. Un `}` qui ne ferme pas un `{`
    /// (`${…}` en JavaScript) reste tel quel.
    pub fn rainbow_brackets(&self, rope: &Rope, lines: Range<usize>, spans: &mut [Vec<(usize, usize, Highlight)>]) {
        let Some(tree) = &self.tree else { return };
        const LEVELS: [Highlight; 4] = [Highlight::Bracket1, Highlight::Bracket2, Highlight::Bracket3, Highlight::Bracket4];
        let opens = |n: Node| (0..n.child_count().min(2)).filter_map(|i| n.child(i)).any(|c| matches!(c.kind(), "(" | "[" | "{") && c.child_count() == 0);
        let deadline = std::time::Instant::now() + PAINT_BUDGET;
        for (k, line_idx) in lines.enumerate() {
            if line_idx >= rope.len_lines() || k >= spans.len() || std::time::Instant::now() > deadline {
                break;
            }
            let mut byte = rope.line_to_byte(line_idx);
            for (col, ch) in rope.line(line_idx).chars().enumerate() {
                let b = byte;
                byte += ch.len_utf8();
                let open = match ch {
                    '(' | '[' | '{' => true,
                    ')' | ']' | '}' => false,
                    _ => continue,
                };
                let Some(leaf) = tree.root_node().descendant_for_byte_range(b, b + 1) else { continue };
                if leaf.child_count() != 0 || leaf.start_byte() != b || !leaf.kind().starts_with(ch) || leaf.kind().len() != 1 {
                    continue;
                }
                if !open {
                    let pair = match ch {
                        ')' => "(",
                        ']' => "[",
                        _ => "{",
                    };
                    if !leaf.parent().is_some_and(|p| (0..p.child_count().min(2)).filter_map(|i| p.child(i)).any(|c| c.kind() == pair)) {
                        continue;
                    }
                }
                // De la racine au signe : les nœuds qui s'ouvrent par un signe.
                let mut cursor = tree.root_node().walk();
                let mut depth = usize::from(opens(cursor.node()));
                let mut steps = 0;
                while cursor.goto_first_child_for_byte(b).is_some() && steps < 4096 {
                    steps += 1;
                    let n = cursor.node();
                    if n.start_byte() > b || n.id() == leaf.id() {
                        break;
                    }
                    depth += usize::from(opens(n));
                }
                if depth > 0 {
                    overlay(&mut spans[k], col, LEVELS[(depth - 1) % LEVELS.len()]);
                }
            }
        }
    }

    /// Coloration d'une partie d'une ligne (colonnes `cols`, en caractères) : pour une ligne
    /// très longue (minifié), seule la partie visible est analysée. Tranches en colonnes de la
    /// ligne.
    pub fn highlight_cols(&self, rope: &Rope, line: usize, cols: Range<usize>) -> Vec<(usize, usize, Highlight)> {
        let Some(tree) = &self.tree else { return Vec::new() };
        if line >= rope.len_lines() {
            return Vec::new();
        }
        let first = rope.line_to_char(line);
        let end_char = (first + cols.end).min(rope.len_chars());
        let start_char = (first + cols.start).min(end_char);
        let (start_byte, end_byte) = (rope.char_to_byte(start_char), rope.char_to_byte(end_char));
        if start_byte >= end_byte {
            return Vec::new();
        }
        // Requête lancée près de la fenêtre, pas de la racine : dans un texte imbriqué sur des
        // milliers de niveaux (JSON généré), chaque niveau au-dessus coûte (des centaines de ms).
        // Quelques ancêtres de plus gardent les motifs qui regardent le parent.
        let mut from = tree.root_node().descendant_for_byte_range(start_byte, end_byte).unwrap_or(tree.root_node());
        for _ in 0..4 {
            match from.parent() {
                Some(p) => from = p,
                None => break,
            }
        }
        let paint = self.paint(from, rope, start_byte, end_byte);
        spans_of(rope.slice(start_char..end_char).chars(), &paint, start_char - first)
    }

    /// Une catégorie par octet de `start_byte..end_byte` (0 : aucune).
    fn paint(&self, from: Node, rope: &Rope, start_byte: usize, end_byte: usize) -> Vec<u8> {
        // Une catégorie par octet de la zone, peinte capture par capture : la plus interne gagne,
        // et pour un même nœud, le premier motif de la requête (convention de Tree-sitter).
        let mut paint = vec![0u8; end_byte - start_byte];
        let mut owner: HashMap<(usize, usize), usize> = HashMap::new();
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(start_byte..end_byte);
        let mut strings: Vec<Node> = Vec::new();
        // Une imbrication à gauche sur des milliers de niveaux (`a.b().b()…`, minifié) : chaque
        // nœud traversé coûte la profondeur (2,3 s pour 300 colonnes à 10 000 niveaux, à chaque
        // image). Passé PAINT_BUDGET, la requête s'arrête : la zone reste en partie sans
        // couleurs plutôt que de figer l'éditeur.
        let deadline = std::time::Instant::now() + PAINT_BUDGET;
        let mut progress = |_: &tree_sitter::QueryCursorState| if std::time::Instant::now() > deadline { std::ops::ControlFlow::Break(()) } else { std::ops::ControlFlow::Continue(()) };
        let options = tree_sitter::QueryCursorOptions::new().progress_callback(&mut progress);
        let mut captures = cursor.captures_with_options(&self.config.highlights, from, RopeText(rope), options);
        while let Some((m, index)) = captures.next() {
            let cap = m.captures()[*index];
            let Some(hl) = self.config.capture_map[cap.index as usize] else {
                continue;
            };
            let r = cap.node.byte_range();
            if hl == Highlight::String && r.len() < 64 * 1024 && strings.last().is_none_or(|l| r.start >= l.end_byte()) {
                strings.push(cap.node);
            }
            let key = (r.start, r.end);
            if let Some(&pattern) = owner.get(&key)
                && pattern < m.pattern_index
            {
                continue;
            }
            owner.insert(key, m.pattern_index);
            let (a, b) = (r.start.max(start_byte), r.end.min(end_byte));
            if a < b {
                paint[a - start_byte..b - start_byte].fill(hl as u8);
            }
        }
        // HTML : le CSS des <style>, le JavaScript des <script>, des attributs style et on….
        if self.language == Language::Html {
            let text = |r: Range<usize>| rope.byte_slice(r).to_string();
            for (r, lang) in crate::inject::html_embedded(from, Some(start_byte..end_byte), &text) {
                let bytes = text(r.clone());
                crate::inject::paint_embedded(&mut paint, start_byte, r, lang, bytes.as_bytes());
            }
        }
        // SQL dans les chaînes : les mots-clés des chaînes qui commencent par une requête, là où
        // rien d'autre n'est coloré (les variables interpolées gardent leur couleur).
        let string = Highlight::String as u8;
        for node in strings {
            // Seul le corps d'un nowdoc est coloré ; son étiquette dit le langage.
            let node = if node.kind() == "nowdoc_body" { node.parent().unwrap_or(node) } else { node };
            let (a, b) = (node.start_byte(), node.end_byte());
            let text = rope.byte_slice(a..b).to_string();
            let injected = if looks_like_sql(&text) {
                Some(Language::Sql)
            } else {
                // Gabarit JavaScript étiqueté : html`…`. (Seulement pour un gabarit : remonter au
                // parent coûte la profondeur du nœud, des milliers dans un JSON généré.)
                let tag = Some(node)
                    .filter(|_| text.starts_with('`'))
                    .and_then(|n| n.parent())
                    .filter(|p| p.kind() == "call_expression")
                    .and_then(|p| p.child_by_field_name("function"))
                    .filter(|f| f.kind() == "identifier" && f.byte_range().len() <= 8)
                    .map(|f| rope.byte_slice(f.byte_range()).to_string());
                crate::inject::injected_language(self.language, &text, tag.as_deref())
            };
            match injected {
                None => continue,
                Some(Language::Sql) => {}
                Some(lang) => {
                    paint_injection(&mut paint, start_byte, rope, node, &text, lang);
                    continue;
                }
            }
            // Toute la chaîne est du SQL : ce qui est encore « chaîne » le devient.
            let (sa, sb) = (a.max(start_byte), b.min(end_byte));
            if sa < sb {
                for v in &mut paint[sa - start_byte..sb - start_byte] {
                    if *v == string {
                        *v = Highlight::SqlString as u8;
                    }
                }
            }
            // Les jetons du lexer du module base de données, là où la chaîne n'a pas d'autre couleur (variables
            // interpolées, séquences d'échappement).
            let sql_string = Highlight::SqlString as u8;
            let (ca, cb) = string_content(&text);
            tenet_sql::sql::lexer::scan(&text[ca..cb], |tok| {
                let Some(hl) = sql_highlight(tok.kind) else { return };
                let (ka, kb) = ((a + ca + tok.start).max(start_byte), (a + ca + tok.end).min(end_byte));
                if ka < kb {
                    for v in &mut paint[ka - start_byte..kb - start_byte] {
                        if *v == sql_string {
                            *v = hl as u8;
                        }
                    }
                }
            });
        }
        paint
    }
}

/// Tranches (début, fin en colonnes, catégorie) d'une suite de caractères peinte octet par
/// octet dans `paint` ; la première colonne est `col0`. S'arrête au saut de ligne.
fn spans_of(chars: impl Iterator<Item = char>, paint: &[u8], col0: usize) -> Vec<(usize, usize, Highlight)> {
    let mut spans = Vec::new();
    let (mut byte, mut col) = (0usize, col0);
    let mut current: Option<(usize, u8)> = None;
    for ch in chars {
        if ch == '\n' || ch == '\r' {
            break;
        }
        let v = paint.get(byte).copied().unwrap_or(0);
        match current {
            Some((_, cv)) if cv == v => {}
            _ => {
                if let Some((s, cv)) = current
                    && let Some(hl) = Highlight::from_u8(cv)
                {
                    spans.push((s, col, hl));
                }
                current = Some((col, v));
            }
        }
        byte += ch.len_utf8();
        col += 1;
    }
    if let Some((s, cv)) = current
        && let Some(hl) = Highlight::from_u8(cv)
    {
        spans.push((s, col, hl));
    }
    spans
}

/// Colore une chaîne qui contient un autre langage (`lang`) : ce qui y est encore « chaîne »
/// prend les couleurs de ce langage, comme dans un fichier de ce type ; les zones interpolées
/// gardent les leurs. `paint` couvre les octets à partir de `start_byte`.
fn paint_injection(paint: &mut [u8], start_byte: usize, rope: &Rope, node: Node, text: &str, lang: Language) {
    let a = node.start_byte();
    let end_byte = start_byte + paint.len();
    let (ca, cb) = string_content(text);
    let holes = crate::inject::holes(node, |i| rope.get_byte(i));
    let rel: Vec<Range<usize>> = holes.iter().filter_map(|h| {
        let (s, e) = (h.start.max(a + ca), h.end.min(a + cb));
        (s < e).then(|| s - a - ca..e - a - ca)
    }).collect();
    // Dans un nowdoc ou une chaîne entre apostrophes de PHP, `\"` n'est pas un échappement, mais
    // l'y masquer ne change rien à l'analyse d'un balisage.
    let masked = crate::inject::mask(&text[ca..cb], &rel, lang, !text.starts_with("<<<"));
    let spans = crate::inject::spans(lang, &masked);
    let string = Highlight::String as u8;
    let in_hole = |i: usize| holes.iter().any(|h| h.contains(&i));
    // Le texte de la chaîne devient du texte ordinaire, puis les jetons du langage s'y peignent.
    let (sa, sb) = ((a + ca).max(start_byte), (a + cb).min(end_byte));
    if sa >= sb {
        return;
    }
    for i in sa..sb {
        if paint[i - start_byte] == string && !in_hole(i) {
            paint[i - start_byte] = 0;
        }
    }
    for &(s, e, hl) in spans.iter() {
        let (s, e) = ((a + ca + s as usize).max(sa), (a + ca + e as usize).min(sb));
        for i in s..e {
            if paint[i - start_byte] == 0 && !in_hole(i) {
                paint[i - start_byte] = hl as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un fichier moyen passé sur un autre fil après une analyse lente revient sur place quand
    /// ses analyses redeviennent rapides (FAST_STREAK de suite), au lieu d'y rester.
    #[test]
    fn a_medium_file_comes_back_from_the_other_thread() {
        let mut text = String::from("<?php\n");
        while text.len() < 48 * 1024 {
            text.push_str("function f() { return [1, 2, 3]; }\n");
        }
        text.push_str("// fin\n");
        let mut rope = Rope::from_str(&text);
        let mut syntax = Syntax::new(Language::Php, &rope).unwrap();
        // Comme après une analyse lente (machine chargée, reprise sur erreur).
        syntax.slow = true;
        let mut async_parses = 0;
        // Des essais de reste : sur une machine chargée, une analyse rapide peut dépasser
        // FAST_REPARSE en heure réelle (la série repart alors de zéro).
        let mut back = false;
        for _ in 0..300 {
            // Une lettre de plus dans le commentaire de la fin.
            let at = rope.len_bytes() - 1;
            let row = rope.len_lines() - 2;
            let col = at - rope.line_to_byte(row);
            rope.insert(rope.byte_to_char(at), "x");
            let p = |c| tree_sitter::Point { row, column: c };
            syntax.edit(&InputEdit { start_byte: at, old_end_byte: at, new_end_byte: at + 1, start_position: p(col), old_end_position: p(col), new_end_position: p(col + 1) });
            syntax.reparse(&rope);
            assert!(syntax.job.is_some(), "analysé sur place alors que lent");
            async_parses += 1;
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !syntax.poll(&rope) {
                assert!(std::time::Instant::now() < until, "analyse jamais rendue");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            // Revenu : la suivante se fait sur place (elle peut le renvoyer sur l'autre fil si
            // la machine est assez chargée pour qu'elle dépasse SLOW_REPARSE, sans importance ici).
            if !syntax.slow {
                back = true;
                syntax.reparse(&rope);
                assert!(syntax.job.is_none(), "analysé sur place");
                break;
            }
        }
        assert!(back, "toujours sur l'autre fil après {async_parses} analyses");
        assert!(async_parses >= FAST_STREAK as usize, "{async_parses}");
        assert!(syntax.tree().is_some_and(|t| !t.root_node().has_error()));
    }

    /// Une analyse sur place qui dépasse son budget (un guillemet ouvert dans un gros fichier
    /// Python : reprise sur erreur jusqu'au bout du fichier) est abandonnée et refaite sur un
    /// autre fil : l'arbre adopté est celui d'une analyse complète du texte, et l'analyseur,
    /// remis à zéro, analyse ensuite sur place un arbre exact.
    #[test]
    fn a_reparse_over_budget_finishes_on_another_thread() {
        let mut text = String::from("class T:\n");
        while text.len() < 64 * 1024 {
            text.push_str("    def test_x(self):\n        self.assertEqual(response.status_code, \"ok\")\n");
        }
        let mut rope = Rope::from_str(&text);
        let mut syntax = Syntax::new(Language::Python, &rope).unwrap();
        let full = |rope: &Rope| Syntax::new(Language::Python, rope).unwrap().tree().unwrap().root_node().to_sexp();
        // Insère `s` au début de la ligne `row`.
        let insert = |rope: &mut Rope, syntax: &mut Syntax, row: usize, s: &str| {
            let at = rope.line_to_byte(row);
            rope.insert(rope.byte_to_char(at), s);
            let p = |c| tree_sitter::Point { row, column: c };
            syntax.edit(&InputEdit { start_byte: at, old_end_byte: at, new_end_byte: at + s.len(), start_position: p(0), old_end_position: p(0), new_end_position: p(s.len()) });
        };
        // Budget nul : toute analyse sur place s'arrête aussitôt.
        syntax.budget = std::time::Duration::ZERO;
        insert(&mut rope, &mut syntax, 2, "        x = '");
        syntax.reparse(&rope);
        assert!(syntax.job.is_some(), "analysé sur place malgré le budget");
        assert!(syntax.slow);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !syntax.poll(&rope) {
            assert!(std::time::Instant::now() < until, "analyse jamais rendue");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(syntax.tree().unwrap().root_node().to_sexp(), full(&rope));
        // Le budget rendu, de retour sur place : l'analyseur repart de l'arbre, pas de
        // l'analyse arrêtée.
        syntax.budget = std::time::Duration::from_secs(60);
        syntax.slow = false;
        insert(&mut rope, &mut syntax, 5, "        y = 1\n");
        syntax.reparse(&rope);
        assert!(syntax.job.is_none(), "analysé sur un autre fil");
        assert_eq!(syntax.tree().unwrap().root_node().to_sexp(), full(&rope));
        // Un petit fichier n'a pas de budget : toujours sur place.
        let small = Rope::from_str("x = 1\n");
        let mut s2 = Syntax::new(Language::Python, &small).unwrap();
        s2.budget = std::time::Duration::ZERO;
        let mut small = small;
        small.insert(0, "'");
        s2.edit(&InputEdit { start_byte: 0, old_end_byte: 0, new_end_byte: 1, start_position: tree_sitter::Point { row: 0, column: 0 }, old_end_position: tree_sitter::Point { row: 0, column: 0 }, new_end_position: tree_sitter::Point { row: 0, column: 1 } });
        s2.reparse(&small);
        assert!(s2.job.is_none() && !s2.slow);
        assert_eq!(s2.tree().unwrap().root_node().to_sexp(), full(&small));
    }

    /// La requête réduite aux chaînes trouve exactement les mêmes chaînes SQL que la requête de
    /// coloration entière (chaînes imbriquées, interpolées, heredoc, nowdoc, concaténées).
    #[test]
    fn sql_strings_reduced_query_matches_highlights() {
        let cases = [
            (Language::Php, "<?php\n$a = \"SELECT * FROM t WHERE id = $id\";\n$b = 'UPDATE t SET x = 1 WHERE y = 2';\n$c = <<<SQL\nSELECT a FROM b WHERE c = {$d}\nSQL;\n$e = <<<'SQL'\nDELETE FROM t WHERE 1\nSQL;\n$f = 'SELECT x FROM y WHERE ' . $w;\nf(\"INSERT INTO t VALUES (%s)\", 'abc', \"x\");\n$g = \"SELECT {$h['k']} FROM t\";\n"),
            (Language::JavaScript, "const q = `SELECT * FROM t WHERE id = ${id}`;\nlet r = 'DELETE FROM t WHERE a = 1' + x;\nf(\"UPDATE t SET a = 1 WHERE b\");\n"),
            (Language::Python, "q = f\"SELECT * FROM t WHERE id = {i}\"\nr = 'INSERT INTO t VALUES (1)'\ns = \"\"\"\nSELECT a\nFROM b WHERE c\n\"\"\"\n"),
        ];
        for (lang, src) in cases {
            let rope = Rope::from_str(src);
            let syntax = Syntax::new(lang, &rope).unwrap();
            let tree = syntax.tree().unwrap();
            let full = format!("{:?}", sql_strings_with(syntax.config, &syntax.config.highlights, tree, &rope));
            let reduced = syntax.config.strings().expect("requête réduite");
            assert_eq!(format!("{:?}", sql_strings_with(syntax.config, reduced, tree, &rope)), full, "{lang:?}");
            assert!(full.matches("content").count() >= 2, "{lang:?} {full}");
        }
    }
    use crate::Document;

    #[test]
    fn sql_string_needs_more_than_a_verb() {
        for no in ["'update'", "\"UPDATE\"", "'Update failed'", "'select'", "'show'", "'drop'", "'create'"] {
            assert!(!is_sql_string(no), "{no}");
        }
        for yes in ["'UPDATE t SET a = 1'", "\"UPDATE \"", "'update `users` set x = 2 where id = 1'", "'SELECT * FROM t'", "'DELETE FROM t'", "'SHOW TABLES'", "<<<SQL\nUPDATE t\nSET a = 1\nSQL"] {
            assert!(is_sql_string(yes), "{yes}");
        }
    }

    #[test]
    fn sql_string_is_not_a_sentence() {
        // Des phrases qui commencent par un verbe du SQL.
        for no in [
            "'With duplicates'",
            "'  with a comment'",
            "\"\"\"Create an instance of the parser.\"\"\"",
            "'Drop files here'",
            "'Explain why'",
            "'Select the file to import'",
            "'Delete from schedule'",
            "'Select at least 2 columns for an update'",
            "'Alter the settings'",
            "\"Select records that has ids (id => value)\"",
            "'Select mode for config (FAST, NORMAL)'",
            "'Select at least one departure point (A) and one arrival point (B)'",
            "\"\"\" Select result of rules that minimizes objective\n\n    taken from the list (a, b)\"\"\"",
            "'SELECT … or :command'",
        ] {
            assert!(!is_sql_string(no), "{no}");
        }
        for yes in [
            "'WITH t AS (SELECT 1) SELECT * FROM t'",
            "'with recursive r(n) as (select 1) select n from r'",
            "'CREATE TABLE t (a INT)'",
            "'create or replace view v as select 1'",
            "'DROP TABLE IF EXISTS t'",
            "'ALTER TABLE t ADD b INT'",
            "'EXPLAIN SELECT 1'",
            "'Select * from t'",
            "'SELECT id FROM users'",
            "'select the_file from imports'",
            "'SELECT 1 AS one'",
            "'SELECT a IS NOT NULL'",
            "'SELECT NOW(), LAST_INSERT_ID()'",
        ] {
            assert!(is_sql_string(yes), "{yes}");
        }
    }

    #[test]
    fn sql_strings_read_escapes_and_fragments() {
        let one = |lang: Language, src: &str| {
            let d = Document::new(src, lang);
            let q = d.sql_strings();
            assert_eq!(q.len(), 1, "{src}");
            let q = q.into_iter().next().unwrap();
            (q.escapes.iter().map(|e| src[e.clone()].to_string()).collect::<Vec<_>>(), q.holes.len(), q.partial)
        };
        // PHP entre apostrophes : `\'` et `\\` sont des échappements, `\n` non.
        assert_eq!(one(Language::Php, "<?php $a = 'SELECT a FROM t WHERE b <> \\'\\' AND c = \\\\ AND d = \\n';"), (vec!["\\'".into(), "\\'".into(), "\\\\".into()], 0, false));
        // PHP entre guillemets, Python, JavaScript : les nœuds de la grammaire.
        assert_eq!(one(Language::Php, "<?php $a = \"SELECT a FROM t WHERE b = \\\"x\\\"\";").0.len(), 2);
        assert_eq!(one(Language::Python, "a = 'SELECT a FROM t WHERE b = \\'x\\''\n").0.len(), 2);
        // JavaScript : le texte d'une chaîne n'est pas un trou.
        assert_eq!(one(Language::JavaScript, "const a = 'SELECT a FROM t WHERE b = \\'x\\'';\n"), (vec!["\\'".into(), "\\'".into()], 0, false));
        assert_eq!(one(Language::JavaScript, "const a = `SELECT a FROM t WHERE b = ${x}`;\n").1, 1);
        // Morceau à compléter : partiel.
        assert!(one(Language::Php, "<?php $p = 'INSERT INTO t (a, b) VALUES ';").2);
        assert!(one(Language::Php, "<?php $p = 'SELECT a FROM t WHERE';").2);
        assert!(one(Language::Php, "<?php $p = 'UPDATE ';").2);
        assert!(!one(Language::Php, "<?php $p = 'SELECT a FROM t FOR UPDATE';").2);
        assert!(one(Language::Php, "<?php $p = 'INSERT INTO t (a, b)';").2);
        assert!(!one(Language::Php, "<?php $p = 'INSERT INTO t (a, b) VALUES (1, 2)';").2);
        // Le texte d'une chaîne interpolée n'est pas lu à part.
        assert!(Document::new("<?php $m = \"$n SELECT * (x $y)\";", Language::Php).sql_strings().is_empty());
    }

    /// La catégorie du caractère où commence `needle` (n-ième occurrence) à la ligne `line`.
    fn hl_at(d: &Document, line: usize, needle: &str, nth: usize) -> Option<Highlight> {
        let text = d.line_text(line).to_string();
        let byte = text.match_indices(needle).nth(nth).unwrap_or_else(|| panic!("{needle} absent de {text}")).0;
        let col = text[..byte].chars().count();
        d.highlight_lines(line..line + 1)[0].iter().find(|s| s.0 <= col && col < s.1).map(|s| s.2)
    }

    #[test]
    fn html_in_php_heredoc_with_interpolation() {
        let src = "<?php\n$h = <<<HTML\n<div class=\"box\" id=\"{$a['k']}\">Bonjour $name</div>\n<!-- note -->\nHTML;\n$n = <<<'HTM'\n<p>{$x}</p>\nHTM;\n";
        let d = Document::new(src, Language::Php);
        assert_eq!(hl_at(&d, 2, "div", 0), Some(Highlight::Tag));
        assert_eq!(hl_at(&d, 2, "<", 0), Some(Highlight::HtmlDelimiter));
                assert_eq!(hl_at(&d, 2, "box", 0), Some(Highlight::HtmlValue));
        assert_eq!(hl_at(&d, 2, "class", 0), Some(Highlight::HtmlAttribute));
        assert_eq!(hl_at(&d, 2, "$a", 0), Some(Highlight::PhpVariable));
        assert_eq!(hl_at(&d, 2, "'k'", 0), Some(Highlight::String), "la clé reste une chaîne PHP");
        assert_eq!(hl_at(&d, 2, "Bonjour", 0), None, "texte ordinaire, comme dans un .html");
        assert_eq!(hl_at(&d, 2, "$name", 0), Some(Highlight::PhpVariable));
        assert_eq!(hl_at(&d, 2, "div", 1), Some(Highlight::Tag), "la balise fermante après une variable");
        assert_eq!(hl_at(&d, 3, "note", 0), Some(Highlight::Comment));
        assert_eq!(hl_at(&d, 6, "p", 0), Some(Highlight::Tag), "nowdoc <<<'HTM'");
    }

    #[test]
    fn html_in_ordinary_strings() {
        let d = Document::new("<?php\n$x = '<div class=\"x\">';\n$y = \"<a href=\\\"#\\\">$t</a>\";\n", Language::Php);
        assert_eq!(hl_at(&d, 1, "div", 0), Some(Highlight::Tag));
        assert_eq!(hl_at(&d, 1, "class", 0), Some(Highlight::HtmlAttribute));
        assert_eq!(hl_at(&d, 1, "'", 0), Some(Highlight::String), "les guillemets restent des guillemets");
        assert_eq!(hl_at(&d, 2, "a href", 0), Some(Highlight::Tag));
        assert_eq!(hl_at(&d, 2, "href", 0), Some(Highlight::HtmlAttribute));
        assert_eq!(hl_at(&d, 2, "$t", 0), Some(Highlight::PhpVariable));

        let d = Document::new("const t = `<li class=\"a\">${item}</li>`;\nconst c = css`a { color: red; }`;\n", Language::JavaScript);
        assert_eq!(hl_at(&d, 0, "li", 0), Some(Highlight::Tag));
        assert_eq!(hl_at(&d, 0, "class", 0), Some(Highlight::HtmlAttribute));
        assert_ne!(hl_at(&d, 0, "item", 0), Some(Highlight::Tag));
        assert_ne!(hl_at(&d, 0, "item", 0), None);
        assert_eq!(hl_at(&d, 0, "li", 1), Some(Highlight::Tag));
        assert_eq!(hl_at(&d, 1, "color", 0), Some(Highlight::Property));

        let d = Document::new("s = \"<p>x</p>\"\nr = r#\"<b>y</b>\"#\n", Language::Python);
        assert_eq!(hl_at(&d, 0, "p", 0), Some(Highlight::Tag));
        let d = Document::new("let r = r#\"<b>y</b>\"#;\n", Language::Rust);
        assert_eq!(hl_at(&d, 0, "b>", 0), Some(Highlight::Tag));
    }

    #[test]
    fn other_heredoc_languages() {
        let d = Document::new("<?php\n$c = <<<CSS\nbody { color: red; }\nCSS;\n$j = <<<JSON\n{\"a\": 1}\nJSON;\n$s = <<<JS\nconst a = 1;\nJS;\n", Language::Php);
        assert_eq!(hl_at(&d, 2, "color", 0), Some(Highlight::Property));
        assert_eq!(hl_at(&d, 5, "1", 0), Some(Highlight::Number));
        assert_eq!(hl_at(&d, 8, "const", 0), Some(Highlight::Keyword));
    }

    #[test]
    fn strings_that_are_not_markup_stay_strings() {
        let d = Document::new("<?php\n$c = 'a < b'; $d = \"<=\"; $e = 'Option<T> attendu'; $f = <<<EOT\nBonjour <\nEOT;\n", Language::Php);
        for (line, needle) in [(1, "a <"), (1, " b'"), (1, "<="), (1, "T>"), (2, "Bonjour")] {
            assert_eq!(hl_at(&d, line, needle, 0), Some(Highlight::String), "{needle}");
        }
        // Un fichier HTML ne réinjecte pas du HTML dans ses valeurs d'attribut.
        let d = Document::new("<p title=\"<b>x</b>\">y</p>", Language::Html);
        assert_eq!(hl_at(&d, 0, "b>", 0), Some(Highlight::HtmlValue));
    }

    #[test]
    fn css_and_js_inside_html() {
        let src = "<style>\nbody { color: red; }\n</style>\n<script>\nconst a = 1;\n</script>\n<p style=\"margin: 0\" onclick=\"go(1)\" title=\"x\">t</p>\n<script type=\"text/template\">const b</script>\n";
        let d = Document::new(src, Language::Html);
        assert_eq!(hl_at(&d, 1, "color", 0), Some(Highlight::Property));
        assert_eq!(hl_at(&d, 4, "const", 0), Some(Highlight::Keyword));
        assert_eq!(hl_at(&d, 4, "1", 0), Some(Highlight::Number));
        assert_eq!(hl_at(&d, 6, "margin", 0), Some(Highlight::Property));
        assert_eq!(hl_at(&d, 6, "go", 0), Some(Highlight::Variable), "comme dans un .js");
        assert_eq!(hl_at(&d, 6, "1)", 0), Some(Highlight::Number));
        assert_eq!(hl_at(&d, 6, "x\"", 0), Some(Highlight::HtmlValue), "un attribut ordinaire reste une valeur");
        assert_ne!(hl_at(&d, 7, "const", 0), Some(Highlight::Keyword), "<script type=\"text/template\">");
        // Même chose dans du HTML écrit dans une chaîne PHP.
        let d = Document::new("<?php\n$h = <<<HTML\n<div style=\"color: {$c}\" onclick=\"go($id)\"></div>\n<script>let x = 2;</script>\nHTML;\n", Language::Php);
        assert_eq!(hl_at(&d, 2, "color", 0), Some(Highlight::Property));
        assert_eq!(hl_at(&d, 2, "$c", 0), Some(Highlight::PhpVariable));
        assert_eq!(hl_at(&d, 2, "go", 0), Some(Highlight::Variable));
        assert_eq!(hl_at(&d, 2, "$id", 0), Some(Highlight::PhpVariable));
        assert_eq!(hl_at(&d, 3, "let", 0), Some(Highlight::Keyword));
    }

    #[test]
    fn every_grammar_loads_and_colors() {
        let samples: &[(Language, &str)] = &[
            (Language::Php, "<?php $a = 1;"),
            (Language::Python, "def f(): return 1"),
            (Language::JavaScript, "const a = `x ${b}`;"),
            (Language::TypeScript, "interface A { b: string }"),
            (Language::Tsx, "const a = <div>{b}</div>;"),
            (Language::Css, "a { color: red; }"),
            (Language::Html, "<p class=\"a\">x</p>"),
            (Language::Rust, "fn main() { let a = 1; }"),
            (Language::Bash, "echo \"$HOME\" # c"),
            (Language::Json, "{\"a\": 1}"),
            (Language::Yaml, "a: 1 # c"),
            (Language::Toml, "[a]\nb = 1"),
            (Language::Sql, "SELECT a FROM b WHERE c = 1;"),
            (Language::Xml, "<a b=\"c\">d</a>"),
            (Language::Ini, "[s]\nk = v"),
            (Language::Properties, "a.b = c"),
            (Language::Nginx, "server { listen 80; }"),
            (Language::Pascal, "program a; begin end."),
            (Language::Lua, "local a = 1 -- c"),
        ];
        for (lang, text) in samples {
            assert!(config(*lang).is_some(), "grammaire de {lang:?}");
            assert!(grammar(*lang).is_some(), "grammaire seule de {lang:?}");
            let d = Document::new(text, *lang);
            let hl = d.highlight_lines(0..d.len_lines());
            assert!(hl.iter().any(|l| !l.is_empty()), "aucune couleur pour {lang:?}");
        }
    }
}

/// La grammaire PHP (pour analyser un fichier hors document, sur un autre fil).
pub fn php_language() -> tree_sitter::Language {
    tree_sitter_php::LANGUAGE_PHP.into()
}

/// Donne la catégorie `hl` à la seule colonne `col` des tranches (triées, sans chevauchement).
fn overlay(spans: &mut Vec<(usize, usize, Highlight)>, col: usize, hl: Highlight) {
    let i = spans.partition_point(|s| s.1 <= col);
    match spans.get(i).copied() {
        Some((a, e, old)) if a <= col => {
            let mut parts = Vec::with_capacity(3);
            if a < col {
                parts.push((a, col, old));
            }
            parts.push((col, col + 1, hl));
            if col + 1 < e {
                parts.push((col + 1, e, old));
            }
            spans.splice(i..i + 1, parts);
        }
        _ => spans.insert(i, (col, col + 1, hl)),
    }
}
