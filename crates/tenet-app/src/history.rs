//! Historique local (une copie à chaque enregistrement, comme IntelliJ, même sans git) et
//! annotations `git blame`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Copies gardées par fichier.
const KEEP: usize = 200;
/// Au-delà, pas de copie (fichiers générés, gros jeux de données).
const MAX_BYTES: usize = 2 << 20;

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn dir_of(path: &Path) -> Option<PathBuf> {
    Some(crate::platform::state_dir()?.join("tenet").join("history").join(format!("{:016x}", fnv(&path.to_string_lossy()))))
}

/// Une version : fichier de la copie, date (ms depuis 1970).
pub struct Version {
    pub file: PathBuf,
    pub ms: u64,
}

/// Les versions d'un fichier, la plus récente d'abord.
pub fn versions(path: &Path) -> Vec<Version> {
    let Some(dir) = dir_of(path) else { return Vec::new() };
    let mut v: Vec<Version> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let ms = name.strip_suffix(".txt")?.parse().ok()?;
            Some(Version { file: e.path(), ms })
        })
        .collect();
    v.sort_by_key(|v| std::cmp::Reverse(v.ms));
    v
}

/// Garde une copie de ce qui vient d'être enregistré (sauf si rien n'a changé depuis la
/// dernière), en tâche de fond.
pub fn record(path: &Path, text: String) {
    if text.len() > MAX_BYTES {
        return;
    }
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let Some(dir) = dir_of(&path) else { return };
        let list = versions(&path);
        if list.first().and_then(|v| std::fs::read_to_string(&v.file).ok()).as_deref() == Some(text.as_str()) {
            return;
        }
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let _ = std::fs::write(dir.join("path"), path.to_string_lossy().as_bytes());
        let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let _ = std::fs::write(dir.join(format!("{ms}.txt")), text);
        for old in list.iter().skip(KEEP - 1) {
            let _ = std::fs::remove_file(&old.file);
        }
    });
}

/// Un commit vient d'être fait (HEAD est passé de `old` à `new`) : l'historique local des
/// fichiers qu'il contient repart de zéro (git a pris le relais).
pub fn clear_committed(root: &Path, old: &str, new: &str) {
    let (root, old, new) = (root.to_path_buf(), old.to_string(), new.to_string());
    std::thread::spawn(move || {
        let out = crate::platform::command("git").arg("-C").arg(&root).args(["diff", "--name-only", "--relative", &old, &new]).output();
        let Ok(out) = out else { return };
        if !out.status.success() {
            return;
        }
        for rel in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(dir) = dir_of(&root.join(rel)) {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    });
}

/// Date locale approximative (UTC + décalage du système non connu sans dépendance : on lit
/// `date +%z` une fois) au format « 09/12/26 14:05 ».
pub fn format_ms(ms: u64, with_time: bool) -> String {
    let offset = local_offset_secs();
    let secs = (ms / 1000) as i64 + offset;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    if with_time { format!("{d:02}/{m:02}/{:02} {:02}:{:02}", y % 100, rem / 3600, rem % 3600 / 60) } else { format!("{d:02}/{m:02}/{:02}", y % 100) }
}

fn local_offset_secs() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(crate::platform::local_offset_secs)
}

/// Jours depuis 1970 → (année, mois, jour) (algorithme de Howard Hinnant).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Annotations d'un fichier enregistré : une étiquette par ligne (« 09/12/26 Fabio »), vide
/// pour les lignes pas encore validées. Calculées en tâche de fond.
pub type Blame = Arc<Mutex<Option<Result<Arc<Vec<String>>, String>>>>;

/// `contents` : le texte en cours d'édition (pas encore enregistré), annoté à la place du fichier
/// sur le disque ; ses lignes nouvelles restent sans étiquette.
pub fn blame(ctx: &egui::Context, root: &Path, path: &Path, contents: Option<String>) -> Blame {
    let slot: Blame = Arc::new(Mutex::new(None));
    let (s, ctx, root, path) = (slot.clone(), ctx.clone(), root.to_path_buf(), path.to_path_buf());
    std::thread::spawn(move || {
        use std::io::Write;
        let mut cmd = crate::platform::command("git");
        cmd.arg("-C").arg(&root).args(["blame", "--line-porcelain"]);
        if contents.is_some() {
            cmd.args(["--contents", "-"]);
        }
        cmd.arg("--").arg(&path).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
        let out = cmd.spawn().and_then(|mut child| {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(contents.unwrap_or_default().as_bytes());
            }
            child.wait_with_output()
        });
        let res = match out {
            Ok(o) if o.status.success() => Ok(Arc::new(parse_blame(&String::from_utf8_lossy(&o.stdout)))),
            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("git blame").to_string()),
            Err(e) => Err(e.to_string()),
        };
        *s.lock().unwrap() = Some(res);
        ctx.request_repaint();
    });
    slot
}

fn parse_blame(out: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let (mut author, mut time, mut uncommitted) = (String::new(), 0u64, false);
    for l in out.lines() {
        if let Some(a) = l.strip_prefix("author ") {
            author = a.to_string();
        } else if let Some(t) = l.strip_prefix("author-time ") {
            time = t.parse().unwrap_or(0);
        } else if l.len() > 40 && l.as_bytes()[..40].iter().all(|b| b.is_ascii_hexdigit()) {
            uncommitted = l.starts_with("0000000000000000000000000000000000000000");
        } else if l.starts_with('\t') {
            let first = author.split_whitespace().next().unwrap_or("").to_string();
            lines.push(if uncommitted { String::new() } else { format!("{} {}", format_ms(time * 1000, false), first) });
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blame_survives_accents_at_byte_40() {
        // « summary » dont le 40e octet tombe au milieu d'un « é » : plantait le fil.
        let out = "0123456789012345678901234567890123456789 1 1 1\nauthor Fabio\nauthor-time 0\nsummary xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxé\n\tligne\n";
        assert_eq!(parse_blame(out).len(), 1);
    }

    #[test]
    fn dates_and_blame() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_431), (2025, 12, 9));
        let out = "0123456789012345678901234567890123456789 1 1 1\nauthor Ada Lovelace\nauthor-time 1765238400\n\tline one\n";
        let b = parse_blame(out);
        assert_eq!(b.len(), 1);
        assert!(b[0].ends_with(" Ada"));
    }
}
