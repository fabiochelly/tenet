//! Compressed files a tab stands on, opened and saved as they are: `.gz` (`gzfile`). The name
//! decides: what ends in it is unpacked whole when opened, and written packed when saved.
//! Everything else in the engine sees the content's bytes.
//!
//! Where an unpacked content goes: anonymous memory, when it fits; else an unnamed file, whose
//! pages the system can drop, as it drops a mapped file's. Nothing is left behind either way.

use crate::base::Data;
use crate::gzfile;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Where it does not know the free memory: as much as any machine has to spare.
const MEMORY_UNKNOWN: u64 = 4 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Gz,
}

impl Kind {
    /// As messages name it.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Gz => "gz",
        }
    }
}

/// A file's content, unpacked.
pub struct Unpacked {
    pub data: Data,
    pub size: u64,
    /// The file was cut short: everything it holds up to the cut is here.
    pub unfinished: bool,
}

/// `name` without its `.gz`, if it ends in it: `dump.sql.gz` → `dump.sql`.
pub fn strip(name: &str) -> Option<&str> {
    gzfile::strip(name)
}

/// The name of what the file holds: `dump.sql.gz` → `dump.sql`, any other name as it is.
pub fn inner_name(name: &str) -> &str {
    strip(name).unwrap_or(name)
}

pub fn kind(path: &Path) -> Option<Kind> {
    gzfile::is_gz(path).then_some(Kind::Gz)
}

pub fn is_packed(path: &Path) -> bool {
    kind(path).is_some()
}

/// The size of what the file holds (for a `.gz` not written here, an estimate: for progress).
pub fn content_len(path: &Path) -> io::Result<u64> {
    gzfile::content_len(path)
}

/// The first `want` bytes of what the file holds; None when that is all of it.
pub fn head(path: &Path, want: usize) -> io::Result<Option<Vec<u8>>> {
    gzfile::head(path, want)
}

/// The whole content. Progress: bytes unpacked.
pub fn read(path: &Path, progress: Option<&AtomicUsize>) -> io::Result<Unpacked> {
    gzfile::read(path, progress)
}

/// What a save to a packed name writes through.
pub struct Writer(gzfile::Writer<File>);

impl Write for Writer {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(b)
    }

    fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
        self.0.write_all(b)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// The writer for `path`, by its name (`is_packed` must hold).
pub fn writer(_path: &Path, f: File) -> Writer {
    Writer(gzfile::writer(f))
}

/// Seals what `writer` wrote and puts it on the disk.
pub fn finish(w: Writer) -> io::Result<()> {
    gzfile::finish(w.0)
}

/// Every core: a table is unpacked or written whole, in one go.
pub(crate) fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Whether `size` bytes can be held without pushing the rest of the machine out: the system
/// would swap, and a table's pages cannot be dropped once written to anonymous memory.
pub(crate) fn fits_in_memory(size: u64) -> bool {
    size <= crate::colcache::meminfo().map_or(MEMORY_UNKNOWN, |(_, available)| available / 2)
}

/// Where the unnamed file goes. Beside the file on Linux, where the temporary folder is often
/// memory itself, which is what this avoids.
fn spill_dirs(path: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(target_os = "linux") {
        dirs.extend(path.parent().map(Path::to_path_buf).filter(|d| crate::convert::dir_writable(d)));
    }
    dirs.push(std::env::temp_dir());
    dirs
}

/// A file only this process holds, gone with its last handle (a crash leaves nothing).
pub(crate) fn unnamed_file(path: &Path) -> io::Result<File> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut last = io::Error::other("no folder to unpack to");
    for dir in spill_dirs(path) {
        let tmp = dir.join(format!(".tenet-{}-{}.unpacked", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let mut o = std::fs::OpenOptions::new();
        o.read(true).write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
            const SHARE_ALL: u32 = 7;
            o.custom_flags(FILE_FLAG_DELETE_ON_CLOSE).share_mode(SHARE_ALL);
        }
        match o.open(&tmp) {
            Ok(f) => {
                #[cfg(unix)]
                std::fs::remove_file(&tmp)?;
                return Ok(f);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(inner_name("dump.sql.gz"), "dump.sql");
        assert_eq!(inner_name("a.tsv"), "a.tsv");
        assert_eq!(inner_name("a.csv.z64"), "a.csv.z64", "z64 is no longer a packed name");
        assert!(is_packed(Path::new("/x/a.csv.GZ")));
        assert!(!is_packed(Path::new("/x/a.csv.z64")));
    }

    /// The unnamed file is gone from its folder at once.
    #[test]
    fn unnamed_file_leaves_nothing() {
        let dir = std::env::temp_dir().join(format!("tenet-packfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.csv.gz");
        let mut f = unnamed_file(&path).unwrap();
        f.write_all(b"x").unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "nothing beside the file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
