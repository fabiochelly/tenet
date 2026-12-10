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
    last: Instant,
    steps: Vec<(&'static str, u64)>,
}

impl Frame {
    pub fn new() -> Option<Self> {
        enabled().then(|| {
            let now = Instant::now();
            Self { start: now, last: now, steps: Vec::new() }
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
            crate::prof::log(&format!("{what} {:.1} ms : {}", total as f64 / 1000.0, detail.join(", ")));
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
