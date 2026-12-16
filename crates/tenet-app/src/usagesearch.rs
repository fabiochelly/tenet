//! Recherche des usages par l'arbre de syntaxe (Alt-F7, Ctrl-clic sur une déclaration, compteurs
//! d'usages) : les fichiers qui citent le nom sont analysés sur tous les cœurs, leurs
//! références classées (`tenet_core::usages`) et filtrées par le type du receveur. Les
//! références de chaque fichier sont gardées d'une version de l'index à l'autre tant que le
//! fichier et les types du projet n'ont pas changé.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tenet_core::Language;
use tenet_core::hierarchy::{Family, ProjectTypes};
use tenet_core::usages::{FileRefs, Match, MemberFilter, RefSite, UsageKind, Want, file_refs, site_matches};

use crate::project::ProjectIndex;
use crate::search::Hit;

/// Références par fichier (chemin relatif), valables pour une version de l'index.
#[derive(Clone, Default)]
pub struct RefCache(Arc<Mutex<Refs>>);

#[derive(Default)]
struct Refs {
    /// La version de l'index (référence faible : son adresse ne peut pas resservir), et
    /// l'analyse de chaque fichier à cette version (partagée avec l'index).
    index: std::sync::Weak<ProjectIndex>,
    files: HashMap<PathBuf, Arc<tenet_core::index::FileIndex>>,
    refs: HashMap<PathBuf, Arc<FileRefs>>,
    /// Le projet dont les références gardées sur disque ont été relues (une fois par projet).
    loaded: Option<PathBuf>,
    /// Des références ont été calculées depuis la dernière écriture sur disque.
    unsaved: bool,
}

/// Les références de chaque fichier gardées sur disque d'un lancement à l'autre :
/// `<état>/tenet/index/<empreinte de la racine>-refs.bin`, chaque entrée avec la date et la
/// taille du fichier analysé, le tout étiqueté par l'empreinte des types du projet
/// ([`types_print`]) : un type changé depuis, et tout est à refaire.
const REFS_MAGIC: &[u8; 8] = b"TENETREF";

fn refs_file(root: &Path) -> Option<PathBuf> {
    // Les tests n'écrivent jamais dans le dossier d'état de l'utilisateur.
    if cfg!(test) {
        return None;
    }
    let f = tenet_core::index_cache::file_for(&crate::platform::state_dir()?.join("tenet").join("index"), root);
    Some(f.with_file_name(format!("{}-refs.bin", f.file_stem()?.to_str()?)))
}

/// Ce que les références lisent des types du projet ([`types_unchanged`]), pour tout le
/// projet : une empreinte.
fn types_print(index: &ProjectIndex) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut paths: Vec<&PathBuf> = index.files.keys().collect();
    paths.sort();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in paths {
        let f = &index.files[p];
        if f.types.is_empty() && f.sigs.is_empty() {
            continue;
        }
        p.hash(&mut h);
        let mut types = f.types.clone();
        for t in &mut types {
            t.line = 0;
            for m in &mut t.methods {
                m.line = 0;
            }
        }
        // Les types n'ont pas tous `Hash` : leur forme encodée en tient lieu.
        tenet_core::index_cache::encoded(&types).hash(&mut h);
        for s in &f.sigs {
            (s.container.as_str(), s.name.as_str(), s.ret.as_str()).hash(&mut h);
        }
    }
    h.finish()
}

/// Ce que les références des autres fichiers lisent d'un fichier : ses types (parents, méthodes
/// et leur type de retour, propriétés) et le type de retour de ses fonctions, sans les numéros
/// de ligne, qu'une ligne ajoutée plus haut décale.
fn types_unchanged(a: &tenet_core::index::FileIndex, b: &tenet_core::index::FileIndex) -> bool {
    fn shape(f: &tenet_core::index::FileIndex) -> (Vec<tenet_core::hierarchy::TypeDecl>, Vec<(&str, &str, &str)>) {
        let mut types = f.types.clone();
        for t in &mut types {
            t.line = 0;
            for m in &mut t.methods {
                m.line = 0;
            }
        }
        let sigs: Vec<(&str, &str, &str)> = f.sigs.iter().map(|s| (s.container.as_str(), s.name.as_str(), s.ret.as_str())).collect();
        (types, sigs)
    }
    (a.types == b.types && a.sigs == b.sigs) || shape(a) == shape(b)
}

impl Refs {
    /// Passe à la version `index` : garde les références des fichiers inchangés si aucun type
    /// du projet n'a changé (un enregistrement ordinaire), sinon repart de zéro.
    fn follow(&mut self, index: &Arc<ProjectIndex>) {
        if std::ptr::eq(self.index.as_ptr(), Arc::as_ptr(index)) {
            return;
        }
        let empty = |f: &tenet_core::index::FileIndex| f.types.is_empty() && f.sigs.is_empty();
        let mut keep = !self.refs.is_empty();
        let mut stale = Vec::new();
        for (p, f) in &index.files {
            if !keep {
                break;
            }
            match self.files.get(p) {
                Some(old) if Arc::ptr_eq(old, f) => {}
                Some(old) => {
                    keep = types_unchanged(old, f);
                    stale.push(p.clone());
                }
                None => keep = empty(f),
            }
        }
        if keep {
            for (p, old) in &self.files {
                if !index.files.contains_key(p) {
                    keep &= empty(old);
                    stale.push(p.clone());
                }
            }
        }
        if keep {
            for p in stale {
                self.refs.remove(&p);
            }
        } else {
            self.refs.clear();
        }
        self.index = Arc::downgrade(index);
        self.files = index.files.clone();
    }

    /// Au premier index d'un projet : les références gardées sur disque des fichiers inchangés
    /// (même date, même taille), si aucun type du projet n'a changé depuis.
    fn load_disk(&mut self, index: &Arc<ProjectIndex>, root: &Path) {
        if self.loaded.as_deref() == Some(root) {
            return;
        }
        self.loaded = Some(root.to_path_buf());
        let started = std::time::Instant::now();
        let Some((tag, entries)) = refs_file(root).and_then(|f| tenet_core::index_cache::load_tagged::<FileRefs>(&f, REFS_MAGIC, &tenet_core::index_cache::Key::current(), false)) else { return };
        let read = started.elapsed().as_secs_f64() * 1000.0;
        if tag != types_print(index) {
            return;
        }
        let printed = started.elapsed().as_secs_f64() * 1000.0;
        let mut n = 0;
        for (rel, (stamp, refs)) in entries {
            if index.stamp(&rel) == Some(stamp) && !self.refs.contains_key(&rel) {
                self.refs.insert(rel, Arc::new(refs));
                n += 1;
            }
        }
        if crate::prof::enabled() {
            crate::prof::log(&format!("usages : {n} fichiers repris du disque en {:.1} ms (lecture {read:.1}, empreinte des types {:.1})", started.elapsed().as_secs_f64() * 1000.0, printed - read));
        }
    }
}

/// Le texte d'un fichier et ses références.
pub struct Parsed {
    pub text: Arc<str>,
    pub refs: Arc<FileRefs>,
}

impl RefCache {
    /// Les références déjà connues de ces fichiers (sans les relire), pour cette version de
    /// l'index ; reprend celles gardées sur disque au premier appel.
    fn known(&self, index: &Arc<ProjectIndex>, root: &Path, rels: &[&PathBuf]) -> HashMap<PathBuf, Arc<FileRefs>> {
        let mut g = self.0.lock().unwrap();
        g.follow(index);
        g.load_disk(index, root);
        rels.iter().filter_map(|r| Some(((*r).clone(), g.refs.get(*r)?.clone()))).collect()
    }

    /// Écrit les références sur disque si de nouvelles ont été calculées, sur un fil à part,
    /// une fois le calme revenu.
    pub fn save_later(&self, index: &Arc<ProjectIndex>, root: &Path) {
        {
            let mut g = self.0.lock().unwrap();
            if !g.unsaved || !std::ptr::eq(g.index.as_ptr(), Arc::as_ptr(index)) {
                return;
            }
            g.unsaved = false;
        }
        type Job = (RefCache, Arc<ProjectIndex>, PathBuf);
        static TX: Mutex<Option<std::sync::mpsc::Sender<Job>>> = Mutex::new(None);
        let mut tx = TX.lock().unwrap_or_else(|e| e.into_inner());
        if tx.is_none() {
            let (sender, rx) = std::sync::mpsc::channel::<Job>();
            let spawned = std::thread::Builder::new().name("tenet-refs-save".into()).spawn(move || {
                while let Ok(mut job) = rx.recv() {
                    while let Ok(newer) = rx.recv_timeout(std::time::Duration::from_secs(2)) {
                        job = newer;
                    }
                    job.0.save(&job.1, &job.2);
                }
            });
            if spawned.is_ok() {
                *tx = Some(sender);
            }
        }
        if let Some(tx) = tx.as_ref() {
            let _ = tx.send((self.clone(), index.clone(), root.to_path_buf()));
        }
    }

    fn save(&self, index: &Arc<ProjectIndex>, root: &Path) {
        let Some(file) = refs_file(root) else { return };
        let refs: Vec<(PathBuf, tenet_core::index_cache::Stamp, Arc<FileRefs>)> = {
            let g = self.0.lock().unwrap();
            // Un index plus récent est arrivé : la prochaine demande écrira le sien.
            if !std::ptr::eq(g.index.as_ptr(), Arc::as_ptr(index)) {
                return;
            }
            g.refs.iter().filter_map(|(p, r)| Some((p.clone(), index.stamp(p)?, r.clone()))).collect()
        };
        let tag = types_print(index);
        let entries = refs.iter().map(|(p, s, r)| (p.as_path(), *s, &**r));
        let _ = tenet_core::index_cache::save_tagged(&file, REFS_MAGIC, &tenet_core::index_cache::Key::current(), tag, entries);
    }

    /// Les références d'un fichier ; `text` : le contenu d'un onglet modifié (pas gardé). Un
    /// fichier minifié n'en a aucune : c'est une copie générée des sources, sans analyse.
    pub fn get(&self, index: &Arc<ProjectIndex>, root: &Path, rel: &Path, text: Option<&str>) -> Option<Parsed> {
        let lang = Language::from_path(rel);
        let family = Family::of(lang)?;
        let owned: Arc<str> = match text {
            Some(t) => t.into(),
            None => std::fs::read_to_string(root.join(rel)).ok()?.into(),
        };
        if text.is_none() {
            let mut g = self.0.lock().unwrap();
            g.follow(index);
            if let Some(r) = g.refs.get(rel) {
                return Some(Parsed { text: owned, refs: r.clone() });
            }
        }
        let refs = if minified(&owned) {
            Arc::new(FileRefs::default())
        } else {
            let rope = tenet_core::Rope::from_str(&owned);
            let syntax = tenet_core::syntax::Syntax::new(lang, &rope)?;
            let tree = syntax.tree()?;
            let fns = |n: &str| index.function_ret(n);
            let types = ProjectTypes { h: &index.hierarchy, family, fn_ret: &fns };
            Arc::new(file_refs(lang, tree.root_node(), owned.as_bytes(), &types))
        };
        if text.is_none() {
            let mut g = self.0.lock().unwrap();
            // Une version plus récente de l'index a pu arriver pendant l'analyse : ces
            // références ne valent alors plus rien.
            if std::ptr::eq(g.index.as_ptr(), Arc::as_ptr(index)) {
                g.refs.insert(rel.to_path_buf(), refs.clone());
                g.unsaved = true;
            }
        }
        Some(Parsed { text: owned, refs })
    }
}

/// Le libellé (français, traduit à l'affichage) du groupe d'un usage.
pub fn group_label(kind: UsageKind, m: Match) -> &'static str {
    if m == Match::Maybe {
        return "Receveur de type inconnu (peut-être)";
    }
    match kind {
        UsageKind::Call => "Appels",
        UsageKind::New => "Instanciations",
        UsageKind::Extends => "Héritage",
        UsageKind::Implements => "Implémentation d'interface",
        UsageKind::Import => "Imports",
        UsageKind::TypeRef => "Types (paramètres, propriétés, instanceof)",
        UsageKind::StaticRef => "Accès statiques",
        UsageKind::Read => "Lectures",
        UsageKind::Write => "Écritures",
        UsageKind::Declaration => "Déclarations",
    }
}

/// Le nom cherché figure-t-il dans le texte (sans casse pour PHP) ? (Référence de [`Mentions`].)
#[cfg(test)]
fn mentions(text: &str, name: &str, family: Family) -> bool {
    if family == Family::Php {
        let lower = name.to_ascii_lowercase();
        text.as_bytes().windows(lower.len().max(1)).any(|w| w.eq_ignore_ascii_case(lower.as_bytes()))
    } else {
        text.contains(name)
    }
}

/// Plusieurs noms cherchés d'un coup : [`mentions`] pour chacun, en un passage.
struct Mentions {
    /// Un nom vide est dans tout texte (hors PHP, comme `str::contains`).
    all: bool,
    finder: Option<aho_corasick::AhoCorasick>,
}

impl Mentions {
    fn new(names: &[&str], family: Family) -> Self {
        let php = family == Family::Php;
        // PHP : un nom vide ne correspond à rien (fenêtres d'un octet comparées à rien).
        let all = !php && names.iter().any(|n| n.is_empty());
        let patterns: Vec<&str> = names.iter().copied().filter(|n| !n.is_empty()).collect();
        let finder = (!patterns.is_empty()).then(|| aho_corasick::AhoCorasick::builder().ascii_case_insensitive(php).build(&patterns).ok()).flatten();
        Self { all, finder }
    }

    fn any(&self, text: &str) -> bool {
        self.all || self.finder.as_ref().is_some_and(|f| f.is_match(text))
    }
}

/// Les fichiers du projet de cette famille de langages, et leur texte (onglets modifiés
/// compris : `dirty`, chemins relatifs).
pub(crate) fn candidates(index: &ProjectIndex, root: &Path, family: Family, names: &[&str], dirty: &HashMap<PathBuf, String>) -> Vec<(PathBuf, Option<String>)> {
    candidates_among(index.files.keys(), root, family, names, dirty)
}

/// [`candidates`] parmi `files`.
fn candidates_among<'a>(files: impl Iterator<Item = &'a PathBuf>, root: &Path, family: Family, names: &[&str], dirty: &HashMap<PathBuf, String>) -> Vec<(PathBuf, Option<String>)> {
    // Tous les noms d'un seul passage sur le texte (les compteurs d'usages cherchent les
    // ~200 déclarations d'un fichier dans chacun des fichiers du projet) : même réponse que
    // `mentions` pour chaque nom.
    // Lus sur plusieurs fils : sur un gros projet, c'est l'essentiel du temps.
    let any_name = Mentions::new(names, family);
    let files: Vec<&PathBuf> = files.filter(|rel| Family::of(Language::from_path(rel)) == Some(family)).collect();
    let out: Mutex<Vec<(PathBuf, Option<String>)>> = Mutex::new(Vec::new());
    par_each(&files, &AtomicBool::new(false), &|rel| {
        let rel: &PathBuf = rel;
        let found = match dirty.get(rel) {
            Some(t) => any_name.any(t).then(|| (rel.clone(), Some(t.clone()))),
            None => std::fs::read_to_string(root.join(rel)).ok().filter(|t| any_name.any(t)).map(|_| (rel.clone(), None)),
        };
        if let Some(f) = found {
            out.lock().unwrap().push(f);
        }
    });
    let mut out = out.into_inner().unwrap();
    out.sort();
    out
}

/// `each` sur chaque élément, sur plusieurs fils.
fn par_each<T: Sync>(items: &[T], cancel: &AtomicBool, each: &(dyn Fn(&T) + Sync)) {
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8).min(items.len().max(1));
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                crate::platform::background_thread();
                while let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    each(item);
                }
            });
        }
    });
}

/// Analyse les fichiers sur plusieurs fils ; `each` reçoit chaque fichier analysé.
pub(crate) fn for_each_parsed(index: &Arc<ProjectIndex>, cache: &RefCache, root: &Path, files: &[(PathBuf, Option<String>)], cancel: &AtomicBool, each: &(dyn Fn(&Path, &Parsed) + Sync)) {
    par_each(files, cancel, &|(rel, text)| {
        if let Some(p) = cache.get(index, root, rel, text.as_deref()) {
            each(rel, &p);
        }
    });
}

/// Un fichier minifié (bundle généré) : lignes de plus de 300 caractères en moyenne, ou une
/// ligne de plus de 10 000. Une source écrite à la main n'en a pas.
pub(crate) fn minified(text: &str) -> bool {
    if text.len() < 4096 {
        return false;
    }
    let lines = text.bytes().filter(|&b| b == b'\n').count() + 1;
    text.len() / lines > 300 || text.split('\n').any(|l| l.len() > 10_000)
}

/// Ce qu'une recherche d'usages vise, avec le filtre des receveurs.
pub struct Target {
    pub want: Want,
    pub family: Family,
    pub filter: Option<MemberFilter>,
}

impl Target {
    pub fn name(&self) -> &str {
        match &self.want {
            Want::Member { name, .. } | Want::Class { name } | Want::Function { name } => tenet_core::hierarchy::short_name(name),
        }
    }

    pub fn matches(&self, s: &RefSite) -> Option<Match> {
        site_matches(s, &self.want, self.family, self.filter.as_ref())
    }
}

/// Hors des dossiers `skip` (chemins relatifs à la racine : les dossiers exclus).
fn kept(rel: &Path, skip: &[PathBuf]) -> bool {
    !skip.iter().any(|d| rel.starts_with(d))
}

/// Les usages, en lignes de résultats triées par groupe, fichier et ligne, hors des dossiers
/// `skip` (relatifs à la racine).
pub fn search(index: Arc<ProjectIndex>, cache: RefCache, root: PathBuf, target: Target, dirty: HashMap<PathBuf, String>, skip: &[PathBuf], cancel: &AtomicBool) -> Vec<Hit> {
    let started = std::time::Instant::now();
    let name = target.name().to_string();
    let family = target.family;
    let found: Mutex<Vec<(usize, Hit)>> = Mutex::new(Vec::new());
    // Les fichiers dont les références sont connues (calculées plus tôt, ou gardées sur
    // disque) ne sont pas relus pour savoir s'ils citent le nom, ni analysés : seuls ceux qui
    // ont un usage sont lus, pour le texte de leurs lignes.
    let mine: Vec<&PathBuf> = index.files.keys().filter(|p| Family::of(Language::from_path(p)) == Some(family) && !dirty.contains_key(*p) && kept(p, skip)).collect();
    let known = cache.known(&index, &root, &mine);
    let with_hits: Vec<(&PathBuf, &Arc<FileRefs>)> = known.iter().filter(|(_, r)| r.sites.iter().any(|s| target.matches(s).is_some())).collect();
    let collect = |rel: &Path, text: &str, refs: &FileRefs| {
        let mut local: Vec<(usize, Hit)> = Vec::new();
        let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
        for s in &refs.sites {
            let Some(m) = target.matches(s) else { continue };
            let label = group_label(s.kind, m);
            let order = if m == Match::Maybe { 100 } else { s.kind as usize };
            let line = s.line as usize;
            let ls = starts.get(line).copied().unwrap_or(0);
            let le = starts.get(line + 1).map_or(text.len(), |e| e - 1);
            let line_text = text.get(ls..le).unwrap_or("").trim_end_matches('\r');
            let col = text.get(ls..s.start as usize).map_or(0, |x| x.chars().count());
            let len = text.get(s.start as usize..s.end as usize).map_or(1, |x| x.chars().count());
            match local.last_mut() {
                Some((o, h)) if *o == order && h.line == line => h.ranges.push((col, col + len)),
                _ => local.push((order, Hit { path: rel.to_path_buf(), line, col, text: line_text.to_string(), ranges: vec![(col, col + len)], repl: Vec::new(), group: Some(label) })),
            }
        }
        found.lock().unwrap().extend(local);
    };
    par_each(&with_hits, cancel, &|(rel, refs)| {
        if let Ok(text) = std::fs::read_to_string(root.join(rel)) {
            collect(rel, &text, refs);
        }
    });
    let t_known = started.elapsed();
    // Les autres : lus, filtrés sur le nom, analysés (et leurs références gardées).
    let files = candidates_among(index.files.keys().filter(|p| !known.contains_key(*p) && kept(p, skip)), &root, family, &[&name], &dirty);
    let t_read = started.elapsed();
    for_each_parsed(&index, &cache, &root, &files, cancel, &|rel, p| collect(rel, &p.text, &p.refs));
    if crate::prof::enabled() {
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        crate::prof::log(&format!(
            "usages de « {name} » : {} fichiers aux références connues ({} avec un usage) en {:.1} ms, {} autres lus en {:.1} ms, {} analysés en {:.1} ms",
            known.len(),
            with_hits.len(),
            ms(t_known),
            index.files.len() - known.len(),
            ms(t_read - t_known),
            files.len(),
            ms(started.elapsed() - t_read)
        ));
    }
    if !cancel.load(Ordering::Relaxed) {
        cache.save_later(&index, &root);
    }
    let t_sort = std::time::Instant::now();
    let mut v = found.into_inner().unwrap();
    // Les chemins comparés par octets (`search::path_order`, même ordre que `Path::cmp` sur ces
    // chemins relatifs) : des dizaines de milliers d'usages se trient bien plus vite.
    v.sort_by(|a, b| a.0.cmp(&b.0).then(crate::search::path_order(&a.1.path, &b.1.path)).then(a.1.line.cmp(&b.1.line)));
    let v: Vec<Hit> = v.into_iter().map(|(_, h)| h).collect();
    if crate::prof::enabled() {
        crate::prof::log(&format!("usages de « {name} » : {} triés en {:.1} ms", v.len(), t_sort.elapsed().as_secs_f64() * 1000.0));
    }
    v
}

/// Une déclaration dont on veut compter les usages : (classe, nom) pour une méthode, (None,
/// nom) pour une classe ou une fonction, avec sa cible.
pub struct Counted {
    pub key: (Option<String>, String),
    pub target: Target,
}

/// Le nombre d'usages de chaque déclaration, en un passage sur les fichiers qui les citent,
/// hors des dossiers `skip` (relatifs à la racine).
pub fn count(index: Arc<ProjectIndex>, cache: RefCache, root: PathBuf, decls: Vec<Counted>, skip: &[PathBuf], cancel: &AtomicBool) -> HashMap<(Option<String>, String), u32> {
    let Some(family) = decls.first().map(|d| d.target.family) else { return HashMap::new() };
    let names: Vec<String> = decls.iter().map(|d| d.target.name().to_string()).collect();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, n) in names.iter().enumerate() {
        by_name.entry(tenet_core::hierarchy::key(family, n)).or_default().push(i);
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let totals: Vec<AtomicUsize> = (0..decls.len()).map(|_| AtomicUsize::new(0)).collect();
    let add = |r: &FileRefs| {
        for s in &r.sites {
            let Some(list) = by_name.get(&tenet_core::hierarchy::key(family, &s.name)) else { continue };
            for &i in list {
                if decls[i].target.matches(s).is_some() {
                    totals[i].fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    };
    // Les fichiers dont les références sont connues (calculées plus tôt, ou gardées sur disque)
    // comptent sans être relus : un site ne correspond à un nom que si le texte le contient.
    let mine: Vec<&PathBuf> = index.files.keys().filter(|p| Family::of(Language::from_path(p)) == Some(family) && kept(p, skip)).collect();
    let known = cache.known(&index, &root, &mine);
    for r in known.values() {
        add(r);
    }
    let files = candidates_among(mine.into_iter().filter(|p| !known.contains_key(*p)), &root, family, &refs, &HashMap::new());
    for_each_parsed(&index, &cache, &root, &files, cancel, &|_, p| add(&p.refs));
    if !cancel.load(Ordering::Relaxed) {
        cache.save_later(&index, &root);
    }
    decls.into_iter().zip(totals).map(|(d, n)| (d.key, n.load(Ordering::Relaxed) as u32)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_all_at_once_same_as_one_by_one() {
        let texts = ["<?php $x->Load(); ", "class Foo extends BarBaz {}", "", "function été() { return dÉjà; }", "x"];
        let names: [&[&str]; 6] = [&["load"], &["LOAD", "nothing"], &["barbaz", ""], &[""], &["été"], &["DÉJÀ", "zz"]];
        for family in [Family::Php, Family::Js] {
            for ns in names {
                let m = Mentions::new(ns, family);
                for t in texts {
                    assert_eq!(m.any(t), ns.iter().any(|n| mentions(t, n, family)), "{ns:?} / {t:?} / {family:?}");
                }
            }
        }
    }

    /// Les dossiers exclus n'apparaissent ni dans les usages ni dans leurs compteurs, que
    /// leurs références soient déjà connues ou non.
    #[test]
    fn excluded_dirs_have_no_usages() {
        let root = std::env::temp_dir().join(format!("tenet-usages-skip-{}", std::process::id()));
        std::fs::create_dir_all(root.join("vendor/lib")).unwrap();
        std::fs::write(root.join("a.php"), "<?php\nfunction zork() {}\nzork();\n").unwrap();
        std::fs::write(root.join("vendor/lib/b.php"), "<?php\nzork(); zork();\n").unwrap();
        let index = Arc::new(crate::project::build(&root, &crate::settings::Settings::default()));
        let target = || Target { want: Want::Function { name: "zork".into() }, family: Family::Php, filter: None };
        let cache = RefCache::default();
        let skip = [PathBuf::from("vendor")];
        for _ in 0..2 {
            // Le second tour part des références gardées par le premier.
            let all = search(index.clone(), cache.clone(), root.clone(), target(), HashMap::new(), &[], &AtomicBool::new(false));
            assert!(all.iter().any(|h| h.path.starts_with("vendor")), "sans exclusion, vendor compte");
            let hits = search(index.clone(), cache.clone(), root.clone(), target(), HashMap::new(), &skip, &AtomicBool::new(false));
            assert!(!hits.is_empty() && hits.iter().all(|h| h.path == Path::new("a.php")), "{:?}", hits.iter().map(|h| &h.path).collect::<Vec<_>>());
            let n = count(index.clone(), cache.clone(), root.clone(), vec![Counted { key: (None, "zork".into()), target: target() }], &skip, &AtomicBool::new(false));
            let all_n = count(index.clone(), cache.clone(), root.clone(), vec![Counted { key: (None, "zork".into()), target: target() }], &[], &AtomicBool::new(false));
            assert!(n[&(None, "zork".to_string())] < all_n[&(None, "zork".to_string())]);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Les fichiers dont les références sont déjà connues comptent sans être relus : mêmes
    /// nombres qu'en les analysant.
    #[test]
    fn counts_from_known_refs_same_as_parsed() {
        let root = std::env::temp_dir().join(format!("tenet-counts-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.php"), "<?php\nclass A {}\nfunction zork() { return new A(); }\n").unwrap();
        std::fs::write(root.join("b.php"), "<?php\n$x = new A();\nzork(); zork();\nfunction A() {}\n").unwrap();
        std::fs::write(root.join("c.php"), "<?php\n$q = 1;\n").unwrap();
        let index = Arc::new(crate::project::build(&root, &crate::settings::Settings::default()));
        let decls = || {
            vec![
                Counted { key: (None, "A".into()), target: Target { want: Want::Class { name: "A".into() }, family: Family::Php, filter: None } },
                Counted { key: (None, "zork".into()), target: Target { want: Want::Function { name: "zork".into() }, family: Family::Php, filter: None } },
            ]
        };
        let cache = RefCache::default();
        let cold = count(index.clone(), cache.clone(), root.clone(), decls(), &[], &AtomicBool::new(false));
        assert_eq!(cache.0.lock().unwrap().refs.len(), 2, "c.php ne cite aucun nom : pas analysé");
        let warm = count(index.clone(), cache.clone(), root.clone(), decls(), &[], &AtomicBool::new(false));
        assert_eq!(cold, warm);
        assert_eq!(cold[&(None, "zork".to_string())], 2);
        assert_eq!(cold[&(None, "A".to_string())], 2);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Après un enregistrement qui ne change aucun type, seules les références du fichier
    /// enregistré sont oubliées ; un type changé (ou ajouté) les oublie toutes.
    #[test]
    fn refs_follow_new_index_versions() {
        use tenet_core::hierarchy::{MethodDecl, TypeDecl};
        use tenet_core::index::FileIndex;
        let typed = |line: usize, method: &str| FileIndex { types: vec![TypeDecl { name: "A".into(), line, methods: vec![MethodDecl { name: method.into(), line: line + 1, ..Default::default() }], ..Default::default() }], ..Default::default() };
        let version = |files: &[(&str, &Arc<FileIndex>)]| {
            let mut ix = ProjectIndex::default();
            ix.files = files.iter().map(|(p, f)| (PathBuf::from(p), Arc::clone(f))).collect();
            Arc::new(ix)
        };
        let (a, b, c) = (Arc::new(typed(1, "m")), Arc::new(FileIndex::default()), Arc::new(FileIndex::default()));
        let cache = RefCache::default();
        let fill = |ix: &Arc<ProjectIndex>| {
            let mut g = cache.0.lock().unwrap();
            g.follow(ix);
            for p in ix.files.keys() {
                g.refs.insert(p.clone(), Arc::new(FileRefs::default()));
            }
        };
        let kept = |ix: &Arc<ProjectIndex>| {
            let mut g = cache.0.lock().unwrap();
            g.follow(ix);
            let mut v: Vec<String> = g.refs.keys().map(|p| p.display().to_string()).collect();
            v.sort();
            v
        };
        let v1 = version(&[("a.php", &a), ("b.php", &b), ("c.php", &c)]);
        fill(&v1);
        // b.php enregistré (sans types), a.php décalé d'une ligne : mêmes types.
        let v2 = version(&[("a.php", &Arc::new(typed(2, "m"))), ("b.php", &Arc::new(FileIndex::default())), ("c.php", &c)]);
        assert_eq!(kept(&v2), ["c.php"]);
        fill(&v2);
        // Un fichier sans types disparaît : les autres restent.
        let v3 = version(&[("a.php", &v2.files[Path::new("a.php")]), ("b.php", &v2.files[Path::new("b.php")])]);
        assert_eq!(kept(&v3), ["a.php", "b.php"]);
        // Une méthode renommée : tout est à refaire.
        let v4 = version(&[("a.php", &Arc::new(typed(2, "n"))), ("b.php", &v2.files[Path::new("b.php")])]);
        assert!(kept(&v4).is_empty());
    }

    /// Une fonction très citée d'un projet JS : `TENET_MEASURE_JS=racine:nom cargo test --release
    /// measure_js_function -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn measure_js_function() {
        let Ok(spec) = std::env::var("TENET_MEASURE_JS") else { return };
        let (root, name) = spec.rsplit_once(':').unwrap();
        let root = PathBuf::from(root);
        let t = std::time::Instant::now();
        let index = Arc::new(crate::project::build(&root, &crate::settings::Settings::default()));
        println!("index : {} fichiers en {} ms", index.files.len(), t.elapsed().as_millis());
        let cache = RefCache::default();
        for pass in ["froid", "chaud"] {
            let target = Target { want: Want::Function { name: name.into() }, family: Family::Js, filter: None };
            let t = std::time::Instant::now();
            let hits = search(index.clone(), cache.clone(), root.clone(), target, HashMap::new(), &[], &AtomicBool::new(false));
            let files: std::collections::HashSet<_> = hits.iter().map(|h| h.path.clone()).collect();
            println!("{pass} : {} usages dans {} fichiers en {} ms", hits.len(), files.len(), t.elapsed().as_millis());
            if pass == "chaud" {
                for f in &files {
                    let t = std::time::Instant::now();
                    let mut fc = crate::searchview::FileCache::load(&root.join(f)).unwrap();
                    let load = t.elapsed().as_millis();
                    let t = std::time::Instant::now();
                    for h in hits.iter().filter(|h| &h.path == f) {
                        fc.spans(h.line);
                    }
                    println!("   {} : lecture+analyse {load} ms, coloration des lignes {} ms", f.display(), t.elapsed().as_millis());
                }
            }
            // L'onglet de résultats, dessiné sans fenêtre : le temps de chaque image.
            if pass == "chaud" {
                let ctx = egui::Context::default();
                let mut view = crate::searchview::View::default();
                let head = crate::searchview::Header { title: name.into(), replace: None, replaced: None, done: true, took_ms: None, error: None };
                let mut times = Vec::new();
                for frame in 0..60 {
                    let mut raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 1000.0))), ..Default::default() };
                    // Une flèche vers le bas une image sur deux : la sélection descend.
                    if frame % 2 == 1 {
                        raw.events.push(egui::Event::Key { key: egui::Key::ArrowDown, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE });
                    }
                    let t = std::time::Instant::now();
                    let _ = ctx.run_ui(raw, |ui| {
                        crate::searchview::show(ui, &root, &head, &hits, &mut view);
                    });
                    times.push(t.elapsed().as_secs_f64() * 1000.0);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let worst = times.iter().cloned().fold(0.0, f64::max);
                let rest = &times[10..];
                println!("   onglet de résultats : 1re image {:.1} ms, pire {:.1} ms, moyenne ensuite {:.2} ms", times[0], worst, rest.iter().sum::<f64>() / rest.len() as f64);
                // Puis, fichiers chargés : flèches, molette sur la liste, molette sur l'aperçu,
                // pages (toute la liste).
                let frame = |events: Vec<egui::Event>, view: &mut crate::searchview::View| {
                    let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 1000.0))), events, ..Default::default() };
                    let t = std::time::Instant::now();
                    let _ = ctx.run_ui(raw, |ui| {
                        crate::searchview::show(ui, &root, &head, &hits, view);
                    });
                    t.elapsed().as_secs_f64() * 1000.0
                };
                let mut waited = 0;
                while view.loading() && waited < 500 {
                    frame(Vec::new(), &mut view);
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    waited += 1;
                }
                let key = |k| egui::Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
                let wheel = |x: f32| vec![egui::Event::PointerMoved(egui::pos2(x, 500.0)), egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0.0, -40.0), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown, modifiers: egui::Modifiers::NONE }];
                let phases: [(&str, Box<dyn Fn(usize) -> Vec<egui::Event>>); 4] = [
                    ("flèche bas", Box::new(move |_| vec![key(egui::Key::ArrowDown)])),
                    ("molette liste", Box::new(move |_| wheel(300.0))),
                    ("molette aperçu", Box::new(move |_| wheel(1200.0))),
                    ("page bas/haut", Box::new(move |i| vec![key(if i < 30 { egui::Key::PageDown } else { egui::Key::PageUp })])),
                ];
                for (label, events) in phases {
                    let mut t: Vec<f64> = (0..60)
                        .map(|i| {
                            let ms = frame(events(i), &mut view);
                            std::thread::sleep(std::time::Duration::from_millis(3));
                            ms
                        })
                        .collect();
                    t.sort_by(f64::total_cmp);
                    println!("   {label} : médiane {:.2} ms, p90 {:.2} ms, pire {:.2} ms", t[30], t[54], t[59]);
                }
            }
        }
    }

    /// Mesure sur un vrai projet : `TENET_MEASURE_ROOT=… cargo test measure_usages -- --ignored
    /// --nocapture`. Compare aux lignes que `rg -w` trouve (référence textuelle).
    #[test]
    #[ignore]
    fn measure_usages() {
        let Ok(root) = std::env::var("TENET_MEASURE_ROOT") else { return };
        let root = PathBuf::from(root);
        let t = std::time::Instant::now();
        let index = Arc::new(crate::project::build(&root, &crate::settings::Settings::default()));
        println!("index : {} fichiers en {} ms", index.files.len(), t.elapsed().as_millis());
        let h = index.hierarchy.clone();
        let fam = Family::Php;
        let member = |class: &str, name: &str| {
            let id = h.find_one(fam, class, None);
            let decl = id.and_then(|id| h.resolve_method(id, name));
            Target { want: Want::Member { name: name.into(), decl, class: Some(class.into()) }, family: fam, filter: Some(MemberFilter::new(&h, fam, name, decl, Some(class))) }
        };
        let targets = vec![
            ("form::save", member("form", "save")),
            ("clients::load", member("clients", "load")),
            ("db::query", member("db", "query")),
            ("form::where", member("form", "where")),
            ("classe clients", Target { want: Want::Class { name: "clients".into() }, family: fam, filter: None }),
            ("fonction duration", Target { want: Want::Function { name: "duration".into() }, family: fam, filter: None }),
        ];
        let cache = RefCache::default();
        for pass in ["froid", "chaud"] {
            for (label, target) in &targets {
                let target = Target { want: target.want.clone(), family: target.family, filter: target.filter.clone() };
                let name = target.name().to_string();
                let t = std::time::Instant::now();
                let hits = search(index.clone(), cache.clone(), root.clone(), target, HashMap::new(), &[], &AtomicBool::new(false));
                let ms = t.elapsed().as_millis();
                if pass == "chaud" {
                    println!("{label} (cache chaud) : {ms} ms");
                    continue;
                }
                let mut groups: Vec<(&str, usize)> = Vec::new();
                for h in &hits {
                    let g = h.group.unwrap_or("?");
                    match groups.iter_mut().find(|x| x.0 == g) {
                        Some(x) => x.1 += 1,
                        None => groups.push((g, 1)),
                    }
                }
                let out = std::process::Command::new("rg").args(["-n", "-w", "--no-heading", "-t", "php", &name]).current_dir(&root).output().unwrap();
                let rg: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect();
                let ours: std::collections::HashSet<String> = hits.iter().map(|h| format!("{}:{}:", h.path.display(), h.line + 1)).collect();
                let missed: Vec<&String> = rg.iter().filter(|l| !ours.iter().any(|o| l.starts_with(o.as_str()))).collect();
                println!("\n== {label} : {} lignes en {ms} ms ; rg -w : {} lignes ; écartées : {}", hits.len(), rg.len(), missed.len());
                for (g, n) in &groups {
                    println!("   {g} : {n}");
                }
                for l in missed.iter().take(14) {
                    println!("   écartée : {}", l.chars().take(140).collect::<String>());
                }
                for h in hits.iter().filter(|h| h.group == Some(group_label(UsageKind::Call, Match::Maybe))).take(5) {
                    println!("   peut-être : {}:{} {}", h.path.display(), h.line + 1, h.text.trim().chars().take(100).collect::<String>());
                }
            }
        }
    }
}

#[cfg(test)]
mod minified_tests {
    #[test]
    fn a_bundle_is_minified_and_a_source_is_not() {
        let source = "function f(a) {\n  return a + 1;\n}\n".repeat(400);
        assert!(!super::minified(&source));
        let bundle = format!("!function(){{{}}}();\n", "var a=1;".repeat(2000));
        assert!(super::minified(&bundle));
        assert!(!super::minified("x"));
    }
}

