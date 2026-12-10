//! Compressed files a tab stands on, opened and saved as they are: `.z64` (`z64file`) and `.gz`
//! (`gzfile`). The name decides: what ends in one of them is unpacked whole when opened, and
//! written packed when saved. Everything else in the engine sees the content's bytes.

use crate::{gzfile, z64file};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::AtomicUsize;

pub use z64file::Unpacked;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Z64,
    Gz,
}

impl Kind {
    /// As messages name it.
    pub fn label(self) -> &'static str {
        match self { Kind::Z64 => "z64", Kind::Gz => "gz" }
    }
}

/// `name` without its `.z64` or `.gz`, if it ends in one: `data.csv.z64` → `data.csv`.
pub fn strip(name: &str) -> Option<&str> {
    z64file::strip(name).or_else(|| gzfile::strip(name))
}

/// The name of what the file holds: `dump.sql.gz` → `dump.sql`, any other name as it is.
pub fn inner_name(name: &str) -> &str {
    strip(name).unwrap_or(name)
}

pub fn kind(path: &Path) -> Option<Kind> {
    if z64file::is_z64(path) { Some(Kind::Z64) } else if gzfile::is_gz(path) { Some(Kind::Gz) } else { None }
}

pub fn is_packed(path: &Path) -> bool {
    kind(path).is_some()
}

/// The size of what the file holds (for a `.gz` not written here, an estimate: for progress).
pub fn content_len(path: &Path) -> io::Result<u64> {
    match kind(path) {
        Some(Kind::Gz) => gzfile::content_len(path),
        _ => z64file::content_len(path),
    }
}

/// The first `want` bytes of what the file holds; None when that is all of it.
pub fn head(path: &Path, want: usize) -> io::Result<Option<Vec<u8>>> {
    match kind(path) {
        Some(Kind::Gz) => gzfile::head(path, want),
        _ => z64file::head(path, want),
    }
}

/// The whole content. Progress: bytes unpacked.
pub fn read(path: &Path, progress: Option<&AtomicUsize>) -> io::Result<Unpacked> {
    match kind(path) {
        Some(Kind::Gz) => gzfile::read(path, progress),
        _ => z64file::read(path, progress),
    }
}

/// What a save to a packed name writes through.
pub enum Writer {
    Z64(z64::Writer<File>),
    Gz(gzfile::Writer<File>),
}

impl Write for Writer {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self { Writer::Z64(w) => w.write(b), Writer::Gz(w) => w.write(b) }
    }

    fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
        match self { Writer::Z64(w) => w.write_all(b), Writer::Gz(w) => w.write_all(b) }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self { Writer::Z64(w) => w.flush(), Writer::Gz(w) => w.flush() }
    }
}

/// The writer for `path`, by its name (`is_packed` must hold).
pub fn writer(path: &Path, f: File) -> Writer {
    match kind(path) {
        Some(Kind::Gz) => Writer::Gz(gzfile::writer(f)),
        _ => Writer::Z64(z64file::writer(f)),
    }
}

/// Seals what `writer` wrote and puts it on the disk.
pub fn finish(w: Writer) -> io::Result<()> {
    match w { Writer::Z64(w) => z64file::finish(w), Writer::Gz(w) => gzfile::finish(w) }
}
