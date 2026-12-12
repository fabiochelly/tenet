//! Les scripts du projet : ceux de package.json (npm, pnpm, yarn ou bun, selon le fichier de
//! verrouillage), de composer.json et les cibles des Makefile. Cherchés à la racine et dans les
//! sous-dossiers proches (monorepos), lancés dans un terminal intégré.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    pub name: String,
    /// npm, pnpm, yarn, bun, composer ou make.
    pub tool: &'static str,
    /// Le dossier où le lancer : celui du fichier qui le déclare.
    pub dir: PathBuf,
    /// Le fichier qui le déclare, et la ligne (comptée depuis 0) de sa déclaration.
    pub file: PathBuf,
    pub line: usize,
    /// Ce qu'il exécute, sur une ligne (pour la liste).
    pub body: String,
}

impl Script {
    /// La commande tapée dans le terminal.
    pub fn command(&self) -> String {
        let name = shell_quote(&self.name);
        match self.tool {
            "composer" => format!("composer run-script {name}"),
            "make" => format!("make {name}"),
            tool => format!("{tool} run {name}"),
        }
    }
}

/// Un nom tel quel s'il ne contient rien que le shell interprète, sinon entre apostrophes.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:/@+=,".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

const DECLARING: [&str; 5] = ["package.json", "composer.json", "Makefile", "makefile", "GNUmakefile"];
/// Dossiers jamais parcourus : dépendances, sorties de compilation, caches.
const SKIPPED: [&str; 12] = ["node_modules", "vendor", "target", "dist", "build", "out", "coverage", "tmp", "var", "cache", "storage", "public"];
const MAX_DEPTH: usize = 2;
const MAX_DIRS: usize = 400;

/// Les fichiers qui déclarent des scripts : à la racine et jusqu'à deux niveaux en dessous.
fn declaring_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![(root.to_path_buf(), 0usize)];
    let mut seen = 0;
    while let Some((dir, depth)) = dirs.pop() {
        seen += 1;
        if seen > MAX_DIRS {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_file() && DECLARING.contains(&name.as_ref()) {
                found.push(entry.path());
            } else if kind.is_dir() && depth < MAX_DEPTH && !name.starts_with('.') && !SKIPPED.contains(&name.as_ref()) {
                subdirs.push(entry.path());
            }
        }
        subdirs.sort();
        dirs.extend(subdirs.into_iter().rev().map(|d| (d, depth + 1)));
    }
    found
}

/// Tous les scripts du projet : ceux de la racine d'abord, puis par dossier.
pub fn discover(root: &Path) -> Vec<Script> {
    let mut files = declaring_files(root);
    files.sort_by_key(|f| (f.parent() != Some(root), f.clone()));
    files
        .iter()
        .filter_map(|f| {
            // Un fichier énorme n'est pas une déclaration de scripts.
            if std::fs::metadata(f).map_or(true, |m| m.len() > 2_000_000) {
                return None;
            }
            let text = std::fs::read_to_string(f).ok()?;
            Some(scripts_in(f, &text, root))
        })
        .flatten()
        .collect()
}

/// Les scripts déclarés dans un fichier (package.json, composer.json ou Makefile), d'après son
/// texte : celui du disque, ou celui de l'éditeur pour les marques de la gouttière.
pub fn scripts_in(path: &Path, text: &str, root: &Path) -> Vec<Script> {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return Vec::new() };
    let dir = path.parent().unwrap_or(root).to_path_buf();
    match name {
        "package.json" => json_scripts(path, text, "scripts", node_tool(&dir, root)),
        "composer.json" => json_scripts(path, text, "scripts", "composer"),
        "Makefile" | "makefile" | "GNUmakefile" => make_targets(path, text),
        _ => Vec::new(),
    }
}

/// Le gestionnaire de paquets JavaScript : celui du fichier de verrouillage le plus proche,
/// en remontant jusqu'à la racine du projet (les monorepos n'en ont qu'un, à la racine).
fn node_tool(dir: &Path, root: &Path) -> &'static str {
    let mut d = Some(dir);
    while let Some(here) = d {
        for (lock, tool) in [("pnpm-lock.yaml", "pnpm"), ("yarn.lock", "yarn"), ("bun.lockb", "bun"), ("bun.lock", "bun"), ("package-lock.json", "npm")] {
            if here.join(lock).is_file() {
                return tool;
            }
        }
        if here == root {
            break;
        }
        d = here.parent();
    }
    "npm"
}

/// Les entrées de l'objet `key` d'un JSON, dans l'ordre du fichier, avec leur ligne.
fn json_scripts(path: &Path, text: &str, key: &str, tool: &'static str) -> Vec<Script> {
    let Ok(serde_json::Value::Object(top)) = serde_json::from_str::<serde_json::Value>(text) else { return Vec::new() };
    let Some(serde_json::Value::Object(scripts)) = top.get(key) else { return Vec::new() };
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    // Les lignes : après celle de la clé, la première qui déclare chaque nom.
    let lines: Vec<&str> = text.lines().collect();
    let quoted_key = format!("\"{key}\"");
    let start = lines.iter().position(|l| l.contains(&quoted_key) && l[l.find(&quoted_key).unwrap() + quoted_key.len()..].trim_start().starts_with(':')).unwrap_or(0);
    let mut out: Vec<Script> = scripts
        .iter()
        .map(|(name, value)| {
            let quoted = format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""));
            let line = lines.iter().enumerate().skip(start).find(|(_, l)| l.trim_start().starts_with(&quoted)).map_or(start, |(i, _)| i);
            let body = match value {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Array(a) => a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(" && "),
                other => other.to_string(),
            };
            Script { name: name.clone(), tool, dir: dir.clone(), file: path.to_path_buf(), line, body }
        })
        .collect();
    out.sort_by_key(|s| s.line);
    out
}

/// Les cibles d'un Makefile : `nom:` en début de ligne, sauf les cibles spéciales (.PHONY…),
/// les règles à motif (%) et les affectations (`:=`, `::=`).
fn make_targets(path: &Path, text: &str) -> Vec<Script> {
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with(['\t', ' ', '#', '.']) {
            continue;
        }
        let Some(colon) = line.find(':') else { continue };
        if line[colon..].starts_with(":=") || line[colon..].starts_with("::=") {
            continue;
        }
        let (head, rest) = (&line[..colon], line[colon + 1..].trim_start_matches(':'));
        if head.contains(['=', '%', '$', '(']) || head.trim().is_empty() {
            continue;
        }
        // Le corps : les lignes de recette qui suivent, ou les dépendances.
        let recipe: Vec<&str> = lines[i + 1..].iter().take_while(|l| l.starts_with('\t') || l.trim().is_empty()).map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
        let body = if recipe.is_empty() { rest.split('#').next().unwrap_or("").trim().to_string() } else { recipe.join(" ; ") };
        for name in head.split_whitespace() {
            if out.iter().any(|s: &Script| s.name == name) {
                continue;
            }
            out.push(Script { name: name.to_string(), tool: "make", dir: dir.clone(), file: path.to_path_buf(), line: i, body: body.clone() });
        }
    }
    out
}

/// La commande qui lance un fichier avec son programme habituel, depuis la racine du projet :
/// la ligne #! d'abord, sinon l'extension. None : rien de connu (ou un fichier à ouvrir
/// autrement : page HTML, requêtes HTTP, déclarations de scripts).
pub fn file_command(path: &Path, root: &Path, first_line: &str) -> Option<String> {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let arg = shell_quote(&rel.to_string_lossy());
    if let Some(interp) = first_line.strip_prefix("#!").map(str::trim).filter(|i| !i.is_empty()) {
        return Some(format!("{interp} {arg}"));
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let near = |name: &str| path.ancestors().skip(1).take_while(|d| d.starts_with(root)).any(|d| d.join(name).exists());
    Some(match ext.as_str() {
        "php" => format!("php {arg}"),
        "js" | "mjs" | "cjs" => format!("node {arg}"),
        "ts" | "mts" | "cts" | "tsx" if near("deno.json") || near("deno.jsonc") => format!("deno run -A {arg}"),
        "ts" | "mts" | "cts" | "tsx" if near("bun.lockb") || near("bun.lock") => format!("bun {arg}"),
        "ts" | "mts" | "cts" | "tsx" => format!("npx tsx {arg}"),
        "py" if near("uv.lock") => format!("uv run {arg}"),
        "py" if root.join(".venv/bin/python").exists() => format!(".venv/bin/python {arg}"),
        "py" => format!("python3 {arg}"),
        "rb" => format!("ruby {arg}"),
        "sh" | "bash" => format!("bash {arg}"),
        "zsh" => format!("zsh {arg}"),
        "fish" => format!("fish {arg}"),
        "ps1" => format!("pwsh {arg}"),
        "pl" => format!("perl {arg}"),
        "lua" => format!("lua {arg}"),
        "go" => format!("go run {arg}"),
        "java" => format!("java {arg}"),
        "kts" => format!("kotlin {arg}"),
        "swift" => format!("swift {arg}"),
        "dart" => format!("dart run {arg}"),
        "exs" | "ex" => format!("elixir {arg}"),
        "r" => format!("Rscript {arg}"),
        "jl" => format!("julia {arg}"),
        "rs" => {
            // Un binaire ou un exemple de Cargo par son nom ; sinon le programme du paquet.
            let stem = path.file_stem()?.to_string_lossy().into_owned();
            let parent = path.parent()?.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if !near("Cargo.toml") {
                return None;
            }
            match parent.as_str() {
                "bin" => format!("cargo run --bin {}", shell_quote(&stem)),
                "examples" => format!("cargo run --example {}", shell_quote(&stem)),
                _ => "cargo run".to_string(),
            }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_json_in_file_order_with_lines() {
        let text = "{\n  \"name\": \"x\",\n  \"scripts\": {\n    \"dev\": \"vite\",\n    \"build\": \"vite build\",\n    \"a b\": \"echo\"\n  }\n}\n";
        let s = scripts_in(Path::new("/p/package.json"), text, Path::new("/p"));
        let names: Vec<_> = s.iter().map(|s| (s.name.as_str(), s.line)).collect();
        assert_eq!(names, [("dev", 3), ("build", 4), ("a b", 5)]);
        assert_eq!(s[0].command(), "npm run dev");
        assert_eq!(s[2].command(), "npm run 'a b'");
    }

    #[test]
    fn composer_arrays_and_broken_json() {
        let text = r#"{"scripts": {"test": ["@php vendor/bin/phpunit", "phpstan"], "cs": "php-cs-fixer fix"}}"#;
        let s = scripts_in(Path::new("/p/composer.json"), text, Path::new("/p"));
        assert_eq!(s.len(), 2);
        let test = s.iter().find(|s| s.name == "test").unwrap();
        assert_eq!(test.body, "@php vendor/bin/phpunit && phpstan");
        assert_eq!(test.command(), "composer run-script test");
        assert!(scripts_in(Path::new("/p/composer.json"), "{ \"scripts\": ", Path::new("/p")).is_empty());
        assert!(scripts_in(Path::new("/p/package.json"), "[1, 2]", Path::new("/p")).is_empty());
    }

    #[test]
    fn makefile_targets() {
        let text = ".PHONY: all test\nCC := gcc\nall: build test\n\nbuild:\n\tcargo build\n\techo ok\n%.o: %.c\n\t$(CC) -c $<\ntest lint:\n\tcargo test\nVAR = a:b\n";
        let s = scripts_in(Path::new("/p/Makefile"), text, Path::new("/p"));
        let names: Vec<_> = s.iter().map(|s| (s.name.as_str(), s.line, s.body.as_str())).collect();
        assert_eq!(names, [("all", 2, "build test"), ("build", 4, "cargo build ; echo ok"), ("test", 9, "cargo test"), ("lint", 9, "cargo test")]);
        assert_eq!(s[0].command(), "make all");
    }

    #[test]
    fn discovery_and_package_manager() {
        let root = std::env::temp_dir().join(format!("tenet-scripts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("apps/web")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/dep")).unwrap();
        std::fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(root.join("package.json"), r#"{"scripts": {"lint": "eslint ."}}"#).unwrap();
        std::fs::write(root.join("apps/web/package.json"), r#"{"scripts": {"dev": "next dev"}}"#).unwrap();
        std::fs::write(root.join("node_modules/dep/package.json"), r#"{"scripts": {"no": "x"}}"#).unwrap();
        std::fs::write(root.join("Makefile"), "up:\n\tdocker compose up\n").unwrap();
        let s = discover(&root);
        let got: Vec<_> = s.iter().map(|s| (s.name.as_str(), s.tool, s.dir.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"))).collect();
        assert_eq!(got, [("up", "make", String::new()), ("lint", "pnpm", String::new()), ("dev", "pnpm", "apps/web".to_string())]);
        assert_eq!(s[2].command(), "pnpm run dev");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn file_commands() {
        let root = Path::new("/p");
        let f = |p: &str, first: &str| file_command(Path::new(p), root, first);
        assert_eq!(f("/p/bin/run.php", "<?php").as_deref(), Some("php bin/run.php"));
        assert_eq!(f("/p/a b.js", "").as_deref(), Some("node 'a b.js'"));
        assert_eq!(f("/p/x.py", "").as_deref(), Some("python3 x.py"));
        assert_eq!(f("/p/tool", "#!/usr/bin/env bash").as_deref(), Some("/usr/bin/env bash tool"));
        assert_eq!(f("/p/notes.txt", ""), None);
        assert_eq!(f("/p/src/main.rs", ""), None);
    }
}
