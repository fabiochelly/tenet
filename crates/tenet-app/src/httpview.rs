//! Le client HTTP des fichiers `.http` / `.rest`, comme celui d'IntelliJ : barre au-dessus de
//! l'éditeur (environnement, exécution), requêtes envoyées sur un fil à part (reqwest, la pile
//! rustls du module base de données), et panneau de réponse : état coloré, durée, taille, en-têtes repliables,
//! corps remis en forme et coloré par la coloration de tenet, vue brute, copie, ouverture dans
//! un onglet. Un court historique des réponses par requête, en mémoire.
//!
//! Rien de lourd sur le fil de l'interface : le corps est mis en forme et coloré par le fil de
//! la requête ; l'affichage ne met en page que les lignes visibles.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontFamily, FontId, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use tenet_core::http::{self, BodyPart, Vars};
use tenet_core::{Document, Highlight, Language};

use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::{theme, widgets};

/// Réponses gardées par requête.
const HISTORY: usize = 10;
const PUBLIC_ENV: &str = "http-client.env.json";
const PRIVATE_ENV: &str = "http-client.private.env.json";
/// Au-delà, le corps n'est ni remis en forme ni coloré.
const HIGHLIGHT_MAX: usize = 2 * 1024 * 1024;
/// Lignes affichées au plus, et caractères par ligne (le texte entier reste copiable).
const SHOW_MAX_LINES: usize = 200_000;
const SHOW_MAX_COLS: usize = 4_000;
const TIMEOUT: Duration = Duration::from_secs(60);

/// Ce qui a été envoyé, variables remplacées.
#[derive(Clone, Default)]
pub struct Sent {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub struct Received {
    pub status: u16,
    pub reason: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// L'URL finale, après les redirections.
    pub url: String,
}

/// Un texte prêt à afficher : ses lignes et leur coloration (colonnes en caractères).
struct Shown {
    text: String,
    lines: Vec<String>,
    spans: Vec<Vec<(usize, usize, Highlight)>>,
}

impl Shown {
    fn new(text: String, lang: Language, highlight: bool) -> Self {
        let mut lines: Vec<String> = text
            .split('\n')
            .take(SHOW_MAX_LINES)
            .map(|l| {
                let l = l.strip_suffix('\r').unwrap_or(l);
                if l.len() > SHOW_MAX_COLS { l.chars().take(SHOW_MAX_COLS).chain(std::iter::once('…')).collect() } else { l.to_string() }
            })
            .collect();
        if lines.last().is_some_and(|l| l.is_empty()) && lines.len() > 1 {
            lines.pop();
        }
        let spans = if highlight && lang != Language::Plain && text.len() <= HIGHLIGHT_MAX {
            let doc = Document::new(&text, lang);
            doc.highlight_lines(0..lines.len())
        } else {
            Vec::new()
        };
        Self { text, lines, spans }
    }
}

/// Une requête exécutée et sa réponse (ou son erreur).
pub struct Exchange {
    at: SystemTime,
    sent: Sent,
    result: Result<Received, String>,
    elapsed: Duration,
    lang: Language,
    binary: bool,
    /// Corps remis en forme et coloré.
    pretty: Shown,
    /// Réponse brute : ligne d'état, en-têtes, corps tel quel.
    raw: Shown,
}

type Key = (PathBuf, String);

struct Job {
    key: Key,
    started: Instant,
    slot: Arc<Mutex<Option<Exchange>>>,
}

/// Ce que l'application doit faire pour le client.
pub enum Action {
    /// Ouvrir un texte dans un nouvel onglet sans fichier.
    Scratch(String, Language),
    /// Ouvrir un fichier (le fichier d'environnements).
    Open(PathBuf),
    Message(String, bool),
}

/// Les fichiers d'environnements trouvés pour un dossier.
#[derive(Clone)]
struct EnvFiles {
    dir: Option<PathBuf>,
    public: Option<String>,
    private: Option<String>,
    names: Vec<String>,
    stamp: (Option<SystemTime>, Option<SystemTime>),
    checked: Instant,
}

#[derive(Default)]
pub struct HttpClient {
    /// L'environnement choisi (None : aucun, seulement `$shared`).
    pub env: Option<String>,
    envs: HashMap<PathBuf, EnvFiles>,
    job: Option<Job>,
    history: HashMap<Key, VecDeque<Arc<Exchange>>>,
    /// La requête affichée, et le rang de la réponse dans son historique (0 : la dernière).
    current: Option<(Key, usize)>,
    /// Le panneau de réponse est ouvert.
    pub open: bool,
    raw: bool,
    headers_open: bool,
    request_open: bool,
    /// Lignes des requêtes du document : (chemin, version) → lignes.
    marks: Option<(Option<PathBuf>, u64, Vec<usize>)>,
}

fn status_color(status: u16) -> Color32 {
    match status {
        200..=299 => theme::SUCCESS,
        300..=399 => theme::ACCENT_TEXT,
        400..=499 => theme::WARNING,
        500..=599 => theme::DANGER,
        _ => theme::MUTED,
    }
}

fn size_text(n: usize) -> String {
    http::human_size(n, [t("o"), t("Ko"), t("Mo")])
}

fn ms_text(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 10_000 { format!("{ms} ms") } else { format!("{:.1} s", d.as_secs_f32()) }
}

fn ago(at: SystemTime) -> String {
    let s = at.elapsed().map_or(0, |d| d.as_secs());
    if s < 60 {
        t("à l'instant").to_string()
    } else if s < 3600 {
        tr!("il y a {} min", s / 60)
    } else {
        tr!("il y a {} h", s / 3600)
    }
}

/// Le dossier des fichiers d'environnements : celui du fichier .http ou l'un de ses parents,
/// sans sortir du projet (ni remonter de plus de 8 niveaux hors projet).
fn find_env_dir(file_dir: &Path, root: &Path) -> Option<PathBuf> {
    let inside = file_dir.starts_with(root);
    for (i, d) in file_dir.ancestors().enumerate() {
        if d.join(PUBLIC_ENV).is_file() || d.join(PRIVATE_ENV).is_file() {
            return Some(d.to_path_buf());
        }
        if (inside && d == root) || (!inside && i >= 8) {
            break;
        }
    }
    None
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// La langue d'un corps : d'après Content-Type, sinon d'après son début.
fn body_language(content_type: &str, body: &str) -> Language {
    let ct = content_type.to_ascii_lowercase();
    let head = body.trim_start();
    if ct.contains("json") {
        Language::Json
    } else if ct.contains("html") {
        Language::Html
    } else if ct.contains("xml") {
        Language::Xml
    } else if ct.contains("javascript") || ct.contains("ecmascript") {
        Language::JavaScript
    } else if ct.contains("css") {
        Language::Css
    } else if (head.starts_with('{') || head.starts_with('[')) && http::pretty_json(head).is_some() {
        Language::Json
    } else if head.starts_with("<!") || head.to_ascii_lowercase().starts_with("<html") {
        Language::Html
    } else if head.starts_with("<?xml") {
        Language::Xml
    } else {
        Language::Plain
    }
}

fn is_binary(content_type: &str, body: &[u8]) -> bool {
    let ct = content_type.to_ascii_lowercase();
    let textual = ct.starts_with("text/") || ct.contains("json") || ct.contains("xml") || ct.contains("javascript") || ct.contains("x-www-form-urlencoded");
    let typed_binary = ["image/", "audio/", "video/", "application/octet-stream", "application/pdf", "application/zip", "font/"].iter().any(|p| ct.starts_with(p));
    typed_binary || (!textual && body.iter().take(8192).any(|&b| b == 0))
}

fn describe(e: &reqwest::Error) -> String {
    let mut s = if e.is_timeout() {
        tr!("Délai dépassé ({} s)", TIMEOUT.as_secs())
    } else if e.is_connect() {
        t("Connexion impossible").to_string()
    } else if e.is_redirect() {
        t("Trop de redirections").to_string()
    } else if e.is_builder() {
        t("Requête invalide").to_string()
    } else {
        t("Échec de la requête").to_string()
    };
    let mut seen: Vec<String> = Vec::new();
    let mut src: Option<&dyn std::error::Error> = Some(e);
    while let Some(x) = src {
        let m = x.to_string();
        if !seen.iter().any(|s| s.contains(&m)) {
            s.push_str("\n• ");
            s.push_str(&m);
            seen.push(m);
        }
        src = x.source();
    }
    s
}

/// Variables remplacées, fichiers inclus : la requête telle qu'elle partira. Erreur : son
/// message, et si des variables manquent.
fn resolve(req: &http::Request, vars: &Vars, dir: &Path) -> Result<(Sent, Vec<u8>), (String, bool)> {
    let mut missing: Vec<String> = Vec::new();
    let mut apply = |s: &str| match vars.apply(s) {
        Ok(v) => v,
        Err(names) => {
            for n in names {
                if !missing.contains(&n) {
                    missing.push(n);
                }
            }
            s.to_string()
        }
    };
    let mut url = apply(&req.url);
    let headers: Vec<(String, String)> = req.headers.iter().map(|(k, v)| (apply(k), apply(v))).collect();
    let mut body: Vec<u8> = Vec::new();
    for (i, part) in req.body.iter().enumerate() {
        if i > 0 {
            body.push(b'\n');
        }
        match part {
            BodyPart::Text(s) => body.extend_from_slice(apply(s).as_bytes()),
            BodyPart::File { path, substitute } => {
                let p = apply(path);
                let full = if Path::new(&p).is_absolute() { PathBuf::from(&p) } else { dir.join(&p) };
                // `< /dev/zero` ou une FIFO : lus sans fin (la mémoire se remplit) ; refusés.
                let regular = || if full.exists() && !tenet_core::document::is_readable_file(&full) { Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "FIFO, périphérique ou dossier")) } else { std::fs::read(&full) };
                let bytes = regular().map_err(|e| (tr!("Fichier du corps illisible : {} ({})", full.display(), e), false))?;
                if *substitute {
                    body.extend_from_slice(apply(&String::from_utf8_lossy(&bytes)).as_bytes());
                } else {
                    body.extend_from_slice(&bytes);
                }
            }
        }
    }
    if !missing.is_empty() {
        return Err((tr!("Variables non définies : {}", missing.join(", ")), true));
    }
    // `/chemin` avec un en-tête Host ; sans schéma : http://.
    if url.starts_with('/')
        && let Some((_, host)) = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("host"))
    {
        url = format!("http://{host}{url}");
    } else if !url.contains("://") {
        url = format!("http://{url}");
    }
    let sent = Sent { method: req.method.clone(), url, headers, body: String::from_utf8_lossy(&body).into_owned() };
    Ok((sent, body))
}

fn send(sent: &Sent, body: Vec<u8>, follow: bool, timeout: Duration) -> Result<Received, String> {
    let client = reqwest::blocking::Client::builder()
        .redirect(if follow { reqwest::redirect::Policy::limited(10) } else { reqwest::redirect::Policy::none() })
        .timeout(timeout)
        .user_agent(concat!("Tenet-HTTP-Client/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| describe(&e))?;
    let method = reqwest::Method::from_bytes(sent.method.as_bytes()).map_err(|_| tr!("Méthode invalide : {}", sent.method))?;
    let mut rb = client.request(method, &sent.url);
    for (k, v) in &sent.headers {
        let name = reqwest::header::HeaderName::from_bytes(k.as_bytes()).map_err(|_| tr!("En-tête invalide : {}", k))?;
        let value = reqwest::header::HeaderValue::from_str(v).map_err(|_| tr!("En-tête invalide : {}", k))?;
        rb = rb.header(name, value);
    }
    if !body.is_empty() {
        rb = rb.body(body);
    }
    let resp = rb.send().map_err(|e| describe(&e))?;
    let status = resp.status();
    let version = format!("{:?}", resp.version());
    let headers = resp.headers().iter().map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned())).collect();
    let url = resp.url().to_string();
    let body = resp.bytes().map_err(|e| describe(&e))?.to_vec();
    Ok(Received { status: status.as_u16(), reason: status.canonical_reason().unwrap_or("").to_string(), version, headers, body, url })
}

/// Sur le fil de la requête : envoi, puis mise en forme et coloration du corps.
fn execute(req: http::Request, vars: Vars, dir: PathBuf, hint: Option<&'static str>) -> Exchange {
    let at = SystemTime::now();
    let started = Instant::now();
    let follow = req.tag("no-redirect").is_none();
    let timeout = req.tag("timeout").and_then(|v| v.trim().parse::<u64>().ok()).map_or(TIMEOUT, Duration::from_secs);
    let (sent, result) = match resolve(&req, &vars, &dir) {
        Ok((sent, body)) => {
            let r = send(&sent, body, follow, timeout);
            (sent, r)
        }
        Err((e, missing)) => {
            let e = match hint {
                Some(h) if missing => format!("{e}\n{h}"),
                _ => e,
            };
            (Sent { method: req.method.clone(), url: req.url.clone(), ..Default::default() }, Err(e))
        }
    };
    let elapsed = started.elapsed();
    let empty = || Shown::new(String::new(), Language::Plain, false);
    let (lang, binary, pretty, raw) = match &result {
        Ok(r) => {
            let ct = r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-type")).map_or("", |(_, v)| v.as_str());
            let binary = is_binary(ct, &r.body);
            let text = if binary { String::new() } else { String::from_utf8_lossy(&r.body).into_owned() };
            let lang = if binary { Language::Plain } else { body_language(ct, &text) };
            let pretty_text = if lang == Language::Json && text.len() <= HIGHLIGHT_MAX { http::pretty_json(&text).unwrap_or_else(|| text.clone()) } else { text.clone() };
            let mut raw = format!("{} {} {}\n", r.version, r.status, r.reason);
            for (k, v) in &r.headers {
                raw.push_str(&format!("{k}: {v}\n"));
            }
            raw.push('\n');
            raw.push_str(&text);
            (lang, binary, Shown::new(pretty_text, lang, true), Shown::new(raw, Language::Plain, false))
        }
        Err(_) => (Language::Plain, false, empty(), empty()),
    };
    Exchange { at, sent, result, elapsed, lang, binary, pretty, raw }
}

/// Une ligne colorée.
fn line_job(text: &str, spans: Option<&Vec<(usize, usize, Highlight)>>, font: &FontId) -> LayoutJob {
    let mut job = LayoutJob::default();
    let plain = TextFormat { font_id: font.clone(), color: theme::CODE_TEXT, ..Default::default() };
    let Some(spans) = spans.filter(|s| !s.is_empty()) else {
        job.append(text, 0.0, plain);
        return job;
    };
    let bytes: Vec<usize> = text.char_indices().map(|(b, _)| b).chain(std::iter::once(text.len())).collect();
    let at = |c: usize| bytes[c.min(bytes.len() - 1)];
    let mut pos = 0;
    for &(s, e, hl) in spans {
        let (s, e) = (at(s), at(e));
        if s < pos || e <= s {
            continue;
        }
        if s > pos {
            job.append(&text[pos..s], 0.0, plain.clone());
        }
        let (color, italic) = theme::syntax(hl);
        let font_id = if italic { FontId::new(font.size, FontFamily::Name(crate::fonts::CODE_ITALIC.into())) } else { font.clone() };
        job.append(&text[s..e], 0.0, TextFormat { font_id, color, ..Default::default() });
        pos = e;
    }
    if pos < text.len() {
        job.append(&text[pos..], 0.0, plain);
    }
    job
}

/// Un bouton à libellé, dessiné : `primary` en vert. Renvoie sa réponse.
fn button(ui: &mut Ui, r: Rect, id: &str, label: &str, primary: bool, play: bool) -> egui::Response {
    let resp = ui.interact(r, ui.scope_id().with(("http-btn", id)), Sense::click());
    let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
    let pt = ui.painter();
    let (fill, border) = if primary { (theme::mix(theme::SUCCESS.gamma_multiply(0.20), theme::SUCCESS.gamma_multiply(0.34), h), theme::SUCCESS.gamma_multiply(0.7)) } else { (theme::mix(theme::RAISE, theme::RAISE_2, h), theme::BORDER_STRONG) };
    pt.rect(r, 6.0, fill, Stroke::new(1.0, border), StrokeKind::Inside);
    let mut x = r.min.x + 10.0;
    if play {
        triangle(pt, pos2(x + 4.0, r.center().y), 4.5, theme::SUCCESS);
        x += 14.0;
    }
    let g = pt.layout_no_wrap(label.to_string(), widgets::semibold(12.0), theme::TEXT);
    pt.galley(pos2(x, r.center().y - g.size().y / 2.0), g, theme::TEXT);
    resp
}

fn button_width(ui: &Ui, label: &str, play: bool) -> f32 {
    ui.painter().layout_no_wrap(label.to_string(), widgets::semibold(12.0), theme::TEXT).size().x + 20.0 + if play { 14.0 } else { 0.0 }
}

fn triangle(pt: &egui::Painter, c: egui::Pos2, h: f32, color: Color32) {
    pt.add(egui::Shape::convex_polygon(vec![pos2(c.x - h * 0.75, c.y - h), pos2(c.x + h, c.y), pos2(c.x - h * 0.75, c.y + h)], color, Stroke::NONE));
}

fn spinner(ui: &Ui, c: egui::Pos2, r: f32) {
    let a = ui.input(|i| i.time) as f32 * 5.0;
    ui.painter().add(egui::Shape::line((0..12).map(|k| {
        let t = a + k as f32 * 0.4;
        c + vec2(t.cos(), t.sin()) * r
    }).collect(), Stroke::new(1.5, theme::ACCENT_TEXT)));
    ui.ctx().request_repaint_after(Duration::from_millis(60));
}

impl HttpClient {
    /// Une requête est en cours (banc d'essai).
    #[cfg(test)]
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Les lignes des requêtes d'un document .http (▶ dans la gouttière), recalculées à chaque
    /// version seulement.
    pub fn run_lines(&mut self, doc: &Document) -> Vec<usize> {
        let fresh = self.marks.as_ref().is_some_and(|(p, v, _)| *p == doc.path && *v == doc.version());
        if !fresh {
            let lines = http::parse(&doc.rope.to_string()).requests.iter().map(|r| r.line).collect();
            self.marks = Some((doc.path.clone(), doc.version(), lines));
        }
        self.marks.as_ref().map(|m| m.2.clone()).unwrap_or_default()
    }

    fn env_files(&mut self, file: &Path, root: &Path) -> EnvFiles {
        let dir = file.parent().unwrap_or(root).to_path_buf();
        if let Some(e) = self.envs.get(&dir)
            && e.checked.elapsed() < Duration::from_secs(2)
        {
            return e.clone();
        }
        let found = find_env_dir(&dir, root);
        let (pp, pv) = match &found {
            Some(d) => (Some(d.join(PUBLIC_ENV)), Some(d.join(PRIVATE_ENV))),
            None => (None, None),
        };
        let stamp = (pp.as_deref().and_then(mtime), pv.as_deref().and_then(mtime));
        let cached = self.envs.get(&dir).filter(|e| e.dir == found && e.stamp == stamp).cloned();
        let files = match cached {
            Some(mut e) => {
                e.checked = Instant::now();
                e
            }
            None => {
                let public = pp.as_deref().and_then(|p| std::fs::read_to_string(p).ok());
                let private = pv.as_deref().and_then(|p| std::fs::read_to_string(p).ok());
                let names = http::env_names(public.as_deref(), private.as_deref());
                EnvFiles { dir: found, public, private, names, stamp, checked: Instant::now() }
            }
        };
        self.envs.insert(dir, files.clone());
        files
    }

    /// Exécute la requête qui contient la ligne, sur un fil à part. Erreur : pas de requête là.
    pub fn run(&mut self, ctx: &egui::Context, doc: &Document, line: usize, root: &Path) -> Result<(), String> {
        let file = http::parse(&doc.rope.to_string());
        let Some(req) = file.request_at(line).cloned() else {
            return Err(t("Pas de requête HTTP sous le curseur").to_string());
        };
        let path = doc.path.clone().unwrap_or_else(|| root.join("scratch.http"));
        let dir = path.parent().unwrap_or(root).to_path_buf();
        let envs = self.env_files(&path, root);
        if self.env.as_ref().is_some_and(|e| !envs.names.contains(e)) {
            self.env = None;
        }
        let env = http::env_vars(envs.public.as_deref(), envs.private.as_deref(), self.env.as_deref().unwrap_or("$shared")).map_err(|e| tr!("Environnement illisible : {}", e))?;
        let hint = (self.env.is_none() && !envs.names.is_empty()).then(|| t("Choisissez un environnement dans la barre au-dessus du fichier."));
        let vars = Vars { file: file.vars_at(req.line), env };
        let key = (path, req.title());
        let slot = Arc::new(Mutex::new(None));
        let out = slot.clone();
        let ctx2 = ctx.clone();
        std::thread::Builder::new()
            .name("tenet-http".into())
            .spawn(move || {
                let ex = execute(req, vars, dir, hint);
                *out.lock().unwrap() = Some(ex);
                ctx2.request_repaint();
            })
            .map_err(|e| e.to_string())?;
        self.job = Some(Job { key: key.clone(), started: Instant::now(), slot });
        self.current = Some((key, 0));
        self.open = true;
        Ok(())
    }

    /// Range la réponse arrivée.
    fn poll(&mut self) {
        let done = self.job.as_ref().and_then(|j| j.slot.lock().unwrap().take());
        if let Some(ex) = done {
            let job = self.job.take().unwrap();
            let list = self.history.entry(job.key.clone()).or_default();
            list.push_front(Arc::new(ex));
            list.truncate(HISTORY);
            if self.current.as_ref().is_some_and(|(k, _)| *k == job.key) {
                self.current = Some((job.key, 0));
            }
        }
    }

    /// Un panneau de réponse à montrer pour ce fichier.
    pub fn has_panel(&self) -> bool {
        self.open && self.current.is_some()
    }

    /// La barre au-dessus d'un fichier .http : nombre de requêtes, environnement, exécution.
    pub fn bar(&mut self, ui: &mut Ui, doc: &Document, root: &Path) -> Option<Action> {
        self.poll();
        let mut action = None;
        let count = self.run_lines(doc).len();
        let path = doc.path.clone().unwrap_or_else(|| root.join("scratch.http"));
        let envs = self.env_files(&path, root);
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
        let pt = ui.painter().clone();
        pt.rect_filled(bar, 0.0, theme::FIELD);
        pt.hline(bar.x_range(), bar.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        let cy = bar.center().y;
        // De droite à gauche : Exécuter, environnement, réponse.
        let mut rx = bar.max.x - 10.0;
        let label = t("Exécuter");
        let w = button_width(ui, label, true);
        let r = Rect::from_min_max(pos2(rx - w, cy - 12.0), pos2(rx, cy + 12.0));
        let running = self.job.is_some();
        if button(ui, r, "run", label, true, true).on_hover_text(format!("{} ({})", t("Exécuter la requête sous le curseur"), crate::i18n::shortcut("Ctrl-Entrée"))).clicked() {
            let line = doc.line_of(doc.primary().head);
            if let Err(e) = self.run(ui.ctx(), doc, line, root) {
                action = Some(Action::Message(e, true));
            }
        }
        rx = r.min.x - 8.0;
        if running {
            spinner(ui, pos2(rx - 8.0, cy), 6.0);
            rx -= 22.0;
        }

        let env_label = match &self.env {
            Some(e) => tr!("Environnement : {}", e),
            None if envs.names.is_empty() => t("Sans environnement").to_string(),
            None => t("Aucun environnement").to_string(),
        };
        let w = button_width(ui, &env_label, false) + 14.0;
        let r = Rect::from_min_max(pos2(rx - w, cy - 12.0), pos2(rx, cy + 12.0));
        let resp = button(ui, r, "env", &env_label, false, false);
        icons::paint(&pt, Icon::ChevronDown, Rect::from_center_size(pos2(r.max.x - 12.0, cy), vec2(12.0, 12.0)), theme::MUTED);
        let tip = match &envs.dir {
            Some(d) => tr!("Environnements de {}", d.display()),
            None => t("Aucun fichier http-client.env.json dans ce dossier ni au-dessus").to_string(),
        };
        let resp = resp.on_hover_text(tip);
        egui::Popup::menu(&resp).frame(widgets::menu_frame()).show(|ui| {
            widgets::width(ui, 260.0);
            if widgets::Item::new(t("Aucun environnement")).checked(Some(self.env.is_none())).show(ui).clicked() {
                self.env = None;
                ui.close();
            }
            for n in &envs.names {
                if widgets::Item::new(n).checked(Some(self.env.as_deref() == Some(n))).show(ui).clicked() {
                    self.env = Some(n.clone());
                    ui.close();
                }
            }
            widgets::sep(ui);
            for (name, label) in [(PUBLIC_ENV, t("Ouvrir http-client.env.json")), (PRIVATE_ENV, t("Ouvrir http-client.private.env.json"))] {
                let p = envs.dir.clone().unwrap_or_else(|| path.parent().unwrap_or(root).to_path_buf()).join(name);
                let exists = p.is_file();
                if widgets::Item::new(label).icon(Some(Icon::FileText)).enabled(exists).show(ui).clicked() {
                    action = Some(Action::Open(p));
                    ui.close();
                }
            }
        });
        rx = r.min.x - 8.0;

        let has_history = self.current.is_some() || !self.history.is_empty();
        if !self.open && has_history {
            let label = t("Réponse");
            let w = button_width(ui, label, false);
            let r = Rect::from_min_max(pos2(rx - w, cy - 12.0), pos2(rx, cy + 12.0));
            if button(ui, r, "show", label, false, false).on_hover_text(t("Afficher la dernière réponse")).clicked() {
                if self.current.is_none() {
                    self.current = self.history.keys().next().map(|k| (k.clone(), 0));
                }
                self.open = true;
            }
            rx = r.min.x - 8.0;
        }
        // À gauche, ce qui tient : titre, nombre de requêtes.
        triangle(&pt, pos2(bar.min.x + 16.0, cy), 5.5, theme::SUCCESS);
        let g = pt.layout_no_wrap(t("Client HTTP").to_string(), widgets::medium(12.5), theme::TEXT);
        let mut x = bar.min.x + 30.0;
        if x + g.size().x < rx {
            pt.galley(pos2(x, cy - g.size().y / 2.0), g.clone(), theme::TEXT);
            x += g.size().x + 12.0;
            let info = if count == 1 { t("1 requête").to_string() } else { tr!("{} requêtes", count) };
            let g = pt.layout_no_wrap(info, FontId::proportional(12.0), theme::FAINT);
            if x + g.size().x < rx {
                pt.galley(pos2(x, cy - g.size().y / 2.0), g, theme::FAINT);
            }
        }
        action
    }

    /// Le panneau de réponse.
    pub fn panel(&mut self, ui: &mut Ui, code: &FontId) -> Option<Action> {
        self.poll();
        let mut action = None;
        let Some((key, index)) = self.current.clone() else { return None };
        let running = self.job.as_ref().filter(|j| j.key == key).map(|j| j.started.elapsed());
        let list: Vec<Arc<Exchange>> = self.history.get(&key).map(|l| l.iter().cloned().collect()).unwrap_or_default();
        let ex = list.get(index).cloned();

        // ---- en-tête : état, durée, taille ; requête ; historique, fermeture
        let w = ui.available_width();
        let (head, _) = ui.allocate_exact_size(vec2(w, 62.0), Sense::hover());
        let pt = ui.painter().clone();
        pt.rect_filled(head, 0.0, theme::FIELD);
        pt.hline(head.x_range(), head.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        let y1 = head.min.y + 20.0;
        let y2 = head.min.y + 45.0;
        let close = Rect::from_center_size(pos2(head.max.x - 18.0, y1), vec2(24.0, 24.0));
        if widgets::icon_button(ui, close, ui.scope_id().with("http-close"), Icon::Cross, 13.0, false).on_hover_text(t("Fermer")).clicked() {
            self.open = false;
        }
        let mut right = close.min.x - 4.0;
        if list.len() > 1 {
            let label = format!("{}/{}", index + 1, list.len());
            let g = pt.layout_no_wrap(label, FontId::proportional(11.5), theme::MUTED);
            let r = Rect::from_min_max(pos2(right - g.size().x - 30.0, y1 - 12.0), pos2(right, y1 + 12.0));
            let resp = ui.interact(r, ui.scope_id().with("http-history"), Sense::click()).on_hover_text(t("Réponses précédentes"));
            let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
            pt.rect_filled(r, 6.0, theme::RAISE_2.gamma_multiply(h));
            icons::paint(&pt, Icon::History, Rect::from_center_size(pos2(r.min.x + 13.0, y1), vec2(14.0, 14.0)), theme::MUTED);
            pt.galley(pos2(r.min.x + 24.0, y1 - g.size().y / 2.0), g, theme::MUTED);
            egui::Popup::menu(&resp).frame(widgets::menu_frame()).show(|ui| {
                widgets::width(ui, 280.0);
                for (i, e) in list.iter().enumerate() {
                    let status = match &e.result {
                        Ok(r) => format!("{} {}", r.status, r.reason),
                        Err(_) => t("Erreur").to_string(),
                    };
                    let label = format!("{status}  ·  {}  ·  {}", ms_text(e.elapsed), ago(e.at));
                    if widgets::Item::new(&label).checked(Some(i == index)).show(ui).clicked() {
                        self.current = Some((key.clone(), i));
                        ui.close();
                    }
                }
            });
            right = r.min.x - 6.0;
        }

        let mut x = head.min.x + 12.0;
        let pill = |x: f32, text: String, color: Color32| -> f32 {
            let g = pt.layout_no_wrap(text, widgets::semibold(12.5), color);
            let r = Rect::from_min_size(pos2(x, y1 - 11.0), vec2(g.size().x + 18.0, 22.0));
            pt.rect(r, 11.0, color.gamma_multiply(0.16), Stroke::new(1.0, color.gamma_multiply(0.55)), StrokeKind::Inside);
            pt.galley(pos2(r.min.x + 9.0, y1 - g.size().y / 2.0), g, color);
            r.max.x + 10.0
        };
        let meta = |x: f32, text: String| -> f32 {
            let g = pt.layout_no_wrap(text, FontId::proportional(12.0), theme::MUTED);
            pt.galley(pos2(x, y1 - g.size().y / 2.0), g.clone(), theme::MUTED);
            x + g.size().x + 12.0
        };
        if let Some(elapsed) = running {
            spinner(ui, pos2(x + 7.0, y1), 6.0);
            x += 22.0;
            meta(x, tr!("Envoi… {}", ms_text(elapsed)));
        } else if let Some(e) = &ex {
            match &e.result {
                Ok(r) => {
                    x = pill(x, format!("{} {}", r.status, r.reason).trim_end().to_string(), status_color(r.status));
                    x = meta(x, ms_text(e.elapsed));
                    x = meta(x, size_text(r.body.len()));
                }
                Err(_) => {
                    x = pill(x, t("Erreur").to_string(), theme::DANGER);
                    x = meta(x, ms_text(e.elapsed));
                }
            }
            if x < right - 60.0 {
                let g = pt.layout_no_wrap(ago(e.at), FontId::proportional(11.5), theme::FAINT);
                pt.galley(pos2(x, y1 - g.size().y / 2.0), g, theme::FAINT);
            }
        }
        // Requête : méthode et URL (envoyée, variables remplacées).
        let (method, url) = match &ex {
            Some(e) if running.is_none() => (e.sent.method.clone(), e.result.as_ref().map_or(e.sent.url.clone(), |r| r.url.clone())),
            _ => (String::new(), key.1.clone()),
        };
        let mut job = LayoutJob::default();
        if !method.is_empty() {
            job.append(&method, 0.0, TextFormat { font_id: widgets::semibold(12.0), color: theme::syntax(Highlight::Keyword).0, ..Default::default() });
            job.append(" ", 0.0, TextFormat::default());
        }
        job.append(&url, 0.0, TextFormat { font_id: FontId::proportional(12.0), color: theme::MUTED, ..Default::default() });
        job.wrap = egui::text::TextWrapping { max_width: (head.max.x - 24.0 - head.min.x).max(20.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let g = pt.layout_job(job);
        let ur = Rect::from_min_size(pos2(head.min.x + 12.0, y2 - g.size().y / 2.0), g.size());
        pt.galley(ur.min, g, theme::MUTED);
        ui.interact(ur, ui.scope_id().with("http-url"), Sense::hover()).on_hover_text(format!("{} — {url}", key.1));

        let Some(ex) = ex.filter(|_| running.is_none()) else {
            return action;
        };

        // ---- erreur
        if let Err(msg) = &ex.result {
            ui.add_space(14.0);
            egui::Frame::new().fill(theme::DANGER.gamma_multiply(0.10)).stroke(Stroke::new(1.0, theme::DANGER.gamma_multiply(0.45))).corner_radius(8).inner_margin(12).outer_margin(egui::Margin::symmetric(12, 0)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(egui::RichText::new(msg).color(theme::TEXT).size(12.5)).wrap());
            });
            return action;
        }
        let Ok(resp) = &ex.result else { return action };

        // ---- barre d'outils : réponse / brut, copier, ouvrir
        ui.add_space(8.0);
        let (bar, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
        let cy = bar.center().y;
        let mut x = bar.min.x + 12.0;
        let seg_labels = [t("Réponse"), t("Brut")];
        let widths: Vec<f32> = seg_labels.iter().map(|l| pt.layout_no_wrap(l.to_string(), widgets::medium(12.0), theme::TEXT).size().x + 22.0).collect();
        let seg = Rect::from_min_size(pos2(x, cy - 12.0), vec2(widths.iter().sum::<f32>() + 4.0, 24.0));
        pt.rect(seg, 7.0, theme::RAISE, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let mut sx = seg.min.x + 2.0;
        for (i, l) in seg_labels.iter().enumerate() {
            let r = Rect::from_min_size(pos2(sx, seg.min.y + 2.0), vec2(widths[i], 20.0));
            let on = (i == 1) == self.raw;
            let resp = ui.interact(r, ui.scope_id().with(("http-seg", i)), Sense::click());
            if on {
                pt.rect_filled(r, 5.0, theme::RAISE_2);
            } else if resp.hovered() {
                pt.rect_filled(r, 5.0, theme::RAISE_2.gamma_multiply(0.5));
            }
            let g = pt.layout_no_wrap(l.to_string(), widgets::medium(12.0), if on { theme::TEXT } else { theme::MUTED });
            pt.galley(pos2(r.center().x - g.size().x / 2.0, cy - g.size().y / 2.0), g, if on { theme::TEXT } else { theme::MUTED });
            if resp.clicked() {
                self.raw = i == 1;
            }
            sx = r.max.x;
        }
        x = seg.max.x + 10.0;
        if !self.raw && ex.lang != Language::Plain {
            let g = pt.layout_no_wrap(ex.lang.name().to_string(), FontId::proportional(11.5), theme::FAINT);
            pt.galley(pos2(x, cy - g.size().y / 2.0), g, theme::FAINT);
        }
        let shown = if self.raw { &ex.raw } else { &ex.pretty };
        let open_r = Rect::from_center_size(pos2(bar.max.x - 22.0, cy), vec2(26.0, 26.0));
        if widgets::icon_button(ui, open_r, ui.scope_id().with("http-open"), Icon::FilePlus, 15.0, false).on_hover_text(t("Ouvrir dans un onglet")).clicked() {
            action = Some(Action::Scratch(shown.text.clone(), if self.raw { Language::Plain } else { ex.lang }));
        }
        let copy_r = Rect::from_center_size(pos2(open_r.min.x - 16.0, cy), vec2(26.0, 26.0));
        if widgets::icon_button(ui, copy_r, ui.scope_id().with("http-copy"), Icon::Copy, 15.0, false).on_hover_text(t("Copier le corps")).clicked() {
            ui.ctx().copy_text(shown.text.clone());
            action = Some(Action::Message(t("Réponse copiée").to_string(), false));
        }

        // ---- en-têtes (réponse, requête envoyée), repliables
        ui.add_space(6.0);
        let section = |ui: &mut Ui, label: String, open: &mut bool| {
            let (r, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
            let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
            let pt = ui.painter();
            pt.rect_filled(r.shrink2(vec2(6.0, 0.0)), 5.0, theme::RAISE.gamma_multiply(h));
            let icon = if *open { Icon::ChevronDown } else { Icon::ChevronRight };
            icons::paint(pt, icon, Rect::from_center_size(pos2(r.min.x + 18.0, r.center().y), vec2(12.0, 12.0)), theme::MUTED);
            let g = pt.layout_no_wrap(label, widgets::medium(12.0), theme::TEXT);
            pt.galley(pos2(r.min.x + 30.0, r.center().y - g.size().y / 2.0), g, theme::TEXT);
            if resp.clicked() {
                *open = !*open;
            }
        };
        let header_rows = |ui: &mut Ui, id: &str, rows: &[(String, String)], extra: Option<&str>| {
            egui::ScrollArea::vertical().id_salt(("http-h", id)).max_height(180.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for (k, v) in rows {
                    ui.horizontal_wrapped(|ui| {
                        ui.add_space(30.0);
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label(egui::RichText::new(format!("{k}: ")).font(code.clone()).color(theme::syntax(Highlight::Property).0));
                        ui.add(egui::Label::new(egui::RichText::new(v).font(code.clone()).color(theme::CODE_TEXT)).wrap());
                    });
                }
                if let Some(body) = extra.filter(|b| !b.is_empty()) {
                    ui.add_space(6.0);
                    let shown: String = body.chars().take(8000).collect();
                    ui.horizontal(|ui| {
                        ui.add_space(30.0);
                        ui.add(egui::Label::new(egui::RichText::new(shown).font(code.clone()).color(theme::CODE_TEXT)).wrap());
                    });
                }
            });
        };
        let mut headers_open = self.headers_open;
        section(ui, tr!("En-têtes de la réponse ({})", resp.headers.len()), &mut headers_open);
        if headers_open {
            header_rows(ui, "resp", &resp.headers, None);
            ui.add_space(4.0);
        }
        self.headers_open = headers_open;
        let mut request_open = self.request_open;
        section(ui, t("Requête envoyée").to_string(), &mut request_open);
        if request_open {
            let mut rows = vec![(ex.sent.method.clone(), ex.sent.url.clone())];
            rows.extend(ex.sent.headers.iter().cloned());
            header_rows(ui, "req", &rows, Some(&ex.sent.body));
            ui.add_space(4.0);
        }
        self.request_open = request_open;
        ui.add_space(4.0);
        let sep_y = ui.cursor().min.y;
        ui.painter().hline(ui.max_rect().x_range(), sep_y, Stroke::new(1.0, theme::BORDER));

        // ---- corps
        let body_rect = Rect::from_min_max(pos2(ui.max_rect().min.x, sep_y + 1.0), ui.max_rect().max);
        ui.painter().rect_filled(body_rect, 0.0, theme::EDITOR_BG);
        let empty_note = if !self.raw && ex.binary {
            Some(tr!("Contenu binaire ({}), non affiché", size_text(resp.body.len())))
        } else if !self.raw && resp.body.is_empty() {
            Some(t("Corps vide").to_string())
        } else {
            None
        };
        if let Some(note) = empty_note {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| ui.label(egui::RichText::new(note).color(theme::FAINT).size(12.5)));
            return action;
        }
        let row_h = ui.painter().layout_no_wrap("Ag".into(), code.clone(), theme::TEXT).size().y;
        ui.add_space(6.0);
        egui::ScrollArea::both().id_salt(("http-body", self.raw)).auto_shrink([false, false]).show_rows(ui, row_h, shown.lines.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for i in range {
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.add(egui::Label::new(line_job(&shown.lines[i], shown.spans.get(i), code)).extend());
                });
            }
        });
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn languages_and_binary() {
        assert_eq!(body_language("application/json; charset=utf-8", "{}"), Language::Json);
        assert_eq!(body_language("application/problem+json", ""), Language::Json);
        assert_eq!(body_language("text/html", ""), Language::Html);
        assert_eq!(body_language("", "  [1, 2]"), Language::Json);
        assert_eq!(body_language("", "<!DOCTYPE html>"), Language::Html);
        assert_eq!(body_language("text/plain", "bonjour"), Language::Plain);
        assert!(is_binary("image/png", b"x"));
        assert!(is_binary("", b"a\0b"));
        assert!(!is_binary("text/plain", b"a\0b"));
        assert_eq!(status_color(201), theme::SUCCESS);
        assert_eq!(status_color(302), theme::ACCENT_TEXT);
        assert_eq!(status_color(404), theme::WARNING);
        assert_eq!(status_color(503), theme::DANGER);
    }

    #[test]
    fn resolves_variables_hosts_and_files() {
        let dir = std::env::temp_dir().join(format!("tenet-http-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.json"), "{\"id\": \"{{id}}\"}").unwrap();
        let f = http::parse("@id = 7\n### a\nPOST /api/{{id}}\nHost: localhost:9\n\n<@ ./b.json\n\n### b\nGET example.org/x?id={{id}}\n\n### c\nGET http://h/{{nope}}\n");
        let vars = |r: &http::Request| Vars { file: f.vars_at(r.line), env: HashMap::new() };
        let (sent, body) = resolve(&f.requests[0], &vars(&f.requests[0]), &dir).unwrap();
        assert_eq!(sent.url, "http://localhost:9/api/7");
        assert_eq!(String::from_utf8(body).unwrap(), "{\"id\": \"7\"}");
        let (sent, _) = resolve(&f.requests[1], &vars(&f.requests[1]), &dir).unwrap();
        assert_eq!(sent.url, "http://example.org/x?id=7");
        let (err, missing) = resolve(&f.requests[2], &vars(&f.requests[2]), &dir).err().unwrap();
        assert!(err.contains("nope") && missing);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// De bout en bout, sur un petit serveur local : envoi, réponse, mise en forme du JSON.
    #[test]
    fn sends_to_a_local_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = vec![0u8; 4096];
            let mut got = Vec::new();
            while !String::from_utf8_lossy(&got).contains("\r\n\r\n{\"a\":1}") {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            let body = "{\"ok\":true,\"list\":[1,2]}";
            write!(s, "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Test: yes\r\n\r\n{body}", body.len()).unwrap();
            String::from_utf8_lossy(&got).into_owned()
        });
        let f = http::parse(&format!("POST http://127.0.0.1:{port}/p\nContent-Type: application/json\nX-Id: {{{{$uuid}}}}\n\n{{\"a\":1}}\n"));
        let ex = execute(f.requests[0].clone(), Vars { file: HashMap::new(), env: HashMap::new() }, std::env::temp_dir(), None);
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /p HTTP/1.1"), "{request}");
        assert!(request.to_ascii_lowercase().contains("x-id: "));
        let r = ex.result.as_ref().unwrap();
        assert_eq!(r.status, 201);
        assert!(r.headers.iter().any(|(k, v)| k == "x-test" && v == "yes"));
        assert_eq!(ex.lang, Language::Json);
        assert_eq!(ex.pretty.lines, vec!["{", "  \"ok\": true,", "  \"list\": [", "    1,", "    2", "  ]", "}"]);
        assert!(!ex.pretty.spans.is_empty());
        assert!(ex.raw.lines[0].starts_with("HTTP/1.1 201"));
    }

    #[test]
    fn connection_errors_are_clear() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let f = http::parse(&format!("GET http://127.0.0.1:{port}/\n"));
        let ex = execute(f.requests[0].clone(), Vars { file: HashMap::new(), env: HashMap::new() }, std::env::temp_dir(), None);
        let e = ex.result.err().unwrap();
        assert!(e.starts_with(t("Connexion impossible")), "{e}");
    }
}
