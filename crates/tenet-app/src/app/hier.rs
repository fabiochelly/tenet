//! Hiérarchie des types (Ctrl-Maj-H) et des appels (Ctrl-Alt-H), dans le panneau de gauche : un
//! arbre qui se déplie à la demande. Les types viennent de la hiérarchie de l'index ; les
//! appelants et les appelés, des références des fichiers (`usagesearch`), calculées sur un
//! autre fil à chaque dépliage.

use super::*;
use tenet_core::hierarchy::{Family, Hierarchy, TypeKind};
use tenet_core::typeinfer::Sym;
use tenet_core::usages::{MemberFilter, RefTarget, UsageKind, Want};

/// Une fonction ou méthode du projet : son fichier (relatif), sa classe, son nom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CallKey {
    rel: PathBuf,
    class: Option<String>,
    name: String,
}

#[derive(Clone, Debug)]
enum Expand {
    None,
    Supers(usize),
    Subs(usize),
    Callers(CallKey),
    Callees(CallKey),
}

/// Ce qu'affiche une ligne de l'arbre.
#[derive(Clone, Debug)]
pub(super) struct NodeData {
    label: String,
    detail: String,
    icon: Icon,
    path: PathBuf,
    line: usize,
    name: String,
    expand: Expand,
}

type Slot = Arc<Mutex<Option<Vec<NodeData>>>>;

pub(super) struct Node {
    data: NodeData,
    children: Option<Vec<Node>>,
    open: bool,
    job: Option<Slot>,
}

impl Node {
    fn new(data: NodeData) -> Self {
        Self { data, children: None, open: false, job: None }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Types,
    Callers,
    Callees,
}

/// Le contenu du panneau « Hiérarchie ».
pub(super) struct HierView {
    mode: Mode,
    title: String,
    roots: Vec<Node>,
    /// L'index de départ : les rangs des types s'y rapportent.
    index: Arc<crate::project::ProjectIndex>,
    /// La méthode de départ (hiérarchie des appels), pour passer des appelants aux appelés.
    call: Option<NodeData>,
    selected: Option<(PathBuf, usize)>,
}

fn type_icon(h: &Hierarchy, id: usize) -> Icon {
    let d = &h.types[id].decl;
    match d.kind {
        TypeKind::Interface => Icon::IjInterface,
        TypeKind::Enum => Icon::IjEnum,
        TypeKind::Trait => Icon::IjModule,
        _ if d.is_abstract => Icon::IjClassAbstract,
        _ => Icon::IjClass,
    }
}

fn type_node(root: &Path, h: &Hierarchy, id: usize, expand: Expand) -> NodeData {
    let t = &h.types[id];
    NodeData { label: t.decl.name.clone(), detail: format!("{}:{}", t.path.display(), t.decl.line + 1), icon: type_icon(h, id), path: root.join(&t.path), line: t.decl.line, name: t.decl.name.clone(), expand }
}

/// Les enfants d'un nœud, calculés sur ce fil (types) ou à lancer sur un autre (appels).
fn children_now(root: &Path, h: &Hierarchy, e: &Expand) -> Option<Vec<NodeData>> {
    match e {
        Expand::None => Some(Vec::new()),
        Expand::Supers(id) => Some(h.supers(*id).into_iter().map(|(p, _)| type_node(root, h, p, Expand::Supers(p))).collect()),
        Expand::Subs(id) => {
            let mut v: Vec<NodeData> = h.subs(*id).into_iter().map(|(c, _)| type_node(root, h, c, Expand::Subs(c))).collect();
            v.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
            Some(v)
        }
        Expand::Callers(_) | Expand::Callees(_) => None,
    }
}

fn callable_label(class: Option<&str>, name: &str) -> String {
    match class {
        Some(c) => format!("{c}::{name}"),
        None => format!("{name}()"),
    }
}

/// La cible « usages de cette fonction ou méthode ».
fn call_target(h: &Hierarchy, key: &CallKey) -> Option<crate::usagesearch::Target> {
    let family = Family::of(Language::from_path(&key.rel))?;
    Some(match &key.class {
        Some(c) => {
            let decl = h.find_one(family, c, Some(&key.rel)).and_then(|id| h.resolve_method(id, &key.name));
            let filter = Some(MemberFilter::new(h, family, &key.name, decl, Some(c)));
            crate::usagesearch::Target { want: Want::Member { name: key.name.clone(), decl, class: Some(c.clone()) }, family, filter }
        }
        None => crate::usagesearch::Target { want: Want::Function { name: key.name.clone() }, family, filter: None },
    })
}

/// Les fonctions et méthodes qui appellent `key`.
fn callers(index: &Arc<crate::project::ProjectIndex>, cache: &crate::usagesearch::RefCache, root: &Path, key: &CallKey) -> Vec<NodeData> {
    let Some(target) = call_target(&index.hierarchy, key) else { return Vec::new() };
    let name = target.name().to_string();
    let files = crate::usagesearch::candidates(index, cache, root, target.family, &[&name], &HashMap::new());
    let found: Mutex<Vec<NodeData>> = Mutex::new(Vec::new());
    crate::usagesearch::for_each_parsed(index, cache, root, &files, &std::sync::atomic::AtomicBool::new(false), &|rel, p| {
        // (rang de la fonction appelante) → (ligne du premier appel, nombre)
        let mut by: BTreeMap<Option<u32>, (usize, usize)> = BTreeMap::new();
        for s in &p.refs.sites {
            if !matches!(s.kind, UsageKind::Call) || target.matches(&p.refs, s).is_none() {
                continue;
            }
            let e = by.entry(s.caller).or_insert((s.line as usize, 0));
            e.1 += 1;
        }
        let mut out = found.lock().unwrap();
        for (caller, (line, n)) in by {
            let times = if n > 1 { format!("  ×{n}") } else { String::new() };
            match caller.and_then(|c| p.refs.callables.get(c as usize)) {
                Some(c) => out.push(NodeData {
                    label: callable_label(c.class.map(|k| p.refs.name(k)), p.refs.name(c.name)),
                    detail: format!("{}:{}{times}", rel.display(), line + 1),
                    icon: if c.class.is_some() { Icon::IjMethod } else { Icon::IjFunction },
                    path: root.join(rel),
                    line,
                    name: name.clone(),
                    expand: Expand::Callers(CallKey { rel: rel.to_path_buf(), class: c.class.map(|k| p.refs.name(k).to_string()), name: p.refs.name(c.name).to_string() }),
                }),
                // Code au niveau du fichier (script).
                None => out.push(NodeData {
                    label: rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    detail: format!("{}:{}{times}", rel.display(), line + 1),
                    icon: icons::file_icon(&rel.to_string_lossy()),
                    path: root.join(rel),
                    line,
                    name: name.clone(),
                    expand: Expand::None,
                }),
            }
        }
    });
    let mut v = found.into_inner().unwrap();
    v.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()).then(a.detail.cmp(&b.detail)));
    v
}

/// Les fonctions et méthodes que `key` appelle, dans l'ordre de leur premier appel.
fn callees(index: &Arc<crate::project::ProjectIndex>, cache: &crate::usagesearch::RefCache, root: &Path, key: &CallKey) -> Vec<NodeData> {
    let Some(family) = Family::of(Language::from_path(&key.rel)) else { return Vec::new() };
    let Some(p) = cache.get(index, root, &key.rel, None) else { return Vec::new() };
    let Some(me) = p.refs.callables.iter().position(|c| c.class.map(|k| p.refs.name(k)) == key.class.as_deref() && family.same(p.refs.name(c.name), &key.name)) else { return Vec::new() };
    let h = &index.hierarchy;
    let mut out: Vec<NodeData> = Vec::new();
    for s in p.refs.sites.iter().filter(|s| s.caller == Some(me as u32) && matches!(s.kind, UsageKind::Call | UsageKind::New)) {
        let s_name = p.refs.name(s.name);
        let node = match (s.target, s.kind) {
            (RefTarget::Member(Some(c)), _) => {
                let c = p.refs.name(c);
                let decl = h.find_one(family, c, Some(&key.rel)).and_then(|id| h.resolve_method(id, s_name));
                match decl {
                    Some(m) => {
                        let t = &h.types[m.type_id];
                        let d = h.method_decl(m);
                        NodeData {
                            label: callable_label(Some(&t.decl.name), &d.name),
                            detail: format!("{}:{}", t.path.display(), d.line + 1),
                            icon: Icon::IjMethod,
                            path: root.join(&t.path),
                            line: d.line,
                            name: d.name.clone(),
                            expand: Expand::Callees(CallKey { rel: t.path.to_path_buf(), class: Some(t.decl.name.clone()), name: d.name.clone() }),
                        }
                    }
                    None => NodeData { label: callable_label(Some(c), s_name), detail: t("hors du projet").into(), icon: Icon::IjMethod, path: root.join(&key.rel), line: s.line as usize, name: s_name.to_string(), expand: Expand::None },
                }
            }
            (RefTarget::Member(None), _) => NodeData { label: format!("?->{s_name}()"), detail: t("receveur inconnu").into(), icon: Icon::IjMethod, path: root.join(&key.rel), line: s.line as usize, name: s_name.to_string(), expand: Expand::None },
            (RefTarget::Function, _) => match index.lookup(s_name).into_iter().find(|x| x.kind == tenet_core::index::SymbolKind::Function) {
                Some(f) => NodeData {
                    label: callable_label(None, &f.name),
                    detail: format!("{}:{}", f.path.display(), f.line + 1),
                    icon: Icon::IjFunction,
                    path: root.join(&f.path),
                    line: f.line,
                    name: f.name.to_string(),
                    expand: Expand::Callees(CallKey { rel: f.path.to_path_buf(), class: None, name: f.name.to_string() }),
                },
                None => continue,
            },
            (RefTarget::Class, UsageKind::New) => match h.find_one(family, s_name, None) {
                Some(id) => {
                    let mut n = type_node(root, h, id, Expand::None);
                    n.label = format!("new {}", n.label);
                    n
                }
                None => continue,
            },
            _ => continue,
        };
        if !out.iter().any(|o| o.label == node.label && o.detail == node.detail) {
            out.push(node);
        }
    }
    out
}

impl App {
    /// Ctrl-Maj-H : hiérarchie du type sous le curseur (ou de la classe qui le contient).
    pub(super) fn open_type_hierarchy(&mut self) {
        let Some(index) = self.indexer.current() else {
            self.message = Some((t("Index du projet en cours de construction…").into(), false));
            return;
        };
        let found = self.with_infer(None, |inf, root, byte, h, family, rel| {
            let name = match inf.symbol_at(root, byte) {
                Some(Sym::Class { name, .. }) => Some(name),
                _ => None,
            }
            .or_else(|| inf.type_at(root, byte))
            .or_else(|| inf.enclosing_class(tenet_core::typeinfer::node_at(root, inf.src, byte)?))?;
            h.find_one(family, &name, rel)
        });
        let Some(id) = found else {
            self.message = Some((t("Aucune classe sous le curseur").into(), false));
            return;
        };
        let root = self.root.clone();
        let h = &index.hierarchy;
        let mut top = Node::new(type_node(&root, h, id, Expand::Subs(id)));
        top.children = children_now(&root, h, &top.data.expand).map(|v| v.into_iter().map(Node::new).collect());
        top.open = true;
        let mut sup = Node::new(NodeData { label: t("Parents").into(), detail: String::new(), icon: Icon::IjClassAbstract, path: top.data.path.clone(), line: top.data.line, name: top.data.name.clone(), expand: Expand::Supers(id) });
        sup.children = children_now(&root, h, &sup.data.expand).map(|v| v.into_iter().map(Node::new).collect());
        sup.open = true;
        let title = tr!("Hiérarchie de {}", h.types[id].decl.name);
        self.hier = Some(HierView { mode: Mode::Types, title, roots: vec![top, sup], index, call: None, selected: None });
        self.side_view = SideView::Hierarchy;
        self.show_tree = true;
    }

    /// Ctrl-Alt-H : hiérarchie des appels de la méthode sous le curseur (ou qui le contient).
    pub(super) fn open_call_hierarchy(&mut self, ctx: &egui::Context, callers_mode: bool) {
        let Some(index) = self.indexer.current() else {
            self.message = Some((t("Index du projet en cours de construction…").into(), false));
            return;
        };
        let root = self.root.clone();
        let found = self.with_infer(None, |inf, tree, byte, h, family, rel| {
            let (class, name) = match inf.symbol_at(tree, byte) {
                Some(Sym::Member { name, class, call: true, .. }) => (class, name),
                Some(Sym::Function { name, .. }) => (None, name),
                _ => {
                    // La fonction ou méthode qui contient le curseur.
                    let mut n = tenet_core::typeinfer::node_at(tree, inf.src, byte)?;
                    loop {
                        if matches!(n.kind(), "method_declaration" | "function_definition" | "method_definition" | "function_declaration")
                            && let Some(nm) = n.child_by_field_name("name")
                        {
                            break (inf.enclosing_class(n), std::str::from_utf8(&inf.src[nm.byte_range()]).unwrap_or("").to_string());
                        }
                        n = n.parent()?;
                    }
                }
            };
            // Le fichier de la déclaration : celui de la méthode atteinte, sinon le fichier courant.
            let (decl_rel, class, line) = match class.as_deref().and_then(|c| h.find_one(family, c, rel)).and_then(|id| h.resolve_method(id, &name)) {
                Some(m) => (h.types[m.type_id].path.to_path_buf(), Some(h.types[m.type_id].decl.name.clone()), h.method_decl(m).line),
                None => (rel?.to_path_buf(), class, 0),
            };
            Some((CallKey { rel: decl_rel, class, name }, line))
        });
        let Some((key, line)) = found else {
            self.message = Some((t("Aucune fonction sous le curseur").into(), false));
            return;
        };
        let data = NodeData {
            label: callable_label(key.class.as_deref(), &key.name),
            detail: format!("{}:{}", key.rel.display(), line + 1),
            icon: if key.class.is_some() { Icon::IjMethod } else { Icon::IjFunction },
            path: root.join(&key.rel),
            line,
            name: key.name.clone(),
            expand: if callers_mode { Expand::Callers(key.clone()) } else { Expand::Callees(key.clone()) },
        };
        let mode = if callers_mode { Mode::Callers } else { Mode::Callees };
        let title = tr!("Appels de {}", data.label);
        let mut view = HierView { mode, title, roots: vec![Node::new(data.clone())], index, call: Some(data), selected: None };
        let cache = self.ref_cache.clone();
        expand(ctx, &mut view.roots[0], &view.index, &cache, &root);
        self.hier = Some(view);
        self.side_view = SideView::Hierarchy;
        self.show_tree = true;
    }

    /// Le panneau « Hiérarchie ».
    pub(super) fn hierarchy_view(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let title = self.hier.as_ref().map_or_else(|| t("Hiérarchie").to_string(), |h| h.title.clone());
        let is_call = self.hier.as_ref().is_some_and(|h| h.mode != Mode::Types);
        let buttons: Vec<(Icon, &str)> = if is_call { vec![(Icon::Pull, t("Appelés")), (Icon::Push, t("Appelants"))] } else { Vec::new() };
        let hit = Self::side_head(ctx, ui, &title, &buttons);
        if let Some(k) = hit
            && let Some(view) = &self.hier
            && let Some(call) = view.call.clone()
        {
            let callers_mode = k == 1;
            let (Expand::Callers(key) | Expand::Callees(key)) = call.expand.clone() else { return };
            let mut data = call;
            data.expand = if callers_mode { Expand::Callers(key) } else { Expand::Callees(key) };
            let mut root = Node::new(data.clone());
            let index = view.index.clone();
            expand(ctx, &mut root, &index, &self.ref_cache, &self.root);
            if let Some(v) = &mut self.hier {
                v.mode = if callers_mode { Mode::Callers } else { Mode::Callees };
                v.roots = vec![root];
                v.call = Some(data);
            }
        }
        let Some(view) = &mut self.hier else {
            ui.add_space(10.0);
            ui.label(RichText::new(format!("   {}", t("Ctrl-Maj-H : hiérarchie des types · Ctrl-Alt-H : des appels"))).color(theme::FAINT));
            return;
        };
        if view.mode != Mode::Types {
            let label = if view.mode == Mode::Callers { t("Appelants (qui appelle)") } else { t("Appelés (ce qu'elle appelle)") };
            ui.label(RichText::new(format!("   {label}")).size(11.5).color(theme::MUTED));
            ui.add_space(4.0);
        }
        let mut open: Option<(PathBuf, usize, String)> = None;
        let (cache, root) = (self.ref_cache.clone(), self.root.clone());
        let index = view.index.clone();
        let selected = &mut view.selected;
        egui::ScrollArea::vertical().id_salt("side-hierarchy").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            for n in &mut view.roots {
                rows(ctx, ui, n, 0, &index, &cache, &root, selected, &mut open);
            }
            ui.add_space(12.0);
        });
        if let Some((path, line, name)) = open {
            self.open_at_name(ctx, &path, line, &name);
        }
    }
}

/// Déplie un nœud : enfants immédiats (types) ou calcul lancé sur un autre fil (appels).
fn expand(ctx: &egui::Context, n: &mut Node, index: &Arc<crate::project::ProjectIndex>, cache: &crate::usagesearch::RefCache, root: &Path) {
    n.open = true;
    if n.children.is_some() || n.job.is_some() {
        return;
    }
    if let Some(v) = children_now(root, &index.hierarchy, &n.data.expand) {
        n.children = Some(v.into_iter().map(Node::new).collect());
        return;
    }
    let slot: Slot = Default::default();
    let (out, ctx, index, cache, root, e) = (slot.clone(), ctx.clone(), index.clone(), cache.clone(), root.to_path_buf(), n.data.expand.clone());
    std::thread::Builder::new()
        .name("tenet-hierarchy".into())
        .spawn(move || {
            let v = match &e {
                Expand::Callers(k) => callers(&index, &cache, &root, k),
                Expand::Callees(k) => callees(&index, &cache, &root, k),
                _ => Vec::new(),
            };
            *out.lock().unwrap() = Some(v);
            ctx.request_repaint();
        })
        .ok();
    n.job = Some(slot);
}

#[allow(clippy::too_many_arguments)]
fn rows(ctx: &egui::Context, ui: &mut Ui, n: &mut Node, depth: usize, index: &Arc<crate::project::ProjectIndex>, cache: &crate::usagesearch::RefCache, root: &Path, selected: &mut Option<(PathBuf, usize)>, open: &mut Option<(PathBuf, usize, String)>) {
    let arrived = n.job.as_ref().and_then(|slot| slot.lock().unwrap().take());
    if let Some(v) = arrived {
        n.children = Some(v.into_iter().map(Node::new).collect());
        n.job = None;
    }
    // Types : les enfants coûtent peu, on les connaît d'avance (pas de chevron sur une feuille).
    if n.children.is_none() && matches!(n.data.expand, Expand::Supers(_) | Expand::Subs(_)) {
        n.children = children_now(root, &index.hierarchy, &n.data.expand).map(|v| v.into_iter().map(Node::new).collect());
    }
    let leaf = matches!(n.data.expand, Expand::None) || n.children.as_ref().is_some_and(|c| c.is_empty());
    let indent = depth as f32 * 16.0 + 14.0;
    let active = selected.as_ref() == Some(&(n.data.path.clone(), n.data.line));
    let resp = App::side_row(ctx, ui, indent, Some(n.data.icon), &n.data.label, &n.data.detail, None, active);
    if !leaf {
        let c = pos2(resp.rect.min.x + indent + 2.0, resp.rect.center().y);
        icons::paint(ui.painter(), if n.open { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::from_center_size(c, vec2(11.0, 11.0)), theme::DECOR);
    }
    if n.job.is_some() {
        let tt = ui.input(|i| i.time) as f32;
        ui.painter().circle_filled(pos2(resp.rect.max.x - 14.0, resp.rect.center().y), 3.0, theme::ACCENT.gamma_multiply(0.35 + 0.65 * (tt * 4.0).sin().abs()));
        ctx.request_repaint_after(std::time::Duration::from_millis(60));
    }
    if resp.double_clicked() {
        *open = Some((n.data.path.clone(), n.data.line, n.data.name.clone()));
    } else if resp.clicked() {
        *selected = Some((n.data.path.clone(), n.data.line));
        if n.open {
            n.open = false;
        } else {
            expand(ctx, n, index, cache, root);
        }
    }
    let resp = resp.on_hover_text(t("Double-clic : ouvrir"));
    let _ = resp;
    if n.open
        && let Some(children) = &mut n.children
    {
        if children.is_empty() && depth == 0 {
            ui.label(RichText::new(format!("{}{}", " ".repeat(10), t("(aucun)"))).size(12.0).color(theme::FAINT));
        }
        for c in children.iter_mut() {
            rows(ctx, ui, c, depth + 1, index, cache, root, selected, open);
        }
    }
}
