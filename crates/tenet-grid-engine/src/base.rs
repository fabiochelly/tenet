//! A file as read: its bytes (memory-mapped, never copied — transcoded encodings aside; a `.z64`
//! or `.gz` unpacked, `packfile`) and where each record starts. Immutable once built, shared with
//! background jobs.

use crate::enc::{self, Enc};
use crate::scan::{self, Dialect, Offsets};
use crate::mapguard::Guarded;
use crate::packfile;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

/// Shared: a base read again with another encoding or delimiter, or grown by
/// a tail, keeps the same bytes (and the pages already mapped).
#[derive(Clone)]
pub enum Data {
    Map(Arc<Guarded>),
    Owned(Arc<Vec<u8>>),
}

impl std::ops::Deref for Data {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Data::Map(m) => m,
            Data::Owned(v) => v,
        }
    }
}

/// What the file looked like on disk when read: a save checks nobody changed it meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub mtime: Option<SystemTime>,
    /// A save renames a new file over the old one: the inode tells even when
    /// the size and the clock tick are the same.
    pub ino: u64,
}

impl Stamp {
    pub fn of(path: &Path) -> Option<Stamp> {
        let m = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let ino = std::os::unix::fs::MetadataExt::ino(&m);
        #[cfg(windows)]
        let ino = windows_file_index(path);
        #[cfg(not(any(unix, windows)))]
        let ino = 0;
        Some(Stamp { len: m.len(), mtime: m.modified().ok(), ino })
    }
}

/// A stamp expected on disk, with a sample of the content expected there (`file_sample`), when
/// known: a save or a look at the file then tolerates another stamp on the same content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expect {
    pub stamp: Stamp,
    pub sample: Option<u64>,
}

impl From<Stamp> for Expect {
    fn from(stamp: Stamp) -> Expect {
        Expect { stamp, sample: None }
    }
}

impl Stamp {
    /// Whether the file at `path`, stamped `now`, still holds what `self` stamped: the same
    /// stamp, or the same size and the same sampled content as `want` (the sample of the bytes
    /// expected, asked only then). Sync clients (kDrive, Dropbox…) rewrite a file and its time
    /// after uploading our own save, as the web app found (it allowed this too).
    pub fn holds(&self, now: &Stamp, path: &Path, want: impl FnOnce() -> Option<u64>) -> bool {
        self == now || (self.len == now.len && want().is_some_and(|w| file_sample(path, now.len) == Some(w)))
    }
}

const SAMPLE_MB: u64 = 1 << 20;

/// A content sample of `len` bytes, read by `read(at, buf)`: the whole up to 3 MB, else its
/// first, middle and last MB (as the web app's fingerprint), hashed.
fn sample_of(len: u64, mut read: impl FnMut(u64, &mut [u8]) -> std::io::Result<()>) -> Option<u64> {
    let mut h = blake3::Hasher::new();
    h.update(&len.to_le_bytes());
    let parts: Vec<(u64, u64)> = if len <= 3 * SAMPLE_MB { vec![(0, len)] } else { vec![(0, SAMPLE_MB), (len / 2 - SAMPLE_MB / 2, SAMPLE_MB), (len - SAMPLE_MB, SAMPLE_MB)] };
    let mut buf = Vec::new();
    for (at, n) in parts {
        buf.resize(n as usize, 0);
        read(at, &mut buf).ok()?;
        h.update(&buf);
    }
    Some(u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().unwrap()))
}

/// `sample_of` the file at `path` (`len`: its size; None if it cannot be read).
pub fn file_sample(path: &Path, len: u64) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    if f.metadata().ok()?.len() != len { return None; }
    sample_of(len, |at, buf| { f.seek(SeekFrom::Start(at))?; f.read_exact(buf) })
}

/// The file's index on its volume (NTFS's inode): a file renamed over another has its own,
/// where the size and the time may be the same (two writes within the time's resolution).
/// 0 when it cannot be read.
#[cfg(windows)]
fn windows_file_index(path: &Path) -> u64 {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct Info { attrs: u32, created: [u32; 2], accessed: [u32; 2], written: [u32; 2], volume: u32, size_hi: u32, size_lo: u32, links: u32, index_hi: u32, index_lo: u32 }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut std::ffi::c_void, info: *mut Info) -> i32;
    }
    let Ok(f) = std::fs::File::open(path) else { return 0 };
    // SAFETY: a valid handle, and a struct laid out as BY_HANDLE_FILE_INFORMATION.
    let mut i: Info = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) } == 0 { return 0; }
    ((i.index_hi as u64) << 32) | i.index_lo as u64
}

/// A base read from a `.z64`: what is held is what the file holds, not the file's own bytes.
#[derive(Clone, Copy, Debug)]
pub struct Packed {
    /// `file_sample` of the file itself, for `Base::sample`.
    sample: Option<u64>,
    /// The file has no end marker: `packfile::Unpacked::unfinished`.
    unfinished: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct OpenOptions {
    pub enc: Option<Enc>,
    /// The delimiter; Some(0): raw text, one line per row.
    pub delim: Option<u8>,
}

pub struct Base {
    pub path: Option<PathBuf>,
    data: Data,
    /// Where the data starts in `data` (after a BOM).
    skip: usize,
    pub enc: Enc,
    /// A multi-byte file's own bytes, behind the UTF-8 kept in `data`.
    raw: Option<Arc<Raw>>,
    /// The bytes kept are known to be valid UTF-8 (checked whole by the scan, or
    /// transcoded): a field — cut on ASCII delimiters — is then text as it is, unchecked.
    valid_utf8: bool,
    pub bom: bool,
    pub dialect: Dialect,
    /// The line break new rows get: the file's first one.
    pub eol: &'static [u8],
    pub starts: Offsets,
    pub n: usize,
    pub width: usize,
    pub odd: Vec<(u32, u32)>,
    pub qerr: u32,
    /// The size of the data: of what a `.z64` holds, for one (`stamp` has the file's own).
    pub size: u64,
    pub stamp: Option<Stamp>,
    pub load_time: std::time::Duration,
    /// Only the first records (`open_head`): the whole index is being built.
    pub partial: bool,
    packed: Option<Packed>,
}

/// The file behind a base read through UTF-8: rows written as they were come from here (the
/// same text can have other bytes, or none, in the file's encoding), and a head grows from here.
struct Raw {
    data: Data,
    /// `enc::Transcoded::marks`.
    marks: Vec<(u64, u64)>,
}

/// Where the last run of a save was found (`Base::raw_run`): (offset kept, offset in the file).
pub(crate) type RawPos = (usize, usize);

/// What `open_head` scans: enough rows for the first screens, the column
/// widths and kinds, read in a few milliseconds even from a cold disk.
const HEAD_BYTES: usize = 1 << 20;

impl Base {
    pub fn open(path: &Path, o: OpenOptions, progress: Option<&AtomicUsize>) -> std::io::Result<Base> {
        let t0 = Instant::now();
        let (data, stamp, size, packed) = map(path, progress)?;
        let mut b = Base::from_data(data, o, progress);
        b.path = Some(path.to_path_buf());
        b.stamp = stamp;
        b.size = size;
        b.packed = packed;
        b.load_time = t0.elapsed();
        Ok(b)
    }

    /// The first records only (about a megabyte), in a few milliseconds
    /// whatever the size: shown while `complete` indexes the rest. A small
    /// file is read whole: then `partial` is false and that is the base.
    /// Its encoding is the first megabyte's (a 1252 byte further down
    /// shows when the whole base comes).
    pub fn open_head(path: &Path, o: OpenOptions) -> std::io::Result<Base> {
        let t0 = Instant::now();
        if packfile::is_packed(path) {
            if let Some(b) = Base::packed_head(path, o)? { return Ok(Base { load_time: t0.elapsed(), ..b }); }
        }
        let (data, stamp, size, packed) = map(path, None)?;
        let mut b = Base::head(data, o);
        b.path = Some(path.to_path_buf());
        b.stamp = stamp;
        b.size = size;
        b.packed = packed;
        b.load_time = t0.elapsed();
        Ok(b)
    }

    /// `open_head` of a `.z64`: only the blocks of its first records unpacked. None when a head
    /// cannot stand alone (a small file, a first record past them, a UTF-16 file): read it whole.
    fn packed_head(path: &Path, o: OpenOptions) -> std::io::Result<Option<Base>> {
        let stamp = Stamp::of(path);
        let Some(bytes) = packfile::head(path, HEAD_BYTES + (1 << 16))? else { return Ok(None) };
        let mut b = Base::head(Data::Owned(Arc::new(bytes)), o);
        if !b.partial { return Ok(None); }
        b.path = Some(path.to_path_buf());
        b.stamp = stamp;
        b.size = packfile::content_len(path)?;
        b.packed = Some(Packed { sample: None, unfinished: false });
        Ok(Some(b))
    }

    /// The whole base of a head from `open_head`: the same mapping (its pages
    /// already in), every record indexed. A `.z64`'s head holds its first blocks only: the file
    /// is unpacked here, which a damaged block can stop. Progress: bytes unpacked, then indexed.
    pub fn complete(&self, o: OpenOptions, progress: Option<&AtomicUsize>) -> std::io::Result<Base> {
        let t0 = Instant::now();
        let mut b = match self.path.as_deref().filter(|_| self.packed.is_some() && self.partial) {
            Some(path) => return Base::open(path, o, progress).map(|b| Base { load_time: self.load_time + t0.elapsed(), ..b }),
            None => Base::from_data(self.source().clone(), o, progress),
        };
        b.path = self.path.clone();
        b.stamp = self.stamp;
        b.size = self.size;
        b.packed = self.packed;
        b.load_time = self.load_time + t0.elapsed();
        Ok(b)
    }

    /// The same bytes read with other options (another encoding, another
    /// delimiter), without reading the file again: None when the file changed
    /// on disk since, or a transcoded encoding is involved (the bytes held are
    /// not the file's) — then `open` it. Only the encoding changing keeps the index as it is.
    pub fn reopen(&self, o: OpenOptions, progress: Option<&AtomicUsize>) -> Option<Base> {
        if self.partial || self.enc.transcoded() || o.enc.is_some_and(|e| e.transcoded()) {
            return None;
        }
        if let Some(p) = &self.path {
            if Stamp::of(p) != self.stamp { return None; }
        }
        let t0 = Instant::now();
        let same_split = match o.delim {
            None => true,
            Some(d) => d == if self.dialect.lines { 0 } else { self.dialect.delim },
        };
        let (sniffed, bom_len) = enc::sniff(&self.data);
        let enc = o.enc.unwrap_or(sniffed);
        let skip = if enc == sniffed { bom_len } else { 0 };
        let mut b = if same_split && o.enc.is_some() && skip == self.skip {
            Base { enc, valid_utf8: self.valid_utf8 && enc == self.enc, starts: self.starts.clone(), odd: self.odd.clone(), data: self.data.clone(), raw: None, path: None, stamp: None, ..*self }
        } else {
            Base::from_data(self.data.clone(), o, progress)
        };
        b.path = self.path.clone();
        b.stamp = self.stamp;
        b.size = self.size;
        b.packed = self.packed;
        b.load_time = t0.elapsed();
        Some(b)
    }

    /// A raw-text file that grew (complete lines appended after a line
    /// break): its new lines indexed after the ones known, the old ones kept
    /// as they are. None when that does not apply — then `open` it again.
    pub fn append(&self) -> std::io::Result<Option<Base>> {
        let Some(path) = &self.path else { return Ok(None) };
        if self.partial || !self.dialect.lines || self.enc.transcoded() || !self.mapped() || self.skip > 0 {
            return Ok(None);
        }
        let old = self.bytes().len();
        if old > 0 && self.bytes()[old - 1] != self.dialect.nl {
            return Ok(None);
        }
        let t0 = Instant::now();
        let (data, stamp, size, _) = map(path, None)?;
        if (size as usize) < old || data[..old.min(4096)] != self.bytes()[..old.min(4096)] {
            return Ok(None);
        }
        let (s, _) = scan::scan_range(&data, old, data.len(), self.dialect, Some(1), usize::MAX, None);
        let mut starts = self.starts.clone();
        starts.truncate(self.n);
        starts.widen_for(data.len());
        for k in 0..s.starts.len() { starts.push(s.starts.get(k) as u64); }
        starts.push(data.len() as u64);
        Ok(Some(Base {
            data,
            n: self.n + s.starts.len(),
            starts,
            odd: Vec::new(),
            path: self.path.clone(),
            stamp,
            size,
            load_time: t0.elapsed(),
            raw: None,
            valid_utf8: false,
            ..*self
        }))
    }

    pub fn from_bytes(bytes: Vec<u8>, o: OpenOptions) -> Base {
        let size = bytes.len() as u64;
        let mut b = Base::from_data(Data::Owned(Arc::new(bytes)), o, None);
        b.size = size;
        b
    }

    /// Sniffs the encoding (BOM, UTF-16…), the BOM to skip, transcodes what is not read in place.
    fn prepare(data: Data, o: OpenOptions) -> (Data, Enc, bool, usize, Option<Arc<Raw>>) {
        let (sniffed, bom_len) = enc::sniff(&data);
        let enc = o.enc.unwrap_or(sniffed);
        // A BOM is only skipped when it belongs to the encoding used.
        let skip = if enc == sniffed || (enc.wide() && sniffed.wide()) { bom_len } else { 0 };
        if !enc.transcoded() {
            return (data, enc, skip > 0, skip, None);
        }
        let t = enc::transcode(&data[skip..], enc);
        let raw = enc.multi_byte().then(|| Arc::new(Raw { data, marks: t.marks }));
        (Data::Owned(Arc::new(t.text)), enc, skip > 0, 0, raw)
    }

    fn from_data(data: Data, o: OpenOptions, progress: Option<&AtomicUsize>) -> Base {
        let (data, mut enc, bom, skip, raw) = Base::prepare(data, o);
        let bytes = &data[skip..];
        let (dialect, eol) = detect_dialect(bytes, o.delim);
        // UTF-8 unless a byte says otherwise: checked by the scan, in the same pass over the bytes.
        let check = o.enc.is_none() && enc == Enc::Utf8;
        let s = scan::scan_checked(bytes, dialect, progress, check);
        // A UTF-8 BOM decides (as the web app: no check then): a few bad bytes stay U+FFFD,
        // the BOM is written back.
        if check && !s.utf8 && !bom {
            enc = enc::detect(bytes);
            // Its delimiter bytes may be inside characters: the scan is of no use.
            if enc.multi_byte() {
                if let Some(p) = progress { p.store(0, std::sync::atomic::Ordering::Relaxed); }
                return Base::from_data(data, OpenOptions { enc: Some(enc), ..o }, progress);
            }
        }
        let valid_utf8 = ((check && s.utf8) || enc.transcoded()) && cuts_on_ascii(dialect);
        // The slices' offsets, freed on the scanning threads, would stay in their
        // allocator arenas: given back, the heap is the index alone.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if bytes.len() > 64 << 20 {
            // SAFETY: glibc's malloc_trim only releases free memory.
            unsafe { libc::malloc_trim(0) };
        }
        Base {
            valid_utf8,
            path: None,
            skip,
            enc,
            raw,
            bom,
            dialect,
            eol,
            n: s.n,
            width: s.width as usize,
            odd: s.odd,
            qerr: s.qerr,
            starts: s.starts,
            data,
            size: 0,
            stamp: None,
            load_time: Default::default(),
            partial: false,
            packed: None,
        }
    }

    /// The records starting in the first `HEAD_BYTES`, one thread; the whole
    /// base when that is all there is.
    fn head(data: Data, o: OpenOptions) -> Base {
        let sniffed = enc::sniff(&data).0;
        if data.len() <= HEAD_BYTES || sniffed.wide() || o.enc.is_some_and(|e| e.wide()) {
            return Base::from_data(data, o, None);
        }
        if let Some(e) = o.enc.or(Some(sniffed)).filter(|e| e.multi_byte()) {
            return Base::head_multi(data, e, o);
        }
        let (data, mut enc, bom, skip, raw) = Base::prepare(data, o);
        let bytes = &data[skip..];
        let (dialect, eol) = detect_dialect(bytes, o.delim);
        let (mut s, width) = scan::scan_range(bytes, 0, HEAD_BYTES, dialect, None, usize::MAX, None);
        if s.next >= bytes.len() {
            return Base::from_data(data, o, None);          // one record ran to the end: all of it
        }
        let head_ok = std::str::from_utf8(&bytes[..s.next]).is_ok();
        if o.enc.is_none() && enc == Enc::Utf8 && !head_ok && !bom {
            enc = enc::detect(bytes);
            if enc.multi_byte() { return Base::head_multi(data, enc, o); }
        }
        let valid_utf8 = o.enc.is_none() && enc == Enc::Utf8 && head_ok && cuts_on_ascii(dialect);
        let n = s.starts.len();
        s.starts.push(s.next as u64);
        Base {
            valid_utf8,
            path: None,
            skip,
            enc,
            raw,
            bom,
            dialect,
            eol,
            n,
            width: width as usize,
            odd: s.odd,
            qerr: s.qerr,
            starts: s.starts,
            data,
            size: 0,
            stamp: None,
            load_time: Default::default(),
            partial: true,
            packed: None,
        }
    }

    /// `head` for a multi-byte file: its first lines transcoded alone, the file behind them
    /// for `complete`.
    fn head_multi(data: Data, enc: Enc, o: OpenOptions) -> Base {
        let Some(cut) = memchr::memrchr2(b'\n', b'\r', &data[..HEAD_BYTES]).filter(|_| enc != Enc::Iso2022Jp) else {
            return Base::from_data(data, OpenOptions { enc: Some(enc), ..o }, None);
        };
        let text = enc::transcode(&data[..=cut], enc).text;
        let (dialect, eol) = detect_dialect(&text, o.delim);
        let (mut s, width) = scan::scan_range(&text, 0, text.len(), dialect, None, usize::MAX, None);
        let n = s.starts.len();
        s.starts.push(s.next.min(text.len()) as u64);
        Base {
            valid_utf8: cuts_on_ascii(dialect),
            path: None,
            skip: 0,
            enc,
            raw: Some(Arc::new(Raw { data, marks: Vec::new() })),
            bom: false,
            dialect,
            eol,
            n,
            width: width as usize,
            odd: s.odd,
            qerr: s.qerr,
            starts: s.starts,
            data: Data::Owned(Arc::new(text)),
            size: 0,
            stamp: None,
            load_time: Default::default(),
            partial: true,
            packed: None,
        }
    }

    /// The file's bytes as mapped: the UTF-8 kept for most, the bytes behind it for a multi-byte file.
    fn source(&self) -> &Data {
        self.raw.as_ref().map_or(&self.data, |r| &r.data)
    }

    /// The data, BOM excluded (UTF-8 for a transcoded file).
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        &self.data[self.skip..]
    }

    /// Record i with its line break and the empty lines after it.
    #[inline]
    pub fn span(&self, i: usize) -> &[u8] {
        &self.bytes()[self.starts.get(i)..self.starts.get(i + 1)]
    }

    /// Record i without its line break.
    #[inline]
    /// The whole data was checked (or produced) as UTF-8.
    pub fn checked_utf8(&self) -> bool {
        self.valid_utf8
    }

    pub fn record(&self, i: usize) -> &[u8] {
        let s = self.span(i);
        &s[..scan::content_len(s, self.dialect)]
    }

    /// Bytes before the first record (empty lines a scan skipped).
    pub fn prefix(&self) -> &[u8] {
        if self.n == 0 { self.bytes() } else { &self.bytes()[..self.starts.get(0)] }
    }

    /// Whether the whole file is known valid UTF-8: its fields are their bytes.
    #[inline]
    pub fn utf8(&self) -> bool {
        self.valid_utf8
    }

    /// One field's bytes as text: borrowed unchecked when the whole file is known valid UTF-8.
    #[inline]
    pub fn text<'a>(&self, b: &'a [u8]) -> std::borrow::Cow<'a, str> {
        if self.valid_utf8 {
            // SAFETY: valid_utf8 means the whole data was checked (or produced) as UTF-8, and a
            // field is cut at ASCII bytes (delimiters, quotes, line breaks), which never fall
            // inside a multi-byte character; an unquoted `""` pair is removed byte-wise too.
            return std::borrow::Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(b) });
        }
        enc::decode(self.enc, b)
    }

    /// Record i's fields, decoded.
    pub fn fields(&self, i: usize, out: &mut Vec<String>) {
        out.clear();
        let rec = self.record(i);
        if self.dialect.lines {
            out.push(self.text(rec).into_owned());
            return;
        }
        let mut tmp = Vec::new();
        scan::visit_fields(rec, self.dialect.delim, &mut tmp, |_, f| {
            out.push(self.text(f).into_owned());
            true
        });
    }

    /// Whether the bytes are the file's, mapped (not a copy in memory, not a `.z64` unpacked).
    pub fn mapped(&self) -> bool {
        matches!(self.data, Data::Map(_)) && self.packed.is_none()
    }

    /// Whether the file's content is held as it is on disk, read again the same way (behind a
    /// transcoded base too; a `.z64` unpacked is): edits can stand on it.
    pub fn file_mapped(&self) -> bool {
        matches!(self.source(), Data::Map(_))
    }

    /// Read from a `.z64`.
    pub fn is_packed(&self) -> bool {
        self.packed.is_some()
    }

    /// Read from a `.z64` with no end marker: its writer stopped before the end, and what is
    /// here is every complete block.
    pub fn unfinished(&self) -> bool {
        self.packed.is_some_and(|p| p.unfinished)
    }

    /// `file_sample` of the file as it was read (from the bytes mapped; None: not mapped, or
    /// cut short since).
    pub fn sample(&self) -> Option<u64> {
        if let Some(p) = self.packed { return p.sample; }
        if !self.file_mapped() || self.cut_short() { return None; }
        let d: &[u8] = self.source();
        sample_of(d.len() as u64, |at, buf| { buf.copy_from_slice(&d[at as usize..at as usize + buf.len()]); Ok(()) })
    }

    /// Whether another program cut the file short while it was open: the bytes past
    /// its new end read as zeros, so they must not be written anywhere as the file's.
    pub fn cut_short(&self) -> bool {
        matches!(self.source(), Data::Map(m) if m.cut_short())
    }

    /// The offset in the file of `at`, an offset in `bytes()` with only ASCII since the line
    /// start before it: as many line breaks lie before it there and here. From `pos` when that
    /// is nearer than the mark before it: a save goes through the file in order.
    fn raw_at(&self, raw: &Raw, at: usize, pos: &mut RawPos) -> Option<usize> {
        let (mem, nl) = (self.bytes(), self.dialect.nl);
        let k = raw.marks.partition_point(|m| m.0 as usize <= at).checked_sub(1)?;
        let (mut m0, mut r0) = (raw.marks[k].0 as usize, raw.marks[k].1 as usize);
        if pos.0 <= at && pos.0 >= m0 { (m0, r0) = *pos; }
        let last = memchr::memrchr(nl, &mem[m0..at]).map_or(m0, |k| m0 + k + 1);
        if !mem[last..at].is_ascii() { return None; }
        let lines = memchr::memchr_iter(nl, &mem[m0..last]).count();
        let line = if lines == 0 { r0 } else { r0 + memchr::memchr_iter(nl, &raw.data[r0..]).nth(lines - 1)? + 1 };
        *pos = (last, line);
        Some(line + at - last)
    }

    /// The file's own bytes for `at..z`, a run of whole records of `bytes()` (`z` before its
    /// line break). None when they cannot be told apart: the run is then encoded anew.
    pub(crate) fn raw_run(&self, at: usize, z: usize, pos: &mut RawPos) -> Option<&[u8]> {
        let raw = self.raw.as_ref()?;
        let mem = self.bytes();
        let a = self.raw_at(raw, at, pos)?;
        // The line break after `z`: the same distance from it in both.
        let e = match memchr::memchr(self.dialect.nl, &mem[z..]) {
            Some(k) => { let p = z + k; self.raw_at(raw, p + 1, pos)? - 1 - (p - z) }
            None => raw.data.len().checked_sub(mem.len() - z).filter(|_| mem[z..].is_ascii())?,
        };
        raw.data.get(a..e)
    }

    /// The offset in the file of `at`, a line start in `bytes()` (itself when it cannot be told).
    pub(crate) fn raw_offset(&self, at: usize) -> usize {
        self.raw.as_ref().and_then(|r| self.raw_at(r, at, &mut (0, 0))).unwrap_or(at)
    }

    /// Whether the rows left as they were keep the file's bytes when saved in its encoding.
    pub(crate) fn has_raw(&self) -> bool {
        self.raw.as_ref().is_some_and(|r| !r.marks.is_empty())
    }

    /// A file just written whose index is known (`save::save_indexed`):
    /// mapped, nothing scanned. Its encoding and delimiter are `like`'s.
    /// None if the file is not what the index says (its size).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_index(path: &Path, like: &Base, bom: bool, skip: usize, starts: Offsets, n: usize, width: usize, odd: Vec<(u32, u32)>, stamp: Stamp) -> std::io::Result<Option<Base>> {
        let t0 = Instant::now();
        let (data, now, size, packed) = map(path, None)?;
        // Written without BOM but starting as one (a first cell's U+FEFF): a reading skips it.
        let bom_like = !bom && !like.enc.bom().is_empty() && data.starts_with(like.enc.bom());
        if now != Some(stamp) || size as usize != skip + starts.get(n) || data[..skip] != *(if bom { like.enc.bom() } else { b"" }) || bom_like {
            return Ok(None);
        }
        let forced = if like.dialect.lines { 0 } else { like.dialect.delim };
        let (dialect, eol) = detect_dialect(&data[skip..], Some(forced));
        // Read again, the file would break its lines otherwise (raw text of CR lines holding a
        // LF, taken for CRLF): the index is not what a reading gives.
        if dialect.nl != like.dialect.nl { return Ok(None); }
        Ok(Some(Base {
            path: Some(path.to_path_buf()),
            data,
            skip,
            enc: like.enc,
            raw: None,
            valid_utf8: like.valid_utf8,
            bom,
            dialect,
            eol,
            starts,
            n,
            width,
            odd,
            qerr: 0,
            size,
            stamp: Some(stamp),
            load_time: t0.elapsed(),
            partial: false,
            packed,
        }))
    }

    /// Whether both hold the very same bytes (one map, one buffer), or one is the head of the
    /// other (a `.z64`'s: its first blocks, the file unpacked apart for the whole).
    pub fn same_bytes(&self, other: &Base) -> bool {
        if self.partial && self.packed.is_some() && other.packed.is_some() {
            return self.path == other.path && self.stamp.is_some() && self.stamp == other.stamp;
        }
        match (self.source(), other.source()) {
            (Data::Map(a), Data::Map(b)) => Arc::ptr_eq(a, b),
            (Data::Owned(a), Data::Owned(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Memory held besides the mapped file.
    pub fn heap_bytes(&self) -> usize {
        self.starts.bytes() + self.odd.capacity() * 8 + if let Data::Owned(v) = &self.data { v.capacity() } else { 0 }
    }
}

/// The file mapped (read-only), as it is now; a `.z64` unpacked. Progress: bytes unpacked.
fn map(path: &Path, progress: Option<&AtomicUsize>) -> std::io::Result<(Data, Option<Stamp>, u64, Option<Packed>)> {
    let stamp = Stamp::of(path);
    if packfile::is_packed(path) {
        let u = packfile::read(path, progress)?;
        let sample = stamp.and_then(|s| file_sample(path, s.len));
        return Ok((u.data, stamp, u.size, Some(Packed { sample, unfinished: u.unfinished })));
    }
    let f = File::open(path)?;
    let size = f.metadata()?.len();
    let data = if size == 0 {
        Data::Owned(Arc::new(Vec::new()))
    } else {
        // Read-only; saves write a new file and rename it over this one, so the mapped
        // inode stays as it was. Another program cutting it short is caught (mapguard).
        let m = Guarded::map(&f)?;
        #[cfg(unix)]
        let _ = m.advise(memmap2::Advice::Sequential);
        // Read from a cold disk into large folios: a quarter to half the page faults.
        #[cfg(target_os = "linux")]
        let _ = m.advise(memmap2::Advice::HugePage);
        Data::Map(Arc::new(m))
    };
    Ok((data, stamp, size, None))
}

/// Whether fields are cut on ASCII bytes only: a delimiter forced to a byte above 0x7F would
/// cut UTF-8 characters in two, and the fields could not be taken as text unchecked.
fn cuts_on_ascii(d: Dialect) -> bool {
    d.lines || d.delim.is_ascii()
}

/// The delimiter among `;` `,` tab `|` whose count is the most regular over
/// the first lines (quotes respected), and the line break. A file where no
/// delimiter repeats is raw text: one line per row.
pub fn detect_dialect(b: &[u8], forced: Option<u8>) -> (Dialect, &'static [u8]) {
    const CANDS: [u8; 4] = [b';', b',', b'\t', b'|'];
    let head = &b[..b.len().min(256 << 10)];
    // The first line break, outside quotes when the delimiter is known (`delim`): a quoted one is
    // a value's — a CR file whose first title holds a `\n` is still a CR file. None outside them
    // (a stray quote): the first of all, as for raw text (no quotes).
    let breaks = |delim: Option<u8>| -> (u8, &'static [u8]) {
        let first = |x: u8, y: u8| {
            // A quote opens a quoted section only at a field's start (as the scan reads them):
            // a stray one in a title (`5" screen`) opens nothing.
            let (mut inq, mut at_start, mut closed) = (false, true, false);
            let k = delim.and_then(|d| head.iter().position(|&c| {
                let was_closed = std::mem::take(&mut closed);
                if c == b'"' {
                    if inq { inq = false; closed = true; } else if at_start || was_closed { inq = true; }
                } else if !inq && (c == x || c == y) {
                    return true;
                }
                at_start = !inq && (c == b'\n' || c == b'\r' || c == d);
                false
            }));
            // (Past the head when none is in it: a first record of more than 256 KB.)
            k.or_else(|| memchr::memchr2(x, y, b))
        };
        let nl = match first(b'\n', b'\r') {
            Some(k) if b[k] == b'\r' && b.get(k + 1) != Some(&b'\n') => b'\r',
            _ => b'\n',
        };
        let eol: &'static [u8] = match first(b'\n', b'\n') {
            _ if nl == b'\r' => b"\r",
            Some(k) if k > 0 && b[k - 1] == b'\r' => b"\r\n",
            _ => b"\n",
        };
        (nl, eol)
    };
    // The delimiter is looked for on the lines the first break of all tells.
    let (nl, eol) = breaks(None);
    if let Some(d) = forced {
        let (nl, eol) = if d == 0 { (nl, eol) } else { breaks(Some(d)) };
        return (Dialect { delim: d, nl, lines: d == 0 }, eol);
    }
    let mut counts: Vec<[u32; 4]> = Vec::new();
    let mut cur = [0u32; 4];
    let mut inq = false;
    let mut at_start = true;
    // The previous byte closed a quoted section: a quote right after it is `""`, an escaped quote.
    let mut closed = false;
    for &c in head {
        let was_closed = std::mem::take(&mut closed);
        if c == b'"' {
            // Only a quote opening a field opens a quoted section (Papa's rule, roughly).
            if inq { inq = false; closed = true; } else if at_start || was_closed { inq = true; }
        } else if !inq && c == nl {
            counts.push(cur);
            cur = [0; 4];
            if counts.len() >= 200 { break; }
        } else if !inq {
            if let Some(k) = CANDS.iter().position(|&d| d == c) { cur[k] += 1; }
        }
        at_start = !inq && (c == nl || CANDS.contains(&c));
    }
    if cur.iter().any(|&x| x > 0) && counts.len() < 200 { counts.push(cur); }
    let mut best: Option<(f64, u8)> = None;
    for (k, &d) in CANDS.iter().enumerate() {
        let lines = counts.len();
        if lines == 0 { break; }
        if counts[0][k] == 0 { continue; }
        // The count most lines share, not the first line's: a header with one more title
        // than its rows have fields (an export's last column, empty) is still a table.
        let mut seen: Vec<u32> = counts.iter().map(|c| c[k]).filter(|&n| n > 0).collect();
        seen.sort_unstable();
        let (typical, same) = seen.chunk_by(|a, b| a == b).map(|g| (g[0], g.len())).max_by_key(|&(n, len)| (len, n)).unwrap();
        if same * 2 < lines { continue; }    // a comma in prose, not a column separator
        let score = same as f64 / lines as f64 * 1000.0 + typical as f64;
        if best.is_none_or(|(s, _)| score > s) { best = Some((score, d)); }
    }
    let csv = |d: u8| { let (nl, eol) = breaks(Some(d)); (Dialect { delim: d, nl, lines: false }, eol) };
    match best {
        Some((_, d)) => csv(d),
        None if !looks_like_text(head, nl) => csv(b','),
        None => (Dialect { delim: 0, nl, lines: true }, eol),
    }
}

/// With no delimiter: short lines without spaces are a one-column table (a list
/// of codes, of e-mails); prose, code or logs are text.
fn looks_like_text(head: &[u8], nl: u8) -> bool {
    let lines: Vec<&[u8]> = head.split(|&b| b == nl).filter(|l| !l.is_empty()).take(200).collect();
    if lines.is_empty() { return false; }
    let avg = lines.iter().map(|l| l.len()).sum::<usize>() / lines.len();
    let spaced = lines.iter().filter(|l| l.contains(&b' ')).count();
    avg > 40 || spaced * 2 > lines.len()
}

/// A cell's type for the header guess: None empty, else (number or date, text).
fn cell_type(v: &str) -> Option<bool> {
    let s = v.trim();
    if s.is_empty() { return None; }
    // A number or a date starts with a digit, a sign, a decimal mark or a currency.
    if !s.starts_with(|c: char| c.is_ascii_digit() || "+-.,€$£".contains(c)) { return Some(false); }
    Some(crate::text::parse_number(s).is_some() || crate::text::parse_date(s).is_some())
}

/// Whether the first record is a header, as the web app's `looksLikeHeader` decided: each
/// title's type against its column's in the next records (`sample`, up to 5) — a label on
/// top of numbers or dates votes for titles, a number or a date on line 1 for data. When
/// types say nothing (text above text): titles unless mostly empty, repeated, long like
/// sentences, or found again in their own column. A year above numbers that are not years
/// does not vote (1.x read "city;2023;2024" as data).
pub fn guess_header(fields: &[String], sample: &[Vec<String>]) -> bool {
    if fields.is_empty() { return true; }
    let cells: Vec<&str> = fields.iter().map(|c| c.trim()).collect();
    let filled: Vec<&str> = cells.iter().copied().filter(|c| !c.is_empty()).collect();
    if filled.is_empty() { return false; }
    let sample = &sample[..sample.len().min(5)];
    if sample.is_empty() {
        let numeric = filled.iter().filter(|c| cell_type(c) == Some(true)).count();
        return numeric as f64 / filled.len() as f64 <= 0.34;
    }
    // The type most of a column's sample cells share (60 %), if one does.
    let consensus = |i: usize| -> Option<bool> {
        let types: Vec<bool> = sample.iter().filter_map(|r| r.get(i).and_then(|v| cell_type(v))).collect();
        let nums = types.iter().filter(|&&t| t).count();
        let best = nums * 2 > types.len();
        let n = if best { nums } else { types.len() - nums };
        (!types.is_empty() && n as f64 / types.len() as f64 >= 0.6).then_some(best)
    };
    // A year over numbers that are not years ("city;2023;2024" above amounts) says nothing:
    // titles by year are common.
    let year = |v: &str| v.len() == 4 && v.bytes().all(|b| b.is_ascii_digit()) && (1800..=2200).contains(&v.parse::<u32>().unwrap_or(0));
    let years_below = |i: usize| sample.iter().any(|r| r.get(i).is_some_and(|v| year(v.trim())));
    let (mut head, mut data) = (0, 0);
    for (i, c) in cells.iter().enumerate() {
        let (Some(ty), Some(cons)) = (cell_type(c), consensus(i)) else { continue };
        if !ty && cons { head += 1 } else if ty && !(cons && year(c) && !years_below(i)) { data += 1 }
    }
    if head + data > 0 { return head >= data; }
    if filled.len() * 2 < cells.len() { return false; }
    let mut seen = std::collections::HashSet::new();
    if !filled.iter().all(|c| seen.insert(c.to_lowercase())) { return false; }
    if filled.iter().any(|c| c.chars().count() > 60) { return false; }
    // A title rarely repeats as a value of its own column.
    !cells.iter().enumerate().any(|(i, c)| !c.is_empty() && sample.iter().any(|r| r.get(i).is_some_and(|v| v.trim().to_lowercase() == c.to_lowercase())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_guessed_as_the_web_did() {
        let row = |s: &str| s.split(',').map(String::from).collect::<Vec<_>>();
        let rows = |s: &[&str]| s.iter().map(|r| row(r)).collect::<Vec<_>>();
        // A pandas export: the index column has no title.
        assert!(guess_header(&row(",name,amount"), &rows(&["0,Ann,12.5", "1,Bob,3"])));
        // Years as titles over numbers; a repeated title.
        assert!(guess_header(&row("city,2023,2024"), &rows(&["Lyon,12,14", "Paris,3,5"])));
        assert!(!guess_header(&row("Lyon,2023,14"), &rows(&["Paris,2024,5"])));
        assert!(guess_header(&row("name,amount,amount"), &rows(&["Ann,1,2", "Bob,3,4"])));
        // Data on line 1.
        assert!(!guess_header(&row("Ann,12.5,2024-01-02"), &rows(&["Bob,3,2024-02-03"])));
        assert!(!guess_header(&row("1,2,3"), &rows(&["4,5,6"])));
        // Text above text: shape decides.
        assert!(guess_header(&row("first,last"), &rows(&["Ann,Lee", "Bob,Ray"])));
        assert!(!guess_header(&row("Ann,Lee"), &rows(&["Ann,Ray", "Bob,Ray"])));
        assert!(!guess_header(&row("a,a"), &rows(&["x,y"])));
        assert!(!guess_header(&row(",,x"), &rows(&["a,b,c"])));
        // One line only: mostly text is titles.
        assert!(guess_header(&row("name,city"), &[]));
        assert!(!guess_header(&row("12,13,x"), &[]));
    }

    #[test]
    fn dialects() {
        assert_eq!(detect_dialect(b"a;b;c\n1;2,5;3\n", None).0.delim, b';');
        assert_eq!(detect_dialect(b"a,b\r\n\"x;y\",2\r\n", None).0.delim, b',');
        assert_eq!(detect_dialect(b"a,b\r\n1,2\r\n", None).1, b"\r\n");
        assert_eq!(detect_dialect(b"a\tb\n1\t2\n", None).0.delim, b'\t');
        // Escaped quotes inside quoted fields, commas after them: still a wide CSV.
        let head: Vec<String> = (0..200).map(|i| format!("col{i}")).collect();
        let row: Vec<String> = (0..200).map(|i| if i % 3 == 0 { "\"a \"\"quoted\"\" word, with commas\"".to_string() } else { i.to_string() }).collect();
        let wide = format!("{}\n{}\n{}\n", head.join(","), row.join(","), row.join(","));
        let (d, _) = detect_dialect(wide.as_bytes(), None);
        assert!(!d.lines && d.delim == b',');
        assert_eq!(Base::from_bytes(wide.into_bytes(), OpenOptions::default()).width, 200);
        assert_eq!(detect_dialect(b"a;b\n\"x\"\";\"\";2\n\"\"\"y;z\";3\n", None).0.delim, b';');
        let text = "Lorem ipsum dolor sit amet\n".repeat(20);
        assert!(detect_dialect(text.as_bytes(), None).0.lines);
        // One more title than the rows have fields (the last column empty, its tabs dropped).
        let short = format!("Nom\tE-mail\tEnvoi\n{}", "Jean DUPONT\tjd@example.com\n".repeat(20));
        assert_eq!(detect_dialect(short.as_bytes(), None).0.delim, b'\t');
        // Prose whose first line happens to hold a comma stays text.
        let prose = format!("Dear all, hello\n{}", "Lorem ipsum dolor sit amet\n".repeat(20));
        assert!(detect_dialect(prose.as_bytes(), None).0.lines);
    }

    #[test]
    fn latin1_fallback() {
        let b = Base::from_bytes(b"nom;ville\nJos\xE9;N\xEEmes\n".to_vec(), OpenOptions::default());
        assert_eq!(b.enc, Enc::Windows1252);
        let mut f = Vec::new();
        b.fields(1, &mut f);
        assert_eq!(f, vec!["José", "Nîmes"]);
    }

    #[test]
    fn utf16() {
        let mut bytes = vec![0xFF, 0xFE];
        enc::utf8_to_utf16("a,b\r\nÉ,2\r\n", false, &mut bytes);
        let b = Base::from_bytes(bytes, OpenOptions::default());
        assert_eq!(b.enc, Enc::Utf16Le);
        assert!(b.bom);
        let mut f = Vec::new();
        b.fields(1, &mut f);
        assert_eq!(f, vec!["É", "2"]);
    }

    fn tmp(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tenet-base-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn same(a: &Base, b: &Base) {
        assert_eq!((a.n, a.width, a.enc, a.qerr, &a.odd, a.skip, a.bom), (b.n, b.width, b.enc, b.qerr, &b.odd, b.skip, b.bom));
        for i in 0..=a.n { assert_eq!(a.starts.get(i), b.starts.get(i)); }
    }

    #[test]
    fn head_then_complete() {
      // With a UTF-8 BOM the file stays UTF-8 (the BOM decides): the bad byte is U+FFFD.
      for bom in [false, true] {
        let mut bytes = if bom { b"\xEF\xBB\xBFid,name,note\r\n".to_vec() } else { b"id,name,note\r\n".to_vec() };
        for i in 0..60_000 { bytes.extend_from_slice(format!("{i},caf\u{e9},\"a\r\nb\"\r\n").as_bytes()); }
        bytes.extend_from_slice(b"x,\xE9,1,2\r\n");       // a 1252 byte and an odd row, past the head
        let p = tmp("head.csv", &bytes);
        let full = Base::open(&p, OpenOptions::default(), None).unwrap();
        assert_eq!(full.enc, if bom { Enc::Utf8 } else { Enc::Windows1252 });
        let head = Base::open_head(&p, OpenOptions::default()).unwrap();
        assert!(head.partial && head.n > 1000 && head.n < full.n);
        assert_eq!(head.enc, Enc::Utf8);
        for i in 0..=head.n { assert_eq!(head.starts.get(i), full.starts.get(i)); }
        let done = head.complete(OpenOptions::default(), None).unwrap();
        assert!(!done.partial);
        same(&done, &full);
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
      }
        // Small: the head is the whole file.
        let p2 = tmp("small.csv", b"a,b\n1,2\n");
        let h = Base::open_head(&p2, OpenOptions::default()).unwrap();
        assert!(!h.partial);
        assert_eq!(h.n, 2);
        std::fs::remove_dir_all(p2.parent().unwrap()).unwrap();
    }

    #[test]
    #[cfg_attr(windows, ignore = "rewrites in place a file still mapped: Windows forbids it to anyone (as Excel's lock)")]
    fn reopen_reuses_the_bytes() {
        let p = tmp("re.csv", b"\xEF\xBB\xBFa;b,c\n1;2,3\n\"x;y\";4\n");
        let b = Base::open(&p, OpenOptions::default(), None).unwrap();
        for o in [
            OpenOptions { enc: Some(Enc::Windows1252), delim: None },
            OpenOptions { enc: Some(Enc::Utf8), delim: None },
            OpenOptions { enc: None, delim: Some(b',') },
            OpenOptions { enc: Some(Enc::MacRoman), delim: Some(0) },
        ] {
            let r = b.reopen(o, None).unwrap();
            let want = Base::open(&p, o, None).unwrap();
            same(&r, &want);
            assert_eq!(r.dialect.delim, want.dialect.delim);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(&p, b"changed\n").unwrap();
        assert!(b.reopen(OpenOptions::default(), None).is_none());
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }

    #[test]
    fn append_indexes_the_new_lines_only() {
        let p = tmp("log.txt", b"one\ntwo\n\n");
        let o = OpenOptions { enc: None, delim: Some(0) };
        let b = Base::open(&p, o, None).unwrap();
        std::fs::OpenOptions::new().append(true).open(&p).map(|mut f| std::io::Write::write_all(&mut f, b"three\nfour\n")).unwrap().unwrap();
        let a = b.append().unwrap().unwrap();
        same(&a, &Base::open(&p, o, None).unwrap());
        assert_eq!(a.record(4), b"four");
        let csv = Base::open(&p, OpenOptions::default(), None).unwrap();
        assert!(csv.dialect.lines || csv.append().unwrap().is_none());
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }
}
