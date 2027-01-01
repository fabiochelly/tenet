//! Le disque lu hors du fil de l'interface. Un projet peut être sur un disque distant (SFTP
//! monté par gvfs, partage réseau) : une simple date de fichier y prend 20 à 100 ms, et des
//! dizaines de secondes quand l'indexation occupe la même connexion. Une image ne l'attend
//! donc pas : la lecture se fait sur un autre fil, l'image lui laisse quelques millisecondes
//! (un disque local a répondu bien avant) puis continue sans elle.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Ce qu'une image laisse à une lecture avant de continuer sans elle.
const GRACE: Duration = Duration::from_millis(6);
/// Au-delà, une valeur gardée est relue.
const FRESH: Duration = Duration::from_secs(5);

/// Les tests relisent le disque à chaque fois, sans délai : leurs fichiers changent d'une ligne
/// à l'autre. Sauf celui du disque lent (`SLOW_ROOT`), qui mesure ce module.
fn direct() -> bool {
    cfg!(test) && std::env::var_os("SLOW_ROOT").is_none()
}

/// Lit sur un autre fil ; `wake` dit si le résultat mérite une nouvelle image.
pub fn read<T: Send + 'static>(ctx: Option<&egui::Context>, f: impl FnOnce() -> T + Send + 'static, wake: impl FnOnce(&T) -> bool + Send + 'static) -> Receiver<T> {
    let (tx, rx) = channel();
    let ctx = ctx.cloned();
    let _ = std::thread::Builder::new().name("tenet-offdisk".into()).spawn(move || {
        let v = f();
        let wake = wake(&v);
        let _ = tx.send(v);
        if let Some(ctx) = ctx.filter(|_| wake) {
            ctx.request_repaint();
        }
    });
    rx
}

/// Le résultat, s'il arrive dans le délai d'une image.
pub fn wait<T>(rx: &Receiver<T>) -> Option<T> {
    rx.recv_timeout(if direct() { Duration::from_secs(20) } else { GRACE }).ok()
}

struct Kept<K, V> {
    values: HashMap<K, (Instant, V)>,
    /// En cours de lecture.
    reading: HashSet<K>,
    /// Change à chaque oubli : une lecture commencée avant n'est pas gardée.
    generation: u64,
}

/// Des valeurs lues du disque et gardées : relues après quelques secondes, sur un autre fil,
/// l'ancienne servant en attendant.
pub struct Cache<K: 'static, V: 'static> {
    kept: LazyLock<Mutex<Kept<K, V>>>,
    load: fn(&K) -> V,
}

impl<K: Clone + Eq + Hash + Send + 'static, V: Clone + Send + 'static> Cache<K, V> {
    pub const fn new(load: fn(&K) -> V) -> Self {
        Self { kept: LazyLock::new(|| Mutex::new(Kept { values: HashMap::new(), reading: HashSet::new(), generation: 0 })), load }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Kept<K, V>> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn refresh(&'static self, key: &K, ctx: Option<&egui::Context>) -> Option<Receiver<()>> {
        let generation = {
            let mut k = self.lock();
            if !k.reading.insert(key.clone()) {
                return None;
            }
            k.generation
        };
        let key = key.clone();
        Some(read(ctx, move || {
            let v = (self.load)(&key);
            let mut k = self.lock();
            if k.generation == generation {
                k.reading.remove(&key);
                k.values.insert(key, (Instant::now(), v));
            }
        }, |()| true))
    }

    fn kept(&'static self, key: &K) -> Option<V> {
        let (at, v) = self.lock().values.get(key).cloned()?;
        if at.elapsed() > FRESH {
            self.refresh(key, None);
        }
        Some(v)
    }

    /// La valeur, lue ici même si elle n'est pas connue : pour les fils de travail.
    pub fn get(&'static self, key: &K) -> V {
        if direct() {
            return (self.load)(key);
        }
        if let Some(v) = self.kept(key) {
            return v;
        }
        let generation = self.lock().generation;
        let v = (self.load)(key);
        let mut k = self.lock();
        if k.generation == generation {
            k.values.insert(key.clone(), (Instant::now(), v.clone()));
        }
        v
    }

    /// La valeur si elle est connue (ou lue dans le délai d'une image) ; sinon None, et une
    /// nouvelle image est demandée quand elle arrive : pour le fil de l'interface.
    pub fn peek(&'static self, key: &K, ctx: Option<&egui::Context>) -> Option<V> {
        if direct() {
            return Some((self.load)(key));
        }
        self.kept(key).or_else(|| {
            wait(&self.refresh(key, ctx)?)?;
            self.kept(key)
        })
    }

    pub fn forget(&self) {
        let mut k = self.lock();
        k.values.clear();
        k.reading.clear();
        k.generation += 1;
    }
}
