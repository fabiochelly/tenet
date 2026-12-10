//! `.gz` files opened and saved as they are, as a `.z64` is (`z64file`): the tab stands on the
//! `.gz`, its content unpacked whole into memory (or an unnamed file past half the memory
//! available), Ctrl+S writes a `.gz` back. Nothing is left beside it.
//!
//! What a save writes is a standard gzip file (gzip, zcat, `mysql < <(zcat …)` read it as any),
//! in members of 4 MiB of content each, packed on every core: several gzip members end to end are
//! one file, by the format's own rule. Each member's header carries its own size in an extra
//! field (`cf`), as BGZF's do: such a file is found member by member at once, and unpacked on
//! every core too. Any other gzip file is unpacked in one stream, on one core: deflate cannot
//! be cut anywhere else. Its size is not known before (the trailer holds it modulo 4 GiB): the
//! content goes to memory while it fits, then to the unnamed file.
//!
//! A `.gz` cut short (a copy that stopped) shows everything it holds up to the cut, and says so.

use crate::base::Data;
use crate::mapguard::Guarded;
use crate::z64file::{fits_in_memory, threads, unnamed_file, Unpacked};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use memmap2::{Mmap, MmapMut};
use rayon::prelude::*;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// The content of one member written. Small enough to fill every core on a file of a few tens
/// of MB; large enough that a member's first 32 KiB, packed without a window, cost nothing.
const MEMBER: usize = 4 << 20;

/// gzip's own default: what `gzip` and `mysqldump | gzip` give, on every core.
const LEVEL: u32 = 6;

/// The extra subfield naming a member's size: ours, as BGZF's is `BC`.
const SUB: [u8; 2] = *b"cf";

/// A member's header as written: 10 bytes, the extra field's length, the subfield (id, length,
/// the member's size).
const HEADER: usize = 10 + 2 + 4 + 4;

/// The CRC and the size, after the deflate data.
const TRAILER: usize = 8;

/// What a member is unpacked into at a time when the content goes to a file: a few hundred
/// members, on every core, then written.
const SPILL_BATCH: usize = 256;

fn strip_any<'a>(name: &'a str, suffix: &str) -> Option<&'a str> {
    let k = name.len().checked_sub(suffix.len()).filter(|&k| k > 0 && name.is_char_boundary(k))?;
    name[k..].eq_ignore_ascii_case(suffix).then(|| &name[..k])
}

/// `name` without its `.gz` (or `.gzip`), if it ends in it: `dump.sql.gz` → `dump.sql`.
pub fn strip(name: &str) -> Option<&str> {
    strip_any(name, ".gz").or_else(|| strip_any(name, ".gzip"))
}

pub fn is_gz(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| strip(n).is_some())
}

fn u16le(b: &[u8]) -> usize {
    u16::from_le_bytes([b[0], b[1]]) as usize
}

fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("not a readable gzip file ({what})"))
}

/// One member as `members` finds it.
#[derive(Clone, Copy, Debug)]
struct Member {
    at: usize,
    len: usize,
    /// Its content's size (the trailer's).
    size: usize,
}

/// The members of a file this module wrote, each found by the size its header names. None for
/// any other gzip file (one member, or members without the size): read as one stream.
fn members(file: &[u8]) -> Option<Vec<Member>> {
    let mut v = Vec::new();
    let mut at = 0;
    while at < file.len() {
        let h = file.get(at..at + HEADER)?;
        if h[..4] != [0x1f, 0x8b, 8, 4] || u16le(&h[10..]) != 8 || h[12..14] != SUB || u16le(&h[14..]) != 4 { return None; }
        let len = u32le(&h[16..]) as usize;
        if len < HEADER + TRAILER || at + len > file.len() { return None; }
        let size = u32le(&file[at + len - 4..]) as usize;
        v.push(Member { at, len, size });
        at += len;
    }
    (!v.is_empty()).then_some(v)
}

/// A member unpacked into `out`, exactly its size, its CRC checked.
fn inflate(member: &[u8], out: &mut [u8]) -> io::Result<()> {
    let body = &member[HEADER..member.len() - TRAILER];
    let crc = u32le(&member[member.len() - TRAILER..]);
    let mut d = Decompress::new(false);
    let mut spare = [0u8; 1];
    // An empty member: a buffer of one byte, which must stay unused.
    let dst: &mut [u8] = if out.is_empty() { &mut spare } else { out };
    let st = d.decompress(body, dst, FlushDecompress::Finish).map_err(|e| bad(&e.to_string()))?;
    if st != Status::StreamEnd || d.total_out() as usize != out.len() || d.total_in() as usize != body.len() {
        return Err(bad("a member does not hold what its header says"));
    }
    if crc32fast::hash(out) != crc { return Err(bad("a member does not match its checksum")); }
    Ok(())
}

/// The file mapped, to read its members (None: empty).
fn map_file(path: &Path) -> io::Result<Option<Guarded>> {
    let f = File::open(path)?;
    if f.metadata()?.len() == 0 { return Ok(None); }
    Guarded::map(&f).map(Some)
}

/// The size of what the file holds: exact for a file of members, else the trailer's, modulo
/// 4 GiB as gzip keeps it, taken up to the file's own size at least (text packs smaller, never
/// larger). For progress, nothing else.
pub fn content_len(path: &Path) -> io::Result<u64> {
    let Some(m) = map_file(path)? else { return Ok(0) };
    if let Some(v) = members(&m) { return Ok(v.iter().map(|x| x.size as u64).sum()); }
    let packed = m.len() as u64;
    let mut size = if m.len() >= 4 { u32le(&m[m.len() - 4..]) as u64 } else { 0 };
    while size < packed { size += 1 << 32; }
    Ok(size)
}

/// The first `want` bytes of what the file holds, only what they need unpacked. None when that
/// is all there is: the file is then read whole at once.
pub fn head(path: &Path, want: usize) -> io::Result<Option<Vec<u8>>> {
    let Some(m) = map_file(path)? else { return Ok(None) };
    let mut buf = Vec::with_capacity(want);
    if let Some(v) = members(&m) {
        let total: usize = v.iter().map(|x| x.size).sum();
        if total <= want { return Ok(None); }
        for x in v {
            let k = buf.len();
            buf.resize(k + x.size, 0);
            inflate(&m[x.at..x.at + x.len], &mut buf[k..])?;
            if buf.len() >= want { break; }
        }
        buf.truncate(want);
        return Ok(Some(buf));
    }
    let mut r = flate2::read::MultiGzDecoder::new(&m[..]).take(want as u64 + 1);
    match r.read_to_end(&mut buf) {
        Ok(_) => {}
        // Cut short within the first bytes: read whole, where it is told.
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(bad(&e.to_string())),
    }
    if buf.len() <= want { return Ok(None); }
    buf.truncate(want);
    Ok(Some(buf))
}

/// Unpacks `path`. Progress: bytes unpacked (for a single stream, its share of the file read,
/// counted in the size `content_len` gives). A member that does not match its checksum is an
/// error: nothing is shown that the file does not hold.
pub fn read(path: &Path, progress: Option<&AtomicUsize>) -> io::Result<Unpacked> {
    unpack(path, progress, |size| !fits_in_memory(size))
}

fn unpack(path: &Path, progress: Option<&AtomicUsize>, spill: impl Fn(u64) -> bool) -> io::Result<Unpacked> {
    let Some(m) = map_file(path)? else {
        // An empty file is no gzip file; shown as the empty text it would unpack to.
        return Ok(Unpacked { data: Data::Owned(Arc::new(Vec::new())), size: 0, unfinished: false });
    };
    let packed = m.len() as u64;
    match members(&m) {
        Some(v) => {
            let size: u64 = v.iter().map(|x| x.size as u64).sum();
            guard_ratio(size, packed)?;
            if size == 0 { return Ok(Unpacked { data: Data::Owned(Arc::new(Vec::new())), size, unfinished: false }); }
            let map = if spill(size) { members_to_file(&m, &v, path, progress)? } else { members_to_memory(&m, &v, size, progress)? };
            Ok(Unpacked { data: Data::Map(Arc::new(Guarded::of(map))), size, unfinished: false })
        }
        None => stream(&m, path, progress, spill),
    }
}

/// Past `packed::RATIO_FROM`, more than `MAX_RATIO` times the file: an archive made to fill the
/// memory or the disk.
fn guard_ratio(size: u64, packed: u64) -> io::Result<()> {
    use crate::convert::packed::{MAX_RATIO, RATIO_FROM};
    if size > RATIO_FROM && size > MAX_RATIO * packed.max(1) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("it decompresses more than {MAX_RATIO} times over: a booby-trapped archive")));
    }
    Ok(())
}

/// Every member right into its place in the pages, on every core.
fn members_to_memory(file: &[u8], v: &[Member], size: u64, progress: Option<&AtomicUsize>) -> io::Result<Mmap> {
    let mut out = MmapMut::map_anon(size as usize)?;
    #[cfg(target_os = "linux")]
    let _ = out.advise(memmap2::Advice::HugePage);
    let mut parts = Vec::with_capacity(v.len());
    let mut rest: &mut [u8] = &mut out;
    for x in v {
        let (a, b) = rest.split_at_mut(x.size);
        parts.push((x, a));
        rest = b;
    }
    parts.into_par_iter().try_for_each(|(x, dst)| {
        inflate(&file[x.at..x.at + x.len], dst)?;
        if let Some(p) = progress { p.fetch_add(x.size, Ordering::Relaxed); }
        Ok::<_, io::Error>(())
    })?;
    out.make_read_only()
}

/// A few hundred members at a time, on every core, then written: never written through a map
/// (a full disk would be a SIGBUS there, an error here).
fn members_to_file(file: &[u8], v: &[Member], path: &Path, progress: Option<&AtomicUsize>) -> io::Result<Mmap> {
    let mut f = unnamed_file(path)?;
    let mut buf = Vec::new();
    for batch in v.chunks(SPILL_BATCH) {
        buf.clear();
        buf.resize(batch.iter().map(|x| x.size).sum(), 0);
        let mut parts = Vec::with_capacity(batch.len());
        let mut rest: &mut [u8] = &mut buf;
        for x in batch {
            let (a, b) = rest.split_at_mut(x.size);
            parts.push((x, a));
            rest = b;
        }
        parts.into_par_iter().try_for_each(|(x, dst)| inflate(&file[x.at..x.at + x.len], dst))?;
        f.write_all(&buf)?;
        if let Some(p) = progress { p.fetch_add(buf.len(), Ordering::Relaxed); }
    }
    // SAFETY: read-only, and no other program can reach a file without a name.
    unsafe { Mmap::map(&f) }
}

/// Counts the packed bytes read, for the progress of a single stream.
struct Counted<'a> {
    rest: &'a [u8],
    read: u64,
}

impl Read for Counted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.rest.read(buf)?;
        self.read += n as u64;
        Ok(n)
    }
}

/// Where a single stream's content goes: memory while it fits, then the unnamed file.
enum Dest {
    Memory(Vec<u8>),
    Spilled(File),
}

/// Any gzip file: one stream (members end to end included), on one core.
fn stream(m: &Guarded, path: &Path, progress: Option<&AtomicUsize>, spill: impl Fn(u64) -> bool) -> io::Result<Unpacked> {
    let packed = m.len() as u64;
    let estimate = content_len(path).unwrap_or(packed).max(1);
    // 64 KiB of packed data at a time: the CRC is checked, and progress counted, as it goes.
    let mut r = flate2::read::MultiGzDecoder::new(BufReader::with_capacity(1 << 16, Counted { rest: &m[..], read: 0 }));
    let mut dest = Dest::Memory(Vec::with_capacity(if spill(estimate) { 0 } else { estimate.min(isize::MAX as u64) as usize }));
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    let mut shown = 0usize;
    let mut unfinished = false;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            // A copy that stopped: everything up to the cut is the file's.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => { unfinished = true; break; }
            Err(e) => return Err(bad(&e.to_string())),
        };
        size += n as u64;
        guard_ratio(size, packed)?;
        match &mut dest {
            Dest::Memory(v) if spill(size) => {
                let mut f = unnamed_file(path)?;
                f.write_all(v)?;
                f.write_all(&buf[..n])?;
                dest = Dest::Spilled(f);
            }
            Dest::Memory(v) => v.extend_from_slice(&buf[..n]),
            Dest::Spilled(f) => f.write_all(&buf[..n])?,
        }
        if let Some(p) = progress {
            let read = r.get_ref().get_ref().read;
            let now = (read as u128 * estimate as u128 / packed as u128) as usize;
            if now > shown { p.fetch_add(now - shown, Ordering::Relaxed); shown = now; }
        }
    }
    if let Some(p) = progress {
        if (estimate as usize) > shown { p.fetch_add(estimate as usize - shown, Ordering::Relaxed); }
    }
    let data = match dest {
        Dest::Memory(mut v) => {
            v.shrink_to_fit();
            Data::Owned(Arc::new(v))
        }
        // SAFETY: read-only, and no other program can reach a file without a name.
        Dest::Spilled(f) => Data::Map(Arc::new(Guarded::of(unsafe { Mmap::map(&f) }?))),
    };
    Ok(Unpacked { data, size, unfinished })
}

/// A member: header (with its size), deflate data, CRC and size.
fn pack(content: &[u8], level: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + content.len() / 3 + 1024);
    out.extend_from_slice(&[0x1f, 0x8b, 8, 4, 0, 0, 0, 0, 0, 255, 8, 0]);
    out.extend_from_slice(&SUB);
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    let mut c = Compress::new(Compression::new(level), false);
    loop {
        if out.capacity() - out.len() < 1024 { out.reserve(out.capacity() / 2 + 1024); }
        let input = &content[c.total_in() as usize..];
        match c.compress_vec(input, &mut out, FlushCompress::Finish) {
            Ok(Status::StreamEnd) => break,
            Ok(_) => {}
            // The input is plain bytes and the buffer grows: zlib cannot refuse them.
            Err(e) => unreachable!("deflate: {e}"),
        }
    }
    out.extend_from_slice(&crc32fast::hash(content).to_le_bytes());
    out.extend_from_slice(&(content.len() as u32).to_le_bytes());
    let len = out.len() as u32;
    out[16..20].copy_from_slice(&len.to_le_bytes());
    out
}

/// What a save writes through: members of `MEMBER` bytes, packed on every core, written in
/// order. `finish` seals it (a file with nothing in it still gets one empty member: an empty
/// file is no gzip file).
pub struct Writer<W: Write> {
    out: W,
    level: u32,
    cur: Vec<u8>,
    batch: Vec<Vec<u8>>,
    threads: usize,
    wrote: bool,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W) -> Writer<W> {
        Writer::with_level(out, LEVEL)
    }

    pub fn with_level(out: W, level: u32) -> Writer<W> {
        Writer { out, level, cur: Vec::with_capacity(MEMBER), batch: Vec::new(), threads: threads(), wrote: false }
    }

    fn flush_batch(&mut self) -> io::Result<()> {
        let level = self.level;
        let packed: Vec<Vec<u8>> = self.batch.par_iter().map(|c| pack(c, level)).collect();
        for p in packed {
            self.out.write_all(&p)?;
            self.wrote = true;
        }
        self.batch.clear();
        Ok(())
    }

    /// Writes what is left, and the empty member of an empty file.
    pub fn finish(&mut self) -> io::Result<()> {
        if !self.cur.is_empty() || (!self.wrote && self.batch.is_empty()) {
            self.batch.push(std::mem::take(&mut self.cur));
        }
        self.flush_batch()?;
        self.out.flush()
    }

    pub fn get_ref(&self) -> &W {
        &self.out
    }
}

impl<W: Write> Write for Writer<W> {
    fn write(&mut self, mut b: &[u8]) -> io::Result<usize> {
        let n = b.len();
        while !b.is_empty() {
            let take = (MEMBER - self.cur.len()).min(b.len());
            self.cur.extend_from_slice(&b[..take]);
            b = &b[take..];
            if self.cur.len() == MEMBER {
                self.batch.push(std::mem::replace(&mut self.cur, Vec::with_capacity(MEMBER)));
                if self.batch.len() >= self.threads.max(2) { self.flush_batch()?; }
            }
        }
        Ok(n)
    }

    /// Members are whole or not written: nothing to push before `finish`.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What a save writes through.
pub fn writer(f: File) -> Writer<File> {
    Writer::new(f)
}

/// Seals what `writer` wrote and puts it on the disk.
pub fn finish(mut w: Writer<File>) -> io::Result<()> {
    w.finish()?;
    w.get_ref().sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("tenet-gzfile-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn body(n: u32) -> Vec<u8> {
        (0..n).flat_map(|i| format!("INSERT INTO `t` VALUES ({i},'row {}');\n", i * 7).into_bytes()).collect()
    }

    fn ours(content: &[u8]) -> Vec<u8> {
        let mut w = Writer::new(Vec::new());
        w.write_all(content).unwrap();
        w.finish().unwrap();
        w.out
    }

    fn theirs(content: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(content).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn names() {
        assert_eq!(strip("dump.sql.gz"), Some("dump.sql"));
        assert_eq!(strip("DUMP.SQL.GZ"), Some("DUMP.SQL"));
        assert_eq!(strip("a.gzip"), Some("a"));
        assert_eq!(strip(".gz"), None);
        assert_eq!(strip("a.sql"), None);
        assert!(is_gz(Path::new("/x/d.sql.gz")));
        assert!(!is_gz(Path::new("/x/gz")));
    }

    /// What a save writes is plain gzip to any reader: one stream of members end to end.
    #[test]
    fn written_reads_back_with_any_gzip_reader() {
        for n in [0, 1, 10, 300_000] {
            let b = body(n);
            let packed = ours(&b);
            let mut back = Vec::new();
            flate2::read::MultiGzDecoder::new(&packed[..]).read_to_end(&mut back).unwrap();
            assert_eq!(back, b, "{n} rows");
            let v = members(&packed).unwrap();
            assert_eq!(v.len(), b.len().div_ceil(MEMBER).max(1));
        }
    }

    /// Ours by members, on every core; theirs as one stream; in memory or in a file: the same bytes.
    #[test]
    fn every_way_gives_the_same_bytes() {
        let d = dir("ways");
        let b = body(400_000);
        for (name, bytes) in [("ours.sql.gz", ours(&b)), ("theirs.sql.gz", theirs(&b))] {
            let path = d.join(name);
            std::fs::write(&path, &bytes).unwrap();
            for spill in [false, true] {
                let p = AtomicUsize::new(0);
                let u = unpack(&path, Some(&p), |_| spill).unwrap();
                assert_eq!(&*u.data, &b[..], "{name}, spilled: {spill}");
                assert_eq!(u.size, b.len() as u64);
                assert!(!u.unfinished);
                assert_eq!(p.load(Ordering::Relaxed), b.len(), "{name}: progress runs to the content's size");
            }
            assert_eq!(content_len(&path).unwrap(), b.len() as u64);
            let h = head(&path, 1 << 20).unwrap().unwrap();
            assert_eq!(h, &b[..1 << 20]);
        }
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2, "nothing beside the files");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Spilling midway: what was in memory goes first to the file, then the rest.
    #[test]
    fn a_stream_spills_midway() {
        let d = dir("mid");
        let b = body(200_000);
        let path = d.join("t.sql.gz");
        std::fs::write(&path, theirs(&b)).unwrap();
        let u = unpack(&path, None, |size| size > 3 << 20).unwrap();
        assert!(matches!(u.data, Data::Map(_)));
        assert_eq!(&*u.data, &b[..]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_small_file_has_no_head() {
        let d = dir("small");
        let path = d.join("t.sql.gz");
        std::fs::write(&path, theirs(b"CREATE TABLE t (a int);\n")).unwrap();
        assert!(head(&path, 1 << 20).unwrap().is_none());
        std::fs::write(&path, ours(b"CREATE TABLE t (a int);\n")).unwrap();
        assert!(head(&path, 1 << 20).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A copy cut short: what it holds up to the cut, told; a damaged one: an error.
    #[test]
    fn cut_short_and_damaged() {
        let d = dir("cut");
        let b = body(200_000);
        let path = d.join("t.sql.gz");
        let full = theirs(&b);
        std::fs::write(&path, &full[..full.len() / 2]).unwrap();
        let u = read(&path, None).unwrap();
        assert!(u.unfinished);
        assert!(u.size > 0 && (u.size as usize) < b.len());
        assert_eq!(&*u.data, &b[..u.size as usize]);

        // Ours cut short is no longer a chain of members: read as one stream, cut short too.
        let mine = ours(&b);
        std::fs::write(&path, &mine[..mine.len() - 100]).unwrap();
        let u = read(&path, None).unwrap();
        assert!(u.unfinished);
        assert_eq!(&*u.data, &b[..u.size as usize]);

        // A byte changed inside a member: its checksum says so.
        let mut bad = ours(&b);
        let k = bad.len() / 2;
        bad[k] ^= 0x55;
        std::fs::write(&path, &bad).unwrap();
        assert!(read(&path, None).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `cat a.gz b.gz`: one file, both contents; ours after theirs is read as one stream.
    #[test]
    fn members_end_to_end() {
        let d = dir("cat");
        let path = d.join("t.sql.gz");
        let mut both = theirs(b"first\n");
        both.extend(ours(b"second\n"));
        std::fs::write(&path, &both).unwrap();
        assert_eq!(&*read(&path, None).unwrap().data, b"first\nsecond\n");
        let mut both = ours(b"first\n");
        both.extend(ours(b"second\n"));
        std::fs::write(&path, &both).unwrap();
        assert_eq!(&*read(&path, None).unwrap().data, b"first\nsecond\n");
        let _ = std::fs::remove_dir_all(&d);
    }
}
