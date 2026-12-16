//! Fichiers pathologiques : imbrications profondes (JSON généré, JavaScript minifié, tableaux
//! PHP, `a + b + c + …` que Tree-sitter lit comme un arbre aussi profond). Aucun parcours ne
//! doit faire déborder la pile : chaque point d'entrée tourne ici sur un fil à la pile courte.
//!
//! 500 niveaux sur 128 Ko de pile : une récursion par niveau déborderait dès que chaque appel
//! prend plus de 260 octets, ce que fait n'importe quelle fonction de parcours (sans
//! optimisation). Plus profond, le test devient lent sans rien prouver de plus : bien des
//! analyses remontent l'arbre par `Node::parent`, qui repart de la racine (temps quadratique).
//! `TORTURE_N=20000` le lance plus profond, `TORTURE_ONLY=json` sur une partie des entrées.
//! Les tests `deep_tests` des modules couvrent chaque correction à 20 000 niveaux.
//!
//! Long (près de deux minutes en débogage) : lancé à la demande, par
//! `cargo test -p tenet-core deep_torture -- --ignored`.

use std::ops::Range;

use crate::{Document, Language};

/// Niveaux d'imbrication (et termes des chaînes).
static N: std::sync::LazyLock<usize> = std::sync::LazyLock::new(|| std::env::var("TORTURE_N").ok().and_then(|v| v.parse().ok()).unwrap_or(500));

fn nest(open: &str, inner: &str, close: &str) -> String {
    format!("{}{inner}{}", open.repeat(*N), close.repeat(*N))
}

fn chain(first: &str, rest: &str) -> String {
    format!("{first}{}", rest.repeat(*N))
}

/// Les entrées : (nom, langage, texte).
fn inputs() -> Vec<(String, Language, String)> {
    let mut v: Vec<(String, Language, String)> = Vec::new();
    let mut add = |name: &str, lang: Language, text: String| v.push((name.to_string(), lang, text));

    // Formes génériques, pour chaque langage qui a une grammaire.
    for lang in [
        Language::Php,
        Language::Python,
        Language::JavaScript,
        Language::TypeScript,
        Language::Tsx,
        Language::Css,
        Language::Html,
        Language::Rust,
        Language::Bash,
        Language::Json,
        Language::Yaml,
        Language::Toml,
        Language::Sql,
        Language::Xml,
        Language::Lua,
        Language::Markdown,
        Language::Http,
    ] {
        let pre = if lang == Language::Php { "<?php\n" } else { "" };
        add("parenthèses", lang, format!("{pre}x = {};\n", nest("(", "1", ")")));
        add("crochets", lang, format!("{pre}x = {};\n", nest("[", "1", "]")));
        add("accolades", lang, format!("{pre}{}\n", nest("{", "x", "}")));
        add("crochets sur des lignes", lang, format!("{pre}{}\n", nest("[\n", "1", "]\n")));
    }

    // JSON.
    add("json objets", Language::Json, nest("{\"a\":", "1", "}"));
    add("json mêlé", Language::Json, nest("[{\"a\":\n", "1", "}]"));

    // PHP.
    let php = |body: String| format!("<?php\n{body}\n");
    add("php parenthèses", Language::Php, php(format!("$x = {};\ndefine('A', {});\nif ({}) {{ $y = 1; }} else {{ $y = 2; }}", nest("(", "1", ")"), nest("(", "1", ")"), nest("(", "$a == 1", ")"))));
    add("php concaténation", Language::Php, php(format!("$sql = {};\n$db->query($sql);\n$r = {};\necho $r;\n$s = {};", chain("'SELECT a'", " . $b . 'c'"), chain("$_GET['x']", " . 'a'"), chain("\"x\"", " . \"y\""))));
    add("php somme", Language::Php, php(format!("$x = {};\nif ({}) {{}}", chain("$a", " + $a"), chain("$a", " && $a"))));
    add("php tableaux", Language::Php, php(format!("$a = {};\n$b = {};\n$c = {};", nest("[", "1", "]"), nest("array(", "1", ")"), nest("['k' => ", "1", "]"))));
    add("php méthodes", Language::Php, php(format!("$a = new A();\n$b = {};\nclass A {{ function b(): A {{ return $this; }} }}", chain("$a", "->b()"))));
    add("php statiques", Language::Php, php(format!("$b = {};", chain("A::b()", "->c()"))));
    add("php else if", Language::Php, php(format!("{} {{ }}", chain("if ($a) { }", " else if ($a) { }"))));
    add("php elseif", Language::Php, php(format!("{} {{ }}", chain("if ($a) { }", " elseif ($a) { }"))));
    add("php fermetures fléchées", Language::Php, php(format!("$x = new A();\n$f = {}$x->y;", "fn() => ".repeat(*N))));
    add("php fermetures", Language::Php, php(format!("$x = new A();\n$f = {};", nest("function () use ($x) { return ", "$x->y", "; }"))));
    add("php indices", Language::Php, php(format!("$v = {};\n$w = $v;", chain("$a", "[0]"))));
    add("php blocs", Language::Php, php(format!("function f($a) {{ {} }}", nest("if ($a) { ", "$a->b();", " }"))));
    add("php appels", Language::Php, php(format!("$x = {};", nest("f(", "1", ")"))));
    add("php négations", Language::Php, php(format!("if ({}$a) {{ }} else {{ }}", "!".repeat(*N))));
    add("php ternaires", Language::Php, php(format!("$x = {}1;", "$a ? 1 : (".repeat(*N))));
    add("php conversions", Language::Php, php(format!("$x = {}$a;", "(string)".repeat(*N))));
    add("php html", Language::Php, format!("<?php $a = 1; ?>{}", nest("<div>", "x", "</div>")));
    add("php heredoc", Language::Php, php(format!("$h = <<<HTML\n{}\nHTML;\n$c = <<<CSS\n{}\nCSS;", nest("<div>", "x", "</div>"), nest("a { ", "color: red;", " }"))));

    // JavaScript et TypeScript.
    for lang in [Language::JavaScript, Language::TypeScript, Language::Tsx] {
        add("js somme", lang, format!("const x = {};\nconst s = {};", chain("a", " + a"), chain("'a'", " + b + 'c'")));
        add("js rappels", lang, format!("f({});", nest("function () { f(", "1", "); }")));
        add("js fléchées", lang, format!("const f = {}x;", "() => ".repeat(*N)));
        add("js objets", lang, format!("const o = {};", nest("{a: ", "1", "}")));
        add("js méthodes", lang, format!("const b = {};", chain("a", ".b()")));
        add("js membres", lang, format!("const b = {};", chain("a", ".b")));
        add("js else if", lang, chain("if (a) { }", " else if (a) { }"));
        add("js blocs", lang, format!("function f(a) {{ {} }}", nest("if (a) { ", "a.b();", " }")));
        add("js gabarits", lang, format!("const t = {};", nest("`${", "x", "}`")));
        add("js ternaires", lang, format!("const x = {}1;", "a ? 1 : ".repeat(*N)));
        add("js négations", lang, format!("if ({}a) {{ }} else {{ }}", "!".repeat(*N)));
    }
    add("tsx balises", Language::Tsx, format!("const x = {};", nest("<div>", "x", "</div>")));
    add("ts génériques", Language::TypeScript, format!("let x: {};", nest("Array<", "number", ">")));

    // Python.
    add("python somme", Language::Python, format!("x = {}\n", chain("a", " + a")));
    add("python listes", Language::Python, format!("x = {}\n", nest("[", "1", "]")));
    add("python appels", Language::Python, format!("x = {}\n", nest("f(", "1", ")")));
    add("python lambdas", Language::Python, format!("f = {}x\n", "lambda: ".repeat(*N)));
    add("python attributs", Language::Python, format!("x = {}\n", chain("a", ".b")));
    add("python méthodes", Language::Python, format!("x = {}\n", chain("a", ".b()")));
    add("python indices", Language::Python, format!("x = {}\n", chain("a", "[0]")));
    add("python négations", Language::Python, format!("if {}a:\n    pass\nelse:\n    pass\n", "not ".repeat(*N)));

    // CSS.
    add("css imbriqué", Language::Css, nest("a { ", "color: red;", " }"));
    add("css media", Language::Css, nest("@media (x) { ", "a { color: red; }", " }"));
    add("css fonctions", Language::Css, format!("a {{ width: {}; }}", nest("calc(", "1px", ")")));

    // HTML et XML.
    add("html div", Language::Html, nest("<div>", "x", "</div>"));
    add("html styles", Language::Html, nest("<div style=\"color: red\" onclick=\"go(1)\">", "<script>f(1)</script><style>a { color: red; }</style>", "</div>"));
    add("html non fermé", Language::Html, "<div>".repeat(*N));
    add("xml", Language::Xml, format!("<?xml version=\"1.0\"?>\n{}", nest("<a x=\"1\">", "t", "</a>")));

    // SQL.
    add("sql sous-requêtes", Language::Sql, format!("SELECT * FROM {} t;", nest("(SELECT * FROM ", "x", ") t")));
    add("sql conditions", Language::Sql, format!("SELECT a FROM t WHERE {};", chain("a = 1", " AND a = 1")));

    // Rust, Lua, Bash, YAML, TOML.
    add("rust somme", Language::Rust, format!("fn f() {{ let x = {}; }}", chain("a", " + a")));
    add("rust blocs", Language::Rust, format!("fn f() {}", nest("{ ", "1", " }")));
    add("lua somme", Language::Lua, format!("local x = {}", chain("a", " + a")));
    add("lua tables", Language::Lua, format!("local x = {}", nest("{", "1", "}")));
    add("bash sous-shells", Language::Bash, nest("$(", "echo", ")"));
    add("yaml flux", Language::Yaml, format!("a: {}\n", nest("[", "1", "]")));
    add("toml tableaux", Language::Toml, format!("a = {}\n", nest("[", "1", "]")));
    add("markdown citations", Language::Markdown, format!("{}x\n", ">".repeat(*N)));
    v
}

/// Quelques positions : début, quarts, milieu (le plus profond d'une imbrication), fin.
fn positions(len: usize) -> Vec<usize> {
    let mut v = vec![0, len / 4, len / 2, len * 3 / 4, len.saturating_sub(1), len];
    v.dedup();
    v
}

/// Tous les points d'entrée sur un texte.
fn torture(name: &str, lang: Language, text: &str) {
    let len = text.len();
    let src = text.as_bytes();
    let mut doc = Document::new(text, lang);
    let lines = doc.len_lines();
    for r in [0..lines.min(40), lines / 2..(lines / 2 + 40).min(lines), lines.saturating_sub(40)..lines] {
        let _ = doc.highlight_lines(r);
    }
    let _ = doc.outline().len();
    let _ = doc.syntax_errors();
    let _ = doc.sql_strings();
    let _ = doc.signatures();
    let _ = doc.calls_in_lines(0..lines);
    let _ = doc.local_marks();
    let _ = doc.separator_lines();
    for line in [0, 1, lines / 2, lines.saturating_sub(2)] {
        let _ = doc.fold_range(line);
        let _ = doc.class_at(line);
        let _ = doc.member_at(line);
    }
    doc.fold_all();
    doc.unfold_all();
    for p in positions(len) {
        let p = p.min(len);
        let _ = doc.matching_pair(p);
        let _ = doc.call_at(p);
        let _ = doc.doc_target(p);
        doc.set_cursor(p, false);
        let _ = doc.intentions();
        for _ in 0..20 {
            if !doc.expand_selection() {
                break;
            }
        }
        doc.set_cursor(p, false);
        doc.goto_member(true);
    }
    let _ = crate::todo::todos(text);
    let _ = crate::index::index_text(lang, text);
    let _ = crate::imports::optimize(lang, text, false);
    let Some(tree) = doc.tree() else { return };
    let root = tree.root_node();
    for line in [0, lines / 2, lines.saturating_sub(1)] {
        let _ = crate::fold::fold_end(&tree, line);
        let _ = crate::fold::enclosing_fold_start(&tree, line);
    }
    let _ = crate::locals::analyze(lang, root, src);
    let _ = crate::usages::file_refs(lang, root, src, &crate::typeinfer::NoTypes);
    let _ = crate::hierarchy::type_decls(lang, root, src);
    let _ = crate::signature::signatures_in(lang, root, src);
    let _ = crate::signature::calls_in(lang, root, src, 0..len);
    let infer = crate::typeinfer::Infer::new(lang, src, &crate::typeinfer::NoTypes);
    for p in positions(len) {
        let _ = infer.symbol_at(root, p);
        let _ = infer.type_at(root, p);
        let _ = crate::signature::doc_target(lang, root, src, p);
        let _ = crate::intentions::available(lang, root, src, p);
        let _ = crate::generate::entries(lang, text, p, &crate::phptypes::NoClasses);
        let sel: Range<usize> = p..(p + 1).min(len);
        let _ = crate::refactor::available(lang, root, src, sel.clone());
        for c in crate::refactor::expression_candidates(lang, root, src, sel.clone()) {
            let _ = crate::refactor::suggest_variable(lang, root, src, c.range.clone());
            let _ = crate::refactor::count_occurrences(lang, root, src, c.range.clone());
        }
        if let Some(lit) = crate::refactor::literal_at(lang, root, src, sel.clone()) {
            let _ = crate::refactor::suggest_constant(lang, root, src, lit.clone());
            let _ = crate::refactor::count_literals(lang, root, src, lit);
        }
        let _ = crate::refactor::inline_variable(lang, root, src, p);
        let _ = crate::refactor::class_to_move(lang, root, src, p);
        let _ = crate::refactor::signature_at(lang, root, src, p);
        let _ = crate::refactor::called_name_at(lang, root, src, p);
    }
    if lang == Language::Php {
        let _ = crate::index::references(text);
        let decls = crate::phpcheck::declarations(root, src);
        struct Look(crate::phpcheck::Decls);
        impl crate::phpcheck::Lookup for Look {
            fn functions(&self, k: &str) -> Vec<&crate::phpcheck::FnInfo> {
                self.0.functions.iter().filter(|f| crate::phpcheck::key(&f.name) == k).collect()
            }
            fn classes(&self, k: &str) -> Vec<&crate::phpcheck::ClassInfo> {
                self.0.classes.iter().filter(|c| crate::phpcheck::key(&c.name) == k).collect()
            }
            fn in_vendor(&self, _: &str) -> bool {
                false
            }
        }
        let _ = crate::phpcheck::check(root, src, &Look(decls));
        let mut out = Vec::new();
        crate::phpflow::check(root, src, true, &mut out);
        let types = crate::phptypes::extract(root, src);
        let db = crate::phptypes::Db::new(&types, &crate::phptypes::NoClasses);
        let inf = crate::phptypes::Infer::new(db, src, root);
        for p in positions(len) {
            let _ = crate::phptypes::complete(text, p, &crate::phptypes::NoClasses);
            let _ = crate::phptypes::type_before(text, p, &crate::phptypes::NoClasses);
            let _ = crate::arraykeys::keys_at(text, &tree, p);
            if let Some(n) = root.descendant_for_byte_range(p, p) {
                let _ = inf.type_of(n, src, p, 0);
            }
        }
    }
    let _ = name;
}

#[test]
#[ignore]
fn pathological_nesting_never_overflows_the_stack() {
    let only = std::env::var("TORTURE_ONLY").ok();
    for (name, lang, text) in inputs() {
        if only.as_ref().is_some_and(|o| !name.contains(o.as_str())) {
            continue;
        }
        eprintln!("torture : {name} ({lang:?}, {} octets)", text.len());
        let label = name.clone();
        std::thread::Builder::new()
            .stack_size(128 << 10)
            .spawn(move || torture(&name, lang, &text))
            .unwrap()
            .join()
            .unwrap_or_else(|_| panic!("{label} : panique"));
    }
}
