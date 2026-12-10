//! Les inspections de tenet (`tenet_core::phpcheck`) dans l'IDE : le fichier affiché est
//! revérifié 150 ms après chaque modification, sur un fil à part ; le projet entier l'est à
//! chaque mise à jour de l'index, fichier par fichier sur tous les cœurs (rayon). Les
//! résultats rejoignent ceux des autres analyseurs (source « tenet »).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use tenet_core::phpcheck::{self, ClassInfo, Decls, FnInfo, Finding, Level, Lookup, key};

use crate::editor::{Diagnostic, Severity};
use crate::i18n::tr;
use crate::project::ProjectIndex;
use tenet_core::index::FileIndex;

pub const SOURCE: &str = "tenet";

/// L'index vu par les inspections ; `live` remplace les déclarations du fichier `skip`
/// (le texte en cours d'édition, pas encore enregistré).
struct View<'a> {
    index: Option<&'a ProjectIndex>,
    skip: Option<&'a Path>,
    live: Option<&'a Decls>,
}

impl Lookup for View<'_> {
    fn functions(&self, k: &str) -> Vec<&FnInfo> {
        let mut v = self.index.map(|i| i.php_functions(k, self.skip)).unwrap_or_default();
        v.extend(self.live.into_iter().flat_map(|d| d.functions.iter().filter(|f| key(&f.name) == k)));
        v
    }
    fn classes(&self, k: &str) -> Vec<&ClassInfo> {
        let mut v = self.index.map(|i| i.php_classes(k, self.skip)).unwrap_or_default();
        v.extend(self.live.into_iter().flat_map(|d| d.classes.iter().filter(|c| key(&c.name) == k)));
        v
    }
    fn in_vendor(&self, k: &str) -> bool {
        k.len() > 3 && self.index.is_some_and(|i| i.vendor.contains(k))
    }
}

fn short(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 60 { format!("{}…", s.chars().take(57).collect::<String>()) } else { s }
}

/// La phrase d'une anomalie, suivie de son code (affiché en pastille).
pub fn message(f: &Finding) -> String {
    let a = |i: usize| f.args.get(i).map(|s| short(s)).unwrap_or_default();
    let m = match f.code {
        "too-few-args" => tr!("`{}` : {} argument(s) donné(s), {} obligatoire(s)", a(0), a(1), a(2)),
        "too-many-args" => tr!("`{}` : {} argument(s) donné(s), {} au plus", a(0), a(1), a(2)),
        "named-arg-unknown" => tr!("`{}` n'a pas de paramètre `{}`", a(0), a(1)),
        "unknown-function" => tr!("Fonction `{}` inconnue", a(0)),
        "unknown-class" => tr!("Classe `{}` introuvable", a(0)),
        "unknown-method" => tr!("Méthode `{}()` inconnue dans `{}`", a(0), a(1)),
        "unknown-constant" => tr!("Constante `{}` inconnue dans `{}`", a(0), a(1)),
        "static-call-instance" => tr!("`{}` n'est pas statique : l'appeler avec :: plante en PHP 8", a(0)),
        "private-access" => tr!("`{}` est privée : inaccessible d'ici", a(0)),
        "protected-access" => tr!("`{}` est protégée : inaccessible d'ici", a(0)),
        "instantiate-abstract" => tr!("`{}` est abstraite (ou une interface) : new impossible", a(0)),
        "abstract-missing" => tr!("`{}` doit écrire les méthodes abstraites héritées : {}", a(0), a(1)),
        "deprecated" => tr!("`{}` est dépréciée", a(0)),
        "assign-in-condition" => tr!("Affectation dans la condition : `{}` (vouliez-vous == ?)", a(0)),
        "duplicate-key" => tr!("Clé {} en double : la valeur précédente est perdue", a(0)),
        "duplicate-case" => tr!("case {} en double : jamais atteint", a(0)),
        "self-compare" => tr!("Expression comparée à elle-même : `{}`", a(0)),
        "optional-before-required" => tr!("Paramètre `{}` optionnel avant un obligatoire : sa valeur par défaut ne sert jamais", a(0)),
        "unchecked-db-row" => tr!("`{}` vaut false quand db::row() ne trouve aucune ligne : `{}` est lu sans vérification (ajoutez `if (!{}) …` avant)", a(0), a(1), a(0)),
        "unreachable" => tr!("Code jamais exécuté : il suit un `{}`", a(0)),
        "unused-private" => tr!("`{}` est privée et la classe ne s'en sert jamais : à supprimer ?", a(0)),
        "loose-numeric-string" => tr!("`{}` compare {} comme un nombre ('0123' == '123', '1e3' == '1000') : utilisez `===`", a(1), a(0)),
        "sql-injection" => tr!("Injection SQL possible : `{}` vient de la requête HTTP et entre dans le SQL sans db::esc() ni (int)", a(0)),
        "xss" => tr!("Faille XSS : `{}` vient de la requête HTTP et est affiché sans htmlspecialchars()", a(0)),
        "command-injection" => tr!("Injection de commande : `{}` vient de la requête HTTP ; passez-le par escapeshellarg()", a(0)),
        "path-injection" => tr!("Chemin de fichier venu de la requête HTTP (`{}`) : « ../ » permet d'en sortir ; basename() ou une liste de valeurs permises", a(0)),
        "code-injection" => tr!("eval() d'une donnée de la requête HTTP (`{}`)", a(0)),
        other => other.to_string(),
    };
    format!("{m} [{}]", f.code)
}

/// Les anomalies en diagnostics (lignes, colonnes en caractères).
fn diagnostics(found: &[Finding], text: &str) -> Vec<Diagnostic> {
    let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let pos = |b: usize| {
        let b = b.min(text.len());
        let line = starts.partition_point(|&s| s <= b) - 1;
        (line, text.get(starts[line]..b).map_or(0, |t| t.chars().count()))
    };
    found
        .iter()
        .map(|f| {
            let (line, col) = pos(f.range.start);
            let (end_line, end_col) = pos(f.range.end.max(f.range.start + 1));
            let severity = match f.level {
                Level::Error => Severity::Error,
                Level::Warning => Severity::Warning,
                Level::Info => Severity::Info,
            };
            Diagnostic { line, col, end_line, end_col, severity, message: message(f), source: SOURCE }
        })
        .collect()
}

enum Msg {
    File(PathBuf, (u64, usize), Vec<Diagnostic>),
    Sweep(Swept, Vec<(PathBuf, Vec<Diagnostic>)>),
}

/// L'index avec lequel le projet a été balayé (référence faible : son adresse ne peut pas
/// resservir), et l'analyse de chaque fichier (partagée avec l'index, rien n'est copié) pour
/// savoir ce qui a changé depuis.
struct Swept {
    index: std::sync::Weak<ProjectIndex>,
    files: HashMap<PathBuf, Arc<FileIndex>>,
    vendor: Arc<String>,
}

/// Les déclarations PHP d'un fichier telles que les vérifications les voient : sans les numéros
/// de ligne (jamais lus par phpcheck), qu'une ligne ajoutée plus haut décale.
fn decl_shape(d: &Decls) -> Decls {
    let mut d = d.clone();
    for c in &mut d.classes {
        c.line = 0;
        for m in &mut c.methods {
            m.f.line = 0;
        }
    }
    for f in &mut d.functions {
        f.line = 0;
    }
    d
}

/// Les fichiers PHP à revérifier quand l'index passe de `prev` à `ix`. Le résultat d'un fichier
/// dépend de son texte et des déclarations PHP de tout le projet : tant que celles-ci ne
/// changent pas (enregistrement d'un fichier sans toucher ses signatures), seuls les fichiers
/// modifiés sont à revérifier ; sinon, tout le projet (None). Aussi : les fichiers disparus.
fn changed_files(prev: &Swept, ix: &ProjectIndex) -> Option<(Vec<PathBuf>, Vec<PathBuf>)> {
    if !Arc::ptr_eq(&prev.vendor, &ix.vendor) && *prev.vendor != *ix.vendor {
        return None;
    }
    let php = |p: &Path| p.extension().is_some_and(|e| e == "php");
    let has_decls = |f: &FileIndex| !f.php.classes.is_empty() || !f.php.functions.is_empty();
    let mut changed = Vec::new();
    for (p, f) in &ix.files {
        match prev.files.get(p) {
            Some(old) if Arc::ptr_eq(old, f) => {}
            Some(old) => {
                if old.php != f.php && decl_shape(&old.php) != decl_shape(&f.php) {
                    return None;
                }
                if php(p) {
                    changed.push(p.clone());
                }
            }
            None => {
                if has_decls(f) {
                    return None;
                }
                if php(p) {
                    changed.push(p.clone());
                }
            }
        }
    }
    let mut gone = Vec::new();
    for (p, old) in &prev.files {
        if !ix.files.contains_key(p) {
            if has_decls(old) {
                return None;
            }
            gone.push(p.clone());
        }
    }
    Some((changed, gone))
}

pub struct Inspector {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    /// Fichier vérifié : version du texte, et index (adresse) avec lequel il l'a été.
    pub checked: HashMap<PathBuf, (u64, usize)>,
    pending: Option<(PathBuf, (u64, usize), Instant)>,
    file_running: bool,
    sweep_running: bool,
    /// L'index dont le projet a été balayé.
    swept: Option<Swept>,
}

impl Default for Inspector {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { tx, rx, checked: HashMap::new(), pending: None, file_running: false, sweep_running: false, swept: None }
    }
}

/// Ce que l'app reçoit : (fichier, diagnostics, vient du balayage du projet).
pub type Update = (PathBuf, Vec<Diagnostic>, bool);

impl Inspector {
    /// À chaque image : résultats arrivés, balayage du projet si l'index a changé, et
    /// vérification du fichier affiché (`active` : chemin, version, arbre, texte) quand il a
    /// changé depuis 150 ms.
    pub fn poll(&mut self, ctx: &egui::Context, root: &Path, index: Option<Arc<ProjectIndex>>, active: Option<(&Path, u64, &tenet_core::Document)>) -> Vec<Update> {
        let mut out = Vec::new();
        for m in self.rx.try_iter() {
            match m {
                Msg::File(p, v, d) => {
                    self.file_running = false;
                    self.checked.insert(p.clone(), v);
                    out.push((p, d, false));
                }
                Msg::Sweep(swept, all) => {
                    self.sweep_running = false;
                    self.swept = Some(swept);
                    out.extend(all.into_iter().map(|(p, d)| (p, d, true)));
                }
            }
        }
        // Le projet entier, sur tous les cœurs.
        if let Some(ix) = index.clone()
            && !self.sweep_running
            && self.swept.as_ref().is_none_or(|s| s.index.as_ptr() != Arc::as_ptr(&ix))
        {
            self.sweep_running = true;
            // Après un enregistrement qui ne change aucune déclaration : les fichiers modifiés
            // seulement (un balayage complet coûte des secondes de processeur).
            let only = self.swept.as_ref().and_then(|prev| changed_files(prev, &ix));
            let (tx, ctx, root) = (self.tx.clone(), ctx.clone(), root.to_path_buf());
            std::thread::Builder::new()
                .name("tenet-inspect".into())
                .spawn(move || {
                    let started = Instant::now();
                    let (rels, gone): (Vec<&PathBuf>, Vec<PathBuf>) = match &only {
                        Some((changed, gone)) => (changed.iter().collect(), gone.clone()),
                        None => (ix.files.keys().filter(|p| p.extension().is_some_and(|e| e == "php")).collect(), Vec::new()),
                    };
                    let abs: Vec<PathBuf> = rels.iter().map(|r| root.join(r)).collect();
                    let view = View { index: Some(&ix), skip: None, live: None };
                    let found = phpcheck::check_all(&abs, &view);
                    let mut by: HashMap<usize, Vec<Finding>> = found.into_iter().collect();
                    let all = abs
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let f = by.remove(&i).unwrap_or_default();
                            let d = if f.is_empty() { Vec::new() } else { diagnostics(&f, &std::fs::read_to_string(p).unwrap_or_default()) };
                            (p.clone(), d)
                        })
                        .chain(gone.iter().map(|r| (root.join(r), Vec::new())))
                        .collect();
                    if crate::prof::enabled() {
                        crate::prof::log(&format!("inspections : {} fichiers vérifiés ({}) en {:.0} ms", abs.len(), if only.is_some() { "modifiés" } else { "tout le projet" }, started.elapsed().as_secs_f64() * 1000.0));
                    }
                    let swept = Swept { index: Arc::downgrade(&ix), files: ix.files.clone(), vendor: ix.vendor.clone() };
                    let _ = tx.send(Msg::Sweep(swept, all));
                    ctx.request_repaint();
                })
                .ok();
        }
        // Le fichier affiché, avec son texte non enregistré.
        if let Some((path, version, doc)) = active {
            // Sans index du projet, toutes les classes paraîtraient inconnues : on l'attend. Un
            // nouvel index (fichier ajouté, indexation finie) fait revérifier le fichier.
            let Some(ix) = index.as_ref() else { return out };
            let version = (version, Arc::as_ptr(ix) as usize);
            if self.checked.get(path) == Some(&version) || self.file_running {
                return out;
            }
            let due = match &self.pending {
                Some((p, v, since)) if p == path && *v == version => since.elapsed() >= Duration::from_millis(150),
                _ => {
                    self.pending = Some((path.to_path_buf(), version, Instant::now()));
                    !self.checked.contains_key(path)
                }
            };
            if !due {
                ctx.request_repaint_after(Duration::from_millis(160));
                return out;
            }
            self.pending = None;
            let Some(tree) = doc.tree() else { return out };
            self.file_running = true;
            let text = doc.rope.to_string();
            let (tx, ctx, path, rel) = (self.tx.clone(), ctx.clone(), path.to_path_buf(), path.strip_prefix(root).unwrap_or(path).to_path_buf());
            std::thread::spawn(move || {
                let live = phpcheck::declarations(tree.root_node(), text.as_bytes());
                let view = View { index: index.as_deref(), skip: Some(&rel), live: Some(&live) };
                let found = phpcheck::check(tree.root_node(), text.as_bytes(), &view);
                let _ = tx.send(Msg::File(path, version, diagnostics(&found, &text)));
                ctx.request_repaint();
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Après un enregistrement qui ne change aucune déclaration PHP, seuls les fichiers modifiés
    /// sont revérifiés ; une déclaration changée (ou un fichier qui en déclare, ajouté ou
    /// supprimé) fait revérifier tout le projet.
    #[test]
    fn sweep_only_changed_files_when_declarations_unchanged() {
        let decl = |line: usize, min: usize| FileIndex { php: Decls { functions: vec![FnInfo { name: "f".into(), min, line, ..Default::default() }], classes: Vec::new() }, ..Default::default() };
        let version = |files: &[(&str, Arc<FileIndex>)]| {
            let mut ix = ProjectIndex::default();
            ix.files = files.iter().map(|(p, f)| (PathBuf::from(p), f.clone())).collect();
            Arc::new(ix)
        };
        let (a, b) = (Arc::new(decl(3, 1)), Arc::new(FileIndex::default()));
        let v1 = version(&[("a.php", a.clone()), ("b.php", b.clone()), ("c.js", Arc::new(FileIndex::default()))]);
        let prev = Swept { index: Arc::downgrade(&v1), files: v1.files.clone(), vendor: v1.vendor.clone() };
        // a.php décalé d'une ligne, b.php enregistré, c.js supprimé : pas de déclaration changée.
        let v2 = version(&[("a.php", Arc::new(decl(4, 1))), ("b.php", Arc::new(FileIndex::default()))]);
        let (mut changed, gone) = changed_files(&prev, &v2).expect("seulement les fichiers modifiés");
        changed.sort();
        assert_eq!(changed, [PathBuf::from("a.php"), PathBuf::from("b.php")]);
        assert_eq!(gone, [PathBuf::from("c.js")]);
        // Le nombre d'arguments obligatoires de f() change : tout le projet.
        let v3 = version(&[("a.php", Arc::new(decl(3, 2))), ("b.php", b.clone())]);
        assert!(changed_files(&prev, &v3).is_none());
        // Un nouveau fichier qui déclare : tout le projet.
        let v4 = version(&[("a.php", a), ("b.php", b), ("d.php", Arc::new(decl(1, 0)))]);
        assert!(changed_files(&prev, &v4).is_none());
    }
}
