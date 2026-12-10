//! Mesure du temps passé par image, par étape (diagnostic). TENET_PROFILE=1 affiche sur la
//! sortie d'erreur le détail des images de plus de 4 ms ; TENET_PROFILE=all, de toutes.
//! Sans la variable, rien n'est mesuré (une lecture d'un booléen par appel).

use std::sync::OnceLock;
use std::time::Instant;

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
}

impl Frame {
    pub fn new() -> Option<Self> {
        enabled().then(|| {
            let now = Instant::now();
            Self { start: now, cpu: thread_cpu_ms(), last: now, steps: Vec::new() }
        })
    }

    /// Fin d'une étape.
    pub fn mark(&mut self, label: &'static str) {
        let now = Instant::now();
        self.steps.push((label, (now - self.last).as_micros() as u64));
        self.last = now;
    }

    pub fn finish(self, what: &str) {
        let total = self.start.elapsed().as_micros() as u64;
        if threshold().is_some_and(|t| total >= t) {
            let detail: Vec<String> = self.steps.iter().filter(|s| s.1 >= 100).map(|(l, us)| format!("{l} {:.1}", *us as f64 / 1000.0)).collect();
            crate::prof::log(&format!("{what} {:.1} ms (processeur {:.1} ms) : {}", total as f64 / 1000.0, thread_cpu_ms() - self.cpu, detail.join(", ")));
        }
    }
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
fn thread_cpu_ms() -> f64 {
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
