//! Comparaison de deux dossiers (reprise de biomerge).
//!
//! Les deux arbres sont parcourus en même temps par le parcours parallèle du crate `ignore`
//! (celui de ripgrep). L'arbre fusionné est publié aussitôt, puis les fichiers de même taille
//! sont comparés octet par octet sur un groupe de fils, avec arrêt à la première différence :
//! un hachage devrait lire les deux fichiers en entier, jamais plus rapide pour « égal ou non ».
//! En mode rapide, taille et date de modification identiques suffisent.
//!
//! Aucun lien avec l'interface : tout se teste sans fenêtre.

use std::cmp::Ordering as CmpOrdering;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use ignore::{WalkBuilder, WalkState};
use rayon::prelude::*;

const COMPARE_BUFFER_BYTES: usize = 256 * 1024;
const PROGRESS_BATCH: usize = 64;
const MAX_COMPARE_THREADS: usize = 32;
const ROTATIONAL_COMPARE_THREADS: usize = 2;

/// Dossiers jamais parcourus : dépôts, sorties de compilation, dépendances, état de tenet.
pub const SKIPPED_DIRS: &[&str] = &[".git", ".hg", ".svn", "target", "node_modules", ".tenet"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    file_id: (u64, u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Pas encore comparé.
    Pending,
    Same,
    Different,
    LeftOnly,
    RightOnly,
    /// Un fichier d'un côté, un dossier de l'autre.
    TypeMismatch,
    Error,
}

impl Status {
    pub fn is_difference(self) -> bool {
        !matches!(self, Status::Same | Status::Pending)
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub rel: PathBuf,
    pub depth: u32,
    pub parent: Option<u32>,
    /// Un après l'indice du dernier descendant.
    pub subtree_end: u32,
    pub left: Option<Meta>,
    pub right: Option<Meta>,
    pub status: Status,
}

impl Entry {
    pub fn name(&self) -> &OsStr {
        self.rel.file_name().unwrap_or(self.rel.as_os_str())
    }

    pub fn is_dir(&self) -> bool {
        [self.left, self.right].iter().flatten().any(|m| m.kind == EntryKind::Dir)
    }

    /// Le côté 0 (gauche) ou 1 (droite).
    pub fn side(&self, side: usize) -> Option<Meta> {
        if side == 0 { self.left } else { self.right }
    }
}

#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub respect_gitignore: bool,
    /// Taille et date de modification identiques : fichiers égaux, sans les lire.
    pub quick: bool,
    /// Remplace le nombre automatique de fils de comparaison.
    pub compare_threads: Option<usize>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self { respect_gitignore: true, quick: false, compare_threads: None }
    }
}

#[derive(Debug)]
pub enum ScanEvent {
    /// L'arbre fusionné ; les fichiers à lire sont encore `Pending`.
    Tree { entries: Vec<Entry>, walk_errors: Vec<String>, walk_time: Duration },
    Progress(Vec<(u32, Status)>),
    Done { total_time: Duration, bytes_compared: u64 },
    Failed(String),
}

#[derive(Debug)]
struct Walked {
    rel: PathBuf,
    meta: Meta,
}

#[cfg(unix)]
fn file_id(meta: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn file_id(_: &fs::Metadata) -> (u64, u64) {
    (0, 0)
}

fn to_meta(meta: &fs::Metadata) -> Meta {
    let file_type = meta.file_type();
    let kind = if file_type.is_symlink() {
        EntryKind::Symlink
    } else if file_type.is_dir() {
        EntryKind::Dir
    } else if file_type.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    };
    Meta { kind, size: meta.len(), modified: meta.modified().ok(), file_id: file_id(meta) }
}

/// Vide le tampon d'un fil du parcours dans le résultat commun quand le fil se termine.
struct ThreadSink<'a> {
    local: Vec<Walked>,
    errors: Vec<String>,
    shared: &'a Mutex<(Vec<Walked>, Vec<String>)>,
}

impl Drop for ThreadSink<'_> {
    fn drop(&mut self) {
        let mut shared = self.shared.lock().unwrap();
        shared.0.append(&mut self.local);
        shared.1.append(&mut self.errors);
    }
}

fn walk(root: &Path, options: &ScanOptions, cancel: &AtomicBool) -> (Vec<Walked>, Vec<String>) {
    let mut builder = WalkBuilder::new(root);
    builder
        .standard_filters(false)
        .hidden(false)
        .parents(false)
        .follow_links(false)
        .threads(std::thread::available_parallelism().map_or(4, usize::from));
    if options.respect_gitignore {
        builder.git_ignore(true).git_exclude(true).ignore(true).require_git(false);
    }
    let shared = Mutex::new((Vec::new(), Vec::new()));
    builder.build_parallel().run(|| {
        let mut sink = ThreadSink { local: Vec::with_capacity(1024), errors: Vec::new(), shared: &shared };
        Box::new(move |result| {
            if cancel.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let entry = match result {
                Ok(entry) => entry,
                Err(error) => {
                    sink.errors.push(error.to_string());
                    return WalkState::Continue;
                }
            };
            if entry.depth() == 0 {
                return WalkState::Continue;
            }
            let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
            if is_dir && entry.file_name().to_str().is_some_and(|n| SKIPPED_DIRS.contains(&n)) {
                return WalkState::Skip;
            }
            let Ok(rel) = entry.path().strip_prefix(root) else {
                return WalkState::Continue;
            };
            match entry.metadata() {
                Ok(meta) => sink.local.push(Walked { rel: rel.to_owned(), meta: to_meta(&meta) }),
                Err(error) => sink.errors.push(error.to_string()),
            }
            WalkState::Continue
        })
    });
    shared.into_inner().unwrap()
}

/// Dossiers d'abord, sans tenir compte de la casse, chaque sous-arbre restant contigu.
fn tree_order(a: (&Path, bool), b: (&Path, bool)) -> CmpOrdering {
    let mut left = a.0.components();
    let mut right = b.0.components();
    loop {
        match (left.next(), right.next()) {
            (None, None) => return CmpOrdering::Equal,
            (None, Some(_)) => return CmpOrdering::Less,
            (Some(_), None) => return CmpOrdering::Greater,
            (Some(x), Some(y)) if x == y => continue,
            (Some(x), Some(y)) => {
                let left_dir = a.1 || left.clone().next().is_some();
                let right_dir = b.1 || right.clone().next().is_some();
                return right_dir.cmp(&left_dir).then_with(|| case_folded(x).cmp(&case_folded(y))).then_with(|| x.cmp(&y));
            }
        }
    }
}

fn case_folded(component: Component<'_>) -> String {
    component.as_os_str().to_string_lossy().to_lowercase()
}

fn merge_trees(mut left: Vec<Walked>, mut right: Vec<Walked>, quick: bool) -> Vec<Entry> {
    left.par_sort_unstable_by(|a, b| a.rel.cmp(&b.rel));
    right.par_sort_unstable_by(|a, b| a.rel.cmp(&b.rel));
    let mut merged: Vec<(PathBuf, Option<Meta>, Option<Meta>)> = Vec::with_capacity(left.len().max(right.len()));
    let mut left = left.into_iter().peekable();
    let mut right = right.into_iter().peekable();
    loop {
        let order = match (left.peek(), right.peek()) {
            (Some(a), Some(b)) => a.rel.cmp(&b.rel),
            (Some(_), None) => CmpOrdering::Less,
            (None, Some(_)) => CmpOrdering::Greater,
            (None, None) => break,
        };
        match order {
            CmpOrdering::Less => {
                let a = left.next().unwrap();
                merged.push((a.rel, Some(a.meta), None));
            }
            CmpOrdering::Greater => {
                let b = right.next().unwrap();
                merged.push((b.rel, None, Some(b.meta)));
            }
            CmpOrdering::Equal => {
                let a = left.next().unwrap();
                let b = right.next().unwrap();
                merged.push((a.rel, Some(a.meta), Some(b.meta)));
            }
        }
    }
    let is_dir = |m: &Option<Meta>| m.is_some_and(|m| m.kind == EntryKind::Dir);
    merged.par_sort_unstable_by(|a, b| tree_order((&a.0, is_dir(&a.1) || is_dir(&a.2)), (&b.0, is_dir(&b.1) || is_dir(&b.2))));
    let mut entries: Vec<Entry> = merged
        .into_iter()
        .map(|(rel, left, right)| Entry {
            depth: rel.components().count() as u32,
            parent: None,
            subtree_end: 0,
            status: initial_status(&left, &right, quick),
            rel,
            left,
            right,
        })
        .collect();
    link_tree(&mut entries);
    aggregate(&mut entries);
    entries
}

/// Recalcule `parent` et `subtree_end` d'après les profondeurs d'un arbre en préordre.
fn link_tree(entries: &mut [Entry]) {
    let total = entries.len() as u32;
    let mut stack: Vec<u32> = Vec::new();
    for index in 0..total {
        let depth = entries[index as usize].depth;
        while stack.last().is_some_and(|&top| entries[top as usize].depth >= depth) {
            let top = stack.pop().unwrap();
            entries[top as usize].subtree_end = index;
        }
        entries[index as usize].parent = stack.last().copied();
        entries[index as usize].subtree_end = index + 1;
        stack.push(index);
    }
    for top in stack {
        entries[top as usize].subtree_end = total;
    }
}

fn initial_status(left: &Option<Meta>, right: &Option<Meta>, quick: bool) -> Status {
    match (left, right) {
        (None, None) => Status::Same,
        (Some(_), None) => Status::LeftOnly,
        (None, Some(_)) => Status::RightOnly,
        (Some(a), Some(b)) if a.kind != b.kind => Status::TypeMismatch,
        (Some(a), Some(b)) if a.kind == EntryKind::File && a.size != b.size => Status::Different,
        (Some(a), Some(b)) if a.kind == EntryKind::File && a.size == 0 && b.size == 0 => Status::Same,
        (Some(a), Some(b)) if quick && a.kind == EntryKind::File && a.modified.is_some() && a.modified == b.modified => Status::Same,
        (Some(a), Some(_)) if a.kind == EntryKind::Dir => Status::Same,
        _ => Status::Pending,
    }
}

/// L'état d'une entrée sur le disque, après une copie ; produit par `recheck`, appliqué par
/// `apply_updates`.
#[derive(Clone, Debug)]
pub struct EntryUpdate {
    pub index: u32,
    pub rel: PathBuf,
    pub left: Option<Meta>,
    pub right: Option<Meta>,
    pub status: Status,
}

/// Relit les entrées données (indice, chemin relatif) après une copie, pour corriger l'arbre
/// sans tout reparcourir. Lit les fichiers : à lancer dans un fil.
pub fn recheck(roots: &[PathBuf; 2], targets: &[(u32, PathBuf)], cancel: &AtomicBool) -> Vec<EntryUpdate> {
    let stat = |root: &Path, rel: &Path| match fs::symlink_metadata(root.join(rel)) {
        Ok(meta) => Ok(Some(to_meta(&meta))),
        Err(error) if error.kind() == io::ErrorKind::NotFound || error.kind() == io::ErrorKind::NotADirectory => Ok(None),
        Err(error) => Err(error),
    };
    targets
        .par_iter()
        .map_init(
            || (vec![0u8; COMPARE_BUFFER_BYTES], vec![0u8; COMPARE_BUFFER_BYTES]),
            |buffers, (index, rel)| {
                let mut update = EntryUpdate { index: *index, rel: rel.clone(), left: None, right: None, status: Status::Error };
                let (Ok(left), Ok(right)) = (stat(&roots[0], rel), stat(&roots[1], rel)) else {
                    return update;
                };
                update.left = left;
                update.right = right;
                update.status = initial_status(&left, &right, false);
                if update.status == Status::Pending {
                    let entry = Entry { rel: rel.clone(), depth: 0, parent: None, subtree_end: 0, left, right, status: Status::Pending };
                    let (status, _) = compare_pending(&entry, &roots[0], &roots[1], buffers, cancel);
                    if !cancel.load(Ordering::Relaxed) {
                        update.status = status;
                    }
                }
                update
            },
        )
        .collect()
}

/// Applique le résultat de `recheck` et recalcule l'état des dossiers. Aucune lecture disque.
///
/// Les entrées disparues des deux côtés sont retirées avec leur sous-arbre ; leurs anciens
/// indices sont renvoyés dans l'ordre croissant (les indices gardés ailleurs sont alors périmés).
/// Une mise à jour dont le chemin ne correspond plus à son indice (arbre relu entre-temps) est
/// ignorée.
pub fn apply_updates(entries: &mut Vec<Entry>, updates: &[EntryUpdate]) -> Vec<u32> {
    for update in updates {
        if let Some(entry) = entries.get_mut(update.index as usize)
            && entry.rel == update.rel
        {
            entry.left = update.left;
            entry.right = update.right;
            entry.status = update.status;
        }
    }
    let mut gone = vec![false; entries.len()];
    let mut removed = Vec::new();
    for index in 0..entries.len() {
        let entry = &entries[index];
        gone[index] = (entry.left.is_none() && entry.right.is_none()) || entry.parent.is_some_and(|parent| gone[parent as usize]);
        if gone[index] {
            removed.push(index as u32);
        }
    }
    if !removed.is_empty() {
        let mut gone = gone.into_iter();
        entries.retain(|_| !gone.next().unwrap());
        link_tree(entries);
    }
    aggregate(entries);
    removed
}

/// Recalcule l'état des dossiers présents des deux côtés d'après leur contenu. Les parents
/// précèdent toujours leurs enfants.
pub fn aggregate(entries: &mut [Entry]) {
    #[derive(Clone, Copy, Default)]
    struct Summary {
        pending: bool,
        different: bool,
    }
    let mut summaries = vec![Summary::default(); entries.len()];
    for index in (0..entries.len()).rev() {
        let both_sides_dir = entries[index].left.zip(entries[index].right).is_some_and(|(a, b)| a.kind == EntryKind::Dir && b.kind == EntryKind::Dir);
        if both_sides_dir {
            let summary = summaries[index];
            entries[index].status = if summary.different {
                Status::Different
            } else if summary.pending {
                Status::Pending
            } else {
                Status::Same
            };
        }
        if let Some(parent) = entries[index].parent {
            let status = entries[index].status;
            let summary = &mut summaries[parent as usize];
            summary.pending |= status == Status::Pending;
            summary.different |= status.is_difference();
        }
    }
}

fn read_full(file: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Compare deux fichiers, arrêt à la première différence. Renvoie le verdict et les octets lus.
fn files_equal(left: &Path, right: &Path, buffers: &mut (Vec<u8>, Vec<u8>), cancel: &AtomicBool) -> io::Result<(bool, u64)> {
    let mut left = File::open(left)?;
    let mut right = File::open(right)?;
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok((false, total));
        }
        let a = read_full(&mut left, &mut buffers.0)?;
        let b = read_full(&mut right, &mut buffers.1)?;
        total += (a + b) as u64;
        if buffers.0[..a] != buffers.1[..b] {
            return Ok((false, total));
        }
        if a < buffers.0.len() {
            return Ok((true, total));
        }
    }
}

fn compare_pending(entry: &Entry, left_root: &Path, right_root: &Path, buffers: &mut (Vec<u8>, Vec<u8>), cancel: &AtomicBool) -> (Status, u64) {
    let left = left_root.join(&entry.rel);
    let right = right_root.join(&entry.rel);
    let (Some(left_meta), Some(right_meta)) = (entry.left, entry.right) else {
        return (Status::Error, 0);
    };
    match left_meta.kind {
        EntryKind::File => {
            // Deux liens durs du même inode sont forcément égaux.
            if cfg!(unix) && left_meta.file_id == right_meta.file_id {
                return (Status::Same, 0);
            }
            match files_equal(&left, &right, buffers, cancel) {
                Ok((true, bytes)) => (Status::Same, bytes),
                Ok((false, bytes)) => (Status::Different, bytes),
                Err(_) => (Status::Error, 0),
            }
        }
        EntryKind::Symlink => match (fs::read_link(&left), fs::read_link(&right)) {
            (Ok(a), Ok(b)) if a == b => (Status::Same, 0),
            (Ok(_), Ok(_)) => (Status::Different, 0),
            _ => (Status::Error, 0),
        },
        EntryKind::Other | EntryKind::Dir => (Status::Same, 0),
    }
}

/// Vrai pour un disque à plateaux, où les lectures parallèles n'ajoutent que des déplacements.
#[cfg(target_os = "linux")]
fn is_rotational(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let dev = meta.dev();
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    let device = format!("/sys/dev/block/{major}:{minor}");
    [format!("{device}/queue/rotational"), format!("{device}/../queue/rotational")]
        .iter()
        .find_map(|file| fs::read_to_string(file).ok())
        .is_some_and(|value| value.trim() == "1")
}

#[cfg(not(target_os = "linux"))]
fn is_rotational(_: &Path) -> bool {
    false
}

fn compare_threads(left: &Path, right: &Path) -> usize {
    if is_rotational(left) || is_rotational(right) {
        ROTATIONAL_COMPARE_THREADS
    } else {
        std::thread::available_parallelism().map_or(8, |n| usize::from(n) * 2).min(MAX_COMPARE_THREADS)
    }
}

/// Une comparaison complète, les événements envoyés au fil de l'eau. Bloque jusqu'à la fin ou
/// l'annulation : à lancer dans un fil. `notify` est appelé après chaque envoi (pour demander
/// une image à l'interface).
pub fn scan(left_root: PathBuf, right_root: PathBuf, options: ScanOptions, cancel: Arc<AtomicBool>, events: Sender<ScanEvent>, notify: impl Fn() + Sync) {
    let started = Instant::now();
    for root in [&left_root, &right_root] {
        if !root.is_dir() {
            let _ = events.send(ScanEvent::Failed(root.display().to_string()));
            notify();
            return;
        }
    }
    let ((left, mut left_errors), (right, right_errors)) = rayon::join(|| walk(&left_root, &options, &cancel), || walk(&right_root, &options, &cancel));
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    left_errors.extend(right_errors);
    let entries = merge_trees(left, right, options.quick);
    let walk_time = started.elapsed();
    let pending: Vec<(u32, Entry)> = entries.iter().enumerate().filter(|(_, e)| e.status == Status::Pending).map(|(index, e)| (index as u32, e.clone())).collect();
    let _ = events.send(ScanEvent::Tree { entries, walk_errors: left_errors, walk_time });
    notify();

    let threads = options.compare_threads.unwrap_or_else(|| compare_threads(&left_root, &right_root));
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).thread_name(|i| format!("tenet-dircmp-{i}")).build();
    let run = || {
        pending
            .par_chunks(PROGRESS_BATCH)
            .map_init(
                || (vec![0u8; COMPARE_BUFFER_BYTES], vec![0u8; COMPARE_BUFFER_BYTES]),
                |buffers, chunk| {
                    if cancel.load(Ordering::Relaxed) {
                        return 0;
                    }
                    let mut bytes = 0;
                    let mut batch = Vec::with_capacity(chunk.len());
                    for (index, entry) in chunk {
                        let (status, read) = compare_pending(entry, &left_root, &right_root, buffers, &cancel);
                        bytes += read;
                        batch.push((*index, status));
                    }
                    if !cancel.load(Ordering::Relaxed) {
                        let _ = events.send(ScanEvent::Progress(batch));
                        notify();
                    }
                    bytes
                },
            )
            .sum::<u64>()
    };
    let bytes_compared = match pool {
        Ok(pool) => pool.install(run),
        Err(_) => run(),
    };
    if !cancel.load(Ordering::Relaxed) {
        let _ = events.send(ScanEvent::Done { total_time: started.elapsed(), bytes_compared });
        notify();
    }
}

// ------------------------------------------------------------------ copie d'un côté à l'autre

/// Un élément à copier : un dossier à créer, ou un fichier (ou un lien) à écrire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyItem {
    pub index: u32,
    pub rel: PathBuf,
    pub kind: EntryKind,
    /// La cible existe déjà et sera remplacée.
    pub overwrite: bool,
}

/// Ce qu'il faut copier depuis le côté `from` (0 : gauche, 1 : droite) pour les entrées
/// choisies et tout ce qu'elles contiennent : seulement ce qui diffère, dans l'ordre de l'arbre
/// (les dossiers avant leur contenu). Les conflits de type (fichier contre dossier) sont laissés
/// de côté, comme les fichiers spéciaux.
pub fn plan_copy(entries: &[Entry], selected: &[u32], from: usize) -> Vec<CopyItem> {
    let mut taken = vec![false; entries.len()];
    for &index in selected {
        let Some(entry) = entries.get(index as usize) else { continue };
        for i in index as usize..(entry.subtree_end as usize).min(entries.len()) {
            taken[i] = true;
        }
    }
    let to = 1 - from;
    entries
        .iter()
        .enumerate()
        .filter(|(i, _)| taken[*i])
        .filter_map(|(i, e)| {
            let source = e.side(from)?;
            let target = e.side(to);
            if matches!(e.status, Status::Same) || source.kind == EntryKind::Other {
                return None;
            }
            if target.is_some_and(|t| t.kind != source.kind) {
                return None;
            }
            if source.kind == EntryKind::Dir && target.is_some() {
                return None;
            }
            Some(CopyItem { index: i as u32, rel: e.rel.clone(), kind: source.kind, overwrite: target.is_some() })
        })
        .collect()
}

/// Le résultat d'une copie.
#[derive(Clone, Debug, Default)]
pub struct CopyOutcome {
    pub copied: usize,
    pub bytes: u64,
    pub errors: Vec<String>,
    pub cancelled: bool,
}

/// Copie les éléments de `roots[from]` vers l'autre racine. Les fichiers gardent leur date de
/// modification (une comparaison rapide les retrouve égaux). À lancer dans un fil.
pub fn copy_items(roots: &[PathBuf; 2], from: usize, items: &[CopyItem], cancel: &AtomicBool) -> CopyOutcome {
    let (src_root, dst_root) = (&roots[from], &roots[1 - from]);
    let mut outcome = CopyOutcome::default();
    for item in items {
        if cancel.load(Ordering::Relaxed) {
            outcome.cancelled = true;
            break;
        }
        let (src, dst) = (src_root.join(&item.rel), dst_root.join(&item.rel));
        match copy_one(&src, &dst, item.kind) {
            Ok(bytes) => {
                outcome.copied += 1;
                outcome.bytes += bytes;
            }
            Err(error) => outcome.errors.push(format!("{} : {error}", item.rel.display())),
        }
    }
    outcome
}

fn copy_one(src: &Path, dst: &Path, kind: EntryKind) -> io::Result<u64> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    match kind {
        EntryKind::Dir => fs::create_dir_all(dst).map(|_| 0),
        EntryKind::File => {
            // Un lien symbolique à la place du fichier : remplacé, pas suivi.
            if fs::symlink_metadata(dst).is_ok_and(|m| m.file_type().is_symlink()) {
                fs::remove_file(dst)?;
            }
            let bytes = fs::copy(src, dst)?;
            if let Ok(modified) = fs::metadata(src).and_then(|m| m.modified()) {
                let _ = File::options().write(true).open(dst).and_then(|f| f.set_modified(modified));
            }
            Ok(bytes)
        }
        EntryKind::Symlink => {
            let target = fs::read_link(src)?;
            if fs::symlink_metadata(dst).is_ok() {
                fs::remove_file(dst)?;
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&target, dst)?;
                Ok(0)
            }
            // Windows : un lien vers un dossier n'est pas un lien vers un fichier.
            #[cfg(windows)]
            {
                if src.parent().map(|p| p.join(&target)).is_some_and(|t| t.is_dir()) {
                    std::os::windows::fs::symlink_dir(&target, dst)?;
                } else {
                    std::os::windows::fs::symlink_file(&target, dst)?;
                }
                Ok(0)
            }
            #[cfg(not(any(unix, windows)))]
            {
                let _ = target;
                Err(io::Error::new(io::ErrorKind::Unsupported, "symlink"))
            }
        }
        EntryKind::Other => Ok(0),
    }
}

/// Les entrées à relire après une copie : celles copiées et tous leurs dossiers parents.
pub fn recheck_targets(entries: &[Entry], items: &[CopyItem]) -> Vec<(u32, PathBuf)> {
    let mut seen = vec![false; entries.len()];
    for item in items {
        let mut at = Some(item.index);
        while let Some(i) = at {
            let Some(entry) = entries.get(i as usize) else { break };
            if seen[i as usize] {
                break;
            }
            seen[i as usize] = true;
            at = entry.parent;
        }
    }
    seen.iter().enumerate().filter(|(_, s)| **s).map(|(i, _)| (i as u32, entries[i].rel.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// Un dossier temporaire, effacé à la fin du test.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("tenet-dirscan-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(root: &Path, rel: &str, content: &[u8]) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn run(left: &Path, right: &Path, options: ScanOptions) -> Vec<Entry> {
        let (tx, rx) = mpsc::channel();
        scan(left.to_owned(), right.to_owned(), options, Arc::new(AtomicBool::new(false)), tx, || {});
        let mut entries = Vec::new();
        let mut done = false;
        for event in rx {
            match event {
                ScanEvent::Tree { entries: tree, .. } => entries = tree,
                ScanEvent::Progress(batch) => {
                    for (index, status) in batch {
                        entries[index as usize].status = status;
                    }
                }
                ScanEvent::Done { .. } => done = true,
                ScanEvent::Failed(message) => panic!("{message}"),
            }
        }
        assert!(done);
        aggregate(&mut entries);
        entries
    }

    fn status(entries: &[Entry], rel: &str) -> Status {
        entries.iter().find(|e| e.rel == Path::new(rel)).unwrap_or_else(|| panic!("{rel} absent")).status
    }

    fn pair() -> (TempDir, TempDir) {
        (TempDir::new(), TempDir::new())
    }

    #[test]
    fn classifies_every_kind_of_difference() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        write(l, "same.txt", b"content");
        write(r, "same.txt", b"content");
        write(l, "size.txt", b"short");
        write(r, "size.txt", b"much longer");
        write(l, "bytes.txt", b"abcd");
        write(r, "bytes.txt", b"abXd");
        write(l, "only-left/x.txt", b"x");
        write(r, "only-right.txt", b"y");
        write(l, "clash", b"file");
        write(r, "clash/inner.txt", b"dir");
        write(l, "empty.txt", b"");
        write(r, "empty.txt", b"");
        let entries = run(l, r, ScanOptions::default());
        assert_eq!(status(&entries, "same.txt"), Status::Same);
        assert_eq!(status(&entries, "empty.txt"), Status::Same);
        assert_eq!(status(&entries, "size.txt"), Status::Different);
        assert_eq!(status(&entries, "bytes.txt"), Status::Different);
        assert_eq!(status(&entries, "only-left"), Status::LeftOnly);
        assert_eq!(status(&entries, "only-left/x.txt"), Status::LeftOnly);
        assert_eq!(status(&entries, "only-right.txt"), Status::RightOnly);
        assert_eq!(status(&entries, "clash"), Status::TypeMismatch);
    }

    #[test]
    fn folder_status_summarizes_its_content() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        write(l, "clean/deep/a.txt", b"same");
        write(r, "clean/deep/a.txt", b"same");
        write(l, "dirty/deep/a.txt", b"one");
        write(r, "dirty/deep/a.txt", b"two");
        let entries = run(l, r, ScanOptions::default());
        assert_eq!(status(&entries, "clean/deep"), Status::Same);
        assert_eq!(status(&entries, "clean"), Status::Same);
        assert_eq!(status(&entries, "dirty/deep"), Status::Different);
        assert_eq!(status(&entries, "dirty"), Status::Different);
    }

    #[test]
    fn differences_beyond_the_first_buffer_are_found() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        let content = vec![7u8; COMPARE_BUFFER_BYTES * 2];
        let mut changed = content.clone();
        *changed.last_mut().unwrap() = 8;
        write(l, "tail.bin", &content);
        write(r, "tail.bin", &changed);
        write(l, "exact.bin", &content);
        write(r, "exact.bin", &content);
        let entries = run(l, r, ScanOptions::default());
        assert_eq!(status(&entries, "tail.bin"), Status::Different);
        assert_eq!(status(&entries, "exact.bin"), Status::Same);
    }

    #[test]
    fn quick_mode_trusts_size_and_date() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        write(l, "x.txt", b"abcd");
        write(r, "x.txt", b"abXd");
        let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for root in [l, r] {
            File::options().write(true).open(root.join("x.txt")).unwrap().set_modified(when).unwrap();
        }
        assert_eq!(status(&run(l, r, ScanOptions::default()), "x.txt"), Status::Different);
        let quick = ScanOptions { quick: true, ..ScanOptions::default() };
        assert_eq!(status(&run(l, r, quick), "x.txt"), Status::Same);
    }

    #[test]
    fn tree_is_preordered_with_folders_first() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        write(l, "b.txt", b"");
        write(l, "A.txt", b"");
        write(l, "z/inner.txt", b"");
        write(r, "m/inner.txt", b"");
        let entries = run(l, r, ScanOptions::default());
        let order: Vec<String> = entries.iter().map(|e| e.rel.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(order, ["m", "m/inner.txt", "z", "z/inner.txt", "A.txt", "b.txt"]);
        let z = entries.iter().position(|e| e.rel == Path::new("z")).unwrap();
        assert_eq!(entries[z].subtree_end as usize, z + 2);
        assert_eq!(entries[z + 1].parent, Some(z as u32));
        assert_eq!(entries[z + 1].depth, 2);
    }

    #[test]
    fn heavy_folders_are_skipped_but_hidden_files_are_kept() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        for d in SKIPPED_DIRS {
            write(l, &format!("{d}/x"), b"x");
            write(l, &format!("sub/{d}/x"), b"x");
        }
        write(l, ".env", b"x");
        let entries = run(l, r, ScanOptions { respect_gitignore: false, ..ScanOptions::default() });
        let names: Vec<_> = entries.iter().map(|e| e.rel.to_str().unwrap()).collect();
        assert_eq!(names, ["sub", ".env"]);
    }

    #[test]
    fn gitignore_can_be_turned_off() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        write(l, ".gitignore", b"build/\n*.log\n");
        write(l, "build/out.bin", b"x");
        write(l, "debug.log", b"x");
        write(l, "kept.txt", b"x");
        let names = |entries: &[Entry]| entries.iter().map(|e| e.rel.to_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(names(&run(l, r, ScanOptions::default())), [".gitignore", "kept.txt"]);
        let all = run(l, r, ScanOptions { respect_gitignore: false, ..ScanOptions::default() });
        assert!(all.iter().any(|e| e.rel.starts_with("build")) && all.iter().any(|e| e.rel == Path::new("debug.log")));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_compare_by_target_and_are_never_followed() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        std::os::unix::fs::symlink("target-one", l.join("same")).unwrap();
        std::os::unix::fs::symlink("target-one", r.join("same")).unwrap();
        std::os::unix::fs::symlink("target-one", l.join("diff")).unwrap();
        std::os::unix::fs::symlink("target-two", r.join("diff")).unwrap();
        let entries = run(l, r, ScanOptions::default());
        assert_eq!(status(&entries, "same"), Status::Same);
        assert_eq!(status(&entries, "diff"), Status::Different);
    }

    #[test]
    fn rechecked_entries_are_patched_and_vanished_ones_removed() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        write(l, "d/a.txt", b"one");
        write(r, "d/a.txt", b"two");
        write(l, "d/gone/x.txt", b"x");
        write(l, "z.txt", b"z");
        let roots = [l.to_owned(), r.to_owned()];
        let mut entries = run(l, r, ScanOptions::default());
        assert_eq!(status(&entries, "d"), Status::Different);

        write(r, "d/a.txt", b"one");
        fs::remove_dir_all(l.join("d/gone")).unwrap();
        fs::remove_file(l.join("z.txt")).unwrap();
        write(r, "z.txt", b"moved to the right");
        let position = |entries: &[Entry], rel: &str| entries.iter().position(|e| e.rel == Path::new(rel)).unwrap() as u32;
        let targets: Vec<(u32, PathBuf)> = ["d/a.txt", "d/gone", "z.txt"].iter().map(|rel| (position(&entries, rel), PathBuf::from(rel))).collect();
        let gone = position(&entries, "d/gone");
        let mut updates = recheck(&roots, &targets, &AtomicBool::new(false));
        updates.push(EntryUpdate { index: 0, rel: PathBuf::from("not/the/entry"), left: None, right: None, status: Status::Error });
        assert_eq!(apply_updates(&mut entries, &updates), [gone, gone + 1]);
        let order: Vec<String> = entries.iter().map(|e| e.rel.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(order, ["d", "d/a.txt", "z.txt"]);
        assert_eq!(status(&entries, "d/a.txt"), Status::Same);
        assert_eq!(status(&entries, "d"), Status::Same);
        assert_eq!(status(&entries, "z.txt"), Status::RightOnly);
        assert_eq!((entries[0].subtree_end, entries[1].parent, entries[2].parent), (2, Some(0), None));
    }

    #[test]
    fn copy_takes_only_what_differs_and_reports_overwrites() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        write(l, "same.txt", b"same");
        write(r, "same.txt", b"same");
        write(l, "changed.txt", b"left version");
        write(r, "changed.txt", b"right");
        write(l, "new/deep/file.txt", b"new");
        write(r, "right-only.txt", b"r");
        let roots = [l.to_owned(), r.to_owned()];
        let mut entries = run(l, r, ScanOptions::default());
        let all: Vec<u32> = (0..entries.len() as u32).filter(|&i| entries[i as usize].parent.is_none()).collect();
        let plan = plan_copy(&entries, &all, 0);
        let rels: Vec<(String, bool)> = plan.iter().map(|i| (i.rel.to_string_lossy().replace('\\', "/"), i.overwrite)).collect();
        let rels: Vec<(&str, bool)> = rels.iter().map(|(r, o)| (r.as_str(), *o)).collect();
        assert_eq!(rels, [("new", false), ("new/deep", false), ("new/deep/file.txt", false), ("changed.txt", true)]);

        let outcome = copy_items(&roots, 0, &plan, &AtomicBool::new(false));
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        assert_eq!(outcome.copied, 4);
        assert_eq!(fs::read(r.join("changed.txt")).unwrap(), b"left version");
        assert_eq!(fs::read(r.join("new/deep/file.txt")).unwrap(), b"new");
        // La date suit la copie : la comparaison rapide les dit égaux.
        let quick = run(l, r, ScanOptions { quick: true, ..ScanOptions::default() });
        assert_eq!(status(&quick, "changed.txt"), Status::Same);

        let targets = recheck_targets(&entries, &plan);
        let updates = recheck(&roots, &targets, &AtomicBool::new(false));
        apply_updates(&mut entries, &updates);
        assert_eq!(status(&entries, "changed.txt"), Status::Same);
        assert_eq!(status(&entries, "new"), Status::Same);
        assert_eq!(status(&entries, "new/deep/file.txt"), Status::Same);
        assert_eq!(status(&entries, "right-only.txt"), Status::RightOnly);
    }

    #[test]
    fn copy_of_a_nested_file_rechecks_its_folders() {
        let (a, b) = pair();
        let (l, r) = (a.path(), b.path());
        write(r, "only/right/x.txt", b"x");
        write(r, "only/right/y.txt", b"y");
        let roots = [l.to_owned(), r.to_owned()];
        let mut entries = run(l, r, ScanOptions::default());
        let x = entries.iter().position(|e| e.rel == Path::new("only/right/x.txt")).unwrap() as u32;
        let plan = plan_copy(&entries, &[x], 1);
        assert_eq!(plan.len(), 1);
        copy_items(&roots, 1, &plan, &AtomicBool::new(false));
        let targets = recheck_targets(&entries, &plan);
        assert_eq!(targets.len(), 3);
        apply_updates(&mut entries, &recheck(&roots, &targets, &AtomicBool::new(false)));
        assert_eq!(status(&entries, "only/right/x.txt"), Status::Same);
        assert_eq!(status(&entries, "only/right/y.txt"), Status::RightOnly);
        assert_eq!(status(&entries, "only"), Status::Different);
    }

    #[test]
    fn missing_root_is_reported() {
        let dir = TempDir::new();
        let (tx, rx) = mpsc::channel();
        scan(dir.path().join("nope"), dir.path().to_owned(), ScanOptions::default(), Arc::new(AtomicBool::new(false)), tx, || {});
        assert!(matches!(rx.recv().unwrap(), ScanEvent::Failed(_)));
    }

    #[test]
    fn cancelling_emits_no_completion() {
        let (a, b) = pair();
        write(a.path(), "x.txt", b"x");
        write(b.path(), "x.txt", b"y");
        let (tx, rx) = mpsc::channel();
        scan(a.path().to_owned(), b.path().to_owned(), ScanOptions::default(), Arc::new(AtomicBool::new(true)), tx, || {});
        assert!(!rx.iter().any(|e| matches!(e, ScanEvent::Done { .. })));
    }
}
