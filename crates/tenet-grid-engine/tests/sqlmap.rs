//! A dump's map over a tab's lines: emptying a table's data through it, in a `.sql.gz` saved where
//! it is, leaves a dump that still creates every table.

use tenet_grid_engine::base::{Base, OpenOptions};
use tenet_grid_engine::save::{self, SaveOptions};
use tenet_grid_engine::sqlmap::{self, Part, What};
use tenet_grid_engine::table::{RowMask, Table};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tenet-sqlmap-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn gzip(b: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(b).unwrap();
    e.finish().unwrap()
}

fn gunzip(p: &Path) -> String {
    let mut out = String::new();
    flate2::read::MultiGzDecoder::new(std::fs::File::open(p).unwrap()).read_to_string(&mut out).unwrap();
    out
}

fn raw() -> OpenOptions {
    OpenOptions { delim: Some(0), ..Default::default() }
}

fn dump() -> String {
    let mut s = String::from("-- MySQL dump 10.13  Distrib 8.0.36\n\n/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */;\n/*!50503 SET NAMES utf8mb4 */;\n");
    for t in ["users", "logs", "orders"] {
        s += &format!("\n--\n-- Table structure for table `{t}`\n--\n\nDROP TABLE IF EXISTS `{t}`;\n/*!40101 SET @saved_cs_client     = @@character_set_client */;\nCREATE TABLE `{t}` (\n  `id` int NOT NULL,\n  `v` text\n) ENGINE=InnoDB;\n/*!40101 SET character_set_client = @saved_cs_client */;\n");
        s += &format!("\n--\n-- Dumping data for table `{t}`\n--\n\nLOCK TABLES `{t}` WRITE;\n/*!40000 ALTER TABLE `{t}` DISABLE KEYS */;\n");
        for k in 0..2000 { s += &format!("INSERT INTO `{t}` VALUES ({k},'a;b'),({},'c\\'d');\n", k + 10_000); }
        s += &format!("/*!40000 ALTER TABLE `{t}` ENABLE KEYS */;\nUNLOCK TABLES;\n");
    }
    s += "/*!40101 SET CHARACTER_SET_CLIENT=@OLD_CHARACTER_SET_CLIENT */;\n\n-- Dump completed on 2026-11-10\n";
    s
}

#[test]
fn emptying_a_tables_data_in_a_gz() {
    let d = dir("empty");
    let p = d.join("shop.sql.gz");
    let text = dump();
    std::fs::write(&p, gzip(text.as_bytes())).unwrap();
    let mut t = Table::new(Arc::new(Base::open(&p, raw(), None).unwrap()), None);
    let m = sqlmap::map_of(&t.st, &AtomicBool::new(false), None).unwrap();
    assert_eq!(m.tool, Some("MySQL"));
    assert_eq!(m.tables.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["users", "logs", "orders"]);
    let logs = 1;
    assert_eq!(m.totals(logs).tuples, 4000);
    assert_eq!(m.totals(logs).inserts, 2000);

    let gone: Vec<usize> = m.sections.iter().enumerate().filter(|(_, s)| s.what == What::Table(logs, Part::Data)).map(|(i, _)| i).collect();
    let ranges = m.ranges(gone);
    let ids: Vec<_> = ranges.iter().flat_map(|r| r.clone()).map(|pos| t.st.data_id(pos)).collect();
    t.delete_mask(&RowMask::new(ids));
    let after = sqlmap::map_of(&t.st, &AtomicBool::new(false), None).unwrap();
    assert_eq!(after.sections, m.without(&ranges).sections, "the map moved up is the map read again");
    assert!(!after.totals(logs).data && after.totals(logs).structure);

    let expect = t.st.base.stamp.map(Into::into);
    save::save(&t.st, &p, &SaveOptions::default(), expect, &mut true).unwrap();
    let back = gunzip(&p);
    assert!(!back.contains("INSERT INTO `logs`") && !back.contains("LOCK TABLES `logs`") && !back.contains("Dumping data for table `logs`"));
    assert!(back.contains("CREATE TABLE `logs`"));
    assert_eq!(back.matches("INSERT INTO `users`").count(), 2000);
    assert_eq!(back.matches("INSERT INTO `orders`").count(), 2000);
    assert!(back.ends_with("-- Dump completed on 2026-11-10\n"));
    // Every line not in the section, byte for byte.
    let kept: String = text.split_inclusive('\n').enumerate().filter(|(i, _)| !ranges.iter().any(|r| r.contains(i))).map(|(_, l)| l).collect();
    assert_eq!(back, kept);
    let _ = std::fs::remove_dir_all(&d);
}

/// A real dump's map, printed: `TENET_GRID_DUMP=/path/dump.sql[.gz] cargo test --release --test sqlmap -- --ignored --nocapture`.
#[test]
#[ignore]
fn a_real_dump() {
    let Ok(path) = std::env::var("TENET_GRID_DUMP") else { return };
    let t0 = std::time::Instant::now();
    let t = Table::new(Arc::new(Base::open(Path::new(&path), raw(), None).unwrap()), None);
    let read = t0.elapsed();
    let t1 = std::time::Instant::now();
    let m = sqlmap::map_of(&t.st, &AtomicBool::new(false), None).unwrap();
    let mapped = t1.elapsed();
    println!("{} lines, {} MB: read in {read:.2?}, mapped in {mapped:.2?}; tool {:?}", m.lines, t.st.base.size >> 20, m.tool);
    let ai = sqlmap::auto_increments(&m, |pos| t.st.cell(t.st.data_id(pos), 0));
    println!("AUTO_INCREMENT values in {} tables; first: {:?}", ai.len(), ai.first().map(|x| &x.2));
    let line = |pos: usize| t.st.cell(t.st.data_id(pos), 0);
    let no = AtomicBool::new(false);
    let d = tenet_grid_engine::sqledit::definers(&m, line);
    println!("DEFINER lines: {}; GTID lines: {}", d.changes.len(), tenet_grid_engine::sqledit::without_gtid(&m, line).gone.iter().map(|r| r.len()).sum::<usize>());
    for to in tenet_grid_engine::sqledit::Target::ALL {
        let e = tenet_grid_engine::sqledit::load_in(&m, to, line);
        println!("{}: {} lines rewritten, {} out (first: {:?})", to.label(), e.changes.len(), e.gone.iter().map(|r| r.len()).sum::<usize>(), e.changes.first().map(|x| &x.1));
    }
    let t2 = std::time::Instant::now();
    let smp = tenet_grid_engine::sqledit::sample(&m, 100, line, &no).unwrap();
    println!("sample of 100 rows: {} lines cut, {} ranges gone ({} lines), in {:.2?}", smp.changes.len(), smp.gone.len(), smp.gone.iter().map(|r| r.len()).sum::<usize>(), t2.elapsed());
    if let Some(big) = (0..m.tables.len()).max_by_key(|&k| m.totals(k).data_bytes) {
        let t3 = std::time::Instant::now();
        match tenet_grid_engine::sqledit::extract(&m, big, line, &no) {
            Ok(x) => {
                let back = tenet_grid_engine::sqledit::put_back(&m, big, &x.prefix, &x.tuples, line);
                let same = back.gone.iter().map(|r| r.len()).sum::<usize>() == back.insert.as_ref().map_or(0, |i| i.1.len());
                println!("`{}`: {} rows, {} columns, CSV {} MB, in {:.2?}; written back unchanged: {} INSERT lines for {} (same count: {same})", m.tables[big].name, x.tuples.len(), x.columns.len(), x.csv.len() >> 20, t3.elapsed(), back.insert.as_ref().map_or(0, |i| i.1.len()), back.gone.iter().map(|r| r.len()).sum::<usize>());
                // Byte for byte: the INSERTs rebuilt from the groups as read are the dump's own when they come in the same sizes.
                let orig: Vec<String> = back.gone.iter().flat_map(|r| r.clone()).map(line).collect();
                let rebuilt = back.insert.as_ref().map(|i| i.1.clone()).unwrap_or_default();
                let body = |v: &[String]| v.iter().map(|l| l.strip_prefix(x.prefix.as_str()).unwrap_or(l).trim_end_matches(';').to_string()).collect::<Vec<_>>().join(",");
                println!("the same values, byte for byte: {}", body(&orig) == body(&rebuilt));
            }
            Err(e) => println!("extract failed: {e}"),
        }
    }
    for s in &m.sections {
        let w = match &s.what {
            What::Table(i, p) => format!("{}{} {}{}", m.tables[*i].db.as_deref().map(|d| format!("{d}.")).unwrap_or_default(), m.tables[*i].name, p.label(), if m.tables[*i].view { " (view)" } else { "" }),
            w => format!("{w:?}"),
        };
        println!("{:>9}..{:<9} {:>12} B {:>8} ins {:>10} rows  {w}", s.first, s.end, s.bytes, s.inserts, s.tuples);
    }
}
