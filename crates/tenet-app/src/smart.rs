//! Complétion qui connaît le code, calculée dans un fil pour que la saisie reste instantanée :
//! membres d'après le type inféré (PHP `->`, `::`), clés d'un tableau lu dans le SQL, chemins
//! d'`include`, arguments nommés (PHP 8) et classes d'autres fichiers, importées à l'insertion.
//! Le dernier résultat sert de cache : la liste se filtre ensuite sans nouveau calcul.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tenet_core::Highlight;
use tenet_core::Language;
use tenet_core::document::Snapshot;
use tenet_core::phptypes::{self, MemberKind};

use crate::comppop::{Kind, Scope};
use crate::editor::CompItem;
use crate::project::ProjectIndex;

/// Ce qu'une proposition importe en s'insérant.
#[derive(Clone, Debug, PartialEq)]
pub enum Import {
    Php { fqn: String },
    Py { module: String, name: String },
    Js { source: String, name: String },
}

/// Le remplacement qui ajoute l'import, en caractères de `src` ; rien s'il est inutile.
pub fn import_edit(lang: Language, src: &str, imp: &Import) -> Option<(std::ops::Range<usize>, String)> {
    use tenet_core::imports;
    let (r, t) = match imp {
        Import::Php { fqn } => {
            if !imports::php_needs_use(src, fqn) {
                return None;
            }
            imports::php_add_use(src, fqn, "")?
        }
        Import::Py { module, name } => imports::py_add_import(src, module, name)?,
        Import::Js { source, name } => imports::js_add_import(lang, src, source, name, false)?,
    };
    let to_char = |b: usize| src[..b.min(src.len())].chars().count();
    Some((to_char(r.start)..to_char(r.end), t))
}

/// Une demande : le texte d'une version, le curseur (caractère).
pub struct Request {
    pub snap: Snapshot,
    pub head: usize,
    pub path: Option<PathBuf>,
    pub root: PathBuf,
    pub index: Option<Arc<ProjectIndex>>,
    pub forced: bool,
}

/// Une réponse : les propositions qui remplacent depuis `anchor` (caractère).
pub struct Reply {
    pub version: u64,
    pub head: usize,
    pub anchor: usize,
    pub items: Vec<CompItem>,
    /// Le contexte décide seul (membres, clés, chemins) : les mots du fichier n'y ont pas
    /// leur place.
    pub exclusive: bool,
    /// Type du receveur, pour l'en-tête de la liste.
    pub receiver: String,
    pub micros: u128,
}

#[derive(Default)]
pub struct Smart {
    tx: Option<Sender<Request>>,
    out: Arc<Mutex<Vec<Reply>>>,
}

/// Noms acceptés récemment (le plus récent à la fin), pour le classement.
static RECENT: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn used(name: &str) {
    let mut r = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    r.retain(|x| x != name);
    r.push(name.to_string());
    if r.len() > 200 {
        r.remove(0);
    }
}

/// Rang d'un nom parmi les récents : 0 = le dernier accepté ; absent : `u32::MAX`.
pub fn recency(name: &str) -> u32 {
    let r = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    r.iter().rev().position(|x| x == name).map_or(u32::MAX, |p| p as u32)
}

impl Smart {
    pub fn request(&mut self, ctx: &egui::Context, req: Request) {
        if self.tx.is_none() {
            let (tx, rx) = channel::<Request>();
            let (out, ctx) = (self.out.clone(), ctx.clone());
            std::thread::Builder::new().name("complétion".into()).spawn(move || worker(rx, out, ctx)).ok();
            self.tx = Some(tx);
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(req);
        }
    }

    pub fn poll(&mut self) -> Vec<Reply> {
        std::mem::take(&mut *self.out.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

fn worker(rx: Receiver<Request>, out: Arc<Mutex<Vec<Reply>>>, ctx: egui::Context) {
    while let Ok(mut req) = rx.recv() {
        // Seule la dernière demande compte : la saisie a continué entre-temps.
        while let Ok(next) = rx.try_recv() {
            req = next;
        }
        let reply = answer(&req);
        out.lock().unwrap_or_else(|e| e.into_inner()).push(reply);
        ctx.request_repaint();
    }
}

/// La réponse à une demande (vide : rien à attendre).
pub(crate) fn answer(req: &Request) -> Reply {
    let started = Instant::now();
    let reply = compute(req).map(|(anchor, items, exclusive, receiver)| Reply { version: req.snap.version, head: req.head, anchor, items, exclusive, receiver, micros: started.elapsed().as_micros() });
    // Une réponse vide compte aussi : elle dit qu'il n'y a rien à attendre.
    reply.unwrap_or(Reply { version: req.snap.version, head: req.head, anchor: usize::MAX, items: Vec::new(), exclusive: false, receiver: String::new(), micros: started.elapsed().as_micros() })
}

type Computed = (usize, Vec<CompItem>, bool, String);

fn compute(req: &Request) -> Option<Computed> {
    let lang = req.snap.language;
    let src = req.snap.rope.to_string();
    let head = req.head.min(req.snap.rope.len_chars());
    let pos = req.snap.rope.char_to_byte(head);
    let to_char = |b: usize| req.snap.rope.byte_to_char(b.min(src.len()));
    let line_start = src[..pos].rfind('\n').map_or(0, |i| i + 1);
    let line = &src[line_start..pos];
    let tree = req.snap.tree.as_ref();
    let empty = ProjectIndex::default();
    let index: &ProjectIndex = req.index.as_deref().unwrap_or(&empty);
    let rel = req.path.as_deref().map(|p| p.strip_prefix(&req.root).unwrap_or(p).to_path_buf());

    if lang == Language::Php {
        // `include '…` : chemins.
        if let Some((partial, dir_based)) = tenet_core::arraykeys::include_context(line) {
            let base = if dir_based { req.path.as_deref().and_then(Path::parent).map(Path::to_path_buf) } else { Some(req.root.clone()) };
            let base = base?;
            let (dir, file_prefix) = match partial.rfind('/') {
                Some(i) => (partial[..i].trim_start_matches('/').to_string(), partial[i + 1..].to_string()),
                None => (String::new(), partial.clone()),
            };
            let items = path_items(&base.join(&dir), &file_prefix, &[".php", ".inc", ".phtml", ".html", ".tpl"]);
            return Some((head - file_prefix.chars().count(), items, true, String::new()));
        }
        // `$row['…` : clés.
        if let Some(tree) = tree
            && let Some((start, keys)) = tenet_core::arraykeys::keys_at(&src, tree, pos)
        {
            let next = src[pos..].chars().next();
            let quote = src[..start].chars().last().filter(|c| *c == '\'' || *c == '"');
            let items = keys
                .into_iter()
                .enumerate()
                .map(|(i, k)| {
                    // Guillemet fermant et crochet ajoutés s'ils manquent.
                    let tail = match (quote, next) {
                        (Some(q), n) if n != Some(q) => format!("{q}]"),
                        _ => String::new(),
                    };
                    CompItem { label: k.clone(), insert: format!("{k}{tail}"), detail: String::new(), highlight: Some(Highlight::String), depth: i as u32, smart: true, kind: Kind::Key, ..Default::default() }
                })
                .collect();
            return Some((to_char(start), items, true, String::new()));
        }
        // `->`, `::` : membres.
        if let Some(c) = phptypes::complete_with(&src, pos, index, tree) {
            let items = c.items.iter().map(|it| member_item(it, index, &src[pos..])).collect();
            return Some((to_char(c.start), items, true, c.receiver));
        }
    }

    // Mot en cours.
    let b = src.as_bytes();
    let mut start = pos;
    while start > 0 && (b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'_' || b[start - 1] >= 0x80) {
        start -= 1;
    }
    while start < pos && !src.is_char_boundary(start) {
        start += 1;
    }
    let prefix = &src[start..pos];
    let before = src[..start].trim_end_matches([' ', '\t']);
    if start > 0 && (b[start - 1] == b'$' || before.ends_with("->") || before.ends_with("::") || before.ends_with('.') && lang != Language::Php) {
        return None;
    }
    let mut items: Vec<CompItem> = Vec::new();

    // Arguments nommés, au début d'un argument d'un appel PHP.
    if lang == Language::Php
        && (prefix.chars().count() >= 1 || req.forced)
        && (before.ends_with('(') || before.ends_with(','))
        && let Some(site) = tenet_core::signature::call_at(lang, &src, pos, "")
    {
        let current = rel.as_ref().and_then(|r| index.files.get(r)).map(|f| &f.phpt);
        if let Some(params) = phptypes::call_params(&src, site.open, index, tree, current) {
            let args = &src[site.open + 1..start];
            for p in params.iter().filter(|p| !p.variadic) {
                if args.contains(&format!("{}:", p.name)) || !p.name.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
                    continue;
                }
                let detail = match (p.ty.is_empty(), p.default.is_empty()) {
                    (false, false) => format!("{} = {}", phptypes::short_type(&p.ty), p.default),
                    (false, true) => phptypes::short_type(&p.ty),
                    (true, false) => format!("= {}", p.default),
                    _ => String::new(),
                };
                items.push(CompItem { label: format!("{}:", p.name), insert: format!("{}: ", p.name), detail, highlight: Some(Highlight::Parameter), smart: true, kind: Kind::Argument, ..Default::default() });
            }
        }
    }

    // Classes d'autres fichiers, importées en s'insérant.
    if prefix.chars().count() >= 2 && prefix.starts_with(|c: char| c.is_uppercase()) || prefix.chars().count() >= 3 && lang == Language::Php {
        class_items(lang, &src, prefix, rel.as_deref(), index, &mut items);
    }
    if items.is_empty() {
        return None;
    }
    Some((to_char(start), items, false, String::new()))
}

fn member_item(it: &phptypes::Item, index: &ProjectIndex, after: &str) -> CompItem {
    let method = it.kind == MemberKind::Method;
    // `(` déjà là (on complète un nom devant un appel) : pas de parenthèses en plus.
    let paren_next = after.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_').starts_with('(');
    let (insert, back) = if method && !paren_next { (format!("{}()", it.name), usize::from(it.has_params)) } else { (it.name.clone(), 0) };
    let highlight = Some(match it.kind {
        MemberKind::Method => Highlight::Method,
        MemberKind::Property => Highlight::Property,
        MemberKind::Constant | MemberKind::Case => Highlight::Constant,
    });
    let kind = match it.kind {
        MemberKind::Method => Kind::Method,
        MemberKind::Property => Kind::Property,
        MemberKind::Constant | MemberKind::Case => Kind::Constant,
    };
    CompItem {
        label: it.name.clone(),
        insert,
        // La classe qui le déclare va dans l'origine, à droite.
        detail: it.ty.clone(),
        kind,
        origin: it.owner.clone(),
        doc: it.doc.clone(),
        faded: it.secondary,
        highlight,
        params: if method { it.params.clone() } else { String::new() },
        back,
        deprecated: it.deprecated,
        depth: it.depth.min(8) + u32::from(it.magic),
        freq: index.ref_count(&it.name),
        smart: true,
        ..Default::default()
    }
}

/// Les entrées d'un dossier qui commencent par `prefix` (dossiers avec `/`).
fn path_items(dir: &Path, prefix: &str, exts: &[&str]) -> Vec<CompItem> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<CompItem> = Vec::new();
    for e in rd.flatten().take(2000) {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !name.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
            continue;
        }
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        if !is_dir && !exts.iter().any(|x| name.ends_with(x)) {
            continue;
        }
        let insert = if is_dir { format!("{name}/") } else { name.clone() };
        let kind = if is_dir { Kind::Folder } else { Kind::File };
        out.push(CompItem { label: insert.clone(), insert, detail: String::new(), highlight: Some(if is_dir { Highlight::Namespace } else { Highlight::String }), depth: u32::from(!is_dir), smart: true, kind, ..Default::default() });
    }
    out.sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| a.label.cmp(&b.label)));
    out.truncate(200);
    out
}

/// Les classes (et pour Python et JavaScript, les fonctions) d'autres fichiers du projet
/// qui commencent par `prefix`, avec l'import qu'elles demandent.
fn class_items(lang: Language, src: &str, prefix: &str, rel: Option<&Path>, index: &ProjectIndex, out: &mut Vec<CompItem>) {
    let lower = prefix.to_ascii_lowercase();
    let mut n = 0;
    match lang {
        Language::Php => {
            let ns = tenet_core::imports::php_file_namespace(src);
            let local = tenet_core::imports::php_local_names(src);
            let mut seen = std::collections::HashSet::new();
            let mut found: Vec<(&PathBuf, &phptypes::Class)> = index.php_type_classes().filter(|(_, c)| c.name.to_ascii_lowercase().starts_with(&lower)).collect();
            found.sort_by(|a, b| a.1.name.len().cmp(&b.1.name.len()).then_with(|| a.1.fqn.cmp(&b.1.fqn)));
            for (path, c) in found {
                if n >= 40 || Some(path.as_path()) == rel || !seen.insert(c.fqn.to_ascii_lowercase()) {
                    continue;
                }
                n += 1;
                let class_ns = c.fqn.rsplit_once('\\').map_or("", |(a, _)| a);
                let needs = !class_ns.eq_ignore_ascii_case(&ns) && !class_ns.is_empty() && !local.contains(&c.name.to_ascii_lowercase());
                let kind = match c.kind {
                    tenet_core::phptypes::ClassKind::Interface => Kind::Interface,
                    tenet_core::phptypes::ClassKind::Trait => Kind::Trait,
                    tenet_core::phptypes::ClassKind::Enum => Kind::Enum,
                    _ => Kind::Class,
                };
                out.push(CompItem {
                    label: c.name.clone(),
                    insert: c.name.clone(),
                    detail: class_ns.to_string(),
                    kind,
                    scope: Scope::Project,
                    origin: file_name(path),
                    place: path.display().to_string(),
                    highlight: Some(Highlight::Type),
                    import: needs.then(|| Import::Php { fqn: c.fqn.clone() }),
                    freq: index.ref_count(&c.name),
                    depth: 3,
                    smart: true,
                    ..Default::default()
                });
            }
        }
        Language::Python | Language::JavaScript | Language::TypeScript | Language::Tsx => {
            let py = lang == Language::Python;
            for s in index.symbols.iter() {
                if n >= 40 {
                    break;
                }
                let top = s.container.is_none() && matches!(s.kind, tenet_core::index::SymbolKind::Class | tenet_core::index::SymbolKind::Function);
                if !top || !s.name.to_ascii_lowercase().starts_with(&lower) || Some(&*s.path) == rel || src.contains(&format!("{} ", s.name)) && defined_here(src, &s.name, py) {
                    continue;
                }
                let ext = s.path.extension().and_then(|e| e.to_str()).unwrap_or("");
                let same_family = if py { matches!(ext, "py" | "pyi") } else { matches!(ext, "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx") };
                if !same_family {
                    continue;
                }
                let import = if py {
                    let m = s.path.with_extension("");
                    let mut parts: Vec<String> = m.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                    if parts.last().is_some_and(|l| l == "__init__") {
                        parts.pop();
                    }
                    Import::Py { module: parts.join("."), name: s.name.to_string() }
                } else {
                    Import::Js { source: js_relative(rel, &s.path), name: s.name.to_string() }
                };
                n += 1;
                let class = s.kind == tenet_core::index::SymbolKind::Class;
                let (hl, kind) = if class { (Highlight::Type, Kind::Class) } else { (Highlight::Function, Kind::Function) };
                out.push(CompItem {
                    label: s.name.to_string(),
                    insert: s.name.to_string(),
                    highlight: Some(hl),
                    import: Some(import),
                    freq: index.ref_count(&s.name),
                    depth: 3,
                    smart: true,
                    kind,
                    scope: Scope::Project,
                    origin: file_name(&s.path),
                    place: s.path.display().to_string(),
                    ..Default::default()
                });
            }
        }
        _ => {}
    }
}

/// Le nom court d'un fichier.
fn file_name(path: &Path) -> String {
    path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Le nom est-il déjà défini ou importé dans le fichier ?
fn defined_here(src: &str, name: &str, py: bool) -> bool {
    let pats: Vec<String> = if py {
        vec![format!("def {name}("), format!("class {name}"), format!("import {name}"), format!(", {name}")]
    } else {
        vec![format!("function {name}("), format!("class {name} "), format!("{{ {name}"), format!(", {name}"), format!("import {name} ")]
    };
    pats.iter().any(|p| src.contains(p.as_str()))
}

/// Le chemin d'import JavaScript de `target` vu depuis le fichier `from` (relatifs à la racine).
pub fn js_relative(from: Option<&Path>, target: &Path) -> String {
    let target = target.with_extension("");
    let from_dir = from.and_then(Path::parent).unwrap_or(Path::new(""));
    let fc: Vec<_> = from_dir.components().collect();
    let tc: Vec<_> = target.components().collect();
    let common = fc.iter().zip(&tc).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = Vec::new();
    for _ in common..fc.len() {
        parts.push("..".into());
    }
    for c in &tc[common..] {
        parts.push(c.as_os_str().to_string_lossy().into_owned());
    }
    let s = parts.join("/");
    if s.starts_with("..") { s } else { format!("./{s}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_paths_are_relative() {
        assert_eq!(js_relative(Some(Path::new("src/app/main.js")), Path::new("src/lib/util.js")), "../lib/util");
        assert_eq!(js_relative(Some(Path::new("main.js")), Path::new("util.js")), "./util");
        assert_eq!(js_relative(Some(Path::new("a/main.js")), Path::new("a/b/c.js")), "./b/c");
    }

    #[test]
    fn member_items_put_the_caret_in_parentheses() {
        let it = phptypes::Item {
            name: "send".into(),
            kind: MemberKind::Method,
            params: "(string $to)".into(),
            has_params: true,
            ty: "bool".into(),
            owner: "mailer".into(),
            depth: 1,
            is_static: false,
            deprecated: false,
            magic: false,
            doc: String::new(),
            secondary: false,
        };
        let c = member_item(&it, &ProjectIndex::default(), ";");
        assert_eq!((c.insert.as_str(), c.back, c.detail.as_str(), c.origin.as_str(), c.kind), ("send()", 1, "bool", "mailer", Kind::Method));
        let c = member_item(&it, &ProjectIndex::default(), "('a')");
        assert_eq!((c.insert.as_str(), c.back), ("send", 0));
    }
}
