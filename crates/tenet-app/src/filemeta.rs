//! Taille et date de modification des fichiers, compactes, pour les listes de fichiers
//! (Ctrl-Maj-N, récents) : « 12 Ko » et « 14:32 », « 3 déc. » ou « déc. 2024 ».

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::i18n::t;

/// Taille et date (secondes Unix) de `path`, relues au plus toutes les 5 s par fichier : la liste
/// se redessine à chaque touche, et ses 200 lignes ne coûtent ainsi qu'une fois.
pub fn meta(path: &Path) -> Option<(u64, i64)> {
    static CACHE: Mutex<Option<HashMap<PathBuf, (Instant, Option<(u64, i64)>)>>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap();
    let map = cache.get_or_insert_with(HashMap::new);
    if let Some((at, m)) = map.get(path)
        && at.elapsed().as_secs() < 5
    {
        return *m;
    }
    let m = std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| {
        let secs = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        (m.len(), secs)
    });
    if map.len() > 20_000 {
        map.clear();
    }
    map.insert(path.to_path_buf(), (Instant::now(), m));
    m
}

/// « 0 o », « 812 o », « 12 Ko », « 1,4 Mo » : deux ou trois chiffres au plus.
pub fn size(bytes: u64) -> String {
    let units = [t("o"), t("Ko"), t("Mo"), t("Go"), t("To")];
    if bytes < 1024 {
        return format!("{bytes} {}", units[0]);
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < units.len() {
        v /= 1024.0;
        u += 1;
    }
    let sep = t(",");
    if v < 10.0 { format!("{:.1} {}", v, units[u]).replace('.', sep) } else { format!("{:.0} {}", v, units[u]) }
}

/// Aujourd'hui : « 14:32 » ; cette année : « 3 déc. » ; avant : « déc. 2024 ».
pub fn date(secs: i64) -> String {
    let offset = crate::platform::local_offset_secs();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let (y, m, d) = civil(secs + offset);
    let (ny, nm, nd) = civil(now + offset);
    let month = t(MONTHS[(m - 1) as usize]);
    if (y, m, d) == (ny, nm, nd) {
        let s = (secs + offset).rem_euclid(86_400);
        format!("{:02}:{:02}", s / 3600, s / 60 % 60)
    } else if y == ny {
        // « 3 déc. » ; en anglais « Dec 3 ».
        if crate::i18n::lang() == crate::i18n::Lang::En { format!("{month} {d}") } else { format!("{d} {month}") }
    } else {
        format!("{month} {y}")
    }
}

const MONTHS: [&str; 12] = ["janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.", "déc."];

/// Jour civil (année, mois, jour) d'un instant en secondes (algorithme de H. Hinnant).
fn civil(secs: i64) -> (i64, u32, u32) {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(1_765_324_800), (2025, 12, 10));
        assert_eq!(civil(951_782_400), (2000, 2, 29));
    }

    #[test]
    fn compact_sizes() {
        assert!(size(812).starts_with("812 "));
        assert!(size(12 * 1024).starts_with("12 "));
        assert!(size(1_468_006).starts_with("1"));
    }
}
