//! Génère les bases de documentation intégrées (docs/*.bin) à partir des sources officielles :
//!   cargo run -p tenet-core --example gen_docs -- <phpstorm-stubs> <dossier lib de typescript> <vscode-custom-data/web-data/data>
//! PHP : JetBrains phpstorm-stubs (Apache 2.0) ; JS : déclarations de TypeScript (Apache 2.0) ;
//! CSS et HTML : microsoft/vscode-custom-data (MIT).

use std::path::{Path, PathBuf};

use tenet_core::Language;
use tenet_core::signature::{Param, SigKind, Signature, encode, signatures_in};

const PHP_EXTENSIONS: &[&str] = &[
    "standard",
    "Core",
    "date",
    "pcre",
    "json",
    "mbstring",
    "PDO",
    "mysqli",
    "curl",
    "SPL",
    "ctype",
    "iconv",
    "intl",
    "fileinfo",
    "gd",
    "openssl",
    "session",
    "filter",
    "hash",
    "sodium",
    "zip",
    "xml",
    "dom",
    "SimpleXML",
    "libxml",
    "redis",
    "apcu",
    "bcmath",
    "zlib",
    "Reflection",
    "random",
    "ftp",
    "imap",
    "sockets",
    "exif",
    "xmlreader",
    "xmlwriter",
    "posix",
    "pcntl",
    "calendar",
    "gettext",
    "soap",
    "tokenizer",
    "readline",
    "sqlite3",
    "memcached",
    "imagick",
    "igbinary",
    "msgpack",
    "yaml",
    "uuid",
    "gmp",
];

fn parse(lang: Language, path: &Path) -> Vec<Signature> {
    let Ok(src) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut p = tree_sitter::Parser::new();
    p.set_language(&tenet_core::syntax::ts_language(lang).unwrap()).unwrap();
    let tree = p.parse(&src, None).unwrap();
    signatures_in(lang, tree.root_node(), src.as_bytes())
}

fn files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            files(&p, ext, out);
        } else if p.extension().is_some_and(|e| e == ext) {
            out.push(p);
        }
    }
}

/// Une signature par (conteneur, nom, nombre de paramètres) : les stubs répètent une fonction
/// par version de PHP.
fn dedup(mut v: Vec<Signature>) -> Vec<Signature> {
    let mut seen = std::collections::HashSet::new();
    v.retain(|s| s.container == "extends" || seen.insert((s.container.to_ascii_lowercase(), s.name.to_ascii_lowercase(), s.params.len(), s.kind == SigKind::Property)));
    v
}

fn php(root: &Path) -> Vec<Signature> {
    let mut all = Vec::new();
    for ext in PHP_EXTENSIONS {
        let mut fs = Vec::new();
        files(&root.join(ext), "php", &mut fs);
        for f in fs {
            all.extend(parse(Language::Php, &f));
        }
    }
    dedup(all)
}

fn js(lib: &Path) -> Vec<Signature> {
    let mut names: Vec<String> = std::fs::read_dir(lib)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|n| {
            n.ends_with(".d.ts") && (n == "lib.es5.d.ts" || n == "lib.dom.d.ts" || n == "lib.dom.iterable.d.ts" || (n.starts_with("lib.es20") && !n.contains(".full.") && n.matches('.').count() > 3))
        })
        .collect();
    names.sort();
    let mut all = Vec::new();
    for n in &names {
        let path = lib.join(n);
        all.extend(parse(Language::TypeScript, &path));
        // « declare var Math: Math; » : le type des objets globaux.
        let src = std::fs::read_to_string(&path).unwrap();
        for line in src.lines() {
            // « interface Document extends Node, ParentNode { » : l'héritage, pour les méthodes.
            if let Some(rest) = line.strip_prefix("interface ")
                && let Some((name, parents)) = rest.trim_end_matches('{').trim().split_once(" extends ")
            {
                let parents: Vec<&str> = parents.split(',').map(|p| p.trim().split('<').next().unwrap_or("").trim()).filter(|p| !p.is_empty()).collect();
                all.push(Signature {
                    kind: SigKind::Class,
                    container: "extends".into(),
                    name: name.split('<').next().unwrap_or(name).trim().to_string(),
                    ret: parents.join(","),
                    ..Default::default()
                });
            }
            if let Some(rest) = line.strip_prefix("declare var ")
                && let Some((name, ty)) = rest.trim_end_matches(';').split_once(':')
            {
                let ty = ty.trim();
                if ty.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    all.push(Signature { kind: SigKind::Class, container: "var".into(), name: name.trim().to_string(), ret: ty.to_string(), ..Default::default() });
                }
            }
        }
    }
    eprintln!("js : {} fichiers", names.len());
    dedup(all)
}

fn desc(v: &serde_json::Value) -> String {
    match v.get("description") {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(o) => o.get("value").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        None => String::new(),
    }
}

fn mdn(v: &serde_json::Value) -> String {
    v.get("references").and_then(|r| r.as_array()).and_then(|r| r.first()).and_then(|r| r.get("url")).and_then(|u| u.as_str()).map(|u| format!("\n\n{u}")).unwrap_or_default()
}

fn values(v: &serde_json::Value) -> Vec<Param> {
    v.get("values")
        .and_then(|x| x.as_array())
        .map(|vals| vals.iter().map(|x| Param { name: x["name"].as_str().unwrap_or("").to_string(), doc: desc(x), ..Default::default() }).collect())
        .unwrap_or_default()
}

fn css(data: &Path) -> Vec<Signature> {
    let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(data.join("browsers.css-data.json")).unwrap()).unwrap();
    let mut out = Vec::new();
    for (key, container) in [("properties", "css"), ("atDirectives", "@"), ("pseudoClasses", ":"), ("pseudoElements", "::")] {
        for p in d[key].as_array().unwrap() {
            let name = p["name"].as_str().unwrap_or("").to_string();
            out.push(Signature {
                kind: SigKind::Property,
                container: container.into(),
                name,
                ret: p.get("syntax").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                doc: format!("{}{}", desc(p), mdn(p)),
                params: values(p),
                line: 0,
            });
        }
    }
    out
}

fn html(data: &Path) -> Vec<Signature> {
    let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(data.join("browsers.html-data.json")).unwrap()).unwrap();
    let mut out = Vec::new();
    let attr = |a: &serde_json::Value, container: &str| Signature {
        kind: SigKind::Property,
        container: container.into(),
        name: a["name"].as_str().unwrap_or("").to_string(),
        doc: format!("{}{}", desc(a), mdn(a)),
        ret: a.get("valueSet").and_then(|s| s.as_str()).unwrap_or("").to_string(),
        params: values(a),
        line: 0,
    };
    for t in d["tags"].as_array().unwrap() {
        let tag = t["name"].as_str().unwrap_or("").to_string();
        out.push(Signature { kind: SigKind::Class, container: "html".into(), name: tag.clone(), doc: format!("{}{}", desc(t), mdn(t)), ..Default::default() });
        for a in t.get("attributes").and_then(|a| a.as_array()).into_iter().flatten() {
            out.push(attr(a, &tag));
        }
    }
    for a in d["globalAttributes"].as_array().unwrap() {
        out.push(attr(a, "*"));
    }
    out
}

fn write(name: &str, sigs: &[Signature]) {
    let raw = encode(sigs);
    let packed = miniz_oxide::deflate::compress_to_vec(raw.as_bytes(), 10);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.bin")), &packed).unwrap();
    eprintln!("{name} : {} entrées, {} Ko, {} Ko compressés", sigs.len(), raw.len() / 1024, packed.len() / 1024);
}

fn main() {
    let args: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
    let [stubs, tslib, web] = &args[..] else {
        eprintln!("usage : gen_docs <phpstorm-stubs> <typescript/lib> <vscode-custom-data/web-data/data>");
        std::process::exit(2);
    };
    write("php", &php(stubs));
    write("js", &js(tslib));
    write("css", &css(web));
    write("html", &html(web));
}
