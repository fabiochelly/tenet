//! La bibliothèque C de tree-sitter avec mimalloc comme allocateur, comme dans l'application
//! (`tree_sitter_allocator` dans tenet-app/src/main.rs) : chaque grammaire analyse, réanalyse
//! après modification, colore et libère sans erreur. Processus à part : l'allocateur est global.

use std::ffi::c_void;
use tenet_core::Document;
use tenet_core::history::Kind;
use tenet_core::language::Language;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

unsafe extern "C" {
    fn mi_malloc(size: usize) -> *mut c_void;
    fn mi_calloc(count: usize, size: usize) -> *mut c_void;
    fn mi_realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn mi_free(p: *mut c_void);
}

#[test]
fn every_grammar_with_mimalloc() {
    // SAFETY: aucune allocation de tree-sitter n'existe encore dans ce processus.
    unsafe {
        tree_sitter::set_allocator(Some(tree_sitter::Allocator { malloc: mi_malloc, calloc: mi_calloc, realloc: mi_realloc, free: mi_free }));
    }
    let samples: &[(Language, &str)] = &[
        (Language::Php, "<?php\nclass A { function f($x) { $s = \"SELECT * FROM t WHERE id = $x\"; return <<<HTML\n<div class=\"a\">{$x}</div>\nHTML; } }\n"),
        (Language::Python, "def f(x):\n    s = f\"{x!r}\"\n    return [i for i in range(x)]\n"),
        (Language::JavaScript, "const f = (x) => html`<p>${x}</p>`;\nclass B extends A {}\n"),
        (Language::TypeScript, "function f<T>(x: T): T { return x; }\ninterface I { a: number }\n"),
        (Language::Tsx, "const C = () => <div className=\"a\">{1}</div>;\n"),
        (Language::Css, ".a { color: #fff; } @media (max-width: 1px) { .b { margin: 0 } }\n"),
        (Language::Html, "<html><style>.a{color:red}</style><script>let x = 1;</script><p onclick=\"f()\">x</p></html>\n"),
        (Language::Rust, "fn main() { let s = r#\"x\"#; println!(\"{s}\"); }\n"),
        (Language::Bash, "for i in 1 2; do echo \"$i\" <<EOF\nx\nEOF\ndone\n"),
        (Language::Json, "{\"a\": [1, 2, {\"b\": null}]}\n"),
        (Language::Yaml, "a:\n  - b: 1\n  - |\n    texte\n"),
        (Language::Toml, "[a]\nb = \"c\"\n[[d]]\ne = 1\n"),
        (Language::Sql, "SELECT a, b FROM t JOIN u ON t.id = u.id WHERE a > 1;\n"),
        (Language::Xml, "<?xml version=\"1.0\"?><a b=\"c\"><![CDATA[x]]></a>\n"),
        (Language::Ini, "[s]\nk = v\n"),
        (Language::Properties, "a.b = c\n"),
        (Language::Nginx, "server { listen 80; location / { root /x; } }\n"),
        (Language::Pascal, "program P; begin writeln('x'); end.\n"),
        (Language::Lua, "local function f(x) return x .. 'a' end\n"),
    ];
    for round in 0..3 {
        for &(lang, text) in samples {
            let mut doc = Document::new(&text.repeat(50), lang);
            for k in 0..20 {
                let at = (k * 37) % doc.rope.len_chars();
                doc.apply(vec![(at..at, "x(\"y\n".into())], Kind::Other);
                let _ = doc.highlight_lines(0..doc.len_lines().min(80));
                if k % 5 == 4 {
                    let end = doc.rope.len_chars().min(at + 6);
                    doc.apply(vec![(at..end, String::new())], Kind::Other);
                }
            }
            let _ = doc.outline();
            let _ = doc.syntax_errors();
            assert!(doc.tree().is_some() || lang == Language::Plain, "{lang:?} (tour {round}) : pas d'arbre");
            drop(doc);
        }
    }
}
