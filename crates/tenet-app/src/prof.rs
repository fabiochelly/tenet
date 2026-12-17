//! Mesure du temps passé par image, par étape (diagnostic). TENET_PROFILE=1 affiche sur la
//! sortie d'erreur le détail des images de plus de 4 ms ; TENET_PROFILE=all, de toutes.
//! Sans la variable, rien n'est affiché.
//!
//! Chien de garde, toujours actif (TENET_WATCHDOG=0 l'éteint) : chaque image de l'application
//! est chronométrée par étape ; une image de plus de 16 ms est notée dans slow.log (dossier de
//! données), avec ses étapes et ce qui était à l'écran. Un fil surveille aussi les images qui
//! ne finissent pas : bloquée plus d'une seconde, l'étape en cours est notée. L'écriture se fait
//! sur un autre fil ; le coût par image est de quelques lectures d'horloge.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Au-delà, une image est notée (une image à 60 Hz dure 16,7 ms).
pub const SLOW_US: u64 = 16_000;

pub fn watchdog_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("TENET_WATCHDOG").map_or(true, |v| v != "0"))
}

/// Le journal des lenteurs.
pub fn slow_log_path() -> std::path::PathBuf {
    crate::platform::data_dir().join("slow.log")
}

/// Heure de référence du chien de garde.
fn epoch() -> Instant {
    static E: OnceLock<Instant> = OnceLock::new();
    *E.get_or_init(Instant::now)
}

/// Début de l'image en cours (ms depuis `epoch` + 1), 0 hors image.
static BUSY_SINCE: AtomicU64 = AtomicU64::new(0);
/// La dernière étape finie de l'image en cours.
static STEP: Mutex<&'static str> = Mutex::new("début");

/// Ajoute une entrée au journal, sur le fil d'écriture (créé au premier besoin). Au-delà de
/// 512 Ko, le journal passe en slow.log.1 (l'ancien est écrasé).
pub fn slow_log(entry: String) {
    static TX: Mutex<Option<Sender<String>>> = Mutex::new(None);
    let mut tx = TX.lock().unwrap_or_else(|e| e.into_inner());
    if tx.is_none() {
        let (sender, rx) = std::sync::mpsc::channel::<String>();
        let spawned = std::thread::Builder::new().name("tenet-slow-log".into()).spawn(move || {
            use std::io::Write;
            for entry in rx {
                let path = slow_log_path();
                let _ = std::fs::create_dir_all(crate::platform::data_dir());
                if std::fs::metadata(&path).is_ok_and(|m| m.len() > 512 << 10) {
                    let _ = std::fs::rename(&path, path.with_extension("log.1"));
                }
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                    let _ = f.write_all(entry.as_bytes());
                }
            }
        });
        if spawned.is_err() {
            return;
        }
        *tx = Some(sender);
    }
    if let Some(tx) = tx.as_ref() {
        let _ = tx.send(entry);
    }
}

/// L'heure locale lisible, pour le journal.
fn now_text() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    format!("{} UTC {h:02}:{m:02}:{s:02}", days_to_date(secs / 86400))
}

fn days_to_date(days: u64) -> String {
    // Algorithme de Howard Hinnant (jours depuis 1970 → date civile).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Le fil qui surveille les images bloquées : une ligne à 1 s, 5 s, 30 s, puis toutes les
/// minutes, tant que la même image n'a pas fini.
fn start_hang_watch() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("tenet-watchdog".into()).spawn(|| {
            let mut reported: (u64, u64) = (0, 0);
            loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let since = BUSY_SINCE.load(Ordering::Relaxed);
                if since == 0 {
                    continue;
                }
                let now = epoch().elapsed().as_millis() as u64 + 1;
                let stuck = now.saturating_sub(since);
                let level = match stuck {
                    s if s >= 60_000 => 3 + s / 60_000,
                    s if s >= 30_000 => 3,
                    s if s >= 5_000 => 2,
                    s if s >= 1_000 => 1,
                    _ => 0,
                };
                if level > 0 && reported != (since, level) && (reported.0 != since || level > reported.1) {
                    reported = (since, level);
                    let step = *STEP.lock().unwrap_or_else(|e| e.into_inner());
                    slow_log(format!("--- {} · image BLOQUÉE depuis {:.1} s, après l'étape « {step} »\n", now_text(), stuck as f64 / 1000.0));
                }
            }
        });
    });
}

/// 0 : désactivé ; sinon le seuil d'affichage en microsecondes.
fn threshold() -> Option<u64> {
    static T: OnceLock<Option<u64>> = OnceLock::new();
    *T.get_or_init(|| match std::env::var("TENET_PROFILE").ok()?.as_str() {
        "" | "0" => None,
        "all" => Some(0),
        v => Some(v.parse::<u64>().ok().filter(|&n| n > 1).map_or(4000, |ms| ms * 1000)),
    })
}

/// Une ligne de mesure, avec l'heure (ms depuis la première mesure) : les étapes d'un Ctrl-clic
/// ou d'une ouverture se suivent d'une ligne à l'autre.
pub fn log(line: &str) {
    static START: OnceLock<Instant> = OnceLock::new();
    let t = START.get_or_init(Instant::now).elapsed().as_millis();
    eprintln!("[profil +{t} ms] {line}");
}

pub fn enabled() -> bool {
    threshold().is_some()
}

/// Les étapes d'une image.
pub struct Frame {
    start: Instant,
    /// Temps de processeur du fil au début (une machine chargée allonge l'heure, pas lui).
    cpu: f64,
    last: Instant,
    steps: Vec<(&'static str, u64)>,
    /// Banc d'essai : le temps de processeur de chaque étape (µs), et la dernière lecture.
    #[cfg(test)]
    cpu_steps: (Vec<(&'static str, u64)>, f64),
    /// Image surveillée par le chien de garde (celle de l'application, pas les sous-mesures).
    watched: bool,
}

impl Frame {
    pub fn new() -> Option<Self> {
        // Banc d'essai (TENET_BENCH_STEPS) : les sous-mesures (l'éditeur…) s'ajoutent aux étapes
        // de l'image.
        #[cfg(test)]
        let on = enabled() || std::env::var_os("TENET_BENCH_STEPS").is_some();
        #[cfg(not(test))]
        let on = enabled();
        on.then(|| {
            let now = Instant::now();
            Self { start: now, cpu: thread_cpu_ms(), last: now, steps: Vec::new(), #[cfg(test)] cpu_steps: (Vec::new(), bench_base()), watched: false }
        })
    }

    /// L'image de l'application : mesurée même sans TENET_PROFILE, pour le chien de garde.
    pub fn watch() -> Option<Self> {
        if !watchdog_on() {
            return Self::new();
        }
        start_hang_watch();
        let now = Instant::now();
        BUSY_SINCE.store(now.duration_since(epoch()).as_millis() as u64 + 1, Ordering::Relaxed);
        *STEP.lock().unwrap_or_else(|e| e.into_inner()) = "début";
        Some(Self { start: now, cpu: thread_cpu_ms(), last: now, steps: Vec::with_capacity(32), #[cfg(test)] cpu_steps: (Vec::new(), bench_base()), watched: true })
    }

    /// Fin d'une étape.
    pub fn mark(&mut self, label: &'static str) {
        let now = Instant::now();
        self.steps.push((label, (now - self.last).as_micros() as u64));
        self.last = now;
        #[cfg(test)]
        {
            // TENET_BENCH_STEPS=faults : les défauts de page du fil (en « µs » : un par unité) ;
            // =instr : les milliers d'instructions exécutées (en « µs »).
            let cpu = bench_base();
            self.cpu_steps.0.push((label, ((cpu - self.cpu_steps.1) * 1000.0).round() as u64));
            self.cpu_steps.1 = cpu;
        }
        if self.watched {
            *STEP.lock().unwrap_or_else(|e| e.into_inner()) = label;
        }
    }

    /// Fin de l'image surveillée : lente, elle est notée avec `context` (ce qui était à l'écran,
    /// calculé seulement alors).
    pub fn finish_watched(self, what: &str, frame_nr: u64, context: impl FnOnce() -> String) {
        BUSY_SINCE.store(0, Ordering::Relaxed);
        #[cfg(test)]
        if self.watched {
            // TENET_BENCH_STEPS=cpu (ou faults) : le temps de processeur (les défauts de page)
            // plutôt que l'heure.
            let cpu = std::env::var("TENET_BENCH_STEPS").is_ok_and(|v| v == "cpu" || v == "faults" || v == "instr");
            let mut steps = if cpu { self.cpu_steps.0.clone() } else { self.steps.clone() };
            steps.extend(std::mem::take(&mut *SUB_STEPS.lock().unwrap_or_else(|e| e.into_inner())));
            *LAST_STEPS.lock().unwrap_or_else(|e| e.into_inner()) = steps;
        }
        let total = self.start.elapsed().as_micros() as u64;
        // Les toutes premières images (création de la fenêtre, polices) ne disent rien.
        if self.watched && total >= SLOW_US && frame_nr > 3 {
            let cpu = thread_cpu_ms() - self.cpu;
            let mut steps = self.steps.clone();
            steps.sort_by(|a, b| b.1.cmp(&a.1));
            let detail: Vec<String> = steps.iter().filter(|s| s.1 >= 500).map(|(l, us)| format!("{l} {:.1}", *us as f64 / 1000.0)).collect();
            slow_log(format!("--- {} · {what} n° {frame_nr} : {:.1} ms (processeur {:.1} ms)\n    étapes : {}\n    écran : {}\n", now_text(), total as f64 / 1000.0, cpu, detail.join(", "), context()));
        }
        if enabled() {
            self.finish(what);
        }
    }

    pub fn finish(self, what: &str) {
        #[cfg(test)]
        if !self.watched && std::env::var_os("TENET_BENCH_STEPS").is_some() {
            let cpu = std::env::var("TENET_BENCH_STEPS").is_ok_and(|v| v == "cpu" || v == "faults" || v == "instr");
            SUB_STEPS.lock().unwrap_or_else(|e| e.into_inner()).extend(if cpu { self.cpu_steps.0.iter().copied() } else { self.steps.iter().copied() }.collect::<Vec<_>>());
        }
        let total = self.start.elapsed().as_micros() as u64;
        if threshold().is_some_and(|t| total >= t) {
            let detail: Vec<String> = self.steps.iter().filter(|s| s.1 >= 100).map(|(l, us)| format!("{l} {:.1}", *us as f64 / 1000.0)).collect();
            crate::prof::log(&format!("{what} {:.1} ms (processeur {:.1} ms) : {}", total as f64 / 1000.0, thread_cpu_ms() - self.cpu, detail.join(", ")));
        }
    }
}

/// Les étapes de la dernière image surveillée (banc d'essai : temps par étape).
#[cfg(test)]
pub(crate) static LAST_STEPS: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

/// Les étapes des sous-mesures de l'image en cours (banc d'essai), ajoutées à `LAST_STEPS`.
#[cfg(test)]
static SUB_STEPS: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

/// Banc d'essai : le point de départ des mesures par étape (processeur ou défauts de page).
#[cfg(test)]
fn bench_base() -> f64 {
    match std::env::var("TENET_BENCH_STEPS").as_deref() {
        Ok("faults") => thread_faults() as f64 / 1000.0,
        Ok("instr") => thread_instructions() as f64 / 1e6,
        _ => thread_cpu_ms(),
    }
}

/// Banc d'essai : les instructions exécutées par le fil courant (espace utilisateur), d'après
/// les compteurs du processeur — la mesure stable sur une machine chargée. Un compteur par type
/// de cœur (processeurs hybrides : `cpu_core` et `cpu_atom`), additionnés ; 0 si le noyau les
/// refuse (`perf_event_paranoid`).
/// [`thread_instructions`] en nombre à virgule (les bancs y ajoutent une retenue d'une image
/// à l'autre).
#[cfg(test)]
pub(crate) fn thread_instr() -> f64 {
    thread_instructions() as f64
}

#[cfg(test)]
pub(crate) fn thread_instructions() -> u64 {
    thread_local! {
        static FDS: Vec<i32> = {
            let pmus: Vec<u64> = ["cpu", "cpu_core", "cpu_atom"].iter().filter_map(|d| std::fs::read_to_string(format!("/sys/bus/event_source/devices/{d}/type")).ok()?.trim().parse().ok()).collect();
            pmus.into_iter()
                .filter_map(|pmu| {
                    // perf_event_attr : type PERF_TYPE_HARDWARE (0), taille, config (type du cœur
                    // << 32 | PERF_COUNT_HW_INSTRUCTIONS), drapeaux exclude_kernel et exclude_hv.
                    let mut attr = [0u8; 128];
                    attr[4..8].copy_from_slice(&128u32.to_ne_bytes());
                    attr[8..16].copy_from_slice(&((pmu << 32) | 1).to_ne_bytes());
                    attr[40..48].copy_from_slice(&((1u64 << 5) | (1u64 << 6)).to_ne_bytes());
                    // SAFETY: `attr` vit le temps de l'appel ; le noyau ne fait que le lire.
                    let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, attr.as_ptr(), 0, -1, -1, 0u64) } as i32;
                    (fd >= 0).then_some(fd)
                })
                .collect()
        };
    }
    FDS.with(|fds| {
        fds.iter()
            .map(|fd| {
                let mut v = 0u64;
                // SAFETY: lit 8 octets dans `v`, sur la pile.
                unsafe { libc::read(*fd, &mut v as *mut u64 as *mut libc::c_void, 8) };
                v
            })
            .sum()
    })
}

/// Banc d'essai : les défauts de page (mineurs et majeurs) du fil courant.
#[cfg(test)]
pub(crate) fn thread_faults() -> u64 {
    // SAFETY: rusage est une structure C d'entiers, valide remplie de zéros ; getrusage écrit
    // dans `u`, sur la pile.
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut u) };
    (u.ru_minflt + u.ru_majflt) as u64
}

/// Banc d'essai : la dernière étape finie de l'image en cours (None hors image).
#[cfg(test)]
pub(crate) fn current_step() -> Option<&'static str> {
    (BUSY_SINCE.load(Ordering::Relaxed) != 0).then(|| *STEP.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Fin d'une étape, si la mesure est active.
pub fn mark(f: &mut Option<Frame>, label: &'static str) {
    if let Some(f) = f {
        f.mark(label);
    }
}

/// Mesure une opération ponctuelle (ouverture, Ctrl-clic…).
pub fn time<T>(label: &str, f: impl FnOnce() -> T) -> T {
    if !enabled() {
        return f();
    }
    let t = Instant::now();
    let out = f();
    crate::prof::log(&format!("{label} : {:.2} ms", t.elapsed().as_secs_f64() * 1000.0));
    out
}

/// Chronologie du démarrage (diagnostic). TENET_T0=<ns depuis l'époque>, pris par le lanceur
/// juste avant de lancer tenet (`TENET_T0=$(date +%s%N) tenet …`) : chaque étape s'affiche avec
/// son heure depuis ce moment, fils d'arrière-plan compris. Sans la variable : un test de booléen.
fn t0() -> Option<u128> {
    static T0: OnceLock<Option<u128>> = OnceLock::new();
    *T0.get_or_init(|| std::env::var("TENET_T0").ok()?.parse().ok())
}

pub fn startup_enabled() -> bool {
    t0().is_some()
}

pub fn startup(label: &str) {
    if let Some(t0) = t0() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        eprintln!("[T +{:.2} ms, fil {:.1} ms] {label}", now.saturating_sub(t0) as f64 / 1e6, thread_cpu_ms());
    }
}

/// Temps de processeur consommé par le fil courant : ce qu'il a calculé, attentes exclues (une
/// machine chargée allonge l'heure, pas ce chiffre).
pub(crate) fn thread_cpu_ms() -> f64 {
    #[cfg(target_os = "linux")]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: écrit dans `ts`, sur la pile.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1e6
    }
    #[cfg(not(target_os = "linux"))]
    0.0
}

/// Avec TENET_T0, les messages de eframe, glutin et winit sortent aussi, horodatés de même.
pub fn startup_logger() {
    struct L;
    impl ::log::Log for L {
        fn enabled(&self, m: &::log::Metadata) -> bool {
            m.level() <= ::log::Level::Debug
        }
        fn log(&self, r: &::log::Record) {
            let t = r.target();
            if self.enabled(r.metadata()) && ["eframe", "egui", "glutin", "winit", "egui_glow", "egui_winit"].iter().any(|p| t.starts_with(p)) {
                let text = r.args().to_string();
                startup(&format!("log {t} : {}", text.chars().take(140).collect::<String>()));
            }
        }
        fn flush(&self) {}
    }
    if startup_enabled() && ::log::set_logger(&L).is_ok() {
        ::log::set_max_level(::log::LevelFilter::Debug);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_dates() {
        assert_eq!(super::days_to_date(0), "1970-01-01");
        assert_eq!(super::days_to_date(11_016), "2000-02-29");
        assert_eq!(super::days_to_date(20_798), "2026-12-11");
    }
}
