//! Infobulle des variables et des constantes (survol, Ctrl + survol, Ctrl-Q) : ce que
//! `tenet_core::quickinfo` trouve dans l'arbre du document, complété par l'index du projet
//! quand la déclaration vit dans un autre fichier (seul ce fichier-là est lu).

use super::*;
use crate::docpop::Quick;
use crate::project::ProjectIndex;
use tenet_core::hierarchy::{Family, Hierarchy, MemberDecl, ProjectTypes};
use tenet_core::quickinfo::{self, Info, Kind, Lookup};
use tenet_core::typeinfer::{Infer, NoTypes};

/// Clé du cache de la dernière infobulle : fichier, version du texte, début du mot survolé,
/// version de l'index.
pub(super) type QuickKey = (Option<PathBuf>, u64, usize, usize);

/// Un fichier analysé, pour y lire une déclaration.
struct Source {
    lang: Language,
    text: String,
    tree: tenet_core::tree_sitter::Tree,
    /// Chemin affiché (relatif au projet).
    rel: String,
}

/// Une constante qui renvoie à une autre : combien de pas suivre au plus.
const FOLLOW: usize = 4;

impl App {
    /// L'infobulle du nom à `pos` dans l'onglet actif, si c'est une variable, un paramètre, une
    /// propriété ou une constante dont on sait quelque chose. Gardée pour le même mot du même
    /// texte : lâcher puis reprendre Ctrl ne recalcule rien.
    pub(super) fn quick_info(&mut self, pos: usize) -> Option<Quick> {
        let index = self.indexer.current();
        let t = self.editor()?;
        if !matches!(t.doc.language, Language::Php | Language::JavaScript | Language::TypeScript | Language::Tsx | Language::Python) {
            return None;
        }
        let word = t.doc.word_at_most(pos, 256)?;
        let key: QuickKey = (t.doc.path.clone(), t.doc.version(), word.start, index.as_ref().map_or(0, |i| Arc::as_ptr(i) as usize));
        if let Some((k, q)) = &self.quick_cache
            && *k == key
        {
            return q.clone();
        }
        let q = self.quick_compute(pos, index.as_deref());
        self.quick_cache = Some((key, q.clone()));
        q
    }

    fn quick_compute(&mut self, pos: usize, index: Option<&ProjectIndex>) -> Option<Quick> {
        let root = self.root.clone();
        let t = self.editor()?;
        let lang = t.doc.language;
        let tree = t.doc.tree()?;
        let text = t.doc.rope.to_string();
        let byte = t.doc.rope.char_to_byte(pos.min(t.doc.rope.len_chars()));
        let rel = t.doc.path.as_deref().map(|p| p.strip_prefix(&root).unwrap_or(p).display().to_string()).unwrap_or_default();
        let here = Source { lang, text, tree, rel };
        let empty = Hierarchy::default();
        let h = index.map_or(&empty, |i| &i.hierarchy);
        let fns = |n: &str| index.and_then(|i| i.function_ret(n));
        let root_node = here.tree.root_node();
        let lookup = match Family::of(lang) {
            Some(family) => quickinfo::at(&Infer::new(lang, here.text.as_bytes(), &ProjectTypes { h, family, fn_ret: &fns }), root_node, byte),
            None => quickinfo::at(&Infer::new(lang, here.text.as_bytes(), &NoTypes), root_node, byte),
        }?;
        let (mut info, source) = self.quick_find(&here, &lookup, index)?;
        // La valeur n'est qu'une autre constante : la sienne, quelques pas au plus.
        let mut next = info.follow.as_deref().cloned();
        for _ in 0..FOLLOW {
            let Some(f) = next.take() else { break };
            let Some((j, _)) = self.quick_find(&here, &f, index) else { break };
            match j.follow {
                Some(g) => next = Some(*g),
                None => info.resolved = j.value,
            }
        }
        let label = kind_label(&info);
        Some(Quick::new(lang, info, label, source))
    }

    /// La déclaration que désigne `lookup` : ce fichier d'abord (modifications non enregistrées
    /// comprises), puis celui que l'index indique. Rend l'information et « fichier:ligne ».
    fn quick_find(&self, here: &Source, lookup: &Lookup, index: Option<&ProjectIndex>) -> Option<(Info, String)> {
        let at = |s: &Source, i: Info| {
            let place = format!("{}:{}", s.rel, i.line + 1);
            (i, place)
        };
        match lookup {
            Lookup::Found(i) => Some(at(here, i.clone())),
            Lookup::Member { class, name } => {
                if let Some(i) = quickinfo::member(here.lang, here.tree.root_node(), here.text.as_bytes(), class, name) {
                    return Some(at(here, i));
                }
                let index = index?;
                let family = Family::of(here.lang)?;
                let h = &index.hierarchy;
                // La classe nommée ou ses ancêtres (voir `Hierarchy::member_decls`).
                for d in h.member_decls(family, class, name, false, None) {
                    let MemberDecl::Field { type_id, .. } = d else { continue };
                    let entry = &h.types[type_id];
                    let Some(src) = self.quick_source(&entry.path) else { continue };
                    if let Some(i) = quickinfo::member(src.lang, src.tree.root_node(), src.text.as_bytes(), &entry.decl.name, name) {
                        return Some(at(&src, i));
                    }
                }
                None
            }
            Lookup::Global { name } => {
                if let Some(i) = quickinfo::global(here.lang, here.tree.root_node(), here.text.as_bytes(), name) {
                    return Some(at(here, i));
                }
                // define() et `const` du projet (PHP) : l'index sait dans quel fichier.
                let index = index?;
                for s in index.lookup(name).into_iter().filter(|s| s.kind == SymbolKind::Constant && *s.name == **name).take(3) {
                    let Some(src) = self.quick_source(&s.path) else { continue };
                    if let Some(i) = quickinfo::global(src.lang, src.tree.root_node(), src.text.as_bytes(), name) {
                        return Some(at(&src, i));
                    }
                }
                None
            }
        }
    }

    /// Un fichier du projet (chemin relatif) : l'onglet ouvert s'il y en a un, sinon le disque.
    fn quick_source(&self, rel: &Path) -> Option<Source> {
        let full = self.root.join(rel);
        let shown = rel.display().to_string();
        for tab in &self.tabs {
            if let Tab::Editor(t) = tab
                && t.doc.path.as_deref() == Some(full.as_path())
            {
                return Some(Source { lang: t.doc.language, text: t.doc.rope.to_string(), tree: t.doc.tree()?, rel: shown });
            }
        }
        // Un fichier énorme (généré, minifié) ne vaut pas l'analyse sur le fil de l'interface.
        if std::fs::metadata(&full).ok()?.len() > 2 << 20 {
            return None;
        }
        let text = std::fs::read_to_string(&full).ok()?;
        let lang = Language::from_path(&full);
        let rope = tenet_core::Rope::from_str(&text);
        let tree = tenet_core::syntax::Syntax::new(lang, &rope)?.tree()?.clone();
        Some(Source { lang, text, tree, rel: shown })
    }
}

/// « Constante de classe · 12 éléments ».
fn kind_label(i: &Info) -> String {
    let k = match i.kind {
        Kind::ClassConstant => t("Constante de classe"),
        Kind::EnumCase => t("Cas d'énumération"),
        Kind::Constant => t("Constante"),
        Kind::Property { is_static: true } => t("Propriété statique"),
        Kind::Property { .. } => t("Propriété"),
        Kind::Variable => t("Variable"),
        Kind::Parameter => t("Paramètre"),
    };
    match i.count {
        Some(1) => format!("{k} · {}", t("1 élément")),
        Some(n) => format!("{k} · {}", tr!("{} éléments", n)),
        None => k.to_string(),
    }
}

impl App {
    /// Le chemin PHP calculé à `pos` dans l'onglet actif (voir `phppaths`).
    pub(super) fn php_path_at(&self, pos: usize) -> Option<crate::phppaths::PathAt> {
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else { return None };
        if t.doc.language != Language::Php || t.doc.simplified.is_some() {
            return None;
        }
        let file = t.doc.path.clone()?;
        let tree = t.doc.tree()?;
        let text = t.doc.rope.to_string();
        let byte = t.doc.rope.char_to_byte(pos.min(t.doc.rope.len_chars()));
        let index = self.indexer.current();
        crate::phppaths::at(&file, &text, &tree, byte, index.as_deref(), &self.root)
    }

    /// Alt-Entrée sur un `require` introuvable dont le fichier a été trouvé ailleurs.
    pub(super) fn php_path_fix(&self) -> Option<tenet_core::intentions::Intention> {
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else { return None };
        if t.doc.language != Language::Php || t.doc.simplified.is_some() {
            return None;
        }
        let file = t.doc.path.clone()?;
        let tree = t.doc.tree()?;
        let text = t.doc.rope.to_string();
        let byte = t.doc.rope.char_to_byte(t.doc.primary().head);
        let index = self.indexer.current();
        crate::phppaths::fix_at(&file, &text, &tree, byte, index.as_deref(), &self.root)
    }

    /// Les `require` / `include` du fichier actif qui mènent à un fichier absent : vérifiés sur
    /// un autre fil, 350 ms après la dernière frappe, et à chaque nouvel index (constantes).
    pub(super) fn poll_paths(&mut self, ctx: &egui::Context) {
        if let Some((path, key, slot)) = &self.path_job {
            let Some(diags) = slot.lock().unwrap().take() else { return };
            let (path, key) = (path.clone(), *key);
            self.path_job = None;
            self.path_checked.insert(path.clone(), key);
            self.put_diags(path, crate::phppaths::SOURCE, diags);
        }
        let index = self.indexer.current();
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else { return };
        let Some(path) = t.doc.path.clone() else { return };
        if t.doc.language != Language::Php || t.doc.simplified.is_some() {
            return;
        }
        let key = (t.doc.version(), index.as_ref().map_or(0, |i| Arc::as_ptr(i) as usize));
        if self.path_checked.get(&path) == Some(&key) {
            return;
        }
        let first = !self.path_checked.contains_key(&path);
        let due = match &self.path_pending {
            Some((p, k, since)) if *p == path && *k == key => since.elapsed() >= Duration::from_millis(350),
            _ => {
                self.path_pending = Some((path.clone(), key, Instant::now()));
                first
            }
        };
        if !due {
            ctx.request_repaint_after(Duration::from_millis(360));
            return;
        }
        self.path_pending = None;
        let slot = crate::phppaths::check_in_background(path.clone(), t.doc.snapshot(), index, self.root.clone());
        self.path_job = Some((path, key, slot));
        ctx.request_repaint_after(Duration::from_millis(50));
    }
}
