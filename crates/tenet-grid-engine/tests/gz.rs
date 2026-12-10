//! `.gz` files opened and saved as they are, as a `.z64` is: the engine sees the content, and
//! what lands on the disk is a gzip file any gzip reader unpacks to exactly what a plain save
//! would write.

use tenet_grid_engine::base::{Base, OpenOptions};
use tenet_grid_engine::save::{self, SaveOptions};
use tenet_grid_engine::table::{RowMask, Table};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tenet-gz-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// As `mysqldump | gzip` gives it: one stream.
fn gzip(b: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(b).unwrap();
    e.finish().unwrap()
}

fn gunzip(p: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::MultiGzDecoder::new(std::fs::File::open(p).unwrap()).read_to_end(&mut out).unwrap();
    out
}

fn open_with(p: &Path, o: OpenOptions) -> Table {
    Table::new(Arc::new(Base::open(p, o, None).unwrap()), None)
}

fn raw() -> OpenOptions {
    OpenOptions { delim: Some(0), ..Default::default() }
}

fn dump(tables: usize, rows: usize) -> Vec<u8> {
    let mut b = b"-- MySQL dump 10.13\n\n/*!40101 SET NAMES utf8mb4 */;\n".to_vec();
    for t in 0..tables {
        b.extend_from_slice(format!("\n--\n-- Table structure for table `t{t}`\n--\n\nDROP TABLE IF EXISTS `t{t}`;\nCREATE TABLE `t{t}` (\n  `id` int NOT NULL,\n  `v` text\n);\n").as_bytes());
        b.extend_from_slice(format!("\nLOCK TABLES `t{t}` WRITE;\n").as_bytes());
        for r in 0..rows { b.extend_from_slice(format!("INSERT INTO `t{t}` VALUES ({r},'l''é {}');\n", r * 7).as_bytes()); }
        b.extend_from_slice(b"UNLOCK TABLES;\n");
    }
    b
}

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn a_dump_opens_as_its_lines() {
    let d = dir("open");
    let p = d.join("dump.sql.gz");
    let b = dump(3, 1000);
    std::fs::write(&p, gzip(&b)).unwrap();
    let t = open_with(&p, raw());
    let base = &t.st.base;
    assert_eq!(base.bytes(), &b[..]);
    assert_eq!(base.size, b.len() as u64);
    assert!(base.is_packed() && !base.mapped() && !base.unfinished());
    assert_eq!(t.st.cell(t.st.data_id(0), 0), "-- MySQL dump 10.13");
    let all: Vec<String> = (0..t.st.len()).map(|i| t.st.cell(t.st.data_id(i), 0)).collect();
    assert!(all.iter().any(|l| l == "/*!40101 SET NAMES utf8mb4 */;"));
    assert_eq!(all.iter().filter(|l| l.starts_with("INSERT INTO `t2`")).count(), 1000);
    assert_eq!(names(&d), ["dump.sql.gz"], "nothing unpacked beside it");
    let _ = std::fs::remove_dir_all(&d);
}

/// Lines deleted, the file saved where it is: a gzip file again, holding the lines left, the
/// original kept as the backup; the base the save gives back reads the new content.
#[test]
fn deleting_lines_and_saving_in_place() {
    let d = dir("save");
    let p = d.join("dump.sql.gz");
    let b = dump(2, 50_000);
    std::fs::write(&p, gzip(&b)).unwrap();
    let mut t = open_with(&p, raw());
    // The first table's INSERTs.
    let ids = (0..t.st.len()).map(|i| t.st.data_id(i)).filter(|&id| t.st.cell(id, 0).starts_with("INSERT INTO `t0`"));
    t.delete_mask(&RowMask::new(ids.collect::<Vec<_>>()));
    let expect = t.st.base.stamp.map(Into::into);
    let mut backed = false;
    let (_, again) = save::save_indexed(&t.st, &p, &SaveOptions::default(), expect, &mut backed).unwrap();
    let text = String::from_utf8(b.clone()).unwrap();
    let want: String = text.split_inclusive('\n').filter(|l| !l.starts_with("INSERT INTO `t0`")).collect();
    assert_eq!(gunzip(&p), want.as_bytes());
    assert!(std::fs::metadata(&p).unwrap().len() < want.len() as u64 / 3, "it is compressed");
    let again = again.expect("the index comes from the save");
    assert!(again.is_packed());
    assert_eq!(again.bytes(), want.as_bytes());
    // Read back from the file: ours now, found member by member.
    let t2 = open_with(&p, raw());
    assert_eq!(t2.st.base.bytes(), want.as_bytes());
    let left = names(&d);
    assert_eq!(left.len(), 2, "{left:?}");
    let bak = d.join(left.iter().find(|n| n.ends_with(".bak")).unwrap());
    assert_eq!(gunzip(&bak), b, "the original, kept");
    let _ = std::fs::remove_dir_all(&d);
}

/// The first rows at once, then the whole: as for a `.z64`.
#[test]
fn a_big_gz_shows_its_head_then_the_whole() {
    let d = dir("head");
    let p = d.join("dump.sql.gz");
    let b = dump(4, 40_000);
    std::fs::write(&p, gzip(&b)).unwrap();
    let head = Base::open_head(&p, raw()).unwrap();
    assert!(head.partial && head.is_packed());
    assert!(head.n > 100);
    let full = head.complete(raw(), None).unwrap();
    assert!(!full.partial);
    assert_eq!(full.bytes(), &b[..]);
    let _ = std::fs::remove_dir_all(&d);
}

/// Save as goes by the name: to `.gz`, from `.gz`.
#[test]
fn save_as_goes_by_the_name() {
    let d = dir("as");
    let (plain, gz, back) = (d.join("a.sql"), d.join("a.sql.gz"), d.join("b.sql"));
    let b = dump(2, 3000);
    std::fs::write(&plain, &b).unwrap();
    let t = open_with(&plain, raw());
    save::save(&t.st, &gz, &SaveOptions::default(), None, &mut true).unwrap();
    assert_eq!(gunzip(&gz), b);
    let t = open_with(&gz, raw());
    save::save(&t.st, &back, &SaveOptions::default(), None, &mut true).unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), b, "from a .gz: the content, not its compressed bytes");
    let _ = std::fs::remove_dir_all(&d);
}

/// A CSV in a `.gz` is a table, read by its content.
#[test]
fn a_csv_gz_is_a_table() {
    let d = dir("csv");
    let p = d.join("t.csv.gz");
    std::fs::write(&p, gzip(b"a;b\n1;2\n3;4\n")).unwrap();
    let t = open_with(&p, OpenOptions::default());
    assert_eq!(t.st.base.dialect.delim, b';');
    assert_eq!(t.st.cell(t.st.data_id(1), 1), "4");
    let _ = std::fs::remove_dir_all(&d);
}
