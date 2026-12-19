//! Dossiers lourds (caches, sorties de compilation : `search_exclude`) et dossiers qui ne servent
//! que de stubs (dépendances : vendor, node_modules, .venv… : `stubs_only`).
//!
//! Ni les uns ni les autres ne sont parcourus par l'index et la recherche. Les stubs ne sont pas
//! analysés (aucun constat sur leurs fichiers, même ouverts) ; ils restent ouvrables depuis
//! l'arbre. Mago n'y charge que les classes que le projet atteint, l'index que les fonctions que
//! Composer charge d'office (autoload « files » : env(), collect()…).

use std::path::{Path, PathBuf};

use crate::settings::Settings;

/// Dépendances installées dans le projet, par écosystème : des stubs par défaut.
pub const DEPENDENCY_DIRS: &[&str] = &[
    // PHP (Composer).
    "vendor",
    // JavaScript.
    "node_modules",
    "bower_components",
    "jspm_packages",
    "web_modules",
    // Python.
    ".venv",
    "venv",
    "site-packages",
    "__pypackages__",
    ".tox",
    ".nox",
    ".eggs",
    // Ruby, Swift et Objective-C, Elm, Dart.
    ".bundle",
    "Pods",
    "Carthage",
    "elm-stuff",
    ".pub-cache",
];

/// Dossiers lourds sans code à lire : dépôts, réglages d'IDE, caches, sorties de compilation.
pub const HEAVY_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".idea",
    ".tenet",
    "target",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".hypothesis",
    ".gradle",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".parcel-cache",
    ".angular",
    ".terraform",
    ".dart_tool",
    ".cache",
    "htmlcov",
];

/// Les noms de dossiers que l'index et la recherche sautent : lourds et stubs.
pub fn skipped_names(settings: &Settings) -> Vec<String> {
    let mut v = settings.search_exclude.clone();
    v.extend(settings.stubs_only.iter().filter(|d| !v.contains(d)).cloned().collect::<Vec<_>>());
    v
}

/// Le vendor de Composer n'est-il qu'un stub ?
pub fn vendor_stubs(root: &Path, settings: &Settings) -> bool {
    let vendor = composer_vendor(root);
    let name = vendor.rsplit('/').next().unwrap_or(&vendor);
    settings.stubs_only.iter().any(|d| d == name)
}

/// Le fichier est-il dans un dossier qui ne sert que de stub (sous la racine du projet) ?
pub fn in_stubs(root: &Path, path: &Path, settings: &Settings) -> bool {
    path.strip_prefix(root).is_ok_and(|rel| {
        rel.parent().is_some_and(|d| d.components().any(|c| settings.stubs_only.iter().any(|s| c.as_os_str() == s.as_str())))
    })
}

/// Le dossier vendor de Composer, relatif à la racine : `config.vendor-dir`, sinon « vendor ».
/// Sans vendor/ dans le projet, celui d'un dossier parent ou grand-parent que le projet charge
/// (voir [`parent_vendor`]), en chemin absolu (`root.join` le garde tel quel).
pub fn composer_vendor(root: &Path) -> String {
    if let Some(dir) = std::fs::read_to_string(root.join("composer.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.pointer("/config/vendor-dir").and_then(|x| x.as_str()).map(|s| s.trim_end_matches('/').to_string()))
        .filter(|s| !s.is_empty())
    {
        return dir;
    }
    if root.join("vendor").exists() {
        return "vendor".into();
    }
    parent_vendor(root).map_or_else(|| "vendor".into(), |p| p.to_string_lossy().into_owned())
}

/// Le vendor/ d'un dossier parent (le plus proche, deux niveaux au plus) quand le projet n'en a
/// pas et qu'un de ses fichiers PHP charge `vendor/autoload.php` : plusieurs projets voisins
/// partagent alors un seul vendor (`__DIR__ . '/../../vendor/autoload.php'`). Sans ce
/// chargement, un vendor parent ne dit rien du projet : ignoré. Gardé pour la durée du lancement
/// (le projet est parcouru jusqu'au premier fichier qui le charge).
fn parent_vendor(root: &Path) -> Option<PathBuf> {
    static SEEN: std::sync::Mutex<Vec<(PathBuf, Option<PathBuf>)>> = std::sync::Mutex::new(Vec::new());
    if let Some((_, v)) = SEEN.lock().ok()?.iter().find(|(r, _)| r == root) {
        return v.clone();
    }
    let found = root
        .ancestors()
        .skip(1)
        .take(2)
        .map(|d| d.join("vendor"))
        .find(|v| v.join("autoload.php").is_file())
        .filter(|_| loads_autoload(root));
    SEEN.lock().ok()?.push((root.to_path_buf(), found.clone()));
    found
}

/// Un fichier PHP du projet (hors dossiers cachés et de dépendances) nomme-t-il `vendor/autoload.php` ?
fn loads_autoload(root: &Path) -> bool {
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                if !name.starts_with('.') && !DEPENDENCY_DIRS.contains(&&*name) {
                    todo.push(e.path());
                }
            } else if t.is_file()
                && name.ends_with(".php")
                && e.metadata().is_ok_and(|m| m.len() < 2 << 20)
                && std::fs::read(e.path()).is_ok_and(|b| b.windows(19).any(|w| w == b"vendor/autoload.php"))
            {
                return true;
            }
        }
    }
    false
}

/// Les paquets Composer du projet : ceux de composer.lock, sinon ceux installés
/// (`vendor/composer/installed.json`, format 1 ou 2).
pub fn composer_packages(root: &Path) -> Vec<serde_json::Value> {
    let read = |p: PathBuf| std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    if let Some(lock) = read(root.join("composer.lock")) {
        let dev = lock.get("packages-dev").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut all = lock.get("packages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        all.extend(dev);
        return all;
    }
    match read(root.join(composer_vendor(root)).join("composer/installed.json")) {
        Some(serde_json::Value::Array(list)) => list,
        Some(v) => v.get("packages").and_then(|p| p.as_array()).cloned().unwrap_or_default(),
        None => Vec::new(),
    }
}

/// Le texte qui dit quels paquets le projet utilise (composer.lock, sinon installed.json), en
/// minuscules : un nom de classe qui s'y trouve vient d'une dépendance.
pub fn composer_text(root: &Path) -> String {
    std::fs::read_to_string(root.join("composer.lock"))
        .or_else(|_| std::fs::read_to_string(root.join(composer_vendor(root)).join("composer/installed.json")))
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// vendor en stub : ses fichiers que les fichiers donnés atteignent, de proche en proche (voir
/// `reach`), plus ceux que Composer charge d'office (fonctions d'aide). L'index n'en lit pas
/// davantage : la complétion, Ctrl-clic et les inspections connaissent les classes utilisées.
/// `loaded` : fichiers déjà indexés (absolus), complété.
pub fn reached_vendor(root: &Path, files: &[PathBuf], loaded: &mut std::collections::HashSet<PathBuf>) -> Vec<PathBuf> {
    let vendor = root.join(composer_vendor(root));
    let Some(mut c) = crate::reach::Composer::load(root, &vendor) else { return Vec::new() };
    let mut out: Vec<PathBuf> = c.files.iter().filter(|f| loaded.insert((*f).clone())).cloned().collect();
    let texts: Vec<Vec<u8>> = files.iter().filter(|p| !p.starts_with(&vendor) && p.extension().is_some_and(|e| e == "php")).filter_map(|p| std::fs::read(p).ok()).collect();
    out.extend(c.closure(texts.iter().map(Vec::as_slice), loaded).into_iter().map(|(p, _)| p));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_vendor_only_when_the_project_loads_it() {
        let base = std::env::temp_dir().join(format!("tenet-deps-parent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("vendor")).unwrap();
        std::fs::write(base.join("vendor/autoload.php"), "<?php").unwrap();
        // Charge ../vendor depuis un sous-dossier : le vendor parent est le sien.
        let a = base.join("a");
        std::fs::create_dir_all(a.join("classes")).unwrap();
        std::fs::write(a.join("classes/quiz.php"), "<?php require_once __DIR__ . '/../../vendor/autoload.php';").unwrap();
        assert_eq!(composer_vendor(&a), base.join("vendor").to_string_lossy());
        assert_eq!(a.join(composer_vendor(&a)), base.join("vendor"));
        // Grand-parent aussi.
        let c = base.join("g/c");
        std::fs::create_dir_all(&c).unwrap();
        std::fs::write(c.join("index.php"), "<?php $p = \"$dir/vendor/autoload.php\";").unwrap();
        assert_eq!(composer_vendor(&c), base.join("vendor").to_string_lossy());
        // Ne charge rien : le vendor voisin ne le concerne pas.
        let b = base.join("b");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("index.php"), "<?php echo 1;").unwrap();
        assert_eq!(composer_vendor(&b), "vendor");
        // Son propre vendor/ passe avant.
        let d = base.join("d");
        std::fs::create_dir_all(d.join("vendor")).unwrap();
        std::fs::write(d.join("index.php"), "<?php require 'vendor/autoload.php';").unwrap();
        assert_eq!(composer_vendor(&d), "vendor");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn reached_vendor_follows_project_and_helpers() {
        let root = std::env::temp_dir().join(format!("tenet-deps-{}", std::process::id()));
        let composer = root.join("vendor/composer");
        std::fs::create_dir_all(&composer).unwrap();
        std::fs::create_dir_all(root.join("vendor/acme/kit/src")).unwrap();
        std::fs::write(root.join("vendor/acme/kit/src/helpers.php"), "<?php function kit() {}").unwrap();
        std::fs::write(root.join("vendor/acme/kit/src/Box.php"), "<?php namespace Acme\\Kit; class Box {}").unwrap();
        std::fs::write(root.join("vendor/acme/kit/src/Unused.php"), "<?php namespace Acme\\Kit; class Unused {}").unwrap();
        std::fs::write(
            composer.join("autoload_files.php"),
            "<?php\n$vendorDir = dirname(__DIR__);\n$baseDir = dirname($vendorDir);\nreturn array(\n    'a1' => $vendorDir . '/acme/kit/src/helpers.php',\n    'b2' => $vendorDir . '/gone/x.php',\n    'c3' => $baseDir . '/app/helpers.php',\n);\n",
        )
        .unwrap();
        std::fs::write(composer.join("autoload_psr4.php"), "<?php\nreturn array(\n    'Acme\\\\Kit\\\\' => array($vendorDir . '/acme/kit/src'),\n);\n").unwrap();
        std::fs::write(root.join("app.php"), "<?php use Acme\\Kit\\Box; new Box();").unwrap();
        let mut loaded = std::collections::HashSet::new();
        let mut got = reached_vendor(&root, &[root.join("app.php")], &mut loaded);
        got.sort();
        assert_eq!(got, vec![root.join("vendor/acme/kit/src/Box.php"), root.join("vendor/acme/kit/src/helpers.php")]);
        assert!(reached_vendor(&root, &[root.join("app.php")], &mut loaded).is_empty());
        std::fs::write(composer.join("installed.json"), r#"{"packages": [{"name": "acme/kit"}]}"#).unwrap();
        assert_eq!(composer_packages(&root).len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn stubs_are_skipped_unless_removed() {
        let mut s = Settings::default();
        let names = skipped_names(&s);
        assert!(names.iter().any(|n| n == "vendor") && names.iter().any(|n| n == "node_modules") && names.iter().any(|n| n == ".git"));
        let root = Path::new("/p");
        assert!(in_stubs(root, Path::new("/p/vendor/acme/x.php"), &s) && !in_stubs(root, Path::new("/p/src/vendor.php"), &s));
        assert!(vendor_stubs(root, &s));
        s.stubs_only.retain(|d| d != "vendor");
        let names = skipped_names(&s);
        assert!(!names.iter().any(|n| n == "vendor") && names.iter().any(|n| n == ".git"));
        assert!(!in_stubs(root, Path::new("/p/vendor/acme/x.php"), &s) && !vendor_stubs(root, &s));
    }
}
