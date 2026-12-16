//! Historique local (une copie à chaque enregistrement, comme IntelliJ, même sans git) et
//! annotations `git blame`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Copies gardées par fichier, au plus.
const KEEP: usize = 1000;
const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;
/// Conservation : toutes les copies 3 jours, puis la dernière de chaque heure jusqu'à 30 jours,
/// la dernière de chaque jour jusqu'à 90 jours (3 mois) ; au-delà, plus rien.
const ALL_FOR: u64 = 3 * DAY;
const HOURLY_FOR: u64 = 30 * DAY;
const KEEP_FOR: u64 = 90 * DAY;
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
        let ms = now_ms();
        let _ = std::fs::write(dir.join(format!("{ms}.txt")), text);
        let ms_list: Vec<u64> = list.iter().map(|v| v.ms).collect();
        for k in expired(&ms_list, ms) {
            let _ = std::fs::remove_file(&list[k].file);
        }
    });
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Les copies à supprimer (indices dans `ms`, du plus récent au plus ancien) à la date `now`,
/// une copie plus récente venant d'être ajoutée : voir `ALL_FOR`, `HOURLY_FOR`, `KEEP_FOR`.
fn expired(ms: &[u64], now: u64) -> Vec<usize> {
    let mut out = Vec::new();
    // La tranche (heure ou jour) de la dernière copie gardée : une plus ancienne dans la même
    // tranche est en trop.
    let mut last_slot = None;
    let mut kept = 1;
    for (k, &t) in ms.iter().enumerate() {
        let age = now.saturating_sub(t);
        let slot = if age < ALL_FOR {
            None
        } else if age < HOURLY_FOR {
            Some((1, t / HOUR))
        } else {
            Some((2, t / DAY))
        };
        let drop = age >= KEEP_FOR || kept >= KEEP || (slot.is_some() && slot == last_slot);
        if drop {
            out.push(k);
        } else {
            kept += 1;
            last_slot = slot;
        }
    }
    out
}

/// Au démarrage, en tâche de fond : l'historique de tous les fichiers est éclairci (les copies
/// trop vieilles partent), y compris celui des fichiers qu'on n'ouvre plus.
pub fn sweep() {
    std::thread::spawn(|| {
        let Some(root) = crate::platform::state_dir().map(|d| d.join("tenet").join("history")) else { return };
        let now = now_ms();
        for dir in std::fs::read_dir(&root).into_iter().flatten().filter_map(Result::ok) {
            let dir = dir.path();
            let mut list: Vec<(u64, PathBuf)> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter_map(|e| Some((e.file_name().to_string_lossy().strip_suffix(".txt")?.parse().ok()?, e.path())))
                .collect();
            list.sort_by_key(|v| std::cmp::Reverse(v.0));
            let ms: Vec<u64> = list.iter().map(|v| v.0).collect();
            let gone = expired(&ms, now);
            if gone.len() == list.len() {
                let _ = std::fs::remove_dir_all(&dir);
                continue;
            }
            for k in gone {
                let _ = std::fs::remove_file(&list[k].1);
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

    /// 3 jours entiers, puis une par heure, puis une par jour, rien après 90 jours.
    #[test]
    fn keeps_three_months_thinned() {
        // `now` tombe à minuit pile : les paires sont prises au milieu d'une heure et d'un jour,
        // jamais à cheval sur une limite de tranche.
        let now = 1000 * DAY;
        let ms = [
            now - HOUR,                    // gardée (récente)
            now - HOUR - 1,                // gardée (récente)
            now - 4 * DAY - HOUR / 4,      // gardée (dernière de son heure)
            now - 4 * DAY - HOUR / 2,      // même heure : en trop
            now - 40 * DAY - 6 * HOUR,     // gardée (dernière de son jour)
            now - 40 * DAY - 12 * HOUR,    // même jour : en trop
            now - 91 * DAY,                // trop vieille
        ];
        let gone = expired(&ms, now);
        assert_eq!(gone, vec![3, 5, 6]);
    }
}
