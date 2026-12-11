//! Un fichier d'une archive zip ouvert pour de vrai : extrait dans un dossier temporaire, ouvert
//! comme n'importe quel fichier ; enregistré, il peut être remis dans l'archive. L'archive est
//! alors réécrite à côté (les autres entrées recopiées telles quelles, sans recompression) puis
//! remplace l'originale d'un coup : interrompue, l'opération ne laisse jamais d'archive à moitié
//! écrite.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::i18n::tr;

/// Au-delà, l'entrée n'est pas extraite (une bombe de décompression remplirait le disque).
const MAX_ENTRY: u64 = 1 << 30;

/// Les morceaux d'un nom d'entrée, s'il reste dans son dossier : ni chemin absolu, ni « .. »,
/// ni lecteur Windows.
fn safe_parts(entry: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = entry.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".").collect();
    let bad = |p: &&str| *p == ".." || p.contains(':') || p.contains('\0');
    (!parts.is_empty() && !parts.iter().any(bad)).then_some(parts)
}

/// Le dossier temporaire d'une archive : un par archive (son chemin haché), pour que deux
/// archives qui contiennent le même nom ne se mélangent pas.
fn temp_dir_for(zip: &Path) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    zip.hash(&mut h);
    let stem = zip.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let stem: String = stem.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' }).take(40).collect();
    std::env::temp_dir().join("tenet-zip").join(format!("{stem}-{:016x}", h.finish()))
}

/// Où l'entrée est (ou sera) extraite.
pub fn temp_path(zip: &Path, entry: &str) -> Option<PathBuf> {
    let parts = safe_parts(entry)?;
    let mut p = temp_dir_for(zip);
    p.extend(parts);
    Some(p)
}

/// Extrait l'entrée dans le dossier temporaire et renvoie son chemin.
pub fn extract(zip: &Path, entry: &str) -> Result<PathBuf, String> {
    let dest = temp_path(zip, entry).ok_or_else(|| tr!("Nom d'entrée refusé : {}", entry))?;
    let file = std::fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    let mut f = archive.by_name(entry).map_err(|e| e.to_string())?;
    if f.size() > MAX_ENTRY {
        return Err(tr!("Entrée trop grosse ({}).", crate::filemeta::size(f.size())));
    }
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = dest.with_extension("tenet-part");
    let mut out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    // Borné : une archive qui ment sur la taille de l'entrée ne va pas plus loin.
    let copied = std::io::copy(&mut (&mut f).take(MAX_ENTRY + 1), &mut out).map_err(|e| e.to_string())?;
    if copied > MAX_ENTRY {
        let _ = std::fs::remove_file(&tmp);
        return Err(crate::i18n::t("Entrée trop grosse.").to_string());
    }
    drop(out);
    std::fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Remet le contenu de `file` dans l'entrée `entry` de l'archive (créée si elle n'y est pas).
pub fn put_back(zip: &Path, entry: &str, file: &Path) -> Result<(), String> {
    let data = std::fs::read(file).map_err(|e| e.to_string())?;
    let input = std::fs::File::open(zip).map_err(|e| e.to_string())?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(input)).map_err(|e| e.to_string())?;
    let name = zip.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = zip.with_file_name(format!(".{name}.tenet-tmp"));
    let result = (|| -> Result<(), String> {
        let out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut writer = zip::ZipWriter::new(std::io::BufWriter::new(out));
        writer.set_raw_comment(archive.comment().to_vec().into_boxed_slice()).map_err(|e| e.to_string())?;
        let now = zip::DateTime::default_for_write();
        let write_entry = |writer: &mut zip::ZipWriter<_>, method: zip::CompressionMethod, mode: Option<u32>| -> Result<(), String> {
            let mut opts = zip::write::SimpleFileOptions::default().compression_method(method).last_modified_time(now).large_file(data.len() as u64 >= u32::MAX as u64);
            if let Some(m) = mode {
                opts = opts.unix_permissions(m);
            }
            writer.start_file(entry, opts).map_err(|e| e.to_string())?;
            writer.write_all(&data).map_err(|e| e.to_string())
        };
        let mut replaced = false;
        for i in 0..archive.len() {
            let f = archive.by_index_raw(i).map_err(|e| e.to_string())?;
            if f.name().is_ok_and(|n| n == entry) {
                // Même méthode qu'avant (stockée ou compressée) : un mimetype d'epub reste stocké.
                let method = if f.compression() == zip::CompressionMethod::Stored { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated };
                let mode = f.unix_mode();
                drop(f);
                write_entry(&mut writer, method, mode)?;
                replaced = true;
            } else {
                writer.raw_copy_file(f).map_err(|e| e.to_string())?;
            }
        }
        if !replaced {
            write_entry(&mut writer, zip::CompressionMethod::Deflated, None)?;
        }
        let out = writer.finish().map_err(|e| e.to_string())?;
        let out = out.into_inner().map_err(|e| e.to_string())?;
        out.sync_all().map_err(|e| e.to_string())?;
        if let Ok(meta) = std::fs::metadata(zip) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, zip).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// Le contenu d'une entrée (tests).
#[cfg(test)]
fn read_entry(zip: &Path, entry: &str) -> Vec<u8> {
    let mut a = zip::ZipArchive::new(std::fs::File::open(zip).unwrap()).unwrap();
    let mut v = Vec::new();
    a.by_name(entry).unwrap().read_to_end(&mut v).unwrap();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_zip(path: &Path) {
        let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        w.start_file("mimetype", stored).unwrap();
        w.write_all(b"application/epub+zip").unwrap();
        w.add_directory("dir/", zip::write::SimpleFileOptions::default()).unwrap();
        w.start_file("dir/a.txt", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(b"hello\n").unwrap();
        w.start_file("b.bin", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(&[0u8, 1, 2, 3]).unwrap();
        w.set_comment("note").unwrap();
        w.finish().unwrap();
    }

    #[test]
    fn names_that_escape_are_refused() {
        assert!(safe_parts("../etc/passwd").is_none());
        assert!(safe_parts("a/../../x").is_none());
        assert!(safe_parts("C:/x").is_none());
        assert!(safe_parts("").is_none());
        assert_eq!(safe_parts("/abs/x.txt"), Some(vec!["abs", "x.txt"]));
        assert_eq!(safe_parts("./a//b.txt"), Some(vec!["a", "b.txt"]));
    }

    #[test]
    fn extract_edit_put_back() {
        let dir = std::env::temp_dir().join(format!("tenet-zipedit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("t.zip");
        make_zip(&zip);
        let tmp = extract(&zip, "dir/a.txt").unwrap();
        assert_eq!(std::fs::read(&tmp).unwrap(), b"hello\n");
        std::fs::write(&tmp, "bonjour\n").unwrap();
        put_back(&zip, "dir/a.txt", &tmp).unwrap();
        assert_eq!(read_entry(&zip, "dir/a.txt"), b"bonjour\n");
        // Le reste intact, dans le même ordre ; le mimetype toujours stocké ; le commentaire gardé.
        let mut a = zip::ZipArchive::new(std::fs::File::open(&zip).unwrap()).unwrap();
        let names: Vec<String> = (0..a.len()).map(|i| a.by_index(i).unwrap().name().unwrap().to_string()).collect();
        assert_eq!(names, ["mimetype", "dir/", "dir/a.txt", "b.bin"]);
        assert_eq!(a.by_name("mimetype").unwrap().compression(), zip::CompressionMethod::Stored);
        assert_eq!(a.comment(), b"note");
        drop(a);
        assert_eq!(read_entry(&zip, "b.bin"), [0, 1, 2, 3]);
        assert!(!dir.join(".t.zip.tenet-tmp").exists());
        // Une archive illisible : rien n'est touché.
        std::fs::write(dir.join("bad.zip"), b"PK\x03\x04 pas une archive").unwrap();
        assert!(put_back(&dir.join("bad.zip"), "x", &tmp).is_err());
        assert_eq!(std::fs::read(dir.join("bad.zip")).unwrap(), b"PK\x03\x04 pas une archive");
        assert!(extract(&zip, "absent.txt").is_err());
        let _ = std::fs::remove_dir_all(temp_dir_for(&zip));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
