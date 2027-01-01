//! L'éditeur hexadécimal : un fichier de n'importe quelle taille (plusieurs Go), vu en trois
//! colonnes (décalage, octets en hexa, texte), édité en place.
//!
//! Lecture : par lectures positionnelles (`pread`) des seuls octets visibles, pas par une
//! projection en mémoire (mmap). Une projection d'un fichier tronqué par un autre programme
//! tue l'application (SIGBUS) dès qu'on touche une page disparue, et rien ne s'en protège
//! proprement en Rust ; une lecture positionnelle rend simplement moins d'octets. Une image ne
//! lit que ~2 Ko (les lignes visibles), servis par le cache de pages du système : quelques
//! microsecondes, comme une projection. Le descripteur reste ouvert : supprimé ou remplacé sur
//! le disque, le fichier se lit encore tel qu'on l'a ouvert ; tronqué, les octets disparus
//! s'affichent « ·· » et l'enregistrement est refusé (rien d'incohérent n'est écrit).
//!
//! Modifications : une table de morceaux (piece table) au-dessus du fichier, qui n'est jamais
//! copié : chaque morceau désigne une plage du fichier ou du tampon des ajouts (où vont les
//! octets tapés ou collés, sans jamais rien y effacer). Annuler et rétablir rejouent les
//! remplacements de morceaux, en sens inverse.
//!
//! Enregistrement (dans un fil, avec progression) : des remplacements seuls (même longueur,
//! chaque octet du fichier à sa place) sur un gros fichier s'écrivent en place, seulement les
//! plages modifiées ; sinon, un fichier temporaire dans le même dossier (les blocs nuls sautés :
//! un fichier creux le reste), aux droits de l'original, puis renommé par-dessus (atomique).
//!
//! Recherche (octets en hexa ou texte) dans un fil, par blocs de 4 Mo qui se chevauchent,
//! annulable, avec progression : l'interface ne gèle jamais, même sur 8 Go.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use egui::{Align2, Color32, FontId, Key, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};

use crate::filemeta;
use crate::i18n::{t, tr};
use crate::theme;

/// Les largeurs de ligne proposées (octets par ligne).
const WIDTHS: [usize; 3] = [8, 16, 32];
/// Bloc lu par la recherche.
const SEARCH_CHUNK: usize = 4 << 20;
/// Bloc copié par l'enregistrement.
const SAVE_CHUNK: usize = 1 << 20;
/// À partir de cette taille, des remplacements seuls s'enregistrent en place.
const IN_PLACE_MIN: u64 = 16 << 20;
/// Le plus grand presse-papiers produit par « Copier ».
const MAX_COPY: u64 = 16 << 20;
/// Le nombre d'étapes d'annulation gardées.
const MAX_UNDO: usize = 10_000;

// ------------------------------------------------------------------ lectures positionnelles

/// Lit à `off` dans `buf` jusqu'à le remplir ou atteindre la fin du fichier ; rend le nombre
/// d'octets lus (moins que demandé : fichier plus court, ou erreur de lecture).
fn pread(f: &File, buf: &mut [u8], off: u64) -> usize {
    let mut done = 0;
    while done < buf.len() {
        #[cfg(unix)]
        let r = std::os::unix::fs::FileExt::read_at(f, &mut buf[done..], off + done as u64);
        #[cfg(windows)]
        let r = std::os::windows::fs::FileExt::seek_read(f, &mut buf[done..], off + done as u64);
        match r {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    done
}

fn pwrite(f: &File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        #[cfg(unix)]
        let r = std::os::unix::fs::FileExt::write_at(f, buf, off);
        #[cfg(windows)]
        let r = std::os::windows::fs::FileExt::seek_write(f, buf, off);
        match r {
            Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = &buf[n..];
                off += n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ table de morceaux

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Src {
    File,
    Add,
}

/// Une plage du fichier ou du tampon des ajouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    src: Src,
    off: u64,
    len: u64,
}

/// Classe d'un octet lu : tel que dans le fichier…
const FROM_FILE: u8 = 0;
/// … modifié (tapé, collé)…
const ADDED: u8 = 1;
/// … ou disparu (le fichier a rétréci sur le disque) : lu comme 0.
const MISSING: u8 = 2;

fn total(pieces: &[Piece]) -> u64 {
    pieces.iter().map(|p| p.len).sum()
}

/// Le contenu édité : des morceaux bout à bout, et le tampon des ajouts (partagé avec les fils
/// de recherche et d'enregistrement : copié seulement si on l'étend pendant qu'ils le lisent).
#[derive(Clone)]
struct Table {
    pieces: Vec<Piece>,
    /// Position logique du début de chaque morceau.
    starts: Vec<u64>,
    add: Arc<Vec<u8>>,
    len: u64,
}

impl Table {
    fn new(file_len: u64) -> Self {
        let pieces = if file_len > 0 { vec![Piece { src: Src::File, off: 0, len: file_len }] } else { Vec::new() };
        let mut t = Self { pieces, starts: Vec::new(), add: Arc::new(Vec::new()), len: 0 };
        t.reindex(0);
        t
    }

    fn reindex(&mut self, from: usize) {
        self.starts.truncate(from);
        let mut s = if from == 0 { 0 } else { self.starts[from - 1] + self.pieces[from - 1].len };
        for p in &self.pieces[from..] {
            self.starts.push(s);
            s += p.len;
        }
        self.len = s;
    }

    /// Le morceau qui contient `pos` (< len).
    fn locate(&self, pos: u64) -> usize {
        self.starts.partition_point(|&s| s <= pos) - 1
    }

    /// Coupe le morceau qui contient `pos` ; rend l'indice du premier morceau qui commence à
    /// `pos` (le nombre de morceaux si `pos` est la fin).
    fn split(&mut self, pos: u64) -> usize {
        if pos >= self.len {
            return self.pieces.len();
        }
        let i = self.locate(pos);
        let inner = pos - self.starts[i];
        if inner == 0 {
            return i;
        }
        let p = self.pieces[i];
        self.pieces[i].len = inner;
        self.pieces.insert(i + 1, Piece { src: p.src, off: p.off + inner, len: p.len - inner });
        self.starts.insert(i + 1, pos);
        i + 1
    }

    /// Remplace les `del` octets à `pos` par les morceaux `ins` ; rend les morceaux retirés
    /// (de quoi défaire). Les morceaux voisins contigus fusionnent : taper octet après octet
    /// n'en ajoute pas un par octet.
    fn splice(&mut self, pos: u64, del: u64, ins: &[Piece]) -> Vec<Piece> {
        let pos = pos.min(self.len);
        let del = del.min(self.len - pos);
        let a = self.split(pos);
        let b = self.split(pos + del);
        let ins: Vec<Piece> = ins.iter().copied().filter(|p| p.len > 0).collect();
        let n = ins.len();
        let removed: Vec<Piece> = self.pieces.splice(a..b, ins).collect();
        let start = a.saturating_sub(1);
        let mut end = (a + n + 1).min(self.pieces.len());
        let mut j = start + 1;
        while j < end {
            let (p, q) = (self.pieces[j - 1], self.pieces[j]);
            if p.src == q.src && p.off + p.len == q.off {
                self.pieces[j - 1].len += q.len;
                self.pieces.remove(j);
                end -= 1;
            } else {
                j += 1;
            }
        }
        self.reindex(start);
        removed
    }

    /// Ajoute des octets au tampon des ajouts ; rend leur morceau.
    fn push(&mut self, bytes: &[u8]) -> Piece {
        let add = Arc::make_mut(&mut self.add);
        let off = add.len() as u64;
        add.extend_from_slice(bytes);
        Piece { src: Src::Add, off, len: bytes.len() as u64 }
    }

    /// Lit à partir de `pos` dans `buf` ; `class` (s'il est donné, aussi long que `buf`) reçoit
    /// la classe de chaque octet. Rend le nombre d'octets lus (borné par la fin).
    fn read(&self, file: Option<&File>, pos: u64, buf: &mut [u8], mut class: Option<&mut [u8]>) -> usize {
        if pos >= self.len || buf.is_empty() {
            return 0;
        }
        let n = (buf.len() as u64).min(self.len - pos) as usize;
        let mut i = self.locate(pos);
        let mut done = 0;
        while done < n {
            let p = self.pieces[i];
            let inner = pos + done as u64 - self.starts[i];
            let take = ((p.len - inner).min((n - done) as u64)) as usize;
            let dst = &mut buf[done..done + take];
            let (got, cls) = match p.src {
                Src::Add => {
                    let s = (p.off + inner) as usize;
                    dst.copy_from_slice(&self.add[s..s + take]);
                    (take, ADDED)
                }
                Src::File => (file.map_or(0, |f| pread(f, dst, p.off + inner)), FROM_FILE),
            };
            dst[got..].fill(0);
            if let Some(c) = class.as_deref_mut() {
                c[done..done + got].fill(cls);
                c[done + got..done + take].fill(MISSING);
            }
            done += take;
            i += 1;
        }
        n
    }

    /// Chaque octet du fichier est-il encore à sa place (des remplacements seulement) ?
    fn in_place(&self, file_len: u64) -> bool {
        self.len == file_len && self.pieces.iter().zip(&self.starts).all(|(p, &s)| p.src == Src::Add || p.off == s)
    }
}

// ------------------------------------------------------------------ historique

/// Un remplacement de morceaux, à rejouer dans un sens ou dans l'autre.
struct Op {
    pos: u64,
    removed: Vec<Piece>,
    inserted: Vec<Piece>,
}

/// Une étape d'annulation, avec la sélection (ancre, curseur) d'avant et d'après.
struct Step {
    id: u64,
    ops: Vec<Op>,
    before: (u64, u64),
    after: (u64, u64),
}

/// La table et son historique.
struct Buffer {
    table: Table,
    undo: Vec<Step>,
    redo: Vec<Step>,
    next_id: u64,
    /// L'étape au sommet de la pile lors du dernier enregistrement.
    clean: Option<u64>,
    /// La prochaine modification rejoint l'étape précédente (frappe continue).
    group: bool,
    /// Change à chaque modification du contenu (cache des lignes affichées).
    generation: u64,
}

impl Buffer {
    fn new(file_len: u64) -> Self {
        Self { table: Table::new(file_len), undo: Vec::new(), redo: Vec::new(), next_id: 1, clean: None, group: false, generation: 0 }
    }

    fn len(&self) -> u64 {
        self.table.len
    }

    fn dirty(&self) -> bool {
        self.undo.last().map(|s| s.id) != self.clean
    }

    /// Remplace `del` octets à `pos` par `bytes`.
    fn apply(&mut self, pos: u64, del: u64, bytes: &[u8], before: (u64, u64)) {
        let pos = pos.min(self.table.len);
        let ins = if bytes.is_empty() { Vec::new() } else { vec![self.table.push(bytes)] };
        let removed = self.table.splice(pos, del, &ins);
        let op = Op { pos, removed, inserted: ins };
        self.redo.clear();
        self.generation += 1;
        match self.undo.last_mut() {
            Some(last) if self.group => last.ops.push(op),
            _ => {
                let id = self.next_id;
                self.next_id += 1;
                self.undo.push(Step { id, ops: vec![op], before, after: before });
                if self.undo.len() > MAX_UNDO {
                    self.undo.remove(0);
                }
            }
        }
    }

    /// Le second chiffre d'un octet qu'on vient de taper : l'octet, le dernier du tampon des
    /// ajouts et désigné par lui seul, est corrigé sur place, dans la même étape d'annulation
    /// (un morceau de moins par octet tapé). Faux si ce n'est pas le cas.
    fn patch_last(&mut self, pos: u64, value: u8) -> bool {
        if !self.group || pos >= self.table.len {
            return false;
        }
        let i = self.table.locate(pos);
        let p = self.table.pieces[i];
        let off = p.off + (pos - self.table.starts[i]);
        if p.src != Src::Add || off + 1 != self.table.add.len() as u64 {
            return false;
        }
        Arc::make_mut(&mut self.table.add)[off as usize] = value;
        self.redo.clear();
        self.generation += 1;
        true
    }

    /// La sélection après la dernière modification.
    fn set_after(&mut self, after: (u64, u64)) {
        if let Some(s) = self.undo.last_mut() {
            s.after = after;
        }
    }

    fn undo(&mut self) -> Option<(u64, u64)> {
        let s = self.undo.pop()?;
        for op in s.ops.iter().rev() {
            self.table.splice(op.pos, total(&op.inserted), &op.removed);
        }
        let before = s.before;
        self.redo.push(s);
        self.group = false;
        self.generation += 1;
        Some(before)
    }

    fn redo(&mut self) -> Option<(u64, u64)> {
        let s = self.redo.pop()?;
        for op in &s.ops {
            self.table.splice(op.pos, total(&op.removed), &op.inserted);
        }
        let after = s.after;
        self.undo.push(s);
        self.group = false;
        self.generation += 1;
        Some(after)
    }
}

// ------------------------------------------------------------------ recherche

/// Cherche `pat` (longueur `plen`) parmi les positions [from, to) de `table`, par blocs de
/// `chunk` qui se chevauchent de `plen - 1` octets : vers l'avant, la première occurrence ; vers
/// l'arrière, la dernière. `scanned` compte les octets parcourus ; `cancel` arrête.
#[allow(clippy::too_many_arguments)]
fn find_in(table: &Table, file: Option<&File>, ac: &aho_corasick::AhoCorasick, plen: usize, from: u64, to: u64, forward: bool, chunk: usize, cancel: &AtomicBool, scanned: &AtomicU64) -> Option<u64> {
    let to = to.min(table.len);
    if plen == 0 || from >= to {
        return None;
    }
    let mut buf = vec![0u8; chunk + plen - 1];
    // Le bloc [s, e) : les occurrences qui y commencent, lues jusqu'à e + plen - 1.
    let mut scan = |s: u64, e: u64| -> Option<u64> {
        let want = ((e - s) as usize + plen - 1).min((table.len - s) as usize);
        let n = table.read(file, s, &mut buf[..want], None);
        scanned.fetch_add(e - s, Ordering::Relaxed);
        let hay = &buf[..n];
        let limit = (e - s) as usize;
        if forward {
            ac.find(hay).filter(|m| m.start() < limit).map(|m| s + m.start() as u64)
        } else {
            ac.find_overlapping_iter(hay).filter(|m| m.start() < limit).last().map(|m| s + m.start() as u64)
        }
    };
    if forward {
        let mut s = from;
        while s < to {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let e = (s + chunk as u64).min(to);
            if let Some(p) = scan(s, e) {
                return Some(p);
            }
            s = e;
        }
    } else {
        let mut e = to;
        while e > from {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let s = e.saturating_sub(chunk as u64).max(from);
            if let Some(p) = scan(s, e) {
                return Some(p);
            }
            e = s;
        }
    }
    None
}

/// Une recherche en cours dans un fil.
struct Search {
    cancel: Arc<AtomicBool>,
    scanned: Arc<AtomicU64>,
    total: u64,
    /// (position, après avoir fait le tour), ou rien.
    result: Arc<Mutex<Option<Option<(u64, bool)>>>>,
    plen: u64,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

// ------------------------------------------------------------------ enregistrement

/// Écrit le contenu de `table` dans `path`. En place (seulement les plages modifiées) si
/// chaque octet du fichier est à sa place, que le fichier est celui qu'on a ouvert et pèse au
/// moins `in_place_min` ; sinon un fichier temporaire du même dossier, renommé par-dessus.
/// Rend vrai si l'écriture s'est faite en place.
fn save_to(path: &Path, file: Option<&File>, table: &Table, file_len: u64, in_place_min: u64, progress: &AtomicU64) -> Result<bool, String> {
    // Un lien symbolique : c'est sa cible qu'on remplace, pas le lien.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(f) = file
        && file_len >= in_place_min
        && table.in_place(file_len)
        && same_file(f, &target, file_len)
    {
        let out = std::fs::OpenOptions::new().write(true).open(&target).map_err(|e| e.to_string())?;
        for (p, &s) in table.pieces.iter().zip(&table.starts) {
            if p.src == Src::Add {
                let a = p.off as usize;
                pwrite(&out, &table.add[a..a + p.len as usize], s).map_err(|e| e.to_string())?;
                progress.fetch_add(p.len, Ordering::Relaxed);
            }
        }
        out.sync_data().map_err(|e| e.to_string())?;
        return Ok(true);
    }
    let dir = target.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = target.file_name().map_or_else(|| "fichier".into(), |n| n.to_string_lossy().into_owned());
    let nanos = std::time::SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let tmp = dir.join(format!(".{name}.tenet-{}-{nanos}.tmp", std::process::id()));
    let result = (|| -> Result<(), String> {
        let out = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; SAVE_CHUNK];
        let mut class = vec![0u8; SAVE_CHUNK];
        let mut pos = 0u64;
        while pos < table.len {
            let n = table.read(file, pos, &mut buf, Some(&mut class));
            if class[..n].contains(&MISSING) {
                return Err(t("Le fichier a rétréci sur le disque : enregistrement annulé").to_string());
            }
            // Les blocs nuls ne s'écrivent pas : un fichier creux le reste (set_len les crée).
            if buf[..n].iter().any(|&b| b != 0) {
                pwrite(&out, &buf[..n], pos).map_err(|e| e.to_string())?;
            }
            pos += n as u64;
            progress.fetch_add(n as u64, Ordering::Relaxed);
        }
        out.set_len(table.len).map_err(|e| e.to_string())?;
        if let Ok(m) = std::fs::metadata(&target) {
            let _ = std::fs::set_permissions(&tmp, m.permissions());
        }
        out.sync_all().map_err(|e| e.to_string())?;
        drop(out);
        std::fs::rename(&tmp, &target).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|_| false)
}

/// `f` est-il encore le fichier à `path`, de la même longueur ?
fn same_file(f: &File, path: &Path, len: u64) -> bool {
    let (Ok(a), Ok(b)) = (f.metadata(), std::fs::metadata(path)) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if a.dev() != b.dev() || a.ino() != b.ino() {
            return false;
        }
    }
    a.len() == len && b.len() == len
}

/// Un enregistrement en cours dans un fil.
struct Saving {
    progress: Arc<AtomicU64>,
    total: u64,
    handle: std::thread::JoinHandle<Result<bool, String>>,
}

// ------------------------------------------------------------------ saisies

/// Un décalage tapé : « 0x1F00 », « 1F00h », « $1F00 », « 4096 », « ff » (lettres : hexa),
/// relatif au curseur avec « + » ou « - », ou « 50% » du fichier. Borné à la longueur.
fn parse_offset(s: &str, cursor: u64, len: u64) -> Option<u64> {
    let s: String = s.trim().chars().filter(|c| !matches!(c, '_' | ' ')).collect();
    let (sign, body) = match s.strip_prefix('+') {
        Some(r) => (1i8, r),
        None => match s.strip_prefix('-') {
            Some(r) => (-1, r),
            None => (0, s.as_str()),
        },
    };
    if body.is_empty() {
        return None;
    }
    let v = if let Some(p) = body.strip_suffix('%') {
        let p: f64 = p.replace(',', ".").parse().ok()?;
        if !p.is_finite() || p < 0.0 {
            return None;
        }
        ((len as f64) * p.min(100.0) / 100.0) as u64
    } else if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")).or_else(|| body.strip_prefix('$')) {
        u64::from_str_radix(h, 16).ok()?
    } else if let Some(h) = body.strip_suffix('h').or_else(|| body.strip_suffix('H')) {
        u64::from_str_radix(h, 16).ok()?
    } else if body.bytes().all(|b| b.is_ascii_digit()) {
        body.parse().ok()?
    } else {
        u64::from_str_radix(body, 16).ok()?
    };
    let v = match sign {
        1 => cursor.saturating_add(v),
        -1 => cursor.saturating_sub(v),
        _ => v,
    };
    Some(v.min(len))
}

/// Des octets écrits en hexa : « DE AD be ef », « 0xde,0xad », « \xde\xad », « deadbeef ».
fn parse_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.replace("0x", " ").replace("0X", " ").replace("\\x", " ");
    let digits: Vec<u8> = s.bytes().filter(|b| !(b.is_ascii_whitespace() || matches!(b, b',' | b';' | b':' | b'-'))).collect();
    if digits.is_empty() || digits.len() % 2 == 1 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let val = |b: u8| (b as char).to_digit(16).unwrap_or(0) as u8;
    Some(digits.chunks(2).map(|p| val(p[0]) << 4 | val(p[1])).collect())
}

fn hex_string(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{b:02X}"));
    }
    s
}

// ------------------------------------------------------------------ l'onglet

#[derive(Clone, Copy, PartialEq, Eq)]
enum Col {
    Hex,
    Text,
}

/// La barre de recherche.
struct FindBar {
    query: String,
    /// Motif en hexa (sinon du texte UTF-8).
    hex: bool,
    /// Texte : majuscules et minuscules confondues (ASCII).
    nocase: bool,
    focus: bool,
    status: Option<(String, bool)>,
}

/// La barre « aller à ».
struct GotoBar {
    text: String,
    focus: bool,
    error: bool,
}

/// Les lignes affichées à l'image précédente : relues seulement si la fenêtre ou le contenu
/// changent.
#[derive(Default)]
struct Cache {
    start: u64,
    generation: u64,
    data: Vec<u8>,
    class: Vec<u8>,
    valid: bool,
}

/// Les caractères déjà mis en page (en blanc, teintés au dessin) : chiffres hexa des octets et
/// des décalages, caractères de la colonne texte. Au plus ~100 mises en page, une fois.
/// Les chiffres hexa.
const HEX: &[u8; 16] = b"0123456789ABCDEF";

struct Glyphs {
    /// Une mise en page du cache d'egui, refaite à chaque image : une autre valeur, et les
    /// polices ont été reconstruites (autre police, autre échelle) : tout est à refaire.
    probe: Option<Arc<egui::Galley>>,
    /// Un caractère ASCII par valeur ; 256 : « · » (octet disparu).
    chr: Vec<Option<Arc<egui::Galley>>>,
}

impl Glyphs {
    fn get(&mut self, ui: &Ui, font: &FontId, i: usize) -> Arc<egui::Galley> {
        self.chr[i]
            .get_or_insert_with(|| {
                let c = if i == 256 { '·' } else { i as u8 as char };
                ui.fonts_mut(|f| f.layout_no_wrap(c.to_string(), font.clone(), Color32::WHITE))
            })
            .clone()
    }
}

thread_local! {
    /// Partagées par tous les onglets hexa (l'interface n'a qu'un fil).
    static GLYPHS: std::cell::RefCell<Glyphs> = std::cell::RefCell::new(Glyphs::default());
}

impl Default for Glyphs {
    fn default() -> Self {
        Self { probe: None, chr: vec![None; 257] }
    }
}

/// La géométrie des colonnes, pour les clics.
#[derive(Clone, Copy)]
struct Geom {
    rows: Rect,
    hex_x: f32,
    txt_x: f32,
    cw: f32,
    row_h: f32,
}

impl Geom {
    /// Le x du premier chiffre de l'octet `i` d'une ligne : un espace entre octets, deux tous
    /// les 8.
    fn hex_at(&self, i: usize) -> f32 {
        self.hex_x + (i * 3 + i / 8) as f32 * self.cw
    }
    fn txt_at(&self, i: usize) -> f32 {
        self.txt_x + i as f32 * self.cw
    }
}

pub struct HexTab {
    pub path: PathBuf,
    file: Option<File>,
    /// Longueur du fichier ouvert (celle que désignent les morceaux du fichier).
    file_len: u64,
    /// (taille, date) sur le disque, vérifiées au plus une fois par seconde.
    disk: (u64, i64),
    checked: Instant,
    /// Le fichier a changé sur le disque alors qu'on le modifiait ; ou il a disparu.
    changed: bool,
    gone: bool,
    error: Option<String>,
    kind: &'static str,
    buf: Buffer,
    cursor: u64,
    anchor: u64,
    /// Le chiffre de poids faible de l'octet sous le curseur est le prochain à taper.
    nibble: bool,
    col: Col,
    insert: bool,
    width: usize,
    /// La première ligne affichée (fractionnaire : défilement doux).
    top: f64,
    reveal: bool,
    find: Option<FindBar>,
    goto: Option<GotoBar>,
    search: Option<Search>,
    save: Option<Saving>,
    message: Option<(String, bool)>,
    inspector: bool,
    big_endian: bool,
    cache: Cache,
    geom: Option<Geom>,
    /// Glisser : l'octet d'où part la sélection.
    drag: Option<u64>,
    /// Glisser l'ascenseur : décalage du pointeur dans le pouce.
    thumb_grab: Option<f32>,
    /// Pour réveiller l'interface à la fin d'un travail de fond.
    ctx: Option<egui::Context>,
    /// Demandes à l'application.
    pub open_as_text: bool,
    pub close_when_saved: bool,
}

fn stat(path: &Path) -> Option<(u64, i64)> {
    std::fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i64)))
}

/// La couleur d'un octet selon sa classe : nul, imprimable, blanc ou contrôle, haut, 0xFF.
fn byte_color(b: u8) -> Color32 {
    let p = theme::palette();
    match b {
        0x00 => theme::FAINT,
        0xFF => theme::rgb(p.builtin),
        0x21..=0x7E => theme::rgb(p.text),
        0x20 | 0x09 | 0x0A | 0x0D => theme::rgb(p.string),
        0x01..=0x1F | 0x7F => theme::rgb(p.keyword),
        _ => theme::rgb(p.number),
    }
}

impl HexTab {
    pub fn open(path: PathBuf) -> Self {
        let (file, error) = match File::open(&path) {
            Ok(f) => (Some(f), None),
            Err(e) => (None, Some(tr!("Fichier illisible : {}", e))),
        };
        let file_len = file.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len());
        let mut head = vec![0u8; 512];
        let n = file.as_ref().map_or(0, |f| pread(f, &mut head, 0));
        let kind = crate::mediaview::describe(&head[..n]);
        Self {
            disk: stat(&path).unwrap_or((file_len, 0)),
            path,
            file,
            file_len,
            checked: Instant::now(),
            changed: false,
            gone: false,
            error,
            kind,
            buf: Buffer::new(file_len),
            cursor: 0,
            anchor: 0,
            nibble: false,
            col: Col::Hex,
            insert: false,
            width: 16,
            top: 0.0,
            reveal: false,
            find: None,
            goto: None,
            search: None,
            save: None,
            message: None,
            inspector: true,
            big_endian: false,
            cache: Cache::default(),
            geom: None,
            drag: None,
            thumb_grab: None,
            ctx: None,
            open_as_text: false,
            close_when_saved: false,
        }
    }

    pub fn title(&self) -> String {
        self.path.file_name().map_or_else(|| self.path.display().to_string(), |n| n.to_string_lossy().into_owned())
    }

    pub fn dirty(&self) -> bool {
        self.buf.dirty()
    }

    pub fn len(&self) -> u64 {
        self.buf.len()
    }


    /// Une recherche ou un enregistrement tourne.
    pub fn busy(&self) -> bool {
        self.save.is_some() || self.search.is_some()
    }

    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    pub fn set_cursor(&mut self, at: u64) {
        self.cursor = at.min(self.len());
        self.anchor = self.cursor;
        self.nibble = false;
        self.reveal = true;
    }

    fn sel(&self) -> (u64, u64) {
        (self.anchor.min(self.cursor), self.anchor.max(self.cursor))
    }

    fn has_sel(&self) -> bool {
        self.anchor != self.cursor
    }

    /// Les octets à partir de `pos` (au plus `n`).
    fn bytes(&self, pos: u64, n: usize) -> Vec<u8> {
        let mut v = vec![0u8; n];
        let got = self.buf.table.read(self.file.as_ref(), pos, &mut v, None);
        v.truncate(got);
        v
    }

    /// Le fichier est relu depuis le disque (après un enregistrement, ou à la demande).
    fn reload(&mut self) {
        self.file = File::open(&self.path).ok();
        self.file_len = self.file.as_ref().and_then(|f| f.metadata().ok()).map_or(0, |m| m.len());
        let generation = self.buf.generation + 1;
        self.buf = Buffer::new(self.file_len);
        self.buf.generation = generation;
        self.disk = stat(&self.path).unwrap_or((self.file_len, 0));
        self.changed = false;
        self.gone = self.file.is_none();
        self.error = None;
        self.cache.valid = false;
        self.search = None;
        self.cursor = self.cursor.min(self.len());
        self.anchor = self.anchor.min(self.len());
        self.nibble = false;
    }

    /// Le fichier a-t-il changé sur le disque (au plus une fois par seconde) ? Non modifié :
    /// relu ; modifié : signalé, l'utilisateur choisit.
    fn recheck(&mut self) {
        if self.checked.elapsed() < Duration::from_secs(1) || self.save.is_some() {
            return;
        }
        self.checked = Instant::now();
        match stat(&self.path) {
            None => self.gone = true,
            Some(now) if now != self.disk => {
                self.gone = false;
                if self.dirty() {
                    self.changed = true;
                    self.cache.valid = false;
                } else {
                    self.reload();
                }
            }
            Some(_) => self.gone = false,
        }
    }

    // -------------------------------------------------------------- modifications

    fn edit(&mut self, pos: u64, del: u64, bytes: &[u8]) {
        let before = (self.anchor, self.cursor);
        self.buf.apply(pos, del, bytes, before);
        self.message = None;
    }

    fn commit_cursor(&mut self, cursor: u64) {
        self.cursor = cursor.min(self.len());
        self.anchor = self.cursor;
        self.buf.set_after((self.anchor, self.cursor));
        self.reveal = true;
    }

    fn type_nibble(&mut self, d: u8) {
        if self.has_sel() {
            let (lo, hi) = self.sel();
            if self.insert {
                self.edit(lo, hi - lo, &[]);
                self.buf.group = true;
            }
            self.cursor = lo;
            self.anchor = lo;
            self.nibble = false;
        }
        let c = self.cursor;
        let len = self.len();
        if !self.nibble {
            if self.insert || c >= len {
                self.edit(c, 0, &[d << 4]);
            } else {
                let old = self.bytes(c, 1).first().copied().unwrap_or(0);
                self.edit(c, 1, &[d << 4 | (old & 0x0F)]);
            }
            self.nibble = true;
            self.anchor = c;
            self.cursor = c;
            self.buf.set_after((c, c));
            self.reveal = true;
        } else {
            let old = self.bytes(c, 1).first().copied().unwrap_or(0);
            let v = (old & 0xF0) | d;
            if !self.buf.patch_last(c, v) {
                self.edit(c, 1, &[v]);
            }
            self.nibble = false;
            self.commit_cursor(c + 1);
        }
        self.buf.group = true;
    }

    fn type_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let (lo, hi) = self.sel();
        let pos = lo;
        let del = if self.has_sel() {
            hi - lo
        } else if self.insert {
            0
        } else {
            (bytes.len() as u64).min(self.len() - pos)
        };
        self.edit(pos, del, bytes);
        self.nibble = false;
        self.commit_cursor(pos + bytes.len() as u64);
        self.buf.group = true;
    }

    fn delete(&mut self, backward: bool) {
        self.buf.group = false;
        self.nibble = false;
        if self.has_sel() {
            let (lo, hi) = self.sel();
            self.edit(lo, hi - lo, &[]);
            self.commit_cursor(lo);
        } else if backward {
            if self.cursor > 0 {
                let c = self.cursor - 1;
                self.edit(c, 1, &[]);
                self.commit_cursor(c);
            }
        } else if self.cursor < self.len() {
            let c = self.cursor;
            self.edit(c, 1, &[]);
            self.commit_cursor(c);
        }
        self.buf.group = false;
    }

    fn paste(&mut self, text: &str) {
        let bytes = match (self.col, parse_hex(text)) {
            (Col::Hex, Some(b)) => b,
            _ => text.as_bytes().to_vec(),
        };
        if bytes.is_empty() {
            return;
        }
        self.buf.group = false;
        self.type_bytes(&bytes);
        self.buf.group = false;
    }

    /// Le texte à copier : la sélection (ou l'octet sous le curseur), en hexa ou en texte.
    fn copy_text(&mut self, hex: bool) -> Option<String> {
        let (lo, hi) = if self.has_sel() { self.sel() } else { (self.cursor, (self.cursor + 1).min(self.len())) };
        if hi <= lo {
            return None;
        }
        if hi - lo > MAX_COPY {
            self.message = Some((tr!("Sélection trop grande pour le presse-papiers ({} au plus)", filemeta::size(MAX_COPY)), true));
            return None;
        }
        let b = self.bytes(lo, (hi - lo) as usize);
        Some(if hex { hex_string(&b) } else { String::from_utf8_lossy(&b).into_owned() })
    }

    pub fn undo(&mut self) {
        if self.save.is_some() {
            return;
        }
        if let Some((a, c)) = self.buf.undo() {
            self.anchor = a.min(self.len());
            self.cursor = c.min(self.len());
            self.nibble = false;
            self.reveal = true;
        }
    }

    pub fn redo(&mut self) {
        if self.save.is_some() {
            return;
        }
        if let Some((a, c)) = self.buf.redo() {
            self.anchor = a.min(self.len());
            self.cursor = c.min(self.len());
            self.nibble = false;
            self.reveal = true;
        }
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.len();
        self.nibble = false;
        self.buf.group = false;
    }

    /// Copier, couper, coller (menus de l'application).
    pub fn copy(&mut self, ctx: &egui::Context, cut: bool) {
        if let Some(s) = self.copy_text(self.col == Col::Hex) {
            ctx.copy_text(s);
            if cut && self.save.is_none() {
                self.delete(false);
            }
        }
    }

    pub fn paste_text(&mut self, text: &str) {
        if self.save.is_none() {
            self.paste(text);
        }
    }

    // -------------------------------------------------------------- recherche, aller à

    pub fn open_find(&mut self) {
        let hex = self.col == Col::Hex;
        let f = self.find.get_or_insert_with(|| FindBar { query: String::new(), hex, nocase: false, focus: true, status: None });
        f.focus = true;
        self.goto = None;
    }

    pub fn open_goto(&mut self) {
        self.goto = Some(GotoBar { text: String::new(), focus: true, error: false });
        self.find = None;
    }

    /// Lance la recherche suivante (ou précédente) dans un fil.
    pub fn find_next(&mut self, forward: bool) {
        let Some(f) = &mut self.find else {
            self.open_find();
            return;
        };
        let pat = if f.hex { parse_hex(&f.query) } else { Some(f.query.as_bytes().to_vec()).filter(|p| !p.is_empty()) };
        let Some(pat) = pat else {
            f.status = (!f.query.trim().is_empty()).then(|| (t("Motif hexa invalide").to_string(), true));
            return;
        };
        let Ok(ac) = aho_corasick::AhoCorasick::builder().ascii_case_insensitive(!f.hex && f.nocase).build([&pat]) else { return };
        f.status = None;
        let len = self.len();
        let (lo, hi) = self.sel();
        // Vers l'avant : après le début de la sélection (l'occurrence trouvée) ; vers
        // l'arrière : avant elle.
        let at = if forward { if lo < hi { lo + 1 } else { self.cursor } } else { lo };
        let search = Search { cancel: Arc::new(AtomicBool::new(false)), scanned: Arc::new(AtomicU64::new(0)), total: len.max(1), result: Arc::new(Mutex::new(None)), plen: pat.len() as u64 };
        let (cancel, scanned, result) = (search.cancel.clone(), search.scanned.clone(), search.result.clone());
        let table = self.buf.table.clone();
        let file = self.file.as_ref().and_then(|f| f.try_clone().ok());
        let ctx = self.ctx.clone();
        let plen = pat.len();
        std::thread::spawn(move || {
            let f = file.as_ref();
            let go = |from, to| find_in(&table, f, &ac, plen, from, to, forward, SEARCH_CHUNK, &cancel, &scanned);
            let r = if forward { go(at, len).map(|p| (p, false)).or_else(|| go(0, at).map(|p| (p, true))) } else { go(0, at).map(|p| (p, false)).or_else(|| go(at, len).map(|p| (p, true))) };
            if !cancel.load(Ordering::Relaxed) {
                *result.lock().unwrap() = Some(r);
            }
            if let Some(c) = ctx {
                c.request_repaint();
            }
        });
        self.search = Some(search);
    }

    fn poll_jobs(&mut self) {
        let found = self.search.as_ref().and_then(|s| s.result.lock().unwrap().take().map(|r| (r, s.plen)));
        if let Some((r, plen)) = found {
            self.search = None;
            match r {
                Some((p, wrapped)) => {
                    let len = self.len();
                    self.anchor = p.min(len);
                    self.cursor = (p + plen).min(len);
                    self.nibble = false;
                    self.buf.group = false;
                    // Le début de l'occurrence en vue.
                    self.center_on(p);
                    let at = format!("0x{p:X}");
                    let msg = if wrapped { tr!("Trouvé à {} (après avoir fait le tour)", at) } else { tr!("Trouvé à {}", at) };
                    if let Some(f) = &mut self.find {
                        f.status = Some((msg, false));
                    }
                }
                None => {
                    if let Some(f) = &mut self.find {
                        f.status = Some((t("Introuvable").to_string(), true));
                    }
                }
            }
        }
        if self.save.as_ref().is_some_and(|s| s.handle.is_finished())
            && let Some(s) = self.save.take()
        {
            let r = s.handle.join().unwrap_or_else(|_| Err("panique".into()));
            self.finish_save(r);
        }
    }

    fn finish_save(&mut self, r: Result<bool, String>) {
        match r {
            Ok(_) => {
                self.reload();
                self.message = Some((tr!("Enregistré : {}", self.title()), false));
            }
            Err(e) => {
                self.close_when_saved = false;
                self.message = Some((tr!("Échec de l'enregistrement de {} : {}", self.path.display(), e), true));
            }
        }
    }

    // -------------------------------------------------------------- enregistrement

    /// Enregistre dans un fil (rien à faire si rien n'a changé, ou si c'est déjà en cours).
    pub fn save(&mut self) {
        if self.save.is_some() || !self.dirty() {
            return;
        }
        let table = self.buf.table.clone();
        let file = self.file.as_ref().and_then(|f| f.try_clone().ok());
        let (path, file_len) = (self.path.clone(), self.file_len);
        let progress = Arc::new(AtomicU64::new(0));
        let p = progress.clone();
        let ctx = self.ctx.clone();
        let total = if table.in_place(file_len) && file_len >= IN_PLACE_MIN { table.pieces.iter().filter(|p| p.src == Src::Add).map(|p| p.len).sum() } else { table.len };
        let handle = std::thread::spawn(move || {
            let r = save_to(&path, file.as_ref(), &table, file_len, IN_PLACE_MIN, &p);
            if let Some(c) = ctx {
                c.request_repaint();
            }
            r
        });
        self.buf.group = false;
        self.save = Some(Saving { progress, total: total.max(1), handle });
    }

    /// En quittant : l'enregistrement en cours fini, ou fait maintenant.
    pub fn save_on_exit(&mut self) {
        if let Some(s) = self.save.take() {
            let r = s.handle.join().unwrap_or_else(|_| Err("panique".into()));
            self.finish_save(r);
        }
        if self.dirty() {
            let r = save_to(&self.path, self.file.as_ref(), &self.buf.table, self.file_len, IN_PLACE_MIN, &AtomicU64::new(0));
            self.finish_save(r);
        }
    }

    /// Fermer : un onglet modifié s'enregistre d'abord (en fond) ; vrai s'il peut se fermer
    /// tout de suite.
    pub fn close(&mut self) -> bool {
        if !self.dirty() && self.save.is_none() {
            return true;
        }
        self.save();
        self.close_when_saved = true;
        false
    }

    /// La fermeture demandée peut se faire (enregistré).
    pub fn closable(&self) -> bool {
        self.close_when_saved && self.save.is_none() && !self.dirty()
    }

    // -------------------------------------------------------------- vue

    fn total_rows(&self) -> u64 {
        self.len() / self.width as u64 + 1
    }

    fn center_on(&mut self, pos: u64) {
        let vis = self.geom.map_or(20.0, |g| (g.rows.height() / g.row_h) as f64);
        self.top = (pos / self.width as u64) as f64 - (vis / 2.0).floor();
        self.reveal = false;
        self.clamp_top(vis);
    }

    fn clamp_top(&mut self, vis: f64) {
        let max = (self.total_rows() as f64 - vis.floor()).max(0.0);
        self.top = self.top.clamp(0.0, max);
    }

    fn set_width(&mut self, w: usize) {
        let first = self.top.floor() as u64 * self.width as u64;
        self.width = w;
        self.top = (first / w as u64) as f64;
        self.cache.valid = false;
        self.reveal = true;
    }

    /// L'octet (et la colonne) sous le pointeur.
    fn hit(&self, p: egui::Pos2) -> Option<(Col, u64, bool)> {
        let g = self.geom?;
        let w = self.width;
        let row = (self.top + ((p.y - g.rows.min.y) / g.row_h) as f64).floor().max(0.0) as u64;
        let row = row.min(self.total_rows().saturating_sub(1));
        let (col, i, low) = if p.x >= g.txt_x - g.cw {
            (Col::Text, (((p.x - g.txt_x) / g.cw).floor().max(0.0) as usize).min(w - 1), false)
        } else {
            let mut i = 0;
            while i + 1 < w && g.hex_at(i + 1) - g.cw * 0.5 <= p.x {
                i += 1;
            }
            (Col::Hex, i, p.x >= g.hex_at(i) + g.cw)
        };
        Some((col, (row * w as u64 + i as u64).min(self.len()), low))
    }

    /// Les touches (le clavier est à l'éditeur hexa).
    fn keys(&mut self, ui: &Ui, vis: u64) {
        let events = ui.input(|i| i.events.clone());
        let w = self.width as u64;
        for ev in events {
            if self.save.is_some() {
                break;
            }
            match ev {
                egui::Event::Text(s) => {
                    match self.col {
                        Col::Hex => {
                            for c in s.chars() {
                                if let Some(d) = c.to_digit(16) {
                                    self.type_nibble(d as u8);
                                }
                            }
                        }
                        Col::Text => self.type_bytes(s.as_bytes()),
                    }
                }
                egui::Event::Copy => {
                    if let Some(s) = self.copy_text(self.col == Col::Hex) {
                        ui.ctx().copy_text(s);
                    }
                }
                egui::Event::Cut => {
                    if let Some(s) = self.copy_text(self.col == Col::Hex) {
                        ui.ctx().copy_text(s);
                        self.delete(false);
                    }
                }
                egui::Event::Paste(s) => self.paste(&s),
                egui::Event::Key { key, pressed: true, modifiers: m, .. } => {
                    let len = self.len();
                    let c = self.cursor;
                    let target = match key {
                        Key::ArrowLeft if m.command => Some(c.saturating_sub(8)),
                        Key::ArrowRight if m.command => Some((c + 8).min(len)),
                        Key::ArrowLeft => Some(if self.has_sel() && !m.shift { self.sel().0 } else { c.saturating_sub(1) }),
                        Key::ArrowRight => Some(if self.has_sel() && !m.shift { self.sel().1 } else { (c + 1).min(len) }),
                        Key::ArrowUp => Some(if c >= w { c - w } else { c }),
                        Key::ArrowDown => Some(if c + w <= len { c + w } else { c }),
                        Key::PageUp => {
                            self.top = (self.top - vis as f64).max(0.0);
                            Some(c.saturating_sub(vis * w))
                        }
                        Key::PageDown => {
                            self.top += vis as f64;
                            Some(c.saturating_add(vis * w).min(len))
                        }
                        Key::Home if m.command => Some(0),
                        Key::End if m.command => Some(len),
                        Key::Home => Some(c - c % w),
                        Key::End => Some((c - c % w + w - 1).min(len)),
                        _ => None,
                    };
                    if let Some(to) = target {
                        self.cursor = to.min(len);
                        if !m.shift {
                            self.anchor = self.cursor;
                        }
                        self.nibble = false;
                        self.buf.group = false;
                        self.reveal = true;
                        continue;
                    }
                    match key {
                        Key::Tab => {
                            self.col = if self.col == Col::Hex { Col::Text } else { Col::Hex };
                            self.nibble = false;
                            self.buf.group = false;
                        }
                        Key::Insert if !m.any() => {
                            self.insert = !self.insert;
                            self.nibble = false;
                            self.buf.group = false;
                        }
                        Key::Backspace => self.delete(true),
                        Key::Delete => self.delete(false),
                        Key::Z if m.command && m.shift => self.redo(),
                        Key::Z if m.command => self.undo(),
                        Key::Y if m.command => self.redo(),
                        Key::A if m.command => self.select_all(),
                        Key::Escape => {
                            self.anchor = self.cursor;
                            self.nibble = false;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui, code_size: f32, keyboard: bool) {
        if self.ctx.is_none() {
            self.ctx = Some(ui.ctx().clone());
        }
        self.poll_jobs();
        self.recheck();
        if self.busy() {
            ui.ctx().request_repaint_after(Duration::from_millis(60));
        }
        let id = egui::Id::unique(("hexview", &self.path));
        let full = ui.available_rect_before_wrap();
        ui.painter().rect_filled(full, 0.0, theme::EDITOR_BG);
        let bar_h = 30.0;
        let mut body = Rect::from_min_max(full.min, pos2(full.max.x, full.max.y - bar_h));
        let bar = Rect::from_min_max(pos2(full.min.x, body.max.y), full.max);
        // ---- bandeaux du haut : fichier changé sur le disque, recherche, aller à
        if self.changed || self.gone || self.error.is_some() {
            let r = Rect::from_min_size(body.min, vec2(body.width(), 32.0));
            body.min.y = r.max.y;
            self.banner(ui, r);
        }
        if self.find.is_some() || self.goto.is_some() {
            let r = Rect::from_min_size(body.min, vec2(body.width(), 36.0));
            body.min.y = r.max.y;
            if self.find.is_some() {
                self.find_bar(ui, r);
            } else {
                self.goto_bar(ui, r);
            }
        }
        // ---- géométrie
        let font = FontId::monospace(code_size);
        let probe = ui.fonts_mut(|f| f.layout_no_wrap("0".into(), font.clone(), Color32::WHITE));
        let mut glyphs = GLYPHS.with_borrow_mut(std::mem::take);
        if !glyphs.probe.as_ref().is_some_and(|p| Arc::ptr_eq(p, &probe)) {
            glyphs = Glyphs { probe: Some(probe), ..Glyphs::default() };
        }
        let (cw, glyph_h) = ui.fonts_mut(|f| (f.glyph_width(&font, '0'), f.row_height(&font)));
        let row_h = (glyph_h + 4.0).round();
        let w = self.width;
        let len = self.len();
        let digits = (format!("{:X}", len).len()).max(8);
        let pad = 12.0;
        let hex_x = body.min.x + pad + (digits as f32 + 2.0) * cw;
        let hex_w = ((w * 3 + (w - 1) / 8) as f32 - 1.0) * cw;
        let txt_x = hex_x + hex_w + 3.0 * cw;
        let txt_end = txt_x + w as f32 * cw;
        let insp_w = 250.0;
        let scroll_w = 10.0;
        let show_insp = self.inspector && body.max.x - txt_end - scroll_w - 2.0 * pad >= insp_w;
        let header = Rect::from_min_size(body.min, vec2(body.width(), row_h + 4.0));
        let rows = Rect::from_min_max(pos2(body.min.x, header.max.y), pos2(body.max.x - scroll_w - if show_insp { insp_w } else { 0.0 }, body.max.y));
        let geom = Geom { rows, hex_x, txt_x, cw, row_h };
        self.geom = Some(geom);
        let vis_f = (rows.height() / row_h).max(1.0) as f64;
        let vis = vis_f.floor().max(1.0) as u64;
        // ---- souris
        let resp = ui.interact(rows, id, Sense::click_and_drag());
        if resp.hovered() {
            let dy = ui.input(|i| i.smooth_scroll_delta.y);
            if dy != 0.0 {
                self.top -= (dy / row_h) as f64;
                self.reveal = false;
            }
        }
        if resp.is_pointer_button_down_on() || resp.clicked() {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let pointer = ui.input(|i| i.pointer.interact_pos());
        let shift = ui.input(|i| i.modifiers.shift);
        let pressed = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed());
        if pressed && let Some((col, at, low)) = pointer.and_then(|p| self.hit(p)) {
            if shift {
                self.cursor = at;
                self.drag = Some(self.anchor);
            } else {
                self.anchor = at;
                self.cursor = at;
                self.drag = Some(at);
            }
            self.col = col;
            self.nibble = col == Col::Hex && low && at < len && !shift;
            self.buf.group = false;
        }
        if resp.dragged()
            && let Some(origin) = self.drag
            && let Some((_, at, _)) = pointer.and_then(|p| self.hit(p))
            && at != origin
        {
            if at > origin {
                self.anchor = origin;
                self.cursor = (at + 1).min(len);
            } else {
                self.anchor = (origin + 1).min(len);
                self.cursor = at;
            }
            self.nibble = false;
            // Au bord : la vue suit.
            if let Some(p) = pointer {
                if p.y < rows.min.y + row_h {
                    self.top -= 0.5;
                } else if p.y > rows.max.y - row_h {
                    self.top += 0.5;
                }
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.drag = None;
        }
        resp.context_menu(|ui| self.context_menu(ui));
        // ---- clavier : l'éditeur hexa l'a s'il a le focus, ou si personne ne l'a.
        let bar_focus = ui.memory(|m| m.focused().is_some_and(|f| f != id));
        // Personne n'a le clavier : il revient à l'éditeur hexa (Tab et les flèches restent à lui).
        if keyboard && ui.memory(|m| m.focused().is_none()) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        if keyboard && !bar_focus {
            ui.memory_mut(|m| m.set_focus_lock_filter(id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false }));
            self.keys(ui, vis);
        }
        // ---- défilement
        if self.reveal {
            self.reveal = false;
            let row = (self.cursor / w as u64) as f64;
            if row < self.top {
                self.top = row;
            } else if row + 1.0 > self.top + vis_f {
                self.top = row + 1.0 - vis_f.floor();
            }
        }
        self.clamp_top(vis_f);
        let track = Rect::from_min_max(pos2(rows.max.x, rows.min.y), pos2(rows.max.x + scroll_w, rows.max.y));
        self.scrollbar(ui, track, vis_f, id);
        // ---- lecture des lignes visibles
        let first = self.top.floor() as u64;
        let frac = (self.top - first as f64) as f32;
        let nrows = vis + 2;
        let start = first * w as u64;
        let want = (nrows as usize) * w;
        if !self.cache.valid || self.cache.start != start || self.cache.generation != self.buf.generation || self.cache.data.len() != want {
            self.cache.data.resize(want, 0);
            self.cache.class.resize(want, 0);
            let n = self.buf.table.read(self.file.as_ref(), start, &mut self.cache.data, Some(&mut self.cache.class));
            self.cache.data.truncate(n);
            self.cache.class.truncate(n);
            self.cache.start = start;
            self.cache.generation = self.buf.generation;
            self.cache.valid = true;
            // Toujours `want` octets (la fin, au-delà du fichier, n'est pas affichée).
            self.cache.data.resize(want, 0);
            self.cache.class.resize(want, FROM_FILE);
        }
        // ---- dessin
        let painter = ui.painter_at(Rect::from_min_max(body.min, pos2(track.min.x, body.max.y)));
        let active = ui.memory(|m| m.has_focus(id) || m.focused().is_none()) && keyboard;
        // En-tête : le rang de chaque octet dans la ligne.
        let small = font.clone();
        let hy = header.center().y;
        painter.text(pos2(body.min.x + pad, hy), Align2::LEFT_CENTER, t("Décalage"), small.clone(), theme::FAINT);
        let cur_col = (self.cursor % w as u64) as usize;
        for i in 0..w {
            let c = if i == cur_col { theme::MUTED } else { theme::FAINT };
            painter.text(pos2(geom.hex_at(i), hy), Align2::LEFT_CENTER, format!("{i:02X}"), small.clone(), c);
        }
        painter.text(pos2(txt_x, hy), Align2::LEFT_CENTER, t("Texte"), small.clone(), theme::FAINT);
        painter.hline(body.x_range(), header.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        let (lo, hi) = self.sel();
        let total_rows = self.total_rows();
        let sel_bg = theme::selection();
        let sel_dim = theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.18);
        let mod_bg = theme::mix(theme::EDITOR_BG, theme::ORANGE, 0.22);
        let painter = ui.painter_at(Rect::from_min_max(pos2(body.min.x, rows.min.y), rows.max));
        for r in 0..nrows {
            let row = first + r;
            if row >= total_rows {
                break;
            }
            let y = rows.min.y + (r as f32 - frac) * row_h;
            let row_start = row * w as u64;
            let a = (r as usize) * w;
            let n = (len.saturating_sub(row_start) as usize).min(w);
            let data = &self.cache.data[a..a + n];
            let class = &self.cache.class[a..a + n];
            let ty = y + (row_h - glyph_h) / 2.0;
            let cell = |x: f32, chars: f32| Rect::from_min_max(pos2(x, y + 1.0), pos2(x + chars * cw, y + row_h - 1.0));
            // Fonds : modifiés, sélection.
            for (i, &c) in class.iter().enumerate() {
                if c == ADDED {
                    painter.rect_filled(cell(geom.hex_at(i) - cw * 0.5, 3.0), 0.0, mod_bg);
                    painter.rect_filled(cell(geom.txt_at(i), 1.0), 0.0, mod_bg);
                }
            }
            let (s0, s1) = (lo.max(row_start), hi.min(row_start + w as u64));
            if s0 < s1 {
                let (i0, i1) = ((s0 - row_start) as usize, (s1 - row_start) as usize);
                let (hc, tc) = if self.col == Col::Hex { (sel_bg, sel_dim) } else { (sel_dim, sel_bg) };
                let hr = Rect::from_min_max(pos2(geom.hex_at(i0) - cw * 0.5, y), pos2(geom.hex_at(i1 - 1) + cw * 2.5, y + row_h));
                painter.rect_filled(hr, 3.0, hc);
                painter.rect_filled(Rect::from_min_max(pos2(geom.txt_at(i0), y), pos2(geom.txt_at(i1), y + row_h)), 3.0, tc);
            }
            // Décalage de la ligne.
            let cur_row = self.cursor / w as u64 == row;
            let oc = if cur_row { theme::MUTED } else { theme::LINE_NUMBER };
            for (k, d) in format!("{row_start:0digits$X}").bytes().enumerate() {
                painter.galley_with_override_text_color(pos2(body.min.x + pad + k as f32 * cw, ty), glyphs.get(ui, &font, d as usize), oc);
            }
            // Octets et texte : des caractères mis en page une fois pour toutes, seulement posés
            // et teintés : aucune mise en page par image, même quand
            // toutes les lignes changent (insertion, page suivante).
            for (i, (&b, &c)) in data.iter().zip(class).enumerate() {
                let col = match c {
                    MISSING => theme::FAINT,
                    ADDED => theme::ORANGE,
                    _ => byte_color(b),
                };
                let x = geom.hex_at(i);
                let (h, l) = if c == MISSING { (256, 256) } else { (HEX[(b >> 4) as usize] as usize, HEX[(b & 15) as usize] as usize) };
                painter.galley_with_override_text_color(pos2(x, ty), glyphs.get(ui, &font, h), col);
                painter.galley_with_override_text_color(pos2(x + cw, ty), glyphs.get(ui, &font, l), col);
                let ch = if c != MISSING && (0x21..0x7f).contains(&b) { b } else if c != MISSING && b == b' ' { continue } else { b'.' };
                let g = glyphs.get(ui, &font, ch as usize);
                painter.galley_with_override_text_color(pos2(geom.txt_at(i), ty), g, col);
            }
            // Curseur.
            if cur_row {
                let i = cur_col;
                let (hr, tr_) = (cell(geom.hex_at(i) - 1.0, 2.0).expand2(vec2(1.0, 0.0)), cell(geom.txt_at(i), 1.0));
                let caret = theme::CARET;
                let (on, off) = if self.col == Col::Hex { (hr, tr_) } else { (tr_, hr) };
                if self.insert {
                    painter.vline(on.min.x - 1.0, on.y_range(), Stroke::new(2.0, if active { caret } else { theme::MUTED }));
                    painter.vline(off.min.x - 1.0, off.y_range(), Stroke::new(1.0, theme::FAINT));
                } else {
                    painter.rect_stroke(on, 2.0, Stroke::new(1.5, if active { caret } else { theme::MUTED }), egui::StrokeKind::Outside);
                    painter.rect_stroke(off, 2.0, Stroke::new(1.0, theme::FAINT), egui::StrokeKind::Outside);
                }
                if self.col == Col::Hex && self.nibble {
                    let x = geom.hex_at(i) + cw;
                    painter.hline(x..=x + cw, on.max.y - 1.0, Stroke::new(2.0, caret));
                }
            }
        }
        GLYPHS.with_borrow_mut(|g| *g = glyphs);
        // Séparateurs de colonnes.
        let sep = Stroke::new(1.0, theme::SEPARATOR);
        painter.vline(hex_x - cw, rows.y_range(), sep);
        painter.vline(txt_x - 1.5 * cw, rows.y_range(), sep);
        if show_insp {
            let r = Rect::from_min_max(pos2(track.max.x, body.min.y), body.max);
            self.inspector_panel(ui, r, code_size);
        }
        self.status_bar(ui, bar);
    }

    fn scrollbar(&mut self, ui: &Ui, track: Rect, vis: f64, id: egui::Id) {
        let total = self.total_rows() as f64;
        let max = (total - vis.floor()).max(0.0);
        let painter = ui.painter();
        painter.rect_filled(track, 0.0, theme::SOLID);
        if max <= 0.0 {
            return;
        }
        let th = (track.height() as f64 * (vis / total)).max(24.0).min(track.height() as f64) as f32;
        let span = track.height() - th;
        let ty = track.min.y + span * (self.top / max) as f32;
        let thumb = Rect::from_min_max(pos2(track.min.x + 2.0, ty), pos2(track.max.x - 2.0, ty + th));
        let resp = ui.interact(track, id.with("scroll"), Sense::click_and_drag());
        if let Some(p) = resp.interact_pointer_pos() {
            if resp.drag_started() || resp.clicked() || self.thumb_grab.is_none() && resp.is_pointer_button_down_on() {
                // Sur le pouce : on le saisit où il est ; ailleurs, il vient sous le pointeur.
                self.thumb_grab = Some(if thumb.contains(p) { p.y - thumb.min.y } else { th / 2.0 });
            }
            if let Some(g) = self.thumb_grab
                && span > 0.0
            {
                let f = ((p.y - g - track.min.y) / span).clamp(0.0, 1.0) as f64;
                self.top = f * max;
                self.reveal = false;
            }
        }
        if !resp.is_pointer_button_down_on() {
            self.thumb_grab = None;
        }
        let hot = resp.hovered() || self.thumb_grab.is_some();
        painter.rect_filled(thumb, 3.0, if hot { theme::BORDER_STRONG } else { theme::RAISE_2 });
    }

    fn banner(&mut self, ui: &mut Ui, r: Rect) {
        ui.painter().rect_filled(r, 0.0, theme::mix(theme::SOLID, theme::WARNING, 0.15));
        let text = if let Some(e) = &self.error {
            e.clone()
        } else if self.gone {
            t("Le fichier a été supprimé du disque.").to_string()
        } else {
            t("Le fichier a changé sur le disque.").to_string()
        };
        ui.painter().text(pos2(r.min.x + 12.0, r.center().y), Align2::LEFT_CENTER, text, FontId::proportional(12.5), theme::TEXT);
        if self.changed && !self.gone {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(8.0, 3.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
            if child.button(RichText::new(t("Recharger (perdre les modifications)")).size(12.0)).clicked() {
                self.reload();
            }
        }
    }

    fn find_bar(&mut self, ui: &mut Ui, r: Rect) {
        ui.painter().rect_filled(r, 0.0, theme::SOLID);
        ui.painter().hline(r.x_range(), r.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        let progress = self.search.as_ref().map(|s| (s.scanned.load(Ordering::Relaxed) * 100 / s.total).min(100));
        let Some(f) = &mut self.find else { return };
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let ui = &mut child;
        let hint = if f.hex { t("Octets en hexa : DE AD BE EF") } else { t("Texte à chercher") };
        let edit = ui.add(egui::TextEdit::singleline(&mut f.query).hint_text(hint).desired_width(300.0).font(FontId::monospace(13.0)).margin(vec2(6.0, 3.0)));
        if std::mem::take(&mut f.focus) {
            edit.request_focus();
        }
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let back = ui.input(|i| i.modifiers.shift);
        let escape = edit.has_focus() && ui.input(|i| i.key_pressed(Key::Escape)) || edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape));
        if ui.selectable_label(f.hex, t("Hexa")).clicked() {
            f.hex = true;
        }
        if ui.selectable_label(!f.hex, t("Texte")).clicked() {
            f.hex = false;
        }
        let mut go = None;
        if !f.hex && ui.selectable_label(!f.nocase, "Aa").on_hover_text(t("Respecter la casse")).clicked() {
            f.nocase = !f.nocase;
        }
        if ui.button("↑").on_hover_text(t("Occurrence précédente")).clicked() {
            go = Some(false);
        }
        if ui.button("↓").on_hover_text(t("Occurrence suivante")).clicked() {
            go = Some(true);
        }
        let (mut close, mut stop) = (false, false);
        if let Some(p) = progress {
            ui.label(RichText::new(tr!("Recherche… {} %", p)).size(12.0).color(theme::MUTED));
            stop = ui.button(RichText::new(t("Arrêter")).size(12.0)).clicked();
        } else if let Some((s, err)) = &f.status {
            ui.label(RichText::new(s).size(12.0).color(if *err { theme::DANGER } else { theme::MUTED }));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("×").clicked() {
                close = true;
            }
        });
        if enter {
            go = Some(!back);
            f.focus = true;
        }
        if stop {
            self.search = None;
        }
        if escape || close {
            self.find = None;
            self.search = None;
            return;
        }
        if let Some(fwd) = go {
            self.find_next(fwd);
        }
    }

    fn goto_bar(&mut self, ui: &mut Ui, r: Rect) {
        ui.painter().rect_filled(r, 0.0, theme::SOLID);
        ui.painter().hline(r.x_range(), r.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        let (cursor, len) = (self.cursor, self.len());
        let Some(g) = &mut self.goto else { return };
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let ui = &mut child;
        let edit = ui.add(egui::TextEdit::singleline(&mut g.text).hint_text(t("Aller à l'offset : 0x1F00, 4096, +16, -0x10, 50%")).desired_width(380.0).font(FontId::monospace(13.0)).margin(vec2(6.0, 3.0)));
        if std::mem::take(&mut g.focus) {
            edit.request_focus();
        }
        if edit.changed() {
            g.error = false;
        }
        if g.error {
            ui.label(RichText::new(t("Offset invalide")).size(12.0).color(theme::DANGER));
        }
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let escape = ui.input(|i| i.key_pressed(Key::Escape)) && (edit.has_focus() || edit.lost_focus());
        let mut close = false;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("×").clicked() {
                close = true;
            }
        });
        if escape || close {
            self.goto = None;
            return;
        }
        if enter {
            match parse_offset(&g.text, cursor, len) {
                Some(off) => {
                    self.goto = None;
                    self.anchor = off;
                    self.cursor = off;
                    self.nibble = false;
                    self.buf.group = false;
                    self.center_on(off);
                }
                None => {
                    g.error = true;
                    g.focus = true;
                }
            }
        }
    }

    fn context_menu(&mut self, ui: &mut Ui) {
        crate::widgets::width(ui, 260.0);
        use crate::icons::Icon;
        let item = |ui: &mut Ui, label: &str, icon: Icon, on: bool| crate::widgets::Item::new(label).icon(Some(icon)).enabled(on).show(ui).clicked();
        let editable = self.save.is_none();
        if item(ui, t("Copier en hexa"), Icon::Copy, true) {
            if let Some(s) = self.copy_text(true) {
                ui.ctx().copy_text(s);
            }
            ui.close();
        }
        if item(ui, t("Copier en texte"), Icon::Copy, true) {
            if let Some(s) = self.copy_text(false) {
                ui.ctx().copy_text(s);
            }
            ui.close();
        }
        if item(ui, t("Coller"), Icon::Paste, editable) {
            if let Some(s) = crate::platform::clipboard_text() {
                self.paste(&s);
            }
            ui.close();
        }
        if item(ui, t("Tout sélectionner"), Icon::Rows, true) {
            self.select_all();
            ui.close();
        }
        crate::widgets::sep(ui);
        if item(ui, t("Annuler§défaire"), Icon::Undo, editable && !self.buf.undo.is_empty()) {
            self.undo();
            ui.close();
        }
        if item(ui, t("Rétablir"), Icon::Redo, editable && !self.buf.redo.is_empty()) {
            self.redo();
            ui.close();
        }
        if crate::widgets::Item::new(t("Mode insertion (Inser)")).checked(Some(self.insert)).show(ui).clicked() {
            self.insert = !self.insert;
            self.nibble = false;
            ui.close();
        }
        crate::widgets::sep(ui);
        if item(ui, t("Rechercher…"), Icon::Find, true) {
            self.open_find();
            ui.close();
        }
        if item(ui, t("Aller à l'offset…"), Icon::GotoLine, true) {
            self.open_goto();
            ui.close();
        }
    }

    fn inspector_panel(&mut self, ui: &mut Ui, r: Rect, code_size: f32) {
        let painter = ui.painter_at(r);
        painter.rect_filled(r, 0.0, theme::SOLID);
        painter.vline(r.min.x, r.y_range(), Stroke::new(1.0, theme::BORDER));
        let b = self.bytes(self.cursor, 8);
        let mut a = [0u8; 8];
        a[..b.len()].copy_from_slice(&b);
        let be = self.big_endian;
        let get = |n: usize| -> Option<u64> {
            (b.len() >= n).then(|| {
                let mut v = 0u64;
                for i in 0..n {
                    let byte = if be { a[i] } else { a[n - 1 - i] };
                    v = v << 8 | byte as u64;
                }
                v
            })
        };
        let dash = || "—".to_string();
        let rows: Vec<(&str, String)> = vec![
            ("bits", b.first().map_or_else(dash, |v| format!("{v:08b}"))),
            ("u8", get(1).map_or_else(dash, |v| v.to_string())),
            ("i8", get(1).map_or_else(dash, |v| (v as u8 as i8).to_string())),
            ("u16", get(2).map_or_else(dash, |v| v.to_string())),
            ("i16", get(2).map_or_else(dash, |v| (v as u16 as i16).to_string())),
            ("u32", get(4).map_or_else(dash, |v| v.to_string())),
            ("i32", get(4).map_or_else(dash, |v| (v as u32 as i32).to_string())),
            ("u64", get(8).map_or_else(dash, |v| v.to_string())),
            ("i64", get(8).map_or_else(dash, |v| (v as i64).to_string())),
            ("f32", get(4).map_or_else(dash, |v| format!("{}", f32::from_bits(v as u32)))),
            ("f64", get(8).map_or_else(dash, |v| format!("{}", f64::from_bits(v)))),
            ("UTF-8", std::str::from_utf8(&b[..b.len().min(4)]).ok().or_else(|| (1..4).rev().find_map(|n| std::str::from_utf8(&b[..b.len().min(n)]).ok())).and_then(|s| s.chars().next()).filter(|c| !c.is_control()).map_or_else(dash, |c| format!("{c} U+{:04X}", c as u32))),
        ];
        let font = FontId::monospace(code_size);
        let lh = (code_size + 7.0).round();
        let mut y = r.min.y + 10.0;
        painter.text(pos2(r.min.x + 12.0, y), Align2::LEFT_TOP, t("Inspecteur"), crate::widgets::medium(12.5), theme::TEXT);
        // L'ordre des octets, cliquable.
        let label = if be { t("Gros-boutiste") } else { t("Petit-boutiste") };
        let lr = painter.text(pos2(r.max.x - 12.0, y), Align2::RIGHT_TOP, label, FontId::proportional(12.0), theme::ACCENT_TEXT);
        let resp = ui.interact(lr.expand(3.0), egui::Id::unique(("hex-endian", &self.path)), Sense::click());
        if resp.clicked() {
            self.big_endian = !self.big_endian;
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        y += 28.0;
        for (name, value) in rows {
            painter.text(pos2(r.min.x + 12.0, y), Align2::LEFT_TOP, name, font.clone(), theme::FAINT);
            painter.text(pos2(r.min.x + 70.0, y), Align2::LEFT_TOP, value, font.clone(), theme::code_text());
            y += lh;
        }
    }

    fn status_bar(&mut self, ui: &mut Ui, bar: Rect) {
        let painter = ui.painter();
        painter.rect_filled(bar, 0.0, theme::SOLID);
        painter.hline(bar.x_range(), bar.min.y, Stroke::new(1.0, theme::BORDER));
        let mut info: Vec<String> = Vec::new();
        let mut color = theme::MUTED;
        if let Some(s) = &self.save {
            info.push(tr!("Enregistrement… {} %", (s.progress.load(Ordering::Relaxed) * 100 / s.total).min(100)));
        } else if let Some((m, err)) = &self.message {
            info.push(m.clone());
            if *err {
                color = theme::DANGER;
            }
        }
        info.push(format!("{} 0x{:X} ({})", t("Décalage"), self.cursor, self.cursor));
        if self.has_sel() {
            let (lo, hi) = self.sel();
            info.push(tr!("Sélection : {} octet(s)", hi - lo));
        }
        info.push(if self.insert { t("Insertion") } else { t("Remplacement") }.to_string());
        info.push(filemeta::size(self.len()));
        info.push(t(self.kind).to_string());
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(8.0, 3.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
        let small = |s: &str| RichText::new(s).size(12.0);
        if child.button(small(t("Ouvrir comme texte"))).clicked() {
            self.open_as_text = true;
        }
        if child.selectable_label(self.inspector, small(t("Inspecteur"))).clicked() {
            self.inspector = !self.inspector;
        }
        let next = WIDTHS[(WIDTHS.iter().position(|&w| w == self.width).unwrap_or(1) + 1) % WIDTHS.len()];
        if child.button(small(&tr!("{} octets par ligne", self.width))).clicked() {
            self.set_width(next);
        }
        let left = Rect::from_min_max(bar.min, pos2(child.min_rect().min.x - 12.0, bar.max.y));
        ui.painter_at(left).text(pos2(bar.min.x + 12.0, bar.center().y), Align2::LEFT_CENTER, info.join("  ·  "), FontId::proportional(12.0), color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tenet-hex-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Un générateur pseudo-aléatoire reproductible (xorshift).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            if n == 0 { 0 } else { self.next() % n }
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| self.next() as u8).collect()
        }
    }

    fn content(t: &Table, f: Option<&File>) -> Vec<u8> {
        let mut v = vec![0u8; t.len as usize];
        let n = t.read(f, 0, &mut v, None);
        assert_eq!(n as u64, t.len);
        v
    }

    #[test]
    fn piece_table_matches_a_vec_under_random_edits() {
        let dir = tmpdir("random");
        let path = dir.join("f.bin");
        let mut rng = Rng(0x9e3779b97f4a7c15);
        let original = rng.bytes(5000);
        std::fs::write(&path, &original).unwrap();
        let file = File::open(&path).unwrap();
        let mut buf = Buffer::new(original.len() as u64);
        let mut reference = original.clone();
        let (mut undo, mut redo): (Vec<Vec<u8>>, Vec<Vec<u8>>) = (Vec::new(), Vec::new());
        for step in 0..4000 {
            let len = reference.len() as u64;
            match rng.below(10) {
                // Remplacer
                0..=2 => {
                    let pos = rng.below(len + 1);
                    let n = 1 + rng.below(20) as usize;
                    let bytes = rng.bytes(n);
                    let del = (n as u64).min(len - pos);
                    undo.push(reference.clone());
                    redo.clear();
                    buf.apply(pos, del, &bytes, (0, 0));
                    reference.splice(pos as usize..(pos + del) as usize, bytes);
                }
                // Insérer
                3..=4 => {
                    let pos = rng.below(len + 1);
                    let n = 1 + rng.below(50) as usize;
                    let bytes = rng.bytes(n);
                    undo.push(reference.clone());
                    redo.clear();
                    buf.apply(pos, 0, &bytes, (0, 0));
                    reference.splice(pos as usize..pos as usize, bytes);
                }
                // Supprimer
                5..=6 => {
                    let pos = rng.below(len + 1);
                    let del = rng.below(200).min(len - pos);
                    undo.push(reference.clone());
                    redo.clear();
                    buf.apply(pos, del, &[], (0, 0));
                    reference.drain(pos as usize..(pos + del) as usize);
                }
                7..=8 => {
                    let r = buf.undo();
                    assert_eq!(r.is_some(), !undo.is_empty());
                    if let Some(prev) = undo.pop() {
                        redo.push(std::mem::replace(&mut reference, prev));
                    }
                }
                _ => {
                    let r = buf.redo();
                    assert_eq!(r.is_some(), !redo.is_empty());
                    if let Some(next) = redo.pop() {
                        undo.push(std::mem::replace(&mut reference, next));
                    }
                }
            }
            assert_eq!(buf.len(), reference.len() as u64, "étape {step}");
            // Une lecture au hasard, avec les classes : les octets du fichier en viennent bien.
            let pos = rng.below(reference.len() as u64 + 1);
            let mut b = vec![0u8; 1 + rng.below(100) as usize];
            let mut c = vec![9u8; b.len()];
            let n = buf.table.read(Some(&file), pos, &mut b, Some(&mut c));
            let end = (pos as usize + b.len()).min(reference.len());
            assert_eq!(&b[..n], &reference[pos as usize..end], "étape {step}");
            assert!(c[..n].iter().all(|&k| k == FROM_FILE || k == ADDED));
            if step % 97 == 0 {
                assert_eq!(content(&buf.table, Some(&file)), reference, "étape {step}");
            }
        }
        // Tout défaire : le fichier d'origine, plus rien de modifié.
        while buf.undo().is_some() {}
        assert_eq!(content(&buf.table, Some(&file)), original);
        assert!(!buf.dirty());
        assert_eq!(buf.table.pieces.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn typing_merges_pieces_and_groups_undo() {
        let mut tab = HexTab::open(PathBuf::from("/nonexistent/tenet-hex"));
        tab.insert = true;
        for c in "0123456789abcdef".repeat(64).chars() {
            tab.type_nibble(c.to_digit(16).unwrap() as u8);
        }
        assert_eq!(tab.len(), 512);
        assert_eq!(tab.buf.table.pieces.len(), 1, "la frappe continue ne fait qu'un morceau");
        assert_eq!(&tab.bytes(0, 4), &[0x01, 0x23, 0x45, 0x67]);
        // Un seul pas d'annulation pour toute la frappe.
        tab.undo();
        assert_eq!(tab.len(), 0);
        tab.redo();
        assert_eq!(tab.len(), 512);
        // Remplacement dans la colonne texte, puis suppression, puis annulation.
        tab.insert = false;
        tab.set_cursor(2);
        tab.col = Col::Text;
        tab.type_bytes(b"AB");
        assert_eq!(&tab.bytes(0, 4), &[0x01, 0x23, b'A', b'B']);
        assert_eq!(tab.len(), 512);
        tab.set_cursor(0);
        tab.delete(false);
        assert_eq!(&tab.bytes(0, 2), &[0x23, b'A']);
        tab.undo();
        tab.undo();
        assert_eq!(&tab.bytes(0, 4), &[0x01, 0x23, 0x45, 0x67]);
        // Coller de l'hexa dans la colonne hexa.
        tab.col = Col::Hex;
        tab.set_cursor(0);
        tab.paste("de ad be ef");
        assert_eq!(&tab.bytes(0, 4), &[0xde, 0xad, 0xbe, 0xef]);
        tab.anchor = 0;
        tab.cursor = 4;
        assert_eq!(tab.copy_text(true).as_deref(), Some("DE AD BE EF"));
    }

    #[test]
    fn saves_by_copy_or_in_place() {
        let dir = tmpdir("save");
        let path = dir.join("f.bin");
        let mut rng = Rng(42);
        let mut data = rng.bytes(300_000);
        // Une plage nulle : elle doit rester nulle (sautée à l'écriture).
        data[100_000..250_000].fill(0);
        std::fs::write(&path, &data).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        // Remplacements seuls : en place.
        let file = File::open(&path).unwrap();
        let mut buf = Buffer::new(data.len() as u64);
        buf.apply(10, 3, b"xyz", (0, 0));
        buf.apply(299_999, 1, b"!", (0, 0));
        let mut expect = data.clone();
        expect[10..13].copy_from_slice(b"xyz");
        expect[299_999] = b'!';
        let progress = AtomicU64::new(0);
        assert_eq!(save_to(&path, Some(&file), &buf.table, data.len() as u64, 0, &progress), Ok(true));
        assert_eq!(std::fs::read(&path).unwrap(), expect);
        assert_eq!(progress.load(Ordering::Relaxed), 4);
        // Insertion et suppression : par copie, droits gardés, pas de fichier temporaire laissé.
        let file = File::open(&path).unwrap();
        let mut buf = Buffer::new(expect.len() as u64);
        buf.apply(5, 0, b"INSERTED", (0, 0));
        buf.apply(1000, 500, &[], (0, 0));
        let mut expect2 = expect.clone();
        expect2.splice(5..5, b"INSERTED".iter().copied());
        expect2.drain(1000..1500);
        assert_eq!(save_to(&path, Some(&file), &buf.table, expect.len() as u64, 0, &AtomicU64::new(0)), Ok(false));
        assert_eq!(std::fs::read(&path).unwrap(), expect2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        // Un lien symbolique : la cible est remplacée, le lien reste.
        #[cfg(unix)]
        {
            let link = dir.join("link.bin");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            let file = File::open(&link).unwrap();
            let mut buf = Buffer::new(expect2.len() as u64);
            buf.apply(0, 0, b"L", (0, 0));
            assert_eq!(save_to(&link, Some(&file), &buf.table, expect2.len() as u64, 0, &AtomicU64::new(0)), Ok(false));
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read(&path).unwrap()[0], b'L');
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_truncated_on_disk_reads_as_missing_and_is_not_saved() {
        let dir = tmpdir("trunc");
        let path = dir.join("f.bin");
        std::fs::write(&path, vec![7u8; 10_000]).unwrap();
        let mut tab = HexTab::open(path.clone());
        tab.insert = true;
        tab.set_cursor(0);
        tab.type_nibble(1);
        tab.type_nibble(2);
        // Un autre programme tronque le fichier.
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(4000).unwrap();
        let mut b = vec![0u8; 16];
        let mut c = vec![0u8; 16];
        let n = tab.buf.table.read(tab.file.as_ref(), 9990, &mut b, Some(&mut c));
        assert_eq!(n, 11);
        assert!(c[..n].iter().all(|&k| k == MISSING));
        assert!(b[..n].iter().all(|&x| x == 0));
        let r = save_to(&path, tab.file.as_ref(), &tab.buf.table, tab.file_len, 0, &AtomicU64::new(0));
        assert!(r.is_err());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 4000, "rien d'écrit");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "pas de fichier temporaire laissé");
        // Supprimé : le contenu reste lisible par le descripteur ouvert (Unix).
        std::fs::remove_file(&path).unwrap();
        tab.checked = Instant::now() - Duration::from_secs(5);
        tab.recheck();
        assert!(tab.gone);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn search_finds_matches_across_chunk_boundaries() {
        let mut rng = Rng(7);
        // Un contenu fait de pièces (fichier absent : que des ajouts), avec le motif à cheval
        // sur des limites de blocs.
        let pat = b"NEEDLE";
        let mut reference: Vec<u8> = (0..5000).map(|_| b'a' + (rng.next() % 3) as u8).collect();
        for &at in &[0usize, 61, 126, 1000, 2047, 4994] {
            reference[at..at + pat.len()].copy_from_slice(pat);
        }
        let mut buf = Buffer::new(0);
        // En morceaux de tailles variées, pour que le motif enjambe aussi des morceaux.
        let mut pos = 0;
        while pos < reference.len() {
            let n = (1 + rng.below(40) as usize).min(reference.len() - pos);
            let at = buf.len();
            buf.apply(at, 0, &reference[pos..pos + n], (0, 0));
            pos += n;
        }
        let naive: Vec<u64> = (0..=reference.len() - pat.len()).filter(|&i| &reference[i..i + pat.len()] == pat).map(|i| i as u64).collect();
        let ac = aho_corasick::AhoCorasick::new([pat]).unwrap();
        let (cancel, scanned) = (AtomicBool::new(false), AtomicU64::new(0));
        for chunk in [7usize, 64, 1000, 1 << 20] {
            for _ in 0..200 {
                let a = rng.below(reference.len() as u64);
                let b = a + rng.below(reference.len() as u64 - a + 1);
                let fwd = find_in(&buf.table, None, &ac, pat.len(), a, b, true, chunk, &cancel, &scanned);
                let bwd = find_in(&buf.table, None, &ac, pat.len(), a, b, false, chunk, &cancel, &scanned);
                assert_eq!(fwd, naive.iter().copied().find(|&p| p >= a && p < b), "chunk {chunk} [{a}, {b})");
                assert_eq!(bwd, naive.iter().copied().rev().find(|&p| p >= a && p < b), "chunk {chunk} [{a}, {b})");
            }
        }
        // Occurrences qui se chevauchent : vers l'arrière, la dernière.
        let mut buf = Buffer::new(0);
        buf.apply(0, 0, b"xaaaay", (0, 0));
        let ac = aho_corasick::AhoCorasick::new([b"aa"]).unwrap();
        assert_eq!(find_in(&buf.table, None, &ac, 2, 0, 6, false, 3, &cancel, &scanned), Some(3));
        assert_eq!(find_in(&buf.table, None, &ac, 2, 0, 6, true, 3, &cancel, &scanned), Some(1));
        // Annulée : rien.
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(find_in(&buf.table, None, &ac, 2, 0, 6, true, 3, &cancel, &scanned), None);
    }

    #[test]
    fn parses_offsets_and_hex_patterns() {
        let len = 0x10000;
        assert_eq!(parse_offset("0x1F00", 0, len), Some(0x1F00));
        assert_eq!(parse_offset("1F00h", 0, len), Some(0x1F00));
        assert_eq!(parse_offset("$ff", 0, len), Some(0xff));
        assert_eq!(parse_offset("4096", 0, len), Some(4096));
        assert_eq!(parse_offset("ff", 0, len), Some(255));
        assert_eq!(parse_offset("1_000", 0, len), Some(1000));
        assert_eq!(parse_offset("+16", 100, len), Some(116));
        assert_eq!(parse_offset("-0x10", 100, len), Some(84));
        assert_eq!(parse_offset("-500", 100, len), Some(0));
        assert_eq!(parse_offset("50%", 0, len), Some(0x8000));
        assert_eq!(parse_offset("999999999999", 0, len), Some(len));
        assert_eq!(parse_offset("", 0, len), None);
        assert_eq!(parse_offset("zz", 0, len), None);
        assert_eq!(parse_offset("0x", 0, len), None);
        assert_eq!(parse_offset("-1%", 1000, len), Some(1000 - 655));
        assert_eq!(parse_offset("x%", 0, len), None);
        assert_eq!(parse_hex("DE AD be ef"), Some(vec![0xde, 0xad, 0xbe, 0xef]));
        assert_eq!(parse_hex("0xde,0xad"), Some(vec![0xde, 0xad]));
        assert_eq!(parse_hex("\\xde\\xad"), Some(vec![0xde, 0xad]));
        assert_eq!(parse_hex("de:ad-be"), Some(vec![0xde, 0xad, 0xbe]));
        assert_eq!(parse_hex("abc"), None);
        assert_eq!(parse_hex("hello"), None);
        assert_eq!(parse_hex(""), None);
        assert_eq!(hex_string(&[0, 0xff, 0x10]), "00 FF 10");
    }

    /// Un fichier creux de 8 Go : ouvert, lu à la fin, modifié et enregistré en place sans
    /// rien lire d'autre que les octets touchés.
    #[test]
    fn huge_sparse_file_opens_and_saves_in_place() {
        let dir = tmpdir("huge");
        let path = dir.join("big.bin");
        let size: u64 = 8 << 30;
        {
            let f = File::create(&path).unwrap();
            f.set_len(size).unwrap();
            pwrite(&f, b"END!", size - 4).unwrap();
        }
        let t0 = Instant::now();
        let mut tab = HexTab::open(path.clone());
        assert_eq!(tab.len(), size);
        assert_eq!(tab.bytes(size - 4, 16), b"END!");
        tab.set_cursor(size - 4);
        tab.type_nibble(0xA);
        tab.type_nibble(0xB);
        tab.set_cursor(7 << 30);
        tab.col = Col::Text;
        tab.type_bytes(b"hi");
        assert!(tab.dirty());
        assert!(tab.buf.table.in_place(size));
        let r = save_to(&tab.path, tab.file.as_ref(), &tab.buf.table, tab.file_len, IN_PLACE_MIN, &AtomicU64::new(0));
        assert_eq!(r, Ok(true));
        tab.finish_save(r);
        assert!(!tab.dirty());
        assert_eq!(tab.bytes(size - 4, 4), b"\xABND!");
        assert_eq!(tab.bytes(7 << 30, 2), b"hi");
        assert!(t0.elapsed() < Duration::from_secs(5), "rien n'a été lu en entier");
        std::fs::remove_dir_all(&dir).ok();
    }
}
