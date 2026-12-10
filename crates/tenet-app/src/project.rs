//! Index du projet : les classes, méthodes, fonctions et constantes de tous les fichiers PHP,
//! Python et JavaScript, analysés en parallèle par Tree-sitter (Ctrl-N, aller à la déclaration,
//! complétion). Il produit aussi le dossier caché .tenet/ pour PHPStan : les constantes
//! define() que PHPStan ne sait pas découvrir (valeur calculée), déclarées pour lui.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tenet_core::Language;
use tenet_core::index::{FileIndex, SymbolKind, index_text};

use crate::settings::Settings;

#[derive(Clone, Debug)]
pub struct SymbolRef {
    pub name: String,
    pub kind: SymbolKind,
    pub path: PathBuf,
    pub line: usize,
    pub container: Option<String>,
}

#[derive(Default)]
pub struct ProjectIndex {
    pub files: HashMap<PathBuf, FileIndex>,
    pub symbols: Vec<SymbolRef>,
    /// Noms distincts, triés, pour la complétion.
    pub names: Arc<Vec<String>>,
    /// Nom de fonction ou de méthode (minuscules) → (fichier, rang de la signature).
    sig_names: HashMap<String, Vec<(PathBuf, u32)>>,
    /// PHP, clé de `phpcheck::key` → (fichier, rang) des fonctions et des classes.
    php_fns: HashMap<String, Vec<(PathBuf, u32)>>,
    php_classes: HashMap<String, Vec<(PathBuf, u32)>>,
    /// composer.lock en minuscules : les bibliothèques de vendor/ (pas indexé).
    pub vendor: Arc<String>,
    pub ms: u64,
    /// Nom (minuscules) → nombre de références dans le projet (compteurs d'usages).
    refs: HashMap<Box<str>, u32>,
    /// Types PHP : nom court (minuscules) → (fichier, rang) des classes et des fonctions, et
    /// variables globales affectées par `new X` au niveau d'un fichier.
    types_classes: HashMap<String, Vec<(PathBuf, u32)>>,
    types_fns: HashMap<String, Vec<(PathBuf, u32)>>,
    types_globals: HashMap<String, String>,
}

impl ProjectIndex {
    fn rebuild(&mut self) {
        let mut symbols = Vec::new();
        for (path, f) in &self.files {
            for s in &f.symbols {
                symbols.push(SymbolRef { name: s.name.clone(), kind: s.kind, path: path.clone(), line: s.line, container: s.container.clone() });
            }
        }
        symbols.sort_by(|a, b| a.name.cmp(&b.name).then(a.path.cmp(&b.path)));
        let mut names: Vec<String> = symbols.iter().map(|s| s.name.clone()).collect();
        names.dedup();
        self.symbols = symbols;
        self.names = Arc::new(names);
        let mut sig_names: HashMap<String, Vec<(PathBuf, u32)>> = HashMap::new();
        for (path, f) in &self.files {
            for (i, s) in f.sigs.iter().enumerate() {
                sig_names.entry(s.name.to_ascii_lowercase()).or_default().push((path.clone(), i as u32));
            }
        }
        self.sig_names = sig_names;
        let (mut fns, mut classes): (HashMap<String, Vec<(PathBuf, u32)>>, HashMap<String, Vec<(PathBuf, u32)>>) = Default::default();
        for (path, f) in &self.files {
            for (i, x) in f.php.functions.iter().enumerate() {
                fns.entry(tenet_core::phpcheck::key(&x.name)).or_default().push((path.clone(), i as u32));
            }
            for (i, x) in f.php.classes.iter().enumerate() {
                classes.entry(tenet_core::phpcheck::key(&x.name)).or_default().push((path.clone(), i as u32));
            }
        }
        self.php_fns = fns;
        self.php_classes = classes;
        let mut refs: HashMap<Box<str>, u32> = HashMap::new();
        for f in self.files.values() {
            for (name, n) in &f.refs {
                *refs.entry(name.clone()).or_default() += n;
            }
        }
        self.refs = refs;
        let (mut tc, mut tf, mut tg): (HashMap<String, Vec<(PathBuf, u32)>>, HashMap<String, Vec<(PathBuf, u32)>>, HashMap<String, String>) = Default::default();
        for (path, f) in &self.files {
            for (i, c) in f.phpt.classes.iter().enumerate() {
                tc.entry(tenet_core::phptypes::key(&c.fqn)).or_default().push((path.clone(), i as u32));
            }
            for (i, x) in f.phpt.functions.iter().enumerate() {
                tf.entry(tenet_core::phptypes::key(&x.fqn)).or_default().push((path.clone(), i as u32));
            }
            for (name, class) in &f.phpt.globals {
                tg.entry(name.clone()).or_insert_with(|| class.clone());
            }
        }
        // Ordre stable d'un démarrage à l'autre (plusieurs déclarations : la première par chemin).
        for v in tc.values_mut().chain(tf.values_mut()) {
            v.sort();
        }
        self.types_classes = tc;
        self.types_fns = tf;
        self.types_globals = tg;
    }

    /// Les classes PHP du projet (nom complet, chemin relatif), pour les imports.
    pub fn php_type_classes(&self) -> impl Iterator<Item = (&PathBuf, &tenet_core::phptypes::Class)> {
        self.files.iter().flat_map(|(p, f)| f.phpt.classes.iter().map(move |c| (p, c)))
    }

    /// Combien de fois le projet appelle ou référence ce nom (casse ignorée).
    pub fn ref_count(&self, name: &str) -> u32 {
        self.refs.get(name.to_ascii_lowercase().as_str()).copied().unwrap_or(0)
    }

    /// Fonctions PHP du projet de ce nom, sauf celles du fichier `skip` (relatif).
    pub fn php_functions(&self, key: &str, skip: Option<&Path>) -> Vec<&tenet_core::phpcheck::FnInfo> {
        self.php_fns.get(key).into_iter().flatten().filter(|(p, _)| Some(p.as_path()) != skip).filter_map(|(p, i)| self.files.get(p)?.php.functions.get(*i as usize)).collect()
    }

    /// Le projet déclare-t-il des fonctions ou classes PHP ?
    pub fn has_php(&self) -> bool {
        !self.php_classes.is_empty() || !self.php_fns.is_empty()
    }

    pub fn php_classes(&self, key: &str, skip: Option<&Path>) -> Vec<&tenet_core::phpcheck::ClassInfo> {
        self.php_classes.get(key).into_iter().flatten().filter(|(p, _)| Some(p.as_path()) != skip).filter_map(|(p, i)| self.files.get(p)?.php.classes.get(*i as usize)).collect()
    }

    /// Les signatures du projet qui portent ce nom.
    pub fn signatures(&self, name: &str) -> Vec<(&PathBuf, &tenet_core::signature::Signature)> {
        let Some(found) = self.sig_names.get(&name.to_ascii_lowercase()) else { return Vec::new() };
        found.iter().filter_map(|(p, i)| self.files.get_key_value(p).and_then(|(k, f)| f.sigs.get(*i as usize).map(|s| (k, s)))).collect()
    }

    /// Les déclarations d'un nom (insensible à la casse, comme PHP pour les classes et fonctions).
    pub fn lookup(&self, name: &str) -> Vec<&SymbolRef> {
        let name = name.trim_start_matches('$');
        self.symbols.iter().filter(|s| s.name.eq_ignore_ascii_case(name)).collect()
    }
}

/// L'index sert de base de classes à l'inférence de types PHP.
impl tenet_core::phptypes::Classes for ProjectIndex {
    fn classes(&self, key: &str) -> Vec<&tenet_core::phptypes::Class> {
        self.types_classes.get(key).into_iter().flatten().filter_map(|(p, i)| self.files.get(p)?.phpt.classes.get(*i as usize)).collect()
    }
    fn functions(&self, key: &str) -> Vec<&tenet_core::phptypes::Function> {
        self.types_fns.get(key).into_iter().flatten().filter_map(|(p, i)| self.files.get(p)?.phpt.functions.get(*i as usize)).collect()
    }
    fn global(&self, name: &str) -> Option<String> {
        self.types_globals.get(name).cloned()
    }
}

const INDEXED: &[&str] = &["php", "phtml", "inc", "py", "pyi", "js", "mjs", "cjs", "jsx"];

#[derive(Default)]
pub struct Indexer {
    pub index: Arc<Mutex<Option<Arc<ProjectIndex>>>>,
    pub busy: Arc<Mutex<bool>>,
}

impl Indexer {
    pub fn current(&self) -> Option<Arc<ProjectIndex>> {
        self.index.lock().ok()?.clone()
    }

    pub fn is_busy(&self) -> bool {
        self.busy.lock().map(|b| *b).unwrap_or(false)
    }

    /// Indexe tout le projet en arrière-plan.
    pub fn start(&self, ctx: &egui::Context, root: &Path, settings: &Settings) {
        *self.busy.lock().unwrap() = true;
        let (slot, busy, ctx, root, settings) = (self.index.clone(), self.busy.clone(), ctx.clone(), root.to_path_buf(), settings.clone());
        std::thread::Builder::new()
            .name("tenet-index".into())
            .spawn(move || {
                let started = Instant::now();
                let files = list_code_files(&root, &settings);
                let next = AtomicUsize::new(0);
                let results = Mutex::new(Vec::with_capacity(files.len()));
                let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
                std::thread::scope(|s| {
                    for _ in 0..workers {
                        s.spawn(|| {
                            let mut local = Vec::new();
                            loop {
                                let i = next.fetch_add(1, Ordering::Relaxed);
                                let Some(rel) = files.get(i) else { break };
                                if let Some(idx) = index_file(&root.join(rel)) {
                                    local.push((rel.clone(), idx));
                                }
                            }
                            results.lock().unwrap().extend(local);
                        });
                    }
                });
                let vendor = Arc::new(std::fs::read_to_string(root.join("composer.lock")).unwrap_or_default().to_ascii_lowercase());
                let mut index = ProjectIndex { files: results.into_inner().unwrap().into_iter().collect(), vendor, ..Default::default() };
                index.rebuild();
                index.ms = started.elapsed().as_millis() as u64;
                write_phpstan_bootstrap(&root, &index);
                *slot.lock().unwrap() = Some(Arc::new(index));
                *busy.lock().unwrap() = false;
                ctx.request_repaint();
            })
            .ok();
    }

    /// Réindexe un fichier enregistré.
    pub fn update_file(&self, root: &Path, path: &Path) {
        let Ok(rel) = path.strip_prefix(root) else {
            return;
        };
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return;
        };
        if !INDEXED.contains(&ext) {
            return;
        }
        let Some(current) = self.current() else {
            return;
        };
        let Some(idx) = index_file(path) else { return };
        let defines_changed = current.files.get(rel).map(|f| f.defines.len()) != Some(idx.defines.len()) || !idx.defines.is_empty();
        let mut next = ProjectIndex { files: current.files.clone(), ms: current.ms, vendor: current.vendor.clone(), ..Default::default() };
        next.files.insert(rel.to_path_buf(), idx);
        next.rebuild();
        if defines_changed {
            write_phpstan_bootstrap(root, &next);
        }
        *self.index.lock().unwrap() = Some(Arc::new(next));
    }
}

fn index_file(path: &Path) -> Option<FileIndex> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > 3 << 20 {
        return None; // fichiers générés ou minifiés
    }
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(index_text(Language::from_path(path), &text))
}

fn list_code_files(root: &Path, settings: &Settings) -> Vec<PathBuf> {
    let mut files = crate::search::code_files(root, settings, INDEXED);
    // Chemins relatifs, comme le reste de l'index.
    for f in &mut files {
        if let Ok(r) = f.strip_prefix(root) {
            *f = r.to_path_buf();
        }
    }
    files
}

/// Type PHPStan d'une valeur littérale.
fn literal_type(lit: &str) -> &'static str {
    let l = lit.trim().to_ascii_lowercase();
    if l.starts_with(['\'', '"']) {
        "string"
    } else if l == "true" || l == "false" {
        "bool"
    } else if l == "null" {
        "null"
    } else if l.contains(['.', 'e']) && !l.starts_with("0x") {
        "float"
    } else {
        "int"
    }
}

fn sample(ty: &str) -> &'static str {
    match ty {
        "string" => "''",
        "int" | "int|float" => "0",
        "float" => "0.0",
        "bool" => "false",
        "array" => "[]",
        _ => "null",
    }
}

/// .tenet/constants.php et .tenet/phpstan.neon : chaque constante define() du projet est
/// déclarée pour PHPStan. Une valeur littérale est recopiée ; une valeur calculée (getenv(),
/// concaténation, variable…) devient une constante « dynamique » dont le type est déduit de
/// l'expression, ce que PHPStan accepte (dynamicConstantNames).
fn write_phpstan_bootstrap(root: &Path, index: &ProjectIndex) {
    let mut consts: BTreeMap<String, (Option<String>, String)> = BTreeMap::new();
    let mut any_php = false;
    for (path, f) in &index.files {
        if path.extension().is_some_and(|e| e == "php" || e == "inc" || e == "phtml") {
            any_php = true;
        }
        for d in &f.defines {
            let ty = d.literal.as_deref().map_or(d.guess, literal_type).to_string();
            match consts.get_mut(&d.name) {
                None => {
                    consts.insert(d.name.clone(), (d.literal.clone(), ty));
                }
                Some((lit, t)) => {
                    // Plusieurs définitions différentes : constante dynamique, types réunis.
                    if *lit != d.literal {
                        *lit = None;
                    }
                    if !t.split('|').any(|x| x == ty) && *t != "mixed" {
                        *t = if ty == "mixed" { "mixed".into() } else { format!("{t}|{ty}") };
                    }
                }
            }
        }
    }
    if !any_php {
        return;
    }
    let dir = root.join(".tenet");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let _ = std::fs::write(dir.join(".gitignore"), "# Dossier de travail de tenet, jamais versionné.\n*\n");
    let mut php = String::from("<?php\n// Généré par tenet à chaque indexation : ne pas modifier.\n// Les constantes define() du projet, déclarées pour PHPStan.\n\n");
    let mut dynamic = String::new();
    for (name, (lit, ty)) in &consts {
        let quoted = name.replace('\\', "\\\\").replace('\'', "\\'");
        match lit {
            Some(l) => php.push_str(&format!("if (!defined('{quoted}')) define('{quoted}', {l});\n")),
            None => {
                let first = ty.split('|').next().unwrap_or("mixed");
                php.push_str(&format!("if (!defined('{quoted}')) define('{quoted}', {});\n", sample(first)));
                dynamic.push_str(&format!("        {name}: {ty}\n"));
            }
        }
    }
    let mut neon = String::from("# Généré par tenet à chaque indexation : ne pas modifier.\n");
    let project_cfg = ["phpstan.neon", "phpstan.neon.dist", "phpstan.dist.neon"].into_iter().find(|f| root.join(f).exists());
    if let Some(cfg) = project_cfg {
        neon.push_str(&format!("includes:\n    - ../{cfg}\n"));
    }
    neon.push_str("parameters:\n");
    if project_cfg.is_none() {
        neon.push_str("    level: 5\n");
    }
    neon.push_str("    bootstrapFiles:\n        - constants.php\n");
    if !dynamic.is_empty() {
        neon.push_str("    dynamicConstantNames:\n");
        neon.push_str(&dynamic);
    }
    let _ = std::fs::write(dir.join("constants.php"), php);
    let _ = std::fs::write(dir.join("phpstan.neon"), neon);
}
