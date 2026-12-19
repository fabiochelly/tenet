//! Les chemins calculés en PHP (`tenet_core::phppath`) dans l'IDE : la bulle du survol, le
//! Ctrl-clic qui ouvre le fichier d'un `require`, l'avertissement d'un `require` / `include` qui
//! mène à un fichier absent (avec le bon chemin proposé) et sa correction par Alt-Entrée.
//!
//! Les constantes d'autres fichiers (`define('ROOT', dirname(__DIR__))` dans un bootstrap) sont
//! trouvées par l'index du projet et évaluées dans leur propre fichier.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tenet_core::phppath::{self, Ctx, Hit};
use tenet_core::Language;
use tenet_core::index::SymbolKind;

use crate::editor::{Diagnostic, Severity};
use crate::i18n::tr;
use crate::project::ProjectIndex;

/// La source des avertissements de chemins (une liste à part de celle des inspections, qu'elle
/// ne remplace pas).
pub const SOURCE: &str = "chemins";
/// Le code de l'avertissement.
pub const CODE: &str = "missing-include";
/// L'action d'Alt-Entrée.
pub const FIX: &str = "Corriger le chemin du fichier";

/// La valeur d'une constante du projet déclarée dans un autre fichier, évaluée dans celui-ci
/// (un pas : ses propres constantes externes ne sont pas suivies).
pub fn project_const(index: Option<&ProjectIndex>, root: &Path, name: &str) -> Option<String> {
    let index = index?;
    for s in index.lookup(name).into_iter().filter(|s| s.kind == SymbolKind::Constant && *s.name == *name).take(3) {
        let file = root.join(&s.path);
        let Ok(meta) = std::fs::metadata(&file) else { continue };
        if meta.len() > 2 << 20 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let mut parser = tenet_core::tree_sitter::Parser::new();
        if parser.set_language(&tenet_core::syntax::php_language()).is_err() {
            return None;
        }
        let Some(tree) = parser.parse(&text, None) else { continue };
        let none = |_: &str| None;
        let cx = Ctx { src: text.as_bytes(), file: &file, consts: &none };
        if let Some(e) = phppath::constant_value(tree.root_node(), name, &cx) {
            return Some(e.value);
        }
    }
    None
}

/// Le chemin sous le curseur, résolu sur le disque.
#[derive(Clone, Debug)]
pub struct PathAt {
    pub hit: Hit,
    pub path: PathBuf,
    pub exists: bool,
    pub is_dir: bool,
    /// Introuvable : le même fichier trouvé ailleurs, et l'expression qui y mène.
    pub fix: Option<(PathBuf, String)>,
}

/// Le chemin calculé à `byte` dans un fichier PHP (texte et arbre de l'onglet).
pub fn at(file: &Path, text: &str, tree: &tenet_core::tree_sitter::Tree, byte: usize, index: Option<&ProjectIndex>, root: &Path) -> Option<PathAt> {
    let consts = |n: &str| project_const(index, root, n);
    let cx = Ctx { src: text.as_bytes(), file, consts: &consts };
    let hit = phppath::at(tree.root_node(), byte, &cx)?;
    let path = phppath::resolved(&hit, file);
    let (exists, is_dir) = match std::fs::metadata(&path) {
        Ok(m) => (true, m.is_dir()),
        Err(_) => (false, false),
    };
    let fix = (!exists).then(|| phppath::suggest(file, &path, &|p| p.is_file())).flatten();
    Some(PathAt { hit, path, exists, is_dir, fix })
}

/// Un chemin montré : relatif au projet s'il y est.
pub fn shown(p: &Path, root: &Path) -> String {
    p.strip_prefix(root).map(|r| r.display().to_string()).unwrap_or_else(|_| p.display().to_string())
}

/// Les avertissements des `require` / `include` qui mènent à un fichier absent.
pub fn diagnostics(file: &Path, text: &str, tree: &tenet_core::tree_sitter::Tree, index: Option<&ProjectIndex>, root: &Path) -> Vec<Diagnostic> {
    let consts = |n: &str| project_const(index, root, n);
    let cx = Ctx { src: text.as_bytes(), file, consts: &consts };
    let rope = tenet_core::Rope::from_str(text);
    let pos = |b: usize| {
        let c = rope.byte_to_char(b.min(text.len()));
        let line = rope.char_to_line(c);
        (line, c - rope.line_to_char(line))
    };
    phppath::missing_includes(tree.root_node(), &cx, &|p| p.is_file())
        .into_iter()
        .map(|m| {
            let (line, col) = pos(m.range.start);
            let (end_line, end_col) = pos(m.range.end);
            let mut message = tr!("Fichier introuvable : {}", shown(&m.path, root));
            message.push_str(&format!(" [{CODE}]"));
            if let Some((found, expr)) = &m.fix {
                message.push_str(&format!("\n→ {}", tr!("trouvé : {} ({})", shown(found, root), expr)));
            }
            Diagnostic { line, col, end_line, end_col, severity: Severity::Warning, message, source: SOURCE, related: Vec::new() }
        })
        .collect()
}

/// La correction d'Alt-Entrée : remplacer le chemin introuvable sous `byte` par celui trouvé.
pub fn fix_at(file: &Path, text: &str, tree: &tenet_core::tree_sitter::Tree, byte: usize, index: Option<&ProjectIndex>, root: &Path) -> Option<tenet_core::intentions::Intention> {
    let consts = |n: &str| project_const(index, root, n);
    let cx = Ctx { src: text.as_bytes(), file, consts: &consts };
    let line_of = |b: usize| text[..b.min(text.len())].matches('\n').count();
    let here = line_of(byte);
    let m = phppath::missing_includes(tree.root_node(), &cx, &|p| p.is_file()).into_iter().find(|m| line_of(m.range.start) <= here && here <= line_of(m.range.end))?;
    let (_, expr) = m.fix?;
    Some(tenet_core::intentions::Intention { title: FIX, edits: vec![(m.range, expr)], caret: None })
}

/// La vérification d'un fichier, sur un autre fil (constantes du projet lues sur le disque).
pub type Slot = Arc<Mutex<Option<Vec<Diagnostic>>>>;

pub fn check_in_background(file: PathBuf, snap: tenet_core::document::Snapshot, index: Option<Arc<ProjectIndex>>, root: PathBuf) -> Slot {
    let slot: Slot = Arc::default();
    let out = slot.clone();
    std::thread::spawn(move || {
        let d = match (&snap.tree, snap.language) {
            (Some(tree), Language::Php) => diagnostics(&file, &snap.rope.to_string(), tree, index.as_deref(), &root),
            _ => Vec::new(),
        };
        *out.lock().unwrap() = Some(d);
    });
    slot
}

/// Ce que la bulle montre d'un chemin calculé, prêt à dessiner.
#[derive(Clone, Debug)]
pub struct PathView {
    /// Le chemin (relatif au projet s'il y est).
    pub path: String,
    /// « Fichier », « Dossier », « Introuvable ».
    pub status: String,
    pub missing: bool,
    /// Introuvable : le fichier trouvé ailleurs et l'expression qui y mène.
    pub fix: Option<(String, String)>,
    /// Une précision (chemin relatif d'un `require`, résolu depuis le dossier du fichier).
    pub note: Option<String>,
}

impl PathView {
    pub fn new(p: &PathAt, root: &Path) -> Self {
        use crate::i18n::t;
        let status = if !p.exists {
            t("Introuvable")
        } else if p.is_dir {
            t("Dossier")
        } else if p.hit.include {
            t("Fichier · Ctrl-clic pour l'ouvrir")
        } else {
            t("Fichier")
        };
        let note = (!p.hit.anchored).then(|| t("Chemin relatif : résolu ici depuis le dossier du fichier ; PHP cherche d'abord dans l'include_path et le dossier courant.").to_string());
        Self { path: shown(&p.path, root), status: status.to_string(), missing: !p.exists, fix: p.fix.as_ref().map(|(f, e)| (shown(f, root), e.clone())), note }
    }
}
