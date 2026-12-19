//! Index du projet : les classes, méthodes, fonctions et constantes de tous les fichiers PHP,
//! Python et JavaScript, analysés en parallèle par Tree-sitter (Ctrl-N, aller à la déclaration,
//! complétion). Il produit aussi le dossier caché .tenet/ pour PHPStan : les constantes
//! define() que PHPStan ne sait pas découvrir (valeur calculée), déclarées pour lui.
//!
//! L'analyse de chaque fichier est gardée sur disque (voir `tenet_core::index_cache`), dans le
//! dossier d'état de Tenet (jamais dans le projet) : au lancement, seuls les fichiers nouveaux
//! ou modifiés (date ou taille changée) sont réanalysés, les plus gros d'abord, sur tous les
//! cœurs ; une autre version de Tenet (ou une recompilation) repart de zéro.
//!
//! # Ajouter une analyse
//!
//! Trois places, selon ce dont le résultat dépend :
//!
//! 1. **Du seul texte du fichier** (déclarations, conventions relevées, références…) : un champ
//!    de plus dans `tenet_core::index::FileIndex`, rempli dans `index_text` à l'endroit marqué
//!    « Passes par fichier », avec l'arbre déjà construit (le fichier n'est lu et analysé
//!    qu'une fois pour toutes les passes). Le champ doit être `Serialize + Deserialize` et
//!    `Default`. Rien d'autre à faire : la passe tourne en parallèle sur tous les fichiers, son
//!    résultat est gardé sur disque avec le reste et repris tant que le fichier ne change pas,
//!    et un enregistrement ne recalcule que le fichier enregistré. Augmenter
//!    `index_cache::SCHEMA` si le sens d'un champ change sans que Tenet soit recompilé (en
//!    pratique : toujours, par prudence). Une passe coûte d'abord un parcours de l'arbre (~1 ms
//!    pour 5 000 nœuds) : éviter de descendre dans ce qui ne peut rien contenir d'utile, et
//!    tester d'abord le texte quand un mot-clé est nécessaire (voir `define`).
//! 2. **De tout le projet** (une table : nom → fichiers) : un champ de `ProjectIndex`, dans un
//!    `Arc`, calculé dans [`ProjectIndex::rebuild`] sur son propre fil du `std::thread::scope`,
//!    à partir des `FileIndex` seuls (jamais en relisant les fichiers) : `rebuild` tourne à
//!    l'indexation complète (lancement, « Réindexer »). Un enregistrement passe par
//!    [`ProjectIndex::with_files`], qui doit donner exactement le même champ : le partager tel
//!    quel quand les fichiers changés n'y touchent pas, sinon le recopier en corrigeant leurs
//!    seules entrées (voir `patch_table`), ou à défaut le recalculer. L'essai
//!    `incremental_same_as_rebuild` compare tout l'index mis à jour à l'index reconstruit
//!    (ajouter le champ à `assert_same`).
//! 3. **Du texte d'un fichier et des déclarations du projet** (inspections) : une vérification
//!    de `tenet_core::phpcheck::check`, appelée par le balayage de `inspect::Inspector`, en
//!    parallèle (rayon) ; ses résultats sont gardés par fichier (en mémoire et sur disque),
//!    valables tant que le fichier et les déclarations des noms qu'il a demandés à l'index ne
//!    changent pas (`inspect::Deps`) : tout ce qu'une vérification lit du projet passe par
//!    `phpcheck::Lookup`.
//!
//! Mesures : `TENET_BENCH_ROOT=<projet> cargo test --profile fast -p tenet-app index_bench --
//! --ignored --nocapture` (voir `project_bench.rs`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tenet_core::Language;
use tenet_core::index::{FileIndex, SymbolKind, index_text};
use tenet_core::index_cache::{self, Stamp};

use crate::settings::Settings;

#[derive(Clone, Debug)]
pub struct SymbolRef {
    /// Partagé d'une version de l'index à la suivante : recopier les symboles (mise à jour
    /// après un enregistrement) n'alloue rien.
    pub name: Arc<str>,
    pub kind: SymbolKind,
    /// Partagé par tous les symboles du fichier.
    pub path: Arc<Path>,
    pub line: usize,
    pub container: Option<Arc<str>>,
}

/// Nom → (fichier, rang de la déclaration dans le fichier), triés par fichier puis par rang.
type Table = HashMap<String, Vec<(Arc<Path>, u32)>>;

/// La liste d'un nouveau nom d'une table, à la place d'une entrée : la plupart des noms n'en
/// ont qu'une, et un vecteur en réserve quatre à son premier ajout.
fn one<T>() -> Vec<T> {
    Vec::with_capacity(1)
}

/// Noms du projet pour la complétion, avec leur ordre sans tenir compte de la casse : les noms
/// qui commencent par un préfixe se trouvent par dichotomie, sans parcourir ni copier la liste.
#[derive(Default, Debug)]
pub struct Names {
    /// Partagés avec les symboles (même allocation).
    pub list: Vec<Arc<str>>,
    /// Rangs dans `list`, triés par nom en minuscules.
    by_lower: Vec<u32>,
}

impl Names {
    pub fn new(list: Vec<Arc<str>>) -> Self {
        let mut by_lower: Vec<u32> = (0..list.len() as u32).collect();
        // Les minuscules de chaque nom faites une fois, pas à chaque comparaison (70 ms pour les
        // 25 000 noms d'un gros projet, contre quelques ms) ; le même ordre que la comparaison
        // caractère par caractère (UTF-8 se trie comme ses caractères), stable.
        by_lower.sort_by_cached_key(|&i| lower_chars(&list[i as usize]).collect::<String>());
        Self { list, by_lower }
    }

    /// Les noms qui commencent par `lower` (déjà en minuscules), sans tenir compte de la casse.
    pub fn with_prefix<'a>(&'a self, lower: &'a str) -> impl Iterator<Item = &'a Arc<str>> + 'a {
        let start = self.by_lower.partition_point(|&i| lower_chars(&self.list[i as usize]).lt(lower.chars()));
        self.by_lower[start..].iter().map(|&i| &self.list[i as usize]).take_while(move |n| starts_with_lower(n, lower))
    }
}

fn lower_chars(s: &str) -> impl Iterator<Item = char> + '_ {
    s.chars().flat_map(char::to_lowercase)
}

/// `s` commence par `lower` (en minuscules) sans tenir compte de la casse, sans allocation.
pub fn starts_with_lower(s: &str, lower: &str) -> bool {
    let mut it = lower_chars(s);
    lower.chars().all(|c| it.next() == Some(c))
}

#[derive(Default)]
pub struct ProjectIndex {
    /// Partagés d'une version de l'index à la suivante : réindexer un fichier n'en copie aucun.
    pub files: HashMap<PathBuf, Arc<FileIndex>>,
    /// Les tables qui suivent sont partagées d'une version à la suivante quand un fichier
    /// enregistré ne les change pas (voir [`ProjectIndex::with_files`]).
    pub symbols: Arc<Vec<SymbolRef>>,
    /// Noms distincts, triés, pour la complétion.
    pub names: Arc<Names>,
    /// Nom de fonction ou de méthode (minuscules) → (fichier, rang de la signature).
    sig_names: Arc<Table>,
    /// PHP, clé de `phpcheck::key` → (fichier, rang) des fonctions et des classes.
    php_fns: Arc<Table>,
    php_classes: Arc<Table>,
    /// composer.lock en minuscules : les bibliothèques de vendor/ (pas indexé).
    pub vendor: Arc<String>,
    pub ms: u64,
    /// Nom (minuscules) → nombre de références dans le projet (compteurs d'usages).
    refs: Arc<HashMap<Box<str>, u32>>,
    /// Classes, interfaces et traits du projet, reliés (marques d'héritage, hiérarchies).
    pub hierarchy: Arc<tenet_core::hierarchy::Hierarchy>,
    /// Conventions apprises du projet (voir `tenet_core::beliefs`), tirées des faits des fichiers.
    pub norms: Arc<tenet_core::beliefs::Norms>,
    /// Types PHP : nom court (minuscules) → (fichier, rang) des classes et des fonctions, et
    /// variables globales affectées par `new X` au niveau d'un fichier.
    types_classes: Arc<Table>,
    types_fns: Arc<Table>,
    types_globals: Arc<HashMap<String, String>>,
    /// Date et taille de chaque fichier au moment de son analyse (cache sur disque).
    stamps: HashMap<PathBuf, Stamp>,
    /// Le numéro de cette version de l'index, jamais deux fois le même : ce qui est calculé
    /// pour une version (compteurs d'usages, marques, vérification d'un onglet) s'y rattache
    /// par ce numéro. L'adresse de la version n'y suffisait pas : une version libérée, la
    /// suivante peut naître à la même adresse, et un onglet resté en arrière-plan pendant deux
    /// enregistrements gardait ses compteurs et ses diagnostics d'avant.
    pub generation: u64,
}

/// Le numéro d'une nouvelle version de l'index ([`ProjectIndex::generation`]).
fn next_generation() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl ProjectIndex {
    /// Les tables de recherche, recalculées depuis `files` : cinq parties indépendantes, sur
    /// cinq fils, plus les références sur celui-ci (une centaine de ms sur un seul pour un gros projet).
    fn rebuild(&mut self) {
        // Les fichiers triés par chemin, chacun avec son chemin partagé : les tables en gardent
        // une référence (un compteur) au lieu d'une copie du chemin par entrée (des dizaines de
        // milliers de chemins alloués, et autant de copies, à chaque reconstruction).
        let sorted = sorted_files(&self.files);
        let (files, sorted) = (&self.files, &sorted);
        let (symbols, sig_names, (fns, classes), refs, hierarchy, (tc, tf, tg)) = std::thread::scope(|scope| {
            let symbols = scope.spawn(|| build_symbols(sorted));
            let hierarchy = scope.spawn(|| build_hierarchy(files));
            let sig_names = scope.spawn(|| build_sig_names(sorted));
            let php = scope.spawn(|| build_php(sorted));
            let types = scope.spawn(|| build_types(sorted));
            let refs = build_refs(files);
            (symbols.join().unwrap_or_default(), sig_names.join().unwrap_or_default(), php.join().unwrap_or_default(), refs, hierarchy.join().unwrap_or_default(), types.join().unwrap_or_default())
        });
        self.names = Arc::new(names_of(&symbols));
        self.symbols = Arc::new(symbols);
        self.sig_names = Arc::new(sig_names);
        self.php_fns = Arc::new(fns);
        self.php_classes = Arc::new(classes);
        self.refs = Arc::new(refs);
        self.hierarchy = Arc::new(hierarchy);
        self.norms = Arc::new(build_norms(&self.files));
        self.types_classes = Arc::new(tc);
        self.types_fns = Arc::new(tf);
        self.types_globals = Arc::new(tg);
        self.generation = next_generation();
    }

    /// Une nouvelle version de l'index : celle-ci avec ces fichiers (chemins relatifs)
    /// remplacés par leur nouvelle analyse, ou retirés (None). Le résultat est exactement celui
    /// de [`Self::rebuild`] sur les fichiers ainsi changés (essai `incremental_same_as_rebuild`),
    /// pour un coût qui suit le fichier enregistré et non plus le projet :
    ///
    /// - chaque table que les fichiers changés laissent intacte est partagée avec la version
    ///   précédente (le cas de presque chaque enregistrement pour les tables de noms : le corps
    ///   d'une méthode modifié ne change ni les noms déclarés ni leurs rangs) ;
    /// - sinon, elle est recopiée puis corrigée des seules entrées de ces fichiers : symboles
    ///   (fusion de listes triées, sans nouveau tri), noms et rangs des déclarations, nombres de
    ///   références (retranchés puis ajoutés), hiérarchie (types des autres fichiers repris,
    ///   tables de noms refaites seulement si un type apparaît, disparaît, change de nom ou de
    ///   parents) ;
    /// - restent recalculées entièrement quand les faits d'un fichier changent : les conventions
    ///   apprises (`Norms`, quelques ms : leurs seuils, exemples et empreintes dépendent de tout
    ///   le projet), les variables globales (première affectation dans l'ordre des chemins,
    ///   rare) et la liste des noms quand un nom apparaît ou disparaît (un tri, quelques ms).
    pub fn with_files(&self, changes: Vec<(PathBuf, Option<(Stamp, FileIndex)>)>) -> ProjectIndex {
        let (mut files, mut stamps) = (self.files.clone(), self.stamps.clone());
        let mut paths: Vec<PathBuf> = Vec::with_capacity(changes.len());
        for (rel, new) in changes {
            match new {
                Some((stamp, idx)) => {
                    files.insert(rel.clone(), Arc::new(idx));
                    stamps.insert(rel.clone(), stamp);
                }
                None => {
                    files.remove(&rel);
                    stamps.remove(&rel);
                }
            }
            paths.push(rel);
        }
        paths.sort();
        paths.dedup();
        let empty = FileIndex::default();
        let changed: Vec<Change> = paths
            .iter()
            .filter_map(|p| {
                let (old, new) = (self.files.get(p), files.get(p));
                if old.is_none() && new.is_none() || old.zip(new).is_some_and(|(a, b)| Arc::ptr_eq(a, b)) {
                    return None;
                }
                Some(Change { path: p, shared: Arc::from(p.as_path()), old: old.map_or(&empty, |f| &**f), new: new.map_or(&empty, |f| &**f) })
            })
            .collect();
        let symbols = patch_symbols(&self.symbols, &changed);
        let names = if Arc::ptr_eq(&symbols, &self.symbols) { self.names.clone() } else { patch_names(&self.names, &symbols) };
        let hier: Vec<(&Path, Option<tenet_core::hierarchy::Family>, &[Arc<tenet_core::hierarchy::TypeDecl>])> =
            changed.iter().filter(|c| c.old.types != c.new.types).map(|c| (c.path, tenet_core::hierarchy::Family::of(Language::from_path(c.path)), c.new.types.as_slice())).collect();
        let hierarchy = if hier.is_empty() { self.hierarchy.clone() } else { Arc::new(self.hierarchy.with_files(&hier)) };
        let norms = if changed.iter().all(|c| c.old.beliefs == c.new.beliefs) { self.norms.clone() } else { Arc::new(build_norms(&files)) };
        let types_globals = if changed.iter().all(|c| c.old.phpt.globals == c.new.phpt.globals) { self.types_globals.clone() } else { Arc::new(build_globals(&files)) };
        let sig_names = patch_table(&self.sig_names, &changed, |f| f.sigs.iter().map(|s| s.name.to_ascii_lowercase()).collect());
        let refs = patch_refs(&self.refs, &changed);
        let php_fns = patch_table(&self.php_fns, &changed, |f| f.php.functions.iter().map(|x| tenet_core::phpcheck::key(&x.name)).collect());
        let php_classes = patch_table(&self.php_classes, &changed, |f| f.php.classes.iter().map(|x| tenet_core::phpcheck::key(&x.name)).collect());
        let types_classes = patch_table(&self.types_classes, &changed, |f| f.phpt.classes.iter().map(|c| tenet_core::phptypes::key(&c.fqn)).collect());
        let types_fns = patch_table(&self.types_fns, &changed, |f| f.phpt.functions.iter().map(|x| tenet_core::phptypes::key(&x.fqn)).collect());
        // Les fichiers changés empruntent `files` : libérés avant que `files` passe à l'index.
        drop((hier, changed));
        ProjectIndex { files, stamps, symbols, names, sig_names, php_fns, php_classes, vendor: self.vendor.clone(), ms: self.ms, refs, hierarchy, norms, types_classes, types_fns, types_globals, generation: next_generation() }
    }

    /// Type de retour d'une fonction libre du projet (pour l'inférence de types).
    /// Date et taille du fichier analysé (chemin relatif).
    pub fn stamp(&self, rel: &Path) -> Option<Stamp> {
        self.stamps.get(rel).copied()
    }

    pub fn function_ret(&self, name: &str) -> Option<String> {
        self.signatures(name).into_iter().find(|(_, s)| s.container.is_empty() && !s.ret.is_empty()).map(|(_, s)| s.ret.clone())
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
        self.php_fns.get(key).into_iter().flatten().filter(|(p, _)| Some(&**p) != skip).filter_map(|(p, i)| self.files.get(&**p)?.php.functions.get(*i as usize)).collect()
    }

    /// Combien des fonctions (`class` faux) ou des classes PHP de cette clé viennent de fichiers
    /// rangés avant `rel` (hors `rel`) : la place des déclarations de `rel`, lues dans son texte
    /// en cours d'édition, parmi celles de l'index (même ordre que pour le fichier enregistré).
    pub fn php_rank(&self, class: bool, key: &str, rel: &Path) -> usize {
        let table = if class { &self.php_classes } else { &self.php_fns };
        table.get(key).map_or(0, |l| l.iter().filter(|(p, _)| &**p < rel).count())
    }

    /// Les fonctions PHP de cette clé avec le fichier (relatif) qui déclare chacune, dans l'ordre
    /// de [`Self::php_functions`].
    pub fn php_function_decls(&self, key: &str) -> impl Iterator<Item = (&PathBuf, &tenet_core::phpcheck::FnInfo)> {
        self.php_fns.get(key).into_iter().flatten().filter_map(|(p, i)| self.files.get_key_value(&**p).and_then(|(p, f)| Some((p, f.php.functions.get(*i as usize)?))))
    }

    /// Les classes PHP de cette clé avec le fichier (relatif) qui déclare chacune, dans l'ordre
    /// de [`Self::php_classes`].
    pub fn php_class_decls(&self, key: &str) -> impl Iterator<Item = (&PathBuf, &tenet_core::phpcheck::ClassInfo)> {
        self.php_classes.get(key).into_iter().flatten().filter_map(|(p, i)| self.files.get_key_value(&**p).and_then(|(p, f)| Some((p, f.php.classes.get(*i as usize)?))))
    }

    /// Le fichier (relatif à la racine) qui déclare cette classe, rendue par [`Self::php_classes`].
    pub fn php_class_file(&self, c: &tenet_core::phpcheck::ClassInfo) -> Option<&PathBuf> {
        let k = tenet_core::phpcheck::key(&c.name);
        self.php_classes.get(&k)?.iter().find_map(|(p, i)| self.files.get_key_value(&**p).filter(|(_, f)| f.php.classes.get(*i as usize).is_some_and(|x| std::ptr::eq(x, c))).map(|(p, _)| p))
    }

    /// Le fichier (relatif à la racine) qui déclare cette fonction, rendue par [`Self::php_functions`].
    pub fn php_function_file(&self, f: &tenet_core::phpcheck::FnInfo) -> Option<&PathBuf> {
        let k = tenet_core::phpcheck::key(&f.name);
        self.php_fns.get(&k)?.iter().find_map(|(p, i)| self.files.get_key_value(&**p).filter(|(_, x)| x.php.functions.get(*i as usize).is_some_and(|x| std::ptr::eq(x, f))).map(|(p, _)| p))
    }

    /// La techno principale du projet, celle dont les outils résidents se préchargent (Mago,
    /// serveur de langage, ty) : voir [`main_family`].
    pub fn main_family(&self, root: &Path) -> Option<crate::lsp::Family> {
        main_family(root, self.files.keys().map(PathBuf::as_path))
    }

    /// Le projet déclare-t-il des fonctions ou classes PHP ?
    pub fn has_php(&self) -> bool {
        !self.php_classes.is_empty() || !self.php_fns.is_empty()
    }

    pub fn php_classes(&self, key: &str, skip: Option<&Path>) -> Vec<&tenet_core::phpcheck::ClassInfo> {
        self.php_classes.get(key).into_iter().flatten().filter(|(p, _)| Some(&**p) != skip).filter_map(|(p, i)| self.files.get(&**p)?.php.classes.get(*i as usize)).collect()
    }

    /// Les signatures du projet qui portent ce nom.
    pub fn signatures(&self, name: &str) -> Vec<(&PathBuf, &tenet_core::signature::Signature)> {
        let Some(found) = self.sig_names.get(&name.to_ascii_lowercase()) else { return Vec::new() };
        found.iter().filter_map(|(p, i)| self.files.get_key_value(&**p).and_then(|(k, f)| f.sigs.get(*i as usize).map(|s| (k, s)))).collect()
    }

    /// Les déclarations de ce nom exact (casse comprise), par dichotomie dans les symboles
    /// triés : la complétion en cherche une dizaine à chaque frappe.
    pub fn declared(&self, name: &str) -> &[SymbolRef] {
        let a = self.symbols.partition_point(|s| &*s.name < name);
        let b = a + self.symbols[a..].partition_point(|s| &*s.name == name);
        &self.symbols[a..b]
    }

    /// Un index fait de ces textes (chemins relatifs), pour les essais.
    #[cfg(test)]
    pub fn insert_for_tests(&mut self, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = PathBuf::from(path);
            self.files.insert(path.clone(), Arc::new(index_text(Language::from_path(&path), text)));
        }
        self.rebuild();
    }

    /// Les déclarations d'un nom (insensible à la casse, comme PHP pour les classes et fonctions),
    /// dans l'ordre des symboles. Par dichotomie dans les noms triés sans la casse ([`Names`]),
    /// puis dans les symboles de chacun : parcourir les 100 000 symboles d'un gros projet
    /// coûtait plus d'une milliseconde par nom (Ctrl-B, appels de la hiérarchie : un par appel).
    pub fn lookup(&self, name: &str) -> Vec<&SymbolRef> {
        let name = name.trim_start_matches('$');
        let (list, by) = (&self.names.list, &self.names.by_lower);
        if list.is_empty() {
            return self.symbols.iter().filter(|s| s.name.eq_ignore_ascii_case(name)).collect();
        }
        // Deux noms égaux sans la casse ASCII ont les mêmes minuscules : tous sont dans cette
        // plage (d'autres aussi, que la comparaison exacte écarte).
        let a = by.partition_point(|&i| lower_chars(&list[i as usize]).lt(lower_chars(name)));
        let b = a + by[a..].partition_point(|&i| lower_chars(&list[i as usize]).eq(lower_chars(name)));
        let mut runs: Vec<&[SymbolRef]> = by[a..b].iter().map(|&i| &*list[i as usize]).filter(|n| n.eq_ignore_ascii_case(name)).map(|n| self.declared(n)).collect();
        // Chaque nom est une tranche des symboles : dans leur ordre, comme le parcours.
        runs.sort_by_key(|r| r.as_ptr());
        runs.into_iter().flatten().collect()
    }

    /// [`Self::lookup`] par le parcours de tous les symboles (référence des essais).
    #[cfg(test)]
    pub fn lookup_linear(&self, name: &str) -> Vec<&SymbolRef> {
        let name = name.trim_start_matches('$');
        self.symbols.iter().filter(|s| s.name.eq_ignore_ascii_case(name)).collect()
    }
}

/// Les fichiers de l'index triés par chemin, chacun avec son chemin partagé.
fn sorted_files(files: &HashMap<PathBuf, Arc<FileIndex>>) -> Vec<(&PathBuf, &FileIndex, Arc<Path>)> {
    let mut sorted: Vec<(&PathBuf, &FileIndex, Arc<Path>)> = files.iter().map(|(p, f)| (p, &**f, Arc::from(p.as_path()))).collect();
    sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));
    sorted
}

/// Les symboles du projet, triés par nom, chemin, ligne.
fn build_symbols(sorted: &[(&PathBuf, &FileIndex, Arc<Path>)]) -> Vec<SymbolRef> {
    // Les chemins sont comparés une fois pour toutes (leur rang) : comparer deux `Path`
    // (composant par composant) des dizaines de milliers de fois coûtait 60 ms. Tri stable : à
    // nom, fichier et ligne égaux, l'ordre du fichier (celui que garde `patch_symbols`).
    let mut keyed = Vec::with_capacity(sorted.iter().map(|f| f.1.symbols.len()).sum());
    for (rank, (_, f, path)) in sorted.iter().enumerate() {
        for s in &f.symbols {
            keyed.push((rank as u32, SymbolRef { name: s.name.as_str().into(), kind: s.kind, path: path.clone(), line: s.line, container: s.container.as_deref().map(Arc::from) }));
        }
    }
    keyed.sort_by(|(ra, a), (rb, b)| a.name.cmp(&b.name).then(ra.cmp(rb)).then(a.line.cmp(&b.line)));
    // Dans un vecteur à la taille exacte : recueillis sur place, les symboles garderaient le
    // bloc des paires (rang, symbole), plus grand.
    let mut out = Vec::with_capacity(keyed.len());
    out.extend(keyed.into_iter().map(|(_, s)| s));
    out
}

/// Les noms distincts des symboles (triés).
fn names_of(symbols: &[SymbolRef]) -> Names {
    let mut names: Vec<Arc<str>> = Vec::new();
    for s in symbols {
        if names.last() != Some(&s.name) {
            names.push(s.name.clone());
        }
    }
    Names::new(names)
}

fn build_hierarchy(files: &HashMap<PathBuf, Arc<FileIndex>>) -> tenet_core::hierarchy::Hierarchy {
    let types = files.iter().filter_map(|(path, f)| Some((path.as_path(), tenet_core::hierarchy::Family::of(Language::from_path(path))?, f.types.as_slice())));
    tenet_core::hierarchy::Hierarchy::build(types)
}

// Les fichiers parcourus dans l'ordre des chemins, et chacun dans l'ordre de ses déclarations :
// les listes de chaque nom sont déjà triées par (fichier, rang), un ordre stable d'un démarrage
// à l'autre (la classe retenue parmi plusieurs homonymes, l'étape « cherché dans » d'un constat
// ne dépendent pas de la table).

fn build_sig_names(sorted: &[(&PathBuf, &FileIndex, Arc<Path>)]) -> Table {
    let mut sig_names: Table = HashMap::new();
    for (_, f, path) in sorted {
        for (i, s) in f.sigs.iter().enumerate() {
            sig_names.entry(s.name.to_ascii_lowercase()).or_insert_with(one).push((path.clone(), i as u32));
        }
    }
    sig_names
}

fn build_php(sorted: &[(&PathBuf, &FileIndex, Arc<Path>)]) -> (Table, Table) {
    let (mut fns, mut classes): (Table, Table) = Default::default();
    for (_, f, path) in sorted {
        for (i, x) in f.php.functions.iter().enumerate() {
            fns.entry(tenet_core::phpcheck::key(&x.name)).or_insert_with(one).push((path.clone(), i as u32));
        }
        for (i, x) in f.php.classes.iter().enumerate() {
            classes.entry(tenet_core::phpcheck::key(&x.name)).or_insert_with(one).push((path.clone(), i as u32));
        }
    }
    (fns, classes)
}

fn build_types(sorted: &[(&PathBuf, &FileIndex, Arc<Path>)]) -> (Table, Table, HashMap<String, String>) {
    let (mut tc, mut tf, mut tg): (Table, Table, HashMap<String, String>) = Default::default();
    // La variable globale gardée est la première affectée, dans l'ordre des chemins.
    for (_, f, path) in sorted {
        for (i, c) in f.phpt.classes.iter().enumerate() {
            tc.entry(tenet_core::phptypes::key(&c.fqn)).or_insert_with(one).push((path.clone(), i as u32));
        }
        for (i, x) in f.phpt.functions.iter().enumerate() {
            tf.entry(tenet_core::phptypes::key(&x.fqn)).or_insert_with(one).push((path.clone(), i as u32));
        }
        for (name, class) in &f.phpt.globals {
            tg.entry(name.clone()).or_insert_with(|| class.clone());
        }
    }
    (tc, tf, tg)
}

fn build_refs(files: &HashMap<PathBuf, Arc<FileIndex>>) -> HashMap<Box<str>, u32> {
    let mut refs: HashMap<Box<str>, u32> = HashMap::new();
    for f in files.values() {
        for (name, n) in f.refs.iter() {
            match refs.get_mut(name) {
                Some(c) => *c += n,
                None => {
                    refs.insert(name.into(), n);
                }
            }
        }
    }
    refs
}

fn build_norms(files: &HashMap<PathBuf, Arc<FileIndex>>) -> tenet_core::beliefs::Norms {
    tenet_core::beliefs::Norms::build(files.iter().map(|(p, f)| (p.as_path(), &f.beliefs)))
}

/// Un fichier changé, pour [`ProjectIndex::with_files`] : son ancienne analyse et la nouvelle
/// (vides : fichier nouveau, fichier retiré), et son chemin partagé par les nouvelles entrées.
struct Change<'a> {
    path: &'a Path,
    shared: Arc<Path>,
    old: &'a FileIndex,
    new: &'a FileIndex,
}

/// Les entrées de l'index qui viennent d'un des fichiers changés (comparaison des octets du
/// chemin, sans le découper en composants).
fn from_changed<'a>(changed: &'a [&'a Change]) -> impl Fn(&Path) -> bool + 'a {
    let set: Option<std::collections::HashSet<&std::ffi::OsStr>> = (changed.len() > 8).then(|| changed.iter().map(|c| c.path.as_os_str()).collect());
    move |p: &Path| match &set {
        Some(set) => set.contains(p.as_os_str()),
        None => changed.iter().any(|c| c.path.as_os_str() == p.as_os_str()),
    }
}

/// Les symboles avec ceux des fichiers changés remplacés : ceux des autres fichiers gardent leur
/// ordre, ceux des fichiers changés (triés comme dans `build_symbols`) y sont fusionnés.
fn patch_symbols(old: &Arc<Vec<SymbolRef>>, changed: &[Change]) -> Arc<Vec<SymbolRef>> {
    let changed: Vec<&Change> = changed.iter().filter(|c| c.old.symbols != c.new.symbols).collect();
    if changed.is_empty() {
        return old.clone();
    }
    let gone = from_changed(&changed);
    // Les fichiers changés sont dans l'ordre des chemins, leurs symboles dans l'ordre du
    // fichier : le tri stable donne (nom, chemin, ligne, rang dans le fichier).
    let mut add: Vec<SymbolRef> = changed
        .iter()
        .flat_map(|c| c.new.symbols.iter().map(|s| SymbolRef { name: s.name.as_str().into(), kind: s.kind, path: c.shared.clone(), line: s.line, container: s.container.as_deref().map(Arc::from) }))
        .collect();
    add.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)).then(a.line.cmp(&b.line)));
    let mut out = Vec::with_capacity(old.len() + add.len());
    let mut add = add.into_iter().peekable();
    for s in old.iter().filter(|s| !gone(&s.path)) {
        // Jamais le même fichier des deux côtés : (nom, chemin) suffit à les ordonner.
        while let Some(a) = add.next_if(|a| (&*a.name, &*a.path) < (&*s.name, &*s.path)) {
            out.push(a);
        }
        out.push(s.clone());
    }
    out.extend(add);
    Arc::new(out)
}

/// Les noms distincts des symboles : la liste précédente s'ils n'ont pas changé ; sinon, la
/// nouvelle liste, et son ordre sans la casse tiré du précédent (les rangs décalés, les noms
/// nouveaux placés par dichotomie) au lieu d'un nouveau tri, tant qu'il y a peu de noms nouveaux.
fn patch_names(old: &Arc<Names>, symbols: &[SymbolRef]) -> Arc<Names> {
    let mut list: Vec<Arc<str>> = Vec::with_capacity(old.list.len() + 16);
    for s in symbols {
        if list.last() != Some(&s.name) {
            list.push(s.name.clone());
        }
    }
    if list == old.list {
        return old.clone();
    }
    // Les deux listes sont triées : le rang nouveau de chaque nom ancien (None : disparu), et les
    // rangs des noms nouveaux.
    let (mut moved, mut added) = (Vec::with_capacity(old.list.len()), Vec::new());
    let mut j = 0;
    for name in &old.list {
        while j < list.len() && list[j] < *name {
            added.push(j as u32);
            j += 1;
        }
        if j < list.len() && list[j] == *name {
            moved.push(Some(j as u32));
            j += 1;
        } else {
            moved.push(None);
        }
    }
    added.extend(j as u32..list.len() as u32);
    if added.len() > 64 {
        return Arc::new(Names::new(list));
    }
    // L'ordre sans la casse est celui de (minuscules, rang) : les rangs décalés le gardent.
    let mut by_lower: Vec<u32> = old.by_lower.iter().filter_map(|&i| moved[i as usize]).collect();
    for j in added {
        let lower: String = lower_chars(&list[j as usize]).collect();
        let at = by_lower.partition_point(|&i| lower_chars(&list[i as usize]).cmp(lower.chars()).then(i.cmp(&j)).is_lt());
        by_lower.insert(at, j);
    }
    Arc::new(Names { list, by_lower })
}

/// Une table nom → (fichier, rang) avec les entrées des fichiers changés remplacées ; `keys` :
/// la clé de chaque déclaration d'un fichier, dans l'ordre des rangs. Partagée telle quelle si
/// aucun fichier changé n'y change de clés.
fn patch_table(old: &Arc<Table>, changed: &[Change], keys: impl Fn(&FileIndex) -> Vec<String>) -> Arc<Table> {
    let diffs: Vec<(&Change, Vec<String>, Vec<String>)> = changed.iter().map(|c| (c, keys(c.old), keys(c.new))).filter(|(_, a, b)| a != b).collect();
    if diffs.is_empty() {
        return old.clone();
    }
    let mut t: Table = (**old).clone();
    for (c, before, after) in diffs {
        for k in &before {
            if let Some(list) = t.get_mut(k) {
                list.retain(|(p, _)| p.as_os_str() != c.path.as_os_str());
                if list.is_empty() {
                    t.remove(k);
                }
            }
        }
        // Chaque liste reste triée par (fichier, rang), comme dans `build_sig_names`.
        for (i, k) in after.into_iter().enumerate() {
            let list = t.entry(k).or_insert_with(one);
            let at = list.partition_point(|(p, r)| (&**p, *r) < (c.path, i as u32));
            list.insert(at, (c.shared.clone(), i as u32));
        }
    }
    Arc::new(t)
}

/// Les nombres de références avec ceux des fichiers changés retranchés puis ajoutés de nouveau.
fn patch_refs(old: &Arc<HashMap<Box<str>, u32>>, changed: &[Change]) -> Arc<HashMap<Box<str>, u32>> {
    let changed: Vec<&Change> = changed.iter().filter(|c| c.old.refs != c.new.refs).collect();
    if changed.is_empty() {
        return old.clone();
    }
    let mut refs = (**old).clone();
    for c in changed {
        for (name, n) in c.old.refs.iter() {
            if let Some(count) = refs.get_mut(name) {
                *count -= n.min(*count);
                if *count == 0 {
                    refs.remove(name);
                }
            }
        }
        for (name, n) in c.new.refs.iter() {
            match refs.get_mut(name) {
                Some(count) => *count += n,
                None => {
                    refs.insert(name.into(), n);
                }
            }
        }
    }
    Arc::new(refs)
}

/// Les variables globales du projet : la première affectée, dans l'ordre des chemins.
fn build_globals(files: &HashMap<PathBuf, Arc<FileIndex>>) -> HashMap<String, String> {
    let mut with: Vec<(&PathBuf, &FileIndex)> = files.iter().filter(|(_, f)| !f.phpt.globals.is_empty()).map(|(p, f)| (p, &**f)).collect();
    with.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let mut tg = HashMap::new();
    for (_, f) in with {
        for (name, class) in &f.phpt.globals {
            tg.entry(name.clone()).or_insert_with(|| class.clone());
        }
    }
    tg
}

/// L'index sert de base de classes à l'inférence de types PHP.
impl tenet_core::phptypes::Classes for ProjectIndex {
    fn classes(&self, key: &str) -> Vec<&tenet_core::phptypes::Class> {
        self.types_classes.get(key).into_iter().flatten().filter_map(|(p, i)| self.files.get(&**p)?.phpt.classes.get(*i as usize)).collect()
    }
    fn functions(&self, key: &str) -> Vec<&tenet_core::phptypes::Function> {
        self.types_fns.get(key).into_iter().flatten().filter_map(|(p, i)| self.files.get(&**p)?.phpt.functions.get(*i as usize)).collect()
    }
    fn global(&self, name: &str) -> Option<String> {
        self.types_globals.get(name).cloned()
    }
}

const INDEXED: &[&str] = &["php", "phtml", "inc", "py", "pyi", "js", "mjs", "cjs", "jsx", "ts", "tsx", "mts"];

/// La première image utile est-elle affichée ? Avant, l'index ne tourne qu'à deux fils : le
/// reste de la machine est à l'interface (contexte graphique, onglets, première image).
static UI_READY: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());

/// La première image utile est affichée : l'index passe à pleine puissance.
pub fn ui_ready() {
    *UI_READY.0.lock().unwrap() = true;
    UI_READY.1.notify_all();
}

/// Attend la première image utile (au plus 2 s : l'index n'en dépend pas pour finir).
fn wait_ui_ready() {
    let ready = UI_READY.0.lock().unwrap();
    let _ = UI_READY.1.wait_timeout_while(ready, std::time::Duration::from_secs(2), |r| !*r);
}

#[derive(Default)]
pub struct Indexer {
    pub index: Arc<Mutex<Option<Arc<ProjectIndex>>>>,
    pub busy: Arc<Mutex<bool>>,
    /// L'interface à réveiller à la fin (absente tant que la fenêtre n'existe pas).
    wake: Arc<Mutex<Option<egui::Context>>>,
    /// Fichiers enregistrés à réindexer, relectures du disque : le fil qui s'en charge (créé à
    /// la première demande).
    updates: Mutex<Option<std::sync::mpsc::Sender<Job>>>,
}

/// Une demande au fil des mises à jour de l'index.
enum Job {
    /// Un fichier enregistré : (racine, chemin relatif).
    File(PathBuf, PathBuf),
    /// Relire le disque (racine, réglages, dossiers exclus) : fichiers créés, modifiés ou
    /// supprimés hors de Tenet.
    Disk(PathBuf, Box<Settings>, Vec<PathBuf>),
}

impl Job {
    fn root(&self) -> &Path {
        match self {
            Job::File(r, _) | Job::Disk(r, ..) => r,
        }
    }
}

impl Indexer {
    pub fn current(&self) -> Option<Arc<ProjectIndex>> {
        self.index.lock().ok()?.clone()
    }

    pub fn is_busy(&self) -> bool {
        self.busy.lock().map(|b| *b).unwrap_or(false)
    }

    /// L'interface existe : l'index la réveillera en finissant.
    pub fn attach(&self, ctx: &egui::Context) {
        *self.wake.lock().unwrap() = Some(ctx.clone());
    }

    /// Indexe tout le projet en arrière-plan. Sans `ctx` (au lancement, avant la fenêtre),
    /// [`Self::attach`] le donnera. `use_cache` : reprendre les analyses gardées sur disque des
    /// fichiers inchangés (faux : tout réanalyser, « Réindexer »).
    pub fn start(&self, ctx: Option<&egui::Context>, root: &Path, settings: &Settings, excluded: &[PathBuf], use_cache: bool) {
        *self.busy.lock().unwrap() = true;
        if let Some(ctx) = ctx {
            self.attach(ctx);
        }
        let (slot, busy, wake, root, settings, excluded) = (self.index.clone(), self.busy.clone(), self.wake.clone(), root.to_path_buf(), settings.clone(), excluded.to_vec());
        std::thread::Builder::new()
            .name("tenet-index".into())
            .spawn(move || {
                crate::platform::background_thread();
                let started = Instant::now();
                let cache_file = cache_file(&root);
                // Le cache se lit pendant que les fichiers se listent.
                let cached = cache_file.clone().filter(|_| use_cache).and_then(|f| {
                    std::thread::Builder::new()
                        .name("tenet-index-cache".into())
                        .spawn(move || {
                            let t = Instant::now();
                            let c = index_cache::load(&f, &index_cache::Key::current());
                            crate::prof::startup(&format!("index : cache lu ({} entrées, {:.1} ms)", c.as_ref().map_or(0, |c| c.len()), t.elapsed().as_secs_f64() * 1000.0));
                            c
                        })
                        .ok()
                });
                let listed = list_code_files_without(&root, &settings, &excluded);
                crate::prof::startup(&format!("index : {} fichiers listés", listed.len()));
                let cached = cached.and_then(|h| h.join().ok()).flatten();
                let had_cache = cached.is_some();
                let cached_len = cached.as_ref().map_or(0, |c| c.len());
                let stamped = stamp_files(&root, listed);
                let (reused, files) = index_cache::split(cached.unwrap_or_default(), stamped);
                crate::prof::startup(&format!("index : {} fichiers repris du cache, {} à analyser", reused.len(), files.len()));
                // À réécrire : des fichiers analysés, ou supprimés depuis.
                let changed = !had_cache || !files.is_empty() || reused.len() != cached_len;
                let results = analyse_files(&root, &files, true);
                let vendor = Arc::new(crate::deps::composer_text(&root));
                let mut index = ProjectIndex { vendor, ..Default::default() };
                for (rel, stamp, idx) in reused.into_iter().chain(results) {
                    index.stamps.insert(rel.clone(), stamp);
                    index.files.insert(rel, Arc::new(idx));
                }
                crate::prof::startup("index : entrées rangées");
                index.rebuild();
                index.ms = started.elapsed().as_millis() as u64;
                crate::prof::startup(&format!("index : analysé et assemblé ({} ms)", index.ms));
                write_phpstan_bootstrap(&root, &index);
                crate::prof::startup("index : prêt (amorce PHPStan écrite)");
                let index = Arc::new(index);
                *slot.lock().unwrap() = Some(index.clone());
                *busy.lock().unwrap() = false;
                let ctx = wake.lock().unwrap().clone();
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
                if changed && let Some(f) = cache_file {
                    save_cache(&f, &index);
                    crate::prof::startup("index : cache écrit");
                }
            })
            .ok();
    }
}

/// La date et la taille de chaque fichier listé ; les fichiers trop gros (jamais analysés) sont
/// écartés : ni repris du cache, ni à analyser.
fn stamp_files(root: &Path, listed: Vec<PathBuf>) -> Vec<(PathBuf, Option<Stamp>)> {
    listed
        .into_iter()
        .map(|rel| {
            let stamp = std::fs::metadata(root.join(&rel)).ok().and_then(|m| Stamp::of(&m));
            (rel, stamp)
        })
        .filter(|(_, s)| s.is_none_or(|s| s.size <= MAX_SIZE))
        .collect()
}

/// L'analyse de ces fichiers (chemins relatifs), sur tous les cœurs. `startup` : au lancement,
/// deux fils seulement tant que la première image n'est pas affichée.
fn analyse_files(root: &Path, files: &[PathBuf], startup: bool) -> Vec<(PathBuf, Stamp, FileIndex)> {
    // Les plus gros d'abord : un fichier de 2 Mo (bundle, gros script) pris en dernier
    // laisserait tous les autres fils inoccupés pendant sa seconde d'analyse.
    let mut files: Vec<(u64, &PathBuf)> = files.iter().map(|f| (std::fs::metadata(root.join(f)).map_or(0, |m| m.len()), f)).collect();
    files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let files: Vec<&PathBuf> = files.into_iter().map(|(_, f)| f).collect();
    let files = &files;
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(files.len()));
    // Pas plus de fils que de travail (8 fichiers chacun au moins) : avec le cache, il reste
    // souvent un ou deux fichiers, et l'index n'attend pas la première image.
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16).min(files.len().div_ceil(8)).max(1);
    std::thread::scope(|s| {
        for worker in 0..workers {
            let (next, results) = (&next, &results);
            s.spawn(move || {
                crate::platform::background_thread();
                if startup && worker >= 2 {
                    wait_ui_ready();
                }
                let mut local = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(rel) = files.get(i) else { break };
                    if let Some((stamp, idx)) = index_file(&root.join(rel)) {
                        local.push(((*rel).clone(), stamp, idx));
                    }
                }
                results.lock().unwrap().extend(local);
            });
        }
    });
    results.into_inner().unwrap()
}

#[cfg(test)]
#[path = "project_bench.rs"]
mod bench;

/// Indexe tout le projet sans cache (mesures).
#[cfg(test)]
pub fn build(root: &Path, settings: &Settings) -> ProjectIndex {
    build_without(root, settings, &[])
}

/// [`build`] sans les dossiers exclus du projet.
pub fn build_without(root: &Path, settings: &Settings, excluded: &[PathBuf]) -> ProjectIndex {
    let started = Instant::now();
    let files = list_code_files_without(root, settings, excluded);
    let vendor = Arc::new(crate::deps::composer_text(&root));
    let mut index = ProjectIndex { vendor, ..Default::default() };
    for (rel, stamp, idx) in analyse_files(root, &files, false) {
        index.stamps.insert(rel.clone(), stamp);
        index.files.insert(rel, Arc::new(idx));
    }
    index.rebuild();
    index.ms = started.elapsed().as_millis() as u64;
    index
}

impl Indexer {
    /// Réindexe un fichier enregistré, sur un fil à part : l'analyse du fichier et la
    /// reconstruction des tables (des dizaines de ms sur un gros projet) ne bloquent plus
    /// l'interface. Les demandes rapprochées (remplacer dans le projet, refactorisation) sont
    /// regroupées en une seule reconstruction ; l'interface est réveillée à la fin.
    pub fn update_file(&self, root: &Path, path: &Path) {
        let Ok(rel) = path.strip_prefix(root) else {
            return;
        };
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return;
        };
        if !INDEXED.contains(&ext) || self.current().is_none() {
            return;
        }
        self.send(Job::File(root.to_path_buf(), rel.to_path_buf()));
    }

    /// Relit le disque en arrière-plan : les fichiers créés, modifiés (date ou taille) ou
    /// supprimés hors de Tenet (git, terminal, autre éditeur, corbeille) sont réindexés. Seuls
    /// les fichiers sont listés et leurs dates relevées : appelé sur un événement (retour dans
    /// la fenêtre, HEAD ou `git status` changés, fichiers supprimés), jamais en continu.
    pub fn refresh(&self, root: &Path, settings: &Settings, excluded: &[PathBuf]) {
        if self.current().is_none() || self.is_busy() {
            return;
        }
        self.send(Job::Disk(root.to_path_buf(), Box::new(settings.clone()), excluded.to_vec()));
    }

    fn send(&self, job: Job) {
        let mut tx = self.updates.lock().unwrap_or_else(|e| e.into_inner());
        let job = match tx.as_ref() {
            Some(t) => match t.send(job) {
                Ok(()) => return,
                Err(e) => e.0,
            },
            None => job,
        };
        let (sender, rx) = std::sync::mpsc::channel::<Job>();
        let (slot, wake) = (self.index.clone(), self.wake.clone());
        let spawned = std::thread::Builder::new().name("tenet-index-update".into()).spawn(move || {
            while let Ok(first) = rx.recv() {
                // Tout ce qui attend déjà : une seule reconstruction.
                let mut jobs = vec![first];
                jobs.extend(rx.try_iter());
                crate::prof::time("index : fichiers enregistrés réindexés", || apply_updates(&slot, jobs));
                let ctx = wake.lock().unwrap().clone();
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            }
        });
        if spawned.is_ok() && sender.send(job).is_ok() {
            *tx = Some(sender);
        }
    }
}

/// Les fichiers enregistrés, réanalysés, remplacent les leurs dans une nouvelle version de
/// l'index (les autres analyses sont partagées, pas copiées), mise à jour par
/// [`ProjectIndex::with_files`] et non plus reconstruite. Un fichier disparu, ou devenu trop
/// gros, en sort, comme d'une indexation complète.
fn apply_updates(slot: &Mutex<Option<Arc<ProjectIndex>>>, jobs: Vec<Job>) {
    let Some(current) = slot.lock().unwrap().clone() else { return };
    let Some(root) = jobs.first().map(|j| j.root().to_path_buf()) else { return };
    // Un autre projet entre-temps : ses demandes sont écartées.
    let mut rels: Vec<PathBuf> = Vec::new();
    let mut disk = false;
    for job in jobs.into_iter().filter(|j| j.root() == root) {
        match job {
            Job::File(_, rel) => rels.push(rel),
            Job::Disk(_, settings, excluded) if !disk => {
                disk = true;
                rels.extend(disk_changes(&current, &root, &settings, &excluded));
            }
            Job::Disk(..) => {}
        }
    }
    if rels.is_empty() {
        return;
    }
    let (next, defines_changed) = reindexed(&current, &root, rels);
    if defines_changed {
        write_phpstan_bootstrap(&root, &next);
    }
    let next = Arc::new(next);
    {
        let mut s = slot.lock().unwrap();
        // L'index a été remplacé pendant ce temps (projet réindexé ou changé) : ne rien écraser.
        if !s.as_ref().is_some_and(|c| Arc::ptr_eq(c, &current)) {
            return;
        }
        *s = Some(next.clone());
    }
    drop(current);
    if let Some(f) = cache_file(&root) {
        save_cache_later(f, next);
    }
}

/// Les fichiers (chemins relatifs) que le disque a changés depuis leur analyse : nouveaux,
/// modifiés (date ou taille), disparus ou sortis du projet.
fn disk_changes(current: &ProjectIndex, root: &Path, settings: &Settings, excluded: &[PathBuf]) -> Vec<PathBuf> {
    let stamped = stamp_files(root, list_code_files_without(root, settings, excluded));
    let listed: std::collections::HashSet<&PathBuf> = stamped.iter().map(|(p, _)| p).collect();
    let mut rels: Vec<PathBuf> = stamped.iter().filter(|(p, s)| s.is_none() || current.stamp(p) != *s).map(|(p, _)| p.clone()).collect();
    rels.extend(current.files.keys().filter(|p| !listed.contains(p)).cloned());
    rels
}

/// L'index après relecture du disque ([`Indexer::refresh`]) ; None : rien n'a changé.
#[cfg(test)]
pub(crate) fn refreshed(current: &ProjectIndex, root: &Path, settings: &Settings, excluded: &[PathBuf]) -> Option<ProjectIndex> {
    let rels = disk_changes(current, root, settings, excluded);
    (!rels.is_empty()).then(|| reindexed(current, root, rels).0)
}

/// La nouvelle version de l'index après ces fichiers (chemins relatifs à `root`) enregistrés,
/// créés ou supprimés, avec les fichiers de vendor (en stub) qu'ils se mettent à nommer ; et
/// si leurs `define()` ont changé (l'amorce de PHPStan est à réécrire).
pub(crate) fn reindexed(current: &ProjectIndex, root: &Path, mut rels: Vec<PathBuf>) -> (ProjectIndex, bool) {
    // Une classe de vendor (en stub) que le fichier enregistré se met à nommer : indexée avec lui.
    let vendor = root.join(crate::deps::composer_vendor(root));
    let saved: Vec<PathBuf> = rels.iter().filter(|r| r.extension().is_some_and(|e| e == "php") && !root.join(r).starts_with(&vendor)).map(|r| root.join(r)).collect();
    if !saved.is_empty() && vendor.is_dir() {
        let mut loaded: std::collections::HashSet<PathBuf> = current.files.keys().map(|r| root.join(r)).filter(|p| p.starts_with(&vendor)).collect();
        for p in crate::deps::reached_vendor(root, &saved, &mut loaded) {
            if let Ok(rel) = p.strip_prefix(root) {
                rels.push(rel.to_path_buf());
            }
        }
    }
    let mut defines_changed = false;
    let mut seen = std::collections::HashSet::new();
    let mut changes = Vec::new();
    for rel in rels {
        // Le même fichier deux fois.
        if !seen.insert(rel.clone()) {
            continue;
        }
        let new = index_file(&root.join(&rel));
        let old = current.files.get(&rel).map(|f| f.defines.len());
        defines_changed |= match &new {
            Some((_, idx)) => old != Some(idx.defines.len()) || !idx.defines.is_empty(),
            None => old.is_some_and(|n| n > 0),
        };
        changes.push((rel, new));
    }
    (current.with_files(changes), defines_changed)
}

/// Le fichier de cache de l'index d'un projet : `<état>/tenet/index/<empreinte de la racine>.bin`
/// (~/.local/state sous Linux), jamais dans le projet.
fn cache_file(root: &Path) -> Option<PathBuf> {
    // Les tests n'écrivent jamais dans le dossier d'état de l'utilisateur.
    if !crate::platform::disk_caches() {
        return None;
    }
    Some(index_cache::file_for(&crate::platform::state_dir()?.join("tenet").join("index"), root))
}

fn save_cache(file: &Path, index: &ProjectIndex) {
    let entries = index.files.iter().filter_map(|(p, f)| Some((p.as_path(), *index.stamps.get(p)?, &**f)));
    if let Err(e) = index_cache::save(file, &index_cache::Key::current(), entries) {
        crate::prof::startup(&format!("index : cache non écrit ({e})"));
    }
}

/// Réécrit le cache après des enregistrements, une fois le calme revenu (3 s sans nouvel
/// enregistrement), sur un fil à part. Un cache en retard n'est jamais faux : chaque entrée
/// garde la date du fichier analysé, un fichier plus récent est réanalysé au lancement.
fn save_cache_later(file: PathBuf, index: Arc<ProjectIndex>) {
    type Job = (PathBuf, Arc<ProjectIndex>);
    static TX: Mutex<Option<std::sync::mpsc::Sender<Job>>> = Mutex::new(None);
    let mut tx = TX.lock().unwrap_or_else(|e| e.into_inner());
    if tx.is_none() {
        let (sender, rx) = std::sync::mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new().name("tenet-index-save".into()).spawn(move || {
            while let Ok(mut job) = rx.recv() {
                while let Ok(newer) = rx.recv_timeout(Duration::from_secs(3)) {
                    if newer.0 != job.0 {
                        save_cache(&job.0, &job.1);
                    }
                    job = newer;
                }
                save_cache(&job.0, &job.1);
            }
        });
        if spawned.is_ok() {
            *tx = Some(sender);
        }
    }
    if let Some(tx) = tx.as_ref() {
        let _ = tx.send((file, index));
    }
}

/// Au-delà, un fichier n'est pas analysé : généré ou minifié.
const MAX_SIZE: u64 = 3 << 20;

/// L'analyse d'un fichier, avec sa date et sa taille relevées avant la lecture (modifié
/// pendant, il sera réanalysé au prochain lancement).
fn index_file(path: &Path) -> Option<(Stamp, FileIndex)> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_SIZE {
        return None;
    }
    let stamp = Stamp::of(&meta)?;
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some((stamp, index_text(Language::from_path(path), &text)))
}

fn list_code_files(root: &Path, settings: &Settings) -> Vec<PathBuf> {
    list_code_files_without(root, settings, &[])
}

/// Les fichiers à indexer, sans les dossiers exclus du projet (marqués « Exclu » dans l'arbre :
/// bundles générés, copies, bibliothèques recopiées…), comme le fait IntelliJ.
fn list_code_files_without(root: &Path, settings: &Settings, excluded: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = crate::search::code_files_without(root, settings, INDEXED, excluded);
    // vendor en stub : seuls ses fichiers que le projet atteint, et ses fonctions chargées
    // d'office (env(), collect()…).
    if crate::deps::vendor_stubs(root, settings) {
        // Un vendor hors du projet (dossier parent partagé) reste à Mago : l'index ne garde que
        // des chemins du projet.
        let reached = crate::deps::reached_vendor(root, &files, &mut Default::default());
        files.extend(reached.into_iter().filter(|p| p.starts_with(root)));
    }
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
    write_if_changed(&dir.join(".gitignore"), "# Dossier de travail de tenet, jamais versionné.\n*\n".as_bytes());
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
    write_if_changed(&dir.join("constants.php"), php.as_bytes());
    write_if_changed(&dir.join("phpstan.neon"), neon.as_bytes());
}

/// Écrit un fichier, sauf s'il a déjà ce contenu (sa date ne bouge pas pour rien à chaque
/// lancement : PHPStan et les observateurs de fichiers n'ont rien à refaire).
fn write_if_changed(path: &Path, content: &[u8]) {
    if std::fs::read(path).is_ok_and(|old| old == content) {
        return;
    }
    let _ = std::fs::write(path, content);
}

/// Tout l'index, champ par champ (sauf la durée) : la première différence entre `a` et `b`
/// (None : identiques). Les listes des tables sont comparées dans leur ordre.
#[cfg(test)]
pub(crate) fn index_diff(a: &ProjectIndex, b: &ProjectIndex) -> Option<String> {
    fn ne<T: PartialEq + std::fmt::Debug>(what: &str, x: T, y: T) -> Option<String> {
        (x != y).then(|| {
            let (x, y) = (format!("{x:?}"), format!("{y:?}"));
            let cut = |s: &str| s.chars().take(600).collect::<String>();
            format!("{what} différents\n  mis à jour : {}\n  refait     : {}", cut(&x), cut(&y))
        })
    }
    let mut pa: Vec<&PathBuf> = a.files.keys().collect();
    let mut pb: Vec<&PathBuf> = b.files.keys().collect();
    pa.sort();
    pb.sort();
    if let Some(d) = ne("fichiers", &pa, &pb) {
        return Some(d);
    }
    for p in pa {
        if index_cache::encoded(&*a.files[p]) != index_cache::encoded(&*b.files[p]) {
            return Some(format!("analyse de {} différente", p.display()));
        }
    }
    let sym = |ix: &ProjectIndex| ix.symbols.iter().map(|s| (s.name.clone(), s.kind, s.path.to_path_buf(), s.line, s.container.clone())).collect::<Vec<_>>();
    let table = |t: &Table| {
        let mut v: Vec<(String, Vec<(PathBuf, u32)>)> = t.iter().map(|(k, l)| (k.clone(), l.iter().map(|(p, i)| (p.to_path_buf(), *i)).collect())).collect();
        v.sort();
        v
    };
    let refs = |ix: &ProjectIndex| {
        let mut v: Vec<(String, u32)> = ix.refs.iter().map(|(k, n)| (k.to_string(), *n)).collect();
        v.sort();
        v
    };
    ne("dates", &a.stamps, &b.stamps)
        .or_else(|| ne("symboles", sym(a), sym(b)))
        .or_else(|| ne("noms", &a.names.list, &b.names.list))
        .or_else(|| ne("noms sans la casse", &a.names.by_lower, &b.names.by_lower))
        .or_else(|| ne("sig_names", table(&a.sig_names), table(&b.sig_names)))
        .or_else(|| ne("php_fns", table(&a.php_fns), table(&b.php_fns)))
        .or_else(|| ne("php_classes", table(&a.php_classes), table(&b.php_classes)))
        .or_else(|| ne("types_classes", table(&a.types_classes), table(&b.types_classes)))
        .or_else(|| ne("types_fns", table(&a.types_fns), table(&b.types_fns)))
        .or_else(|| ne("variables globales", &a.types_globals, &b.types_globals))
        .or_else(|| ne("références", refs(a), refs(b)))
        .or_else(|| ne("hiérarchie", &a.hierarchy, &b.hierarchy))
        .or_else(|| ne("conventions", &a.norms, &b.norms))
        .or_else(|| ne("vendor", &a.vendor, &b.vendor))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La techno principale : le plus de fichiers de code, hors fichiers générés ; le marqueur
    /// de la racine départage.
    #[test]
    fn main_technology() {
        use crate::lsp::Family;
        let dir = std::env::temp_dir().join(format!("tenet-main-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = |spec: &[(&str, usize)]| -> Vec<PathBuf> { spec.iter().flat_map(|(pat, n)| (0..*n).map(move |i| PathBuf::from(pat.replace('#', &i.to_string())))).collect() };
        let main = |files: &[PathBuf]| main_family(&dir, files.iter().map(PathBuf::as_path));
        // Le crm : 691 JS compilés dans assets/build, 160 sources JS, 335 PHP.
        let crm = paths(&[("assets/build/b#.js", 691), ("assets/src/s#.js", 153), ("lib/x#.min.js", 20), ("classes/c#.php", 335), ("scripts/s#.py", 23)]);
        assert_eq!(main(&crm), Some(Family::Php));
        // Un projet Python avec quelques pages PHP.
        let py = paths(&[("app/m#.py", 57), ("web/p#.php", 3), (".venv/lib/site-packages/x#.py", 900)]);
        assert_eq!(main(&py), Some(Family::Python));
        // Rust et Python : Rust.
        let rs = paths(&[("src/m#.rs", 142), ("tools/t#.py", 45), ("target/debug/build/x#.rs", 300)]);
        assert_eq!(main(&rs), Some(Family::Rust));
        // Égalité : le marqueur de la racine décide.
        let tie = paths(&[("a#.py", 5), ("b#.php", 5)]);
        std::fs::write(dir.join("pyproject.toml"), "").unwrap();
        assert_eq!(main(&tie), Some(Family::Python));
        // Aucun fichier de code : le seul marqueur.
        assert_eq!(main(&[]), Some(Family::Python));
        std::fs::write(dir.join("composer.json"), "{}").unwrap();
        assert_eq!(main(&[]), None);
        assert_eq!(main(&paths(&[("README.md", 1), ("style.css", 1)])), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Mémoire des tables de l'index (assemblées par `rebuild`), table par table :
    ///   TENET_BENCH_MEM=1 TENET_BENCH_ROOT=<projet> cargo test --profile fast -p tenet-app \
    ///     index_tables_memory -- --ignored --nocapture
    #[test]
    #[ignore]
    fn index_tables_memory() {
        let Some(root) = std::env::var_os("TENET_BENCH_ROOT").map(PathBuf::from) else { return };
        assert!(crate::memcount::on(), "TENET_BENCH_MEM=1");
        let mb = |a: usize, b: usize| (a as f64 - b as f64) / (1024.0 * 1024.0);
        let live = crate::memcount::live;
        let mut ix = build(&root, &Settings::default());
        let all = live();
        // Temps de processeur du processus (tous les fils de rebuild), en ms.
        let cpu_ms = || {
            // SAFETY: getrusage écrit dans la structure, sur la pile.
            let mut r: libc::rusage = unsafe { std::mem::zeroed() };
            unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut r) };
            let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
            tv(r.ru_utime) + tv(r.ru_stime)
        };
        let (mut wall, mut cpu) = (Vec::new(), Vec::new());
        for _ in 0..15 {
            let (t, c) = (Instant::now(), cpu_ms());
            ix.rebuild();
            wall.push(t.elapsed().as_secs_f64() * 1000.0);
            cpu.push(cpu_ms() - c);
        }
        wall.sort_by(f64::total_cmp);
        cpu.sort_by(f64::total_cmp);
        println!("index : {} fichiers, {} symboles, {:.1} Mo vivants ; rebuild médian {:.1} ms (minimum {:.1}), processeur médian {:.0} ms (minimum {:.0})", ix.files.len(), ix.symbols.len(), all as f64 / 1048576.0, wall[7], wall[0], cpu[7], cpu[0]);
        let mut at = live();
        let mut step = |label: &str, at: &mut usize| {
            let now = live();
            println!("   {:>7.2} Mo  {label}", mb(*at, now));
            *at = now;
        };
        ix.symbols = Default::default();
        step("symbols", &mut at);
        ix.names = Default::default();
        step("names", &mut at);
        ix.sig_names = Default::default();
        step("sig_names", &mut at);
        ix.php_fns = Default::default();
        ix.php_classes = Default::default();
        step("php_fns + php_classes", &mut at);
        ix.refs = Default::default();
        step("refs", &mut at);
        ix.hierarchy = Default::default();
        step("hierarchy", &mut at);
        ix.norms = Default::default();
        step("norms", &mut at);
        ix.types_classes = Default::default();
        ix.types_fns = Default::default();
        ix.types_globals = Default::default();
        step("types_*", &mut at);
        ix.stamps = Default::default();
        step("stamps", &mut at);
        ix.files = Default::default();
        step("files (FileIndex)", &mut at);
    }

    fn assert_same(a: &ProjectIndex, b: &ProjectIndex, step: &str) {
        if let Some(d) = index_diff(a, b) {
            panic!("{step} : {d}");
        }
    }

    /// Le texte de chaque variante d'un fichier du projet d'essai (None : fichier absent).
    fn variant(file: &str, v: usize) -> Option<String> {
        let php = |body: &str| Some(format!("<?php\n{body}\n"));
        match (file, v % 7) {
            (_, 0) => None,
            ("a.php", 1) => php("namespace App;\nclass Base { function run() { return $this->go(); } function go() {} }\nfunction helper() { return new Base(); }\ndefine('A_CONST', 1);\n$app = new Base();"),
            ("a.php", 2) => php("namespace App;\n\n\nclass Base {\n  function run() {\n    return $this->go() + $this->go();\n  }\n  function go() {}\n}\nfunction helper() { return new Base(); }\ndefine('A_CONST', 1);\n$app = new Base();"),
            ("a.php", 3) => php("namespace App;\nclass Base { function run() {} function go() {} function added(): int { return 1; } }\nfunction helper() {}\nfunction other() { helper(); }\ndefine('A_CONST', getenv('X'));"),
            ("a.php", 4) => php("namespace App;\nclass Renamed extends Base2 implements Shape { function run() {} }\ninterface Shape { function area(); }\nconst LIMIT = 3;\n$other = new Renamed();"),
            ("a.php", 5) => php("function dup() {} function dup() {} class Dup { function dup() {} }\nfunction go() {} trait T { function t() {} }"),
            ("a.php", _) => php("class Base { function run() { $r = mysqli_query($c, 'x'); if (!$r) { return; } } }"),
            ("b.php", 1) => php("class Child extends Base { function run() { parent::run(); } function go() {} }"),
            ("b.php", 2) => php("class Child extends Other { function run() {} }\nclass Other implements Shape { function area() { return 1; } }"),
            ("b.php", 3) => php("class Child extends Base implements Shape { function run() {} function area() {} }\nfunction helper() {}"),
            ("b.php", 4) => php("\n\nclass Child extends Base { function run() { parent::run(); } function go() {} }"),
            ("b.php", 5) => php("abstract class Child extends Base { abstract function run(); }\nenum Kind { case A; function label() {} }"),
            ("b.php", _) => php("class child extends base { function RUN() {} }\nfunction Helper() {}"),
            ("sub/c.php", 1) => php("namespace Sub;\nclass Base { function go() {} }\nclass Leaf extends Base {}\nfunction helper() { $x = new Leaf(); $x->go(); }"),
            ("sub/c.php", 2) => php("namespace Sub;\nclass Base { function go() {} function more() {} }\nclass Leaf extends \\App\\Base {}"),
            ("sub/c.php", 3) => php("define('C_CONST', 'c');\ndefine('A_CONST', 2);\n$app = new Leaf();"),
            ("sub/c.php", _) => php("class Shape {}\nclass Base extends Shape { function run() {} }"),
            ("d.js", 1) => Some("class Animal { speak() { return this.name(); } name() {} }\nclass Dog extends Animal { speak() {} }\nfunction helper() { return new Dog(); }\n".into()),
            ("d.js", 2) => Some("class Animal { speak() {} }\n\nclass Cat extends Animal { speak() { super.speak(); } purr() {} }\n".into()),
            ("d.js", 3) => Some("export class Dog extends Animal { bark() {} }\nconst x = () => run();\n".into()),
            ("d.js", _) => Some("function run() { helper(); go(); }\n".into()),
            ("e.py", 1) => Some("class Base:\n    def run(self):\n        return self.go()\n\nclass Child(Base):\n    def run(self):\n        pass\n".into()),
            ("e.py", 2) => Some("class Base:\n    def go(self):\n        pass\n\ndef helper():\n    return Base()\n".into()),
            ("e.py", 3) => Some("class Base:\n    def run(self):\n        pass\n    def go(self) -> 'Base':\n        return self\n\nclass Child(Base):\n    @staticmethod\n    def make() -> 'Child':\n        return Child()\n".into()),
            ("e.py", 4) => Some("from abc import ABC, abstractmethod\n\nclass Base(ABC):\n    @abstractmethod\n    def run(self) -> int:\n        ...\n\nclass Meta:\n    pass\n".into()),
            ("e.py", 5) => Some("class Base:\n    class Meta:\n        ordering = ['x']\n    def __init__(self):\n        self.repo = Repo()\n        self.n: int = 0\n\ndef helper():\n    class Local(Base):\n        def run(self):\n            \"\"\"Run.\n\n            Returns:\n                int: un.\n            \"\"\"\n            return 1\n    return Local()\n".into()),
            ("e.py", _) => Some("def run():\n    helper()\n".into()),
            ("sub/h.py", 1) => Some("from e import Base\n\nclass Leaf(Base):\n    def run(self):\n        return super().run()\n\nclass Model(Leaf):\n    class Meta(Base.Meta):\n        pass\n".into()),
            ("sub/h.py", 2) => Some("from e import Base\n\n\nclass Leaf(Base):\n    def run(self):\n        return super().run()\n    def go(self):\n        self.helper()\n".into()),
            ("sub/h.py", 3) => Some("class Leaf(Child, Protocol):\n    def run(self) -> 'Leaf':\n        pass\n".into()),
            ("sub/h.py", 4) => Some("class Base:\n    def go(self):\n        pass\n\nclass Base(Base):\n    pass\n".into()),
            ("sub/h.py", 5) => Some("import os\n\ndef helper():\n    return os.path.join('a', 'b')\n".into()),
            ("sub/h.py", _) => Some("class Leaf(Base):\n    x: Foo = None\n    def run(self):\n        Leaf.run(self)\n".into()),
            (_, 1) => php("function free_fn() { return helper(); }"),
            (_, 2) => php("class Extra extends Base { function go() {} }"),
            (_, 3) => php("interface Shape { function area(); }\nclass Square implements Shape { function area() { return 4; } }"),
            (_, _) => php("// rien\n$z = 1;"),
        }
    }

    /// L'index mis à jour fichier par fichier (`with_files`, la voie des enregistrements) est
    /// identique, champ par champ, à l'index reconstruit de tout le projet : après chaque
    /// modification d'une suite (méthode, classe, fonction ajoutée, supprimée, renommée,
    /// héritage changé, fichier ajouté, supprimé, plusieurs fichiers à la fois), mise à jour
    /// après mise à jour (une erreur ne s'efface pas d'une version à la suivante).
    #[test]
    fn incremental_same_as_rebuild() {
        let root = std::env::temp_dir().join(format!("tenet-index-incremental-{}", std::process::id()));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let files = ["a.php", "b.php", "sub/c.php", "d.js", "e.py", "f.php", "sub/g.php", "sub/h.py"];
        let write = |file: &str, v: usize| match variant(file, v) {
            Some(text) => std::fs::write(root.join(file), text).unwrap(),
            None => {
                let _ = std::fs::remove_file(root.join(file));
            }
        };
        for (i, f) in files.iter().enumerate() {
            write(f, 1 + i % 3);
        }
        let settings = Settings::default();
        let mut ix = build(&root, &settings);
        assert_same(&ix, &build(&root, &settings), "départ");
        let update = |ix: &ProjectIndex, changed: &[&str]| ix.with_files(changed.iter().map(|f| (PathBuf::from(f), index_file(&root.join(f)))).collect());
        // Une suite écrite à la main, puis une suite tirée au hasard (graine fixe).
        let mut steps: Vec<Vec<(&str, usize)>> = vec![
            vec![("a.php", 2)],
            vec![("a.php", 3)],
            vec![("a.php", 4)],
            vec![("b.php", 2)],
            vec![("b.php", 3)],
            vec![("sub/c.php", 2)],
            vec![("sub/c.php", 0)],
            vec![("sub/c.php", 1)],
            vec![("a.php", 5), ("b.php", 5), ("d.js", 2)],
            vec![("e.py", 2), ("d.js", 3)],
            vec![("f.php", 0), ("sub/g.php", 3)],
            vec![("a.php", 1), ("a.php", 2)],
            vec![("a.php", 6)],
            vec![("a.php", 2)],
            // Python : héritage d'un fichier à l'autre, méthodes ajoutées, retirées, décorées,
            // classes imbriquées, homonymes, fichier supprimé puis recréé.
            vec![("e.py", 3)],
            vec![("sub/h.py", 2)],
            vec![("e.py", 4)],
            vec![("sub/h.py", 3)],
            vec![("e.py", 5), ("sub/h.py", 4)],
            vec![("sub/h.py", 5)],
            vec![("sub/h.py", 0)],
            vec![("sub/h.py", 6), ("e.py", 1)],
            vec![("sub/h.py", 1)],
            vec![("e.py", 0), ("sub/h.py", 2)],
            vec![("e.py", 2)],
        ];
        let mut seed: u64 = 0x5eed;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..120 {
            let k = 1 + next(3);
            steps.push((0..k).map(|_| (files[next(files.len())], next(7))).collect());
        }
        for (n, step) in steps.iter().enumerate() {
            for (f, v) in step {
                write(f, *v);
            }
            let changed: Vec<&str> = step.iter().map(|s| s.0).collect();
            ix = update(&ix, &changed);
            assert_same(&ix, &build(&root, &settings), &format!("étape {n} {step:?}"));
        }
        // Un fichier signalé sans avoir changé : tout est partagé.
        let same = update(&ix, &["a.php"]);
        assert!(Arc::ptr_eq(&same.symbols, &ix.symbols) && Arc::ptr_eq(&same.hierarchy, &ix.hierarchy) && Arc::ptr_eq(&same.refs, &ix.refs) && Arc::ptr_eq(&same.names, &ix.names));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Fichiers créés, modifiés, déplacés, supprimés hors de Tenet : la relecture du disque
    /// donne l'index reconstruit ; rien de changé, aucune nouvelle version.
    #[test]
    fn refresh_follows_external_changes() {
        let root = std::env::temp_dir().join(format!("tenet-index-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.php"), "<?php\nclass A { function m() {} }\n").unwrap();
        std::fs::write(root.join("b.php"), "<?php\nfunction f() {}\n").unwrap();
        let settings = Settings::default();
        let ix = build(&root, &settings);
        assert!(refreshed(&ix, &root, &settings, &[]).is_none());
        std::fs::write(root.join("a.php"), "<?php\n\nclass A { function n() {} }\n").unwrap();
        std::fs::rename(root.join("b.php"), root.join("sub/b.php")).unwrap();
        std::fs::write(root.join("c.py"), "def g():\n    pass\n").unwrap();
        let next = refreshed(&ix, &root, &settings, &[]).expect("changements");
        assert_same(&next, &build(&root, &settings), "après relecture");
        std::fs::remove_file(root.join("sub/b.php")).unwrap();
        let next = refreshed(&next, &root, &settings, &[]).expect("suppression");
        assert_same(&next, &build(&root, &settings), "après suppression");
        assert!(refreshed(&next, &root, &settings, &[]).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// `Indexer::refresh` : la relecture du disque passe par le fil des mises à jour, après les
    /// enregistrements déjà demandés.
    #[test]
    fn indexer_refresh_reaches_the_index() {
        let root = std::env::temp_dir().join(format!("tenet-indexer-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.php"), "<?php\nfunction f() {}\n").unwrap();
        let settings = Settings::default();
        let indexer = Indexer::default();
        *indexer.index.lock().unwrap() = Some(Arc::new(build(&root, &settings)));
        std::fs::write(root.join("b.php"), "<?php\nfunction g() {}\n").unwrap();
        std::fs::remove_file(root.join("a.php")).unwrap();
        indexer.refresh(&root, &settings, &[]);
        let until = Instant::now() + Duration::from_secs(10);
        while indexer.current().is_some_and(|ix| ix.files.contains_key(Path::new("a.php"))) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let ix = indexer.current().unwrap();
        let mut files: Vec<&PathBuf> = ix.files.keys().collect();
        files.sort();
        assert_eq!(files, [Path::new("b.php")]);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Les déclarations d'un nom par dichotomie : les mêmes, dans le même ordre, que par le
    /// parcours de tous les symboles.
    #[test]
    fn lookup_same_as_linear() {
        let mut ix = ProjectIndex::default();
        ix.insert_for_tests(&[
            ("a.php", "<?php\nfunction getUser() {}\nclass GetUser { function getuser() {} function Run() {} }\nconst KIND = 1;\n"),
            ("b.php", "<?php\nfunction GETUSER() {}\nfunction éclair() {}\nclass Éclair {}\nfunction run() {}\n"),
            ("c.js", "function getUser() {}\nclass Kelvin { \u{212a}elvin() {} kelvin() {} run() {} }\n"),
        ]);
        assert!(ix.symbols.len() > 8);
        let mut names: Vec<String> = ix.symbols.iter().map(|s| s.name.to_string()).collect();
        names.extend(["GetUser", "getuser", "$getUser", "RUN", "ÉCLAIR", "éclair", "Éclair", "kelvin", "KELVIN", "", "$", "zz", "get"].map(String::from));
        for n in &names {
            let fast: Vec<*const SymbolRef> = ix.lookup(n).into_iter().map(|s| s as *const _).collect();
            let slow: Vec<*const SymbolRef> = ix.lookup_linear(n).into_iter().map(|s| s as *const _).collect();
            assert_eq!(fast, slow, "{n:?}");
        }
        assert_eq!(ix.lookup("getuser").len(), 5);
    }

    #[test]
    fn names_by_prefix_ignore_case() {
        let n = Names::new(["getUser", "GetUsers", "get", "Getaway", "setUser", "Éclair", "éclat", "zeta"].map(Arc::from).to_vec());
        let mut got: Vec<&str> = n.with_prefix("getu").map(|n| &**n).collect();
        got.sort();
        assert_eq!(got, ["GetUsers", "getUser"]);
        assert_eq!(n.with_prefix("get").count(), 4);
        assert_eq!(n.with_prefix("écl").count(), 2);
        assert_eq!(n.with_prefix("x").count(), 0);
        assert_eq!(n.with_prefix("").count(), 8);
        assert!(super::starts_with_lower("ÉCLAIR", "écl"));
        assert!(!super::starts_with_lower("ec", "écl"));
    }

    /// Le cache par fichier, de bout en bout : un fichier modifié est réanalysé, un fichier
    /// supprimé disparaît, les autres sont repris tels quels ; `define()` est trouvé quelle que
    /// soit sa casse (le texte est filtré avant le parcours de l'arbre).
    #[test]
    fn cache_reuses_unchanged_and_reanalyses_changed_files() {
        let root = std::env::temp_dir().join(format!("tenet-index-cache-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.php"), "<?php\nfunction alpha() {}\n").unwrap();
        std::fs::write(root.join("b.php"), "<?php\nDeFiNe('B_CONST', 2);\nfunction beta() {}\n").unwrap();
        std::fs::write(root.join("c.php"), "<?php\nfunction gamma() {}\n").unwrap();
        let first = build(&root, &Settings::default());
        assert_eq!(first.files[Path::new("b.php")].defines.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["B_CONST"]);
        assert!(first.files[Path::new("a.php")].defines.is_empty());
        let cache = root.join("cache.bin");
        let key = index_cache::Key::current();
        save_cache(&cache, &first);
        // Relu, le cache écarterait ces fichiers trop récents (RACY_NS) : le partage est vérifié
        // sur les entrées en mémoire.
        std::fs::write(root.join("a.php"), "<?php\nfunction alpha2() {}\nfunction alpha3() {}\n").unwrap();
        std::fs::remove_file(root.join("c.php")).unwrap();
        let cached: index_cache::Entries = first.files.iter().map(|(p, f)| (p.clone(), (first.stamps[p], (**f).clone()))).collect();
        let stamped = stamp_files(&root, list_code_files(&root, &Settings::default()));
        let (reused, todo) = index_cache::split(cached, stamped);
        assert_eq!(reused.iter().map(|r| r.0.clone()).collect::<Vec<_>>(), [PathBuf::from("b.php")]);
        assert_eq!(todo, [PathBuf::from("a.php")]);
        let again = analyse_files(&root, &todo, false);
        assert_eq!(again[0].2.symbols.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["alpha2", "alpha3"]);
        // Une autre version du programme : rien n'est repris.
        let other = index_cache::Key { build: "autre".into(), ..key.clone() };
        assert!(index_cache::load(&cache, &other).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// Les plus gros fichiers sont analysés d'abord, et tous le sont, une seule fois.
    #[test]
    fn analyse_files_covers_every_file_once() {
        let root = std::env::temp_dir().join(format!("tenet-index-order-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut names = Vec::new();
        for i in 0..40 {
            let name = PathBuf::from(format!("f{i}.php"));
            std::fs::write(root.join(&name), format!("<?php\n{}function f{i}() {{}}\n", "// remplissage\n".repeat(i))).unwrap();
            names.push(name);
        }
        let mut got: Vec<PathBuf> = analyse_files(&root, &names, false).into_iter().map(|r| r.0).collect();
        got.sort();
        names.sort();
        assert_eq!(got, names);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Les symboles sont triés par nom, puis chemin (ordre de `Path`, composant par composant),
    /// puis ligne ; les noms, sans doublon.
    #[test]
    fn symbols_sorted_by_name_path_line() {
        let root = std::env::temp_dir().join(format!("tenet-symbols-{}", std::process::id()));
        for d in ["a", "a-b", "a/b"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let php = "<?php\nfunction go() {}\nclass A { function go() {} }\nfunction go() {}\n";
        for f in ["a.php", "a/b.php", "a-b/c.php", "a/b/c.php", "a-b.php", "z.php"] {
            std::fs::write(root.join(f), php).unwrap();
        }
        let ix = build(&root, &Settings::default());
        assert!(ix.symbols.len() >= 18);
        let key = |s: &SymbolRef| (s.name.clone(), s.path.clone(), s.line);
        assert!(ix.symbols.windows(2).all(|w| key(&w[0]) <= key(&w[1])), "{:?}", ix.symbols.iter().map(key).collect::<Vec<_>>());
        let mut names: Vec<Arc<str>> = ix.symbols.iter().map(|s| s.name.clone()).collect();
        names.dedup();
        assert_eq!(ix.names.list, names);
        std::fs::remove_dir_all(&root).ok();
    }
}

/// Dossiers de fichiers générés ou copiés : ils ne disent pas dans quoi on travaille (le CSS et
/// le JS compilés d'un projet PHP, par exemple).
const GENERATED_DIRS: &[&str] = &["build", "dist", "out", "target", "vendor", "node_modules", "bower_components", "__pycache__", "site-packages", ".venv", "venv", "coverage"];

/// La techno principale d'un projet : celle qui a le plus de fichiers de code, hors fichiers
/// générés (dossiers de build, `.min.js`) ; à égalité, celle dont le marqueur est à la racine
/// (composer.json, pyproject.toml…). Un seul marqueur et aucun fichier : sa techno.
pub fn main_family<'a>(root: &Path, files: impl Iterator<Item = &'a Path>) -> Option<crate::lsp::Family> {
    use crate::lsp::Family;
    let mut counts: HashMap<Family, usize> = HashMap::new();
    for f in files {
        let generated = f.parent().is_some_and(|d| d.components().any(|c| GENERATED_DIRS.iter().any(|g| c.as_os_str() == *g)))
            || f.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".min.js") || n.ends_with(".bundle.js"));
        if generated {
            continue;
        }
        if let Some(fam) = Family::of(Language::from_path(f)) {
            *counts.entry(fam).or_default() += 1;
        }
    }
    let marker = |fam: Family| -> bool {
        let names: &[&str] = match fam {
            Family::Php => &["composer.json"],
            Family::Python => &["pyproject.toml", "setup.py", "setup.cfg", "requirements.txt", "Pipfile"],
            Family::Rust => &["Cargo.toml"],
            Family::Script => &["package.json", "tsconfig.json"],
        };
        names.iter().any(|n| root.join(n).is_file())
    };
    let best = counts.values().copied().max();
    match best {
        Some(n) if n > 0 => {
            let mut top: Vec<Family> = counts.iter().filter(|(_, c)| **c == n).map(|(f, _)| *f).collect();
            top.sort_by_key(|f| f.key());
            match top.as_slice() {
                [one] => Some(*one),
                many => many.iter().copied().find(|f| marker(*f)).or(many.first().copied()),
            }
        }
        _ => {
            let found: Vec<Family> = [Family::Php, Family::Python, Family::Rust, Family::Script].into_iter().filter(|f| marker(*f)).collect();
            (found.len() == 1).then(|| found[0])
        }
    }
}
