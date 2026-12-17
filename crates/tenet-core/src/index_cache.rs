//! Cache de l'index sur disque : l'analyse de chaque fichier ([`FileIndex`]), avec la date et la
//! taille du fichier analysé. Au lancement, seuls les fichiers nouveaux ou modifiés sont
//! réanalysés ; les autres reviennent du cache en quelques millisecondes.
//!
//! Un fichier par projet (empreinte du chemin de la racine), dans le dossier d'état de Tenet,
//! jamais dans le projet. Format binaire compact (bincode) : un en-tête (version du format,
//! identité du programme, heure d'écriture), puis les entrées. Le cache entier est ignoré quand
//! le format ([`SCHEMA`]) ou le programme (version, taille et date de l'exécutable) change :
//! un autre programme peut analyser autrement.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::index::FileIndex;

/// Version du format. À augmenter quand `FileIndex` (ou ce qu'il contient) change de forme ou
/// de sens ; l'identité du programme couvre déjà les recompilations.
pub const SCHEMA: u32 = 7;

const MAGIC: &[u8; 8] = b"TENETIDX";

/// Un fichier modifié moins de 2 s avant l'écriture du cache peut encore changer sans que sa
/// date bouge (granularité de certains systèmes de fichiers) : il est réanalysé.
const RACY_NS: i128 = 2_000_000_000;

/// Au plus 1 Gio décodé : un fichier abîmé ne doit pas réclamer une allocation démesurée.
fn config() -> bincode::config::Configuration<bincode::config::LittleEndian, bincode::config::Varint, bincode::config::Limit<{ 1 << 30 }>> {
    bincode::config::standard().with_limit::<{ 1 << 30 }>()
}

/// Date de modification et taille d'un fichier : s'il les a gardées, son analyse est valable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub secs: i64,
    pub nanos: u32,
    pub size: u64,
}

impl Stamp {
    pub fn of(meta: &std::fs::Metadata) -> Option<Self> {
        let (secs, nanos) = since_epoch(meta.modified().ok()?);
        Some(Self { secs, nanos, size: meta.len() })
    }

    fn ns(self) -> i128 {
        self.secs as i128 * 1_000_000_000 + self.nanos as i128
    }
}

fn since_epoch(t: SystemTime) -> (i64, u32) {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            match d.subsec_nanos() {
                0 => (-(d.as_secs() as i64), 0),
                n => (-(d.as_secs() as i64) - 1, 1_000_000_000 - n),
            }
        }
    }
}

/// Ce qui doit être identique entre l'écriture et la lecture du cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub schema: u32,
    pub build: String,
}

impl Key {
    pub fn current() -> Self {
        Self { schema: SCHEMA, build: build_id().to_string() }
    }
}

/// L'identité du programme : sa version, et la taille et la date de son exécutable (une
/// recompilation suffit à invalider le cache).
pub fn build_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let exe = std::env::current_exe().ok().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| Stamp::of(&m));
        match exe {
            Some(s) => format!("{}+{}.{}.{}", env!("CARGO_PKG_VERSION"), s.size, s.secs, s.nanos),
            None => env!("CARGO_PKG_VERSION").to_string(),
        }
    })
}

#[derive(Serialize, Deserialize)]
struct Header {
    schema: u32,
    build: String,
    /// Heure d'écriture (ns depuis l'époque).
    saved: i128,
}

/// Les analyses en cache, par chemin relatif à la racine du projet.
pub type Entries = HashMap<PathBuf, (Stamp, FileIndex)>;

/// Le fichier de cache d'un projet, dans `dir`.
pub fn file_for(dir: &Path, root: &Path) -> PathBuf {
    use sha2::Digest;
    let hash = sha2::Sha256::digest(root.to_string_lossy().as_bytes());
    let hex: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{hex}.bin"))
}

/// Lit le cache. None : absent, illisible, ou écrit par un autre format ou un autre programme.
pub fn load(file: &Path, key: &Key) -> Option<Entries> {
    load_tagged(file, MAGIC, key, true).map(|(_, e)| e)
}

/// Lit un cache par fichier écrit par [`save_tagged`] : l'étiquette donnée à l'écriture, et les
/// entrées dont la date est sûre (voir [`RACY_NS`]). `parallel` : décodé sur le groupe de fils
/// commun (rayon), plus vite s'il est libre ; sinon sur ce fil seul (le groupe peut être occupé
/// par de longs travaux, derrière lesquels le décodage attendrait).
pub fn load_tagged<T: serde::de::DeserializeOwned + Send>(file: &Path, magic: &[u8; 8], key: &Key, parallel: bool) -> Option<(u64, HashMap<PathBuf, (Stamp, T)>)> {
    let bytes = std::fs::read(file).ok()?;
    let rest = bytes.strip_prefix(magic.as_slice())?;
    let ((header, tag), used): ((Header, u64), usize) = bincode::serde::decode_from_slice(rest, config()).ok()?;
    if header.schema != key.schema || header.build != key.build {
        return None;
    }
    // Les blocs, chacun précédé de sa longueur, décodés en parallèle.
    let mut chunks = Vec::new();
    let mut at = &rest[used..];
    while !at.is_empty() {
        let len = u32::from_le_bytes(at.get(..4)?.try_into().ok()?) as usize;
        chunks.push(at.get(4..4 + len)?);
        at = &at[4 + len..];
    }
    use rayon::prelude::*;
    let decode = |c: &&[u8]| bincode::serde::decode_from_slice(c, config()).ok().map(|(l, _)| l);
    let lists: Vec<Option<Vec<(String, Stamp, T)>>> = if parallel { chunks.par_iter().map(decode).collect() } else { chunks.iter().map(decode).collect() };
    let mut out = HashMap::new();
    for list in lists {
        out.extend(list?.into_iter().filter(|(_, s, _)| s.ns() + RACY_NS < header.saved).map(|(p, s, f)| (PathBuf::from(p), (s, f))));
    }
    Some((tag, out))
}

/// La forme encodée d'une valeur (pour en calculer une empreinte : tous les types n'ont pas
/// `Hash`).
pub fn encoded<T: Serialize>(value: &T) -> Vec<u8> {
    bincode::serde::encode_to_vec(value, config()).unwrap_or_default()
}

/// L'analyse telle qu'un lancement suivant la relira du cache : chaque vecteur et chaque chaîne
/// dans un bloc à sa taille. Une analyse fraîche garde la marge de croissance de ses vecteurs et
/// de ses chaînes (`shrink_to_fit` n'y suffirait pas : mimalloc garde le bloc tant que la
/// nouvelle taille en dépasse la moitié) : 28 Mo au lieu de 15 pour les 523 fichiers de code
/// d'un projet PHP de taille moyenne. Encodée puis décodée comme le cache, donc identique à ce
/// qu'il rendrait ; telle quelle si l'encodage échouait.
pub fn compact(f: FileIndex) -> FileIndex {
    let Ok(bytes) = bincode::serde::encode_to_vec(&f, config()) else { return f };
    match bincode::serde::decode_from_slice::<FileIndex, _>(&bytes, config()) {
        Ok((g, _)) => g,
        Err(_) => f,
    }
}

/// Entrées par bloc : le décodage se partage entre les cœurs.
const CHUNK: usize = 64;

/// Écrit le cache (fichier temporaire puis renommage : un lecteur ne voit jamais un fichier à
/// moitié écrit). Les chemins qui ne sont pas de l'UTF-8 sont laissés de côté (réanalysés).
pub fn save<'a>(file: &Path, key: &Key, entries: impl IntoIterator<Item = (&'a Path, Stamp, &'a FileIndex)>) -> std::io::Result<()> {
    save_tagged(file, MAGIC, key, 0, entries)
}

/// Écrit un cache par fichier (voir [`save`]), avec une étiquette libre (par exemple une
/// empreinte de ce dont les entrées dépendent), rendue par [`load_tagged`].
pub fn save_tagged<'a, T: Serialize + 'a>(file: &Path, magic: &[u8; 8], key: &Key, tag: u64, entries: impl IntoIterator<Item = (&'a Path, Stamp, &'a T)>) -> std::io::Result<()> {
    let to_io = |e: bincode::error::EncodeError| std::io::Error::other(e.to_string());
    let (secs, nanos) = since_epoch(SystemTime::now());
    let header = Header { schema: key.schema, build: key.build.clone(), saved: secs as i128 * 1_000_000_000 + nanos as i128 };
    let list: Vec<(&str, Stamp, &T)> = entries.into_iter().filter_map(|(p, s, f)| Some((p.to_str()?, s, f))).collect();
    let mut out = magic.to_vec();
    out.extend(bincode::serde::encode_to_vec((&header, tag), config()).map_err(to_io)?);
    for chunk in list.chunks(CHUNK) {
        let bytes = bincode::serde::encode_to_vec(chunk, config()).map_err(to_io)?;
        out.extend((bytes.len() as u32).to_le_bytes());
        out.extend(bytes);
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = file.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, &out)?;
    std::fs::rename(&tmp, file).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Partage les fichiers du projet entre ceux dont l'analyse en cache vaut encore (même date,
/// même taille) et ceux à analyser. Ceux qui ne sont plus listés (supprimés) disparaissent.
pub fn split(mut cached: Entries, files: Vec<(PathBuf, Option<Stamp>)>) -> (Vec<(PathBuf, Stamp, FileIndex)>, Vec<PathBuf>) {
    let (mut reused, mut todo) = (Vec::new(), Vec::new());
    for (rel, stamp) in files {
        match (cached.remove(&rel), stamp) {
            (Some((old, f)), Some(now)) if old == now => reused.push((rel, now, f)),
            _ => todo.push(rel),
        }
    }
    (reused, todo)
}

/// Un `define()` tel que lu du cache : `Define::guess` est un `&'static str`, que serde ne sait
/// pas produire ; il est relu en `String` puis repris parmi les valeurs connues. Mêmes champs,
/// dans le même ordre, que [`crate::index::Define`].
#[derive(Deserialize)]
struct DefineData {
    name: String,
    literal: Option<String>,
    guess: String,
    line: usize,
}

impl<'de> Deserialize<'de> for crate::index::Define {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let d = DefineData::deserialize(d)?;
        Ok(Self { name: d.name, literal: d.literal, guess: intern(d.guess), line: d.line })
    }
}

/// Les valeurs connues sont reprises telles quelles, une valeur nouvelle est gardée une fois
/// pour toutes.
fn intern(s: String) -> &'static str {
    static KNOWN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if known.is_empty() {
        known.extend(["", "string", "int", "float", "int|float", "bool", "null", "array", "mixed"]);
    }
    if let Some(k) = known.iter().find(|k| **k == s) {
        return k;
    }
    let leaked: &'static str = Box::leak(s.into_boxed_str());
    known.push(leaked);
    leaked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Language;
    use crate::index::index_text;

    const PHP: &str = "<?php\ndefine('APP', getenv('X'));\ndefine('N', 3);\n/** Fait. */\nfunction go(int $a, $b = 2): string { return helper($a); }\nclass A extends B implements C { const K = 1; public static function make(?string $x): self { return new self(); } }\n";

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tenet-cache-{name}-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Un fichier daté d'il y a une heure (hors de la fenêtre des 2 s).
    fn old_file(path: &Path, text: &str) -> Stamp {
        std::fs::write(path, text).unwrap();
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(SystemTime::now() - std::time::Duration::from_secs(3600)).unwrap();
        Stamp::of(&std::fs::metadata(path).unwrap()).unwrap()
    }

    fn key(schema: u32) -> Key {
        Key { schema, build: "test".into() }
    }

    #[test]
    fn round_trip() {
        let d = dir("rt");
        let idx = index_text(Language::Php, PHP);
        assert!(!idx.php.classes.is_empty() && !idx.defines.is_empty() && !idx.sigs.is_empty() && !idx.types.is_empty());
        let stamp = Stamp { secs: 1_000, nanos: 5, size: PHP.len() as u64 };
        let file = file_for(&d, Path::new("/projet"));
        save(&file, &key(1), [(Path::new("a/b.php"), stamp, &idx)]).unwrap();
        let back = load(&file, &key(1)).unwrap();
        let (s, f) = &back[Path::new("a/b.php")];
        assert_eq!(*s, stamp);
        assert_eq!(format!("{f:?}"), format!("{idx:?}"));
        assert_eq!(f.defines[0].guess, idx.defines[0].guess);
        // Plusieurs blocs (décodés en parallèle).
        let paths: Vec<PathBuf> = (0..150).map(|i| PathBuf::from(format!("f{i}.php"))).collect();
        save(&file, &key(1), paths.iter().map(|p| (p.as_path(), stamp, &idx))).unwrap();
        let back = load(&file, &key(1)).unwrap();
        assert_eq!(back.len(), 150);
        assert_eq!(format!("{:?}", back[Path::new("f149.php")].1), format!("{idx:?}"));
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Un autre contenu (références d'un fichier), étiqueté : l'étiquette revient telle quelle,
    /// en décodage parallèle ou non ; un autre type de fichier (autre en-tête) est refusé.
    #[test]
    fn tagged_round_trip() {
        let d = dir("tag");
        let file = d.join("x-refs.bin");
        let stamp = Stamp { secs: 1_000, nanos: 5, size: 3 };
        let refs = vec![(String::from("a"), 1u32), (String::from("b"), 2)];
        let paths: Vec<PathBuf> = (0..100).map(|i| PathBuf::from(format!("f{i}.php"))).collect();
        save_tagged(&file, b"TESTTAG1", &key(1), 42, paths.iter().map(|p| (p.as_path(), stamp, &refs))).unwrap();
        for parallel in [false, true] {
            let (tag, back) = load_tagged::<Vec<(String, u32)>>(&file, b"TESTTAG1", &key(1), parallel).unwrap();
            assert_eq!(tag, 42);
            assert_eq!(back.len(), 100);
            assert_eq!(back[Path::new("f99.php")], (stamp, refs.clone()));
        }
        assert!(load_tagged::<Vec<(String, u32)>>(&file, MAGIC, &key(1), false).is_none());
        assert!(load_tagged::<Vec<(String, u32)>>(&file, b"TESTTAG1", &key(2), false).is_none());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn changed_file_is_reindexed_and_deleted_file_dropped() {
        let d = dir("mtime");
        let (a, b) = (d.join("a.php"), d.join("b.php"));
        let sa = old_file(&a, PHP);
        let sb = old_file(&b, "<?php function f() {}\n");
        let file = file_for(&d, &d);
        let ia = index_text(Language::Php, PHP);
        let ib = index_text(Language::Php, "<?php function f() {}\n");
        save(&file, &key(1), [(Path::new("a.php"), sa, &ia), (Path::new("b.php"), sb, &ib)]).unwrap();
        // Même contenu, date changée : réanalysé.
        let f = std::fs::File::options().write(true).open(&a).unwrap();
        f.set_modified(SystemTime::now() - std::time::Duration::from_secs(60)).unwrap();
        let now_a = Stamp::of(&std::fs::metadata(&a).unwrap());
        assert_ne!(now_a, Some(sa));
        let cached = load(&file, &key(1)).unwrap();
        assert_eq!(cached.len(), 2);
        let (reused, todo) = split(cached, vec![(PathBuf::from("a.php"), now_a), (PathBuf::from("c.php"), None)]);
        assert!(reused.is_empty());
        assert_eq!(todo, vec![PathBuf::from("a.php"), PathBuf::from("c.php")]);
        // Inchangé : repris du cache.
        let (reused, todo) = split(load(&file, &key(1)).unwrap(), vec![(PathBuf::from("b.php"), Some(sb))]);
        assert_eq!(reused.len(), 1);
        assert!(todo.is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn recent_file_is_not_trusted() {
        let d = dir("racy");
        let file = file_for(&d, &d);
        let (secs, nanos) = since_epoch(SystemTime::now());
        let stamp = Stamp { secs, nanos, size: 1 };
        save(&file, &key(1), [(Path::new("x.php"), stamp, &FileIndex::default())]).unwrap();
        assert!(load(&file, &key(1)).unwrap().is_empty());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn schema_or_build_change_discards_everything() {
        let d = dir("schema");
        let file = file_for(&d, &d);
        let stamp = Stamp { secs: 1, nanos: 0, size: 1 };
        save(&file, &key(1), [(Path::new("x.php"), stamp, &FileIndex::default())]).unwrap();
        assert_eq!(load(&file, &key(1)).unwrap().len(), 1);
        assert!(load(&file, &key(2)).is_none());
        assert!(load(&file, &Key { schema: 1, build: "autre".into() }).is_none());
        // Fichier abîmé : ignoré.
        std::fs::write(&file, b"TENETIDX\xff\xff\xff").unwrap();
        assert!(load(&file, &key(1)).is_none());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn one_file_per_project() {
        let a = file_for(Path::new("/c"), Path::new("/p/un"));
        assert_ne!(a, file_for(Path::new("/c"), Path::new("/p/deux")));
        assert_eq!(a, file_for(Path::new("/c"), Path::new("/p/un")));
        assert!(a.starts_with("/c"));
    }
}
