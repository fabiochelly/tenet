//! Banc d'essai de l'application entière, sans fenêtre : un corpus de fichiers extrêmes (minifiés,
//! énormes, binaires déguisés, UTF-8 invalide, liens en boucle, milliers de fichiers…) et des
//! scénarios qui pilotent la vraie `App` image par image (touches, molette, commandes), en
//! chronométrant chaque image et en rattrapant les paniques. But : aucune image au-delà du
//! budget, aucune panique, quel que soit le contenu.
//!
//! Lancement (en release : les temps du débogage ne veulent rien dire) :
//!   cargo test --release -p tenet-app bench_ -- --ignored --nocapture --test-threads=1
//! Variables : TENET_BENCH_ONLY=nom[,nom] (scénarios à jouer), TENET_BENCH_BUDGET=ms (défaut 16),
//! TENET_BENCH_OUT=fichier (le rapport, en plus de la sortie), TENET_BENCH_CPU=1 (par action :
//! processeur et instructions), TENET_BENCH_STEPS=instr (par étape : millions d'instructions),
//! TENET_BENCH_BT=fichier (au repos : la pile de chaque demande d'image, voir `Harness::idle`).
//! Les instructions exécutées par le fil de l'interface (compteurs du processeur) sont la mesure
//! stable d'une machine chargée : le temps de processeur y varie du simple au double.
//! Le corpus extrême partagé avec tenet-core (scénarios `extreme_*`, voir bench/extreme.rs) :
//! TENET_EXTREME_HEAVY=1 pour l'échelle lourde.
//!
//! Le test met HOME et les dossiers XDG dans un dossier temporaire : réglages, état, caches et
//! journaux de l'utilisateur ne sont ni lus ni touchés ; aucun serveur de langage n'y est trouvé.

use std::path::Path;
use std::time::{Duration, Instant};

use egui::{Event, Key, Modifiers, Pos2, RawInput, Rect, pos2, vec2};

use super::*;
use eframe::App as _;

pub(super) mod corpus;
pub(super) mod navigation;
pub(super) mod views;
pub(super) mod hex;
pub(super) mod extreme;
pub(super) mod scroll;
pub(super) mod reel;
mod memoire;
mod lancement;
mod cpu;
mod langue;
mod distant;

/// La taille de la fenêtre simulée.
const SCREEN: [f32; 2] = [1500.0, 940.0];

/// Les temps d'un scénario.
#[derive(Default)]
pub(super) struct Report {
    pub name: String,
    /// (étiquette de l'action, ms) pour chaque image.
    pub frames: Vec<(String, f64)>,
    /// Temps de processeur du fil de l'interface pour chaque image (ms) : sur une machine
    /// chargée, l'heure s'allonge (fil préempté), pas ce chiffre.
    pub cpu: Vec<f64>,
    /// Millions d'instructions exécutées par le fil de l'interface pour chaque image : stable
    /// quelle que soit la charge de la machine (0 sans accès aux compteurs du processeur).
    pub instr: Vec<f64>,
    pub panic: Option<String>,
    /// Actions qui ne se sont pas calmées (l'app demande des images sans fin).
    pub unsettled: Vec<String>,
    /// Mesures propres au scénario (retards du défilement…), ajoutées telles quelles au rapport.
    pub notes: Vec<String>,
    /// Le temps de chaque étape de la boucle d'image (voir prof.rs), image par image (µs).
    pub steps: Vec<Vec<(&'static str, u64)>>,
    /// Le temps passé par le fil de l'interface prêt à calculer mais sans cœur (file
    /// d'attente de l'ordonnanceur), image par image (ms).
    pub run_delay: Vec<f64>,
}

/// L'attente cumulée du fil courant dans la file de l'ordonnanceur (ms ; Linux).
fn run_delay_ms() -> f64 {
    std::fs::read_to_string("/proc/thread-self/schedstat").ok().and_then(|s| s.split_whitespace().nth(1)?.parse::<f64>().ok()).map_or(0.0, |ns| ns / 1e6)
}

impl Report {
    fn max(&self) -> (f64, &str) {
        self.frames.iter().fold((0.0, ""), |m, (l, t)| if *t > m.0 { (*t, l.as_str()) } else { m })
    }
    fn percentile(&self, p: f64) -> f64 {
        Self::pct(self.frames.iter().map(|f| f.1).collect(), p)
    }
    fn pct(mut v: Vec<f64>, p: f64) -> f64 {
        if v.is_empty() {
            return 0.0;
        }
        v.sort_by(f64::total_cmp);
        v[((v.len() - 1) as f64 * p).round() as usize]
    }
    /// Les images au-delà du budget, groupées par action : (action, nombre, pire).
    pub fn over(&self, budget: f64) -> Vec<(String, usize, f64)> {
        let mut out: Vec<(String, usize, f64)> = Vec::new();
        for (l, t) in self.frames.iter().filter(|f| f.1 > budget) {
            match out.iter_mut().find(|o| o.0 == *l) {
                Some(o) => {
                    o.1 += 1;
                    o.2 = o.2.max(*t);
                }
                None => out.push((l.clone(), 1, *t)),
            }
        }
        out.sort_by(|a, b| b.2.total_cmp(&a.2));
        out
    }
}

/// TENET_BENCH_WCHAN=1 : un fil regarde le fil de l'interface toutes les 0,5 ms pendant les
/// images : son état (R : calcule ou attend un cœur ; S/D : endormi) et, endormi, la fonction du
/// noyau où il attend (futex : un verrou ; filemap/folio : le disque…), rangés par étape. Une
/// étape longue qui ne calcule pas se lit ainsi.
pub(super) struct Sampler {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    seen: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<(String, String), u64>>>,
}

impl Sampler {
    fn start() -> Option<Self> {
        std::env::var_os("TENET_BENCH_WCHAN")?;
        // SAFETY: lit l'identifiant du fil appelant, sans effet de bord.
        let tid = unsafe { libc::gettid() };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<(String, String), u64>>> = Default::default();
        let (st, se) = (stop.clone(), seen.clone());
        std::thread::spawn(move || {
            let dir = format!("/proc/self/task/{tid}");
            while !st.load(std::sync::atomic::Ordering::Relaxed) {
                std::thread::sleep(Duration::from_micros(500));
                let Some(step) = crate::prof::current_step() else { continue };
                let state = std::fs::read_to_string(format!("{dir}/stat")).ok().and_then(|s| s.rsplit_once(')').and_then(|(_, t)| t.split_whitespace().next().map(str::to_string))).unwrap_or_default();
                let what = if state == "R" { "R".to_string() } else { format!("{state} {}", std::fs::read_to_string(format!("{dir}/wchan")).unwrap_or_default()) };
                *se.lock().unwrap().entry((step.to_string(), what)).or_default() += 1;
            }
        });
        Some(Self { stop, seen })
    }

    fn report(&self) -> Vec<String> {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let seen = self.seen.lock().unwrap();
        let mut v: Vec<(&(String, String), &u64)> = seen.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        v.into_iter().take(40).map(|((step, what), n)| format!("échantillons : après « {step} » · {what} · {n}")).collect()
    }
}

/// TENET_BENCH_LOAD=n : n fils qui calculent sans arrêt (une machine chargée : compilations,
/// serveurs de langage, modèle local), le temps d'un scénario. Le fil de l'interface doit
/// attendre son tour : l'heure d'une image s'allonge, pas son temps de processeur.
static LOAD_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn load() {
    let n: usize = std::env::var("TENET_BENCH_LOAD").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    LOAD_STOP.store(false, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..n {
        std::thread::spawn(|| {
            let mut x = 0u64;
            while !LOAD_STOP.load(std::sync::atomic::Ordering::Relaxed) {
                for i in 0..100_000u64 {
                    x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(i));
                }
            }
        });
    }
}

/// TENET_BENCH_NOISE=n : comme dans la vraie application, des fils de fond (n, en priorité
/// basse) qui réveillent l'interface (`request_repaint`) toutes les 2 ms, et un rappel de
/// réveil qui fait un appel système (eframe écrit dans le tube de la boucle d'événements, sous
/// le verrou du contexte).
fn noise(ctx: &egui::Context) {
    let n: usize = std::env::var("TENET_BENCH_NOISE").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    if n == 0 {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || while rx.recv().is_ok() {});
    let tx = std::sync::Mutex::new(tx);
    ctx.set_request_repaint_callback(move |_| {
        let _ = tx.lock().unwrap().send(());
        let _ = std::fs::metadata("/proc/self/stat");
    });
    for _ in 0..n {
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            crate::platform::background_thread();
            loop {
                std::thread::sleep(Duration::from_millis(2));
                ctx.request_repaint();
            }
        });
    }
}

/// L'action en cours, lisible d'un autre fil (rastériseur de l'inventaire des glyphes).
pub(super) static ACTION: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// L'application pilotée image par image.
pub(super) struct Harness {
    pub ctx: egui::Context,
    pub app: App,
    frame: eframe::Frame,
    start: Instant,
    pub report: Report,
    /// L'action en cours, pour étiqueter les images.
    action: String,
    pointer: Pos2,
    /// Cadence imposée (voir `pace`) : la période en secondes, l'horloge simulée et l'instant
    /// de la dernière image.
    pace: Option<(f64, f64, Instant)>,
    /// Le temps (heure, processeur) d'un appel direct à l'application (ouvrir, commande),
    /// compté dans l'image qui suit : dans la vraie application, il se fait dans une image.
    carry: (f64, f64),
    /// Les instructions de cet appel direct.
    carry_instr: f64,
    /// Le délai avant l'image suivante demandé par la dernière (Duration::MAX : aucune).
    next_delay: Duration,
    sampler: Option<Sampler>,
    /// Le temps retiré de l'horloge réelle (voir `click`) : l'horloge d'egui reste croissante.
    clock_shift: f64,
    /// L'heure donnée à egui pour la dernière image.
    last_time: f64,
}

impl Harness {
    /// L'application ouverte sur `root` (et `open`), comme au lancement.
    pub fn new(root: &Path, open: Option<&Path>) -> Self {
        Self::with_state(root, open, crate::settings::State::default())
    }

    /// Comme `new`, avec cet état (une session à restaurer : ses onglets rouverts au lancement).
    pub fn with_state(root: &Path, open: Option<&Path>, state: crate::settings::State) -> Self {
        Self::with_state_and(root, open, state, |_| {})
    }

    /// Comme `with_state`, `prepare` appelé sur le contexte avant l'application.
    pub fn with_state_and(root: &Path, open: Option<&Path>, state: crate::settings::State, prepare: impl FnOnce(&egui::Context)) -> Self {
        let ctx = egui::Context::default();
        prepare(&ctx);
        crate::fonts::install(&ctx, None, None);
        // TENET_BENCH_SETTINGS=fichier : des réglages (ceux de l'utilisateur, sans ses clés).
        let base = std::env::var_os("TENET_BENCH_SETTINGS").and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str::<crate::settings::Settings>(&t).ok()).unwrap_or_default();
        let settings = crate::settings::Settings { ai_completion: false, ..base };
        // Comme eframe avant de créer l'application : l'échelle de l'écran est connue du
        // contexte (le style en dépend : pas de hinting des polices au-delà de 1,5).
        ctx.input_mut(|i| {
            i.raw.viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo { native_pixels_per_point: Some(screen().2), ..Default::default() });
            i.pixels_per_point = screen().2;
        });
        theme::apply_style(&ctx, settings.ui_font_size, settings.code_font_size);
        noise(&ctx);
        load();
        let early = Early::start(root, open, &state, &settings);
        let app = App::new(&ctx, root.to_path_buf(), open.map(Path::to_path_buf), settings, state, early, None);
        let mut h = Self { ctx, app, frame: eframe::Frame::_new_kittest(), start: Instant::now(), report: Report::default(), action: "démarrage".into(), pointer: pos2(700.0, 400.0), pace: None, carry: (0.0, 0.0), carry_instr: 0.0, next_delay: Duration::MAX, sampler: Sampler::start(), clock_shift: 0.0, last_time: 0.0 };
        // Sans attendre l'index ni les inspections : le banc du lancement les chronomètre.
        h.settle_quiet(Duration::from_secs(20));
        h
    }

    /// Une image, avec ces événements ; renvoie (ms, une autre image est demandée tout de suite).
    pub fn frame(&mut self, events: Vec<Event>) -> (f64, bool) {
        // Cadence imposée : une image par période d'écran, comme sous la synchronisation
        // verticale (l'horloge d'egui avance d'une période, le temps réel aussi).
        let time = match &mut self.pace {
            Some((period, sim, last)) => {
                let wait = Duration::from_secs_f64(*period).saturating_sub(last.elapsed());
                std::thread::sleep(wait);
                *last = Instant::now();
                *sim += *period;
                *sim
            }
            None => self.start.elapsed().as_secs_f64() - self.clock_shift,
        };
        self.last_time = time;
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(egui::ViewportId::ROOT, egui::ViewportInfo { native_pixels_per_point: Some(screen().2), ..Default::default() });
        let input = RawInput {
            viewports,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(screen().0, screen().1))),
            time: Some(time),
            predicted_dt: self.pace.map_or(1.0 / 60.0, |p| p.0 as f32),
            focused: true,
            events,
            // Comme un vrai processeur graphique (16 384 : glow et wgpu sur Intel, AMD) : l'atlas
            // des glyphes a sa largeur réelle (2 048 par défaut : il déborderait, et egui le
            // viderait, bien plus tôt que dans l'application).
            max_texture_side: Some(16384),
            ..Default::default()
        };
        let t = Instant::now();
        let cpu = crate::prof::thread_cpu_ms();
        let instr = crate::prof::thread_instr();
        let delay = run_delay_ms();
        let app = &mut self.app;
        let frame = &mut self.frame;
        let mut out = self.ctx.run_ui(input, |ui| app.ui(ui, frame));
        // Pas de carte graphique ici : egui 0.38 refuse que les textures soient oubliées.
        out.textures_delta.clear();
        // La mise en triangles fait partie du coût d'une image (le dessin GPU, non).
        let _ = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        let (carry_ms, carry_cpu) = std::mem::take(&mut self.carry);
        let ms = t.elapsed().as_secs_f64() * 1000.0 + carry_ms;
        self.report.cpu.push(crate::prof::thread_cpu_ms() - cpu + carry_cpu);
        self.report.instr.push((crate::prof::thread_instr() - instr + std::mem::take(&mut self.carry_instr)) / 1e6);
        self.report.frames.push((self.action.clone(), ms));
        self.report.run_delay.push(run_delay_ms() - delay);
        self.report.steps.push(std::mem::take(&mut *crate::prof::LAST_STEPS.lock().unwrap_or_else(|e| e.into_inner())));
        let again = out.viewport_output.values().any(|v| v.repaint_delay.is_zero());
        self.next_delay = out.viewport_output.values().map(|v| v.repaint_delay).min().unwrap_or(Duration::MAX);
        (ms, again)
    }

    /// Au repos pendant `d`, comme la vraie boucle d'événements : une image seulement quand
    /// l'application en demande une (fin de l'image : délai demandé ; un autre fil :
    /// `request_repaint`). Renvoie le nombre d'images ; les demandes de réveil sont comptées par
    /// appelant (la première fonction de tenet dans la pile), notées dans le rapport.
    pub fn idle(&mut self, d: Duration) -> usize {
        use std::sync::{Arc, Condvar, Mutex};
        let wake: Arc<(Mutex<Option<Instant>>, Condvar)> = Arc::new((Mutex::new(None), Condvar::new()));
        let callers: Arc<Mutex<std::collections::HashMap<String, usize>>> = Default::default();
        let w = wake.clone();
        self.ctx.set_request_repaint_callback(move |info| {
            let at = Instant::now() + info.delay;
            let mut g = w.0.lock().unwrap();
            if g.is_none_or(|t| at < t) {
                *g = Some(at);
            }
            w.1.notify_all();
        });
        let c = callers.clone();
        let t0 = Instant::now();
        self.ctx.set_repaint_observer(move |info| {
            // Seulement les demandes immédiates ou proches (une minuterie d'une minute ne réveille
            // pas l'écran au repos) ; la pile, lue seulement dans ce banc.
            if info.delay > Duration::from_secs(2) {
                return;
            }
            let bt = std::backtrace::Backtrace::force_capture().to_string();
            if let Ok(f) = std::env::var("TENET_BENCH_BT") {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(f) {
                    let _ = writeln!(f, "=== {:?} à {} ms\n{bt}", info.delay, t0.elapsed().as_millis());
                }
            }
            let who = bt.lines().map(str::trim).filter(|l| l.contains("tenet::") && !l.contains("bench::") && !l.contains("as eframe::epi::App>::ui")).find(|l| !l.contains("request_repaint")).map(|l| l.trim_start_matches(|c: char| c.is_ascii_digit() || c == ':' || c == ' ').to_string()).unwrap_or_else(|| "egui".into());
            let key = format!("{who} ({})", if info.delay.is_zero() { "aussitôt".to_string() } else { format!("{} ms", info.delay.as_millis()) });
            *c.lock().unwrap().entry(key).or_default() += 1;
        });
        // Une demande arrivée avant ce rappel (entre deux appels au banc) n'a réveillé personne,
        // et egui n'appelle plus le rappel tant qu'elle n'est pas servie : servie tout de suite.
        if self.ctx.has_requested_repaint() && self.next_delay == Duration::MAX {
            *wake.0.lock().unwrap() = Some(Instant::now());
        }
        let end = Instant::now() + d;
        let mut frames = 0;
        loop {
            let at = {
                let mut g = wake.0.lock().unwrap();
                let from_frame = Instant::now().checked_add(self.next_delay);
                let at = match (*g, from_frame) {
                    (Some(a), Some(b)) => a.min(b),
                    (a, b) => a.or(b).unwrap_or(end),
                };
                let at = at.min(end);
                // On attend l'échéance ou une demande plus proche d'un autre fil.
                loop {
                    let now = Instant::now();
                    let target = g.map_or(at, |t| t.min(at));
                    if now >= target {
                        break;
                    }
                    g = wake.1.wait_timeout(g, target - now).unwrap().0;
                }
                *g = None;
                at
            };
            if Instant::now() >= end && at >= end {
                break;
            }
            // Au plus une image par période d'écran.
            std::thread::sleep(Duration::from_millis(4));
            self.frame(Vec::new());
            frames += 1;
            if Instant::now() >= end {
                break;
            }
        }
        self.ctx.set_request_repaint_callback(|_| {});
        self.ctx.set_repaint_observer(|_| {});
        let mut v: Vec<(String, usize)> = callers.lock().unwrap().drain().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1));
        self.report.notes.push(format!("au repos « {} » : {frames} images en {:.0} s", self.action, d.as_secs_f64()));
        for (who, n) in v.into_iter().take(12) {
            self.report.notes.push(format!("   réveil × {n} : {who}"));
        }
        frames
    }

    /// Des images jusqu'au calme (plus d'image demandée, travaux de fond finis), au plus
    /// `max` ; une image tous les 8 ms comme un écran rapide. Pas calmé : noté.
    ///
    /// Les travaux de fond qui écrivent dans l'état lu par les tests (l'index du projet, les
    /// inspections du projet et du fichier affiché, le premier `git status`, les recherches des
    /// onglets de résultats) sont attendus : sur
    /// une machine chargée, ils finissaient après quelques images calmes, et leurs résultats
    /// tombaient au milieu du test (« Indexation en cours… » à la place d'un refactoring,
    /// « Aucune modification non commitée » avant l'arrivée de l'état git, « Rien à montrer en
    /// multibuffer » avant la fin d'une recherche).
    pub fn settle(&mut self, max: Duration) {
        self.settle_with(max, true);
    }

    /// Comme `settle`, sans attendre l'index ni les inspections : seulement des images calmes.
    pub fn settle_quiet(&mut self, max: Duration) {
        self.settle_with(max, false);
    }

    /// Les travaux de fond attendus par `settle` : finis.
    fn background_done(&self) -> bool {
        // Le premier `git status` (ensuite, l'état connu reste en place pendant les relectures).
        if self.app.indexer.is_busy() || self.app.git_status.lock().unwrap().is_none() {
            return false;
        }
        // Les recherches dans le projet des onglets de résultats, finies.
        if self.app.tabs.iter().any(|t| matches!(t, Tab::Search(s) if !s.job.shared.lock().unwrap().done)) {
            return false;
        }
        if !self.app.settings.inspections {
            return true;
        }
        // Le fichier affiché que les inspections vérifient (voir `App::poll_inspect`).
        let active = match self.app.tabs.get(self.app.active) {
            Some(Tab::Editor(t)) if t.doc.language == Language::Php && t.doc.simplified.is_none() && !t.doc.windowed() => t.doc.path.as_deref().map(|p| (p, t.doc.version())),
            _ => None,
        };
        self.app.inspector.settled(self.app.indexer.current().as_ref(), active)
    }

    fn settle_with(&mut self, max: Duration, background: bool) {
        let until = Instant::now() + max;
        let mut quiet = 0;
        while Instant::now() < until {
            let (_, again) = self.frame(Vec::new());
            if again || (background && !self.background_done()) {
                quiet = 0;
            } else {
                quiet += 1;
                // Une réponse de fond peut arriver sans demande d'image immédiate : quelques
                // images calmes de suite, espacées, avant de conclure.
                if quiet >= 6 {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        self.report.unsettled.push(self.action.clone());
    }

    /// Images suivantes à `hz` images par seconde (None : au plus vite, horloge réelle).
    pub fn pace(&mut self, hz: Option<f64>) {
        let now = self.start.elapsed().as_secs_f64() - self.clock_shift;
        let sim = self.pace.map_or(now, |p| p.1).max(now);
        self.pace = hz.map(|hz| (1.0 / hz, sim, Instant::now()));
    }

    /// Nomme les images suivantes.
    pub fn act(&mut self, label: &str) {
        if crate::prof::enabled() {
            eprintln!("[banc] {label}");
        }
        self.action = label.to_string();
        *ACTION.lock().unwrap_or_else(|e| e.into_inner()) = label.to_string();
    }

    pub fn key(&mut self, key: Key, modifiers: Modifiers) {
        let ev = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        self.frame(vec![ev(true)]);
        self.frame(vec![ev(false)]);
    }

    pub fn keys(&mut self, key: Key, modifiers: Modifiers, n: usize) {
        for _ in 0..n {
            self.key(key, modifiers);
        }
    }

    pub fn text(&mut self, s: &str) {
        for c in s.chars() {
            self.frame(vec![Event::Text(c.to_string())]);
        }
    }

    pub fn move_to(&mut self, p: Pos2) {
        self.pointer = p;
        self.frame(vec![Event::PointerMoved(p)]);
    }

    pub fn click(&mut self, p: Pos2) {
        self.move_to(p);
        let b = |pressed| Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        self.frame(vec![b(true)]);
        // Relâché une image plus tard, comme un vrai clic : sur une machine chargée, l'image
        // de l'appui durait parfois plus de 0,8 s (`max_click_duration`) et egui y voyait un
        // appui long, pas un clic. L'horloge réelle est reculée d'autant (pas sous `pace`).
        if self.pace.is_none() {
            let late = self.start.elapsed().as_secs_f64() - self.clock_shift - (self.last_time + 1.0 / 60.0);
            if late > 0.0 {
                self.clock_shift += late;
            }
        }
        self.frame(vec![b(false)]);
    }

    /// Des crans de molette à la position du pointeur (négatif : vers le bas).
    pub fn wheel(&mut self, notches: i32) {
        for _ in 0..notches.unsigned_abs() {
            let dy = if notches < 0 { -1.0 } else { 1.0 };
            self.frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, dy), phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel, modifiers: Modifiers::NONE }]);
        }
    }

    /// Une commande, comme depuis la palette.
    pub fn cmd(&mut self, cmd: Cmd) {
        let ctx = self.ctx.clone();
        let (t, cpu, instr) = (Instant::now(), crate::prof::thread_cpu_ms(), crate::prof::thread_instr());
        self.app.run(&ctx, cmd);
        self.carry = (t.elapsed().as_secs_f64() * 1000.0, crate::prof::thread_cpu_ms() - cpu);
        self.carry_instr = crate::prof::thread_instr() - instr;
        self.frame(Vec::new());
    }

    pub fn open(&mut self, path: &Path) {
        let ctx = self.ctx.clone();
        let (t, cpu, instr) = (Instant::now(), crate::prof::thread_cpu_ms(), crate::prof::thread_instr());
        self.app.open(&ctx, path, None);
        self.carry = (t.elapsed().as_secs_f64() * 1000.0, crate::prof::thread_cpu_ms() - cpu);
        self.carry_instr = crate::prof::thread_instr() - instr;
        self.frame(Vec::new());
    }

    /// Le centre de la zone d'édition (approximatif : à droite de l'explorateur).
    pub fn editor_point(&self) -> Pos2 {
        pos2(screen().0 * 0.6, screen().1 * 0.5)
    }
}

/// La fenêtre simulée : largeur, hauteur (points) et pixels par point. TENET_BENCH_SCREEN=LxH
/// et TENET_BENCH_PPP=2 la rapprochent d'un vrai écran (celui du chien de garde : 1322×793 points
/// à l'échelle 2,14, soit 1416×850 et 2 avant le zoom de l'interface à 15 points).
fn screen() -> (f32, f32, f32) {
    static S: std::sync::OnceLock<(f32, f32, f32)> = std::sync::OnceLock::new();
    *S.get_or_init(|| {
        let (w, h) = std::env::var("TENET_BENCH_SCREEN").ok().and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))).unwrap_or((SCREEN[0], SCREEN[1]));
        (w, h, std::env::var("TENET_BENCH_PPP").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0))
    })
}

/// Un scénario : un nom et ce qu'il joue.
pub(super) struct Scenario {
    pub name: &'static str,
    pub run: fn(&corpus::Corpus) -> Report,
}

/// Joue `f` sur une application neuve ; une panique est rattrapée et notée.
pub(super) fn play(name: &str, root: &Path, open: Option<&Path>, f: impl FnOnce(&mut Harness)) -> Report {
    let mut report = Report { name: name.to_string(), ..Default::default() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut h = Harness::new(root, open);
        f(&mut h);
        LOAD_STOP.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(s) = h.sampler.take() {
            let lines = s.report();
            h.report.notes.extend(lines);
        }
        std::mem::take(&mut h.report)
    }));
    match result {
        Ok(r) => {
            report.frames = r.frames;
            report.cpu = r.cpu;
            report.instr = r.instr;
            report.unsettled = r.unsettled;
            report.notes = r.notes;
            report.steps = r.steps;
            report.run_delay = r.run_delay;
        }
        Err(e) => report.panic = Some(e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "panique".into())),
    }
    report
}

/// Ouvre un fichier, le parcourt de haut en bas, tape, sélectionne tout, annule.
fn editor_walk(h: &mut Harness, path: &Path) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    h.act(&format!("ouvrir {name}"));
    h.open(path);
    h.settle(Duration::from_secs(15));
    let p = h.editor_point();
    h.move_to(p);
    h.act(&format!("molette {name}"));
    h.wheel(-30);
    h.act(&format!("page bas {name}"));
    h.keys(Key::PageDown, Modifiers::NONE, 10);
    h.act(&format!("fin {name}"));
    h.key(Key::End, Modifiers::COMMAND);
    h.settle(Duration::from_secs(5));
    h.act(&format!("frappe {name}"));
    h.text("abc");
    h.key(Key::Enter, Modifiers::NONE);
    h.act(&format!("tout sélectionner {name}"));
    h.key(Key::A, Modifiers::COMMAND);
    h.act(&format!("annuler {name}"));
    h.keys(Key::Z, Modifiers::COMMAND, 3);
    h.act(&format!("début {name}"));
    h.key(Key::Home, Modifiers::COMMAND);
    h.settle(Duration::from_secs(5));
}

fn scenarios() -> Vec<Scenario> {
    let mut v = vec![
        Scenario {
            name: "editeur",
            run: |c| {
                play("editeur", &c.root, None, |h| {
                    // TENET_BENCH_FILES=nom[,nom] : seulement ces fichiers.
                    let files: Vec<String> = std::env::var("TENET_BENCH_FILES").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
                    for f in c.editor_files.iter().filter(|f| files.is_empty() || files.iter().any(|n| f.ends_with(n))) {
                        editor_walk(h, f);
                        // Un seul onglet à la fois : les suivants ne paient pas les précédents.
                        h.act("fermer");
                        h.key(Key::W, Modifiers::COMMAND);
                    }
                })
            },
        },
        Scenario {
            name: "cote_a_cote",
            run: |c| {
                play("cote_a_cote", &c.root, None, |h| {
                    // Éditeurs côte à côte : le même fichier dans deux groupes, la frappe dans
                    // l'un redessine les deux.
                    for f in c.editor_files.iter().take(6) {
                        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        h.act(&format!("ouvrir {name}"));
                        h.open(f);
                        h.settle(Duration::from_secs(15));
                        h.act(&format!("diviser {name}"));
                        h.cmd(Cmd::SplitRight);
                        h.cmd(Cmd::SplitDown);
                        h.settle(Duration::from_secs(5));
                        let p = h.editor_point();
                        h.move_to(p);
                        h.act(&format!("molette {name}"));
                        h.wheel(-20);
                        h.act(&format!("frappe {name}"));
                        h.text("abc");
                        h.key(Key::Enter, Modifiers::NONE);
                        h.act(&format!("groupe suivant {name}"));
                        h.cmd(Cmd::NextGroup);
                        h.keys(Key::PageDown, Modifiers::NONE, 5);
                        h.act(&format!("annuler {name}"));
                        h.keys(Key::Z, Modifiers::COMMAND, 2);
                        h.act("fermer les groupes");
                        h.cmd(Cmd::CloseGroup);
                        h.cmd(Cmd::CloseGroup);
                        h.key(Key::W, Modifiers::COMMAND);
                        h.settle(Duration::from_secs(5));
                    }
                })
            },
        },
        Scenario {
            name: "recherche_projet",
            run: |c| {
                play("recherche_projet", &c.root, None, |h| {
                    h.act("ouvrir la recherche");
                    h.cmd(Cmd::FindInProject);
                    h.act("taper needle");
                    h.text("needle");
                    h.settle(Duration::from_secs(20));
                    h.act("parcourir les résultats");
                    h.keys(Key::ArrowDown, Modifiers::NONE, 40);
                    h.keys(Key::PageDown, Modifiers::NONE, 10);
                    h.act("valider");
                    h.key(Key::Enter, Modifiers::NONE);
                    h.settle(Duration::from_secs(10));
                })
            },
        },
        Scenario {
            name: "fichiers",
            run: |c| {
                play("fichiers", &c.root, None, |h| {
                    h.act("ouvrir le sélecteur");
                    // Ctrl-Maj-N (Cmd::OpenFile ouvrirait le dialogue natif, zenity).
                    h.cmd(Cmd::GotoFile);
                    h.act("taper");
                    h.text("file1");
                    h.settle(Duration::from_secs(10));
                    h.keys(Key::ArrowDown, Modifiers::NONE, 30);
                    h.act("fermer");
                    h.key(Key::Escape, Modifiers::NONE);
                })
            },
        },
        Scenario {
            name: "autres_vues",
            run: |c| {
                play("autres_vues", &c.root, None, |h| {
                    for f in &c.other_files {
                        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        h.act(&format!("ouvrir {name}"));
                        h.open(f);
                        h.settle(Duration::from_secs(15));
                        let p = h.editor_point();
                        h.act(&format!("cliquer {name}"));
                        h.click(p);
                        h.act(&format!("molette {name}"));
                        h.wheel(-20);
                        h.keys(Key::PageDown, Modifiers::NONE, 5);
                        h.settle(Duration::from_secs(5));
                        h.act("fermer");
                        h.key(Key::W, Modifiers::COMMAND);
                    }
                })
            },
        },
        Scenario {
            name: "palette",
            run: |c| {
                play("palette", &c.root, None, |h| {
                    h.act("palette");
                    h.cmd(Cmd::Palette);
                    h.text("ren");
                    h.keys(Key::ArrowDown, Modifiers::NONE, 10);
                    h.key(Key::Escape, Modifiers::NONE);
                })
            },
        },
    ];
    v.push(Scenario {
        name: "alt_entree",
        run: |c| {
            // TENET_BENCH_ALT_FILE=chemin : un vrai fichier (copié dans le projet du banc).
            let Some(src) = std::env::var("TENET_BENCH_ALT_FILE").ok().map(std::path::PathBuf::from).filter(|p| p.is_file()) else {
                return Report { name: "alt_entree (TENET_BENCH_ALT_FILE absent)".into(), ..Default::default() };
            };
            let dst = c.root.join(src.file_name().unwrap_or_default());
            let _ = std::fs::copy(&src, &dst);
            play("alt_entree", &c.root, None, |h| {
                h.act("ouvrir");
                h.open(&dst);
                h.settle(Duration::from_secs(15));
                let p = h.editor_point();
                h.move_to(p);
                for k in 0..12 {
                    h.act("descendre");
                    h.keys(Key::PageDown, Modifiers::NONE, 3);
                    h.keys(Key::ArrowRight, Modifiers::NONE, 6 + k);
                    h.settle(Duration::from_secs(2));
                    h.act("Alt-Entrée");
                    h.key(Key::Enter, Modifiers::ALT);
                    h.act("fermer le menu");
                    h.key(Key::Escape, Modifiers::NONE);
                }
            })
        },
    });
    v.push(Scenario {
        name: "frappe",
        run: |c| {
            // La réactivité d'un vrai fichier (TENET_BENCH_ALT_FILE) : frappe, curseur, image
            // redessinée sans événement (survol, redimensionnement : le coût plancher).
            let Some(src) = std::env::var("TENET_BENCH_ALT_FILE").ok().map(std::path::PathBuf::from).filter(|p| p.is_file()) else {
                return Report { name: "frappe (TENET_BENCH_ALT_FILE absent)".into(), ..Default::default() };
            };
            // Ses 3 000 premières lignes (taille courante), suivies par git : la gouttière des
            // modifications travaille aussi.
            let dst = c.root.join(format!("frappe-{}", src.file_name().unwrap_or_default().to_string_lossy()));
            let text = std::fs::read_to_string(&src).unwrap_or_default();
            let _ = std::fs::write(&dst, text.split_inclusive('\n').take(3000).collect::<String>());
            for args in [&["add", "--", dst.to_string_lossy().as_ref()][..], &["commit", "-q", "-m", "frappe"]] {
                let _ = std::process::Command::new("git").args(args).current_dir(&c.root).env("GIT_AUTHOR_NAME", "bench").env("GIT_AUTHOR_EMAIL", "bench@example.invalid").env("GIT_COMMITTER_NAME", "bench").env("GIT_COMMITTER_EMAIL", "bench@example.invalid").output();
            }
            play("frappe", &c.root, None, |h| {
                h.act("ouvrir");
                h.open(&dst);
                h.settle(Duration::from_secs(15));
                let p = h.editor_point();
                h.move_to(p);
                h.keys(Key::PageDown, Modifiers::NONE, 12);
                h.key(Key::End, Modifiers::NONE);
                h.settle(Duration::from_secs(5));
                h.act("image sans événement");
                for _ in 0..60 {
                    h.frame(Vec::new());
                }
                h.act("curseur");
                h.keys(Key::ArrowDown, Modifiers::NONE, 30);
                h.keys(Key::ArrowLeft, Modifiers::NONE, 20);
                h.keys(Key::ArrowUp, Modifiers::NONE, 30);
                h.act("frappe");
                h.key(Key::Enter, Modifiers::NONE);
                h.text("$total = $this->compute($client, 42) + strlen('abc');");
                h.key(Key::Enter, Modifiers::NONE);
                h.text("// commentaire de test pour le banc de frappe");
                h.act("effacer");
                h.keys(Key::Backspace, Modifiers::NONE, 20);
                h.settle(Duration::from_secs(5));
                h.act("survol");
                for k in 0..40 {
                    h.move_to(pos2(p.x - 200.0 + k as f32 * 9.0, p.y + (k % 7) as f32 * 11.0));
                }
                h.settle(Duration::from_secs(5));
            })
        },
    });
    v.extend(navigation::scenarios());
    v.extend(views::scenarios());
    v.extend(hex::scenarios());
    v.extend(extreme::scenarios());
    v.extend(scroll::scenarios());
    v.extend(reel::scenarios());
    v.extend(langue::scenarios());
    v
}

/// Supprime le dossier du banc : les droits retirés par le corpus (fichier et dossier
/// illisibles) sont d'abord rendus, sinon la suppression échoue et chaque passage laisse ~40 000
/// fichiers dans le dossier temporaire.
fn remove_bench_dir(base: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for locked in ["projet/weird/locked_dir", "projet/weird/locked.php"] {
            let _ = std::fs::set_permissions(base.join(locked), std::fs::Permissions::from_mode(0o755));
        }
        for dir in ["extreme/speciaux", "extreme/projet", "extreme/projet/tree"] {
            extreme::xcorpus::unlock(&base.join(dir));
        }
    }
    let _ = std::fs::remove_dir_all(base);
}

/// Met HOME et les dossiers XDG dans `dir` : rien de l'utilisateur n'est lu ni écrit.
fn isolate(dir: &Path) {
    for (var, sub) in [("HOME", "home"), ("XDG_CONFIG_HOME", "config"), ("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache"), ("APPDATA", "appdata"), ("LOCALAPPDATA", "localappdata")] {
        let p = dir.join(sub);
        let _ = std::fs::create_dir_all(&p);
        // SAFETY : au début du test, seul (--test-threads=1), avant tout fil de l'application.
        unsafe { std::env::set_var(var, &p) };
    }
    // SAFETY : idem.
    unsafe { std::env::set_var("TENET_TEST_ISOLATED", "1") };
}

/// Mémoire du processus pendant un scénario (Linux : /proc/self) : résidente au début, pic
/// (VmHWM remis à zéro avant le scénario par clear_refs) et à la fin, en Mo.
mod memory {
    fn status(key: &str) -> Option<f64> {
        let s = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = s.lines().find(|l| l.starts_with(key))?;
        Some(line[key.len()..].trim().trim_end_matches("kB").trim().parse::<f64>().ok()? / 1024.0)
    }

    /// Remet le pic à zéro ; la mémoire résidente au début.
    pub fn start() -> Option<f64> {
        let _ = std::fs::write("/proc/self/clear_refs", "5");
        status("VmRSS:")
    }

    pub fn report(before: Option<f64>) -> Option<String> {
        let (b, peak, end) = (before?, status("VmHWM:")?, status("VmRSS:")?);
        Some(format!("début {b:.0} Mo · pic {peak:.0} Mo · fin {end:.0} Mo"))
    }
}

/// Le banc complet : corpus, scénarios, rapport. Échoue s'il y a une panique, ou une image au-
/// delà du budget (TENET_BENCH_BUDGET, 16 ms par défaut ; 0 : seulement le rapport).
#[test]
#[ignore]
fn bench_app() {
    let base = std::env::temp_dir().join(format!("tenet-bench-{}", std::process::id()));
    remove_bench_dir(&base);
    isolate(&base.join("env"));
    let t = Instant::now();
    let corpus = corpus::build(&base.join("projet"));
    println!("corpus : {} fichiers en {:.1} s ({})", corpus.count, t.elapsed().as_secs_f64(), corpus.root.display());
    let only: Vec<String> = std::env::var("TENET_BENCH_ONLY").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
    let budget: f64 = std::env::var("TENET_BENCH_BUDGET").ok().and_then(|b| b.parse().ok()).unwrap_or(16.0);
    let mut out = String::new();
    let mut failures = Vec::new();
    for s in scenarios().into_iter().filter(|s| only.is_empty() || only.iter().any(|o| o == s.name)) {
        let before = memory::start();
        let t = Instant::now();
        let r = (s.run)(&corpus);
        let (worst, at) = r.max();
        out.push_str(&format!(
            "\n== {} : {} images en {:.1} s · médiane {:.2} ms · p95 {:.2} ms · pire {:.1} ms ({at})\n",
            r.name,
            r.frames.len(),
            t.elapsed().as_secs_f64(),
            r.percentile(0.5),
            r.percentile(0.95),
            worst
        ));
        // Par action : le temps de processeur médian et le pire (l'heure dépend de la charge).
        let mut actions: Vec<&str> = Vec::new();
        for (l, _) in &r.frames {
            if !actions.contains(&l.as_str()) {
                actions.push(l);
            }
        }
        if !r.cpu.is_empty() {
            out.push_str(&format!("   processeur : médiane {:.2} ms · p95 {:.2} ms\n", Report::pct(r.cpu.clone(), 0.5), Report::pct(r.cpu.clone(), 0.95)));
            // L'attente (heure moins processeur) : le fil prêt mais pas servi, ou endormi.
            let wait: Vec<f64> = r.frames.iter().zip(&r.cpu).map(|(f, c)| (f.1 - c).max(0.0)).collect();
            let total: f64 = wait.iter().sum();
            let wall: f64 = r.frames.iter().map(|f| f.1).sum();
            let rd = r.run_delay.clone();
            out.push_str(&format!("   file d'attente de l'ordonnanceur : {:.0} ms en tout · p95 {:.2} ms · p99 {:.2} ms · pire {:.1} ms\n", rd.iter().sum::<f64>(), Report::pct(rd.clone(), 0.95), Report::pct(rd.clone(), 0.99), Report::pct(rd, 1.0)));
            out.push_str(&format!("   attente : {:.0} ms en tout ({:.0} % de l'heure) · p95 {:.2} ms · p99 {:.2} ms · pire {:.1} ms · images au-delà de 16 ms : {}\n", total, 100.0 * total / wall.max(1e-9), Report::pct(wait.clone(), 0.95), Report::pct(wait.clone(), 0.99), Report::pct(wait, 1.0), r.frames.iter().filter(|f| f.1 > 16.0).count()));
            if r.instr.iter().any(|&i| i > 0.0) {
                out.push_str(&format!("   instructions : médiane {:.2} M · p95 {:.2} M · total {:.0} M\n", Report::pct(r.instr.clone(), 0.5), Report::pct(r.instr.clone(), 0.95), r.instr.iter().sum::<f64>()));
            }
            if std::env::var_os("TENET_BENCH_CPU").is_some() {
                for a in actions {
                    let v: Vec<f64> = r.frames.iter().zip(&r.cpu).filter(|(f, _)| f.0 == a).map(|(_, c)| *c).collect();
                    let rd: Vec<f64> = r.frames.iter().zip(&r.run_delay).filter(|(f, _)| f.0 == a).map(|(_, d)| *d).collect();
                    let mi: Vec<f64> = r.frames.iter().zip(&r.instr).filter(|(f, _)| f.0 == a).map(|(_, i)| *i).collect();
                    out.push_str(&format!("     {a} : {} images · médiane {:.2} · p95 {:.2} · pire {:.2} ms · file d'attente {:.0} ms, p95 {:.2} ms · instructions : médiane {:.2} M, moyenne {:.2} M\n", v.len(), Report::pct(v.clone(), 0.5), Report::pct(v.clone(), 0.95), Report::pct(v, 1.0), rd.iter().sum::<f64>(), Report::pct(rd, 0.95), Report::pct(mi.clone(), 0.5), mi.iter().sum::<f64>() / mi.len().max(1) as f64));
                }
            }
        }
        // TENET_BENCH_STEPS=1 : par action, le temps de chaque étape de la boucle d'image
        // (médiane, p95, pire), celles qui dépassent 0,3 ms au pire.
        if std::env::var_os("TENET_BENCH_STEPS").is_some() && !r.steps.is_empty() {
            let mut acts: Vec<&str> = Vec::new();
            for (l, _) in &r.frames {
                if !acts.contains(&l.as_str()) {
                    acts.push(l);
                }
            }
            for a in acts {
                let frames: Vec<&Vec<(&str, u64)>> = r.frames.iter().zip(&r.steps).filter(|(f, _)| f.0 == a).map(|(_, s)| s).collect();
                let mut labels: Vec<&str> = Vec::new();
                for s in &frames {
                    for (l, _) in s.iter() {
                        if !labels.contains(l) {
                            labels.push(l);
                        }
                    }
                }
                let mut lines = Vec::new();
                for l in labels {
                    let v: Vec<f64> = frames.iter().map(|s| s.iter().filter(|x| x.0 == l).map(|x| x.1).sum::<u64>() as f64 / 1000.0).collect();
                    // En instructions (millions), le seuil est plus bas : les petites étapes comptent.
                    let floor = if std::env::var("TENET_BENCH_STEPS").is_ok_and(|v| v == "instr") { 0.03 } else { 0.3 };
                    if Report::pct(v.clone(), 1.0) >= floor {
                        let total: f64 = v.iter().sum();
                        lines.push(format!("{l} {:.2}/{:.2}/{:.1} Σ{total:.1}", Report::pct(v.clone(), 0.5), Report::pct(v.clone(), 0.95), Report::pct(v, 1.0)));
                    }
                }
                out.push_str(&format!("     [{a}] {} images · étapes (médiane/p95/pire ms, Σ total) : {}\n", frames.len(), lines.join(", ")));
            }
        }
        // TENET_BENCH_FRAMES=action : chaque image de cette action, ses étapes au-delà de 1.
        if let Ok(a) = std::env::var("TENET_BENCH_FRAMES") {
            for (k, ((f, s), i)) in r.frames.iter().zip(&r.steps).zip(&r.instr).enumerate().filter(|(_, ((f, _), _))| f.0 == a) {
                let big: Vec<String> = s.iter().filter(|x| x.1 >= 1000).map(|(l, v)| format!("{l} {:.1}", *v as f64 / 1000.0)).collect();
                out.push_str(&format!("     image {k} ({}) : {:.1} ms, {i:.1} M · {}\n", f.0, f.1, big.join(", ")));
            }
            // TENET_BENCH_FRAMES=action : en plus, chaque image de cette action, étape par étape
            // (celles au-dessus du seuil), pour voir laquelle coûte dans les pires.
            if let Ok(want) = std::env::var("TENET_BENCH_FRAMES") {
                for (k, (f, s)) in r.frames.iter().zip(&r.steps).filter(|(f, _)| f.0 == want).enumerate() {
                    let parts: Vec<String> = s.iter().filter(|x| x.1 >= 300).map(|(l, v)| format!("{l} {:.1}", *v as f64 / 1000.0)).collect();
                    out.push_str(&format!("       {want} n° {k} : {:.2} ms · {}\n", f.1, parts.join(", ")));
                }
            }
        }
        if let Some(m) = memory::report(before) {
            out.push_str(&format!("   mémoire : {m}\n"));
        }
        if let Some(p) = &r.panic {
            out.push_str(&format!("   PANIQUE : {p}\n"));
            failures.push(format!("{} : panique", r.name));
        }
        for n in &r.notes {
            out.push_str(&format!("   {n}\n"));
        }
        for u in &r.unsettled {
            out.push_str(&format!("   jamais calme : {u}\n"));
        }
        let over = r.over(budget);
        for (l, n, w) in &over {
            out.push_str(&format!("   > {budget} ms : {l} — {n} image(s), pire {w:.1} ms\n"));
        }
        if budget > 0.0 && !over.is_empty() {
            failures.push(format!("{} : {} action(s) au-delà de {budget} ms", r.name, over.len()));
        }
    }
    // Ce que le chien de garde de l'application a noté pendant le banc.
    if let Ok(slow) = std::fs::read_to_string(crate::prof::slow_log_path()) {
        let blocked: Vec<&str> = slow.lines().filter(|l| l.contains("BLOQUÉE")).collect();
        if !blocked.is_empty() {
            out.push_str(&format!("\nchien de garde : {} blocage(s)\n{}\n", blocked.len(), blocked.join("\n")));
        }
    }
    println!("{out}");
    if let Ok(f) = std::env::var("TENET_BENCH_OUT") {
        let _ = std::fs::write(f, &out);
    }
    remove_bench_dir(&base);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[cfg(test)]
mod scale_tests {
    /// Le hinting des polices suit l'échelle de l'écran quand la fenêtre change d'écran (choisi
    /// sinon une fois pour toutes au lancement).
    #[test]
    fn font_hinting_follows_the_screen_scale() {
        let dir = std::env::temp_dir().join(format!("tenet-hinting-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = super::Harness::new(&dir, None);
        let hinting = |h: &super::Harness| h.ctx.global_style().visuals.text_options.font_hinting;
        assert_eq!(hinting(&h), crate::theme::hinting_at(h.ctx.pixels_per_point()));
        // Le style d'un autre écran (comme au lancement sur l'autre) : rattrapé à l'image suivante.
        let other = !hinting(&h);
        h.ctx.all_styles_mut(|s| s.visuals.text_options.font_hinting = other);
        h.frame(Vec::new());
        assert_eq!(hinting(&h), crate::theme::hinting_at(h.ctx.pixels_per_point()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
