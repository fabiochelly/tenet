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

/// Références par fichier (chemin relatif), valables pour une version de l'index ; et les mots
/// de chaque fichier déjà lu ([`Words`]), avec la date et la taille du texte lu : valables tant
/// que le fichier sur le disque n'a pas changé, que l'index l'ait vu ou non (enregistré juste
/// avant sa réindexation, modifié hors de Tenet).
#[derive(Clone, Default)]
pub struct RefCache(pub(crate) Arc<Mutex<Refs>>, Arc<std::sync::RwLock<HashMap<PathBuf, (Stamp, Arc<Words>)>>>);

use tenet_core::index_cache::Stamp;

use tenet_core::index::FileIndex;

/// Un fichier de l'index : son chemin relatif et son analyse (la même d'une version de l'index
/// à l'autre tant que le fichier n'a pas changé).
type Entry<'a> = (&'a PathBuf, &'a Arc<FileIndex>);

/// La famille de langages d'un fichier, comme `Family::of(Language::from_path(rel))`, sans ses
/// allocations (nom en minuscules, chaque dossier du chemin examiné) : appelée pour chacun des
/// fichiers du projet à chaque recherche d'usages (100 000 chemins : 50 ms). Seule l'extension
/// donne ces langages ; les noms particuliers (`Dockerfile.php`, `.env.js`) passent par
/// `from_path`.
fn family_of(rel: &Path) -> Option<Family> {
    let Some(name) = rel.file_name().and_then(|n| n.to_str()) else { return Family::of(Language::from_path(rel)) };
    let starts = |p: &str| name.len() >= p.len() && name.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes());
    if starts("dockerfile.") || starts(".env.") {
        return Family::of(Language::from_path(rel));
    }
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    let is = |list: &[&str]| list.iter().any(|e| ext.eq_ignore_ascii_case(e));
    if is(&["php", "phtml", "inc", "php8"]) {
        Some(Family::Php)
    } else if is(&["py", "pyw", "pyi"]) {
        Some(Family::Python)
    } else if is(&["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"]) {
        Some(Family::Js)
    } else {
        None
    }
}

/// Les mots entiers d'un fichier (en minuscules pour PHP), en filtre de Bloom : un nom absent
/// du filtre n'est sûrement pas cité en mot entier ([`Mentions`]), et le fichier n'a pas à être
/// relu pour le savoir. Une recherche d'usages relisait chaque fois tous les fichiers du projet
/// sans référence connue (ceux qui ne citaient pas les noms cherchés jusque-là), et les
/// compteurs d'usages au-dessus des méthodes, à chaque enregistrement. Un nom présent peut
/// l'être à tort (un sur cent environ) : le fichier est alors lu, comme avant.
pub struct Words {
    bits: Box<[u64]>,
}

impl Words {
    /// Les noms qu'accepte [`whole_word_at`] : chaque suite de lettres, chiffres et `_` qui
    /// commence par une lettre ou `_` ; dans une suite qui commence par un chiffre (nombre),
    /// chacune de ses fins qui commence par une lettre ou `_`.
    fn of(text: &[u8], php: bool) -> Self {
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut i = 0;
        while i < text.len() {
            if !word(text[i]) {
                i += 1;
                continue;
            }
            let start = i;
            while i < text.len() && word(text[i]) {
                i += 1;
            }
            runs.push((start, i));
        }
        // Environ 12 bits par mot (doublons compris : plus de place, jamais moins), 3 sondes :
        // à peine 1 % de faux positifs ; 32 Ko au plus (un fichier minifié sature : lu chaque fois).
        let n_bits = (runs.len() * 12).next_power_of_two().clamp(64, 1 << 18);
        let mut w = Words { bits: vec![0u64; n_bits / 64].into_boxed_slice() };
        for (a, b) in runs {
            if !text[a].is_ascii_digit() {
                w.insert(word_hash(&text[a..b], php));
                continue;
            }
            for k in a + 1..b {
                if text[k].is_ascii_alphabetic() || text[k] == b'_' {
                    w.insert(word_hash(&text[k..b], php));
                }
            }
        }
        w
    }

    fn probes(&self, h: u64) -> [usize; 3] {
        let mask = (self.bits.len() * 64 - 1) as u64;
        let step = (h >> 32) | 1;
        [0u64, 1, 2].map(|i| (h.wrapping_add(i.wrapping_mul(step)) & mask) as usize)
    }

    fn insert(&mut self, h: u64) {
        for p in self.probes(h) {
            self.bits[p / 64] |= 1 << (p % 64);
        }
    }

    fn may_have(&self, h: u64) -> bool {
        self.probes(h).iter().all(|p| self.bits[p / 64] & (1 << (p % 64)) != 0)
    }
}

/// L'empreinte d'un mot (FNV-1a, mélangée), sans casse pour PHP.
fn word_hash(w: &[u8], php: bool) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &c in w {
        h = (h ^ u64::from(if php { c.to_ascii_lowercase() } else { c })).wrapping_mul(0x0100_0000_01b3);
    }
    h ^ (h >> 29)
}

#[derive(Default)]
pub(crate) struct Refs {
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
    if !crate::platform::disk_caches() {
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
        let mut types: Vec<tenet_core::hierarchy::TypeDecl> = f.types.iter().map(|t| (**t).clone()).collect();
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
        let mut types: Vec<tenet_core::hierarchy::TypeDecl> = f.types.iter().map(|t| (**t).clone()).collect();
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

/// Le fichier sur disque est celui que l'index a lu (même taille, même date) : ses références
/// calculées sur cette version valent pour son texte actuel. Faux juste après un
/// enregistrement, avant la réindexation : les lignes auraient bougé.
fn on_disk(index: &ProjectIndex, root: &Path, rel: &Path) -> bool {
    let now = std::fs::metadata(root.join(rel)).ok().and_then(|m| tenet_core::index_cache::Stamp::of(&m));
    now.is_some() && now == index.stamp(rel)
}

/// Le texte d'un fichier et ses références.
pub struct Parsed {
    pub text: Arc<str>,
    pub refs: Arc<FileRefs>,
}

impl RefCache {
    /// Les références déjà connues de ces fichiers (sans les relire), pour cette version de
    /// l'index ; reprend celles gardées sur disque au premier appel.
    /// `files` partagés entre ceux dont les références sont connues (et que `known_ok` accepte)
    /// et les autres, dans leur ordre.
    fn split<'a>(&self, index: &Arc<ProjectIndex>, root: &Path, files: Vec<Entry<'a>>, known_ok: impl Fn(&PathBuf) -> bool) -> (Vec<(&'a PathBuf, Arc<FileRefs>)>, Vec<Entry<'a>>) {
        let mut g = self.0.lock().unwrap();
        g.follow(index);
        g.load_disk(index, root);
        let (mut known, mut other) = (Vec::new(), Vec::new());
        for e in files {
            match g.refs.get(e.0).filter(|_| known_ok(e.0) && on_disk(index, root, e.0)) {
                Some(r) => known.push((e.0, r.clone())),
                None => other.push(e),
            }
        }
        (known, other)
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
        // Enregistré depuis la dernière indexation : les positions connues ne collent plus au
        // texte, on relit sans garder.
        let fresh = text.is_none() && on_disk(index, root, rel);
        if fresh {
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
        if fresh {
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

/// Le nom cherché figure-t-il dans le texte (sans casse pour PHP), là où il peut être un mot
/// entier ([`whole_word_at`]) s'il a la forme d'un identifiant ? (Référence de [`Mentions`].)
#[cfg(test)]
fn mentions(text: &str, name: &str, family: Family) -> bool {
    let (t, n) = (text.as_bytes(), name.as_bytes());
    if name.is_empty() {
        return family != Family::Php;
    }
    let php = family == Family::Php;
    (0..t.len().saturating_sub(n.len() - 1)).any(|i| {
        let w = &t[i..i + n.len()];
        (if php { w.eq_ignore_ascii_case(n) } else { w == n }) && (!identifier(name) || whole_word_at(t, i, i + n.len()))
    })
}

/// Un nom en forme d'identifiant ASCII (lettre ou `_`, puis lettres, chiffres, `_`).
fn identifier(name: &str) -> bool {
    let b = name.as_bytes();
    b.first().is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_') && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// L'occurrence `start..end` d'un identifiant peut-elle être une référence ? Une référence est
/// une feuille de l'arbre de syntaxe dont le nom est le texte entier (après `\`, `.`, `$`, `?`
/// ou des blancs) ; or tous ces analyseurs lisent un identifiant d'un seul tenant, lettres,
/// chiffres et `_` compris : une lettre, un chiffre ou `_` juste après, ou un identifiant collé
/// juste avant, et l'occurrence n'est qu'un morceau d'un nom plus long (`rerun`, `runner`),
/// jamais une référence. Collé à un nombre (`0x1run`, code erroné) ou à un octet non ASCII, elle
/// compte, par prudence.
fn whole_word_at(text: &[u8], start: usize, end: usize) -> bool {
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    if text.get(end).is_some_and(|&c| word(c)) {
        return false;
    }
    let mut i = start;
    while i > 0 && word(text[i - 1]) {
        i -= 1;
    }
    i == start || text[i].is_ascii_digit()
}

/// Plusieurs noms cherchés d'un coup : [`mentions`] pour chacun, en un passage.
struct Mentions {
    /// Un nom vide est dans tout texte (hors PHP, comme `str::contains`).
    all: bool,
    finder: Option<aho_corasick::AhoCorasick>,
    /// Par motif : un identifiant, dont seules les occurrences en mot entier comptent. Un
    /// fichier qui ne contient le nom que dans des mots plus longs n'est ni lu ni analysé.
    whole: Vec<bool>,
    /// L'empreinte de chaque nom ([`word_hash`]) si tous sont des identifiants : les mots d'un
    /// fichier ([`Words`]) disent alors sans le relire qu'il n'en cite aucun.
    hashes: Option<Vec<u64>>,
}

impl Mentions {
    fn new(names: &[&str], family: Family) -> Self {
        let php = family == Family::Php;
        // PHP : un nom vide ne correspond à rien (fenêtres d'un octet comparées à rien).
        let all = !php && names.iter().any(|n| n.is_empty());
        let patterns: Vec<&str> = names.iter().copied().filter(|n| !n.is_empty()).collect();
        let finder = (!patterns.is_empty()).then(|| aho_corasick::AhoCorasick::builder().ascii_case_insensitive(php).build(&patterns).ok()).flatten();
        let whole: Vec<bool> = patterns.iter().map(|n| identifier(n)).collect();
        let hashes = (!all && whole.iter().all(|&w| w)).then(|| patterns.iter().map(|n| word_hash(n.as_bytes(), php)).collect());
        Self { all, finder, whole, hashes }
    }

    /// Le fichier de ces mots peut-il citer un des noms ? Non : sûrement pas ; oui : à vérifier.
    fn maybe(&self, words: &Words) -> bool {
        match &self.hashes {
            Some(h) => h.iter().any(|&h| words.may_have(h)),
            None => true,
        }
    }

    fn any(&self, text: &str) -> bool {
        if self.all {
            return true;
        }
        let Some(f) = &self.finder else { return false };
        if !self.whole.iter().any(|&w| w) {
            return f.is_match(text);
        }
        // Toutes les occurrences, chevauchantes comprises : celle d'un nom écartée (`run` dans
        // `runner`) peut couvrir celle d'un autre nom cherché (`runner`).
        let t = text.as_bytes();
        f.find_overlapping_iter(text).any(|m| !self.whole[m.pattern().as_usize()] || whole_word_at(t, m.start(), m.end()))
    }
}

/// Les fichiers du projet de cette famille de langages, et leur texte (onglets modifiés
/// compris : `dirty`, chemins relatifs).
pub(crate) fn candidates(index: &ProjectIndex, cache: &RefCache, root: &Path, family: Family, names: &[&str], dirty: &HashMap<PathBuf, String>) -> Vec<(PathBuf, Option<String>)> {
    candidates_among(index, cache, index.files.iter().filter(|(p, _)| family_of(p) == Some(family)).collect(), root, family, names, dirty)
}

/// [`candidates`] parmi `files` (de la famille).
fn candidates_among(index: &ProjectIndex, cache: &RefCache, files: Vec<Entry>, root: &Path, family: Family, names: &[&str], dirty: &HashMap<PathBuf, String>) -> Vec<(PathBuf, Option<String>)> {
    // Tous les noms d'un seul passage sur le texte (les compteurs d'usages cherchent les
    // ~200 déclarations d'un fichier dans chacun des fichiers du projet) : même réponse que
    // `mentions` pour chaque nom.
    // Lus sur plusieurs fils : sur un gros projet, c'est l'essentiel du temps.
    let any_name = Mentions::new(names, family);
    let php = family == Family::Php;
    let out: Mutex<Vec<(PathBuf, Option<String>)>> = Mutex::new(Vec::new());
    // Les mots des fichiers lus cette fois, gardés ensuite (une seule prise du verrou).
    let learned: Mutex<Vec<(PathBuf, Stamp, Arc<Words>)>> = Mutex::new(Vec::new());
    par_each(&files, &AtomicBool::new(false), &|&(rel, _)| {
        let found = match dirty.get(rel) {
            Some(t) => any_name.any(t).then(|| (rel.clone(), Some(t.clone()))),
            None => {
                // Les mots du fichier, gardés à sa dernière lecture s'il n'a pas changé depuis
                // sur le disque (même date, même taille) : pas besoin de le relire s'ils ne
                // contiennent aucun des noms. La date relevée avant la lecture : un fichier
                // modifié pendant sera relu la fois suivante.
                let Some(stamp) = std::fs::metadata(root.join(rel)).ok().and_then(|m| Stamp::of(&m)) else { return };
                let words = cache.1.read().unwrap_or_else(|e| e.into_inner()).get(rel).filter(|(at, _)| *at == stamp).map(|(_, w)| w.clone());
                if words.as_ref().is_some_and(|w| !any_name.maybe(w)) {
                    return;
                }
                let text = std::fs::read_to_string(root.join(rel)).ok();
                if let (Some(t), None) = (&text, &words) {
                    learned.lock().unwrap().push((rel.clone(), stamp, Arc::new(Words::of(t.as_bytes(), php))));
                }
                text.filter(|t| any_name.any(t)).map(|_| (rel.clone(), None))
            }
        };
        if let Some(f) = found {
            out.lock().unwrap().push(f);
        }
    });
    let learned = learned.into_inner().unwrap();
    if !learned.is_empty() {
        let mut w = cache.1.write().unwrap_or_else(|e| e.into_inner());
        // Les fichiers disparus de l'index ne gardent pas leurs mots indéfiniment.
        if w.len() + learned.len() > index.files.len() + 1024 {
            w.retain(|p, _| index.files.contains_key(p));
        }
        w.extend(learned.into_iter().map(|(p, at, words)| (p, (at, words))));
    }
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

    pub fn matches(&self, refs: &FileRefs, s: &RefSite) -> Option<Match> {
        site_matches(refs, s, &self.want, self.family, self.filter.as_ref())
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
    // Les onglets modifiés (`dirty`) sont relus dans leur texte.
    let mine: Vec<Entry> = index.files.iter().filter(|(p, _)| family_of(p) == Some(family) && kept(p, skip)).collect();
    let (known, others) = cache.split(&index, &root, mine, |p| !dirty.contains_key(p));
    let with_hits: Vec<&(&PathBuf, Arc<FileRefs>)> = known.iter().filter(|(_, r)| r.sites.iter().any(|s| target.matches(r, s).is_some())).collect();
    let collect = |rel: &Path, text: &str, refs: &FileRefs| {
        let mut local: Vec<(usize, Hit)> = Vec::new();
        let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
        for s in &refs.sites {
            let Some(m) = target.matches(refs, s) else { continue };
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
    par_each(&with_hits, cancel, &|&&(rel, ref refs)| {
        if let Ok(text) = std::fs::read_to_string(root.join(rel)) {
            collect(rel, &text, refs);
        }
    });
    let t_known = started.elapsed();
    // Les autres : lus, filtrés sur le nom, analysés (et leurs références gardées).
    let n_others = others.len();
    let files = candidates_among(&index, &cache, others, &root, family, &[&name], &dirty);
    let t_read = started.elapsed();
    for_each_parsed(&index, &cache, &root, &files, cancel, &|rel, p| collect(rel, &p.text, &p.refs));
    if crate::prof::enabled() {
        let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
        crate::prof::log(&format!(
            "usages de « {name} » : {} fichiers aux références connues ({} avec un usage) en {:.1} ms, {} autres lus en {:.1} ms, {} analysés en {:.1} ms",
            known.len(),
            with_hits.len(),
            ms(t_known),
            n_others,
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
        // La clé de chaque nom du fichier une fois, et non à chaque site.
        let lists: Vec<Option<&Vec<usize>>> = r.names().map(|n| by_name.get(&tenet_core::hierarchy::key(family, n))).collect();
        for s in &r.sites {
            let Some(list) = lists[s.name.index()] else { continue };
            for &i in list {
                if decls[i].target.matches(r, s).is_some() {
                    totals[i].fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    };
    // Les fichiers dont les références sont connues (calculées plus tôt, ou gardées sur disque)
    // comptent sans être relus : un site ne correspond à un nom que si le texte le contient.
    let mine: Vec<Entry> = index.files.iter().filter(|(p, _)| family_of(p) == Some(family) && kept(p, skip)).collect();
    let (known, others) = cache.split(&index, &root, mine, |_| true);
    for (_, r) in &known {
        add(r);
    }
    let files = candidates_among(&index, &cache, others, &root, family, &refs, &HashMap::new());
    for_each_parsed(&index, &cache, &root, &files, cancel, &|_, p| add(&p.refs));
    if !cancel.load(Ordering::Relaxed) {
        cache.save_later(&index, &root);
    }
    decls.into_iter().zip(totals).map(|(d, n)| (d.key, n.load(Ordering::Relaxed) as u32)).collect()
}

/// Banc : chaque référence de chaque fichier du projet passe-t-elle le filtre des noms cités
/// ([`Mentions`]) ? (références vues, références que le filtre aurait fait manquer).
#[cfg(test)]
pub(crate) fn check_mentions(index: &Arc<ProjectIndex>, root: &Path) -> (usize, Vec<String>) {
    let cache = RefCache::default();
    let (mut seen, mut missed) = (0, Vec::new());
    let mut rels: Vec<&PathBuf> = index.files.keys().collect();
    rels.sort();
    for rel in rels {
        let Some(family) = Family::of(Language::from_path(rel)) else { continue };
        let Some(p) = cache.get(index, root, rel, None) else { continue };
        for s in &p.refs.sites {
            seen += 1;
            let name = p.refs.name(s.name);
            if !Mentions::new(&[name], family).any(&p.text) {
                missed.push(format!("{}:{} « {} »", rel.display(), s.line + 1, name));
            }
        }
    }
    (seen, missed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_all_at_once_same_as_one_by_one() {
        let texts = ["<?php $x->Load(); ", "class Foo extends BarBaz {}", "", "function été() { return dÉjà; }", "x", "rerun(); runner_x(); run1", "$run", "'a.run'", "0x1run", "érun", "App\\Run", "xrun"];
        let names: [&[&str]; 10] = [&["load"], &["LOAD", "nothing"], &["barbaz", ""], &[""], &["été"], &["DÉJÀ", "zz"], &["run"], &["run", "runner_x"], &["runner"], &["Run", "x"]];
        for family in [Family::Php, Family::Js] {
            for ns in names {
                let m = Mentions::new(ns, family);
                for t in texts {
                    assert_eq!(m.any(t), ns.iter().any(|n| mentions(t, n, family)), "{ns:?} / {t:?} / {family:?}");
                }
            }
        }
    }

    /// Un nom n'est cité qu'en mot entier : pas dans un nom plus long.
    #[test]
    fn mentions_whole_words_only() {
        let php = |t: &str, n: &str| Mentions::new(&[n], Family::Php).any(t);
        assert!(!php("rerun(); runner(); $x->running;", "run"));
        assert!(php("rerun(); $x->Run();", "run"));
        assert!(php("$run = 1;", "run"));
        assert!(php("use App\\Run;", "run"));
        assert!(php("0x1run", "run"), "collé à un nombre : compté par prudence");
        assert!(php("érun", "run"), "collé à un octet non ASCII : compté par prudence");
        assert!(!php("run1 run_", "run"));
        assert!(Mentions::new(&["run", "runner"], Family::Php).any("runner"));
        assert!(!Mentions::new(&["run"], Family::Js).any("Run"));
    }

    /// La famille de langages d'un chemin : celle de `Language::from_path`.
    #[test]
    fn family_of_same_as_language() {
        let names = ["a.php", "A.PHP", "x.phtml", "x.inc", "x.php8", "Dockerfile.php", "dockerfile.js", ".env.php", ".ENV.js", "a.py", "a.pyw", "a.pyi", "a.js", "a.mjs", "a.cjs", "a.jsx", "a.ts", "a.mts", "a.cts", "a.tsx", "a.TSX", "a.json", "a.rs", "Makefile", "crontab", "nginx.conf", "a.conf", "php", ".php", "a.b.php", "a.php.bak", "x.cron", "été.php", "a.dockerfile"];
        for dir in ["", "nginx/", "etc/cron.d/", "src/deep/"] {
            for n in names {
                let p = PathBuf::from(format!("{dir}{n}"));
                assert_eq!(family_of(&p), Family::of(Language::from_path(&p)), "{}", p.display());
            }
        }
    }

    /// Les mots gardés d'un fichier ne disent jamais « absent » d'un nom qu'il cite.
    #[test]
    fn words_never_miss_a_mention() {
        let texts = ["<?php $x->Load(); rerun(); runner_x(); run1", "$run 'a.run' 0x1run 12abc_def érun App\\Run xrun", "", "x", "function été() { return dÉjà; }"];
        let names = ["load", "LOAD", "run", "runner_x", "runner", "Run", "x", "abc_def", "def", "_def", "App", "zz", "été"];
        for family in [Family::Php, Family::Js] {
            for t in texts {
                let words = Words::of(t.as_bytes(), family == Family::Php);
                for n in names {
                    let m = Mentions::new(&[n], family);
                    if m.any(t) {
                        assert!(m.maybe(&words), "{n:?} / {t:?} / {family:?}");
                    }
                }
                // Un mot absent est (presque toujours) reconnu comme tel.
                assert!(!Mentions::new(&["zzqqxx"], family).maybe(&words) || t.is_empty());
            }
        }
    }

    /// Chaque référence trouvée par l'analyse est un mot entier du texte : le filtre ne fait
    /// jamais manquer un usage.
    #[test]
    fn every_reference_is_a_whole_word() {
        let sources = [
            (Language::Php, "<?php\nuse App\\Models\\Repo;\nclass Child extends Base implements Thing {\n  private Repo $repo;\n  function run(Base $b) { parent::save(); $this->repo->find(1); $b?->save(); echo \"{$c->save()} $c->total\"; helper(Base::KIND); self::$count++; \\App\\run(); $f = 'run'; }\n}\n"),
            (Language::JavaScript, "import { run, Thing as T } from './a.js';\nclass A extends B { run() { this.x.run(); return new A(`${run()}`); } }\nconst o = { run }; o.run(); a?.b.run?.();\n"),
        ];
        for (lang, src) in sources {
            let family = Family::of(lang).unwrap();
            let rope = tenet_core::Rope::from_str(src);
            let syntax = tenet_core::syntax::Syntax::new(lang, &rope).unwrap();
            let h = tenet_core::hierarchy::Hierarchy::default();
            let none = |_: &str| None;
            let types = ProjectTypes { h: &h, family, fn_ret: &none };
            let refs = file_refs(lang, syntax.tree().unwrap().root_node(), src.as_bytes(), &types);
            assert!(refs.sites.len() > 5);
            for s in &refs.sites {
                let name = refs.name(s.name);
                assert!(Mentions::new(&[name], family).any(src), "{lang:?} : « {} » ligne {}", name, s.line);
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
        // vendor analysé comme le projet : seule l'exclusion du dossier l'écarte.
        let settings = crate::settings::Settings { stubs_only: Vec::new(), ..Default::default() };
        let index = Arc::new(crate::project::build(&root, &settings));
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

    /// Code supprimé puis enregistré, l'index pas encore à jour : les usages pointent les
    /// lignes du texte actuel, pas celles d'avant la suppression.
    #[test]
    fn saved_before_reindex_gives_current_lines() {
        let root = std::env::temp_dir().join(format!("tenet-stale-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.php"), "<?php\nfunction zork() {}\n$a = 1;\n$b = 2;\n$c = 3;\nzork();\n").unwrap();
        let index = Arc::new(crate::project::build(&root, &crate::settings::Settings::default()));
        let target = || Target { want: Want::Function { name: "zork".into() }, family: Family::Php, filter: None };
        let cache = RefCache::default();
        let before = search(index.clone(), cache.clone(), root.clone(), target(), HashMap::new(), &[], &AtomicBool::new(false));
        assert_eq!(before.iter().map(|h| h.line).collect::<Vec<_>>(), vec![5]);
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(root.join("a.php"), "<?php\nfunction zork() {}\nzork();\n").unwrap();
        let after = search(index.clone(), cache.clone(), root.clone(), target(), HashMap::new(), &[], &AtomicBool::new(false));
        assert_eq!(after.iter().map(|h| (h.line, h.text.as_str())).collect::<Vec<_>>(), vec![(2, "zork();")]);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Un fichier qui ne citait pas le nom se met à le citer, modifié hors de Tenet (ou
    /// enregistré, pas encore réindexé) : ses mots gardés ne le cachent pas, l'usage est trouvé
    /// et compté. Les mots étaient gardés tant que l'analyse de l'index ne changeait pas.
    #[test]
    fn words_follow_the_disk() {
        let root = std::env::temp_dir().join(format!("tenet-words-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.php"), "<?php\nfunction zork() {}\n").unwrap();
        std::fs::write(root.join("b.php"), "<?php\n$x = 1;\n").unwrap();
        let index = Arc::new(crate::project::build(&root, &crate::settings::Settings::default()));
        let target = || Target { want: Want::Function { name: "zork".into() }, family: Family::Php, filter: None };
        let cache = RefCache::default();
        let n = |cache: &RefCache| count(index.clone(), cache.clone(), root.clone(), vec![Counted { key: (None, "zork".into()), target: target() }], &[], &AtomicBool::new(false))[&(None, "zork".to_string())];
        assert_eq!(n(&cache), 0);
        std::fs::write(root.join("b.php"), "<?php\nzork();\n").unwrap();
        let f = std::fs::File::options().write(true).open(root.join("b.php")).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(n(&cache), 1);
        let hits = search(index.clone(), cache.clone(), root.clone(), target(), HashMap::new(), &[], &AtomicBool::new(false));
        assert_eq!(hits.iter().map(|h| (h.path.display().to_string(), h.line)).collect::<Vec<_>>(), vec![("b.php".to_string(), 1)]);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Après un enregistrement qui ne change aucun type, seules les références du fichier
    /// enregistré sont oubliées ; un type changé (ou ajouté) les oublie toutes.
    #[test]
    fn refs_follow_new_index_versions() {
        use tenet_core::hierarchy::{MethodDecl, TypeDecl};
        use tenet_core::index::FileIndex;
        let typed = |line: usize, method: &str| FileIndex { types: vec![TypeDecl { name: "A".into(), line, methods: vec![MethodDecl { name: method.into(), line: line + 1, ..Default::default() }], ..Default::default() }.into()], ..Default::default() };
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

