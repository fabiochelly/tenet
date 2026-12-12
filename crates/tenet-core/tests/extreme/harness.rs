//! Le garde-fou des essais extrêmes : chaque cas tourne sur son propre fil (pile choisie),
//! chaque opération est chronométrée, une panique est rattrapée (avec son emplacement) et un cas
//! qui dépasse son délai est abandonné (le fil reste derrière : on ne peut pas le tuer, mais le
//! test continue et le signale).

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Once};
use std::time::{Duration, Instant};

/// Le résultat d'un cas.
#[derive(Debug, Default)]
pub struct Outcome {
    pub name: String,
    /// (opération, ms).
    pub ops: Vec<(String, f64)>,
    /// (opération, message avec emplacement).
    pub panic: Option<(String, String)>,
    /// L'opération en cours au moment du délai dépassé, et depuis combien de ms.
    pub timeout: Option<(String, f64)>,
}

impl Outcome {
    pub fn slow(&self, ms: f64) -> Vec<&(String, f64)> {
        self.ops.iter().filter(|o| o.1 > ms).collect()
    }
}

/// Ce que le fil d'un cas partage avec le surveillant.
#[derive(Clone, Default)]
pub struct Probe {
    inner: Arc<Mutex<ProbeState>>,
}

#[derive(Default)]
struct ProbeState {
    ops: Vec<(String, f64)>,
    current: Option<(String, Instant)>,
}

impl Probe {
    /// Chronomètre `f`, nommée `name`.
    pub fn op<T>(&self, name: impl Into<String>, f: impl FnOnce() -> T) -> T {
        let name = name.into();
        self.inner.lock().unwrap().current = Some((name.clone(), Instant::now()));
        let t = Instant::now();
        let out = f();
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let mut s = self.inner.lock().unwrap();
        s.ops.push((name, ms));
        s.current = None;
        out
    }
}

/// Paniques rattrapées : par fil, le message et l'emplacement.
static PANICS: LazyLock<Mutex<HashMap<std::thread::ThreadId, String>>> = LazyLock::new(Default::default);

fn install_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let default = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().name().is_some_and(|n| n.starts_with("extreme:")) {
                let msg = info.payload().downcast_ref::<String>().cloned().or_else(|| info.payload().downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "panique".into());
                let loc = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
                PANICS.lock().unwrap().insert(std::thread::current().id(), format!("{msg} @ {loc}"));
                if std::env::var("RUST_BACKTRACE").is_ok() {
                    eprintln!("{}", std::backtrace::Backtrace::force_capture());
                }
            } else {
                default(info);
            }
        }));
    });
}

/// Le délai par cas (TENET_EXTREME_TIMEOUT en secondes, 120 par défaut).
pub fn default_timeout() -> Duration {
    Duration::from_secs(std::env::var("TENET_EXTREME_TIMEOUT").ok().and_then(|v| v.parse().ok()).unwrap_or(120))
}

/// Le seuil d'une opération lente (TENET_EXTREME_SLOW_MS, 1 000 ms par défaut).
pub fn slow_ms() -> f64 {
    std::env::var("TENET_EXTREME_SLOW_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1000.0)
}

/// Joue `f` sur un fil de pile `stack` octets, au plus `timeout`.
pub fn guarded(name: &str, timeout: Duration, stack: usize, f: impl FnOnce(&Probe) + Send + 'static) -> Outcome {
    install_hook();
    let probe = Probe::default();
    let p2 = probe.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::Builder::new()
        .name(format!("extreme:{name}"))
        .stack_size(stack)
        .spawn(move || {
            let id = std::thread::current().id();
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&p2)));
            let _ = tx.send(r.err().map(|_| PANICS.lock().unwrap().remove(&id).unwrap_or_else(|| "panique".into())));
        })
        .expect("fil");
    let mut out = Outcome { name: name.to_string(), ..Default::default() };
    match rx.recv_timeout(timeout) {
        Ok(panic) => {
            let _ = handle.join();
            let s = probe.inner.lock().unwrap();
            out.ops = s.ops.clone();
            if let Some(msg) = panic {
                out.panic = Some((s.current.as_ref().map(|c| c.0.clone()).unwrap_or_default(), msg));
            }
        }
        Err(_) => {
            let s = probe.inner.lock().unwrap();
            out.ops = s.ops.clone();
            out.timeout = Some(s.current.as_ref().map(|c| (c.0.clone(), c.1.elapsed().as_secs_f64() * 1000.0)).unwrap_or_default());
        }
    }
    out
}

/// Un rapport lisible ; renvoie (texte, échecs : paniques et délais).
pub fn report(outcomes: &[Outcome], slow: f64) -> (String, Vec<String>) {
    let mut s = String::new();
    let mut failures = Vec::new();
    for o in outcomes {
        let total: f64 = o.ops.iter().map(|x| x.1).sum();
        let slow_ops = o.slow(slow);
        let flag = if o.panic.is_some() {
            "PANIQUE"
        } else if o.timeout.is_some() {
            "DÉLAI"
        } else if !slow_ops.is_empty() {
            "lent"
        } else {
            "ok"
        };
        s.push_str(&format!("[{flag:>7}] {:<48} {:>9.1} ms\n", o.name, total));
        if let Some((op, msg)) = &o.panic {
            s.push_str(&format!("          panique pendant « {op} » : {msg}\n"));
            failures.push(format!("{} : panique pendant « {op} » : {msg}", o.name));
        }
        if let Some((op, ms)) = &o.timeout {
            s.push_str(&format!("          délai dépassé pendant « {op} » (depuis {ms:.0} ms)\n"));
            failures.push(format!("{} : délai dépassé pendant « {op} »", o.name));
        }
        for (op, ms) in slow_ops {
            s.push_str(&format!("          lent : {op} — {ms:.0} ms\n"));
        }
    }
    (s, failures)
}
