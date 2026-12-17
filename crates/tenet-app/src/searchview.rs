//! Onglet de recherche dans le projet : résultats groupés par fichier, lignes colorées
//! comme dans l'éditeur avec les occurrences surlignées, et à droite un aperçu du contexte
//! autour du résultat choisi (molette pour remonter ou descendre, double-clic pour ouvrir).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use tenet_core::{Document, Language, syntax::Highlight};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Key, Modifiers, Rect, Sense, Stroke, Ui, pos2, vec2};

use crate::icons::{self, Icon};
use crate::search::Hit;
use crate::theme;
use crate::widgets;

type Spans = Vec<(usize, usize, Highlight)>;

/// Coloration calculée par paquets de lignes alignés (sur les fils de lecture).
const CHUNK: usize = 64;

/// Un fichier lu pour l'affichage : ses lignes et leur coloration. La coloration est calculée
/// par paquets sur les fils de lecture (celle d'un paquet de 64 lignes d'un fichier minifié
/// prend des dizaines de millisecondes) ; une ligne pas encore colorée s'affiche sans couleurs.
pub(crate) struct FileCache {
    pub(crate) lines: Vec<String>,
    /// Le document analysé, partagé avec les fils qui colorent (l'interface n'y touche pas).
    doc: Option<Arc<Mutex<Document>>>,
    spans: HashMap<usize, Spans>,
    /// Paquets demandés (ou déjà là).
    asked: HashSet<usize>,
    /// Où demander les paquets ; sans fils (mesures, tests), ils sont calculés sur place.
    tx: Option<Sender<Req>>,
    rel: PathBuf,
}

impl FileCache {
    pub(crate) fn load(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        if meta.len() > 8 << 20 {
            return None;
        }
        Some(Self::from_text(path, &std::fs::read_to_string(path).ok()?))
    }

    fn from_text(path: &Path, text: &str) -> Self {
        let lines = text.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
        // Au-delà de 2 Mo, ou minifié, pas d'analyse : du texte sans couleurs.
        let doc = (text.len() < 2 << 20 && !crate::usagesearch::minified(text)).then(|| Arc::new(Mutex::new(Document::new(text, Language::from_path(path)))));
        Self { lines, doc, spans: HashMap::new(), asked: HashSet::new(), tx: None, rel: PathBuf::new() }
    }

    /// La coloration du paquet `chunk` (lignes `chunk * CHUNK..`).
    fn chunk_spans(doc: &Mutex<Document>, chunk: usize) -> Vec<Spans> {
        let doc = doc.lock().unwrap_or_else(|e| e.into_inner());
        doc.highlight_lines(chunk * CHUNK..(chunk + 1) * CHUNK)
    }

    fn put_chunk(&mut self, chunk: usize, spans: Vec<Spans>) {
        self.asked.insert(chunk);
        for (k, s) in spans.into_iter().enumerate() {
            self.spans.entry(chunk * CHUNK + k).or_insert(s);
        }
    }

    /// Demande la coloration de la ligne (si elle manque).
    fn want(&mut self, line: usize) {
        let chunk = line / CHUNK;
        if line >= self.lines.len() || self.asked.contains(&chunk) {
            return;
        }
        let Some(doc) = &self.doc else { return };
        match &self.tx {
            Some(tx) => {
                if tx.send(Req::Spans { rel: self.rel.clone(), doc: doc.clone(), chunk }).is_ok() {
                    self.asked.insert(chunk);
                }
            }
            None => {
                let s = Self::chunk_spans(doc, chunk);
                self.put_chunk(chunk, s);
            }
        }
    }

    /// La coloration de la ligne : vide tant qu'elle n'est pas calculée.
    pub(crate) fn spans(&mut self, line: usize) -> &[(usize, usize, Highlight)] {
        self.want(line);
        self.spans.get(&line).map_or(&[], |s| s.as_slice())
    }

    /// Le texte de la ligne et sa coloration (vide tant qu'elle n'est pas calculée).
    pub(crate) fn line(&mut self, line: usize) -> Option<(&str, &[(usize, usize, Highlight)])> {
        self.want(line);
        let text = self.lines.get(line)?;
        Some((text.as_str(), self.spans.get(&line).map_or(&[], |s| s.as_slice())))
    }
}

/// Travail des fils de lecture.
enum Req {
    /// Lire et analyser un fichier, et colorer le paquet de la ligne regardée.
    Load { abs: PathBuf, rel: PathBuf, line: usize },
    Spans { rel: PathBuf, doc: Arc<Mutex<Document>>, chunk: usize },
}

enum Done {
    Loaded(PathBuf, Option<FileCache>),
    Spans { rel: PathBuf, doc: Arc<Mutex<Document>>, chunk: usize, spans: Vec<Spans> },
}

/// Les fichiers des résultats, lus et analysés sur des fils à part : la liste s'affiche tout
/// de suite (lignes sans couleurs), la coloration suit. L'analyse d'un gros fichier prend des
/// dizaines de millisecondes : faite à l'affichage, elle figeait l'interface à chaque défilement.
#[derive(Default)]
pub(crate) struct Files {
    map: HashMap<PathBuf, Option<FileCache>>,
    lru: VecDeque<PathBuf>,
    loading: HashSet<PathBuf>,
    chan: Option<(Sender<Req>, Receiver<Done>)>,
}

/// Fermer la fenêtre ou l'onglet ne libère pas sur le fil de l'interface des dizaines de
/// fichiers analysés.
impl Drop for Files {
    fn drop(&mut self) {
        let map = std::mem::take(&mut self.map);
        if !map.is_empty() {
            let _ = std::thread::Builder::new().name("tenet-drop".into()).spawn(move || drop(map));
        }
    }
}

/// Fichiers gardés : assez pour tout ce qu'un écran montre, sans relire en boucle.
const KEPT: usize = 160;

impl Files {
    /// Le fichier `rel`, s'il est prêt ; sinon sa lecture est demandée (et l'image redessinée
    /// à son arrivée), avec la coloration de la ligne `line`.
    pub(crate) fn get(&mut self, ctx: &egui::Context, root: &Path, rel: &Path, line: usize) -> Option<&mut FileCache> {
        self.receive();
        if !self.map.contains_key(rel) && !self.loading.contains(rel) {
            let (tx, _) = self.chan.get_or_insert_with(|| spawn_loaders(ctx));
            if tx.send(Req::Load { abs: root.join(rel), rel: rel.to_path_buf(), line }).is_ok() {
                self.loading.insert(rel.to_path_buf());
            }
        }
        self.map.get_mut(rel).and_then(|f| f.as_mut())
    }

    pub(crate) fn is_loading(&self, rel: &Path) -> bool {
        self.loading.contains(rel)
    }

    /// Ce que les fils ont fini.
    fn receive(&mut self) {
        let Some((_, rx)) = &self.chan else { return };
        let arrived: Vec<Done> = rx.try_iter().collect();
        for d in arrived {
            match d {
                Done::Loaded(rel, f) => {
                    self.loading.remove(&rel);
                    self.insert(rel, f);
                }
                Done::Spans { rel, doc, chunk, spans } => {
                    // Seulement si le fichier n'a pas été relu entre-temps.
                    if let Some(Some(f)) = self.map.get_mut(&rel)
                        && f.doc.as_ref().is_some_and(|d| Arc::ptr_eq(d, &doc))
                    {
                        f.put_chunk(chunk, spans);
                    }
                }
            }
        }
    }

    fn insert(&mut self, rel: PathBuf, mut f: Option<FileCache>) {
        if let Some(f) = &mut f {
            f.rel = rel.clone();
            f.tx = self.chan.as_ref().map(|(tx, _)| tx.clone());
        }
        if self.map.insert(rel.clone(), f).is_none() {
            self.lru.push_back(rel);
        }
        let mut evicted = Vec::new();
        while self.lru.len() > KEPT {
            if let Some(old) = self.lru.pop_front() {
                evicted.extend(self.map.remove(&old));
            }
        }
        // Un fichier analysé (arbre de syntaxe d'un gros fichier) se libère en des ms : pas
        // sur le fil de l'interface.
        if !evicted.is_empty() {
            let _ = std::thread::Builder::new().name("tenet-drop".into()).spawn(move || drop(evicted));
        }
    }

    fn remove(&mut self, rel: &Path) {
        self.map.remove(rel);
        self.lru.retain(|p| p != rel);
    }
}

/// Quelques fils qui lisent, analysent et colorent les fichiers demandés, les demandes les
/// plus récentes d'abord (ce qu'on regarde, après un défilement).
fn spawn_loaders(ctx: &egui::Context) -> (Sender<Req>, Receiver<Done>) {
    let (req_tx, req_rx) = mpsc::channel::<Req>();
    let (done_tx, done_rx) = mpsc::channel();
    let queue = Arc::new(Mutex::new(req_rx));
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4);
    for _ in 0..workers {
        let (queue, done, ctx) = (queue.clone(), done_tx.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name("tenet-search-files".into()).spawn(move || {
            loop {
                // Tout ce qui attend, le plus récent d'abord.
                let batch: Vec<Req> = {
                    let rx = queue.lock().unwrap_or_else(|e| e.into_inner());
                    let Ok(first) = rx.recv() else { return };
                    std::iter::once(first).chain(rx.try_iter().take(8)).collect()
                };
                for req in batch.into_iter().rev() {
                    let d = match req {
                        Req::Load { abs, rel, line } => {
                            let mut f = FileCache::load(&abs);
                            if let Some(f) = &mut f {
                                f.want(line);
                            }
                            Done::Loaded(rel, f)
                        }
                        Req::Spans { rel, doc, chunk } => {
                            let spans = FileCache::chunk_spans(&doc, chunk);
                            Done::Spans { rel, doc, chunk, spans }
                        }
                    };
                    if done.send(d).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            }
        });
    }
    (req_tx, done_rx)
}

/// Les lignes de la liste, leur haut, et les comptes de l'en-tête, pour une version des
/// résultats (adresse, nombre, fini) et des fichiers repliés.
#[derive(Default)]
struct Flat {
    key: (usize, usize, bool, Vec<PathBuf>),
    rows: Vec<Row>,
    ys: Vec<f32>,
    total: f32,
    files: usize,
    count: usize,
}

impl Flat {
    fn update(&mut self, items: &[Hit], done: bool, collapsed: &HashSet<PathBuf>) {
        let key = (items.as_ptr() as usize, items.len(), done);
        if (self.key.0, self.key.1, self.key.2) == key && self.key.3.len() == collapsed.len() && self.key.3.iter().all(|p| collapsed.contains(p)) {
            return;
        }
        self.key = (key.0, key.1, key.2, collapsed.iter().cloned().collect());
        self.files = 0;
        let mut last: Option<&Path> = None;
        for h in items {
            if last != Some(h.path.as_path()) {
                self.files += 1;
                last = Some(&h.path);
            }
        }
        // Occurrences, pas lignes : c'est ce que « Tout remplacer » remplacera.
        self.count = items.iter().map(|h| h.ranges.len().max(1)).sum();
        self.rows.clear();
        let mut i = 0;
        while i < items.len() {
            let first = i;
            if items[first].group.is_some() && (first == 0 || items[first - 1].group != items[first].group) {
                let count = items[first..].iter().take_while(|h| h.group == items[first].group).count();
                self.rows.push(Row::Group { first, count });
            }
            while i < items.len() && items[i].path == items[first].path && items[i].group == items[first].group {
                i += 1;
            }
            self.rows.push(Row::File { first, count: i - first });
            if !collapsed.contains(&items[first].path) {
                self.rows.extend((first..i).map(Row::Hit));
            }
        }
        self.ys.clear();
        let mut y = 6.0;
        for r in &self.rows {
            self.ys.push(y);
            y += match r {
                Row::Group { .. } => GROUP_H,
                Row::File { .. } => FILE_H,
                Row::Hit(_) => HIT_H,
            };
        }
        self.total = y + 10.0;
    }
}

/// État de l'onglet.
#[derive(Default)]
pub struct View {
    pub selected: usize,
    collapsed: HashSet<PathBuf>,
    /// La liste mise à plat, refaite seulement quand les résultats ou les fichiers repliés
    /// changent (des dizaines de milliers de résultats à chaque image coûtaient des ms).
    flat: Flat,
    files: Files,
    /// Décalage de l'aperçu (en lignes) par rapport au résultat centré.
    preview_offset: f32,
    shown_selected: Option<usize>,
    /// Faire défiler la liste jusqu'à la sélection (après une flèche).
    reveal: bool,
    /// Zone visible de la liste, en coordonnées de contenu, à la dernière image.
    viewport: (f32, f32),
    /// Après « Tout remplacer » : réussite par fichier (chemin relatif), et la longueur du
    /// texte inséré (les occurrences se décalent d'autant).
    applied: Option<(HashMap<PathBuf, bool>, usize)>,
    /// Lignes mises en page, gardées d'une image à l'autre tant que ce qui les fait n'a pas
    /// changé ([`Galleys`]) : celles de la liste (par résultat) et celles de l'aperçu (par ligne).
    list_galleys: Galleys,
    preview_galleys: Galleys,
}

/// Des lignes de code mises en page, retrouvées par l'empreinte de ce qui les fait (texte,
/// couleurs, occurrences, colonne de départ, largeur) : faire la mise en page de chaque ligne
/// visible à chaque image (couleurs, occurrences, puis le cache de textes d'egui, qui hache
/// toute la mise en page) coûtait 3 ms pour la liste et autant pour l'aperçu à chaque cran de
/// molette ou flèche. Par empreinte plutôt que par rang : les résultats qui arrivent pendant la
/// recherche décalent les rangs sans changer les lignes, et l'aperçu d'un fichier déjà vu se
/// retrouve.
#[derive(Default)]
pub(crate) struct Galleys {
    map: HashMap<u64, Arc<egui::Galley>>,
}

impl Galleys {
    /// La ligne d'empreinte `key`, faite par `make` si elle n'est pas déjà là.
    pub(crate) fn get(&mut self, key: u64, make: impl FnOnce() -> Arc<egui::Galley>) -> Arc<egui::Galley> {
        if let Some(g) = self.map.get(&key) {
            return g.clone();
        }
        // Au plus un millier de lignes gardées (quelques Mo) : au-delà, tout est oublié.
        if self.map.len() >= 1000 {
            self.map.clear();
        }
        let g = make();
        self.map.insert(key, g.clone());
        g
    }
}

/// L'empreinte de ce qui fait la mise en page d'une ligne de code.
#[allow(clippy::too_many_arguments)]
pub(crate) fn line_key(line: &str, spans: &[(usize, usize, Highlight)], ranges: &[(usize, usize)], repl: &[String], from: usize, mark: Mark, cut: bool, width: f32, ppp: f32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (line, spans, ranges, repl, from, cut, width.to_bits()).hash(&mut h);
    match mark {
        Mark::Find => 0u8.hash(&mut h),
        Mark::Replace(w) => (1u8, w).hash(&mut h),
        Mark::Done => 2u8.hash(&mut h),
    }
    // Les couleurs du thème (sombre, clair) et le zoom changent aussi la mise en page.
    theme::code_text().hash(&mut h);
    ppp.to_bits().hash(&mut h);
    h.finish()
}

impl View {
    /// Le remplacement est fait : les fichiers modifiés seront relus ; `texts` donne le
    /// contenu des fichiers ouverts (modifiés dans l'éditeur, pas encore sur le disque).
    pub fn mark_applied(&mut self, root: &Path, results: HashMap<PathBuf, bool>, with: &str, texts: Vec<(PathBuf, String)>) {
        for rel in results.keys() {
            self.files.remove(rel);
        }
        for (rel, text) in texts {
            let f = FileCache::from_text(&root.join(&rel), &text);
            self.files.insert(rel, Some(f));
        }
        self.applied = Some((results, with.chars().count()));
    }

    /// Les occurrences d'un résultat, décalées si le remplacement est fait.
    fn ranges(&self, hit: &Hit) -> Vec<(usize, usize)> {
        match &self.applied {
            Some((done, n)) if done.get(&hit.path) == Some(&true) => shifted_hit(hit, *n),
            _ => hit.ranges.clone(),
        }
    }

    /// Des fichiers sont en cours de lecture.
    #[cfg(test)]
    pub(crate) fn loading(&self) -> bool {
        !self.files.loading.is_empty()
    }

    fn status(&self, path: &Path) -> Option<bool> {
        self.applied.as_ref().and_then(|(m, _)| m.get(path).copied())
    }

    fn file(&mut self, ctx: &egui::Context, root: &Path, rel: &Path, line: usize) -> Option<&mut FileCache> {
        self.files.get(ctx, root, rel, line)
    }
}

pub struct Header<'a> {
    pub title: String,
    pub replace: Option<&'a str>,
    pub replaced: Option<&'a str>,
    pub done: bool,
    pub took_ms: Option<f64>,
    pub error: Option<String>,
}

pub enum Outcome {
    None,
    Open(PathBuf, usize, usize),
    Replace,
    /// Les résultats en multibuffer (extraits éditables).
    Multibuffer,
}

#[derive(Clone, Copy)]
enum Row {
    /// Groupe d'usages (appels, instanciations…) : libellé et nombre.
    Group { first: usize, count: usize },
    File { first: usize, count: usize },
    Hit(usize),
}

const GROUP_H: f32 = 30.0;
const FILE_H: f32 = 34.0;
const HIT_H: f32 = 24.0;
const CODE: f32 = 12.5;

fn match_bg() -> Color32 {
    Color32::from_rgba_unmultiplied(0x3d, 0x59, 0xa1, 150)
}

/// Caractères mis en page au plus pour une ligne : bien plus qu'un écran n'en montre. Une
/// ligne de fichier minifié en compte des dizaines de milliers ; la mettre en page entière à
/// chaque image coûtait des millisecondes par ligne.
const MAX_CHARS: usize = 600;

/// Mise en page d'une ligne de code : couleurs de syntaxe, occurrences surlignées (barrées
/// avec leur remplaçant en mode remplacement), à partir de la colonne `from` (et pour
/// `MAX_CHARS` caractères au plus). `spans` est trié, sans chevauchement.
#[allow(clippy::too_many_arguments)]
pub(crate) fn code_job(line: &str, spans: &[(usize, usize, Highlight)], ranges: &[(usize, usize)], repl: &[String], from: usize, mark: Mark, cut: bool, width: f32) -> LayoutJob {
    let replace = if let Mark::Replace(w) = mark { Some(w) } else { None };
    let font = FontId::monospace(CODE);
    let mut job = LayoutJob::default();
    // Colonnes `from..end` seulement, et pas plus que la largeur n'en montre : mettre en page
    // des centaines de caractères coupés ensuite coûtait des ms par ligne affichée.
    let fits = (width.max(0.0) / (CODE * 0.5)) as usize + 4;
    let chars: Vec<char> = skip_chars(line, from).chars().take(MAX_CHARS.min(fits)).collect();
    let end = from + chars.len();
    if cut {
        job.append("… ", 0.0, TextFormat::simple(font.clone(), theme::FAINT));
    }
    // Les colonnes ne font qu'avancer : la tranche courante suit.
    let mut si = spans.partition_point(|s| s.1 <= from);
    let mut style_at = |col: usize| -> (Color32, bool) {
        while si < spans.len() && spans[si].1 <= col {
            si += 1;
        }
        match spans.get(si) {
            Some(s) if s.0 <= col => theme::syntax(s.2),
            _ => (theme::code_text(), false),
        }
    };
    let in_match = |col: usize| ranges.iter().position(|r| r.0 <= col && col < r.1);
    let mut i = from;
    let mut style = style_at(i);
    while i < end {
        let (color, italic) = style;
        let m = in_match(i);
        let mut j = i + 1;
        loop {
            if j >= end {
                break;
            }
            style = style_at(j);
            if style != (color, italic) || in_match(j) != m {
                break;
            }
            j += 1;
        }
        let text: String = chars[i - from..j - from].iter().map(|c| if *c == '\t' { ' ' } else { *c }).collect();
        let mut f = TextFormat { font_id: font.clone(), color, italics: italic, ..Default::default() };
        if let Some(k) = m {
            match replace {
                Some(_) => {
                    f.background = Color32::from_rgba_unmultiplied(0xf0, 0x6a, 0x6f, 50);
                    f.strikethrough = Stroke::new(1.0, theme::DANGER);
                }
                None if mark == Mark::Done => {
                    f.background = Color32::from_rgba_unmultiplied(0x4c, 0xc3, 0x8a, 55);
                    f.color = Color32::WHITE;
                }
                None => {
                    f.background = match_bg();
                    f.color = Color32::WHITE;
                }
            }
            f.expand_bg = 1.5;
            job.append(&text, 0.0, f);
            if let Some(with) = replace
                && j == ranges[k].1
            {
                let g = TextFormat {
                    font_id: font.clone(),
                    color: theme::SUCCESS,
                    background: Color32::from_rgba_unmultiplied(0x4c, 0xc3, 0x8a, 45),
                    expand_bg: 1.5,
                    ..Default::default()
                };
                job.append(repl.get(k).map_or(with, String::as_str), 0.0, g);
            }
        } else {
            job.append(&text, 0.0, f);
        }
        i = j;
    }
    job
}

/// Deux caractères voisins que la police de code peut dessiner ensemble (ligatures et
/// variantes selon le contexte de Cascadia Code, Fira Code… : `=>`, `!=`, `2*3`, `A:B`,
/// `0x1F`, `#_`). Deux sections ainsi bordées ne se fusionnent pas : egui les façonne à part,
/// sans ligature entre elles, et la ligne doit rester dessinée de même.
fn may_join(a: u8, b: u8) -> bool {
    let sign = |c: u8| c.is_ascii_punctuation();
    let digit = |c: u8| c.is_ascii_digit();
    (sign(a) || digit(a)) && (sign(b) || digit(b))
        || (a == b':' && b.is_ascii_uppercase())
        || (b == b':' && a.is_ascii_uppercase())
        || (digit(a) && b.is_ascii_alphabetic())
        || (a.is_ascii_alphabetic() && digit(b))
}

/// Met en page une ligne de code ([`code_job`]) comme `pt.layout_job`, mais en un seul passage
/// du façonnage (harfrust) par suite de sections qui ne diffèrent que par la couleur, puis en
/// recolorant chaque glyphe : egui façonne chaque section à part, et c'est ce passage, pas les
/// glyphes, qui coûte (≈ 100 000 instructions par section ; une ligne de PHP en a une
/// dizaine, une par mot coloré). Mêmes glyphes aux mêmes places, mêmes couleurs.
///
/// Seules se fusionnent des sections de texte ASCII imprimable (un glyphe par caractère, de
/// gauche à droite), sans fond, soulignement ni barré, à la même police et au même
/// espacement ; une mise en page dont les glyphes ne correspondent pas un à un aux
/// caractères est refaite comme avant.
pub(crate) fn layout_code(pt: &egui::Painter, job: LayoutJob) -> Arc<egui::Galley> {
    let plain = |s: &egui::text::LayoutSection, text: &str| {
        let f = &s.format;
        f.background == Color32::TRANSPARENT && f.underline == Stroke::NONE && f.strikethrough == Stroke::NONE && f.extra_letter_spacing == 0.0 && s.leading_space == 0.0 && text.bytes().all(|b| (0x20..0x7f).contains(&b))
    };
    let same = |a: &TextFormat, b: &TextFormat| TextFormat { color: a.color, ..b.clone() } == *a;
    let text_of = |s: &egui::text::LayoutSection| &job.text[s.byte_range.start.0..s.byte_range.end.0];
    // Les sections se suivent et couvrent tout le texte (`LayoutJob::append`).
    let contiguous = job.sections.first().is_some_and(|s| s.byte_range.start.0 == 0)
        && job.sections.windows(2).all(|w| w[0].byte_range.end == w[1].byte_range.start)
        && job.sections.last().is_some_and(|s| s.byte_range.end.0 == job.text.len());
    let mergeable = |k: usize| {
        k > 0
            && plain(&job.sections[k - 1], text_of(&job.sections[k - 1]))
            && plain(&job.sections[k], text_of(&job.sections[k]))
            && same(&job.sections[k - 1].format, &job.sections[k].format)
            && text_of(&job.sections[k - 1]).bytes().last().zip(text_of(&job.sections[k]).bytes().next()).is_none_or(|(a, b)| !may_join(a, b))
    };
    if !contiguous || job.text.contains('\n') || !(1..job.sections.len()).any(mergeable) {
        return pt.layout_job(job);
    }
    // La couleur de chaque caractère, et les sections fusionnées.
    let mut colors: Vec<Color32> = Vec::with_capacity(job.text.len());
    let mut merged = LayoutJob { text: job.text.clone(), sections: Vec::with_capacity(job.sections.len()), ..job.clone() };
    for (k, s) in job.sections.iter().enumerate() {
        colors.extend(std::iter::repeat_n(s.format.color, text_of(s).chars().count()));
        match merged.sections.last_mut() {
            Some(last) if mergeable(k) => last.byte_range.end = s.byte_range.end,
            _ => merged.sections.push(s.clone()),
        }
    }
    let wrap = merged.wrap.clone();
    let g = pt.layout_job(merged.clone());
    // Un glyphe par caractère, dans l'ordre ; coupée (…), le dernier glyphe est le caractère de
    // débordement.
    let glyphs: usize = g.rows.iter().map(|r| r.glyphs.len()).sum();
    let overflow = job.wrap.overflow_character;
    let ok = if g.elided { glyphs <= colors.len() + 1 && g.rows.last().and_then(|r| r.glyphs.last()).map(|gl| Some(gl.chr)) == Some(overflow) } else { glyphs == colors.len() };
    if !ok {
        return pt.layout_job(job);
    }
    // Sa couleur, chez egui : celle du dernier caractère gardé, ou, si la place du « … » a
    // fait retirer des caractères, celle du premier retiré. Seulement s'ils diffèrent : la
    // ligne coupée sans caractère de débordement dit combien la rangée en avait.
    let kept = glyphs.saturating_sub(1);
    let mut overflow_color = colors[kept.saturating_sub(1).min(colors.len() - 1)];
    if g.elided && kept < colors.len() && colors[kept] != overflow_color {
        merged.wrap = egui::text::TextWrapping { overflow_character: None, ..wrap };
        let row: usize = pt.layout_job(merged).rows.iter().map(|r| r.glyphs.len()).sum();
        if row > kept {
            overflow_color = colors[kept];
        }
    }
    let mut g = (*g).clone();
    let mut k = 0;
    for placed in &mut g.rows {
        let row = Arc::make_mut(&mut placed.row);
        let mesh = &mut row.visuals.mesh;
        for glyph in &row.glyphs {
            let color = if g.elided && k == kept { overflow_color } else { colors[k] };
            k += 1;
            if glyph.uv_rect.is_nothing() {
                continue;
            }
            let v = glyph.first_vertex as usize;
            for vert in mesh.vertices.iter_mut().skip(v).take(4) {
                vert.color = color;
            }
        }
    }
    Arc::new(g)
}

/// `s` sans ses `n` premiers caractères ; vite pour du texte ASCII (lignes minifiées de
/// plusieurs Mo, occurrence loin dans la ligne).
fn skip_chars(s: &str, n: usize) -> &str {
    if n <= s.len() && s.as_bytes()[..n].is_ascii() {
        return &s[n..];
    }
    s.char_indices().nth(n).map_or("", |(i, _)| &s[i..])
}

/// Les occurrences d'un résultat une fois remplacées : chacune par son propre texte (regex
/// avec $1…), sinon par `n` caractères.
fn shifted_hit(hit: &Hit, n: usize) -> Vec<(usize, usize)> {
    if hit.repl.len() != hit.ranges.len() {
        return shifted(&hit.ranges, n);
    }
    let mut delta: isize = 0;
    hit.ranges
        .iter()
        .zip(&hit.repl)
        .map(|(&(a, b), r)| {
            let len = r.chars().count();
            let s = (a as isize + delta) as usize;
            delta += len as isize - (b - a) as isize;
            (s, s + len)
        })
        .collect()
}

/// Position des textes insérés une fois chaque occurrence remplacée par `n` caractères.
fn shifted(ranges: &[(usize, usize)], n: usize) -> Vec<(usize, usize)> {
    let mut delta: isize = 0;
    ranges
        .iter()
        .map(|&(a, b)| {
            let s = (a as isize + delta) as usize;
            delta += n as isize - (b - a) as isize;
            (s, s + n)
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Mark<'a> {
    Find,
    Replace(&'a str),
    Done,
}

/// Les résultats du fichier `path` qui entourent `around` (ceux d'un fichier se suivent).
fn hit_run(items: &[Hit], around: usize, path: &Path) -> std::ops::Range<usize> {
    let mut a = around;
    while a > 0 && items[a - 1].path == path {
        a -= 1;
    }
    let mut b = around;
    while b < items.len() && items[b].path == path {
        b += 1;
    }
    a..b
}

pub fn show(ui: &mut Ui, root: &Path, head: &Header, items: &[Hit], view: &mut View) -> Outcome {
    let mut prof = crate::prof::Frame::new();
    let outcome = show_inner(ui, root, head, items, view, &mut prof);
    if let Some(p) = prof {
        p.finish("  onglet de recherche");
    }
    outcome
}

fn show_inner(ui: &mut Ui, root: &Path, head: &Header, items: &[Hit], view: &mut View, prof: &mut Option<crate::prof::Frame>) -> Outcome {
    let mut outcome = Outcome::None;
    let full = ui.available_rect_before_wrap();
    ui.allocate_rect(full, Sense::hover());
    let painter = ui.painter_at(full);
    painter.rect_filled(full, 0.0, theme::EDITOR_BG);
    let mut flat = std::mem::take(&mut view.flat);
    flat.update(items, head.done, &view.collapsed);
    crate::prof::mark(prof, "mise à plat");
    let (files, count) = (flat.files, flat.count);

    // ---- en-tête
    let header = Rect::from_min_size(full.min, vec2(full.width(), 58.0));
    painter.rect_filled(header, 0.0, theme::SOLID);
    painter.hline(header.x_range(), painter.round_to_pixel_center(header.max.y - 0.5), Stroke::new(1.0, theme::BORDER));
    let cy = header.center().y;
    let badge = Rect::from_center_size(pos2(header.min.x + 34.0, cy), vec2(32.0, 32.0));
    painter.rect_filled(badge, 9.0, theme::mix(theme::SOLID, theme::ACCENT, 0.22));
    icons::paint(&painter, if head.replace.is_some() { Icon::IjFind } else { Icon::Magnifier }, Rect::from_center_size(badge.center(), vec2(16.0, 16.0)), theme::ACCENT_TEXT);
    let mut job = LayoutJob::default();
    job.append(&head.title, 0.0, TextFormat::simple(widgets::semibold(15.0), theme::TEXT));
    if let Some(with) = head.replace {
        job.append("  →  ", 0.0, TextFormat::simple(FontId::proportional(14.0), theme::FAINT));
        job.append(&format!("« {with} »"), 0.0, TextFormat::simple(widgets::semibold(15.0), theme::SUCCESS));
    }
    let tg = painter.layout_job(job);
    let tx = badge.max.x + 14.0;
    painter.galley(pos2(tx, cy - tg.size().y - 1.0), tg, theme::TEXT);
    let stats = if head.done {
        let ms = head.took_ms.map(|m| format!("  ·  {m:.0} ms")).unwrap_or_default();
        format!("{}{ms}", crate::i18n::tr!("{} résultat(s) dans {} fichier(s)", count, files))
    } else {
        crate::i18n::tr!("Recherche… {} résultat(s)", count)
    };
    painter.text(pos2(tx, cy + 3.0), egui::Align2::LEFT_TOP, stats, FontId::proportional(12.0), theme::MUTED);
    if !head.done {
        // Petit point qui respire pendant la recherche.
        let t = ui.input(|i| i.time) as f32;
        let a = 0.35 + 0.65 * (t * 4.0).sin().abs();
        painter.circle_filled(pos2(badge.max.x - 2.0, badge.min.y + 2.0), 3.5, theme::ACCENT.gamma_multiply(a));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));
    }
    let mut rx = header.max.x - 16.0;
    if let Some(e) = &head.error {
        let g = painter.layout_no_wrap(e.clone(), FontId::proportional(12.0), theme::DANGER);
        rx -= g.size().x;
        painter.galley(pos2(rx, cy - g.size().y / 2.0), g, theme::DANGER);
    }
    // Les résultats en multibuffer : un extrait éditable autour de chacun.
    if head.replace.is_none() && count > 0 {
        let label = crate::i18n::t("Ouvrir en multibuffer");
        let g = painter.layout_no_wrap(label.to_string(), widgets::semibold(12.5), theme::TEXT);
        let r = Rect::from_min_max(pos2(rx - g.size().x - 44.0, cy - 14.0), pos2(rx, cy + 14.0));
        let resp = ui.interact(r, ui.scope_id().with("open-multibuffer"), Sense::click());
        let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
        painter.rect_filled(r, 8.0, theme::mix(theme::RAISE_2, theme::ACCENT_FILL, h * 0.6));
        icons::paint(&painter, Icon::Layers, Rect::from_center_size(pos2(r.min.x + 18.0, cy), vec2(14.0, 14.0)), theme::ACCENT_TEXT);
        painter.galley(pos2(r.min.x + 32.0, cy - g.size().y / 2.0), g, theme::TEXT);
        let tip = crate::commands::with_keys(crate::i18n::t("Chaque résultat dans un extrait modifiable en place"), crate::commands::Cmd::OpenMultibuffer);
        if resp.on_hover_text(tip).clicked() {
            outcome = Outcome::Multibuffer;
        }
    }
    if head.replace.is_some() {
        match head.replaced {
            Some(msg) => {
                let g = painter.layout_no_wrap(msg.to_string(), FontId::proportional(12.5), theme::SUCCESS);
                painter.galley(pos2(rx - g.size().x, cy - g.size().y / 2.0), g, theme::SUCCESS);
            }
            None if head.done && count > 0 => {
                let label = crate::i18n::tr!("Remplacer les {} occurrences", count);
                let g = painter.layout_no_wrap(label, widgets::semibold(13.0), Color32::WHITE);
                let r = Rect::from_min_max(pos2(rx - g.size().x - 28.0, cy - 15.0), pos2(rx, cy + 15.0));
                let resp = ui.interact(r, ui.scope_id().with("replace-all"), Sense::click());
                let fill = if resp.hovered() { theme::ACCENT } else { theme::ACCENT_FILL };
                painter.rect_filled(r, 8.0, fill);
                painter.galley(pos2(r.min.x + 14.0, cy - g.size().y / 2.0), g, Color32::WHITE);
                if resp.clicked() {
                    outcome = Outcome::Replace;
                }
            }
            None => {}
        }
    }

    let body = Rect::from_min_max(pos2(full.min.x, header.max.y), full.max);
    if items.is_empty() {
        let msg = if head.done { crate::i18n::t("Aucun résultat").to_string() } else { crate::i18n::t("Recherche en cours…").to_string() };
        icons::paint(&painter, Icon::Magnifier, Rect::from_center_size(body.center() - vec2(0.0, 26.0), vec2(34.0, 34.0)), theme::BORDER_STRONG);
        painter.text(body.center() + vec2(0.0, 12.0), egui::Align2::CENTER_CENTER, msg, FontId::proportional(14.0), theme::FAINT);
        view.flat = flat;
        return outcome;
    }
    view.selected = view.selected.min(items.len() - 1);

    // ---- lignes de la liste
    let rows = &flat.rows;

    // ---- clavier : flèches, pages, Entrée (si aucun champ n'a le focus)
    let free = ui.ctx().memory(|m| m.focused().is_none());
    if free {
        let (up, down, pgup, pgdn, enter, left, right) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::PageUp),
                i.consume_key(Modifiers::NONE, Key::PageDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::ArrowLeft),
                i.consume_key(Modifiers::NONE, Key::ArrowRight),
            )
        });
        let moved = up || down || pgup || pgdn;
        let visible: Vec<usize> = if moved { rows.iter().filter_map(|r| if let Row::Hit(h) = r { Some(*h) } else { None }).collect() } else { Vec::new() };
        if !visible.is_empty() {
            let at = visible.iter().position(|&h| h >= view.selected).unwrap_or(visible.len() - 1);
            let step = |d: isize| (at as isize + d).clamp(0, visible.len() as isize - 1) as usize;
            let next = if down { Some(step(1)) } else if up { Some(step(-1)) } else if pgdn { Some(step(20)) } else if pgup { Some(step(-20)) } else { None };
            if let Some(n) = next {
                view.selected = visible[n];
                view.reveal = true;
            }
        }
        if left {
            view.collapsed.insert(items[view.selected].path.clone());
        }
        if right {
            view.collapsed.remove(&items[view.selected].path);
        }
        if enter {
            let h = &items[view.selected];
            outcome = Outcome::Open(root.join(&h.path), h.line, h.col);
        }
    }
    if view.shown_selected != Some(view.selected) {
        view.preview_offset = 0.0;
        view.shown_selected = Some(view.selected);
    }

    crate::prof::mark(prof, "en-tête et clavier");
    // ---- disposition : liste à gauche, aperçu à droite (dessous si la fenêtre est étroite)
    let wide = body.width() >= 900.0;
    let (list_rect, preview_rect) = if wide {
        let w = (body.width() * 0.46).clamp(380.0, 760.0);
        (Rect::from_min_max(body.min, pos2(body.min.x + w, body.max.y)), Rect::from_min_max(pos2(body.min.x + w + 1.0, body.min.y), body.max))
    } else {
        let h = (body.height() * 0.5).max(160.0);
        (Rect::from_min_max(body.min, pos2(body.max.x, body.min.y + h)), Rect::from_min_max(pos2(body.min.x, body.min.y + h + 1.0), body.max))
    };
    if wide {
        painter.vline(painter.round_to_pixel_center(list_rect.max.x + 0.5), body.y_range(), Stroke::new(1.0, theme::BORDER));
    } else {
        painter.hline(body.x_range(), painter.round_to_pixel_center(list_rect.max.y + 0.5), Stroke::new(1.0, theme::BORDER));
    }

    // Hauteurs cumulées.
    let (ys, total) = (&flat.ys, flat.total);
    let mut scroll = egui::ScrollArea::vertical().id_salt("search-list").auto_shrink([false, false]);
    if view.reveal {
        if let Some(k) = rows.iter().position(|r| matches!(r, Row::Hit(h) if *h == view.selected)) {
            let (top, bottom) = view.viewport;
            if ys[k] < top + 4.0 {
                scroll = scroll.vertical_scroll_offset((ys[k] - FILE_H).max(0.0));
            } else if ys[k] + HIT_H > bottom - 4.0 {
                scroll = scroll.vertical_scroll_offset(ys[k] + HIT_H - (bottom - top) + 8.0);
            }
        }
        view.reveal = false;
    }
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list_rect.shrink2(vec2(0.0, 0.0))));
    let mut toggle: Option<PathBuf> = None;
    let mut select: Option<usize> = None;
    let mut open_hit: Option<usize> = None;
    scroll.show_viewport(&mut child, |ui, vp| {
        view.viewport = (vp.min.y, vp.max.y);
        ui.set_min_size(vec2(list_rect.width(), total));
        let origin = ui.min_rect().min;
        let start = ys.partition_point(|&y| y + FILE_H < vp.min.y);
        let w = list_rect.width();
        for k in start..rows.len() {
            let top = ys[k];
            if top > vp.max.y {
                break;
            }
            match rows[k] {
                Row::Group { first, count } => {
                    let r = Rect::from_min_size(origin + vec2(6.0, top + 8.0), vec2(w - 12.0, GROUP_H - 8.0));
                    let pt = ui.painter();
                    let label = crate::i18n::t(items[first].group.unwrap_or("")).to_uppercase();
                    let mut job = LayoutJob::simple_singleline(label, widgets::semibold(11.0), theme::ACCENT_TEXT);
                    job.sections.iter_mut().for_each(|s| s.format.extra_letter_spacing = 0.6);
                    job.append(&format!("   {count}"), 0.0, TextFormat::simple(widgets::semibold(11.0), theme::FAINT));
                    let g = pt.layout_job(job);
                    let gw = g.size().x;
                    pt.galley(pos2(r.min.x + 8.0, r.center().y - g.size().y / 2.0), g, theme::TEXT);
                    pt.hline(r.min.x + 8.0 + gw + 10.0..=r.max.x - 8.0, pt.round_to_pixel_center(r.center().y), Stroke::new(1.0, theme::BORDER));
                }
                Row::File { first, count } => {
                    let hit = &items[first];
                    let r = Rect::from_min_size(origin + vec2(6.0, top + 6.0), vec2(w - 12.0, FILE_H - 8.0));
                    let resp = ui.interact(r, ui.scope_id().with(("file", first)), Sense::click());
                    let pt = ui.painter();
                    if resp.hovered() {
                        pt.rect_filled(r, 7.0, theme::SOLID);
                    }
                    let cy = r.center().y;
                    let collapsed = view.collapsed.contains(&hit.path);
                    icons::paint(pt, if collapsed { Icon::ChevronRight } else { Icon::ChevronDown }, Rect::from_center_size(pos2(r.min.x + 12.0, cy), vec2(12.0, 12.0)), theme::FAINT);
                    let name = hit.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    icons::paint_color(pt, icons::file_icon(&name), Rect::from_center_size(pos2(r.min.x + 32.0, cy), vec2(16.0, 16.0)));
                    // Compteur à droite.
                    let cg = pt.layout_no_wrap(count.to_string(), widgets::semibold(11.0), theme::MUTED);
                    let status = view.status(&hit.path);
                    let pill_w = cg.size().x + 14.0 + if status.is_some() { 18.0 } else { 0.0 };
                    let pill = Rect::from_min_size(pos2(r.max.x - pill_w - 8.0, cy - 9.0), vec2(pill_w, 18.0));
                    let pill_fill = match status {
                        Some(true) => theme::mix(theme::EDITOR_BG, theme::SUCCESS, 0.2),
                        Some(false) => theme::mix(theme::EDITOR_BG, theme::DANGER, 0.2),
                        None => theme::RAISE_2,
                    };
                    pt.rect_filled(pill, 9.0, pill_fill);
                    if let Some(ok) = status {
                        status_icon(pt, pos2(pill.min.x + 11.0, cy), ok);
                    }
                    pt.galley(pos2(pill.max.x - 7.0 - cg.size().x, cy - cg.size().y / 2.0), cg, theme::MUTED);
                    let mut job = LayoutJob::default();
                    job.append(&name, 0.0, TextFormat::simple(widgets::semibold(13.0), theme::TEXT));
                    if let Some(dir) = hit.path.parent().filter(|d| !d.as_os_str().is_empty()) {
                        job.append(&format!("   {}", dir.display()), 0.0, TextFormat::simple(FontId::proportional(12.0), theme::FAINT));
                    }
                    job.wrap = egui::text::TextWrapping { max_width: pill.min.x - r.min.x - 52.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                    let g = pt.layout_job(job);
                    pt.galley(pos2(r.min.x + 46.0, cy - g.size().y / 2.0), g, theme::TEXT);
                    if resp.clicked() {
                        toggle = Some(hit.path.clone());
                    }
                }
                Row::Hit(h) => {
                    let hit = &items[h];
                    let r = Rect::from_min_size(origin + vec2(6.0, top), vec2(w - 12.0, HIT_H));
                    let resp = ui.interact(r, ui.scope_id().with(("hit", h)), Sense::click());
                    let sel = h == view.selected;
                    let pt = ui.painter().clone();
                    if sel {
                        pt.rect_filled(r, 6.0, theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.17));
                        pt.rect_filled(Rect::from_min_size(r.min + vec2(0.0, 4.0), vec2(2.5, HIT_H - 8.0)), 1.5, theme::ACCENT);
                    } else if resp.hovered() {
                        pt.rect_filled(r, 6.0, theme::SOLID);
                    }
                    let cy = r.center().y;
                    pt.text(pos2(r.min.x + 60.0, cy), egui::Align2::RIGHT_CENTER, (hit.line + 1).to_string(), FontId::monospace(11.5), if sel { theme::ACCENT_TEXT } else { theme::FAINT });
                    match view.status(&hit.path) {
                        Some(true) => status_icon(&pt, pos2(r.min.x + 13.0, cy), true),
                        Some(false) => status_icon(&pt, pos2(r.min.x + 13.0, cy), false),
                        None => {}
                    }
                    let x = r.min.x + 72.0;
                    let avail = r.max.x - x - 8.0;
                    let status = view.status(&hit.path);
                    let ranges = view.ranges(hit);
                    let mark = match (status, head.replace) {
                        (Some(true), _) => Mark::Done,
                        (_, Some(w)) => Mark::Replace(w),
                        _ => Mark::Find,
                    };
                    let (line, spans): (&str, &[(usize, usize, Highlight)]) = match view.files.get(ui.ctx(), root, &hit.path, hit.line).and_then(|f| f.line(hit.line)) {
                        Some(l) => l,
                        None => (&hit.text, &[]),
                    };
                    // Sans le retrait ; une ligne longue commence peu avant l'occurrence.
                    let indent = line.chars().take_while(|c| c.is_whitespace()).count();
                    let char_w = CODE * 0.6;
                    let fits = (avail / char_w) as usize;
                    let mut from = indent;
                    let col0 = ranges.first().map_or(hit.col, |r| r.0);
                    let cut = col0 > from + fits * 2 / 3;
                    if cut {
                        from = col0.saturating_sub(16);
                    }
                    let key = line_key(line, spans, &ranges, &hit.repl, from, mark, cut, avail, ui.ctx().pixels_per_point());
                    let g = view.list_galleys.get(key, || {
                        let mut job = code_job(line, spans, &ranges, &hit.repl, from, mark, cut, avail);
                        job.wrap = egui::text::TextWrapping { max_width: avail, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                        layout_code(&pt, job)
                    });
                    pt.with_clip_rect(r).galley(pos2(x, cy - g.size().y / 2.0), g, theme::code_text());
                    if resp.double_clicked() {
                        open_hit = Some(h);
                    } else if resp.clicked() {
                        select = Some(h);
                    }
                }
            }
        }
    });
    if let Some(p) = toggle
        && !view.collapsed.remove(&p)
    {
        view.collapsed.insert(p);
    }
    if let Some(h) = select {
        view.selected = h;
    }
    if let Some(h) = open_hit {
        view.selected = h;
        let hit = &items[h];
        outcome = Outcome::Open(root.join(&hit.path), hit.line, hit.col);
    }

    view.flat = flat;
    crate::prof::mark(prof, "liste");

    // ---- aperçu
    if let Some(o) = preview(ui, root, head, items, view, preview_rect) {
        outcome = o;
    }
    crate::prof::mark(prof, "aperçu");
    outcome
}

fn preview(ui: &mut Ui, root: &Path, head: &Header, items: &[Hit], view: &mut View, rect: Rect) -> Option<Outcome> {
    let hit = &items[view.selected];
    let pt = ui.painter_at(rect);
    pt.rect_filled(rect, 0.0, theme::BG);
    // Barre du haut : fichier, ligne, « Entrée : ouvrir ».
    let bar = Rect::from_min_size(rect.min, vec2(rect.width(), 36.0));
    pt.hline(bar.x_range(), pt.round_to_pixel_center(bar.max.y - 0.5), Stroke::new(1.0, theme::BORDER));
    let cy = bar.center().y;
    let name = hit.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    icons::paint_color(&pt, icons::file_icon(&name), Rect::from_center_size(pos2(bar.min.x + 22.0, cy), vec2(15.0, 15.0)));
    let cap = widgets::key_cap(&pt, bar.max.x - 14.0, cy, "Entrée");
    let og = pt.layout_no_wrap(crate::i18n::t("ouvrir").to_string(), FontId::proportional(11.5), theme::FAINT);
    let ox = cap.min.x - 8.0 - og.size().x;
    pt.galley(pos2(ox, cy - og.size().y / 2.0), og, theme::FAINT);
    let mut job = LayoutJob::default();
    if let Some(dir) = hit.path.parent().filter(|d| !d.as_os_str().is_empty()) {
        job.append(&format!("{}/", dir.display()), 0.0, TextFormat::simple(FontId::proportional(12.0), theme::FAINT));
    }
    job.append(&name, 0.0, TextFormat::simple(widgets::semibold(12.5), theme::TEXT));
    job.append(&format!("   {}", crate::i18n::tr!("ligne {}", hit.line + 1)), 0.0, TextFormat::simple(FontId::proportional(12.0), theme::MUTED));
    job.wrap = egui::text::TextWrapping { max_width: ox - bar.min.x - 48.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let g = pt.layout_job(job);
    pt.galley(pos2(bar.min.x + 38.0, cy - g.size().y / 2.0), g, theme::TEXT);

    // Code.
    let code = Rect::from_min_max(pos2(rect.min.x, bar.max.y), rect.max);
    let resp = ui.interact(code, ui.scope_id().with("search-preview"), Sense::click());
    let line_h = (CODE * 1.55).round();
    let n = ((code.height() - 16.0) / line_h).floor().max(1.0) as usize;
    if resp.hovered() {
        let dy = ui.input(|i| i.smooth_scroll_delta.y);
        if dy != 0.0 {
            view.preview_offset -= dy / line_h;
        }
    }
    let path = hit.path.clone();
    let (sel_line, sel_col, sel) = (hit.line, hit.col, view.selected);
    let mut off = view.preview_offset;
    let applied = view.applied.clone();
    let applied = applied.as_ref();
    let applied_here = applied.and_then(|(m, _)| m.get(&path).copied());
    let preview_galleys = &mut view.preview_galleys;
    let Some(file) = view.files.get(ui.ctx(), root, &path, sel_line) else {
        let msg = if view.files.is_loading(&path) { crate::i18n::t("Chargement…") } else { crate::i18n::t("Aperçu indisponible") };
        pt.text(code.center(), egui::Align2::CENTER_CENTER, msg, FontId::proportional(13.0), theme::FAINT);
        return None;
    };
    let len = file.lines.len();
    let max_first = len.saturating_sub(n) as f32;
    let centered = sel_line as f32 - (n as f32 / 2.0).floor();
    let first_f = (centered + off).clamp(0.0, max_first);
    view_offset_fix(&mut off, centered, first_f);
    let first = first_f.round() as usize;
    let digits = len.to_string().len().max(3);
    let gutter = 18.0 + digits as f32 * CODE * 0.6;
    let x0 = code.min.x + gutter + 14.0;
    let char_w = CODE * 0.6;
    let cols = ((code.max.x - x0 - 12.0) / char_w) as usize;
    // Le retrait commun des lignes visibles est retiré ; puis l'occurrence reste visible.
    let end = (first + n).min(len);
    let common = file.lines[first.min(len)..end].iter().filter(|l| !l.trim().is_empty()).map(|l| l.chars().take_while(|c| c.is_whitespace()).count()).min().unwrap_or(0);
    let from = if sel_col.saturating_sub(common) + 8 > cols { sel_col + 12 - cols } else { common };
    pt.rect_filled(Rect::from_min_max(code.min, pos2(code.min.x + gutter, code.max.y)), 0.0, theme::EDITOR_BG);
    // Les résultats de ce fichier autour de la sélection (ils se suivent).
    let same = hit_run(items, sel, &path);
    let mut open = None;
    for k in 0..n.min(len - first.min(len)) {
        let l = first + k;
        let y = code.min.y + 8.0 + k as f32 * line_h;
        let row = Rect::from_min_size(pos2(code.min.x, y), vec2(code.width(), line_h));
        if l == sel_line {
            pt.rect_filled(row, 0.0, theme::mix(theme::BG, theme::ACCENT, 0.12));
            pt.rect_filled(Rect::from_min_size(row.min, vec2(2.5, line_h)), 0.0, theme::ACCENT);
        }
        pt.text(pos2(code.min.x + gutter, row.center().y), egui::Align2::RIGHT_CENTER, (l + 1).to_string(), FontId::monospace(11.5), if l == sel_line { theme::ACCENT_TEXT } else { theme::FAINT });
        let at = same.clone().find(|&i| items[i].line == l);
        let ranges = at.map(|i| ranges_for(applied, &items[i])).unwrap_or_default();
        let repl: &[String] = at.map_or(&[], |i| items[i].repl.as_slice());
        let mark = match (applied_here, head.replace) {
            (Some(true), _) => Mark::Done,
            (_, Some(w)) => Mark::Replace(w),
            _ => Mark::Find,
        };
        let (text, spans) = file.line(l).unwrap_or(("", &[]));
        let width = code.max.x - x0 - 8.0;
        let key = line_key(text, spans, &ranges, repl, from, mark, from > common, width, ui.ctx().pixels_per_point());
        let g = preview_galleys.get(key, || {
            let mut job = code_job(text, spans, &ranges, repl, from, mark, from > common, width);
            job.wrap = egui::text::TextWrapping { max_width: width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            layout_code(&pt, job)
        });
        pt.galley(pos2(x0, row.center().y - g.size().y / 2.0), g, theme::code_text());
        if resp.double_clicked() && resp.interact_pointer_pos().is_some_and(|p| row.contains(p)) {
            open = Some(l);
        }
    }
    // Repère de position dans le fichier, à droite.
    if len > n {
        let track = Rect::from_min_max(pos2(code.max.x - 5.0, code.min.y + 6.0), pos2(code.max.x - 2.0, code.max.y - 6.0));
        let h = (track.height() * n as f32 / len as f32).max(14.0);
        let t = track.min.y + (track.height() - h) * first as f32 / (len - n) as f32;
        pt.rect_filled(Rect::from_min_size(pos2(track.min.x, t), vec2(3.0, h)), 1.5, theme::BORDER_STRONG);
    }
    view.preview_offset = off;
    open.map(|l| Outcome::Open(root.join(&path), l, if l == sel_line { sel_col } else { 0 }))
}

fn ranges_for(applied: Option<&(HashMap<PathBuf, bool>, usize)>, hit: &Hit) -> Vec<(usize, usize)> {
    match applied {
        Some((m, n)) if m.get(&hit.path) == Some(&true) => shifted_hit(hit, *n),
        _ => hit.ranges.clone(),
    }
}

/// Coche verte (fait) ou croix rouge (échec), dans un petit disque.
fn status_icon(pt: &egui::Painter, c: egui::Pos2, ok: bool) {
    let color = if ok { theme::SUCCESS } else { theme::DANGER };
    pt.circle_filled(c, 6.0, color.gamma_multiply(0.9));
    let s = Stroke::new(1.6, theme::EDITOR_BG);
    if ok {
        pt.line_segment([c + vec2(-3.0, 0.2), c + vec2(-0.8, 2.6)], s);
        pt.line_segment([c + vec2(-0.8, 2.6), c + vec2(3.2, -2.4)], s);
    } else {
        pt.line_segment([c + vec2(-2.5, -2.5), c + vec2(2.5, 2.5)], s);
        pt.line_segment([c + vec2(-2.5, 2.5), c + vec2(2.5, -2.5)], s);
    }
}

/// Garde le décalage dans les bornes (sinon la molette « accumule » au-delà du début).
fn view_offset_fix(offset: &mut f32, centered: f32, clamped_first: f32) {
    *offset = clamped_first - centered;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Les ligatures de la police de code (Cascadia Code…) : chaque paire de caractères, et
    /// chaque suite de trois caractères dont au moins deux signes ou chiffres, coupée entre
    /// deux couleurs, dessinée comme avant (≈ 15 s, d'où `#[ignore]`).
    #[test]
    #[ignore]
    fn ligatures_across_colours() {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, None, None);
        theme::apply_style(&ctx, 15.0, 14.0);
        let printable: Vec<char> = (b' '..=b'~').map(char::from).collect();
        let mut cases: Vec<(String, usize)> = Vec::new();
        for &a in &printable {
            for &b in &printable {
                for ctx_s in [("x", "x"), ("1", "2"), (" ", " ")] {
                    let t = format!("{}{a}{b}{}", ctx_s.0, ctx_s.1);
                    cases.push((t, 2));
                }
            }
        }
        for &a in &printable {
            for &b in &printable {
                for &c in &printable {
                    if [a, b, c].iter().filter(|c| c.is_ascii_punctuation() || c.is_ascii_digit() || **c == ':').count() < 2 {
                        continue;
                    }
                    let t = format!("x{a}{b}{c}x");
                    cases.push((t.clone(), 2));
                    cases.push((t, 3));
                }
            }
        }
        let mut differ = Vec::new();
        let font = egui::FontId::monospace(14.0);
        let _ = ctx.run_pass(egui::RawInput::default(), |ctx| {
            let pt = ctx.layer_painter(egui::LayerId::background());
            for (t, cut) in &cases {
                let mut job = LayoutJob::default();
                job.append(&t[..*cut], 0.0, egui::TextFormat { font_id: font.clone(), color: egui::Color32::RED, ..Default::default() });
                job.append(&t[*cut..], 0.0, egui::TextFormat { font_id: font.clone(), color: egui::Color32::GREEN, ..Default::default() });
                let a = pt.layout_job(job.clone());
                let b = layout_code(&pt, job);
                let g = |x: &egui::Galley| x.rows.iter().flat_map(|r| r.glyphs.iter().map(|g| (g.chr, g.pos, g.uv_rect.min, g.uv_rect.size))).collect::<Vec<_>>();
                if g(&a) != g(&b) {
                    differ.push(format!("{:?}|{:?}", &t[..*cut], &t[*cut..]));
                }
            }
        });
        let class = |c: char| if c.is_ascii_alphabetic() || c == '_' { 'a' } else if c.is_ascii_digit() { '9' } else if c == ' ' { ' ' } else { '!' };
        let mut kinds = std::collections::BTreeMap::<String, usize>::new();
        for d in &differ {
            let (l, r) = d.split_once('|').unwrap();
            let l: String = serde_json::from_str(l).unwrap();
            let r: String = serde_json::from_str(r).unwrap();
            let (x, y) = (l.chars().last().unwrap(), r.chars().next().unwrap());
            *kinds.entry(format!("{}{}", class(x), class(y))).or_default() += 1;
            if class(x) != '!' || class(y) != '!' { eprintln!("hors signes : {l:?}|{r:?}"); }
        }
        eprintln!("{} cas, {} différents : {kinds:?}", cases.len(), differ.len());
        assert!(differ.is_empty());
    }

    /// Une ligne de code mise en page en un passage de façonnage et recolorée : les mêmes
    /// glyphes, aux mêmes places, des mêmes couleurs (sommets du maillage identiques) que la mise
    /// en page section par section ; occurrences, remplacement, coupure à gauche, débordement (…),
    /// caractères non ASCII, à deux échelles.
    #[test]
    fn code_layout_in_one_pass_draws_the_same() {
        let php = "<?php\nclass Invoice extends Base {\n    public function get_balance(int $id, string $kind = 'invoice'): float {\n        $total = $this->load($id)->sum(fn($l) => $l->price * 1.2); // somme TTC\n        if ($total !== null && $kind != \"x\") { return tools::fmtnum($total, 2); }\n        /* bloc */ $a = [1, 2, 3]; $s = \"Été : {$total} €\";\n\t\treturn $a ?? $b?->c ?: 0;\n    }\n}\n";
        let js = "const f = async (a, b) => { const r = await fetch(`/api/${a}?q=${b}`); return r.ok ? r.json() : null; }; // fin\nlet x = a >= b && c <= d || e === f;\n";
        for ppp in [1.0, 2.142857] {
            let ctx = egui::Context::default();
            crate::fonts::install(&ctx, None, None);
            theme::apply_style(&ctx, 15.0, 14.0);
            ctx.set_pixels_per_point(ppp);
            let mut compared = 0;
            // Et de vrais fichiers : celui-ci (Rust), les signatures PHP de tenet-core.
            let rust: String = include_str!("searchview.rs").lines().take(400).collect::<Vec<_>>().join("\n");
            let stubs: String = include_str!("../../tenet-core/src/phpstubs.php").lines().take(300).collect::<Vec<_>>().join("\n");
            for (text, lang) in [(php, Language::Php), (js, Language::JavaScript), (rust.as_str(), Language::Rust), (stubs.as_str(), Language::Php)] {
                let doc = Document::new(text, lang);
                let lines: Vec<&str> = text.split('\n').collect();
                let spans = doc.highlight_lines(0..lines.len());
                for _ in 0..2 {
                    let _ = ctx.run_pass(egui::RawInput::default(), |ctx| {
                        let pt = ctx.layer_painter(egui::LayerId::background());
                        for (l, line) in lines.iter().enumerate() {
                            let n = line.chars().count();
                            let some = if n > 12 { vec![(4, 9), (n - 6, n - 2)] } else { Vec::new() };
                            let repl: Vec<String> = some.iter().map(|_| "neuf".to_string()).collect();
                            for (ranges, repl, mark, from, cut, width) in [
                                (Vec::new(), Vec::new(), Mark::Find, 0, false, 2000.0),
                                (some.clone(), Vec::new(), Mark::Find, 0, false, 2000.0),
                                (some.clone(), repl.clone(), Mark::Replace("neuf"), 0, false, 2000.0),
                                (some.clone(), Vec::new(), Mark::Done, 2, true, 2000.0),
                                (Vec::new(), Vec::new(), Mark::Find, 0, false, 180.0),
                                (some.clone(), Vec::new(), Mark::Find, 3, true, 120.0),
                                (Vec::new(), Vec::new(), Mark::Find, 0, false, 97.0 + (l % 13) as f32 * 11.3),
                            ] {
                                let mut job = code_job(line, &spans[l], &ranges, &repl, from, mark, cut, width);
                                job.wrap = egui::text::TextWrapping { max_width: width, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                                let a = pt.layout_job(job.clone());
                                let b = layout_code(&pt, job);
                                assert_eq!((a.elided, a.rect, a.rows.len()), (b.elided, b.rect, b.rows.len()), "{line:?}");
                                for (ra, rb) in a.rows.iter().zip(&b.rows) {
                                    assert_eq!(ra.pos, rb.pos);
                                    let ga: Vec<_> = ra.glyphs.iter().map(|g| (g.chr, g.pos, g.uv_rect.offset, g.uv_rect.size, g.uv_rect.min, g.first_vertex)).collect();
                                    let gb: Vec<_> = rb.glyphs.iter().map(|g| (g.chr, g.pos, g.uv_rect.offset, g.uv_rect.size, g.uv_rect.min, g.first_vertex)).collect();
                                    assert_eq!(ga, gb, "{line:?}");
                                    assert_eq!(ra.visuals.mesh.indices, rb.visuals.mesh.indices, "{line:?}");
                                    assert_eq!(ra.visuals.mesh.vertices, rb.visuals.mesh.vertices, "{line:?} ({ppp})");
                                }
                                compared += 1;
                            }
                        }
                    });
                }
            }
            assert!(compared > 50);
        }
    }

    #[test]
    fn job_marks_matches_and_replacement() {
        let job = code_job("  $a = foo($a);", &[], &[(2, 4), (11, 13)], &[], 2, Mark::Find, true, 1000.0);
        let text: String = job.text.clone();
        assert_eq!(text, "… $a = foo($a);");
        let bg: Vec<&str> = job.sections.iter().filter(|s| s.format.background != Color32::TRANSPARENT).map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0]).collect();
        assert_eq!(bg, ["$a", "$a"]);
        let job = code_job("x = 1", &[], &[(0, 1)], &[], 0, Mark::Replace("y"), false, 1000.0);
        assert_eq!(job.text, "xy = 1");
        assert_eq!(shifted(&[(0, 2), (5, 7)], 4), [(0, 4), (7, 11)]);
    }
}
