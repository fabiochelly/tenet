//! Navigation dans le code, à la manière d'IntelliJ : marques d'héritage de la gouttière,
//! aller à l'implémentation (Ctrl-Alt-B), à la méthode parente (Ctrl-Alt-U), à la
//! déclaration du type (Ctrl-Maj-B), et la petite liste des cibles quand il y en a plusieurs.
//! La logique (hiérarchie, inférence de types) est dans `tenet_core::hierarchy` et
//! `tenet_core::typeinfer`.

use super::*;
use tenet_core::constdecl::ConstDecl;
use tenet_core::hierarchy::{Family, Hierarchy, Item, Mark, MemberDecl, MethodTarget, ProjectTypes, TypeKind};
use tenet_core::typeinfer::{Infer, Sym};

/// Ce que la navigation garde par onglet.
#[derive(Default)]
pub(super) struct TabNav {
    /// Marques d'héritage : (version du document, index du projet, marques de la gouttière).
    pub inherit: (u64, usize, Arc<Vec<crate::editor::GutterMark>>),
    /// Gros fichier : les lignes dont les marques ont été calculées (voir
    /// `Document::outline_band`) ; None : tout le fichier.
    pub inherit_band: Option<Range<usize>>,
    /// Les mêmes, telles que la hiérarchie les donne (cibles des clics).
    pub marks: Arc<Vec<Mark>>,
    /// Les déclarations (classe ?, nom, ligne, classe contenante) dont viennent les marques :
    /// mêmes noms dans le même ordre, les marques ne font que suivre les lignes.
    pub inherit_items: Vec<(bool, String, usize, Option<String>)>,
    /// Durée du dernier calcul des marques, en µs.
    pub us: u64,
    /// Le calcul des marques en cours sur un autre fil (voir `update_inherit`).
    pub inherit_job: Option<InheritJob>,
    /// Nombres d'usages précis du fichier : (index du projet, fichier, (classe, nom) → nombre).
    pub counts: (usize, Option<PathBuf>, Arc<HashMap<(Option<String>, String), u32>>),
    /// Le calcul en cours : (index du projet, résultat, arrêt). Remplacé (nouvel index) ou
    /// lâché (onglet fermé), il s'arrête : des calculs abandonnés ne tournent plus pour rien.
    pub counts_job: Option<(usize, Arc<Mutex<Option<HashMap<(Option<String>, String), u32>>>>, StopOnDrop)>,
    /// Les mêmes par ligne, pour la version du document : (version, index, ligne → nombre).
    pub chips: (u64, usize, Arc<HashMap<usize, u32>>),
    /// Comme `inherit_band`, pour `chips`.
    pub chips_band: Option<Range<usize>>,
    /// Ce sur quoi la liste des déclarations inutilisées a été calculée (compteurs, version,
    /// marques d'héritage, index) : elle n'est refaite que si l'un d'eux change.
    pub unused_key: (usize, u64, usize, usize),
    /// Les lignes des commentaires `noinspection` (numéro, texte) quand la liste des
    /// déclarations inutilisées a été donnée : la même liste avec les mêmes commentaires ne
    /// se refiltre pas (voir `update_unused`).
    pub unused_comments: Vec<(usize, String)>,
}

/// Des marques d'héritage calculées sur un autre fil, pour ces déclarations.
pub(super) struct InheritJob {
    version: u64,
    ptr: usize,
    band: Option<Range<usize>>,
    items: Vec<(bool, String, usize, Option<String>)>,
    slot: Arc<Mutex<Option<(Vec<Mark>, Vec<crate::editor::GutterMark>, u64)>>>,
}

/// Les lignes qui contiennent `noinspection` (numéro, texte), lues morceau par morceau dans le
/// texte (sans le copier en entier) : un mot coupé entre deux morceaux est cherché dans leur
/// jointure.
fn noinspection_lines(rope: &tenet_core::Rope) -> Vec<(usize, String)> {
    const WORD: &[u8] = b"noinspection";
    static FINDER: std::sync::LazyLock<memchr::memmem::Finder<'static>> = std::sync::LazyLock::new(|| memchr::memmem::Finder::new(WORD));
    let mut hits: Vec<usize> = Vec::new();
    let mut base = 0;
    // La fin du morceau précédent (moins d'un mot), pour les mots à cheval.
    let mut carry: Vec<u8> = Vec::new();
    for chunk in rope.chunks() {
        let bytes = chunk.as_bytes();
        if !carry.is_empty() {
            let mut joint = std::mem::take(&mut carry);
            let from = base - joint.len();
            joint.extend_from_slice(&bytes[..bytes.len().min(WORD.len() - 1)]);
            if let Some(k) = FINDER.find(&joint) {
                hits.push(from + k);
            }
        }
        hits.extend(FINDER.find_iter(bytes).map(|k| base + k));
        carry.extend_from_slice(&bytes[bytes.len().saturating_sub(WORD.len() - 1)..]);
        base += bytes.len();
    }
    let mut out: Vec<(usize, String)> = Vec::new();
    for b in hits {
        let line = rope.byte_to_line(b);
        if out.last().is_none_or(|l| l.0 != line) {
            out.push((line, rope.line(line).to_string()));
        }
    }
    out
}

/// Les marques d'héritage calculées sur les déclarations `old`, pour `new` : None si les
/// déclarations ont changé (noms, ordre, classes) ; Some(None) si rien n'a bougé ; sinon les
/// marques sur leurs nouvelles lignes (chacune vient d'une déclaration, dans l'ordre).
fn follow_lines(old: &[(bool, String, usize, Option<String>)], new: &[(bool, String, usize, Option<String>)], marks: &[Mark]) -> Option<Option<Vec<Mark>>> {
    if old.len() != new.len() || old.iter().zip(new).any(|(a, b)| a.0 != b.0 || a.1 != b.1 || a.3 != b.3) {
        return None;
    }
    if old.iter().zip(new).all(|(a, b)| a.2 == b.2) {
        return Some(None);
    }
    let mut out = Vec::with_capacity(marks.len());
    let mut j = 0;
    for mk in marks {
        let from = |it: &(bool, String, usize, Option<String>)| {
            it.2 == mk.line
                && if it.0 { mk.member.is_none() && mk.class == it.1 } else { mk.member.as_deref() == Some(it.1.as_str()) && it.3.as_deref() == Some(mk.class.as_str()) }
        };
        while j < old.len() && !from(&old[j]) {
            j += 1;
        }
        let it = new.get(j)?;
        out.push(Mark { line: it.2, ..mk.clone() });
        j += 1;
    }
    Some(Some(out))
}

/// Deux listes de diagnostics identiques (positions, gravité, message, source).
fn same_diags(a: &[Diagnostic], b: &[Diagnostic]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x.line, x.col, x.end_line, x.end_col, x.severity, x.source, &x.message) == (y.line, y.col, y.end_line, y.end_col, y.severity, y.source, &y.message) && x.related == y.related)
}

/// Le code d'inspection d'une déclaration jamais utilisée, celui d'IntelliJ : le commentaire
/// `@noinspection PhpUnused` (ou `noinspection JSUnusedGlobalSymbols`) déjà écrit pour
/// IntelliJ la fait taire ici aussi.
pub(crate) fn unused_code(lang: Language) -> Option<&'static str> {
    match lang {
        Language::Php => Some("PhpUnused"),
        Language::JavaScript | Language::TypeScript | Language::Tsx => Some("JSUnusedGlobalSymbols"),
        _ => None,
    }
}

/// La colonne (en caractères) du nom déclaré sur la ligne : après `function` s'il y est.
fn name_col(line: &str, name: &str) -> Option<usize> {
    let from = line.find("function").map_or(0, |i| i + "function".len());
    let at = line[from..].match_indices(name).map(|(i, _)| from + i).find(|&i| {
        let before = line[..i].chars().next_back();
        let after = line[i + name.len()..].chars().next();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$') && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
    })?;
    Some(line[..at].chars().count())
}

/// Les éléments de la structure qui touchent `band` (tout, sans bande), depuis la dernière
/// déclaration de premier niveau qui la précède : leurs classes englobantes restent connues.
pub(super) fn banded(outline: &[tenet_core::outline::OutlineItem], band: Option<Range<usize>>) -> &[tenet_core::outline::OutlineItem] {
    let Some(band) = band else { return outline };
    let mut a = outline.partition_point(|i| i.line < band.start);
    while a > 0 && outline[a].depth > 0 {
        a -= 1;
    }
    let b = outline.partition_point(|i| i.line < band.end).max(a);
    &outline[a..b]
}

/// Un drapeau d'arrêt levé quand on le lâche.
#[derive(Default)]
pub(super) struct StopOnDrop(pub Arc<std::sync::atomic::AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Une cible de navigation (méthode, classe), dans la liste de choix.
#[derive(Clone, Debug)]
pub(super) struct Target {
    pub label: String,
    pub detail: String,
    pub path: PathBuf,
    pub line: usize,
    /// Le nom à viser sur la ligne.
    pub name: String,
    pub icon: Icon,
}

pub(super) enum TargetsOutcome {
    None,
    Close,
    Open(usize),
}

/// Les déclarations d'une structure de fichier, avec leur classe contenante.
pub(super) fn outline_items(outline: &[tenet_core::outline::OutlineItem]) -> Vec<(bool, String, usize, Option<String>)> {
    let mut out = Vec::with_capacity(outline.len());
    let mut classes: Vec<(String, usize)> = Vec::new();
    for it in outline {
        while classes.last().is_some_and(|(_, d)| *d >= it.depth) {
            classes.pop();
        }
        let container = classes.last().map(|(n, _)| n.clone());
        match it.kind {
            ItemKind::Class => {
                out.push((true, it.name.clone(), it.line, None));
                classes.push((it.name.clone(), it.depth));
            }
            ItemKind::Method => out.push((false, it.name.clone(), it.line, container)),
            ItemKind::Function | ItemKind::Selector | ItemKind::AtRule => {}
        }
    }
    out
}

fn type_icon(h: &Hierarchy, id: usize) -> Icon {
    let d = &h.types[id].decl;
    match d.kind {
        TypeKind::Interface => Icon::IjInterface,
        TypeKind::Enum => Icon::IjEnum,
        _ if d.is_abstract => Icon::IjClassAbstract,
        _ => Icon::IjClass,
    }
}

impl App {
    /// Recalcule les marques d'héritage de l'onglet actif quand le document ou l'index change.
    ///
    /// Les marques d'une nouvelle liste de déclarations (onglet affiché, fichier enregistré :
    /// nouvel index) se calculent sur un autre fil (une recherche dans la hiérarchie par
    /// déclaration, 18,7 millions d'instructions sur les plus gros fichiers de crmchelly, soit
    /// 5 ms d'image à chaque Ctrl-S) ; les précédentes, qui suivent les lignes, restent en
    /// attendant.
    pub(super) fn update_inherit(&mut self, ctx: &egui::Context) {
        let Some(index) = self.indexer.current() else { return };
        let ptr = index.generation as usize;
        let root = self.root.clone();
        let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) else { return };
        let arrived = t.nav.inherit_job.as_ref().and_then(|j| j.slot.lock().unwrap().take());
        if let Some((marks, gutter, us)) = arrived
            && let Some(job) = t.nav.inherit_job.take()
        {
            t.nav.inherit = (job.version, job.ptr, Arc::new(gutter));
            t.nav.inherit_items = job.items;
            t.nav.inherit_band = job.band;
            t.nav.marks = Arc::new(marks);
            t.nav.us = us;
        }
        let band = t.doc.outline_band();
        if t.nav.inherit.0 == t.doc.outline_key() && t.nav.inherit.1 == ptr && t.nav.inherit_band == band {
            return;
        }
        // Gros fichier : sa structure arrive d'un autre fil ; les marques attendent.
        t.doc.outline();
        if t.doc.outline_pending() {
            return;
        }
        let version = t.doc.outline_key();
        let Some(family) = Family::of(t.doc.language) else {
            t.nav.inherit = (version, ptr, Default::default());
            return;
        };
        let rel = t.doc.path.as_ref().and_then(|p| p.strip_prefix(&root).ok()).map(Path::to_path_buf);
        let items = outline_items(banded(t.doc.outline(), band.clone()));
        // Les mêmes déclarations (une frappe dans un corps de méthode, presque toujours) : les
        // marques ne dépendent que des noms et de l'index, elles suivent les lignes. Les
        // recalculer coûte une recherche dans la hiérarchie par déclaration.
        if t.nav.inherit.1 == ptr
            && t.nav.inherit_band == band
            && let Some(moved) = follow_lines(&t.nav.inherit_items, &items, &t.nav.marks)
        {
            if let Some(marks) = moved {
                let gutter = t.nav.inherit.2.iter().zip(&marks).map(|(g, mk)| crate::editor::GutterMark { line: mk.line, ..g.clone() }).collect();
                t.nav.inherit.2 = Arc::new(gutter);
                t.nav.marks = Arc::new(marks);
            }
            t.nav.inherit.0 = version;
            t.nav.inherit_items = items;
            return;
        }
        // Déjà en route pour ces déclarations.
        if t.nav.inherit_job.as_ref().is_some_and(|j| j.version == version && j.ptr == ptr && j.band == band) {
            return;
        }
        let slot: Arc<Mutex<Option<(Vec<Mark>, Vec<crate::editor::GutterMark>, u64)>>> = Default::default();
        let (out, ctx, job_items) = (slot.clone(), ctx.clone(), items.clone());
        let spawned = std::thread::Builder::new().name("tenet-inherit".into()).spawn(move || {
            let started = Instant::now();
            let list: Vec<Item> = job_items.iter().map(|(is_class, name, line, container)| Item { is_class: *is_class, name, line: *line, container: container.as_deref() }).collect();
            let h = &index.hierarchy;
            let marks = h.marks(family, rel.as_deref(), &list);
            let gutter: Vec<crate::editor::GutterMark> = marks
                .iter()
                .map(|mk| {
                    let up = mk.up.map(|implement| {
                        let types = mk.up_types.join(", ");
                        (implement, if implement { tr!("Implémente la méthode de {}", types) } else { tr!("Redéfinit la méthode de {}", types) })
                    });
                    let down = mk.down.map(|implement| {
                        let tip = match &mk.member {
                            Some(_) if implement => tr!("Implémentée dans {} classe(s)", mk.down_n),
                            Some(_) => tr!("Redéfinie dans {} classe(s)", mk.down_n),
                            None => match h.find_one(family, &mk.class, rel.as_deref()).map(|id| h.types[id].decl.kind) {
                                Some(TypeKind::Interface) => tr!("Implémentée par {} classe(s)", mk.down_n),
                                Some(TypeKind::Trait) => tr!("Utilisé par {} classe(s)", mk.down_n),
                                _ => tr!("Héritée par {} classe(s)", mk.down_n),
                            },
                        };
                        (implement, tip)
                    });
                    crate::editor::GutterMark { line: mk.line, up, down }
                })
                .collect();
            let us = started.elapsed().as_micros() as u64;
            if std::env::var_os("TENET_NAV_DEBUG").is_some() {
                eprintln!("marques d'héritage : {} en {} µs", marks.len(), us);
            }
            *out.lock().unwrap() = Some((marks, gutter, us));
            ctx.request_repaint();
        });
        if spawned.is_ok() {
            t.nav.inherit_job = Some(InheritJob { version, ptr, band, items, slot });
        }
    }

    fn method_target(&self, h: &Hierarchy, m: MethodTarget) -> Target {
        let t = &h.types[m.type_id];
        let d = h.method_decl(m);
        Target {
            label: format!("{}::{}", t.decl.name, d.name),
            detail: format!("{}:{}", t.path.display(), d.line + 1),
            path: self.root.join(&t.path),
            line: d.line,
            name: d.name.clone(),
            icon: if h.is_abstract(m) { Icon::IjInterface } else { type_icon(h, m.type_id) },
        }
    }

    fn type_target(&self, h: &Hierarchy, id: usize) -> Target {
        let t = &h.types[id];
        Target { label: t.decl.name.clone(), detail: format!("{}:{}", t.path.display(), t.decl.line + 1), path: self.root.join(&t.path), line: t.decl.line, name: t.decl.name.clone(), icon: type_icon(h, id) }
    }

    /// Ouvre la cible, ou propose la liste (sous `at`, sinon sous le curseur).
    pub(super) fn show_targets(&mut self, ctx: &egui::Context, title: String, mut items: Vec<Target>, at: Option<egui::Pos2>, none: &str) {
        items.dedup_by(|a, b| a.path == b.path && a.line == b.line);
        if items.len() > 1 && self.peek_instead(items.iter().map(|i| (i.path.clone(), i.line, i.name.clone())).collect()) {
            return;
        }
        match items.len() {
            0 => self.message = Some((none.to_string(), false)),
            1 => {
                let it = items.remove(0);
                self.open_at_name(ctx, &it.path, it.line, &it.name);
            }
            _ => {
                let at = at.or_else(|| self.editor().map(|t| t.view.caret_screen)).unwrap_or(pos2(200.0, 200.0));
                self.overlay = Overlay::Targets { title, items, selected: 0, at, since: ctx.cumulative_frame_nr() };
            }
        }
    }

    /// Clic sur une marque d'héritage de la gouttière.
    pub(super) fn inherit_click(&mut self, ctx: &egui::Context, line: usize, up: bool, at: egui::Pos2) {
        let Some(index) = self.indexer.current() else { return };
        let root = self.root.clone();
        let Some(tab) = self.editor() else { return };
        let Some(family) = Family::of(tab.doc.language) else { return };
        let Some(mark) = tab.nav.marks.iter().find(|m| m.line == line).cloned() else { return };
        let rel = tab.doc.path.as_ref().and_then(|p| p.strip_prefix(&root).ok()).map(Path::to_path_buf);
        let h = &index.hierarchy;
        let Some(id) = h.find_one(family, &mark.class, rel.as_deref()) else { return };
        let (title, items) = match (&mark.member, up) {
            (Some(m), true) => (tr!("Méthodes parentes de {}", m), h.super_methods(id, m).into_iter().map(|x| self.method_target(h, x)).collect()),
            (Some(m), false) => (tr!("Implémentations de {}", m), h.sub_methods(id, m).into_iter().map(|x| self.method_target(h, x)).collect()),
            (None, true) => (tr!("Parents de {}", mark.class), h.supers(id).into_iter().map(|x| self.type_target(h, x.0)).collect()),
            (None, false) => (tr!("Descendants de {}", mark.class), h.descendants(id).into_iter().map(|x| self.type_target(h, x)).collect()),
        };
        self.show_targets(ctx, title, items, Some(at), t("Aucune cible"));
    }

    /// Le symbole sous le curseur de l'onglet actif, vu par l'inférence de types : `f` reçoit
    /// l'inférence, la racine de l'arbre et l'octet du curseur.
    pub(super) fn with_infer<R>(&mut self, pos: Option<usize>, f: impl for<'t> FnOnce(&Infer<'t>, tenet_core::tree_sitter::Node<'t>, usize, &Hierarchy, Family, Option<&Path>) -> Option<R>) -> Option<R> {
        let index = self.indexer.current()?;
        let root = self.root.clone();
        let t = self.editor()?;
        let family = Family::of(t.doc.language)?;
        let tree = t.doc.tree()?;
        let src = t.doc.rope.to_string();
        let byte = t.doc.rope.char_to_byte(pos.unwrap_or(t.doc.primary().head).min(t.doc.rope.len_chars()));
        let rel = t.doc.path.as_ref().and_then(|p| p.strip_prefix(&root).ok()).map(Path::to_path_buf);
        let fns = |n: &str| index.function_ret(n);
        let types = ProjectTypes { h: &index.hierarchy, family, fn_ret: &fns };
        let inf = Infer::new(t.doc.language, src.as_bytes(), &types);
        f(&inf, tree.root_node(), byte, &index.hierarchy, family, rel.as_deref())
    }

    /// La méthode de la classe qui contient le curseur (ou celle sous le curseur).
    fn enclosing_method(&mut self) -> Option<(String, String)> {
        let t = self.editor()?;
        let line = t.doc.line_of(t.doc.primary().head);
        let (a, b) = t.doc.member_at(line)?;
        let items = outline_items(t.doc.outline());
        items.into_iter().rev().find(|(is_class, _, l, c)| !is_class && *l >= a && *l <= b && c.is_some()).map(|(_, n, _, c)| (c.unwrap_or_default(), n))
    }

    /// Ctrl-Alt-B : les implémentations de la méthode ou de la classe sous le curseur.
    pub(super) fn goto_implementation(&mut self, ctx: &egui::Context) {
        let found = self.with_infer(None, |inf, root, byte, h, family, rel| {
            let sym = inf.symbol_at(root, byte)?;
            Some(match sym {
                Sym::Member { name, class, decl, .. } => {
                    let mut out: Vec<MethodTarget> = Vec::new();
                    match class.as_deref().and_then(|c| h.find_one(family, c, rel)) {
                        Some(id) => {
                            // Sur un appel : la méthode appelée elle-même, si elle a un corps.
                            if !decl && let Some(m) = h.resolve_method(id, &name).filter(|m| !h.is_abstract(*m)) {
                                out.push(m);
                            }
                            out.extend(h.sub_methods(id, &name).into_iter().filter(|m| !h.is_abstract(*m)));
                        }
                        // Receveur inconnu : toutes les méthodes de ce nom.
                        None => {
                            for (id, t) in h.types.iter().enumerate() {
                                if t.family == family
                                    && let Some(m) = h.resolve_method(id, &name).filter(|m| m.type_id == id && !h.is_abstract(*m))
                                {
                                    out.push(m);
                                }
                            }
                        }
                    }
                    (tr!("Implémentations de {}", name), out.into_iter().map(|m| (true, m.type_id, Some(m))).collect::<Vec<_>>())
                }
                Sym::Class { name, .. } => {
                    let id = h.find_one(family, &name, rel)?;
                    (tr!("Implémentations de {}", name), h.descendants(id).into_iter().filter(|&d| h.types[d].decl.kind != TypeKind::Interface).map(|d| (false, d, None)).collect())
                }
                _ => return None,
            })
        });
        let Some((title, list)) = found else {
            self.message = Some((t("Ni méthode ni classe sous le curseur").into(), false));
            return;
        };
        let Some(index) = self.indexer.current() else { return };
        let h = &index.hierarchy;
        let items = list.into_iter().map(|(_, id, m)| m.map_or_else(|| self.type_target(h, id), |m| self.method_target(h, m))).collect();
        self.show_targets(ctx, title, items, None, t("Aucune implémentation trouvée"));
    }

    /// Ctrl-Alt-U : la méthode parente (redéfinie ou implémentée), ou les parents de la classe.
    pub(super) fn goto_super(&mut self, ctx: &egui::Context) {
        let enclosing = self.enclosing_method();
        let found = self.with_infer(None, |inf, root, byte, h, family, rel| {
            let (class, member) = match inf.symbol_at(root, byte) {
                Some(Sym::Member { name, class: Some(c), decl: true, .. }) => (c, Some(name)),
                Some(Sym::Class { name, decl: true }) => (name, None),
                _ => match &enclosing {
                    Some((c, m)) => (c.clone(), Some(m.clone())),
                    None => (inf.enclosing_class(tenet_core::typeinfer::node_at(root, inf.src, byte)?)?, None),
                },
            };
            let id = h.find_one(family, &class, rel)?;
            Some(match member {
                Some(m) => (tr!("Méthodes parentes de {}", m), h.super_methods(id, &m).into_iter().map(|x| (x.type_id, Some(x))).collect::<Vec<_>>()),
                None => (tr!("Parents de {}", class), h.supers(id).into_iter().map(|x| (x.0, None)).collect()),
            })
        });
        let Some((title, list)) = found else {
            self.message = Some((t("Aucune méthode parente").into(), false));
            return;
        };
        let Some(index) = self.indexer.current() else { return };
        let h = &index.hierarchy;
        let items = list.into_iter().map(|(id, m)| m.map_or_else(|| self.type_target(h, id), |m| self.method_target(h, m))).collect();
        self.show_targets(ctx, title, items, None, t("Aucune méthode parente"));
    }

    /// Ctrl-Maj-B : la déclaration du type de l'expression sous le curseur.
    pub(super) fn goto_type_declaration(&mut self, ctx: &egui::Context) {
        let found = self.with_infer(None, |inf, root, byte, h, family, rel| {
            let ty: String = inf.type_at(root, byte)?;
            let ids: Vec<usize> = h.find(family, &ty).to_vec();
            Some((ty, ids, rel.map(Path::to_path_buf)))
        });
        let Some((ty, ids, _)) = found else {
            self.message = Some((t("Type inconnu à cet endroit").into(), false));
            return;
        };
        if ids.is_empty() {
            // Une classe hors de la hiérarchie (fonction, constante…) : l'index par nom.
            let current = self.editor().and_then(|t| t.doc.path.clone());
            self.goto_index(ctx, &ty, current, usize::MAX, None, false);
            return;
        }
        let Some(index) = self.indexer.current() else { return };
        let items = ids.into_iter().map(|id| self.type_target(&index.hierarchy, id)).collect();
        self.show_targets(ctx, tr!("Déclarations de « {} »", ty), items, None, t("Aucune déclaration"));
    }

    /// Le membre sous `pos` dont on connaît la classe (`search::where`, `A::CONST`, `A::$x`,
    /// `$this->f`, `$repo->find` typé) : (classe, nom, appel). Sans index, les classes écrites
    /// et `self`/`static` se reconnaissent déjà.
    pub(super) fn qualified_member(&mut self, pos: usize) -> Option<(String, String, bool)> {
        let index = self.indexer.current();
        let empty = Hierarchy::default();
        let h = index.as_ref().map_or(&empty, |i| &i.hierarchy);
        let t = self.editor()?;
        let family = Family::of(t.doc.language)?;
        let tree = t.doc.tree()?;
        let src = t.doc.rope.to_string();
        let byte = t.doc.rope.char_to_byte(pos.min(t.doc.rope.len_chars()));
        let fns = |n: &str| index.as_ref().and_then(|i| i.function_ret(n));
        let types = ProjectTypes { h, family, fn_ret: &fns };
        let inf = Infer::new(t.doc.language, src.as_bytes(), &types);
        match inf.symbol_at(tree.root_node(), byte)? {
            Sym::Member { name, class: Some(c), call, decl: false } => Some((c, name, call)),
            _ => None,
        }
    }

    /// Un appel de fonction sans receveur (`base_convert(…)`, ni `$this->` ni `self::`) à
    /// `pos` : il ne mène jamais à une méthode, même homonyme dans la classe courante.
    pub(super) fn free_call_at(&mut self, pos: usize) -> bool {
        let index = self.indexer.current();
        let empty = Hierarchy::default();
        let h = index.as_ref().map_or(&empty, |i| &i.hierarchy);
        let Some(t) = self.editor() else { return false };
        let Some(family) = Family::of(t.doc.language) else { return false };
        let Some(tree) = t.doc.tree() else { return false };
        let src = t.doc.rope.to_string();
        let byte = t.doc.rope.char_to_byte(pos.min(t.doc.rope.len_chars()));
        let fns = |n: &str| index.as_ref().and_then(|i| i.function_ret(n));
        let types = ProjectTypes { h, family, fn_ret: &fns };
        let inf = Infer::new(t.doc.language, src.as_bytes(), &types);
        matches!(inf.symbol_at(tree.root_node(), byte), Some(Sym::Function { decl: false, .. }))
    }

    /// Les déclarations de `classe::nom` selon la hiérarchie du projet : celles de la classe
    /// nommée (ou de ses ancêtres), une par copie de la classe dans le projet.
    pub(super) fn member_targets(&mut self, class: &str, name: &str, call: bool) -> Vec<Target> {
        let Some(index) = self.indexer.current() else { return Vec::new() };
        let root = self.root.clone();
        let Some(t) = self.editor() else { return Vec::new() };
        let Some(family) = Family::of(t.doc.language) else { return Vec::new() };
        let rel = t.doc.path.as_ref().and_then(|p| p.strip_prefix(&root).ok()).map(Path::to_path_buf);
        let h = &index.hierarchy;
        h.member_decls(family, class, name, call, rel.as_deref())
            .into_iter()
            .map(|d| match d {
                MemberDecl::Method(m) => self.method_target(h, m),
                MemberDecl::Field { type_id, line } => {
                    let t = &h.types[type_id];
                    let name = name.trim_start_matches('$').to_string();
                    let constant = t.decl.props.iter().all(|(p, _)| *p != name);
                    Target {
                        label: format!("{}::{}", t.decl.name, name),
                        detail: format!("{}:{}", t.path.display(), line + 1),
                        path: root.join(&t.path),
                        line,
                        name,
                        icon: if constant { Icon::IjConstant } else { Icon::IjProperty },
                    }
                }
            })
            .collect()
    }

    /// Ctrl-B sur `$x->m()` dont le receveur est typé : la méthode que l'appel atteint.
    pub(super) fn typed_declaration(&mut self) -> Option<Target> {
        let found = self.with_infer(None, |inf, root, byte, h, family, rel| match inf.symbol_at(root, byte)? {
            Sym::Member { name, class: Some(c), decl: false, .. } => {
                let id = h.find_one(family, &c, rel)?;
                let r: Result<MethodTarget, (usize, String)> = h.resolve_method(id, &name).ok_or((id, name));
                Some(r)
            }
            _ => None,
        })?;
        let index = self.indexer.current()?;
        let h = &index.hierarchy;
        match found {
            Ok(m) => Some(self.method_target(h, m)),
            // Pas une méthode : une propriété déclarée dans la classe ou un ancêtre.
            Err((id, name)) => {
                let owner = std::iter::once(id).chain(h.ancestors(id)).find(|&t| h.types[t].prop(&name).is_some())?;
                let t = &h.types[owner];
                let path = self.root.join(&t.path);
                let line = std::fs::read_to_string(&path).ok().and_then(|text| text.lines().position(|l| l.contains(&format!("${name}")) || l.contains(&format!(" {name}:")) || l.contains(&format!("self.{name}"))))?;
                Some(Target { label: name.clone(), detail: String::new(), path, line, name, icon: Icon::IjProperty })
            }
        }
    }
}

/// La liste des cibles, sous l'endroit cliqué : flèches, Entrée, clic ; un clic ailleurs ferme.
pub(super) fn targets_ui(ctx: &egui::Context, title: &str, items: &[Target], selected: &mut usize, at: egui::Pos2, since: u64) -> TargetsOutcome {
    const ROW: f32 = 28.0;
    let (up, down, enter) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::Enter)));
    let n = items.len();
    if down {
        *selected = (*selected + 1).min(n.saturating_sub(1));
    }
    if up {
        *selected = selected.saturating_sub(1);
    }
    let screen = ctx.content_rect();
    let width = 460.0f32.min(screen.width() - 20.0);
    let shown = n.min(14);
    let height = 34.0 + shown as f32 * ROW + 12.0;
    let x = at.x.min(screen.right() - width - 10.0).max(screen.left() + 10.0);
    let y = if at.y + height > screen.bottom() - 10.0 { (at.y - height - 24.0).max(screen.top() + 10.0) } else { at.y };
    let mut out = TargetsOutcome::None;
    let resp = egui::Area::new(egui::Id::unique("nav-targets")).fixed_pos(pos2(x, y)).order(egui::Order::Foreground).show(ctx, |ui| {
        overlay_frame().inner_margin(Margin::same(6)).show(ui, |ui| {
            ui.set_width(width - 12.0);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let (head, _) = ui.allocate_exact_size(vec2(width - 12.0, 30.0), Sense::hover());
            ui.painter().text(pos2(head.min.x + 8.0, head.center().y), egui::Align2::LEFT_CENTER, title, widgets::semibold(12.5), theme::MUTED);
            ui.painter().text(pos2(head.max.x - 8.0, head.center().y), egui::Align2::RIGHT_CENTER, tr!("{} cibles", n), FontId::proportional(11.5), theme::FAINT);
            egui::ScrollArea::vertical().max_height(shown as f32 * ROW + 4.0).auto_shrink([false, true]).show(ui, |ui| {
                for (i, it) in items.iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(vec2(width - 12.0, ROW), Sense::click());
                    if i == *selected && (up || down) {
                        ui.scroll_to_rect(r, None);
                    }
                    let sel = i == *selected;
                    let h = widgets::ease(ctx, resp.id, resp.hovered() && !sel);
                    let pt = ui.painter();
                    if sel {
                        pt.rect_filled(r, 6.0, theme::mix(theme::SOLID, theme::ACCENT, 0.2));
                    } else if h > 0.0 {
                        pt.rect_filled(r, 6.0, theme::RAISE_2.gamma_multiply(0.7 * h));
                    }
                    icons::paint_color(pt, it.icon, Rect::from_center_size(pos2(r.min.x + 16.0, r.center().y), vec2(16.0, 16.0)));
                    let mut job = egui::text::LayoutJob::simple_singleline(it.label.clone(), FontId::proportional(13.0), if sel { theme::TEXT } else { theme::mix(theme::MUTED, theme::TEXT, 0.7) });
                    job.append(&format!("   {}", it.detail), 0.0, egui::text::TextFormat::simple(FontId::proportional(11.5), theme::FAINT));
                    job.wrap = egui::text::TextWrapping { max_width: r.width() - 40.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                    let g = pt.layout_job(job);
                    pt.galley(pos2(r.min.x + 32.0, widgets::snap(ctx, r.center().y - g.size().y / 2.0)), g, theme::TEXT);
                    if resp.clicked() {
                        out = TargetsOutcome::Open(i);
                    }
                }
            });
        });
    });
    if enter && n > 0 {
        out = TargetsOutcome::Open(*selected);
    }
    // Le clic qui a ouvert la liste ne la referme pas.
    let outside = ctx.cumulative_frame_nr() > since && ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !resp.response.rect.contains(p)));
    if outside && matches!(out, TargetsOutcome::None) {
        out = TargetsOutcome::Close;
    }
    out
}

impl App {
    /// La constante déclarée à `pos` (`const x = …`), si le curseur est sur son nom.
    pub(super) fn const_declared_at(&mut self, pos: usize) -> Option<ConstDecl> {
        let t = self.editor()?;
        let w = t.doc.word_at(pos);
        let name = t.doc.rope.char_to_byte(w.start)..t.doc.rope.char_to_byte(w.end);
        let tree = t.doc.tree();
        tenet_core::constdecl::declared_at(t.doc.language, tree.as_ref().map(|t| t.root_node()), &t.doc.rope.to_string(), name)
    }

    /// Sur la déclaration d'une constante que seul ce fichier voit : son nom et ses usages.
    pub(super) fn local_const_usages(&mut self, pos: usize) -> Option<(String, Vec<crate::search::Hit>)> {
        let Some(ConstDecl::Local(uses)) = self.const_declared_at(pos) else { return None };
        let root = self.root.clone();
        let t = self.editor()?;
        let path = t.doc.path.as_ref()?;
        let path = path.strip_prefix(&root).unwrap_or(path).to_path_buf();
        let name = t.doc.rope.slice(t.doc.word_at(pos)).to_string();
        let len = name.chars().count();
        let mut hits: Vec<(tenet_core::usages::UsageKind, crate::search::Hit)> = Vec::new();
        for (r, kind) in uses {
            let (line, col) = t.doc.line_col(t.doc.rope.byte_to_char(r.start));
            match hits.iter_mut().find(|(k, h)| *k == kind && h.line == line) {
                Some((_, h)) => h.ranges.push((col, col + len)),
                None => {
                    let text = t.doc.line_text(line).trim_end_matches(['\r', '\n']).to_string();
                    let group = Some(crate::usagesearch::group_label(kind, tenet_core::usages::Match::Yes));
                    hits.push((kind, crate::search::Hit { path: path.clone(), line, col, text, ranges: vec![(col, col + len)], repl: Vec::new(), group }));
                }
            }
        }
        // Par genre, comme les usages du projet ; l'ordre des lignes est gardé.
        hits.sort_by_key(|(k, _)| *k as usize);
        Some((name, hits.into_iter().map(|(_, h)| h).collect()))
    }

    /// Ouvre un onglet de résultats pour des usages déjà trouvés dans le fichier.
    pub(super) fn show_local_usages(&mut self, ctx: &egui::Context, name: String, hits: Vec<crate::search::Hit>) {
        let q = crate::search::Query { text: name.clone(), case: true, word: true, ..Default::default() };
        let title = tr!("Usages de « {} » dans ce fichier", name);
        let job = crate::search::job_all(ctx, move |_| hits);
        self.push_tab(Tab::Search(Box::new(SearchTab { query: name, job, selected: 0, replace: None, replaced: None, q, title: Some(title), auto_apply: false, view: Default::default() })));
        self.active = self.tabs.len() - 1;
    }

    /// La cible d'une recherche d'usages à la position `pos` (caractères) : None pour une
    /// variable, ou sans index (recherche de texte à la place).
    pub(super) fn usage_target(&mut self, pos: usize) -> Option<(crate::usagesearch::Target, String)> {
        // Une constante PHP hors classe n'est pas un membre : recherche de texte.
        if self.const_declared_at(pos) == Some(ConstDecl::Project) && self.editor().is_some_and(|t| t.doc.language == tenet_core::Language::Php) {
            return None;
        }
        use tenet_core::usages::{MemberFilter, Want};
        self.with_infer(Some(pos), |inf, root, byte, h, family, rel| {
            let sym = inf.symbol_at(root, byte)?;
            Some(match sym {
                Sym::Member { name, class, .. } => {
                    let id = class.as_deref().and_then(|c| h.find_one(family, c, rel));
                    let decl = id.and_then(|id| h.resolve_method(id, &name));
                    // Le type qui déclare vraiment la méthode (ancêtre éventuel).
                    let owner = decl.map(|d| h.types[d.type_id].decl.name.clone()).or(class.clone());
                    let label = match &owner {
                        Some(c) => format!("{c}::{name}"),
                        None => name.clone(),
                    };
                    let filter = (decl.is_some() || class.is_some()).then(|| MemberFilter::new(h, family, &name, decl, owner.as_deref()));
                    (crate::usagesearch::Target { want: Want::Member { name, decl, class: owner }, family, filter }, label)
                }
                Sym::Class { name, .. } => (crate::usagesearch::Target { want: Want::Class { name: name.clone() }, family, filter: None }, name),
                Sym::Function { name, .. } => (crate::usagesearch::Target { want: Want::Function { name: name.clone() }, family, filter: None }, format!("{name}()")),
                Sym::Variable { .. } => return None,
            })
        })
    }

    /// Les dossiers exclus, relatifs à la racine : hors des usages et de leurs compteurs.
    pub(super) fn excluded_rel(&self) -> Vec<PathBuf> {
        self.excluded.iter().filter_map(|d| d.strip_prefix(&self.root).ok().map(Path::to_path_buf)).collect()
    }

    /// Ouvre un onglet de résultats pour les usages de `target`.
    pub(super) fn start_usages(&mut self, ctx: &egui::Context, target: crate::usagesearch::Target, label: String) {
        let name = target.name().to_string();
        let Some(job) = self.usages_job(ctx, target) else { return };
        let q = crate::search::Query { text: name, case: true, word: true, ..Default::default() };
        let title = tr!("Usages de « {} »", label);
        self.push_tab(Tab::Search(Box::new(SearchTab { query: label, job, selected: 0, replace: None, replaced: None, q, title: Some(title), auto_apply: false, view: Default::default() })));
        self.active = self.tabs.len() - 1;
    }

    /// La recherche des usages de `target`, sur d'autres fils ; None tant que l'index n'est pas
    /// prêt.
    pub(super) fn usages_job(&mut self, ctx: &egui::Context, target: crate::usagesearch::Target) -> Option<crate::search::Job<crate::search::Hit>> {
        let index = self.indexer.current()?;
        let (cache, root) = (self.ref_cache.clone(), self.root.clone());
        let dirty: HashMap<PathBuf, String> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                Tab::Editor(e) if e.doc.is_dirty() => Some((e.doc.path.as_ref()?.strip_prefix(&root).ok()?.to_path_buf(), e.doc.rope.to_string())),
                _ => None,
            })
            .collect();
        let skip = self.excluded_rel();
        Some(crate::search::job_all(ctx, move |cancel| crate::usagesearch::search(index, cache, root, target, dirty, &skip, cancel)))
    }

    /// Les méthodes et fonctions de l'onglet actif que rien n'utilise : leur nom grisé, comme
    /// dans IntelliJ (code `PhpUnused`, que `@noinspection` et Alt-Entrée font taire). D'après
    /// les compteurs d'usages précis ; dans le doute, rien : méthodes magiques et
    /// constructeurs, méthodes qui redéfinissent ou sont redéfinies (marques d'héritage), noms
    /// appelés par une chaîne (`'x@Classe'`, `[$this, 'x']`), méthodes à attribut (`#[Route]`)
    /// et tests.
    pub(super) fn update_unused(&mut self) {
        let Some(index) = self.indexer.current() else { return };
        let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) else { return };
        let Some(code) = unused_code(t.doc.language) else { return };
        let Some(path) = t.doc.path.clone() else { return };
        // Les marques d'héritage en route (voir `update_inherit`) : une méthode qui en redéfinit
        // une autre n'est pas inutilisée ; la liste attend les marques.
        if t.nav.inherit_job.is_some() {
            return;
        }
        let key = (Arc::as_ptr(&t.nav.chips.2) as usize, t.nav.chips.0, Arc::as_ptr(&t.nav.marks) as usize, index.generation as usize);
        if t.nav.unused_key == key {
            return;
        }
        t.nav.unused_key = key;
        let chips = t.nav.chips.2.clone();
        let test_file = path.file_stem().is_some_and(|s| s.to_string_lossy().ends_with("Test"));
        let mut list = Vec::new();
        let mut classes: Vec<(String, usize)> = Vec::new();
        let outline = t.doc.outline().to_vec();
        for it in &outline {
            while classes.last().is_some_and(|(_, d)| *d >= it.depth) {
                classes.pop();
            }
            let class = classes.last().map(|(n, _)| n.clone());
            match it.kind {
                ItemKind::Class => {
                    classes.push((it.name.clone(), it.depth));
                    continue;
                }
                ItemKind::Method => {}
                ItemKind::Function if it.depth == 0 => {}
                _ => continue,
            }
            let name = it.name.as_str();
            if chips.get(&it.line) != Some(&0)
                || name.starts_with("__")
                || name == "constructor"
                || class.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(name))
                || (test_file && name.starts_with("test"))
                || t.nav.marks.iter().any(|m| m.line == it.line && m.member.is_some())
                || index.ref_count(&format!("{name}@")) > 0
                || index.ref_count(&format!("'{name}'")) > 0
            {
                continue;
            }
            // Un attribut ou une annotation de routage juste au-dessus : appelée par un cadriciel.
            let above = (it.top_line..it.line).map(|l| t.doc.line_text(l).into_owned()).collect::<Vec<_>>().join("\n");
            if above.contains("#[") || above.contains("@Route") || above.contains("@api") {
                continue;
            }
            let text = t.doc.line_text(it.line);
            let Some(col) = name_col(&text, name) else { continue };
            let what = if class.is_some() { tr!("La méthode `{}()` n'est jamais utilisée", name) } else { tr!("La fonction `{}()` n'est jamais utilisée", name) };
            list.push(Diagnostic { line: it.line, col, end_line: it.line, end_col: col + name.chars().count(), severity: Severity::Weak, message: format!("{what} [{code}]"), source: crate::editor::UNUSED_SOURCE, related: Vec::new() });
        }
        // La même liste, et les mêmes commentaires `noinspection` (la frappe dans un corps de
        // méthode, presque toujours) : rien à refiltrer. Refiltrer relit les portées des
        // commentaires dans tout le texte, à chaque frappe (1,4 ms sur 4 600 lignes).
        let comments = noinspection_lines(&t.doc.rope);
        let before = self.raw_diags.get(&path).and_then(|m| m.get(crate::editor::UNUSED_SOURCE)).map_or(&[][..], Vec::as_slice);
        if same_diags(before, &list) && comments == t.nav.unused_comments {
            return;
        }
        t.nav.unused_comments = comments;
        self.put_diags(path, crate::editor::UNUSED_SOURCE, list);
    }

    /// Compteurs d'usages précis des déclarations de l'onglet actif : calculés en arrière-plan
    /// à chaque nouvelle version de l'index, puis rangés par ligne à chaque modification.
    pub(super) fn update_usage_counts(&mut self, ctx: &egui::Context) {
        use tenet_core::usages::{MemberFilter, Want};
        let Some(index) = self.indexer.current() else { return };
        let ptr = index.generation as usize;
        // Un seul calcul à la fois, celui de l'onglet actif : les calculs encore en cours des
        // autres onglets s'arrêtent (repris, plus vite grâce aux références déjà gardées, quand
        // l'onglet revient au premier plan ; un résultat arrivé est gardé). Ouvrir dix onglets
        // d'affilée en lançait dix, chacun sur tous les cœurs, qui analysaient en même temps
        // les mêmes gros fichiers : des centaines de Mo d'arbres de syntaxe à la fois.
        let active = self.active;
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if let Tab::Editor(e) = tab
                && i != active
                && e.nav.counts_job.as_ref().is_some_and(|(_, slot, _)| slot.lock().unwrap().is_none())
            {
                e.nav.counts_job = None;
            }
        }
        let (root, cache) = (self.root.clone(), self.ref_cache.clone());
        let skip = self.excluded_rel();
        let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) else { return };
        let Some(family) = Family::of(t.doc.language) else { return };
        // Pas encore analysé (lancement) : sans structure, rien à compter.
        if t.doc.awaits_syntax() {
            return;
        }
        let rel = t.doc.path.as_ref().and_then(|p| p.strip_prefix(&root).ok()).map(Path::to_path_buf);
        // Résultat arrivé ?
        let arrived = t.nav.counts_job.as_ref().and_then(|(p, slot, _)| slot.lock().unwrap().take().map(|done| (*p, done)));
        if let Some((p, done)) = arrived {
            t.nav.counts = (p, rel.clone(), Arc::new(done));
            t.nav.counts_job = None;
        }
        let fresh = t.nav.counts.0 == ptr && t.nav.counts.1 == rel;
        // Gros fichier : sa structure arrive d'un autre fil ; les compteurs l'attendent.
        t.doc.outline();
        let pending = t.doc.outline_pending();
        let running = t.nav.counts_job.as_ref().is_some_and(|(p, _, _)| *p == ptr);
        if !fresh && !running && rel.is_some() && !pending {
            // Les cibles (héritage, filtres des receveurs : quelques ms pour un gros fichier)
            // se préparent sur le fil du calcul.
            let items = outline_items(t.doc.outline());
            let free: Vec<String> = t.doc.outline().iter().filter(|i| i.kind == ItemKind::Function && i.depth == 0).map(|i| i.name.clone()).collect();
            let slot: Arc<Mutex<Option<HashMap<(Option<String>, String), u32>>>> = Default::default();
            let stop = StopOnDrop::default();
            let (out, ctx2, index2, rel2, cancel) = (slot.clone(), ctx.clone(), index.clone(), rel.clone(), stop.0.clone());
            std::thread::Builder::new()
                .name("tenet-usages".into())
                .spawn(move || {
                    let started = Instant::now();
                    let h = &index2.hierarchy;
                    let mut decls = Vec::new();
                    for (is_class, name, _, container) in &items {
                        let target = if *is_class {
                            crate::usagesearch::Target { want: Want::Class { name: name.clone() }, family, filter: None }
                        } else if let Some(c) = container {
                            let id = h.find_one(family, c, rel2.as_deref());
                            let decl = id.and_then(|id| h.resolve_method(id, name));
                            let filter = Some(MemberFilter::new(h, family, name, decl, Some(c)));
                            crate::usagesearch::Target { want: Want::Member { name: name.clone(), decl, class: Some(c.clone()) }, family, filter }
                        } else {
                            continue;
                        };
                        decls.push(crate::usagesearch::Counted { key: (container.clone(), name.clone()), target });
                    }
                    // Fonctions libres : celles de la structure qui ne sont ni classes ni méthodes.
                    for name in free {
                        decls.push(crate::usagesearch::Counted { key: (None, name.clone()), target: crate::usagesearch::Target { want: Want::Function { name }, family, filter: None } });
                    }
                    let n = decls.len();
                    let counts = crate::usagesearch::count(index2, cache, root, decls, &skip, &cancel);
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    if std::env::var_os("TENET_NAV_DEBUG").is_some() {
                        eprintln!("compteurs d'usages : {} déclarations en {} ms", n, started.elapsed().as_millis());
                    }
                    *out.lock().unwrap() = Some(counts);
                    ctx2.request_repaint();
                })
                .ok();
            t.nav.counts_job = Some((ptr, slot, stop));
        }
        // Par ligne, pour la version affichée.
        let counts_ptr = Arc::as_ptr(&t.nav.counts.2) as usize;
        let band = t.doc.outline_band();
        if !pending && t.nav.counts.0 == ptr && (t.nav.chips.0 != t.doc.outline_key() || t.nav.chips.1 != counts_ptr || t.nav.chips_band != band) {
            let mut by_line = HashMap::new();
            let outline = banded(t.doc.outline(), band.clone());
            for (_, name, line, container) in outline_items(outline) {
                if let Some(&n) = t.nav.counts.2.get(&(container, name)) {
                    by_line.insert(line, n);
                }
            }
            for it in outline.iter().filter(|i| i.kind == ItemKind::Function && i.depth == 0) {
                if let Some(&n) = t.nav.counts.2.get(&(None, it.name.clone())) {
                    by_line.insert(it.line, n);
                }
            }
            t.nav.chips = (t.doc.outline_key(), counts_ptr, Arc::new(by_line));
            t.nav.chips_band = band;
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::Tab;
    use super::super::bench::Harness;
    use crate::commands::Cmd;
    use std::time::Duration;

    /// Diagnostics de l'onglet actif : la part des analyseurs gardée à part puis fondue avec
    /// les erreurs de syntaxe donne exactement la liste refaite en entier (familles qui se
    /// recoupent, doublons, même position qu'une erreur de syntaxe, ligne en cours de frappe).
    #[test]
    fn active_diagnostics_merge_syntax_errors() {
        use crate::editor::{Diagnostic, Severity};
        let dir = std::env::temp_dir().join(format!("tenet-active-diags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.php");
        std::fs::write(&file, "<?php
foo();
function f( {
    echo 1;
}
$x = ;
bar();
").unwrap();
        let mut h = Harness::new(&dir, Some(&file));
        h.open(&file);
        h.settle(Duration::from_secs(5));
        let d = |line: usize, col: usize, end_col: usize, severity: Severity, message: &str, source: &'static str| Diagnostic { line, col, end_line: line, end_col, severity, message: message.into(), source, related: Vec::new() };
        let tools: Vec<(&'static str, Vec<Diagnostic>)> = vec![
            ("Mago", vec![d(1, 0, 3, Severity::Error, "Fonction inconnue foo [non-existent-function]", "Mago"), d(5, 0, 2, Severity::Weak, "Type [invalid-argument]", "Mago")]),
            ("PHPStan", vec![d(1, 0, 0, Severity::Error, "Function foo not found. [function.notFound]", "PHPStan"), d(6, 0, 0, Severity::Error, "Function bar not found. [function.notFound]", "PHPStan"), d(5, 0, 0, Severity::Weak, "Type [argument.type]", "PHPStan")]),
            ("tenet", vec![d(2, 0, 8, Severity::Warning, "Code jamais atteint [unreachable]", "tenet"), d(5, 5, 6, Severity::Weak, "Au même endroit [x]", "tenet")]),
        ];
        for (source, list) in tools {
            h.app.raw_diags.entry(file.clone()).or_default().insert(source, list.clone());
            h.app.tool_diags.entry(file.clone()).or_default().insert(source, list);
        }
        let _ = h.app.diag_rules();
        for typing in [false, true] {
            if typing {
                let t = h.app.editor().unwrap();
                let p = t.doc.pos(5, 5);
                t.doc.set_cursor(p, false);
                t.edited_at = Some(std::time::Instant::now());
            }
            h.frame(Vec::new());
            let got = h.app.active_diagnostics();
            let Some(super::Tab::Editor(t)) = h.app.tabs.get(h.app.active) else { panic!("pas d'éditeur") };
            assert!(!t.syntax.1.is_empty(), "pas d'erreur de syntaxe");
            // Les résultats posés plus haut sont toujours là : aucun analyseur réel n'a écrit
            // par-dessus (l'inspection du fichier, finie avant grâce à `settle`).
            assert_eq!(h.app.raw_diags.get(&file).and_then(|m| m.get("tenet")).map(Vec::len), Some(2), "diagnostics « tenet » remplacés");
            let want = h.app.compute_active_diagnostics(t, true);
            // Au moins ceux posés ici et les erreurs de syntaxe, après les règles (familles
            // fondues, la ligne en cours de frappe cachée) : Mago 1:0, tenet 2:0, syntaxe 2:11,
            // puis hors frappe Mago 5:0, syntaxe 5:5, tenet 5:5. Les vrais analyseurs (Mago s'il
            // est installé, code inutilisé) en ajoutent quand ils ont répondu : le seuil n'en
            // dépend pas (il en dépendait, et sur une machine chargée Mago répondait trop tard).
            assert!(want.len() >= if typing { 3 } else { 6 }, "frappe : {typing} : {want:?}");
            assert_eq!(format!("{:?}", *got), format!("{want:?}"), "frappe : {typing}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Les marques d'héritage suivent leurs déclarations quand des lignes s'insèrent ; des
    /// noms changés les font recalculer.
    #[test]
    fn inherit_marks_follow_lines() {
        use tenet_core::hierarchy::Mark;
        let it = |c: bool, n: &str, l: usize, k: Option<&str>| (c, n.to_string(), l, k.map(str::to_string));
        let old = vec![it(true, "A", 1, None), it(false, "f", 3, Some("A")), it(false, "g", 3, Some("A")), it(false, "h", 9, Some("A"))];
        let mk = |line: usize, member: Option<&str>| Mark { line, up: Some(false), down: None, class: "A".into(), member: member.map(str::to_string), up_types: vec!["B".into()], down_n: 0 };
        let marks = vec![mk(1, None), mk(3, Some("g")), mk(9, Some("h"))];
        assert_eq!(super::follow_lines(&old, &old, &marks), Some(None));
        let new = vec![it(true, "A", 1, None), it(false, "f", 3, Some("A")), it(false, "g", 4, Some("A")), it(false, "h", 10, Some("A"))];
        let moved = super::follow_lines(&old, &new, &marks).flatten().unwrap();
        assert_eq!(moved.iter().map(|m| m.line).collect::<Vec<_>>(), [1, 4, 10]);
        assert_eq!(moved[1].member.as_deref(), Some("g"));
        let renamed = vec![it(true, "A", 1, None), it(false, "f", 3, Some("A")), it(false, "gg", 4, Some("A")), it(false, "h", 10, Some("A"))];
        assert_eq!(super::follow_lines(&old, &renamed, &marks), None);
    }

    /// Les lignes des commentaires `noinspection`, mot coupé entre deux morceaux du texte
    /// compris : les mêmes qu'en cherchant ligne par ligne.
    #[test]
    fn noinspection_lines_across_chunks() {
        let mut text = String::new();
        for k in 0..3000 {
            // Des longueurs variées : le mot tombe à toutes les places possibles d'un morceau.
            text.push_str(&"x".repeat(k % 37));
            text.push_str(if k % 7 == 0 { " /** @noinspection PhpUnused */\n" } else { " code();\n" });
        }
        let rope = tenet_core::Rope::from_str(&text);
        assert!(rope.chunks().count() > 10);
        let want: Vec<(usize, String)> = text.split_inclusive('\n').enumerate().filter(|(_, l)| l.contains("noinspection")).map(|(k, l)| (k, l.to_string())).collect();
        assert_eq!(super::noinspection_lines(&rope), want);
    }

    /// Ctrl-clic sur `base_convert(…)` sans receveur : la fonction de PHP, pas la méthode
    /// homonyme de la classe ; `$this->base_convert(…)` mène à la méthode.
    #[test]
    fn bare_call_skips_same_name_method() {
        let dir = std::env::temp_dir().join(format!("tenet-bare-call-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("tools.php");
        let src = "<?php\nclass Tools\n{\n    public function base_convert($n)\n    {\n    }\n\n    public function run()\n    {\n        $x = base_convert('1', 10, 2);\n        return $this->base_convert($x);\n    }\n}\n";
        std::fs::write(&a, src).unwrap();
        let mut h = Harness::new(&dir, Some(&a));
        h.open(&a);
        h.settle(Duration::from_secs(5));
        let at = |h: &mut Harness, line: usize, col: usize| {
            let t = h.app.editor().unwrap();
            let p = t.doc.pos(line, col);
            t.doc.set_cursor(p, false);
        };
        let line = |h: &mut Harness| {
            let t = h.app.editor().unwrap();
            t.doc.line_of(t.doc.primary().head)
        };
        at(&mut h, 9, 14);
        h.cmd(Cmd::GotoDeclaration);
        h.settle(Duration::from_secs(2));
        assert_ne!(line(&mut h), 3, "l'appel sans receveur mène à la méthode");
        at(&mut h, 10, 24);
        h.cmd(Cmd::GotoDeclaration);
        h.settle(Duration::from_secs(2));
        assert_eq!(line(&mut h), 3, "$this->base_convert ne mène pas à la méthode");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ctrl-clic sur le nom d'une constante déclarée (`const x = …`) : ses usages. Locale, dans
    /// sa portée ; exportée ou PHP hors classe, dans le projet ; de classe PHP, par type.
    #[test]
    fn const_declaration_leads_to_usages() {
        let dir = std::env::temp_dir().join(format!("tenet-const-usages-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let files = [
            ("a.js", "import './z.js';\nexport const shared = 1;\nfunction run() {\n  const x = 2;\n  return x + x;\n}\nfunction other(x) {\n  return x;\n}\n"),
            ("b.js", "import { shared } from './a.js';\nconsole.log(shared);\n"),
            ("c.php", "<?php\nconst LIMIT = 3;\nclass Box\n{\n    const SIZE = 4;\n    function f() { return self::SIZE + LIMIT; }\n}\nclass Bag\n{\n    const SIZE = 5;\n    function f() { return self::SIZE; }\n}\n"),
        ];
        for (n, s) in files {
            std::fs::write(dir.join(n), s).unwrap();
        }
        let mut h = Harness::new(&dir, None);
        h.settle(Duration::from_secs(10));
        let mut usages = |file: &str, line: usize, name: &str| -> Vec<(String, usize)> {
            h.open(&dir.join(file));
            h.settle(Duration::from_secs(5));
            let t = h.app.editor().unwrap();
            let col = t.doc.line_text(line).find(name).unwrap();
            let p = t.doc.pos(line, col);
            t.doc.set_cursor(p, false);
            h.cmd(Cmd::GotoDeclaration);
            for _ in 0..100 {
                h.settle(Duration::from_millis(50));
                if matches!(&h.app.tabs[h.app.active], Tab::Search(s) if s.job.shared.lock().unwrap().done) {
                    break;
                }
            }
            let Tab::Search(s) = &h.app.tabs[h.app.active] else { panic!("{name} : pas d'onglet d'usages") };
            let mut v: Vec<(String, usize)> = s.job.shared.lock().unwrap().items.iter().map(|h| (h.path.display().to_string(), h.line)).collect();
            v.sort();
            v
        };
        let at = |v: &[(&str, usize)]| v.iter().map(|(p, l)| (p.to_string(), *l)).collect::<Vec<_>>();
        assert_eq!(usages("a.js", 3, "x"), at(&[("a.js", 4)]));
        assert_eq!(usages("a.js", 1, "shared"), at(&[("a.js", 1), ("b.js", 0), ("b.js", 1)]));
        assert_eq!(usages("c.php", 4, "SIZE"), at(&[("c.php", 5)]));
        assert_eq!(usages("c.php", 1, "LIMIT"), at(&[("c.php", 1), ("c.php", 5)]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Méthodes jamais utilisées : grisées (code PhpUnused), sauf celles qu'un appel, une
    /// chaîne `x@Classe`, un rappel `'x'` ou un `@noinspection PhpUnused` couvrent.
    #[test]
    fn unused_methods_are_faded() {
        let dir = std::env::temp_dir().join(format!("tenet-unused-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("client.php");
        let src = "<?php\nclass Client\n{\n    public function used()\n    {\n    }\n\n    public function orphan()\n    {\n    }\n\n    public function viaJs()\n    {\n    }\n\n    public function viaCallback()\n    {\n    }\n\n    /** @noinspection PhpUnused */\n    public function silenced()\n    {\n    }\n\n    public function __toString(): string\n    {\n        $this->used();\n        return array_map([$this, 'viaCallback'], [])[0] ?? '';\n    }\n}\n";
        std::fs::write(&a, src).unwrap();
        std::fs::write(dir.join("engine.js"), "call('viaJs@Client');\n").unwrap();
        let mut h = Harness::new(&dir, Some(&a));
        h.open(&a);
        let mut names: Vec<String> = Vec::new();
        for _ in 0..40 {
            h.settle(Duration::from_millis(250));
            names = h.app.active_diagnostics().iter().cloned().filter(|d| d.fades()).map(|d| d.message).collect();
            if !names.is_empty() {
                break;
            }
        }
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].contains("orphan") && names[0].ends_with("[PhpUnused]"), "{names:?}");
        // Le commentaire tapé au-dessus de la méthode, sur sa ligne (rien ne se décale) : elle
        // n'est plus grisée, sans attendre l'analyse.
        let faded = |h: &mut Harness| h.app.active_diagnostics().iter().filter(|d| d.fades()).count();
        {
            let t = h.app.editor().unwrap();
            let p = t.doc.line_start(6);
            t.doc.set_cursor(p, false);
            t.doc.type_text("    /** @noinspection PhpUnused */");
        }
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(faded(&mut h), 0);
        // Retiré : grisée de nouveau.
        {
            let t = h.app.editor().unwrap();
            let (a, b) = (t.doc.line_start(6), t.doc.line_start(7) - 1);
            t.doc.apply(vec![(a..b, String::new())], tenet_core::history::Kind::Other);
        }
        h.frame(Vec::new());
        h.frame(Vec::new());
        assert_eq!(faded(&mut h), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
