//! vendor/ réduit à ce que le projet atteint : les classes que son code nomme (code et docblocks),
//! puis celles que nomment ces classes, et ainsi de suite, trouvées par l'autoload de Composer
//! (`vendor/composer/autoload_classmap.php`, `autoload_psr4.php`, `autoload_namespaces.php`), et
//! les fichiers que Composer charge d'office (`autoload_files.php`). Ces fichiers ne servent qu'à
//! connaître classes et signatures : Mago ne les analyse pas. Sur un projet qui n'utilise qu'une
//! partie de ses bibliothèques, la mémoire de Mago fond d'autant.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub struct Composer {
    vendor: PathBuf,
    /// Nom complet en minuscules → fichier.
    classmap: HashMap<String, PathBuf>,
    /// Préfixe d'espace de noms en minuscules (longs d'abord), longueur du préfixe d'origine, dossiers.
    psr4: Vec<(String, Vec<PathBuf>)>,
    psr0: Vec<(String, Vec<PathBuf>)>,
    /// Fichiers chargés d'office.
    pub files: Vec<PathBuf>,
    /// Noms déjà résolus (ou introuvables) : chaque frappe en relit beaucoup.
    known: HashMap<String, Option<PathBuf>>,
}

/// Les entrées `'clé' => $vendorDir . '/chemin'` (ou un tableau de tels chemins) d'un fichier
/// d'autoload généré par Composer : clé (échappements PHP retirés), chemins.
fn entries(text: &str, root: &Path, vendor: &Path) -> Vec<(String, Vec<PathBuf>)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix('\'') else { continue };
        let Some((key, rest)) = rest.split_once('\'') else { continue };
        let Some(mut r) = rest.trim_start().strip_prefix("=>") else { continue };
        let mut paths = Vec::new();
        while let Some(i) = r.find('$') {
            r = &r[i + 1..];
            let base = if r.starts_with("vendorDir") {
                vendor
            } else if r.starts_with("baseDir") {
                root
            } else {
                continue;
            };
            let Some(q) = r.find('\'') else { break };
            r = &r[q + 1..];
            let Some(e) = r.find('\'') else { break };
            paths.push(base.join(r[..e].trim_start_matches('/')));
            r = &r[e + 1..];
        }
        if !paths.is_empty() {
            out.push((key.replace("\\\\", "\\"), paths));
        }
    }
    out
}

impl Composer {
    /// Les tables d'autoload de `vendor` (absolu) ; None sans Composer.
    pub fn load(root: &Path, vendor: &Path) -> Option<Self> {
        let read = |name: &str| std::fs::read_to_string(vendor.join("composer").join(name)).unwrap_or_default();
        let (classmap, psr4, psr0, files) = (read("autoload_classmap.php"), read("autoload_psr4.php"), read("autoload_namespaces.php"), read("autoload_files.php"));
        if classmap.is_empty() && psr4.is_empty() && psr0.is_empty() && files.is_empty() {
            return None;
        }
        let prefixes = |text: &str| {
            let mut v: Vec<(String, Vec<PathBuf>)> = entries(text, root, vendor).into_iter().map(|(k, p)| (k.to_lowercase(), p)).collect();
            v.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
            v
        };
        Some(Self {
            vendor: vendor.to_path_buf(),
            classmap: entries(&classmap, root, vendor).into_iter().filter_map(|(k, mut p)| Some((k.to_lowercase(), p.pop()?))).collect(),
            psr4: prefixes(&psr4),
            psr0: prefixes(&psr0),
            files: entries(&files, root, vendor).into_iter().flat_map(|(_, p)| p).filter(|p| p.starts_with(vendor) && p.is_file()).collect(),
            known: HashMap::new(),
        })
    }

    /// Le fichier de vendor qui déclare la classe `fq` (nom complet, sans `\` initial).
    fn resolve(&mut self, fq: &str) -> Option<PathBuf> {
        let key = fq.to_lowercase();
        if let Some(k) = self.known.get(&key) {
            return k.clone();
        }
        let found = self.classmap.get(&key).cloned().or_else(|| {
            let psr4 = self.psr4.iter().filter(|(p, _)| key.starts_with(p.as_str())).flat_map(|(p, dirs)| {
                let rel = format!("{}.php", fq[p.len()..].replace('\\', "/"));
                dirs.iter().map(move |d| d.join(&rel))
            });
            // PSR-0 : le nom entier en chemin, `_` du nom de classe compris.
            let (ns, class) = fq.rsplit_once('\\').unwrap_or(("", fq));
            let rel0 = if ns.is_empty() { format!("{}.php", class.replace('_', "/")) } else { format!("{}/{}.php", ns.replace('\\', "/"), class.replace('_', "/")) };
            let psr0 = self.psr0.iter().filter(|(p, _)| key.starts_with(p.as_str())).flat_map(|(_, dirs)| dirs.iter().map(|d| d.join(&rel0)));
            psr4.chain(psr0).find(|p| p.is_file())
        });
        let found = found.filter(|p| p.starts_with(&self.vendor));
        self.known.insert(key, found.clone());
        found
    }

    /// Les fichiers de vendor que les textes donnés atteignent, de proche en proche, sauf ceux
    /// de `loaded` (complété) : chemin et contenu.
    pub fn closure<'a>(&mut self, texts: impl IntoIterator<Item = &'a [u8]>, loaded: &mut HashSet<PathBuf>) -> Vec<(PathBuf, Vec<u8>)> {
        let mut out: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        let mut todo: Vec<String> = texts.into_iter().flat_map(names).collect();
        while let Some(name) = todo.pop() {
            let Some(path) = self.resolve(&name) else { continue };
            if !loaded.insert(path.clone()) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            todo.extend(names(&bytes));
            out.push((path, bytes));
        }
        out
    }
}

/// Les noms de classes qu'un fichier PHP peut désigner, en noms complets : noms qualifiés,
/// noms importés par `use`, et noms courts commençant par une majuscule rattachés à l'espace de
/// noms du fichier. Large exprès : un nom de trop ne coûte qu'un fichier lu, un nom manquant
/// rendrait une classe inconnue. Les commentaires sont sautés, sauf les docblocks (types).
pub fn names(src: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(src);
    let code = strip_comments(&text);
    let mut namespace = String::new();
    let mut imports: HashMap<String, String> = HashMap::new();
    for line in code.lines() {
        let l = line.trim();
        if let Some(ns) = l.strip_prefix("namespace ") {
            namespace = ns.trim_end_matches([';', '{', ' ']).trim().to_string();
        } else if let Some(u) = l.strip_prefix("use ").filter(|u| !u.starts_with("function ") && !u.starts_with("const ")) {
            let u = u.trim_end_matches(';').trim();
            // `use A\{B, C as D};`
            let (base, items): (&str, Vec<&str>) = match u.split_once('{') {
                Some((b, rest)) => (b.trim_end_matches('\\'), rest.trim_end_matches('}').split(',').collect()),
                None => ("", u.split(',').collect()),
            };
            for item in items {
                let item = item.trim();
                let (full, alias) = match item.split_once(" as ") {
                    Some((f, a)) => (f.trim(), a.trim().to_string()),
                    None => (item, item.rsplit('\\').next().unwrap_or(item).to_string()),
                };
                if full.is_empty() {
                    continue;
                }
                let full = if base.is_empty() { full.trim_start_matches('\\').to_string() } else { format!("{}\\{full}", base.trim_start_matches('\\')) };
                imports.insert(alias.to_lowercase(), full);
            }
        }
    }
    let mut out: HashSet<String> = imports.values().cloned().collect();
    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let starts = c == b'\\' || c == b'_' || c.is_ascii_alphabetic();
        if !starts || (i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'$')) {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && (bytes[i] == b'\\' || bytes[i] == b'_' || bytes[i].is_ascii_alphanumeric()) {
            i += 1;
        }
        let tok = code[start..i].trim_end_matches('\\');
        if let Some(full) = tok.strip_prefix('\\') {
            if !full.is_empty() {
                out.insert(full.to_string());
            }
            continue;
        }
        let (first, rest) = tok.split_once('\\').map_or((tok, None), |(a, b)| (a, Some(b)));
        if let Some(full) = imports.get(&first.to_lowercase()) {
            out.insert(match rest {
                Some(r) => format!("{full}\\{r}"),
                None => full.clone(),
            });
        } else if tok.starts_with(|c: char| c.is_ascii_uppercase()) {
            out.insert(if namespace.is_empty() { tok.to_string() } else { format!("{namespace}\\{tok}") });
            // Un nom qualifié relatif peut aussi être complet (code sans espace de noms).
            if rest.is_some() {
                out.insert(tok.to_string());
            }
        }
    }
    out.into_iter().collect()
}

/// Le code sans ses commentaires `//`, `#` et `/* */` ; les docblocks `/** */` restent.
fn strip_comments(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut kept = 0;
    while i < b.len() {
        let cut = if b[i] == b'#' && b.get(i + 1) != Some(&b'[') || b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            text[i..].find('\n').map_or(b.len(), |n| i + n)
        } else if b[i] == b'/' && b.get(i + 1) == Some(&b'*') && b.get(i + 2) != Some(&b'*') {
            text[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2)
        } else {
            i += 1;
            continue;
        };
        out.push_str(&text[kept..i]);
        out.push(' ');
        i = cut;
        kept = cut;
    }
    out.push_str(&text[kept..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_resolve_imports_namespace_and_docblocks() {
        let src = br#"<?php
namespace App\Mail;
use PHPMailer\PHPMailer\PHPMailer;
use Acme\{Kit, Tools as T};
// new Ignored\Comment();
/** @return \Psr\Log\LoggerInterface */
class Sender extends Base implements \Countable {
    function go(T\Box $b) { $m = new PHPMailer(); return Kit::x(); }
}
"#;
        let n = names(src);
        for want in ["PHPMailer\\PHPMailer\\PHPMailer", "Acme\\Kit", "Acme\\Tools\\Box", "Psr\\Log\\LoggerInterface", "App\\Mail\\Base", "Countable"] {
            assert!(n.iter().any(|x| x == want), "{want} absent de {n:?}");
        }
        assert!(!n.iter().any(|x| x.contains("Ignored")), "{n:?}");
    }

    #[test]
    fn closure_follows_composer_maps() {
        let root = std::env::temp_dir().join(format!("tenet-mago-reach-{}", std::process::id()));
        let v = root.join("vendor");
        std::fs::create_dir_all(v.join("composer")).unwrap();
        std::fs::create_dir_all(v.join("acme/kit/src/Sub")).unwrap();
        std::fs::create_dir_all(v.join("other/lib")).unwrap();
        std::fs::write(v.join("composer/autoload_psr4.php"), "<?php\nreturn array(\n    'Acme\\\\Kit\\\\' => array($vendorDir . '/acme/kit/src'),\n);\n").unwrap();
        std::fs::write(v.join("composer/autoload_classmap.php"), "<?php\nreturn array(\n    'Other\\\\Thing' => $vendorDir . '/other/lib/Thing.php',\n);\n").unwrap();
        std::fs::write(v.join("acme/kit/src/Main.php"), "<?php\nnamespace Acme\\Kit;\nclass Main extends Sub\\Base {}\n").unwrap();
        std::fs::write(v.join("acme/kit/src/Sub/Base.php"), "<?php\nnamespace Acme\\Kit\\Sub;\nclass Base { /** @var \\Other\\Thing */ public $t; }\n").unwrap();
        std::fs::write(v.join("other/lib/Thing.php"), "<?php\nclass Unused {}\n").unwrap();
        std::fs::write(v.join("other/lib/Never.php"), "<?php\n").unwrap();
        let mut c = Composer::load(&root, &v).unwrap();
        let mut loaded = HashSet::new();
        let got: HashSet<PathBuf> = c.closure([&b"<?php new \\Acme\\Kit\\Main();"[..]], &mut loaded).into_iter().map(|(p, _)| p).collect();
        let want: HashSet<PathBuf> = [v.join("acme/kit/src/Main.php"), v.join("acme/kit/src/Sub/Base.php"), v.join("other/lib/Thing.php")].into_iter().collect();
        assert_eq!(got, want);
        // Déjà chargés : rien de neuf.
        assert!(c.closure([&b"<?php new \\Acme\\Kit\\Main();"[..]], &mut loaded).is_empty());
        std::fs::remove_dir_all(&root).ok();
    }
}
