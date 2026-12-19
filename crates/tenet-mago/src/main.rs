//! Analyse PHP de Mago gardée en mémoire pour un projet.
//!
//! Lancement : `tenet-mago <racine> [--ignore code,…] [--exclude dossier]… [--php 8.4]
//! [--vendor dossier] [--vendor-reach 1]`. Les fichiers ignorés par git sont exclus d'office.
//! Le projet est chargé une fois, puis chaque fichier modifié n'est réanalysé qu'avec ce qui en
//! dépend. Le dossier vendor (`--vendor`, relatif, « vendor » par défaut) ne sert qu'à connaître
//! classes et signatures : il n'est jamais analysé. Avec `--vendor-reach 1`, seuls ses fichiers
//! que le projet atteint sont chargés (voir `reach`), et ceux qu'un fichier modifié se met à
//! nommer le sont au fil de l'eau.
//! Un texte d'éditeur qui ne se lit plus (frappe en cours) n'est pas analysé : ses constats sont ceux
//! de la dernière version lisible, déplacés autour de la zone modifiée, avec ses erreurs de syntaxe,
//! jusqu'à ce qu'il se relise.
//!
//! Entrée, une ligne JSON par message :
//! - `{"path": "/abs/x.php", "text": "…"}` : contenu d'un éditeur, même non enregistré ;
//! - `{"path": "/abs/x.php"}` : relire le fichier sur le disque ;
//! - `{"delete": "/abs/x.php"}` (ou un dossier : tous ses fichiers).
//!
//! Sortie, une ligne JSON par message :
//! - `{"ready": fichiers, "ms": durée}` après la première analyse, avant ses constats ;
//! - `{"path": "/abs/x.php", "issues": [{level, code, message, notes, help, line, col, end_line, end_col}]}`
//!   (lignes depuis 0, colonnes en caractères), pour chaque
//!   fichier dont les constats ont changé (tous ceux qui en ont, au départ) ;
//! - `{"done": ms}` après chaque réanalyse ;
//! - `{"error": "…"}`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Instant;

use mago_database::file::{File, FileId, FileType};

mod reach;
use mago_analyzer::plugin::{HookResult, IssueFilterDecision, IssueFilterHook, Provider, ProviderMeta};
use mago_codex::metadata::CodebaseMetadata;
use mago_codex::symbol::SymbolKind;
use mago_database::DatabaseReader;
use mago_orchestrator::config::OrchestratorConfiguration;
use mago_orchestrator::service::incremental_analysis::IncrementalAnalysisService;
use mago_orchestrator::Orchestrator;
use mago_php_version::PHPVersion;
use mago_prelude::Prelude;
use mago_reporting::{Issue, IssueCollection, Level};
use mago_span::Span;
use rayon::prelude::*;
use serde_json::{json, Value};

/// jemalloc sous Linux : sur Laravel (3 222 fichiers), la première analyse et les réanalyses prennent
/// 5 à 10 % de processeur de moins qu'avec le malloc de glibc, et la mémoire libérée par les fils
/// d'analyse est rendue au fil de l'eau (glibc la gardait : ~150 Mo de plus au repos).
#[cfg(target_os = "linux")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

/// Rend au système ce que les analyses ont libéré (arbres syntaxiques, résultats intermédiaires) :
/// sans cela, jemalloc ne le rend qu'au fil des allocations suivantes, donc jamais si aucun fichier
/// ne change. Une fois après la première analyse, puis après un long calme qui suit des
/// réanalyses (`IDLE_RELEASE`) ; pas après chacune : la suivante devrait de nouveau obtenir ces
/// pages du système (défauts de page, temps de réponse).
fn release_memory() {
    #[cfg(target_os = "linux")]
    {
        let ctl = |name: &std::ffi::CStr| {
            // SAFETY: commandes de jemalloc sans argument ni résultat (pointeurs nuls, longueur 0).
            unsafe { tikv_jemalloc_sys::mallctl(name.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), 0) };
        };
        // Les petits blocs gardés en réserve par chaque fil d'analyse retournent à leur zone…
        rayon::broadcast(|_| ctl(c"thread.tcache.flush"));
        ctl(c"thread.tcache.flush");
        // … puis les pages libres de toutes les zones (4096 : MALLCTL_ARENAS_ALL) sont rendues.
        ctl(c"arena.4096.purge");
    }
}

/// Constats que tenet n'affiche pas (codes passés par `--ignore`, notes et aides) : Mago les écarte
/// dès l'analyse de chaque fichier, au lieu de les garder en mémoire jusqu'à la prochaine. Sur
/// Laravel, 75 000 des 104 000 constats (surtout `mixed-*`), ~30 Mo. Le rapport trie de même ce qui
/// lui parvient : les constats de structure (héritage, déclarations) ne passent pas par ce filtre.
/// (Un filtre fait compter Mago comme « avec greffon » : il garde les types des expressions de
/// chaque fichier le temps de son analyse et ne raccourcit plus les boucles par convergence ;
/// mesuré sans effet sur les constats ni sur le temps.)
struct Hidden(Arc<HashSet<String>>);

/// Les inutilisés gardés : paramètre, méthode ou propriété privée jamais utilisés, propriété
/// écrite mais jamais lue. Ce qu'un serveur de langage (intelephense) signalait en plus.
const UNUSED: &[&str] = &["unused-parameter", "unused-method", "unused-property", "write-only-property"];

impl Hidden {
    fn hides(&self, i: &Issue) -> bool {
        // Les inutilisés sont des « aides » de Mago : gardés (Tenet les montre en faible).
        let unused = i.code.as_deref().is_some_and(|c| UNUSED.contains(&c));
        (matches!(i.level, Level::Note | Level::Help) && !unused) || i.code.as_deref().is_some_and(|c| self.0.contains(c))
    }
}

impl Provider for Hidden {
    fn meta() -> &'static ProviderMeta {
        static META: ProviderMeta = ProviderMeta::new("tenet-hidden", "Tenet", "Constats masqués par Tenet");
        &META
    }
}

impl IssueFilterHook for Hidden {
    fn filter_issue(&self, _: &File, issue: &Issue) -> HookResult<IssueFilterDecision> {
        Ok(if self.hides(issue) { IssueFilterDecision::Remove } else { IssueFilterDecision::Keep })
    }
}

/// Fichiers du projet changés sur le disque hors de tenet (git, autre éditeur), signalés par le
/// système (inotify sur les dossiers des fichiers suivis : écritures, créations, suppressions,
/// renommages, dates ; pas les simples lectures) : sans cela, les dates de tous les fichiers étaient
/// relevées toutes les 2 s (Laravel : 3 221 appels à `stat`, ~4 ms de processeur par seconde au
/// repos). Ailleurs que sous Linux, ou si la surveillance échoue, le relevé reste.
#[cfg(target_os = "linux")]
struct DiskWatch {
    watches: inotify::Watches,
    /// Dossiers surveillés, par descripteur (pour le fil qui lit les événements).
    dirs: Arc<std::sync::Mutex<HashMap<inotify::WatchDescriptor, PathBuf>>>,
    known: HashSet<PathBuf>,
    /// Chemins signalés depuis le dernier relevé ; vrai : tout relire (événements perdus, dossier
    /// supprimé ou déplacé).
    seen: Arc<std::sync::Mutex<(HashSet<PathBuf>, bool)>>,
}

#[cfg(target_os = "linux")]
impl DiskWatch {
    const MASK: inotify::WatchMask = inotify::WatchMask::CLOSE_WRITE
        .union(inotify::WatchMask::ATTRIB)
        .union(inotify::WatchMask::CREATE)
        .union(inotify::WatchMask::DELETE)
        .union(inotify::WatchMask::MOVED_FROM)
        .union(inotify::WatchMask::MOVED_TO)
        .union(inotify::WatchMask::DELETE_SELF)
        .union(inotify::WatchMask::MOVE_SELF);

    fn new<'a>(files: impl Iterator<Item = &'a PathBuf>) -> Option<Self> {
        let mut inotify = inotify::Inotify::init().ok()?;
        let mut w = Self { watches: inotify.watches(), dirs: Arc::default(), known: HashSet::new(), seen: Arc::default() };
        for f in files {
            if !w.add(f) {
                return None;
            }
        }
        let (dirs, seen) = (Arc::clone(&w.dirs), Arc::clone(&w.seen));
        std::thread::spawn(move || {
            let mut buffer = vec![0u8; 64 * 1024];
            while let Ok(events) = inotify.read_events_blocking(&mut buffer) {
                let dirs = dirs.lock().unwrap_or_else(|e| e.into_inner());
                let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
                for e in events {
                    use inotify::EventMask as M;
                    match (dirs.get(&e.wd), e.name) {
                        (Some(dir), Some(name)) if !e.mask.intersects(M::Q_OVERFLOW | M::DELETE_SELF | M::MOVE_SELF) => {
                            seen.0.insert(dir.join(name));
                        }
                        // Surveillance retirée (IN_IGNORED, après la suppression d'un dossier, déjà signalée).
                        _ if e.mask == M::IGNORED => {}
                        _ => seen.1 = true,
                    }
                }
            }
        });
        Some(w)
    }

    /// Surveille le dossier de ce fichier ; faux si le système refuse (limite de surveillances).
    fn add(&mut self, file: &Path) -> bool {
        let Some(dir) = file.parent() else { return true };
        if self.known.contains(dir) {
            return true;
        }
        let mut dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(wd) = self.watches.add(dir, Self::MASK) else {
            // Tout relire à chaque fois : comme sans surveillance.
            self.seen.lock().unwrap_or_else(|e| e.into_inner()).1 = true;
            return false;
        };
        dirs.insert(wd, dir.to_path_buf());
        self.known.insert(dir.to_path_buf());
        true
    }

    /// Les chemins signalés depuis le dernier appel ; `None` : tout relire.
    fn changed(&self) -> Option<HashSet<PathBuf>> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let (paths, all) = std::mem::take(&mut *seen);
        (!all).then_some(paths)
    }
}

/// Sans surveillance du système : les dates de tous les fichiers sont relevées.
#[cfg(not(target_os = "linux"))]
struct DiskWatch;

#[cfg(not(target_os = "linux"))]
impl DiskWatch {
    fn new<'a>(_: impl Iterator<Item = &'a PathBuf>) -> Option<Self> {
        None
    }

    fn add(&mut self, _: &Path) -> bool {
        true
    }

    fn changed(&self) -> Option<HashSet<PathBuf>> {
        None
    }
}

/// Erreurs de syntaxe du texte (mêmes réglages et mêmes constats que l'analyse) ; vide : il se lit.
fn syntax_errors(file: &File) -> Vec<Issue> {
    let arena = mago_allocator::LocalArena::new();
    mago_syntax::parser::parse_file_with_settings(&arena, file, Default::default()).errors.iter().map(Issue::from).collect()
}

/// Texte d'éditeur qui ne se lit plus (frappe en cours : parenthèse ouverte, instruction
/// inachevée…), alors que la version analysée se lisait. Il reste hors de la base : Mago prendrait
/// la classe tronquée par l'erreur pour sa nouvelle signature et réanalyserait tous ses dépendants,
/// pour y signaler des méthodes « disparues » le temps d'une frappe (Str.php de Laravel : ~1 s de
/// calcul sur tous les cœurs). Analysé seul, il perdait presque tous ses constats : Mago passe une
/// classe ou une méthode dont la position ne correspond plus à celle qu'il connaît. Ses constats
/// sont donc ceux de la version analysée, déplacés de part et d'autre de la zone modifiée (ceux qui
/// la touchent sont écartés), plus ses erreurs de syntaxe, sans autre calcul qu'une lecture.
struct Unreadable {
    /// Le texte de l'éditeur, sous l'identifiant du fichier.
    file: File,
    errors: Vec<Issue>,
    /// Zone modifiée, dans la version analysée : `start..end` y a été remplacé, le reste est
    /// décalé de `delta` octets.
    start: u32,
    end: u32,
    delta: i64,
}

impl Unreadable {
    fn new(analysed: &File, file: File, errors: Vec<Issue>) -> Self {
        let (old, new) = (analysed.contents.as_ref(), file.contents.as_ref());
        let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let suffix = old[prefix..].iter().rev().zip(new[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
        Self { start: prefix as u32, end: (old.len() - suffix) as u32, delta: new.len() as i64 - old.len() as i64, file, errors }
    }

    /// Une zone de la version analysée, dans le texte de l'éditeur ; `None` si elle touche la modification.
    fn map(&self, mut span: Span) -> Option<Span> {
        if span.file_id != self.file.id {
            return Some(span);
        }
        let shift = |o: u32| (i64::from(o) + self.delta) as u32;
        let (s, e) = (span.start.offset, span.end.offset);
        if e < self.start {
            // Avant la modification.
        } else if s > self.end {
            (span.start.offset, span.end.offset) = (shift(s), shift(e));
        } else if s < self.start && e > self.end {
            // Autour (une fonction entière, par exemple) : elle s'allonge ou raccourcit.
            span.end.offset = shift(e);
        } else {
            return None;
        }
        Some(span)
    }

    /// Ses constats, convertis : erreurs de syntaxe, puis ceux de la version analysée qui le
    /// désignent (`collections` : tous ceux du projet).
    fn issues<'a>(&self, codebase: &CodebaseMetadata, db: &mago_database::ReadDatabase, collections: impl Iterator<Item = &'a IssueCollection>, hidden: &Hidden) -> Vec<Ready> {
        let files = |id: FileId| if id == self.file.id { Some(&self.file) } else { db.get_ref(&id).ok() };
        // Les constats sont revus sur le texte analysé (positions d'origine), puis déplacés.
        let analysed_files = |id: FileId| db.get_ref(&id).ok();
        let mut out: Vec<Ready> = self.errors.iter().filter(|i| !hidden.hides(i)).filter_map(|i| issue_json(files, i, Some)).collect();
        for group in collections {
            let mine = |i: &Issue| primary(i).is_some_and(|a| a.span.file_id == self.file.id);
            out.extend(group.iter().filter(|i| mine(i) && !hidden.hides(i)).filter_map(|i| match review(codebase, analysed_files, group, i) {
                Review::Keep => issue_json(files, i, |s| self.map(s)),
                Review::Drop => None,
                Review::Replace(fixed) => issue_json(files, &fixed, |s| self.map(s)),
            }));
        }
        out
    }
}

/// Calme après lequel la mémoire libérée par les réanalyses est rendue au système (voir
/// `release_memory`) : bien plus long qu'une pause dans la frappe.
const IDLE_RELEASE: std::time::Duration = std::time::Duration::from_secs(30);

static PRELUDE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/prelude.bin"));

fn prelude() -> Prelude {
    let (size, packed) = PRELUDE.split_at(size_of::<usize>());
    let size = usize::from_le_bytes(size.try_into().unwrap());
    let bytes = zstd::bulk::decompress(packed, size).expect("prélude Mago");
    Prelude::decode(&bytes).expect("prélude Mago")
}

fn send(v: Value) {
    send_raw(&v.to_string());
}

fn send_raw(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// Un groupe de constats de Mago (voir `shared_issue_collections`), converti : les fichiers qu'ils
/// désignent (un seul, le plus souvent) évitent de parcourir tous les constats du projet pour en revoir un.
struct Group {
    /// Gardé pour reconnaître un groupe inchangé (même pointeur, qui ne peut pas être réutilisé tant qu'il est tenu).
    issues: Arc<IssueCollection>,
    files: Vec<FileId>,
    list: Vec<Ready>,
}

impl Group {
    fn new(issues: Arc<IssueCollection>, list: Vec<Ready>) -> Self {
        let mut files: Vec<FileId> = list.iter().map(|r| r.file).collect();
        files.sort_unstable();
        files.dedup();
        Self { issues, files, list }
    }
}

/// Un constat converti, prêt à envoyer : son fichier, sa position (ligne, colonne) pour le tri, son texte JSON.
struct Ready {
    file: FileId,
    at: (u32, u32),
    json: Box<str>,
}

enum Msg {
    Text(PathBuf, Option<String>),
    Delete(PathBuf),
}

fn level(l: Level) -> &'static str {
    match l {
        Level::Error => "error",
        Level::Warning => "warning",
        Level::Note | Level::Help => "info",
    }
}

/// Ligne (depuis 0) et colonne en caractères d'un décalage en octets.
fn line_col(f: &File, offset: u32) -> (u32, u32) {
    let offset = offset.min(f.size);
    let line = f.line_number(offset);
    let start = f.lines[line as usize] as usize;
    let bytes = &f.contents[start..offset as usize];
    // Colonne en caractères ; sans copie quand le texte est en UTF-8 valide (le cas courant).
    let col = match std::str::from_utf8(bytes) {
        Ok(s) => s.chars().count(),
        Err(_) => String::from_utf8_lossy(bytes).chars().count(),
    } as u32;
    (line, col)
}

/// Une chaîne JSON (guillemets et échappements de serde_json).
fn push_str(out: &mut String, s: &str) {
    // SAFETY: serde_json n'écrit que du UTF-8 valide.
    let _ = serde_json::to_writer(unsafe { out.as_mut_vec() }, s);
}

fn push_opt(out: &mut String, s: Option<&str>) {
    match s {
        Some(s) => push_str(out, s),
        None => out.push_str("null"),
    }
}

/// L'annotation principale d'un constat (à défaut, la première) : sa position.
fn primary(i: &Issue) -> Option<&mago_reporting::Annotation> {
    i.annotations.iter().find(|a| a.is_primary()).or(i.annotations.first())
}

/// Un constat en texte JSON, écrit directement (mêmes octets que l'arbre `json!` d'avant, clés dans
/// le même ordre) : pas d'arbre `Value` intermédiaire par constat. `files` donne le texte de chaque
/// fichier, `map` la position de chaque zone dans ce texte (`None` : zone écartée, et le constat
/// entier si c'est la principale).
fn issue_json<'f>(files: impl Fn(FileId) -> Option<&'f File>, i: &Issue, map: impl Fn(Span) -> Option<Span>) -> Option<Ready> {
    use std::fmt::Write as _;
    let a = primary(i)?;
    let s = map(a.span)?;
    let f = files(s.file_id)?;
    let (line, col) = line_col(f, s.start.offset);
    let (end_line, end_col) = line_col(f, s.end.offset.max(s.start.offset + 1));
    let mut out = String::with_capacity(256);
    out.push_str("{\"level\":\"");
    out.push_str(level(i.level));
    out.push_str("\",\"code\":");
    push_opt(&mut out, i.code.as_deref());
    out.push_str(",\"message\":");
    push_str(&mut out, &i.message);
    out.push_str(",\"notes\":[");
    for (k, n) in i.notes.iter().enumerate() {
        if k > 0 {
            out.push(',');
        }
        push_str(&mut out, n);
    }
    out.push_str("],\"help\":");
    push_opt(&mut out, i.help.as_deref());
    let _ = write!(out, ",\"line\":{line},\"col\":{col},\"end_line\":{end_line},\"end_col\":{end_col},\"related\":[");
    // Les autres annotations : d'où vient la valeur, la déclaration en cause… (étapes du constat).
    let related = i
        .annotations
        .iter()
        .filter(|o| !std::ptr::eq(*o, a) && o.span != a.span)
        .filter_map(|o| {
            let span = map(o.span)?;
            Some((o, span, files(span.file_id)?))
        })
        .take(8);
    for (k, (o, os, of)) in related.enumerate() {
        let (line, col) = line_col(of, os.start.offset);
        let (end_line, end_col) = line_col(of, os.end.offset.max(os.start.offset + 1));
        let path = (os.file_id != s.file_id).then(|| of.path.as_deref()).flatten();
        out.push_str(if k > 0 { ",{\"path\":" } else { "{\"path\":" });
        push_opt(&mut out, path.map(|p| p.to_string_lossy()).as_deref());
        let _ = write!(out, ",\"line\":{line},\"col\":{col},\"end_line\":{end_line},\"end_col\":{end_col},\"label\":");
        push_str(&mut out, o.message.as_deref().unwrap_or(""));
        out.push('}');
    }
    out.push_str("]}");
    Some(Ready { file: s.file_id, at: (line, col), json: out.into_boxed_str() })
}

/// Ce que tenet fait d'un constat de Mago (voir `review`).
enum Review {
    Keep,
    Drop,
    Replace(Issue),
}

/// Note ajoutée aux écarts de type d'un fichier en `declare(strict_types=1)` (lue par Tenet).
const STRICT_NOTE: &str = "strict_types=1";

/// Le fichier déclare-t-il `declare(strict_types=1)` ?
fn strict_types(text: &[u8]) -> bool {
    let mut rest = text;
    while let Some(i) = rest.windows(12).position(|w| w == b"strict_types") {
        let after = rest[i + 12..].trim_ascii_start();
        if let Some(v) = after.strip_prefix(b"=") {
            return v.trim_ascii_start().starts_with(b"1");
        }
        rest = &rest[i + 12..];
    }
    false
}

/// Le texte déclare-t-il une fonction (une autre fonction commence entre deux points) ?
fn declares_function(text: &[u8]) -> bool {
    let word = |w: &[u8]| text.windows(w.len()).enumerate().any(|(i, x)| x == w && (i == 0 || !(text[i - 1].is_ascii_alphanumeric() || text[i - 1] == b'_')) && text.get(i + w.len()).is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_')));
    word(b"function") || word(b"fn")
}

/// Le texte d'une zone de son fichier.
fn span_text(file: &File, span: Span) -> &[u8] {
    file.contents.get(span.start.offset as usize..span.end.offset as usize).unwrap_or_default()
}

/// Le membre (méthode, propriété) et le type d'un constat « n'existe pas » : `Method `m` does not
/// exist on type `T``, `Property `$p` does not exist on class `T``, `Static property…`.
fn missing_member(message: &str) -> Option<(&str, &str)> {
    let member = message.split('`').nth(1)?.trim_start_matches('$');
    let on = message.split_once(" does not exist on ")?.1;
    Some((member, on.split('`').nth(1)?))
}

/// Les constats de Mago revus avant l'envoi, là où il se trompe sur du code valide :
/// - un nom de classe passé à `class_exists()` (et `interface_`, `trait_`, `enum_exists`,
///   `method_exists`, `property_exists`) : le code teste justement qu'elle existe (ou qu'elle a
///   ce membre : false sans la classe), `X::class` ne la charge pas ;
/// - une méthode ou une propriété choisie par une chaîne qui n'est pas une constante
///   (`$this->$name()`) : Mago en signale le préfixe littéral (`'_parse' . $type` donne « _parse »
///   inconnue) alors qu'il dit lui-même ne pas pouvoir connaître le nom (`string-member-selector`) ;
/// - `$this->m()` dans un trait : Mago cherche `m` dans le trait seul ; PHP l'appelle sur la
///   classe qui l'utilise. Il est tu quand toutes les classes qui utilisent le trait l'ont (ou une
///   ascendance inconnue, comme Mago pour une classe) ; sans utilisatrice, il reste ;
/// - membre d'une exception attrapée par un `catch` de type inconnu, que Mago prend pour
///   `Throwable` : la cause, le type inconnu, est déjà signalée sur le `catch` ;
/// - `X::m()` où la classe `X` n'existe pas : Mago dit la méthode inconnue, c'est la classe qui
///   manque ; le constat le dit, sur le nom de la classe.
fn review<'f>(codebase: &CodebaseMetadata, files: impl Fn(FileId) -> Option<&'f File>, group: &IssueCollection, i: &Issue) -> Review {
    let Some(code) = i.code.as_deref() else { return Review::Keep };
    let Some(at) = primary(i) else { return Review::Keep };
    match code {
        "non-existent-class-like" => {
            let Some(file) = files(at.span.file_id) else { return Review::Keep };
            let text = file.contents.as_ref();
            let (start, end) = (at.span.start.offset as usize, at.span.end.offset as usize);
            let before = text.get(..start).unwrap_or_default().trim_ascii_end();
            let before = before.strip_suffix(b"(").unwrap_or_default().trim_ascii_end();
            let after = text.get(end..).unwrap_or_default().trim_ascii_start();
            let guard = [&b"class_exists"[..], b"interface_exists", b"trait_exists", b"enum_exists", b"method_exists", b"property_exists"].iter().any(|f| {
                before.strip_suffix(*f).is_some_and(|b| !b.last().is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'$' || *c == b'>' || *c == b':'))
            });
            if guard && after.strip_prefix(b"::").is_some_and(|a| a.trim_ascii_start().get(..5).is_some_and(|k| k.eq_ignore_ascii_case(b"class"))) {
                return Review::Drop;
            }
            Review::Keep
        }
        "invalid-return-statement" | "invalid-argument" | "null-argument" | "invalid-property-assignment-value" => {
            let Some(file) = files(at.span.file_id) else { return Review::Keep };
            let text = file.contents.as_ref();
            // Le type attendu vient d'un docblock que la signature contredit : la cause est
            // signalée là-haut (`docblock-type-mismatch`), pas chacun de ses return.
            if code == "invalid-return-statement" {
                let here = at.span.start.offset as usize;
                let from_docblock = group.iter().any(|o| {
                    o.code.as_deref() == Some("docblock-type-mismatch")
                        && o.message.starts_with("Docblock return type")
                        && primary(o).is_some_and(|a| a.span.file_id == at.span.file_id && (a.span.end.offset as usize) <= here && !declares_function(text.get(a.span.end.offset as usize..here).unwrap_or_default()))
                });
                if from_docblock {
                    return Review::Drop;
                }
            }
            // `declare(strict_types=1)` : PHP ne convertit plus, l'écart lève une TypeError.
            if strict_types(text) {
                return Review::Replace(i.clone().with_note(STRICT_NOTE));
            }
            Review::Keep
        }
        "non-existent-method" | "non-existent-property" => {
            // Nom choisi par une chaîne non constante.
            if group.iter().any(|o| o.code.as_deref() == Some("string-member-selector") && primary(o).is_some_and(|a| a.span == at.span)) {
                return Review::Drop;
            }
            let Some((member, class)) = missing_member(&i.message) else { return Review::Keep };
            let method = code == "non-existent-method";
            if !codebase.class_like_exists(class.as_bytes()) {
                if !method {
                    return Review::Keep;
                }
                let span = i.annotations.iter().find(|a| !a.is_primary()).map_or(at.span, |a| a.span);
                let mut fixed = Issue::error(format!("Class `{class}` not found."))
                    .with_code("non-existent-class")
                    .with_annotation(mago_reporting::Annotation::primary(span));
                fixed.level = i.level;
                return Review::Replace(fixed);
            }
            // Absent du type déclaré (interface, classe mère), mais déclaré par un sous-type :
            // l'appel marche quand l'objet est de ce sous-type (fabrique qui renvoie une
            // interface, `appendChild()` qui renvoie le `DOMElement` reçu) ; un doute, pas une
            // erreur sûre. Note lue par Tenet.
            if !codebase.trait_exists(class.as_bytes())
                && let Some(sub) = subtype_with(codebase, class, member, method)
            {
                return Review::Replace(i.clone().with_note(format!("{SUBTYPE_NOTE}{sub}")));
            }
            // `$v` restreint à une autre classe par une assertion de PHPUnit plus haut.
            if let Some(file) = files(at.span.file_id)
                && asserted_elsewhere(file.contents.as_ref(), at.span.start.offset as usize, class)
            {
                return Review::Drop;
            }
            if codebase.trait_exists(class.as_bytes()) {
                let has = |c: &[u8]| {
                    let Some(meta) = codebase.get_class_like(c) else { return false };
                    if meta.has_incomplete_hierarchy() {
                        return true;
                    }
                    if method {
                        codebase.method_exists(c, member.as_bytes()) || codebase.method_exists(c, b"__call") || codebase.method_exists(c, b"__callStatic")
                    } else {
                        // Les propriétés sont rangées avec leur `$`.
                        let p = format!("${member}");
                        codebase.property_exists(c, p.as_bytes()) || codebase.magic_property_exists(c, p.as_bytes()) || codebase.method_exists(c, b"__get")
                    }
                };
                let users = trait_users(codebase, class.as_bytes());
                if !users.is_empty() && users.iter().all(|c| has(c)) {
                    return Review::Drop;
                }
                return Review::Keep;
            }
            // Exception d'un `catch` au type inconnu, prise pour `Throwable`.
            if class == "Throwable"
                && let Some(obj) = i.annotations.iter().find(|a| !a.is_primary())
                && let Some(file) = files(obj.span.file_id)
                && let var = span_text(file, obj.span)
                && var.starts_with(b"$")
            {
                let catch = group
                    .iter()
                    .filter(|o| o.code.as_deref() == Some("non-existent-catch-type"))
                    .filter_map(primary)
                    .filter(|a| a.span.file_id == obj.span.file_id && a.span.end.offset <= obj.span.start.offset)
                    .max_by_key(|a| a.span.end.offset);
                if let Some(c) = catch {
                    let rest = file.contents.get(c.span.end.offset as usize..).unwrap_or_default();
                    let head = &rest[..rest.iter().position(|b| *b == b')').unwrap_or(rest.len())];
                    if head.trim_ascii_end().ends_with(var) {
                        return Review::Drop;
                    }
                }
            }
            Review::Keep
        }
        // La fonction finit par `$this->markTestSkipped(…)` (ou `fail`, `markTestIncomplete`) :
        // `never` dans PHPUnit, que Mago ne voit pas quand PHPUnit n'est pas installé.
        "missing-return-statement" if !codebase.class_like_exists(b"PHPUnit\\Framework\\TestCase") => {
            let Some(file) = files(at.span.file_id) else { return Review::Keep };
            if ends_with_phpunit_never(file.contents.as_ref(), at.span.end.offset as usize) { Review::Drop } else { Review::Keep }
        }
        _ => Review::Keep,
    }
}

/// Note d'un membre absent du type déclaré mais déclaré par un sous-type (suivie de son nom).
const SUBTYPE_NOTE: &str = "declared-by-subtype:";

/// Une classe descendante de `class` (qui l'étend ou l'implémente) qui déclare ce membre.
fn subtype_with(codebase: &CodebaseMetadata, class: &str, member: &str, method: bool) -> Option<String> {
    let p = format!("${member}");
    codebase
        .get_all_descendants(class.as_bytes())
        .iter()
        .filter_map(|d| codebase.get_class_like(d.as_bytes()))
        .find(|m| if method { codebase.method_exists(m.original_name.as_bytes(), member.as_bytes()) } else { codebase.property_exists(m.original_name.as_bytes(), p.as_bytes()) })
        .map(|m| m.original_name.to_string())
}

/// Méthodes de PHPUnit qui ne reviennent jamais (elles lèvent une exception).
const PHPUNIT_NEVER: &[&[u8]] = &[b"marktestskipped", b"marktestincomplete", b"fail"];

/// Le corps de la fonction qui commence après `from` (son premier `{` qui suit) finit-il par un
/// appel à une méthode de PHPUnit qui ne revient jamais (`$this->fail(…)`, `self::…`, `static::…`) ?
fn ends_with_phpunit_never(text: &[u8], from: usize) -> bool {
    let Some(open) = text.get(from..).and_then(|t| t.iter().position(|b| *b == b'{')).map(|i| from + i) else { return false };
    // L'accolade fermante, chaînes et commentaires sautés.
    let (mut depth, mut i, mut close) = (0usize, open, None);
    while i < text.len() {
        match text[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            q @ (b'\'' | b'"') => {
                i += 1;
                while i < text.len() && text[i] != q {
                    if text[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'/' if text.get(i + 1) == Some(&b'/') => {
                while i < text.len() && text[i] != b'\n' {
                    i += 1;
                }
            }
            b'#' if text.get(i + 1) != Some(&b'[') => {
                while i < text.len() && text[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if text.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < text.len() && &text[i..i + 2] != b"*/" {
                    i += 1;
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    let Some(close) = close else { return false };
    let body = text[open + 1..close].trim_ascii_end();
    let Some(body) = body.strip_suffix(b";") else { return false };
    // La dernière instruction : après le dernier `;` ou `}` de premier niveau.
    let start = body.iter().rposition(|b| *b == b';' || *b == b'}' || *b == b'{').map_or(0, |p| p + 1);
    let last = body[start..].trim_ascii();
    let call = last.strip_prefix(b"$this->").or_else(|| last.strip_prefix(b"self::")).or_else(|| last.strip_prefix(b"static::"));
    call.and_then(|c| c.iter().position(|b| *b == b'(').map(|p| c[..p].trim_ascii().to_ascii_lowercase())).is_some_and(|name| PHPUNIT_NEVER.contains(&name.as_slice()))
}

/// La variable visée par un accès qui commence à `at` (`$v->m`, `$v?->m`) : `$v` sans le `$`.
fn receiver(text: &[u8], at: usize) -> Option<&[u8]> {
    let before = text.get(..at)?;
    let before = before.strip_suffix(b"->")?;
    let before = before.strip_suffix(b"?").unwrap_or(before);
    let n = before.iter().rev().take_while(|b| b.is_ascii_alphanumeric() || **b == b'_' || **b >= 0x80).count();
    let name = &before[before.len() - n..];
    (n > 0 && before[..before.len() - n].ends_with(b"$") && name != b"this").then_some(name)
}

/// Avant `at`, dans la même fonction, `assertInstanceOf(X::class, $v)` restreint la variable
/// de l'accès à une classe `X` autre que `class` (sans réaffectation de `$v` entre les deux) :
/// PHPUnit, que Mago ne connaît pas toujours, garantit le type à partir de là.
fn asserted_elsewhere(text: &[u8], at: usize, class: &str) -> bool {
    let Some(var) = receiver(text, at) else { return false };
    let before = &text[..at];
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    // Le début de la fonction : le dernier mot `function` (ou `fn`) avant l'accès.
    let start = (0..before.len().saturating_sub(8))
        .rev()
        .find(|&i| &before[i..i + 8] == b"function" && (i == 0 || !is_word(before[i - 1])) && !before.get(i + 8).is_some_and(|b| is_word(*b)))
        .unwrap_or(0);
    let scope = &before[start..];
    let short = |n: &[u8]| n.rsplit(|b| *b == b'\\').next().map(<[u8]>::to_ascii_lowercase).unwrap_or_default();
    let reported = short(class.as_bytes());
    let (mut narrowed, mut from) = (false, 0);
    let mut i = 0;
    while let Some(p) = scope[i..].windows(16).position(|w| w.eq_ignore_ascii_case(b"assertinstanceof")) {
        let call = i + p;
        i = call + 16;
        let args = scope[i..].trim_ascii_start();
        let Some(args) = args.strip_prefix(b"(") else { continue };
        let Some(comma) = args.iter().position(|b| *b == b',') else { continue };
        let Some(name) = args[..comma].trim_ascii().strip_suffix(b"::class") else { continue };
        let rest = args[comma + 1..].trim_ascii_start();
        let Some(v) = rest.strip_prefix(b"$").and_then(|r| r.strip_prefix(var)) else { continue };
        if v.first().is_some_and(|b| is_word(*b)) || !v.trim_ascii_start().starts_with(b")") {
            continue;
        }
        narrowed = short(name.trim_ascii()) != reported;
        from = i;
    }
    if !narrowed {
        return false;
    }
    // Réaffectée après l'assertion : le type n'est plus garanti.
    let mut assign = b"$".to_vec();
    assign.extend_from_slice(var);
    let after = &scope[from..];
    !after.windows(assign.len()).enumerate().any(|(k, w)| {
        w == assign.as_slice() && !after.get(k + assign.len()).is_some_and(|b| is_word(*b)) && {
            let r = after[k + assign.len()..].trim_ascii_start();
            r.starts_with(b"=") && !r.starts_with(b"==") && !r.starts_with(b"=>")
        }
    })
}

/// Les classes qui utilisent ce trait, directement ou par un autre trait.
fn trait_users(codebase: &CodebaseMetadata, name: &[u8]) -> Vec<Vec<u8>> {
    let mut traits = vec![name.to_ascii_lowercase()];
    let mut users = Vec::new();
    let mut k = 0;
    while k < traits.len() {
        let t = traits[k].clone();
        k += 1;
        for meta in codebase.class_likes.values() {
            if meta.used_traits.iter().any(|u| u.as_bytes().eq_ignore_ascii_case(&t)) {
                let n = meta.name.as_bytes().to_ascii_lowercase();
                if meta.kind == SymbolKind::Trait {
                    if !traits.contains(&n) {
                        traits.push(n);
                    }
                } else if !users.contains(&n) {
                    users.push(n);
                }
            }
        }
    }
    users
}

/// Les constats d'un groupe, revus (`review`) et convertis.
fn convert_group<'f>(codebase: &CodebaseMetadata, files: impl Fn(FileId) -> Option<&'f File> + Copy, group: &IssueCollection, hidden: &Hidden, map: impl Fn(Span) -> Option<Span> + Copy) -> Vec<Ready> {
    group
        .iter()
        .filter(|i| !hidden.hides(i))
        .filter_map(|i| match review(codebase, files, group, i) {
            Review::Keep => issue_json(files, i, map),
            Review::Drop => None,
            Review::Replace(fixed) => issue_json(files, &fixed, map),
        })
        .collect()
}

/// Dossiers et fichiers ignorés par git (journaux, caches, copies locales), chemins relatifs à la racine.
fn git_ignored(root: &Path) -> Vec<String> {
    let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "--no-empty-directory"])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        // Un fichier PHP ignoré seul (secrets.php, config.local.php) est chargé par le code : ses
        // constantes et fonctions existent. Seuls les dossiers ignorés (copies, caches) sont écartés.
        .filter(|l| l.ends_with('/') || !l.ends_with(".php"))
        .map(|l| l.trim_end_matches('/'))
        // vendor/ est souvent ignoré par git, mais ses symboles servent à l'analyse.
        .filter(|l| !l.is_empty() && *l != "vendor" && !l.starts_with("vendor/"))
        .map(str::to_owned)
        .collect()
}

/// Les fichiers PHP du projet en `p` (un fichier, ou un dossier parcouru), hors de vendor et des
/// dossiers exclus (`excludes` : chemins relatifs à la racine, ou noms de dossier).
fn new_files(root: &Path, vendor: &Path, excludes: &[&str], p: &Path) -> Vec<PathBuf> {
    let Ok(rel) = p.strip_prefix(root) else { return Vec::new() };
    let excluded = |rel: &Path| p.starts_with(vendor) || excludes.iter().any(|e| rel.starts_with(e) || (!e.contains('/') && rel.components().any(|c| c.as_os_str() == *e)));
    if excluded(rel) {
        return Vec::new();
    }
    let Ok(meta) = std::fs::symlink_metadata(p) else { return Vec::new() };
    if meta.is_file() {
        return if p.extension().is_some_and(|e| e == "php") { vec![p.to_path_buf()] } else { Vec::new() };
    }
    if !meta.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
        out.extend(new_files(root, vendor, excludes, &e.path()));
    }
    out
}

/// Un fichier de vendor dans la base : connu de l'analyse, jamais analysé ni signalé.
fn add_vendored(db: &mut mago_database::Database<'_>, root: &Path, path: PathBuf, bytes: Vec<u8>) -> FileId {
    let name = path.strip_prefix(root).unwrap_or(&path).as_os_str().as_encoded_bytes().to_owned();
    db.add(File::new(Cow::Owned(name), FileType::Vendored, Some(path), Cow::Owned(bytes)))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(root) = args.next() else {
        eprintln!("usage : tenet-mago <racine> [--ignore codes,…] [--exclude dossier]…");
        std::process::exit(2);
    };
    let canonical = std::fs::canonicalize(&root).unwrap_or_else(|_| PathBuf::from(&root));
    // Windows : « C:\… » comme Tenet, pas « \\?\C:\… ».
    let canonical = match canonical.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => canonical,
    };
    let root: &'static Path = Box::leak(canonical.into_boxed_path());
    let mut ignored: HashSet<String> = HashSet::new();
    let mut php = PHPVersion::LATEST;
    let mut excludes: Vec<String> = ["node_modules", ".git", ".venv", ".tenet"].map(String::from).to_vec();
    let mut vendor_dir = "vendor".to_string();
    let mut vendor_reach = false;
    while let Some(a) = args.next() {
        let v = args.next().unwrap_or_default();
        match a.as_str() {
            "--ignore" => ignored.extend(v.split(',').filter(|s| !s.is_empty()).map(str::to_owned)),
            "--exclude" => excludes.push(v),
            "--php" => php = v.parse().unwrap_or(php),
            "--vendor" => vendor_dir = v,
            "--vendor-reach" => vendor_reach = v == "1",
            _ => {}
        }
    }
    excludes.extend(git_ignored(root));
    let excludes: Vec<&'static str> = excludes.into_iter().map(|e| &*Box::leak(e.into_boxed_str())).collect();

    // Lecture de l'entrée sur un fil à part : les messages arrivés pendant une analyse sont regroupés.
    let (tx, rx) = mpsc::channel::<Msg>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let msg = if let Some(p) = v["delete"].as_str() {
                Msg::Delete(PathBuf::from(p))
            } else if let Some(p) = v["path"].as_str() {
                Msg::Text(PathBuf::from(p), v["text"].as_str().map(str::to_owned))
            } else {
                continue;
            };
            if tx.send(msg).is_err() {
                break;
            }
        }
        // tenet fermé : on s'arrête.
        std::process::exit(0);
    });

    let started = Instant::now();
    let mut settings = mago_analyzer::settings::Settings::new(php);
    // Inutilisés : définitions et paramètres (voir `UNUSED`) ; pas les expressions sans effet.
    settings.find_unused_definitions = true;
    settings.find_unused_parameters = true;
    settings.find_unused_expressions = false;
    settings.use_colors = false;
    // vendor en chemin absolu : relatif, Mago ne le reconnaissait pas et l'analysait comme le
    // projet (constats sur des milliers de fichiers, mémoire et temps multipliés). Atteint
    // seulement : le projet est donné dossier par dossier, vendor mis à part ; ses fichiers
    // utiles sont ajoutés ensuite (`reach`), les fonctions chargées d'office tout de suite.
    let vendor = root.join(&vendor_dir);
    let mut composer = if vendor_reach { reach::Composer::load(root, &vendor) } else { None };
    let (paths, includes) = match &composer {
        None => (vec![root.to_string_lossy().into_owned()], vec![vendor.to_string_lossy().into_owned()]),
        Some(c) => {
            let paths = std::fs::read_dir(root)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| *p != vendor && (p.is_dir() || p.extension().is_some_and(|x| x == "php")))
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            (paths, c.files.iter().map(|p| p.to_string_lossy().into_owned()).collect())
        }
    };
    let config = OrchestratorConfiguration {
        php_version: php,
        paths,
        includes,
        patches: vec![],
        excludes: excludes.clone(),
        extensions: vec!["php"],
        glob: Default::default(),
        parser_settings: Default::default(),
        analyzer_settings: settings.clone(),
        linter_settings: Default::default(),
        guard_settings: Default::default(),
        formatter_settings: Default::default(),
        disable_default_analyzer_plugins: false,
        analyzer_plugins: vec![],
        use_progress_bars: false,
        use_colors: false,
    };
    let orchestrator = Orchestrator::new(config);
    let Prelude { database: prelude_db, metadata, symbol_references } = prelude();
    let mut db = match orchestrator.load_database(root, true, Some(prelude_db), None) {
        Ok(db) => db,
        Err(e) => {
            send(json!({"error": e.to_string()}));
            std::process::exit(1);
        }
    };
    // Les fichiers de vendor que le projet atteint, de proche en proche.
    let mut reached: HashSet<PathBuf> = composer.as_ref().map(|c| c.files.iter().cloned().collect()).unwrap_or_default();
    if let Some(c) = &mut composer {
        let texts: Vec<Vec<u8>> = db.files().filter(|f| f.file_type == FileType::Host).map(|f| f.contents.to_vec()).collect();
        for (path, bytes) in c.closure(texts.iter().map(Vec::as_slice), &mut reached) {
            add_vendored(&mut db, root, path, bytes);
        }
    }
    if std::env::var_os("TENET_MAGO_DEBUG").is_some() {
        for f in db.files().filter(|f| f.file_type == FileType::Host).take(3) {
            eprintln!("{:?} {:?}", String::from_utf8_lossy(&f.name), f.path);
        }
    }
    // Le service de l'orchestrateur, avec en plus le filtre des constats masqués (voir `Hidden`).
    let mut registry = mago_analyzer::plugin::create_registry_with_plugins(&[], false);
    let hidden = Hidden(Arc::new(ignored));
    registry.register_issue_filter_hook(Hidden(Arc::clone(&hidden.0)));
    let mut service = IncrementalAnalysisService::new(db.read_only(), metadata, symbol_references, settings, Default::default(), Arc::new(registry));

    // Les constats sont rangés par Mago en groupes partagés (par fichier, analyse ou structure) : un groupe
    // inchangé reste le même (même pointeur), seuls les groupes neufs sont convertis. Chaque constat est gardé
    // déjà écrit en JSON (une chaîne, pas un arbre `Value` : bien plus petit pour des dizaines de milliers).
    let mut groups: foldhash::HashMap<(Option<FileId>, bool), Group> = Default::default();
    // Constats déjà envoyés, par fichier : seuls les changements repartent. Seule leur empreinte est
    // gardée (xxh3 sur 128 bits du texte envoyé), avec le chemin pour annoncer un fichier supprimé.
    let mut sent: HashMap<FileId, (PathBuf, u128)> = HashMap::new();
    // `analysed` : le projet vient d'être (ré)analysé, ses groupes ont pu changer ; `unreadable` : textes
    // en cours de frappe qui ne se lisent pas (voir `Unreadable`), dont les constats remplacent ceux des
    // groupes ; `touched` : fichiers à revoir en plus de ceux des groupes neufs.
    let mut report = |service: &IncrementalAnalysisService, analysed: bool, unreadable: &HashMap<FileId, Unreadable>, mut touched: HashSet<FileId>| {
        let db = service.database();
        if analysed {
            let mut alive: foldhash::HashSet<(Option<FileId>, bool)> = Default::default();
            // Groupes neufs, convertis en parallèle : au premier passage tous (des dizaines de milliers
            // de constats), après une modification de signature ceux des fichiers réanalysés.
            let mut fresh = Vec::new();
            for (owner, codebase, issues) in service.shared_issue_collections() {
                let key = (owner, codebase);
                alive.insert(key);
                if !groups.get(&key).is_some_and(|g| Arc::ptr_eq(&g.issues, issues)) {
                    fresh.push((key, issues));
                }
            }
            let codebase = service.codebase();
            let convert = |key, issues: &Arc<IssueCollection>| (key, Group::new(Arc::clone(issues), convert_group(codebase, |id| db.get_ref(&id).ok(), issues, &hidden, Some)));
            let converted: Vec<_> = if fresh.iter().filter(|(_, i)| !i.is_empty()).nth(1).is_some() {
                fresh.into_par_iter().map(|(key, issues)| convert(key, issues)).collect()
            } else {
                fresh.into_iter().map(|(key, issues)| convert(key, issues)).collect()
            };
            for (key, group) in converted {
                if let Some(old) = groups.get(&key) {
                    touched.extend(&old.files);
                }
                touched.extend(&group.files);
                groups.insert(key, group);
            }
            groups.retain(|k, old| {
                let keep = alive.contains(k);
                if !keep {
                    touched.extend(&old.files);
                }
                keep
            });
        }
        if touched.is_empty() {
            return;
        }
        let shifted: Vec<(FileId, Vec<Ready>)> = unreadable
            .iter()
            .filter(|(id, _)| touched.contains(id))
            .map(|(id, u)| (*id, u.issues(service.codebase(), db, groups.values().filter(|g| g.files.contains(id)).map(|g| &*g.issues), &hidden)))
            .collect();
        let mut now: HashMap<FileId, Vec<&Ready>> = HashMap::new();
        for g in groups.values().filter(|g| g.files.iter().any(|f| touched.contains(f))) {
            for r in &g.list {
                if touched.contains(&r.file) && !unreadable.contains_key(&r.file) {
                    now.entry(r.file).or_default().push(r);
                }
            }
        }
        for (id, list) in &shifted {
            now.insert(*id, list.iter().collect());
        }
        for id in touched {
            let mut new = now.remove(&id).unwrap_or_default();
            // Ordre fixe (position, puis texte) : l'empreinte ne change pas avec l'ordre des groupes.
            new.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.json.cmp(&b.json)));
            // Mago signale parfois deux fois le même constat (appel statique dans une expression).
            new.dedup_by(|a, b| a.json == b.json);
            let issues = new.iter().map(|r| &*r.json).collect::<Vec<_>>().join(",");
            let print = xxhash_rust::xxh3::xxh3_128(issues.as_bytes());
            if sent.get(&id).map_or(new.is_empty(), |(_, old)| *old == print) {
                continue;
            }
            // Un fichier supprimé n'est plus dans la base : son chemin vient des envois précédents.
            let path = match db.get_ref(&id) {
                Ok(f) if f.file_type == FileType::Host => f.path.clone(),
                Ok(_) => None,
                Err(_) => sent.get(&id).map(|(p, _)| p.clone()),
            };
            let Some(path) = path else { continue };
            // Mêmes octets que `json!({"path": …, "issues": […]})` (serde_json garde l'ordre des clés).
            send_raw(&format!("{{\"path\":{},\"issues\":[{issues}]}}", Value::from(path.to_string_lossy())));
            if new.is_empty() {
                sent.remove(&id);
            } else {
                sent.insert(id, (path, print));
            }
        }
    };

    match service.analyze_without_collecting() {
        Ok(()) => {
            let n = service.database().files_with_type(FileType::Host).count();
            // « ready » d'abord : tenet efface alors les anciens résultats, puis reçoit les nouveaux.
            send(json!({"ready": n, "ms": started.elapsed().as_millis() as u64}));
            report(&service, true, &HashMap::new(), HashSet::new());
            release_memory();
        }
        Err(e) => {
            send(json!({"error": e.to_string()}));
            std::process::exit(1);
        }
    }

    // Textes d'éditeur qui ne se lisent pas, gardés hors de la base (voir `Unreadable`).
    let mut unreadable: HashMap<FileId, Unreadable> = HashMap::new();
    // Le texte de la base se lit-il ? Retenu pour les fichiers déjà vus (sans quoi il faudrait le relire
    // à chaque frappe) ; oublié quand le disque le remplace.
    let mut readable: HashMap<FileId, bool> = HashMap::new();
    // Fichiers dont le texte vient d'un éditeur : le disque ne fait plus foi pour eux.
    let mut edited: HashSet<PathBuf> = HashSet::new();
    let mut stamps: HashMap<PathBuf, std::time::SystemTime> = HashMap::new();
    let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    for f in db.read_only().files_with_type(FileType::Host) {
        if let Some(p) = &f.path
            && let Some(t) = stamp(p)
        {
            stamps.insert(p.clone(), t);
        }
    }
    let mut watch = DiskWatch::new(stamps.keys());
    // Fin de la dernière réanalyse, tant que sa mémoire libérée n'est pas rendue.
    let mut last_work: Option<Instant> = None;
    loop {
        let received = rx.recv_timeout(std::time::Duration::from_secs(2));
        // Relecture du disque sur minuterie : rien à répondre si rien n'a changé.
        let timer = received.is_err();
        if timer && last_work.is_some_and(|t| t.elapsed() >= IDLE_RELEASE) {
            release_memory();
            last_work = None;
        }
        let first = match received {
            Ok(m) => vec![m],
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            // Calme : les fichiers changés hors de tenet (git, autre éditeur) sont relus.
            // Seuls les fichiers signalés par le système sont relus, tous sans surveillance.
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let only = watch.as_ref().and_then(DiskWatch::changed);
                let mut found: Vec<Msg> = stamps
                    .iter_mut()
                    .filter(|(p, _)| !edited.contains(*p) && only.as_ref().is_none_or(|o| o.contains(*p)))
                    .filter_map(|(p, t)| match stamp(p) {
                        Some(now) if now != *t => {
                            *t = now;
                            Some(Msg::Text(p.clone(), None))
                        }
                        Some(_) => None,
                        None => Some(Msg::Delete(p.clone())),
                    })
                    .collect();
                // Fichiers apparus dans un dossier surveillé (git, copie, fichier déplacé ou
                // renommé), ou dans un dossier créé : nouveaux pour l'analyse. Sans cela, une
                // classe déplacée hors de Tenet disparaissait du projet pour Mago, et ses usages
                // étaient signalés comme classe inexistante jusqu'au prochain lancement.
                for p in only.iter().flatten().filter(|p| !stamps.contains_key(*p) && !edited.contains(*p)) {
                    found.extend(new_files(root, &vendor, &excludes, p).into_iter().filter(|f| !stamps.contains_key(f)).map(|f| Msg::Text(f, None)));
                }
                found
            }
        };
        if first.is_empty() {
            continue;
        }
        let t = Instant::now();
        // Fichiers changés, dans l'ordre ; `touched` : fichiers dont les constats sont à revoir
        // sans réanalyse (texte qui ne se lit plus, ou de nouveau comme celui de la base).
        let mut changed: Vec<FileId> = Vec::new();
        let mut listed: HashSet<FileId> = HashSet::new();
        let mut touched: HashSet<FileId> = HashSet::new();
        for msg in first.into_iter().chain(rx.try_iter()) {
            // Relire un fichier qui n'existe plus : il est supprimé (même s'il avait un texte
            // d'éditeur, que le disque ne remplaçait plus).
            let msg = match msg {
                Msg::Text(p, None) if std::fs::symlink_metadata(&p).is_err() => Msg::Delete(p),
                m => m,
            };
            match msg {
                Msg::Text(path, text) => {
                    let from_editor = text.is_some();
                    if from_editor {
                        edited.insert(path.clone());
                    } else {
                        edited.remove(&path);
                        if let Some(t) = stamp(&path) {
                            if let Some(w) = &mut watch
                                && !stamps.contains_key(&path)
                            {
                                w.add(&path);
                            }
                            stamps.insert(path.clone(), t);
                        }
                    }
                    let contents = match text {
                        Some(t) => t.into_bytes(),
                        None => match std::fs::read(&path) {
                            Ok(b) => b,
                            Err(_) => continue,
                        },
                    };
                    // Une classe de vendor que le fichier se met à nommer : chargée avant l'analyse.
                    if let Some(c) = &mut composer
                        && !path.starts_with(&vendor)
                    {
                        for (p, bytes) in c.closure([contents.as_slice()], &mut reached) {
                            let id = add_vendored(&mut db, root, p, bytes);
                            if listed.insert(id) {
                                changed.push(id);
                            }
                        }
                    }
                    let id = match db.get_by_path(&path) {
                        Ok(f) => {
                            let mut contents = contents;
                            if from_editor && f.contents.as_ref() != contents.as_slice() {
                                let file = File::new(f.name.clone(), f.file_type, f.path.clone(), Cow::Owned(contents));
                                let errors = syntax_errors(&file);
                                let ok = errors.is_empty();
                                // Illisible alors que la version de la base se lit : gardé à part.
                                if !ok && (unreadable.contains_key(&f.id) || *readable.entry(f.id).or_insert_with(|| syntax_errors(&f).is_empty())) {
                                    unreadable.insert(f.id, Unreadable::new(&f, file, errors));
                                    touched.insert(f.id);
                                    continue;
                                }
                                readable.insert(f.id, ok);
                                contents = file.contents.into_owned();
                            } else if !from_editor {
                                readable.remove(&f.id);
                            }
                            // De nouveau lisible (ou remplacé par le disque) : ses constats reviennent à ceux du projet.
                            if unreadable.remove(&f.id).is_some() {
                                touched.insert(f.id);
                            }
                            if f.contents.as_ref() == contents.as_slice() {
                                continue;
                            }
                            db.update(f.id, Cow::Owned(contents));
                            f.id
                        }
                        Err(_) => {
                            let Ok(rel) = path.strip_prefix(root) else { continue };
                            let name = rel.as_os_str().as_encoded_bytes().to_owned();
                            // Nouveau pour Mago : il passe par l'analyse du projet.
                            db.add(File::new(Cow::Owned(name), FileType::Host, Some(path.clone()), Cow::Owned(contents)))
                        }
                    };
                    if listed.insert(id) {
                        changed.push(id);
                    }
                }
                Msg::Delete(path) => {
                    // Un fichier, ou tout un dossier (supprimé dans l'explorateur de Tenet).
                    let gone: Vec<(FileId, PathBuf)> = match db.get_by_path(&path) {
                        Ok(f) => vec![(f.id, path.clone())],
                        Err(_) => db.files().filter(|f| f.file_type == FileType::Host).filter_map(|f| f.path.as_ref().filter(|p| p.starts_with(&path)).map(|p| (f.id, p.clone()))).collect(),
                    };
                    stamps.remove(&path);
                    edited.remove(&path);
                    for (id, p) in gone {
                        stamps.remove(&p);
                        edited.remove(&p);
                        db.delete(id);
                        readable.remove(&id);
                        if unreadable.remove(&id).is_some() {
                            touched.insert(id);
                        }
                        if listed.insert(id) {
                            changed.push(id);
                        }
                    }
                }
            }
        }
        if changed.is_empty() && touched.is_empty() {
            if !timer {
                send(json!({"done": 0, "analysis": 0}));
            }
            continue;
        }
        let analysis = if changed.is_empty() {
            Ok(())
        } else {
            service.update_database(db.read_only());
            service.analyze_incremental_without_collecting(Some(&changed))
        };
        let analysed = t.elapsed().as_millis() as u64;
        match analysis {
            Ok(()) => report(&service, !changed.is_empty(), &unreadable, touched),
            Err(e) => send(json!({"error": e.to_string()})),
        }
        send(json!({"done": t.elapsed().as_millis() as u64, "analysis": analysed}));
        last_work = Some(Instant::now());
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> File {
        File::new(Cow::Borrowed(b"a.php"), FileType::Host, None, Cow::Owned(text.as_bytes().to_vec()))
    }

    fn span(f: &File, start: u32, end: u32) -> Span {
        Span::new(f.id, mago_span::Position::new(start), mago_span::Position::new(end))
    }

    #[test]
    fn texte_illisible_garde_les_constats_hors_de_la_zone_modifiee() {
        // « strlen( » inséré à l'octet 20 (une ligne de plus).
        let old = "<?php\nfoo();\nbar();\nbaz();\n";
        let new = "<?php\nfoo();\nbar();\nstrlen(\nbaz();\n";
        let (before, after) = (file(old), file(new));
        let errors = syntax_errors(&after);
        assert!(!errors.is_empty() && syntax_errors(&before).is_empty());
        let u = Unreadable::new(&before, after, errors);
        let at = |s: Span| (s.start.offset, s.end.offset);
        // Avant : inchangé ; après : décalé de 8 octets ; autour : allongé ; contre la zone : écarté.
        assert_eq!(u.map(span(&before, 6, 11)).map(at), Some((6, 11)));
        assert_eq!(u.map(span(&before, 21, 25)).map(at), Some((29, 33)));
        assert_eq!(u.map(span(&before, 6, 25)).map(at), Some((6, 33)));
        assert_eq!(u.map(span(&before, 13, 20)), None);
        assert_eq!(u.map(span(&before, 20, 20)), None);
        // Les constats d'un autre fichier ne bougent pas.
        let other = Span::new(FileId::new(b"b.php"), mago_span::Position::new(20), mago_span::Position::new(25));
        assert_eq!(u.map(other), Some(other));
    }
}
