//! Recherche de fichiers et de texte dans le projet, en arrière-plan, avec les bibliothèques de
//! fd et de ripgrep (`ignore`, `grep-searcher`) appelées directement : le même moteur, sans
//! lancer de processus, sur toutes les plateformes. Les résultats arrivent au fil de l'eau ;
//! l'interface n'est redessinée qu'à leur arrivée, au plus 20 fois par seconde.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, sinks::UTF8};
use ignore::{WalkBuilder, WalkState};

use crate::settings::Settings;

const REPAINT_EVERY: Duration = Duration::from_millis(50);

#[derive(Default)]
pub struct Shared<T> {
    pub items: Vec<T>,
    pub done: bool,
    pub error: Option<String>,
    /// Durée de la recherche, figée à la fin.
    pub took: Option<std::time::Duration>,
    /// Résultats déjà emportés par [`Job::take_new`] : comptent pour la limite.
    taken: usize,
}

pub struct Job<T> {
    pub shared: Arc<Mutex<Shared<T>>>,
    cancel: Arc<AtomicBool>,
}

impl<T> Job<T> {
    /// Les résultats arrivés depuis l'appel précédent, déplacés hors de la recherche (sans les
    /// copier), dans l'ordre d'arrivée, et si elle est finie. Qui s'en sert garde et trie lui-
    /// même les résultats : `items` ne garde que ceux pas encore emportés. Les résultats au-delà
    /// de la limite sont écartés comme sans emport (les premiers arrivés restent).
    pub fn take_new(&self) -> (Vec<T>, bool) {
        let mut s = self.shared.lock().unwrap();
        let items = std::mem::take(&mut s.items);
        s.taken += items.len();
        (items, s.done)
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Ce que les fils d'une recherche partagent : où verser, quand redessiner, quand s'arrêter.
struct Out<T> {
    shared: Arc<Mutex<Shared<T>>>,
    cancel: Arc<AtomicBool>,
    ctx: egui::Context,
    started: Instant,
    /// Dernier redessin, en ms depuis `started`.
    last_repaint: AtomicUsize,
    count: AtomicUsize,
    limit: usize,
}

impl<T> Out<T> {
    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn flush(&self, batch: &mut Vec<T>) {
        if batch.is_empty() {
            return;
        }
        let n = batch.len();
        {
            let mut s = self.shared.lock().unwrap();
            s.items.append(batch);
            let room = self.limit.saturating_sub(s.taken);
            s.items.truncate(room);
        }
        let before = self.count.fetch_add(n, Ordering::Relaxed);
        if before + n >= self.limit {
            self.cancel.store(true, Ordering::Relaxed);
        }
        let now = self.started.elapsed().as_millis() as usize;
        let last = self.last_repaint.load(Ordering::Relaxed);
        // Les premiers résultats sont montrés aussitôt : attendre la fin des 50 premières ms
        // retardait d'autant le premier résultat affiché.
        if before == 0 {
            self.last_repaint.store(now, Ordering::Relaxed);
            self.ctx.request_repaint();
        } else if now >= last + REPAINT_EVERY.as_millis() as usize && self.last_repaint.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            self.ctx.request_repaint();
        }
    }

    fn finish(&self) {
        let mut s = self.shared.lock().unwrap();
        s.done = true;
        s.took = Some(self.started.elapsed());
        drop(s);
        self.ctx.request_repaint();
    }
}

/// Un lot de résultats propre à un fil, versé quand il est plein et quand le fil s'arrête.
struct Batch<T> {
    out: Arc<Out<T>>,
    items: Vec<T>,
}

impl<T> Drop for Batch<T> {
    fn drop(&mut self) {
        self.out.flush(&mut self.items);
    }
}

/// Une tâche dont tous les résultats arrivent d'un coup, à la fin (usages triés par groupe).
pub fn job_all<T: Send + 'static>(ctx: &egui::Context, work: impl FnOnce(&AtomicBool) -> Vec<T> + Send + 'static) -> Job<T> {
    job(ctx, usize::MAX, move |out| {
        let mut items = work(&out.cancel);
        out.flush(&mut items);
    })
}

fn job<T: Send + 'static>(ctx: &egui::Context, limit: usize, work: impl FnOnce(Arc<Out<T>>) + Send + 'static) -> Job<T> {
    let shared = Arc::new(Mutex::new(Shared { items: Vec::new(), done: false, error: None, took: None, taken: 0 }));
    let cancel = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let out = Arc::new(Out { shared: shared.clone(), cancel: cancel.clone(), ctx: ctx.clone(), started, last_repaint: AtomicUsize::new(0), count: AtomicUsize::new(0), limit });
    std::thread::Builder::new()
        .name("tenet-search".into())
        .spawn(move || {
            work(out.clone());
            out.finish();
        })
        .expect("fil de recherche");
    Job { shared, cancel }
}

/// Le parcours du projet : fichiers cachés compris, règles .gitignore suivies ou non selon les
/// réglages, dossiers exclus par nom.
fn walker(root: &Path, settings: &Settings) -> WalkBuilder {
    walker_without(root, settings, Vec::new())
}

/// Le parcours, sans les dossiers exclus du projet (`skip`, chemins absolus).
fn walker_without(root: &Path, settings: &Settings, skip: Vec<PathBuf>) -> WalkBuilder {
    let respect = !settings.search_ignored;
    // Les dossiers lourds, et les dépendances si on ne les parcourt pas.
    let exclude: Vec<String> = crate::deps::skipped_names(settings);
    let mut w = WalkBuilder::new(root);
    w.hidden(false).ignore(respect).git_ignore(respect).git_exclude(respect).git_global(respect).parents(respect).require_git(false);
    w.filter_entry(move |e| e.file_name().to_str().is_none_or(|n| !exclude.iter().any(|x| x == n)) && !skip.iter().any(|d| e.path() == d));
    w.threads(std::thread::available_parallelism().map_or(4, |n| n.get()).min(12));
    w
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().into_owned()
}

/// Tous les fichiers du projet, chemins relatifs à la racine, sauf ceux des dossiers exclus.
pub fn list_files(ctx: &egui::Context, root: &Path, settings: &Settings, excluded: &[PathBuf]) -> Job<String> {
    let (root, w) = (root.to_path_buf(), walker_without(root, settings, excluded.to_vec()));
    job(ctx, 400_000, move |out| {
        w.build_parallel().run(|| {
            let root = root.clone();
            let mut batch = Batch { out: out.clone(), items: Vec::with_capacity(256) };
            Box::new(move |entry| {
                if batch.out.stopped() {
                    return WalkState::Quit;
                }
                if let Ok(e) = entry
                    && e.file_type().is_some_and(|t| t.is_file())
                {
                    batch.items.push(relative(&root, e.path()));
                    if batch.items.len() >= 256 {
                        batch.out.flush(&mut batch.items);
                    }
                }
                WalkState::Continue
            })
        });
    })
}

/// Les fichiers du projet d'extensions données (indexation), en une fois.
pub fn code_files(root: &Path, settings: &Settings, extensions: &[&str]) -> Vec<PathBuf> {
    code_files_without(root, settings, extensions, &[])
}

/// [`code_files`] sans les dossiers exclus du projet (`excluded`, chemins absolus).
pub fn code_files_without(root: &Path, settings: &Settings, extensions: &[&str], excluded: &[PathBuf]) -> Vec<PathBuf> {
    /// Verse le reste de son lot à la fin du fil.
    struct Local<'a>(&'a Mutex<Vec<PathBuf>>, Vec<PathBuf>);
    impl Drop for Local<'_> {
        fn drop(&mut self) {
            self.0.lock().unwrap().append(&mut self.1);
        }
    }
    let found = Mutex::new(Vec::new());
    walker_without(root, settings, excluded.to_vec()).build_parallel().run(|| {
        let mut local = Local(&found, Vec::new());
        Box::new(move |entry| {
            if let Ok(e) = entry
                && e.file_type().is_some_and(|t| t.is_file())
                && e.path().extension().and_then(|x| x.to_str()).is_some_and(|x| extensions.iter().any(|w| x.eq_ignore_ascii_case(w)))
                && !e.metadata().is_ok_and(|m| m.len() > crate::sheet::BIG_FILE)
            {
                local.1.push(e.into_path());
                if local.1.len() >= 256 {
                    local.0.lock().unwrap().append(&mut local.1);
                }
            }
            WalkState::Continue
        })
    });
    found.into_inner().unwrap()
}

/// Les dépôts git sous un dossier (projets proposés par « Ouvrir un projet »).
pub fn find_repos(ctx: &egui::Context, bases: &[PathBuf]) -> Job<String> {
    let bases = bases.to_vec();
    job(ctx, 5000, move |out| {
        let Some(first) = bases.first() else { return };
        let mut w = WalkBuilder::new(first);
        for b in &bases[1..] {
            w.add(b);
        }
        let mut seen = std::collections::HashSet::new();
        w.standard_filters(false)
            .max_depth(Some(4))
            .filter_entry(|e| e.file_type().is_some_and(|t| t.is_dir()) && !matches!(e.file_name().to_str(), Some(".git" | "node_modules" | "vendor" | "target" | ".venv" | "__pycache__")));
        let mut batch = Vec::new();
        for e in w.build().flatten() {
            if out.stopped() {
                break;
            }
            if e.depth() > 0 && e.path().join(".git").exists() && seen.insert(e.path().to_path_buf()) {
                batch.push(e.path().to_string_lossy().into_owned());
                out.flush(&mut batch);
            }
        }
    })
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
    pub text: String,
    /// Toutes les occurrences de la ligne, en colonnes (caractères).
    pub ranges: Vec<(usize, usize)>,
    /// En mode remplacement : le texte qui remplacera chaque occurrence ($1… développés).
    pub repl: Vec<String>,
    /// Usages : le groupe (« Appels », « Instanciations »…), en français ; None pour une
    /// recherche de texte.
    pub group: Option<&'static str>,
}

/// Une recherche : texte, options (casse, mot entier, expression régulière) et filtre de
/// fichiers (« *.php, !vendor/ »).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    pub text: String,
    pub case: bool,
    pub word: bool,
    pub regex: bool,
    pub mask: String,
}

impl Query {
    /// Le motif du moteur `regex` (le même que celui du fichier courant).
    pub fn pattern(&self) -> String {
        let mut pat = if self.regex { self.text.clone() } else { regex::escape(&self.text) };
        if self.word {
            pat = format!(r"\b(?:{pat})\b");
        }
        pat
    }

    pub fn build(&self) -> Result<regex::Regex, String> {
        regex::RegexBuilder::new(&self.pattern()).case_insensitive(!self.case).multi_line(true).build().map_err(|e| regex_error(&e))
    }

    /// Le texte qui remplace une occurrence : $1, ${nom}, $0 développés en mode regex.
    pub fn expand(&self, caps: &regex::Captures, with: &str) -> String {
        if self.regex {
            let mut out = String::new();
            caps.expand(&unescape(with), &mut out);
            out
        } else {
            with.to_string()
        }
    }

    /// Les motifs du filtre : « *.php », « !vendor/ », séparés par des virgules ou des espaces.
    pub fn globs(&self) -> Vec<String> {
        self.mask.split([',', ' ', ';']).map(str::trim).filter(|g| !g.is_empty()).map(str::to_string).collect()
    }
}

/// Dans le texte de remplacement (mode regex) : \n, \t et \\ comme dans IntelliJ.
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some(o) => {
                    out.push('\\');
                    out.push(o);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Le message utile d'une erreur de motif : sa dernière ligne, sans le préfixe « error: ».
pub fn regex_error(e: &regex::Error) -> String {
    let s = e.to_string();
    s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().trim_start_matches("error:").trim().to_string()
}

/// Recherche de texte dans le projet : chaîne exacte, casse « intelligente » (sensible dès
/// qu'il y a une majuscule), comme Ctrl-Maj-F dans IntelliJ.
/// `exact` : sensible à la casse (pour remplacer : on remplace exactement ce qu'on a trouvé).
/// `word` : mot entier, casse respectée (usages, renommage) ; `scope` : un seul fichier ou
/// dossier du projet au lieu de tout le projet.
/// `excluded` : dossiers exclus du projet (sauf celui où l'on cherche, ou qui le contient).
pub fn grep(ctx: &egui::Context, root: &Path, query: &str, exact: bool, word: bool, scope: Option<&Path>, settings: &Settings, excluded: &[PathBuf]) -> Job<Hit> {
    let case = exact || word || query.chars().any(char::is_uppercase);
    grep_query(ctx, root, &Query { text: query.to_string(), case, word, ..Default::default() }, None, scope, settings, excluded)
}

/// La recherche complète : options, filtre de fichiers, et en mode remplacement le texte qui
/// remplacera chaque occurrence.
pub fn grep_query(ctx: &egui::Context, root: &Path, q: &Query, replace: Option<&str>, scope: Option<&Path>, settings: &Settings, excluded: &[PathBuf]) -> Job<Hit> {
    let matcher = RegexMatcherBuilder::new().case_insensitive(!q.case).word(q.word).fixed_strings(!q.regex).build(&q.text).map_err(|e| e.to_string());
    let re = q.build();
    let skip: Vec<PathBuf> = excluded.iter().filter(|d| !scope.is_some_and(|s| s.starts_with(d))).cloned().collect();
    let base = scope.unwrap_or(root);
    let mut w = walker_without(base, settings, skip);
    let globs = q.globs();
    let mut mask_error = None;
    if !globs.is_empty() {
        let mut ob = ignore::overrides::OverrideBuilder::new(base);
        for g in &globs {
            // « vendor/ » : un dossier ; un motif sans joker ni point : un dossier aussi.
            let g = g.trim_end_matches('/');
            if let Err(e) = ob.add(g) {
                mask_error = Some(e.to_string());
            }
        }
        match ob.build() {
            Ok(o) => {
                w.overrides(o);
            }
            Err(e) => mask_error = Some(e.to_string()),
        }
    }
    let q = q.clone();
    let replace = replace.map(str::to_string);
    let root = root.to_path_buf();
    job(ctx, 20_000, move |out| {
        let (matcher, re) = match (matcher, re, mask_error) {
            (Ok(m), Ok(r), None) => (m, r),
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Some(e)) => {
                out.shared.lock().unwrap().error = Some(e);
                return;
            }
        };
        w.build_parallel().run(|| {
            let (out, root, matcher, re, q, replace) = (out.clone(), root.clone(), matcher.clone(), re.clone(), q.clone(), replace.clone());
            let mut searcher = SearcherBuilder::new().line_number(true).binary_detection(BinaryDetection::quit(0)).build();
            Box::new(move |entry| {
                if out.stopped() {
                    return WalkState::Quit;
                }
                let Ok(e) = entry else {
                    return WalkState::Continue;
                };
                if !e.file_type().is_some_and(|t| t.is_file()) {
                    return WalkState::Continue;
                }
                // Un fichier au-delà de `sheet::BIG_FILE` n'est pas fouillé : il ralentirait toute
                // la recherche. Sa taille est lue sur le fichier ouvert (un appel système de moins
                // par fichier qu'en la demandant par son chemin, puis en l'ouvrant).
                let Ok(file) = std::fs::File::open(e.path()) else {
                    return WalkState::Continue;
                };
                if file.metadata().is_ok_and(|m| m.len() > crate::sheet::BIG_FILE) {
                    return WalkState::Continue;
                }
                let rel = PathBuf::from(relative(&root, e.path()));
                let mut hits = Vec::new();
                let _ = searcher.search_file(
                    &matcher,
                    &file,
                    UTF8(|lnum, line| {
                        let line = line.trim_end_matches(['\n', '\r']);
                        let mut ranges = Vec::new();
                        let mut repl = Vec::new();
                        // Les colonnes (en caractères) comptées d'une occurrence à la suivante,
                        // pas depuis le début de la ligne à chaque fois : une ligne minifiée de
                        // centaines de Ko et ses 64 occurrences se recomptaient 64 fois.
                        let (mut byte, mut col) = (0, 0);
                        let mut add = |m: regex::Match| {
                            col += line[byte..m.start()].chars().count();
                            byte = m.start();
                            ranges.push((col, col + m.as_str().chars().count()));
                        };
                        match &replace {
                            // Les groupes ne servent qu'au texte de remplacement ($1…) : sans
                            // remplacement, la recherche simple des occurrences (bien plus
                            // rapide que celle des groupes) donne les mêmes.
                            Some(with) => {
                                for caps in re.captures_iter(line).take(64) {
                                    let m = caps.get(0).expect("groupe 0");
                                    if !m.is_empty() {
                                        add(m);
                                        repl.push(q.expand(&caps, with));
                                    }
                                }
                            }
                            None => re.find_iter(line).take(64).filter(|m| !m.is_empty()).for_each(&mut add),
                        }
                        if ranges.is_empty() {
                            return Ok(true);
                        }
                        let col = ranges.first().map_or(0, |r| r.0);
                        let text: String = line.chars().take(400).collect();
                        hits.push(Hit { path: rel.clone(), line: lnum.saturating_sub(1) as usize, col, text, ranges, repl, group: None });
                        Ok(hits.len() < 2000)
                    }),
                );
                out.flush(&mut hits);
                WalkState::Continue
            })
        });
        // Résultats dans l'ordre des fichiers, comme ceux de rg trié. Finie dans le même temps
        // (sous le même verrou) : qui voit la recherche finie la voit triée, et qui la voit en
        // cours la voit dans l'ordre d'arrivée (la fenêtre ne copie que les nouveaux).
        let mut s = out.shared.lock().unwrap();
        s.items.sort_by(hit_order);
        s.done = true;
        s.took = Some(out.started.elapsed());
    })
}

/// Remplace dans ces fichiers du disque chaque occurrence de `re` (texte de remplacement `with`,
/// $1… développés selon `q`), sur plusieurs fils : des milliers de fichiers lus, remplacés et
/// réécrits un à un figeaient l'interface. Pour chaque fichier, dans l'ordre : le nombre
/// d'occurrences remplacées (0 : aucune, fichier intact), ou une erreur (illisible, pas réécrit).
/// L'écriture passe par un fichier temporaire renommé, droits gardés.
pub fn replace_on_disk(paths: &[PathBuf], re: &regex::Regex, q: &Query, with: &str) -> Vec<Result<usize, ()>> {
    let one = |path: &PathBuf| -> Result<usize, ()> {
        let text = std::fs::read_to_string(path).map_err(|_| ())?;
        let n = re.find_iter(&text).count();
        if n == 0 {
            return Ok(0);
        }
        let new = re.replace_all(&text, |c: &regex::Captures| q.expand(c, with)).into_owned();
        let tmp = path.with_extension("tenet-tmp");
        let perms = std::fs::metadata(path).map(|m| m.permissions()).ok();
        let ok = std::fs::write(&tmp, new).is_ok() && perms.is_none_or(|p| std::fs::set_permissions(&tmp, p).is_ok()) && std::fs::rename(&tmp, path).is_ok();
        if ok {
            Ok(n)
        } else {
            let _ = std::fs::remove_file(&tmp);
            Err(())
        }
    };
    let out: Vec<Mutex<Option<Result<usize, ()>>>> = paths.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8).min(paths.len());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(p) = paths.get(i) else { break };
                    *out[i].lock().unwrap() = Some(one(p));
                }
            });
        }
    });
    out.into_iter().map(|m| m.into_inner().unwrap().unwrap_or(Err(()))).collect()
}

/// L'ordre des chemins (relatifs, normalisés) : celui de `Path::cmp`, composant par composant,
/// mais en comparant les octets (le séparateur avant tout autre caractère) : des dizaines de
/// milliers de résultats se trient bien plus vite.
pub fn path_order(a: &Path, b: &Path) -> std::cmp::Ordering {
    let key = |c: u8| if c == b'/' || (cfg!(windows) && c == b'\\') { 0 } else { c };
    let (a, b) = (a.as_os_str().as_encoded_bytes(), b.as_os_str().as_encoded_bytes());
    let i = common_prefix(a, b);
    match (a.get(i), b.get(i)) {
        (Some(x), Some(y)) => key(*x).cmp(&key(*y)),
        _ => a.len().cmp(&b.len()),
    }
}

/// La longueur du début commun de deux suites d'octets, comparées par mots de 8 octets : les
/// chemins des résultats partagent souvent des dizaines d'octets (dossiers), et le tri de 20 000
/// résultats les compare des centaines de milliers de fois.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + 8 <= n {
        let x = u64::from_ne_bytes(a[i..i + 8].try_into().expect("8 octets"));
        let y = u64::from_ne_bytes(b[i..i + 8].try_into().expect("8 octets"));
        if x != y {
            break;
        }
        i += 8;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

/// L'ordre des résultats : fichier, puis ligne.
pub fn hit_order(a: &Hit, b: &Hit) -> std::cmp::Ordering {
    path_order(&a.path, &b.path).then(a.line.cmp(&b.line))
}

/// Ajoute `new` à `rows` (triés par [`hit_order`]) : même résultat que les ajouter puis tout
/// retrier, bien plus vite. Les résultats d'une recherche arrivent fichier par fichier : ceux
/// d'un fichier se suivent, déjà dans l'ordre des lignes, et un fichier n'arrive qu'une fois.
/// Seuls ces paquets sont triés (des centaines, pas des dizaines de milliers de résultats),
/// puis glissés à leur place. Si `new` n'a pas cette forme, ou qu'un de ses fichiers est déjà
/// dans `rows`, tout est retrié.
pub fn merge_hits(rows: &mut Vec<Hit>, new: Vec<Hit>) {
    let same = |a: &Hit, b: &Hit| a.path.as_os_str() == b.path.as_os_str();
    let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
    let mut ok = true;
    for (i, h) in new.iter().enumerate() {
        match runs.last_mut() {
            Some(r) if same(&new[r.start], h) => {
                ok &= new[i - 1].line < h.line;
                r.end = i + 1;
            }
            _ => runs.push(i..i + 1),
        }
    }
    runs.sort_by(|a, b| path_order(&new[a.start].path, &new[b.start].path));
    ok &= runs.windows(2).all(|w| path_order(&new[w[0].start].path, &new[w[1].start].path).is_lt());
    if !ok {
        rows.extend(new);
        rows.sort_by(hit_order);
        return;
    }
    let old = std::mem::take(rows);
    let mut out: Vec<Hit> = Vec::with_capacity(old.len() + new.len());
    let mut slots: Vec<Option<Hit>> = new.into_iter().map(Some).collect();
    let mut old = old.into_iter().peekable();
    for r in runs {
        let first = slots[r.start].as_ref().expect("paquet");
        while let Some(h) = old.next_if(|h| path_order(&h.path, &first.path).is_lt()) {
            out.push(h);
        }
        if old.peek().is_some_and(|h| same(h, first)) {
            // Un fichier déjà là (pas le cas d'une recherche) : le tri complet.
            out.extend(old);
            out.extend(slots.into_iter().flatten());
            out.sort_by(hit_order);
            *rows = out;
            return;
        }
        out.extend(slots[r].iter_mut().map(|h| h.take().expect("une fois")));
    }
    out.extend(old);
    *rows = out;
}

/// Correspondance floue (lettres dans l'ordre) ; le nom du fichier compte plus que le dossier.
pub fn fuzzy_score(path: &str, query: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    // Le cas courant (chemins et noms ASCII) sans aucune allocation : appelé pour chacun des
    // dizaines de milliers de symboles du projet à chaque lettre tapée (Ctrl-N).
    if path.is_ascii() && query.is_ascii() {
        return fuzzy_score_ascii(path.as_bytes(), query.as_bytes());
    }
    fuzzy_score_unicode(path, query)
}

fn fuzzy_score_unicode(path: &str, query: &str) -> Option<i64> {
    let lower = path.to_lowercase();
    let name_start = lower.rfind(['/', '\\']).map_or(0, |i| i + 1);
    let mut score: i64 = 0;
    let mut from = 0;
    let mut prev: Option<usize> = None;
    for q in query.to_lowercase().chars().filter(|c| !c.is_whitespace()) {
        let found = lower[from..].find(q)? + from;
        score += if found >= name_start { 10 } else { 2 };
        if prev == Some(found.wrapping_sub(1)) {
            score += 8;
        }
        if found == name_start || lower[..found].ends_with(['/', '\\', '_', '-', '.']) {
            score += 6;
        }
        prev = Some(found);
        from = found + q.len_utf8();
    }
    Some(score * 10 - path.len() as i64)
}

/// [`fuzzy_score`] sur de l'ASCII, comparaisons sans casse octet par octet : même résultat.
fn fuzzy_score_ascii(path: &[u8], query: &[u8]) -> Option<i64> {
    let mut lower = [0u8; 64];
    let mut n = 0;
    for b in query.iter().filter(|&&b| !(b as char).is_whitespace()) {
        if n == lower.len() {
            return fuzzy_score_ascii_slow(path, query);
        }
        lower[n] = b.to_ascii_lowercase();
        n += 1;
    }
    fuzzy_score_lowered(path, &lower[..n])
}

/// [`fuzzy_score_ascii`] d'une requête déjà en minuscules et sans blancs (64 octets au plus) :
/// les lettres sont d'abord cherchées (memchr, majuscule ou minuscule), le début du nom après
/// le dernier `/` seulement si toutes sont là ; même résultat.
fn fuzzy_score_lowered(path: &[u8], lower: &[u8]) -> Option<i64> {
    let mut found = [0usize; 64];
    let mut from = 0;
    for (k, &q) in lower.iter().enumerate() {
        let at = if q.is_ascii_lowercase() { memchr::memchr2(q, q.to_ascii_uppercase(), &path[from..]) } else { memchr::memchr(q, &path[from..]) }? + from;
        found[k] = at;
        from = at + 1;
    }
    let name_start = path.iter().rposition(|&b| b == b'/' || b == b'\\').map_or(0, |i| i + 1);
    let mut score: i64 = 0;
    let mut prev: Option<usize> = None;
    for &at in &found[..lower.len()] {
        score += if at >= name_start { 10 } else { 2 };
        if prev == Some(at.wrapping_sub(1)) {
            score += 8;
        }
        if at == name_start || at > 0 && matches!(path[at - 1], b'/' | b'\\' | b'_' | b'-' | b'.') {
            score += 6;
        }
        prev = Some(at);
    }
    Some(score * 10 - path.len() as i64)
}

/// [`fuzzy_score_ascii`] d'une requête de plus de 64 lettres.
fn fuzzy_score_ascii_slow(path: &[u8], query: &[u8]) -> Option<i64> {
    let name_start = path.iter().rposition(|&b| b == b'/' || b == b'\\').map_or(0, |i| i + 1);
    let mut score: i64 = 0;
    let mut from = 0;
    let mut prev: Option<usize> = None;
    for q in query.iter().filter(|&&b| !(b as char).is_whitespace()).map(|b| b.to_ascii_lowercase()) {
        let found = path[from..].iter().position(|b| b.to_ascii_lowercase() == q)? + from;
        score += if found >= name_start { 10 } else { 2 };
        if prev == Some(found.wrapping_sub(1)) {
            score += 8;
        }
        if found == name_start || found > 0 && matches!(path[found - 1], b'/' | b'\\' | b'_' | b'-' | b'.') {
            score += 6;
        }
        prev = Some(found);
        from = found + 1;
    }
    Some(score * 10 - path.len() as i64)
}

/// Débuts de mots d'un identifiant : la première lettre, une majuscule après une minuscule
/// (CamelHumps), une lettre après `_`, `-`, `$` ou un chiffre.
fn word_starts(name: &[char]) -> Vec<bool> {
    (0..name.len())
        .map(|i| {
            let c = name[i];
            i == 0 || (c.is_alphanumeric() && !name[i - 1].is_alphanumeric()) || (c.is_uppercase() && name[i - 1].is_lowercase()) || (c.is_alphabetic() && name[i - 1].is_ascii_digit())
        })
        .collect()
}

/// La requête suit-elle les débuts de mots du nom (« gPC », « gpc », « genPh » pour
/// `gen_phpcache` ou `getPhpCache`) ? Chaque lettre continue le mot en cours ou commence un
/// mot suivant ; la première est un début de mot.
pub fn camel_match(name: &str, query: &str) -> bool {
    // Le cas courant (ASCII) sans allocation : appelé pour chaque symbole du projet qui contient
    // les lettres tapées sans commencer par elles, à chaque touche (Ctrl-N).
    if name.is_ascii() && query.len() <= 64 && query.is_ascii() {
        return camel_match_ascii(name.as_bytes(), query.as_bytes());
    }
    camel_match_chars(name, query)
}

/// [`camel_match`] sur des caractères quelconques.
fn camel_match_chars(name: &str, query: &str) -> bool {
    let n: Vec<char> = name.chars().collect();
    let q: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect();
    if q.is_empty() {
        return true;
    }
    let starts = word_starts(&n);
    let low: Vec<char> = n.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    // go(i, j) : q[j..] à placer, n[i] étant la position qui suit la dernière lettre placée.
    fn go(low: &[char], starts: &[bool], q: &[char], i: usize, j: usize, depth: u32) -> bool {
        if j == q.len() {
            return true;
        }
        if depth > 400 {
            return false;
        }
        // Continuer le mot en cours…
        if i > 0 && i < low.len() && !starts[i] && low[i] == q[j] && go(low, starts, q, i + 1, j + 1, depth + 1) {
            return true;
        }
        // … ou sauter au début d'un mot suivant.
        (i..low.len()).filter(|&k| starts[k] && low[k] == q[j]).any(|k| go(low, starts, q, k + 1, j + 1, depth + 1))
    }
    go(&low, &starts, &q, 0, 0, 0)
}

/// [`camel_match`] sur de l'ASCII : mêmes débuts de mots, même parcours, sur les octets.
fn camel_match_ascii(name: &[u8], query: &[u8]) -> bool {
    let mut buf = [0u8; 64];
    let mut len = 0;
    for &b in query.iter().filter(|&&b| !(b as char).is_whitespace()) {
        buf[len] = b.to_ascii_lowercase();
        len += 1;
    }
    let q = &buf[..len];
    if q.is_empty() {
        return true;
    }
    // Début de mot : comme `word_starts`, les classes de caractères d'ASCII étant les mêmes.
    let start = |i: usize| {
        let c = name[i];
        i == 0 || {
            let p = name[i - 1];
            (c.is_ascii_alphanumeric() && !p.is_ascii_alphanumeric()) || (c.is_ascii_uppercase() && p.is_ascii_lowercase()) || (c.is_ascii_alphabetic() && p.is_ascii_digit())
        }
    };
    fn go(name: &[u8], start: &dyn Fn(usize) -> bool, q: &[u8], i: usize, j: usize, depth: u32) -> bool {
        if j == q.len() {
            return true;
        }
        if depth > 400 {
            return false;
        }
        let low = |k: usize| name[k].to_ascii_lowercase();
        if i > 0 && i < name.len() && !start(i) && low(i) == q[j] && go(name, start, q, i + 1, j + 1, depth + 1) {
            return true;
        }
        (i..name.len()).filter(|&k| start(k) && low(k) == q[j]).any(|k| go(name, start, q, k + 1, j + 1, depth + 1))
    }
    go(name, &start, q, 0, 0, 0)
}

/// Rang d'un symbole pour « Aller au symbole » : nom exact, préfixe, débuts de mots
/// (CamelHumps), puis lettres dans l'ordre ; les noms courts d'abord à score égal.
/// [`symbol_score`] d'une requête préparée une fois (sans blancs autour, en minuscules) pour
/// les dizaines de milliers de symboles du projet (Ctrl-N) : même note.
pub struct SymbolQuery<'a> {
    q: &'a str,
    /// La requête ASCII en minuscules, sans blancs (64 lettres au plus).
    lower: Option<([u8; 64], usize)>,
}

impl<'a> SymbolQuery<'a> {
    pub fn new(query: &'a str) -> Self {
        let q = query.trim();
        let mut lower = [0u8; 64];
        let mut n = 0;
        let mut fits = q.is_ascii();
        for b in q.bytes().filter(|&b| !(b as char).is_whitespace()) {
            if n == lower.len() {
                fits = false;
                break;
            }
            lower[n] = b.to_ascii_lowercase();
            n += 1;
        }
        Self { q, lower: fits.then_some((lower, n)) }
    }

    pub fn score(&self, name: &str) -> Option<i64> {
        let q = self.q;
        let Some((lower, n)) = &self.lower else { return symbol_score(name, q) };
        if q.is_empty() {
            return Some(0);
        }
        if !name.is_ascii() {
            return symbol_score(name, q);
        }
        let base = fuzzy_score_lowered(name.as_bytes(), &lower[..*n])?;
        let bonus = if name.eq_ignore_ascii_case(q) {
            10_000
        } else if name.len() >= q.len() && name.as_bytes()[..q.len()].eq_ignore_ascii_case(q.as_bytes()) {
            5_000
        } else if camel_match(name, q) {
            3_000
        } else {
            0
        };
        Some(base + bonus - name.len() as i64 * 4)
    }
}

pub fn symbol_score(name: &str, query: &str) -> Option<i64> {
    let q = query.trim();
    if q.is_empty() {
        return Some(0);
    }
    let base = fuzzy_score(name, q)?;
    let bonus = if name.eq_ignore_ascii_case(q) {
        10_000
    } else if if name.is_ascii() && q.is_ascii() { name.len() >= q.len() && name.as_bytes()[..q.len()].eq_ignore_ascii_case(q.as_bytes()) } else { name.to_lowercase().starts_with(&q.to_lowercase()) } {
        5_000
    } else if camel_match(name, q) {
        3_000
    } else {
        0
    };
    let len = if name.is_ascii() { name.len() } else { name.chars().count() };
    Some(base + bonus - len as i64 * 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_fuzzy_score_matches_unicode_version() {
        let paths = ["classes/clients.php", "src/App/ProjectIndex.rs", "a_b-c.d/E", "getPhpCache", "x", "files-en\\Form.PHP", ""];
        let queries = ["cli", "CLI", "pi", "p i", "abcd", "php", "zz", "e", "s/a", "\x0bx"];
        for p in paths {
            for q in queries {
                assert_eq!(fuzzy_score(p, q), fuzzy_score_unicode(p, q), "{p} / {q}");
                assert_eq!(symbol_score(p, q).is_some(), fuzzy_score_unicode(p, q.trim()).is_some() || q.trim().is_empty(), "{p} / {q}");
            }
        }
    }

    /// La requête préparée note comme `symbol_score`, et `fuzzy_score` sur de l'ASCII comme sa
    /// version Unicode : noms et requêtes variés (casse, blancs, chiffres, `_`, `/`, non-ASCII,
    /// plus de 64 lettres).
    #[test]
    fn prepared_symbol_query_scores_the_same() {
        let names = ["getPhpCache", "get_balance", "GET", "g", "", "load_clients", "Été", "x1y2", "a/b_c-d.e", "__construct", "HTMLParser", "parse_HTML_2", "zz"];
        let long = "abcdefghij".repeat(7);
        let queries = ["g", "G", "get", "gpc", "GPC", " get ", "g p", "load_cl", "é", "1", "_", "/", "zzqq", "", "  ", "x1", "html", "b_c", long.as_str()];
        for n in names.iter().copied().chain([long.as_str()]) {
            for q in queries {
                assert_eq!(SymbolQuery::new(q).score(n), symbol_score(n, q), "{n} / {q}");
                if !q.is_empty() {
                    assert_eq!(fuzzy_score(n, q), fuzzy_score_unicode(n, q), "{n} / {q}");
                }
            }
        }
    }

    /// Emporter les résultats au fil de l'eau garde la même limite : les premiers arrivés.
    #[test]
    fn take_new_keeps_the_limit() {
        let ctx = egui::Context::default();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let job = job(&ctx, 5, move |out| {
            out.flush(&mut vec![0, 1, 2]);
            let _ = go_rx.recv();
            out.flush(&mut vec![3, 4, 5, 6]);
        });
        let mut got = Vec::new();
        while got.len() < 3 {
            got.extend(job.take_new().0);
            std::thread::sleep(Duration::from_millis(1));
        }
        go_tx.send(()).unwrap();
        loop {
            let (new, done) = job.take_new();
            got.extend(new);
            if done {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        got.extend(job.take_new().0);
        assert_eq!(got, [0, 1, 2, 3, 4]);
    }

    /// La fusion par fichiers donne exactement le tri complet, quel que soit l'ordre d'arrivée,
    /// y compris quand les lots n'ont pas la forme d'une recherche.
    #[test]
    fn merge_hits_same_as_sorting() {
        let hit = |p: &str, line: usize| Hit { path: PathBuf::from(p), line, col: 0, text: String::new(), ranges: Vec::new(), repl: Vec::new(), group: None };
        let key = |v: &[Hit]| v.iter().map(|h| (h.path.clone(), h.line)).collect::<Vec<_>>();
        let files = ["b/x.php", "a.php", "a/b.php", "a-b.php", "c.php", "a/b/c.php", "z", "b/x.phpx"];
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        for _ in 0..200 {
            // Des lots : fichier par fichier (forme d'une recherche), ou en désordre.
            let mut batches: Vec<Vec<Hit>> = Vec::new();
            let mut order: Vec<&str> = files.to_vec();
            for i in (1..order.len()).rev() {
                order.swap(i, next() % (i + 1));
            }
            let shaped = next() % 3 != 0;
            for f in order.iter().take(next() % files.len() + 1) {
                let n = next() % 4 + 1;
                let mut lines: Vec<usize> = (0..n).map(|k| k * 3 + next() % 3).collect();
                if !shaped {
                    lines.reverse();
                }
                let file: Vec<Hit> = lines.into_iter().map(|l| hit(f, l)).collect();
                if batches.is_empty() || next() % 2 == 0 {
                    batches.push(file);
                } else {
                    batches.last_mut().unwrap().extend(file);
                }
            }
            let mut merged = Vec::new();
            let mut sorted = Vec::new();
            for b in batches {
                sorted.extend(b.clone());
                sorted.sort_by(hit_order);
                merge_hits(&mut merged, b);
                assert_eq!(key(&merged), key(&sorted));
            }
        }
        // Un fichier en deux lots : retrié.
        let mut rows = vec![hit("a.php", 1), hit("b.php", 2)];
        merge_hits(&mut rows, vec![hit("a.php", 0), hit("c.php", 0)]);
        assert_eq!(key(&rows), key(&[hit("a.php", 0), hit("a.php", 1), hit("b.php", 2), hit("c.php", 0)]));
    }

    #[test]
    fn path_order_is_component_order() {
        let mut v: Vec<PathBuf> = ["a.b/c", "a/b", "a/b/c", "a-b", "a", "b", "a/b.c", "ab/c"].iter().map(PathBuf::from).collect();
        let mut by_path = v.clone();
        by_path.sort();
        v.sort_by(|a, b| path_order(a, b));
        assert_eq!(v, by_path);
        // Débuts communs de toutes longueurs (comparaison par mots de 8 octets).
        let names = ["src/app/navigation/file.rs", "src/app/navigation/file.rs.bak", "src/app/navigation", "src/app/navigation-x/a", "src/app/navigatioN/a", "src/app/naviga", "s", "", "src/app/navigation/filE.rs"];
        for a in names {
            for b in names {
                assert_eq!(path_order(Path::new(a), Path::new(b)), Path::new(a).cmp(Path::new(b)), "{a} / {b}");
            }
        }
    }

    /// La version ASCII sans allocation répond comme celle sur les caractères.
    #[test]
    fn camel_match_ascii_same_as_chars() {
        let names = ["getPhpCache", "gen_phpcache", "ProjectIndex", "display_list", "HTTPServer2Go", "a1b2C3", "x", "", "__init__", "load-clients.php", "AbcABCabc", "$var_name9z"];
        let queries = ["gpc", "GPC", "g p c", "genPh", "pi", "pj", "hs", "httpsg", "2g", "b2", "c3", "abc", "aa", "", " ", "ini", "lc", "lcp", "\x0bv", "vn9z", "zz"];
        for n in names {
            for q in queries {
                assert_eq!(camel_match(n, q), camel_match_chars(n, q), "{n} / {q}");
            }
        }
        let mut seed = 11u64;
        let alphabet = b"aAbB_1-$ xX";
        for _ in 0..20_000 {
            let mut word = |max: usize| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let len = (seed >> 40) as usize % max;
                (0..len)
                    .map(|k| {
                        let r = seed.rotate_left(k as u32 * 5);
                        alphabet[(r >> 59) as usize % alphabet.len()] as char
                    })
                    .collect::<String>()
            };
            let (n, q) = (word(12), word(5));
            assert_eq!(camel_match(&n, &q), camel_match_chars(&n, &q), "{n:?} / {q:?}");
        }
    }

    #[test]
    fn camel_humps() {
        assert!(camel_match("getPhpCache", "gPC"));
        assert!(camel_match("gen_phpcache", "gp"));
        assert!(camel_match("gen_phpcache", "genPh"));
        assert!(camel_match("ProjectIndex", "pi"));
        assert!(!camel_match("ProjectIndex", "pj"));
        assert!(!camel_match("display", "pl"));
        let mut v = vec!["display_list", "ProjectIndex", "PickerIndex", "pi"];
        v.sort_by_key(|n| std::cmp::Reverse(symbol_score(n, "pi").unwrap_or(i64::MIN)));
        assert_eq!(v[0], "pi");
        assert!(v.iter().position(|n| *n == "PickerIndex") < v.iter().position(|n| *n == "display_list"));
    }

    fn wait<T>(job: &Job<T>) -> usize {
        while !job.shared.lock().unwrap().done {
            std::thread::sleep(Duration::from_millis(2));
        }
        job.shared.lock().unwrap().items.len()
    }

    #[test]
    fn lists_and_greps_this_crate() {
        let ctx = egui::Context::default();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let settings = Settings::default();
        let files = list_files(&ctx, root, &settings, &[]);
        assert!(wait(&files) > 5);
        assert!(files.shared.lock().unwrap().items.iter().any(|f| f == "src/search.rs" || f == "src\\search.rs"));
        let hits = grep(&ctx, root, "lists_and_greps_this_crate", true, false, None, &settings, &[]);
        assert!(wait(&hits) >= 1);
        // Le dossier src exclu : plus rien, sauf si l'on cherche dedans.
        let src = root.join("src");
        assert_eq!(wait(&grep(&ctx, root, "lists_and_greps_this_crate", true, false, None, &settings, std::slice::from_ref(&src))), 0);
        assert!(wait(&grep(&ctx, root, "lists_and_greps_this_crate", true, false, Some(&src), &settings, std::slice::from_ref(&src))) >= 1);
        // Ctrl-Maj-N : aucun fichier d'un dossier exclu.
        let listed = list_files(&ctx, root, &settings, std::slice::from_ref(&src));
        wait(&listed);
        assert!(!listed.shared.lock().unwrap().items.iter().any(|f| f.starts_with("src")));
    }

    /// Remplacer sur le disque, sur plusieurs fils : chaque fichier comme `replace_all` le
    /// ferait, les résultats dans l'ordre des chemins, les erreurs à leur place.
    #[test]
    fn replace_on_disk_in_order() {
        let root = std::env::temp_dir().join(format!("tenet-replace-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut paths = Vec::new();
        for i in 0..300 {
            let p = root.join(format!("f{i}.txt"));
            let text = if i % 3 == 0 { "rien ici\n".to_string() } else { "needle1 x needle22\n".repeat(i % 7 + 1) };
            std::fs::write(&p, text).unwrap();
            paths.push(p);
        }
        paths.insert(17, root.join("absent.txt"));
        let q = Query { text: r"needle(\d+)".into(), regex: true, ..Default::default() };
        let re = q.build().unwrap();
        let before: Vec<Option<String>> = paths.iter().map(|p| std::fs::read_to_string(p).ok()).collect();
        let got = replace_on_disk(&paths, &re, &q, "<$1>");
        for (k, (p, r)) in paths.iter().zip(&got).enumerate() {
            match &before[k] {
                None => assert_eq!(*r, Err(()), "{}", p.display()),
                Some(t) => {
                    assert_eq!(*r, Ok(re.find_iter(t).count()));
                    let want = re.replace_all(t, |c: &regex::Captures| q.expand(c, "<$1>")).into_owned();
                    assert_eq!(std::fs::read_to_string(p).unwrap(), want);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Temps sur un vrai projet : `TENET_BENCH=~/Work/crmchelly cargo test -- --ignored --nocapture bench`
    #[test]
    #[ignore]
    fn bench_walk_and_grep() {
        let Some(root) = std::env::var_os("TENET_BENCH").map(PathBuf::from) else {
            return;
        };
        let ctx = egui::Context::default();
        let settings = Settings::default();
        for _ in 0..3 {
            let t = Instant::now();
            let n = wait(&list_files(&ctx, &root, &settings, &[]));
            let walk = t.elapsed();
            let t = Instant::now();
            let h = wait(&grep(&ctx, &root, "function", false, false, None, &settings, &[]));
            if let Some(dump) = std::env::var_os("TENET_DUMP") {
                let job = list_files(&ctx, &root, &settings, &[]);
                wait(&job);
                let mut v = job.shared.lock().unwrap().items.clone();
                v.sort();
                std::fs::write(dump, v.join("\n") + "\n").unwrap();
            }
            eprintln!("fichiers {n} en {walk:?} ; « function » {h} en {:?}", t.elapsed());
        }
    }

    /// Le temps processeur du processus (tous ses fils), en ms.
    fn cpu_ms() -> f64 {
        #[cfg(unix)]
        unsafe {
            let mut u: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut u);
            let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
            tv(u.ru_utime) + tv(u.ru_stime)
        }
        #[cfg(not(unix))]
        0.0
    }

    /// Latence de la recherche sur un vrai projet : premier résultat, dernier, nombre, et une
    /// empreinte des résultats (pour vérifier qu'une optimisation n'en change ni le contenu ni
    /// l'ordre). `TENET_BENCH=dossier cargo test --profile fast -p tenet-app bench_grep_latency
    /// -- --ignored --nocapture` ; `TENET_BENCH_QUERIES=a,b` pour d'autres requêtes.
    #[test]
    #[ignore]
    fn bench_grep_latency() {
        use std::hash::{Hash, Hasher};
        let Some(root) = std::env::var_os("TENET_BENCH").map(PathBuf::from) else {
            return;
        };
        let ctx = egui::Context::default();
        let settings = Settings::default();
        let queries: Vec<String> = std::env::var("TENET_BENCH_QUERIES").map(|q| q.split(',').map(str::to_string).collect()).unwrap_or_else(|_| ["function", "e", "load_clients", "zzqqxxnotfound", "Search"].map(String::from).to_vec());
        let runs: usize = std::env::var("TENET_BENCH_RUNS").ok().and_then(|r| r.parse().ok()).unwrap_or(5);
        for q in &queries {
            for (label, query, replace) in [("texte", Query { text: q.clone(), ..Default::default() }, None), ("regex+remplacement", Query { text: format!("{}(.)", regex::escape(q)), regex: true, ..Default::default() }, Some("<$1>"))] {
                let (mut first, mut last) = (Vec::new(), Vec::new());
                let mut prints = std::collections::BTreeSet::new();
                let cpu0 = cpu_ms();
                let mut print = 0;
                let mut count = 0;
                for _ in 0..runs {
                    let t = Instant::now();
                    let job = grep_query(&ctx, &root, &query, replace, None, &settings, &[]);
                    let mut f = None;
                    loop {
                        let s = job.shared.lock().unwrap();
                        if f.is_none() && !s.items.is_empty() {
                            f = Some(t.elapsed());
                        }
                        if s.done {
                            break;
                        }
                        drop(s);
                        std::thread::sleep(Duration::from_micros(200));
                    }
                    last.push(t.elapsed().as_secs_f64() * 1000.0);
                    first.push(f.unwrap_or(t.elapsed()).as_secs_f64() * 1000.0);
                    let s = job.shared.lock().unwrap();
                    count = s.items.len();
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    for hit in &s.items {
                        (&hit.path, hit.line, hit.col, &hit.text, &hit.ranges, &hit.repl).hash(&mut h);
                    }
                    print = h.finish();
                    prints.insert(print);
                }
                let cpu = (cpu_ms() - cpu0) / runs as f64;
                let med = |v: &mut Vec<f64>| {
                    v.sort_by(f64::total_cmp);
                    (v[0], v[v.len() / 2])
                };
                let ((f0, fm), (l0, lm)) = (med(&mut first), med(&mut last));
                let stable = if prints.len() == 1 { "stable" } else { "VARIABLE" };
                eprintln!("« {q} » {label} : {count} résultats · premier {f0:.1}/{fm:.1} ms · fini {l0:.1}/{lm:.1} ms (min/médiane) · processeur {cpu:.1} ms · empreinte {print:016x} ({stable})");
            }
        }
    }
}

#[cfg(test)]
mod word_tests {
    use super::*;

    #[test]
    fn whole_word_search() {
        let ctx = egui::Context::default();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let settings = Settings::default();
        let job = grep(&ctx, root, "word_tests", true, true, Some(&root.join("src/search.rs")), &settings, &[]);
        while !job.shared.lock().unwrap().done {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let s = job.shared.lock().unwrap();
        // « mod word_tests » seulement : pas « word_tests_x » ni d'autres fichiers.
        assert!(!s.items.is_empty() && s.items.iter().all(|h| h.path.ends_with("search.rs")));
    }
}

