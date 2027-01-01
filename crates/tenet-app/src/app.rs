//! La fenêtre : menus, explorateur, onglets (fichiers et résultats de recherche), barre de
//! recherche, panneau des problèmes, barre d'état, et les sélecteurs (fichiers, symboles,
//! méthodes, projets, commandes).

use crate::i18n::{t, tr};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tenet_core::history::Kind;
use tenet_core::index::SymbolKind;
use tenet_core::outline::ItemKind;
use tenet_core::{Document, Language, Selection};
use crate::findui;
use egui::{Align, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Modifiers, Panel, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};

use crate::commands::{self, Cmd};
use crate::diffview::DiffTab;
use crate::editor::{Diagnostic, EditorView, Metrics, Severity, ViewOptions};
use crate::icons::{self, Icon};
use crate::lint::{Linter, Trigger};
use crate::project::Indexer;
use crate::search::{self, Hit, Job};
use crate::settings::{Settings, State};
use crate::theme;
use crate::widgets::{self, Tone};

mod hier;
mod nav;
mod quick;
mod places;
mod codegen;
mod refactor;
mod refactor_more;
mod todo;
mod aifix;
mod triage;
mod agentui;
mod sidetabs;
mod aidoc;
mod keymapbar;
mod settingskeys;
mod settingsform;
mod inspectlevel;
mod gitadv;
mod gotoany;
mod multi;
mod peek;
mod split;
mod tablemode;
#[cfg(test)]
mod bench;
#[cfg(test)]
mod debugtest;
#[cfg(test)]
mod focustest;
#[cfg(test)]
mod hovertest;

/// Délai sans frappe avant d'afficher une erreur sur la ligne qu'on écrit.
const TYPING_GRACE: Duration = Duration::from_millis(1000);

struct EditorTab {
    doc: Document,
    view: EditorView,
    /// Erreurs de syntaxe (Tree-sitter) de la version indiquée.
    syntax: (u64, Vec<Diagnostic>),
    /// Heure de la dernière modification vue : les erreurs de la ligne du curseur attendent une
    /// pause dans la frappe (`TYPING_GRACE`) avant de s'afficher.
    edited_at: Option<Instant>,
    /// Version vue à la dernière image, et analyse rapide (ruff) à lancer à cette échéance.
    seen_version: u64,
    lint_due: Option<Instant>,
    /// Signatures du fichier (pour l'aide aux paramètres), par version.
    sigs: (u64, std::sync::Arc<Vec<tenet_core::signature::Signature>>),
    /// Heure du dernier calcul de `sigs` (les indications le limitent pendant la frappe).
    sigs_at: Instant,
    /// Gros fichier : les signatures en cours de calcul sur un autre fil, pour cette version.
    sigs_job: Option<(u64, SigsSlot)>,
    /// (version, curseur) de la dernière recherche d'appel.
    param_key: (u64, usize),
    /// Cette recherche s'est faite avec les signatures d'une version précédente (gros fichier,
    /// voir `update_param_popup`) : refaite à l'arrivée des nouvelles.
    param_stale: bool,
    /// IA : dernière version vue, demande programmée (échéance, version, curseur), demande
    /// en cours (numéro, curseur, version).
    ai_seen: u64,
    ai_due: Option<(Instant, u64, usize)>,
    ai_req: Option<(u64, usize, u64)>,
    /// Analysé (PHPStan…) depuis son ouverture ?
    linted: bool,
    /// git blame en cours ou reçu, et version du document où les signets ont été recalés.
    blame: Option<crate::history::Blame>,
    /// Le blame affiché (le dernier reçu), la version du texte qu'il annote et l'heure de la
    /// dernière demande : il suit les modifications non enregistrées, au plus toutes les 0,4 s.
    blame_shown: (Option<Arc<Vec<String>>>, u64, Instant),
    marks_version: u64,
    /// Le fichier dans git HEAD (lu en arrière-plan ; None dedans : pas suivi), et les blocs
    /// modifiés de la version indiquée, avec le moment du dernier calcul.
    git_base: Option<GitBase>,
    git_changes: (u64, Vec<tenet_core::diff::LineChange>, Option<Instant>),
    /// Ces blocs pour un gros fichier, calculés sur un autre fil : (version, résultat).
    git_job: Option<(u64, Arc<Mutex<Option<Vec<tenet_core::diff::LineChange>>>>)>,
    /// Date et taille du fichier sur le disque à la dernière vérification (rechargement).
    disk: Option<(std::time::SystemTime, u64)>,
    /// Navigation : marques d'héritage de la gouttière, compteurs d'usages.
    nav: nav::TabNav,
    /// Commentaires `@noinspection` du texte, pour la version notée : recalculés seulement quand
    /// le texte change (chaque résultat d'analyseur les relisait).
    scopes: (u64, Option<Arc<crate::suppress::Scopes>>),
    /// Historique local : la frise en bas de l'éditeur (Ctrl-H), si elle est ouverte.
    timeline: Option<Box<crate::historyview::HistoryTab>>,
}

type GitBase = Arc<Mutex<Option<Option<Arc<Vec<String>>>>>>;

/// Le contenu d'un fichier dans git HEAD, lu dans un fil.
fn git_base(ctx: &egui::Context, path: &Path) -> GitBase {
    let slot: GitBase = Default::default();
    let (s, ctx, path) = (slot.clone(), ctx.clone(), path.to_path_buf());
    std::thread::spawn(move || {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return };
        let spec = format!("HEAD:./{}", name.to_string_lossy());
        let out = crate::platform::command("git").arg("-C").arg(dir).args(["show", &spec]).output();
        let lines = out.ok().filter(|o| o.status.success()).map(|o| Arc::new(String::from_utf8_lossy(&o.stdout).split('\n').map(str::to_string).collect::<Vec<_>>()));
        *s.lock().unwrap() = Some(lines);
        ctx.request_repaint();
    });
    slot
}

/// Les blocs de `rope` modifiés par rapport à `base` (le fichier dans HEAD), pour la gouttière.
fn git_line_changes(base: &[String], rope: &tenet_core::Rope) -> Vec<tenet_core::diff::LineChange> {
    // Les lignes empruntées au texte (une copie seulement pour celles à cheval sur deux
    // morceaux de la corde).
    let lines: Vec<std::borrow::Cow<str>> = rope
        .lines()
        .map(|l| match l.as_str() {
            Some(s) => std::borrow::Cow::Borrowed(s.trim_end_matches('\n')),
            None => std::borrow::Cow::Owned(l.to_string().trim_end_matches('\n').to_string()),
        })
        .collect();
    tenet_core::diff::line_changes(base, &lines)
}

/// Lit et analyse des fichiers en parallèle (une analyse complète par fichier : des dizaines
/// de ms pour un gros fichier PHP), structure comprise. Les fichiers illisibles sont absents
/// du résultat.
fn preload(paths: &[PathBuf]) -> HashMap<PathBuf, Document> {
    let out = Mutex::new(HashMap::new());
    preload_each(paths, &|p, d| {
        out.lock().unwrap().insert(p, d);
    });
    out.into_inner().unwrap_or_default()
}

/// [`preload`], chaque document remis à `each` dès qu'il est prêt.
fn preload_each(paths: &[PathBuf], each: &(dyn Fn(PathBuf, Document) + Sync)) {
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8).min(paths.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                while let Some(p) = paths.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    if let Ok(mut d) = Document::open(p) {
                        // La structure aussi (séparateurs, méthode du curseur…) : le premier
                        // affichage de l'onglet n'aura pas à la calculer.
                        d.outline();
                        each(p.clone(), d);
                    }
                }
            });
        }
    });
}

/// Les fichiers de la session analysés au lancement, remis un à un ; l'interface est réveillée
/// à chaque arrivée.
struct EarlyDocs {
    rx: std::sync::mpsc::Receiver<(PathBuf, Document)>,
    /// Les fichiers que le fil analyse (arrivés ou non).
    paths: HashSet<PathBuf>,
    wake: Wake,
}

/// Ce qui se prépare dès le lancement, sur d'autres fils, pendant que la fenêtre et son contexte
/// GL se créent (70 à 100 ms où le fil principal ne fait qu'attendre le pilote graphique) : les
/// fichiers de la session, lus et analysés, l'index du projet, `git status` et les serveurs de
/// langage des onglets de la session.
pub struct Early {
    docs: Option<EarlyDocs>,
    indexer: Indexer,
    git: GitSlot,
    /// Réveille l'interface quand `git status` répond (la fenêtre n'existe pas encore).
    git_wake: Wake,
    lsp: Option<std::thread::JoinHandle<crate::lsp::Lsp>>,
}

impl Early {
    pub fn start(root: &Path, open: Option<&Path>, state: &State, settings: &Settings) -> Self {
        let mut paths: Vec<PathBuf> = Vec::new();
        if let Some(sess) = state.sessions.get(root) {
            // L'onglet affiché d'abord : c'est lui que la première image attend.
            paths.extend(sess.active.iter().cloned());
            paths.extend(sess.files.iter().map(|f| f.path.clone()).filter(|p| Some(p) != sess.active.as_ref()));
        }
        paths.extend(open.map(Path::to_path_buf).filter(|o| !paths.contains(o)));
        // Tableaux et gros fichiers : ouverts par le moteur des données, jamais lus en entier.
        paths.retain(|p| crate::sheet::route(p, false).is_none() && crate::mediaview::route(p).is_none());
        // Les serveurs de langage des onglets : lancés sur un fil (créer un processus prend 1 à
        // 2 ms), ils s'initialisent pendant que la fenêtre se crée.
        let langs: Vec<Language> = paths.iter().map(|p| Language::from_path(p)).collect();
        // Seule la techno principale se précharge ; un onglet d'une autre lance son serveur
        // à la demande.
        let main = state.sessions.get(root).and_then(|s| s.main.as_deref()).and_then(crate::lsp::Family::from_key);
        let prestart: Vec<Language> = langs.iter().copied().filter(|l| main.is_some() && crate::lsp::Family::of(*l) == main).collect();
        // Les expressions de la coloration des chaînes (SQL, HTML : une vingtaine de ms à la
        // première coloration d'un fichier, sur le fil de l'interface) et les requêtes des
        // langages de la session, compilées pendant que la fenêtre se crée.
        let mut warm: Vec<Language> = Vec::new();
        for l in &langs {
            if !warm.contains(l) {
                warm.push(*l);
            }
        }
        let _ = std::thread::Builder::new().name("tenet-warm".into()).spawn(move || {
            crate::platform::background_thread();
            tenet_core::syntax::warm_strings();
            for l in warm {
                tenet_core::syntax::warm(l);
            }
        });
        let (lsp_root, overrides) = (root.to_path_buf(), settings.lsp.clone());
        let lsp = std::thread::Builder::new()
            .name("tenet-lsp-start".into())
            .spawn(move || {
                let mut lsp = crate::lsp::Lsp::new(&lsp_root, &overrides);
                lsp.set_main(main);
                lsp.prestart(prestart);
                crate::prof::startup("LSP : serveurs lancés");
                lsp
            })
            .ok();
        let docs = (!paths.is_empty()).then(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            let wake: Wake = Default::default();
            let (set, wake2) = (paths.iter().cloned().collect(), wake.clone());
            let spawned = std::thread::Builder::new().name("tenet-session".into()).spawn(move || {
                let tx = Mutex::new(tx);
                preload_each(&paths, &|p, d| {
                    let _ = tx.lock().unwrap().send((p, d));
                    if let Some(ctx) = wake2.lock().unwrap().as_ref() {
                        ctx.request_repaint();
                    }
                });
                crate::prof::startup("session : fichiers analysés");
            });
            spawned.ok().map(|_| EarlyDocs { rx, paths: set, wake })
        }).flatten();
        let indexer = Indexer::default();
        let excluded: Vec<PathBuf> = state.sessions.get(root).map(|s| s.excluded.clone()).unwrap_or_default();
        indexer.start(None, root, settings, &excluded, true);
        let git_wake: Wake = Default::default();
        let git = git_status_wake(git_wake.clone(), root);
        Self { docs, indexer, git, git_wake, lsp }
    }
}

/// Vérification SQL en cours : (fichier, version, génération du catalogue, résultat).
type SqlJob = (PathBuf, u64, u64, Arc<Mutex<Option<Vec<Diagnostic>>>>);

impl EditorTab {
    fn new(doc: Document) -> Self {
        Self { doc, view: EditorView::default(), syntax: (u64::MAX, Vec::new()), edited_at: None, seen_version: 0, lint_due: None, sigs: (u64::MAX, Default::default()), sigs_at: Instant::now(), sigs_job: None, param_key: (u64::MAX, usize::MAX), param_stale: false, ai_seen: 0, ai_due: None, ai_req: None, linted: false, blame: None, blame_shown: (None, 0, Instant::now()), marks_version: u64::MAX, git_base: None, git_changes: (u64::MAX, Vec::new(), None), git_job: None, disk: None, nav: Default::default(), scopes: (u64::MAX, None), timeline: None }
    }
}

struct SearchTab {
    query: String,
    job: Job<Hit>,
    selected: usize,
    /// Remplacer dans le projet : le texte de remplacement, puis le compte rendu.
    replace: Option<String>,
    replaced: Option<String>,
    /// La recherche complète (options, filtre de fichiers), et un titre à la place du texte.
    q: crate::search::Query,
    title: Option<String>,
    /// « Tout remplacer » demandé depuis la fenêtre : dès que la recherche est finie.
    auto_apply: bool,
    view: crate::searchview::View,
}

enum Tab {
    Editor(Box<EditorTab>),
    Search(Box<SearchTab>),
    Diff(Box<DiffTab>),
    Log(Box<crate::logview::LogTab>),
    Merge(Box<crate::mergeview::MergeTab>),
    Folder(Box<crate::folderview::FolderTab>),
    /// Un tableau, ou un fichier trop gros pour l'éditeur : lu par le moteur de la grille, sans
    /// analyse (ni coloration, ni linter, ni serveur de langage, ni index, ni historique local).
    Sheet(Box<crate::sheet::Sheet>),
    /// Une image, une archive zip ou un autre binaire : un aperçu, pas l'éditeur.
    Media(Box<crate::mediaview::MediaTab>),
    /// L'éditeur hexadécimal : les binaires, et tout fichier à la demande.
    Hex(Box<crate::hexview::HexTab>),
    /// La vue Docker : conteneurs, images, volumes, réseaux.
    Docker(Box<crate::dockerview::DockerTab>),
    /// Multibuffer : des extraits de plusieurs fichiers, modifiables en place.
    Multi(Box<crate::multibuffer::MultiTab>),
}

/// Les vues du panneau de gauche, choisies par les mini-icônes du bas.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SideView {
    Project,
    Changes,
    Structure,
    Problems,
    /// Hiérarchie des types (Ctrl-Maj-H) ou des appels (Ctrl-Alt-H).
    Hierarchy,
    /// Les TODO et FIXME du projet.
    Todo,
    /// Les fichiers du serveur distant (un déploiement connecté).
    Remote,
}

/// L'état git du projet : dépôt, et fichiers modifiés (code porcelain, chemin relatif au dépôt).
#[derive(Clone, Default)]
struct GitStatus {
    top: PathBuf,
    /// Le commit de HEAD : quand il change (commit, checkout), les marques git se recalculent.
    head: String,
    files: Vec<(String, PathBuf)>,
    error: Option<String>,
    /// Commits à pousser et à tirer par rapport à la branche amont.
    ahead: usize,
    behind: usize,
    /// Numéro de la lecture (une par `git status`) : ce qui en est tiré se garde tant qu'il ne
    /// change pas.
    read: u64,
    /// Les couleurs de l'explorateur (`git_marks_of`).
    marks: Arc<HashMap<PathBuf, Color32>>,
    /// Conflits, modifiés, non suivis, rangés en arbres (`change_groups`).
    groups: Arc<ChangeGroups>,
    /// Rebase, cherry-pick, revert ou fusion arrêté (conflit, « edit ») : le bandeau.
    op: Option<crate::gitops::OpState>,
}

/// Conflits, modifiés, non suivis : la liste et son arbre.
type ChangeGroups = [(Vec<(String, PathBuf)>, ChangeTree); 3];

/// Les fichiers modifiés classés et rangés pour la vue des modifications (sur le fil de `git
/// status` : des milliers de fichiers coûtaient des ms à chaque relecture).
fn change_groups(files: &[(String, PathBuf)]) -> ChangeGroups {
    let (conflicted, rest): (Vec<_>, Vec<_>) = files.iter().cloned().partition(|(c, _)| is_conflict(c));
    let (tracked, untracked): (Vec<_>, Vec<_>) = rest.into_iter().partition(|(c, _)| c.trim() != "??");
    let group = |files: Vec<(String, PathBuf)>| {
        let tree = ChangeTree::build(&files);
        (files, tree)
    };
    [group(conflicted), group(tracked), group(untracked)]
}

/// La plus longue ligne (en octets) des 4 premiers Mo, pour le journal des lenteurs : écrit
/// à chaque image lente, il ne doit pas la ralentir encore (200 000 `rope.line` y ajoutaient
/// 50 ms sur un gros fichier).
fn longest_line(rope: &tenet_core::Rope) -> usize {
    let (mut longest, mut cur, mut seen) = (0, 0, 0);
    for chunk in rope.chunks() {
        for part in chunk.as_bytes().split_inclusive(|&b| b == b'\n') {
            cur += part.len();
            if part.ends_with(b"\n") {
                longest = longest.max(cur - 1);
                cur = 0;
            }
        }
        seen += chunk.len();
        if seen > 4 << 20 {
            break;
        }
    }
    longest.max(cur)
}

/// Les couleurs de l'explorateur pour ces fichiers modifiés : le fichier, et ses dossiers
/// parents jusqu'au projet `root` (exclu) en « modifié ».
fn git_marks_of(top: &Path, files: &[(String, PathBuf)], root: &Path) -> HashMap<PathBuf, Color32> {
    let mut marks = HashMap::new();
    for (code, rel) in files {
        let c = code.trim();
        let color = if c == "??" {
            theme::GIT_UNTRACKED
        } else if c.contains('U') {
            theme::DANGER
        } else if c.contains('A') {
            theme::GIT_ADDED
        } else if c.contains('D') {
            continue;
        } else {
            theme::GIT_MODIFIED
        };
        let abs = top.join(rel);
        // Les dossiers parents (jusqu'au projet) : modifiés. Un fichier non suivi ne colore
        // que lui-même (sinon des dossiers restaient bleus après avoir tout validé).
        let mut dir = if c == "??" { None } else { abs.parent() };
        while let Some(d) = dir {
            if !d.starts_with(root) || marks.contains_key(d) {
                break;
            }
            marks.insert(d.to_path_buf(), theme::GIT_MODIFIED);
            dir = d.parent();
        }
        marks.insert(abs, color);
    }
    marks.remove(root);
    marks
}

/// L'état git affiché par la vue des modifications, copié une fois par lecture (pas à chaque
/// image).
struct ChangesModel {
    status: GitStatus,
}

type GitSlot = Arc<Mutex<Option<GitStatus>>>;

fn git_toplevel(root: &Path) -> Option<PathBuf> {
    let o = crate::platform::command("git").arg("-C").arg(root).args(["rev-parse", "--show-toplevel"]).output().ok()?;
    o.status.success().then(|| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
}

/// L'interface à réveiller quand un travail d'arrière-plan finit ; vide tant que la fenêtre
/// n'existe pas (travail lancé dès le démarrage, voir `Early`).
type Wake = crate::lsp::Wake;

/// `git status` dans un fil ; l'interface se redessine quand il a fini.
/// Relit l'état git. `prev` (l'état connu) reste visible jusqu'au nouveau : sans lui, la vue des
/// modifications disparaissait quelques images à chaque relecture (toutes les 5 s), et egui
/// retirait le focus au champ du message de commit.
fn git_status(ctx: &egui::Context, root: &Path, prev: &GitSlot) -> GitSlot {
    let known = prev.lock().unwrap().clone();
    git_status_from(Arc::new(Mutex::new(Some(ctx.clone()))), root, known)
}

/// Un seul processus git : `status --porcelain=v2 --branch` donne aussi HEAD, l'avance et le
/// retard sur la branche amont. La racine du dépôt est cherchée sans git (dossier `.git`).
fn git_status_wake(wake: Wake, root: &Path) -> GitSlot {
    git_status_from(wake, root, None)
}

fn git_status_from(wake: Wake, root: &Path, known: Option<GitStatus>) -> GitSlot {
    let slot: GitSlot = Arc::new(Mutex::new(known));
    let (s, root) = (slot.clone(), root.to_path_buf());
    std::thread::spawn(move || {
        let status = match crate::git::find_top(&root).or_else(|| git_toplevel(&root)) {
            None => GitStatus { error: Some(t("Pas un dépôt git").into()), ..Default::default() },
            Some(top) => {
                let out = crate::platform::command("git").arg("-C").arg(&top).args(["status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"]).output();
                match out {
                    Ok(o) if o.status.success() => {
                        let st = crate::git::parse_status_v2(&String::from_utf8_lossy(&o.stdout));
                        let op = crate::gitops::op_state(&top);
                        GitStatus { top, head: st.head, files: st.files, error: None, ahead: st.ahead, behind: st.behind, read: 0, marks: Default::default(), groups: Default::default(), op }
                    }
                    Ok(o) => GitStatus { top, error: Some(String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or(t("git a échoué")).to_string()), ..Default::default() },
                    Err(e) => GitStatus { top, error: Some(tr!("git introuvable : {}", e)), ..Default::default() },
                }
            }
        };
        crate::prof::startup("git status : reçu");
        static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let marks = Arc::new(git_marks_of(&status.top, &status.files, &root));
        let groups = Arc::new(change_groups(&status.files));
        let status = GitStatus { read: GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed), marks, groups, ..status };
        *s.lock().unwrap() = Some(status);
        let ctx = wake.lock().unwrap().clone();
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    });
    slot
}

/// Les fichiers modifiés rangés par dossier, pour la vue « Modifications ».
#[derive(Default)]
struct ChangeTree {
    dirs: BTreeMap<String, ChangeTree>,
    files: Vec<(String, PathBuf)>,
}

impl ChangeTree {
    fn build(files: &[(String, PathBuf)]) -> Self {
        let mut root = ChangeTree::default();
        for (code, rel) in files {
            let mut node = &mut root;
            if let Some(parent) = rel.parent() {
                for c in parent.components() {
                    node = node.dirs.entry(c.as_os_str().to_string_lossy().into_owned()).or_default();
                }
            }
            node.files.push((code.clone(), rel.clone()));
        }
        root
    }

    fn all(&self) -> Vec<(String, PathBuf)> {
        let mut v = self.files.clone();
        for d in self.dirs.values() {
            v.extend(d.all());
        }
        v
    }

    #[allow(clippy::too_many_arguments)]
    fn show(&self, app: &App, ctx: &egui::Context, ui: &mut Ui, top: &Path, at: PathBuf, depth: usize, active: Option<&Path>, ev: &mut ChangeEvents) {
        let indent = |d: usize| d as f32 * 14.0 + 20.0;
        for (name, sub) in &self.dirs {
            // Dossiers à un seul sous-dossier et sans fichier : fusionnés (« src/app/ui »).
            let (mut label, mut node, mut path) = (name.clone(), sub, at.join(name));
            while node.files.is_empty() && node.dirs.len() == 1 {
                let (n, s) = node.dirs.iter().next().unwrap();
                label = format!("{label}/{n}");
                path = path.join(n);
                node = s;
            }
            let closed = app.changes_collapsed.contains(&path);
            if skip_row(ui) {
                if !closed {
                    node.show(app, ctx, ui, top, path, depth + 1, active, ev);
                }
                continue;
            }
            let files = node.all();
            let all_untracked = files.iter().all(|(c, _)| c.trim() == "??");
            let state = check_state(app, &files);
            let resp = App::side_row(ctx, ui, indent(depth), Some(if closed { Icon::IjFolder } else { Icon::IjFolderOpen }), &label, &files.len().to_string(), None, false);
            let abs_files: Vec<PathBuf> = files.iter().map(|(_, r)| top.join(r)).collect();
            if check_box(ui, &resp, depth as f32 * 14.0, state) {
                ev.check.push((files, state != Some(true)));
            } else if resp.clicked() && SelectHow::of(ui) != SelectHow::Only {
                // Ctrl-clic ou Maj-clic sur un dossier : tous ses fichiers rejoignent la sélection.
                ev.select = Some((abs_files.clone(), SelectHow::Toggle));
            } else if resp.clicked() {
                ev.toggle = Some(path.clone());
            }
            let abs = top.join(&path);
            resp.context_menu(|ui| {
                widgets::width(ui, 320.0);
                upload_item(app, ui, abs_files.clone(), ev);
                if let Some(c) = copy_path_items(ui, &abs, &app.root) {
                    ev.copied = Some(c);
                }
                if !abs_files.is_empty() && widgets::Item::new(t("Sélectionner ses fichiers")).icon(Some(Icon::Check)).show(ui).clicked() {
                    ev.select = Some((abs_files.clone(), SelectHow::Only));
                    ui.close();
                }
                // Un dossier fait seulement de fichiers non suivis : on peut l'ignorer d'un coup.
                if all_untracked && widgets::Item::new(t("Ajouter au .gitignore")).icon(Some(Icon::EyeOff)).show(ui).clicked() {
                    ev.ignore = Some((abs.clone(), true));
                    ui.close();
                }
            });
            if !closed {
                node.show(app, ctx, ui, top, path, depth + 1, active, ev);
            }
        }
        for (code, rel) in &self.files {
            let path = top.join(rel);
            ev.order.push(path.clone());
            if skip_row(ui) {
                continue;
            }
            let name = rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (label, color) = git_code(code);
            let selected = app.changes_sel.contains(&path);
            let resp = App::side_row(ctx, ui, indent(depth), Some(icons::file_icon(&name)), &name, "", Some((label, color)), active == Some(path.as_path()) || selected);
            let on = app.commit_checked(code, rel);
            // Des blocs écartés : le fichier n'est validé qu'en partie.
            let partial = on && app.commit_hunks.get(rel).is_some_and(|x| !x.is_empty());
            if check_box(ui, &resp, depth as f32 * 14.0, if partial { None } else { Some(on) }) {
                ev.check.push((vec![(code.clone(), rel.clone())], !on || partial));
            } else if resp.clicked() && SelectHow::of(ui) != SelectHow::Only {
                // Ctrl-clic : ajoute ou retire ; Maj-clic : la plage depuis le dernier choisi.
                ev.select = Some((vec![path.clone()], SelectHow::of(ui)));
            } else if resp.double_clicked() {
                // Double-clic : le diff (ou la fusion d'un conflit) ; un clic ne fait que choisir.
                if is_conflict(code) {
                    ev.merge = Some(path.clone());
                } else {
                    ev.diff = Some(path.clone());
                }
            } else if resp.clicked() {
                ev.select = Some((vec![path.clone()], SelectHow::Only));
            }
            let untracked = code.trim() == "??";
            // Clic droit hors de la sélection : ce fichier seul est choisi.
            if resp.secondary_clicked() && !selected {
                ev.select = Some((vec![path.clone()], SelectHow::Only));
            }
            let targets = if selected && app.changes_sel.len() > 1 { app.changes_sel.clone() } else { vec![path.clone()] };
            resp.on_hover_text(format!("{}\n{}", rel.display(), git_code_text(code))).context_menu(|ui| {
                widgets::width(ui, 340.0);
                let item = |ui: &mut Ui, label: &str, icon: Icon| {
                    let c = widgets::Item::new(label).icon(Some(icon)).show(ui).clicked();
                    if c {
                        ui.close();
                    }
                    c
                };
                if !untracked && item(ui, t("Comparer avec HEAD"), Icon::Compare) {
                    ev.diff = Some(path.clone());
                }
                if item(ui, t("Ouvrir"), Icon::File) {
                    ev.open = Some(path.clone());
                }
                widgets::sep(ui);
                if !is_conflict(code) {
                    if !untracked && item(ui, t("Choisir les blocs à valider…"), Icon::Check) {
                        ev.hunks = Some(rel.clone());
                    }
                    if item(ui, t("Mettre de côté (shelve)…"), Icon::Stash) {
                        ev.shelve = Some(rel.clone());
                    }
                }
                if untracked && item(ui, t("Ajouter au .gitignore"), Icon::EyeOff) {
                    ev.ignore = Some((path.clone(), false));
                }
                upload_item(app, ui, targets.clone(), ev);
                if !is_conflict(code) || untracked {
                    widgets::sep(ui);
                }
                if let Some(c) = copy_path_items(ui, &path, &app.root) {
                    ev.copied = Some(c);
                }
                if !untracked {
                    widgets::sep(ui);
                    if item(ui, t("Annuler les modifications (revenir à HEAD)"), Icon::Undo) {
                        ev.rollback = Some(vec![rel.clone()]);
                    }
                }
            });
        }
    }
}

/// La prochaine rangée (`App::side_row`) est hors de la vue : sa place seulement, rien de
/// calculé ni dessiné. Des milliers de fichiers modifiés ne coûtent ainsi presque rien.
/// L'action d'Alt-Entrée qui montre le chemin d'un problème en multibuffer.
const SHOW_TRACE: &str = "Montrer le chemin du problème";

fn skip_row(ui: &mut Ui) -> bool {
    const H: f32 = 26.0;
    if ui.is_rect_visible(Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), H))) {
        return false;
    }
    ui.add_space(H + ui.spacing().item_spacing.y);
    true
}

/// Une action du sous-menu « Git » de l'explorateur.
#[derive(Clone, Copy)]
enum GitOp {
    Add,
    Diff,
    History,
    Blame,
    Rollback,
    Untrack,
    Ignore,
}

/// Ce que l'utilisateur a fait dans la vue « Modifications » pendant cette image.
#[derive(Default)]
struct ChangeEvents {
    diff: Option<PathBuf>,
    open: Option<PathBuf>,
    toggle: Option<PathBuf>,
    /// Fichiers à cocher (vrai) ou décocher.
    check: Vec<(Vec<(String, PathBuf)>, bool)>,
    rollback: Option<Vec<PathBuf>>,
    merge: Option<PathBuf>,
    /// À ajouter au .gitignore : chemin et « c'est un dossier ».
    ignore: Option<(PathBuf, bool)>,
    /// Choisir les blocs à valider de ce fichier (relatif au dépôt).
    hunks: Option<PathBuf>,
    /// Mettre de côté, ce fichier coché d'avance.
    shelve: Option<PathBuf>,
    /// Les fichiers dans l'ordre de l'affichage (chemins absolus), pour la sélection par plage.
    order: Vec<PathBuf>,
    /// Un clic sur des fichiers : remplacer la sélection, l'y ajouter ou l'en retirer (Ctrl),
    /// ou prendre la plage depuis l'ancre (Maj).
    select: Option<(Vec<PathBuf>, SelectHow)>,
    /// Fichiers à envoyer sur le serveur (chemins absolus).
    upload: Option<Vec<PathBuf>>,
    /// Chemin copié depuis un menu (pour le message).
    copied: Option<String>,
}

/// Comment un clic modifie la sélection de la vue « Modifications ».
#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectHow {
    Only,
    Toggle,
    Range,
}

impl SelectHow {
    fn of(ui: &Ui) -> Self {
        let m = ui.input(|i| i.modifiers);
        if m.shift {
            Self::Range
        } else if m.command {
            Self::Toggle
        } else {
            Self::Only
        }
    }
}

/// L'entrée « envoyer sur le serveur » d'un menu de la vue « Modifications » : `files` (absolus,
/// les supprimés écartés), si le projet a un déploiement.
/// « Copier le chemin » (complet) et « Copier le chemin relatif » (depuis la racine du projet)
/// d'un menu contextuel : le texte copié, pour le message.
fn copy_path_items(ui: &mut Ui, path: &Path, root: &Path) -> Option<String> {
    let mut out = None;
    if widgets::Item::new(t("Copier le chemin")).icon(Some(Icon::Copy)).show(ui).clicked() {
        out = Some(path.display().to_string());
    }
    if let Ok(rel) = path.strip_prefix(root)
        && !rel.as_os_str().is_empty()
        && widgets::Item::new(t("Copier le chemin relatif")).icon(Some(Icon::Copy)).show(ui).clicked()
    {
        out = Some(rel.display().to_string());
    }
    if let Some(s) = &out {
        ui.ctx().copy_text(s.clone());
        ui.close();
    }
    out
}

fn upload_item(app: &App, ui: &mut Ui, files: Vec<PathBuf>, ev: &mut ChangeEvents) {
    if app.deploys.of_project(&app.root).is_empty() {
        return;
    }
    let files: Vec<PathBuf> = files.into_iter().filter(|p| p.is_file()).collect();
    if files.is_empty() {
        return;
    }
    let label = if files.len() == 1 { t("Envoyer sur le serveur").to_string() } else { tr!("Envoyer {} fichiers sur le serveur", files.len()) };
    let keys = if files.len() == 1 { String::new() } else { "Ctrl-↑".to_string() };
    if widgets::Item::new(&label).icon(Some(Icon::Push)).keys(&keys).show(ui).clicked() {
        ev.upload = Some(files);
        ui.close();
    }
}

/// État git d'un fichier en conflit (UU, AA, DD, AU…).
fn is_conflict(code: &str) -> bool {
    let c = code.trim();
    c.contains('U') || c == "AA" || c == "DD"
}

/// Tous cochés (Some(true)), aucun (Some(false)) ou en partie (None).
fn check_state(app: &App, files: &[(String, PathBuf)]) -> Option<bool> {
    let n = files.iter().filter(|(c, r)| app.commit_checked(c, r)).count();
    if n == files.len() {
        Some(true)
    } else if n == 0 {
        Some(false)
    } else {
        None
    }
}

/// Une case à cocher au début d'une rangée ; vrai si on a cliqué dessus.
fn check_box(ui: &mut Ui, row: &egui::Response, indent: f32, state: Option<bool>) -> bool {
    let r = Rect::from_center_size(pos2(row.rect.min.x + indent + 18.0, row.rect.center().y), vec2(14.0, 14.0));
    let hit = ui.interact(r.expand(3.0), row.id.with("check"), Sense::click());
    let pt = ui.painter();
    let on = state != Some(false);
    let fill = if on { theme::ACCENT } else if hit.hovered() { theme::RAISE_2 } else { theme::FIELD };
    pt.rect(r, 3.0, fill, Stroke::new(1.0, if on { theme::ACCENT } else { theme::BORDER_STRONG }), egui::StrokeKind::Inside);
    match state {
        Some(true) => {
            let c = r.center();
            pt.add(egui::Shape::line(vec![c + vec2(-3.5, 0.0), c + vec2(-1.0, 2.5), c + vec2(3.5, -2.5)], Stroke::new(1.6, Color32::WHITE)));
        }
        None => {
            pt.hline((r.center().x - 3.5)..=(r.center().x + 3.5), r.center().y, Stroke::new(1.6, Color32::WHITE));
        }
        Some(false) => {}
    }
    hit.clicked()
}

/// Lettre et couleur d'un état git (comme IntelliJ : bleu modifié, vert ajouté, gris supprimé…).
fn git_code(code: &str) -> (&'static str, Color32) {
    let c = code.trim();
    if c == "??" {
        ("U", Color32::from_rgb(0xd0, 0x8b, 0x4f))
    } else if c.contains('U') {
        ("C", theme::DANGER)
    } else if c.contains('A') {
        ("A", theme::SUCCESS)
    } else if c.contains('D') {
        ("D", theme::FAINT)
    } else if c.contains('R') {
        ("R", Color32::from_rgb(0x6c, 0xa0, 0xf6))
    } else {
        ("M", Color32::from_rgb(0x6c, 0xa0, 0xf6))
    }
}

fn git_code_text(code: &str) -> &'static str {
    match git_code(code).0 {
        "U" => t("non suivi"),
        "C" => t("en conflit"),
        "A" => t("ajouté"),
        "D" => t("supprimé"),
        "R" => t("renommé"),
        _ => t("modifié"),
    }
}

impl Tab {
    fn title(&self) -> String {
        match self {
            Tab::Editor(e) => e.doc.path.as_deref().and_then(|p| p.file_name()).map_or(t("sans titre").into(), |n| n.to_string_lossy().into_owned()),
            Tab::Search(s) if s.replace.is_some() => tr!("Remplacer : {}", s.query),
            Tab::Search(s) => tr!("Recherche : {}", s.query),
            Tab::Diff(d) => d.title.clone(),
            Tab::Log(l) => l.title.clone(),
            Tab::Merge(m) => m.title.clone(),
            Tab::Folder(f) => f.title(),
            Tab::Sheet(s) => s.title(),
            Tab::Media(m) => m.title(),
            Tab::Hex(h) => h.title(),
            Tab::Docker(d) => d.title(),
            Tab::Multi(m) => m.title.clone(),
        }
    }
}

/// Ce que la zone d'édition demande, traité après le dessin (voir `editor_area`).
#[derive(Default)]
struct AreaOut {
    git_popup: Option<Overlay>,
    usages_wanted: Option<usize>,
    inherit_wanted: Option<(usize, bool, egui::Pos2)>,
    diag_click: Option<(usize, egui::Pos2)>,
    git_pending: Option<usize>,
}

/// Une ligne de sélecteur.
#[derive(Default, Clone)]
struct PickRow {
    /// Une image (icône de projet) à la place de l'icône.
    image: Option<PathBuf>,
    main: String,
    detail: String,
    icon: Option<(Icon, Color32)>,
    badge: Option<(&'static str, Color32)>,
    keys: &'static str,
    group: &'static str,
    right: String,
    indent: usize,
    /// Couleur de la ligne : pastille de l'icône, groupe, sélection.
    tint: Option<Color32>,
    /// Couleur du nom (état git du fichier).
    main_color: Option<Color32>,
    /// Fichier : taille et date, en deux colonnes alignées à droite.
    file_meta: Option<(String, String)>,
    /// La ligne peut être retirée de la liste (projet récent) : une croix au survol, et
    /// Maj-Suppr sur la ligne choisie. Voir [`PICK_REMOVE`].
    removable: bool,
}

/// La ligne qu'on a demandé de retirer de la liste du sélecteur (croix ou Maj-Suppr), rangée
/// dans la mémoire d'egui pour l'appelant ; lue (et effacée) par [`App::picker_removed`].
const PICK_REMOVE: &str = "picker-remove";

/// Ce qu'on fait avec un déploiement.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeployOp {
    Upload,
    Download,
    Compare,
}

enum Overlay {
    None,
    /// « Parcourir… » : un dossier de projet à choisir dans un arbre (dossiers cachés compris).
    Folders(Box<crate::folderpick::FolderPick>),
    /// Mettre à la corbeille ces fichiers et dossiers de l'explorateur ?
    DeleteFiles { paths: Vec<PathBuf> },
    /// Ctrl-D : que faire avec le serveur ? Puis U envoie, D compare, R récupère, A envoie les
    /// fichiers non commités (avec ou sans Ctrl).
    DeployMenu { selected: usize },
    /// Le projet a plusieurs déploiements : lequel ?
    DeployPick {
        op: DeployOp,
        paths: Vec<PathBuf>,
        ids: Vec<String>,
        selected: usize,
    },
    /// Ctrl-Maj-N : fichiers du projet (fd), filtrés au fil de la frappe.
    Files {
        query: String,
        job: Job<String>,
        selected: usize,
        /// Requête, fichiers déjà notés, et les 200 meilleurs (note, chemin).
        cache: (String, usize, Vec<(i64, String)>),
        /// Choisir le fichier à comparer avec le fichier actif, au lieu de l'ouvrir.
        compare: bool,
    },
    /// Ctrl-E : fichiers récents, le précédent présélectionné.
    Recent {
        query: String,
        selected: usize,
        items: Vec<PathBuf>,
    },
    /// Alt-` : branches, mises de côté et opérations git (fetch, pull, push).
    Git {
        query: String,
        selected: usize,
        refs: crate::git::RefsSlot,
        /// Choisir la branche sur laquelle rebaser la branche courante.
        rebase: bool,
    },
    /// Clic sur une marque git de la gouttière : avant / après, et annuler le bloc.
    GitHunk(Box<crate::hunkview::Hunk>),
    /// Rebase interactif : le plan à composer.
    Rebase(Box<crate::rebaseview::RebaseDialog>),
    /// Fichiers et blocs à cocher : mettre de côté, ou choisir les blocs à valider.
    HunkPick(Box<crate::shelfview::PickDialog>),
    /// Les mises de côté (shelf de Tenet, stash de git).
    Shelf(Box<crate::shelfview::ShelfList>),
    /// Alt-Entrée : actions contextuelles, en liste sous le curseur.
    Intentions {
        items: Vec<tenet_core::intentions::Intention>,
        version: u64,
        selected: usize,
        at: egui::Pos2,
        /// Gravités à choisir pour l'inspection sous le curseur (tous les projets, ce projet).
        levels: Option<inspectlevel::LevelBox>,
        /// Problème de la ligne (ligne, message) : « Corriger avec l'IA ».
        ai: Option<(usize, String)>,
    },
    /// Correction proposée par l'IA : avant / après, à appliquer ou rejeter.
    AiFix(Box<aifix::AiFix>),
    /// Alt-M : manipulation de texte, opérations filtrées au fil de la frappe.
    Strings {
        query: String,
        selected: usize,
    },
    /// Ctrl-N : symboles du projet. `cache` : la requête classée, les 200 meilleurs (rangs dans
    /// `ProjectIndex::symbols`), tous ceux qui y répondent (avant les dossiers exclus) et la
    /// version de l'index (son adresse) dont ces rangs viennent, et combien y répondent hors des
    /// dossiers exclus (le compte montré au pied).
    Symbols {
        query: String,
        selected: usize,
        cache: (String, Vec<usize>, Vec<u32>, usize, usize),
    },
    /// Ctrl-G : méthodes et fonctions du fichier.
    Members {
        query: String,
        selected: usize,
        items: Vec<(ItemKind, String, usize, usize)>,
        /// La requête filtrée et les rangs retenus : refiltrés seulement quand elle change.
        shown: (String, Vec<usize>),
    },
    /// Ctrl-Maj-F / Ctrl-Maj-R : texte à chercher (et à remplacer) dans le projet.
    /// Rechercher / remplacer dans les fichiers.
    FindFiles(Box<crate::findfiles::FindFiles>),
    /// Maj-F6 : renommer un symbole (une variable : dans sa fonction ; sinon dans le projet,
    /// avec un aperçu avant de remplacer).
    Rename {
        old: String,
        new: String,
        local: Option<(usize, usize)>,
    },
    /// Ctrl-Maj-G : aller à la ligne.
    GotoLine {
        query: String,
    },
    /// Ctrl-P : commandes.
    /// Maj-F1 : le guide interactif, une fonction cherchée en langage courant.
    Guide {
        query: String,
        selected: usize,
        guides: Vec<crate::guide::Guide>,
    },
    Palette {
        query: String,
        selected: usize,
        /// « Aller à » (`fichier@symbole`, `:120`, `#mot`) : fichiers, aperçu, retour.
        goto: Box<gotoany::State>,
    },
    /// Ctrl-Maj-O : projets récents et dépôts git de ~/Work.
    Projects {
        query: String,
        job: Job<String>,
        selected: usize,
        /// Ouvert depuis la barre du haut : déroulé sous le bouton, comme un menu.
        anchor: Option<egui::Pos2>,
    },
    /// La base qui valide les requêtes SQL : (connexion, nom, base).
    SqlDb {
        items: Vec<(String, String, String)>,
        selected: usize,
    },
    /// Refactorisations : nom, choix de l'expression, signature, déplacement de classe.
    Refactor(Box<refactor::Dialog>),
    /// Emplacements récents (Ctrl-Maj-E) ; une deuxième fois : modifications seulement.
    RecentLocs {
        query: String,
        selected: usize,
        edited_only: bool,
        items: Vec<places::LocView>,
    },
    /// Cibles de navigation (implémentations, méthodes parentes…), en liste sous le clic.
    Targets {
        title: String,
        items: Vec<nav::Target>,
        selected: usize,
        at: egui::Pos2,
        /// L'image où elle s'est ouverte.
        since: u64,
    },
    /// Générer, entourer, modèles, imports.
    Codegen(Box<codegen::Dialog>),
    /// Un fichier extrait d'une archive vient d'être enregistré : le remettre dedans ?
    ZipPut(ZipLink),
    /// Choisir l'icône du projet : automatique, une image trouvée, parcourir, aucune.
    ProjectIcon {
        query: String,
        selected: usize,
        items: Vec<PathBuf>,
    },
    /// Les scripts du projet (package.json, composer.json, Makefile).
    Scripts {
        query: String,
        selected: usize,
        items: Vec<crate::scripts::Script>,
    },
    /// Plusieurs déclarations : choisir.
    Choose {
        title: String,
        items: Vec<(String, String, PathBuf, usize)>,
        selected: usize,
    },
}

#[derive(Default)]
struct FindBar {
    open: bool,
    query: String,
    replace: String,
    show_replace: bool,
    case: bool,
    word: bool,
    regex: bool,
    focus: bool,
    error: Option<String>,
    /// Aide des expressions régulières ouverte : pour le remplacement ?, et où.
    help: Option<(bool, egui::Pos2)>,
    /// Un des champs avait le focus à l'image précédente.
    focused: bool,
    /// (version du document, clé de recherche, occurrences)
    cache: Option<(u64, String, Arc<Vec<Range<usize>>>)>,
}

impl FindBar {
    fn key(&self) -> String {
        format!("{}\u{0}{}{}{}{}", self.query, self.case, self.word, self.regex, self.open)
    }

    fn regex(&self) -> Result<regex::Regex, String> {
        let mut pat = if self.regex { self.query.clone() } else { regex::escape(&self.query) };
        if self.word {
            pat = format!(r"\b(?:{pat})\b");
        }
        regex::RegexBuilder::new(&pat).case_insensitive(!self.case).multi_line(true).build().map_err(|e| e.to_string().lines().last().unwrap_or("").to_string())
    }
}

/// Un onglet à comparer avec son fichier (fil de `sync_disk`).
struct DiskTab {
    path: PathBuf,
    version: u64,
    known: Option<(std::time::SystemTime, u64)>,
    dirty: bool,
    rope: tenet_core::Rope,
    language: Language,
}

/// Un fichier ouvert dont la date ou la taille a changé, et ce qu'il faut en faire.
struct DiskFound {
    path: PathBuf,
    version: u64,
    stamp: (std::time::SystemTime, u64),
    change: DiskChange,
}

enum DiskChange {
    /// Retenir la date seulement (première vue, illisible, trop gros, même texte).
    Stamp,
    /// Modifié ici, mais le disque a le même texte : enregistré.
    Saved,
    /// Modifié ici et sur le disque : on garde le nôtre (et on le dit).
    Conflict,
    /// Le changement à appliquer, et le nouveau texte (historique local).
    Reload((std::ops::Range<usize>, String), String),
    /// Un changement énorme (fichier réécrit, remplacé par du binaire…) : le document entier,
    /// relu et analysé sur le fil, prend la place de l'ancien.
    Replace(Box<Document>, String),
}

/// Au-delà (caractères ôtés ou insérés), un fichier changé sur le disque est relu en entier
/// sur le fil plutôt que modifié et réanalysé sur place.
const RELOAD_IN_PLACE: usize = 256 << 10;

/// Sur le fil : la date et la taille du fichier, et s'il a changé, ce qui change.
fn check_disk(t: DiskTab) -> Option<DiskFound> {
    let meta = std::fs::metadata(&t.path).ok().filter(|m| m.is_file())?;
    let stamp = (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len());
    let found = |change| Some(DiskFound { path: t.path.clone(), version: t.version, stamp, change });
    match t.known {
        None => return found(DiskChange::Stamp),
        Some(s) if s == stamp => return None,
        _ => {}
    }
    if meta.len() > 32 << 20 {
        return found(DiskChange::Stamp);
    }
    let Ok(bytes) = std::fs::read(&t.path) else { return found(DiskChange::Stamp) };
    // Décodé comme à l'ouverture (UTF-16, Windows-1252…), pour comparer et relire sans rien perdre.
    let (text, encoding) = tenet_core::encoding::decode(&bytes);
    if t.dirty {
        return found(if t.rope == text.as_ref() { DiskChange::Saved } else { DiskChange::Conflict });
    }
    match tenet_core::document::reload_edit(&t.rope, &text) {
        Some(edit) if edit.0.len() > RELOAD_IN_PLACE || edit.1.len() > RELOAD_IN_PLACE => {
            let mut doc = Document::new(&text, t.language);
            doc.encoding = encoding;
            found(DiskChange::Replace(Box::new(doc), text.into_owned()))
        }
        Some(edit) => found(DiskChange::Reload(edit, text.into_owned())),
        None => found(DiskChange::Saved),
    }
}

/// Une valeur dont chaque accès en écriture est compté : qui la lit peut garder un résultat
/// tant que le compte n'a pas bougé (les lectures, par `Deref`, ne comptent pas).
#[derive(Default)]
pub(crate) struct Watched<T> {
    value: T,
    generation: u64,
}

impl<T> Watched<T> {
    /// Le nombre d'accès en écriture depuis la création.
    fn generation(&self) -> u64 {
        self.generation
    }
}

impl<T> std::ops::Deref for Watched<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> std::ops::DerefMut for Watched<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.generation += 1;
        &mut self.value
    }
}

/// Ce dont dépendent les diagnostics de l'onglet actif (voir `App::active_diagnostics`).
struct ActiveDiagsKey {
    tab: usize,
    path: Option<PathBuf>,
    /// Les erreurs de syntaxe : version du texte analysé, adresse et longueur de la liste ;
    /// aucune, la même clé quelle que soit la version (la frappe d'un texte sans erreur garde
    /// la liste).
    syntax: (u64, usize, usize),
    tools: u64,
    triage: u64,
    /// Gardées (comparées par adresse : tant qu'elles vivent, d'autres règles ne peuvent pas
    /// prendre leur place en mémoire).
    rules: Arc<crate::diagfilter::Rules>,
    /// Pendant la frappe : la ligne du curseur (ses diagnostics attendent une pause).
    typing: Option<usize>,
}

impl ActiveDiagsKey {
    /// La même clé, le chemin mis à part (comparé sans être copié).
    fn same(&self, o: &Self) -> bool {
        self.tab == o.tab && self.syntax == o.syntax && self.tools == o.tools && self.triage == o.triage && Arc::ptr_eq(&self.rules, &o.rules) && self.typing == o.typing
    }
}

/// Les commentaires `@noinspection` des fichiers non ouverts, lus sur un fil à part : Mago
/// résident (ou un autre analyseur) envoie les résultats de centaines de fichiers au lancement ;
/// chacun était relu sur le disque par l'interface pour filtrer ses diagnostics.
#[derive(Default)]
struct ScopeReader {
    tx: Option<std::sync::mpsc::Sender<(PathBuf, Option<crate::inspect::DiskScopes>)>>,
    rx: Option<std::sync::mpsc::Receiver<Vec<(PathBuf, Option<crate::inspect::DiskScopes>)>>>,
    /// Demandés, pas encore lus : leurs diagnostics attendent.
    pending: HashSet<PathBuf>,
}

impl ScopeReader {
    /// Demande la lecture de `path` (une fois tant qu'elle n'est pas rendue). `known` : ce
    /// qu'on en sait, rendu tel quel si le fichier n'a pas changé.
    fn request(&mut self, ctx: Option<&egui::Context>, path: &Path, known: Option<crate::inspect::DiskScopes>) {
        if !self.pending.insert(path.to_path_buf()) {
            return;
        }
        if self.tx.is_none() {
            let (tx, rx) = std::sync::mpsc::channel::<(PathBuf, Option<crate::inspect::DiskScopes>)>();
            let (out, back) = std::sync::mpsc::channel();
            let ctx = ctx.cloned();
            let spawned = std::thread::Builder::new().name("tenet-noinspection".into()).spawn(move || {
                // Par lots : tout ce qui est arrivé pendant la lecture précédente, une seule
                // image demandée par lot.
                while let Ok(first) = rx.recv() {
                    let batch: Vec<(PathBuf, Option<crate::inspect::DiskScopes>)> = std::iter::once(first).chain(rx.try_iter()).map(|(p, known)| {
                        let same = known.filter(|k| std::fs::metadata(&p).is_ok_and(|m| (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len()) == k.0));
                        let read = same.or_else(|| crate::inspect::disk_scopes_of(&p));
                        (p, read)
                    }).collect();
                    if out.send(batch).is_err() {
                        break;
                    }
                    if let Some(c) = &ctx {
                        c.request_repaint();
                    }
                }
            });
            if spawned.is_err() {
                self.pending.remove(path);
                return;
            }
            self.tx = Some(tx);
            self.rx = Some(back);
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send((path.to_path_buf(), known));
        }
    }

    /// Les lectures finies.
    fn take(&mut self) -> Vec<(PathBuf, Option<crate::inspect::DiskScopes>)> {
        let done: Vec<_> = self.rx.as_ref().map(|rx| rx.try_iter().flatten().collect()).unwrap_or_default();
        for (p, _) in &done {
            self.pending.remove(p);
        }
        done
    }
}

#[derive(Default)]
struct Tree {
    expanded: Watched<HashSet<PathBuf>>,
    /// Partagés : l'explorateur les parcourt à chaque image sans les copier.
    children: Watched<HashMap<PathBuf, Arc<Vec<(PathBuf, bool)>>>>,
    /// Dossiers que l'explorateur peut encore lire pendant cette image : « Relire les
    /// dossiers » avec des dizaines de dossiers dépliés se fait sur quelques images.
    reads_left: usize,
    /// Dossiers en cours de lecture sur un autre fil.
    reading: HashMap<PathBuf, std::sync::mpsc::Receiver<Vec<(PathBuf, bool)>>>,
    /// Un dossier lent a déjà fait attendre cette image : les suivants ne l'attendent plus.
    waited: bool,
    /// Le nombre de lignes montrées sous chaque dossier déplié (voir `rows_below`), et l'état
    /// pour lequel il vaut (dossiers dépliés, entrées lues, dossiers exclus cachés).
    rows_below: ((u64, u64, u64, bool), HashMap<PathBuf, Option<usize>>),
}

impl Tree {
    /// Les entrées de `dir`, lues si le budget de l'image le permet ; sinon None (à l'image
    /// suivante). La lecture se fait sur un autre fil : un dossier distant répond en secondes.
    fn children_soon(&mut self, ctx: &egui::Context, dir: &Path) -> Option<Arc<Vec<(PathBuf, bool)>>> {
        if let Some(c) = self.children.get(dir) {
            return Some(c.clone());
        }
        if !self.reading.contains_key(dir) {
            if self.reads_left == 0 {
                return None;
            }
            self.reads_left -= 1;
            let d = dir.to_path_buf();
            self.reading.insert(dir.to_path_buf(), crate::offdisk::read(Some(ctx), move || Self::read(&d), |_| true));
        }
        let rx = self.reading.get(dir)?;
        let list = if self.waited { rx.try_recv().ok() } else { crate::offdisk::wait(rx) };
        let Some(list) = list else {
            self.waited = true;
            return None;
        };
        self.reading.remove(dir);
        let list = Arc::new(list);
        self.children.insert(dir.to_path_buf(), list.clone());
        Some(list)
    }

    fn read(dir: &Path) -> Vec<(PathBuf, bool)> {
        let mut list: Vec<(PathBuf, bool)> = std::fs::read_dir(dir).map(|rd| rd.filter_map(Result::ok).map(|e| (e.path(), e.file_type().is_ok_and(|t| t.is_dir()))).collect()).unwrap_or_default();
        list.retain(|(p, _)| p.file_name().is_some_and(|n| n != ".git"));
        list.sort_by_cached_key(|(p, dir)| (!*dir, p.file_name().map(|n| n.to_string_lossy().to_lowercase())));
        list
    }

    fn children(&mut self, dir: &Path) -> Arc<Vec<(PathBuf, bool)>> {
        self.children.entry(dir.to_path_buf()).or_insert_with(|| Arc::new(Self::read(dir))).clone()
    }

    /// À relire (une lecture en cours a pu commencer avant le changement).
    fn forget(&mut self, dir: &Path) {
        self.reading.remove(dir);
        self.children.remove(dir);
    }

    fn forget_all(&mut self) {
        self.reading.clear();
        self.children.clear();
    }

    /// Le nombre de lignes que l'explorateur montre sous `dir` déplié (à la profondeur
    /// `depth`) : ses entrées et, dessous, celles de ses dossiers dépliés, sans les dossiers
    /// `hidden`. None si un dossier n'est pas encore lu. Gardé tant que `state` (générations
    /// des dossiers dépliés, des entrées lues, des exclusions) ne change pas : un dossier
    /// déplié tout entier hors de la vue est sauté d'un bloc, sans parcourir ses lignes.
    fn rows_below(&mut self, dir: &Path, depth: usize, hidden: &[PathBuf], state: (u64, u64, u64, bool)) -> Option<usize> {
        // Comme `tree_rows` : au-delà de cette profondeur, rien n'est montré.
        const MAX_DEPTH: usize = 200;
        if self.rows_below.0 != state {
            self.rows_below = (state, HashMap::new());
        }
        if let Some(n) = self.rows_below.1.get(dir) {
            return *n;
        }
        let n = if depth > MAX_DEPTH {
            Some(0)
        } else {
            match self.children.get(dir).cloned() {
                None => None,
                Some(entries) => {
                    let mut n = Some(0usize);
                    for (path, is_dir) in entries.iter() {
                        if hidden.contains(path) {
                            continue;
                        }
                        n = n.map(|n| n + 1);
                        if *is_dir && self.expanded.contains(path) {
                            n = n.zip(self.rows_below(path, depth + 1, hidden, state)).map(|(a, b)| a + b);
                        }
                    }
                    n
                }
            }
        };
        self.rows_below.1.insert(dir.to_path_buf(), n);
        n
    }

    /// Les lignes de l'arbre sous `dir`, dans l'ordre de l'affichage (dossiers dépliés
    /// compris) : pour la sélection d'une plage (Maj-clic).
    fn flat(&mut self, dir: &Path, hidden: &[PathBuf], out: &mut Vec<PathBuf>) {
        for (path, is_dir) in self.children(dir).iter() {
            if hidden.contains(path) {
                continue;
            }
            out.push(path.clone());
            if *is_dir && self.expanded.contains(path) {
                self.flat(path, hidden, out);
            }
        }
    }
}

use crate::platform::{DialogKind, DialogSlot};

pub struct App {
    /// Les onglets débordent la barre (bouton du menu des onglets à droite).
    tabs_overflow: bool,
    /// Le dernier onglet actif amené dans la partie visible de la barre.
    tabs_revealed: usize,
    /// Le menu vertical de tous les onglets est ouvert.
    tab_menu: bool,
    /// Le menu vient de s'ouvrir : il défile jusqu'à l'onglet actif.
    tab_menu_scroll: bool,
    /// Look des onglets survolé dans la barre de settings.json (aperçu).
    tab_style_preview: Option<String>,
    /// Look de la barre de défilement survolé dans la barre de settings.json (aperçu).
    scrollbar_style_preview: Option<String>,
    root: PathBuf,
    settings: Settings,
    state: State,
    base_code_size: f32,
    message: Option<(String, bool)>,
    /// Le panneau des messages du pied de fenêtre, ouvert d'un clic.
    message_open: bool,
    /// Où la bulle des messages est dessinée dans le pied de fenêtre (essais).
    message_hit: Rect,
    /// Des messages pas encore lus : ce qui allume la bulle.
    unread: Unread,
    /// Le message en cours, déjà noté dans l'historique ; vidé avec lui, pour qu'une même erreur
    /// qui revient rallume la bulle.
    message_noted: Option<(String, bool)>,
    /// Les erreurs des analyseurs déjà signalées par la bulle.
    tool_errors_noted: BTreeMap<&'static str, String>,
    /// Les messages passés dans le pied de fenêtre (le plus récent à la fin) : un message est
    /// vite remplacé par le suivant, le panneau les garde tous. (heure, texte, erreur)
    message_log: std::collections::VecDeque<(String, String, bool)>,
    /// Le travail de fond en cours (index, serveurs de langage, analyseurs) : la fin du
    /// dernier vu, et leur liste. Gardé un instant entre deux travaux qui s'enchaînent : la
    /// bulle des messages n'apparaît qu'une fois tout fini, sans clignoter.
    busy_shown: Option<(Instant, Vec<String>)>,
    /// Le lancement est fini (son travail de fond vu, puis terminé) : la bulle des messages
    /// peut paraître. Avant, rien, même dans les premières images où rien n'a encore démarré.
    launch_settled: bool,
    launched_at: Instant,
    /// Le refus d'une refactorisation, en bulle près du curseur (voir `refactor::Refusal`).
    refusal: Option<refactor::Refusal>,
    tree: Tree,
    show_tree: bool,
    show_problems: bool,
    /// Les tests : dernière exécution, panneau des résultats, marques de la gouttière.
    tests: crate::testrun::Tests,
    /// Le débogueur : session, panneau, expressions surveillées.
    debugger: crate::debug::view::Debugger,
    /// La fenêtre « Validation du débogage ».
    debug_check: crate::debug::checkview::Checker,
    /// Points d'arrêt du projet (gardés dans sa session).
    breakpoints: Vec<crate::debug::Breakpoint>,
    /// Le dernier texte relu pour replacer les points d'arrêt : (fichier, version).
    bp_seen: (Option<PathBuf>, u64),
    tabs: Vec<Tab>,
    active: usize,
    /// Éditeurs côte à côte : les groupes d'onglets (None : un seul groupe, la barre unique).
    split: Option<split::Split>,
    /// Un onglet glissé (groupe d'origine, 0 sans division ; onglet) : lâché au bord d'un
    /// groupe, il divise la zone.
    tab_drag: Option<split::TabDrag>,
    closed: Vec<PathBuf>,
    overlay: Overlay,
    find: FindBar,
    linter: Linter,
    /// Autocomplétion par l'IA locale (créée à la première demande).
    ai: Option<crate::ai::Ai>,
    /// Carte des demandes à l'IA locale (correction, explication, failles).
    ai_panel: Option<crate::aiview::Panel>,
    /// Carte de l'agent local (demande libre, plan, proposition à appliquer).
    agent: Option<crate::agentview::AgentPanel>,
    /// La description d'un PHPDoc tout juste ajouté, en cours de rédaction par l'IA.
    doc_fill: Option<aidoc::DocFill>,
    /// Tailles des panneaux (gardées dans la session).
    tree_width: f32,
    problems_height: f32,
    /// Ouverture sans analyse (restauration d'une session : on analyse en arrivant sur l'onglet).
    quiet_open: bool,
    /// Prochain `open` : un tableur en texte, dans l'éditeur (menu « Ouvrir comme texte »).
    open_as_text: bool,
    session_check: Instant,
    /// Fichiers récents (Ctrl-E), le plus récent d'abord.
    recent_files: Vec<PathBuf>,
    /// Les derniers scripts lancés (dossier, nom), le plus récent en tête : en haut de la liste.
    script_recent: Vec<(PathBuf, String)>,
    /// settings.json : le panneau « Ajouter une clé », ouvert.
    key_picker: Option<settingskeys::KeyPicker>,
    /// Le formulaire des réglages, à droite de settings.json.
    form: settingsform::Form,
    /// Le dernier changement de gravité d'une inspection, pour « Annuler » dans la barre d'état.
    level_undo: Option<inspectlevel::LevelUndo>,
    /// Fichiers extraits d'une archive : copie temporaire → (archive, entrée, remis sans demander).
    zip_links: HashMap<PathBuf, ZipLink>,
    /// Enregistrés, en attente de la question « le remettre dans l'archive ? ».
    zip_pending: Vec<ZipLink>,
    /// Extractions et remises en cours, sur d'autres fils.
    zip_jobs: (std::sync::mpsc::Sender<ZipDone>, std::sync::mpsc::Receiver<ZipDone>),
    /// Les scripts du fichier actif (package.json…), pour les ▶ de la gouttière :
    /// (version du texte, fichier, scripts).
    script_marks: (u64, Option<PathBuf>, Vec<crate::scripts::Script>),
    /// Navigation (Ctrl-Alt-← / →) : emplacements (fichier, position) ; dernier vu, et si le
    /// déplacement en cours vient de la navigation elle-même.
    nav_back: Vec<(PathBuf, usize)>,
    /// Emplacements récents (Ctrl-Maj-E), le plus récent d'abord.
    recent_locs: Vec<places::Loc>,
    /// Dernière version vue du document actif, pour noter les modifications.
    loc_edit: Option<(PathBuf, u64)>,
    nav_fwd: Vec<(PathBuf, usize)>,
    nav_last: Option<(PathBuf, usize, usize)>,
    nav_moving: bool,
    /// Signets du projet : (fichier, ligne, texte de la ligne).
    bookmarks: Vec<(PathBuf, usize, String)>,
    numbered: Vec<(u8, PathBuf, usize, String)>,
    /// Dossiers exclus du projet (chemins absolus).
    excluded: Watched<Vec<PathBuf>>,
    /// Explorateur : dossiers exclus (de la recherche et du Ctrl-clic) masqués.
    hide_excluded: bool,
    indexer: Indexer,
    /// Complétion qui connaît le code (fil à part).
    smart: crate::smart::Smart,
    inspector: crate::inspect::Inspector,
    magod: crate::magod::Daemon,
    /// La techno principale calculée pour la version de l'index (adresse) : voir `main_family`.
    main_seen: (usize, Option<crate::lsp::Family>),
    /// Depuis quand aucun onglet Python n'est ouvert (ty résident d'une techno secondaire).
    py_unused: Option<Instant>,
    /// Erreurs PHP réellement survenues (journal d'erreurs), sur leurs lignes.
    runtime: crate::runtime::Runtime,
    /// Version de chaque onglet déjà confrontée aux erreurs d'exécution (lignes réécrites).
    runtime_seen: HashMap<PathBuf, u64>,
    /// Failles connues des dépendances (composer.lock confronté aux avis de Packagist).
    advisories: crate::advisories::Checker,
    /// Les verdicts de « Vérifier avec l'IA » (sur disque), la demande en cours, et ceux
    /// affichés sur les constats : (fichier, ligne, code) → verdict.
    triage: crate::aitriage::Store,
    triage_job: Option<crate::aitriage::Pending>,
    triage_shown: Watched<HashMap<(PathBuf, usize, String), crate::aitriage::Verdict>>,
    /// Déploiements (une liste pour tous les projets), leur fenêtre, et les transferts.
    deploys: crate::deploy::Config,
    deploy_win: crate::deployview::DeployWindow,
    about: crate::aboutview::About,
    /// Outils externes : la fenêtre, les propositions et les téléchargements.
    tools_win: crate::toolsview::ToolsView,
    /// Audit de sécurité : la fenêtre, et les (fichier, outil) mis dans les problèmes.
    secaudit: crate::secauditview::SecAuditView,
    secaudit_diags: Vec<(PathBuf, &'static str)>,
    /// Le guide pas à pas en cours (Maj-F1).
    guide: Option<crate::guide::Runner>,
    deploy_worker: Option<crate::deploy::Worker>,
    /// Dernier transfert : (texte, erreur ?).
    deploy_last: Option<(String, bool)>,
    /// Demandé depuis le menu de l'explorateur.
    deploy_request: Option<(DeployOp, PathBuf)>,
    /// Le serveur distant : explorateur, connexions, fichiers édités directement.
    remote: crate::remoteview::Remote,
    /// Explorateur : éléments sélectionnés (Ctrl-clic, Maj-clic), point de départ d'une plage.
    tree_sel: Vec<PathBuf>,
    /// Le dernier clic est tombé dans le panneau de gauche : Ctrl-↑ envoie sa sélection
    /// (explorateur) ou ses fichiers cochés (modifications) plutôt que le fichier ouvert.
    side_active: bool,
    /// À montrer dans l'explorateur (clic dans le fil d'Ariane) : défilé jusqu'à lui à la
    /// prochaine image, puis mis en évidence un instant.
    tree_reveal: Option<PathBuf>,
    /// Icône de chaque projet (résolue une fois : choisie, détectée, ou aucune).
    project_icons: HashMap<PathBuf, Option<PathBuf>>,
    /// Les icônes des projets récents cherchées sur un autre fil (une vingtaine d'accès au
    /// disque par projet) ; arrivées, elles passent dans `project_icons`.
    icon_lookup: Option<Arc<Mutex<Option<Vec<(PathBuf, Option<PathBuf>)>>>>>,
    /// Le dialogue de fichier ouvert choisit l'icône du projet.
    dialog_for_icon: bool,
    /// L'icône posée sur la fenêtre (pour ne la changer qu'au besoin).
    window_icon: Option<Option<PathBuf>>,
    tree_flash: Option<(PathBuf, Instant)>,
    tree_anchor: Option<PathBuf>,
    tree_pending_range: Option<PathBuf>,
    /// La dernière recherche dans les fichiers (options et filtre reviennent).
    last_find: Option<crate::search::Query>,
    /// Serveurs de langage (LSP).
    lsp: crate::lsp::Lsp,
    /// La base qui valide les requêtes SQL du code (choisie par projet).
    sql_db: Option<crate::sqlcheck::SqlDb>,
    /// le module base de données dans la fenêtre : créé au premier affichage (connexions, trousseau), puis gardé.
    db_ui: Option<Box<tenet_dbui::app::App>>,
    /// Le Docker du projet (icône du pied de page) : lu dans un fil à l'ouverture du projet.
    docker_hint: Option<crate::dockerview::Hint>,
    docker_probe: Option<(PathBuf, Arc<Mutex<Option<crate::dockerview::Hint>>>)>,
    /// L'onglet d'avant la vue Docker : un second clic sur l'icône y revient.
    docker_back: Option<usize>,
    /// Le mode Bases de données occupe la place de l'explorateur et de l'éditeur.
    db_mode: bool,
    /// Fichiers déjà vérifiés : (version du document, génération du catalogue).
    sql_checked: HashMap<PathBuf, (u64, u64)>,
    /// Gabarits déjà vérifiés : version du document (pagetpl).
    tpl_checked: HashMap<PathBuf, u64>,
    /// Vérification en attente : (fichier, version, depuis).
    sql_pending: Option<(PathBuf, u64, Instant)>,
    /// Vérification en cours sur un autre fil : (fichier, version, génération, résultat).
    sql_job: Option<SqlJob>,
    /// Chemins des `require` (voir `phppaths`) : fichier vérifié (version, index), vérification
    /// en attente, en cours.
    path_checked: HashMap<PathBuf, (u64, usize)>,
    path_pending: Option<(PathBuf, (u64, usize), Instant)>,
    path_job: Option<(PathBuf, (u64, usize), crate::phppaths::Slot)>,
    /// Terminaux intégrés, celui affiché, et le panneau.
    terminals: Vec<crate::terminal::Terminal>,
    term_active: usize,
    term_next_id: u64,
    show_terminal: bool,
    terminal_height: f32,
    /// Le terminal a le focus : les raccourcis de l'IDE lui laissent les touches.
    term_focused: bool,
    /// Le focus d'avant un dialogue, à lui rendre quand il se ferme ; un dialogue est ouvert.
    modal_back: (Option<egui::Id>, bool),
    /// Le dernier déplacement du focus vient de Tab : l'anneau de focus se montre.
    keyboard_nav: bool,
    term_focus_request: bool,
    /// État docker compose du fichier compose affiché.
    docker: Option<crate::docker::Watch>,
    /// Client HTTP des fichiers .http : environnement, requête en cours, réponses.
    http: crate::httpview::HttpClient,
    /// Version de settings.json déjà vérifiée.
    settings_checked: u64,
    /// Version de keymap.json déjà vérifiée.
    keymap_checked: u64,
    /// keymap.json : lignes changées (ligne, id), pour cette version du texte.
    keymap_marks: (u64, Vec<(usize, &'static str)>),
    /// Une bulle de documentation demandée au serveur par le survol (et non Ctrl-Q) ; la
    /// forme courte (Ctrl + survol).
    hover_pending: (bool, bool),
    /// Ce que l'index sait du nom demandé au serveur de langage : montré s'il ne répond rien.
    hover_fallback: Vec<crate::docpop::Entry>,
    /// La dernière infobulle de variable ou de constante (voir `quick`).
    quick_cache: Option<(quick::QuickKey, Option<crate::docpop::Quick>)>,
    /// Diagnostics des outils, par fichier puis par outil.
    tool_diags: Watched<HashMap<PathBuf, BTreeMap<&'static str, Vec<Diagnostic>>>>,
    /// Les diagnostics de l'onglet actif, filtrés et triés, et ce dont ils dépendent : la
    /// barre d'état, la zone d'édition et le panneau des problèmes les lisent à chaque image
    /// (des milliers de copies et un tri par lecture), refaits seulement quand l'un change.
    active_diags: std::cell::RefCell<Option<(ActiveDiagsKey, Arc<Vec<Diagnostic>>)>>,
    /// La part des analyseurs de ces diagnostics (sans les erreurs de syntaxe), gardée tant
    /// qu'ils ne changent pas : la clé, erreurs de syntaxe à part.
    active_tool_diags: std::cell::RefCell<Option<(ActiveDiagsKey, Arc<Vec<Diagnostic>>)>>,
    /// Les fichiers de l'explorateur en rouge ou non (une erreur de syntaxe d'un analyseur),
    /// relevés pour les lignes affichées, oubliés quand les diagnostics changent ; et ceux des
    /// onglets ouverts (erreurs de syntaxe du texte), refaits à chaque image (quelques onglets).
    tree_broken: (u64, HashMap<PathBuf, bool>),
    tree_broken_tabs: Vec<PathBuf>,
    /// L'ordre du panneau des problèmes (gravité, puis position) pour la liste ci-dessus.
    problems_order: Option<(Arc<Vec<Diagnostic>>, Arc<Vec<usize>>)>,
    /// Les fichiers souvent modifiés et corrigés (git, six mois) : en tête des Problèmes du
    /// projet, à gravité égale.
    heat: crate::heat::Heat,
    /// Les règles d'affichage des diagnostics (réglages et `.tenet/inspections.json`), refaites
    /// quand l'un d'eux change (None : à refaire).
    diag_rules: Option<Arc<crate::diagfilter::Rules>>,
    /// Les règles en cours de lecture, et les fichiers dont les résultats les attendent.
    rules_job: Option<std::sync::mpsc::Receiver<crate::diagfilter::Rules>>,
    rules_waiting: HashSet<PathBuf>,
    /// Les fichiers à constats disparus, cherchés sur un autre fil.
    vanished_job: Option<std::sync::mpsc::Receiver<Vec<PathBuf>>>,
    /// La branche git du projet et son icône, en cours de lecture.
    branch_job: Option<(PathBuf, std::sync::mpsc::Receiver<Option<String>>)>,
    icon_job: Option<(PathBuf, std::sync::mpsc::Receiver<Option<PathBuf>>)>,
    /// Les mêmes, avant le retrait des inspections désactivées (réglage, `@noinspection`).
    raw_diags: HashMap<PathBuf, BTreeMap<&'static str, Vec<Diagnostic>>>,
    /// Commentaires `@noinspection` des fichiers non ouverts, par (date, taille) : un balayage
    /// du projet (inspections, Mago) ne relit pas chaque fichier sur le fil de l'interface.
    disk_scopes: HashMap<PathBuf, crate::inspect::DiskScopes>,
    /// Ceux qui manquent à `disk_scopes`, lus sur un autre fil.
    scope_reader: ScopeReader,
    /// Le contexte, pour qu'un fil réveille l'interface (lecture des commentaires finie).
    repaint_ctx: Option<egui::Context>,
    tool_errors: BTreeMap<&'static str, String>,
    /// Durée de la dernière analyse de chaque outil, en ms.
    tool_ms: BTreeMap<&'static str, u64>,
    dialog: Option<(DialogKind, DialogSlot)>,
    pending_project: Option<PathBuf>,
    /// Le coin haut-gauche du sélecteur de projets quand il est ouvert depuis la barre du haut.
    projects_anchor: Option<egui::Pos2>,
    /// Le bouton du projet, en haut : un clic dessus referme sa liste au lieu de la rouvrir.
    projects_button: Rect,
    /// L'image où la liste s'est ouverte (le menu qui l'a ouverte se ferme à la suivante).
    projects_opened: u64,
    side_view: SideView,
    git_status: GitSlot,
    /// Le pied de page : des fichiers modifiés dans la lecture de git `read` (voir
    /// `footer_groups`).
    git_dirty: (Option<u64>, bool),
    /// Dernier `git status` lancé, HEAD vu, et états par chemin absolu (explorateur).
    git_checked: Instant,
    git_head: String,
    /// L'empreinte de la liste des fichiers de `git status` (créés, modifiés, supprimés), et si
    /// la fenêtre avait le focus : qu'ils changent, et l'index relit le disque (fichiers changés
    /// hors de Tenet).
    git_files_print: Option<u64>,
    window_focused: bool,
    git_marks: (u64, Arc<HashMap<PathBuf, Color32>>),
    /// Bloc git à ouvrir à l'image suivante (navigation ↑ ↓ dans sa fenêtre).
    git_pending: Option<usize>,
    /// Vue « Modifications » : dossiers et groupes repliés.
    changes_collapsed: HashSet<PathBuf>,
    /// Vue « Modifications » : fichiers sélectionnés (absolus) pour l'envoi sur le serveur
    /// (Ctrl-clic, Maj-clic, Ctrl-A), et le dernier choisi, point de départ d'une plage.
    changes_sel: Vec<PathBuf>,
    changes_anchor: Option<PathBuf>,
    /// Essais : TENET_TEST_IGNORE déjà appliqué.
    test_ignored: bool,
    /// Opération git en cours (commit, push…), une à la fois.
    git_job: Option<crate::git::Job>,
    /// Zone de validation : message, « modifier le dernier commit », fichiers décochés (suivis)
    /// et cochés (non suivis), et le message à prendre au clavier.
    commit_msg: String,
    /// Message de commit en cours de rédaction par le modèle local.
    commit_gen: Option<crate::commitgen::CommitGen>,
    /// Le modèle qui rédige les messages de commit, chargé tant que le panneau des
    /// modifications est ouvert (et `false` après un échec de lancement : pas de nouvel essai).
    commit_warm: Option<crate::commitgen::Warm>,
    commit_warm_failed: bool,
    commit_amend: bool,
    /// Hauteur de la zone de validation (message, boutons), réglable à la poignée.
    commit_box_h: f32,
    /// Hauteur de ce qui suit le message (case, boutons), mesurée.
    commit_below_h: f32,
    commit_excluded: HashSet<PathBuf>,
    commit_included: HashSet<PathBuf>,
    /// Blocs écartés du commit, par fichier (identifiants de `shelf::HunkText::id`) : le
    /// fichier n'est validé qu'en partie.
    commit_hunks: HashMap<PathBuf, HashSet<u64>>,
    focus_commit: bool,
    /// Dernière vérification des fichiers ouverts sur le disque.
    disk_checked: Instant,
    /// La vue des modifications de la dernière lecture git.
    changes_model: Option<Arc<ChangesModel>>,
    /// La relecture des fichiers ouverts en cours (sur un fil).
    disk_job: Option<std::sync::mpsc::Receiver<Vec<DiskFound>>>,
    /// Branche git du projet, et quand elle a été lue.
    git: (Option<Instant>, Option<String>),
    started: bool,
    /// Images dessinées (la 1re est vide, la 2e est la première utile).
    frame_nr: u32,
    frame_us: u64,
    test_search_done: bool,
    /// Documents déjà lus et analysés (en parallèle, au rétablissement de la session), que
    /// `open` prend au lieu de relire le fichier.
    preloaded: HashMap<PathBuf, Document>,
    /// Le multibuffer dont les fichiers sont lus et analysés sur un autre fil (l'onglet s'ouvre
    /// à leur arrivée).
    multi_pending: Option<multi::PendingMulti>,
    /// La définition ou les usages dans un encart, sous la ligne du curseur.
    peeks: peek::Peeks,
    /// Le pavé tactile dans les listes (vitesse et élan, voir [`widgets::PadScroll`]).
    pad_scroll: widgets::PadScroll,
    /// Les fichiers de la session encore analysés par le fil du lancement ; en attendant, leurs
    /// onglets montrent le texte sans couleurs.
    early_docs: Option<EarlyDocs>,
    awaiting: HashSet<PathBuf>,
    /// Gros fichiers ouverts sans analyse : l'analyse, faite sur un autre fil, les rejoindra.
    parsing: Vec<(PathBuf, ParseSlot)>,
    /// Chronologie du démarrage : la première image où l'onglet actif est coloré est notée.
    colored_logged: bool,
    ime_composing: bool,
    modifiers: Modifiers,
    /// Références des fichiers (usages, compteurs), pour la version courante de l'index.
    ref_cache: crate::usagesearch::RefCache,
    /// Le panneau « Hiérarchie » (types ou appels).
    hier: Option<hier::HierView>,
    /// La vue « TODO ».
    todo: todo::TodoState,
}

impl App {
    pub fn new(ctx: &egui::Context, root: PathBuf, open: Option<PathBuf>, settings: Settings, state: State, early: Early, message: Option<String>) -> Self {
        // L'historique local garde 3 mois : les copies plus vieilles partent, en tâche de fond.
        crate::history::sweep();
        let mut app = Self {
            root: root.clone(),
            base_code_size: settings.code_font_size,
            settings,
            state,
            message: message.map(|e| (e, true)),
            message_open: false,
            message_hit: Rect::NOTHING,
            unread: Unread::None,
            message_noted: None,
            tool_errors_noted: BTreeMap::new(),
            message_log: std::collections::VecDeque::new(),
            busy_shown: None,
            launch_settled: false,
            launched_at: Instant::now(),
            refusal: None,
            tree: Tree::default(),
            show_tree: true,
            show_problems: false,
            tests: crate::testrun::Tests::default(),
            debugger: Default::default(),
            debug_check: Default::default(),
            breakpoints: Vec::new(),
            bp_seen: (None, u64::MAX),
            tabs: Vec::new(),
            split: None,
            tab_drag: None,
            active: 0,
            closed: Vec::new(),
            overlay: Overlay::None,
            find: FindBar::default(),
            linter: Linter::default(),
            ai: None,
            ai_panel: None,
            agent: None,
            doc_fill: None,
            tree_width: 290.0,
            problems_height: 180.0,
            quiet_open: false,
            open_as_text: false,
            session_check: Instant::now(),
            recent_files: Vec::new(),
            script_recent: Vec::new(),
            form: Default::default(),
            level_undo: None,
            key_picker: None,
            zip_links: HashMap::new(),
            zip_pending: Vec::new(),
            zip_jobs: std::sync::mpsc::channel(),
            script_marks: (u64::MAX, None, Vec::new()),
            nav_back: Vec::new(),
            recent_locs: Vec::new(),
            loc_edit: None,
            nav_fwd: Vec::new(),
            nav_last: None,
            nav_moving: false,
            bookmarks: Vec::new(),
            numbered: Vec::new(),
            excluded: Watched::default(),
            hide_excluded: false,
            sql_db: None,
            db_ui: None,
            docker_hint: None,
            docker_probe: None,
            docker_back: None,
            db_mode: false,
            sql_checked: HashMap::new(),
            tpl_checked: HashMap::new(),
            sql_pending: None,
            sql_job: None,
            path_checked: HashMap::new(),
            path_pending: None,
            path_job: None,
            indexer: early.indexer,
            smart: Default::default(),
            inspector: Default::default(),
            magod: Default::default(),
            main_seen: (0, None),
            py_unused: None,
            runtime: Default::default(),
            runtime_seen: HashMap::new(),
            advisories: Default::default(),
            triage: Default::default(),
            triage_job: None,
            triage_shown: Watched::default(),
            deploys: crate::deploy::Config::load(),
            deploy_win: Default::default(),
            about: Default::default(),
            tools_win: Default::default(),
            secaudit: Default::default(),
            secaudit_diags: Vec::new(),
            guide: None,
            deploy_worker: None,
            deploy_last: None,
            deploy_request: None,
            remote: Default::default(),
            tree_sel: Vec::new(),
            side_active: false,
            tree_reveal: None,
            project_icons: HashMap::new(),
            icon_lookup: None,
            dialog_for_icon: false,
            window_icon: None,
            tree_flash: None,
            tree_anchor: None,
            tree_pending_range: None,
            last_find: None,
            lsp: Default::default(),
            terminals: Vec::new(),
            term_active: 0,
            term_next_id: 1,
            show_terminal: false,
            terminal_height: 280.0,
            term_focused: false,
            modal_back: (None, false),
            keyboard_nav: false,
            term_focus_request: false,
            docker: None,
            http: Default::default(),
            settings_checked: u64::MAX,
            keymap_checked: u64::MAX,
            keymap_marks: (u64::MAX, Vec::new()),
            hover_pending: (false, false),
            hover_fallback: Vec::new(),
            quick_cache: None,
            tool_diags: Watched::default(),
            active_diags: Default::default(),
            active_tool_diags: Default::default(),
            problems_order: None,
            heat: Default::default(),
            tree_broken: (u64::MAX, HashMap::new()),
            tree_broken_tabs: Vec::new(),
            diag_rules: None,
            rules_job: None,
            rules_waiting: HashSet::new(),
            vanished_job: None,
            branch_job: None,
            icon_job: None,
            raw_diags: HashMap::new(),
            disk_scopes: HashMap::new(),
            scope_reader: ScopeReader::default(),
            repaint_ctx: Some(ctx.clone()),
            tool_errors: BTreeMap::new(),
            tool_ms: BTreeMap::new(),
            dialog: None,
            pending_project: None,
            projects_anchor: None,
            projects_button: Rect::NOTHING,
            projects_opened: 0,
            // Diagnostic : TENET_TEST_SIDE=changes ouvre la vue « Modifications ».
            side_view: match std::env::var("TENET_TEST_SIDE").as_deref() {
                Ok("changes") => SideView::Changes,
                Ok("remote") => SideView::Remote,
                _ => SideView::Project,
            },
            git_status: Arc::new(Mutex::new(None)),
            git_dirty: (None, false),
            git_checked: Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now),
            git_head: String::new(),
            git_files_print: None,
            window_focused: true,
            git_marks: (u64::MAX, Default::default()),
            git_pending: None,
            changes_collapsed: HashSet::new(),
            changes_sel: Vec::new(),
            changes_anchor: None,
            test_ignored: false,
            git_job: None,
            commit_msg: String::new(),
            commit_warm: None,
            commit_warm_failed: false,
            commit_gen: None,
            commit_amend: false,
            tab_style_preview: None,
            scrollbar_style_preview: None,
            tabs_overflow: false,
            tabs_revealed: usize::MAX,
            tab_menu: false,
            tab_menu_scroll: false,
            commit_box_h: 210.0,
            commit_below_h: 70.0,
            commit_excluded: HashSet::new(),
            commit_included: HashSet::new(),
            commit_hunks: HashMap::new(),
            focus_commit: false,
            disk_checked: Instant::now(),
            disk_job: None,
            changes_model: None,
            git: (None, None),
            started: false,
            frame_nr: 0,
            frame_us: 0,
            test_search_done: false,
            preloaded: HashMap::new(),
            multi_pending: None,
            peeks: Default::default(),
            pad_scroll: widgets::PadScroll::default(),
            early_docs: None,
            awaiting: HashSet::new(),
            parsing: Vec::new(),
            colored_logged: false,
            ime_composing: false,
            modifiers: Modifiers::NONE,
            ref_cache: Default::default(),
            hier: None,
            todo: Default::default(),
        };
        crate::prof::startup("App : état lu");
        app.tree.expanded.insert(root.clone());
        app.state.touch_project(&root);
        crate::prof::startup("App : projet récent enregistré");
        app.indexer.attach(ctx);
        // git status, lancé au démarrage : le suivant dans 5 s.
        *early.git_wake.lock().unwrap() = Some(ctx.clone());
        app.git_status = early.git;
        app.git_checked = Instant::now();
        app.lsp = early.lsp.and_then(|h| h.join().ok()).unwrap_or_else(|| crate::lsp::Lsp::new(&root, &app.settings.lsp));
        app.lsp.attach(ctx);
        // Lus et analysés depuis le lancement, sur un autre fil : ce qui n'est pas encore prêt
        // s'affiche sans couleurs, l'analyse arrive quelques images plus tard.
        if let Some(docs) = early.docs {
            *docs.wake.lock().unwrap() = Some(ctx.clone());
            app.early_docs = Some(docs);
        }
        app.restore_session(ctx);
        crate::prof::startup("App : session rétablie");
        if let Some(path) = open {
            app.take_early(&path, false);
            app.open(ctx, &path, None);
        }
        app.preloaded.clear();
        app.reload_keymap(false);
        app
    }

    // ------------------------------------------------------------------ fichiers et projets

    fn open(&mut self, ctx: &egui::Context, path: &Path, at: Option<(usize, usize)>) {
        let started = crate::prof::enabled().then(Instant::now);
        self.open_inner(ctx, path, at);
        if let Some(t) = started {
            crate::prof::log(&format!("ouverture de {} : {:.2} ms", path.display(), t.elapsed().as_secs_f64() * 1000.0));
        }
    }

    /// N'importe quel fichier dans l'éditeur hexa (« Ouvrir dans l'éditeur hexa »).
    fn open_hex(&mut self, path: &Path) {
        let path = if path.is_absolute() { path.to_path_buf() } else { self.root.join(path) };
        if !path.is_file() {
            self.message = Some((tr!("Fichier illisible : {}", path.display()), true));
            return;
        }
        if self.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.is_dirty() && e.doc.path.as_deref() == Some(path.as_path()))) {
            self.message = Some((t("Les modifications de l'éditeur ne sont pas enregistrées : l'éditeur hexa montre le fichier du disque").into(), false));
        }
        self.active = match self.tabs.iter().position(|t| matches!(t, Tab::Hex(h) if h.path == path)) {
            Some(i) => i,
            None => {
                let at = (self.active + 1).min(self.tabs.len());
                self.insert_tab(at, Tab::Hex(Box::new(crate::hexview::HexTab::open(path))));
                at
            }
        };
    }

    fn open_inner(&mut self, ctx: &egui::Context, path: &Path, at: Option<(usize, usize)>) {
        // Un fichier ouvert (Ctrl-P, recherche…) ramène au code.
        self.db_mode = false;
        let path = if path.is_absolute() { path.to_path_buf() } else { self.root.join(path) };
        // Ni FIFO, ni périphérique, ni socket (liens suivis) : les sonder ci-dessous (aperçu,
        // tableau) bloquerait l'interface dès l'ouverture (une FIFO sans écrivain) ou lirait
        // sans fin (`/dev/zero`). Un fichier absent garde son message d'erreur habituel.
        if std::fs::metadata(&path).is_ok_and(|m| !m.is_file()) {
            self.message = Some((tr!("Pas un fichier ordinaire (FIFO, périphérique, dossier) : {}", path.display()), true));
            return;
        }
        // Un tableau, ou un fichier au-delà de `sheet::BIG_FILE` : un onglet de données, lu par le
        // moteur (jamais chargé en entier) et pas analysé. « Ouvrir comme texte » : l'éditeur,
        // sauf pour un gros fichier (le texte brut du moteur, alors).
        let as_text = std::mem::take(&mut self.open_as_text);
        // Une image, une archive, un binaire : un aperçu, sauf « Ouvrir comme texte ».
        let media = if as_text { None } else { crate::mediaview::route(&path) };
        let route = if media.is_some() { None } else { crate::sheet::route(&path, as_text) };
        let canon = route.map(|_| std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone()));
        // Un binaire s'ouvre dans l'éditeur hexa (lui-même lit à la demande : rien n'est chargé).
        let hex = media == Some(crate::mediaview::Kind::Binary);
        let existing = self.tabs.iter().position(|t| match t {
            Tab::Hex(h) => hex && h.path == path,
            Tab::Media(m) => media.is_some() && !hex && m.path == path,
            Tab::Editor(e) => media.is_none() && route.is_none() && e.doc.path.as_deref() == Some(&path),
            Tab::Sheet(s) => route.is_some() && s.big_text == (route == Some(true)) && s.path() == canon.as_deref(),
            _ => false,
        });
        let index = match existing {
            Some(i) => i,
            None if hex => {
                let at = (self.active + 1).min(self.tabs.len());
                self.insert_tab(at, Tab::Hex(Box::new(crate::hexview::HexTab::open(path.clone()))));
                at
            }
            None if let Some(kind) = media => {
                let at = (self.active + 1).min(self.tabs.len());
                self.insert_tab(at, Tab::Media(Box::new(crate::mediaview::MediaTab::open(path.clone(), kind, ctx))));
                at
            }
            None if let Some(text) = route => {
                let at = (self.active + 1).min(self.tabs.len());
                self.insert_tab(at, Tab::Sheet(Box::new(crate::sheet::Sheet::open(path.clone(), text, ctx))));
                at
            }
            // Un document qu'un multibuffer a ouvert en arrière-plan : repris tel quel (avec ses
            // modifications), le multibuffer le retrouve dans l'onglet.
            None => match self.preloaded.remove(&path).or_else(|| self.take_multi_own(&path)).map_or_else(|| crate::prof::time("Document::open", || self.open_document(ctx, &path)), Ok) {
                Ok(doc) => {
                    let text = doc.rope.to_string();
                    let lang = doc.language;
                    let at = (self.active + 1).min(self.tabs.len());
                    // La documentation intégrée du langage, décompressée d'avance : la complétion y
                    // cherche fonctions et classes sans jamais l'attendre.
                    crate::docpop::warm(vec![lang]);
                    let mut tab = EditorTab::new(doc);
                    tab.view.soft_wrap = self.settings.soft_wrap_for(&path);
                    tab.view.index = self.indexer.current();
                    tab.view.symbols = tab.view.index.as_ref().map(|i| i.names.clone()).unwrap_or_default();
                    tab.linted = !self.quiet_open;
                    self.insert_tab(at, Tab::Editor(Box::new(tab)));
                    if !self.quiet_open {
                        self.linter.request(ctx, &self.root, &path, lang, &text, Trigger::Save, &self.settings);
                self.magod.text(&path, &text);
                    }
                    at
                }
                Err(e) => {
                    self.message = Some((format!("{} : {e}", path.display()), true));
                    return;
                }
            },
        };
        self.active = index;
        if let Some(Tab::Sheet(s)) = self.tabs.get_mut(index)
            && let Some((line, _)) = at
        {
            s.go_to_line(line);
        }
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(index) {
            t.view.focus();
            if let Some((line, col)) = at {
                let line = line.min(t.doc.len_lines().saturating_sub(1));
                let p = t.doc.pos(line, col);
                t.doc.set_cursor(p, false);
                t.doc.reveal_cursors();
                t.view.reveal();
            }
        }
        // L'explorateur déplie les dossiers du fichier ouvert.
        let mut dir = path.parent();
        while let Some(d) = dir {
            if !d.starts_with(&self.root) {
                break;
            }
            self.tree.expanded.insert(d.to_path_buf());
            dir = d.parent();
        }
    }

    /// Lit un fichier pour l'éditeur. Un gros fichier (au-delà de ASYNC_PARSE_BYTES) s'affiche
    /// tout de suite sans couleurs : son analyse (des centaines de ms pour un minifié de
    /// plusieurs Mo) se fait sur un autre fil et le rejoint (adopt_parsed).
    fn open_document(&mut self, ctx: &egui::Context, path: &Path) -> std::io::Result<Document> {
        if std::fs::metadata(path).is_ok_and(|m| m.len() <= ASYNC_PARSE_BYTES) {
            return Document::open(path);
        }
        let mut doc = Document::open_plain(path)?;
        if doc.awaits_syntax() {
            let slot = parse_in_background(ctx, &doc);
            // Comme Zed (block_with_timeout) : l'analyse finie à temps est prise tout de suite,
            // couleurs dès la première image ; sinon le texte s'affiche brut et les couleurs
            // arrivent avec elle (adopt_parsed), sans figer l'interface.
            let until = Instant::now() + PARSE_WAIT;
            loop {
                if let Some(parsed) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    doc.adopt_syntax(parsed);
                    return Ok(doc);
                }
                if Instant::now() >= until {
                    break;
                }
                std::thread::sleep(Duration::from_micros(250));
            }
            self.parsing.push((path.to_path_buf(), slot));
        }
        Ok(doc)
    }

    /// Les analyses faites en fond (open_document) rejoignent leurs onglets.
    fn adopt_parsed(&mut self, ctx: &egui::Context) {
        // Les onglets affichés (un par groupe d'éditeurs) gardent l'arbre complet de leur
        // fichier ; un gros fichier caché depuis un moment est rangé en fenêtre (voir
        // tenet_core::window), et l'image qui le fera est demandée.
        let shown: Vec<usize> = match &self.split {
            Some(sp) => sp.panes.iter().map(|p| p.active).collect(),
            None => vec![self.active],
        };
        let mut park_in: Option<Duration> = None;
        for (i, t) in self.tabs.iter_mut().enumerate() {
            if let Tab::Editor(e) = t
                && let Some(left) = e.doc.set_shown(shown.contains(&i))
            {
                park_in = Some(park_in.map_or(left, |p| p.min(left)));
            }
        }
        if let Some(left) = park_in {
            ctx.request_repaint_after(left + Duration::from_millis(50));
        }
        // Gros fichiers modifiés : l'analyse incrémentale faite sur un autre fil.
        let mut pending = false;
        for t in &mut self.tabs {
            if let Tab::Editor(e) = t
                && e.doc.syntax_pending()
            {
                let quiet = e.seen_version == e.doc.version();
                if e.doc.poll_syntax() && quiet {
                    e.seen_version = e.doc.version();
                    e.ai_seen = e.doc.version();
                }
                pending |= e.doc.syntax_pending();
            }
        }
        if pending {
            ctx.request_repaint_after(Duration::from_millis(15));
        }
        let tabs = &mut self.tabs;
        self.parsing.retain_mut(|(p, slot)| {
            let Some(parsed) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() else { return true };
            for t in tabs.iter_mut() {
                if let Tab::Editor(e) = t
                    && e.doc.path.as_ref() == Some(p)
                {
                    if !e.doc.awaits_syntax() {
                        break;
                    }
                    // Modifié entre-temps : le texte actuel est analysé à son tour, en fond.
                    if parsed.rope != e.doc.rope {
                        *slot = parse_in_background(ctx, &e.doc);
                        return true;
                    }
                    let quiet = e.seen_version == e.doc.version();
                    e.doc.adopt_syntax(parsed);
                    // Pas une modification : ni linter ni IA relancés pour autant.
                    if quiet {
                        e.seen_version = e.doc.version();
                        e.ai_seen = e.doc.version();
                    }
                    break;
                }
            }
            false
        });
    }

    fn editor(&mut self) -> Option<&mut EditorTab> {
        match self.tabs.get_mut(self.active) {
            Some(Tab::Editor(t)) => Some(t),
            _ => None,
        }
    }

    fn save_tab(&mut self, ctx: &egui::Context, index: usize) -> bool {
        let Some(Tab::Editor(t)) = self.tabs.get_mut(index) else {
            return false;
        };
        let Some(path) = t.doc.path.clone() else {
            self.active = index;
            self.start_dialog(ctx, DialogKind::SaveAs);
            return false;
        };
        match t.doc.save() {
            Ok(()) => {
                let (lang, text) = (t.doc.language, t.doc.rope.to_string());
                crate::history::record(&path, text.clone());
                if let Some(h) = &mut t.timeline {
                    h.saved();
                }
                // Un fichier distant (cache) repart sur son serveur ; il n'est pas du projet.
                if self.remote.saved(ctx, &self.deploys, &path) {
                    self.message = Some((tr!("Enregistré localement, envoi vers {}…", self.remote.label_of(&path).unwrap_or_default()), false));
                    self.linter.request(ctx, &self.root, &path, lang, &text, Trigger::Save, &self.settings);
                    return true;
                }
                self.message = Some((tr!("Enregistré : {}", path.strip_prefix(&self.root).unwrap_or(&path).display()), false));
                self.linter.request(ctx, &self.root, &path, lang, &text, Trigger::Save, &self.settings);
                self.magod.text(&path, &text);
                self.indexer.update_file(&self.root, &path);
                self.git_status = git_status(ctx, &self.root, &self.git_status);
                if crate::settings::path().as_deref() == Some(path.as_path()) {
                    self.reload_settings(ctx);
                }
                if path == crate::diagfilter::project_file(&self.root) {
                    // Les gabarits déclarés ont pu changer : revérifiés, et leurs marqueurs relus.
                    self.inspections_file_changed();
                }
                if crate::keymap::path().as_deref() == Some(path.as_path()) {
                    self.reload_keymap(true);
                }
                if let Some(link) = self.zip_links.get(&path).cloned() {
                    if link.always {
                        self.zip_put_back(ctx, link);
                    } else if !self.zip_pending.iter().any(|l| l.tmp == link.tmp) {
                        self.zip_pending.push(link);
                    }
                }
                true
            }
            Err(e) => {
                self.message = Some((tr!("Échec de l'enregistrement de {} : {}", path.display(), e), true));
                false
            }
        }
    }

    /// L'icône d'un projet (choisie, sinon détectée), calculée une fois.
    fn project_icon(&mut self, root: &Path) -> Option<PathBuf> {
        if let Some(v) = self.project_icons.get(root) {
            return v.clone();
        }
        // Une vingtaine d'emplacements essayés : sur un autre fil.
        if self.icon_job.as_ref().is_none_or(|(r, _)| r != root) {
            let (choice, r) = (self.state.project_icons.get(root).cloned(), root.to_path_buf());
            let rx = crate::offdisk::read(self.repaint_ctx.as_ref(), move || crate::projicon::resolve(choice.as_ref(), &r), |_| true);
            let now = crate::offdisk::wait(&rx);
            self.icon_job = Some((root.to_path_buf(), rx));
            if let Some(v) = now {
                self.icon_job = None;
                self.project_icons.insert(root.to_path_buf(), v.clone());
                return v;
            }
        }
        let v = self.icon_job.as_ref()?.1.try_recv().ok()?;
        self.icon_job = None;
        self.project_icons.insert(root.to_path_buf(), v.clone());
        v
    }

    /// Enregistre le choix pour le projet courant : un chemin, "" (le dossier), None (détectée).
    fn set_project_icon(&mut self, ctx: &egui::Context, choice: Option<String>) {
        if let Some(c) = choice.as_ref().filter(|c| !c.is_empty())
            && crate::projicon::window_icon(Path::new(c)).is_none()
        {
            self.message = Some((tr!("Image illisible comme icône : {}", c), true));
            return;
        }
        match choice {
            Some(c) => self.state.project_icons.insert(self.root.clone(), c),
            None => self.state.project_icons.remove(&self.root),
        };
        self.state.save();
        self.icon_job = None;
        let now = crate::projicon::resolve(self.state.project_icons.get(&self.root), &self.root);
        self.project_icons.insert(self.root.clone(), now.clone());
        self.message = Some((tr!("Icône du projet : {}", now.as_ref().map_or_else(|| t("Aucune : le dossier").to_string(), |p| p.strip_prefix(&self.root).unwrap_or(p).display().to_string())), false));
        self.update_window_icon(ctx);
    }

    /// L'icône de la fenêtre (barre des tâches, Dock) : celle du projet, sinon celle de Tenet.
    fn update_window_icon(&mut self, ctx: &egui::Context) {
        let want = self.project_icon(&self.root.clone());
        if self.window_icon.as_ref() == Some(&want) {
            return;
        }
        // Pas encore trouvée : la fenêtre garde la sienne.
        if !self.project_icons.contains_key(&self.root) {
            return;
        }
        self.window_icon = Some(want.clone());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let icon = want.as_deref().and_then(crate::projicon::window_icon).or_else(|| eframe::icon_data::from_png_bytes(include_bytes!("../assets/tenet-256.png")).ok());
            if let Some(icon) = icon {
                ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(std::sync::Arc::new(icon))));
            }
        });
    }

    /// Montre un fichier ou un dossier dans l'explorateur : ses dossiers dépliés, la vue du
    /// projet affichée, la liste défilée jusqu'à lui.
    pub(super) fn reveal_in_tree(&mut self, path: &Path) {
        let mut dir = if path.is_dir() { Some(path) } else { path.parent() };
        while let Some(d) = dir {
            if !d.starts_with(&self.root) {
                break;
            }
            self.tree.expanded.insert(d.to_path_buf());
            dir = d.parent();
        }
        self.show_tree = true;
        self.side_view = SideView::Project;
        self.tree_sel = vec![path.to_path_buf()];
        self.tree_reveal = Some(path.to_path_buf());
    }

    fn save_all(&mut self, ctx: &egui::Context) {
        self.save_multi_docs(ctx);
        for i in 0..self.tabs.len() {
            if matches!(&self.tabs[i], Tab::Editor(t) if t.doc.is_dirty() && t.doc.path.is_some()) {
                self.save_tab(ctx, i);
            }
            if let Tab::Hex(h) = &mut self.tabs[i] {
                h.save();
            }
        }
    }

    fn close(&mut self, ctx: &egui::Context, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        // Éditeurs côte à côte : un fichier montré par un autre groupe y reste ouvert.
        if self.close_view_only(index) {
            return;
        }
        // Un onglet de données modifié s'enregistre d'abord (en fond) ; il se ferme ensuite.
        if let Tab::Sheet(s) = &mut self.tabs[index] {
            if !s.close(ctx) {
                self.active = index;
                return;
            }
            if let Some(p) = s.path() {
                self.closed.push(p.to_path_buf());
            }
        }
        // Éditeur hexa modifié : enregistré d'abord (en fond), fermé ensuite.
        if let Tab::Hex(h) = &mut self.tabs[index] {
            if !h.close() {
                self.active = index;
                return;
            }
            self.closed.push(h.path.clone());
        }
        // Multibuffer : les fichiers qu'il a ouverts en arrière-plan et modifiés sont enregistrés.
        if let Tab::Multi(m) = &self.tabs[index]
            && m.dirty()
        {
            self.save_multi_docs(ctx);
            if matches!(&self.tabs[index], Tab::Multi(m) if m.dirty()) {
                self.active = index;
                return;
            }
        }
        if let Tab::Editor(t) = &self.tabs[index] {
            // Comme IntelliJ : un fichier modifié est enregistré, jamais perdu.
            if t.doc.is_dirty() && t.doc.path.is_some() && !self.save_tab(ctx, index) {
                return;
            }
            if let Tab::Editor(t) = &self.tabs[index]
                && let Some(p) = &t.doc.path
            {
                self.closed.push(p.clone());
            }
        }
        // Libéré sur un autre fil : un gros document (arbre syntaxique, historique, caches de
        // l'affichage) coûtait jusqu'à 65 ms à l'image du Ctrl-W.
        drop_later(self.remove_tab(index));
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        // Le voisin dans le même groupe, pas dans la liste de tous les onglets.
        if let Some(sp) = &self.split {
            self.active = sp.panes[sp.focus].active;
        }
        if let Some(t) = self.editor() {
            t.view.focus();
        }
    }

    /// Le chemin du problème sous le curseur (le plus grave qui en a un) en multibuffer : le
    /// problème, puis chaque étape, marquée, dans l'ordre du chemin.
    fn show_trace(&mut self) {
        let Some((path, line)) = self.editor().and_then(|t| Some((t.doc.path.clone()?, t.doc.line_of(t.doc.primary().head)))) else { return };
        let Some(d) = self.active_diagnostics().iter().cloned().filter(|d| !d.related.is_empty() && d.line <= line && line <= d.end_line.max(d.line)).max_by_key(|d| d.severity) else { return };
        let mark = |l: usize, c: usize, el: usize, ec: usize| if el == l && ec > c { vec![(l, c..ec)] } else { Vec::new() };
        let mut locs = vec![crate::multibuffer::Loc { path: path.clone(), lines: d.line..d.end_line.max(d.line) + 1, marks: mark(d.line, d.col, d.end_line, d.end_col) }];
        for r in &d.related {
            locs.push(crate::multibuffer::Loc { path: r.file(&path).to_path_buf(), lines: r.line..r.end_line.max(r.line) + 1, marks: mark(r.line, r.col, r.end_line, r.end_col) });
        }
        let title = tr!("Chemin : {}", crate::diagview::parts(&d.message).text.chars().take(50).collect::<String>());
        self.open_multibuffer(title, crate::multibuffer::Origin::Problems, locs, HashMap::new());
    }

    /// Le menu Alt-Entrée : intentions, refactorisations, et pour le diagnostic de la ligne,
    /// les façons de l'ignorer. `at` : où l'ouvrir (sinon sous le curseur).
    fn show_intentions(&mut self, at: Option<egui::Pos2>) {
        // L'inspection signalée sous le curseur : la plus grave qui a un code.
        let line = self.editor().map(|t| t.doc.line_of(t.doc.primary().head));
        let mut here: Vec<Diagnostic> = self.active_diagnostics().iter().cloned().filter(|d| line.is_some_and(|l| d.line <= l && l <= d.end_line.max(d.line)) && !d.breaks_syntax()).collect();
        here.sort_by_key(|d| std::cmp::Reverse(d.severity));
        let code = here.iter().find_map(|d| crate::suppress::code_of(d).map(str::to_string));
        // Le problème le plus grave de la ligne, pour « Corriger avec l'IA ».
        let ai = here.iter().find(|d| d.severity >= Severity::Warning || crate::suppress::code_of(d).is_some()).map(|d| {
            let p = crate::diagview::parts(&d.message);
            let mut text = p.text.to_string();
            if let Some(c) = p.code {
                text = format!("{text} [{} {c}]", d.source);
            }
            for n in p.notes.iter().take(2) {
                text = format!("{text} ; {n}");
            }
            (d.line, text)
        });
        // « Vérifier avec l'IA » : le constat jugeable de la ligne, et son verdict s'il est connu.
        let triage = self.triage_target(&here);
        let known = triage.as_ref().and_then(|(l, c, _)| self.triage_known(*l, c));
        let path_fix = self.php_path_fix();
        if let Some(t) = self.editor() {
            let mut items = t.doc.intentions();
            // Un `require` introuvable dont le fichier a été trouvé ailleurs : en tête.
            if let Some(f) = path_fix {
                items.insert(0, f);
            }
            if let Some(d) = here.iter().find(|d| crate::suppress::code_of(d).is_some()) {
                items.extend(type_intentions(&mut t.doc, d));
            }
            items.extend(refactor::intentions(&t.doc));
            // Un problème qui a un chemin (d'où vient la valeur, la déclaration en cause) : le
            // montrer en multibuffer, en tête.
            if here.iter().any(|d| !d.related.is_empty()) {
                items.insert(0, tenet_core::intentions::Intention { title: SHOW_TRACE, edits: Vec::new(), caret: None });
            }
            // Une erreur survenue à l'exécution sur la ligne : l'oublier (rien n'est écrit).
            if here.iter().any(|d| d.source == crate::runtime::SOURCE) {
                items.insert(0, tenet_core::intentions::Intention { title: crate::runtime::FORGET, edits: Vec::new(), caret: None });
            }
            let import = self.import_intention();
            let Some(t) = self.editor() else { return };
            items.extend(import);
            // Chaque code présent sur la ligne (Mago, SQL, Tenet…), du plus grave au moins grave.
            let mut seen: Vec<String> = Vec::new();
            let mut judged = 0..0;
            for d in &here {
                if let Some(c) = crate::suppress::code_of(d)
                    && !seen.iter().any(|s| s == c)
                    && seen.len() < 3
                {
                    seen.push(c.to_string());
                    let from = items.len();
                    items.extend(suppress_intentions(&mut t.doc, c, d.line));
                    if triage.as_ref().is_some_and(|(_, tc, _)| tc == c) {
                        judged = from..items.len();
                    }
                }
            }
            if triage.is_some() {
                let ask = tenet_core::intentions::Intention { title: crate::aitriage::ASK, edits: Vec::new(), caret: None };
                // Fausse alerte selon l'IA : l'ignorer (@noinspection) vient en tête.
                if known.as_ref().is_some_and(|v| v.kind == crate::aitriage::Kind::False) && !judged.is_empty() {
                    let moved: Vec<_> = items.drain(judged).collect();
                    let n = moved.len();
                    items.splice(0..0, moved);
                    items.insert(n, ask);
                } else {
                    let at = usize::from(items.first().is_some_and(|i| i.title == crate::runtime::FORGET));
                    items.insert(at, ask);
                }
            }
            let version = t.doc.version();
            let at = at.unwrap_or(t.view.caret_screen);
            let levels = match here.iter().find(|d| crate::suppress::code_of(d).is_some()) {
                Some(d) => {
                    let code = code.clone().unwrap_or_default();
                    let (global, project, default) = inspectlevel::levels_for(&self.settings, &self.root, &code, d.severity);
                    inspectlevel::LevelBox::new(&code, global, project, default)
                }
                None => None,
            };
            self.overlay = Overlay::Intentions { items, version, selected: 0, at, levels, ai };
        }
    }

    /// Met des fichiers et dossiers à la corbeille du système ; leurs onglets sont fermés.
    fn delete_files(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        // Un dossier emporte ce qu'il contient : inutile de traiter ses enfants à part.
        let roots: Vec<PathBuf> = paths.iter().filter(|p| !paths.iter().any(|q| q != *p && p.starts_with(q))).cloned().collect();
        let mut done = 0;
        let mut errors = Vec::new();
        for p in &roots {
            if *p == self.root {
                errors.push(t("la racine du projet").to_string());
                continue;
            }
            match trash::delete(p) {
                Ok(()) => done += 1,
                Err(e) => errors.push(format!("{} ({e})", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())),
            }
        }
        let gone = |p: &Path| roots.iter().any(|r| p.starts_with(r)) && !p.exists();
        let mut i = 0;
        while i < self.tabs.len() {
            if matches!(&self.tabs[i], Tab::Editor(e) if e.doc.path.as_deref().is_some_and(gone)) {
                drop_later(self.remove_tab(i));
                if self.active > i || self.active >= self.tabs.len() {
                    self.active = self.active.saturating_sub(1);
                }
            } else {
                i += 1;
            }
        }
        for r in &roots {
            if let Some(parent) = r.parent() {
                self.tree.forget(parent);
            }
            self.tree.expanded.retain(|e| !e.starts_with(r) || e.exists());
        }
        self.tree_sel.clear();
        // L'index, ses usages, ses inspections et Mago oublient les fichiers supprimés.
        for r in roots.iter().filter(|r| !r.exists()) {
            self.magod.delete(r);
        }
        self.indexer.refresh(&self.root, &self.settings, &self.excluded);
        self.prune_vanished_diags();
        self.message = Some(if errors.is_empty() {
            (if done > 1 { tr!("{} éléments mis à la corbeille", done) } else { t("Mis à la corbeille").to_string() }, false)
        } else {
            (tr!("Corbeille impossible : {}", errors.join(", ")), true)
        });
        ctx.request_repaint();
    }

    /// Relit keymap.json : les raccourcis changent tout de suite ; ses problèmes vont dans le
    /// panneau des problèmes et, résumés, en bas de la fenêtre. `announce` : dire aussi quand
    /// tout va bien (à l'enregistrement).
    fn reload_keymap(&mut self, announce: bool) {
        let problems = crate::keymap::load();
        let Some(path) = crate::keymap::path() else { return };
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let diags = crate::keymap::diagnostics(&text, &problems);
        if diags.is_empty() {
            if let Some(d) = self.tool_diags.get_mut(&path) {
                d.remove("keymap.json");
            }
        } else {
            self.tool_diags.entry(path.clone()).or_default().insert("keymap.json", diags);
        }
        self.message = match problems.first() {
            Some(p) if problems.len() == 1 => Some((tr!("keymap.json : {}", p.message), true)),
            Some(_) => Some((tr!("keymap.json : {} problèmes (voir Problèmes)", problems.len()), true)),
            None if announce => Some((t("Raccourcis clavier appliqués").into(), false)),
            None => self.message.take(),
        };
    }

    fn reload_settings(&mut self, ctx: &egui::Context) {
        let (s, err) = Settings::load();
        let font_changed = s.code_font != self.settings.code_font || s.ui_font != self.settings.ui_font;
        let lang_changed = s.language != self.settings.language;
        crate::i18n::set(&s.language);
        self.base_code_size = s.code_font_size;
        if s.lsp != self.settings.lsp {
            self.lsp.restart(&s.lsp);
        }
        let disabled_changed = s.disabled_inspections != self.settings.disabled_inspections || s.inspection_levels != self.settings.inspection_levels || s.diagnostics_level != self.settings.diagnostics_level || s.diagnostics_level_by_source != self.settings.diagnostics_level_by_source;
        let linters_changed = s.linters != self.settings.linters || s.html_validate != self.settings.html_validate;
        let ai_changed = ai_choice(&s) != ai_choice(&self.settings);
        let scan_changed = scan_choice(&s) != scan_choice(&self.settings);
        self.settings = s;
        if scan_changed {
            self.rescan_project(ctx);
        }
        // keymap.json : libellés et raccourcis écrits dans la nouvelle langue.
        if lang_changed {
            self.refresh_keymap_file(false);
        }
        if disabled_changed {
            self.reset_diag_rules();
            self.refilter_all();
        }
        if !self.settings.ai_completion || ai_changed {
            self.stop_ai();
        }
        if linters_changed {
            self.drop_disabled_linters();
        }
        theme::set_palette(&self.settings.syntax_theme);
        crate::textai::configure(&self.settings);
        crate::emmet::configure(&self.settings);
        crate::dbhost::install(&self.settings);
        theme::apply_style(ctx, self.settings.ui_font_size, self.settings.code_font_size);
        if font_changed {
            crate::fonts::install(ctx, self.settings.code_font.as_deref(), self.settings.ui_font.as_deref());
        }
        self.message = Some(match err {
            Some(e) => (e, true),
            None => (t("Réglages appliqués").into(), false),
        });
    }

    /// Les dossiers parcourus ont changé (dépendances, dossiers lourds) : index, Mago et filtre
    /// des constats repartent.
    fn rescan_project(&mut self, ctx: &egui::Context) {
        self.magod = Default::default();
        self.reset_diag_rules();
        self.indexer.start(Some(ctx), &self.root, &self.settings, &self.excluded, true);
        self.refilter_all();
    }

    /// Applique des réglages en cours d'écriture, s'ils sont du JSON valide.
    fn apply_settings_text(&mut self, ctx: &egui::Context, text: &str) {
        match serde_json::from_str::<Settings>(text) {
            Ok(s) => {
                let font_changed = s.code_font != self.settings.code_font || s.ui_font != self.settings.ui_font;
                let lang_changed = s.language != self.settings.language;
                let size_changed = s.code_font_size != self.base_code_size || s.ui_font_size != self.settings.ui_font_size;
                crate::i18n::set(&s.language);
                self.base_code_size = s.code_font_size;
                if s.lsp != self.settings.lsp {
                    self.lsp.restart(&s.lsp);
                }
                let disabled_changed = s.disabled_inspections != self.settings.disabled_inspections || s.inspection_levels != self.settings.inspection_levels || s.diagnostics_level != self.settings.diagnostics_level || s.diagnostics_level_by_source != self.settings.diagnostics_level_by_source;
                let linters_changed = s.linters != self.settings.linters || s.html_validate != self.settings.html_validate;
                let ai_changed = ai_choice(&s) != ai_choice(&self.settings);
                let scan_changed = scan_choice(&s) != scan_choice(&self.settings);
                self.settings = s;
                if scan_changed {
                    self.rescan_project(ctx);
                }
                if lang_changed {
                    self.refresh_keymap_file(false);
                }
                if disabled_changed {
                    self.reset_diag_rules();
                    self.refilter_all();
                }
                if !self.settings.ai_completion || ai_changed {
                    self.stop_ai();
                }
                if linters_changed {
                    self.drop_disabled_linters();
                }
                theme::set_palette(&self.settings.syntax_theme);
                crate::textai::configure(&self.settings);
                crate::emmet::configure(&self.settings);
                crate::dbhost::install(&self.settings);
                if size_changed {
        theme::apply_style(ctx, self.settings.ui_font_size, self.settings.code_font_size);
                }
                if font_changed {
                    crate::fonts::install(ctx, self.settings.code_font.as_deref(), self.settings.ui_font.as_deref());
                }
                self.message = Some((t("Réglages appliqués").into(), false));
            }
            Err(e) => self.message = Some((tr!("Réglages : {}", e), true)),
        }
    }

    fn switch_project(&mut self, ctx: &egui::Context, root: PathBuf) {
        self.git_head.clear();
        self.git = (None, None);
        self.git_marks = (u64::MAX, Default::default());
        self.git_checked = Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
        self.save_all(ctx);
        self.save_session();
        self.recent_files.clear();
        self.bookmarks.clear();
        self.numbered.clear();
        self.breakpoints.clear();
        self.debugger.session = None;
        self.excluded.clear();
        self.sql_db = None;
        self.sql_checked.clear();
        self.tpl_checked.clear();
        self.sql_job = None;
        self.nav_back.clear();
        self.nav_fwd.clear();
        self.nav_last = None;
        self.clear_tabs();
        self.active = 0;
        self.closed.clear();
        // L'ancien projet (arbre, diagnostics, index, inspections) est libéré sur un autre fil,
        // comme ses onglets : des centaines de milliers d'allocations sur un gros projet.
        crate::sheet::app::drop_later((std::mem::take(&mut self.tree), std::mem::take(&mut *self.tool_diags), std::mem::take(&mut self.raw_diags), std::mem::take(&mut self.inspector), std::mem::take(&mut self.indexer), std::mem::take(&mut self.disk_scopes)));
        self.tree.expanded.insert(root.clone());
        // Les lectures en cours de l'ancien projet : abandonnées (son fil s'arrête).
        self.scope_reader = ScopeReader::default();
        self.reset_diag_rules();
        self.magod = Default::default();
        self.runtime_seen.clear();
        self.find = FindBar::default();
        self.root = root.clone();
        #[cfg(target_os = "linux")]
        crate::handoff::set_root(&root);
        self.state.touch_project(&root);
        let excluded: Vec<PathBuf> = self.state.sessions.get(&root).map(|s| s.excluded.clone()).unwrap_or_default();
        self.indexer.start(Some(ctx), &root, &self.settings, &excluded, true);
        self.lsp = crate::lsp::Lsp::new(&root, &self.settings.lsp);
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("Tenet — {}", root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())));
        self.message = Some((tr!("Projet : {}", root.display()), false));
        self.restore_session(ctx);
        self.preloaded.clear();
    }

    /// Recherche dans le projet, dans un nouvel onglet de résultats.
    fn start_grep(&mut self, ctx: &egui::Context, q: String, replace: Option<String>, word: bool, scope: Option<PathBuf>, title: Option<String>) {
        let case = replace.is_some() || word || q.chars().any(char::is_uppercase);
        let query = crate::search::Query { text: q, case, word, ..Default::default() };
        self.start_search(ctx, query, replace, scope, title);
    }

    /// Ouvre un onglet de résultats pour cette recherche (et ce remplacement).
    fn start_search(&mut self, ctx: &egui::Context, q: crate::search::Query, replace: Option<String>, scope: Option<PathBuf>, title: Option<String>) {
        let job = search::grep_query(ctx, &self.root, &q, replace.as_deref(), scope.as_deref(), &self.settings, &self.excluded);
        self.push_tab(Tab::Search(Box::new(SearchTab { query: q.text.clone(), job, selected: 0, replace, replaced: None, q, title, auto_apply: false, view: Default::default() })));
        self.active = self.tabs.len() - 1;
    }

    /// Le mot (identifiant, variable PHP avec son « $ ») à une position de l'onglet actif.
    fn word_at(&mut self, pos: usize) -> Option<String> {
        let t = self.editor()?;
        let w = t.doc.word_at(pos);
        let word = t.doc.rope.slice(w).to_string();
        (!word.trim().is_empty() && word.chars().any(|c| c.is_alphanumeric() || c == '_')).then_some(word)
    }

    /// Alt-F7 : les usages du nom (mot entier) ; une variable PHP, dans son fichier seulement.
    fn find_usages(&mut self, ctx: &egui::Context, pos: usize) {
        // Une définition demandée en encart depuis la déclaration elle-même : ses usages.
        if let Some(from) = self.take_peek_from() {
            self.peek_usages_of(ctx, from);
            return;
        }
        // Une constante locale : dans sa portée, sans les homonymes.
        if let Some((name, hits)) = self.local_const_usages(pos) {
            self.show_local_usages(ctx, name, hits);
            return;
        }
        // Classe, méthode, fonction : par l'arbre de syntaxe, groupés et filtrés par type.
        if let Some((target, label)) = self.usage_target(pos) {
            self.start_usages(ctx, target, label);
            return;
        }
        let Some(word) = self.word_at(pos) else {
            self.message = Some((t("Aucun symbole sous le curseur").into(), false));
            return;
        };
        let file = self.editor().and_then(|t| t.doc.path.clone());
        let local = word.starts_with('$') && word != "$this";
        let title = if local { tr!("Usages de « {} » dans ce fichier", word) } else { tr!("Usages de « {} »", word) };
        self.start_grep(ctx, word, None, true, if local { file } else { None }, Some(title));
    }

    /// Maj-F6 : demande le nouveau nom.
    fn start_rename(&mut self, pos: usize) {
        let Some(word) = self.word_at(pos) else {
            self.message = Some((t("Aucun symbole sous le curseur").into(), false));
            return;
        };
        let local = if word.starts_with('$') && word != "$this" {
            let t = self.editor().expect("onglet actif");
            let line = t.doc.line_of(pos);
            let (a, b) = t.doc.member_at(line).unwrap_or((0, t.doc.len_lines().saturating_sub(1)));
            Some((t.doc.line_start(a), t.doc.line_end(b)))
        } else {
            None
        };
        self.overlay = Overlay::Rename { new: word.clone(), old: word, local };
    }

    /// Renomme : une variable directement dans sa fonction ; un autre symbole dans tout le
    /// projet, d'abord en aperçu (onglet de résultats et bouton Remplacer).
    fn rename(&mut self, ctx: &egui::Context, old: &str, new: &str, local: Option<(usize, usize)>) {
        let new = new.trim();
        if new.is_empty() || new == old {
            return;
        }
        match local {
            Some((a, b)) => {
                let re = word_regex(old);
                let Some(t) = self.editor() else { return };
                let found: Vec<std::ops::Range<usize>> = t.doc.find_all(&re, usize::MAX).into_iter().filter(|r| r.start >= a && r.end <= b).collect();
                let n = found.len();
                t.doc.seal_history();
                t.doc.apply(found.into_iter().map(|r| (r, new.to_string())).collect(), Kind::Other);
                t.doc.seal_history();
                self.message = Some((tr!("{} occurrence(s) renommée(s)", n), false));
            }
            None => {
                let title = tr!("Renommer « {} » en « {} »", old, new);
                self.start_grep(ctx, old.to_string(), Some(new.to_string()), true, None, Some(title));
            }
        }
    }

    /// Ouvre ou ferme la frise d'historique local en bas de l'éditeur actif.
    fn toggle_timeline(&mut self) {
        let Some(e) = self.editor() else { return };
        if e.timeline.take().is_some() {
            return;
        }
        let Some(path) = e.doc.path.clone() else {
            self.message = Some((t("Le fichier n'est pas encore enregistré : il n'a pas d'historique").into(), false));
            return;
        };
        let tab = crate::historyview::HistoryTab::new(path, &e.doc.rope.to_string(), e.doc.version());
        e.timeline = Some(Box::new(tab));
    }

    /// Alt-M : une opération de manipulation de texte sur l'onglet actif.
    fn string_op(&mut self, op: tenet_core::strmanip::Op) {
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        let Some(t) = self.editor() else { return };
        t.doc.seal_history();
        let changed = t.doc.string_op(op, seed);
        t.doc.seal_history();
        t.view.reveal();
        if !changed {
            self.message = Some((crate::i18n::t("Rien à transformer").into(), false));
        }
    }

    /// Ctrl-L : le formateur du langage s'il est installé (rustfmt, ruff, prettier), sinon la
    /// réindentation intégrée ; puis, comme IntelliJ, l'alignement des `=` des affectations
    /// qui se suivent et des `=>` des tableaux PHP.
    fn reformat(&mut self) {
        let Some(t) = self.editor() else { return };
        let path = t.doc.path.clone();
        let only_sel = t.doc.sels.iter().any(|s| !s.is_empty());
        let file = path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let external: Option<(&str, Vec<String>)> = match t.doc.language {
            Language::Rust => Some(("rustfmt", vec!["--edition".into(), "2024".into(), "--emit".into(), "stdout".into()])),
            Language::Python => Some(("ruff", vec!["format".into(), "--stdin-filename".into(), file.clone(), "-".into()])),
            Language::JavaScript | Language::TypeScript | Language::Tsx | Language::Css | Language::Html | Language::Json | Language::Yaml | Language::Markdown => Some(("prettier", vec!["--stdin-filepath".into(), file.clone()])),
            _ => None,
        };
        if !only_sel
            && let Some((prog, args)) = external
            && let Some(out) = run_filter(prog, &args, &t.doc.rope.to_string())
        {
            let (line, col) = t.doc.line_col(t.doc.primary().head);
            let len = t.doc.rope.len_chars();
            t.doc.seal_history();
            if out != t.doc.rope.to_string() {
                t.doc.apply(vec![(0..len, out)], Kind::Other);
                let line = line.min(t.doc.len_lines().saturating_sub(1));
                let p = t.doc.pos(line, col);
                t.doc.set_cursor(p, false);
            }
            // Dans la même étape d'annulation : un Ctrl-Z défait tout le reformatage.
            let aligned = t.doc.align_operators(false).unwrap_or(0);
            t.doc.seal_history();
            self.message = Some((if aligned > 0 { tr!("Code reformaté ({}), {} ligne(s) alignée(s)", prog, aligned) } else { tr!("Code reformaté ({})", prog) }, false));
            return;
        }
        t.doc.seal_history();
        let n = t.doc.reindent(only_sel);
        let aligned = t.doc.align_operators(only_sel);
        t.doc.seal_history();
        self.message = Some((
            match (n, aligned) {
                (Some(n), Some(a)) if a > 0 => tr!("{} ligne(s) réindentée(s), {} alignée(s)", n, a),
                (Some(n), _) => tr!("{} ligne(s) réindentée(s)", n),
                (None, Some(a)) => tr!("{} ligne(s) alignée(s)", a),
                (None, None) => crate::i18n::t("Pas de formateur pour ce langage").to_string(),
            },
            false,
        ));
    }

    /// Lignes des signets du fichier de l'onglet ; ceux dont la ligne a changé sont recalés
    /// sur la ligne de même texte la plus proche.
    /// Lignes des signets du fichier (simples, puis numérotés avec leur chiffre), suivies quand
    /// le texte bouge : une ligne déplacée est retrouvée par son contenu.
    fn bookmark_lines(bookmarks: &mut [(PathBuf, usize, String)], numbered: &mut [(u8, PathBuf, usize, String)], t: &mut EditorTab) -> (Vec<usize>, Vec<(usize, u8)>) {
        let Some(path) = t.doc.path.clone() else { return (Vec::new(), Vec::new()) };
        let v = t.doc.version();
        let n = t.doc.len_lines();
        let relocate = |line: &mut usize, text: &str| {
            if t.marks_version != v && !text.is_empty() && (*line >= n || t.doc.line_text(*line).trim() != text) {
                let found = (1..400).flat_map(|d| [line.checked_sub(d), Some(*line + d)]).flatten().find(|&l| l < n && t.doc.line_text(l).trim() == text);
                if let Some(l) = found {
                    *line = l;
                }
            }
            *line = (*line).min(n.saturating_sub(1));
            *line
        };
        let plain = bookmarks.iter_mut().filter(|b| b.0 == path).map(|b| relocate(&mut b.1, &b.2)).collect();
        let digits = numbered.iter_mut().filter(|b| b.1 == path).map(|b| (relocate(&mut b.2, &b.3), b.0)).collect();
        t.marks_version = v;
        (plain, digits)
    }

    /// Ctrl-Maj-chiffre : pose le signet numéroté sur la ligne (ou l'enlève s'il y est déjà).
    fn toggle_numbered(&mut self, digit: u8) {
        let Some(t) = self.editor() else { return };
        let Some(path) = t.doc.path.clone() else { return };
        let line = t.doc.line_of(t.doc.primary().head);
        let text = t.doc.line_text(line).trim().to_string();
        let here = self.numbered.iter().position(|b| b.0 == digit && b.1 == path && b.2 == line);
        self.numbered.retain(|b| b.0 != digit && !(b.1 == path && b.2 == line));
        if here.is_none() {
            self.numbered.push((digit, path, line, text));
            self.message = Some((tr!("Signet {} posé", digit), false));
        } else {
            self.message = Some((tr!("Signet {} retiré", digit), false));
        }
        self.save_session();
    }

    /// Ctrl-chiffre : va au signet numéroté.
    fn goto_numbered(&mut self, ctx: &egui::Context, digit: u8) {
        match self.numbered.iter().find(|b| b.0 == digit).cloned() {
            Some((_, path, line, _)) => self.open(ctx, &path, Some((line, 0))),
            None => self.message = Some((tr!("Aucun signet {} (Ctrl-Maj-{} pour le poser)", digit, digit), false)),
        }
    }

    // ------------------------------------------------------------------ session

    /// L'état du projet à retrouver à la prochaine ouverture.
    fn session(&self) -> crate::settings::ProjectSession {
        let files = self
            .tabs
            .iter()
            .filter_map(|tab| match tab {
                Tab::Editor(t) => t.doc.path.as_ref().map(|p| crate::settings::FileSession {
                    path: p.clone(),
                    cursor: t.doc.primary().head,
                    scroll: t.view.scroll_y(),
                    folds: t.doc.folds.iter().map(|f| f.0).collect(),
                    // Retenu seulement s'il diffère du réglage pour cette extension.
                    soft_wrap: (t.view.soft_wrap != self.settings.soft_wrap_for(p)).then_some(t.view.soft_wrap),
                }),
                Tab::Sheet(s) if !s.big_text => s.path().map(|p| crate::settings::FileSession { path: p.to_path_buf(), cursor: 0, scroll: 0.0, folds: Vec::new(), soft_wrap: None }),
                Tab::Media(m) => Some(crate::settings::FileSession { path: m.path.clone(), cursor: 0, scroll: 0.0, folds: Vec::new(), soft_wrap: None }),
                Tab::Hex(h) => Some(crate::settings::FileSession { path: h.path.clone(), cursor: usize::try_from(h.cursor()).unwrap_or(usize::MAX), scroll: 0.0, folds: Vec::new(), soft_wrap: None }),
                _ => None,
            })
            .collect();
        let active = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) => t.doc.path.clone(),
            Some(Tab::Sheet(s)) if !s.big_text => s.path().map(Path::to_path_buf),
            Some(Tab::Media(m)) => Some(m.path.clone()),
            Some(Tab::Hex(h)) => Some(h.path.clone()),
            _ => None,
        };
        let mut expanded: Vec<PathBuf> = self.tree.expanded.iter().filter(|p| p.starts_with(&self.root) && **p != self.root).cloned().collect();
        expanded.sort();
        expanded.truncate(500);
        crate::settings::ProjectSession {
            files,
            active,
            expanded,
            show_tree: self.show_tree,
            tree_width: self.tree_width,
            show_problems: self.show_problems,
            problems_height: self.problems_height,
            recent_files: self.recent_files.clone(),
            bookmarks: self.bookmarks.clone(),
            numbered: self.numbered.clone(),
            breakpoints: self.breakpoints.clone(),
            watches: self.debugger.watches.clone(),
            debug_exceptions: self.debugger.exceptions.clone(),
            excluded: self.excluded.to_vec(),
            hide_excluded: self.hide_excluded,
            sql_db: self.sql_db.as_ref().map(|d| (d.conn_id.clone(), d.database.clone())),
            main: match self.main_seen {
                (0, _) => self.state.sessions.get(&self.root).and_then(|s| s.main.clone()),
                (_, main) => main.map(|f| f.key().to_string()),
            },
            split: self.split_session(),
        }
    }

    /// Enregistre la session si elle a changé.
    fn save_session(&mut self) {
        let s = self.session();
        if self.state.sessions.get(&self.root) != Some(&s) {
            self.state.sessions.insert(self.root.clone(), s);
            self.state.save();
        }
    }

    /// Un fichier analysé par le fil du lancement : arrivé, il passe dans `preloaded` ; sinon
    /// son texte seul y est mis (l'analyse le rejoindra, voir `adopt_early_docs`), ou, avec
    /// `wait`, on l'attend.
    fn take_early(&mut self, path: &Path, wait: bool) {
        let Some(early) = &self.early_docs else { return };
        if !early.paths.contains(path) || self.preloaded.contains_key(path) || self.awaiting.contains(path) {
            return;
        }
        let mut found = false;
        for (p, d) in early.rx.try_iter() {
            found |= p == path;
            self.preloaded.insert(p, d);
        }
        if found {
            return;
        }
        if wait {
            let started = Instant::now();
            while let Ok((p, d)) = early.rx.recv() {
                let done = p == path;
                self.preloaded.insert(p, d);
                if done {
                    break;
                }
            }
            if crate::prof::enabled() {
                crate::prof::log(&format!("session : attente de {} (replis) : {:.1} ms", path.display(), started.elapsed().as_secs_f64() * 1000.0));
            }
            return;
        }
        if let Ok(doc) = Document::open_plain(path) {
            self.preloaded.insert(path.to_path_buf(), doc);
            self.awaiting.insert(path.to_path_buf());
        }
    }

    /// Les analyses arrivées du fil du lancement rejoignent leurs onglets.
    fn adopt_early_docs(&mut self) {
        let Some(early) = &self.early_docs else { return };
        let mut done = false;
        loop {
            match early.rx.try_recv() {
                Ok((p, parsed)) => {
                    if !self.awaiting.remove(&p) {
                        continue;
                    }
                    let tab = self.tabs.iter_mut().find_map(|t| match t {
                        Tab::Editor(e) if e.doc.path.as_ref() == Some(&p) => Some(e),
                        _ => None,
                    });
                    if let Some(t) = tab {
                        let quiet = t.seen_version == t.doc.version();
                        t.doc.adopt_syntax(parsed);
                        // Pas une modification : ni linter ni IA relancés pour autant.
                        if quiet {
                            t.seen_version = t.doc.version();
                            t.ai_seen = t.doc.version();
                        }
                        crate::prof::startup(&format!("session : analyse de {} reprise", p.display()));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        if done || self.awaiting.is_empty() {
            self.early_docs = None;
            // Un fichier que le fil n'a pas pu lire : analysé ici.
            for p in std::mem::take(&mut self.awaiting) {
                for t in &mut self.tabs {
                    if let Tab::Editor(e) = t
                        && e.doc.path.as_ref() == Some(&p)
                        && let Ok(parsed) = Document::open(&p)
                    {
                        e.doc.adopt_syntax(parsed);
                    }
                }
            }
        }
    }

    /// Rouvre les onglets, les dossiers dépliés et les panneaux du projet comme on les a laissés.
    fn restore_session(&mut self, ctx: &egui::Context) {
        let Some(sess) = self.state.sessions.get(&self.root).cloned() else { return };
        self.show_tree = sess.show_tree;
        self.tree_width = sess.tree_width.clamp(160.0, 600.0);
        self.show_problems = sess.show_problems;
        self.problems_height = sess.problems_height.clamp(80.0, 600.0);
        self.recent_files = sess.recent_files.into_iter().filter(|p| p.is_file()).collect();
        self.bookmarks = sess.bookmarks.into_iter().filter(|b| b.0.is_file()).collect();
        self.numbered = sess.numbered.into_iter().filter(|b| b.1.is_file()).collect();
        self.breakpoints = sess.breakpoints.into_iter().filter(|b| b.path.is_file()).collect();
        self.debugger.watches = sess.watches;
        self.debugger.exceptions = sess.debug_exceptions;
        self.hide_excluded = sess.hide_excluded;
        *self.excluded = sess.excluded.into_iter().filter(|d| d.starts_with(&self.root) && d.is_dir()).collect();
        self.sql_db = sess.sql_db.map(|(c, d)| crate::sqlcheck::SqlDb::open(ctx, &c, &d));
        for d in sess.expanded {
            if d.starts_with(&self.root) && d.is_dir() {
                self.tree.expanded.insert(d);
            }
        }
        // Les fichiers sont lus et analysés en parallèle, puis ouverts dans l'ordre. Au
        // lancement, c'est déjà fait (voir `Early`). Les tableaux et les gros fichiers ne passent
        // pas par l'éditeur : rien à lire d'avance.
        for f in &sess.files {
            // Un onglet replié attend son analyse (les replis en dépendent) : pas de saut à
            // l'arrivée.
            self.take_early(&f.path, !f.folds.is_empty());
        }
        let paths: Vec<PathBuf> = sess.files.iter().map(|f| f.path.clone()).filter(|p| !self.preloaded.contains_key(p) && p.is_file() && crate::sheet::route(p, false).is_none() && crate::mediaview::route(p).is_none()).collect();
        if !paths.is_empty() {
            let more = crate::prof::time("session : lecture et analyse", || preload(&paths));
            self.preloaded.extend(more);
        }
        crate::docpop::warm(self.preloaded.values().map(|d| d.language).collect());
        // Sans analyse : seul l'onglet affiché sera analysé (et les autres en y arrivant).
        self.quiet_open = true;
        for f in &sess.files {
            if !f.path.is_file() {
                continue;
            }
            self.open(ctx, &f.path, None);
            if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active)
                && t.doc.path.as_ref() == Some(&f.path)
            {
                for &l in &f.folds {
                    if l < t.doc.len_lines() && !t.doc.is_folded(l) {
                        t.doc.toggle_fold(l);
                    }
                }
                t.doc.set_cursor(f.cursor.min(t.doc.rope.len_chars()), false);
                if let Some(w) = f.soft_wrap {
                    t.view.soft_wrap = w;
                }
                t.view.restore_scroll(f.scroll);
            }
            if let Some(Tab::Hex(h)) = self.tabs.get_mut(self.active)
                && h.path == f.path
            {
                h.set_cursor(f.cursor as u64);
            }
        }
        self.quiet_open = false;
        if let Some(a) = &sess.active
            && let Some(i) = self.tabs.iter().position(|t| match t {
                Tab::Editor(e) => e.doc.path.as_ref() == Some(a),
                Tab::Sheet(s) => s.path().is_some_and(|p| p == a.as_path() || std::fs::canonicalize(a).is_ok_and(|c| c == p)),
                Tab::Hex(h) => h.path == *a,
                _ => false,
            })
        {
            self.active = i;
        }
        if let Some(s) = &sess.split {
            self.restore_split(s);
        }
        self.nav_last = None;
    }

    /// Fichiers récents, et historique de navigation : un changement de fichier ou un saut de
    /// plus de 12 lignes est un nouvel emplacement.
    fn track_locations(&mut self) {
        let cur = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) => t.doc.path.clone().map(|p| (p, t.doc.primary().head, t.doc.line_of(t.doc.primary().head))),
            _ => None,
        };
        if let Some((p, _, _)) = &cur
            && self.recent_files.first() != Some(p)
        {
            self.recent_files.retain(|r| r != p);
            self.recent_files.insert(0, p.clone());
            self.recent_files.truncate(50);
        }
        if let (Some((lp, lpos, lline)), Some((p, _, line))) = (&self.nav_last, &cur) {
            let jump = lp != p || lline.abs_diff(*line) > 12;
            if jump && !self.nav_moving {
                let (lp, lpos, lline) = (lp.clone(), *lpos, *lline);
                self.note_location(&lp, lline, lpos, false);
                self.nav_back.push((lp, lpos));
                if self.nav_back.len() > 100 {
                    self.nav_back.remove(0);
                }
                self.nav_fwd.clear();
            }
        }
        if cur.is_some() {
            self.nav_last = cur;
        }
        self.nav_moving = false;
    }

    /// Ctrl-Alt-← / → : l'emplacement précédent ou suivant.
    fn navigate(&mut self, ctx: &egui::Context, back: bool) {
        let target = if back { self.nav_back.pop() } else { self.nav_fwd.pop() };
        let Some((path, pos)) = target else { return };
        if let Some((p, here, _)) = self.nav_last.clone() {
            if back { self.nav_fwd.push((p, here)) } else { self.nav_back.push((p, here)) }
        }
        self.nav_moving = true;
        self.open(ctx, &path, None);
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
            t.doc.set_cursor(pos.min(t.doc.rope.len_chars()), false);
            t.doc.reveal_cursors();
            t.view.reveal();
        }
    }

    fn start_dialog(&mut self, ctx: &egui::Context, kind: DialogKind) {
        let (title, start) = match kind {
            DialogKind::OpenFile => (t("Ouvrir un fichier"), self.root.clone()),
            DialogKind::SaveAs => (t("Enregistrer sous"), self.editor().and_then(|e| e.doc.path.clone()).unwrap_or_else(|| self.root.clone())),
            DialogKind::OpenProject => (t("Ouvrir un projet"), self.root.clone()),
        };
        self.dialog = Some((kind, crate::platform::file_dialog(ctx, kind, title, start)));
    }

    fn poll_dialog(&mut self, ctx: &egui::Context) {
        let Some((kind, slot)) = &self.dialog else {
            return;
        };
        let Some(result) = slot.lock().unwrap().take() else {
            return;
        };
        let kind = *kind;
        self.dialog = None;
        let Some(path) = result else { return };
        match kind {
            DialogKind::OpenFile if std::mem::take(&mut self.dialog_for_icon) => self.set_project_icon(ctx, Some(path.to_string_lossy().into_owned())),
            DialogKind::OpenFile => self.open(ctx, &path, None),
            DialogKind::OpenProject => self.switch_project(ctx, path),
            DialogKind::SaveAs => {
                if let Some(t) = self.editor() {
                    t.doc.path = Some(path.clone());
                    t.doc.language = Language::from_path_text(&path, &t.doc.rope.to_string());
                }
                let i = self.active;
                self.save_tab(ctx, i);
                if let Some(parent) = path.parent() {
                    self.tree.forget(parent);
                }
            }
        }
    }

    // ------------------------------------------------------------------ commandes

    /// Les signatures du fichier de l'onglet, recalculées quand il change. Au-delà de
    /// SYNC_SIGS_BYTES, sur un autre fil : les précédentes servent en attendant (un nouvel appel
    /// sous le curseur ou un survol dans un fichier de 10 Mo coûtaient 35 à 45 ms d'image).
    fn tab_sigs(t: &mut EditorTab) -> std::sync::Arc<Vec<tenet_core::signature::Signature>> {
        let v = t.doc.version();
        if t.sigs.0 == v {
            return t.sigs.1.clone();
        }
        if t.doc.rope.len_bytes() > SYNC_SIGS_BYTES && !t.doc.awaits_syntax() {
            let done = t.sigs_job.as_ref().and_then(|(jv, slot)| slot.lock().unwrap_or_else(|e| e.into_inner()).take().map(|s| (*jv, s)));
            if let Some((jv, sigs)) = done {
                t.sigs = (jv, Arc::new(sigs));
                t.sigs_at = Instant::now();
                t.sigs_job = None;
            }
            if t.sigs.0 != v && t.sigs_job.is_none() {
                let slot: SigsSlot = Default::default();
                let (out, snap) = (slot.clone(), t.doc.snapshot());
                std::thread::spawn(move || *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(snap.signatures()));
                t.sigs_job = Some((v, slot));
            }
            return t.sigs.1.clone();
        }
        t.sigs = (v, std::sync::Arc::new(t.doc.signatures()));
        t.sigs_at = Instant::now();
        t.sigs.1.clone()
    }

    /// Les signatures pour les indications de paramètres, à chaque image : pendant la frappe,
    /// recalculées au plus toutes les 300 ms (un parcours de tout le fichier à chaque lettre
    /// sinon), et à jour 300 ms après la dernière.
    fn tab_sigs_relaxed(t: &mut EditorTab, ctx: &egui::Context) -> std::sync::Arc<Vec<tenet_core::signature::Signature>> {
        const EVERY: Duration = Duration::from_millis(300);
        // Mode simplifié : pas d'aide aux paramètres.
        if t.doc.simplified.is_some() {
            return Default::default();
        }
        // Fichier de plus de 32 Ko : le parcours (3 ms pour 3 000 lignes, des dizaines de ms
        // pour un gros fichier) se fait sur un autre fil, comme Zed calcule ce qui dérive du
        // texte en tâche de fond ; les signatures précédentes servent en attendant. Pendant la
        // frappe, un calcul au plus toutes les 300 ms (sauf gros fichier : dès le précédent
        // fini, comme avant).
        if (t.doc.outline_heavy() || t.doc.rope.len_bytes() > 32 * 1024) && !t.doc.awaits_syntax() {
            let v = t.doc.version();
            let done = t.sigs_job.as_ref().and_then(|(jv, slot)| slot.lock().unwrap_or_else(|e| e.into_inner()).take().map(|s| (*jv, s)));
            if let Some((jv, sigs)) = done {
                t.sigs = (jv, Arc::new(sigs));
                t.sigs_at = Instant::now();
                t.sigs_job = None;
            }
            let age = t.sigs_at.elapsed();
            let wait = !t.doc.outline_heavy() && t.sigs.0 != u64::MAX && age < EVERY;
            if t.sigs.0 != v && t.sigs_job.is_none() && wait {
                ctx.request_repaint_after(EVERY - age);
            } else if t.sigs.0 != v && t.sigs_job.is_none() {
                let slot: SigsSlot = Default::default();
                let (out, ctx, snap) = (slot.clone(), ctx.clone(), t.doc.snapshot());
                std::thread::spawn(move || {
                    *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(snap.signatures());
                    // Lues en haut de la zone d'édition, avant son dessin : une image suffit.
                    crate::platform::wake_once(&ctx);
                });
                t.sigs_job = Some((v, slot));
            }
            return t.sigs.1.clone();
        }
        let age = t.sigs_at.elapsed();
        if t.sigs.0 != t.doc.version() && t.sigs.0 != u64::MAX && age < EVERY {
            ctx.request_repaint_after(EVERY - age);
            return t.sigs.1.clone();
        }
        Self::tab_sigs(t)
    }

    fn rel_path(root: &Path, t: &EditorTab) -> String {
        t.doc.path.as_deref().map(|p| p.strip_prefix(root).unwrap_or(p).display().to_string()).unwrap_or_default()
    }

    /// Aide aux paramètres : l'appel qui entoure le curseur, recherché quand le texte ou le
    /// curseur bougent. `force` (Ctrl-Maj-P) la rouvre après un Échap.
    /// Rend (curseur, parenthèse de l'appel) quand le serveur de langage est à interroger :
    /// un nouvel appel dans un langage sans documentation intégrée (Python).
    ///
    /// Les signatures d'un gros fichier (voir `tab_sigs_relaxed`) ne sont pas recalculées ici à
    /// chaque frappe : un appel que l'aide ne connaît pas (méthode d'un autre fichier, fonction
    /// pas encore écrite) parcourait tout le fichier à chaque lettre tapée entre ses
    /// parenthèses (3,3 ms d'image sur 4 700 lignes de PHP). Celles d'il y a au plus 300 ms
    /// servent, et la recherche est refaite à l'arrivée des nouvelles. Ctrl-Maj-P (`force`)
    /// attend les signatures à jour.
    fn update_param_popup(t: &mut EditorTab, ctx: &egui::Context, root: &Path, index: Option<&crate::project::ProjectIndex>, enabled: bool, force: bool) -> Option<(usize, usize)> {
        if !(enabled || force) {
            return None;
        }
        let key = (t.doc.version(), t.doc.primary().head);
        let moved = key != t.param_key;
        if !moved && !force {
            if !t.param_stale {
                return None;
            }
            // Les signatures attendues sont-elles arrivées ?
            let _ = Self::tab_sigs_relaxed(t, ctx);
            if t.sigs.0 != t.doc.version() {
                return None;
            }
        }
        t.param_key = key;
        t.param_stale = false;
        // La documentation de Ctrl-Q suit le curseur : elle se ferme s'il bouge.
        if (moved || force) && t.view.doc_popup.as_ref().is_some_and(|d| !d.hover) {
            t.view.doc_popup = None;
        }
        let head = t.doc.primary().head;
        let Some(call) = (t.doc.primary().is_empty() && t.doc.sels.len() == 1).then(|| t.doc.call_at(head)).flatten() else {
            t.view.param_popup = None;
            return None;
        };
        if force {
            t.view.param_dismissed = None;
        }
        if t.view.param_dismissed == Some(call.open) {
            t.view.param_popup = None;
            return None;
        }
        t.view.param_dismissed = None;
        // Même appel, autre argument : on garde les signatures trouvées.
        if let Some(p) = &mut t.view.param_popup
            && p.anchor == call.open
            && !force
        {
            p.arg = Some(call.arg);
            return None;
        }
        let big = (t.doc.outline_heavy() || t.doc.rope.len_bytes() > 32 * 1024) && !t.doc.awaits_syntax();
        let sigs = if big && !force { Self::tab_sigs_relaxed(t, ctx) } else { Self::tab_sigs(t) };
        t.param_stale = big && !force && t.doc.simplified.is_none() && t.sigs.0 != t.doc.version();
        let lang = t.doc.language;
        let entries = crate::docpop::for_call(lang, &call, &sigs, &Self::rel_path(root, t), index);
        t.view.param_popup = (!entries.is_empty()).then_some(crate::docpop::Popup { entries, lang, arg: Some(call.arg), anchor: call.open, hover: false, short: false, quick: None, path: None, url: None });
        // Sans documentation intégrée, le serveur sait mieux (fonctions de la bibliothèque,
        // homonymes du projet) : sa réponse remplace ce que l'index a trouvé.
        (!crate::docpop::has_builtin_docs(lang)).then_some((head, call.open))
    }

    /// Autocomplétion par l'IA : une demande part après une courte pause de frappe, quand le
    /// curseur est en fin de ligne (ou seulement suivi de fermetures) ; la proposition arrive
    /// au fil de l'eau et s'affiche en texte fantôme.
    /// Autocomplétion par l'IA désactivée : plus de proposition affichée, serveur arrêté.
    fn stop_ai(&mut self) {
        self.ai = None;
        for t in &mut self.tabs {
            if let Tab::Editor(t) = t {
                t.view.ghost = None;
            }
        }
    }

    fn update_ai(ctx: &egui::Context, ai: &mut crate::ai::Ai, t: &mut EditorTab, settings: &crate::settings::Settings, rel: String) {
        let (version, head) = (t.doc.version(), t.doc.primary().head);
        // Échap : tout s'arrête tout de suite, demande en cours comme demande prévue.
        if std::mem::take(&mut t.view.ai_stop) {
            if t.ai_req.take().is_some() {
                ai.cancel();
            }
            t.ai_due = None;
            t.view.ghost = None;
            t.ai_seen = version;
            return;
        }
        // Réception
        if let Some((id, pos, ver)) = t.ai_req {
            if ver != version || pos != head {
                ai.cancel();
                t.ai_req = None;
            } else if let Some((text, done)) = ai.answer(id) {
                let clean = clean_proposal(&t.doc, pos, &text);
                if !clean.is_empty() && !t.view.completion_open() {
                    t.view.ghost = Some(crate::editor::Ghost { pos, text: clean, version });
                }
                if done {
                    t.ai_req = None;
                }
            }
        }
        // Une frappe au clavier qui modifie le texte (pas un déplacement, un collage, une
        // commande ni une génération) programme une demande.
        if version != t.ai_seen {
            t.ai_seen = version;
            t.ai_due = None;
            if t.view.ghost.is_none() && t.view.typed_version == Some(version) && eligible(&t.doc) {
                // IA distante : une pause plus longue, chaque demande compte dans le quota.
                let ms = if ai.remote().is_some() { settings.ai_delay_ms.max(350) } else { settings.ai_delay_ms };
                let delay = Duration::from_millis(ms.clamp(0, 2000));
                t.ai_due = Some((Instant::now() + delay, version, head));
                ctx.request_repaint_after(delay);
            }
        }
        if let Some((due, ver, pos)) = t.ai_due {
            if ver != version || pos != head {
                t.ai_due = None;
            } else if Instant::now() >= due {
                t.ai_due = None;
                let line = t.doc.line_of(head);
                // Début du préfixe aligné sur 16 lignes : il ne bouge pas pendant la frappe,
                // le serveur garde son calcul en cache.
                let start = line.saturating_sub(80) / 16 * 16;
                let end_line = (line + 40).min(t.doc.len_lines());
                let a = t.doc.line_start(start);
                let b = if end_line >= t.doc.len_lines() { t.doc.rope.len_chars() } else { t.doc.line_start(end_line) };
                let prefix = t.doc.rope.slice(a..head).to_string();
                let suffix = t.doc.rope.slice(head..b).to_string();
                if let Some(id) = ai.request(prefix, suffix, settings.ai_max_lines.clamp(1, 40), rel, t.doc.language.name().to_string()) {
                    t.ai_req = Some((id, head, version));
                }
            } else {
                ctx.request_repaint_after(due - Instant::now());
            }
        }
    }

    /// Documentation du nom à cette position (Ctrl-Q, ou survol ; `short` : Ctrl + survol).
    /// Une variable ou une constante montre son type et sa valeur.
    fn show_doc(&mut self, ctx: &egui::Context, pos: usize, hover: bool, short: bool) {
        // Un chemin calculé (PHP) : où il mène.
        if let Some(p) = self.php_path_at(pos) {
            let view = crate::phppaths::PathView::new(&p, &self.root);
            if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
                let lang = t.doc.language;
                t.view.doc_popup = Some(crate::docpop::Popup { entries: Vec::new(), lang, arg: None, anchor: pos, hover, short, quick: None, path: Some(Box::new(view)), url: None });
                return;
            }
        }
        if let Some(q) = self.quick_info(pos)
            && let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active)
        {
            let lang = t.doc.language;
            t.view.doc_popup = Some(crate::docpop::Popup { entries: Vec::new(), lang, arg: None, anchor: pos, hover, short, quick: Some(Box::new(q)), path: None, url: None });
            return;
        }
        let index = self.indexer.current();
        let root = self.root.clone();
        let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) else { return };
        let Some(target) = t.doc.doc_target(pos) else {
            if !hover {
                self.message = Some((crate::i18n::t("Pas de documentation ici").into(), false));
            }
            return;
        };
        let sigs = Self::tab_sigs(t);
        let lang = t.doc.language;
        let entries = crate::docpop::for_target(lang, &target, &sigs, &Self::rel_path(&root, t), index.as_deref());
        // Rien dans l'index, ou un langage sans documentation intégrée (Python : l'index
        // prendrait la méthode `get` du projet pour celle d'un dict) : le serveur de langage
        // d'abord (Event::Hover), l'index s'il ne sait rien.
        if (entries.is_empty() || !crate::docpop::has_builtin_docs(lang))
            && let Some(path) = &t.doc.path
            && self.lsp.hover(ctx, path, &t.doc, pos)
        {
            self.hover_pending = (hover, short);
            self.hover_fallback = entries;
            return;
        }
        if entries.is_empty() {
            if !hover {
                self.message = Some((crate::i18n::t("Pas de documentation trouvée").into(), false));
            }
            return;
        }
        t.view.doc_popup = Some(crate::docpop::Popup { entries, lang, arg: None, anchor: pos, hover, short, quick: None, path: None, url: None });
    }

    /// Un outil vient d'être installé (fenêtre des outils) : ce qui en dépend repart.
    fn tool_installed(&mut self, ctx: &egui::Context, id: &str) {
        // Un débogage attendait cet adaptateur (ou Node.js) : il part.
        if let Some((want, req)) = self.debugger.waiting.clone()
            && (want == id || id == "node")
        {
            self.debugger.start(ctx, req, self.breakpoints.clone());
        }
        match id {
            // L'autocomplétion relance son serveur avec le nouveau programme ou modèle.
            "llama" | "model-fim" | "model-instruct" => self.ai = None,
            "node" | "lsp-servers" => {
                crate::lint::forget_tools();
                self.lsp.restart(&self.settings.lsp);
            }
            _ => crate::lint::forget_tools(),
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.deploy_win.open || self.about.open || self.tools_win.open || self.secaudit.open {
            return;
        }
        // Signets numérotés : Ctrl-Maj-chiffre pose, Ctrl-chiffre y va. La touche physique
        // compte (Maj-1 donne « ! » en QWERTY, « 1 » en AZERTY).
        if !self.term_focused && !self.db_mode && matches!(self.overlay, Overlay::None) {
            let digits = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
            let mut hit = None;
            ctx.input_mut(|i| {
                i.events.retain(|e| {
                    if let egui::Event::Key { key, physical_key, pressed, modifiers, .. } = e
                        && modifiers.command
                        && !modifiers.alt
                        && let Some(d) = digits.iter().position(|k| *k == physical_key.unwrap_or(*key))
                    {
                        if *pressed {
                            hit = Some((d as u8 + 1, modifiers.shift));
                        }
                        return false;
                    }
                    // Le texte « ! » ou « & » que Ctrl-Maj-1 pourrait produire.
                    !(hit.is_some() && matches!(e, egui::Event::Text(_)))
                });
            });
            match hit {
                Some((d, true)) => self.toggle_numbered(d),
                Some((d, false)) => self.goto_numbered(ctx, d),
                None => {}
            }
        }
        let mut run = Vec::new();
        let sheet_mode = !self.term_focused && !self.db_mode && matches!(self.tabs.get(self.active), Some(Tab::Sheet(_)));
        ctx.input_mut(|i| {
            // Ceux de keymap.json appliqué, à la combinaison exacte.
            let keymap = crate::keymap::current();
            let term_focused = self.term_focused;
            // Bases de données : le module base de données garde ses touches (Ctrl-Entrée, F5, F9…) ; seules les
            // commandes de la fenêtre restent à tenet.
            let db_mode = self.db_mode;
            // Onglet de données : il garde ses touches (Ctrl-S, Ctrl-Z, Ctrl-F, Ctrl-G, F2, F3,
            // Ctrl-D, Ctrl-E, Ctrl-B…) ; à tenet, celles de la fenêtre, des onglets et du projet.
            let debugging = self.debugger.active();
            // Le sélecteur de projet garde Ctrl-O (parcourir les dossiers dans le sélecteur) :
            // sinon « Ouvrir un fichier » lancerait le dialogue du système.
            let projects_open = matches!(self.overlay, Overlay::Projects { .. });
            let allow = |cmd: Cmd| {
                !(projects_open && cmd == Cmd::OpenFile) &&
                // F7, F8, Maj-F8, Ctrl-F2, Ctrl-F5 : au débogueur seulement pendant une session
                // (la comparaison garde F7 pour aller à la différence suivante).
                !(!debugging && matches!(cmd, Cmd::DebugStepOver | Cmd::DebugStepInto | Cmd::DebugStepOut | Cmd::DebugStop | Cmd::DebugRestart | Cmd::DebugResume | Cmd::DebugRunToCursor | Cmd::DebugEvaluate))
                    && !(term_focused && cmd != Cmd::Terminal)
                    && !(db_mode && !matches!(cmd, Cmd::Databases | Cmd::Terminal | Cmd::Palette | Cmd::GotoFile | Cmd::OpenProject | Cmd::Quit | Cmd::Settings | Cmd::Keymap | Cmd::FindInProject))
                    && !(sheet_mode && !SHEET_KEEPS.contains(&cmd))
            };
            let mut alt_text: Vec<char> = Vec::new();
            i.events.retain(|ev| {
                let egui::Event::Key { key, pressed: true, modifiers, .. } = ev else { return true };
                let Some(cmd) = keymap.command(commands::Scope::App, *key, *modifiers, allow) else { return true };
                run.push(cmd);
                // Alt-0, Alt-1… : la touche arrive aussi en texte, qu'aucun champ ne doit recevoir.
                if modifiers.alt {
                    alt_text.extend(key.symbol_or_name().chars().next());
                }
                false
            });
            for c in alt_text {
                i.events.retain(|ev| !matches!(ev, egui::Event::Text(t) if t.chars().eq(std::iter::once(c))));
            }
            // Les boutons « précédent » et « suivant » de la souris.
            if !db_mode {
                for ev in &i.events {
                    if let egui::Event::PointerButton { button, pressed: true, .. } = ev {
                        match button {
                            egui::PointerButton::Extra1 => run.push(Cmd::NavBack),
                            egui::PointerButton::Extra2 => run.push(Cmd::NavForward),
                            _ => {}
                        }
                    }
                }
            }
        });
        for cmd in run {
            self.run(ctx, cmd);
        }
    }

    /// Commandes d'édition, sur le document actif. Faux si la commande n'en est pas une.
    fn run_edit(&mut self, ctx: &egui::Context, cmd: Cmd) -> bool {
        // Multibuffer : les occurrences passent d'un extrait à l'autre, et des curseurs réunis
        // reçoivent chaque commande.
        if let Some(m) = self.keyed_multi()
            && let Some(done) = multi::shared_command(m, ctx, cmd)
        {
            return done;
        }
        // L'éditeur actif, ou l'extrait de multibuffer qui a le clavier.
        let (doc, view) = if self.peek_has_keys() || matches!(self.tabs.get(self.active), Some(Tab::Multi(_))) {
            let Some(m) = self.keyed_multi() else { return false };
            let Some(i) = m.buf.focused() else { return false };
            let e = &mut m.buf.excerpts[i];
            (&mut e.doc, &mut e.view)
        } else {
            match self.tabs.get_mut(self.active) {
                Some(Tab::Editor(t)) => (&mut t.doc, &mut t.view),
                _ => return false,
            }
        };
        if !edit_command(ctx, doc, view, cmd) {
            return false;
        }
        view.reveal();
        view.focus();
        true
    }

    fn run(&mut self, ctx: &egui::Context, cmd: Cmd) {
        if let Some(g) = &mut self.guide {
            g.on_command(cmd);
        }
        // Les commandes que l'onglet de données reprend (menus, palette).
        if let Some(Tab::Sheet(s)) = self.tabs.get_mut(self.active) {
            use crate::sheet::app::Command as S;
            let c = match cmd {
                Cmd::Save => Some(S::Save),
                Cmd::SaveAs => Some(S::SaveAs),
                Cmd::Undo => Some(S::Undo),
                Cmd::Redo => Some(S::Redo),
                Cmd::Find | Cmd::Replace => Some(S::Find),
                // Ctrl-G (méthode du fichier) n'a pas de sens dans un tableau : la ligne, comme
                // « Ligne… » (Ctrl-Maj-G).
                Cmd::GotoLine | Cmd::GotoMember => Some(S::GoTo),
                _ => None,
            };
            if let Some(c) = c {
                s.command(c, ctx);
                if cmd == Cmd::Save {
                    self.save_all(ctx);
                }
                return;
            }
        }
        // Celles des textes en lecture seule : comparaison, version passée d'un fichier.
        match (cmd, self.tabs.get_mut(self.active)) {
            (Cmd::Copy, Some(Tab::Diff(d))) => return d.copy(ctx),
            (Cmd::SelectAll, Some(Tab::Diff(d))) => return d.select_all(),
            (Cmd::SoftWrap, Some(Tab::Diff(_))) => {
                self.state.diff_no_wrap = !self.state.diff_no_wrap;
                self.state.save();
                return;
            }
            (Cmd::Copy | Cmd::SelectAll, Some(Tab::Editor(e))) => {
                if let Some(h) = e.timeline.as_mut().filter(|h| h.past()) {
                    return if cmd == Cmd::Copy { h.copy(ctx) } else { h.select_all() };
                }
            }
            _ => {}
        }
        // Celles que l'éditeur hexa reprend.
        if let Some(Tab::Hex(h)) = self.tabs.get_mut(self.active) {
            let handled = match cmd {
                Cmd::Save => {
                    h.save();
                    self.save_all(ctx);
                    true
                }
                Cmd::Undo => {
                    h.undo();
                    true
                }
                Cmd::Redo => {
                    h.redo();
                    true
                }
                Cmd::Find | Cmd::Replace => {
                    h.open_find();
                    true
                }
                Cmd::FindNext | Cmd::FindPrev => {
                    h.find_next(cmd == Cmd::FindNext);
                    true
                }
                Cmd::GotoLine | Cmd::GotoMember => {
                    h.open_goto();
                    true
                }
                Cmd::SelectAll => {
                    h.select_all();
                    true
                }
                Cmd::Copy | Cmd::Cut => {
                    h.copy(ctx, cmd == Cmd::Cut);
                    true
                }
                Cmd::Paste => {
                    if let Some(text) = crate::platform::clipboard_text() {
                        h.paste_text(&text);
                    }
                    true
                }
                Cmd::HexEdit => true,
                _ => false,
            };
            if handled {
                return;
            }
        }
        if self.run_edit(ctx, cmd) {
            return;
        }
        match cmd {
            Cmd::HexEdit => {
                let path = match self.tabs.get(self.active) {
                    Some(Tab::Media(m)) => Some(m.path.clone()),
                    _ => self.current_file(),
                };
                match path {
                    Some(p) => self.open_hex(&p),
                    None => self.message = Some((t("Ouvrez d'abord un fichier").into(), true)),
                }
            }
            Cmd::NewFile => {
                let at = (self.active + 1).min(self.tabs.len());
                self.insert_tab(at, Tab::Editor(Box::new(EditorTab::new(Document::new("", Language::Plain)))));
                self.active = at;
            }
            Cmd::OpenFile => self.start_dialog(ctx, DialogKind::OpenFile),
            Cmd::OpenProject => {
                let bases = project_bases(&self.state.recent_projects, &self.root);
                let anchor = self.projects_anchor.take();
                self.projects_opened = ctx.cumulative_frame_nr();
                self.overlay = Overlay::Projects { query: String::new(), job: search::find_repos(ctx, &bases), selected: 0, anchor };
            }
            Cmd::Save => {
                // Comme IntelliJ, Ctrl-S enregistre tout (le fichier actif d'abord, pour le message).
                let i = self.active;
                if matches!(self.tabs.get(i), Some(Tab::Editor(_))) {
                    self.save_tab(ctx, i);
                }
                if matches!(self.tabs.get(i), Some(Tab::Multi(_))) {
                    self.save_multi(ctx);
                }
                self.save_all(ctx);
            }
            Cmd::PeekDefinition => self.peek_definition(ctx),
            Cmd::PeekUsages => self.peek_usages(ctx),
            Cmd::OpenMultibuffer => self.multibuffer_here(),
            Cmd::MultibufferProblems => self.multibuffer_from_problems(),
            Cmd::MultibufferChanges => self.multibuffer_from_changes(),
            Cmd::SaveAs => self.start_dialog(ctx, DialogKind::SaveAs),
            Cmd::SaveAll => self.save_all(ctx),
            Cmd::CloseTab => self.close(ctx, self.active),
            Cmd::ReopenTab => {
                if let Some(p) = self.closed.pop() {
                    self.open(ctx, &p, None);
                }
            }
            Cmd::NavBack => self.navigate(ctx, true),
            Cmd::ToggleBookmark => {
                if let Some(t) = self.editor()
                    && let Some(path) = t.doc.path.clone()
                {
                    let line = t.doc.line_of(t.doc.primary().head);
                    let text = t.doc.line_text(line).trim().to_string();
                    match self.bookmarks.iter().position(|b| b.0 == path && b.1 == line) {
                        Some(i) => {
                            self.bookmarks.remove(i);
                        }
                        None => self.bookmarks.push((path, line, text)),
                    }
                }
            }
            Cmd::ShowBookmarks => {
                if self.bookmarks.is_empty() && self.numbered.is_empty() {
                    self.message = Some((t("Aucun signet (F11 pour en poser un)").into(), false));
                } else {
                    let root = self.root.clone();
                    let mut numbered = self.numbered.clone();
                    numbered.sort_by_key(|b| b.0);
                    let label = |l: &usize, text: &String| if text.is_empty() { format!("{}", l + 1) } else { text.chars().take(90).collect::<String>() };
                    let items = numbered
                        .iter()
                        .map(|(d, p, l, text)| (format!("{d}  {}", label(l, text)), format!("Ctrl-{d} · {}:{}", p.strip_prefix(&root).unwrap_or(p).display(), l + 1), p.clone(), *l))
                        .chain(self.bookmarks.iter().map(|(p, l, text)| (label(l, text), format!("{}:{}", p.strip_prefix(&root).unwrap_or(p).display(), l + 1), p.clone(), *l)))
                        .collect();
                    self.overlay = Overlay::Choose { title: t("Signets").to_string(), items, selected: 0 };
                }
            }
            Cmd::MarkdownPreview => {
                if let Some(t) = self.editor() {
                    crate::mdview::cycle(&mut t.view, &t.doc);
                }
            }
            Cmd::ToggleBlame => {
                let root = self.root.clone();
                // Depuis un diff ou un historique : le fichier concerné s'ouvre, annoté.
                if self.editor().is_none() {
                    let Some(p) = self.current_file() else {
                        self.message = Some((t("Ouvrez d'abord un fichier").into(), true));
                        return;
                    };
                    self.open(ctx, &p, None);
                }
                if let Some(t) = self.editor() {
                    if t.blame.is_some() {
                        t.blame = None;
                    } else if let Some(p) = t.doc.path.clone() {
                        let contents = t.doc.is_dirty().then(|| t.doc.rope.to_string());
                        t.blame = Some(crate::history::blame(ctx, &root, &p, contents));
                        t.blame_shown = (None, t.doc.version(), Instant::now());
                    }
                }
            }
            Cmd::LocalHistory => {
                self.toggle_timeline();
            }
            Cmd::Terminal => {
                if self.terminals.is_empty() {
                    self.new_terminal(ctx, None);
                } else if self.show_terminal && self.term_focused {
                    self.show_terminal = false;
                } else {
                    self.show_terminal = true;
                    self.term_focus_request = true;
                }
            }
            Cmd::ClaudeCode => self.new_terminal(ctx, Some("claude")),
            Cmd::ExternalTerminal => {
                if let Err(e) = crate::platform::open_terminal(&self.root) {
                    self.message = Some((tr!("Terminal : {}", e), true));
                }
            }
            Cmd::Reformat => self.reformat(),
            Cmd::StringManipulation => self.overlay = Overlay::Strings { query: String::new(), selected: 0 },
            Cmd::ShowIntentions => self.show_intentions(None),
            Cmd::AiExplain => self.ai_query(ctx, aifix::Query::Explain),
            Cmd::AiFixSelection => self.ai_query(ctx, aifix::Query::FixSelection),
            Cmd::AiSecurity => self.ai_query(ctx, aifix::Query::Security),
            Cmd::CheckAdvisories => {
                if self.root.join("composer.lock").is_file() {
                    self.advisories.force(ctx, &self.root);
                    self.message = Some((t("Failles des dépendances : vérification auprès de Packagist…").into(), false));
                } else {
                    self.message = Some((t("Pas de composer.lock dans ce projet").into(), true));
                }
            }
            Cmd::AgentAsk => self.agent_open(),
            Cmd::ToggleNameStyle => self.string_op(tenet_core::strmanip::Op::ToggleStyle),
            Cmd::FindUsages => {
                if let Some(pos) = self.editor().map(|t| t.doc.primary().head) {
                    self.find_usages(ctx, pos);
                }
            }
            Cmd::GotoImplementation => self.goto_implementation(ctx),
            Cmd::GotoSuper => self.goto_super(ctx),
            Cmd::GotoTypeDeclaration => self.goto_type_declaration(ctx),
            Cmd::TypeHierarchy => self.open_type_hierarchy(),
            Cmd::CallHierarchy => self.open_call_hierarchy(ctx, true),
            Cmd::ShowTodo => self.set_side_view(ctx, SideView::Todo),
            Cmd::RecentLocations => self.open_recent_locations(),
            Cmd::Rename => {
                if let Some(pos) = self.editor().map(|t| t.doc.primary().head) {
                    self.start_rename(pos);
                }
            }
            Cmd::ExtractVariable | Cmd::ExtractConstant | Cmd::ExtractMethod | Cmd::InlineVariable | Cmd::InlineMethod | Cmd::ChangeSignature | Cmd::MoveClass | Cmd::SafeDelete | Cmd::PullMembersUp | Cmd::PushMembersDown | Cmd::ExtractInterface => self.refactor(ctx, cmd),
            Cmd::Generate => self.start_generate(),
            Cmd::OptimizeImports => self.optimize_imports(),
            Cmd::SurroundWith => self.start_surround(),
            Cmd::InsertTemplate => self.start_template(),
            Cmd::EditTemplates => self.edit_templates(ctx),
            Cmd::ImportClass => self.import_class(),
            Cmd::NavForward => self.navigate(ctx, false),
            Cmd::RunFile => self.run_file(ctx),
            Cmd::ProjectIcon => {
                let items = crate::projicon::candidates(&self.root);
                self.overlay = Overlay::ProjectIcon { query: String::new(), selected: 0, items };
            }
            Cmd::RunScript => {
                let mut items = crate::scripts::discover(&self.root);
                if items.is_empty() {
                    self.message = Some((t("Aucun script trouvé (package.json, composer.json, Makefile).").into(), true));
                } else {
                    // Les derniers lancés en tête, dans l'ordre où ils l'ont été.
                    let rank = |s: &crate::scripts::Script| self.script_recent.iter().position(|(d, n)| *d == s.dir && *n == s.name).unwrap_or(usize::MAX);
                    items.sort_by_key(|s| rank(s));
                    self.overlay = Overlay::Scripts { query: String::new(), selected: 0, items };
                }
            }
            Cmd::RecentFiles => {
                let items: Vec<PathBuf> = self.recent_files.iter().filter(|p| p.is_file()).cloned().collect();
                let selected = usize::from(items.len() > 1);
                self.overlay = Overlay::Recent { query: String::new(), selected, items };
            }
            Cmd::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Cmd::QuickDoc => {
                if let Some(pos) = self.editor().map(|t| t.doc.primary().head) {
                    self.show_doc(ctx, pos, false, false);
                }
            }
            Cmd::ParameterInfo => {
                let (index, root, enabled) = (self.indexer.current(), self.root.clone(), self.settings.parameter_hints);
                if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
                    let ask = Self::update_param_popup(t, ctx, &root, index.as_deref(), enabled, true);
                    if let Some((head, open)) = ask
                        && let Some(p) = t.doc.path.clone()
                        && self.lsp.signature_help(ctx, &p, &t.doc, head, open)
                    {
                        return;
                    }
                    if t.view.param_popup.is_none() {
                        self.message = Some((crate::i18n::t("Pas d'appel de fonction sous le curseur").into(), false));
                    }
                }
            }
            Cmd::CopyPath => {
                if let Some(p) = self.editor().and_then(|t| t.doc.path.clone()) {
                    ctx.copy_text(p.display().to_string());
                    self.message = Some((tr!("Copié : {}", p.display()), false));
                }
            }
            Cmd::Find | Cmd::Replace => {
                if let Some(q) = self.selection_text() {
                    self.find.query = q;
                }
                let was_open = self.find.open;
                self.find.open = true;
                self.find.focus = true;
                self.find.show_replace = cmd == Cmd::Replace || (was_open && self.find.show_replace);
            }
            Cmd::FindInProject | Cmd::ReplaceInProject => {
                // Le texte sélectionné (une ligne) pré-remplit la recherche, qui part aussitôt.
                let query = self.selection_text().filter(|q| !q.contains('\n')).unwrap_or_default();
                let here = self.editor().and_then(|t| t.doc.path.as_ref().and_then(|p| p.parent().map(Path::to_path_buf)));
                self.overlay = Overlay::FindFiles(Box::new(crate::findfiles::FindFiles::new(query, cmd == Cmd::ReplaceInProject, here, self.last_find.as_ref())));
            }
            Cmd::ToggleTree => self.set_side_view(ctx, SideView::Project),
            Cmd::ShowChanges => self.set_side_view(ctx, SideView::Changes),
            Cmd::ShowRemote => self.set_side_view(ctx, SideView::Remote),
            Cmd::GitCommit => {
                if self.side_view != SideView::Changes || !self.show_tree {
                    self.set_side_view(ctx, SideView::Changes);
                }
                self.focus_commit = true;
            }
            Cmd::GitPush => {
                let top = self.git_top();
                self.start_git(crate::git::push(ctx, &top));
            }
            Cmd::GitPull => {
                let top = self.git_top();
                self.start_git(crate::git::pull(ctx, &top));
            }
            // Le fichier ouvert, ou la sélection du panneau de gauche quand il a la main
            // (explorateur, vue des modifications).
            Cmd::GitAdd => {
                let files = match self.side_upload_files() {
                    Some(v) if !v.is_empty() => v,
                    _ => match self.current_file() {
                        Some(p) => {
                            // Les modifications non enregistrées du fichier partent avec lui.
                            if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_ref() == Some(&p) && e.doc.is_dirty())) {
                                self.save_tab(ctx, i);
                            }
                            vec![p]
                        }
                        None => {
                            self.message = Some((t("Ouvrez d'abord un fichier").into(), true));
                            return;
                        }
                    },
                };
                let top = self.git_top();
                let rels: Vec<PathBuf> = files.iter().filter_map(|p| p.strip_prefix(&top).ok().map(Path::to_path_buf)).collect();
                if rels.is_empty() {
                    self.message = Some((t("Hors du dépôt git").into(), true));
                    return;
                }
                self.start_git(crate::git::add(ctx, &top, rels));
            }
            Cmd::GitLog | Cmd::FileHistory => {
                let top = self.git_top();
                let file = if cmd == Cmd::FileHistory {
                    let Some(p) = self.current_file() else {
                        self.message = Some((t("Ouvrez d'abord un fichier").into(), true));
                        return;
                    };
                    Some(p.strip_prefix(&top).unwrap_or(&p).to_path_buf())
                } else {
                    None
                };
                if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Log(l) if l.file == file)) {
                    self.active = i;
                    if let Some(Tab::Log(l)) = self.tabs.get_mut(i) {
                        l.reload(ctx);
                    }
                } else {
                    let tab = crate::logview::LogTab::new(ctx, &top, file);
                    let at = (self.active + 1).min(self.tabs.len());
                    self.insert_tab(at, Tab::Log(Box::new(tab)));
                    self.active = at;
                }
            }
            Cmd::Docker => {
                // Docker s'affiche dans les onglets du code : on quitte d'abord les bases, qui
                // prennent toute la fenêtre.
                if self.db_mode {
                    self.db_mode = false;
                }
                if !matches!(self.tabs.get(self.active), Some(Tab::Docker(_))) {
                    self.docker_back = Some(self.active);
                }
                let at = match self.tabs.iter().position(|t| matches!(t, Tab::Docker(_))) {
                    Some(i) => i,
                    None => {
                        let at = (self.active + 1).min(self.tabs.len());
                        self.insert_tab(at, Tab::Docker(Box::default()));
                        at
                    }
                };
                self.active = at;
                let file = self.docker_hint.as_ref().and_then(|h| h.file.clone());
                if let Some(Tab::Docker(d)) = self.tabs.get_mut(at) {
                    match file {
                        Some((f, k)) => d.focus(f, k),
                        None => d.reload(),
                    }
                }
            }
            Cmd::GitShelve => self.open_shelve(ctx, None),
            Cmd::GitShelf => self.open_shelf_list(ctx),
            Cmd::GitRebase => {
                let top = self.git_top();
                self.overlay = Overlay::Git { query: String::new(), selected: 0, refs: crate::git::refs(ctx, &top), rebase: true };
            }
            Cmd::GitContinue => self.git_next(ctx, crate::gitops::Next::Continue),
            Cmd::GitAbort => self.git_next(ctx, crate::gitops::Next::Abort),
            Cmd::GitOperations => {
                let top = self.git_top();
                self.overlay = Overlay::Git { query: String::new(), selected: 0, refs: crate::git::refs(ctx, &top), rebase: false };
            }
            Cmd::ShowStructure => self.set_side_view(ctx, SideView::Structure),
            Cmd::DiffHead => match self.editor().and_then(|t| t.doc.path.clone()) {
                Some(p) => self.open_diff(ctx, &p),
                None => self.message = Some((t("Aucun fichier à comparer").into(), false)),
            },
            Cmd::ToggleProblems => self.show_problems = !self.show_problems,
            // Les problèmes de tous les fichiers, dans le panneau de gauche (comme « Tout le projet → »).
            Cmd::ProjectProblems => {
                self.db_mode = false;
                self.side_view = SideView::Problems;
                self.show_tree = true;
            }
            Cmd::RunTestsFile => {
                let file = match self.tabs.get(self.active) {
                    Some(Tab::Editor(t)) => t.doc.path.clone(),
                    _ => None,
                };
                match file {
                    Some(f) => self.run_tests(ctx, f, crate::testrun::Scope::File),
                    None => self.message = Some((t("Ouvrez un fichier de tests").into(), false)),
                }
            }
            Cmd::RerunTests => match self.tests.last.clone() {
                Some(req) => self.run_tests(ctx, req.file, req.scope),
                None => self.message = Some((t("Aucun test lancé — Ctrl-Maj-F10 lance ceux du fichier").into(), false)),
            },
            Cmd::RerunFailedTests => {
                let failed = self.tests.failed();
                match (self.tests.last.clone(), failed.is_empty()) {
                    (Some(req), false) => self.run_tests(ctx, req.file, crate::testrun::Scope::Failed(failed)),
                    _ => self.message = Some((t("Aucun test en échec à relancer").into(), false)),
                }
            }
            Cmd::ToggleTests => self.tests.panel = !self.tests.panel,
            Cmd::Debug => self.debug_current(ctx, false),
            Cmd::DebugListen => {
                if self.debugger.listening() {
                    self.debugger.send(crate::debug::session::Order::Stop);
                } else {
                    self.debug_current(ctx, true);
                }
            }
            Cmd::ToggleBreakpoint => {
                if let Some(t) = self.editor()
                    && let Some(path) = t.doc.path.clone()
                {
                    let line = t.doc.line_of(t.doc.primary().head);
                    self.toggle_breakpoint(&path, line);
                }
            }
            Cmd::DebugResume => {
                self.debugger.control(crate::debug::view::Control::Continue);
            }
            Cmd::DebugStepOver => {
                self.debugger.control(crate::debug::view::Control::StepOver);
            }
            Cmd::DebugStepInto => {
                self.debugger.control(crate::debug::view::Control::StepInto);
            }
            Cmd::DebugStepOut => {
                self.debugger.control(crate::debug::view::Control::StepOut);
            }
            Cmd::DebugStop => self.debugger.send(crate::debug::session::Order::Stop),
            Cmd::DebugRestart => self.debug_restart(ctx),
            Cmd::DebugRunToCursor | Cmd::DebugEvaluate | Cmd::DebugAddWatch => self.debug_cmd(ctx, cmd, None),
            Cmd::ToggleDebug => self.debugger.panel = !self.debugger.panel,
            Cmd::DebugCheck => self.open_debug_check(ctx, None),
            Cmd::ToggleSeparators => {
                self.settings.method_separators = !self.settings.method_separators;
                self.persist_setting("method_separators", self.settings.method_separators);
            }
            Cmd::ToggleEmmet => {
                self.settings.emmet = !self.settings.emmet;
                self.persist_setting("emmet", self.settings.emmet);
                crate::emmet::configure(&self.settings);
                self.message = Some((if self.settings.emmet { t("Emmet activé") } else { t("Emmet désactivé") }.into(), false));
            }
            Cmd::ToggleStickyScroll => {
                self.settings.sticky_scroll = !self.settings.sticky_scroll;
                self.persist_setting("sticky_scroll", self.settings.sticky_scroll);
            }
            Cmd::ToggleMinimap => {
                self.settings.minimap = !self.settings.minimap;
                self.persist_setting("minimap", self.settings.minimap);
            }
            Cmd::ZoomIn => self.zoom(ctx, 1.0),
            Cmd::ZoomOut => self.zoom(ctx, -1.0),
            Cmd::ZoomReset => {
                let d = self.base_code_size - self.settings.code_font_size;
                self.zoom(ctx, d);
            }
            Cmd::Palette => self.overlay = Overlay::Palette { query: String::new(), selected: 0, goto: Box::default() },
            Cmd::GotoFile => {
                let query = self.selection_text().unwrap_or_default();
                let job = search::list_files(ctx, &self.root, &self.settings, &self.excluded);
                self.overlay = Overlay::Files { query, job, selected: 0, cache: (String::from("\u{1}"), 0, Vec::new()), compare: false };
            }
            Cmd::CompareWith => {
                let job = search::list_files(ctx, &self.root, &self.settings, &self.excluded);
                self.overlay = Overlay::Files { query: String::new(), job, selected: 0, cache: (String::from("\u{1}"), 0, Vec::new()), compare: true };
            }
            Cmd::CompareFolders => self.compare_folders(ctx, None),
            Cmd::GotoSymbol => {
                let query = self.selection_text().unwrap_or_default();
                self.overlay = Overlay::Symbols { query, selected: 0, cache: (String::from("\u{1}"), Vec::new(), Vec::new(), 0, 0) };
            }
            Cmd::GotoMember => {
                if let Some(t) = self.editor() {
                    let cursor_line = t.doc.line_of(t.doc.primary().head);
                    let items: Vec<(ItemKind, String, usize, usize)> = t.doc.outline_sync().iter().map(|i| (i.kind, i.name.clone(), i.line, i.depth)).collect();
                    let selected = items.iter().rposition(|i| i.2 <= cursor_line).unwrap_or(0);
                    self.overlay = Overlay::Members { query: String::new(), selected, items, shown: (String::from("\u{1}"), Vec::new()) };
                }
            }
            Cmd::GotoLine => self.overlay = Overlay::GotoLine { query: String::new() },
            Cmd::GotoDeclaration => {
                if let Some(pos) = self.editor().map(|t| t.doc.primary().head) {
                    self.goto_declaration(ctx, pos);
                }
            }
            Cmd::NextProblem => self.goto_problem(true),
            Cmd::PrevProblem => self.goto_problem(false),
            Cmd::NextTab | Cmd::PrevTab if self.cycle_tab(cmd == Cmd::NextTab) => {}
            Cmd::SplitRight => self.split_active(true),
            Cmd::SplitDown => self.split_active(false),
            Cmd::MoveTabToOtherGroup => self.move_to_other_group(),
            Cmd::CloseGroup => self.close_group(),
            Cmd::NextGroup => self.focus_next_group(),
            Cmd::NextTab | Cmd::PrevTab if !self.tabs.is_empty() => {
                let n = self.tabs.len();
                self.active = if cmd == Cmd::NextTab { (self.active + 1) % n } else { (self.active + n - 1) % n };
                if let Some(t) = self.editor() {
                    t.view.focus();
                }
            }
            // F9 pendant une pause du débogueur : reprendre (comme IntelliJ).
            Cmd::Analyze if self.debugger.paused() => {
                self.debugger.control(crate::debug::view::Control::Continue);
            }
            Cmd::Analyze => {
                if let Some(t) = self.editor()
                    && let Some(path) = t.doc.path.clone()
                {
                    let (lang, text) = (t.doc.language, t.doc.rope.to_string());
                    // Demandé : tout est relancé, même sur un texte déjà analysé.
                    self.linter.forget(&path);
                    self.linter.request(ctx, &self.root, &path, lang, &text, Trigger::Save, &self.settings);
                self.magod.text(&path, &text);
                }
            }
            Cmd::InstallServers => self.tools_win.install(ctx, "lsp-servers"),
            Cmd::Tools => self.tools_win.show_tools(ctx, None),
            Cmd::SecurityAudit => self.secaudit.show_audit(&self.root.clone()),
            Cmd::Deployments => self.deploy_win.open(&self.root),
            // Le raccourci du menu deux fois : comparer.
            Cmd::DeployMenu if matches!(self.overlay, Overlay::DeployMenu { .. }) => {
                self.overlay = Overlay::None;
                self.run(ctx, Cmd::DeployCompare);
            }
            Cmd::DeployMenu => self.overlay = Overlay::DeployMenu { selected: 0 },
            Cmd::DeployUploadChanged => {
                let files = self.uncommitted_files();
                if files.is_empty() {
                    self.message = Some((t("Aucun fichier modifié à envoyer").to_string(), false));
                } else {
                    self.deploy(ctx, DeployOp::Upload, files);
                }
            }
            // Le panneau de gauche a la main : sa sélection part, pas le fichier ouvert.
            Cmd::DeployUploadFile if let Some(files) = self.side_upload_files() => {
                if files.is_empty() {
                    self.message = Some((t("Aucun fichier choisi à envoyer").to_string(), false));
                } else {
                    self.deploy_or_ask(ctx, DeployOp::Upload, files, true);
                }
            }
            Cmd::DeployUploadFile => match self.editor().and_then(|t| t.doc.path.clone()) {
                Some(p) => self.deploy_or_ask(ctx, DeployOp::Upload, vec![p], true),
                None => self.message = Some((t("Aucun fichier ouvert").to_string(), true)),
            },
            Cmd::DeployDownloadFile => match self.editor().and_then(|t| t.doc.path.clone()) {
                Some(p) => self.deploy(ctx, DeployOp::Download, vec![p]),
                None => self.message = Some((t("Aucun fichier ouvert").to_string(), true)),
            },
            // Ctrl-↓ : la même liste que Ctrl-↑, puis le diff avec la version du serveur.
            Cmd::DeployCompare => match self.editor().and_then(|t| t.doc.path.clone()) {
                Some(p) => self.deploy_or_ask(ctx, DeployOp::Compare, vec![p], true),
                None => self.message = Some((t("Aucun fichier ouvert").to_string(), true)),
            },
            Cmd::Databases => {
                self.db_mode = !self.db_mode;
                if self.db_mode && self.db_ui.is_none() {
                    crate::dbhost::install(&self.settings);
                    self.db_ui = Some(Box::new(tenet_dbui::app::App::embedded(ctx)));
                }
                if !self.db_mode
                    && let Some(t) = self.editor()
                {
                    t.view.focus();
                }
            }
            Cmd::SqlDatabase => {
                let mut items: Vec<(String, String, String)> = vec![(String::new(), t("Aucune : seulement les erreurs visibles sans serveur").to_string(), String::new())];
                items.extend(crate::sqlcheck::choices());
                if items.len() == 1 {
                    self.message = Some((t("Aucune connexion MySQL enregistrée (~/.config/tenet/db/connections.json)").into(), true));
                } else {
                    let selected = self.sql_db.as_ref().and_then(|d| items.iter().position(|i| i.0 == d.conn_id && i.2 == d.database)).unwrap_or(0);
                    self.overlay = Overlay::SqlDb { items, selected };
                }
            }
            Cmd::Reindex => {
                self.tree.forget_all();
                self.indexer.start(Some(ctx), &self.root, &self.settings, &self.excluded, false);
            }
            Cmd::Settings => {
                if let Some(p) = crate::settings::path() {
                    self.open(ctx, &p, None);
                }
            }
            Cmd::Keymap => self.open_keymap(ctx),
            // Occurrence suivante / précédente de la recherche (la grille d'un onglet de données
            // garde F3 : la commande n'y est pas transmise).
            Cmd::FindNext => self.find_step(true),
            Cmd::FindPrev => self.find_step(false),
            Cmd::PhpstanBootstrap => {
                let p = self.root.join(".tenet/constants.php");
                if p.exists() {
                    self.open(ctx, &p, None);
                } else {
                    self.message = Some((t("Pas encore de constantes déclarées (projet sans PHP, ou index en cours)").into(), false));
                }
            }
            Cmd::HttpRun => {
                if let Some(Tab::Editor(t)) = self.tabs.get(self.active)
                    && t.doc.language == Language::Http
                {
                    let line = t.doc.line_of(t.doc.primary().head);
                    if let Err(e) = self.http.run(ctx, &t.doc, line, &self.root) {
                        self.message = Some((e, true));
                    }
                } else {
                    self.message = Some((crate::i18n::t("Ouvrez un fichier .http pour exécuter une requête").into(), false));
                }
            }
            Cmd::About => self.about.open = true,
            // Les deux journaux, s'ils existent (le plus récent devant) ; sinon, un message.
            Cmd::SlowLog => {
                let ctx = ctx.clone();
                let mut found = false;
                for p in [crate::platform::data_dir().join("crash.log"), crate::prof::slow_log_path()] {
                    if p.is_file() {
                        self.open(&ctx, &p, None);
                        found = true;
                    }
                }
                if !found {
                    self.message = Some((t("Aucune lenteur ni aucun plantage noté").to_string(), false));
                }
            }
            Cmd::Guide => self.overlay = Overlay::Guide { query: String::new(), selected: 0, guides: crate::guide::all() },
            _ => {}
        }
    }

    /// Le texte sélectionné, s'il tient sur une ligne.
    /// Le texte sélectionné (sur une ligne) de l'éditeur actif, ou de l'extrait du multibuffer
    /// qui a le clavier : il pré-remplit les recherches et les sélecteurs.
    fn selection_text(&mut self) -> Option<String> {
        if self.peek_has_keys() {
            let m = self.keyed_multi()?;
            let doc = &m.buf.excerpts[m.buf.focused()?].doc;
            let text = doc.rope.slice(doc.primary().range()).to_string();
            return (!text.trim().is_empty() && !text.contains('\n')).then_some(text);
        }
        let doc = match self.tabs.get(self.active)? {
            Tab::Editor(t) => &t.doc,
            Tab::Multi(m) => {
                let ex = &m.buf.excerpts;
                let i = m.buf.focused().or_else(|| ex.iter().position(|e| !e.doc.primary().range().is_empty()))?;
                &ex[i].doc
            }
            _ => return None,
        };
        let text = doc.rope.slice(doc.primary().range()).to_string();
        (!text.trim().is_empty() && !text.contains('\n')).then_some(text)
    }

    fn zoom(&mut self, ctx: &egui::Context, delta: f32) {
        self.settings.code_font_size = (self.settings.code_font_size + delta).clamp(8.0, 40.0);
        theme::apply_style(ctx, self.settings.ui_font_size, self.settings.code_font_size);
    }

    // ------------------------------------------------------------------ navigation

    fn goto_declaration(&mut self, ctx: &egui::Context, pos: usize) {
        self.forget_peek_from();
        crate::prof::time("Ctrl-clic (partie synchrone)", || self.goto_declaration_inner(ctx, pos));
    }

    fn goto_declaration_inner(&mut self, ctx: &egui::Context, pos: usize) {
        // Un chemin calculé (PHP) qui mène à un fichier : l'ouvrir ; introuvable dans un
        // `require`, le dire (et le fichier trouvé ailleurs).
        if let Some(p) = self.php_path_at(pos) {
            if p.exists && !p.is_dir {
                if self.peek_instead(vec![(p.path.clone(), 0, String::new())]) {
                    return;
                }
                self.open(ctx, &p.path, None);
                return;
            }
            if !p.exists {
                let path = crate::phppaths::shown(&p.path, &self.root);
                self.message = Some((
                    match &p.fix {
                        Some((f, _)) => tr!("Fichier introuvable : {} ; trouvé : {} (Alt-Entrée pour corriger)", path, crate::phppaths::shown(f, &self.root)),
                        None => tr!("Fichier introuvable : {}", path),
                    },
                    true,
                ));
                return;
            }
        }
        // Un membre dont la classe est connue (`search::where`, `A::CONST`, `A::$x`,
        // `$this->f`) : la classe nommée décide, avant tout homonyme du fichier courant.
        let member = self.qualified_member(pos);
        let free_call = member.is_none() && self.free_call_at(pos);
        let Some(t) = self.editor() else { return };
        let w = t.doc.word_at(pos);
        let word: String = t.doc.rope.slice(w.clone()).to_string();
        if word.trim().is_empty() {
            return;
        }
        let here = t.doc.line_of(pos);
        // Sur une déclaration, Ctrl-clic montre ses usages (comme IntelliJ) ; un appel sur la
        // ligne d'une déclaration homonyme n'en est pas une.
        // Les constantes (`const x = …`) ne sont pas dans la structure du fichier.
        let on_declaration = member.is_none() && (t.doc.outline_sync().iter().any(|i| i.name == word && i.line == here) || self.const_declared_at(pos).is_some());
        if on_declaration {
            self.find_usages(ctx, pos);
            return;
        }
        if let Some((class, name, call)) = &member {
            let targets = self.member_targets(class, name, *call);
            if !targets.is_empty() {
                self.show_targets(ctx, tr!("Déclarations de « {} »", word), targets, None, "");
                return;
            }
        }
        let Some(t) = self.editor() else { return };
        // Variable : sa première apparition dans la fonction (sinon le fichier) ; déjà dessus,
        // ses usages. `A::$x` est une propriété, pas une variable.
        if word.starts_with('$') && member.is_none() {
            let (from, to) = match t.doc.member_at(here) {
                Some((a, b)) if word != "$this" => (t.doc.line_start(a), t.doc.line_end(b)),
                _ => (0, usize::MAX),
            };
            // En mot entier : `$dept` n'est pas `$depts`.
            let first = t.doc.find_all(&word_regex(&word), usize::MAX).into_iter().find(|r| r.start >= from && r.end <= to);
            match first {
                Some(r) if r.start < w.start => {
                    let (path, line) = (t.doc.path.clone(), t.doc.line_of(r.start));
                    if self.peek_instead(path.map(|p| (p, line, word)).into_iter().collect()) {
                        return;
                    }
                    let Some(t) = self.editor() else { return };
                    t.doc.sels = vec![Selection::new(r.start, r.end)];
                    t.doc.primary = 0;
                    t.doc.reveal_cursors();
                    t.view.reveal();
                }
                _ => self.find_usages(ctx, pos),
            }
            return;
        }
        // Dans le fichier d'abord ; un membre qualifié, seulement dans sa classe.
        let local = match &member {
            Some((class, ..)) => nav::outline_items(t.doc.outline_sync()).into_iter().find(|(_, n, l, c)| *n == word && *l != here && c.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(class))).map(|i| i.2),
            // Un appel sans receveur : une fonction, pas une méthode homonyme de la classe.
            None => t.doc.outline_sync().iter().find(|i| i.name == word && i.line != here && !(free_call && i.kind == tenet_core::outline::ItemKind::Method)).map(|i| i.line),
        };
        if let Some(line) = local {
            let path = t.doc.path.clone();
            if self.peek_instead(path.map(|p| (p, line, word.clone())).into_iter().collect()) {
                return;
            }
            let Some(t) = self.editor() else { return };
            let text = t.doc.line_text(line).into_owned();
            let col = text.find(&word).map_or(0, |b| text[..b].chars().count());
            let p = t.doc.pos(line, col);
            t.doc.set_cursor(p, false);
            t.doc.reveal_cursors();
            t.view.reveal();
            return;
        }
        let current = t.doc.path.clone();
        // Un appel sur un receveur dont on connaît le type : la méthode qu'il atteint, sans
        // attendre le serveur de langage.
        if let Some(target) = self.typed_declaration() {
            self.open_at_name(ctx, &target.path, target.line, &target.name);
            return;
        }
        // Le serveur de langage d'abord (réponse dans Event::Definition) ; l'index en secours.
        if let Some(path) = current.clone()
            && let Some(Tab::Editor(t)) = self.tabs.get(self.active)
            && self.lsp.definition(ctx, &path, &t.doc, pos, &word)
        {
            return;
        }
        let class = member.map(|m| m.0);
        self.goto_index(ctx, &word, current, here, class.as_deref(), free_call);
    }

    /// Aller à la déclaration par l'index du projet ; `class` : celle du receveur, si on la
    /// connaît (ses membres d'abord).
    /// `free_call` : un appel sans receveur, qui ne mène qu'à une fonction.
    fn goto_index(&mut self, ctx: &egui::Context, word: &str, current: Option<PathBuf>, here: usize, class: Option<&str>, free_call: bool) {
        let Some(mut found) = self.index_candidates(word, current, here, class) else {
            self.message = Some((crate::i18n::t("Index du projet en cours de construction…").into(), false));
            return;
        };
        if free_call {
            found.retain(|f| !f.0.contains("::"));
        }
        match found.len() {
            0 if free_call && tenet_core::phpcheck::is_native_function(word) && self.editor().is_some_and(|t| t.doc.language == tenet_core::Language::Php) => {
                self.message = Some((tr!("« {} » est une fonction de PHP", word), false))
            }
            0 => self.message = Some((tr!("Aucune déclaration trouvée pour « {} »", word), false)),
            1 => {
                let (_, _, path, line) = found.into_iter().next().unwrap();
                self.open_at_name(ctx, &path, line, word);
            }
            _ => {
                if self.peek_instead(found.iter().map(|f| (f.2.clone(), f.3, word.to_string())).collect()) {
                    return;
                }
                self.overlay = Overlay::Choose { title: tr!("Déclarations de « {} »", word), items: found, selected: 0 }
            }
        }
    }

    /// La classe du receveur du membre à `pos` dans `path`, si c'est l'onglet actif.
    fn member_class_at(&mut self, path: &Path, pos: usize) -> Option<String> {
        let active = self.editor().is_some_and(|t| t.doc.path.as_deref() == Some(path));
        if active { self.qualified_member(pos).map(|m| m.0) } else { None }
    }

    /// Les déclarations de `word` selon l'index (libellé, emplacement, fichier, ligne), hors
    /// celle de la ligne `here` de `current` ; None tant que l'index n'est pas prêt.
    /// Avec `class`, seulement ses déclarations s'il y en a (`search::where` n'est pas
    /// `clients::where`).
    fn index_candidates(&self, word: &str, current: Option<PathBuf>, here: usize, class: Option<&str>) -> Option<Vec<(String, String, PathBuf, usize)>> {
        let root = self.root.clone();
        let index = self.indexer.current()?;
        let excluded = &self.excluded;
        let mut refs = index.lookup(word);
        let of_class = |s: &&crate::project::SymbolRef| class.is_some_and(|c| s.container.as_deref().is_some_and(|k| tenet_core::hierarchy::short_name(k).eq_ignore_ascii_case(tenet_core::hierarchy::short_name(c))));
        if refs.iter().any(of_class) {
            refs.retain(of_class);
        }
        let mut found: Vec<(String, String, PathBuf, usize)> = refs
            .into_iter()
            .filter(|s| !(current.as_deref() == Some(&root.join(&s.path)) && s.line == here))
            .map(|s| {
                let label = match &s.container {
                    Some(c) => format!("{c}::{}", s.name),
                    None => s.name.to_string(),
                };
                (label, format!("{}:{}", s.path.display(), s.line + 1), root.join(&s.path), s.line)
            })
            .collect();
        // Les dossiers exclus n'y figurent pas, sauf s'il n'y a rien ailleurs.
        if found.iter().any(|f| !excluded.iter().any(|d| f.2.starts_with(d))) {
            found.retain(|f| !excluded.iter().any(|d| f.2.starts_with(d)));
        }
        Some(found)
    }

    /// Ctrl-clic en attente du serveur de langage (occupé : indexation, gros projet) : passé
    /// un court délai, une déclaration unique dans l'index est prise sans attendre (la réponse
    /// tardive du serveur est ignorée). Sinon on attend la réponse ou le délai de 2,5 s.
    /// Sans événement d'entrée, une image est demandée à chaque échéance.
    fn race_definition(&mut self, ctx: &egui::Context) {
        const RACE: Duration = Duration::from_millis(500);
        const GIVE_UP: Duration = Duration::from_millis(2600);
        let Some((age, path, pos, word)) = self.lsp.definition_pending() else { return };
        if age < RACE {
            ctx.request_repaint_after(RACE - age);
            return;
        }
        if age < GIVE_UP {
            ctx.request_repaint_after(GIVE_UP - age);
        }
        let here = self
            .tabs
            .iter()
            .find_map(|t| match t {
                Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()) => Some(e.doc.line_of(pos.min(e.doc.rope.len_chars()))),
                _ => None,
            })
            .unwrap_or(usize::MAX);
        let class = self.member_class_at(&path, pos);
        if let Some(found) = self.index_candidates(&word, Some(path), here, class.as_deref())
            && found.len() == 1
        {
            self.lsp.cancel_definitions();
            let (_, _, path, line) = found.into_iter().next().unwrap();
            self.open_at_name(ctx, &path, line, &word);
        }
    }

    /// Ouvre un fichier sur une ligne, le curseur sur `name` s'il y figure.
    /// `line` vient de l'index, donc du fichier sur le disque : si le fichier est ouvert et modifié
    /// sans être enregistré (des lignes ajoutées plus haut), la ligne est recalée sur l'onglet.
    fn open_at_name(&mut self, ctx: &egui::Context, path: &Path, line: usize, name: &str) {
        if self.peek_instead(vec![(path.to_path_buf(), line, name.to_string())]) {
            return;
        }
        let at = self.resolve_name(path, line, name);
        self.open(ctx, path, Some(at));
    }

    /// La ligne et la colonne de `name`, déclaré ligne `line` du fichier sur le disque, dans son
    /// texte actuel.
    fn resolve_name(&mut self, path: &Path, line: usize, name: &str) -> (usize, usize) {
        let disk = std::fs::read_to_string(path).ok();
        let live = self.tabs.iter_mut().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path) => Some(&mut e.doc),
            _ => None,
        });
        match live {
            Some(doc) => {
                let line = relocate_line(doc, disk.as_deref(), line, name);
                let text = doc.line_text(line);
                (line, text.find(name).map_or(0, |b| text[..b].chars().count()))
            }
            None => (line, disk.as_deref().and_then(|t| t.lines().nth(line).and_then(|l| l.find(name).map(|b| l[..b].chars().count()))).unwrap_or(0)),
        }
    }

    /// Ce que montre l'image : onglet actif, nombre d'onglets, version et curseur de l'éditeur,
    /// fenêtre ouverte, message. Comparé avant/après les traitements de fin d'image.
    /// Ce qui était à l'écran, pour le journal des lenteurs : onglet actif (genre, fichier,
    /// taille), fenêtre par-dessus, panneaux ouverts, taille de la fenêtre.
    fn slow_context(&self, ctx: &egui::Context) -> String {
        let tab = match self.tabs.get(self.active) {
            Some(Tab::Editor(e)) => {
                let path = e.doc.path.as_deref().map(|p| p.strip_prefix(&self.root).unwrap_or(p).display().to_string()).unwrap_or_default();
                let longest = longest_line(&e.doc.rope);
                format!("éditeur {path} ({} lignes, {} octets, ligne la plus longue {longest}, {} curseurs)", e.doc.rope.len_lines(), e.doc.rope.len_bytes(), e.doc.sels.len())
            }
            Some(Tab::Search(_)) => "recherche".into(),
            Some(Tab::Diff(_)) => "diff".into(),
            Some(Tab::Log(_)) => "journal git".into(),
            Some(Tab::Merge(_)) => "fusion".into(),
            Some(Tab::Folder(_)) => "dossier".into(),
            Some(Tab::Sheet(_)) => "tableau".into(),
            Some(Tab::Media(_)) => "aperçu".into(),
            Some(Tab::Hex(h)) => format!("éditeur hexa ({} octets)", h.len()),
            Some(Tab::Docker(_)) => "docker".into(),
            Some(Tab::Multi(m)) => format!("multibuffer ({} extraits)", m.buf.excerpts.len()),
            None => "aucun onglet".into(),
        };
        let title = self.tabs.get(self.active).map(|t| t.title()).unwrap_or_default();
        let overlay = match &self.overlay {
            Overlay::None => "",
            Overlay::DeleteFiles { .. } => "suppression",
            Overlay::DeployMenu { .. } | Overlay::DeployPick { .. } => "déploiement",
            Overlay::Files { .. } => "fichiers",
            Overlay::Recent { .. } => "récents",
            Overlay::Scripts { .. } => "scripts",
            Overlay::ProjectIcon { .. } => "icône",
            Overlay::ZipPut(_) => "archive",
            Overlay::Git { .. } | Overlay::GitHunk { .. } | Overlay::Rebase(_) | Overlay::HunkPick(_) | Overlay::Shelf(_) => "git",
            Overlay::Intentions { .. } | Overlay::AiFix { .. } => "intentions",
            Overlay::Strings { .. } => "textes",
            Overlay::Symbols { .. } => "symboles",
            Overlay::Members { .. } => "membres",
            Overlay::FindFiles { .. } => "recherche dans les fichiers",
            Overlay::Rename { .. } => "renommage",
            Overlay::GotoLine { .. } => "aller à la ligne",
            Overlay::Guide { .. } => "guide",
            Overlay::Palette { .. } => "palette",
            Overlay::Projects { .. } => "projets",
            Overlay::Folders(_) => "dossiers",
            Overlay::SqlDb { .. } => "base SQL",
            Overlay::Refactor { .. } => "refactorisation",
            Overlay::RecentLocs { .. } => "emplacements récents",
            Overlay::Targets { .. } => "cibles",
            Overlay::Codegen { .. } => "génération",
            Overlay::Choose { .. } => "choix",
        };
        let mut panels = Vec::new();
        if self.show_terminal {
            panels.push("terminal");
        }
        if self.show_problems {
            panels.push("problèmes");
        }
        if self.db_mode {
            panels.push("bases de données");
        }
        let size = ctx.content_rect().size();
        format!(
            "{tab} « {title} »{}{} · {} onglets · fenêtre {:.0}×{:.0} à l'échelle {}",
            if overlay.is_empty() { String::new() } else { format!(" · par-dessus : {overlay}") },
            if panels.is_empty() { String::new() } else { format!(" · panneaux : {}", panels.join(", ")) },
            self.tabs.len(),
            size.x,
            size.y,
            ctx.pixels_per_point()
        )
    }

    fn view_key(&self) -> (usize, usize, u64, usize, std::mem::Discriminant<Overlay>, Option<(String, bool)>, Option<usize>) {
        // `doc` : la documentation au survol, prête après le dessin.
        let (version, head, doc) = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) => (t.doc.version(), t.doc.primary().head, t.view.doc_popup.as_ref().map(|d| d.anchor)),
            _ => (0, 0, None),
        };
        (self.active, self.tabs.len(), version, head, std::mem::discriminant(&self.overlay), self.message.clone(), doc)
    }

    /// Les diagnostics de l'onglet actif, filtrés et triés : refaits seulement quand le texte,
    /// les résultats des analyseurs, les règles d'affichage ou les verdicts changent (sinon la
    /// liste de l'appel précédent, partagée).
    fn active_diagnostics(&self) -> Arc<Vec<Diagnostic>> {
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else {
            return Arc::default();
        };
        // Sans règles prêtes, celles par défaut sont refaites à chaque appel : pas de cache.
        let Some(rules) = &self.diag_rules else {
            return Arc::new(self.compute_active_diagnostics(t, true));
        };
        let key = ActiveDiagsKey {
            tab: self.active,
            path: None,
            syntax: if t.syntax.1.is_empty() { (0, 0, 0) } else { (t.syntax.0, t.syntax.1.as_ptr() as usize, t.syntax.1.len()) },
            tools: self.tool_diags.generation(),
            triage: self.triage_shown.generation(),
            rules: rules.clone(),
            typing: t.edited_at.is_some_and(|at| at.elapsed() < TYPING_GRACE).then(|| t.doc.line_of(t.doc.primary().head)),
        };
        let mut cache = self.active_diags.borrow_mut();
        // Le chemin n'est copié que pour garder la clé : comparé ici à part.
        if let Some((k, list)) = cache.as_ref()
            && k.path == t.doc.path
            && k.same(&key)
        {
            return list.clone();
        }
        // Les erreurs de syntaxe changent à chaque frappe d'une ligne inachevée : seule leur
        // part est refaite, celle des analyseurs (des milliers de constats dans un gros fichier,
        // 6 ms d'image à refiltrer et trier) est reprise telle quelle.
        let tools_key = ActiveDiagsKey { syntax: (0, 0, 0), path: None, rules: key.rules.clone(), ..key };
        let mut tools_cache = self.active_tool_diags.borrow_mut();
        let tools = match tools_cache.as_ref() {
            Some((k, list)) if k.path == t.doc.path && k.same(&tools_key) => list.clone(),
            _ => {
                let list = Arc::new(self.compute_active_diagnostics(t, false));
                *tools_cache = Some((ActiveDiagsKey { path: t.doc.path.clone(), ..tools_key }, list.clone()));
                list
            }
        };
        let list = if t.syntax.1.is_empty() { tools } else { Arc::new(self.with_syntax_diagnostics(t, &tools)) };
        *cache = Some((ActiveDiagsKey { path: t.doc.path.clone(), ..key }, list.clone()));
        list
    }

    /// Les diagnostics de l'onglet : ceux des analyseurs (`tools`, voir
    /// `compute_active_diagnostics`) et ses erreurs de syntaxe, passées par les mêmes étapes et
    /// fondues dans l'ordre. Les règles d'affichage ne rapprochent que des constats à code
    /// (familles, accords, doublons) : les erreurs de syntaxe, sans code, n'y touchent pas et
    /// n'y sont pas touchées ; le tri stable les met, à position égale, devant ceux des
    /// analyseurs, comme quand elles étaient triées avec eux.
    fn with_syntax_diagnostics(&self, t: &EditorTab, tools: &[Diagnostic]) -> Vec<Diagnostic> {
        let mut syn = t.syntax.1.clone();
        if t.edited_at.is_some_and(|at| at.elapsed() < TYPING_GRACE) {
            let here = t.doc.line_of(t.doc.primary().head);
            syn.retain(|d| !(d.line <= here && here <= d.end_line.max(d.line)));
        }
        let rules = self.diag_rules.clone().unwrap_or_else(|| Arc::new(crate::diagfilter::Rules::light(&self.settings)));
        let mut syn = rules.shown(syn);
        syn.sort_by_key(|d| (d.line, d.col));
        if let Some(p) = &t.doc.path {
            self.triage_notes(p, &mut syn);
        }
        let mut out = Vec::with_capacity(syn.len() + tools.len());
        let mut rest = tools.iter().peekable();
        for d in syn {
            while let Some(x) = rest.next_if(|x| (x.line, x.col) < (d.line, d.col)) {
                out.push(x.clone());
            }
            out.push(d);
        }
        out.extend(rest.cloned());
        out
    }

    /// Les diagnostics de l'onglet, filtrés, triés et annotés ; sans ses erreurs de syntaxe si
    /// `syntax` est faux (voir `with_syntax_diagnostics`).
    fn compute_active_diagnostics(&self, t: &EditorTab, syntax: bool) -> Vec<Diagnostic> {
        let mut out = if syntax { t.syntax.1.clone() } else { Vec::new() };
        if let Some(p) = &t.doc.path
            && let Some(map) = self.tool_diags.get(p)
        {
            for list in map.values() {
                out.extend(list.iter().cloned());
            }
        }
        // Pendant la frappe, rien ne s'affiche sur la ligne du curseur avant une pause : un mot en
        // cours (`self::`) n'est pas une faute, une ligne à moitié écrite n'a pas à clignoter.
        // Ailleurs, tout reste immédiat.
        if t.edited_at.is_some_and(|at| at.elapsed() < TYPING_GRACE) {
            let here = t.doc.line_of(t.doc.primary().head);
            out.retain(|d| !(d.line <= here && here <= d.end_line.max(d.line)));
        }
        let rules = self.diag_rules.clone().unwrap_or_else(|| Arc::new(crate::diagfilter::Rules::light(&self.settings)));
        let mut out = rules.shown(out);
        out.sort_by_key(|d| (d.line, d.col));
        if let Some(p) = &t.doc.path {
            self.triage_notes(p, &mut out);
        }
        out
    }

    fn goto_problem(&mut self, forward: bool) {
        let rules = self.diag_rules();
        let diags: Vec<Diagnostic> = self.active_diagnostics().iter().cloned().filter(|d| rules.counts(d)).collect();
        let Some(t) = self.editor() else { return };
        if diags.is_empty() {
            return;
        }
        let line = t.doc.line_of(t.doc.primary().head);
        let target = if forward { diags.iter().find(|d| d.line > line).or(diags.first()) } else { diags.iter().rev().find(|d| d.line < line).or(diags.last()) };
        if let Some(d) = target {
            let p = t.doc.pos(d.line, d.col);
            t.doc.set_cursor(p, false);
            t.doc.reveal_cursors();
            t.view.reveal();
            t.view.focus();
            let msg = d.message.lines().next().unwrap_or("").to_string();
            self.message = Some((format!("{} : {msg}", d.source), d.severity == Severity::Error));
        }
    }

    fn find_step(&mut self, forward: bool) {
        self.refresh_find();
        let matches = self.find.cache.as_ref().map(|c| c.2.clone()).unwrap_or_default();
        let Some(t) = self.editor() else { return };
        if matches.is_empty() {
            return;
        }
        let s = t.doc.primary();
        let r = if forward {
            matches.iter().find(|r| r.start >= s.end() && !(r.start == s.start() && r.end == s.end())).or(matches.first())
        } else {
            matches.iter().rev().find(|r| r.end <= s.start()).or(matches.last())
        };
        if let Some(r) = r {
            t.doc.sels = vec![Selection::new(r.start, r.end)];
            t.doc.primary = 0;
            t.doc.reveal_cursors();
            t.view.reveal();
        }
    }

    /// Le texte qui remplacera l'occurrence `r` (caractères) : $1, ${nom}, \n développés en
    /// mode expression régulière, sur le texte entier (les ancres ^ $ \b restent justes).
    fn find_replacement(&self, doc: &Document, r: Range<usize>) -> Option<String> {
        if !self.find.regex {
            return Some(self.find.replace.clone());
        }
        let re = self.find.regex().ok()?;
        let text = doc.rope.to_string();
        let b = doc.rope.char_to_byte(r.start);
        let caps = re.captures_at(&text, b).filter(|c| c.get(0).is_some_and(|m| m.start() == b))?;
        let mut out = String::new();
        caps.expand(&crate::search::unescape(&self.find.replace), &mut out);
        Some(out)
    }

    fn replace_one(&mut self) {
        let Ok(re) = self.find.regex() else { return };
        self.refresh_find();
        let matches = self.find.cache.as_ref().map(|c| c.2.clone()).unwrap_or_default();
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else {
            return;
        };
        let s = t.doc.primary();
        if matches.iter().any(|r| r.start == s.start() && r.end == s.end()) {
            let _ = &re;
            let Some(with) = self.find_replacement(&t.doc, s.range()) else { return };
            if let Some(t) = self.editor() {
                t.doc.seal_history();
                t.doc.apply(vec![(s.start()..s.end(), with)], Kind::Other);
                t.doc.seal_history();
            }
        }
        self.find_step(true);
    }

    fn replace_all(&mut self) {
        let Ok(re) = self.find.regex() else { return };
        self.refresh_find();
        let matches = self.find.cache.as_ref().map(|c| c.2.clone()).unwrap_or_default();
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else {
            return;
        };
        let _ = &re;
        let edits: Vec<(Range<usize>, String)> = matches.iter().filter_map(|r| Some((r.clone(), self.find_replacement(&t.doc, r.clone())?))).collect();
        let n = edits.len();
        if let Some(t) = self.editor() {
            t.doc.seal_history();
            t.doc.apply(edits, Kind::Other);
            t.doc.seal_history();
        }
        self.message = Some((tr!("{} occurrence(s) remplacée(s) — Ctrl-Z pour annuler", n), false));
    }

    /// Occurrences de la recherche pour le document actif, recalculées si besoin.
    fn refresh_find(&mut self) {
        let key = self.find.key();
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else {
            return;
        };
        let version = t.doc.version();
        if self.find.cache.as_ref().is_some_and(|(v, k, _)| *v == version && *k == key) {
            return;
        }
        let matches = if !self.find.open || self.find.query.is_empty() {
            self.find.error = None;
            Arc::new(Vec::new())
        } else {
            match self.find.regex() {
                Ok(re) => {
                    self.find.error = None;
                    Arc::new(t.doc.find_all(&re, 100_000))
                }
                Err(e) => {
                    self.find.error = Some(e);
                    Arc::new(Vec::new())
                }
            }
        };
        self.find.cache = Some((version, key, matches));
    }

    fn project_replace(&mut self, ctx: &egui::Context, tab_index: usize) {
        let Some(Tab::Search(s)) = self.tabs.get(tab_index) else {
            return;
        };
        let Some(with) = s.replace.clone() else {
            return;
        };
        let q = s.q.clone();
        let paths: Vec<PathBuf> = {
            let shared = s.job.shared.lock().unwrap();
            let mut v: Vec<PathBuf> = shared.items.iter().map(|h| self.root.join(&h.path)).collect();
            v.dedup();
            v
        };
        let Ok(re) = q.build() else { return };
        let (mut files, mut count, mut errors) = (0, 0, Vec::new());
        let mut results: HashMap<PathBuf, bool> = HashMap::new();
        let mut texts: Vec<(PathBuf, String)> = Vec::new();
        let root = self.root.clone();
        let rel = |p: &Path| p.strip_prefix(&root).unwrap_or(p).to_path_buf();
        // Les onglets ouverts d'abord (dans l'éditeur, annulables) ; les autres fichiers ensuite,
        // sur le disque, sur plusieurs fils ([`search::replace_on_disk`]).
        let mut on_disk: Vec<PathBuf> = Vec::new();
        for path in paths {
            let open_tab = self.tabs.iter_mut().find_map(|t| match t {
                Tab::Editor(e) if e.doc.path.as_deref() == Some(&path) => Some(e),
                _ => None,
            });
            if let Some(t) = open_tab {
                let found = t.doc.find_all(&re, usize::MAX);
                if !found.is_empty() {
                    count += found.len();
                    files += 1;
                    // Chaque occurrence avec son texte ($1… développés), sur le texte entier.
                    let text = t.doc.rope.to_string();
                    let edits: Vec<(Range<usize>, String)> = re
                        .captures_iter(&text)
                        .filter(|c| !c.get(0).expect("groupe 0").is_empty())
                        .map(|c| {
                            let m = c.get(0).expect("groupe 0");
                            let a = t.doc.rope.byte_to_char(m.start());
                            (a..a + m.as_str().chars().count(), q.expand(&c, &with))
                        })
                        .collect();
                    t.doc.seal_history();
                    t.doc.apply(edits, Kind::Other);
                    t.doc.seal_history();
                    results.insert(rel(&path), true);
                    texts.push((rel(&path), t.doc.rope.to_string()));
                }
                continue;
            }
            on_disk.push(path);
        }
        for (path, done) in on_disk.iter().zip(search::replace_on_disk(&on_disk, &re, &q, &with)) {
            match done {
                Ok(0) => {}
                Ok(n) => {
                    count += n;
                    files += 1;
                    self.indexer.update_file(&self.root, path);
                    results.insert(rel(path), true);
                }
                Err(()) => {
                    errors.push(path.display().to_string());
                    results.insert(rel(path), false);
                }
            }
        }
        let mut msg = tr!("{} occurrence(s) remplacée(s) dans {} fichier(s). Les fichiers ouverts sont modifiés sans être enregistrés (Ctrl-Z possible).", count, files);
        if !errors.is_empty() {
            msg.push_str(&tr!(" Échec : {}", errors.join(", ")));
        }
        if let Some(Tab::Search(s)) = self.tabs.get_mut(tab_index) {
            s.replaced = Some(msg);
            s.view.mark_applied(&root, results, &with, texts);
        }
        ctx.request_repaint();
    }

    // ------------------------------------------------------------------ arrière-plan

    fn background(&mut self, ctx: &egui::Context) {
        let mut prof = crate::prof::Frame::new();
        self.poll_dialog(ctx);
        self.poll_scopes();
        crate::prof::mark(&mut prof, "fond: noinspection");
        self.poll_magod(ctx);
        crate::prof::mark(&mut prof, "fond: mago");
        self.poll_runtime(ctx);
        self.poll_advisories(ctx);
        self.poll_triage();
        crate::prof::mark(&mut prof, "fond: exécution+avis");
        for r in self.linter.poll(ctx, &self.root, &self.settings) {
            // Un Mago par fichier lancé avant le Mago résident : son résultat arrive trop tard.
            if r.source == crate::magod::SOURCE && self.magod.ready {
                continue;
            }
            self.tool_ms.insert(r.source, r.ms);
            match r.error {
                Some(e) => {
                    self.tool_errors.insert(r.source, e);
                }
                None => {
                    self.tool_errors.remove(r.source);
                    self.put_diags(r.path, r.source, r.diagnostics);
                }
            }
        }
        crate::prof::mark(&mut prof, "fond: analyseurs");
        let index = self.indexer.current();
        let names = index.as_ref().map(|i| i.names.clone());
        let now = Instant::now();
        let mut lint = Vec::new();
        let mut live_settings = None;
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            let Tab::Editor(t) = tab else { continue };
            // Une nouvelle version de l'index (ses noms peuvent être ceux de la précédente,
            // partagés : un enregistrement qui ne déclare rien de nouveau).
            if let (Some(n), Some(ix)) = (&names, &index)
                && !t.view.index.as_ref().is_some_and(|v| Arc::ptr_eq(v, ix))
            {
                // L'ancienne version de l'index : si l'onglet en tenait la dernière référence,
                // sa libération (des centaines de milliers d'allocations) se fait sur un autre fil.
                let old = (std::mem::replace(&mut t.view.symbols, n.clone()), std::mem::replace(&mut t.view.index, index.clone()));
                crate::sheet::app::drop_later(old);
            }
            let v = t.doc.version();
            if v != t.seen_version {
                t.seen_version = v;
                t.edited_at = Some(now);
                ctx.request_repaint_after(TYPING_GRACE + Duration::from_millis(20));
                // Réglages : appliqués dès qu'ils sont valides, sans attendre l'enregistrement.
                if t.doc.path.is_some() && t.doc.path == crate::settings::path() {
                    live_settings = Some(t.doc.rope.to_string());
                }
                if matches!(t.doc.language, Language::Python | Language::Php) && t.doc.simplified.is_none() {
                    // Mago résident répond en quelques millisecondes : presque à chaque frappe.
                    let wait = if t.doc.language == Language::Php && crate::magod::RUNNING.load(std::sync::atomic::Ordering::Relaxed) { 60 } else { 350 };
                    t.lint_due = Some(now + Duration::from_millis(wait));
                    ctx.request_repaint_after(Duration::from_millis(wait + 10));
                }
            }
            if i == self.active && t.syntax.0 != v {
                let diags = t
                    .doc
                    .syntax_errors()
                    .into_iter()
                    .take(50)
                    .map(|(r, m)| {
                        let (line, col) = t.doc.line_col(r.start);
                        let (mut end_line, mut end_col) = t.doc.line_col(r.end);
                        // Une zone d'erreur de plusieurs lignes (un `self::` inachevé avale tout
                        // ce qui suit) : soulignée sur sa première ligne seulement.
                        if end_line > line {
                            end_line = line;
                            end_col = t.doc.line_text(line).trim_end_matches(['\n', '\r']).chars().count().max(col + 1);
                        }
                        // Le cœur écrit en français : traduit ici.
                        let message = match m.strip_prefix("Syntaxe : « ").and_then(|r| r.strip_suffix(" » manquant")) {
                            Some(kind) => tr!("Syntaxe : « {} » manquant", kind),
                            None => crate::i18n::t("Erreur de syntaxe").to_string(),
                        };
                        Diagnostic { line, col, end_line, end_col, severity: Severity::Error, message, source: crate::i18n::t("syntaxe"), related: Vec::new() }
                    })
                    .collect();
                t.syntax = (v, diags);
            }
            if t.lint_due.is_some_and(|d| d <= now)
                && let Some(p) = &t.doc.path
            {
                t.lint_due = None;
                lint.push((p.clone(), t.doc.language, t.doc.rope.to_string()));
            }
        }
        crate::prof::mark(&mut prof, "fond: onglets");
        if let Some(text) = live_settings {
            self.apply_settings_text(ctx, &text);
        }
        // Copiés seulement quand une analyse part (pas à chaque image).
        let (root, settings) = if lint.is_empty() { (PathBuf::new(), None) } else { (self.root.clone(), Some(self.settings.clone())) };
        for (p, lang, text) in lint {
            let Some(settings) = settings.as_ref() else { break };
            if lang == Language::Php {
                self.magod.text(&p, &text);
            }
            // Un commentaire @noinspection ajouté ou retiré.
            self.refilter(&p, None);
            self.linter.request(ctx, &root, &p, lang, &text, Trigger::Edit, settings);
        }
        crate::prof::mark(&mut prof, "fond: analyses lancées");
        if let Some(p) = prof {
            p.finish("  fond");
        }
    }

    // ------------------------------------------------------------------ barre du haut

    /// La branche git du projet (relue au plus toutes les 2 s, et seulement quand on dessine).
    fn git_branch(&mut self) -> Option<String> {
        if self.git.0.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            let first = self.git.0.is_none();
            self.git.0 = Some(Instant::now());
            if self.branch_job.as_ref().is_none_or(|(r, _)| *r != self.root) {
                let (root, known) = (self.root.clone(), self.git.1.clone());
                let rx = crate::offdisk::read(self.repaint_ctx.as_ref(), move || read_git_branch(&root), move |b| *b != known);
                if first && let Some(b) = crate::offdisk::wait(&rx) {
                    self.git.1 = b;
                } else {
                    self.branch_job = Some((self.root.clone(), rx));
                }
            }
        }
        if let Some((root, rx)) = &self.branch_job
            && let Ok(b) = rx.try_recv()
        {
            if *root == self.root {
                self.git.1 = b;
            }
            self.branch_job = None;
        }
        self.git.1.clone()
    }

    /// La barre du haut : menu, projet, branche, chemin du fichier, recherche (Ctrl-P).
    fn top_bar(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let bar = ui.max_rect();
        let cy = bar.center().y.round();
        let pt = ui.painter().clone();
        let at = |x: f32, w: f32, h: f32| Rect::from_min_size(pos2(x, (cy - h / 2.0).round()), vec2(w, h));

        // Menu. (Sous macOS, la barre des menus du système le remplace : voir macmenu.rs.)
        let mut chosen = None;
        let mut project = None;
        let menu_rect = (!cfg!(target_os = "macos")).then(|| {
            let mr = at(bar.min.x, 32.0, 32.0);
            let id = egui::Id::unique("top-menu");
            // Sans second `interact` sur ce bouton : il lui retirerait le focus, et Tab n'irait pas plus loin.
            let open = egui::Popup::is_id_open(&ctx, id.with("popup"));
            let resp = widgets::icon_button(ui, mr, id, Icon::Hamburger, 18.0, open).on_hover_text(t("Menu"));
            crate::guide::anchor(&ctx, || crate::guide::MENU_ANCHOR.into(), mr);
            egui::Popup::menu(&resp).frame(widgets::menu_frame()).show(|ui| self.main_menu(ui, &mut chosen, &mut project));
            mr
        });

        // Projet : icône, nom, et la branche git.
        let mut x = menu_rect.map_or(bar.min.x, |mr| mr.max.x + 10.0);
        let name = self.root.file_name().map_or(self.root.display().to_string(), |n| n.to_string_lossy().into_owned());
        let g = pt.layout_no_wrap(name, widgets::semibold(13.5), theme::TEXT);
        let pr = at(x, 16.0 + 8.0 + g.size().x + 12.0 + 10.0 + 12.0, 30.0);
        let presp = ui.interact(pr, egui::Id::unique("top-project"), Sense::click()).on_hover_text(format!("{}\n{}", self.root.display(), commands::with_keys(t("Changer de projet"), Cmd::OpenProject)));
        let h = widgets::ease(&ctx, presp.id, presp.hovered());
        if h > 0.0 {
            pt.rect_filled(pr, 7.0, theme::RAISE_2.gamma_multiply(h));
        }
        let mut px = pr.min.x + 10.0;
        // L'icône du projet (choisie ou trouvée), sinon le dossier.
        let icon_rect = Rect::from_min_size(pos2(px, cy - 8.0), vec2(16.0, 16.0));
        let root = self.root.clone();
        let painted = self.project_icon(&root).is_some_and(|p| crate::projicon::paint(&ctx, &pt, &p, icon_rect));
        if !painted {
            icons::paint(&pt, Icon::Folder, icon_rect, theme::ACCENT_TEXT);
        }
        self.update_window_icon(&ctx);
        px += 24.0;
        let gw = g.size().x;
        pt.galley(pos2(px, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::TEXT);
        px += gw + 6.0;
        icons::paint(&pt, Icon::ChevronDown, Rect::from_center_size(pos2(px + 6.0, cy), vec2(12.0, 12.0)), theme::mix(theme::DECOR, theme::TEXT, h));
        self.projects_button = pr;
        if presp.clicked() {
            // Déjà déroulée : le bouton la referme, comme un menu.
            if matches!(self.overlay, Overlay::Projects { anchor: Some(_), .. }) {
                self.overlay = Overlay::None;
            } else {
                chosen = Some(Cmd::OpenProject);
                self.projects_anchor = Some(pos2(pr.min.x, pr.max.y + 4.0));
            }
        }
        x = pr.max.x + 6.0;
        if let Some(branch) = self.git_branch() {
            let g = pt.layout_no_wrap(branch.clone(), FontId::proportional(12.5), theme::MUTED);
            let br = at(x, 14.0 + 6.0 + g.size().x + 20.0, 24.0);
            pt.rect(br, 12.0, theme::RAISE, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside);
            icons::paint(&pt, Icon::GitBranch, Rect::from_min_size(pos2(br.min.x + 10.0, cy - 7.0), vec2(14.0, 14.0)), theme::SUCCESS);
            pt.galley(pos2(br.min.x + 30.0, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::MUTED);
            if ui.interact(br, egui::Id::unique("top-branch"), Sense::click()).on_hover_text(format!("{} — {}", tr!("Branche git : {}", branch), commands::with_keys(t("branches et opérations"), Cmd::GitOperations))).clicked() {
                chosen = Some(Cmd::GitOperations);
            }
            x = br.max.x + 16.0;
        }

        // Recherche (la palette), à droite.
        let sw = 300.0_f32.min((bar.max.x - x - 20.0) * 0.45).max(120.0);
        let sr = at(bar.max.x - sw - 4.0, sw, 30.0);
        let sresp = ui.interact(sr, egui::Id::unique("top-search"), Sense::click());
        crate::guide::anchor(&ctx, || crate::guide::SEARCH_ANCHOR.into(), sr);
        let h = widgets::ease(&ctx, sresp.id, sresp.hovered());
        pt.rect(sr, 8.0, theme::mix(theme::FIELD, theme::RAISE, h), Stroke::new(1.0, theme::mix(theme::BORDER, theme::BORDER_STRONG, h)), egui::StrokeKind::Inside);
        icons::paint(&pt, Icon::Magnifier, Rect::from_min_size(pos2(sr.min.x + 10.0, cy - 7.0), vec2(14.0, 14.0)), theme::DECOR);
        let palette_keys = commands::entry(Cmd::Palette).keys();
        let caps_left = if palette_keys.is_empty() { sr.max.x - 7.0 } else { widgets::key_caps(&pt, sr.max.x - 7.0, cy, palette_keys) };
        let hint = pt.layout_job({
            let mut j = egui::text::LayoutJob::simple_singleline(t("Commandes, onglets, projets…").into(), FontId::proportional(12.5), theme::FAINT);
            j.wrap = egui::text::TextWrapping { max_width: caps_left - sr.min.x - 40.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            j
        });
        pt.galley(pos2(sr.min.x + 32.0, widgets::snap(&ctx, cy - hint.size().y / 2.0)), hint, theme::FAINT);
        if sresp.clicked() {
            chosen = Some(Cmd::Palette);
        }

        // Le chemin du fichier actif, entre les deux.
        let crumbs_max = sr.min.x - 16.0;
        let active_path = match self.tabs.get(self.active) {
            Some(Tab::Editor(tab)) => tab.doc.path.clone(),
            _ => None,
        };
        if let Some(path) = &active_path
            && crumbs_max - x > 80.0
        {
            // Chaque dossier et le fichier : un clic les montre dans l'explorateur.
            let rel = path.strip_prefix(&self.root).unwrap_or(path).to_path_buf();
            let mut at = if path.starts_with(&self.root) { self.root.clone() } else { PathBuf::new() };
            let mut parts: Vec<(String, PathBuf)> = rel
                .iter()
                .map(|p| {
                    at.push(p);
                    (p.to_string_lossy().into_owned(), at.clone())
                })
                .collect();
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            pt.line_segment([pos2(x - 8.0, cy - 9.0), pos2(x - 8.0, cy + 9.0)], Stroke::new(1.0, theme::BORDER));
            icons::paint_color(&pt, icons::file_icon(&name), Rect::from_min_size(pos2(x + 2.0, cy - 8.0), vec2(16.0, 16.0)));
            let room = crumbs_max - x - 26.0;
            let sep = pt.layout_no_wrap("›".to_string(), FontId::proportional(12.5), theme::DECOR);
            const GAP: f32 = 7.0;
            let layout = |parts: &[(String, PathBuf)], elided: bool| -> Vec<std::sync::Arc<egui::Galley>> {
                let n = parts.len();
                let mut v: Vec<_> = parts
                    .iter()
                    .enumerate()
                    .map(|(i, (label, _))| {
                        let (font, color) = if i + 1 == n { (widgets::medium(12.5), theme::TEXT) } else { (FontId::proportional(12.5), theme::MUTED) };
                        pt.layout_no_wrap(label.clone(), font, color)
                    })
                    .collect();
                if elided {
                    v.insert(0, pt.layout_no_wrap("…".to_string(), FontId::proportional(12.5), theme::FAINT));
                }
                v
            };
            let width = |gs: &[std::sync::Arc<egui::Galley>]| gs.iter().map(|g| g.size().x + 8.0).sum::<f32>() + gs.len().saturating_sub(1) as f32 * (sep.size().x + 2.0 * GAP);
            // Trop long : les premiers dossiers cèdent la place à « … ».
            let mut elided = false;
            let mut gs = layout(&parts, elided);
            while parts.len() > 1 && width(&gs) > room {
                parts.remove(0);
                elided = true;
                gs = layout(&parts, elided);
            }
            let mut px = x + 20.0;
            let offset = usize::from(elided);
            for (k, g) in gs.into_iter().enumerate() {
                if k > 0 {
                    px += GAP;
                    pt.galley(pos2(px, widgets::snap(&ctx, cy - sep.size().y / 2.0)), sep.clone(), theme::DECOR);
                    px += sep.size().x + GAP;
                }
                let w = (g.size().x + 8.0).min(crumbs_max - px).max(0.0);
                let r = Rect::from_min_size(pos2(px, cy - 11.0), vec2(w, 22.0));
                let target = k.checked_sub(offset).and_then(|i| parts.get(i)).map(|p| p.1.clone());
                if let Some(target) = target {
                    let resp = ui.interact(r, egui::Id::unique("top-crumb").with(k), Sense::click());
                    let h = widgets::ease(&ctx, resp.id, resp.hovered());
                    if h > 0.0 {
                        pt.rect_filled(r, 5.0, theme::RAISE_2.gamma_multiply(h));
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        self.reveal_in_tree(&target);
                    }
                    resp.on_hover_text(t("Montrer dans l'explorateur"));
                }
                let clip = pt.with_clip_rect(r.intersect(Rect::everything_left_of(crumbs_max)));
                clip.galley(pos2(px + 4.0, widgets::snap(&ctx, cy - g.size().y / 2.0)), g, theme::TEXT);
                px += w;
            }
        }

        if project.is_some() {
            self.pending_project = project;
        }
        if let Some(cmd) = chosen {
            // « Ouvrir un projet » du menu : la liste déroulée sous le menu.
            if cmd == Cmd::OpenProject
                && self.projects_anchor.is_none()
                && let Some(mr) = menu_rect
            {
                self.projects_anchor = Some(pos2(mr.min.x, mr.max.y + 4.0));
            }
            self.run(&ctx, cmd);
        }
    }

    /// Un fichier ou un dossier ouvert depuis le système (Finder) : un dossier devient le projet ;
    /// un fichier hors du projet ouvre d'abord le sien (le dossier git qui le contient, sinon son
    /// dossier), comme au lancement.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn open_from_system(&mut self, ctx: &egui::Context, path: PathBuf) {
        if path.is_dir() {
            self.switch_project(ctx, path);
            return;
        }
        if !path.starts_with(&self.root) {
            let dir = path.parent().map(PathBuf::from).unwrap_or_else(|| self.root.clone());
            let project = dir.ancestors().find(|d| d.join(".git").exists()).map(PathBuf::from).unwrap_or(dir);
            self.switch_project(ctx, project);
        }
        self.open(ctx, &path, None);
    }

    /// Le guide pas à pas, par-dessus tout le reste (dessiné en dernier : les ancres de l'image
    /// sont toutes posées).
    fn guide_ui(&mut self, ctx: &egui::Context) {
        let Some(g) = &mut self.guide else { return };
        let mut requests = Vec::new();
        if !g.show(ctx, &mut requests) {
            self.guide = None;
        }
        for r in requests {
            match r {
                crate::guide::Request::Run(cmd) => self.run(ctx, cmd),
                crate::guide::Request::Palette(text) => self.overlay = Overlay::Palette { query: text, selected: 0, goto: Box::default() },
            }
        }
    }

    /// Les commandes à cocher dans la barre des menus de macOS.
    #[cfg(target_os = "macos")]
    const CHECKABLE: [Cmd; 10] = [Cmd::ToggleTree, Cmd::ToggleProblems, Cmd::ToggleTests, Cmd::ToggleDebug, Cmd::ToggleSeparators, Cmd::ToggleEmmet, Cmd::SoftWrap, Cmd::ToggleStickyScroll, Cmd::ToggleMinimap, Cmd::ColumnMode];

    /// L'état d'une commande à cocher dans les menus ; None pour les autres, et pour celles de
    /// l'éditeur sans onglet d'éditeur actif.
    fn menu_checked(&self, cmd: Cmd) -> Option<bool> {
        match cmd {
            Cmd::ToggleTree => Some(self.show_tree),
            Cmd::ToggleProblems => Some(self.show_problems),
            Cmd::ToggleTests => Some(self.tests.panel),
            Cmd::ToggleDebug => Some(self.debugger.panel),
            Cmd::ToggleSeparators => Some(self.settings.method_separators),
            Cmd::ToggleEmmet => Some(self.settings.emmet),
            Cmd::ToggleStickyScroll => Some(self.settings.sticky_scroll),
            Cmd::ToggleMinimap => Some(self.settings.minimap),
            Cmd::SoftWrap | Cmd::ColumnMode => match self.tabs.get(self.active) {
                Some(Tab::Editor(t)) => Some(if cmd == Cmd::SoftWrap { t.view.soft_wrap } else { t.view.column_mode }),
                Some(Tab::Diff(_)) if cmd == Cmd::SoftWrap => Some(!self.state.diff_no_wrap),
                _ => None,
            },
            _ => None,
        }
    }

    /// macOS : la barre des menus du système, à jour (coches, projets récents ; reconstruite si
    /// la langue ou les raccourcis ont changé).
    #[cfg(target_os = "macos")]
    fn sync_mac_menu(&self, ctx: &egui::Context) {
        let checked: Vec<(Cmd, bool)> = Self::CHECKABLE.iter().map(|&c| (c, self.menu_checked(c).unwrap_or(false))).collect();
        let recent: Vec<&PathBuf> = self.state.recent_projects.iter().filter(|p| **p != self.root).collect();
        crate::macmenu::sync(ctx, &checked, &recent);
    }

    /// Le menu unique (hamburger) : l'essentiel à plat, le reste en sous-menus.
    fn main_menu(&self, ui: &mut Ui, chosen: &mut Option<Cmd>, project: &mut Option<PathBuf>) {
        widgets::width(ui, 300.0);
        let mut item = |ui: &mut Ui, cmd: Cmd| {
            let e = commands::entry(cmd);
            let resp = widgets::Item::new(e.label()).command(cmd).show(ui);
            crate::guide::cmd_anchor(ui.ctx(), cmd, resp.rect);
            if resp.clicked() {
                *chosen = Some(cmd);
                ui.close();
            }
        };
        item(ui, Cmd::Palette);
        item(ui, Cmd::Guide);
        widgets::sep(ui);
        item(ui, Cmd::OpenProject);
        let others: Vec<&PathBuf> = self.state.recent_projects.iter().filter(|p| **p != self.root).collect();
        let resp = widgets::Item::new(t("Projets récents")).icon(Some(Icon::History)).submenu().enabled(!others.is_empty()).show(ui);
        egui::containers::menu::SubMenu::new().show(ui, &resp, |ui| {
            widgets::width(ui, 340.0);
            for p in &others {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let dir = p.parent().map(|d| short_home(d)).unwrap_or_default();
                if widgets::Item::new(&name).icon(Some(Icon::Folder)).keys(&dir).show(ui).clicked() {
                    *project = Some((*p).clone());
                    ui.close();
                }
            }
        });
        item(ui, Cmd::OpenFile);
        item(ui, Cmd::NewFile);
        item(ui, Cmd::Save);
        widgets::sep(ui);
        item(ui, Cmd::Find);
        item(ui, Cmd::FindInProject);
        item(ui, Cmd::ReplaceInProject);
        widgets::sep(ui);
        for &title in commands::MAIN_SUBMENUS {
            let (icon, tone) = match title {
                "Sélection" => (Icon::Rows, Tone::See),
                "Aller à" => (Icon::Goto, Tone::See),
                "Code" => (Icon::Code, Tone::Structure),
                "Git" => (Icon::IjGit, Tone::Git),
                "Affichage" => (Icon::Eye, Tone::See),
                "Outils" => (Icon::Sliders, Tone::Add),
                _ => (Icon::Edit, Tone::Edit),
            };
            let Some((_, items)) = commands::MENUS.iter().find(|(m, _)| *m == title) else {
                continue;
            };
            let resp = widgets::Item::new(t(title)).icon(Some(icon)).tone(tone).submenu().show(ui);
            crate::guide::anchor(ui.ctx(), || format!("menu:{title}"), resp.rect);
            egui::containers::menu::SubMenu::new().show(ui, &resp, |ui| {
                widgets::width(ui, 320.0);
                for it in items.iter() {
                    let Some(cmd) = it else {
                        widgets::sep(ui);
                        continue;
                    };
                    let e = commands::entry(*cmd);
                    let checked = self.menu_checked(*cmd);
                    let icon = if checked.is_some() { None } else { commands::icon(*cmd) };
                    let resp = widgets::Item::new(e.label()).command(*cmd).icon(icon).checked(checked).show(ui);
                    crate::guide::cmd_anchor(ui.ctx(), *cmd, resp.rect);
                    if resp.clicked() {
                        *chosen = Some(*cmd);
                        ui.close();
                    }
                }
            });
        }
        widgets::sep(ui);
        let mut item = |ui: &mut Ui, cmd: Cmd| {
            let e = commands::entry(cmd);
            let resp = widgets::Item::new(e.label()).command(cmd).show(ui);
            crate::guide::cmd_anchor(ui.ctx(), cmd, resp.rect);
            if resp.clicked() {
                *chosen = Some(cmd);
                ui.close();
            }
        };
        item(ui, Cmd::Settings);
        item(ui, Cmd::About);
        item(ui, Cmd::Quit);
    }

    // ------------------------------------------------------------------ explorateur

    fn tree_ui(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let mut prof = crate::prof::Frame::new();
        self.refresh_git_marks();
        crate::prof::mark(&mut prof, "marques git");
        // En haut : les onglets Local, Serveur, Git ; le contenu en dessous.
        let full = ui.max_rect();
        if let Some(pos) = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.press_origin() } else { None }) {
            self.side_active = full.contains(pos);
        }
        // Les onglets Local / Remote : seulement pour l'explorateur.
        let content = if matches!(self.side_view, SideView::Project | SideView::Remote) {
            let strip = Rect::from_min_size(full.min, vec2(full.width(), sidetabs::HEIGHT));
            self.side_tabs(ctx, ui, strip);
            Rect::from_min_max(pos2(full.min.x, strip.max.y), full.max)
        } else {
            full
        };
        // Le panneau mesure son contenu pour garder sa largeur : tout l'espace est à nous.
        ui.expand_to_include_rect(full);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(content).layout(Layout::top_down(Align::Min)));
        match self.side_view {
            SideView::Project => self.project_view(ctx, &mut child),
            SideView::Changes => self.changes_view(ctx, &mut child),
            SideView::Structure => self.structure_view(ctx, &mut child),
            SideView::Problems => self.problems_view(ctx, &mut child),
            SideView::Hierarchy => self.hierarchy_view(ctx, &mut child),
            SideView::Todo => self.todo_view(ctx, &mut child),
            SideView::Remote => {
                let root = self.root.clone();
                let acts = self.remote.panel(ctx, &mut child, &self.deploys, &root);
                self.remote_actions(ctx, acts);
            }
        }
        crate::prof::mark(&mut prof, "vue");
        if let Some(p) = prof {
            p.finish("  panneau de gauche");
        }
    }

    fn set_side_view(&mut self, ctx: &egui::Context, view: SideView) {
        if self.side_view == view && self.show_tree {
            self.show_tree = false;
            return;
        }
        self.side_view = view;
        self.show_tree = true;
        if view == SideView::Changes {
            self.refresh_git(ctx);
        }
    }

    /// Sous-menu « Git » du clic droit de l'explorateur : seules les actions qui ont un sens
    /// pour l'état git du fichier (ou du dossier) sont proposées.
    /// Sous-menu « Contrôles du fichier » (clic droit sur un fichier ou son onglet) : tous,
    /// tous sauf sur les marqueurs d'un modèle, ou aucun (la coloration reste). Écrit dans
    /// `.tenet/inspections.json` (voir `pagetpl::set_checks`).
    fn checks_menu(&self, ui: &mut Ui, path: &Path) -> Option<crate::pagetpl::Checks> {
        use crate::pagetpl::Checks;
        if !path.starts_with(&self.root) || Language::from_path(path) == Language::Plain {
            return None;
        }
        let mut pick = None;
        let resp = widgets::Item::new(t("Contrôles du fichier")).icon(Some(Icon::Problems)).submenu().show(ui);
        egui::containers::menu::SubMenu::new().show(ui, &resp, |ui| {
            widgets::width(ui, 380.0);
            let now = crate::pagetpl::checks_of(&self.root, path);
            // Les marqueurs : ceux déjà déclarés, sinon ceux que le texte semble utiliser.
            let markers = match &now {
                Checks::Markers(s) => Some((s.clone(), s.clone())),
                _ => {
                    let open = self.tabs.iter().find_map(|t| match t {
                        Tab::Editor(e) if e.doc.path.as_deref() == Some(path) => Some(e.doc.rope.to_string()),
                        _ => None,
                    });
                    open.or_else(|| std::fs::read_to_string(path).ok()).and_then(|text| crate::pagetpl::guess_syntax(&text))
                }
            };
            let mut item = |ui: &mut Ui, label: String, c: Checks| {
                let on = std::mem::discriminant(&now) == std::mem::discriminant(&c);
                if widgets::Item::new(&label).checked(Some(on)).show(ui).clicked() {
                    if !on {
                        pick = Some(c);
                    }
                    ui.close();
                }
            };
            item(ui, t("Tous les contrôles").to_string(), Checks::All);
            if let Some((syntax, label)) = markers {
                item(ui, tr!("Tous, sauf sur les marqueurs {} (modèle)", label), Checks::Markers(syntax));
            }
            item(ui, t("Aucun contrôle (la coloration reste)").to_string(), Checks::Off);
        });
        pick
    }

    /// Applique un choix de `checks_menu`.
    fn set_file_checks(&mut self, path: &Path, checks: &crate::pagetpl::Checks) {
        match crate::pagetpl::set_checks(&self.root, path, checks) {
            Ok(()) => {
                self.inspections_file_changed();
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.message = Some((
                    match checks {
                        crate::pagetpl::Checks::All => tr!("{} : tous les contrôles", name),
                        crate::pagetpl::Checks::Markers(_) => tr!("{} : contrôles tus sur les marqueurs du modèle", name),
                        crate::pagetpl::Checks::Off => tr!("{} : aucun contrôle", name),
                    },
                    false,
                ));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    /// `.tenet/inspections.json` a changé : règles d'affichage, gabarits et marqueurs relus.
    fn inspections_file_changed(&mut self) {
        self.reset_diag_rules();
        self.tpl_checked.clear();
        self.disk_scopes.clear();
        for t in &mut self.tabs {
            if let Tab::Editor(e) = t {
                e.scopes.1 = None;
            }
        }
        self.refilter_all();
    }

    fn git_menu(&self, ui: &mut Ui, path: &Path, is_dir: bool) -> Option<GitOp> {
        let (top, codes) = {
            let st = self.git_status.lock().unwrap();
            let st = st.as_ref()?;
            if st.top.as_os_str().is_empty() || !path.starts_with(&st.top) {
                return None;
            }
            let rel = path.strip_prefix(&st.top).ok()?.to_path_buf();
            let codes: Vec<String> = st.files.iter().filter(|(_, r)| if is_dir { r.starts_with(&rel) } else { r == &rel }).map(|(c, _)| c.trim().to_string()).collect();
            (st.top.clone(), codes)
        };
        let _ = top;
        let untracked = !codes.is_empty() && codes.iter().all(|c| c == "??");
        let changed = codes.iter().any(|c| c != "??");
        // Un fichier absent de l'état git est soit suivi et propre, soit ignoré.
        let tracked = !untracked && (changed || !is_dir && self.git_tracked(path));
        let mut op = None;
        let resp = widgets::Item::new(t("Git")).icon(Some(Icon::IjGit)).submenu().show(ui);
        egui::containers::menu::SubMenu::new().show(ui, &resp, |ui| {
            widgets::width(ui, 440.0);
            let mut item = |ui: &mut Ui, label: &str, icon: Icon, on: bool, o: GitOp| {
                if on && widgets::Item::new(label).icon(Some(icon)).show(ui).clicked() {
                    op = Some(o);
                    ui.close();
                }
            };
            item(ui, &t("Ajouter (git add)"), Icon::Plus, untracked || changed, GitOp::Add);
            item(ui, &t("Comparer avec HEAD"), Icon::Compare, !is_dir && changed, GitOp::Diff);
            item(ui, &t("Historique (git)"), Icon::History, tracked || is_dir && !untracked, GitOp::History);
            item(ui, &t("Annoter (git blame)"), Icon::GitBranch, !is_dir && tracked, GitOp::Blame);
            if changed || tracked || untracked {
                widgets::sep(ui);
            }
            item(ui, &t("Annuler les modifications (revenir à HEAD)"), Icon::Undo, changed, GitOp::Rollback);
            item(ui, &t("Ne plus suivre (garder le fichier)"), Icon::Revert, tracked, GitOp::Untrack);
            item(ui, &t("Ajouter au .gitignore"), Icon::EyeOff, true, GitOp::Ignore);
        });
        op
    }

    /// Le fichier est-il suivi par git (`git ls-files`) ? Appelé à l'ouverture du menu seulement.
    fn git_tracked(&self, path: &Path) -> bool {
        let top = self.git_top();
        crate::platform::command("git").arg("-C").arg(&top).args(["ls-files", "--error-unmatch", "--"]).arg(path).output().is_ok_and(|o| o.status.success())
    }

    fn git_file_op(&mut self, ctx: &egui::Context, op: GitOp, path: &Path, many: &[PathBuf], is_dir: bool) {
        let top = self.git_top();
        let rels: Vec<PathBuf> = many.iter().filter_map(|p| p.strip_prefix(&top).ok().map(Path::to_path_buf)).collect();
        match op {
            GitOp::Add => self.start_git(crate::git::add(ctx, &top, rels)),
            GitOp::Rollback => self.start_git(crate::git::rollback(ctx, &top, rels)),
            GitOp::Untrack => self.start_git(crate::git::untrack(ctx, &top, rels)),
            GitOp::Ignore => self.add_to_gitignore(ctx, path, is_dir),
            GitOp::Diff => self.open_diff(ctx, path),
            GitOp::History => {
                let rel = path.strip_prefix(&top).unwrap_or(path).to_path_buf();
                if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Log(l) if l.file.as_ref() == Some(&rel))) {
                    self.active = i;
                } else {
                    let tab = crate::logview::LogTab::new(ctx, &top, Some(rel));
                    let at = (self.active + 1).min(self.tabs.len());
                    self.insert_tab(at, Tab::Log(Box::new(tab)));
                    self.active = at;
                }
            }
            GitOp::Blame => {
                self.open(ctx, path, None);
                if self.editor().is_some_and(|t| t.blame.is_none() && t.doc.path.as_deref() == Some(path)) {
                    self.run(ctx, Cmd::ToggleBlame);
                }
            }
        }
    }

    /// Ajoute le fichier ou le dossier au .gitignore du dépôt (« /chemin », « /dossier/ »),
    /// puis relit l'état git.
    fn add_to_gitignore(&mut self, ctx: &egui::Context, path: &Path, dir: bool) {
        let top = self.git_top();
        let Ok(rel) = path.strip_prefix(&top) else { return };
        let pattern = format!("/{}{}", rel.to_string_lossy().replace('\\', "/"), if dir { "/" } else { "" });
        let file = top.join(".gitignore");
        let mut text = std::fs::read_to_string(&file).unwrap_or_default();
        if text.lines().any(|l| l.trim() == pattern) {
            self.message = Some((tr!("« {} » est déjà dans le .gitignore", pattern), false));
            return;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&pattern);
        text.push('\n');
        match std::fs::write(&file, text) {
            Ok(()) => {
                self.message = Some((tr!("« {} » ajouté au .gitignore", pattern), false));
                // Un .gitignore ouvert dans un onglet se recharge (sans perte : il n'était pas modifié).
                self.refresh_git(ctx);
            }
            Err(e) => self.message = Some((tr!(".gitignore : {}", e), true)),
        }
    }

    fn refresh_git(&mut self, ctx: &egui::Context) {
        self.git_status = git_status(ctx, &self.root, &self.git_status);
    }

    /// Le dossier du dépôt (celui de `git status`), sinon la racine du projet.
    /// Le fichier de l'onglet actif : éditeur, tableur, diff, historique local, ou historique
    /// git d'un fichier.
    fn current_file(&self) -> Option<PathBuf> {
        match self.tabs.get(self.active)? {
            Tab::Editor(t) => t.doc.path.clone(),
            Tab::Sheet(s) => s.path().map(Path::to_path_buf),
            Tab::Hex(h) => Some(h.path.clone()),
            Tab::Diff(d) => Some(d.path.clone()),
            Tab::Log(l) => l.file.as_ref().map(|f| l.top.join(f)),
            _ => None,
        }
    }

    fn git_top(&self) -> PathBuf {
        self.git_status.lock().unwrap().as_ref().map(|g| g.top.clone()).filter(|t| !t.as_os_str().is_empty()).unwrap_or_else(|| self.root.clone())
    }

    /// Lance une opération git, sauf si une autre est en cours. Les modifications non
    /// enregistrées sont enregistrées d'abord : git travaille sur le disque.
    fn start_git(&mut self, job: crate::git::Job) {
        if let Some(j) = &self.git_job {
            self.message = Some((tr!("Patientez : {}", j.label), true));
            return;
        }
        self.message = Some((job.label.clone(), false));
        self.git_job = Some(job);
    }

    /// Une opération git s'est terminée : compte rendu, état git relu, fichiers rechargés.
    fn poll_git_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.git_job else { return };
        let Some(result) = job.slot.lock().unwrap().take() else { return };
        let kind = job.kind;
        self.git_job = None;
        match result {
            Ok(m) => {
                self.message = Some((m, false));
                if kind == crate::git::JobKind::Commit {
                    self.commit_msg.clear();
                    self.commit_amend = false;
                    self.commit_excluded.clear();
                    self.commit_included.clear();
                    self.commit_hunks.clear();
                }
            }
            Err(e) if matches!(kind, crate::git::JobKind::Install | crate::git::JobKind::Docker) => self.message = Some((e, true)),
            Err(e) => self.message = Some((tr!("git : {}", e), true)),
        }
        if kind == crate::git::JobKind::Install {
            self.lsp.restart(&self.settings.lsp);
            return;
        }
        if kind == crate::git::JobKind::Docker {
            if let Some(w) = &mut self.docker {
                w.soon();
            }
            return;
        }
        self.refresh_git(ctx);
        self.git.0 = None;
        self.git_job_done(ctx, kind);
        // Checkout, pull, stash : les fichiers ouverts ont pu changer.
        self.disk_checked = Instant::now().checked_sub(Duration::from_secs(10)).unwrap_or_else(Instant::now);
    }

    /// Un nouveau terminal dans le projet ; `command` y est lancé (claude…).
    fn new_terminal(&mut self, ctx: &egui::Context, command: Option<&str>) {
        let id = self.term_next_id;
        self.term_next_id += 1;
        let name = match command {
            Some("claude") => "Claude Code".to_string(),
            Some(c) => c.to_string(),
            None => tr!("Terminal {}", id),
        };
        match crate::terminal::Terminal::spawn(ctx, id, &self.root, &name, command) {
            Ok(t) => {
                self.terminals.push(t);
                self.term_active = self.terminals.len() - 1;
                self.show_terminal = true;
                self.term_focus_request = true;
            }
            Err(e) => self.message = Some((tr!("Terminal : {}", e), true)),
        }
    }

    /// Lance un script du projet dans un terminal à son nom. Relancé, il remplace son terminal :
    /// le précédent (un serveur de développement…) est arrêté.
    fn run_script(&mut self, ctx: &egui::Context, s: &crate::scripts::Script) {
        let rel = s.dir.strip_prefix(&self.root).map(|r| r.display().to_string()).unwrap_or_default();
        let command = s.command();
        let name = if rel.is_empty() { command.clone() } else { format!("{rel} : {command}") };
        if self.run_in_terminal(ctx, &s.dir.clone(), &name, &command) {
            self.script_recent.retain(|(d, n)| !(*d == s.dir && *n == s.name));
            self.script_recent.insert(0, (s.dir.clone(), s.name.clone()));
            self.script_recent.truncate(20);
        }
    }

    /// F5 : le fichier courant lancé avec son programme habituel (php, node, python…), après
    /// l'avoir enregistré. Dans package.json, composer.json ou un Makefile : le script de la
    /// ligne du curseur, sinon la liste ; une page HTML s'ouvre dans le navigateur ; un fichier
    /// de requêtes HTTP exécute celle du curseur.
    fn run_file(&mut self, ctx: &egui::Context) {
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else {
            self.run(ctx, Cmd::RunScript);
            return;
        };
        if t.doc.language == Language::Http {
            self.run(ctx, Cmd::HttpRun);
            return;
        }
        let Some(path) = t.doc.path.clone() else { return };
        let line = t.doc.line_of(t.doc.primary().head);
        let first = t.doc.line_text(0).trim_end().to_string();
        let text = t.doc.rope.to_string();
        let declared = crate::scripts::scripts_in(&path, &text, &self.root);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !declared.is_empty() || matches!(name.as_str(), "package.json" | "composer.json" | "Makefile" | "makefile" | "GNUmakefile") {
            // Le script de la ligne du curseur ; dans un Makefile, la cible dont la recette le
            // contient. Ailleurs, la liste des scripts.
            let make = !name.ends_with(".json");
            match declared.iter().rev().find(|s| s.line == line || (make && s.line < line)) {
                Some(s) => self.run_script(ctx, &s.clone()),
                None => self.run(ctx, Cmd::RunScript),
            }
            return;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let active = self.active;
        if matches!(ext.as_str(), "html" | "htm") {
            self.save_tab(ctx, active);
            if let Err(e) = crate::platform::open_url(&format!("file://{}", path.display())) {
                self.message = Some((e.to_string(), true));
            }
            return;
        }
        let Some(command) = crate::scripts::file_command(&path, &self.root, &first) else {
            self.message = Some((tr!("Aucun programme connu pour lancer « {} ».", name), true));
            return;
        };
        self.save_tab(ctx, active);
        let root = self.root.clone();
        self.run_in_terminal(ctx, &root, &format!("▶ {name}"), &command);
    }

    /// Archive : l'entrée double-cliquée extraite (sur un autre fil), puis ouverte. Déjà ouverte,
    /// son onglet est simplement montré : la réextraire écraserait ses modifications.
    fn zip_open(&mut self, ctx: &egui::Context, zip: PathBuf, entry: String) {
        let Some(tmp) = crate::zipedit::temp_path(&zip, &entry) else {
            self.message = Some((tr!("Nom d'entrée refusé : {}", entry), true));
            return;
        };
        if self.zip_links.contains_key(&tmp) && self.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_ref() == Some(&tmp))) {
            self.open(ctx, &tmp, None);
            return;
        }
        self.message = Some((tr!("Extraction de {}…", entry), false));
        let (tx, ctx2) = (self.zip_jobs.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = crate::zipedit::extract(&zip, &entry);
            let _ = tx.send(ZipDone::Extracted(zip, entry, r));
            ctx2.request_repaint();
        });
    }

    /// Remet un fichier extrait dans son archive (sur un autre fil).
    fn zip_put_back(&mut self, ctx: &egui::Context, link: ZipLink) {
        let (tx, ctx2) = (self.zip_jobs.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = crate::zipedit::put_back(&link.zip, &link.entry, &link.tmp);
            let _ = tx.send(ZipDone::Put(link, r));
            ctx2.request_repaint();
        });
    }

    /// Les extractions et remises terminées ; la question suivante, s'il y en a une.
    fn zip_poll(&mut self, ctx: &egui::Context) {
        while let Ok(done) = self.zip_jobs.1.try_recv() {
            match done {
                ZipDone::Extracted(zip, entry, Ok(tmp)) => {
                    let always = self.zip_links.get(&tmp).is_some_and(|l| l.always);
                    self.zip_links.insert(tmp.clone(), ZipLink { tmp: tmp.clone(), zip: zip.clone(), entry, always });
                    self.open(ctx, &tmp, None);
                    let name = zip.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.message = Some((tr!("Ouvert depuis {} : à l'enregistrement, Tenet proposera de l'y remettre.", name), false));
                }
                ZipDone::Extracted(_, entry, Err(e)) => self.message = Some((tr!("Impossible d'extraire {} : {}", entry, e), true)),
                ZipDone::Put(link, Ok(())) => {
                    let name = link.zip.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.message = Some((tr!("Remis dans {} : {}", name, link.entry), false));
                }
                ZipDone::Put(link, Err(e)) => self.message = Some((tr!("Impossible de remettre {} dans l'archive : {}", link.entry, e), true)),
            }
        }
        if matches!(self.overlay, Overlay::None) && !self.zip_pending.is_empty() {
            self.overlay = Overlay::ZipPut(self.zip_pending.remove(0));
        }
    }

    /// Une commande dans le terminal de ce nom : remplacé s'il existe (son programme est arrêté),
    /// créé sinon.
    fn run_in_terminal(&mut self, ctx: &egui::Context, dir: &Path, name: &str, command: &str) -> bool {
        let id = self.term_next_id;
        self.term_next_id += 1;
        match crate::terminal::Terminal::spawn(ctx, id, dir, name, Some(command)) {
            Ok(term) => {
                if let Some(i) = self.terminals.iter().position(|t| t.name() == name) {
                    self.terminals[i] = term;
                    self.term_active = i;
                } else {
                    self.terminals.push(term);
                    self.term_active = self.terminals.len() - 1;
                }
                self.show_terminal = true;
                self.term_focus_request = true;
                true
            }
            Err(e) => {
                self.message = Some((tr!("Terminal : {}", e), true));
                false
            }
        }
    }

    /// Au-dessus de settings.json : l'aide de la clé sous le curseur, ses valeurs en un clic,
    /// les clés à ajouter ; et la vérification du fichier (dans les problèmes).
    fn settings_bar(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        use crate::settings_help as help;
        let Some(settings_path) = crate::settings::path() else { return };
        let Some(Tab::Editor(tab)) = self.tabs.get(self.active) else { return };
        if tab.doc.path.as_deref() != Some(settings_path.as_path()) {
            return;
        }
        let version = tab.doc.version();
        let text = tab.doc.rope.to_string();
        if self.settings_checked != version {
            self.settings_checked = version;
            self.tool_diags.entry(settings_path.clone()).or_default().insert("settings.json", help::validate(&text));
        }
        let head = tab.doc.primary().head;
        let line = tab.doc.line_of(head);
        let line_text = tab.doc.line_text(line).into_owned();
        let key = help::key_on_line(&line_text).and_then(|k| help::get(&k));
        let present: Vec<String> = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| v.as_object().map(|o| o.keys().cloned().collect())).unwrap_or_default();

        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::hover());
        let pt = ui.painter().clone();
        pt.rect_filled(bar, 0.0, theme::FIELD);
        pt.hline(bar.x_range(), bar.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        icons::paint(&pt, Icon::Settings, Rect::from_center_size(pos2(bar.min.x + 18.0, bar.min.y + 17.0), vec2(15.0, 15.0)), theme::ACCENT_TEXT);
        let y1 = bar.min.y + 17.0;
        let y2 = bar.min.y + 38.0;
        let mut edit: Option<(std::ops::Range<usize>, String)> = None;
        let mut rx = bar.max.x - 10.0;
        let mut hovered_palette: Option<String> = None;
        let mut hovered_tab_style: Option<String> = None;
        let mut hovered_scrollbar_style: Option<String> = None;
        let mut hovered_gemini: Option<String> = None;

        // « Ajouter une clé » : le panneau de toutes les clés, avec leur description.
        let missing = help::keys().iter().filter(|k| !present.contains(&k.key)).count();
        let mut cursor_to: Option<usize> = None;
        {
            let label = if missing > 0 { tr!("Ajouter une clé ({})", missing) } else { t("Toutes les clés").to_string() };
            let g = pt.layout_no_wrap(label, widgets::semibold(12.0), theme::TEXT);
            let r = Rect::from_min_max(pos2(rx - g.size().x - 40.0, y1 - 12.0), pos2(rx, y1 + 12.0));
            let resp = ui.interact(r, ui.scope_id().with("settings-add"), Sense::click());
            crate::guide::anchor(ctx, || "settings:add".into(), r);
            let open = self.key_picker.is_some();
            let h = widgets::ease(ctx, resp.id, resp.hovered() || open);
            pt.rect(r, 6.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, if open { widgets::alpha(theme::ACCENT, 0.7) } else { theme::BORDER_STRONG }), egui::StrokeKind::Inside);
            icons::paint(&pt, Icon::Plus, Rect::from_center_size(pos2(r.min.x + 15.0, y1), vec2(13.0, 13.0)), theme::ACCENT_TEXT);
            pt.galley(pos2(r.min.x + 28.0, y1 - g.size().y / 2.0), g, theme::TEXT);
            rx = r.min.x - 10.0;
            if resp.clicked() {
                self.key_picker = if open { None } else { Some(settingskeys::KeyPicker::new(pos2(r.max.x, r.max.y + 6.0), ctx.cumulative_frame_nr())) };
            }
            if let Some(kp) = &mut self.key_picker {
                let (picked, close) = settingskeys::show(ctx, kp, &present);
                if close {
                    self.key_picker = None;
                }
                match picked {
                    Some(settingskeys::Picked::Add(k)) => {
                        // Juste après « { », avec sa valeur par défaut ; curseur sur la valeur.
                        let at = text.find('{').map_or(0, |b| text[..=b].chars().count());
                        let value = serde_json::to_string(&k.default).unwrap_or_else(|_| "null".into());
                        let insert = format!("\n  \"{}\": {},", k.key, value);
                        cursor_to = Some(at + insert.chars().count() - 1 - value.chars().count());
                        edit = Some((at..at, insert));
                        self.key_picker = None;
                    }
                    Some(settingskeys::Picked::Goto(k)) => {
                        let needle = format!("\"{}\"", k.key);
                        if let Some(b) = text.find(&needle) {
                            let c = text[..b].chars().count();
                            cursor_to = Some(c + needle.chars().count() + 2);
                        }
                        self.key_picker = None;
                    }
                    None => {}
                }
            }
        }

        match key {
            Some(k) => {
                let mut x = bar.min.x + 34.0;
                let g = pt.layout_no_wrap(k.key.clone(), FontId::monospace(12.5), theme::ACCENT_TEXT);
                pt.galley(pos2(x, y1 - g.size().y / 2.0), g.clone(), theme::ACCENT_TEXT);
                x += g.size().x + 10.0;
                let chip = |pt: &egui::Painter, x: f32, text: String, color: Color32| -> f32 {
                    let g = pt.layout_no_wrap(text, FontId::proportional(11.5), color);
                    let r = Rect::from_min_size(pos2(x, y1 - 9.0), vec2(g.size().x + 14.0, 18.0));
                    pt.rect_filled(r, 9.0, color.gamma_multiply(0.14));
                    pt.galley(pos2(r.min.x + 7.0, y1 - g.size().y / 2.0), g, color);
                    r.max.x + 6.0
                };
                x = chip(&pt, x, k.type_name().to_string(), theme::MUTED);
                let default = serde_json::to_string(&k.default).unwrap_or_default();
                let default: String = default.chars().take(60).collect();
                x = chip(&pt, x, tr!("défaut : {}", default), theme::FAINT);
                // Valeurs en un clic.
                let mut choices: Vec<String> = k.values.iter().map(|v| format!("\"{v}\"")).collect();
                if k.default.is_boolean() {
                    choices = vec!["true".into(), "false".into()];
                }
                let current = help::value_span(&line_text).map(|(a, b)| line_text.chars().skip(a).take(b - a).collect::<String>());
                x += 8.0;
                // Où écrire une valeur choisie (début et fin de la valeur dans le fichier).
                let target = match (help::value_span(&line_text), self.tabs.get(self.active)) {
                    (Some((a, b)), Some(Tab::Editor(tab))) => Some((tab.doc.line_start(line) + a)..(tab.doc.line_start(line) + b)),
                    _ => None,
                };
                let mut hidden: Vec<String> = Vec::new();
                for (ci, c) in choices.iter().enumerate() {
                    let on = current.as_deref() == Some(c.as_str());
                    let shown = c.trim_matches('"').to_string();
                    let g = pt.layout_no_wrap(shown, widgets::semibold(11.5), if on { Color32::WHITE } else { theme::TEXT });
                    let r = Rect::from_min_size(pos2(x, y1 - 11.0), vec2(g.size().x + 16.0, 22.0));
                    // Place gardée pour « autres » s'il reste des valeurs après celle-ci.
                    let room = if ci + 1 < choices.len() { 74.0 } else { 0.0 };
                    if r.max.x > rx - room {
                        hidden = choices[ci..].to_vec();
                        break;
                    }
                    let resp = ui.interact(r, ui.scope_id().with(("settings-val", c.as_str())), Sense::click());
                    let h = widgets::ease(ctx, resp.id, resp.hovered());
                    let fill = if on { theme::ACCENT } else { theme::mix(theme::RAISE, theme::RAISE_2, h) };
                    pt.rect(r, 6.0, fill, Stroke::new(1.0, if on { theme::ACCENT } else { theme::BORDER_STRONG }), egui::StrokeKind::Inside);
                    pt.galley(pos2(r.min.x + 8.0, y1 - g.size().y / 2.0), g, if on { Color32::WHITE } else { theme::TEXT });
                    if resp.hovered() && k.key == "syntax_theme" {
                        hovered_palette = Some(c.trim_matches('"').to_string());
                    }
                    if resp.hovered() && k.key.starts_with("gemini_") && k.key.ends_with("model") {
                        hovered_gemini = Some(c.trim_matches('"').to_string());
                    }
                    if resp.hovered() && k.key == "tab_style" {
                        hovered_tab_style = Some(c.trim_matches('"').to_string());
                    }
                    if resp.hovered() && k.key == "scrollbar_style" {
                        hovered_scrollbar_style = Some(c.trim_matches('"').to_string());
                    }
                    if resp.clicked()
                        && !on
                        && let Some(t) = &target
                    {
                        edit = Some((t.clone(), c.clone()));
                    }
                    x = r.max.x + 6.0;
                }
                // + ou − (clavier ou pavé numérique) sur la ligne : la valeur suivante ou
                // précédente, le nombre augmenté ou diminué d'un pas.
                let focused = matches!(self.tabs.get(self.active), Some(Tab::Editor(tab)) if tab.view.has_focus() && tab.doc.sels.len() == 1 && tab.doc.primary().is_empty());
                let steppable = current.as_ref().is_some_and(|c| help::step_value(k, c, true, self.settings.code_font_size as f64).is_some());
                if focused && steppable && matches!(self.overlay, Overlay::None) && self.key_picker.is_none() && let (Some(t_range), Some(cur)) = (&target, &current) {
                    let steps: i32 = ctx.input_mut(|i| {
                        if i.modifiers.command || i.modifiers.alt {
                            return 0;
                        }
                        let mut n = 0;
                        let mut texts = 0;
                        for e in &i.events {
                            match e {
                                egui::Event::Text(s) if s == "+" => {
                                    n += 1;
                                    texts += 1;
                                }
                                egui::Event::Text(s) if s == "-" => {
                                    n -= 1;
                                    texts += 1;
                                }
                                _ => {}
                            }
                        }
                        // Sans texte (pavé numérique sur certains systèmes) : les touches.
                        if texts == 0 {
                            for e in &i.events {
                                match e {
                                    egui::Event::Key { key: Key::Plus, pressed: true, .. } => n += 1,
                                    egui::Event::Key { key: Key::Minus, pressed: true, .. } => n -= 1,
                                    _ => {}
                                }
                            }
                        }
                        i.events.retain(|e| !matches!(e, egui::Event::Text(s) if s == "+" || s == "-") && !matches!(e, egui::Event::Key { key: Key::Plus | Key::Minus, .. }));
                        n
                    });
                    if steps != 0 {
                        let mut v = cur.clone();
                        let fallback = self.settings.code_font_size as f64;
                        for _ in 0..steps.unsigned_abs() {
                            match help::step_value(k, &v, steps > 0, fallback) {
                                Some(n) => v = n,
                                None => break,
                            }
                        }
                        if v != *cur {
                            edit = Some((t_range.clone(), v));
                        }
                    }
                }
                // Les valeurs qui ne tiennent pas : dans un menu.
                if !hidden.is_empty() {
                    let g = pt.layout_no_wrap(format!("+{}", hidden.len()), widgets::semibold(11.5), theme::TEXT);
                    let r = Rect::from_min_size(pos2(x, y1 - 11.0), vec2(g.size().x + 34.0, 22.0));
                    let resp = ui.interact(r, ui.scope_id().with("settings-more"), Sense::click());
                    let h = widgets::ease(ctx, resp.id, resp.hovered());
                    pt.rect(r, 6.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
                    pt.galley(pos2(r.min.x + 8.0, y1 - g.size().y / 2.0), g, theme::TEXT);
                    icons::paint(&pt, Icon::ChevronDown, Rect::from_center_size(pos2(r.max.x - 13.0, y1), vec2(13.0, 13.0)), theme::MUTED);
                    let key_name = k.key.clone();
                    egui::Popup::menu(&resp).frame(widgets::menu_frame()).show(|ui| {
                        widgets::width(ui, 300.0);
                        for c in &hidden {
                            let v = c.trim_matches('"');
                            let resp = widgets::Item::new(v).show(ui);
                            if resp.hovered() && key_name.starts_with("gemini_") && key_name.ends_with("model") {
                                hovered_gemini = Some(v.to_string());
                            }
                            if resp.clicked() {
                                if let Some(t) = &target {
                                    edit = Some((t.clone(), c.clone()));
                                }
                                ui.close();
                            }
                        }
                    });
                }
                // Modèle Gemini : le tarif du modèle survolé, sinon de celui choisi.
                let default_model = if k.key == "gemini_commit_model" { crate::gemini::DEFAULT_COMMIT_MODEL } else { crate::gemini::DEFAULT_MODEL };
                let price = (k.key == "gemini_model" || k.key == "gemini_commit_model" || k.key == "gemini_completion_model")
                    .then(|| hovered_gemini.clone().or_else(|| current.as_ref().map(|c| c.trim_matches('"').to_string())).filter(|m| !m.is_empty()).unwrap_or_else(|| default_model.to_string()))
                    .and_then(|m| crate::gemini::price_info(&m));
                let (line2, color2) = match price {
                    Some(p) => (p, theme::ACCENT_TEXT),
                    None => (if k.doc.is_empty() { t("Pas de description").to_string() } else { crate::i18n::t_doc(&k.doc) }, theme::MUTED),
                };
                let mut job = egui::text::LayoutJob::simple_singleline(line2, FontId::proportional(12.0), color2);
                job.wrap = egui::text::TextWrapping { max_width: bar.width() - 50.0, max_rows: 1, break_anywhere: false, overflow_character: Some('…') };
                let g = pt.layout_job(job);
                let doc_rect = Rect::from_min_size(pos2(bar.min.x + 34.0, y2 - g.size().y / 2.0), g.size());
                pt.galley(doc_rect.min, g, color2);
                ui.interact(doc_rect, ui.scope_id().with("settings-doc"), Sense::hover()).on_hover_text(crate::i18n::t_doc(&k.doc));
            }
            None => {
                let g = pt.layout_no_wrap(t("Réglages").to_string(), widgets::medium(12.5), theme::TEXT);
                pt.galley(pos2(bar.min.x + 34.0, y1 - g.size().y / 2.0), g, theme::TEXT);
                let hint = tr!("Placez le curseur sur une clé pour son aide et ses valeurs · {} clés connues · appliqué dès que le JSON est valide", help::keys().len());
                let g = pt.layout_no_wrap(hint, FontId::proportional(12.0), theme::FAINT);
                pt.galley(pos2(bar.min.x + 34.0, y2 - g.size().y / 2.0), g, theme::FAINT);
            }
        }
        // Couleurs du code : la palette survolée s'applique tout de suite (aperçu), sinon celle du
        // fichier ; un exemple de code la montre tant que le curseur est sur la clé.
        // Look des onglets : la valeur survolée s'applique tout de suite (les onglets sont
        // dessinés avant cette barre : une image de plus).
        let hovered_tab_style = hovered_tab_style.or_else(|| self.form.hover_tab_style.clone());
        let hovered_scrollbar_style = hovered_scrollbar_style.or_else(|| self.form.hover_scrollbar_style.clone());
        let hovered_palette = hovered_palette.or_else(|| self.form.hover_palette.clone());
        if self.tab_style_preview != hovered_tab_style {
            self.tab_style_preview = hovered_tab_style;
            ctx.request_repaint();
        }
        // De même pour la barre de défilement de l'éditeur (settings.json lui-même).
        if self.scrollbar_style_preview != hovered_scrollbar_style {
            self.scrollbar_style_preview = hovered_scrollbar_style;
            ctx.request_repaint();
        }
        let want = hovered_palette.clone().unwrap_or_else(|| self.settings.syntax_theme.clone());
        if theme::palette().name != want {
            theme::set_palette(&want);
            ctx.request_repaint();
        }
        if key.is_some_and(|k| k.key == "syntax_theme") {
            palette_sample(ctx, pos2(bar.max.x - 16.0, bar.max.y + 10.0), hovered_palette.is_some());
        }
        if let Some((range, text)) = edit
            && let Some(Tab::Editor(tab)) = self.tabs.get_mut(self.active)
        {
            tab.doc.seal_history();
            tab.doc.apply(vec![(range, text)], Kind::Other);
            tab.doc.seal_history();
        }
        if let Some(pos) = cursor_to
            && let Some(Tab::Editor(tab)) = self.tabs.get_mut(self.active)
        {
            let pos = pos.min(tab.doc.rope.len_chars());
            tab.doc.set_cursor(pos, false);
            tab.doc.reveal_cursors();
            tab.view.reveal();
            tab.view.focus();
        }
    }

    /// Ce que demande le client HTTP (barre ou panneau de réponse).
    /// Lance des tests sur un fil à part ; le fichier est d'abord enregistré (le lanceur lit le
    /// disque).
    fn run_tests(&mut self, ctx: &egui::Context, file: PathBuf, scope: crate::testrun::Scope) {
        let dirty = self.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.is_dirty() && e.doc.path.as_deref() == Some(file.as_path())));
        if dirty {
            self.save_all(ctx);
        }
        let command = self.settings.test_command(&self.root);
        let req = crate::testrun::Request { root: self.root.clone(), file, scope, command };
        self.tests.start(ctx, req);
    }

    /// Maj-F9 : déboguer le test sous le curseur, le fichier, le script de package.json ; ou
    /// (`listen`) écouter les connexions Xdebug. Tout le reste (devinettes, adaptateur) se fait
    /// sur le fil de la session.
    fn debug_current(&mut self, ctx: &egui::Context, listen: bool) {
        let (file, line, text) = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) => (t.doc.path.clone(), t.doc.line_of(t.doc.primary().head), t.doc.rope.to_string()),
            _ => (None, 0, String::new()),
        };
        // Pas de fichier débogable sous la main : le dernier débogage.
        let usable = file.as_deref().is_some_and(|f| crate::debug::debuggable(f) || f.file_name().is_some_and(|n| n == "package.json"));
        if !listen
            && !usable
            && let Some(last) = self.debugger.session.as_ref().map(|s| s.request.clone())
        {
            self.debugger.start(ctx, last, self.breakpoints.clone());
            return;
        }
        if !listen {
            let active = self.active;
            self.save_tab(ctx, active);
        }
        let req = crate::debug::launch::Request { root: self.root.clone(), file, line, text, listen };
        self.debugger.start(ctx, req, self.breakpoints.clone());
    }

    /// La validation du débogage : pour le langage donné, sinon celui du fichier courant, sinon PHP.
    fn open_debug_check(&mut self, ctx: &egui::Context, lang: Option<crate::debug::launch::Lang>) {
        let current = self.editor().and_then(|t| t.doc.path.as_deref().and_then(crate::debug::launch::lang_of));
        let lang = lang.or(current).unwrap_or(crate::debug::launch::Lang::Php);
        let listening = self.debugger.listening();
        let root = self.root.clone();
        self.debug_check.show(ctx, &root, lang, listening);
    }

    fn debug_restart(&mut self, ctx: &egui::Context) {
        let Some(req) = self.debugger.session.as_ref().map(|s| s.request.clone()) else {
            self.debug_current(ctx, false);
            return;
        };
        self.save_all(ctx);
        self.debugger.start(ctx, req, self.breakpoints.clone());
    }

    /// L'expression à évaluer : la sélection (si `at` est dedans, ou sans `at`), sinon le nom
    /// sous `at` (ou sous le curseur) avec ce qui le précède (`$this->total`, `obj.items`).
    /// Rend le fichier, l'étendue (caractères) et le texte.
    fn debug_expr_at(&self, at: Option<usize>) -> Option<(PathBuf, std::ops::Range<usize>, String)> {
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else { return None };
        let path = t.doc.path.clone()?;
        let sel = t.doc.primary();
        if !sel.is_empty() && sel.end() - sel.start() <= 4000 && at.is_none_or(|p| (sel.start()..=sel.end()).contains(&p)) {
            let text = t.doc.rope.slice(sel.range()).to_string();
            if !text.trim().is_empty() {
                return Some((path, sel.range(), text.trim().to_string()));
            }
        }
        let pos = at.unwrap_or(sel.head);
        let line = t.doc.line_of(pos);
        let start = t.doc.line_start(line);
        let text = t.doc.line_text(line);
        if text.len() > 4000 {
            return None;
        }
        // Le curseur (pas la souris) au début d'une variable PHP, sur son « $ » : la variable.
        let col = pos - start;
        let col = if at.is_none() && text.chars().nth(col) == Some('$') { col + 1 } else { col };
        let (a, b) = crate::debug::hover_expr(&text, col)?;
        let expr: String = text.chars().skip(a).take(b - a).collect();
        Some((path, start + a..start + b, expr))
    }

    /// Alt-F9, Alt-F8, « Ajouter à la surveillance » : au curseur, ou à `at` (clic droit).
    fn debug_cmd(&mut self, ctx: &egui::Context, cmd: Cmd, at: Option<usize>) {
        let _ = ctx;
        match cmd {
            Cmd::DebugRunToCursor => {
                let target = match self.tabs.get(self.active) {
                    Some(Tab::Editor(t)) => t.doc.path.clone().map(|p| (p, t.doc.line_of(at.unwrap_or(t.doc.primary().head)))),
                    _ => None,
                };
                match target {
                    Some((path, line)) if crate::debug::debuggable(&path) && self.debugger.active() => self.debugger.run_to_cursor(&path, line),
                    _ => self.message = Some((t("Exécuter jusqu'au curseur : pendant un débogage, dans un fichier débogable.").into(), false)),
                }
            }
            Cmd::DebugEvaluate => {
                let expr = self.debug_expr_at(at).map(|e| e.2).unwrap_or_default();
                self.debugger.open_eval(&expr);
            }
            _ => match self.debug_expr_at(at) {
                Some((_, _, expr)) => self.debugger.add_watch(&expr),
                None => self.message = Some((t("Aucune expression sous le curseur : sélectionnez-la.").into(), false)),
            },
        }
    }

    fn debug_action(&mut self, ctx: &egui::Context, a: crate::debug::view::Action) {
        use crate::debug::view::Action as A;
        match a {
            A::Open(path, line) => self.open(ctx, &path, Some((line, 0))),
            A::Restart => self.debug_restart(ctx),
            A::Close => self.debugger.panel = false,
            A::Check(lang) => self.open_debug_check(ctx, lang),
        }
    }

    /// Pose ou retire un point d'arrêt ; la session en cours l'apprend aussitôt.
    fn toggle_breakpoint(&mut self, path: &Path, line: usize) {
        if !crate::debug::debuggable(path) {
            self.message = Some((t("Points d'arrêt : Python, JavaScript, TypeScript, PHP et Rust seulement.").into(), false));
            return;
        }
        let text = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) if t.doc.path.as_deref() == Some(path) && line < t.doc.len_lines() => t.doc.line_text(line).into_owned(),
            _ => String::new(),
        };
        crate::debug::toggle(&mut self.breakpoints, path, line, &text);
        self.breakpoints_changed(path);
    }

    /// Condition, message, activation d'un point d'arrêt (None : le retirer).
    fn edit_breakpoint(&mut self, path: &Path, line: usize, change: Option<(String, String, bool)>) {
        self.breakpoints.retain(|b| !(b.path == path && b.line == line));
        if let Some((condition, log, disabled)) = change {
            let text = match self.tabs.get(self.active) {
                Some(Tab::Editor(t)) if t.doc.path.as_deref() == Some(path) && line < t.doc.len_lines() => t.doc.line_text(line).trim().to_string(),
                _ => String::new(),
            };
            self.breakpoints.push(crate::debug::Breakpoint { path: path.to_path_buf(), line, text, condition: condition.trim().to_string(), log: log.trim().to_string(), disabled });
        }
        self.breakpoints_changed(path);
    }

    fn breakpoints_changed(&mut self, path: &Path) {
        let list: Vec<crate::debug::Breakpoint> = self.breakpoints.iter().filter(|b| b.path == path).cloned().collect();
        self.debugger.send(crate::debug::session::Order::Breakpoints(path.to_path_buf(), list));
        self.save_session();
    }

    fn tests_action(&mut self, ctx: &egui::Context, action: crate::testrun::Action) {
        use crate::testrun::Action as A;
        match action {
            A::Open(p, line) => self.open(ctx, &p, Some((line, 0))),
            A::Rerun => self.run(ctx, Cmd::RerunTests),
            A::RerunFailed => self.run(ctx, Cmd::RerunFailedTests),
            A::Stop => self.tests.stop(),
            A::Close => self.tests.panel = false,
        }
    }

    fn http_action(&mut self, ctx: &egui::Context, action: Option<crate::httpview::Action>) {
        use crate::httpview::Action;
        match action {
            Some(Action::Scratch(text, lang)) => {
                let at = (self.active + 1).min(self.tabs.len());
                self.insert_tab(at, Tab::Editor(Box::new(EditorTab::new(Document::new(&text, lang)))));
                self.active = at;
            }
            Some(Action::Open(p)) => self.open(ctx, &p, None),
            Some(Action::Message(m, error)) => self.message = Some((m, error)),
            None => {}
        }
    }

    /// Au-dessus d'un fichier compose ou d'un Dockerfile : l'état des services et les actions.
    fn docker_bar(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        use crate::docker::{self, Kind};
        let Some(Tab::Editor(tab)) = self.tabs.get(self.active) else { return };
        let Some(path) = tab.doc.path.clone() else { return };
        let Some(kind) = docker::kind_of(&path) else {
            self.docker = None;
            return;
        };
        let declared = if kind == Kind::Compose { docker::declared(&tab.doc.rope.to_string()) } else { Vec::new() };
        if kind == Kind::Compose {
            if self.docker.as_ref().is_none_or(|w| w.file != path) {
                self.docker = Some(docker::Watch::new(&path));
            }
            if let Some(w) = &mut self.docker {
                w.poll(ctx);
            }
        }
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
        let pt = ui.painter().clone();
        pt.rect_filled(bar, 0.0, theme::FIELD);
        pt.hline(bar.x_range(), bar.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        let cy = bar.center().y;
        icons::paint_color(&pt, Icon::IjDocker, Rect::from_center_size(pos2(bar.min.x + 18.0, cy), vec2(16.0, 16.0)));
        let title = if kind == Kind::Compose { "Docker Compose" } else { "Dockerfile" };
        let g = pt.layout_no_wrap(title.into(), widgets::medium(12.5), theme::TEXT);
        let mut x = bar.min.x + 34.0;
        pt.galley(pos2(x, cy - g.size().y / 2.0), g.clone(), theme::TEXT);
        x += g.size().x + 14.0;
        let busy = self.git_job.as_ref().is_some_and(|j| j.kind == crate::git::JobKind::Docker);
        let mut job: Option<(Vec<String>, String)> = None;
        let mut terminal: Option<(String, String)> = None;

        // Boutons, de droite à gauche.
        let mut rx = bar.max.x - 10.0;
        let mut button = |label: &str, tip: &str, primary: bool, id: &str| -> bool {
            let g = pt.layout_no_wrap(label.to_string(), widgets::semibold(12.0), theme::TEXT);
            let r = Rect::from_min_max(pos2(rx - g.size().x - 20.0, cy - 13.0), pos2(rx, cy + 13.0));
            let resp = ui.interact(r, ui.scope_id().with(("docker", id)), if busy { Sense::hover() } else { Sense::click() }).on_hover_text(tip);
            let h = widgets::ease(ctx, resp.id, resp.hovered() && !busy);
            let (fill, border, text) = if primary { (theme::mix(theme::SUCCESS.gamma_multiply(0.22), theme::SUCCESS.gamma_multiply(0.35), h), theme::SUCCESS.gamma_multiply(0.7), theme::TEXT) } else { (theme::mix(theme::RAISE, theme::RAISE_2, h), theme::BORDER_STRONG, theme::TEXT) };
            pt.rect(r, 6.0, fill, Stroke::new(1.0, border), egui::StrokeKind::Inside);
            pt.galley(pos2(r.min.x + 10.0, cy - g.size().y / 2.0), g, if busy { theme::FAINT } else { text });
            rx = r.min.x - 6.0;
            !busy && resp.clicked()
        };
        let file = path.clone();
        match kind {
            Kind::Compose => {
                if button(t("Journaux"), t("docker compose logs -f, dans un terminal"), false, "logs") {
                    terminal = Some((t("Journaux").to_string(), docker::compose_line(&file, "logs -f --tail 200")));
                }
                if button(t("Supprimer"), t("docker compose down : arrête et supprime les conteneurs"), false, "down") {
                    job = Some((vec!["down".into()], t("Suppression des conteneurs…").into()));
                }
                if button(t("Arrêter"), "docker compose stop", false, "stop") {
                    job = Some((vec!["stop".into()], t("Arrêt des services…").into()));
                }
                if button(t("Redémarrer"), "docker compose restart", false, "restart") {
                    job = Some((vec!["restart".into()], t("Redémarrage des services…").into()));
                }
                if button(t("Démarrer"), "docker compose up -d", true, "up") {
                    job = Some((vec!["up".into(), "-d".into()], t("Démarrage des services…").into()));
                }
            }
            Kind::Dockerfile => {
                let image = docker::image_name(&file);
                let dir = file.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|| ".".into());
                if button(t("Lancer"), &format!("docker run --rm -it {image}"), false, "run") {
                    terminal = Some((image.clone(), format!("docker run --rm -it {image}")));
                }
                if button(t("Construire"), &format!("docker build -t {image}"), true, "build") {
                    terminal = Some((tr!("Construction de {}", image), format!("docker build -t {image} -f {} {}", docker::shell_quote(&file.to_string_lossy()), docker::shell_quote(&dir))));
                }
            }
        }
        if busy {
            let a = ctx.input(|i| i.time) as f32 * 5.0;
            let c = pos2(rx - 10.0, cy);
            pt.add(egui::Shape::line((0..12).map(|k| { let t = a + k as f32 * 0.4; c + vec2(t.cos(), t.sin()) * 6.0 }).collect(), Stroke::new(1.5, theme::ACCENT_TEXT)));
            ctx.request_repaint();
            rx -= 24.0;
        }

        // Services : un point d'état, le nom, les ports ; clic : ses actions.
        if kind == Kind::Compose {
            let (services, error, loaded) = self.docker.as_ref().map(|w| (w.services.clone(), w.error.clone(), w.loaded)).unwrap_or_default();
            if let Some(e) = &error {
                let mut job_ = egui::text::LayoutJob::simple_singleline(e.clone(), FontId::proportional(12.0), theme::WARNING);
                job_.wrap = egui::text::TextWrapping { max_width: (rx - x - 10.0).max(20.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                let g = pt.layout_job(job_);
                pt.galley(pos2(x, cy - g.size().y / 2.0), g, theme::WARNING);
            } else {
                for (name, line) in &declared {
                    let s = services.iter().find(|s| &s.name == name);
                    let (dot, state) = match s.map(|s| (s.state.as_str(), s.health.as_str())) {
                        Some(("running", "unhealthy")) => (theme::WARNING, t("en marche, en mauvaise santé").to_string()),
                        Some(("running", "starting")) => (theme::WARNING, t("démarrage…").to_string()),
                        Some(("running", _)) => (theme::SUCCESS, t("en marche").to_string()),
                        Some(("restarting", _)) => (theme::WARNING, t("redémarre en boucle").to_string()),
                        Some(("paused", _)) => (theme::ACCENT_TEXT, t("en pause").to_string()),
                        Some(("exited" | "dead", _)) => (theme::DANGER.gamma_multiply(0.8), t("arrêté").to_string()),
                        Some((other, _)) => (theme::MUTED, other.to_string()),
                        None if loaded => (theme::FAINT, t("pas de conteneur").to_string()),
                        None => (theme::FAINT, "…".to_string()),
                    };
                    let ports = s.map(|s| s.ports.join(" ")).unwrap_or_default();
                    let label = if ports.is_empty() { name.clone() } else { format!("{name}  {ports}") };
                    let g = pt.layout_no_wrap(label, FontId::proportional(12.5), theme::TEXT);
                    let r = Rect::from_min_size(pos2(x, cy - 12.0), vec2(g.size().x + 30.0, 24.0));
                    if r.max.x > rx - 8.0 {
                        break;
                    }
                    let id = ui.scope_id().with(("docker-svc", name.as_str()));
                    let resp = ui.interact(r, id, Sense::click());
                    let h = widgets::ease(ctx, resp.id, resp.hovered());
                    pt.rect(r, 12.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, dot.gamma_multiply(0.45)), egui::StrokeKind::Inside);
                    if s.is_some() {
                        pt.circle_filled(pos2(r.min.x + 13.0, cy), 4.0, dot);
                    } else {
                        pt.circle_stroke(pos2(r.min.x + 13.0, cy), 3.5, Stroke::new(1.2, dot));
                    }
                    pt.galley(pos2(r.min.x + 23.0, cy - g.size().y / 2.0), g, theme::TEXT);
                    let tip = format!("{name} — {state}{}", s.filter(|s| !s.status.is_empty()).map(|s| format!("\n{}", s.status)).unwrap_or_default());
                    let resp = resp.on_hover_text(tip);
                    let running = s.is_some_and(|s| s.state == "running");
                    let line = *line;
                    let mut goto = false;
                    egui::Popup::menu(&resp).frame(widgets::menu_frame()).show(|ui| {
                        widgets::width(ui, 240.0);
                        let item = |ui: &mut Ui, label: &str, icon: Icon| -> bool {
                            let c = widgets::Item::new(label).icon(Some(icon)).show(ui).clicked();
                            if c {
                                ui.close();
                            }
                            c
                        };
                        if running {
                            if item(ui, t("Arrêter"), Icon::Stop) {
                                job = Some((vec!["stop".into(), name.clone()], tr!("Arrêt de {}…", name)));
                            }
                            if item(ui, t("Redémarrer"), Icon::RotateCw) {
                                job = Some((vec!["restart".into(), name.clone()], tr!("Redémarrage de {}…", name)));
                            }
                            if item(ui, t("Ouvrir un shell"), Icon::Terminal) {
                                terminal = Some((name.clone(), docker::compose_line(&file, &format!("exec {} sh -c 'command -v bash >/dev/null && exec bash || exec sh'", docker::shell_quote(name)))));
                            }
                        } else if item(ui, t("Démarrer"), Icon::Play) {
                            job = Some((vec!["up".into(), "-d".into(), name.clone()], tr!("Démarrage de {}…", name)));
                        }
                        if item(ui, t("Journaux"), Icon::FileText) {
                            terminal = Some((tr!("Journaux de {}", name), docker::compose_line(&file, &format!("logs -f --tail 200 {}", docker::shell_quote(name)))));
                        }
                        if item(ui, t("Aller au service"), Icon::Goto) {
                            goto = true;
                        }
                    });
                    if goto && let Some(Tab::Editor(tab)) = self.tabs.get_mut(self.active) {
                        let p = tab.doc.pos(line, 2);
                        tab.doc.set_cursor(p, false);
                        tab.doc.reveal_cursors();
                        tab.view.reveal();
                    }
                    x = r.max.x + 6.0;
                }
            }
        }
        if let Some((args, label)) = job {
            self.start_git(docker::run(ctx, &path, args, label));
            if let Some(w) = &mut self.docker {
                w.soon();
            }
        }
        if let Some((name, cmd)) = terminal {
            self.new_terminal(ctx, Some(&cmd));
            if let Some(term) = self.terminals.last_mut() {
                term.rename(&name);
            }
        }
    }

    /// Le panneau des terminaux : onglets, boutons, le terminal affiché.
    fn terminal_ui(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        // Toute la hauteur du panneau est occupée (sinon il se replie sur son contenu).
        let full = ui.max_rect();
        ui.allocate_rect(full, Sense::hover());
        let bar = Rect::from_min_size(full.min, vec2(full.width(), 32.0));
        let pt = ui.painter().clone();
        pt.hline(full.x_range(), bar.max.y - 0.5, Stroke::new(1.0, theme::BORDER));
        let cy = bar.center().y;
        let mut x = bar.min.x + 8.0;
        let mut close: Option<usize> = None;
        let mut select: Option<usize> = None;
        for (i, term) in self.terminals.iter().enumerate() {
            let title = term.title();
            let g = pt.layout_no_wrap(title.clone(), if i == self.term_active { widgets::medium(12.5) } else { FontId::proportional(12.5) }, theme::TEXT);
            let w = (g.size().x + 54.0).min(260.0);
            let r = Rect::from_min_size(pos2(x, bar.min.y + 4.0), vec2(w, 24.0));
            let resp = ui.interact(r, ui.scope_id().with(("term-tab", term.id)), Sense::click());
            let h = widgets::ease(ctx, resp.id, resp.hovered());
            let active = i == self.term_active;
            if active {
                pt.rect_filled(r, 6.0, theme::RAISE_2);
            } else if h > 0.0 {
                pt.rect_filled(r, 6.0, theme::RAISE.gamma_multiply(h));
            }
            let icon = if title.starts_with("Claude") { Icon::Sparkle } else { Icon::Terminal };
            icons::paint(&pt, icon, Rect::from_center_size(pos2(r.min.x + 14.0, cy), vec2(14.0, 14.0)), if active { theme::ACCENT_TEXT } else { theme::MUTED });
            let color = if term.exited() { theme::FAINT } else if active { theme::TEXT } else { theme::MUTED };
            let mut job = egui::text::LayoutJob::simple_singleline(title, if active { widgets::medium(12.5) } else { FontId::proportional(12.5) }, color);
            job.wrap = egui::text::TextWrapping { max_width: w - 50.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            let g = pt.layout_job(job);
            pt.galley(pos2(r.min.x + 26.0, cy - g.size().y / 2.0), g, color);
            let xr = Rect::from_center_size(pos2(r.max.x - 12.0, cy), vec2(16.0, 16.0));
            let xresp = ui.interact(xr, ui.scope_id().with(("term-close", term.id)), Sense::click());
            if xresp.hovered() {
                pt.rect_filled(xr, 4.0, theme::RAISE_2);
            }
            if active || h > 0.0 || xresp.hovered() {
                icons::paint(&pt, Icon::Cross, xr.shrink(3.0), theme::MUTED);
            }
            if xresp.clicked() {
                close = Some(i);
            } else if resp.clicked() {
                select = Some(i);
            } else if resp.middle_clicked() {
                close = Some(i);
            }
            x = r.max.x + 4.0;
        }
        // Boutons : nouveau shell, Claude Code ; à droite, masquer.
        let mut button = |x: f32, icon: Icon, tip: &str, id: &str| -> bool {
            let r = Rect::from_center_size(pos2(x, cy), vec2(24.0, 24.0));
            let resp = widgets::icon_button(ui, r, ui.scope_id().with(id), icon, 14.0, false).on_hover_text(tip);
            resp.clicked()
        };
        let new_shell = button(x + 14.0, Icon::Plus, t("Nouveau terminal"), "term-new");
        let claude = button(x + 42.0, Icon::Sparkle, t("Claude Code dans le projet"), "term-claude");
        let hide_tip = commands::with_keys(t("Masquer"), Cmd::Terminal);
        let hide = button(bar.max.x - 18.0, Icon::ChevronDown, &hide_tip, "term-hide");
        if let Some(i) = select {
            self.term_active = i;
            self.term_focus_request = true;
        }
        if let Some(i) = close {
            self.terminals.remove(i);
            self.term_active = self.term_active.min(self.terminals.len().saturating_sub(1));
            if self.terminals.is_empty() {
                self.show_terminal = false;
                self.term_focused = false;
                return;
            }
        }
        if new_shell {
            self.new_terminal(ctx, None);
        }
        if claude {
            self.new_terminal(ctx, Some("claude"));
        }
        if hide {
            self.show_terminal = false;
            self.term_focused = false;
            return;
        }
        let body = Rect::from_min_max(pos2(full.min.x, bar.max.y), full.max);
        let size = theme::code_size(self.settings.terminal_font_size.filter(|s| s.is_finite()).map_or(self.settings.code_font_size, |s| s.clamp(6.0, 40.0)));
        let font = FontId::monospace(size);
        let focus_now = std::mem::take(&mut self.term_focus_request);
        if let Some(term) = self.terminals.get_mut(self.term_active) {
            self.term_focused = term.show(ui, body, &font, focus_now);
        }
    }

    /// Serveurs de langage : documents à jour, complétion demandée, réponses reçues.
    /// Les requêtes SQL du fichier actif, vérifiées 350 ms après la dernière frappe (et dès
    /// qu'un nouveau schéma arrive).
    fn poll_sql(&mut self, ctx: &egui::Context) {
        // Une vérification à la fois, sur un autre fil (la recherche des chaînes SQL parcourt
        // tout l'arbre : des dizaines de ms sur un gros fichier).
        if let Some((path, version, generation, slot)) = &self.sql_job {
            let Some(diags) = slot.lock().unwrap().take() else { return };
            let (path, done) = (path.clone(), (*version, *generation));
            self.sql_job = None;
            self.sql_checked.insert(path.clone(), done);
            // Par put_diags : les commentaires @noinspection s'appliquent aussi au SQL.
            self.put_diags(path, crate::sqlcheck::SOURCE, diags);
        }
        let generation = self.sql_db.as_ref().map_or(0, |d| d.generation());
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else { return };
        let Some(path) = t.doc.path.clone() else { return };
        // Mode simplifié (fichier de données : une police en PHP de 1,5 Mo sur 17 lignes) : ni
        // analyse ni SQL ; la recherche des chaînes y parcourait tout l'arbre (150 à 230 ms).
        if !matches!(t.doc.language, Language::Php | Language::JavaScript | Language::TypeScript | Language::Python | Language::Sql) || t.doc.simplified.is_some() {
            return;
        }
        let version = t.doc.version();
        if self.sql_checked.get(&path) == Some(&(version, generation)) {
            return;
        }
        let first = !self.sql_checked.contains_key(&path);
        let due = match &self.sql_pending {
            Some((p, v, since)) if *p == path && *v == version => since.elapsed() >= Duration::from_millis(350),
            _ => {
                self.sql_pending = Some((path.clone(), version, Instant::now()));
                first
            }
        };
        if !due {
            ctx.request_repaint_after(Duration::from_millis(360));
            return;
        }
        let slot = crate::sqlcheck::SqlDb::check_in_background(self.sql_db.as_ref(), ctx, t.doc.snapshot());
        self.sql_pending = None;
        self.sql_job = Some((path, version, generation, slot));
    }

    /// Les blocs du gabarit actif (fichiers déclarés dans `.tenet/inspections.json`), vérifiés
    /// à chaque version : un parcours linéaire du texte, sans arbre.
    fn poll_templates(&mut self) {
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else { return };
        let Some(path) = t.doc.path.clone() else { return };
        let version = t.doc.version();
        if self.tpl_checked.get(&path) == Some(&version) {
            return;
        }
        if !crate::pagetpl::known(self.repaint_ctx.as_ref(), &self.root, &path) {
            return;
        }
        self.tpl_checked.insert(path.clone(), version);
        let Some(syntax) = crate::pagetpl::syntax_for(&self.root, &path) else {
            // Plus déclaré comme gabarit : ses constats partent.
            self.put_diags(path, crate::pagetpl::SOURCE, Vec::new());
            return;
        };
        let text = t.doc.rope.to_string();
        let diags = crate::pagetpl::diagnostics(&text, &syntax);
        self.put_diags(path, crate::pagetpl::SOURCE, diags);
    }

    /// Les entrées « serveur » du menu de l'explorateur, si un déploiement du projet couvre
    /// ce chemin.
    fn deploy_menu(&self, ui: &mut Ui, path: &Path, is_dir: bool) -> Option<DeployOp> {
        let names: Vec<&str> = self.deploys.of_project(&self.root).into_iter().filter(|d| d.covers(path)).map(|d| d.name.as_str()).collect();
        if names.is_empty() {
            return None;
        }
        widgets::sep(ui);
        let one = names.len() == 1;
        let (up, down, cmp) = if one {
            (tr!("Envoyer sur {}", names[0]), tr!("Récupérer depuis {}", names[0]), tr!("Comparer avec {}", names[0]))
        } else {
            (t("Envoyer vers…").to_string(), t("Récupérer depuis…").to_string(), t("Comparer avec…").to_string())
        };
        let mut out = None;
        if widgets::Item::new(&up).icon(Some(Icon::Push)).show(ui).clicked() {
            out = Some(DeployOp::Upload);
        }
        if widgets::Item::new(&down).icon(Some(Icon::Pull)).show(ui).clicked() {
            out = Some(DeployOp::Download);
        }
        if !is_dir && widgets::Item::new(&cmp).icon(Some(Icon::Compare)).show(ui).clicked() {
            out = Some(DeployOp::Compare);
        }
        if out.is_some() {
            ui.close();
        }
        out
    }

    /// Les fichiers modifiés ou nouveaux selon git (pas les supprimés), dans le projet.
    fn uncommitted_files(&self) -> Vec<PathBuf> {
        let status = self.git_status.lock().unwrap();
        let Some(g) = status.as_ref() else { return Vec::new() };
        g.files.iter().filter(|(code, _)| !code.contains('D')).map(|(_, rel)| g.top.join(rel)).filter(|p| p.starts_with(&self.root) && p.is_file()).collect()
    }

    /// Ce que Ctrl-↑ envoie quand le panneau de gauche a la main : la sélection de
    /// l'explorateur, ou les fichiers cochés de la vue des modifications (pas les supprimés).
    /// `None` : c'est le fichier ouvert qui part.
    fn side_upload_files(&self) -> Option<Vec<PathBuf>> {
        if !self.show_tree || !self.side_active {
            return None;
        }
        match self.side_view {
            SideView::Project if !self.tree_sel.is_empty() => Some(self.tree_sel.iter().filter(|p| p.exists()).cloned().collect()),
            SideView::Changes if !self.changes_sel.is_empty() => Some(self.changes_sel.iter().filter(|p| p.is_file()).cloned().collect()),
            SideView::Changes => {
                let status = self.git_status.lock().unwrap();
                let g = status.as_ref()?;
                Some(g.files.iter().filter(|(code, rel)| !code.contains('D') && self.commit_checked(code, rel)).map(|(_, rel)| g.top.join(rel)).filter(|p| p.starts_with(&self.root) && p.is_file()).collect())
            }
            _ => None,
        }
    }

    /// Un transfert : avec le déploiement du projet qui couvre ces chemins, ou au choix s'il
    /// y en a plusieurs.
    fn deploy(&mut self, ctx: &egui::Context, op: DeployOp, paths: Vec<PathBuf>) {
        self.deploy_or_ask(ctx, op, paths, false);
    }

    /// Comme `deploy`, mais avec `ask` la liste s'ouvre même pour un seul déploiement :
    /// Entrée valide (Ctrl-↑, pour ne rien envoyer par mégarde).
    fn deploy_or_ask(&mut self, ctx: &egui::Context, op: DeployOp, paths: Vec<PathBuf>, ask: bool) {
        let mine = self.deploys.of_project(&self.root);
        if mine.is_empty() {
            self.message = Some((t("Aucun déploiement pour ce projet : choisissez-en un ou créez-le").to_string(), true));
            self.deploy_win.open(&self.root);
            return;
        }
        let ids: Vec<String> = mine.iter().filter(|d| paths.iter().any(|p| d.covers(p))).map(|d| d.id.clone()).collect();
        match ids.len() {
            0 => self.message = Some((t("Hors des correspondances des déploiements du projet").to_string(), true)),
            1 if !ask => {
                let d = self.deploys.deployments.iter().find(|d| d.id == ids[0]).cloned().expect("déploiement");
                self.deploy_with(ctx, op, paths, &d);
            }
            _ => self.overlay = Overlay::DeployPick { op, paths, ids, selected: 0 },
        }
    }

    fn deploy_with(&mut self, ctx: &egui::Context, op: DeployOp, paths: Vec<PathBuf>, d: &crate::deploy::Deployment) {
        // Ce qui part est ce qui est enregistré : les onglets modifiés le sont d'abord.
        if op == DeployOp::Upload {
            let dirty: Vec<usize> = self.tabs.iter().enumerate().filter_map(|(i, t)| match t {
                Tab::Editor(e) if e.doc.is_dirty() && e.doc.path.as_ref().is_some_and(|p| paths.iter().any(|q| p.starts_with(q))) => Some(i),
                _ => None,
            }).collect();
            for i in dirty {
                self.save_tab(ctx, i);
            }
        }
        if op == DeployOp::Download && self.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.is_dirty() && e.doc.path.as_ref().is_some_and(|p| paths.iter().any(|q| p.starts_with(q))))) {
            self.message = Some((t("Enregistrez ou annulez d'abord les modifications de ce fichier").to_string(), true));
            return;
        }
        let worker = self.deploy_worker.get_or_insert_with(|| crate::deploy::Worker::new(ctx));
        let (op, text) = match op {
            DeployOp::Upload => (crate::deploy::Op::Upload(paths), tr!("Envoi vers {}…", d.name)),
            DeployOp::Download => (crate::deploy::Op::Download(paths), tr!("Récupération depuis {}…", d.name)),
            DeployOp::Compare => (crate::deploy::Op::Fetch(paths[0].clone()), tr!("Lecture sur {}…", d.name)),
        };
        worker.start(d, op);
        self.message = Some((text, false));
    }

    /// Ce que demande la vue du serveur distant.
    fn remote_actions(&mut self, ctx: &egui::Context, acts: Vec<crate::remoteview::Action>) {
        for a in acts {
            match a {
                crate::remoteview::Action::Open(path) => {
                    // Déjà ouvert : relu depuis le disque (le cache vient d'être réécrit).
                    if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path())))
                        && let Tab::Editor(e) = &self.tabs[i]
                        && !e.doc.is_dirty()
                    {
                        drop_later(self.remove_tab(i));
                        if self.active >= self.tabs.len() {
                            self.active = self.tabs.len().saturating_sub(1);
                        }
                    }
                    self.open(ctx, &path, None);
                }
                crate::remoteview::Action::Diff { title, path, left_label, left, right_label, right } => {
                    let lang = Language::from_path(&path);
                    let tab = DiffTab::new(title, path, left_label, &left, right_label, &right, lang);
                    let at = (self.active + 1).min(self.tabs.len());
                    self.insert_tab(at, Tab::Diff(Box::new(tab)));
                    self.active = at;
                }
                crate::remoteview::Action::Message(m, err) => self.message = Some((m, err)),
                crate::remoteview::Action::Manage => self.deploy_win.open(&self.root),
                crate::remoteview::Action::Local => self.set_side_view(ctx, SideView::Project),
            }
        }
    }

    fn poll_deploy(&mut self, ctx: &egui::Context) {
        let Some(w) = self.deploy_worker.as_mut() else { return };
        for ev in w.poll() {
            match ev {
                crate::deploy::Event::Done { deploy, upload, files, errors, ms } => {
                    let n = files.len();
                    let mut text = if upload { tr!("{} fichier(s) envoyé(s) vers {} en {} ms", n, deploy, ms) } else { tr!("{} fichier(s) récupéré(s) depuis {} en {} ms", n, deploy, ms) };
                    if n == 1 {
                        let rel = files[0].strip_prefix(&self.root).unwrap_or(&files[0]).display().to_string();
                        text = if upload { tr!("{} envoyé vers {} ({} ms)", rel, deploy, ms) } else { tr!("{} récupéré depuis {} ({} ms)", rel, deploy, ms) };
                    }
                    let err = !errors.is_empty();
                    if err {
                        text.push_str(&tr!(" — {} erreur(s) : {}", errors.len(), errors[0]));
                    }
                    self.message = Some((text.clone(), err));
                    self.deploy_last = Some((text, err));
                    if !upload && n > 0 {
                        self.refresh_git(ctx);
                    }
                }
                crate::deploy::Event::Fetched { deploy, path, remote, text } => match text {
                    Ok(remote_text) => {
                        let current = self.tabs.iter().find_map(|t| match t {
                            Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()) => Some(e.doc.rope.to_string()),
                            _ => None,
                        });
                        let current = current.or_else(|| std::fs::read_to_string(&path).ok()).unwrap_or_default();
                        if current == remote_text {
                            self.message = Some((tr!("Identique sur {} ({})", deploy, remote), false));
                        } else {
                            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            let tab = DiffTab::new(format!("{name} ↔ {deploy}"), path.clone(), format!("{deploy} : {remote}"), &remote_text, t("version locale").to_string(), &current, Language::from_path(&path));
                            let at = (self.active + 1).min(self.tabs.len());
                            self.insert_tab(at, Tab::Diff(Box::new(tab)));
                            self.active = at;
                            self.message = None;
                        }
                    }
                    Err(e) => self.message = Some((e, true)),
                },
                crate::deploy::Event::Tested { id, result } => {
                    self.deploy_win.tests.insert(id, Some(result));
                }
                crate::deploy::Event::Listed { id, asked, result } => self.deploy_win.listed(&id, &asked, result),
                crate::deploy::Event::Progress { .. } => {}
            }
        }
    }

    /// Audit de sécurité : la fenêtre, puis ses constats dans les problèmes (ceux de l'audit
    /// précédent retirés), à chaque outil fini.
    fn secaudit_poll(&mut self, ctx: &egui::Context) {
        for a in self.secaudit.show(ctx) {
            match a {
                crate::secauditview::Action::Open(path, line, col) => self.open(ctx, &path, Some((line, col))),
                crate::secauditview::Action::Url(u) => {
                    let _ = crate::platform::open_url(&u);
                }
            }
        }
        let Some(found) = self.secaudit.take_publish() else { return };
        for (path, source) in std::mem::take(&mut self.secaudit_diags) {
            self.put_diags(path, source, Vec::new());
        }
        let mut by: std::collections::BTreeMap<(PathBuf, &'static str), Vec<Diagnostic>> = Default::default();
        for f in &found {
            if let Some(p) = &f.path {
                by.entry((p.clone(), f.tool)).or_default().push(f.diagnostic());
            }
        }
        for ((path, source), list) in by {
            self.secaudit_diags.push((path.clone(), source));
            self.put_diags(path, source, list);
        }
    }

    /// Résultats d'un analyseur pour un fichier : gardés bruts, affichés sans les inspections
    /// désactivées.
    fn put_diags(&mut self, path: PathBuf, source: &'static str, list: Vec<Diagnostic>) {
        // Un fichier d'un dossier de stubs (vendor…) n'est pas analysé : rien n'en est signalé.
        let list = if !list.is_empty() && crate::deps::in_stubs(&self.root, &path, &self.settings) { Vec::new() } else { list };
        if list.is_empty() {
            // Sans entrée nouvelle ni copie du chemin : un balayage du projet en apporte des
            // dizaines de milliers d'un coup, presque tous vides.
            if let Some(raw) = self.raw_diags.get_mut(&path) {
                raw.remove(source);
            }
            // Plus rien à filtrer : l'affichage se vide aussi. Rien à retirer : la liste reste
            // la même, sans écriture (la vérification SQL d'un fichier sans requête en rend une
            // vide à chaque frappe ; les diagnostics de l'onglet, 11 000 dans un fichier PHP de
            // 10 Mo, étaient refaits à chaque image : 6 ms).
            if self.tool_diags.get(&path).is_some_and(|m| m.contains_key(source))
                && let Some(m) = self.tool_diags.get_mut(&path)
            {
                m.remove(source);
            }
            return;
        }
        self.raw_diags.entry(path.clone()).or_default().insert(source, list);
        self.refilter(&path, Some(source));
    }

    /// Les fichiers supprimés (dans Tenet, par git, ailleurs) emportent leurs constats : seul
    /// Mago les retirait, ceux de Tenet, PHPStan ou d'un serveur de langage restaient listés.
    /// Seuls les fichiers qui ont des constats sont vérifiés.
    fn prune_vanished_diags(&mut self) {
        let paths: Vec<PathBuf> = self.tool_diags.keys().filter(|p| p.is_absolute()).cloned().collect();
        if self.vanished_job.is_some() || paths.is_empty() {
            return;
        }
        self.vanished_job = Some(crate::offdisk::read(self.repaint_ctx.as_ref(), move || paths.into_iter().filter(|p| !p.exists()).collect(), |gone: &Vec<PathBuf>| !gone.is_empty()));
    }

    /// Les constats des fichiers que `prune_vanished_diags` n'a plus trouvés.
    fn drop_vanished_diags(&mut self) {
        let gone = match self.vanished_job.as_ref().map(|rx| rx.try_recv()) {
            None | Some(Err(std::sync::mpsc::TryRecvError::Empty)) => return,
            Some(r) => r.unwrap_or_default(),
        };
        self.vanished_job = None;
        for p in &gone {
            self.tool_diags.remove(p);
            self.raw_diags.remove(p);
        }
    }

    /// Réapplique les commentaires `@noinspection` et le réglage aux résultats d'un fichier
    /// (d'un seul analyseur, ou de tous).
    fn refilter(&mut self, path: &Path, only: Option<&'static str>) {
        if !self.raw_diags.contains_key(path) {
            return;
        }
        // Les règles du projet pas encore lues : les résultats les attendent (`poll_scopes`).
        if !(self.load_diag_rules() && crate::pagetpl::known(self.repaint_ctx.as_ref(), &self.root, path)) {
            self.rules_waiting.insert(path.to_path_buf());
            return;
        }
        let Some(raw) = self.raw_diags.get(path) else { return };
        let sources: Vec<&'static str> = raw.keys().copied().filter(|s| only.is_none_or(|o| o == *s)).collect();
        let any = sources.iter().any(|s| raw.get(s).is_some_and(|l| !l.is_empty()));
        // Le texte : celui de l'onglet ouvert, sinon le disque (seulement s'il y a des résultats).
        let open = self.tabs.iter_mut().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path) => {
                let v = e.doc.version();
                if e.scopes.0 != v || e.scopes.1.is_none() {
                    let t = std::time::Instant::now();
                    e.scopes = (v, Some(Arc::new(crate::suppress::scopes_of_rope(path, &e.doc.rope, e.doc.language))));
                    if crate::prof::enabled() {
                        crate::prof::log(&format!("noinspection : {} en {:.2} ms", path.display(), t.elapsed().as_secs_f64() * 1000.0));
                    }
                }
                e.scopes.1.clone()
            }
            _ => None,
        });
        // Les commentaires du texte, une fois pour tous les analyseurs.
        let scopes: Arc<crate::suppress::Scopes> = match open {
            Some(sc) => sc,
            None if !any => Default::default(),
            None => {
                // Banc : TENET_BENCH_SYNC_SCOPES=1 les lit ici, comme avant, pour comparer.
                #[cfg(test)]
                if std::env::var_os("TENET_BENCH_SYNC_SCOPES").is_some() {
                    let sc = crate::inspect::disk_scopes_of(path).map(|s| s.1).unwrap_or_default();
                    self.filter_with_scopes(path, sources, &sc);
                    return;
                }
                // Lus sur un autre fil (ou seulement vérifiés, s'ils sont connus) ; les
                // résultats de ce fichier attendent (voir `poll_scopes`).
                let ctx = self.repaint_ctx.clone();
                self.scope_reader.request(ctx.as_ref(), path, self.disk_scopes.get(path).cloned());
                return;
            }
        };
        self.filter_with_scopes(path, sources, &scopes);
    }

    /// Les commentaires des fichiers lus sur l'autre fil : gardés, et leurs résultats filtrés.
    fn poll_scopes(&mut self) {
        if !self.rules_waiting.is_empty() && self.load_diag_rules() {
            for path in std::mem::take(&mut self.rules_waiting) {
                self.refilter(&path, None);
            }
        }
        self.drop_vanished_diags();
        for (path, read) in self.scope_reader.take() {
            match read {
                Some(sc) => {
                    let scopes = sc.1.clone();
                    self.disk_scopes.insert(path.clone(), sc);
                    if self.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()))) {
                        self.refilter(&path, None);
                    } else {
                        let sources: Vec<&'static str> = self.raw_diags.get(&path).map(|r| r.keys().copied().collect()).unwrap_or_default();
                        self.filter_with_scopes(&path, sources, &scopes);
                    }
                }
                // Disparu ou illisible entre-temps : sans commentaires.
                None => {
                    let sources: Vec<&'static str> = self.raw_diags.get(&path).map(|r| r.keys().copied().collect()).unwrap_or_default();
                    let open = self.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path())));
                    if open {
                        self.refilter(&path, None);
                    } else {
                        self.filter_with_scopes(&path, sources, &Default::default());
                    }
                }
            }
        }
    }

    /// Filtre les résultats bruts de `sources` pour `path` avec ces commentaires et les règles.
    fn filter_with_scopes(&mut self, path: &Path, sources: Vec<&'static str>, scopes: &crate::suppress::Scopes) {
        let rules = self.diag_rules();
        for source in sources {
            let list = self.raw_diags.get(path).and_then(|m| m.get(source)).cloned().unwrap_or_default();
            let kept = rules.classify(crate::suppress::filter_with(scopes, list, &self.settings.disabled_inspections));
            let entry = self.tool_diags.entry(path.to_path_buf()).or_default();
            if kept.is_empty() {
                entry.remove(source);
            } else {
                entry.insert(source, kept);
            }
        }
    }

    /// Un analyseur retiré du réglage `linters` : ses résultats partent tout de suite.
    fn drop_disabled_linters(&mut self) {
        let gone: Vec<&'static str> = crate::lint::TOOLS.iter().copied().filter(|t| !self.settings.linter(t)).collect();
        for m in self.tool_diags.values_mut().chain(self.raw_diags.values_mut()) {
            for t in &gone {
                // Le Mago résident partage la clé « mago » : il reste s'il tourne.
                if *t == crate::magod::SOURCE && crate::magod::RUNNING.load(std::sync::atomic::Ordering::Relaxed) {
                    continue;
                }
                m.remove(t);
            }
        }
        for t in &gone {
            self.tool_errors.remove(t);
            self.tool_ms.remove(t);
        }
    }

    /// Les règles d'affichage des diagnostics, refaites si besoin.
    fn diag_rules(&mut self) -> Arc<crate::diagfilter::Rules> {
        self.load_diag_rules();
        self.diag_rules.clone().unwrap_or_else(|| Arc::new(crate::diagfilter::Rules::light(&self.settings)))
    }

    /// Les règles du projet sont-elles lues ? Sinon elles arrivent d'un autre fil (elles lisent
    /// composer.json, composer.lock et `.tenet/inspections.json`).
    fn load_diag_rules(&mut self) -> bool {
        if self.diag_rules.is_none() {
            let read = match &self.rules_job {
                Some(rx) => rx.try_recv().ok(),
                None => {
                    let (settings, root) = (self.settings.clone(), self.root.clone());
                    let rx = crate::offdisk::read(self.repaint_ctx.as_ref(), move || crate::diagfilter::Rules::new(&settings, Some(&root)), |_| true);
                    let now = crate::offdisk::wait(&rx);
                    self.rules_job = Some(rx);
                    now
                }
            };
            if let Some(r) = read {
                self.rules_job = None;
                self.diag_rules = Some(Arc::new(r));
            }
        }
        self.diag_rules.is_some()
    }

    /// Les règles d'affichage et celles des gabarits seront relues.
    fn reset_diag_rules(&mut self) {
        self.diag_rules = None;
        self.rules_job = None;
        crate::pagetpl::forget();
    }

    /// Le niveau d'affichage des diagnostics (réglage `diagnostics_level`, ou celui du projet).
    fn diag_level(&self) -> crate::diagfilter::Level {
        self.diag_rules.as_ref().map_or_else(|| crate::diagfilter::Level::parse(&self.settings.diagnostics_level), |r| r.level())
    }

    fn refilter_all(&mut self) {
        let paths: Vec<PathBuf> = self.raw_diags.keys().cloned().collect();
        for p in paths {
            self.refilter(&p, None);
        }
    }

    /// Erreurs d'exécution : le journal suivi pour un projet PHP ; les nouvelles erreurs vont
    /// sur leurs lignes, et celles des lignes réécrites dans un onglet s'en vont.
    fn poll_runtime(&mut self, ctx: &egui::Context) {
        let php = self.frame_nr > 2 && (self.main_family() == Some(crate::lsp::Family::Php) || self.indexer.current().is_some_and(|i| i.has_php()) || self.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.language == Language::Php)));
        self.runtime.ensure(ctx, &self.root, self.settings.runtime_errors && php, &self.settings.runtime_log);
        let mut touched = self.runtime.poll();
        if let Some(src) = self.runtime.announce()
            && self.message.is_none()
        {
            self.message = Some((tr!("Erreurs d'exécution PHP : suivi de {}", src), false));
        }
        for tab in &self.tabs {
            let Tab::Editor(e) = tab else { continue };
            let Some(path) = &e.doc.path else { continue };
            let v = e.doc.version();
            if self.runtime_seen.get(path) == Some(&v) || !self.runtime.has(path) {
                continue;
            }
            self.runtime_seen.insert(path.clone(), v);
            let n = e.doc.len_lines();
            let text = |l: usize| (l < n).then(|| e.doc.line_text(l).trim_end_matches(['\n', '\r']).to_string());
            if self.runtime.follow_text(path, &text) && !touched.contains(path) {
                touched.push(path.clone());
            }
        }
        for p in touched {
            let list = self.runtime.diagnostics(&p);
            self.put_diags(p, crate::runtime::SOURCE, list);
        }
    }

    /// La techno principale du projet : d'après l'index (calculée une fois par version de
    /// l'index), sinon d'après la session (lancement précédent), en attendant l'index.
    fn main_family(&mut self) -> Option<crate::lsp::Family> {
        if let Some(i) = self.indexer.current() {
            let key = Arc::as_ptr(&i) as usize;
            if self.main_seen.0 != key {
                let main = i.main_family(&self.root);
                self.main_seen = (key, main);
                self.lsp.set_main(main);
                // Retenu tout de suite (pas seulement à la fermeture) : le prochain lancement le saura.
                let k = main.map(|f| f.key().to_string());
                if let Some(s) = self.state.sessions.get_mut(&self.root)
                    && s.main != k
                {
                    s.main = k;
                    self.state.save();
                }
            }
            return self.main_seen.1;
        }
        self.state.sessions.get(&self.root).and_then(|s| s.main.as_deref()).and_then(crate::lsp::Family::from_key)
    }

    /// Mago résident : lancé pour un projet PHP, ses constats couvrent tout le projet.
    fn poll_magod(&mut self, ctx: &egui::Context) {
        // Un onglet PHP suffit : inutile d'attendre la fin de l'index pour lancer Mago. Jamais
        // pendant la première image utile (lancer un programme prend 1 à 2 ms).
        // Avant l'index, la session dit si le projet a du PHP (lancement précédent).
        let main = self.main_family();
        // Seulement si PHP est la techno principale : un fichier PHP ouvert dans un projet
        // Python est vérifié seul, par mago en ligne de commande (lint.rs).
        let has_php = self.frame_nr > 2 && main == Some(crate::lsp::Family::Php);
        self.magod.ensure(ctx, &self.root, &self.settings, has_php);
        let events = self.magod.poll();
        // Prêt : les résultats de Mago lancé par fichier, d'avant, ne font plus foi.
        if events.iter().any(|e| matches!(e, crate::magod::Event::Ready(..))) {
            for m in self.tool_diags.values_mut().chain(self.raw_diags.values_mut()) {
                m.remove(crate::magod::SOURCE);
            }
        }
        for e in events {
            match e {
                crate::magod::Event::Ready(n, ms) => {
                    self.tool_ms.insert(crate::magod::SOURCE, ms);
                    self.tool_errors.remove(crate::magod::SOURCE);
                    self.note(tr!("Mago : {} fichiers PHP analysés en {} ms, suivis en direct", n, ms), false);
                    // Les textes non enregistrés déjà ouverts.
                    let open: Vec<(PathBuf, String)> = self
                        .tabs
                        .iter()
                        .filter_map(|t| match t {
                            Tab::Editor(e) if e.doc.language == Language::Php && e.doc.is_dirty() => e.doc.path.clone().map(|p| (p, e.doc.rope.to_string())),
                            _ => None,
                        })
                        .collect();
                    for (p, text) in open {
                        self.magod.text(&p, &text);
                    }
                }
                crate::magod::Event::File(path, diags) => self.put_diags(path, crate::magod::SOURCE, diags),
                crate::magod::Event::Done(ms) => {
                    self.tool_ms.insert(crate::magod::SOURCE, ms);
                }
                crate::magod::Event::Error(e) => {
                    self.tool_errors.insert(crate::magod::SOURCE, e);
                }
            }
        }
    }

    /// Inspections de tenet : le fichier PHP affiché pendant la frappe, le projet en fond.
    fn poll_inspect(&mut self, ctx: &egui::Context) {
        if !self.settings.inspections {
            return;
        }
        let index = self.indexer.current();
        let active = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) if t.doc.language == Language::Php && t.doc.simplified.is_none() => t.doc.path.as_deref().map(|p| (p, t.doc.version(), &t.doc)),
            _ => None,
        };
        let t0 = Instant::now();
        let updates = self.inspector.poll(ctx, &self.root, index, active, &mut self.disk_scopes);
        let t1 = Instant::now();
        let (n, nd) = (updates.len(), updates.iter().map(|u| u.1.len()).sum::<usize>());
        let _guard = crate::prof::enabled().then(|| DropLog(format!("inspections : poll {:.1} ms, {n} fichiers, {nd} constats", (t1 - t0).as_secs_f64() * 1000.0), t1));
        for (path, diags, sweep) in updates {
            // Un fichier ouvert et modifié garde le résultat de son texte en cours.
            let open_dirty = self.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_ref() == Some(&path) && e.doc.is_dirty()));
            if sweep && open_dirty {
                continue;
            }
            self.put_diags(path, crate::inspect::SOURCE, diags);
        }
    }

    fn poll_lsp(&mut self, ctx: &egui::Context) {
        // Le serveur de langage se lance après la première image utile, pas pendant.
        if self.frame_nr <= 2 {
            return;
        }
        let docs: Vec<(&Path, &Document)> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                // Mode simplifié : pas de serveur de langage.
                Tab::Editor(e) if e.doc.simplified.is_none() => e.doc.path.as_deref().map(|p| (p, &e.doc)),
                _ => None,
            })
            .collect();
        let python_open = docs.iter().any(|(_, d)| d.language == Language::Python);
        self.lsp.sync(ctx, &docs);
        // ty résident : même règle que les serveurs de langage (lsp::IDLE_RELEASE).
        if python_open || self.main_family() == Some(crate::lsp::Family::Python) {
            self.py_unused = None;
        } else if self.linter.ty_running() {
            let since = *self.py_unused.get_or_insert_with(Instant::now);
            match crate::lsp::IDLE_RELEASE.checked_sub(since.elapsed()) {
                Some(left) if !left.is_zero() => ctx.request_repaint_after(left),
                _ => {
                    self.linter.release_ty();
                    self.py_unused = None;
                }
            }
        }
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active)
            && let Some((head, forced)) = t.view.smart_wanted.take()
        {
            let req = crate::smart::Request { snap: t.doc.snapshot(), head, path: t.doc.path.clone(), root: self.root.clone(), index: self.indexer.current(), forced };
            self.smart.request(ctx, req);
        }
        for reply in self.smart.poll() {
            if crate::prof::enabled() {
                crate::prof::log(&format!("complétion de l'analyse : {} propositions en {} µs", reply.items.len(), reply.micros));
            }
            if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
                t.view.smart_completion(&t.doc, reply);
            }
        }
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active)
            && let Some((pos, trigger)) = t.view.lsp_wanted.take()
            && let Some(p) = &t.doc.path
        {
            self.lsp.completion(ctx, p, &t.doc, pos, trigger);
        }
        for ev in self.lsp.poll() {
            match ev {
                crate::lsp::Event::Diagnostics { path, source, list } => self.put_diags(path, source, list),
                crate::lsp::Event::Completion { path, pos, version, items } => {
                    if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active)
                        && t.doc.path.as_deref() == Some(path.as_path())
                    {
                        t.view.lsp_completion(&t.doc, pos, version, items);
                    }
                }
                crate::lsp::Event::Hover { path, pos, text } => {
                    let (hover, short) = std::mem::take(&mut self.hover_pending);
                    let fallback = std::mem::take(&mut self.hover_fallback);
                    let (sig, doc) = crate::lsp::split_hover(&text);
                    let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) else { continue };
                    if t.doc.path.as_deref() != Some(path.as_path()) {
                        continue;
                    }
                    let lang = t.doc.language;
                    if sig.is_empty() && doc.is_empty() {
                        if !fallback.is_empty() {
                            t.view.doc_popup = Some(crate::docpop::Popup { entries: fallback, lang, arg: None, anchor: pos, hover, short, quick: None, path: None, url: None });
                        } else if !hover {
                            self.message = Some((crate::i18n::t("Pas de documentation trouvée").into(), false));
                        }
                        continue;
                    }
                    // Une signature lisible (nom, paramètres, retour) quand le serveur en donne une.
                    let mut s = crate::lsp::signature_from_label(&sig).unwrap_or_else(|| tenet_core::signature::Signature { kind: tenet_core::signature::SigKind::Property, name: sig, ..Default::default() });
                    s.doc = doc;
                    let source = match lang {
                        tenet_core::Language::Python => "Python".to_string(),
                        _ => String::new(),
                    };
                    let url = (lang == tenet_core::Language::Python && s.kind != tenet_core::signature::SigKind::Property).then(|| crate::docpop::python_url(&s.name, s.kind == tenet_core::signature::SigKind::Method));
                    t.view.doc_popup = Some(crate::docpop::Popup { entries: vec![crate::docpop::Entry { sig: s, source }], lang, arg: None, anchor: pos, hover, short, quick: None, path: None, url });
                }
                crate::lsp::Event::Signature { path, anchor, sigs } => {
                    let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) else { continue };
                    if t.doc.path.as_deref() != Some(path.as_path()) || sigs.is_empty() {
                        continue;
                    }
                    // Toujours le même appel sous le curseur ?
                    let head = t.doc.primary().head;
                    let Some(call) = t.doc.call_at(head).filter(|c| c.open == anchor) else { continue };
                    if t.view.param_dismissed == Some(anchor) {
                        continue;
                    }
                    let lang = t.doc.language;
                    let source = if lang == tenet_core::Language::Python { "Python".to_string() } else { String::new() };
                    let entries = sigs.into_iter().map(|sig| crate::docpop::Entry { sig, source: source.clone() }).collect();
                    t.view.param_popup = Some(crate::docpop::Popup { entries, lang, arg: Some(call.arg), anchor, hover: false, short: false, quick: None, path: None, url: None });
                }
                crate::lsp::Event::Definition { path, pos, word, mut targets } => {
                    let excluded = &self.excluded;
                    if targets.iter().any(|t| !excluded.iter().any(|d| t.0.starts_with(d))) {
                        targets.retain(|t| !excluded.iter().any(|d| t.0.starts_with(d)));
                    }
                    if !targets.is_empty() && self.peek_instead(targets.iter().map(|t| (t.0.clone(), t.1, word.clone())).collect()) {
                        continue;
                    }
                    match targets.len() {
                        0 => {
                            let here = self
                                .tabs
                                .iter()
                                .find_map(|t| match t {
                                    Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()) => Some(e.doc.line_of(pos.min(e.doc.rope.len_chars()))),
                                    _ => None,
                                })
                                .unwrap_or(usize::MAX);
                            let class = self.member_class_at(&path, pos);
                            let free_call = class.is_none() && self.editor().is_some_and(|t| t.doc.path.as_deref() == Some(path.as_path())) && self.free_call_at(pos);
                            self.goto_index(ctx, &word, Some(path), here, class.as_deref(), free_call);
                        }
                        1 => {
                            let (p, line, col) = targets.remove(0);
                            self.open(ctx, &p, Some((line, col)));
                        }
                        _ => {
                            let root = self.root.clone();
                            let items = targets
                                .into_iter()
                                .map(|(p, line, _)| {
                                    let rel = p.strip_prefix(&root).unwrap_or(&p).display().to_string();
                                    (word.clone(), format!("{rel}:{}", line + 1), p, line)
                                })
                                .collect();
                            self.overlay = Overlay::Choose { title: tr!("Déclarations de « {} »", word), items, selected: 0 };
                        }
                    }
                }
                crate::lsp::Event::Stopped { name } => {
                    self.message = Some((tr!("Le serveur de langage {} s'est arrêté", name), true));
                }
            }
        }
        self.race_definition(ctx);
    }

    /// Les fichiers ouverts qui ont changé sur le disque (git, autre éditeur, Claude Code…)
    /// sont rechargés, sauf ceux qui ont des modifications non enregistrées ici. Dates, lecture
    /// et comparaison se font sur un fil (un fichier remplacé par des Mo de binaire, ou sur un
    /// disque lent, figeait l'interface) ; seul le changement trouvé est appliqué ici, si le
    /// document n'a pas bougé entre-temps.
    fn sync_disk(&mut self, ctx: &egui::Context) {
        let arrived = self.disk_job.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(v) => Some(Some(v)),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(None),
        });
        if let Some(found) = arrived {
            self.disk_job = None;
            self.disk_checked = Instant::now();
            self.apply_disk(found.unwrap_or_default());
        }
        if self.disk_job.is_some() || self.disk_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.disk_checked = Instant::now();
        let tabs: Vec<DiskTab> = self
            .tabs
            .iter()
            .filter_map(|tab| match tab {
                Tab::Editor(t) => Some(DiskTab { path: t.doc.path.clone()?, version: t.doc.version(), known: t.disk, dirty: t.doc.is_dirty(), rope: t.doc.rope.clone(), language: t.doc.language }),
                _ => None,
            })
            .collect();
        if tabs.is_empty() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("tenet-disk".into()).spawn(move || {
            let found: Vec<DiskFound> = tabs.into_iter().filter_map(check_disk).collect();
            let wake = !found.is_empty();
            let _ = tx.send(found);
            if wake {
                ctx.request_repaint();
            }
        });
        if spawned.is_ok() {
            self.disk_job = Some(rx);
        }
    }

    /// Ce que le fil de `sync_disk` a trouvé.
    fn apply_disk(&mut self, found: Vec<DiskFound>) {
        let mut reloaded = Vec::new();
        let mut conflicts = Vec::new();
        for f in found {
            let Some(t) = self.tabs.iter_mut().find_map(|tab| match tab {
                Tab::Editor(t) if t.doc.path.as_ref() == Some(&f.path) => Some(t),
                _ => None,
            }) else {
                continue;
            };
            // Modifié ici depuis : la date n'est pas retenue, le fichier sera relu.
            if t.doc.version() != f.version {
                continue;
            }
            t.disk = Some(f.stamp);
            match f.change {
                DiskChange::Stamp => {}
                DiskChange::Saved => {
                    t.doc.apply_reload(None);
                }
                DiskChange::Conflict => conflicts.push(f.path),
                DiskChange::Reload(edit, text) => {
                    if t.doc.apply_reload(Some(edit)) {
                        reloaded.push((f.path, text));
                    }
                }
                DiskChange::Replace(doc, text) => {
                    t.doc.replace_with(*doc);
                    reloaded.push((f.path, text));
                }
            }
        }
        let rel = |p: &Path| p.strip_prefix(&self.root).unwrap_or(p).display().to_string();
        if let Some(p) = conflicts.first() {
            self.message = Some((tr!("{} a changé sur le disque, mais vos modifications ici ne sont pas enregistrées : elles sont gardées", rel(p)), true));
        } else if reloaded.len() == 1 {
            self.message = Some((tr!("Rechargé depuis le disque : {}", rel(&reloaded[0].0)), false));
        } else if reloaded.len() > 1 {
            self.message = Some((tr!("{} fichiers rechargés depuis le disque", reloaded.len()), false));
        }
        for (p, text) in reloaded {
            self.magod.reload(&p);
            crate::history::record(&p, text);
            self.indexer.update_file(&self.root, &p);
        }
    }

    /// Applique un clic à la sélection de la vue « Modifications » ; `order` : les fichiers
    /// affichés, dans l'ordre, pour une plage (Maj-clic).
    fn select_changes(&mut self, paths: Vec<PathBuf>, how: SelectHow, order: &[PathBuf]) {
        match how {
            SelectHow::Only => {
                self.changes_anchor = paths.first().cloned();
                self.changes_sel = paths;
            }
            SelectHow::Toggle => {
                // Tous déjà choisis : ils sortent ; sinon, ils entrent.
                if paths.iter().all(|p| self.changes_sel.contains(p)) {
                    self.changes_sel.retain(|p| !paths.contains(p));
                } else {
                    for p in &paths {
                        if !self.changes_sel.contains(p) {
                            self.changes_sel.push(p.clone());
                        }
                    }
                }
                if paths.len() == 1 {
                    self.changes_anchor = paths.first().cloned();
                }
            }
            SelectHow::Range => {
                let Some(to) = paths.first() else { return };
                let find = |p: &PathBuf| order.iter().position(|q| q == p);
                match (self.changes_anchor.as_ref().and_then(find), find(to)) {
                    (Some(a), Some(b)) => self.changes_sel = order[a.min(b)..=a.max(b)].to_vec(),
                    _ => {
                        self.changes_sel = vec![to.clone()];
                        self.changes_anchor = Some(to.clone());
                    }
                }
            }
        }
    }

    /// Le fichier (chemin relatif au dépôt) est-il coché pour la validation ? Les fichiers
    /// suivis le sont par défaut, les nouveaux non (comme IntelliJ).
    fn commit_checked(&self, code: &str, rel: &Path) -> bool {
        if code.trim() == "??" { self.commit_included.contains(rel) } else { !self.commit_excluded.contains(rel) }
    }

    fn set_commit_checked(&mut self, code: &str, rel: &Path, on: bool) {
        let set = if code.trim() == "??" { &mut self.commit_included } else { &mut self.commit_excluded };
        let insert = if code.trim() == "??" { on } else { !on };
        if insert {
            set.insert(rel.to_path_buf());
        } else {
            set.remove(rel);
        }
    }

    /// Tête d'une vue : titre en capitales espacées, et ses boutons à droite.
    fn side_head(ctx: &egui::Context, ui: &mut Ui, title: &str, buttons: &[(Icon, &str)]) -> Option<usize> {
        let lit: Vec<(Icon, &str, Option<Color32>)> = buttons.iter().map(|(i, t)| (*i, *t, None)).collect();
        Self::side_head_lit(ctx, ui, title, &lit)
    }

    /// En-tête de panneau ; un bouton « allumé » (Some(couleur)) a seulement son icône colorée.
    fn side_head_lit(ctx: &egui::Context, ui: &mut Ui, title: &str, buttons: &[(Icon, &str, Option<Color32>)]) -> Option<usize> {
        let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let mut job = egui::text::LayoutJob::simple_singleline(title.to_uppercase(), widgets::semibold(11.0), theme::FAINT);
        job.sections.iter_mut().for_each(|s| s.format.extra_letter_spacing = 0.6);
        // Le titre s'arrête avant les boutons (« … ») : un nom long ne passe pas dessous.
        let room = head.width() - 10.0 - 28.0 * buttons.len() as f32 - 8.0;
        job.wrap = egui::text::TextWrapping { max_width: room.max(24.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
        let g = ui.painter().layout_job(job);
        ui.painter().galley(pos2(head.min.x + 10.0, widgets::snap(ctx, head.center().y - g.size().y / 2.0)), g, theme::FAINT);
        let mut hit = None;
        for (k, (icon, tip, lit)) in buttons.iter().enumerate() {
            let r = Rect::from_center_size(pos2(head.max.x - 16.0 - 28.0 * k as f32, head.center().y), vec2(24.0, 24.0));
            let resp = if let Some(c) = lit {
                let resp = ui.interact(r, egui::Id::unique(("side-head", title, k)), Sense::click());
                let h = widgets::ease(ctx, resp.id, resp.hovered());
                if h > 0.0 {
                    ui.painter().rect_filled(r, 7.0, theme::RAISE_2.gamma_multiply(h));
                }
                icons::paint(ui.painter(), *icon, Rect::from_center_size(r.center(), vec2(14.0, 14.0)), *c);
                resp
            } else {
                widgets::icon_button(ui, r, egui::Id::unique(("side-head", title, k)), *icon, 14.0, false)
            };
            if resp.on_hover_text(*tip).clicked() {
                hit = Some(k);
            }
        }
        ui.add_space(2.0);
        hit
    }

    fn project_view(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let root = self.root.clone();
        let active = self.tabs.get(self.active).and_then(|t| match t {
            Tab::Editor(e) => e.doc.path.clone(),
            _ => None,
        });
        let mut open = None;
        let shown = !self.hide_excluded;
        let tip = if shown { t("Masquer les dossiers exclus") } else { t("Afficher les dossiers exclus") };
        match Self::side_head_lit(ctx, ui, t("Projet"), &[(Icon::IjRefresh, t("Relire les dossiers"), None), (Icon::IjCollapseAll, t("Tout replier"), None), (Icon::FolderX, tip, shown.then_some(theme::NEON))]) {
            Some(0) => self.tree.forget_all(),
            Some(1) => {
                self.tree.expanded.clear();
                self.tree.expanded.insert(root.clone());
            }
            Some(2) => {
                self.hide_excluded = !self.hide_excluded;
                self.save_session();
            }
            _ => {}
        }
        self.tree.reads_left = 16;
        self.tree.waited = false;
        if self.tree_broken.0 != self.tool_diags.generation() {
            self.tree_broken = (self.tool_diags.generation(), HashMap::new());
        }
        self.tree_broken_tabs.clear();
        for t in &self.tabs {
            if let Tab::Editor(e) = t
                && !e.syntax.1.is_empty()
                && let Some(p) = &e.doc.path
            {
                self.tree_broken_tabs.push(p.clone());
            }
        }
        let area = egui::ScrollArea::vertical().id_salt("side-project").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            self.tree_rows(ui, &root, 0, active.as_deref(), &mut open);
            ui.add_space(12.0);
        });
        if let Some(to) = self.tree_pending_range.take() {
            // L'ordre des lignes, calculé seulement ici : le refaire à chaque image coûtait
            // une copie de chaque chemin de l'arbre déplié.
            let hidden = if self.hide_excluded { self.excluded.clone() } else { Vec::new() };
            let mut order = Vec::new();
            self.tree.flat(&root, &hidden, &mut order);
            let find = |p: &PathBuf| order.iter().position(|q| q == p);
            let anchor = self.tree_anchor.clone().or_else(|| active.clone());
            match (anchor.as_ref().and_then(find), find(&to)) {
                (Some(a), Some(b)) => self.tree_sel = order[a.min(b)..=a.max(b)].to_vec(),
                _ => {
                    self.tree_sel = vec![to.clone()];
                    self.tree_anchor = Some(to);
                }
            }
        }
        // Suppr avec le pointeur sur l'explorateur : la sélection à la corbeille.
        let over = ui.rect_contains_pointer(area.inner_rect);
        if over && !self.tree_sel.is_empty() && matches!(self.overlay, Overlay::None) && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete)) {
            self.overlay = Overlay::DeleteFiles { paths: self.tree_sel.clone() };
        }
        if over && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.tree_sel.clear();
        }
        if let Some(p) = open {
            self.open(ctx, &p, None);
        }
        if let Some((op, p)) = self.deploy_request.take() {
            self.deploy(ctx, op, vec![p]);
        }
    }

    /// Une ligne de liste du panneau : icône en couleurs, texte, détail discret, pastille à droite.
    #[allow(clippy::too_many_arguments)]
    fn side_row(ctx: &egui::Context, ui: &mut Ui, indent: f32, icon: Option<Icon>, text: &str, detail: &str, badge: Option<(&str, Color32)>, active: bool) -> egui::Response {
        Self::side_row_ex(ctx, ui, indent, icon, text, detail, badge, active, false)
    }

    /// [`Self::side_row`], le nom en erreur (rouge, souligné d'une ondulation) si `error`.
    #[allow(clippy::too_many_arguments)]
    fn side_row_ex(ctx: &egui::Context, ui: &mut Ui, indent: f32, icon: Option<Icon>, text: &str, detail: &str, badge: Option<(&str, Color32)>, active: bool, error: bool) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
        if ui.is_rect_visible(rect) {
            let pt = ui.painter();
            let h = widgets::ease(ctx, resp.id, resp.hovered());
            let fr = rect.shrink2(vec2(4.0, 0.0));
            if active {
                pt.rect_filled(fr, 6.0, theme::mix(theme::FIELD, theme::ACCENT, 0.2));
            } else if h > 0.0 {
                pt.rect_filled(fr, 6.0, theme::RAISE.gamma_multiply(h));
            }
            let cy = rect.center().y;
            let mut x = rect.min.x + 12.0 + indent;
            if let Some(i) = icon {
                icons::paint_color(pt, i, Rect::from_min_size(pos2(x, cy - 8.0), vec2(16.0, 16.0)));
                x += 24.0;
            }
            let mut right = rect.max.x - 12.0;
            if let Some((b, c)) = badge {
                let g = pt.layout_no_wrap(b.to_string(), widgets::semibold(11.0), c);
                right -= g.size().x;
                pt.galley(pos2(right, widgets::snap(ctx, cy - g.size().y / 2.0)), g, c);
                right -= 8.0;
            }
            let font = if active { widgets::medium(13.0) } else { FontId::proportional(13.0) };
            let color = if error { theme::DANGER } else { theme::mix(theme::MUTED, theme::TEXT, 0.6 + 0.4 * h) };
            let name_w = error.then(|| pt.layout_no_wrap(text.to_string(), font.clone(), color).size().x);
            let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
            if !detail.is_empty() {
                job.append(&format!("  {detail}"), 0.0, egui::text::TextFormat::simple(FontId::proportional(11.5), theme::FAINT));
            }
            job.wrap = egui::text::TextWrapping { max_width: (right - x).max(20.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            let g = pt.layout_job(job);
            let top = widgets::snap(ctx, cy - g.size().y / 2.0);
            let bottom = top + g.size().y;
            pt.galley(pos2(x, top), g, theme::TEXT);
            if let Some(w) = name_w {
                crate::editor::wavy(pt, x, (x + w).min(right), bottom + 1.0, theme::DANGER.gamma_multiply(0.8));
            }
        }
        resp
    }

    /// Le modèle des messages de commit suit le panneau des modifications : chargé à son
    /// ouverture, arrêté à sa fermeture.
    fn keep_commit_model(&mut self) {
        let open = self.show_tree && self.side_view == SideView::Changes && !self.db_mode && crate::textai::active(crate::textai::Use::Commit).is_none();
        if !open {
            self.commit_warm = None;
            self.commit_warm_failed = false;
        } else if self.commit_warm.is_none() && !self.commit_warm_failed {
            self.commit_warm = crate::commitgen::Warm::start(&self.settings.local_model);
            self.commit_warm_failed = self.commit_warm.is_none();
        }
    }

    fn changes_view(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let mut prof = crate::prof::Frame::new();
        let model = {
            let st = self.git_status.lock().unwrap();
            match (st.as_ref(), &self.changes_model) {
                (Some(s), Some(m)) if m.status.read == s.read => Some(m.clone()),
                (Some(s), _) => Some(Arc::new(ChangesModel { status: s.clone() })),
                (None, _) => None,
            }
        };
        self.changes_model = model.clone();
        let status = model.as_ref().map(|m| &m.status);
        crate::prof::mark(&mut prof, "modèle");
        let (ahead, behind) = status.as_ref().map_or((0, 0), |s| (s.ahead, s.behind));
        // Un seul bouton menu (☰) : les commandes git courantes dans sa fenêtre.
        let pull_label = if behind > 0 { tr!("Mettre à jour (pull) : {} commit(s) à récupérer", behind) } else { commands::entry(Cmd::GitPull).label().to_string() };
        let push_label = if ahead > 0 { tr!("Pousser (push) : {} commit(s) à envoyer", ahead) } else { commands::entry(Cmd::GitPush).label().to_string() };
        Self::side_head(ctx, ui, t("Modifications"), &[]);
        let head = ui.min_rect();
        let mr = Rect::from_center_size(pos2(head.max.x - 16.0, head.top() + 15.0), vec2(24.0, 24.0));
        let mid = egui::Id::unique("changes-menu");
        // Sans second `interact` sur ce bouton : il lui retirerait le focus, et Tab n'irait pas plus loin.
        let open = egui::Popup::is_id_open(ctx, mid.with("popup"));
        let resp = widgets::icon_button(ui, mr, mid, Icon::Hamburger, 14.0, open).on_hover_text(t("Menu"));
        // Pastilles « à pousser / à tirer » à gauche du bouton.
        for (k, (n, c)) in [(ahead, theme::ACCENT), (behind, theme::WARNING)].into_iter().filter(|(n, _)| *n > 0).enumerate() {
            let p = pos2(mr.min.x - 9.0 - 16.0 * k as f32, mr.center().y);
            ui.painter().circle_filled(p, 6.5, c);
            ui.painter().text(p, egui::Align2::CENTER_CENTER, n.min(99).to_string(), widgets::semibold(9.0), Color32::BLACK);
        }
        let mut pick = None;
        let mut refresh = false;
        egui::Popup::menu(&resp).frame(widgets::menu_frame()).show(|ui| {
            widgets::width(ui, 320.0);
            let mut item = |ui: &mut Ui, cmd: Cmd, label: Option<&str>| {
                let e = commands::entry(cmd);
                if widgets::Item::new(label.unwrap_or(e.label())).command(cmd).show(ui).clicked() {
                    pick = Some(cmd);
                    ui.close();
                }
            };
            item(ui, Cmd::GitPull, Some(&pull_label));
            item(ui, Cmd::GitPush, Some(&push_label));
            item(ui, Cmd::GitCommit, None);
            item(ui, Cmd::GitAdd, None);
            widgets::sep(ui);
            item(ui, Cmd::GitLog, None);
            item(ui, Cmd::FileHistory, None);
            widgets::sep(ui);
            item(ui, Cmd::GitOperations, None);
            item(ui, Cmd::GitShelve, None);
            item(ui, Cmd::GitShelf, None);
            widgets::sep(ui);
            item(ui, Cmd::MultibufferChanges, None);
            if widgets::Item::new(t("Relire l'état git")).icon(Some(Icon::IjRefresh)).show(ui).clicked() {
                refresh = true;
                ui.close();
            }
        });
        if refresh {
            self.refresh_git(ctx);
        }
        match pick {
            Some(Cmd::MultibufferChanges) => self.multibuffer_from_changes(),
            Some(cmd) => self.run(ctx, cmd),
            None => {}
        }
        if let Some(job) = &self.git_job {
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.add(egui::Spinner::new().size(12.0));
                ui.label(RichText::new(&job.label).color(theme::MUTED).size(12.0));
            });
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let Some(status) = status else {
            ui.add_space(10.0);
            ui.label(RichText::new(t("   Lecture de l'état git…")).color(theme::FAINT));
            return;
        };
        if let Some(e) = &status.error {
            ui.add_space(10.0);
            ui.label(RichText::new(format!("   {e}")).color(theme::FAINT));
            return;
        }
        if let Some(op) = &status.op {
            self.op_banner(ctx, ui, op, status.groups[0].0.len());
        }
        let active = match self.tabs.get(self.active) {
            Some(Tab::Diff(d)) => Some(d.path.clone()),
            _ => None,
        };
        let mut ev = ChangeEvents::default();
        let groups = status.groups.clone();
        // La zone de validation garde la hauteur choisie (poignée au-dessus d'elle) ; la liste
        // prend le reste.
        let box_h = self.commit_box_h.clamp(150.0, (ui.available_height() - 80.0).max(150.0));
        let list_h = (ui.available_height() - box_h).max(60.0);
        let list = egui::ScrollArea::vertical().id_salt("side-changes").max_height(list_h).auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            if status.files.is_empty() {
                ui.add_space(10.0);
                ui.label(RichText::new(t("   Aucune modification")).color(theme::FAINT));
            }
            for ((title, key), (files, tree)) in [(t("Conflits (double-clic : résoudre)"), "conflicts"), (t("Modifiés"), "tracked"), (t("Non suivis"), "untracked")].into_iter().zip(groups.iter()) {
                if files.is_empty() {
                    continue;
                }
                // Groupe : case, chevron, « Modifiés 3 », repliable.
                // Les non suivis sont repliés par défaut : on retient alors qu'ils sont ouverts.
                let gkey = PathBuf::from(if key == "untracked" { "\u{0}untracked-open".to_string() } else { format!("\u{0}{key}") });
                let closed = self.changes_collapsed.contains(&gkey) != (key == "untracked");
                let state = check_state(self, files);
                let resp = Self::side_row(ctx, ui, 20.0, Some(if closed { Icon::ChevronRight } else { Icon::ChevronDown }), title, &files.len().to_string(), None, false);
                let abs_files: Vec<PathBuf> = files.iter().map(|(_, r)| status.top.join(r)).collect();
                if check_box(ui, &resp, 0.0, state) {
                    ev.check.push((files.clone(), state != Some(true)));
                } else if resp.clicked() && SelectHow::of(ui) != SelectHow::Only {
                    ev.select = Some((abs_files.clone(), SelectHow::Toggle));
                } else if resp.clicked() {
                    ev.toggle = Some(gkey.clone());
                }
                if key != "conflicts" {
                    resp.context_menu(|ui| {
                        widgets::width(ui, 320.0);
                        upload_item(self, ui, abs_files.clone(), &mut ev);
                        if widgets::Item::new(t("Tout sélectionner")).icon(Some(Icon::Check)).keys("Ctrl-A").show(ui).clicked() {
                            ev.select = Some((abs_files.clone(), SelectHow::Only));
                            ui.close();
                        }
                    });
                }
                if closed {
                    continue;
                }
                tree.show(self, ctx, ui, &status.top, PathBuf::new(), 1, active.as_deref(), &mut ev);
                ui.add_space(6.0);
            }
            ui.add_space(12.0);
        });
        crate::prof::mark(&mut prof, "liste");
        // La sélection (envoi sur le serveur) : Ctrl-A et Échap avec le pointeur sur la liste.
        let over = ui.rect_contains_pointer(list.inner_rect);
        let typing = ctx.memory(|m| m.focused().is_some());
        if over && !typing && matches!(self.overlay, Overlay::None) {
            if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
                ev.select = Some((status.files.iter().filter(|(c, _)| !c.contains('D')).map(|(_, r)| status.top.join(r)).collect(), SelectHow::Only));
            } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.changes_sel.clear();
            }
        }
        if let Some((paths, how)) = ev.select.take() {
            self.select_changes(paths, how, &ev.order);
        }
        self.changes_sel.retain(|p| status.files.iter().any(|(_, r)| status.top.join(r) == *p));
        if let Some(files) = ev.upload.take() {
            self.deploy_or_ask(ctx, DeployOp::Upload, files, true);
        }
        if let Some(k) = ev.toggle
            && !self.changes_collapsed.remove(&k)
        {
            self.changes_collapsed.insert(k);
        }
        for (files, on) in ev.check {
            for (code, rel) in files {
                self.commit_hunks.remove(&rel);
                self.set_commit_checked(&code, &rel, on);
            }
        }
        if let Some(p) = ev.diff {
            self.open_diff(ctx, &p);
        }
        if let Some(p) = ev.open {
            self.open(ctx, &p, None);
        }
        if let Some(p) = ev.merge {
            self.open_merge(&p);
        }
        if let Some(c) = ev.copied.take() {
            self.message = Some((tr!("Copié : {}", c), false));
        }
        if let Some((p, dir)) = ev.ignore {
            self.add_to_gitignore(ctx, &p, dir);
        }
        if let Some(rel) = ev.hunks {
            self.open_commit_hunks(ctx, &rel);
        }
        if let Some(rel) = ev.shelve {
            self.open_shelve(ctx, Some(rel));
        }
        if let Some(files) = ev.rollback {
            // Les onglets ouverts ont des modifications non enregistrées ? On les enregistre
            // d'abord, puis git les remet comme dans HEAD ; le rechargement suit.
            let top = status.top.clone();
            self.start_git(crate::git::rollback(ctx, &top, files));
        }

        // ---- zone de validation
        let chosen: Vec<PathBuf> = status.files.iter().filter(|(c, r)| self.commit_checked(c, r)).map(|(_, r)| r.clone()).collect();
        let chosen_codes: Vec<(String, PathBuf)> = status.files.iter().filter(|(c, r)| self.commit_checked(c, r)).cloned().collect();
        // Le message rédigé par le modèle arrive au fil de l'eau.
        if let Some(g) = &self.commit_gen {
            let (text, done, error, _) = g.poll();
            if !text.is_empty() || done {
                self.commit_msg = if done { crate::commitgen::tidy(&text) } else { text.trim_start().to_string() };
            }
            if done {
                if let Some(e) = error {
                    self.commit_msg.clear();
                    self.message = Some((tr!("Message de commit : {}", e), true));
                }
                self.commit_gen = None;
            }
        }
        // Poignée : glisser vers le haut agrandit la zone du message.
        let (grip, gresp) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::drag());
        let gresp = gresp.on_hover_cursor(egui::CursorIcon::ResizeVertical).on_hover_text(t("Glisser pour agrandir la zone du message"));
        if gresp.dragged() {
            self.commit_box_h = (box_h - gresp.drag_delta().y).max(150.0);
        }
        let sep = grip.center().y.round() + 0.5;
        let hot = gresp.hovered() || gresp.dragged();
        ui.painter().hline(ui.max_rect().x_range(), sep, Stroke::new(1.0, if hot { theme::ACCENT.gamma_multiply(0.7) } else { theme::BORDER }));
        if hot {
            ui.painter().rect_filled(Rect::from_center_size(pos2(grip.center().x, sep), vec2(28.0, 3.0)), 1.5, theme::ACCENT.gamma_multiply(0.8));
        }
        ui.add_space(4.0);
        let mut commit: Option<bool> = None;
        // Le message défile dans sa zone : boutons et case restent toujours visibles.
        // Le bas du panneau : les boutons y restent collés, le message prend tout l'espace entre
        // eux et la poignée (glisser la poignée agrandit donc le message, rien d'autre).
        let panel_bottom = ui.max_rect().bottom();
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.vertical(|ui| {
                let w = ui.available_width() - 10.0;
                // Rédaction par le modèle local : un bouton au-dessus du message, ou l'étape en
                // cours et de quoi l'arrêter.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    match &self.commit_gen {
                        Some(g) => {
                            ui.add(egui::Spinner::new().size(12.0).color(theme::ACCENT_TEXT));
                            // Qui rédige : son logo et son nom.
                            let (icon, who) = crate::textai::writer(crate::textai::Use::Commit);
                            let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                            icons::paint_color(ui.painter(), icon, r);
                            let (text, _, _, phase) = g.poll();
                            let label = if text.is_empty() { phase } else { t("rédaction…").to_string() };
                            ui.label(RichText::new(format!("{who} · {label} {:.0} s", g.started.elapsed().as_secs_f32())).size(11.5).color(theme::ACCENT_TEXT));
                            ctx.request_repaint_after(Duration::from_millis(250));
                            if ui.add(egui::Button::new(RichText::new(t("Arrêter")).size(11.5)).fill(theme::RAISE).corner_radius(5.0)).clicked() {
                                self.commit_gen = None;
                            }
                        }
                        None => {
                            let can = !chosen_codes.is_empty();
                            let g = ui.fonts_mut(|f| f.layout_no_wrap(if chosen_codes.len() == 1 { t("Écrire le message (1 fichier)").to_string() } else { tr!("Écrire le message ({} fichiers)", chosen_codes.len()) }, FontId::proportional(11.5), theme::TEXT));
                            let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 34.0, 24.0), if can { Sense::click() } else { Sense::hover() });
                            let h = widgets::ease(ctx, resp.id, resp.hovered() && can);
                            let pt = ui.painter();
                            pt.rect(r, 6.0, theme::mix(theme::RAISE, theme::ACCENT, 0.12 + 0.18 * h), Stroke::new(1.0, theme::ACCENT.gamma_multiply(if can { 0.35 + 0.3 * h } else { 0.15 })), egui::StrokeKind::Inside);
                            let (who_icon, who) = crate::textai::writer(crate::textai::Use::Commit);
                            let ir = Rect::from_center_size(pos2(r.left() + 15.0, r.center().y), vec2(14.0, 14.0));
                            if can {
                                icons::paint_color(pt, who_icon, ir);
                            } else {
                                icons::paint(pt, who_icon, ir, theme::DECOR);
                            }
                            pt.galley(pos2(r.left() + 26.0, r.center().y - g.size().y / 2.0), g, if can { theme::TEXT } else { theme::FAINT });
                            if resp.on_hover_text(tr!("{} résume les fichiers cochés, dans le style des derniers commits", who)).clicked() {
                                self.commit_gen = Some(crate::commitgen::start(ctx, &status.top, chosen_codes.clone(), &self.settings.local_model, &self.settings.ai_server, &self.settings.ai_model, self.commit_warm.as_ref().map(|w| w.addr)));
                            }
                        }
                    }
                });
                ui.add_space(4.0);
                // Sous le message : espace, case, espace, boutons, marge du bas (et l'écart entre
                // ces éléments).
                // (hauteur mesurée à l'image précédente : elle dépend de la police et des écarts)
                let below = self.commit_below_h + 10.0;
                let msg_h = (panel_bottom - ui.cursor().top() - below).max(44.0);
                // Identifiant fixe : le champ garde le focus quoi que la liste au-dessus devienne.
                let te = egui::TextEdit::multiline(&mut self.commit_msg).id(egui::Id::unique("tenet-commit-message")).hint_text(t("Message du commit (Ctrl-Entrée : valider)")).desired_rows(2).desired_width(w - 8.0).min_size(vec2(0.0, msg_h)).font(FontId::proportional(13.0)).margin(vec2(8.0, 6.0));
                // La zone prend exactement la hauteur choisie à la poignée : c'est elle qui
                // grandit, et les boutons restent collés en bas.
                let resp = ui
                    .allocate_ui(vec2(w, msg_h), |ui| {
                        ui.set_min_size(vec2(w, msg_h));
                        egui::ScrollArea::vertical().id_salt("commit-msg").min_scrolled_height(msg_h).max_height(msg_h).auto_shrink([false, false]).show(ui, |ui| ui.add(te)).inner
                    })
                    .inner;
                let below_top = ui.cursor().top();
                if std::mem::take(&mut self.focus_commit) {
                    resp.request_focus();
                }
                if resp.has_focus() && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter)) {
                    commit = Some(false);
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let before = self.commit_amend;
                    crate::widgets::checkbox(ui, &mut self.commit_amend, RichText::new(t("Modifier le dernier commit")).size(12.0).color(theme::MUTED));
                    if self.commit_amend && !before && self.commit_msg.trim().is_empty() {
                        self.commit_msg = crate::git::last_message(&status.top);
                    }
                });
                ui.add_space(4.0);
                // Deux boutons qui se partagent la largeur : jamais de débordement.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let bw = ((w - 6.0) / 2.0).floor();
                    let ready = (!chosen.is_empty() || self.commit_amend) && !self.commit_msg.trim().is_empty() && self.git_job.is_none();
                    let label = t("Valider").to_string();
                    let b = egui::Button::new(RichText::new(label).size(12.5).strong().color(if ready { Color32::WHITE } else { theme::FAINT })).fill(if ready { theme::ACCENT } else { theme::RAISE }).corner_radius(6.0).truncate();
                    if ui.add_enabled_ui(ready, |ui| ui.add_sized(vec2(bw, 26.0), b)).inner.clicked() {
                        commit = Some(false);
                    }
                    let b2 = egui::Button::new(RichText::new(t("Valider et pousser")).size(12.5).color(if ready { theme::TEXT } else { theme::FAINT })).fill(theme::RAISE).corner_radius(6.0).truncate();
                    if ui.add_enabled_ui(ready, |ui| ui.add_sized(vec2(bw, 26.0), b2)).inner.on_hover_text(t("Valider, puis envoyer la branche (push)")).clicked() {
                        commit = Some(true);
                    }
                });
                let h = ui.min_rect().bottom() - below_top;
                if (h - self.commit_below_h).abs() > 0.5 {
                    self.commit_below_h = h;
                    ctx.request_repaint();
                }
            });
        });
        if let Some(push) = commit {
            if self.commit_msg.trim().is_empty() {
                self.message = Some((t("Écrivez d'abord un message de commit").into(), true));
            } else if chosen.is_empty() && !self.commit_amend {
                self.message = Some((t("Cochez au moins un fichier à valider").into(), true));
            } else {
                // git valide ce qui est sur le disque : on enregistre d'abord les onglets modifiés.
                self.save_all(ctx);
                let partial = chosen.iter().any(|p| self.commit_hunks.get(p).is_some_and(|x| !x.is_empty()));
                let job = if partial {
                    // Des blocs écartés : seuls les blocs gardés sont validés.
                    let sels = chosen_codes.iter().map(|(c, p)| crate::shelf::Sel { path: p.clone(), untracked: c.trim() == "??", exclude: self.commit_hunks.get(p).cloned().unwrap_or_default() }).collect();
                    crate::shelf::commit_partial(ctx, &status.top, sels, self.commit_msg.trim().to_string(), self.commit_amend, push)
                } else {
                    crate::git::commit(ctx, &status.top, chosen, self.commit_msg.trim().to_string(), self.commit_amend, push)
                };
                self.start_git(job);
            }
        }
        crate::prof::mark(&mut prof, "validation");
        if let Some(p) = prof {
            p.finish("  modifications");
        }
    }

    fn structure_view(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        Self::side_head(ctx, ui, t("Structure"), &[]);
        // Les erreurs du fichier : chacune met en erreur l'élément le plus intérieur qui la
        // contient (la méthode, pas le fichier entier, pour une erreur qui ne survient qu'à son
        // appel).
        let errors: Vec<(usize, String)> = self.active_diagnostics().iter().filter(|d| d.severity == Severity::Error).map(|d| (d.line, d.message.lines().next().unwrap_or("").to_string())).collect();
        let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) else {
            ui.label(RichText::new(t("   Aucun fichier")).color(theme::FAINT));
            return;
        };
        let cursor_line = t.doc.line_of(t.doc.primary().head);
        // Sans copie, et seules les rangées visibles dessinées (des milliers de méthodes).
        let items = t.doc.outline();
        let mut in_error: HashMap<usize, (usize, String)> = HashMap::new();
        for (line, msg) in &errors {
            let inner = items.iter().enumerate().filter(|(_, it)| it.line.min(it.top_line) <= *line && *line <= it.end_line).max_by_key(|(_, it)| it.depth).map(|(k, _)| k);
            if let Some(k) = inner {
                let e = in_error.entry(k).or_insert((0, msg.clone()));
                e.0 += 1;
            }
        }
        let current = items.iter().rposition(|i| i.line <= cursor_line);
        let mut goto = None;
        ui.spacing_mut().item_spacing.y = 1.0;
        egui::ScrollArea::vertical().id_salt("side-structure").auto_shrink([false, false]).show_rows(ui, 26.0, items.len(), |ui, range| {
            for k in range {
                let it = &items[k];
                let icon = match it.kind {
                    ItemKind::Class => Icon::IjClass,
                    ItemKind::Method => Icon::IjMethod,
                    ItemKind::Function => Icon::IjFunction,
                    ItemKind::Selector => Icon::IjCss,
                    ItemKind::AtRule => Icon::IjModule,
                };
                let err = in_error.get(&k);
                let mut row = Self::side_row_ex(ctx, ui, it.depth as f32 * 16.0, Some(icon), &it.name, &format!("{}", it.line + 1), None, current == Some(k), err.is_some());
                if let Some((n, first)) = err {
                    row = row.on_hover_text(if *n > 1 { tr!("{} erreurs ; la première : {}", n, first) } else { first.clone() });
                }
                if row.clicked() {
                    goto = Some((it.line, it.name.clone()));
                }
            }
        });
        if let Some((line, name)) = goto
            && let Some(t) = self.editor()
        {
            let text = t.doc.line_text(line).into_owned();
            let col = text.find(&name).map_or(0, |b| text[..b].chars().count());
            let p = t.doc.pos(line, col);
            t.doc.set_cursor(p, false);
            t.doc.reveal_cursors();
            t.view.reveal();
            t.view.focus();
        }
    }

    /// Les fichiers du panneau Problèmes du projet et ce que les réglages en montrent : les plus
    /// graves d'abord, puis, à gravité égale, les fichiers chauds (voir `heat.rs`), puis par nom.
    pub(super) fn problem_files<'a>(&'a self, rules: &crate::diagfilter::Rules, heat: &crate::heat::Map) -> Vec<(&'a PathBuf, Vec<&'a Diagnostic>)> {
        let mut files: Vec<(&PathBuf, Vec<&Diagnostic>)> = self.tool_diags.iter().map(|(p, m)| (p, m.values().flatten().filter(|d| rules.counts(d)).collect::<Vec<_>>())).filter(|(_, d)| !d.is_empty()).collect();
        files.sort_by_cached_key(|(p, d)| (std::cmp::Reverse(d.iter().map(|x| x.severity).max()), std::cmp::Reverse(heat.get(*p).map_or(0, |s| s.score())), (*p).clone()));
        files
    }

    fn problems_view(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let multi_tip = commands::with_keys(t("Ouvrir en multibuffer"), Cmd::MultibufferProblems);
        if Self::side_head(ctx, ui, t("Problèmes"), &[(Icon::Layers, &multi_tip)]) == Some(0) {
            self.multibuffer_from_problems();
            return;
        }
        let rules = self.diag_rules();
        let heat = self.heat.get(ctx, &self.root);
        let files = self.problem_files(&rules, &heat);
        if files.is_empty() {
            ui.add_space(10.0);
            ui.label(RichText::new(t("   Aucun problème dans les fichiers analysés")).color(theme::FAINT));
            return;
        }
        let mut open = None;
        let mut level_pick = None;
        let root = self.root.clone();
        egui::ScrollArea::vertical().id_salt("side-problems").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for (path, diags) in &files {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let dir = path.strip_prefix(&root).ok().and_then(|p| p.parent()).map(|d| d.display().to_string()).unwrap_or_default();
                let errors = diags.iter().filter(|d| d.severity == Severity::Error).count();
                let badge = if errors > 0 { (errors.to_string(), theme::DANGER) } else { (diags.len().to_string(), theme::WARNING) };
                let mut row = Self::side_row(ctx, ui, 0.0, Some(icons::file_icon(&name)), &name, &dir, Some((&badge.0, badge.1)), false);
                if let Some(hint) = heat.get(*path).copied().and_then(crate::heat::hint) {
                    row = row.on_hover_text(hint);
                }
                if row.clicked() {
                    open = Some(((*path).clone(), None));
                }
                let mut sorted = diags.clone();
                sorted.sort_by_key(|d| (std::cmp::Reverse(d.severity), d.line, d.col));
                for d in sorted.iter().take(50) {
                    if skip_row(ui) {
                        continue;
                    }
                    let msg = d.message.lines().next().unwrap_or("");
                    let icon = if d.severity == Severity::Error { Icon::IjProblems } else { Icon::Warning };
                    // La pastille dans le retrait, le texte 6 px après elle.
                    let resp = Self::side_row(ctx, ui, 36.0, None, msg, &format!("{}", d.line + 1), None, false);
                    let p = pos2(resp.rect.min.x + 37.0, resp.rect.center().y);
                    crate::diagview::badge(ui.painter(), p, 10.0, d.severity);
                    let _ = icon;
                    if resp.clicked() {
                        open = Some(((*path).clone(), Some((d.line, d.col))));
                    }
                    if let Some(pos) = resp.hover_pos() {
                        crate::diagview::card(ui, pos + vec2(0.0, 12.0), &[*d]);
                    }
                    // Les étapes du chemin du problème, sous lui : un clic y mène.
                    for (k, r) in d.related.iter().take(8).enumerate() {
                        if skip_row(ui) {
                            continue;
                        }
                        let label = format!("{}. {}", k + 1, r.label.replace('`', ""));
                        let step = Self::side_row(ctx, ui, 52.0, None, &label, &crate::diagview::step_place(r), None, false);
                        if step.clicked() {
                            open = Some((r.file(path).to_path_buf(), Some((r.line, r.col))));
                        }
                    }
                    // Clic droit : la gravité de cette inspection.
                    if let Some(code) = crate::suppress::code_of(d) {
                        resp.context_menu(|ui| {
                            let (g, p, def) = inspectlevel::levels_for(&self.settings, &root, code, d.severity);
                            if let Some(pick) = inspectlevel::level_menu(ui, code, &g, p.as_deref(), &def) {
                                level_pick = Some(pick);
                            }
                        });
                    }
                }
            }
            ui.add_space(12.0);
        });
        if let Some((p, at)) = open {
            self.open(ctx, &p, at);
        }
        if let Some(p) = level_pick {
            self.set_inspection_level(ctx, &p);
        }
    }

    /// Ouvre (ou rafraîchit) l'onglet de comparaison d'un fichier avec sa version git (HEAD).
    fn open_diff(&mut self, ctx: &egui::Context, path: &Path) {
        let _ = ctx;
        let top = git_toplevel(&self.root).unwrap_or_else(|| self.root.clone());
        let rel = path.strip_prefix(&top).unwrap_or(path).to_path_buf();
        let current = self.tabs.iter().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path) => Some(e.doc.rope.to_string()),
            _ => None,
        });
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // git show, la lecture du fichier et la comparaison : sur un autre fil (un gros fichier
        // y passe un tiers de seconde).
        let file = path.to_path_buf();
        let tab = DiffTab::new_loading(format!("{name} ↔ HEAD"), path.to_path_buf(), Language::from_path(path), move || {
            let head = crate::platform::command("git")
                .arg("-C")
                .arg(&top)
                .arg("show")
                .arg(format!("HEAD:{}", rel.display()))
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
            let current = current.or_else(|| std::fs::read_to_string(&file).ok());
            let left_label = if head.is_some() { "HEAD".to_string() } else { t("absent de HEAD").to_string() };
            let right_label = if current.is_some() { t("copie de travail").to_string() } else { t("supprimé").to_string() };
            (left_label, head.unwrap_or_default(), right_label, current.unwrap_or_default())
        });
        let existing = self.tabs.iter().position(|t| matches!(t, Tab::Diff(d) if d.path == path));
        match existing {
            Some(i) => {
                self.tabs[i] = Tab::Diff(Box::new(tab));
                self.active = i;
            }
            None => {
                let at = (self.active + 1).min(self.tabs.len());
                self.insert_tab(at, Tab::Diff(Box::new(tab)));
                self.active = at;
            }
        }
    }

    /// Reprend un bloc de gauche (HEAD) dans le fichier : dans son onglet s'il est ouvert (Ctrl-Z
    /// possible), sinon sur le disque.
    fn take_block(&mut self, ctx: &egui::Context, tab_index: usize, block: usize) {
        let Some(Tab::Diff(d)) = self.tabs.get(tab_index) else {
            return;
        };
        let Some(new_text) = d.taken(block) else {
            return;
        };
        let path = d.path.clone();
        let open = self.tabs.iter_mut().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()) => Some(e),
            _ => None,
        });
        let ok = match open {
            Some(e) => {
                let len = e.doc.rope.len_chars();
                e.doc.seal_history();
                e.doc.apply(vec![(0..len, new_text.clone())], Kind::Other);
                e.doc.seal_history();
                self.message = Some((t("Bloc repris dans l'onglet du fichier (non enregistré, Ctrl-Z possible)").into(), false));
                true
            }
            None => match std::fs::write(&path, &new_text) {
                Ok(()) => {
                    self.message = Some((tr!("Bloc repris dans {}", path.display()), false));
                    true
                }
                Err(e) => {
                    self.message = Some((tr!("Échec de l'écriture de {} : {}", path.display(), e), true));
                    false
                }
            },
        };
        if ok && let Some(Tab::Diff(d)) = self.tabs.get_mut(tab_index) {
            d.set_right(&new_text);
        }
        self.refresh_git(ctx);
    }

    /// ← dans une comparaison de deux fichiers : le bloc de droite copié dans le fichier de gauche.
    fn take_block_left(&mut self, ctx: &egui::Context, tab_index: usize, block: usize) {
        let Some(Tab::Diff(d)) = self.tabs.get(tab_index) else { return };
        let (Some(path), Some(new_text)) = (d.left_path.clone(), d.taken_left(block)) else { return };
        let open = self.tabs.iter_mut().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()) => Some(e),
            _ => None,
        });
        let ok = match open {
            Some(e) => {
                let len = e.doc.rope.len_chars();
                e.doc.seal_history();
                e.doc.apply(vec![(0..len, new_text.clone())], Kind::Other);
                e.doc.seal_history();
                self.message = Some((t("Bloc copié dans l'onglet du fichier de gauche (non enregistré, Ctrl-Z possible)").into(), false));
                true
            }
            None => match std::fs::write(&path, &new_text) {
                Ok(()) => {
                    self.message = Some((tr!("Bloc copié dans {}", path.display()), false));
                    true
                }
                Err(e) => {
                    self.message = Some((tr!("Échec de l'écriture de {} : {}", path.display(), e), true));
                    false
                }
            },
        };
        if ok && let Some(Tab::Diff(d)) = self.tabs.get_mut(tab_index) {
            d.set_left(&new_text);
        }
        self.refresh_git(ctx);
    }

    /// Ouvre la résolution des conflits d'un fichier (marqueurs `<<<<<<<` dans le fichier).
    fn open_merge(&mut self, path: &Path) {
        if let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Merge(m) if m.path == path)) {
            self.active = i;
            return;
        }
        let text = self
            .tabs
            .iter()
            .find_map(|t| match t {
                Tab::Editor(e) if e.doc.path.as_deref() == Some(path) => Some(e.doc.rope.to_string()),
                _ => None,
            })
            .or_else(|| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        let tab = crate::mergeview::MergeTab::new(path.to_path_buf(), &text);
        if tab.remaining() == 0 {
            self.message = Some((t("Pas de marqueur de conflit dans ce fichier : ouvrez-le pour choisir la version à garder").into(), true));
            return;
        }
        let at = (self.active + 1).min(self.tabs.len());
        self.insert_tab(at, Tab::Merge(Box::new(tab)));
        self.active = at;
    }

    /// Compare un fichier choisi (à gauche, modifiable) avec le fichier actif (à droite).
    fn compare_files(&mut self, left: &Path) {
        let Some(right) = self.tabs.get(self.active).and_then(|t| match t {
            Tab::Editor(e) => e.doc.path.clone(),
            _ => None,
        }) else {
            self.message = Some((t("Ouvrez d'abord le fichier à comparer").into(), true));
            return;
        };
        self.compare_pair(left, &right);
    }

    /// Les deux fichiers dans l'onglet de comparaison : le gauche, à gauche, le droit, à droite.
    fn compare_pair(&mut self, left: &Path, right: &Path) {
        let right = right.to_path_buf();
        let text_of = |p: &Path| {
            self.tabs
                .iter()
                .find_map(|t| match t {
                    Tab::Editor(e) if e.doc.path.as_deref() == Some(p) => Some(e.doc.rope.to_string()),
                    _ => None,
                })
                .or_else(|| std::fs::read_to_string(p).ok())
                .unwrap_or_default()
        };
        let (lt, rt) = (text_of(left), text_of(&right));
        let rel = |p: &Path| p.strip_prefix(&self.root).unwrap_or(p).display().to_string();
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut tab = DiffTab::new(format!("{} ↔ {}", name(left), name(&right)), right.clone(), rel(left), &lt, rel(&right), &rt, Language::from_path(&right));
        tab.left_path = Some(left.to_path_buf());
        let at = (self.active + 1).min(self.tabs.len());
        self.insert_tab(at, Tab::Diff(Box::new(tab)));
        self.active = at;
    }

    /// Un onglet de comparaison de dossiers ; les dossiers manquants sont demandés.
    fn compare_folders(&mut self, ctx: &egui::Context, left: Option<PathBuf>) {
        let tab = crate::folderview::FolderTab::new(ctx, left, None);
        let at = (self.active + 1).min(self.tabs.len());
        self.insert_tab(at, Tab::Folder(Box::new(tab)));
        self.active = at;
    }

    /// Couleur git de chaque chemin de l'explorateur (les dossiers prennent celle de leurs
    /// fichiers modifiés), recalculée quand `git status` change.
    /// Les couleurs git de l'explorateur, calculées sur le fil de `git status` (des milliers de
    /// fichiers modifiés coûtaient une image de 15 ms à chaque relecture) : reprises ici.
    fn refresh_git_marks(&mut self) {
        let status = self.git_status.lock().unwrap();
        let Some(st) = status.as_ref() else { return };
        if st.read != self.git_marks.0 {
            self.git_marks = (st.read, st.marks.clone());
        }
    }

    /// Un analyseur signale une erreur de syntaxe dans `path` (le fichier en rouge dans
    /// l'explorateur) : relevé une fois par génération des diagnostics, au lieu de parcourir
    /// ses diagnostics à chaque image.
    fn tree_broken(&mut self, path: &Path) -> bool {
        let Some(m) = self.tool_diags.get(path) else { return false };
        if let Some(b) = self.tree_broken.1.get(path) {
            return *b;
        }
        let b = m.values().flatten().any(crate::editor::Diagnostic::breaks_loading);
        self.tree_broken.1.insert(path.to_path_buf(), b);
        b
    }

    fn tree_rows(&mut self, ui: &mut Ui, dir: &Path, depth: usize, active: Option<&Path>, open: &mut Option<PathBuf>) {
        const ROW: f32 = 26.0;
        const INDENT: f32 = 16.0;
        // Ouvrir un fichier déplie tous ses dossiers : une arborescence de milliers de niveaux
        // ferait déborder la pile (une récursion par niveau). Au-delà, rien n'est montré.
        const MAX_DEPTH: usize = 200;
        if depth > MAX_DEPTH {
            return;
        }
        let Some(entries) = self.tree.children_soon(ui.ctx(), dir) else {
            // En cours de lecture : son fil demandera l'image.
            if !self.tree.reading.contains_key(dir) {
                ui.ctx().request_repaint();
            }
            return;
        };
        let top = ui.cursor().min.y;
        let gap = ui.spacing().item_spacing.y;
        for (path, is_dir) in entries.iter() {
            let is_dir = *is_dir;
            if self.hide_excluded && self.excluded.contains(path) {
                continue;
            }
            let expanded = is_dir && self.tree.expanded.contains(path);
            // Hors de la vue : seulement la place de la ligne (ni dessin, ni bulle, ni menu ; une
            // ligne cachée ne se clique pas), et les dossiers dépliés dessous. Des dizaines de
            // milliers de lignes dépliées ne coûtent ainsi presque rien.
            if !ui.is_rect_visible(Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), ROW))) {
                if self.tree_reveal.as_ref() == Some(path) {
                    ui.scroll_to_rect(Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), ROW)), Some(egui::Align::Center));
                    self.tree_reveal = None;
                    self.tree_flash = Some((path.clone(), Instant::now()));
                    ui.ctx().request_repaint();
                }
                ui.add_space(ROW + gap);
                if expanded {
                    // Tout le dossier déplié hors de la vue (et rien à y montrer) : sa place
                    // d'un bloc, sans parcourir ses lignes.
                    let below = if self.tree_reveal.as_ref().is_some_and(|r| r.starts_with(path)) {
                        None
                    } else {
                        let state = (self.tree.expanded.generation(), self.tree.children.generation(), self.excluded.generation(), self.hide_excluded);
                        let hidden: &[PathBuf] = if self.hide_excluded { &self.excluded } else { &[] };
                        self.tree.rows_below(path, depth + 1, hidden, state)
                    };
                    match below {
                        Some(n) if !ui.is_rect_visible(Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), n as f32 * (ROW + gap)))) => ui.add_space(n as f32 * (ROW + gap)),
                        _ => self.tree_rows(ui, path, depth + 1, active, open),
                    }
                }
                continue;
            }
            let path = path.clone();
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
            if self.tree_reveal.as_ref() == Some(&path) {
                resp.scroll_to_me(Some(egui::Align::Center));
                self.tree_reveal = None;
                self.tree_flash = Some((path.clone(), Instant::now()));
            }
            // Montré depuis le fil d'Ariane : un liseré qui s'efface en une seconde et demie.
            if let Some((p, at)) = &self.tree_flash
                && *p == path
            {
                let k = 1.0 - at.elapsed().as_secs_f32() / 1.5;
                if k > 0.0 {
                    // Au-dessus de la ligne (son fond, celui du fichier actif, le couvrirait).
                    let top = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Middle, egui::Id::unique("tree-flash"))).with_clip_rect(ui.clip_rect());
                    top.rect(rect.shrink2(vec2(4.0, 0.0)), 6.0, widgets::alpha(theme::ACCENT, 0.18 * k), Stroke::new(1.5, widgets::alpha(theme::ACCENT_TEXT, k)), egui::StrokeKind::Inside);
                    ui.ctx().request_repaint();
                } else {
                    self.tree_flash = None;
                }
            }
            let selected = self.tree_sel.contains(&path);
            {
                let painter = ui.painter();
                let is_active = active == Some(path.as_path());
                let h = widgets::ease(ui.ctx(), resp.id, resp.hovered());
                let fill_r = rect.shrink2(vec2(4.0, 0.0));
                if selected && self.tree_sel.len() > 1 {
                    painter.rect(fill_r, 6.0, theme::mix(theme::FIELD, theme::ACCENT, 0.28), Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.45)), egui::StrokeKind::Inside);
                } else if is_active {
                    painter.rect_filled(fill_r, 6.0, theme::mix(theme::FIELD, theme::ACCENT, 0.2));
                } else if h > 0.0 {
                    painter.rect_filled(fill_r, 6.0, theme::RAISE.gamma_multiply(h));
                }
                let cy = rect.center().y;
                let x = rect.left() + 10.0 + depth as f32 * INDENT;
                // Rouge seulement pour un fichier qui ne peut pas tourner du tout (syntaxe, ou
                // erreur fatale de PHP dès son chargement) : les erreurs qui ne surviennent qu'à
                // l'appel d'une fonction restent dans le code.
                let errors = !is_dir && (self.tree_broken_tabs.contains(&path) || self.tree_broken(&path));
                if is_dir {
                    let chevron = if expanded { Icon::ChevronDown } else { Icon::ChevronRight };
                    icons::paint(painter, chevron, Rect::from_center_size(pos2(x + 6.0, cy), vec2(12.0, 12.0)), theme::mix(theme::DECOR, theme::TEXT, h));
                    let icon = if expanded { Icon::IjFolderOpen } else { Icon::IjFolder };
                    icons::paint_color(painter, icon, Rect::from_min_size(pos2(x + 16.0, cy - 8.0), vec2(16.0, 16.0)));
                } else {
                    icons::paint_color(painter, icons::file_icon(&name), Rect::from_min_size(pos2(x + 16.0, cy - 8.0), vec2(16.0, 16.0)));
                }
                let git = self.git_marks.1.get(&path).copied();
                let is_excluded = is_dir && self.excluded.contains(&path);
                let color = if is_excluded {
                    theme::mix(theme::WARNING, theme::FAINT, 0.45)
                } else if errors {
                    theme::DANGER
                } else if let Some(c) = git {
                    if is_active { c } else { theme::mix(c, theme::TEXT, 0.12 * h) }
                } else if is_active || is_dir {
                    theme::TEXT
                } else if name.starts_with('.') {
                    theme::FAINT
                } else {
                    theme::mix(theme::MUTED, theme::TEXT, 0.55 + 0.45 * h)
                };
                let font = if is_active { widgets::medium(13.0) } else { FontId::proportional(13.0) };
                let mut job = egui::text::LayoutJob::simple_singleline(name.clone(), font, color);
                job.wrap = egui::text::TextWrapping { max_width: (rect.right() - x - 48.0).max(20.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                let g = painter.layout_job(job);
                let name_end = x + 40.0 + g.size().x;
                painter.galley(pos2(x + 40.0, widgets::snap(ui.ctx(), cy - g.size().y / 2.0)), g, color);
                if errors {
                    painter.circle_filled(pos2(rect.right() - 14.0, cy), 3.0, theme::DANGER);
                }
                if is_excluded {
                    // Le nom passe d'abord : la mention prend la place qui reste, tronquée (…),
                    // et disparaît s'il n'en reste presque pas.
                    let room = rect.right() - 12.0 - (name_end + 8.0);
                    if room >= 14.0 {
                        let mut job = egui::text::LayoutJob::simple_singleline(t("exclu").to_string(), FontId::proportional(11.0), theme::FAINT);
                        job.wrap = egui::text::TextWrapping { max_width: room, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                        let l = painter.layout_job(job);
                        painter.galley(pos2(rect.right() - 12.0 - l.size().x, widgets::snap(ui.ctx(), cy - l.size().y / 2.0)), l, theme::FAINT);
                    }
                }
            }
            let mods = ui.input(|i| i.modifiers);
            if resp.clicked() && (mods.command || mods.shift) {
                // Sélection multiple : Ctrl-clic ajoute ou retire, Maj-clic prend la plage.
                if mods.shift {
                    // Résolue après le parcours : l'ancre peut être plus bas.
                    self.tree_pending_range = Some(path.clone());
                } else if let Some(i) = self.tree_sel.iter().position(|p| *p == path) {
                    self.tree_sel.remove(i);
                } else {
                    if self.tree_sel.is_empty()
                        && let Some(a) = active
                    {
                        self.tree_sel.push(a.to_path_buf());
                    }
                    self.tree_sel.push(path.clone());
                    self.tree_anchor = Some(path.clone());
                }
            } else if resp.clicked() {
                self.tree_sel = vec![path.clone()];
                self.tree_anchor = Some(path.clone());
                if is_dir {
                    if expanded {
                        self.tree.expanded.remove(&path);
                    } else {
                        self.tree.expanded.insert(path.clone());
                        self.tree.forget(&path); // relu à chaque dépliage
                    }
                } else {
                    *open = Some(path.clone());
                }
            }
            let resp = widgets::tip(resp, || path.strip_prefix(&self.root).unwrap_or(&path).display().to_string());
            if resp.secondary_clicked() && !self.tree_sel.contains(&path) {
                self.tree_sel = vec![path.clone()];
                self.tree_anchor = Some(path.clone());
            }
            // Ce que vise « Supprimer » : la sélection si la ligne en fait partie.
            let targets = if self.tree_sel.len() > 1 && self.tree_sel.contains(&path) { self.tree_sel.clone() } else { vec![path.clone()] };
            let mut delete = false;
            let mut git_op = None;
            let mut copied = None;
            if is_dir {
                let mut toggle = false;
                let mut compare = false;
                let excluded_now = self.excluded.contains(&path);
                let mut deploy_op = None;
                resp.context_menu(|ui| {
                    widgets::width(ui, 360.0);
                    if widgets::Item::new(t("Comparer avec un dossier…")).icon(Some(Icon::Compare)).show(ui).clicked() {
                        compare = true;
                        ui.close();
                    }
                    git_op = self.git_menu(ui, &path, true);
                    deploy_op = self.deploy_menu(ui, &path, true);
                    widgets::sep(ui);
                    copied = copy_path_items(ui, &path, &self.root);
                    let (label, icon) = if excluded_now { (t("Ne plus exclure"), Icon::Eye) } else { (t("Exclure de la recherche"), Icon::EyeOff) };
                    if widgets::Item::new(label).icon(Some(icon)).show(ui).clicked() {
                        toggle = true;
                        ui.close();
                    }
                    widgets::sep(ui);
                    if delete_item(ui, targets.len()) {
                        delete = true;
                        ui.close();
                    }
                });
                if let Some(op) = deploy_op {
                    self.deploy_request = Some((op, path.clone()));
                }
                if compare {
                    self.compare_folders(&ui.ctx().clone(), Some(path.clone()));
                }
                if toggle {
                    if excluded_now {
                        self.excluded.retain(|d| d != &path);
                    } else {
                        self.excluded.push(path.clone());
                    }
                    self.save_session();
                    // L'index suit : les fichiers inchangés sont repris du cache.
                    self.indexer.start(Some(&ui.ctx().clone()), &self.root, &self.settings, &self.excluded, true);
                }
            }
            let sheet = !is_dir && crate::sheet::is_table(&path);
            if !is_dir {
                let mut safe_delete = false;
                let mut pick = None;
                let mut hex_pick = false;
                let mut deploy_op = None;
                let mut checks_pick = None;
                resp.context_menu(|ui| {
                    widgets::width(ui, 300.0);
                    if sheet && widgets::Item::new(t("Ouvrir comme texte")).icon(Some(Icon::File)).show(ui).clicked() {
                        pick = Some(true);
                        ui.close();
                    }
                    if widgets::Item::new(t("Ouvrir dans l'éditeur hexa")).icon(Some(Icon::Code)).show(ui).clicked() {
                        hex_pick = true;
                        ui.close();
                    }
                    checks_pick = self.checks_menu(ui, &path);
                    git_op = self.git_menu(ui, &path, false);
                    deploy_op = self.deploy_menu(ui, &path, false);
                    widgets::sep(ui);
                    copied = copy_path_items(ui, &path, &self.root);
                    widgets::sep(ui);
                    if targets.len() == 1 && tenet_core::refactor::supported(Language::from_path(&path)) && widgets::Item::new(t("Suppression sûre…")).icon(Some(Icon::Trash)).show(ui).clicked() {
                        safe_delete = true;
                        ui.close();
                    }
                    if delete_item(ui, targets.len()) {
                        delete = true;
                        ui.close();
                    }
                });
                if safe_delete {
                    self.safe_delete_path(&ui.ctx().clone(), &path);
                }
                if let Some(op) = deploy_op {
                    self.deploy_request = Some((op, path.clone()));
                }
                if hex_pick {
                    self.open_hex(&path);
                }
                if let Some(c) = checks_pick {
                    self.set_file_checks(&path, &c);
                }
                match pick {
                    Some(true) => {
                        self.open_as_text = true;
                        *open = Some(path.clone());
                    }
                    Some(false) => *open = Some(path.clone()),
                    None => {}
                }
            }
            if let Some(c) = copied {
                self.message = Some((tr!("Copié : {}", c), false));
            }
            if let Some(op) = git_op {
                // Ajout, annulation, retrait du suivi : sur toute la sélection.
                let many = if targets.contains(&path) { targets.clone() } else { vec![path.clone()] };
                self.git_file_op(&ui.ctx().clone(), op, &path, &many, is_dir);
            }
            if delete {
                self.overlay = Overlay::DeleteFiles { paths: targets };
            }
            if expanded {
                self.tree_rows(ui, &path, depth + 1, active, open);
            }
        }
        // Ligne guide du niveau : du premier au dernier enfant.
        if depth > 0 {
            let bottom = ui.cursor().min.y;
            let gx = ui.painter().round_to_pixel_center(ui.max_rect().left() + 10.0 + (depth as f32 - 1.0) * INDENT + 6.0);
            ui.painter().vline(gx, top..=bottom - 2.0, Stroke::new(1.0, theme::BORDER));
        }
    }

    // ------------------------------------------------------------------ onglets

    /// La zone d'un éditeur (ou d'un autre onglet) : barres, puis l'onglet actif (`self.active`).
    /// Avec des éditeurs côte à côte, appelée pour chaque groupe ; `focused` : le groupe actif,
    /// le seul qui a la recherche, l'aide aux paramètres et l'IA.
    fn editor_area(&mut self, ctx: &egui::Context, ui: &mut Ui, metrics: &Metrics, focused: bool, area: &mut AreaOut, prof: &mut Option<crate::prof::Frame>) {
        let diags = self.active_diagnostics();
        let is_editor = matches!(self.tabs.get(self.active), Some(Tab::Editor(_)));
        let (git_popup, usages_wanted, inherit_wanted, diag_click, git_pending) = (&mut area.git_popup, &mut area.usages_wanted, &mut area.inherit_wanted, &mut area.diag_click, &mut area.git_pending);
        if is_editor && focused && self.find.open {
            self.find_bar(ui);
        }
        if is_editor {
            self.breadcrumbs(ui);
        }
        if is_editor && focused {
            self.docker_bar(&ctx, ui);
            self.settings_bar(&ctx, ui);
            self.keymap_bar(&ctx, ui);
            if let Some(Tab::Editor(t)) = self.tabs.get(self.active)
                && t.doc.language == Language::Http
            {
                let action = self.http.bar(ui, &t.doc, &self.root);
                self.http_action(&ctx, action);
            }
        }
        crate::prof::mark(prof, "fil d'Ariane+barres");
        let matches = if focused && self.find.open { self.find.cache.as_ref().map(|c| c.2.clone()) } else { None };
        // Noms des paramètres pour les indications : mêmes sources que l'aide aux paramètres,
        // et rien quand plusieurs signatures possibles ne s'accordent pas.
        let names_ctx = match self.tabs.get_mut(self.active) {
            Some(Tab::Editor(t)) if self.settings.inlay_hints => Some((Self::tab_sigs_relaxed(t, &ctx), t.doc.language, Self::rel_path(&self.root, t), self.indexer.current())),
            _ => None,
        };
        crate::prof::mark(prof, "signatures");
        let selection_style = std::env::var("TENET_SELECTION_STYLE").unwrap_or_else(|_| self.settings.selection_style.clone());
        theme::set_selection_style(&selection_style);
        let usage_style = std::env::var("TENET_USAGE_STYLE").unwrap_or_else(|_| self.settings.usage_style.clone());
        // Barre de défilement : la valeur survolée au-dessus de settings.json (aperçu), sinon
        // TENET_SCROLLBAR_STYLE / TENET_SCROLLBAR_RADIUS (captures), sinon les réglages.
        let scrollbar_style = self.scrollbar_style_preview.clone().or_else(|| std::env::var("TENET_SCROLLBAR_STYLE").ok()).unwrap_or_else(|| self.settings.scrollbar_style.clone());
        let scrollbar_radius = crate::editor::scrollbar_radius(std::env::var("TENET_SCROLLBAR_RADIUS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(self.settings.scrollbar_radius));
        let usage_index = self.indexer.current().filter(|_| self.settings.usage_counts);
        crate::prof::mark(prof, "contexte des indications");
        // Les compteurs ne servent qu'aux pastilles et au code inutilisé (PHP, JavaScript) :
        // pastilles masquées, un fichier Python n'a rien à compter (le premier calcul pour un
        // gros fichier de Django occupe tous les cœurs une demi-minute), et un calcul en
        // cours s'arrête.
        let counted = self.settings.usage_counts || matches!(self.tabs.get(self.active), Some(Tab::Editor(t)) if nav::unused_code(t.doc.language).is_some());
        if counted {
            self.update_usage_counts(&ctx);
        } else {
            for tab in &mut self.tabs {
                if let Tab::Editor(e) = tab
                    && e.nav.counts_job.as_ref().is_some_and(|(_, slot, _)| slot.lock().unwrap().is_none())
                {
                    e.nav.counts_job = None;
                }
            }
        }
        crate::prof::mark(prof, "compteurs d'usages");
        self.update_unused();
        crate::prof::mark(prof, "code inutilisé");
        let chips = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) => t.nav.chips.2.clone(),
            _ => Default::default(),
        };
        let usage_of = |line: usize, name: &str| chips.get(&line).copied().unwrap_or_else(|| usage_index.as_ref().map_or(0, |i| i.ref_count(name)));
        let names_of = |call: &tenet_core::signature::CallArgs| -> Option<Vec<String>> {
            let (sigs, lang, path, index) = names_ctx.as_ref()?;
            let entries = crate::docpop::resolve(*lang, &call.name, &call.receiver, sigs, path, index.as_deref());
            let mut it = entries.iter().filter(|e| e.sig.kind != tenet_core::signature::SigKind::Property);
            let first = it.next()?;
            let names: Vec<String> = first.sig.params.iter().filter(|p| !p.variadic).map(|p| p.name.trim_start_matches('$').to_string()).collect();
            let same = |e: &crate::docpop::Entry| e.sig.params.iter().filter(|p| !p.variadic).map(|p| p.name.trim_start_matches('$')).eq(names.iter().map(String::as_str));
            (!names.is_empty() && it.all(same)).then_some(names)
        };
        crate::prof::mark(prof, "contexte des indications");
        let mut debug_marks: (bool, Vec<(usize, crate::editor::BreakMark)>, Option<usize>, Vec<(usize, String)>) = (false, Vec::new(), None, Vec::new());
        if let Some(Tab::Editor(t)) = self.tabs.get(self.active)
            && let Some(path) = t.doc.path.clone()
            && crate::debug::debuggable(&path)
            && t.doc.simplified.is_none()
        {
            let v = t.doc.version();
            if self.bp_seen.0.as_ref() != Some(&path) || self.bp_seen.1 != v {
                let n = t.doc.len_lines();
                if crate::debug::relocate(&mut self.breakpoints, &path, n, |l| t.doc.line_text(l).into_owned()) {
                    let list: Vec<crate::debug::Breakpoint> = self.breakpoints.iter().filter(|b| b.path == path).cloned().collect();
                    self.debugger.send(crate::debug::session::Order::Breakpoints(path.clone(), list));
                }
                self.bp_seen = (Some(path.clone()), v);
            }
            use crate::editor::BreakMark;
            let marks = self
                .breakpoints
                .iter()
                .filter(|b| b.path == path)
                .map(|b| {
                    let m = if b.disabled {
                        BreakMark::Disabled
                    } else if self.debugger.rejected(&path, b.line).is_some() {
                        BreakMark::Rejected
                    } else if !b.condition.trim().is_empty() || !b.log.trim().is_empty() {
                        BreakMark::Conditional
                    } else {
                        BreakMark::Normal
                    };
                    (b.line, m)
                })
                .collect();
            let exec = self.debugger.exec_line(&path);
            let inline = if exec.is_some() { self.debugger.inline_values(&path, |l| (l < t.doc.len_lines()).then(|| t.doc.line_text(l).into_owned())) } else { Vec::new() };
            debug_marks = (true, marks, exec, inline);
        }
        let (bookmark_lines, blame_lines) = match self.tabs.get_mut(self.active) {
            Some(Tab::Editor(t)) => {
                let marks = Self::bookmark_lines(&mut self.bookmarks, &mut self.numbered, t);
                let mut blame = None;
                t.doc.surround = self.settings.surround_selection;
                if t.git_base.is_none()
                    && let Some(p) = &t.doc.path
                {
                    t.git_base = Some(git_base(&ctx, p));
                }
                let base = t.git_base.as_ref().and_then(|b| b.lock().unwrap().clone()).flatten();
                // Un calcul fini sur l'autre fil : adopté.
                let arrived = t.git_job.as_ref().and_then(|(v, slot)| slot.lock().unwrap().take().map(|c| (*v, c)));
                if let Some((v, changes)) = arrived {
                    t.git_changes = (v, changes, Some(Instant::now()));
                    t.git_job = None;
                }
                match base {
                    Some(_) if t.git_job.is_some() => ctx.request_repaint_after(Duration::from_millis(30)),
                    Some(base) if t.git_changes.0 != t.doc.version() => {
                        // Recalcul à chaque modification, sur un autre fil dès quelques
                        // centaines de lignes (3 000 lignes : 1,5 ms par touche sur le fil de
                        // l'interface), comme Zed calcule ses différences en tâche de fond ; un
                        // seul calcul à la fois, la frappe suivante prend le résultat suivant.
                        // Espacé sur les gros fichiers (80 000 lignes dont un tiers changé :
                        // des secondes).
                        let lines = t.doc.len_lines();
                        let (small, big) = (lines <= 400, lines > 4000);
                        if small {
                            // Les lignes empruntées au texte (une copie seulement pour celles à cheval
                            // sur deux morceaux de la corde).
                            let changes = crate::prof::time("gouttière git : différences", || git_line_changes(&base, &t.doc.rope));
                            t.git_changes = (t.doc.version(), changes, Some(Instant::now()));
                        } else if !big || t.git_changes.2.is_none_or(|at| at.elapsed() > Duration::from_millis(250)) {
                            let slot: Arc<Mutex<Option<Vec<tenet_core::diff::LineChange>>>> = Default::default();
                            let (out, rope, ctx) = (slot.clone(), t.doc.rope.clone(), ctx.clone());
                            std::thread::spawn(move || {
                                let changes = git_line_changes(&base, &rope);
                                *out.lock().unwrap() = Some(changes);
                                // Adoptées avant le dessin de l'éditeur : une image suffit.
                                crate::platform::wake_once(&ctx);
                            });
                            t.git_job = Some((t.doc.version(), slot));
                        } else {
                            ctx.request_repaint_after(Duration::from_millis(260));
                        }
                    }
                    Some(_) => {}
                    None => t.git_changes.1.clear(),
                }
                let mut done = false;
                if let Some(slot) = &t.blame {
                    match slot.lock().unwrap().as_ref() {
                        Some(Ok(lines)) => {
                            t.blame_shown.0 = Some(lines.clone());
                            done = true;
                        }
                        Some(Err(e)) => self.message = Some((tr!("git blame : {}", e), true)),
                        None => {}
                    }
                    blame = t.blame_shown.0.clone();
                }
                // Le texte a changé depuis : nouvelle annotation, sur le texte en cours.
                if done && t.blame_shown.1 != t.doc.version() {
                    let wait = Duration::from_millis(400).saturating_sub(t.blame_shown.2.elapsed());
                    if wait.is_zero() {
                        if let Some(p) = t.doc.path.clone() {
                            let contents = t.doc.is_dirty().then(|| t.doc.rope.to_string());
                            t.blame = Some(crate::history::blame(&ctx, &self.root, &p, contents));
                            t.blame_shown.1 = t.doc.version();
                            t.blame_shown.2 = Instant::now();
                        }
                    } else {
                        ctx.request_repaint_after(wait);
                    }
                }
                if matches!(t.blame.as_ref().map(|s| s.lock().unwrap().as_ref().map(|r| r.is_err())), Some(Some(true))) {
                    t.blame = None;
                }
                (marks, blame)
            }
            _ => ((Vec::new(), Vec::new()), None),
        };
        crate::prof::mark(prof, "gouttière git+blame");
        let git_changes: Vec<tenet_core::diff::LineChange> = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) => t.git_changes.1.clone(),
            _ => Vec::new(),
        };
        let blocked = !matches!(self.overlay, Overlay::None) || self.deploy_win.open || self.about.open || self.tools_win.open || self.secaudit.open;
        self.update_inherit(&ctx);
        if focused {
            self.track_edits();
        }
        crate::prof::mark(prof, "héritage+suivi");
        let inherit_marks = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) => t.nav.inherit.2.clone(),
            _ => Default::default(),
        };
        let mut http_lines = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) if t.doc.language == Language::Http => self.http.run_lines(&t.doc),
            _ => Vec::new(),
        };
        // package.json, composer.json, Makefile : un ▶ devant chaque script.
        if let Some(Tab::Editor(t)) = self.tabs.get(self.active)
            && let Some(path) = t.doc.path.as_ref().filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| matches!(n, "package.json" | "composer.json" | "Makefile" | "makefile" | "GNUmakefile")))
            && t.doc.simplified.is_none()
        {
            let version = t.doc.version();
            if self.script_marks.0 != version || self.script_marks.1.as_ref() != Some(path) {
                let text = t.doc.rope.to_string();
                self.script_marks = (version, Some(path.clone()), crate::scripts::scripts_in(path, &text, &self.root));
            }
            http_lines.extend(self.script_marks.2.iter().map(|s| s.line));
            http_lines.dedup();
        }
        // Tests : ▶ / ✓ / ✗ des classes et méthodes de test (texte relu au plus toutes les 300 ms).
        let (test_marks, test_states) = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) if t.doc.path.as_deref().is_some_and(crate::testrun::candidate) => {
                let path = t.doc.path.clone().unwrap_or_default();
                let marks = self.tests.marks(&ctx, &path, t.doc.text_version(), &t.doc.rope);
                let states = self.tests.states(&path, &marks);
                (marks, states)
            }
            _ => (Vec::new(), Vec::new()),
        };
        // keymap.json : ↺ devant les lignes changées.
        let revert_lines = self.keymap_marks();
        crate::prof::mark(prof, "marques de tests+scripts");
        let mut script_click: Option<crate::scripts::Script> = None;
        let mut multi_actions: Vec<crate::multibuffer::Action> = Vec::new();
        let mut peek_actions: Vec<crate::multibuffer::Action> = Vec::new();
        let mut bp_click: Option<(PathBuf, usize, Option<egui::Pos2>)> = None;
        // Mode simplifié (fichier minifié, imbriqué à l'extrême, énorme) : texte brut, sans
        // les aides qui lisent la structure ou tout le texte.
        let simple = matches!(self.tabs.get(self.active), Some(Tab::Editor(t)) if t.doc.simplified.is_some());
        // L'encart : sa place dans le texte, et Échap s'il n'a pas d'autre usage.
        let editor_rect = ui.available_rect_before_wrap();
        self.reserve_peek(metrics, editor_rect.height());
        let peek_escape = !blocked && self.escape_closes_peek(&ctx);
        let opts = ViewOptions {
            tests: &test_states,
            revert_lines: &revert_lines,
            blocked,
            git_changes: &git_changes,
            separators: self.settings.method_separators && !simple,
            rainbow_brackets: self.settings.rainbow_brackets && !simple,
            diagnostics: &diags,
            loud_weak: self.diag_level() == crate::diagfilter::Level::All,
            smooth_scroll: self.settings.smooth_scroll,
            wheel_lines: self.settings.wheel_lines,
            current_member: self.settings.highlight_current_method && !simple,
            hover_docs: self.settings.hover_docs && !simple && focused,
            member_bg: theme::member_bg(&self.settings.method_background),
            member_bar: match self.settings.method_border.as_str() {
                "none" => crate::editor::MemberBar::None,
                "dotted" => crate::editor::MemberBar::Dotted,
                _ => crate::editor::MemberBar::Thin,
            },
            trackpad_speed: self.settings.trackpad_speed.clamp(0.2, 10.0),
            trackpad_inertia: self.settings.trackpad_inertia,
            usages: self.settings.highlight_usages && !simple,
            usage_style: &usage_style,
            scrollbar_style: &scrollbar_style,
            scrollbar_radius,
            selection_style: &selection_style,
            semantic_marks: self.settings.semantic_marks && !simple,
            sql_marker: self.settings.sql_marker && !simple,
            sql_db: self.sql_db.as_ref().map(|d| (d.database.as_str(), d.state())),
            bookmarks: &bookmark_lines.0,
            numbered: &bookmark_lines.1,
            run_lines: &http_lines,
            blame: blame_lines.as_deref().map(|v| v.as_slice()),
            param_names: (names_ctx.is_some() && !simple).then_some(&names_of as &dyn Fn(&tenet_core::signature::CallArgs) -> Option<Vec<String>>),
            // L'index relu (fin de l'indexation, fichier enregistré) : d'autres noms possibles.
            hints_epoch: names_ctx.as_ref().and_then(|c| c.3.as_ref()).map_or(0, |i| Arc::as_ptr(i) as usize as u64),
            usage_count: (usage_index.is_some() && !simple).then_some(&usage_of as &dyn Fn(usize, &str) -> u32),
            inherit: &inherit_marks,
            debuggable: debug_marks.0,
            breakpoints: &debug_marks.1,
            exec_line: debug_marks.2,
            inline_values: &debug_marks.3,
            debugging: self.debugger.active(),
            debug_hover: debug_marks.0 && self.settings.debug_hover_values && self.debugger.paused(),
            debug_card: self.debugger.hover.as_ref().map_or(Rect::NOTHING, |h| h.rect),
            sticky_lines: if self.settings.sticky_scroll && !simple { self.settings.sticky_scroll_max_lines.min(20) } else { 0 },
            minimap: self.settings.minimap.then(|| (self.settings.minimap_width as f32, crate::editor::minimap::Render::parse(&self.settings.minimap_render))),
        };
        // L'éditeur hexa a le clavier sauf terminal, bases de données ou fenêtre ouverte.
        let code_size = theme::code_size(self.settings.code_font_size);
        let hex_keys = !self.term_focused && !self.db_mode && matches!(self.overlay, Overlay::None);
        match self.tabs.get_mut(self.active) {
            Some(Tab::Editor(t)) => {
                if !t.linted
                    && t.doc.simplified.is_none()
                    && let Some(p) = t.doc.path.clone()
                {
                    t.linted = true;
                    let text = t.doc.rope.to_string();
                    self.linter.request(&ctx, &self.root, &p, t.doc.language, &text, Trigger::Save, &self.settings);
                    self.magod.text(&p, &text);
                }
                let index = self.indexer.current();
                if focused {
                    if let Some((head, open)) = Self::update_param_popup(t, &ctx, &self.root, index.as_deref(), self.settings.parameter_hints, false)
                        && let Some(p) = t.doc.path.clone()
                    {
                        self.lsp.signature_help(&ctx, &p, &t.doc, head, open);
                    }
                }
                crate::prof::mark(prof, "aide aux paramètres");
                // Pas dans settings.json : les propositions gênent la saisie des clés.
                let in_settings = t.doc.path.is_some() && t.doc.path.as_deref() == crate::settings::path().as_deref();
                if in_settings {
                    t.view.ghost = None;
                }
                if focused && self.settings.ai_completion && !in_settings && !simple {
                    let ai = self.ai.get_or_insert_with(|| crate::ai::Ai::new(&ctx, &self.settings));
                    let rel = Self::rel_path(&self.root, t);
                    Self::update_ai(&ctx, ai, t, &self.settings, rel);
                    if let Some(p) = ai.take_problem() {
                        self.message = Some((p, true));
                    }
                }
                t.view.find_matches = matches.unwrap_or_default();
                crate::prof::mark(prof, "avant l'éditeur");
                if let Some(h) = &mut t.timeline {
                    // Frise d'historique : en bas ; au-dessus, l'éditeur, ou la version passée choisie.
                    let full = ui.available_rect_before_wrap();
                    let strip = Rect::from_min_max(pos2(full.min.x, full.max.y - crate::historyview::STRIP_H), full.max);
                    let above = Rect::from_min_max(full.min, pos2(full.max.x, strip.top()));
                    h.anchor = t.doc.vrow_to_line((t.view.scroll_y() / metrics.line_h).max(0.0) as usize).0 as f32;
                    h.strip(ui, strip);
                    if h.past() && h.live_version != t.doc.version() {
                        h.set_current(&t.doc.rope.to_string(), t.doc.version());
                    }
                    if h.past() {
                        h.body(ui, &metrics, self.settings.smooth_scroll, above);
                    } else {
                        let mut eui = ui.new_child(egui::UiBuilder::new().max_rect(above).layout(*ui.layout()));
                        crate::mdview::show(&mut eui, &mut t.view, &mut t.doc, &metrics, &opts);
                    }
                    ui.advance_cursor_after_rect(full);
                } else {
                    crate::mdview::show(ui, &mut t.view, &mut t.doc, &metrics, &opts);
                }
                crate::prof::mark(prof, "éditeur");
                // Débogueur : la valeur au survol, sous le mot et en tête de la documentation ;
                // elle s'en va quand la souris quitte le mot et la carte.
                if let Some(h) = &self.debugger.hover {
                    let over_card = ctx.pointer_hover_pos().is_some_and(|p| h.rect.expand(6.0).contains(p));
                    let on_word = t.view.hovered().is_some_and(|p| h.range.contains(&p) || p == h.range.end);
                    let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
                    if t.doc.path.as_ref() != Some(&h.path) || escape || !(over_card || on_word) {
                        self.debugger.hover = None;
                    }
                }
                t.view.debug_anchor = self.debugger.hover.as_ref().map(|h| h.range.start);
                if self.debugger.hover.is_some()
                    && let Some((at, top)) = t.view.debug_card_at
                {
                    self.debugger.hover_ui(&ctx, at, top, ui.clip_rect());
                }
                if let Some(pos) = t.view.usages_click.take() {
                    *usages_wanted = Some(pos);
                }
                if let Some(click) = t.view.inherit_click.take() {
                    *inherit_wanted = Some(click);
                }
                // Fichier .http : ▶ de la gouttière ou Ctrl-Entrée.
                if let Some((line, at)) = t.view.diag_click.take() {
                    *diag_click = Some((line, at));
                }
                if let Some((line, at)) = t.view.test_click.take()
                    && let (Some(path), Some(mark)) = (t.doc.path.clone(), test_marks.iter().find(|m| m.line == line))
                {
                    self.tests.open_menu(&ctx, path, mark.clone(), at);
                }
                if let Some(line) = t.view.breakpoint_click.take()
                    && let Some(path) = t.doc.path.clone()
                {
                    bp_click = Some((path, line, None));
                }
                if let Some((line, at)) = t.view.breakpoint_menu.take()
                    && let Some(path) = t.doc.path.clone()
                {
                    bp_click = Some((path, line, Some(at)));
                }
                if let Some(line) = t.view.revert_click.take()
                    && let Some(&(_, id)) = self.keymap_marks.1.iter().find(|m| m.0 == line)
                    && let Some(new) = crate::keymap::reverted_line(&t.doc.line_text(line), id)
                {
                    let start = t.doc.line_start(line);
                    let n = t.doc.line_text(line).trim_end_matches(['\n', '\r']).chars().count();
                    t.doc.seal_history();
                    t.doc.apply(vec![(start..start + n, new)], Kind::Other);
                    t.doc.seal_history();
                }
                if let Some(line) = t.view.http_run.take() {
                    if t.doc.language == Language::Http {
                        if let Err(e) = self.http.run(&ctx, &t.doc, line, &self.root) {
                            self.message = Some((e, true));
                        }
                    } else if let Some(s) = self.script_marks.2.iter().find(|s| s.line == line && t.doc.path.as_ref() == Some(&s.file)) {
                        script_click = Some(s.clone());
                    }
                }
                // Diagnostic : TENET_TEST_HUNK=n ouvre le bloc git n une fois.
                if let Some(n) = std::env::var("TENET_TEST_HUNK").ok().and_then(|v| v.parse::<usize>().ok())
                    && !t.git_changes.1.is_empty()
                    && t.view.git_click.is_none()
                    && !TEST_HUNK_DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    t.view.git_click = Some((n, pos2(380.0, 205.0)));
                }
                let click = t.view.git_click.take().or_else(|| {
                    git_pending.take().filter(|_| focused).map(|i| {
                        let n = t.git_changes.1.get(i).map_or(1, |c| c.lines.len().max(1));
                        (i, t.view.caret_screen + vec2(0.0, (n - 1) as f32 * metrics.line_h))
                    })
                });
                if let Some((i, at)) = click {
                    *git_popup = open_hunk(t, i, at).map(|h| Overlay::GitHunk(Box::new(h)));
                }
                if t.view.inset.is_some()
                    && !peek_escape
                    && let Some(p) = &mut self.peeks.open
                {
                    let full = t.view.inset_rect;
                    let rules = self.diag_rules.clone().unwrap_or_else(|| Arc::new(crate::diagfilter::Rules::light(&self.settings)));
                    let tool = &self.tool_diags;
                    let diags_of = |p: &Path| rules.shown(tool.get(p).map(|m| m.values().flatten().cloned().collect()).unwrap_or_default());
                    peek_actions = peek::draw(p, self.frame_nr, full, editor_rect, &mut self.tabs, &ctx, &self.root, metrics, &opts, &diags_of);
                }
            }
            Some(Tab::Multi(_)) => {
                // Les problèmes de chaque fichier, filtrés comme dans l'éditeur.
                let rules = self.diag_rules.clone().unwrap_or_else(|| Arc::new(crate::diagfilter::Rules::light(&self.settings)));
                let tool = &self.tool_diags;
                let diags_of = |p: &Path| rules.shown(tool.get(p).map(|m| m.values().flatten().cloned().collect()).unwrap_or_default());
                multi_actions = multi::frame(&mut self.tabs, self.active, ui, &self.root, &metrics, &opts, &diags_of);
            }
            Some(Tab::Search(_)) => self.search_tab_ui(&ctx, ui),
            Some(Tab::Log(l)) => l.show(ui),
            Some(Tab::Docker(d)) => d.show(ui),
            Some(Tab::Merge(m)) => m.show(ui, &metrics),
            Some(Tab::Folder(f)) => f.show(ui),
            Some(Tab::Sheet(s)) => s.show(ui),
            Some(Tab::Media(m)) => m.show(ui),
            Some(Tab::Hex(h)) => h.show(ui, code_size, hex_keys),
            Some(Tab::Diff(d)) => {
                let on = d.show(ui, &metrics, self.settings.smooth_scroll, self.state.diff_framed, !self.state.diff_no_wrap, self.settings.trackpad_speed.clamp(0.2, 10.0));
                if on.style || on.wrap {
                    self.state.diff_framed ^= on.style;
                    self.state.diff_no_wrap ^= on.wrap;
                    self.state.save();
                }
            }
            None => {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new(
                            // Les raccourcis en vigueur (keymap.json) ; une commande sans raccourci n'y figure pas.
                            [(Cmd::GotoFile, t("fichier")), (Cmd::GotoSymbol, t("symbole")), (Cmd::FindInProject, t("chercher dans le projet")), (Cmd::OpenProject, t("projet")), (Cmd::Palette, t("commandes"))]
                                .iter()
                                .filter_map(|(c, what)| {
                                    let k = commands::entry(*c).keys().split(" · ").next().unwrap_or("");
                                    (!k.is_empty()).then(|| format!("{} : {}", crate::i18n::shortcut(k), what))
                                })
                                .collect::<Vec<_>>()
                                .join("   ·   "),
                        )
                            .color(theme::FAINT),
                    );
                });
            }
        }
        if let Some(s) = script_click {
            self.run_script(&ctx, &s);
        }
        self.peek_actions(&ctx, peek_actions, peek_escape);
        self.multi_actions(&ctx, std::mem::take(&mut multi_actions));
        match bp_click {
            Some((path, line, None)) => self.toggle_breakpoint(&path, line),
            Some((path, line, Some(at))) => {
                let b = self.breakpoints.iter().find(|b| b.path == path && b.line == line).cloned().unwrap_or_default();
                self.debugger.edit = Some(crate::debug::view::BpEdit { path, line, condition: b.condition, log: b.log, disabled: b.disabled, at });
            }
            None => {}
        }
    }

    fn tabs_ui(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        self.tab_bar(ctx, ui, None);
    }

    /// La barre d'onglets : de tous les onglets, ou (éditeurs côte à côte) du groupe `pane`.
    fn tab_bar(&mut self, ctx: &egui::Context, ui: &mut Ui, pane: Option<u64>) {
        let list = self.bar_tabs(pane);
        if let Some(id) = pane {
            self.swap_bar_state(id);
        }
        let split = self.split.is_some();
        let mut close = None;
        let mut focus_tab = None;
        let mut menu_cmd: Option<(usize, Cmd)> = None;
        let mut checks_pick: Option<(PathBuf, crate::pagetpl::Checks)> = None;
        let mut drag_start = None;
        let bar = ui.max_rect();
        let style = TabStyle::parse(self.tab_style_preview.as_deref().unwrap_or(&self.settings.tab_style));
        // Trop d'onglets : la barre défile, et un bouton à droite ouvre la liste de tous.
        let menu_w = if self.tabs_overflow { 44.0 } else { 0.0 };
        let mut strip = ui.new_child(egui::UiBuilder::new().max_rect(bar.with_max_x(bar.max.x - menu_w)));
        let reveal = self.tabs_revealed != self.active;
        let scroll = egui::ScrollArea::horizontal().id_salt("tab-strip").auto_shrink([false, false]).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(&mut strip, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = style.gap();
                ui.add_space(if style == TabStyle::Segmented { 10.0 } else { 6.0 });
                // Contrôle segmenté : le rail derrière les onglets, posé une fois leur largeur connue.
                let track = ui.painter().add(egui::Shape::Noop);
                let mut span: Option<Rect> = None;
                let mut prev_active = true;
                let mut active_rect: Option<Rect> = None;
                for &i in &list {
                    let Some(tab) = self.tabs.get(i) else { continue };
                    let active = i == self.active;
                    let dirty = match tab {
                        Tab::Editor(t) => t.doc.is_dirty(),
                        Tab::Multi(m) => m.dirty(),
                        Tab::Sheet(s) => s.dirty(),
                        Tab::Hex(h) => h.dirty(),
                        _ => false,
                    };
                    let title = tab.title();
                    let remote_tab = matches!(tab, Tab::Editor(e) if e.doc.path.as_deref().is_some_and(|p| self.remote.links.contains_key(p)));
                    let icon = if remote_tab { Icon::Server } else { tab_icon(tab, &title) };
                    let layout = |font: FontId| {
                        let mut job = egui::text::LayoutJob::simple_singleline(title.clone(), font, theme::TEXT);
                        job.wrap = egui::text::TextWrapping { max_width: 220.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                        ui.painter().layout_job(job)
                    };
                    // La largeur vient toujours du nom en gras : activer un onglet ne le
                    // redimensionne pas et ne décale pas les suivants.
                    let wide = layout(widgets::medium(12.5));
                    let g = if active { wide.clone() } else { layout(FontId::proportional(12.5)) };
                    let w = 10.0 + 14.0 + 8.0 + wide.size().x + 8.0 + 16.0 + 8.0;
                    let tab_h = style.height();
                    let (r, resp) = ui.allocate_exact_size(vec2(w, tab_h), Sense::click_and_drag());
                    let r = style.place(r, bar);
                    span = Some(span.map_or(r, |s| s.union(r)));
                    if active && reveal {
                        ui.scroll_to_rect(r.expand2(vec2(24.0, 0.0)), None);
                    }
                    let cy = r.center().y.round();
                    let h = widgets::ease(ctx, resp.id, resp.hovered() && !active);
                    let pt = ui.painter();
                    paint_tab(pt, style, r, bar, active, h, prev_active);
                    if active {
                        active_rect = Some(r);
                    }
                    prev_active = active;
                    let mut x = r.min.x + 10.0;
                    icons::paint(pt, icon, Rect::from_min_size(pos2(x, cy - 8.0), vec2(16.0, 16.0)), if icon.colored() { Color32::WHITE } else { theme::ACCENT_TEXT });
                    x += 22.0;
                    // Couleur git du fichier (modifié, nouveau…), comme dans l'explorateur.
                    let git_c = match tab {
                        Tab::Editor(t) => t.doc.path.as_ref().and_then(|p| self.git_marks.1.get(p).copied()),
                        Tab::Sheet(s) => s.path().and_then(|p| self.git_marks.1.get(p).copied()),
                        _ => None,
                    };
                    let name_c = if let Some(c) = git_c {
                        if active { theme::mix(c, theme::TEXT, 0.15) } else { theme::mix(c, theme::TEXT, 0.12 * h) }
                    } else if active {
                        theme::TEXT
                    } else if style == TabStyle::Minimal {
                        theme::mix(theme::FAINT, theme::TEXT, h)
                    } else {
                        theme::mix(theme::MUTED, theme::TEXT, h)
                    };
                    let name_w = g.size().x;
                    let name_bottom = widgets::snap(ctx, cy - g.size().y / 2.0) + g.size().y;
                    pt.galley_with_override_text_color(pos2(x, widgets::snap(ctx, cy - g.size().y / 2.0)), g, name_c);
                    // Le nom légèrement souligné d'une ondulation rouge (un rond se confondait avec
                    // les modifications non enregistrées).
                    // Seulement un fichier qui ne se charge pas (erreur de syntaxe, ou erreur fatale de
                    // PHP dès l'inclusion), comme IntelliJ : les erreurs qui ne surviennent qu'à
                    // l'appel d'une fonction restent dans le code.
                    let broken = match tab {
                        Tab::Editor(t) => !t.syntax.1.is_empty() || t.doc.path.as_ref().and_then(|p| self.tool_diags.get(p)).is_some_and(|m| m.values().flatten().any(Diagnostic::breaks_loading)),
                        _ => false,
                    };
                    if broken {
                        crate::editor::wavy(pt, x, x + name_w, name_bottom + 1.0, theme::DANGER.gamma_multiply(0.8));
                    } else if style == TabStyle::Minimal && (active || h > 0.0) {
                        paint_minimal_line(pt, x + name_w / 2.0, bar, if active { None } else { Some(h) });
                    }
                    // Croix (au survol ou onglet actif), sinon le point des modifications.
                    let xr = Rect::from_center_size(pos2(r.max.x - 16.0, cy), vec2(18.0, 18.0));
                    let xresp = ui.interact(xr, resp.id.with("x"), Sense::click());
                    let xh = widgets::ease(ctx, xresp.id, xresp.hovered());
                    let pt = ui.painter();
                    if xh > 0.0 {
                        pt.rect_filled(xr, 6.0, theme::TEXT.gamma_multiply(0.12 * xh));
                    }
                    if dirty && !xresp.hovered() {
                        pt.circle_filled(xr.center(), 3.5, theme::ACCENT_TEXT);
                    } else if active || resp.hovered() || xh > 0.0 {
                        widgets::close_cross(pt, xr.center(), 3.5, theme::mix(theme::MUTED, theme::TEXT, 0.5 + 0.5 * xh));
                    }
                    if xresp.clicked() {
                        close = Some(i);
                    } else if resp.clicked() {
                        focus_tab = Some(i);
                    }
                    if resp.middle_clicked() {
                        close = Some(i);
                    }
                    // Glisser un onglet vers le bord d'un groupe divise la zone (voir split.rs).
                    if resp.drag_started() {
                        drag_start = Some(i);
                    }
                    // Le menu de l'onglet : fermer, diviser, changer de groupe.
                    resp.context_menu(|ui| {
                        widgets::width(ui, 300.0);
                        let mut item = |ui: &mut Ui, cmd: Cmd, enabled: bool| {
                            let e = commands::entry(cmd);
                            if widgets::Item::new(e.label()).command(cmd).enabled(enabled).show(ui).clicked() {
                                menu_cmd = Some((i, cmd));
                                ui.close();
                            }
                        };
                        item(ui, Cmd::CloseTab, true);
                        widgets::sep(ui);
                        item(ui, Cmd::SplitRight, true);
                        item(ui, Cmd::SplitDown, true);
                        item(ui, Cmd::MoveTabToOtherGroup, true);
                        if split {
                            item(ui, Cmd::NextGroup, true);
                            item(ui, Cmd::CloseGroup, true);
                        }
                        if let Tab::Editor(e) = tab
                            && let Some(p) = e.doc.path.as_deref()
                        {
                            widgets::sep(ui);
                            if let Some(c) = self.checks_menu(ui, p) {
                                checks_pick = Some((p.to_path_buf(), c));
                            }
                        }
                    });
                    // La bulle, faite seulement au survol : chemin et nombre d'erreurs et
                    // d'avertissements (des milliers de diagnostics comptés à chaque image).
                    widgets::tip(resp, || match tab {
                        Tab::Editor(t) => {
                            let tools = t.doc.path.as_ref().and_then(|p| self.tool_diags.get(p));
                            let count = |sev: Severity| tools.map_or(0, |m| m.values().flatten().filter(|d| d.severity == sev).count());
                            let (n_err, n_warn) = (t.syntax.1.len() + count(Severity::Error), count(Severity::Warning));
                            let path = match t.doc.path.as_deref() {
                                Some(p) => match self.remote.label_of(p) {
                                    Some(l) => tr!("Fichier distant : {}", l),
                                    None => p.display().to_string(),
                                },
                                None => String::new(),
                            };
                            match (n_err, n_warn) {
                                (0, 0) => path,
                                (e, w) => format!("{path}\n{}", tr!("{} erreur(s), {} avertissement(s)", e, w)),
                            }
                        }
                        Tab::Search(s) => s.query.clone(),
                        Tab::Diff(d) => d.path.display().to_string(),
                        Tab::Merge(m) => m.path.display().to_string(),
                        Tab::Folder(f) => f.tooltip(),
                        Tab::Media(m) => m.path.display().to_string(),
                        Tab::Hex(h) => h.path.display().to_string(),
                        Tab::Sheet(s) => s.path().map(|p| p.display().to_string()).unwrap_or_else(|| s.title()),
                        Tab::Log(l) => l.file.as_ref().map_or_else(|| l.top.display().to_string(), |f| f.display().to_string()),
                        Tab::Docker(_) => t("Conteneurs, images, volumes et réseaux Docker").to_string(),
                        Tab::Multi(m) => m.buf.paths().iter().map(|p| p.strip_prefix(&self.root).unwrap_or(p).display().to_string()).take(12).collect::<Vec<_>>().join("\n"),
                    });
                }
                if let Some(s) = tabs_ground(style, span, active_rect, bar, ui.clip_rect()) {
                    ui.painter().set(track, s);
                }
            });
        });
        self.tabs_revealed = self.active;
        let overflow = scroll.content_size.x > scroll.inner_rect.width() + 1.0;
        if overflow != self.tabs_overflow {
            self.tabs_overflow = overflow;
            ctx.request_repaint();
        }
        if !self.tabs_overflow {
            self.tab_menu = false;
        } else {
            // Le bouton : chevron et nombre d'onglets.
            let btn = Rect::from_center_size(pos2(bar.max.x - 24.0, bar.center().y), vec2(36.0, 26.0));
            let resp = ui.interact(btn, ui.scope_id().with("tab-menu-btn"), Sense::click());
            let h = widgets::ease(ctx, resp.id, resp.hovered() || self.tab_menu);
            let pt = ui.painter();
            pt.vline(btn.min.x.round() - 4.5, (btn.top() + 4.0)..=(btn.bottom() - 4.0), Stroke::new(1.0, theme::BORDER));
            pt.rect(btn, 7.0, theme::RAISE.gamma_multiply(0.4 + 0.6 * h), Stroke::new(1.0, theme::BORDER_STRONG.gamma_multiply(0.5 + 0.5 * h)), egui::StrokeKind::Inside);
            pt.text(pos2(btn.min.x + 9.0, btn.center().y), egui::Align2::LEFT_CENTER, list.len().to_string(), widgets::semibold(11.0), theme::mix(theme::MUTED, theme::TEXT, h));
            icons::paint(pt, Icon::ChevronDown, Rect::from_center_size(pos2(btn.max.x - 11.0, btn.center().y), vec2(12.0, 12.0)), theme::mix(theme::MUTED, theme::TEXT, h));
            if resp.on_hover_text(t("Tous les onglets")).clicked() {
                self.tab_menu = !self.tab_menu;
                self.tab_menu_scroll = self.tab_menu;
            }
            if self.tab_menu {
                let mut pick = None;
                let area = egui::Area::new(egui::Id::unique(("tenet-tab-menu", pane)))
                    .order(egui::Order::Foreground)
                    .fixed_pos(pos2(btn.max.x - 300.0, bar.max.y + 4.0))
                    .show(ctx, |ui| {
                        Frame::new().fill(theme::SOLID).stroke(Stroke::new(1.0, theme::BORDER_STRONG)).corner_radius(10.0).inner_margin(Margin::same(6)).shadow(egui::epaint::Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(120) }).show(ui, |ui| {
                            ui.set_width(288.0);
                            egui::ScrollArea::vertical().max_height((ctx.content_rect().height() - bar.max.y - 40.0).clamp(120.0, 520.0)).show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                for &i in &list {
                                    let Some(tab) = self.tabs.get(i) else { continue };
                                    let title = tab.title();
                                    let (r, resp) = ui.allocate_exact_size(vec2(288.0, 28.0), Sense::click());
                                    let on = i == self.active;
                                    let h = widgets::ease(ctx, resp.id, resp.hovered());
                                    let pt = ui.painter();
                                    if on {
                                        pt.rect_filled(r, 6.0, theme::mix(theme::SOLID, theme::ACCENT, 0.22));
                                        pt.rect_filled(Rect::from_min_size(pos2(r.min.x, r.min.y + 6.0), vec2(2.5, r.height() - 12.0)), 1.5, theme::ACCENT_TEXT);
                                    } else if h > 0.0 {
                                        pt.rect_filled(r, 6.0, theme::RAISE.gamma_multiply(h));
                                    }
                                    let icon = tab_icon(tab, &title);
                                    icons::paint(pt, icon, Rect::from_center_size(pos2(r.min.x + 18.0, r.center().y), vec2(15.0, 15.0)), if icon.colored() { Color32::WHITE } else { theme::ACCENT_TEXT });
                                    let mut job = egui::text::LayoutJob::simple_singleline(title, if on { widgets::medium(12.5) } else { FontId::proportional(12.5) }, if on { theme::TEXT } else { theme::mix(theme::MUTED, theme::TEXT, h) });
                                    job.wrap = egui::text::TextWrapping { max_width: 220.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                                    let g = pt.layout_job(job);
                                    pt.galley(pos2(r.min.x + 32.0, r.center().y - g.size().y / 2.0), g, theme::TEXT);
                                    let dirty = match tab {
                                        Tab::Editor(t) => t.doc.is_dirty(),
                                        Tab::Sheet(s) => s.dirty(),
                                        Tab::Hex(h) => h.dirty(),
                                        _ => false,
                                    };
                                    if dirty {
                                        pt.circle_filled(pos2(r.max.x - 14.0, r.center().y), 3.5, theme::ACCENT_TEXT);
                                    }
                                    if on && self.tab_menu_scroll {
                                        resp.scroll_to_me(Some(egui::Align::Center));
                                    }
                                    if resp.clicked() {
                                        pick = Some(i);
                                    }
                                }
                            });
                        });
                    });
                self.tab_menu_scroll = false;
                if let Some(i) = pick {
                    focus_tab = Some(i);
                    self.tab_menu = false;
                }
                let outside = ctx.input(|i| i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !area.response.rect.contains(p) && !btn.contains(p)));
                if outside || ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                    self.tab_menu = false;
                }
            }
        }
        if let Some(id) = pane {
            self.swap_bar_state(id);
        }
        if let Some(i) = drag_start {
            self.tab_drag = Some((pane.unwrap_or(0), i));
        }
        if let Some(i) = focus_tab {
            self.bar_focus(pane, i);
        }
        if let Some((p, c)) = checks_pick {
            self.set_file_checks(&p, &c);
        }
        if let Some((i, cmd)) = menu_cmd {
            self.bar_focus(pane, i);
            self.run(ctx, cmd);
        }
        if let Some(i) = close {
            // Dans le groupe de la barre : c'est sa vue qui se ferme.
            self.bar_focus(pane, i);
            self.close(ctx, i);
        }
    }

    // ------------------------------------------------------------------ panneaux

    /// Cherche le Docker du projet (dans un fil), une fois par projet ouvert.
    fn poll_docker_hint(&mut self, ctx: &egui::Context) {
        if self.docker_probe.as_ref().is_none_or(|(root, _)| *root != self.root) {
            self.docker_hint = None;
            let slot: Arc<Mutex<Option<crate::dockerview::Hint>>> = Default::default();
            let (s2, root, skip, excluded, ctx) = (slot.clone(), self.root.clone(), crate::deps::skipped_names(&self.settings), self.excluded.clone(), ctx.clone());
            std::thread::spawn(move || {
                let hint = crate::dockerview::probe(&root, &skip, &excluded);
                *s2.lock().unwrap() = Some(hint);
                ctx.request_repaint();
            });
            self.docker_probe = Some((self.root.clone(), slot));
        }
        if let Some((_, slot)) = &self.docker_probe
            && let Some(h) = slot.lock().unwrap().take()
        {
            self.docker_hint = Some(h);
        }
    }

    fn status_ui(&mut self, ui: &mut Ui) {
        self.log_message();
        let mut open_message = false;
        let mut footer_cmd: Option<Cmd> = None;
        // Essais : TENET_TEST_IGNORE=chemin l'ajoute au .gitignore (une fois).
        if let Some(p) = std::env::var_os("TENET_TEST_IGNORE")
            && self.git_status.lock().unwrap().is_some()
            && !self.test_ignored
        {
            self.test_ignored = true;
            let p = PathBuf::from(p);
            let dir = p.is_dir();
            self.add_to_gitignore(&ui.ctx().clone(), &p, dir);
        }
        // Essais : TENET_TEST_MESSAGE=texte, un message en cours.
        if let Ok(m) = std::env::var("TENET_TEST_MESSAGE") {
            self.message = Some((m, false));
        }
        let diags = self.active_diagnostics();
        let errors = diags.iter().filter(|d| d.severity == Severity::Error).count();
        let warnings = diags.iter().filter(|d| d.severity == Severity::Warning).count();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            // Au début du pied de page : deux groupes d'icônes, l'explorateur et git, puis les
            // services (bases, Docker, terminal).
            {
                self.footer_groups(ui);
                let r = ui.min_rect();
                // Déploiements (Ctrl-D, palette) : seulement l'avancement d'un transfert en cours.
                if let Some((_, done, total)) = self.deploy_worker.as_ref().filter(|w| w.busy > 0).and_then(|w| w.progress.clone()) {
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("{done}/{total}")).size(11.5).color(theme::ACCENT_TEXT)).on_hover_text(t("Déploiement en cours"));
                }
                // Le trait à la même distance des icônes que l'écart entre leurs groupes (8 px,
                // l'espacement des éléments), comme le bord gauche du pied.
                let x = ui.cursor().min.x;
                ui.painter().vline(x.round() + 0.5, (r.top() + 2.0)..=(r.bottom() - 2.0), Stroke::new(1.0, theme::BORDER));
                ui.add_space(10.0);
                ui.spacing_mut().item_spacing.x = 20.0;
            }
            // Un tableau (CSV, TSV) ouvert en mode Texte : le sélecteur pour revenir au tableur.
            if let Some(path) = self.tabs.get(self.active).filter(|_| !self.db_mode).and_then(|t| if let Tab::Editor(e) = t { e.doc.path.clone() } else { None }).filter(|p| tablemode::has_text_mode(p)) {
                self.table_mode_switch(ui, &path, true);
            }
            if crate::diagview::counters(ui, errors, warnings).on_hover_text(commands::with_keys(t("Problèmes"), Cmd::ToggleProblems)).clicked() {
                self.show_problems = !self.show_problems;
            }
            // Fichier pathologique ouvert en texte brut : discret, l'explication au survol.
            if let Some(Tab::Editor(e)) = self.tabs.get(self.active)
                && let Some(why) = e.doc.simplified
            {
                let reason = match why {
                    tenet_core::document::Simplified::LongLines => t("Lignes très longues (fichier minifié)."),
                    tenet_core::document::Simplified::DeepNesting => t("Imbrication très profonde."),
                    tenet_core::document::Simplified::Huge => t("Fichier très volumineux."),
                };
                let tip = format!("{reason}\n{}", t("Ouvert en texte brut : ni coloration, ni analyse, ni structure, ni serveur de langage. L'édition reste complète."));
                ui.label(RichText::new(t("Mode simplifié")).size(12.0).color(theme::MUTED)).on_hover_text(tip);
            }
            if let Some((text, color)) = self.debugger.status()
                && ui.add(egui::Label::new(RichText::new(format!("◆ {text}")).size(12.0).color(color)).sense(Sense::click())).on_hover_text(t("Débogueur (Alt-5)")).clicked()
            {
                self.debugger.panel = !self.debugger.panel;
            }
            if let Some((text, color)) = self.tests.status()
                && ui.add(egui::Label::new(RichText::new(text).size(12.0).color(color)).sense(Sense::click())).on_hover_text(t("Résultats des tests")).clicked()
            {
                self.tests.panel = !self.tests.panel;
            }
            // Ce qui travaille en fond (index, serveurs de langage, analyseurs) : rien ne
            // s'affiche, mais la bulle des messages attend la fin.
            let running: std::collections::BTreeSet<&str> = self.linter.running.keys().map(|(_, t)| *t).collect();
            let mut busy: Vec<String> = Vec::new();
            if self.indexer.is_busy() {
                busy.push(t("index du projet").to_string());
            }
            for (name, work) in self.lsp.status() {
                match work {
                    Some(w) if w.is_empty() => busy.push(tr!("{} : démarrage", name)),
                    Some(w) => busy.push(format!("{name} : {w}")),
                    None => {}
                }
            }
            busy.extend(running.iter().map(|r| r.to_string()));
            // Gardé 150 ms après le dernier travail vu : les travaux du lancement s'enchaînent
            // (index, serveur de langage, analyseurs) : la bulle ne clignote pas entre eux.
            const HOLD: std::time::Duration = std::time::Duration::from_millis(150);
            let now = Instant::now();
            if crate::prof::startup_enabled() && self.busy_shown.as_ref().map_or(!busy.is_empty(), |b| b.1 != busy) {
                crate::prof::startup(&format!("pied : travail de fond {busy:?}"));
            }
            if !busy.is_empty() {
                self.busy_shown = Some((now, busy));
            } else if self.busy_shown.as_ref().is_some_and(|b| now.duration_since(b.0) >= HOLD) {
                self.busy_shown = None;
                self.launch_settled = true;
            } else if self.busy_shown.is_none() && !self.launch_settled && self.launched_at.elapsed() > std::time::Duration::from_secs(2) {
                // Rien à faire au lancement (pas de PHP, pas de serveur…).
                self.launch_settled = true;
            }
            // Rien ne s'affiche pendant ce travail : quand il est fini, la bulle des messages
            // apparaît à gauche.
            if let Some((last, ..)) = &self.busy_shown {
                ui.ctx().request_repaint_after(HOLD.saturating_sub(now.duration_since(*last)).max(std::time::Duration::from_millis(50)));
            }
            // Autocomplétion par une IA distante : discret, plus vif pendant une demande.
            if let Some(ai) = &self.ai
                && let Some(p) = ai.remote()
            {
                let busy = ai.busy();
                let text = if busy { tr!("IA : {}…", p.name()) } else { tr!("IA : {}", p.name()) };
                ui.label(RichText::new(text).size(12.0).color(if busy { theme::ACCENT_TEXT } else { theme::FAINT })).on_hover_text(t("Autocomplétion par une IA distante (réglage ai_completion_provider) : quelques lignes autour du curseur lui sont envoyées"));
            }
            if let Some(db) = &self.sql_db {
                use crate::editor::SqlState;
                let (text, color) = match db.state() {
                    SqlState::Loading => (tr!("SQL : {} (schéma…)", db.database), theme::ACCENT_TEXT),
                    SqlState::Ready => (tr!("SQL : {} ({} tables)", db.database, db.tables()), theme::FAINT),
                    SqlState::Failed => (tr!("SQL : {} injoignable", db.database), theme::WARNING),
                };
                let hover = match db.error() {
                    Some(e) => format!("{}\n{e}", t("Base qui valide les requêtes SQL du projet")),
                    None => t("Base qui valide les requêtes SQL du projet").to_string(),
                };
                if ui.add(egui::Label::new(RichText::new(text).size(12.0).color(color)).sense(Sense::click())).on_hover_text(hover).clicked() {
                    let ctx = ui.ctx().clone();
                    self.run(&ctx, Cmd::SqlDatabase);
                }
            }
            // Jamais de texte ici : une bulle, les messages à un clic. Au lancement, elle attend la
            // fin des travaux de fond, sauf s'il y a déjà quelque chose à lire.
            // Une fois montrée, elle reste.
            self.launch_settled |= self.unread != Unread::None;
            if self.launch_settled {
                open_message = self.message_bubble(ui);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let frame = self.frame_us;
                if let Some(Tab::Editor(t)) = self.tabs.get(self.active).filter(|_| !self.db_mode) {
                    let p = t.doc.primary();
                    let (line, col) = t.doc.line_col(p.head);
                    if self.settings.show_frame_time {
                        let perf = format!("frappe {:.2} ms · image {:.2} ms", t.doc.last_edit_us as f64 / 1000.0, frame as f64 / 1000.0);
                        ui.label(RichText::new(perf).size(12.0).color(theme::FAINT));
                    }
                    ui.label(RichText::new(t.doc.language.name()).size(12.0).color(theme::MUTED));
                    // Un encodage autre que l'UTF-8 : affiché (il est gardé à l'enregistrement).
                    match t.doc.encoding {
                        tenet_core::encoding::Encoding::Utf8 => {}
                        tenet_core::encoding::Encoding::Utf8Lossy => {
                            ui.label(RichText::new(t.doc.encoding.label()).size(12.0).color(theme::WARNING))
                                .on_hover_text(crate::i18n::t("Des octets invalides ont été remplacés : l'enregistrement écrira de l'UTF-8 propre."));
                        }
                        enc => {
                            ui.label(RichText::new(enc.label()).size(12.0).color(theme::MUTED)).on_hover_text(crate::i18n::t("Encodage du fichier, gardé à l'enregistrement"));
                        }
                    }
                    if t.doc.sels.len() > 1 {
                        ui.label(RichText::new(format!("{} curseurs", t.doc.sels.len())).size(12.0).color(theme::ACCENT_TEXT));
                    }
                    if ui.add(egui::Label::new(RichText::new(format!("{}:{}", line + 1, col + 1)).size(12.0).color(theme::MUTED)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(commands::with_keys(crate::i18n::t("Ligne…"), Cmd::GotoLine)).clicked() {
                        footer_cmd = Some(Cmd::GotoLine);
                    }
                }
                if let Some(idx) = self.indexer.current() {
                    let tip = format!("{}\n{}", tr!("{} fichiers indexés en {} ms", idx.files.len(), idx.ms), commands::with_keys(t("Symbole du projet…"), Cmd::GotoSymbol));
                    if ui.add(egui::Label::new(RichText::new(tr!("{} symboles", idx.symbols.len())).size(12.0).color(theme::FAINT)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked() {
                        footer_cmd = Some(Cmd::GotoSymbol);
                    }
                }
            });
        });
        if open_message {
            self.toggle_messages();
        }
        if let Some(cmd) = footer_cmd {
            let ctx = ui.ctx().clone();
            self.run(&ctx, cmd);
        }
        self.message_detail(ui.ctx(), ui.max_rect());
    }

    /// Un message d'un travail de fond (Mago prêt, failles des dépendances trouvées au
    /// lancement…) : rien dans le pied de fenêtre, seulement l'historique des messages (🕘),
    /// en alerte si `alert`. Au lancement, seul « indexation… » s'affiche.
    pub(crate) fn note(&mut self, msg: String, alert: bool) {
        let now = crate::ai::now_text().get(11..19).unwrap_or("").to_string();
        self.message_log.push_back((now, msg, alert));
        if self.message_log.len() > 100 {
            self.message_log.pop_front();
        }
        // Un travail de fond terminé sans rien à signaler n'allume pas la bulle.
        if alert {
            self.unread = Unread::Error;
        }
    }

    /// La bulle des messages : éteinte, ou allumée tant qu'il y en a de non lus (rouge pour une
    /// erreur). Rend vrai si elle vient d'être cliquée.
    pub(crate) fn message_bubble(&mut self, ui: &mut Ui) -> bool {
        let (rect, r) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
        self.message_hit = rect;
        let lit = match self.unread {
            Unread::None => None,
            Unread::Message => Some(theme::ACCENT_TEXT),
            Unread::Error => Some(theme::DANGER),
        };
        let color = match lit {
            Some(c) => c,
            None if r.hovered() || self.message_open => theme::TEXT,
            None => theme::DECOR,
        };
        let pt = ui.painter();
        icons::paint(pt, Icon::Message, rect.shrink(2.0), color);
        if let Some(c) = lit {
            // Un point au coin, détaché de l'icône : l'état ne tient pas qu'à la couleur.
            let at = pos2(rect.right() - 2.5, rect.top() + 3.0);
            pt.circle_filled(at, 4.5, theme::SOLID);
            pt.circle_filled(at, 3.0, c);
        }
        // Le dernier message, sans ouvrir le panneau.
        let tip = match self.message_log.back().filter(|_| lit.is_some()) {
            Some((_, m, _)) => m.lines().next().unwrap_or("").chars().take(200).collect(),
            None => t("Messages").to_string(),
        };
        r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked()
    }

    /// Ouvre le panneau (tout est alors lu : la bulle s'éteint) ou le referme.
    pub(crate) fn toggle_messages(&mut self) {
        self.message_open = !self.message_open;
        self.message = None;
        self.message_noted = None;
        self.unread = Unread::None;
    }

    /// Note le message en cours s'il vient d'arriver (le panneau garde les 100 derniers) et
    /// allume la bulle ; de même pour une nouvelle erreur d'un analyseur.
    pub(crate) fn log_message(&mut self) {
        for (tool, e) in &self.tool_errors {
            if self.tool_errors_noted.get(tool) != Some(e) {
                self.tool_errors_noted.insert(tool, e.clone());
                self.unread = self.unread.max(Unread::Message);
            }
        }
        if self.message != self.message_noted {
            self.message_noted = self.message.clone();
            if let Some((msg, error)) = self.message.clone() {
                // Le même que le dernier : son heure seule change.
                if self.message_log.back().is_some_and(|(_, m, _)| *m == msg) {
                    self.message_log.pop_back();
                }
                self.note(msg, false);
                if let Some(last) = self.message_log.back_mut() {
                    last.2 = error;
                }
                self.unread = self.unread.max(if error { Unread::Error } else { Unread::Message });
            }
        }
        // Panneau ouvert : lu aussitôt.
        if self.message_open {
            self.unread = Unread::None;
        }
    }

    /// Le panneau des messages, au-dessus du pied de fenêtre : les erreurs des
    /// analyseurs, puis les messages, du plus récent au plus ancien, en entier, sélectionnables et à
    /// copier. Refermé par Échap, un clic ailleurs ou « Fermer ».
    pub(crate) fn message_detail(&mut self, ctx: &egui::Context, bar: Rect) {
        if !self.message_open {
            return;
        }
        let width = (ctx.content_rect().width() - 40.0).clamp(240.0, 760.0);
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut clear = false;
        let tools: Vec<(String, String)> = self.tool_errors.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        let past: Vec<(String, String, bool)> = self.message_log.iter().rev().cloned().collect();
        // Gravité d'une inspection changée : « Annuler » sous son message.
        let undoable = self.level_undo.as_ref().map(|u| u.message.clone()).filter(|m| self.message_log.back().is_some_and(|l| l.1 == *m));
        let mut undo_level = false;
        let text_of = |ui: &mut Ui, msg: &str, error: bool, time: &str| {
            ui.add_space(3.0);
            ui.horizontal_top(|ui| {
                // Une pastille pour chaque message (rouge pour une erreur) : les heures restent
                // alignées.
                let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                crate::diagview::sev_icon(ui.painter(), r.shrink(0.5), if error { Severity::Error } else { Severity::Info }, error);
                if !time.is_empty() {
                    ui.label(RichText::new(time).monospace().size(11.0).color(theme::FAINT));
                }
                ui.add(egui::Label::new(RichText::new(msg).monospace().size(12.0).color(theme::TEXT)).wrap().selectable(true));
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    let (r, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
                    icons::paint(ui.painter(), Icon::Copy, r.shrink(1.5), if resp.hovered() { theme::TEXT } else { theme::DECOR });
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t("Copier")).clicked() {
                        ui.ctx().copy_text(msg.to_string());
                    }
                });
            });
            ui.add_space(3.0);
        };
        let resp = egui::Area::new(egui::Id::new("status-message-detail"))
            .pivot(egui::Align2::LEFT_BOTTOM)
            .fixed_pos(pos2(bar.left() + 8.0, bar.top() - 6.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                widgets::menu_frame().inner_margin(10).show(ui, |ui| {
                    ui.set_width(width);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t("Messages")).strong());
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button(t("Fermer")).clicked() {
                                close = true;
                            }
                            if !past.is_empty() && ui.button(t("Effacer l'historique")).clicked() {
                                clear = true;
                            }
                        });
                    });
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height((ctx.content_rect().height() * 0.6).max(200.0)).auto_shrink([false, true]).show(ui, |ui| {
                        for (tool, e) in &tools {
                            text_of(ui, &format!("{tool} : {e}"), false, "");
                        }
                        if !past.is_empty() {
                            if !tools.is_empty() {
                                ui.add_space(4.0);
                                ui.separator();
                            }
                            for (k, (time, msg, error)) in past.iter().enumerate() {
                                text_of(ui, msg, *error, time);
                                if k == 0 && undoable.as_ref() == Some(msg) && ui.link(RichText::new(t("Annuler")).size(12.0)).clicked() {
                                    undo_level = true;
                                }
                            }
                        }
                        if tools.is_empty() && past.is_empty() {
                            ui.label(RichText::new(t("Aucun message")).color(theme::MUTED));
                        }
                    });
                });
            })
            .response;
        // Un clic dans le pied de fenêtre (celui qui vient d'ouvrir le panneau, ou qui le
        // referme) n'est pas « ailleurs » : sinon le panneau se referme dans la même image.
        if resp.clicked_elsewhere() && !ctx.input(|i| i.pointer.latest_pos().or(i.pointer.interact_pos()).is_some_and(|p| p.y >= bar.top() - 6.0)) {
            close = true;
        }
        if clear {
            self.message_log.clear();
        }
        if undo_level {
            self.undo_inspection_level(ctx);
        }
        if close {
            self.message_open = false;
        }
    }

    fn problems_ui(&mut self, ui: &mut Ui) {
        let all = self.active_diagnostics();
        // Par importance : erreurs, avertissements, infos ; puis dans l'ordre du fichier. L'ordre
        // est gardé tant que la liste est la même.
        if !self.problems_order.as_ref().is_some_and(|(l, _)| Arc::ptr_eq(l, &all)) {
            let mut order: Vec<usize> = (0..all.len()).collect();
            order.sort_by_key(|&i| (std::cmp::Reverse(all[i].severity), all[i].line, all[i].col));
            self.problems_order = Some((all.clone(), Arc::new(order)));
        }
        let order = self.problems_order.as_ref().map(|(_, o)| o.clone()).unwrap_or_default();
        let diags = order.len();
        let mut level_pick: Option<inspectlevel::LevelPick> = None;
        let mut goto = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("PROBLÈMES").size(11.5).color(theme::MUTED).strong());
            ui.label(RichText::new(tr!("{} dans ce fichier — F2 / Maj-F2 pour les parcourir", diags)).size(12.0).color(theme::FAINT));
            // Les problèmes de tous les fichiers : dans le panneau de gauche.
            let all = ui.add(egui::Label::new(RichText::new(t("Tout le projet →")).size(12.0).color(theme::ACCENT_TEXT)).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t("Les problèmes de tous les fichiers du projet, dans le panneau de gauche"));
            if all.clicked() {
                self.db_mode = false;
                self.side_view = SideView::Problems;
                self.show_tree = true;
            }
            for (tool, ms) in &self.tool_ms {
                ui.label(RichText::new(format!("{tool} : {:.1} s", *ms as f64 / 1000.0)).size(12.0).color(theme::FAINT));
            }
            for (tool, e) in &self.tool_errors {
                ui.label(RichText::new(format!("{tool} : {e}")).size(12.0).color(theme::WARNING));
            }
        });
        ui.add_space(4.0);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, 22.0, diags, |ui, range| {
            for d in order[range].iter().map(|&i| &all[i]) {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(theme::RADIUS_SM), theme::RAISE);
                }
                let painter = ui.painter_at(rect);
                crate::diagview::badge(&painter, pos2(rect.left() + 12.0, rect.center().y), 11.0, d.severity);
                let loc = format!("{}:{}", d.line + 1, d.col + 1);
                painter.text(pos2(rect.left() + 26.0, rect.center().y), egui::Align2::LEFT_CENTER, &loc, FontId::monospace(12.5), theme::FAINT);
                let parts = crate::diagview::parts(&d.message);
                let g = painter.text(pos2(rect.left() + 90.0, rect.center().y), egui::Align2::LEFT_CENTER, parts.text, FontId::proportional(13.0), theme::TEXT);
                let src = match parts.code {
                    Some(c) => format!("{} · {c}", d.source),
                    None => d.source.to_string(),
                };
                painter.text(pos2(g.right() + 12.0, rect.center().y), egui::Align2::LEFT_CENTER, src, FontId::proportional(12.0), theme::FAINT);
                if resp.clicked() {
                    goto = Some((d.line, d.col));
                }
                if let Some(pos) = resp.hover_pos() {
                    crate::diagview::card(ui, pos + vec2(0.0, 12.0), &[d]);
                }
                // Clic droit : la gravité de cette inspection.
                if let Some(code) = crate::suppress::code_of(d) {
                    resp.context_menu(|ui| {
                        let (g, p, def) = inspectlevel::levels_for(&self.settings, &self.root, code, d.severity);
                        if let Some(pick) = inspectlevel::level_menu(ui, code, &g, p.as_deref(), &def) {
                            level_pick = Some(pick);
                        }
                    });
                }
            }
        });
        if let Some(p) = level_pick {
            let ctx = ui.ctx().clone();
            self.set_inspection_level(&ctx, &p);
        }
        if let Some((line, col)) = goto
            && let Some(t) = self.editor()
        {
            let p = t.doc.pos(line, col);
            t.doc.set_cursor(p, false);
            t.doc.reveal_cursors();
            t.view.reveal();
            t.view.focus();
        }
    }

    fn find_bar(&mut self, ui: &mut Ui) {
        use crate::findui::{self, Glyph};
        let qid = egui::Id::unique("find-query");
        let rid = egui::Id::unique("find-replace");
        let (q_focus, r_focus) = ui.memory(|m| (m.has_focus(qid), m.has_focus(rid)));
        // egui retire le focus au champ dès l'appui sur Échap : le focus de l'image précédente
        // dit si la touche était pour la barre.
        let was_focused = std::mem::replace(&mut self.find.focused, q_focus || r_focus);
        let (mut next, mut prev, mut close, mut rep, mut rep_all) = (false, false, false, false, false);
        let editor_free = matches!(self.tabs.get(self.active), Some(Tab::Editor(t)) if t.view.escape_is_free(&t.doc));
        if (was_focused || editor_free || ui.memory(|m| m.focused().is_none())) && self.find.help.is_none() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            close = true;
        }
        if q_focus || r_focus {
            ui.input_mut(|i| {
                prev = i.consume_key(Modifiers::SHIFT, Key::Enter);
                rep_all = r_focus && i.consume_key(Modifiers::COMMAND | Modifiers::ALT, Key::Enter);
                let enter = i.consume_key(Modifiers::NONE, Key::Enter);
                if r_focus {
                    rep = enter;
                } else {
                    next = enter;
                }
                close |= self.find.help.is_none() && i.consume_key(Modifiers::NONE, Key::Escape);
            });
        }
        self.refresh_find();
        let count = self.find.cache.as_ref().map_or(0, |c| c.2.len());
        let (current, preview) = match (self.tabs.get(self.active), &self.find.cache) {
            (Some(Tab::Editor(t)), Some(c)) => {
                let s = t.doc.primary();
                let cur = c.2.iter().position(|r| r.start == s.start() && r.end == s.end());
                // L'occurrence que « Remplacer » changera : la courante, sinon la suivante.
                let target = cur.or_else(|| c.2.iter().position(|r| r.start >= s.head)).or((!c.2.is_empty()).then_some(0));
                let preview = target.and_then(|i| {
                    let r = c.2[i].clone();
                    let before = t.doc.rope.slice(r.clone()).to_string();
                    self.find_replacement(&t.doc, r.clone()).map(|after| (before, after, r))
                });
                (cur, preview)
            }
            _ => (None, None),
        };
        // Sous l'occurrence visée, dans l'éditeur : ce qu'elle deviendra.
        let show_replace = self.find.show_replace;
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
            t.view.replace_preview = preview.as_ref().filter(|_| show_replace).map(|(_, after, r)| (r.clone(), after.clone()));
        }
        let preview = preview.map(|(b, a, _)| (b, a));
        let mut help_at = None;
        let mut toggled = false;
        // Une barre pleine largeur en haut de l'éditeur. Tout est placé à pas fixes : les deux
        // champs l'un sous l'autre, le compteur dans une place réservée.
        let width = ui.available_width();
        let field_w = (width * 0.42).clamp(300.0, 560.0);
        let chevron_w = 28.0;
        let gap = 8.0;
        let counter_w = 96.0;
        let shown = Frame::new().fill(theme::SOLID).inner_margin(Margin { left: 10, right: 10, top: 8, bottom: 8 }).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 8.0);
            ui.horizontal(|ui| {
                // Déplier le remplacement, comme VS Code.
                let chevron = if self.find.show_replace { Icon::ChevronDown } else { Icon::ChevronRight };
                let left = ui.cursor().left();
                if findui::tool(ui, egui::Id::unique("find-toggle-replace"), Glyph::Icon(chevron), &commands::with_keys(t("Remplacer"), Cmd::Replace), true) {
                    self.find.show_replace = !self.find.show_replace;
                }
                ui.add_space(left + chevron_w + gap - ui.cursor().left());
                let bad = self.find.error.is_some() || (count == 0 && !self.find.query.is_empty());
                let syntax = if self.find.regex { findui::Syntax::Regex } else { findui::Syntax::Plain };
                let f = findui::field_ex(
                    ui,
                    qid,
                    &mut self.find.query,
                    t("Rechercher"),
                    Icon::Magnifier,
                    field_w,
                    bad,
                    Some(findui::Opts { case: &mut self.find.case, word: &mut self.find.word, regex: &mut self.find.regex }),
                    syntax,
                );
                if std::mem::take(&mut self.find.focus) {
                    // Ctrl-F sur une sélection : la recherche reprise, toute sélectionnée.
                    findui::select_all(ui.ctx(), f.resp.id, &self.find.query);
                    if !f.resp.has_focus() {
                        f.resp.request_focus();
                    }
                }
                toggled |= f.toggled;
                if f.help {
                    help_at = Some((false, f.resp.rect.left_bottom()));
                }
                ui.add_space(gap);
                // Compteur en pastille, dans une place réservée : « 3 / 17 », « 0 », l'erreur.
                let (label, tint, tip) = match (&self.find.error, current) {
                    (Some(e), _) => (t("Regex invalide").to_string(), theme::DANGER, e.clone()),
                    (None, _) if self.find.query.is_empty() => (String::new(), theme::FAINT, String::new()),
                    (None, _) if count == 0 => (t("Aucun résultat").to_string(), theme::DANGER, String::new()),
                    (None, Some(i)) => (format!("{} / {}", i + 1, count), findui::FIND_TINT, tr!("{} sur {}", i + 1, count)),
                    (None, None) => (count.to_string(), findui::FIND_TINT, tr!("{} résultat(s)", count)),
                };
                let (r, resp) = ui.allocate_exact_size(vec2(counter_w, 32.0), Sense::hover());
                if !label.is_empty() {
                    let g = ui.painter().layout_no_wrap(label, widgets::medium(12.5), tint);
                    let pill = Rect::from_min_size(pos2(r.left(), r.center().y - 12.0), vec2((g.size().x + 20.0).min(counter_w), 24.0));
                    ui.painter().rect(pill, 12.0, widgets::alpha(tint, 0.16), Stroke::new(1.0, widgets::alpha(tint, 0.45)), egui::StrokeKind::Inside);
                    ui.painter().with_clip_rect(pill).galley(pos2(pill.center().x - g.size().x / 2.0, pill.center().y - g.size().y / 2.0), g, tint);
                    if !tip.is_empty() {
                        resp.on_hover_text(tip);
                    }
                }
                if findui::tool(ui, egui::Id::unique("find-prev"), Glyph::Up, t("Précédent (Maj-Entrée, Maj-F3)"), count > 0) {
                    prev = true;
                }
                ui.add_space(4.0);
                if findui::tool(ui, egui::Id::unique("find-next"), Glyph::Down, t("Suivant (Entrée, F3)"), count > 0) {
                    next = true;
                }
                // L'erreur du motif, en clair.
                if self.find.regex
                    && let Some((msg, _)) = findui::regex_problem(&self.find.query)
                {
                    ui.add_space(12.0);
                    ui.label(egui::RichText::new(msg).size(12.5).color(theme::DANGER));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if findui::tool(ui, egui::Id::unique("find-close"), Glyph::Icon(Icon::Cross), t("Fermer (Échap)"), true) {
                        close = true;
                    }
                });
            });
            if self.find.show_replace {
                ui.horizontal(|ui| {
                    let left = ui.cursor().left();
                    ui.add_space(chevron_w + gap);
                    let _ = left;
                    let hint = if self.find.regex { t("Remplacer par ($1, ${nom}…)") } else { t("Remplacer par") };
                    let syntax = if self.find.regex { findui::Syntax::Replace } else { findui::Syntax::Plain };
                    findui::field_ex(ui, rid, &mut self.find.replace, hint, Icon::Edit, field_w, false, None, syntax);
                    ui.add_space(gap);
                    if findui::text_button(ui, egui::Id::unique("find-rep"), t("Remplacer"), crate::i18n::key("Entrée"), false, count > 0) {
                        rep = true;
                    }
                    ui.add_space(6.0);
                    if findui::text_button(ui, egui::Id::unique("find-rep-all"), &tr!("Tout remplacer ({})", count), "Ctrl-Alt-Entrée", true, count > 0) {
                        rep_all = true;
                    }
                    if self.find.regex {
                        ui.add_space(6.0);
                        if findui::tool(ui, egui::Id::unique("find-rep-help"), Glyph::Icon(Icon::Help), t("Aide des expressions régulières"), true) {
                            help_at = Some((true, ui.min_rect().left_bottom()));
                        }
                    }
                    // Aperçu : l'occurrence visée et ce qu'elle deviendra.
                    if let Some((before, after)) = &preview {
                        ui.add_space(14.0);
                        let w = ui.available_width() - 8.0;
                        if w > 120.0 {
                            findui::replace_preview(ui, before, after, w);
                        }
                    }
                });
            }
        });
        // Un filet de couleur sous la barre : bleu de la recherche, vert du remplacement.
        let card = shown.response.rect;
        let top = Rect::from_min_size(pos2(card.left(), card.bottom() - 1.0), vec2(card.width(), 1.5));
        let tints = if self.find.show_replace { [findui::FIND_TINT, findui::REPLACE_TINT] } else { [findui::FIND_TINT, findui::MASK_TINT] };
        widgets::gradient_rule(ui.painter(), top, tints[0], tints[1]);
        if let Some((replace, at)) = help_at {
            self.find.help = if self.find.help.is_some() { None } else { Some((replace, at)) };
        }
        if let Some((replace, at)) = self.find.help {
            let (insert, close_help) = findui::regex_help(ui.ctx(), at, replace);
            if let Some(tok) = insert {
                findui::insert_token(if replace { &mut self.find.replace } else { &mut self.find.query }, tok);
                ui.memory_mut(|m| m.request_focus(if replace { rid } else { qid }));
            }
            if close_help && help_at.is_none() {
                self.find.help = None;
            }
        }
        let _ = toggled;
        self.refresh_find();
        if next {
            self.find_step(true);
        }
        if prev {
            self.find_step(false);
        }
        if rep {
            self.replace_one();
        }
        if rep_all {
            self.replace_all();
        }
        if close {
            self.find.open = false;
            self.find.cache = None;
            self.find.help = None;
            if let Some(t) = self.editor() {
                t.view.find_matches = Arc::new(Vec::new());
                t.view.replace_preview = None;
                t.view.focus();
            }
        }
    }

    fn search_tab_ui(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let root = self.root.clone();
        let index = self.active;
        let Some(Tab::Search(tab)) = self.tabs.get_mut(index) else {
            return;
        };
        let outcome = {
            let s = tab.job.shared.lock().unwrap();
            let head = crate::searchview::Header {
                title: tab.title.clone().unwrap_or_else(|| format!("« {} »", tab.query)),
                replace: tab.replace.as_deref(),
                replaced: tab.replaced.as_deref(),
                done: s.done,
                took_ms: s.took.map(|d| d.as_secs_f64() * 1000.0),
                error: s.error.clone(),
            };
            crate::searchview::show(ui, &root, &head, &s.items, &mut tab.view)
        };
        tab.selected = tab.view.selected;
        let (mut do_replace, mut open) = (false, None);
        match outcome {
            crate::searchview::Outcome::Open(p, l, c) => open = Some((p, l, c)),
            crate::searchview::Outcome::Replace => do_replace = true,
            crate::searchview::Outcome::Multibuffer => {
                self.multibuffer_from_search(index);
                return;
            }
            crate::searchview::Outcome::None => {}
        }
        if let Some(Tab::Search(tab)) = self.tabs.get_mut(index)
            && tab.auto_apply
            && tab.job.shared.lock().unwrap().done
        {
            tab.auto_apply = false;
            do_replace = true;
        }
        if do_replace {
            self.project_replace(ctx, index);
        }
        if let Some((path, line, col)) = open {
            self.open(ctx, &path, Some((line, col)));
        }
    }

    // ------------------------------------------------------------------ sélecteurs

    /// Un sélecteur (celui de la palette de csvfab) : champ de saisie, liste filtrée, flèches et
    /// Entrée. Renvoie l'indice choisi et si Maj était enfoncée.
    #[allow(clippy::too_many_arguments)]
    fn picker(ctx: &egui::Context, title: &str, hint: &str, query: &mut String, rows: &[PickRow], selected: &mut usize, footer: &str, width: f32) -> Option<(usize, bool)> {
        Self::picker_at(ctx, title, hint, query, rows, selected, footer, width, None, None)
    }

    /// Le sélecteur, centré en haut de l'écran, ou déroulé depuis `anchor` (coin haut-gauche),
    /// comme un menu.
    #[allow(clippy::too_many_arguments)]
    fn picker_at(ctx: &egui::Context, title: &str, hint: &str, query: &mut String, rows: &[PickRow], selected: &mut usize, footer: &str, width: f32, anchor: Option<egui::Pos2>, browse: Option<&str>) -> Option<(usize, bool)> {
        Self::picker_lazy(ctx, title, hint, query, rows.len(), &|i| rows[i].clone(), selected, footer, width, anchor, browse)
    }

    /// [`Self::picker_at`] sur `n` lignes faites à la demande par `make_row` : seules les lignes
    /// visibles (13) le sont, à chaque image, au lieu de toutes celles de la liste.
    #[allow(clippy::too_many_arguments)]
    /// La ligne qu'on vient de demander de retirer de la liste du sélecteur (voir
    /// [`PickRow::removable`]), une seule fois.
    fn picker_removed(ctx: &egui::Context) -> Option<usize> {
        ctx.data_mut(|d| d.remove_temp::<usize>(egui::Id::unique(PICK_REMOVE)))
    }

    fn picker_lazy(ctx: &egui::Context, title: &str, hint: &str, query: &mut String, n: usize, make_row: &dyn Fn(usize) -> PickRow, selected: &mut usize, footer: &str, width: f32, anchor: Option<egui::Pos2>, browse: Option<&str>) -> Option<(usize, bool)> {
        const ROW: f32 = 34.0;
        const SHOWN: usize = 13;
        let mut prof = crate::prof::Frame::new();
        let (up, down, enter, shift_enter, pgup, pgdn) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::SHIFT, Key::Enter),
                i.consume_key(Modifiers::NONE, Key::PageUp),
                i.consume_key(Modifiers::NONE, Key::PageDown),
            )
        });
        // Maj-Suppr : retirer la ligne choisie, si elle peut l'être.
        if n > 0 && *selected < n && make_row(*selected).removable && ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Delete)) {
            let at = *selected;
            ctx.data_mut(|d| d.insert_temp(egui::Id::unique(PICK_REMOVE), at));
        }
        if n > 0 {
            if down {
                *selected = (*selected + 1).min(n - 1);
            }
            if up {
                *selected = selected.saturating_sub(1);
            }
            if pgdn {
                *selected = (*selected + SHOWN).min(n - 1);
            }
            if pgup {
                *selected = selected.saturating_sub(SHOWN);
            }
        }
        // La molette fait défiler la liste (la sélection suit) : au-delà des 13 lignes visibles,
        // tout reste accessible sans le clavier.
        // Lignes de molette, ou pixels de pavé tactile (cumulés d'une image à l'autre).
        let rows_moved: f32 = ctx.input(|i| {
            i.events
                .iter()
                .map(|e| match e {
                    egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta, .. } => -delta.y,
                    egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Page, delta, .. } => -delta.y * SHOWN as f32,
                    egui::Event::MouseWheel { delta, .. } => -delta.y / ROW,
                    _ => 0.0,
                })
                .sum()
        });
        if n > 0 && rows_moved != 0.0 {
            let id = egui::Id::unique("picker-wheel");
            let acc = ctx.data(|d| d.get_temp::<f32>(id).unwrap_or(0.0)) + rows_moved;
            let steps = acc.trunc();
            ctx.data_mut(|d| d.insert_temp(id, acc - steps));
            *selected = (*selected as isize + steps as isize).clamp(0, n as isize - 1) as usize;
        }
        *selected = (*selected).min(n.saturating_sub(1));
        let screen = ctx.content_rect();
        let width = width.min(screen.width() - 40.0);
        let mut chosen = None;
        let mut changed = false;
        let frame = if anchor.is_some() { widgets::menu_frame().inner_margin(0) } else {
            Frame::new().fill(theme::SOLID).stroke(Stroke::new(1.0, theme::BORDER_STRONG)).corner_radius(14).inner_margin(0).shadow(egui::Shadow {
                offset: [0, 28],
                blur: 70,
                spread: 0,
                color: Color32::from_black_alpha(150),
            })
        };
        let pos = match anchor {
            Some(a) => pos2(a.x.min(screen.right() - width - 8.0).max(screen.left() + 4.0), a.y),
            None => pos2(screen.center().x - width / 2.0, screen.top() + (screen.height() * 0.11).round()),
        };
        egui::Area::new(egui::Id::unique("picker")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                // Ligne de saisie, 52 de haut.
                let (row, _) = ui.allocate_exact_size(vec2(width, 52.0), Sense::hover());
                let pt = ui.painter().clone();
                let badge = Rect::from_center_size(pos2(row.min.x + 26.0, row.center().y), vec2(28.0, 28.0));
                pt.rect_filled(badge, 8.0, widgets::alpha(findui::FIND_TINT, if query.is_empty() { 0.10 } else { 0.18 }));
                icons::paint(&pt, Icon::Magnifier, Rect::from_center_size(badge.center(), vec2(16.0, 16.0)), findui::FIND_TINT);
                let esc = widgets::key_cap(&pt, row.max.x - 16.0, row.center().y, "Échap");
                let mut right = esc.min.x - 12.0;
                // Un bouton dans la ligne de saisie (« Parcourir… ») : toujours visible, sans
                // défiler. Choisi, il rend l'indice usize::MAX.
                if let Some(label) = browse {
                    let g = pt.layout_no_wrap(label.to_string(), widgets::semibold(12.5), theme::TEXT);
                    let br = Rect::from_min_max(pos2(right - g.size().x - 40.0, row.center().y - 15.0), pos2(right, row.center().y + 15.0));
                    let resp = ui.interact(br, egui::Id::unique("picker-browse"), Sense::click());
                    let h = widgets::ease(ctx, resp.id, resp.hovered());
                    pt.rect(br, 8.0, theme::mix(theme::RAISE, theme::RAISE_2, h), Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
                    icons::paint(&pt, Icon::Folder, Rect::from_min_size(pos2(br.min.x + 10.0, br.center().y - 8.0), vec2(16.0, 16.0)), theme::ACCENT_TEXT);
                    pt.galley(pos2(br.min.x + 32.0, widgets::snap(ctx, br.center().y - g.size().y / 2.0)), g, theme::TEXT);
                    if resp.on_hover_text(format!("{}  ·  Ctrl-O", t("Choisir n'importe quel dossier"))).clicked() {
                        chosen = Some((usize::MAX, false));
                    }
                    right = br.min.x - 12.0;
                }
                if !title.is_empty() {
                    let g = pt.layout_no_wrap(title.to_string(), FontId::proportional(12.0), theme::FAINT);
                    right -= g.size().x;
                    pt.galley(pos2(right, widgets::snap(ctx, row.center().y - g.size().y / 2.0)), g, theme::FAINT);
                    right -= 12.0;
                }
                let field = Rect::from_min_max(pos2(row.min.x + 50.0, row.min.y), pos2(right, row.max.y));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field).layout(Layout::left_to_right(Align::Center)));
                child.spacing_mut().interact_size.y = 0.0;
                let fresh_text = query.clone();
                let edit = child.add(
                    egui::TextEdit::singleline(query)
                        .font(FontId::proportional(16.0))
                        .text_color(theme::TEXT)
                        .frame(Frame::NONE)
                        .margin(Margin::ZERO)
                        .desired_width(field.width())
                        .hint_text(RichText::new(hint).size(16.0).color(theme::FAINT)),
                );
                // À l'ouverture, un texte pré-rempli (la sélection) est tout sélectionné : la
                // frappe le remplace.
                if !edit.has_focus() && !fresh_text.is_empty() {
                    findui::select_all(ctx, edit.id, &fresh_text);
                }
                keep_focus(&edit);
                changed = edit.changed();
                crate::prof::mark(&mut prof, "sélecteur : champ");
                pt.hline(row.x_range(), pt.round_to_pixel_center(row.max.y - 0.5), Stroke::new(1.0, theme::BORDER));
                widgets::gradient_rule(&pt, Rect::from_min_size(pos2(row.min.x, row.max.y - 1.5), vec2(row.width(), 1.5)), findui::FIND_TINT, findui::MASK_TINT);
                Frame::new().inner_margin(6).show(ui, |ui| {
                    let w = width - 12.0;
                    ui.set_width(w);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    if n == 0 {
                        let (r, _) = ui.allocate_exact_size(vec2(w, 70.0), Sense::hover());
                        let msg = if query.trim().is_empty() { t("Rien à afficher").to_string() } else { tr!("Rien ne correspond à « {} »", query.trim()) };
                        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, msg, FontId::proportional(13.0), theme::FAINT);
                        return;
                    }
                    let q = query.trim().to_string();
                    let offset = selected.saturating_sub(SHOWN - 1);
                    for i in offset..(offset + SHOWN).min(n) {
                        let row = &make_row(i);
                        let (r, resp) = ui.allocate_exact_size(vec2(w, ROW), Sense::click());
                        let sel = i == *selected;
                        let h = widgets::ease(ctx, resp.id, resp.hovered() && !sel);
                        let pt = ui.painter();
                        let tint = row.tint;
                        if sel {
                            let c = tint.unwrap_or(theme::ACCENT);
                            pt.rect(r, 8.0, theme::mix(theme::SOLID, c, 0.2), Stroke::new(1.0, widgets::alpha(c, 0.55)), egui::StrokeKind::Inside);
                            pt.rect_filled(Rect::from_min_size(pos2(r.min.x + 1.0, r.min.y + 8.0), vec2(3.0, r.height() - 16.0)), 1.5, c);
                        } else if h > 0.0 {
                            pt.rect_filled(r, 8.0, theme::RAISE_2.gamma_multiply(0.7 * h));
                        }
                        let cy = r.center().y;
                        let mut x = r.min.x + 12.0 + row.indent as f32 * 18.0;
                        if let Some(img) = &row.image
                            && crate::projicon::paint(ctx, pt, img, Rect::from_min_size(pos2(x, cy - 9.0), vec2(18.0, 18.0)))
                        {
                            x += 28.0;
                        } else if let (Some((icon, _)), Some(tc)) = (row.icon, tint) {
                            let br = Rect::from_center_size(pos2(x + 9.0, cy), vec2(24.0, 24.0));
                            pt.rect_filled(br, 7.0, widgets::alpha(tc, if sel { 0.32 } else { 0.18 }));
                            let ic = if icon.colored() { Color32::WHITE } else { tc };
                            icons::paint(pt, icon, Rect::from_center_size(br.center(), vec2(15.0, 15.0)), ic);
                            x += 30.0;
                        } else if let Some((icon, c)) = row.icon {
                            let c = if icon.colored() {
                                Color32::WHITE
                            } else if sel {
                                theme::ACCENT_TEXT
                            } else {
                                c
                            };
                            icons::paint(pt, icon, Rect::from_min_size(pos2(x, cy - 8.0), vec2(16.0, 16.0)), c);
                            x += 28.0;
                        } else if let Some((badge, color)) = row.badge {
                            let br = Rect::from_min_size(pos2(x, cy - 9.0), vec2(18.0, 18.0));
                            pt.rect_filled(br, 5.0, color.gamma_multiply(0.16));
                            pt.text(br.center(), egui::Align2::CENTER_CENTER, badge, widgets::semibold(11.0), color);
                            x += 28.0;
                        }
                        // Droite : la croix qui retire la ligne (au survol ou choisie), touches,
                        // groupe, texte.
                        let mut rx = r.max.x - 12.0;
                        if row.removable && (sel || ui.rect_contains_pointer(r)) {
                            let xr = Rect::from_center_size(pos2(rx - 11.0, cy), vec2(22.0, 22.0));
                            let x_resp = ui.interact(xr, egui::Id::unique(("picker-remove-x", i)), Sense::click());
                            let xh = widgets::ease(ctx, x_resp.id, x_resp.hovered());
                            let pt = ui.painter();
                            if xh > 0.0 {
                                pt.rect_filled(xr, 6.0, widgets::alpha(theme::RAISE_2, xh));
                            }
                            icons::paint(pt, Icon::Cross, Rect::from_center_size(xr.center(), vec2(12.0, 12.0)), theme::mix(theme::DECOR, theme::TEXT, xh));
                            if x_resp.on_hover_text(t("Retirer de la liste  ·  Maj-Suppr")).clicked() {
                                ctx.data_mut(|d| d.insert_temp(egui::Id::unique(PICK_REMOVE), i));
                            }
                            rx = xr.min.x - 8.0;
                        }
                        let pt = ui.painter();
                        if !row.keys.is_empty() {
                            rx = widgets::key_caps(pt, rx, cy, row.keys) - 10.0;
                        }
                        // Taille et date : deux colonnes fixes, alignées à droite, chiffres à chasse fixe.
                        if let Some((size, date)) = &row.file_meta {
                            let col = |pt: &egui::Painter, right: f32, text: &str, w: f32, c: Color32| {
                                let g = pt.layout_no_wrap(text.to_string(), FontId::proportional(11.5), c);
                                pt.galley(pos2(right - g.size().x, widgets::snap(ctx, cy - g.size().y / 2.0)), g, c);
                                right - w
                            };
                            let dim = if sel { theme::MUTED } else { theme::FAINT };
                            rx = col(pt, rx, date, 64.0, dim);
                            rx = col(pt, rx - 6.0, size, 56.0, dim) - 6.0;
                        }
                        if !row.right.is_empty() {
                            let g = pt.layout_no_wrap(row.right.clone(), FontId::proportional(12.0), theme::FAINT);
                            rx -= g.size().x;
                            pt.galley(pos2(rx, widgets::snap(ctx, cy - g.size().y / 2.0)), g, theme::FAINT);
                            rx -= 10.0;
                        }
                        if !row.group.is_empty() {
                            let g = pt.layout_no_wrap(row.group.to_string(), FontId::proportional(11.0), theme::MUTED);
                            let gr = Rect::from_min_size(pos2(rx - g.size().x - 14.0, cy - 9.0), vec2(g.size().x + 14.0, 18.0));
                            let (gb, gt) = match tint {
                                Some(c) => (widgets::alpha(c, 0.17), theme::mix(c, theme::TEXT, 0.1)),
                                None => (theme::RAISE_2, theme::MUTED),
                            };
                            pt.rect_filled(gr, 9.0, gb);
                            pt.galley(pos2(gr.min.x + 7.0, widgets::snap(ctx, cy - g.size().y / 2.0)), g, gt);
                            rx = gr.min.x - 10.0;
                        }
                        let base = match row.main_color {
                            Some(c) => if sel { theme::mix(c, theme::TEXT, 0.2) } else { c },
                            None if sel => theme::TEXT,
                            None => theme::mix(theme::MUTED, theme::TEXT, 0.7),
                        };
                        let hits = if q.is_empty() { Vec::new() } else { widgets::fuzzy(&q, &row.main).map(|h| h.1).unwrap_or_default() };
                        let mut job = widgets::highlighted(&row.main, &hits, 13.5, base);
                        if !row.detail.is_empty() {
                            job.append(&format!("   {}", row.detail), 0.0, egui::text::TextFormat::simple(FontId::proportional(12.0), theme::FAINT));
                        }
                        job.wrap = egui::text::TextWrapping { max_width: (rx - x).max(40.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                        let g = pt.layout_job(job);
                        pt.galley(pos2(x, widgets::snap(ctx, cy - g.size().y / 2.0)), g, base);
                        if resp.clicked() {
                            chosen = Some((i, ui.input(|i| i.modifiers.shift)));
                        }
                    }
                });
                crate::prof::mark(&mut prof, "sélecteur : lignes");
                if !footer.is_empty() {
                    let (fr, _) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
                    let pt = ui.painter();
                    pt.hline(fr.x_range(), pt.round_to_pixel_center(fr.min.y + 0.5), Stroke::new(1.0, theme::BORDER));
                    // Un compte en tête entre \u{2} et \u{3} (« 12 / 4 310 symboles ») : en vert.
                    let font = FontId::proportional(11.5);
                    let mut job = egui::text::LayoutJob::default();
                    match footer.strip_prefix('\u{2}').and_then(|r| r.split_once('\u{3}')) {
                        Some((hit, rest)) => {
                            job.append(hit, 0.0, egui::text::TextFormat::simple(widgets::semibold(11.5), theme::SUCCESS));
                            job.append(rest, 0.0, egui::text::TextFormat::simple(font, theme::FAINT));
                        }
                        None => job.append(footer, 0.0, egui::text::TextFormat::simple(font, theme::FAINT)),
                    }
                    let g = pt.layout_job(job);
                    pt.galley(pos2(fr.min.x + 16.0, fr.center().y - g.size().y / 2.0), g, theme::FAINT);
                }
            });
        });
        crate::prof::mark(&mut prof, "sélecteur : pied");
        if let Some(p) = prof {
            p.finish("  sélecteur");
        }
        if changed {
            *selected = 0;
        }
        if (enter || shift_enter) && n > 0 && chosen.is_none() {
            chosen = Some((*selected, shift_enter));
        }
        chosen
    }

    /// En tête d'image : le focus revient où il était quand un dialogue se ferme, et l'anneau de
    /// focus suit Tab, jusqu'au prochain clic.
    fn track_focus(&mut self, ctx: &egui::Context) {
        let (focused, modal) = ctx.memory(|m| (m.focused(), m.top_modal_layer().is_some()));
        if !modal {
            if self.modal_back.1 && focused.is_none() && let Some(id) = self.modal_back.0 {
                ctx.memory_mut(|m| m.request_focus(id));
            } else {
                self.modal_back.0 = focused;
            }
        }
        self.modal_back.1 = modal;
        ctx.input(|i| {
            if i.key_pressed(Key::Tab) {
                self.keyboard_nav = true;
            } else if i.pointer.any_pressed() {
                self.keyboard_nav = false;
            }
        });
    }

    fn overlay_ui(&mut self, ctx: &egui::Context) {
        if matches!(self.overlay, Overlay::None) {
            return;
        }
        let own_escape = matches!(&self.overlay, Overlay::FindFiles(f) if f.help_open());
        if !own_escape && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            // La palette a montré une destination : retour où l'on était.
            if let Overlay::Palette { mut goto, .. } = std::mem::replace(&mut self.overlay, Overlay::None)
                && goto.moved()
            {
                self.goto_restore(ctx, &mut goto);
                return;
            }
            if let Some(t) = self.editor() {
                t.view.focus();
            }
            return;
        }
        if self.git_overlay(ctx) {
            return;
        }
        // La palette en « aller à » : ses propres lignes, l'aperçu dans l'éditeur.
        if let Overlay::Palette { query, goto, .. } = &mut self.overlay {
            match gotoany::parse(query) {
                gotoany::Parsed::Goto { file, target } => {
                    self.goto_palette(ctx, file, target);
                    return;
                }
                gotoany::Parsed::Palette(_) if goto.moved() => {
                    let mut st = std::mem::take(goto);
                    self.goto_restore(ctx, &mut st);
                    if let Overlay::Palette { goto, .. } = &mut self.overlay {
                        *goto = st;
                    }
                }
                gotoany::Parsed::Palette(_) => {}
            }
        }
        let mut action: Option<Action> = None;
        let mut prof = crate::prof::Frame::new();
        let index = self.indexer.current();
        let root = self.root.clone();
        let mono = FontId::monospace(theme::code_size((self.settings.code_font_size - 1.5).max(10.0)));
        let recent_files = self.recent_files.clone();
        // Dossiers exclus, relatifs au projet : leurs symboles n'apparaissent pas dans Ctrl-N.
        let excluded_rel: Vec<PathBuf> = self.excluded.iter().filter_map(|d| d.strip_prefix(&root).ok().map(Path::to_path_buf)).collect();
        let codegen_lang = match self.tabs.get(self.active) {
            Some(Tab::Editor(e)) => e.doc.language,
            _ => Language::Plain,
        };
        // Les fenêtres de refactorisation s'ouvrent sous le curseur (position de l'image d'avant).
        let refactor_at = match self.tabs.get(self.active) {
            Some(Tab::Editor(e)) if e.view.caret_screen != egui::Pos2::ZERO => Some(e.view.caret_screen),
            _ => None,
        };
        match &mut self.overlay {
            Overlay::None | Overlay::Rebase(_) | Overlay::HunkPick(_) | Overlay::Shelf(_) => {}
            Overlay::Files { query, job, selected, cache, compare } => {
                let (total, done, err) = {
                    let s = job.shared.lock().unwrap();
                    if cache.0 != *query || cache.1 != s.items.len() {
                        // Même requête, de nouveaux fichiers arrivés : seuls ceux-là sont notés et
                        // fusionnés aux meilleurs (tri stable : même ordre qu'en notant tout). Le
                        // parcours de 100 000 fichiers ne renote plus tout à chaque image.
                        // Au plus 16 000 fichiers notés par image (quelques ms) : une nouvelle
                        // requête sur 100 000 fichiers se classe en quelques images, la liste
                        // s'affinant, sans en figer une.
                        const PER_FRAME: usize = 16_000;
                        let from = if cache.0 == *query { cache.1.min(s.items.len()) } else { 0 };
                        let to = (from + PER_FRAME).min(s.items.len());
                        let mut scored: Vec<(i64, String)> = if from == 0 { Vec::new() } else { std::mem::take(&mut cache.2) };
                        // Les 200 meilleurs nouveaux seulement sont triés (score décroissant, puis
                        // ordre d'arrivée : celui du tri stable de tous).
                        let mut fresh: Vec<(i64, usize)> = s.items[from..to].iter().enumerate().filter_map(|(k, p)| search::fuzzy_score(p, query).map(|sc| (sc, k))).collect();
                        let order = |a: &(i64, usize), b: &(i64, usize)| b.0.cmp(&a.0).then(a.1.cmp(&b.1));
                        if fresh.len() > 200 {
                            fresh.select_nth_unstable_by(199, order);
                            fresh.truncate(200);
                        }
                        fresh.sort_unstable_by(order);
                        scored.extend(fresh.into_iter().map(|(sc, k)| (sc, s.items[from + k].clone())));
                        scored.sort_by(|a, b| b.0.cmp(&a.0));
                        scored.truncate(200);
                        *cache = (query.clone(), to, scored);
                        if to < s.items.len() {
                            ctx.request_repaint();
                        }
                    }
                    (s.items.len(), s.done, s.error.clone())
                };
                // Seules les lignes visibles sont faites (13 sur 200), avec leur taille et leur
                // date : pas les 200 à chaque image.
                let git_marks = &self.git_marks.1;
                let row = |k: usize| {
                    let p = &cache.2[k].1;
                    let (dir, name) = p.rsplit_once('/').unwrap_or(("", p));
                    let abs = root.join(p);
                    let icon = icons::file_icon(name);
                    PickRow {
                        main: name.to_string(),
                        detail: dir.to_string(),
                        icon: Some((icon, if icon.colored() { Color32::WHITE } else { theme::ACCENT_TEXT })),
                        main_color: git_marks.get(&abs).copied(),
                        file_meta: crate::filemeta::meta(&abs).map(|(size, at)| (crate::filemeta::size(size), crate::filemeta::date(at))),
                        ..Default::default()
                    }
                };
                crate::prof::mark(&mut prof, "sélecteur : classement");
                let footer = err.unwrap_or(if done { format!("{total} fichiers") } else { format!("{total} fichiers…") });
                let title = if *compare { t("Comparer le fichier actif avec…") } else { "" };
                if let Some((i, _)) = Self::picker_lazy(ctx, title, t("Fichier…"), query, cache.2.len(), &row, selected, &footer, 760.0, None, None) {
                    let p = root.join(&cache.2[i].1);
                    action = Some(if *compare { Action::CompareWith(p) } else { Action::Open(p, None, None) });
                }
            }
            Overlay::Recent { query, selected, items } => {
                let shown: Vec<&PathBuf> = items
                    .iter()
                    .filter(|p| query.is_empty() || search::fuzzy_score(&p.strip_prefix(&root).unwrap_or(p).to_string_lossy(), query).is_some())
                    .collect();
                // Seules les lignes visibles sont faites (avec leur taille et leur date).
                let git_marks = &self.git_marks.1;
                let row = |k: usize| {
                    let p = shown[k];
                    let rel = p.strip_prefix(&root).unwrap_or(p);
                    let name = rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let dir = rel.parent().map(|d| d.display().to_string()).unwrap_or_default();
                    let icon = icons::file_icon(&name);
                    PickRow {
                        main: name,
                        detail: dir,
                        icon: Some((icon, if icon.colored() { Color32::WHITE } else { theme::ACCENT_TEXT })),
                        main_color: git_marks.get(p).copied(),
                        file_meta: crate::filemeta::meta(p).map(|(size, at)| (crate::filemeta::size(size), crate::filemeta::date(at))),
                        ..Default::default()
                    }
                };
                if let Some((i, _)) = Self::picker_lazy(ctx, t("Fichiers récents"), t("Fichier…"), query, shown.len(), &row, selected, "", 640.0, None, None) {
                    action = Some(Action::Open(shown[i].clone(), None, None));
                }
            }
            Overlay::Scripts { query, selected, items } => {
                let shown: Vec<&crate::scripts::Script> = items
                    .iter()
                    .filter(|s| query.is_empty() || search::fuzzy_score(&format!("{} {} {}", s.name, s.tool, s.dir.strip_prefix(&root).unwrap_or(&s.dir).display()), query).is_some())
                    .collect();
                let rows: Vec<PickRow> = shown
                    .iter()
                    .map(|s| {
                        let rel = s.dir.strip_prefix(&root).unwrap_or(&s.dir).display().to_string();
                        let recent = self.script_recent.iter().any(|(d, n)| *d == s.dir && *n == s.name);
                        PickRow {
                            main: s.name.clone(),
                            detail: s.body.chars().take(160).collect(),
                            badge: Some((s.tool, if recent { theme::ACCENT_TEXT } else { theme::FAINT })),
                            right: rel,
                            ..Default::default()
                        }
                    })
                    .collect();
                if let Some((i, shift)) = Self::picker(ctx, t("Scripts du projet"), t("Script…"), query, &rows, selected, t("Entrée : lancer · Maj-Entrée : voir sa définition"), 720.0) {
                    let s = shown[i].clone();
                    action = Some(if shift { Action::Open(s.file.clone(), Some(s.line), None) } else { Action::RunScript(s) });
                }
            }
            Overlay::ProjectIcon { query, selected, items } => {
                let detected = crate::projicon::detect(&root);
                let q = query.trim().to_string();
                let shown: Vec<&PathBuf> = items.iter().filter(|p| q.is_empty() || search::fuzzy_score(&p.strip_prefix(&root).unwrap_or(p).to_string_lossy(), &q).is_some()).collect();
                let rel = |p: &Path| p.strip_prefix(&root).unwrap_or(p).display().to_string();
                let mut rows = vec![PickRow {
                    main: t("Automatique").to_string(),
                    detail: detected.as_deref().map_or_else(|| t("Aucune trouvée : le dossier").to_string(), rel),
                    image: detected.clone(),
                    icon: Some((Icon::Sparkle, theme::ACCENT_TEXT)),
                    ..Default::default()
                }];
                rows.extend(shown.iter().map(|p| PickRow {
                    main: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    detail: p.parent().map(|d| rel(d)).unwrap_or_default(),
                    image: Some((*p).clone()),
                    icon: Some((Icon::IjImage, theme::MUTED)),
                    file_meta: crate::filemeta::meta(p).map(|(size, at)| (crate::filemeta::size(size), crate::filemeta::date(at))),
                    ..Default::default()
                }));
                rows.push(PickRow { main: t("Image…").to_string(), detail: t("Choisir une image du disque (SVG, PNG, ICO…)").to_string(), icon: Some((Icon::Open, theme::MUTED)), ..Default::default() });
                rows.push(PickRow { main: t("Aucune : le dossier").to_string(), detail: t("L'icône de dossier, toujours").to_string(), icon: Some((Icon::Folder, theme::ACCENT_TEXT)), ..Default::default() });
                if let Some((i, _)) = Self::picker(ctx, t("Icône du projet"), t("Image…"), query, &rows, selected, t("Entrée : choisir  ·  détectée : .idea/icon.svg, favicon, logo…"), 640.0) {
                    let n = shown.len();
                    let choice = if i == 0 {
                        Some(None)
                    } else if i <= n {
                        Some(Some(shown[i - 1].to_string_lossy().into_owned()))
                    } else if i == n + 2 {
                        Some(Some(String::new()))
                    } else {
                        None
                    };
                    self.overlay = Overlay::None;
                    match choice {
                        Some(c) => self.set_project_icon(ctx, c),
                        None => {
                            self.dialog_for_icon = true;
                            self.start_dialog(ctx, DialogKind::OpenFile);
                        }
                    }
                    return;
                }
            }
            Overlay::AiFix(f) => match f.hunk.show(ctx) {
                crate::hunkview::HunkAction::Revert => action = Some(Action::AiApply),
                crate::hunkview::HunkAction::Close => {
                    self.overlay = Overlay::None;
                    if let Some(p) = &mut self.ai_panel {
                        p.outcome = crate::aiview::Outcome::Error(t("Correction rejetée.").into());
                    }
                    return;
                }
                _ => {}
            },
            Overlay::GitHunk(h) => match h.show(ctx) {
                crate::hunkview::HunkAction::None => {}
                crate::hunkview::HunkAction::Close => {
                    self.overlay = Overlay::None;
                    return;
                }
                crate::hunkview::HunkAction::Revert => action = Some(Action::RevertHunk(h.change.clone(), h.old.clone(), h.version)),
                crate::hunkview::HunkAction::Go(i) => action = Some(Action::GitGo(i)),
            },
            Overlay::ZipPut(link) => {
                let free = widgets::enter_is_free(ctx);
                let (enter, esc) = ctx.input_mut(|i| (free && i.consume_key(Modifiers::NONE, Key::Enter), i.consume_key(Modifiers::NONE, Key::Escape)));
                let (mut go, mut always, mut cancel) = (enter, false, esc);
                let screen = ctx.content_rect();
                let zip_name = link.zip.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                egui::Area::new(egui::Id::unique("zip-put")).anchor(egui::Align2::CENTER_TOP, vec2(0.0, screen.height() * 0.2)).order(egui::Order::Foreground).show(ctx, |ui| {
                    overlay_frame().inner_margin(16).show(ui, |ui| {
                        widgets::capture_input(ui);
                        ui.set_width(460.0);
                        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                            icons::paint_color(ui.painter(), icons::file_icon(&zip_name), r);
                            ui.label(RichText::new(t("Remettre dans l'archive ?")).font(widgets::medium(15.0)).color(theme::TEXT));
                        });
                        ui.add_space(4.0);
                        ui.label(RichText::new(tr!("« {} » a été enregistré. Le remettre dans « {} » ? L'archive sera réécrite.", link.entry, link.zip.display())).size(13.0).color(theme::MUTED));
                        ui.add_space(8.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::action_button(ui, t("Remettre"), true).clicked() {
                                go = true;
                            }
                            if widgets::action_button(ui, t("Toujours pour ce fichier"), false).clicked() {
                                always = true;
                            }
                            if widgets::action_button(ui, t("Pas maintenant"), false).clicked() {
                                cancel = true;
                            }
                        });
                    });
                });
                if go || always {
                    let link = link.clone();
                    if always && let Some(l) = self.zip_links.get_mut(&link.tmp) {
                        l.always = true;
                    }
                    self.overlay = Overlay::None;
                    self.zip_put_back(ctx, link);
                    return;
                } else if cancel {
                    self.overlay = Overlay::None;
                    return;
                }
            }
            Overlay::DeleteFiles { paths } => {
                let free = widgets::enter_is_free(ctx);
                let (enter, esc) = ctx.input_mut(|i| (free && i.consume_key(Modifiers::NONE, Key::Enter), i.consume_key(Modifiers::NONE, Key::Escape)));
                let mut go = enter;
                let mut cancel = esc;
                let screen = ctx.content_rect();
                let root = self.root.clone();
                let resp = egui::Area::new(egui::Id::unique("delete-files")).anchor(egui::Align2::CENTER_TOP, vec2(0.0, screen.height() * 0.2)).order(egui::Order::Foreground).show(ctx, |ui| {
                    overlay_frame().inner_margin(16).show(ui, |ui| {
                        widgets::capture_input(ui);
                        ui.set_width(440.0);
                        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                            icons::paint(ui.painter(), Icon::Trash, r, theme::DANGER);
                            let title = if paths.len() > 1 { tr!("Mettre {} éléments à la corbeille ?", paths.len()) } else { t("Mettre à la corbeille ?").to_string() };
                            ui.label(RichText::new(title).font(widgets::medium(15.0)).color(theme::TEXT));
                        });
                        ui.add_space(4.0);
                        for p in paths.iter().take(8) {
                            let rel = p.strip_prefix(&root).unwrap_or(p).display().to_string();
                            let dir = if p.is_dir() { "/" } else { "" };
                            ui.horizontal(|ui| {
                                ui.add_space(4.0);
                                let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                icons::paint_color(ui.painter(), if p.is_dir() { Icon::IjFolder } else { icons::file_icon(&name) }, r);
                                ui.label(RichText::new(format!("{rel}{dir}")).size(13.0).color(theme::TEXT));
                            });
                        }
                        if paths.len() > 8 {
                            ui.label(RichText::new(tr!("… et {} autre(s)", paths.len() - 8)).size(12.0).color(theme::MUTED));
                        }
                        ui.add_space(4.0);
                        ui.label(RichText::new(t("Les onglets de ces fichiers seront fermés. La corbeille du système permet de les restaurer.")).size(12.0).color(theme::MUTED));
                        ui.add_space(8.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if widgets::action_button(ui, t("Mettre à la corbeille"), true).clicked() {
                                go = true;
                            }
                            if widgets::action_button(ui, t("Ne rien supprimer"), false).clicked() {
                                cancel = true;
                            }
                        });
                    });
                });
                let outside = ctx.input(|i| i.pointer.any_pressed()) && !resp.response.contains_pointer();
                if go {
                    let paths = std::mem::take(paths);
                    self.overlay = Overlay::None;
                    self.delete_files(ctx, paths);
                    return;
                } else if cancel || outside {
                    self.overlay = Overlay::None;
                    return;
                }
            }
            Overlay::DeployMenu { selected } => {
                const ITEMS: [(Cmd, &str, Key); 5] = [
                    (Cmd::DeployUploadFile, "U", Key::U),
                    (Cmd::DeployCompare, "D", Key::D),
                    (Cmd::DeployDownloadFile, "R", Key::R),
                    (Cmd::DeployUploadChanged, "A", Key::A),
                    (Cmd::Deployments, "S", Key::S),
                ];
                let n = ITEMS.len();
                let mut chosen = None;
                let (up, down, enter) = ctx.input_mut(|i| {
                    for (k, (cmd, _, key)) in ITEMS.iter().enumerate() {
                        if i.consume_key(Modifiers::NONE, *key) || i.consume_key(Modifiers::COMMAND, *key) {
                            chosen = Some(*cmd);
                            *selected = k;
                        }
                    }
                    // Les lettres ne doivent pas arriver dans l'éditeur.
                    if chosen.is_some() {
                        i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
                    }
                    (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::Enter))
                });
                if down {
                    *selected = (*selected + 1) % n;
                }
                if up {
                    *selected = (*selected + n - 1) % n;
                }
                let file = match self.tabs.get(self.active) {
                    Some(Tab::Editor(t)) => t.doc.path.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().into_owned()),
                    _ => None,
                };
                let screen = ctx.content_rect();
                let resp = egui::Area::new(egui::Id::unique("deploy-menu")).anchor(egui::Align2::CENTER_TOP, vec2(0.0, screen.height() * 0.18)).order(egui::Order::Foreground).show(ctx, |ui| {
                    overlay_frame().inner_margin(6).show(ui, |ui| {
                        ui.set_min_width(440.0);
                        ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
                        ui.add_space(4.0);
                        let head = match &file {
                            Some(f) => tr!("Déploiement · {}", f),
                            None => t("Déploiement").to_string(),
                        };
                        ui.label(RichText::new(format!("  {head}")).color(theme::MUTED).size(12.5));
                        ui.add_space(4.0);
                        for (k, (cmd, letter, _)) in ITEMS.iter().enumerate() {
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(440.0), 38.0), Sense::click());
                            if resp.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                                *selected = k;
                            }
                            if k == *selected {
                                ui.painter().rect_filled(r, 7.0, theme::PAIR_FILL);
                            }
                            icons::paint(ui.painter(), commands::icon(*cmd).unwrap_or(Icon::Push), Rect::from_center_size(pos2(r.left() + 20.0, r.center().y), vec2(15.0, 15.0)), commands::tone(*cmd).color());
                            let label = match cmd {
                                Cmd::DeployUploadFile => t("Envoyer le fichier sur le serveur"),
                                Cmd::DeployCompare => t("Comparer avec la version du serveur"),
                                Cmd::DeployDownloadFile => t("Récupérer le fichier du serveur"),
                                Cmd::DeployUploadChanged => t("Envoyer les fichiers non commités"),
                                _ => t("Déploiements…"),
                            };
                            ui.painter().text(pos2(r.left() + 40.0, r.center().y), egui::Align2::LEFT_CENTER, label, widgets::medium(13.5), theme::TEXT);
                            let keys = if k < 2 { format!("Ctrl-{letter}  ·  {letter}") } else { letter.to_string() };
                            ui.painter().text(pos2(r.right() - 14.0, r.center().y), egui::Align2::RIGHT_CENTER, keys, FontId::monospace(12.0), theme::MUTED);
                            if resp.clicked() {
                                chosen = Some(*cmd);
                            }
                        }
                    });
                });
                let outside = ctx.input(|i| i.pointer.any_pressed()) && !resp.response.contains_pointer();
                let escape = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
                if let Some(cmd) = chosen.or(enter.then(|| ITEMS[*selected].0)) {
                    self.overlay = Overlay::None;
                    self.run(ctx, cmd);
                    return;
                } else if outside || escape {
                    self.overlay = Overlay::None;
                    return;
                }
            }
            Overlay::DeployPick { op, paths, ids, selected } => {
                let n = ids.len();
                let (up, down, enter) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::Enter)));
                if down {
                    *selected = (*selected + 1) % n.max(1);
                }
                if up {
                    *selected = (*selected + n.max(1) - 1) % n.max(1);
                }
                let mut clicked = None;
                let screen = ctx.content_rect();
                let title = match op {
                    DeployOp::Upload if paths.len() > 1 => tr!("Envoyer {} fichiers vers…", paths.len()),
                    DeployOp::Upload => t("Envoyer vers…").to_string(),
                    DeployOp::Download => t("Récupérer depuis…").to_string(),
                    DeployOp::Compare => t("Comparer avec…").to_string(),
                };
                let resp = egui::Area::new(egui::Id::unique("deploy-pick")).anchor(egui::Align2::CENTER_TOP, vec2(0.0, screen.height() * 0.18)).order(egui::Order::Foreground).show(ctx, |ui| {
                    overlay_frame().inner_margin(6).show(ui, |ui| {
                        ui.set_min_width(420.0);
                        ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
                        ui.add_space(4.0);
                        ui.label(RichText::new(format!("  {title}")).color(theme::MUTED).size(12.5));
                        ui.add_space(4.0);
                        for (i, id) in ids.iter().enumerate() {
                            let Some(d) = self.deploys.deployments.iter().find(|d| &d.id == id) else { continue };
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(420.0), 44.0), Sense::click());
                            if resp.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                                *selected = i;
                            }
                            if i == *selected {
                                ui.painter().rect_filled(r, 7.0, theme::PAIR_FILL);
                            }
                            icons::paint(ui.painter(), if *op == DeployOp::Download { Icon::Pull } else { Icon::Push }, Rect::from_center_size(pos2(r.left() + 20.0, r.center().y), vec2(15.0, 15.0)), theme::ACCENT_TEXT);
                            ui.painter().text(pos2(r.left() + 40.0, r.top() + 15.0), egui::Align2::LEFT_CENTER, &d.name, widgets::medium(13.5), theme::TEXT);
                            let remote = paths.first().and_then(|p| d.remote_of(p)).unwrap_or_default();
                            ui.painter().text(pos2(r.left() + 40.0, r.top() + 32.0), egui::Align2::LEFT_CENTER, format!("{}  {}", d.address(), remote), FontId::proportional(11.5), theme::MUTED);
                            if resp.clicked() {
                                clicked = Some(i);
                            }
                        }
                    });
                });
                let outside = ctx.input(|i| i.pointer.any_pressed()) && !resp.response.contains_pointer();
                if let Some(i) = clicked.or(enter.then_some(*selected)) {
                    let (op, paths, id) = (*op, std::mem::take(paths), ids.get(i).cloned());
                    self.overlay = Overlay::None;
                    if let Some(d) = id.and_then(|id| self.deploys.deployments.iter().find(|d| d.id == id).cloned()) {
                        self.deploy_with(ctx, op, paths, &d);
                    }
                    return;
                } else if outside {
                    self.overlay = Overlay::None;
                    return;
                }
            }
            Overlay::Intentions { items, version, selected, at, levels, ai } => {
                // Après les intentions : « Corriger avec l'IA », « Désactiver partout », « Manipulation de texte… ».
                let with_ai = usize::from(ai.is_some());
                let extra = with_ai;
                let n = items.len() + extra + 1;
                let (up, down, enter) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::Enter)));
                if down {
                    *selected = (*selected + 1) % n;
                }
                if up {
                    *selected = (*selected + n - 1) % n;
                }
                let mut clicked = None;
                let screen = ctx.content_rect();
                let pos = pos2(at.x.min(screen.right() - 380.0).max(screen.left() + 4.0), at.y + 2.0);
                let resp = egui::Area::new(egui::Id::unique("intentions")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
                    overlay_frame().inner_margin(4).show(ui, |ui| {
                        ui.set_min_width(300.0);
                        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                        let labels: Vec<String> = items
                            .iter()
                            .map(|i| t(i.title).to_string())
                            .chain(ai.iter().map(|_| t("Corriger avec l'IA").to_string()))
                            .chain(std::iter::once(t("Manipulation de texte…").to_string()))
                            .collect();
                        if items.is_empty() {
                            ui.add_space(4.0);
                            ui.label(egui::RichText::new(t("Aucune action ici")).color(theme::MUTED));
                            ui.add_space(4.0);
                        }
                        let mut level_pick = None;
                        for (i, label) in labels.iter().enumerate() {
                            // La gravité de l'inspection : un curseur, avant « Manipulation de texte… ».
                            if i == items.len() + extra
                                && let Some(b) = levels.as_mut()
                            {
                                widgets::sep(ui);
                                level_pick = b.show(ui);
                                widgets::sep(ui);
                            }
                            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(300.0), 26.0), Sense::click());
                            if resp.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                                *selected = i;
                            }
                            if i == *selected {
                                ui.painter().rect_filled(r, 6.0, theme::PAIR_FILL);
                            }
                            let dot = if i < items.len() + extra { theme::WARNING } else { theme::FAINT };
                            ui.painter().circle_filled(pos2(r.left() + 16.0, r.center().y), 3.5, dot);
                            ui.painter().text(pos2(r.left() + 32.0, r.center().y), egui::Align2::LEFT_CENTER, label, FontId::proportional(13.5), theme::TEXT);
                            if resp.clicked() {
                                clicked = Some(i);
                            }
                        }
                        level_pick
                    })
                    .inner
                });
                if let Some(p) = resp.inner {
                    action = Some(Action::InspectionLevelHere(p));
                }
                let outside = ctx.input(|i| i.pointer.any_pressed()) && !resp.response.contains_pointer();
                let choice = clicked.or(enter.then_some(*selected));
                if let Some(i) = choice {
                    action = Some(if i < items.len() {
                        Action::Intention(items[i].clone(), *version)
                    } else if i < items.len() + with_ai {
                        let (line, problem) = ai.clone().unwrap_or_default();
                        Action::AiFix(line, problem)
                    } else {
                        Action::StringsMenu
                    });
                } else if outside {
                    self.overlay = Overlay::None;
                    return;
                }
            }
            Overlay::Git { query, selected, refs, rebase } => {
                let rebase = *rebase;
                let refs = refs.lock().unwrap().clone();
                let q = query.trim().to_lowercase();
                let keep = |text: &str| q.is_empty() || q.split_whitespace().all(|w| text.to_lowercase().contains(w));
                let mut all: Vec<(PickRow, GitPick)> = Vec::new();
                let name = query.trim().to_string();
                let refs_ready = refs.is_some();
                let refs = refs.unwrap_or_default();
                if !rebase && !name.is_empty() && !name.contains(' ') && !refs.local.iter().any(|b| b.0 == name) {
                    all.push((PickRow { main: tr!("Nouvelle branche « {} »", name), detail: t("créée ici et activée").to_string(), icon: Some((Icon::Plus, theme::SUCCESS)), group: t("Actions"), ..Default::default() }, GitPick::NewBranch(name.clone())));
                }
                let sync = |n: usize, word: &str| if n > 0 { format!("{n} {word}") } else { String::new() };
                for (label, detail, icon, pick) in [
                    (t("Mettre à jour le projet (pull)"), sync(refs.behind, t("à récupérer")), Icon::Pull, GitPick::Pull),
                    (t("Pousser (push)"), sync(refs.ahead, t("à envoyer")), Icon::Push, GitPick::Push),
                    (t("Récupérer les dépôts distants (fetch)"), String::new(), Icon::IjRefresh, GitPick::Fetch),
                    (t("Mettre de côté les modifications (stash)"), String::new(), Icon::Stash, GitPick::Stash),
                    (t("Mettre de côté des fichiers ou des blocs (shelve)…"), String::new(), Icon::Stash, GitPick::Shelve),
                    (t("Mises de côté (shelf, stash)…"), String::new(), Icon::Stash, GitPick::ShelfList),
                    (t("Rebaser la branche courante sur…"), String::new(), Icon::GitBranch, GitPick::RebaseMenu),
                ] {
                    if !rebase && keep(label) {
                        all.push((PickRow { main: label.to_string(), detail, icon: Some((icon, theme::ACCENT_TEXT)), group: t("Actions"), ..Default::default() }, pick));
                    }
                }
                let pick = |b: &String| if rebase { GitPick::RebaseOnto(b.clone()) } else { GitPick::Checkout(b.clone()) };
                for (b, up, track, when) in &refs.local {
                    if keep(b) && !(rebase && *b == refs.current) {
                        let cur = *b == refs.current;
                        let detail = [up.as_str(), track.as_str()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("  ·  ");
                        all.push((PickRow { main: b.clone(), detail, icon: Some((if cur { Icon::Check } else { Icon::GitBranch }, if cur { theme::SUCCESS } else { theme::MUTED })), group: t("Branches locales"), right: when.clone(), ..Default::default() }, pick(b)));
                    }
                }
                for (b, when) in &refs.remote {
                    if keep(b) {
                        all.push((PickRow { main: b.clone(), icon: Some((Icon::GitBranch, theme::FAINT)), group: t("Branches distantes"), right: when.clone(), ..Default::default() }, pick(b)));
                    }
                }
                for (id, msg, when) in &refs.stashes {
                    if !rebase && (keep(msg) || keep(id)) {
                        all.push((PickRow { main: msg.clone(), detail: id.clone(), icon: Some((Icon::Stash, theme::WARNING)), group: t("Mises de côté"), right: when.clone(), ..Default::default() }, GitPick::Unstash(id.clone())));
                    }
                }
                let rows: Vec<PickRow> = all.iter().map(|(r, _)| PickRow { main: r.main.clone(), detail: r.detail.clone(), icon: r.icon, group: r.group, right: r.right.clone(), ..Default::default() }).collect();
                let title = if rebase {
                    tr!("Rebaser {} sur…", refs.current)
                } else if refs.current.is_empty() {
                    t("Git").to_string()
                } else {
                    tr!("Git — branche {}", refs.current)
                };
                let hint = if !refs_ready {
                    t("Lecture des branches…")
                } else if rebase {
                    t("Branche sur laquelle rejouer vos commits…")
                } else {
                    t("Branche, action ou nom d'une nouvelle branche…")
                };
                let footer = if rebase { t("Entrée : composer le rebase interactif sur cette branche") } else { t("Entrée : passer sur la branche ou lancer  ·  sur une mise de côté, Maj-Entrée : l'appliquer sans la retirer") };
                if let Some((i, shift)) = Self::picker(ctx, &title, hint, query, &rows, selected, footer, 640.0) {
                    action = Some(Action::Git(all[i].1.clone(), shift));
                }
            }
            Overlay::Strings { query, selected } => {
                let q = query.trim().to_lowercase();
                let ops: Vec<&(tenet_core::strmanip::Op, &str, &str)> = tenet_core::strmanip::OPS
                    .iter()
                    .filter(|(_, fr, kw)| {
                        let label = t(fr).to_lowercase();
                        q.is_empty() || q.split_whitespace().all(|w| label.contains(w) || fr.to_lowercase().contains(w) || kw.contains(w))
                    })
                    .collect();
                let rows: Vec<PickRow> = ops.iter().map(|(_, fr, _)| PickRow { main: t(fr).to_string(), ..Default::default() }).collect();
                if let Some((i, _)) = Self::picker(ctx, t("Manipulation de texte"), t("Opération…"), query, &rows, selected, "", 560.0) {
                    action = Some(Action::StringOp(ops[i].0));
                }
            }
            Overlay::Symbols { query, selected, cache } => {
                let Some(index) = index else {
                    Self::picker(ctx, t("Symboles du projet"), t("Indexation en cours…"), query, &[], selected, "", 760.0);
                    return;
                };
                let version = index.generation as usize;
                if cache.0 != *query || cache.3 != version {
                    let started = crate::prof::enabled().then(Instant::now);
                    let q = query.trim().to_string();
                    let recent_rel: Vec<&Path> = recent_files.iter().take(20).filter_map(|p| p.strip_prefix(&root).ok()).collect();
                    // Une requête qui prolonge la précédente (une lettre de plus) ne retient que
                    // des symboles qui répondaient déjà à celle-ci : seuls ceux-là sont renotés.
                    // (ASCII seulement : la mise en minuscules d'autres alphabets dépend du
                    // contexte, et une lettre de plus pourrait changer celle des précédentes.)
                    let prev = cache.0.trim();
                    let narrower = cache.3 == version && !prev.is_empty() && q.starts_with(prev) && q.is_ascii() && prev.is_ascii();
                    let candidates: Box<dyn Iterator<Item = usize>> = if narrower { Box::new(std::mem::take(&mut cache.2).into_iter().map(|i| i as usize)) } else { Box::new(0..index.symbols.len()) };
                    let mut matches: Vec<u32> = Vec::new();
                    let mut scored: Vec<(i64, usize)> = Vec::new();
                    if !q.is_empty() {
                        // Le score d'abord : il écarte presque tous les symboles avant les
                        // comparaisons de chemins (dossiers exclus, fichiers récents). Celles-ci
                        // ne se refont pas pour chaque symbole d'un même fichier (ils se
                        // suivent dans l'index) : comparer des chemins composant par composant
                        // (`Path::eq`, `starts_with`) avec les 20 fichiers récents, pour des
                        // milliers de symboles retenus par une lettre, coûtait plus que les noter.
                        let mut last: Option<(&Path, Option<i64>)> = None;
                        let sq = search::SymbolQuery::new(&q);
                        for i in candidates {
                            let s = &index.symbols[i];
                            let Some(sc) = sq.score(&s.name) else { continue };
                            matches.push(i as u32);
                            // None : dossier exclu ; sinon le bonus des fichiers ouverts récemment
                            // (d'abord, à pertinence voisine).
                            let bonus = match last {
                                Some((p, b)) if p.as_os_str() == s.path.as_os_str() => b,
                                _ => {
                                    let b = (!excluded_rel.iter().any(|d| s.path.starts_with(d))).then(|| recent_rel.iter().position(|p| *p == &*s.path).map_or(0, |k| 600 - 30 * k as i64));
                                    last = Some((&*s.path, b));
                                    b
                                }
                            };
                            let Some(recent) = bonus else { continue };
                            scored.push((sc + recent, i));
                        }
                    }
                    // Les 200 meilleurs seulement sont triés : score décroissant, puis rang dans
                    // l'index (l'ordre du tri stable de toute la liste).
                    let order = |a: &(i64, usize), b: &(i64, usize)| b.0.cmp(&a.0).then(a.1.cmp(&b.1));
                    let found = scored.len();
                    if scored.len() > 200 {
                        scored.select_nth_unstable_by(199, order);
                        scored.truncate(200);
                    }
                    scored.sort_unstable_by(order);
                    *cache = (query.clone(), scored.into_iter().map(|(_, i)| i).collect(), matches, version, found);
                    if let Some(t) = started {
                        crate::prof::log(&format!("Ctrl-N « {q} » : {} symboles, {:.2} ms", index.symbols.len(), t.elapsed().as_secs_f64() * 1000.0));
                    }
                }
                // Seules les lignes visibles sont faites (13 sur 200), à chaque image.
                let row = |k: usize| {
                    let s = &index.symbols[cache.1[k]];
                    let main = match &s.container {
                        Some(c) => format!("{c}::{}", s.name),
                        None => s.name.to_string(),
                    };
                    PickRow {
                        main,
                        detail: format!("{}:{}", s.path.display(), s.line + 1),
                        icon: Some((symbol_icon(s.kind), Color32::WHITE)),
                        right: String::new(),
                        indent: 0,
                        ..Default::default()
                    }
                };
                crate::prof::mark(&mut prof, "sélecteur : classement");
                let footer = if query.trim().is_empty() {
                    tr!("{} symboles dans {} fichiers", index.symbols.len(), index.files.len())
                } else {
                    format!("\u{2}{}\u{3}{}", cache.4, tr!(" / {} symboles", index.symbols.len()))
                };
                if let Some((i, _)) = Self::picker_lazy(ctx, t("Symboles du projet"), t("Classe, méthode, fonction, constante…"), query, cache.1.len(), &row, selected, &footer, 820.0, None, None) {
                    let s = &index.symbols[cache.1[i]];
                    action = Some(Action::Open(root.join(&s.path), Some(s.line), Some(s.name.to_string())));
                }
            }
            Overlay::Members { query, selected, items, shown } => {
                let q = query.trim().to_string();
                // Filtrée une fois par requête, et seules les lignes visibles faites (13) : un
                // fichier de milliers de méthodes refaisait toute la liste à chaque image.
                if shown.0 != q {
                    *shown = (q.clone(), items.iter().enumerate().filter(|(_, it)| q.is_empty() || search::fuzzy_score(&it.1, &q).is_some()).map(|(i, _)| i).collect());
                }
                let filtered = &shown.1;
                let row = |k: usize| {
                    let (kind, name, line, depth) = &items[filtered[k]];
                    let icon = match kind {
                        ItemKind::Class => Icon::IjClass,
                        ItemKind::Method => Icon::IjMethod,
                        ItemKind::Function => Icon::IjFunction,
                        ItemKind::Selector => Icon::IjCss,
                        ItemKind::AtRule => Icon::IjModule,
                    };
                        PickRow {
                            main: name.clone(),
                            detail: String::new(),
                            icon: Some((icon, Color32::WHITE)),
                            right: format!("{}", line + 1),
                            indent: if q.is_empty() { *depth } else { 0 },
                            ..Default::default()
                        }
                    };
                if let Some((i, _)) = Self::picker_lazy(ctx, t("Structure du fichier"), t("Méthode, fonction, classe…"), query, filtered.len(), &row, selected, "", 560.0, None, None) {
                    let (_, name, line, _) = &items[filtered[i]];
                    action = Some(Action::GotoName(*line, name.clone()));
                }
            }
            Overlay::Guide { query, selected, guides } => {
                let order = crate::guide::search(guides, query);
                let rows: Vec<PickRow> = order
                    .iter()
                    .map(|&i| {
                        let g = &guides[i];
                        let icon = g.cmd.and_then(commands::icon).unwrap_or(Icon::Help);
                        let tint = g.cmd.map_or(theme::ACCENT_TEXT, commands::tint);
                        PickRow { main: g.title.clone(), detail: g.detail.clone(), icon: Some((icon, theme::MUTED)), tint: Some(tint), ..Default::default() }
                    })
                    .collect();
                let title = tr!("{} guides sur {}", order.len(), guides.len());
                if let Some((i, _)) = Self::picker(ctx, &title, t("Que voulez-vous faire ? (ex. : changer la police, renommer une variable)"), query, &rows, selected, t("Entrée : montrer pas à pas"), 680.0) {
                    action = Some(Action::Guide(guides[order[i]].clone()));
                }
            }
            Overlay::Palette { query, selected, goto } => {
                // `>` en tête : les commandes seulement (comme Sublime et VS Code).
                let only_commands = query.trim_start().starts_with('>');
                let q = match gotoany::parse(query) {
                    gotoany::Parsed::Palette(q) => q,
                    gotoany::Parsed::Goto { .. } => query.trim().to_string(),
                };
                // Commandes, puis onglets ouverts et projets récents : (titre, icône) des onglets,
                // (nom, dossier) des projets ; les lignes des commandes sont faites à la demande.
                let n_cmds = commands::ENTRIES.len();
                // Un tableau actif : ses commandes propres, après celles de Tenet (absentes
                // sinon ; grisées quand elles ne s'appliquent pas à lui).
                let sheet_cmds: Vec<crate::sheet::palette::Entry> = match self.tabs.get(self.active) {
                    Some(Tab::Sheet(s)) if !self.db_mode => crate::sheet::palette::entries(&s.tab),
                    _ => Vec::new(),
                };
                let n_sheet = sheet_cmds.len();
                let tabs: Vec<(String, Icon)> = if only_commands {
                    Vec::new()
                } else {
                    self.tabs
                        .iter()
                        .map(|t| {
                            let title = t.title();
                            let icon = match t {
                                Tab::Editor(_) | Tab::Sheet(_) => icons::file_icon(&title),
                                Tab::Search(_) => Icon::IjFind,
                                Tab::Diff(_) => Icon::IjVcsDiff,
                                Tab::Log(_) => Icon::IjCommit,
                                Tab::Merge(_) => Icon::IjVcsMerge,
                                Tab::Folder(_) => Icon::IjFolder,
                                Tab::Media(_) | Tab::Hex(_) | Tab::Docker(_) | Tab::Multi(_) => tab_icon(t, &title),
                            };
                            (title, icon)
                        })
                        .collect()
                };
                let projects: &[PathBuf] = if only_commands { &[] } else { &self.state.recent_projects };
                let project_name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                // Le classement, refait seulement quand la requête ou les lignes changent : noter
                // les centaines de commandes (quatre recherches floues chacune, qui allouent) et
                // faire toutes leurs lignes coûtait des ms à chaque image.
                let key = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    (&q, crate::i18n::lang() as u8, n_sheet, &tabs.iter().map(|t| &t.0).collect::<Vec<_>>(), projects).hash(&mut h);
                    h.finish()
                };
                if goto.palette.0 != Some(key) {
                    let main = |i: usize| -> std::borrow::Cow<str> {
                        if i < n_cmds {
                            commands::ENTRIES[i].label().into()
                        } else if i < n_cmds + n_sheet {
                            sheet_cmds[i - n_cmds].label.into()
                        } else if i < n_cmds + n_sheet + tabs.len() {
                            tabs[i - n_cmds - n_sheet].0.as_str().into()
                        } else {
                            project_name(&projects[i - n_cmds - n_sheet - tabs.len()]).into()
                        }
                    };
                    let group = |i: usize| -> &str {
                        if i < n_cmds {
                            commands::group(commands::ENTRIES[i].cmd)
                        } else if i < n_cmds + n_sheet {
                            sheet_cmds[i - n_cmds].group
                        } else if i < n_cmds + n_sheet + tabs.len() {
                            crate::i18n::t("Onglet")
                        } else {
                            t("Projet")
                        }
                    };
                    let all = n_cmds + n_sheet + tabs.len() + projects.len();
                    let mut scored: Vec<(i32, usize)> = if q.is_empty() {
                        (0..all).map(|i| (0, i)).collect()
                    } else {
                        (0..all)
                            .filter_map(|i| {
                                let kw = if i < n_cmds { commands::keywords(commands::ENTRIES[i].cmd) } else { "" };
                                widgets::fuzzy(&q, &main(i))
                                    .map(|(s, _)| (s, i))
                                    // Le libellé français reste trouvable dans toutes les langues.
                                    .or_else(|| (i < n_cmds).then(|| widgets::fuzzy(&q, commands::ENTRIES[i].fr)).flatten().map(|(s, _)| (s - 5, i)))
                                    .or_else(|| (n_cmds..n_cmds + n_sheet).contains(&i).then(|| widgets::fuzzy(&q, sheet_cmds[i - n_cmds].fr)).flatten().map(|(s, _)| (s - 5, i)))
                                    .or_else(|| widgets::fuzzy(&q, kw).map(|(s, _)| (s - 10, i)))
                                    .or_else(|| widgets::fuzzy(&q, group(i)).map(|(s, _)| (s - 20, i)))
                            })
                            .collect()
                    };
                    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                    goto.palette = (Some(key), scored.into_iter().map(|(_, i)| i).collect());
                }
                crate::prof::mark(&mut prof, "sélecteur : classement");
                let order = &goto.palette.1;
                let row = |k: usize| {
                    let i = order[k];
                    if i < n_cmds {
                        let e = &commands::ENTRIES[i];
                        PickRow { main: e.label().to_string(), icon: Some((commands::icon(e.cmd).unwrap_or(Icon::Command), theme::MUTED)), keys: e.keys(), group: commands::group(e.cmd), tint: Some(commands::tint(e.cmd)), ..Default::default() }
                    } else if i < n_cmds + n_sheet {
                        let e = &sheet_cmds[i - n_cmds];
                        let tint = if e.enabled { theme::ACCENT_TEXT } else { theme::FAINT };
                        PickRow { main: e.label.to_string(), icon: Some((e.icon, tint)), keys: e.keys, group: e.group, tint: Some(tint), main_color: (!e.enabled).then_some(theme::FAINT), ..Default::default() }
                    } else if i < n_cmds + n_sheet + tabs.len() {
                        let (title, icon) = &tabs[i - n_cmds - n_sheet];
                        PickRow { main: title.clone(), icon: Some((*icon, Color32::WHITE)), group: crate::i18n::t("Onglet"), tint: Some(findui::FIND_TINT), ..Default::default() }
                    } else {
                        let p = &projects[i - n_cmds - n_sheet - tabs.len()];
                        let detail = p.parent().map(short_home).unwrap_or_default();
                        PickRow { main: project_name(p), detail, icon: Some((Icon::Folder, theme::ACCENT_TEXT)), group: t("Projet"), tint: Some(findui::REPLACE_TINT), ..Default::default() }
                    }
                };
                if let Some((k, _)) = Self::picker_lazy(ctx, "", t("Une commande, un onglet, un projet…"), query, order.len(), &row, selected, gotoany::help(), 680.0, None, None) {
                    let i = order[k];
                    action = Some(if i < n_cmds {
                        Action::Run(commands::ENTRIES[i].cmd)
                    } else if i < n_cmds + n_sheet {
                        // Grisée : rien (elle ne s'applique pas au tableau tel qu'il est).
                        Action::SheetCommand(sheet_cmds[i - n_cmds].enabled.then_some(sheet_cmds[i - n_cmds].id))
                    } else if i < n_cmds + n_sheet + tabs.len() {
                        Action::Tab(i - n_cmds - n_sheet)
                    } else {
                        Action::Project(projects[i - n_cmds - n_sheet - tabs.len()].clone(), false)
                    });
                }
            }
            Overlay::Folders(pick) => match {
                let out = pick.show(ctx, overlay_frame());
                // Favoris et filtre : gardés d'une ouverture à l'autre.
                if std::mem::take(&mut pick.dirty) {
                    let prefs = crate::settings::FolderPrefs { bookmarks: pick.bookmarks.clone(), git_only: pick.git_only };
                    prefs.save();
                    self.state.folder_bookmarks = prefs.bookmarks;
                    self.state.folder_git_only = prefs.git_only;
                    self.state.save();
                }
                out
            } {
                Some(crate::folderpick::Outcome::Open(path, new_window)) => action = Some(Action::Project(path, new_window)),
                Some(crate::folderpick::Outcome::Cancel) => {
                    self.overlay = Overlay::None;
                    return;
                }
                None => {}
            },
            Overlay::Projects { query, job, selected, anchor } => {
                let browse = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O));
                let mut browse_now = false;
                let tab = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab));
                let q = query.trim().to_string();
                // Un chemin tapé (/…, ~/…) : ses sous-dossiers, complétés par Tab.
                let typed_path = q.starts_with('/') || q.starts_with('~');
                // Retour arrière sur « …/dossier/ » : le dossier parent.
                if typed_path && q.ends_with('/') && q.len() > 1 && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace)) {
                    let up = PathBuf::from(expand_tilde(q.trim_end_matches('/')));
                    if let Some(parent) = up.parent() {
                        *query = if parent == Path::new("/") { "/".into() } else { format!("{}/", parent.display()) };
                        *selected = 0;
                    }
                }
                let q = query.trim().to_string();
                let (paths, recent): (Vec<PathBuf>, usize) = if typed_path {
                    let mut paths = path_candidates(&q);
                    // En parcourant : « .. » juste après « Ouvrir ce dossier ».
                    if q.ends_with('/')
                        && let Some(parent) = paths.first().filter(|p| p.is_dir()).and_then(|p| p.parent()).map(Path::to_path_buf)
                    {
                        paths.insert(1, parent);
                    }
                    (paths, 0)
                } else {
                    let mut paths: Vec<PathBuf> = self.state.recent_projects.clone();
                    let s = job.shared.lock().unwrap();
                    for p in &s.items {
                        let p = PathBuf::from(p);
                        if !paths.contains(&p) {
                            paths.push(p);
                        }
                    }
                    (paths, self.state.recent_projects.len())
                };
                let filtered: Vec<usize> = (0..paths.len()).filter(|&i| typed_path || q.is_empty() || search::fuzzy_score(&paths[i].to_string_lossy(), &q).is_some()).collect();
                // Les icônes des projets récents : cherchées sur un autre fil, montrées dès
                // qu'elles arrivent.
                let arrived = self.icon_lookup.as_ref().and_then(|slot| slot.lock().unwrap().take());
                if let Some(found) = arrived {
                    self.icon_lookup = None;
                    self.project_icons.extend(found);
                }
                if self.icon_lookup.is_none() {
                    let missing: Vec<(PathBuf, Option<String>)> = paths[..recent].iter().filter(|p| !self.project_icons.contains_key(*p)).map(|p| (p.clone(), self.state.project_icons.get(p).cloned())).collect();
                    if !missing.is_empty() {
                        let slot: Arc<Mutex<Option<Vec<(PathBuf, Option<PathBuf>)>>>> = Default::default();
                        let (out, ctx) = (slot.clone(), ctx.clone());
                        let spawned = std::thread::Builder::new().name("icones-projets".into()).spawn(move || {
                            let found = missing.into_iter().map(|(p, choice)| {
                                let icon = crate::projicon::resolve(choice.as_ref(), &p);
                                (p, icon)
                            });
                            *out.lock().unwrap() = Some(found.collect());
                            ctx.request_repaint();
                        });
                        if spawned.is_ok() {
                            self.icon_lookup = Some(slot);
                        }
                    }
                }
                // En parcourant (chemin tapé finissant par /), la première ligne est le dossier
                // lui-même : l'ouvrir ; les autres sont ses sous-dossiers : y entrer.
                let here = typed_path && q.ends_with('/') && paths.first().is_some_and(|p| p.is_dir());
                let rows: Vec<PickRow> = filtered
                    .iter()
                    .map(|&i| {
                        let p = &paths[i];
                        if here && i == 0 {
                            return PickRow { main: t("Ouvrir ce dossier").to_string(), detail: p.display().to_string(), badge: Some(("↵", theme::ACCENT_TEXT)), ..Default::default() };
                        }
                        if here && i == 1 {
                            return PickRow { main: "..".into(), detail: tr!("dossier parent : {}", p.display()), badge: Some(("‹", theme::MUTED)), ..Default::default() };
                        }
                        let hidden = p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
                        PickRow {
                            main: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string()),
                            detail: p.parent().map(|d| d.display().to_string()).unwrap_or_default(),
                            badge: Some(if typed_path { ("›", if hidden { theme::FAINT } else { theme::MUTED }) } else if i < recent { ("●", theme::ACCENT_TEXT) } else { ("○", theme::FAINT) }),
                            right: if *p == root { "ouvert".into() } else if typed_path && p.join(".git").exists() { "git".into() } else { String::new() },
                            // Les projets récents seulement (leurs icônes cherchées plus haut, sur un
                            // autre fil : une vingtaine d'accès au disque par dossier).
                            image: (i < recent).then(|| self.project_icons.get(p).cloned().flatten()).flatten(),
                            // Un projet récent (pas celui de cette fenêtre) peut quitter la liste.
                            removable: !typed_path && i < recent && *p != root,
                            ..Default::default()
                        }
                    })
                    .collect();
                crate::prof::mark(&mut prof, "sélecteur : classement");
                if tab && typed_path && let Some(&i) = filtered.get(*selected) {
                    *query = format!("{}/", paths[i].display());
                    *selected = 0;
                }
                let footer = if typed_path {
                    t("Entrée : entrer dans le dossier  ·  première ligne : ouvrir ce dossier (Maj : nouvelle fenêtre)  ·  Ctrl-Entrée : ouvrir le dossier choisi  ·  Tab complète")
                } else {
                    t("Entrée : dans cette fenêtre  ·  Maj-Entrée : nouvelle fenêtre  ·  Maj-Suppr : retirer de la liste  ·  / ou ~ : chemin (Tab complète)  ·  Ctrl-O : parcourir…")
                };
                let open_chosen = typed_path && ctx.input(|i| i.modifiers.command && i.key_down(Key::Enter));
                let anchor = *anchor;
                if let Some((i, shift)) = Self::picker_at(ctx, t("Ouvrir un projet"), t("Projet ou chemin…"), query, &rows, selected, footer, if anchor.is_some() { 620.0 } else { 760.0 }, anchor, Some(t("Parcourir…"))) {
                    match filtered.get(i) {
                        // Un sous-dossier, en parcourant : on y entre (Ctrl-Entrée : l'ouvrir).
                        Some(&k) if typed_path && !(here && k == 0) && !open_chosen => {
                            *query = format!("{}/", paths[k].display());
                            *selected = 0;
                        }
                        Some(&k) => action = Some(Action::Project(paths[k].clone(), shift)),
                        // « Parcourir… » : l'arbre des dossiers de Tenet (pas le dialogue du
                        // système, qui ne montre pas les dossiers cachés).
                        None => browse_now = true,
                    }
                }
                // Un projet récent retiré de la liste (croix ou Maj-Suppr) : la liste reste ouverte.
                if let Some(i) = Self::picker_removed(ctx)
                    && let Some(&k) = filtered.get(i)
                    && k < recent
                {
                    let gone = paths[k].clone();
                    self.state.recent_projects.retain(|p| *p != gone);
                    self.state.save();
                    *selected = (*selected).min(filtered.len().saturating_sub(2));
                    self.message = Some((tr!("« {} » retiré de la liste des projets", gone.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()), false));
                }
                if browse || browse_now {
                    self.overlay = Overlay::Folders(Box::new({ let prefs = crate::settings::FolderPrefs::load(&self.state); crate::folderpick::FolderPick::new(&root, &self.state.recent_projects, prefs.bookmarks, prefs.git_only) }));
                    return;
                }
                // Déroulée comme un menu : elle se referme comme un menu, quand un autre menu
                // s'ouvre ou qu'on clique ailleurs (l'éditeur, un panneau…).
                if anchor.is_some() && action.is_none() && ctx.cumulative_frame_nr() > self.projects_opened + 2 {
                    let list = ctx.memory(|m| m.area_rect(egui::Id::unique("picker")));
                    let press = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.press_origin() } else { None });
                    let outside = press.is_some_and(|p| !list.is_some_and(|r| r.contains(p)) && !self.projects_button.contains(p));
                    if outside || egui::Popup::is_any_open(ctx) {
                        self.overlay = Overlay::None;
                        return;
                    }
                }
            }
            Overlay::SqlDb { items, selected } => {
                let rows: Vec<PickRow> = items
                    .iter()
                    .map(|(id, name, db)| if id.is_empty() { PickRow { main: name.clone(), ..Default::default() } } else { PickRow { main: db.clone(), detail: name.clone(), ..Default::default() } })
                    .collect();
                let mut q = String::new();
                if let Some((i, _)) = Self::picker(ctx, t("Base qui valide les requêtes SQL du projet"), "", &mut q, &rows, selected, t("Tables et colonnes inconnues signalées dans le code ; connexions enregistrées"), 620.0) {
                    let (id, _, db) = items[i].clone();
                    action = Some(Action::SqlDb(id, db));
                }
            }
            Overlay::RecentLocs { query, selected, edited_only, items } => match places::recent_ui(ctx, query, selected, *edited_only, items, &mono) {
                places::LocOutcome::None => {}
                places::LocOutcome::Open(path, pos) => action = Some(Action::OpenPos(path, pos)),
            },
            Overlay::Targets { title, items, selected, at, since } => match nav::targets_ui(ctx, title, items, selected, *at, *since) {
                nav::TargetsOutcome::None => {}
                nav::TargetsOutcome::Close => action = Some(Action::Close),
                nav::TargetsOutcome::Open(i) => {
                    let it = &items[i];
                    action = Some(Action::Open(it.path.clone(), Some(it.line), Some(it.name.clone())));
                }
            },
            Overlay::Choose { title, items, selected } => {
                let rows: Vec<PickRow> =
                    items.iter().map(|(label, detail, _, _)| PickRow { main: label.clone(), detail: detail.clone(), badge: None, right: String::new(), indent: 0, ..Default::default() }).collect();
                let mut q = String::new();
                if let Some((i, _)) = Self::picker(ctx, title, "", &mut q, &rows, selected, "", 760.0) {
                    let (label, _, path, line) = &items[i];
                    let name = label.rsplit("::").next().unwrap_or(label).to_string();
                    action = Some(Action::Open(path.clone(), Some(*line), Some(name)));
                }
            }
            Overlay::FindFiles(st) => {
                let outcome = crate::findfiles::show(ctx, &root, &self.settings, &self.excluded, st);
                if !matches!(outcome, crate::findfiles::Outcome::None) {
                    self.last_find = Some(st.q.clone());
                }
                match outcome {
                    crate::findfiles::Outcome::None => {}
                    crate::findfiles::Outcome::Close => action = Some(Action::Close),
                    crate::findfiles::Outcome::Open(p, l, c) => action = Some(Action::OpenAt(p, l, c)),
                    crate::findfiles::Outcome::Tab { q, replace, scope, apply } => action = Some(Action::FindTab(q, replace, scope, apply)),
                    crate::findfiles::Outcome::Multibuffer(text, hits) => action = Some(Action::FindMulti(text, hits)),
                }
            }
            Overlay::Refactor(d) => {
                if let Some(done) = refactor::show(ctx, &root, d, refactor_at) {
                    action = Some(Action::Refactor(done));
                }
            }
            Overlay::Codegen(d) => {
                if let Some(done) = codegen::show(ctx, codegen_lang, d) {
                    action = Some(Action::Codegen(done));
                }
            }
            Overlay::Rename { old, new, local } => {
                let enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
                let screen = ctx.content_rect();
                let width = 480.0_f32.min(screen.width() - 40.0);
                egui::Area::new(egui::Id::unique("rename")).fixed_pos(pos2(screen.center().x - width / 2.0, screen.top() + 64.0)).order(egui::Order::Foreground).show(ctx, |ui| {
                    overlay_frame().show(ui, |ui| {
                        ui.set_width(width);
                        ui.label(RichText::new(tr!("Renommer « {} »", old)).size(12.0).color(theme::MUTED));
                        keep_focus(&ui.add(egui::TextEdit::singleline(new).desired_width(f32::INFINITY).font(FontId::monospace(15.0))));
                        let hint = if local.is_some() { t("Entrée : renommer dans la fonction") } else { t("Entrée : aperçu des remplacements dans le projet") };
                        ui.label(RichText::new(hint).size(11.5).color(theme::FAINT));
                    });
                });
                if enter {
                    action = Some(Action::Rename(old.clone(), new.clone(), *local));
                }
            }
            Overlay::GotoLine { query } => {
                let enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
                let screen = ctx.content_rect();
                egui::Area::new(egui::Id::unique("goto-line")).fixed_pos(pos2(screen.center().x - 140.0, screen.top() + 64.0)).order(egui::Order::Foreground).show(ctx, |ui| {
                    overlay_frame().show(ui, |ui| {
                        ui.set_width(260.0);
                        keep_focus(&ui.add(egui::TextEdit::singleline(query).hint_text(t("Ligne[:colonne]")).desired_width(f32::INFINITY).font(FontId::monospace(15.0))));
                    });
                });
                if enter {
                    let mut parts = query.split(':');
                    let line = parts.next().and_then(|l| l.trim().parse::<usize>().ok()).unwrap_or(1).max(1) - 1;
                    let col = parts.next().and_then(|c| c.trim().parse::<usize>().ok()).unwrap_or(1).max(1) - 1;
                    action = Some(Action::Goto(line, col));
                }
            }
        }
        if let Some(p) = prof {
            p.finish("  fenêtre");
        }
        let Some(action) = action else { return };
        let closed = std::mem::replace(&mut self.overlay, Overlay::None);
        match action {
            Action::SqlDb(id, db) => {
                self.sql_db = (!id.is_empty()).then(|| crate::sqlcheck::SqlDb::open(ctx, &id, &db));
                self.sql_checked.clear();
                self.message = Some(match &self.sql_db {
                    Some(_) => (tr!("Requêtes SQL validées par {} (chargement du schéma…)", db), false),
                    None => (t("Requêtes SQL : vérification sans base").into(), false),
                });
                self.save_session();
            }
            Action::Open(path, line, name) => match (line, name) {
                (Some(l), Some(n)) => self.open_at_name(ctx, &path, l, &n),
                (Some(l), None) => self.open(ctx, &path, Some((l, 0))),
                _ => self.open(ctx, &path, None),
            },
            Action::GotoName(line, name) => {
                if let Some(t) = self.editor() {
                    let text = t.doc.line_text(line).into_owned();
                    let col = text.find(&name).map_or(0, |b| text[..b].chars().count());
                    let p = t.doc.pos(line, col);
                    t.doc.set_cursor(p, false);
                    t.doc.reveal_cursors();
                    t.view.reveal();
                    t.view.focus();
                }
            }
            Action::Close => {
                if let Some(t) = self.editor() {
                    t.view.focus();
                }
            }
            Action::OpenAt(p, l, c) => self.open(ctx, &p, Some((l, c))),
            Action::OpenPos(p, pos) => {
                self.open(ctx, &p, None);
                if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
                    t.doc.set_cursor(pos.min(t.doc.rope.len_chars()), false);
                    t.doc.reveal_cursors();
                    t.view.reveal();
                    t.view.focus();
                }
            }
            Action::FindMulti(text, hits) => self.multibuffer_from_hits(format!("« {text} »"), &hits),
            Action::FindTab(q, replace, scope, apply) => {
                self.start_search(ctx, q, replace, scope, None);
                if let Some(Tab::Search(tab)) = self.tabs.last_mut() {
                    tab.auto_apply = apply;
                }
            }
            Action::Rename(old, new, local) => self.rename(ctx, &old, &new, local),
            Action::Refactor(done) => self.refactor_done(ctx, done),
            Action::Codegen(done) => self.codegen_done(ctx, done),
            Action::StringOp(op) => self.string_op(op),
            Action::RevertHunk(change, old, version) => {
                if let Some(t) = self.editor()
                    && t.doc.version() == version
                {
                    revert_hunk(&mut t.doc, &change, &old);
                    t.view.focus();
                }
            }
            Action::GitGo(i) => {
                if let Some(t) = self.editor()
                    && let Some(c) = t.git_changes.1.get(i)
                {
                    let line = c.lines.start.min(t.doc.len_lines().saturating_sub(1));
                    let at = t.doc.line_start(line);
                    t.doc.set_cursor(at, false);
                    t.view.reveal();
                    self.git_pending = Some(i);
                }
            }
            Action::CompareWith(p) => self.compare_files(&p),
            Action::Git(pick, shift) => {
                let top = self.git_top();
                // git travaille sur le disque : les onglets modifiés sont enregistrés avant.
                if matches!(pick, GitPick::Checkout(_) | GitPick::NewBranch(_) | GitPick::Pull | GitPick::Stash | GitPick::Unstash(_)) {
                    self.save_all(ctx);
                }
                let job = match pick {
                    GitPick::Pull => crate::git::pull(ctx, &top),
                    GitPick::Push => crate::git::push(ctx, &top),
                    GitPick::Fetch => crate::git::fetch(ctx, &top),
                    GitPick::Stash => crate::git::stash_push(ctx, &top, String::new()),
                    GitPick::NewBranch(b) => crate::git::checkout(ctx, &top, b, true),
                    GitPick::Checkout(b) => crate::git::checkout(ctx, &top, b, false),
                    GitPick::Unstash(id) => crate::git::stash_apply(ctx, &top, id, !shift),
                    GitPick::RebaseMenu => {
                        self.overlay = Overlay::Git { query: String::new(), selected: 0, refs: crate::git::refs(ctx, &top), rebase: true };
                        return;
                    }
                    GitPick::RebaseOnto(b) => {
                        self.overlay = Overlay::Rebase(Box::new(crate::rebaseview::RebaseDialog::new(ctx, &top, crate::gitops::Base::Onto(b))));
                        return;
                    }
                    GitPick::Shelve => {
                        self.open_shelve(ctx, None);
                        return;
                    }
                    GitPick::ShelfList => {
                        self.open_shelf_list(ctx);
                        return;
                    }
                };
                self.start_git(job);
            }
            Action::AiFix(line, problem) => {
                self.overlay = Overlay::None;
                self.ai_fix(ctx, line, problem);
            }
            Action::AiApply => {
                if let Overlay::AiFix(f) = closed {
                    self.ai_apply(&f);
                }
            }
            Action::StringsMenu => self.overlay = Overlay::Strings { query: String::new(), selected: 0 },
            Action::Intention(it, version) => {
                if it.title == crate::aitriage::ASK && it.edits.is_empty() {
                    let line = self.editor().map(|t| t.doc.line_of(t.doc.primary().head));
                    let mut here: Vec<Diagnostic> = self.active_diagnostics().iter().cloned().filter(|d| line.is_some_and(|l| d.line <= l && l <= d.end_line.max(d.line))).collect();
                    here.sort_by_key(|d| std::cmp::Reverse(d.severity));
                    if let Some((l, code, problem)) = self.triage_target(&here) {
                        self.triage_start(ctx, l, code, problem);
                    }
                } else if it.title == SHOW_TRACE && it.edits.is_empty() {
                    self.show_trace();
                } else if it.title == crate::runtime::FORGET && it.edits.is_empty() {
                    let at = self.editor().and_then(|t| Some((t.doc.path.clone()?, t.doc.line_of(t.doc.primary().head))));
                    if let Some((path, line)) = at {
                        // Toute erreur d'exécution qui couvre la ligne du curseur.
                        let lines: Vec<usize> = self.runtime.hits.iter().filter(|h| h.path == path).map(|h| h.line).filter(|&l| l == line).collect();
                        for l in lines {
                            self.runtime.forget(&path, l);
                        }
                        let list = self.runtime.diagnostics(&path);
                        self.put_diags(path, crate::runtime::SOURCE, list);
                    }
                } else if let Some(cmd) = refactor::command_of(&it) {
                    self.run(ctx, cmd);
                } else if let Some(t) = self.editor()
                    && t.doc.version() == version
                {
                    t.doc.apply_intention(&it);
                    t.view.reveal();
                    t.view.focus();
                    if it.title == "Ajouter un PHPDoc" {
                        self.doc_fill_start(ctx);
                    }
                }
            }
            // Depuis le curseur de la fenêtre d'Alt-Entrée : elle reste ouverte.
            Action::InspectionLevelHere(p) => {
                self.set_inspection_level(ctx, &p);
                self.overlay = closed;
            }
            Action::Goto(line, col) => {
                if let Some(t) = self.editor() {
                    let line = line.min(t.doc.len_lines().saturating_sub(1));
                    let p = t.doc.pos(line, col);
                    t.doc.set_cursor(p, false);
                    t.doc.reveal_cursors();
                    t.view.reveal();
                    t.view.focus();
                }
            }
            Action::Run(cmd) => self.run(ctx, cmd),
            Action::RunScript(s) => self.run_script(ctx, &s),
            Action::Guide(g) => self.guide = Some(crate::guide::Runner::new(g)),
            Action::SheetCommand(id) => {
                if let (Some(id), Some(Tab::Sheet(s))) = (id, self.tabs.get_mut(self.active)) {
                    crate::sheet::palette::run(s, id, ctx);
                }
            }
            Action::Tab(i) => {
                if i < self.tabs.len() {
                    self.active = i;
                    if let Some(t) = self.editor() {
                        t.view.focus();
                    }
                }
            }
            Action::Project(path, new_window) => {
                if new_window {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = crate::platform::command(exe).arg(&path).spawn();
                    }
                } else if path != self.root {
                    self.switch_project(ctx, path);
                }
            }
        }
    }
}

enum Action {
    /// Lance ce guide pas à pas.
    Guide(crate::guide::Guide),
    /// Base SQL du projet (identifiant vide : aucune).
    SqlDb(String, String),
    Open(PathBuf, Option<usize>, Option<String>),
    GotoName(usize, String),
    Close,
    OpenAt(PathBuf, usize, usize),
    /// Ouvre un fichier, curseur à cette position (caractères).
    OpenPos(PathBuf, usize),
    FindTab(crate::search::Query, Option<String>, Option<PathBuf>, bool),
    FindMulti(String, Vec<crate::search::Hit>),
    Rename(String, String, Option<(usize, usize)>),
    Refactor(refactor::Done),
    Codegen(codegen::Done),
    StringOp(tenet_core::strmanip::Op),
    Intention(tenet_core::intentions::Intention, u64),
    /// Change la gravité d'une inspection (inspection_levels).
    /// Le même choix, fait au curseur de la fenêtre d'Alt-Entrée, qui reste ouverte.
    InspectionLevelHere(inspectlevel::LevelPick),
    /// Demande à l'IA de corriger le problème (ligne, message).
    AiFix(usize, String),
    /// Applique la correction proposée par l'IA.
    AiApply,
    StringsMenu,
    RevertHunk(tenet_core::diff::LineChange, Vec<String>, u64),
    Git(GitPick, bool),
    CompareWith(PathBuf),
    GitGo(usize),
    Goto(usize, usize),
    Run(Cmd),
    Tab(usize),
    /// Une commande du tableau actif choisie dans la palette (None : grisée, rien à faire).
    SheetCommand(Option<crate::sheet::palette::Id>),
    RunScript(crate::scripts::Script),
    Project(PathBuf, bool),
}

/// Un fichier extrait d'une archive, à y remettre quand il est enregistré.
#[derive(Clone, Debug)]
struct ZipLink {
    tmp: PathBuf,
    zip: PathBuf,
    entry: String,
    /// « Toujours pour ce fichier » : remis à chaque enregistrement, sans demander.
    always: bool,
}

enum ZipDone {
    Extracted(PathBuf, String, Result<PathBuf, String>),
    Put(ZipLink, Result<(), String>),
}

/// L'en-tête des vues du panneau de gauche, pour les modules voisins (remoteview).
pub(crate) fn side_head_public(ctx: &egui::Context, ui: &mut Ui, title: &str, buttons: &[(Icon, &str)]) -> Option<usize> {
    App::side_head(ctx, ui, title, buttons)
}

/// Une commande d'édition sur un document et sa vue. Faux si la commande n'en est pas une.
fn edit_command(ctx: &egui::Context, doc: &mut Document, view: &mut EditorView, cmd: Cmd) -> bool {
    match cmd {
        Cmd::Undo => {
            doc.undo();
        }
        Cmd::Redo => {
            doc.redo();
        }
        Cmd::Cut => {
            let text = doc.cut();
            ctx.copy_text(text);
        }
        Cmd::Copy => ctx.copy_text(doc.copy().0),
        Cmd::Paste => {
            if let Some(text) = crate::platform::clipboard_text() {
                doc.paste(&text);
            }
        }
        Cmd::SelectAll => doc.select_all(),
        Cmd::Duplicate => doc.duplicate(),
        Cmd::JoinLines => doc.join_lines(),
        Cmd::ToggleCase => doc.toggle_case(),
        Cmd::ExpandSelection => {
            let before = doc.sels.clone();
            if doc.expand_selection() {
                view.sel_stack.push(before);
            }
        }
        Cmd::ShrinkSelection => {
            if let Some(prev) = view.sel_stack.pop() {
                doc.primary = doc.primary.min(prev.len().saturating_sub(1));
                doc.sels = prev;
            }
        }
        Cmd::DeleteLine => doc.delete_lines(),
        Cmd::ToggleComment => doc.toggle_comment(),
        Cmd::NextOccurrence => doc.select_next_occurrence(),
        Cmd::AllOccurrences => doc.select_all_occurrences(),
        Cmd::CursorAbove => doc.add_cursor_vertical(false),
        Cmd::CursorBelow => doc.add_cursor_vertical(true),
        Cmd::ColumnMode => view.column_mode = !view.column_mode,
        Cmd::SoftWrap => view.soft_wrap = !view.soft_wrap,
        Cmd::MoveLineUp => doc.move_lines(false),
        Cmd::MoveLineDown => doc.move_lines(true),
        Cmd::Indent => doc.indent(false),
        Cmd::Outdent => doc.indent(true),
        Cmd::PrevMember => doc.goto_member(false),
        Cmd::NextMember => doc.goto_member(true),
        Cmd::Fold => doc.fold_at_cursor(),
        Cmd::Unfold => doc.unfold_at_cursor(),
        Cmd::FoldAll => doc.fold_all(),
        Cmd::UnfoldAll => doc.unfold_all(),
        Cmd::Complete => view.update_completion(doc, true),
        Cmd::EmmetExpand => {
            view.expand_emmet_at_cursor(doc);
        }
        _ => return false,
    }
    true
}

pub(crate) fn overlay_frame() -> Frame {
    Frame::new().fill(theme::SOLID).stroke(Stroke::new(1.0, theme::BORDER_STRONG)).corner_radius(CornerRadius::same(theme::RADIUS + 3)).inner_margin(Margin::same(10)).shadow(egui::Shadow {
        offset: [0, 16],
        blur: 40,
        spread: 0,
        color: Color32::from_black_alpha(190),
    })
}

fn symbol_icon(kind: SymbolKind) -> Icon {
    match kind {
        SymbolKind::Class => Icon::IjClass,
        SymbolKind::Method => Icon::IjMethod,
        SymbolKind::Function => Icon::IjFunction,
        SymbolKind::Constant => Icon::IjConstant,
    }
}

/// Faux pour la pré-édition vide d'une méthode de saisie qui ne compose rien (repris du module base de données).
/// Le compositeur en renvoie une à chaque zone de curseur qu'egui lui signale, et egui la
/// resignale à chaque événement : une image sans fin à la fréquence de l'écran tant qu'un champ
/// texte a le focus, et des caractères déplacés dans ce champ. Une pré-édition vide ne compte
/// que lorsqu'elle termine une composition.
fn ime_event_counts(composing: &mut bool, event: &egui::ImeEvent) -> bool {
    match event {
        egui::ImeEvent::Preedit { text, .. } => {
            let idle = text.is_empty() && !*composing;
            *composing = !text.is_empty();
            !idle
        }
        egui::ImeEvent::Commit(_) => {
            *composing = false;
            true
        }
        _ => true,
    }
}

/// Ce qu'on choisit dans la fenêtre git (Alt-`).
#[derive(Clone)]
enum GitPick {
    Pull,
    Push,
    Fetch,
    Stash,
    NewBranch(String),
    Checkout(String),
    Unstash(String),
    /// Choisir ensuite la branche sur laquelle rebaser.
    RebaseMenu,
    RebaseOnto(String),
    Shelve,
    ShelfList,
}

/// La fenêtre du bloc git `i` d'un onglet : lignes de HEAD et lignes actuelles.
fn open_hunk(t: &EditorTab, i: usize, at: egui::Pos2) -> Option<crate::hunkview::Hunk> {
    let change = t.git_changes.1.get(i)?.clone();
    let base = t.git_base.as_ref().and_then(|b| b.lock().unwrap().clone()).flatten()?;
    let old = base.get(change.old.clone()).map(<[String]>::to_vec).unwrap_or_default();
    let new: Vec<String> = change.lines.clone().filter(|&l| l < t.doc.len_lines()).map(|l| t.doc.line_text(l).trim_end_matches(['\n', '\r']).to_string()).collect();
    Some(crate::hunkview::Hunk::new(change, old, new, t.doc.language, t.doc.version(), at, i, t.git_changes.1.len()))
}

static TEST_HUNK_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Les raccourcis de tenet qui restent les siens sur un onglet de données : la fenêtre, les
/// onglets, le projet, git. Les autres touches vont à la grille.
/// Au-delà (octets), un fichier ouvert dans l'éditeur est analysé sur un autre fil.
/// (3 000 lignes de PHP, 150 Ko : 30 à 80 ms d'analyse et de structure, qui figeaient
/// l'interface à l'ouverture.)
const ASYNC_PARSE_BYTES: u64 = 48 * 1024;
/// Ce qu'une ouverture attend l'analyse faite en fond avant d'afficher le texte sans couleurs.
const PARSE_WAIT: Duration = Duration::from_millis(8);
/// L'analyse d'un gros fichier, faite sur un autre fil.
type ParseSlot = Arc<Mutex<Option<Document>>>;
/// Au-delà (octets), les signatures demandées par l'aide aux paramètres ou la documentation
/// se calculent sur un autre fil (4 ms par Mo de PHP).
const SYNC_SIGS_BYTES: usize = 1 << 20;
/// Les signatures d'un gros fichier, calculées sur un autre fil.
type SigsSlot = Arc<Mutex<Option<Vec<tenet_core::signature::Signature>>>>;

/// Analyse le texte de `doc` sur un autre fil ; le résultat arrive dans le ParseSlot.
fn parse_in_background(ctx: &egui::Context, doc: &Document) -> ParseSlot {
    let slot: ParseSlot = Default::default();
    let (out, ctx, rope, lang) = (slot.clone(), ctx.clone(), doc.rope.clone(), doc.language);
    std::thread::spawn(move || {
        let mut parsed = Document::new(&rope.to_string(), lang);
        // La structure aussi (des dizaines de ms pour un gros fichier), sinon calculée par la
        // première image qui la demande.
        if !parsed.outline_heavy() {
            parsed.outline();
        }
        *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(parsed);
        ctx.request_repaint();
    });
    slot
}

/// Les commandes de Tenet dont les touches restent à Tenet sur un onglet de données (les
/// autres sont à la grille : F2, Ctrl-D, Ctrl-E, Ctrl-B…). Enregistrer, rechercher, aller à la
/// ligne : celles de Tenet, que `run` fait suivre au tableau.
const SHEET_KEEPS: &[Cmd] = &[
    Cmd::Save,
    Cmd::SaveAs,
    Cmd::Find,
    Cmd::Replace,
    Cmd::GotoLine,
    Cmd::GotoMember,
    Cmd::NewFile,
    Cmd::OpenFile,
    Cmd::OpenProject,
    Cmd::CloseTab,
    Cmd::ReopenTab,
    Cmd::Quit,
    Cmd::CopyPath,
    Cmd::FindInProject,
    Cmd::ReplaceInProject,
    Cmd::ToggleTree,
    Cmd::ToggleProblems,
    Cmd::Palette,
    Cmd::GotoFile,
    Cmd::GotoSymbol,
    Cmd::NavBack,
    Cmd::NavForward,
    Cmd::NextTab,
    Cmd::PrevTab,
    Cmd::Terminal,
    Cmd::ShowChanges,
    Cmd::GitCommit,
    Cmd::GitPush,
    Cmd::GitPull,
    Cmd::GitLog,
    Cmd::GitOperations,
    Cmd::Databases,
    Cmd::Settings,
];

/// Remet un bloc tel qu'il est dans HEAD (une seule étape d'annulation).
fn revert_hunk(doc: &mut Document, change: &tenet_core::diff::LineChange, old: &[String]) {
    let n = doc.len_lines();
    let start_line = change.lines.start.min(n);
    let (range, text) = if start_line >= n {
        // Après la dernière ligne : on rajoute les lignes à la fin.
        let end = doc.rope.len_chars();
        (end..end, format!("\n{}", old.join("\n")))
    } else {
        let start = doc.line_start(start_line);
        let end = if change.lines.end < n { doc.line_start(change.lines.end) } else { doc.rope.len_chars() };
        let at_end = change.lines.end >= n;
        let body = old.join("\n");
        let text = if old.is_empty() { String::new() } else if at_end { body } else { format!("{body}\n") };
        (start..end, text)
    };
    doc.seal_history();
    doc.apply(vec![(range.clone(), text)], Kind::Other);
    doc.seal_history();
    doc.set_cursor(range.start.min(doc.rope.len_chars()), false);
}

/// Donne le focus à un champ qui ne l'a pas. Jamais à chaque image : dans egui, chaque
/// request_focus interrompt la méthode de saisie (fcitx5 désactivé puis réactivé), qui perd les
/// touches en cours et répond par des événements qui redemandent une image, sans fin.
fn keep_focus(response: &egui::Response) {
    if !response.has_focus() {
        response.request_focus();
    }
}

/// La branche courante d'un dépôt git (lue dans .git/HEAD, sans lancer git), ou le commit court.
fn read_git_branch(root: &Path) -> Option<String> {
    let mut git = root.join(".git");
    if git.is_file() {
        let text = std::fs::read_to_string(&git).ok()?;
        let dir = text.strip_prefix("gitdir:")?.trim();
        git = root.join(dir);
    }
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(b) => Some(b.to_string()),
        None => Some(head.chars().take(8).collect()),
    }
}

struct DropLog(String, Instant);
impl Drop for DropLog {
    fn drop(&mut self) {
        if self.1.elapsed() > Duration::from_millis(2) {
            crate::prof::log(&format!("{} ; put_diags {:.1} ms", self.0, self.1.elapsed().as_secs_f64() * 1000.0));
        }
    }
}

/// Un dossier, ~ pour le dossier personnel.
fn short_home(p: &Path) -> String {
    match crate::platform::home() {
        Some(h) if p.starts_with(&h) => format!("~{}{}", std::path::MAIN_SEPARATOR, p.strip_prefix(&h).unwrap().display()),
        _ => p.display().to_string(),
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        // Première image : la taille et l'échelle de la fenêtre ne sont pas encore connues.
        self.frame_nr = self.frame_nr.saturating_add(1);
        let frame_nr = self.frame_nr;
        if frame_nr <= 80 && crate::prof::startup_enabled() {
            crate::prof::startup(&format!("image {frame_nr} : début ({:?}, échelle {})", ui.ctx().content_rect().size(), ui.ctx().pixels_per_point()));
        }
        if !std::mem::replace(&mut self.started, true) {
            ui.painter().rect_filled(ui.max_rect(), 0.0, theme::BG);
            ui.ctx().request_repaint();
            return;
        }
        // La fenêtre passée sur un écran d'une autre échelle (portable HiDPI, écran externe) :
        // le style la suit (hinting des polices, voir theme::hinting_at), choisi sinon une fois
        // pour toutes d'après l'écran du lancement.
        if ui.ctx().global_style().visuals.text_options.font_hinting != theme::hinting_at(ui.ctx().pixels_per_point()) {
            theme::apply_style(ui.ctx(), self.settings.ui_font_size, self.settings.code_font_size);
        }
        self.adopt_early_docs();
        self.adopt_parsed(&ui.ctx().clone());
        // Diagnostic : TENET_TEST_OPEN=fichier[:ligne[:colonne]] l'ouvre au démarrage (colonne
        // absente : fin de ligne).
        if let Some(f) = std::env::var("TENET_TEST_OPEN").ok().filter(|_| !self.test_search_done) {
            let ctx = ui.ctx().clone();
            let mut parts: Vec<&str> = f.split(':').collect();
            let mut nums = Vec::new();
            while nums.len() < 2 && parts.len() > 1 && parts.last().is_some_and(|l| l.parse::<usize>().is_ok()) {
                nums.insert(0, parts.pop().unwrap().parse::<usize>().unwrap());
            }
            let path = parts.join(":");
            let line = nums.first().map_or(0, |l| l.saturating_sub(1));
            self.open(&ctx, Path::new(&path), Some((line, 0)));
            if !nums.is_empty()
                && let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active)
            {
                let len = t.doc.line_text(line).trim_end_matches(['\n', '\r']).chars().count();
                let col = nums.get(1).map_or(len, |c| c.saturating_sub(1).min(len));
                t.doc.set_cursor(t.doc.line_start(line) + col, false);
            }
            // TENET_TEST_GHOST=texte (\n pour les retours) : une proposition de l'IA au curseur.
            if let Ok(g) = std::env::var("TENET_TEST_GHOST")
                && let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active)
            {
                t.view.ghost = Some(crate::editor::Ghost { pos: t.doc.primary().head, text: g.replace("\\n", "\n"), version: t.doc.version() });
            }
            if std::env::var_os("TENET_TEST_SEARCH").is_none() && std::env::var_os("TENET_TEST_CMD").is_none() {
                self.test_search_done = true;
            }
        }
        // Diagnostic : TENET_TEST_CMD=git|commit lance une commande au démarrage.
        // « diagclick » attend que les diagnostics de la ligne soient arrivés.
        let waiting = match std::env::var("TENET_TEST_CMD").as_deref() {
            Ok("diagclick") => self.active_diagnostics().is_empty(),
            Ok("aisecurity") => !self.active_diagnostics().iter().any(|d| d.source == crate::inspect::SOURCE),
            _ => false,
        };
        if waiting {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        if let Some(c) = std::env::var("TENET_TEST_CMD").ok().filter(|_| !self.test_search_done && !waiting) {
            let ctx = ui.ctx().clone();
            self.test_search_done = true;
            match c.as_str() {
                "git" => self.run(&ctx, Cmd::GitOperations),
                "commit" => self.run(&ctx, Cmd::GitCommit),
                "filehistory" => self.run(&ctx, Cmd::FileHistory),
                "blame" => self.run(&ctx, Cmd::ToggleBlame),
                "phpdoc" => {
                    if let Some(v) = self.editor().map(|t| t.doc.version()) {
                        self.codegen_done(&ctx, codegen::Done::Generate(tenet_core::generate::Kind::PhpDoc, Vec::new(), Vec::new(), v));
                    }
                }
                "deploy" => self.run(&ctx, Cmd::Deployments),
                "folders" => self.overlay = Overlay::Folders(Box::new({ let prefs = crate::settings::FolderPrefs::load(&self.state); crate::folderpick::FolderPick::new(&self.root, &self.state.recent_projects, prefs.bookmarks, prefs.git_only) })),
                "databases" => self.run(&ctx, Cmd::Databases),
                "docker" => self.run(&ctx, Cmd::Docker),
                "about" => self.run(&ctx, Cmd::About),
                "softwrap" => self.run(&ctx, Cmd::SoftWrap),
                "tools" => self.run(&ctx, Cmd::Tools),
                "tools-offer" => crate::tools::want("ruff", crate::i18n::t("Analyse du code")),
                c if c.starts_with("install:") => self.tools_win.install(&ctx, &c["install:".len()..]),
                "bookmark" => self.toggle_numbered(3),
                "select" => {
                    if let Some(t) = self.editor() {
                        let v: Vec<usize> = std::env::var("TENET_TEST_SEL").unwrap_or("58,21,61,30".into()).split(',').filter_map(|x| x.parse().ok()).collect();
                        let (a, b) = (t.doc.pos(v[0], v[1]), t.doc.pos(v[2], v[3]));
                        t.doc.sels = vec![Selection::new(a, b)];
                        t.doc.primary = 0;
                    }
                }
                "find" => {
                    self.find.open = true;
                    self.find.show_replace = true;
                    self.find.regex = true;
                    self.find.query = r"\$(where|inout)\b".into();
                    self.find.replace = "$$sql_$1".into();
                    self.find_step(true);
                }
                "findfiles" => {
                    let mut f = crate::findfiles::FindFiles::new("$where".into(), true, None, None);
                    f.q.mask = "*.php".into();
                    if let Some(r) = &mut f.replace {
                        r.push_str("$filter");
                    }
                    self.overlay = Overlay::FindFiles(Box::new(f));
                }
                "findhelp" => {
                    self.find.open = true;
                    self.find.show_replace = true;
                    self.find.regex = true;
                    self.find.query = r"\$(where|inout)\b".into();
                    self.find.help = Some((false, pos2(330.0, 140.0)));
                }
                "diagclick" => {
                    let line = self.active_diagnostics().first().map_or(0, |d| d.line);
                    if let Some(t) = self.editor() {
                        t.view.diag_click = Some((line, pos2(330.0, 300.0)));
                    }
                }
                "delete" => {
                    let a = self.root.join("classes/stocks.php");
                    let b = self.root.join("classes/fpdi");
                    self.tree_sel = vec![a.clone(), b.clone()];
                    self.tree.expanded.insert(self.root.join("classes"));
                    self.overlay = Overlay::DeleteFiles { paths: vec![a, b] };
                }
                "log" => self.run(&ctx, Cmd::GitLog),
                "terminal" => self.run(&ctx, Cmd::Terminal),
                "claude" => self.run(&ctx, Cmd::ClaudeCode),
                "http" => self.run(&ctx, Cmd::HttpRun),
                "runtests" => self.run(&ctx, Cmd::RunTestsFile),
                "aiexplain" => self.run(&ctx, Cmd::AiExplain),
                "aisecurity" => self.run(&ctx, Cmd::AiSecurity),
                "aifixsel" => self.run(&ctx, Cmd::AiFixSelection),
                "agent" => self.run(&ctx, Cmd::AgentAsk),
                c if c.starts_with("merge=") => self.open_merge(Path::new(&c[6..])),
                _ => {}
            }
        }
        // Diagnostic : TENET_TEST_HISTORY=fichier ouvre son historique local.
        if let Some(f) = std::env::var_os("TENET_TEST_HISTORY").filter(|_| !self.test_search_done) {
            let ctx = ui.ctx().clone();
            self.open(&ctx, Path::new(&f), None);
            self.toggle_timeline();
            self.test_search_done = true;
        }
        // Diagnostic : TENET_TEST_DIFF=fichier ouvre sa comparaison avec HEAD.
        if let Some(f) = std::env::var_os("TENET_TEST_DIFF").filter(|_| !self.test_search_done) {
            let ctx = ui.ctx().clone();
            self.open_diff(&ctx, Path::new(&f));
            self.test_search_done = true;
        }
        // Diagnostic : TENET_TEST_SEARCH=motif[=>remplacement] lance une recherche au démarrage.
        if let Some(q) = std::env::var("TENET_TEST_SEARCH").ok().filter(|_| !self.test_search_done) {
            self.test_search_done = true;
            let ctx = ui.ctx().clone();
            let (q, with) = match q.split_once("=>") {
                Some((a, b)) => (a.to_string(), Some(b.to_string())),
                None => (q, None),
            };
            self.start_grep(&ctx, q, with, false, None, None);
        }
        if std::env::var_os("TENET_TEST_APPLY").is_some()
            && let Some(Tab::Search(st)) = self.tabs.get(self.active)
            && st.replaced.is_none()
            && st.job.shared.lock().unwrap().done
        {
            let (ctx, i) = (ui.ctx().clone(), self.active);
            self.project_replace(&ctx, i);
        }
        if std::env::var_os("TENET_DEBUG_EVENTS").is_some() {
            eprintln!("-- image, focus = {:?}, glissé = {:?}", ui.memory(|m| m.focused()), ui.ctx().dragged_id());
        }
        let ctx = ui.ctx().clone();
        let started = Instant::now();
        let mut prof = crate::prof::Frame::watch();
        // Molette dans les listes (explorateur, modifications, recherche…) : autant de lignes
        // par cran que dans l'éditeur (egui n'avance que de 40 points par défaut).
        {
            let want = self.settings.wheel_lines * 26.0;
            let ctx = ui.ctx();
            if ctx.options(|o| o.input_options.line_scroll_speed) != want {
                ctx.options_mut(|o| o.input_options.line_scroll_speed = want);
            }
            // Pavé tactile : la vitesse et l'élan de l'éditeur.
            self.pad_scroll.apply(ctx, self.settings.trackpad_speed.clamp(0.2, 10.0), self.settings.trackpad_inertia);
        }
        self.background(&ctx);
        crate::prof::mark(&mut prof, "fond");
        if let Some(p) = self.pending_project.take() {
            self.switch_project(&ctx, p);
        }
        // `tenet fichier` lancé ailleurs : un onglet ici, sans changer de projet.
        // (Pas dans les essais : leur file est commune à tous les fils.)
        #[cfg(all(target_os = "linux", not(test)))]
        for path in crate::handoff::take() {
            self.open(&ctx, &path, None);
        }
        #[cfg(target_os = "macos")]
        {
            crate::macopen::set_context(&ctx);
            for path in crate::macopen::take() {
                self.open_from_system(&ctx, path);
            }
            // La barre des menus : les articles choisis (Copier, Coller… sont déjà passés en
            // événements egui, dans `raw_input_hook`).
            for action in crate::macmenu::take() {
                match action {
                    crate::macmenu::Action::Run(cmd) => self.run(&ctx, cmd),
                    crate::macmenu::Action::Project(p) => self.switch_project(&ctx, p),
                }
            }
        }
        self.track_focus(&ctx);
        self.shortcuts(&ctx);
        self.overlay_ui(&ctx);
        self.refusal_ui(&ctx);
        self.ai_poll(&ctx);
        self.agent_poll(&ctx);
        self.doc_fill_poll();
        self.poll_deploy(&ctx);
        let acts = self.remote.poll(&ctx, &self.deploys);
        self.remote_actions(&ctx, acts);
        let acts = self.remote.dialogs(&ctx, &mut self.deploys);
        self.remote_actions(&ctx, acts);
        self.about.show(&ctx);
        self.tools_win.show(&ctx);
        self.secaudit_poll(&ctx);
        for id in self.tools_win.take_installed() {
            self.tool_installed(&ctx, id);
        }
        for req in self.deploy_win.show(&ctx, &self.root.clone()) {
            match req {
                crate::deployview::Request::Test(d) => self.deploy_worker.get_or_insert_with(|| crate::deploy::Worker::new(&ctx)).start(&d, crate::deploy::Op::Test),
                crate::deployview::Request::Browse(d, dir) => self.deploy_worker.get_or_insert_with(|| crate::deploy::Worker::new(&ctx)).start(&d, crate::deploy::Op::Browse(dir)),
                crate::deployview::Request::Saved => self.deploys = crate::deploy::Config::load(),
                crate::deployview::Request::PickFolder(start) => {
                    let prefs = crate::settings::FolderPrefs::load(&self.state);
                    self.deploy_win.pick_from(crate::folderpick::FolderPick::to_choose(&start, &self.state.recent_projects, prefs.bookmarks));
                }
                // Les favoris sont ceux de « Ouvrir un projet » ; son filtre git ne change pas.
                crate::deployview::Request::Bookmarks(bookmarks) => {
                    let prefs = crate::settings::FolderPrefs { bookmarks, ..crate::settings::FolderPrefs::load(&self.state) };
                    prefs.save();
                    self.state.folder_bookmarks = prefs.bookmarks;
                    self.state.save();
                }
            }
        }

        crate::prof::mark(&mut prof, "raccourcis+fenêtres");
        Panel::top("top").frame(Frame::new().fill(theme::FIELD).inner_margin(Margin::symmetric(8, 0))).exact_size(46.0).show_separator_line(true).show(ui, |ui| self.top_bar(ui));
        crate::prof::mark(&mut prof, "barre du haut");
        Panel::bottom("status").frame(Frame::new().fill(theme::FIELD).inner_margin(Margin { left: 8, right: 16, top: 6, bottom: 6 })).exact_size(36.0).show_separator_line(false).show(ui, |ui| {
            // Un onglet de données : son pied prend la place de celui de Tenet (une seule barre).
            if !self.db_mode && matches!(self.tabs.get(self.active), Some(Tab::Sheet(_))) {
                self.sheet_status_ui(ui);
            } else {
                self.status_ui(ui);
            }
        });
        crate::prof::mark(&mut prof, "barre d'état");
        if self.show_problems {
            let height = self.problems_height;
            let r = Panel::bottom("problems")
                .frame(Frame::new().fill(theme::FIELD).inner_margin(Margin::symmetric(10, 6)))
                .resizable(true)
                .default_size(height)
                .size_range(80.0..=600.0)
                .show(ui, |ui| self.problems_ui(ui));
            self.problems_height = r.response.rect.height();
        }
        if self.tests.panel {
            let height = if self.tests.height < 80.0 { 260.0 } else { self.tests.height };
            let root = self.root.clone();
            let r = Panel::bottom("tests")
                .frame(Frame::new().fill(theme::FIELD).inner_margin(Margin::symmetric(10, 6)))
                .resizable(true)
                .default_size(height)
                .size_range(100.0..=700.0)
                .show(ui, |ui| self.tests.panel_ui(ui, &root));
            self.tests.height = r.response.rect.height();
            if let Some(a) = r.inner {
                self.tests_action(&ctx, a);
            }
        }
        if let Some(a) = self.debugger.poll() {
            self.debug_action(&ctx, a);
        }
        match self.debug_check.ui(&ctx) {
            Some(crate::debug::checkview::CheckAction::Terminal(line)) => {
                let root = self.root.clone();
                self.run_in_terminal(&ctx, &root, t("Pare-feu"), &line);
            }
            Some(crate::debug::checkview::CheckAction::Listen) => {
                if !self.debugger.listening() {
                    self.debug_current(&ctx, true);
                }
            }
            None => {}
        }
        if let Some((path, line, change)) = self.debugger.edit_ui(&ctx) {
            self.edit_breakpoint(&path, line, change);
        }
        self.debugger.eval_ui(&ctx);
        if let Some(n) = self.debugger.note.take() {
            self.message = Some((n, false));
            self.save_session();
        }
        if self.debugger.panel {
            let height = if self.debugger.height < 80.0 { 300.0 } else { self.debugger.height };
            let r = Panel::bottom("debugger")
                .frame(Frame::new().fill(theme::FIELD).inner_margin(Margin::symmetric(10, 6)))
                .resizable(true)
                .default_size(height)
                .size_range(120.0..=800.0)
                .show(ui, |ui| self.debugger.panel_ui(ui));
            self.debugger.height = r.response.rect.height();
            if let Some(a) = r.inner {
                self.debug_action(&ctx, a);
            }
        }
        if self.show_terminal && !self.terminals.is_empty() {
            let height = self.terminal_height;
            let r = Panel::bottom("terminal").frame(Frame::new().fill(theme::FIELD)).resizable(true).default_size(height).size_range(120.0..=900.0).show(ui, |ui| self.terminal_ui(&ctx, ui));
            self.terminal_height = r.response.rect.height();
        } else {
            self.term_focused = false;
        }
        if self.db_mode
            && let Some(db) = self.db_ui.as_mut()
        {
            crate::dbhost::set_tab_style(TabStyle::parse(self.tab_style_preview.as_deref().unwrap_or(&self.settings.tab_style)));
            egui::CentralPanel::default().frame(Frame::new().fill(theme::BG)).show(ui, |ui| db.show(ui));
            // Ses échecs (connexion refusée…) : dans la bulle, pas dans sa barre.
            for (msg, error) in tenet_dbui::host::take_posts() {
                self.message = Some((msg, error));
                self.log_message();
                ctx.request_repaint();
            }
            if self.keyboard_nav {
                widgets::focus_ring(&ctx);
            }
            self.track_locations();
            self.frame_us = started.elapsed().as_micros() as u64;
            return;
        }
        crate::prof::mark(&mut prof, "barres+panneaux");
        if self.show_tree {
            let width = self.tree_width;
            let r = Panel::left("tree")
                .frame(Frame::new().fill(theme::FIELD).inner_margin(Margin { left: 6, right: 6, top: 6, bottom: 0 }))
                .resizable(true)
                .default_size(width)
                .size_range(160.0..=600.0)
                .show_separator_line(true)
                .show(ui, |ui| self.tree_ui(&ctx, ui));
            self.tree_width = r.response.rect.width();
        }
        crate::prof::mark(&mut prof, "explorateur");
        // Éditeurs côte à côte : chaque groupe a sa barre (voir split_ui).
        if self.split.is_none() {
            Panel::top("tabs").frame(Frame::new().fill(theme::FIELD)).exact_size(40.0).show_separator_line(false).show(ui, |ui| self.tabs_ui(&ctx, ui));
        }
        self.split_sync(&ctx);

        crate::prof::mark(&mut prof, "onglets");
        self.track_locations();
        if self.session_check.elapsed() > Duration::from_secs(15) {
            self.session_check = Instant::now();
            self.save_session();
        }
        let metrics = Metrics::new(ui, theme::code_size(self.settings.code_font_size), self.settings.line_height);
        // Fichier .http : la réponse à droite de l'éditeur.
        if let Some(Tab::Editor(t)) = self.tabs.get(self.active)
            && t.doc.language == Language::Http
            && self.http.has_panel()
        {
            let font = metrics.font.clone();
            let width = (ui.available_width() * 0.42).clamp(300.0, 720.0);
            let action = Panel::right("http-response").frame(Frame::new().fill(theme::FIELD)).resizable(true).default_size(width).size_range(260.0..=1400.0).show(ui, |ui| self.http.panel(ui, &font)).inner;
            self.http_action(&ctx, action);
        }
        // settings.json : le formulaire des réglages à droite.
        self.settings_form_panel(&ctx, ui);
        crate::prof::mark(&mut prof, "session");
        let mut area = AreaOut { git_pending: self.git_pending.take(), ..Default::default() };
        // Un tableau colle au bord gauche (sa gouttière en est le bord), pas un éditeur.
        let sheet = matches!(self.tabs.get(self.active), Some(Tab::Sheet(_)));
        egui::CentralPanel::default().frame(Frame::new().fill(theme::EDITOR_BG).inner_margin(Margin { left: if self.split.is_some() || sheet { 0 } else { 5 }, ..Margin::ZERO })).show(ui, |ui| {
            if self.split.is_some() {
                self.split_ui(&ctx, ui, &metrics, &mut area, &mut prof);
            } else {
                self.editor_area(&ctx, ui, &metrics, true, &mut area, &mut prof);
                self.tab_drop_ui(&ctx, ui);
            }
        });
        let AreaOut { git_popup, usages_wanted, inherit_wanted, diag_click, .. } = area;
        // Ce qui change après le dessin (réponse du serveur de langage, travail de fond…) n'est
        // visible qu'à l'image suivante : voir la fin de la fonction.
        let drawn = self.view_key();
        if let Some((line, at)) = diag_click {
            // Le curseur va au début du diagnostic le plus grave de la ligne, puis le menu.
            let diags = self.active_diagnostics();
            let d = diags.iter().filter(|d| d.line <= line && line <= d.end_line.max(d.line)).max_by_key(|d| d.severity).cloned();
            if let (Some(d), Some(t)) = (d, self.editor()) {
                let p = t.doc.pos(d.line, d.col);
                t.doc.set_cursor(p, false);
            }
            self.show_intentions(Some(at));
        }
        if let Some((line, up, at)) = inherit_wanted {
            self.inherit_click(&ctx, line, up, at);
        }
        if let Some((file, scope)) = self.tests.menu_ui(&ctx) {
            self.run_tests(&ctx, file, scope);
        }
        // Fin d'une exécution : le premier échec est choisi (le compte est dans la barre d'état).
        self.tests.poll();
        if let Some(pos) = usages_wanted {
            self.find_usages(&ctx, pos);
        }
        if let Some(o) = git_popup {
            self.overlay = o;
        }
        crate::prof::mark(&mut prof, "zone centrale");
        self.poll_git_job(&ctx);
        self.keep_commit_model();
        self.sync_disk(&ctx);
        crate::prof::mark(&mut prof, "git+disque");
        self.poll_lsp(&ctx);
        crate::prof::mark(&mut prof, "lsp");
        self.poll_sql(&ctx);
        self.poll_paths(&ctx);
        self.poll_templates();
        crate::prof::mark(&mut prof, "sql");
        self.poll_inspect(&ctx);
        crate::prof::mark(&mut prof, "inspections");
        self.poll_multibuffer(&ctx);
        self.poll_peek(&ctx);
        // git status régulier (toutes les 5 s) : explorateur à jour, et si HEAD a changé
        // (commit, checkout), les marques de la gouttière repartent de la nouvelle version.
        if self.git_checked.elapsed() > Duration::from_secs(5) {
            self.git_checked = Instant::now();
            self.prune_vanished_diags();
            self.git_status = git_status(&ctx, &self.root, &self.git_status);
        }
        // Fichiers changés hors de Tenet (git, terminal, autre éditeur) : au retour dans la
        // fenêtre, ou quand `git status` change (fichier créé, supprimé, déplacé, modifié pour
        // la première fois, HEAD changé), l'index relit le disque.
        let focused = ctx.input(|i| i.focused);
        let regained = focused && !std::mem::replace(&mut self.window_focused, focused);
        #[cfg(target_os = "linux")]
        if regained {
            crate::handoff::focused();
        }
        let files_print = self.git_status.lock().unwrap().as_ref().filter(|g| g.error.is_none()).map(|g| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (&g.head, &g.files).hash(&mut h);
            h.finish()
        });
        let git_moved = files_print.is_some() && files_print != self.git_files_print && std::mem::replace(&mut self.git_files_print, files_print).is_some();
        if regained || git_moved {
            self.indexer.refresh(&self.root, &self.settings, &self.excluded);
        }
        let head = self.git_status.lock().unwrap().as_ref().map(|g| g.head.clone());
        if let Some(head) = head.filter(|h| !h.is_empty() && *h != self.git_head) {
            let first = self.git_head.is_empty();
            self.git_head = head.clone();
            if !first {
                // Commit : les marques de la gouttière repartent de HEAD. L'historique local, lui,
                // reste (3 mois) : il garde les étapes intermédiaires que git n'a pas vues.
                for tab in &mut self.tabs {
                    if let Tab::Editor(t) = tab {
                        t.git_base = None;
                        t.git_changes.0 = u64::MAX;
                    }
                }
            }
        }
        // Onglet de données : un fichier à ouvrir (le CSV d'un export…), ou la fermeture
        // demandée, une fois ses modifications enregistrées.
        let sheet = match self.tabs.get_mut(self.active) {
            Some(Tab::Sheet(s)) => {
                let close = s.closable();
                // Enregistré avant de passer en mode Texte : le passage, pas la fermeture.
                let mode = if close { s.mode_after_save.take() } else { None };
                Some((std::mem::take(&mut s.requests), close, mode))
            }
            _ => None,
        };
        if let Some((requests, close, mode)) = sheet {
            for r in requests {
                match r {
                    crate::sheet::app::Request::Open(p) => self.open(&ctx, &p, None),
                }
            }
            if let Some(to_text) = mode {
                self.switch_table_mode(&ctx, to_text);
            } else if close && let Some(i) = self.tabs.iter().position(|t| matches!(t, Tab::Sheet(s) if !s.dirty() && !s.saving())).filter(|&i| i == self.active) {
                self.close(&ctx, i);
            }
        }
        // Comparaison de dossiers : une paire de fichiers à comparer, ou un fichier à ouvrir.
        // Archive : une entrée double-cliquée.
        if let Some(Tab::Media(m)) = self.tabs.get_mut(self.active)
            && let Some(entry) = m.open_entry.take()
        {
            let zip = m.path.clone();
            self.zip_open(&ctx, zip, entry);
        }
        self.zip_poll(&ctx);
        // Aperçu d'un binaire : « Ouvrir comme texte ».
        if let Some(Tab::Media(m)) = self.tabs.get_mut(self.active)
            && std::mem::take(&mut m.open_as_text)
        {
            let path = m.path.clone();
            self.open_as_text = true;
            self.open(&ctx, &path, None);
        }
        // Éditeur hexa : « Ouvrir comme texte », ou la fermeture demandée, une fois enregistré.
        if let Some(Tab::Hex(h)) = self.tabs.get_mut(self.active) {
            let (as_text, close) = (std::mem::take(&mut h.open_as_text), h.closable());
            let path = h.path.clone();
            if close {
                h.close_when_saved = false;
                let i = self.active;
                self.close(&ctx, i);
            } else if as_text {
                self.open_as_text = true;
                self.open(&ctx, &path, None);
            }
        }
        let folder = match self.tabs.get_mut(self.active) {
            Some(Tab::Folder(f)) => Some((f.open_request.take(), f.open_file.take())),
            _ => None,
        };
        if let Some((pair, file)) = folder {
            if let Some([left, right]) = pair {
                self.compare_pair(&left, &right);
            }
            if let Some(path) = file {
                self.open(&ctx, &path, None);
            }
        }
        // Conflits : enregistrer le résultat et `git add`, ou ouvrir le fichier.
        let merge = match self.tabs.get_mut(self.active) {
            Some(Tab::Merge(m)) => Some((m.path.clone(), m.save_request.take(), std::mem::take(&mut m.open_request))),
            _ => None,
        };
        if let Some((path, save, open)) = merge {
            if let Some(text) = save {
                let written = match self.tabs.iter_mut().find_map(|t| match t {
                    Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()) => Some(e),
                    _ => None,
                }) {
                    Some(e) => {
                        let len = e.doc.rope.len_chars();
                        e.doc.seal_history();
                        e.doc.apply(vec![(0..len, text.clone())], Kind::Other);
                        e.doc.seal_history();
                        e.doc.save().map_err(|e| e.to_string())
                    }
                    None => std::fs::write(&path, &text).map_err(|e| e.to_string()),
                };
                match written {
                    Ok(()) => {
                        crate::history::record(&path, text);
                        let top = self.git_top();
                        let rel = path.strip_prefix(&top).unwrap_or(&path).to_path_buf();
                        self.start_git(crate::git::mark_resolved(&ctx, &top, rel));
                        let i = self.active;
                        drop_later(self.remove_tab(i));
                        self.active = i.min(self.tabs.len().saturating_sub(1));
                    }
                    Err(e) => self.message = Some((tr!("Échec de l'écriture de {} : {}", path.display(), e), true)),
                }
            }
            if open {
                self.open(&ctx, &path, None);
            }
        }
        // Docker : un shell ou des journaux dans un terminal intégré.
        let docker_term = match self.tabs.get_mut(self.active) {
            Some(Tab::Docker(d)) => d.terminal_request.take(),
            _ => None,
        };
        if let Some((name, cmd)) = docker_term {
            self.new_terminal(&ctx, Some(&cmd));
            if let Some(term) = self.terminals.last_mut() {
                term.rename(&name);
            }
        }
        // Journal git : rebase, cherry-pick, revert demandés par le menu d'un commit.
        let log_git = match self.tabs.get_mut(self.active) {
            Some(Tab::Log(l)) => l.git_request.take().map(|r| (l.top.clone(), r)),
            _ => None,
        };
        if let Some((top, r)) = log_git {
            self.log_git_request(&ctx, &top, r);
        }
        // Journal git : comparer un fichier entre un commit et son parent (lecture seule).
        let log_diff = match self.tabs.get_mut(self.active) {
            Some(Tab::Log(l)) => l.diff_request.take().map(|r| (l.top.clone(), r)),
            _ => None,
        };
        if let Some((top, (parent, hash, path))) = log_diff {
            let old = if parent.is_empty() { None } else { crate::logview::show_file(&top, &parent, &path) };
            let new = crate::logview::show_file(&top, &hash, &path);
            let short = |h: &str| h[..h.len().min(8)].to_string();
            let name = Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let left_label = if parent.is_empty() { t("absent").to_string() } else { short(&parent) };
            let mut tab = DiffTab::new(format!("{name} @ {}", short(&hash)), top.join(&path), left_label, old.as_deref().unwrap_or(""), short(&hash), new.as_deref().unwrap_or(""), Language::from_path(Path::new(&path)));
            tab.read_only = true;
            let at = (self.active + 1).min(self.tabs.len());
            self.insert_tab(at, Tab::Diff(Box::new(tab)));
            self.active = at;
        }
        // Historique local : restaurer une version, la comparer à l'actuelle, fermer la frise.
        let hist = match self.tabs.get_mut(self.active) {
            Some(Tab::Editor(t)) => t.timeline.as_mut().map(|h| (h.path.clone(), h.restore_request.take(), h.compare_request.take(), std::mem::take(&mut h.close_request), std::mem::take(&mut h.zoom_request))),
            _ => None,
        };
        if let Some((path, restore, compare, close, zoom)) = hist {
            if zoom != 0 {
                self.zoom(&ctx, zoom as f32);
            }
            if let Some(Tab::Editor(e)) = self.tabs.get_mut(self.active) {
                if close {
                    e.timeline = None;
                }
                if let Some(text) = restore {
                    // L'état actuel reste dans l'historique : la restauration se défait aussi par là.
                    crate::history::record(&path, e.doc.rope.to_string());
                    let len = e.doc.rope.len_chars();
                    e.doc.seal_history();
                    e.doc.apply(vec![(0..len, text)], Kind::Other);
                    e.doc.seal_history();
                    if let Some(h) = &mut e.timeline {
                        h.back_to_now();
                        h.saved();
                    }
                    self.message = Some((t("Version restaurée dans l'éditeur (Ctrl-Z pour annuler)").into(), false));
                }
            }
            if let Some((label, old)) = compare {
                let current = self.editor().map(|e| e.doc.rope.to_string()).unwrap_or_default();
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let tab = DiffTab::new(format!("{name} ↔ {label}"), path.clone(), label, &old, t("version actuelle").to_string(), &current, Language::from_path(&path));
                let at = (self.active + 1).min(self.tabs.len());
                self.insert_tab(at, Tab::Diff(Box::new(tab)));
                self.active = at;
            }
        }
        // Bloc repris dans une comparaison.
        let (take, take_left) = match self.tabs.get_mut(self.active) {
            Some(Tab::Diff(d)) => (d.take_request.take(), d.take_left_request.take()),
            _ => (None, None),
        };
        if let Some(b) = take {
            let i = self.active;
            self.take_block(&ctx, i, b);
        }
        if let Some(b) = take_left {
            let i = self.active;
            self.take_block_left(&ctx, i, b);
        }
        // L'étoile de l'IA à côté de la sélection.
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active)
            && std::mem::take(&mut t.view.agent_request)
        {
            self.agent_open_with(true);
        }
        // Menu du clic droit de l'éditeur.
        let menu = match self.tabs.get_mut(self.active) {
            Some(Tab::Editor(t)) => t.view.menu_request.take(),
            _ => None,
        };
        if let Some(cmd) = menu {
            // Les commandes du débogueur visent l'endroit du clic droit, pas le curseur.
            let at = match self.tabs.get_mut(self.active) {
                Some(Tab::Editor(t)) => t.view.menu_pos.take(),
                _ => None,
            };
            match cmd {
                Cmd::DebugRunToCursor | Cmd::DebugEvaluate | Cmd::DebugAddWatch => self.debug_cmd(&ctx, cmd, at),
                _ => self.run(&ctx, cmd),
            }
        }
        // Survol : la documentation du nom sous la souris.
        let hover = match self.tabs.get_mut(self.active) {
            Some(Tab::Editor(t)) => t.view.hover_request.take().map(|(p, s)| (p, s, t.view.diag_card_shown())),
            _ => None,
        };
        if let Some((pos, short, diag_card)) = hover {
            // Pendant une pause : la valeur sous la souris (la sélection si on la survole).
            if self.settings.debug_hover_values
                && self.debugger.paused()
                && let Some((path, range, expr)) = self.debug_expr_at(Some(pos))
            {
                self.debugger.hover_expr(&path, range, expr);
            }
            // Une bulle de diagnostic ouverte : seule la valeur du débogueur est demandée.
            if (self.settings.hover_docs || short) && !diag_card {
                self.show_doc(&ctx, pos, true, short);
            }
        }
        // Demandes de l'éditeur : déclaration (Ctrl-clic), zoom (Ctrl-molette).
        let (goto, zoom) = match self.tabs.get_mut(self.active) {
            Some(Tab::Editor(t)) => (t.view.goto_request.take(), std::mem::take(&mut t.view.zoom_request)),
            Some(Tab::Diff(d)) => (None, std::mem::take(&mut d.zoom_request)),
            _ => (None, 0),
        };
        crate::prof::mark(&mut prof, "reste");
        if let Some(pos) = goto {
            self.goto_declaration(&ctx, pos);
        }
        let peek = match self.tabs.get_mut(self.active) {
            Some(Tab::Editor(t)) => t.view.peek_request.take(),
            _ => None,
        };
        if let Some(pos) = peek {
            self.peek_click(&ctx, pos);
        }
        crate::prof::mark(&mut prof, "déclaration");
        // Lien de l'aperçu Markdown vers un fichier du projet.
        if let Some((path, line)) = crate::mdview::take_open_request(&ctx) {
            self.open(&ctx, &path, line.map(|l| (l, 0)));
        }
        if zoom != 0 {
            self.zoom(&ctx, zoom as f32);
        }
        // Onglet, curseur, fenêtre ou message changés après le dessin : une image de plus,
        // sinon (sans événement d'entrée, ex. réponse du serveur de langage au Ctrl-clic) le
        // résultat n'apparaîtrait qu'au prochain mouvement de la souris.
        if self.view_key() != drawn {
            ctx.request_repaint();
        }
        // Première image utile : les serveurs (langage, Mago) se lancent à la suivante, et
        // l'index passe à pleine puissance.
        if frame_nr == 2 {
            crate::project::ui_ready();
            ctx.request_repaint();
        }
        self.guide_ui(&ctx);
        if self.keyboard_nav {
            widgets::focus_ring(&ctx);
        }
        crate::prof::mark(&mut prof, "fin");
        self.frame_us = started.elapsed().as_micros() as u64;
        if frame_nr <= 80 && crate::prof::startup_enabled() {
            crate::prof::startup(&format!("image {frame_nr} : fin de ui ({:.2} ms)", self.frame_us as f64 / 1000.0));
            if let Some(Tab::Editor(t)) = self.tabs.get(self.active)
                && !t.doc.awaits_syntax()
                && !std::mem::replace(&mut self.colored_logged, true)
            {
                crate::prof::startup(&format!("image {frame_nr} : onglet actif coloré"));
            }
        }
        // Après tout ce que l'image a changé : la barre des menus le montre à son ouverture.
        #[cfg(target_os = "macos")]
        self.sync_mac_menu(&ctx);
        if let Some(p) = prof {
            p.finish_watched("image", frame_nr as u64, || self.slow_context(&ctx));
        }
        if std::env::var_os("TENET_FRAME_LOG").is_some() {
            eprintln!("image {:.3} ms", self.frame_us as f64 / 1000.0);
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // macOS : Couper, Copier, Coller, Annuler… choisis dans la barre des menus, comme s'ils
        // venaient du clavier (ils vont à ce qui a le focus).
        #[cfg(target_os = "macos")]
        raw.events.extend(crate::macmenu::input_events());
        // Test de performance : TENET_FAKE_POINTER fait balader une souris fictive.
        if std::env::var_os("TENET_FAKE_POINTER").is_some() {
            let t = raw.time.unwrap_or(0.0) as f32;
            let p = egui::pos2(400.0 + 300.0 * (t * 1.3).sin(), 400.0 + 250.0 * (t * 0.9).cos());
            raw.events.push(egui::Event::PointerMoved(p));
            ctx.request_repaint();
        }
        if std::env::var_os("TENET_DEBUG_EVENTS").is_some() {
            for e in &raw.events {
                if !matches!(e, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_)) {
                    eprintln!("{e:?}");
                }
            }
        }
        // Test : TENET_TEST_POINTER="m:x,y;c:x,y;…" déplace (m) ou clique (c) une souris
        // fictive, une étape toutes les 0,7 s à partir de 2 s.
        if let Ok(script) = std::env::var("TENET_TEST_POINTER") {
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
            static STEP: AtomicUsize = AtomicUsize::new(0);
            static RELEASE: AtomicBool = AtomicBool::new(false);
            static ALT: AtomicBool = AtomicBool::new(false);
            let steps: Vec<&str> = script.split(';').filter(|s| !s.is_empty()).collect();
            let time = raw.time.unwrap_or(0.0);
            let parse = |s: &str| -> Option<(char, egui::Pos2)> {
                let (k, xy) = s.split_once(':')?;
                let (x, y) = xy.split_once(',')?;
                Some((k.chars().next()?, egui::pos2(x.trim().parse().ok()?, y.trim().parse().ok()?)))
            };
            if RELEASE.swap(false, Ordering::Relaxed)
                && let Some((k, p)) = steps.get(STEP.load(Ordering::Relaxed).saturating_sub(1)).and_then(|s| parse(s))
            {
                let button = if k == 'r' { egui::PointerButton::Secondary } else { egui::PointerButton::Primary };
                raw.events.push(egui::Event::PointerButton { pos: p, button, pressed: false, modifiers: Default::default() });
            }
            // Un compositeur sans clavier (sway sans écran) ne donne jamais le focus à la
            // fenêtre : sans lui, aucun widget n'a le clavier (`Response::has_focus`).
            raw.focused = true;
            let i = STEP.load(Ordering::Relaxed);
            // TENET_TEST_STEP_MS : l'écart entre deux étapes (700 ms par défaut).
            let step = std::env::var("TENET_TEST_STEP_MS").ok().and_then(|v| v.parse::<f64>().ok()).map_or(0.7, |ms| ms / 1000.0);
            if i < steps.len() && time > 2.0 + step * i as f64 {
                STEP.store(i + 1, Ordering::Relaxed);
                // w:dx,dy : molette (crans) ; z:dx,dy : la même avec Ctrl ; s:dx,dy : avec Maj.
                if let Some((k @ ('w' | 'z' | 's'), d)) = parse(steps[i]).filter(|(k, _)| matches!(k, 'w' | 'z' | 's')) {
                    let modifiers = match k {
                        'z' => egui::Modifiers::COMMAND,
                        's' => egui::Modifiers::SHIFT,
                        _ => Default::default(),
                    };
                    raw.events.push(egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: egui::vec2(d.x, d.y), phase: egui::TouchPhase::Move, modifiers, source: egui::MouseWheelSource::Wheel });
                } else if let Some(text) = steps[i].strip_prefix("t:") {
                    raw.events.push(egui::Event::Text(text.to_string()));
                } else if let Some(name) = steps[i].strip_prefix("k:") {
                    // k:Escape, k:ctrl+F, k:ctrl+alt+B, k:alt+Enter, k:shift+F3… : une touche, pressée puis
                    // relâchée. Les préfixes se cumulent : k:ctrl+alt+O, k:shift+Tab.
                    let (mut mods, mut name) = (egui::Modifiers::NONE, name);
                    loop {
                        if let Some(n) = name.strip_prefix("ctrl+") {
                            mods = mods | egui::Modifiers::COMMAND;
                            name = n;
                        } else if let Some(n) = name.strip_prefix("alt+") {
                            mods = mods | egui::Modifiers::ALT;
                            name = n;
                        } else if let Some(n) = name.strip_prefix("shift+") {
                            mods = mods | egui::Modifiers::SHIFT;
                            name = n;
                        } else {
                            break;
                        }
                    }
                    if let Some(key) = egui::Key::from_name(name) {
                        for pressed in [true, false] {
                            raw.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: mods });
                        }
                    }
                } else if steps[i] == "e:" {
                    raw.events.push(egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
                } else if let Some((k, p)) = parse(steps[i]) {
                    raw.events.push(egui::Event::PointerMoved(p));
                    if k == 'c' || k == 'r' {
                        let button = if k == 'r' { egui::PointerButton::Secondary } else { egui::PointerButton::Primary };
                        raw.events.push(egui::Event::PointerButton { pos: p, button, pressed: true, modifiers: Default::default() });
                        RELEASE.store(true, Ordering::Relaxed);
                    } else if k == 'p' {
                        // p:x,y : bouton enfoncé ici, relâché à l'étape « u:x,y » (glisser).
                        raw.events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
                    } else if k == 'q' {
                        // q:x,y : bouton enfoncé avec Alt (sélection en colonne), Alt tenu jusqu'à « u ».
                        ALT.store(true, Ordering::Relaxed);
                        raw.events.push(egui::Event::ModifiersChanged(egui::Modifiers::ALT));
                        raw.events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::ALT });
                    } else if k == 'n' {
                        // n:x,y : bouton du milieu enfoncé, relâché à l'étape « v:x,y ».
                        raw.events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Middle, pressed: true, modifiers: Default::default() });
                    } else if k == 'v' {
                        raw.events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Middle, pressed: false, modifiers: Default::default() });
                    } else if k == 'u' {
                        let modifiers = if ALT.swap(false, Ordering::Relaxed) { egui::Modifiers::ALT } else { Default::default() };
                        raw.events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers });
                        if modifiers.alt {
                            raw.events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
                        }
                    } else if k == 'b' {
                        // b:x,y : bouton « précédent » de la souris (Extra1).
                        for pressed in [true, false] {
                            raw.events.push(egui::Event::PointerButton { pos: p, button: egui::PointerButton::Extra1, pressed, modifiers: Default::default() });
                        }
                    }
                }
            }
            ctx.request_repaint();
        }
        // fcitx5 répond à chaque position de curseur de saisie qu'egui lui envoie par une
        // pré-édition vide et un « changement » de modificateurs identique au précédent.
        let composing = &mut self.ime_composing;
        let modifiers = &mut self.modifiers;
        raw.events.retain(|e| match e {
            egui::Event::Ime(ime) => ime_event_counts(composing, ime),
            egui::Event::ModifiersChanged(m) => std::mem::replace(modifiers, *m) != *m,
            _ => true,
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // L'autocomplétion arrête ses processus (serveur local, réserve de Claude).
        self.ai = None;
        self.save_session();
        crate::settings::State::flush();
        if let Some(db) = &self.db_ui {
            db.save_state();
        }
        // Comme IntelliJ : rien n'est perdu en quittant, les fichiers modifiés sont enregistrés.
        self.sync_multis();
        for d in self.peeks.open.iter_mut().flat_map(|p| p.multi.own.values_mut()).filter(|d| d.is_dirty()) {
            let _ = d.save();
        }
        for tab in &mut self.tabs {
            if let Tab::Sheet(s) = tab {
                s.save_on_exit();
            }
            if let Tab::Hex(h) = tab {
                h.save_on_exit();
            }
            if let Tab::Editor(t) = tab
                && t.doc.is_dirty()
                && t.doc.path.is_some()
            {
                let _ = t.doc.save();
            }
            if let Tab::Multi(m) = tab {
                for d in m.own.values_mut().filter(|d| d.is_dirty()) {
                    let _ = d.save();
                }
            }
        }
    }
}

/// Le curseur se prête-t-il à une proposition de l'IA : un seul curseur, sans sélection, et
/// après lui sur la ligne seulement des espaces ou des fermetures.
/// Ce qui décide de l'autocomplétion par l'IA : changé, elle repart (réserve de Claude comprise).
/// Ce qui décide des dossiers parcourus.
fn scan_choice(s: &Settings) -> (&[String], &[String]) {
    (&s.stubs_only, &s.search_exclude)
}

fn ai_choice(s: &Settings) -> (String, String, String, String, String, String) {
    (s.ai_completion_provider.trim().to_lowercase(), s.gemini_completion_model.clone(), s.claude_completion_model.clone(), s.gemini_key.clone(), s.ai_server.clone(), s.ai_model.clone())
}

fn eligible(doc: &Document) -> bool {
    if doc.sels.len() != 1 || !doc.primary().is_empty() {
        return false;
    }
    let (line, col) = doc.line_col(doc.primary().head);
    doc.line_text(line).chars().skip(col).all(|c| c.is_whitespace() || ")]}'\";,".contains(c))
}

/// Nettoie une proposition : rien après la fin du bloc où l'on écrit, rien qui répète les
/// lignes déjà présentes après le curseur, pas d'espaces en fin.
fn clean_proposal(doc: &Document, pos: usize, text: &str) -> String {
    let line = doc.line_of(pos);
    let cur = doc.line_text(line);
    let indent = |s: &str| s.chars().take_while(|c| *c == ' ' || *c == '\t').count();
    let base = indent(&cur);
    let rest: String = cur.chars().skip(pos - doc.line_start(line)).collect();
    let next = (line + 1..(line + 40).min(doc.len_lines())).map(|l| doc.line_text(l).trim_end().to_string()).find(|l| !l.trim().is_empty());
    // Les lignes qui suivent déjà (30) : une proposition qui en recopie une s'arrête là (le
    // modèle reproposait le PHPDoc tout juste créé sous le curseur, en boucle).
    let telling = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).count() >= 3;
    let following: std::collections::HashSet<String> = (line + 1..(line + 31).min(doc.len_lines())).map(|l| doc.line_text(l).trim().to_string()).filter(|l| telling(l)).collect();
    let before: String = cur.chars().take(pos - doc.line_start(line)).collect();
    let mut out: Vec<&str> = Vec::new();
    for (k, l) in text.split('\n').enumerate() {
        if k == 0 {
            let whole = format!("{before}{l}");
            if telling(l) && following.contains(whole.trim()) {
                return String::new();
            }
        }
        if k > 0 {
            if next.as_deref() == Some(l.trim_end()) || (telling(l) && following.contains(l.trim())) {
                break;
            }
            if !l.trim().is_empty() && indent(l) < base {
                // Le bloc se ferme : on garde l'accolade, pas ce qui suit.
                if l.trim().chars().all(|c| ")]};,".contains(c)) {
                    out.push(l);
                }
                break;
            }
        }
        out.push(l);
    }
    let mut s = out.join("\n").trim_end().to_string();
    // « foo(|) » : la fin de ligne existe déjà.
    let rest = rest.trim();
    if !s.contains('\n') && !rest.is_empty() && s.ends_with(rest) {
        s.truncate(s.len() - rest.len());
    }
    s
}

#[cfg(test)]
mod ai_tests {
    use super::*;

    #[test]
    fn proposals_are_trimmed_to_the_block() {
        let src = "<?php\nfunction f() {\n    $a = \n}\n";
        let doc = Document::new(src, Language::Php);
        let pos = src.find("= ").unwrap() + 2;
        // S'arrête à l'accolade déjà présente, et à ce qui suit la fin du bloc.
        assert_eq!(clean_proposal(&doc, pos, "1;\n    return $a;\n}\nfunction g() {}"), "1;\n    return $a;");
        // Fin de ligne existante : « foo(|) ».
        let src = "<?php\nfoo()\n";
        let doc = Document::new(src, Language::Php);
        assert_eq!(clean_proposal(&doc, 10, "$x, 2)"), "$x, 2");
        assert!(eligible(&{
            let mut d = Document::new(src, Language::Php);
            d.set_cursor(10, false);
            d
        }));
        // Ne repropose pas un PHPDoc déjà écrit sous le curseur.
        let src = "<?php\n/**\n * \n *\n * @param mixed $zip\n * @return int\n */\nfunction f($zip) {}\n";
        let doc = Document::new(src, Language::Php);
        let pos = src.find(" * \n").unwrap() + 3;
        assert_eq!(clean_proposal(&doc, pos, "@param mixed $zip\n * @return int\n */"), "");
        assert_eq!(clean_proposal(&doc, pos, "Calcule le niveau de revenu.\n *\n * @param mixed $zip"), "Calcule le niveau de revenu.");
    }
}

/// Une expression qui trouve `word` en mot entier (« $x » compris).
/// Les dossiers qui complètent un chemin tapé : le dossier lui-même s'il existe et finit
/// par « / », puis ses sous-dossiers dont le nom commence par (ou contient) la fin tapée.
/// Où chercher des projets (dépôts git) : ~/Work, et les dossiers des projets récents et du
/// projet ouvert (`~/biodrive/devs/.secondary/cream` : `.secondary`, et `devs` qui le
/// contient, un dossier caché ne venant pas seul). Ni le dossier personnel entier, ni / , ni
/// les dossiers temporaires.
fn project_bases(recent: &[PathBuf], root: &Path) -> Vec<PathBuf> {
    let home = crate::platform::home();
    let tmp = std::env::temp_dir();
    let mut out: Vec<PathBuf> = home.iter().map(|h| h.join("Work")).filter(|p| p.is_dir()).collect();
    for p in std::iter::once(root).chain(recent.iter().map(PathBuf::as_path)) {
        let Some(parent) = p.parent() else { continue };
        let mut cands = vec![parent];
        if parent.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))
            && let Some(gp) = parent.parent()
        {
            cands.push(gp);
        }
        for c in cands {
            let banned = c.parent().is_none() || home.as_deref().is_some_and(|h| h.starts_with(c)) || c.starts_with(&tmp) || c.starts_with("/tmp");
            // Déjà couvert par une base qui le contient (la recherche descend de 4 niveaux).
            if banned || out.iter().any(|b| c.starts_with(b) && c.components().count() - b.components().count() <= 2) || !c.is_dir() {
                continue;
            }
            out.retain(|b| !(b.starts_with(c) && b.components().count() - c.components().count() <= 2));
            out.push(c.to_path_buf());
        }
    }
    out
}

fn expand_tilde(q: &str) -> String {
    match q.strip_prefix('~') {
        Some(rest) => format!("{}{rest}", crate::platform::home().unwrap_or_default().display()),
        None => q.to_string(),
    }
}

fn path_candidates(q: &str) -> Vec<PathBuf> {
    let expanded = expand_tilde(q);
    let (dir, prefix) = match expanded.rfind('/') {
        Some(i) => (&expanded[..=i], &expanded[i + 1..]),
        None => ("/", expanded.as_str()),
    };
    let dir = PathBuf::from(dir);
    let mut out = Vec::new();
    if prefix.is_empty() && dir.is_dir() {
        out.push(dir.components().collect::<PathBuf>());
    }
    let lower = prefix.to_lowercase();
    let mut subs: Vec<(u8, String, PathBuf)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || (t.is_symlink() && e.path().is_dir())))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            // Les dossiers cachés (`.secondary`) aussi, triés avec les autres comme `ls` (en
            // tête) : le dialogue du système ne les montre pas.
            let n = name.to_lowercase();
            let rank = if n.starts_with(&lower) { 0 } else if n.contains(&lower) { 1 } else { return None };
            Some((rank, n, e.path()))
        })
        .collect();
    subs.sort();
    out.extend(subs.into_iter().take(300).map(|(_, _, p)| p));
    out
}

fn word_regex(word: &str) -> regex::Regex {
    let w = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let pre = if w(word.chars().next()) { r"\b" } else { "" };
    let post = if w(word.chars().last()) { r"\b" } else { "" };
    regex::Regex::new(&format!("{pre}{}{post}", regex::escape(word))).expect("motif échappé")
}

/// Passe un texte dans un formateur (entrée standard → sortie standard) ; None s'il est absent
/// ou échoue.
fn run_filter(prog: &str, args: &[String], input: &str) -> Option<String> {
    use std::io::Write;
    let mut child = crate::platform::command(prog).args(args).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
    let mut stdin = child.stdin.take()?;
    let text = input.to_string();
    let writer = std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    let out = child.wait_with_output().ok()?;
    let _ = writer.join();
    (out.status.success() && !out.stdout.is_empty()).then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod param_tests {
    use super::bench::Harness;
    use std::time::Duration;

    /// Aide aux paramètres dans un fichier de plus de 32 Ko : les signatures du fichier ne sont
    /// pas recalculées à chaque lettre tapée dans un appel, mais un appel d'une fonction du
    /// fichier l'ouvre, et une fonction écrite à l'instant est trouvée dès que les nouvelles
    /// signatures arrivent.
    #[test]
    fn parameter_help_in_big_file() {
        let dir = std::env::temp_dir().join(format!("tenet-param-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.php");
        let mut src = String::from("<?php\nfunction main() {\n    \n}\n");
        for i in 0..800 {
            src.push_str(&format!("function filler_{i}(int $count, string $label) {{\n    return $count . $label;\n}}\n"));
        }
        assert!(src.len() > 32 * 1024);
        std::fs::write(&file, &src).unwrap();
        let mut h = Harness::new(&dir, Some(&file));
        h.open(&file);
        h.settle(Duration::from_secs(5));
        let popup = |h: &mut Harness| h.app.editor().unwrap().view.param_popup.as_ref().map(|p| p.entries[0].sig.name.clone());
        let at_body = |h: &mut Harness| {
            let t = h.app.editor().unwrap();
            let p = t.doc.line_end(2);
            t.doc.set_cursor(p, false);
        };
        // Une fonction du fichier.
        at_body(&mut h);
        h.text("filler_3(");
        h.settle(Duration::from_secs(5));
        assert_eq!(popup(&mut h).as_deref(), Some("filler_3"));
        h.text("1, ");
        assert_eq!(popup(&mut h).as_deref(), Some("filler_3"));
        // Une fonction écrite à l'instant, appelée aussitôt.
        h.key(egui::Key::Escape, egui::Modifiers::NONE);
        let t = h.app.editor().unwrap();
        let end = t.doc.rope.len_chars();
        t.doc.set_cursor(end, false);
        h.text("function brand_new(int $zz) {}");
        at_body(&mut h);
        h.key(egui::Key::Enter, egui::Modifiers::NONE);
        h.text("brand_new(");
        // Les signatures d'il y a moins de 300 ms servent : l'image qui les refait est demandée
        // pour plus tard, ce que `settle` n'attend pas (sous charge, il conclut avant).
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while popup(&mut h).is_none() && std::time::Instant::now() < until {
            h.settle(Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(popup(&mut h).as_deref(), Some("brand_new"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod path_tests {
    #[test]
    fn completes_typed_paths() {
        let dir = std::env::temp_dir().join(format!("tenet-paths-{}", std::process::id()));
        for d in ["Alpha", "beta", ".cache", "zalpha"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("file.txt"), "").unwrap();
        let names = |q: &str| super::path_candidates(q).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        let base = dir.display().to_string();
        assert_eq!(names(&format!("{base}/al")), ["Alpha", "zalpha"]);
        let all = names(&format!("{base}/"));
        assert_eq!(all[0], dir.file_name().unwrap().to_string_lossy());
        // Les dossiers cachés aussi, après les autres.
        assert_eq!(&all[1..], [".cache", "Alpha", "beta", "zalpha"]);
        assert_eq!(names(&format!("{base}/.c")), [".cache"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod git_tests {
    use tenet_core::diff::line_changes;
    use tenet_core::{Document, Language};

    #[test]
    fn revert_each_kind_of_hunk() {
        let base: Vec<String> = "a\nb\nc\nd\n".split('\n').map(str::to_string).collect();
        for current in ["a\nB\nc\nd\n", "a\nc\nd\n", "a\nb\nnew\nc\nd\n", "a\nb\nc\nd\nend", "a\nb\nc\nd"] {
            let mut doc = Document::new(current, Language::Plain);
            let lines: Vec<String> = current.split('\n').map(str::to_string).collect();
            let changes = line_changes(&base, &lines);
            assert!(!changes.is_empty(), "{current:?}");
            // Du dernier au premier : les indices des blocs précédents restent justes.
            for c in changes.iter().rev() {
                let old = base[c.old.clone()].to_vec();
                super::revert_hunk(&mut doc, c, &old);
            }
            assert_eq!(doc.rope.to_string(), "a\nb\nc\nd\n", "{current:?}");
        }
    }
}

/// Alt-Entrée sur une inspection : la faire taire pour l'instruction, la fonction ou le fichier,
/// par un commentaire `@noinspection` comme IntelliJ.
fn suppress_intentions(doc: &mut Document, code: &str, line: usize) -> Vec<tenet_core::intentions::Intention> {
    use tenet_core::intentions::Intention;
    let lang = doc.language;
    let indent = |doc: &Document, l: usize| doc.line_text(l).chars().take_while(|c| c.is_whitespace() && *c != '\n').collect::<String>();
    let byte = |doc: &Document, l: usize| doc.rope.char_to_byte(doc.line_start(l));
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let mut out = Vec::new();
    let unused = ["PhpUnused", "JSUnusedGlobalSymbols"].contains(&code);
    let at = byte(doc, line);
    // Déclaration inutilisée : seulement au niveau de la méthode (comme IntelliJ), plus bas.
    if !unused {
        out.push(Intention { title: leak(tr!("Ignorer « {} » pour cette instruction", code)), edits: vec![(at..at, crate::suppress::comment(lang, code, &indent(doc, line)))], caret: None });
    }
    if let Some((top, _)) = doc.member_at(line) {
        let first = doc.line_text(top);
        // Une doc /** sur plusieurs lignes reçoit la mention ; sinon, un commentaire au-dessus.
        let edit = if lang == Language::Php && first.trim() == "/**" {
            let at = byte(doc, top + 1);
            (at..at, format!("{} * @noinspection {code}\n", indent(doc, top)))
        } else {
            let at = byte(doc, top);
            (at..at, crate::suppress::comment(lang, code, &indent(doc, top)))
        };
        let title = if unused { tr!("Marquer comme utilisée (@noinspection {})", code) } else { tr!("Ignorer « {} » pour la fonction", code) };
        out.push(Intention { title: leak(title), edits: vec![edit], caret: None });
    }
    if unused {
        return out;
    }
    let head = if doc.line_text(0).trim_start().starts_with("<?php") || doc.line_text(0).starts_with("#!") { 1 } else { 0 };
    let at = byte(doc, head.min(doc.len_lines().saturating_sub(1)));
    out.push(Intention { title: leak(tr!("Ignorer « {} » pour le fichier", code)), edits: vec![(at..at, crate::suppress::comment(lang, code, ""))], caret: None });
    out
}

/// L'entrée « Supprimer » du menu de l'explorateur (un élément ou toute la sélection).
fn delete_item(ui: &mut Ui, n: usize) -> bool {
    let label = if n > 1 { tr!("Supprimer {} éléments", n) } else { t("Supprimer").to_string() };
    widgets::Item::new(&label).icon(Some(Icon::Trash)).keys("Delete").show(ui).clicked()
}

/// Diagnostics de type sur une variable PHP (Mago, PHPStan…) : Alt-Entrée propose de déclarer
/// son type (`/** @var array $x */` au-dessus de sa dernière affectation) et, si un `if` la
/// vérifie par une fonction du fichier, de faire de cette fonction une garde de type
/// (`@psalm-assert-if-true`, lu par Mago, PHPStan et Psalm).
fn type_intentions(doc: &mut Document, d: &Diagnostic) -> Vec<tenet_core::intentions::Intention> {
    use tenet_core::intentions::Intention;
    let mut out = Vec::new();
    let Some(code) = crate::suppress::code_of(d) else { return out };
    if doc.language != Language::Php || !(code.contains("mixed") || code.contains("iterator") || code.contains("array-access") || code.contains("possibly")) {
        return out;
    }
    let ty = if code.contains("iterator") || code.contains("array") { "array" } else if code.contains("method") || code.contains("property") { "object" } else { "array" };
    // Le nom de la variable visée par le diagnostic.
    let text = doc.line_text(d.line).into_owned();
    let from: String = text.chars().skip(d.col).collect();
    let var: String = {
        let mut it = from.chars();
        if it.next() != Some('$') {
            return out;
        }
        let name: String = it.take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if name.is_empty() || name == "this" {
            return out;
        }
        format!("${name}")
    };
    // `$data['queries']['x']` : « array » ne dit rien du contenu d'une clé (mixed). La forme
    // décrit les clés lues : array{queries: array{x: array, ...}, ...}.
    let keys: Vec<String> = {
        static KEY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r#"^\[\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*\]"#).unwrap());
        let mut rest = &from[var.len()..];
        let mut out = Vec::new();
        while let Some(c) = KEY.captures(rest) {
            out.push(c[1].to_string());
            rest = &rest[c[0].len()..];
        }
        out
    };
    let ty: String = keys.iter().rev().fold(ty.to_string(), |inner, k| format!("array{{{k}: {inner}, ...}}"));
    let ty = ty.as_str();
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let indent = |l: &str| l.chars().take_while(|c| *c == ' ' || *c == '\t').collect::<String>();
    let byte = |doc: &Document, l: usize| doc.rope.char_to_byte(doc.line_start(l));
    let (top, _) = doc.member_at(d.line).unwrap_or((0, d.line));
    // 1. @var juste au-dessus de la ligne signalée : la variable peut changer de type au fil
    // de la fonction, la déclaration ne vaut qu'ici.
    let target = d.line;
    let line_t = doc.line_text(target).into_owned();
    let ind = indent(&line_t);
    let at = byte(doc, target);
    let insert = format!("{ind}/** @var {ty} {var} */\n");
    let caret = ind.len() + "/** @var ".len();
    out.push(Intention { title: leak(tr!("Déclarer le type de {} (@var)", var)), edits: vec![(at..at, insert)], caret: Some((0, caret)) });
    // 2. Garde de type : `if (…fonction($var…))` plus haut dans la fonction.
    let call = regex::Regex::new(&format!(r"\bif\s*\(\s*!?\s*(?:\$this->|self::|static::)?([A-Za-z_]\w*)\s*\(([^()]*?){}\s*[,)]", regex::escape(&var))).expect("motif");
    let guard = (top..=d.line).rev().find_map(|l| {
        let t = doc.line_text(l).into_owned();
        call.captures(&t).map(|c| (c[1].to_string(), c[2].matches(',').count()))
    });
    if let Some((func, k)) = guard {
        let decl = regex::Regex::new(&format!(r"\bfunction\s+{}\s*\(", regex::escape(&func))).expect("motif");
        if let Some(fl) = (0..doc.len_lines()).find(|&l| decl.is_match(&doc.line_text(l))) {
            let sig = doc.line_text(fl).into_owned();
            let params = sig.split_once('(').map(|(_, r)| r.split(')').next().unwrap_or("").to_string()).unwrap_or_default();
            let param = params.split(',').nth(k).and_then(|p| p.split_whitespace().find(|w| w.starts_with('$')).map(|w| w.trim_end_matches(|c: char| !(c.is_alphanumeric() || c == '_')).to_string()));
            if let Some(param) = param {
                // Un nom comme is_array_of_int dit le type des éléments.
                let lower = func.to_ascii_lowercase();
                let gty = if lower.contains("array_of_int") || lower.contains("int_array") || lower.contains("ints") {
                    "list<int>"
                } else if lower.contains("array_of_string") || lower.contains("string_array") || lower.contains("strings") {
                    "list<string>"
                } else if keys.is_empty() {
                    ty
                } else {
                    "array"
                };
                let ind = indent(&sig);
                // Au-dessus des attributs éventuels, dans la doc /** existante sinon.
                let mut above = fl;
                while above > 0 && doc.line_text(above - 1).trim_start().starts_with("#[") {
                    above -= 1;
                }
                let tag = format!("@psalm-assert-if-true {gty} {param}");
                let prev = if above > 0 { doc.line_text(above - 1).trim().to_string() } else { String::new() };
                let edit = if prev.starts_with("/**") && prev.ends_with("*/") {
                    // Doc d'une ligne : elle devient une doc de plusieurs lignes.
                    let inner = prev.trim_start_matches("/**").trim_end_matches("*/").trim().to_string();
                    let a = byte(doc, above - 1);
                    let b = byte(doc, above);
                    let mut s = format!("{ind}/**\n");
                    if !inner.is_empty() {
                        s += &format!("{ind} * {inner}\n");
                    }
                    s += &format!("{ind} * {tag}\n{ind} */\n");
                    (a..b, s)
                } else if prev.ends_with("*/") {
                    let at = byte(doc, above - 1);
                    (at..at, format!("{ind} * {tag}\n"))
                } else {
                    let at = byte(doc, above);
                    (at..at, format!("{ind}/** {tag} */\n"))
                };
                out.push(Intention { title: leak(tr!("Faire de {}() une garde de type ({} {})", func, gty, param)), edits: vec![edit], caret: None });
            }
        }
    }
    out
}

#[cfg(test)]
mod type_tests {
    use super::*;

    #[test]
    fn alt_enter_declares_types() {
        let src = "<?php\nclass A {\n    private function is_array_of_int(mixed $a): bool {\n        return true;\n    }\n    public function f(): bool {\n        $data = $x[$k] ?? false;\n        if ($this->is_array_of_int($data)) {\n            foreach ($data as $id) echo $id;\n        }\n    }\n}\n";
        let line = 8;
        let col = src.lines().nth(line).unwrap().find("$data").unwrap();
        let d = Diagnostic { line, col, end_line: line, end_col: col + 5, severity: Severity::Error, message: "x [invalid-iterator]".into(), source: "Mago", related: Vec::new() };
        let mut doc = Document::new(src, Language::Php);
        let items = type_intentions(&mut doc, &d);
        assert_eq!(items.len(), 2);
        let mut a = Document::new(src, Language::Php);
        a.apply_intention(&items[0]);
        assert!(a.rope.to_string().contains("            /** @var array $data */\n            foreach ($data as $id)"), "{}", a.rope);
        let mut b = Document::new(src, Language::Php);
        b.apply_intention(&items[1]);
        assert!(b.rope.to_string().contains("    /** @psalm-assert-if-true list<int> $a */\n    private function is_array_of_int"));
    }

    #[test]
    fn array_key_gets_a_shape() {
        let src = "<?php\nfunction f($x) {\n    $data = $x;\n    foreach ($data['queries'] as $sql) echo $sql;\n}\n";
        let line = 3;
        let col = src.lines().nth(line).unwrap().find("$data").unwrap();
        let d = Diagnostic { line, col, end_line: line, end_col: col + 16, severity: Severity::Warning, message: "x [invalid-iterator]".into(), source: "Mago", related: Vec::new() };
        let mut doc = Document::new(src, Language::Php);
        let items = type_intentions(&mut doc, &d);
        let mut a = Document::new(src, Language::Php);
        a.apply_intention(&items[0]);
        assert!(a.rope.to_string().contains("    /** @var array{queries: array, ...} $data */\n    foreach ($data['queries']"), "{}", a.rope);
    }
}

#[cfg(test)]
mod suppress_tests {
    use super::*;

    #[test]
    fn alt_enter_writes_intellij_comments() {
        let src = "<?php\nclass A {\n    /**\n     * Doc.\n     */\n    public function f() {\n        $t = db::row($sql);\n        echo $t['x'];\n    }\n}\n";
        let run = |pick: usize| {
            let mut doc = Document::new(src, Language::Php);
            let items = suppress_intentions(&mut doc, "possibly-null-array-access", 7);
            doc.apply_intention(&items[pick]);
            doc.rope.to_string()
        };
        assert!(run(0).contains("        $t = db::row($sql);\n        /** @noinspection possibly-null-array-access */\n        echo $t['x'];"));
        assert!(run(1).contains("    /**\n     * @noinspection possibly-null-array-access\n     * Doc."));
        assert!(run(2).starts_with("<?php\n/** @noinspection possibly-null-array-access */\nclass A {"));
        // Et le diagnostic disparaît bien dans chacun des trois cas.
        for pick in 0..3 {
            let text = run(pick);
            let line = text.lines().position(|l| l.contains("echo $t")).unwrap();
            let d = Diagnostic { line, col: 8, end_line: line, end_col: 10, severity: Severity::Warning, message: "x [possibly-null-array-access]".into(), source: "Mago", related: Vec::new() };
            assert!(crate::suppress::filter(Some(&text), Language::Php, vec![d], &[]).is_empty(), "choix {pick}");
        }
    }
}

/// Un petit fichier PHP coloré avec la palette en cours, sous la barre de settings.json.
fn palette_sample(ctx: &egui::Context, right_top: egui::Pos2, preview: bool) {
    const SAMPLE: &str = "<?php\n\nnamespace App\\Stock;\n\n/** Les produits en stock, par entrepôt. */\nfinal class Inventory extends Model\n{\n    private const LIMIT = 50;\n\n    public function where(int $min = 0): string\n    {\n        $where = $this->filters_where();\n        if ($min > 0) $where[] = \"qty > {$min}\";\n        return $where ? 'WHERE ' . implode(' AND ', $where) : '';\n    }\n\n    public static function load(): ?array\n    {\n        // Requête préparée, 50 lignes au plus.\n        return db::row(\"SELECT id, name FROM vc_stocks LIMIT \" . self::LIMIT);\n    }\n}\n";
    let doc = tenet_core::Document::new(SAMPLE, tenet_core::Language::Php);
    let n = doc.rope.len_lines();
    let spans = doc.highlight_lines(0..n);
    let font = FontId::monospace(13.0);
    let mut job = egui::text::LayoutJob::default();
    for (i, line) in SAMPLE.lines().enumerate() {
        let line_spans = spans.get(i).map_or(&[][..], |v| v.as_slice());
        let chars: Vec<char> = line.chars().collect();
        let mut col = 0;
        while col < chars.len() {
            let hl = line_spans.iter().find(|s| s.0 <= col && col < s.1).map(|s| s.2);
            let mut end = col + 1;
            while end < chars.len() && line_spans.iter().find(|s| s.0 <= end && end < s.1).map(|s| s.2) == hl {
                end += 1;
            }
            let (color, italic) = hl.map_or((theme::code_text(), false), theme::syntax);
            let piece: String = chars[col..end].iter().collect();
            job.append(&piece, 0.0, egui::TextFormat { font_id: font.clone(), color, italics: italic, ..Default::default() });
            col = end;
        }
        job.append("\n", 0.0, egui::TextFormat { font_id: font.clone(), ..Default::default() });
    }
    let galley = ctx.fonts_mut(|f| f.layout_job(job));
    let size = galley.size() + vec2(36.0, 52.0);
    egui::Area::new(egui::Id::unique("palette-sample"))
        .order(egui::Order::Foreground)
        .fixed_pos(right_top - vec2(size.x, 0.0))
        .interactable(false)
        .show(ctx, |ui| {
            let (r, _) = ui.allocate_exact_size(size, Sense::hover());
            let pt = ui.painter();
            pt.rect(r, 10.0, theme::EDITOR_BG, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
            let title = if preview { tr!("Aperçu : {}", theme::palette().name) } else { tr!("Palette : {}", theme::palette().name) };
            pt.text(r.min + vec2(18.0, 14.0), egui::Align2::LEFT_TOP, title, widgets::semibold(12.0), theme::MUTED);
            pt.galley(r.min + vec2(18.0, 38.0), galley, theme::code_text());
        });
}

/// Ce que la bulle du pied de fenêtre a de nouveau.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Unread {
    None,
    Message,
    Error,
}

/// Les looks des onglets (réglage `tab_style`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabStyle {
    Pill,
    Neon,
    Chrome,
    Segmented,
    Minimal,
    Prism,
    GlassSmoke,
    GlassIce,
    GlassObsidian,
    Inset,
    Ember,
}

impl TabStyle {
    fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "neon" => Self::Neon,
            "chrome" => Self::Chrome,
            "prism" => Self::Prism,
            "glass" => Self::GlassSmoke,
            "ice" => Self::GlassIce,
            "obsidian" => Self::GlassObsidian,
            "inset" => Self::Inset,
            "ember" => Self::Ember,
            "segmented" => Self::Segmented,
            "minimal" => Self::Minimal,
            "pill" => Self::Pill,
            // Défaut (et nom inconnu) : néon.
            _ => Self::Neon,
        }
    }

    /// L'écart entre deux onglets.
    pub(crate) fn gap(self) -> f32 {
        match self {
            Self::Chrome => 0.0,
            Self::GlassSmoke | Self::GlassIce | Self::GlassObsidian | Self::Prism | Self::Inset => 5.0,
            Self::Segmented => 2.0,
            Self::Minimal => 4.0,
            _ => 3.0,
        }
    }

    pub(crate) fn height(self) -> f32 {
        match self {
            Self::Segmented => 30.0,
            Self::Prism | Self::Minimal | Self::Inset | Self::GlassSmoke | Self::GlassIce | Self::GlassObsidian => 32.0,
            _ => 28.0,
        }
    }

    /// La place de l'onglet dans sa barre.
    pub(crate) fn place(self, r: Rect, bar: Rect) -> Rect {
        match self {
            // Du haut de la barre jusqu'à l'éditeur : l'onglet actif s'y fond.
            Self::Chrome => Rect::from_min_max(pos2(r.min.x, bar.top() + 6.0), pos2(r.max.x, bar.bottom())),
            _ => Rect::from_min_size(pos2(r.min.x, bar.center().y.round() - self.height() / 2.0), vec2(r.width(), self.height())),
        }
    }
}

/// Les réglages d'un look vitré.
struct GlassLook {
    /// Corps : couleur en haut et en bas (prémultipliées, donc transparentes).
    top: Color32,
    bottom: Color32,
    /// Arête : blanc en haut, noir en bas (opacités 0 à 255).
    rim: u8,
    rim_dark: u8,
    /// Reflet en biais (0 : aucun).
    sheen: u8,
    /// Bords irisés (cyan à gauche, rose à droite).
    chroma: bool,
    /// Grain du verre dépoli.
    frost: bool,
    /// Lumière au pied de l'actif.
    foot: Option<Color32>,
    /// Arêtes, fil de lumière en haut et ombre portée (faux : verre seulement suggéré).
    edges: bool,
    /// Fil de lumière en haut (en plus de l'arête).
    spec: bool,
    /// Bord bas éclairé (opacité, 0 : aucun).
    base: u8,
}

impl GlassLook {
    fn of(style: TabStyle) -> Self {
        match style {
            // Verre teinté d'accent, sombre, reflet en biais.
            // Verre fumé neutre.
            TabStyle::GlassSmoke => GlassLook { top: Color32::from_black_alpha(70), bottom: Color32::from_black_alpha(120), rim: 24, rim_dark: 0, sheen: 0, chroma: false, frost: false, foot: None, edges: true, spec: false, base: 30 },
            // Glace : teinte cyan froide.
            TabStyle::GlassIce => GlassLook { top: theme::NEON.gamma_multiply(0.16), bottom: theme::NEON.gamma_multiply(0.04), rim: 56, rim_dark: 60, sheen: 0, chroma: false, frost: false, foot: Some(theme::NEON), edges: true, spec: true, base: 0 },
            // Obsidienne : verre noir, lumière d'arête.
            _ => GlassLook { top: Color32::from_black_alpha(150), bottom: Color32::from_black_alpha(200), rim: 70, rim_dark: 100, sheen: 0, chroma: false, frost: false, foot: Some(theme::ACCENT_TEXT), edges: true, spec: true, base: 0 },
        }
    }
}

/// Un onglet en verre : ombre, corps transparent, grain, reflet en biais, arêtes, irisation.
fn paint_glass(pt: &egui::Painter, r: Rect, a: f32, active: bool, g: &GlassLook) {
    let rad = 6.0;
    if active && g.edges {
        pt.add(egui::epaint::Shadow { offset: [0, 3], blur: 12, spread: 0, color: Color32::from_black_alpha(110) }.as_shape(r, rad));
    }
    widgets::rounded_vgradient(pt, r, rad, g.top.gamma_multiply(a), g.bottom.gamma_multiply(a));
    let inner = pt.with_clip_rect(r.shrink(1.0).intersect(pt.clip_rect()));
    if g.frost {
        // Grain régulier mais sans motif visible (suite pseudo-aléatoire fixe).
        let mut seed: u32 = 0x9e37_79b9;
        let n = ((r.width() * r.height()) / 30.0) as usize;
        for _ in 0..n {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let fx = (seed & 0xffff) as f32 / 65535.0;
            let fy = (seed >> 16) as f32 / 65535.0;
            inner.circle_filled(pos2(r.min.x + fx * r.width(), r.min.y + fy * r.height()), 0.5, Color32::from_white_alpha((7.0 * a) as u8));
        }
    }
    if g.sheen > 0 {
        // Deux bandes de lumière en biais, une large et une fine.
        let (top, bottom) = (r.min.y, r.max.y);
        let skew = 12.0;
        for (x0, w, al) in [(r.min.x + r.width() * 0.22, 16.0, 1.0), (r.min.x + r.width() * 0.22 + 22.0, 4.0, 0.7)] {
            let pts = vec![pos2(x0 + skew, top), pos2(x0 + skew + w, top), pos2(x0 + w, bottom), pos2(x0, bottom)];
            inner.add(egui::Shape::convex_polygon(pts, Color32::from_white_alpha((g.sheen as f32 * al * a) as u8), Stroke::NONE));
        }
    }
    let (rim, rim_dark) = (g.rim as f32 * a, g.rim_dark as f32 * a);
    // Bord bas éclairé : l'arête fait tout le tour, claire en haut et en bas.
    let base = g.base as f32 * a;
    if g.edges {
    widgets::gradient_ring(pt, r, rad, 1.0, move |p, b| {
        let t = ((p.y - b.min.y) / b.height()).clamp(0.0, 1.0);
        let mid = Color32::from_white_alpha((rim * 0.25) as u8);
        let low = if base > 0.0 { Color32::from_white_alpha(base as u8) } else { Color32::from_black_alpha(rim_dark as u8) };
        if t < 0.5 { Color32::from_white_alpha(rim as u8).lerp_to_gamma(mid, t * 2.0) } else { mid.lerp_to_gamma(low, (t - 0.5) * 2.0) }
    });
    if g.chroma {
        let pink = Color32::from_rgb(0xf2, 0x7a, 0xb8);
        let ys = (r.min.y + rad)..=(r.max.y - rad);
        pt.vline(r.min.x + 0.5, ys.clone(), Stroke::new(1.0, theme::NEON.gamma_multiply(0.55 * a)));
        pt.vline(r.max.x - 0.5, ys, Stroke::new(1.0, pink.gamma_multiply(0.55 * a)));
    }
    // Reflet spéculaire : un fil de lumière en haut, effacé aux bouts.
    let spec = Rect::from_min_max(pos2(r.min.x + 12.0, r.min.y + 0.5), pos2(r.max.x - 12.0, r.min.y + 1.0));
    let sa = (g.rim as f32 * 1.3 * a).min(255.0) as u8;
    if g.spec {
        widgets::gradient_bar(pt, spec, &[Color32::TRANSPARENT, Color32::from_white_alpha(sa), Color32::from_white_alpha(sa), Color32::TRANSPARENT]);
    }
    }
    if active && let Some(c) = g.foot {
        // D'un bord à l'autre du bouton, fondue seulement dans les coins arrondis.
        let foot = Rect::from_min_max(pos2(r.min.x + 3.0, r.max.y - 1.5), pos2(r.max.x - 3.0, r.max.y - 0.5));
        let fc = c.gamma_multiply(0.85);
        widgets::gradient_bar(pt, foot, &[Color32::TRANSPARENT, fc, fc, fc, fc, fc, fc, Color32::TRANSPARENT]);
        widgets::glow_up(pt, Rect::from_min_max(pos2(r.min.x + 2.0, r.max.y - 8.0), pos2(r.max.x - 2.0, r.max.y - 1.5)), c.gamma_multiply(0.12));
    }
}

/// Le fond d'un onglet selon le look : `h` le survol (0 à 1), `prev_active` l'onglet d'avant.
pub(crate) fn paint_tab(pt: &egui::Painter, style: TabStyle, r: Rect, bar: Rect, active: bool, h: f32, prev_active: bool) {
    const PINK: Color32 = Color32::from_rgb(0xf2, 0x7a, 0xb8);
    match style {
        TabStyle::Pill => {
            if active {
                pt.rect(r, 7.0, theme::RAISE_2, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
            } else if h > 0.0 {
                pt.rect_filled(r, 7.0, theme::RAISE.gamma_multiply(h));
            }
        }
        TabStyle::Neon => {
            // Lueur néon bleue qui monte du bas, trait néon effacé aux bouts (comme ember).
            // Rien au survol : seulement sous l'actif.
            let a = if active { 1.0 } else { 0.0 };
            if a > 0.0 {
                // Centrée sur l'onglet, symétrique, discrète.
                let (cx, half) = (r.center().x, r.width() * 0.32);
                widgets::glow_ellipse(pt, pos2(cx, bar.bottom()), half, 13.0, theme::NEON.gamma_multiply(0.11 * a));
                let line = Rect::from_min_max(pos2(cx - r.width() * 0.42, bar.bottom() - 1.5), pos2(cx + r.width() * 0.42, bar.bottom()));
                widgets::gradient_bar(pt, line, &[Color32::TRANSPARENT, theme::mix(theme::NEON, theme::ACCENT_TEXT, 0.5).gamma_multiply(a), theme::NEON.gamma_multiply(a), theme::mix(theme::NEON, theme::ACCENT_TEXT, 0.5).gamma_multiply(a), Color32::TRANSPARENT]);
            }
        }
        TabStyle::Chrome => {
            let top = egui::CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 };
            if active {
                // Contour en haut et sur les côtés (le bas, sous la barre, est coupé : l'onglet se
                // fond dans l'éditeur), liseré d'accent en haut.
                let open = r.with_max_y(r.max.y + 3.0);
                pt.rect(open, top, theme::EDITOR_BG, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
                widgets::gradient_bar(pt, Rect::from_min_max(pos2(r.min.x + 8.0, r.min.y), pos2(r.max.x - 8.0, r.min.y + 2.0)), &[theme::NEON, theme::ACCENT_TEXT, PINK]);
            } else {
                if h > 0.0 {
                    pt.rect_filled(r.shrink2(vec2(2.0, 0.0)).with_max_y(r.max.y - 4.0), 7.0, theme::RAISE.gamma_multiply(h));
                }
                if !prev_active && h == 0.0 {
                    let x = r.min.x.round() + 0.5;
                    pt.vline(x, (r.center().y - 7.0)..=(r.center().y + 7.0), Stroke::new(1.0, theme::BORDER_STRONG));
                }
            }
        }
        TabStyle::Segmented => {
            if active {
                let shadow = egui::epaint::Shadow { offset: [0, 1], blur: 6, spread: 0, color: Color32::from_black_alpha(110) };
                pt.add(shadow.as_shape(r, 7.0));
                pt.rect(r, 7.0, theme::RAISE_2, Stroke::new(1.0, Color32::from_white_alpha(14)), egui::StrokeKind::Inside);
            } else if h > 0.0 {
                pt.rect_filled(r, 7.0, theme::RAISE.gamma_multiply(0.7 * h));
            }
        }
        TabStyle::GlassSmoke | TabStyle::GlassIce | TabStyle::GlassObsidian => {
            let a = if active { 1.0 } else { 0.5 * h };
            if a > 0.0 {
                paint_glass(pt, r, a, active, &GlassLook::of(style));
            }
        }
        TabStyle::Minimal => {
            // Le trait sous le nom est dessiné avec le texte ; ici, un léger fond au survol.
            if !active && h > 0.0 {
                pt.rect_filled(r, 6.0, theme::RAISE.gamma_multiply(0.35 * h));
            }
        }
        TabStyle::Prism => {
            // Un contour en dégradé cyan, violet, rose, sur un voile à peine teinté.
            let a = if active { 1.0 } else { 0.45 * h };
            if a > 0.0 {
                let rad = 8.0;
                if active {
                    pt.rect_filled(r.expand(2.0), rad + 2.0, theme::ACCENT.gamma_multiply(0.06));
                }
                pt.rect_filled(r, rad, theme::mix(theme::FIELD, theme::ACCENT, 0.10 * a));
                widgets::gradient_ring(pt, r, rad, if active { 1.4 } else { 1.0 }, move |p, b| {
                    let t = ((p.x - b.min.x) / b.width()).clamp(0.0, 1.0);
                    let c = if t < 0.5 { theme::NEON.lerp_to_gamma(theme::ACCENT_TEXT, t * 2.0) } else { theme::ACCENT_TEXT.lerp_to_gamma(PINK, (t - 0.5) * 2.0) };
                    c.gamma_multiply(a)
                });
            }
        }
        TabStyle::Inset => {
            // Un creux : fond plus sombre en haut, ombre intérieure qui suit les coins, grain fin,
            // reflet doux qui remonte du fond, et un liseré de lumière sous le bord, arrondi.
            if active {
                let rad = 7.0;
                widgets::rounded_vgradient(pt, r, rad, theme::mix(theme::BG, Color32::BLACK, 0.5), theme::mix(theme::BG, Color32::BLACK, 0.22));
                let inner = pt.with_clip_rect(r.shrink(1.5).intersect(pt.clip_rect()));
                let mut seed: u32 = 0x2545_f491;
                for _ in 0..((r.width() * r.height()) / 26.0) as usize {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    let (fx, fy) = ((seed & 0xffff) as f32 / 65535.0, (seed >> 16) as f32 / 65535.0);
                    let c = if seed & 1 == 0 { Color32::from_white_alpha(5) } else { Color32::from_black_alpha(40) };
                    inner.circle_filled(pos2(r.min.x + fx * r.width(), r.min.y + fy * r.height()), 0.5, c);
                }
                widgets::glow_up(&inner, Rect::from_min_max(pos2(r.min.x + 6.0, r.center().y), pos2(r.max.x - 6.0, r.max.y)), Color32::from_white_alpha(7));
                // Ombre intérieure : sombre en haut, nulle en bas.
                widgets::gradient_ring(pt, r, rad, 1.5, |p, b| {
                    let t = ((p.y - b.min.y) / b.height()).clamp(0.0, 1.0);
                    Color32::from_black_alpha((150.0 * (1.0 - t)) as u8)
                });
                // Liseré extérieur : lumière en bas seulement, qui suit l'arrondi.
                widgets::gradient_ring(pt, r.expand(1.0), rad + 1.0, 1.0, |p, b| {
                    let t = ((p.y - b.min.y) / b.height()).clamp(0.0, 1.0);
                    Color32::from_white_alpha((22.0 * ((t - 0.5) * 2.0).max(0.0)) as u8)
                });
            } else if h > 0.0 {
                pt.rect_filled(r, 7.0, Color32::from_black_alpha((50.0 * h) as u8));
            }
        }
        TabStyle::Ember => {
            // Une braise : lueur chaude qui monte du bas, trait orange effacé aux bouts.
            // Rien au survol : seulement sous l'actif.
            let a = if active { 1.0 } else { 0.0 };
            if a > 0.0 {
                // Centrée sur l'onglet, symétrique, discrète.
                let (cx, half) = (r.center().x, r.width() * 0.32);
                widgets::glow_ellipse(pt, pos2(cx, bar.bottom()), half, 13.0, theme::ORANGE.gamma_multiply(0.11 * a));
                let line = Rect::from_min_max(pos2(cx - r.width() * 0.42, bar.bottom() - 1.5), pos2(cx + r.width() * 0.42, bar.bottom()));
                widgets::gradient_bar(pt, line, &[Color32::TRANSPARENT, theme::mix(theme::ORANGE, Color32::from_rgb(0xff, 0x5a, 0x4a), 0.5).gamma_multiply(a), theme::ORANGE.gamma_multiply(a), theme::mix(theme::ORANGE, Color32::from_rgb(0xff, 0x5a, 0x4a), 0.5).gamma_multiply(a), Color32::TRANSPARENT]);
            }
        }
    }
}

/// Le style « minimal » : au pied de la barre, sous le milieu du nom, un trait court qui s'estompe
/// aux bouts ; au survol (`hover`, 0 à 1), le même, plus court et pâle.
pub(crate) fn paint_minimal_line(pt: &egui::Painter, cx: f32, bar: Rect, hover: Option<f32>) {
    let (half, a) = hover.map_or((24.0, 1.0), |h| (12.0, 0.35 * h));
    let y = bar.bottom() - 2.0;
    let c = theme::ACCENT_TEXT.gamma_multiply(a);
    widgets::gradient_bar(pt, Rect::from_min_max(pos2(cx - half, y), pos2(cx + half, y + 2.0)), &[Color32::TRANSPARENT, c, c, Color32::TRANSPARENT]);
}

/// Ce que certains styles posent derrière tous les onglets : le rail du contrôle segmenté, ou la
/// ligne de base de « chrome », ouverte seulement sous l'onglet actif.
pub(crate) fn tabs_ground(style: TabStyle, span: Option<Rect>, active: Option<Rect>, bar: Rect, clip: Rect) -> Option<egui::Shape> {
    match style {
        TabStyle::Chrome => {
            let y = bar.bottom() - 0.5;
            let line = Stroke::new(1.0, theme::BORDER_STRONG);
            let (left, right) = (clip.left(), clip.right().max(span.map_or(0.0, |s| s.right())));
            Some(match active {
                Some(a) => egui::Shape::Vec(vec![egui::Shape::hline(left..=(a.left() + 0.5), y, line), egui::Shape::hline((a.right() - 0.5)..=right, y, line)]),
                None => egui::Shape::hline(left..=right, y, line),
            })
        }
        TabStyle::Segmented => span.map(|s| egui::epaint::RectShape::new(s.expand2(vec2(3.0, 3.0)), 10.0, theme::BG, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside).into()),
        _ => None,
    }
}

/// Libère un onglet fermé sur un fil à part : la dernière référence à un gros document (arbre
/// syntaxique, historique, caches de l'affichage) ne coûte rien au fil de l'interface. Les
/// éditeurs et les vues de git (les deux versions d'un gros fichier comparé, un long journal) ;
/// les autres onglets sont petits, ou libèrent déjà leurs données en fond (tableaux).
fn drop_later(tab: Tab) {
    match tab {
        Tab::Editor(e) => crate::sheet::app::drop_later(e),
        Tab::Diff(d) => crate::sheet::app::drop_later(d),
        Tab::Log(l) => crate::sheet::app::drop_later(l),
        Tab::Merge(m) => crate::sheet::app::drop_later(m),
        other => drop(other),
    }
}

/// L'icône d'un onglet (barre et menu des onglets).
fn tab_icon(tab: &Tab, title: &str) -> Icon {
    match tab {
        Tab::Editor(_) | Tab::Sheet(_) => icons::file_icon(title),
        Tab::Search(_) => Icon::IjFind,
        Tab::Diff(_) => Icon::IjVcsDiff,
        Tab::Log(_) => Icon::IjCommit,
        Tab::Merge(_) => Icon::IjVcsMerge,
        Tab::Folder(_) => Icon::IjFolder,
        Tab::Media(m) => match m.kind {
            crate::mediaview::Kind::Image => Icon::IjImage,
            crate::mediaview::Kind::Zip => Icon::IjArchive,
            crate::mediaview::Kind::Binary => Icon::IjUnknown,
        },
        Tab::Hex(_) => Icon::IjUnknown,
        Tab::Docker(_) => Icon::IjDocker,
        Tab::Multi(_) => Icon::Layers,
    }
}

#[cfg(test)]
mod nav_tests {
    use super::*;

    #[test]
    fn longest_line_in_bytes() {
        assert_eq!(longest_line(&tenet_core::Rope::from_str("ab\nabcd\n\nx")), 4);
        assert_eq!(longest_line(&tenet_core::Rope::from_str("abc")), 3);
        let big = format!("{}\n{}", "a".repeat(100_000), "b\n".repeat(50_000));
        assert_eq!(longest_line(&tenet_core::Rope::from_str(&big)), 100_000);
    }

    /// Calculées sur le fil de `git status` : un fichier modifié colore ses dossiers jusqu'au
    /// projet ; un non suivi, lui seul ; un supprimé, rien.
    #[test]
    fn git_marks_color_files_and_parent_dirs() {
        let root = Path::new("/p");
        let files = [(" M".to_string(), PathBuf::from("a/b/c.php")), ("??".to_string(), PathBuf::from("d/e.php")), (" D".to_string(), PathBuf::from("f/g.php")), ("UU".to_string(), PathBuf::from("h.php"))];
        let marks = git_marks_of(root, &files, root);
        assert_eq!(marks.get(Path::new("/p/a/b/c.php")), Some(&theme::GIT_MODIFIED));
        assert_eq!(marks.get(Path::new("/p/a/b")), Some(&theme::GIT_MODIFIED));
        assert_eq!(marks.get(Path::new("/p/a")), Some(&theme::GIT_MODIFIED));
        assert_eq!(marks.get(Path::new("/p/d/e.php")), Some(&theme::GIT_UNTRACKED));
        assert!(!marks.contains_key(Path::new("/p/d")));
        assert!(!marks.contains_key(Path::new("/p/f/g.php")));
        assert_eq!(marks.get(Path::new("/p/h.php")), Some(&theme::DANGER));
        assert!(!marks.contains_key(root));
    }

    #[test]
    fn change_groups_split_conflicts_tracked_untracked() {
        let files = [(" M".to_string(), PathBuf::from("a.php")), ("??".to_string(), PathBuf::from("b.php")), ("UU".to_string(), PathBuf::from("c.php")), ("A ".to_string(), PathBuf::from("d/e.php"))];
        let [conflicts, tracked, untracked] = change_groups(&files);
        let names = |g: &(Vec<(String, PathBuf)>, ChangeTree)| g.0.iter().map(|f| f.1.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(&conflicts), ["c.php"]);
        assert_eq!(names(&tracked), ["a.php", "d/e.php"]);
        assert_eq!(names(&untracked), ["b.php"]);
    }

    /// L'explorateur ne lit qu'un nombre borné de dossiers par image.
    #[test]
    fn tree_reads_are_bounded_per_frame() {
        let dir = std::env::temp_dir().join(format!("tenet-tree-{}", std::process::id()));
        for i in 0..3 {
            std::fs::create_dir_all(dir.join(format!("d{i}"))).unwrap();
        }
        let mut tree = Tree { reads_left: 1, ..Default::default() };
        assert!(tree.children_soon(&egui::Context::default(), &dir).is_some_and(|c| c.len() == 3));
        assert!(tree.children_soon(&egui::Context::default(), &dir.join("d0")).is_none());
        assert!(tree.children_soon(&egui::Context::default(), &dir).is_some(), "déjà lu : sans budget");
        let mut flat = Vec::new();
        tree.flat(&dir, &[], &mut flat);
        assert_eq!(flat.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// La ligne `line` du fichier sur le disque, retrouvée dans le document ouvert (qui peut avoir des
/// lignes en plus ou en moins) : la même ligne de texte, la plus proche ; sinon la déclaration de
/// `name` la plus proche dans le plan ; sinon `line`, bornée.
fn relocate_line(doc: &mut Document, disk: Option<&str>, line: usize, name: &str) -> usize {
    let last = doc.len_lines().saturating_sub(1);
    if let Some(want) = disk.and_then(|t| t.lines().nth(line)).map(str::trim).filter(|w| !w.is_empty()) {
        if line <= last && doc.line_text(line).trim() == want {
            return line;
        }
        let found = (0..=last).filter(|&l| doc.line_text(l).trim() == want).min_by_key(|&l| l.abs_diff(line));
        if let Some(l) = found {
            return l;
        }
    }
    doc.outline_sync().iter().filter(|i| i.name == name).map(|i| i.line).min_by_key(|l| l.abs_diff(line)).unwrap_or(line.min(last))
}

#[cfg(test)]
mod relocate_tests {
    use super::relocate_line;
    use tenet_core::Document;

    /// Cinq lignes tapées plus haut, pas encore enregistrées : la ligne de l'index (le disque) est
    /// recalée sur l'onglet ; une méthode homonyme plus loin n'attire pas le saut.
    #[test]
    fn index_line_follows_unsaved_lines() {
        let disk = "<?php\nclass A {\n    function f() { return $this->g(); }\n    public function g() {}\n}\nclass B { public function g() {} }\n";
        let live = disk.replacen("class A {\n", "class A {\n// 1\n// 2\n// 3\n// 4\n// 5\n", 1);
        let mut doc = Document::new(&live, tenet_core::Language::Php);
        assert_eq!(relocate_line(&mut doc, Some(disk), 3, "g"), 8);
        // Ligne enlevée au-dessus.
        let shorter = disk.replacen("<?php\n", "", 1);
        let mut doc = Document::new(&shorter, tenet_core::Language::Php);
        assert_eq!(relocate_line(&mut doc, Some(disk), 3, "g"), 2);
        // Sans le disque : le plan, au plus proche.
        let mut doc = Document::new(&live, tenet_core::Language::Php);
        assert_eq!(relocate_line(&mut doc, None, 3, "g"), 8);
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::bench::Harness;
    use super::*;

    /// Une erreur écrite dans le journal du projet arrive sur sa ligne (marque « exécution »),
    /// compte ses répétitions, puis s'en va quand la ligne est réécrite.
    #[test]
    fn runtime_errors_reach_their_line() {
        let dir = std::env::temp_dir().join(format!("tenet-runtime-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = crate::platform::canonical(&dir);
        let a = dir.join("a.php");
        std::fs::write(&a, "<?php\n$x = 1;\necho $y;\n").unwrap();
        let log = dir.join("php_errors.log");
        let line = format!("[16-Dec-2026 14:02:11 Europe/Paris] PHP Warning:  Undefined variable $y in {} on line 3\n", a.display());
        std::fs::write(&log, &line).unwrap();
        let mut h = Harness::new(&dir, Some(&a));
        h.open(&a);
        let runtime = |h: &mut Harness| h.app.active_diagnostics().iter().cloned().filter(|d| d.source == crate::runtime::SOURCE).collect::<Vec<_>>();
        let mut found = Vec::new();
        for _ in 0..40 {
            h.settle(Duration::from_millis(200));
            found = runtime(&mut h);
            if !found.is_empty() {
                break;
            }
        }
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].line, found[0].severity), (2, Severity::Warning));
        assert!(found[0].message.contains("Undefined variable $y") && found[0].message.contains("14:02"), "{}", found[0].message);
        // Le journal grandit : la même erreur compte deux fois.
        std::io::Write::write_all(&mut std::fs::OpenOptions::new().append(true).open(&log).unwrap(), line.as_bytes()).unwrap();
        for _ in 0..20 {
            h.settle(Duration::from_millis(200));
            if runtime(&mut h).first().is_some_and(|d| d.message.contains("2 fois")) {
                break;
            }
        }
        assert!(runtime(&mut h)[0].message.contains("2 fois"), "{:?}", runtime(&mut h));
        // La ligne corrigée : l'erreur s'en va.
        {
            let t = h.app.editor().unwrap();
            let (s, e) = (t.doc.line_start(2), t.doc.line_start(2) + t.doc.line_len(2));
            t.doc.apply(vec![(s..e, "echo $x;".to_string())], Kind::Other);
        }
        h.settle(Duration::from_millis(400));
        assert!(runtime(&mut h).is_empty(), "{:?}", runtime(&mut h));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
