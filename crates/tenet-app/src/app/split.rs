//! Éditeurs côte à côte : la zone d'édition divisée en groupes d'onglets, côte à côte ou l'un
//! sous l'autre, autant qu'on veut (un arbre de divisions).
//!
//! Les onglets restent dans `App::tabs` (un seul par fichier : tout le code qui cherche un
//! fichier ouvert reste juste) ; un groupe n'en garde que les indices, son ordre et son onglet
//! affiché. `App::active` est toujours l'onglet affiché du groupe actif : `editor()` et tout ce
//! qui suppose « un seul onglet actif » parlent de lui.
//!
//! Un fichier ouvert dans deux groupes : le même `Document` (même texte, même historique),
//! deux vues. La vue « vivante » est dans l'onglet (`EditorTab::view`, et les sélections et
//! replis du document) ; celle de l'autre groupe est rangée (`Parked` : sa vue, et ses
//! sélections et replis dans `Document::views`, qui suivent les modifications). Afficher ou
//! activer un groupe échange les deux (`make_live`) : un échange de pointeurs, rien n'est recopié.

use super::*;

/// Hauteur de la barre d'onglets d'un groupe.
const BAR_H: f32 = 40.0;
/// Épaisseur de la zone de saisie d'un séparateur.
const GRIP: f32 = 6.0;

/// La disposition : un groupe (son id), ou une division en deux.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Node {
    Leaf(u64),
    /// `side` : côte à côte (sinon l'un sous l'autre) ; `ratio` : la part du premier.
    Split { side: bool, ratio: f32, a: Box<Node>, b: Box<Node> },
}

impl Node {
    /// Remplace la feuille `id` par une division (`id` d'abord, `new` ensuite).
    fn split_leaf(&mut self, id: u64, new: u64, side: bool) -> bool {
        match self {
            Node::Leaf(l) if *l == id => {
                *self = Node::Split { side, ratio: 0.5, a: Box::new(Node::Leaf(id)), b: Box::new(Node::Leaf(new)) };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => a.split_leaf(id, new, side) || b.split_leaf(id, new, side),
        }
    }

    /// Retire la feuille `id` : sa division laisse la place à l'autre moitié.
    fn remove_leaf(&mut self, id: u64) -> bool {
        let Node::Split { a, b, .. } = self else { return false };
        if **a == Node::Leaf(id) {
            *self = std::mem::replace(&mut **b, Node::Leaf(0));
            return true;
        }
        if **b == Node::Leaf(id) {
            *self = std::mem::replace(&mut **a, Node::Leaf(0));
            return true;
        }
        a.remove_leaf(id) || b.remove_leaf(id)
    }

    /// Les groupes dans l'ordre de lecture (gauche à droite, haut en bas).
    pub(super) fn leaves(&self, out: &mut Vec<u64>) {
        match self {
            Node::Leaf(id) => out.push(*id),
            Node::Split { a, b, .. } => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }

    /// Les rectangles des groupes et des séparateurs (chemin de la division : 0 = a, 1 = b).
    fn layout(&self, r: Rect, path: &mut Vec<u8>, leaves: &mut Vec<(u64, Rect)>, seps: &mut Vec<(Vec<u8>, bool, Rect, Rect)>) {
        match self {
            Node::Leaf(id) => leaves.push((*id, r)),
            Node::Split { side, ratio, a, b } => {
                let (ra, rb, sep) = if *side {
                    let x = (r.left() + r.width() * ratio).round();
                    (Rect::from_min_max(r.min, pos2(x, r.bottom())), Rect::from_min_max(pos2(x + 1.0, r.top()), r.max), Rect::from_min_max(pos2(x - GRIP / 2.0, r.top()), pos2(x + GRIP / 2.0, r.bottom())))
                } else {
                    let y = (r.top() + r.height() * ratio).round();
                    (Rect::from_min_max(r.min, pos2(r.right(), y)), Rect::from_min_max(pos2(r.left(), y + 1.0), r.max), Rect::from_min_max(pos2(r.left(), y - GRIP / 2.0), pos2(r.right(), y + GRIP / 2.0)))
                };
                seps.push((path.clone(), *side, r, sep));
                path.push(0);
                a.layout(ra, path, leaves, seps);
                path.pop();
                path.push(1);
                b.layout(rb, path, leaves, seps);
                path.pop();
            }
        }
    }

    fn at_path(&mut self, path: &[u8]) -> Option<&mut Node> {
        match path.split_first() {
            None => Some(self),
            Some((k, rest)) => match self {
                Node::Split { a, b, .. } => if *k == 0 { a } else { b }.at_path(rest),
                Node::Leaf(_) => None,
            },
        }
    }

    fn to_session(&self, ids: &[u64]) -> crate::settings::SplitLayout {
        match self {
            Node::Leaf(id) => crate::settings::SplitLayout::Group(ids.iter().position(|i| i == id).unwrap_or(0)),
            Node::Split { side, ratio, a, b } => crate::settings::SplitLayout::Split { side: *side, ratio: *ratio, a: Box::new(a.to_session(ids)), b: Box::new(b.to_session(ids)) },
        }
    }
}

/// La vue d'un éditeur rangée pendant qu'un autre groupe montre le même fichier.
pub(super) struct Parked {
    view: Box<EditorView>,
    /// Sa clé dans `Document::views` (sélections et replis).
    key: u64,
}

/// L'état de la barre d'onglets d'un groupe (voir les champs homonymes d'`App`).
#[derive(Default)]
struct BarState {
    overflow: bool,
    revealed: usize,
    menu: bool,
    menu_scroll: bool,
}

pub(super) struct Pane {
    pub id: u64,
    /// Ses onglets (indices dans `App::tabs`), dans l'ordre de sa barre.
    pub tabs: Vec<usize>,
    /// L'onglet affiché.
    pub active: usize,
    /// Les vues rangées de ses éditeurs (absent : la vue vivante est la sienne).
    parked: HashMap<usize, Parked>,
    /// Sa place à la dernière image (un clic dedans l'active).
    pub rect: Rect,
    bar: BarState,
}

impl Pane {
    fn new(id: u64, tabs: Vec<usize>, active: usize) -> Self {
        Self { id, tabs, active, parked: HashMap::new(), rect: Rect::NOTHING, bar: BarState { revealed: usize::MAX, ..Default::default() } }
    }

    /// Après le départ de l'onglet affiché : son voisin (celui de droite, sinon de gauche).
    fn fix_active(&mut self, gone_at: usize) {
        if !self.tabs.contains(&self.active) {
            self.active = self.tabs.get(gone_at.min(self.tabs.len().saturating_sub(1))).copied().unwrap_or(0);
        }
    }
}

pub(super) struct Split {
    pub panes: Vec<Pane>,
    /// Le groupe actif (indice dans `panes`).
    pub focus: usize,
    pub root: Node,
    next_id: u64,
    /// Les séparateurs à la dernière image (un clic dessus n'active pas de groupe).
    grips: Vec<Rect>,
}

impl Split {
    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.panes.iter().position(|p| p.id == id)
    }

    /// Le groupe qui a la vue vivante de l'onglet.
    pub(super) fn live_pane(&self, tab: usize) -> Option<usize> {
        self.panes.iter().position(|p| p.tabs.contains(&tab) && !p.parked.contains_key(&tab))
    }

    /// Le groupe suivant dans l'ordre de lecture.
    fn next_of(&self, p: usize) -> usize {
        let mut order = Vec::new();
        self.root.leaves(&mut order);
        let at = order.iter().position(|&id| id == self.panes[p].id).unwrap_or(0);
        let id = order[(at + 1) % order.len()];
        self.index_of(id).unwrap_or(0)
    }
}

/// Où un onglet glissé tomberait : un groupe, et le bord à diviser (None : au milieu).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

/// Un onglet en cours de glisser : (groupe d'origine, onglet).
pub(super) type TabDrag = (u64, usize);

impl App {
    // ---------------------------------------------------------------- liste des onglets

    /// Ajoute un onglet : dans le groupe actif, à droite de son onglet affiché.
    pub(super) fn insert_tab(&mut self, at: usize, tab: Tab) {
        let at = at.min(self.tabs.len());
        self.tabs.insert(at, tab);
        let Some(sp) = &mut self.split else { return };
        let shift = |i: usize| if i >= at { i + 1 } else { i };
        for p in &mut sp.panes {
            for i in &mut p.tabs {
                *i = shift(*i);
            }
            p.active = shift(p.active);
            p.bar.revealed = usize::MAX;
            p.parked = std::mem::take(&mut p.parked).into_iter().map(|(i, v)| (shift(i), v)).collect();
        }
        let f = &mut sp.panes[sp.focus];
        let pos = f.tabs.iter().position(|&i| i == f.active).map_or(f.tabs.len(), |k| k + 1);
        f.tabs.insert(pos, at);
    }

    pub(super) fn push_tab(&mut self, tab: Tab) {
        self.insert_tab(self.tabs.len(), tab);
    }

    /// Retire un onglet de la liste, et de tous les groupes ; un groupe vidé disparaît.
    pub(super) fn remove_tab(&mut self, index: usize) -> Tab {
        if let Some(sp) = &mut self.split {
            let shift = |i: usize| if i > index { i - 1 } else { i };
            for p in &mut sp.panes {
                let at = p.tabs.iter().position(|&i| i == index);
                p.tabs.retain(|&i| i != index);
                p.parked.remove(&index);
                if let Some(at) = at {
                    p.fix_active(at);
                }
                for i in &mut p.tabs {
                    *i = shift(*i);
                }
                p.active = shift(p.active);
                p.bar.revealed = usize::MAX;
                p.parked = std::mem::take(&mut p.parked).into_iter().map(|(i, v)| (shift(i), v)).collect();
            }
        }
        let tab = self.tabs.remove(index);
        // Sans réordonner : l'appelant parcourt peut-être les onglets par indice.
        self.drop_empty_panes(false);
        tab
    }

    pub(super) fn clear_tabs(&mut self) {
        // Changement de projet : les documents sont libérés sur un autre fil.
        for tab in std::mem::take(&mut self.tabs) {
            super::drop_later(tab);
        }
        self.split = None;
    }

    /// Les groupes vides disparaissent ; un seul groupe restant : plus de division (voir
    /// `unsplit` pour `reorder`).
    fn drop_empty_panes(&mut self, reorder: bool) {
        let Some(sp) = &mut self.split else { return };
        while sp.panes.len() > 1
            && let Some(p) = sp.panes.iter().position(|p| p.tabs.is_empty())
        {
            let id = sp.panes[p].id;
            sp.root.remove_leaf(id);
            sp.panes.remove(p);
            if sp.focus > p || sp.focus >= sp.panes.len() {
                sp.focus = sp.focus.saturating_sub(1);
            }
        }
        if sp.panes.len() <= 1 || self.tabs.is_empty() {
            self.unsplit(reorder);
        }
    }

    /// Plus qu'un groupe : retour à la barre unique. `reorder` : dans l'ordre de ce groupe, son
    /// onglet affiché devenant l'actif ; sinon `active` est laissé à l'appelant (qui retire un
    /// onglet et recale lui-même l'indice).
    fn unsplit(&mut self, reorder: bool) {
        let Some(mut sp) = self.split.take() else { return };
        let Some(pane) = sp.panes.pop() else { return };
        // Un seul groupe ne montre un fichier qu'une fois : aucune vue rangée ne reste.
        for (i, parked) in pane.parked {
            if let Some(Tab::Editor(t)) = self.tabs.get_mut(i) {
                t.doc.remove_view(parked.key);
            }
        }
        if !reorder {
            self.tabs_revealed = usize::MAX;
            return;
        }
        if pane.tabs.len() == self.tabs.len() {
            // L'ordre du groupe devient celui de la barre.
            let mut old: Vec<Option<Tab>> = std::mem::take(&mut self.tabs).into_iter().map(Some).collect();
            let mut tabs = Vec::with_capacity(old.len());
            let mut active = 0;
            for &i in &pane.tabs {
                if let Some(t) = old.get_mut(i).and_then(Option::take) {
                    if i == pane.active {
                        active = tabs.len();
                    }
                    tabs.push(t);
                }
            }
            tabs.extend(old.into_iter().flatten());
            self.tabs = tabs;
            self.active = active;
        } else if pane.tabs.contains(&pane.active) {
            self.active = pane.active;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        self.tabs_revealed = usize::MAX;
    }

    // ---------------------------------------------------------------- vues

    /// La vue du groupe `p` sur l'onglet `tab` devient la vivante (celle de l'onglet).
    pub(super) fn make_live(&mut self, p: usize, tab: usize) {
        let Some(sp) = &mut self.split else { return };
        if !sp.panes.get(p).is_some_and(|pane| pane.parked.contains_key(&tab)) {
            return;
        }
        // Cherché avant de retirer la vue rangée de `p` (sans elle, `p` passerait pour vivant).
        let live = sp.live_pane(tab);
        let Some(mut parked) = sp.panes[p].parked.remove(&tab) else { return };
        let Some(q) = live.filter(|&q| q != p) else {
            // Personne d'autre : la vue rangée redevient simplement la vivante.
            if let Some(Tab::Editor(t)) = self.tabs.get_mut(tab) {
                std::mem::swap(&mut t.view, &mut *parked.view);
                t.doc.swap_view(parked.key);
                t.doc.remove_view(parked.key);
            }
            return;
        };
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(tab) {
            std::mem::swap(&mut t.view, &mut *parked.view);
            t.doc.swap_view(parked.key);
            sp.panes[q].parked.insert(tab, parked);
        }
    }

    /// Une nouvelle vue de l'éditeur `tab` : les curseurs, replis et défilement de la vivante.
    fn new_view(&mut self, tab: usize) -> Option<Parked> {
        let key = self.split.as_mut()?.new_id();
        let Some(Tab::Editor(t)) = self.tabs.get_mut(tab) else { return None };
        t.doc.add_view(key);
        let mut view = Box::new(EditorView::default());
        view.soft_wrap = t.view.soft_wrap;
        view.index = t.view.index.clone();
        view.symbols = t.view.symbols.clone();
        view.restore_scroll(t.view.scroll_y());
        Some(Parked { view, key })
    }

    /// Crée la division (un seul groupe, tous les onglets) si elle n'existe pas.
    fn ensure_split(&mut self) {
        if self.split.is_some() {
            return;
        }
        let mut pane = Pane::new(1, (0..self.tabs.len()).collect(), self.active);
        pane.bar = BarState { overflow: self.tabs_overflow, revealed: self.tabs_revealed, menu: false, menu_scroll: false };
        self.split = Some(Split { panes: vec![pane], focus: 0, root: Node::Leaf(1), next_id: 1, grips: Vec::new() });
    }

    /// Le groupe `p` devient l'actif, sur son onglet `tab`.
    pub(super) fn focus_pane_tab(&mut self, p: usize, tab: usize) {
        let Some(sp) = &mut self.split else {
            self.active = tab;
            return;
        };
        if p >= sp.panes.len() || !sp.panes[p].tabs.contains(&tab) {
            return;
        }
        sp.focus = p;
        sp.panes[p].active = tab;
        self.make_live(p, tab);
        self.active = tab;
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(tab) {
            t.view.focus();
        }
    }

    // ---------------------------------------------------------------- commandes

    /// « Diviser à droite » / « Diviser en bas » : un nouveau groupe montre l'onglet actif (une
    /// deuxième vue du fichier ; un autre onglet y est déplacé, s'il n'est pas seul).
    pub(super) fn split_active(&mut self, side: bool) {
        if self.tabs.is_empty() {
            return;
        }
        self.ensure_split();
        let tab = self.active;
        let is_editor = matches!(self.tabs.get(tab), Some(Tab::Editor(_)));
        let Some(sp) = &mut self.split else { return };
        let f = sp.focus;
        if !is_editor && sp.panes[f].tabs.len() < 2 {
            if sp.panes.len() < 2 {
                self.split = None;
            }
            self.message = Some((t("Cet onglet ne peut pas s'ouvrir deux fois : divisez depuis un éditeur").into(), false));
            return;
        }
        let id = sp.new_id();
        let src = sp.panes[f].id;
        sp.root.split_leaf(src, id, side);
        sp.panes.push(Pane::new(id, Vec::new(), tab));
        let new = sp.panes.len() - 1;
        if is_editor {
            let parked = self.new_view(tab);
            let Some(sp) = &mut self.split else { return };
            sp.panes[new].tabs.push(tab);
            if let Some(parked) = parked {
                sp.panes[new].parked.insert(tab, parked);
            }
        } else {
            self.move_tab(f, new, tab);
        }
        self.focus_pane_tab(new, tab);
    }

    /// Déplace l'onglet `tab` du groupe `from` au groupe `to` (déjà là : la vue de `from` est
    /// simplement fermée).
    pub(super) fn move_tab(&mut self, from: usize, to: usize, tab: usize) {
        let Some(sp) = &mut self.split else { return };
        if from == to || from >= sp.panes.len() || to >= sp.panes.len() || !sp.panes[from].tabs.contains(&tab) {
            return;
        }
        if sp.panes[to].tabs.contains(&tab) {
            // La vue de `to` devient la vivante, puis celle de `from` (rangée) est fermée.
            self.make_live(to, tab);
            let Some(sp) = &mut self.split else { return };
            Self::drop_view(&mut self.tabs, &mut sp.panes[from], tab);
        } else {
            let at = sp.panes[from].tabs.iter().position(|&i| i == tab).unwrap_or(0);
            sp.panes[from].tabs.retain(|&i| i != tab);
            sp.panes[from].fix_active(at);
            if let Some(parked) = sp.panes[from].parked.remove(&tab) {
                sp.panes[to].parked.insert(tab, parked);
            }
            let t = &mut sp.panes[to];
            let pos = t.tabs.iter().position(|&i| i == t.active).map_or(t.tabs.len(), |k| k + 1);
            t.tabs.insert(pos, tab);
        }
        let Some(sp) = &mut self.split else { return };
        // Affiché là où il arrive (et l'actif si la division se défait).
        sp.panes[to].active = tab;
        let to_id = sp.panes[to].id;
        self.drop_empty_panes(true);
        let to = self.split.as_ref().and_then(|sp| sp.index_of(to_id));
        match to {
            Some(to) => self.focus_pane_tab(to, tab),
            None => {
                if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
                    t.view.focus();
                }
            }
        }
    }

    /// Ferme la vue rangée de `tab` dans `pane` (une autre vue reste ailleurs).
    fn drop_view(tabs: &mut [Tab], pane: &mut Pane, tab: usize) {
        let at = pane.tabs.iter().position(|&i| i == tab).unwrap_or(0);
        pane.tabs.retain(|&i| i != tab);
        if let Some(parked) = pane.parked.remove(&tab)
            && let Some(Tab::Editor(t)) = tabs.get_mut(tab)
        {
            t.doc.remove_view(parked.key);
        }
        pane.fix_active(at);
    }

    /// « Déplacer l'onglet dans l'autre groupe » : vers le groupe suivant ; sans division, en
    /// crée une à droite.
    pub(super) fn move_to_other_group(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        if self.split.is_none() {
            if self.tabs.len() < 2 {
                // Un seul onglet : le déplacer laisserait un groupe vide ; une seconde vue.
                if matches!(self.tabs.get(self.active), Some(Tab::Editor(_))) {
                    self.split_active(true);
                }
                return;
            }
            self.ensure_split();
            let active = self.active;
            let Some(sp) = &mut self.split else { return };
            let id = sp.new_id();
            sp.root.split_leaf(1, id, true);
            sp.panes.push(Pane::new(id, Vec::new(), active));
            self.move_tab(0, 1, active);
            return;
        }
        let Some(sp) = &self.split else { return };
        let (from, to) = (sp.focus, sp.next_of(sp.focus));
        self.move_tab(from, to, self.active);
    }

    /// « Fermer le groupe » : ses onglets passent dans le groupe suivant (rien n'est fermé).
    pub(super) fn close_group(&mut self) {
        let Some(sp) = &self.split else { return };
        let from = sp.focus;
        let (from_id, to_id) = (sp.panes[from].id, sp.panes[sp.next_of(from)].id);
        let tabs = sp.panes[from].tabs.clone();
        let shown = sp.panes[from].active;
        for tab in tabs {
            let Some(sp) = &self.split else { break };
            let (Some(f), Some(t)) = (sp.index_of(from_id), sp.index_of(to_id)) else { break };
            self.move_tab(f, t, tab);
        }
        match self.split.as_ref().and_then(|sp| sp.index_of(to_id)) {
            Some(to) => {
                let tab = self.split.as_ref().map_or(shown, |sp| sp.panes[to].active);
                self.focus_pane_tab(to, tab);
            }
            None => {
                // Division défaite : l'onglet qu'il montrait reste l'actif.
                if let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) {
                    t.view.focus();
                }
            }
        }
    }

    /// « Groupe suivant » : le groupe suivant dans l'ordre de lecture devient l'actif.
    pub(super) fn focus_next_group(&mut self) {
        let Some(sp) = &self.split else { return };
        let next = sp.next_of(sp.focus);
        let tab = sp.panes[next].active;
        self.focus_pane_tab(next, tab);
    }

    /// Fermer l'onglet `index` dans le groupe actif quand un autre groupe le montre aussi : seule
    /// cette vue se ferme. Vrai si c'est fait (l'onglet reste ouvert ailleurs).
    pub(super) fn close_view_only(&mut self, index: usize) -> bool {
        let Some(sp) = &self.split else { return false };
        let holders: Vec<usize> = (0..sp.panes.len()).filter(|&p| sp.panes[p].tabs.contains(&index)).collect();
        if holders.len() < 2 {
            return false;
        }
        let p = if holders.contains(&sp.focus) { sp.focus } else { holders[0] };
        let other = holders.into_iter().find(|&q| q != p).unwrap_or(0);
        self.make_live(other, index);
        let Some(sp) = &mut self.split else { return false };
        Self::drop_view(&mut self.tabs, &mut sp.panes[p], index);
        let id = sp.panes[p].id;
        self.drop_empty_panes(true);
        if let Some(sp) = &self.split {
            let p = sp.index_of(id).unwrap_or(sp.focus.min(sp.panes.len() - 1));
            let tab = sp.panes[p].active;
            self.focus_pane_tab(p, tab);
        }
        true
    }

    /// Onglet suivant / précédent, dans le groupe actif.
    pub(super) fn cycle_tab(&mut self, forward: bool) -> bool {
        let Some(sp) = &self.split else { return false };
        let f = sp.focus;
        let list = &sp.panes[f].tabs;
        let n = list.len();
        if n == 0 {
            return true;
        }
        let at = list.iter().position(|&i| i == self.active).unwrap_or(0);
        let tab = list[if forward { (at + 1) % n } else { (at + n - 1) % n }];
        self.focus_pane_tab(f, tab);
        true
    }

    // ---------------------------------------------------------------- image

    /// Avant la zone d'édition : un clic dans un autre groupe l'active ; un onglet activé ailleurs
    /// (ouverture, navigation…) active le groupe qui le montre.
    pub(super) fn split_sync(&mut self, ctx: &egui::Context) {
        let Some(sp) = &self.split else { return };
        if self.tabs.is_empty() || sp.panes.is_empty() {
            self.split = None;
            return;
        }
        // Un clic dans un autre groupe (pas dans une fenêtre posée dessus).
        let press = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None });
        if let Some(pos) = press
            && ctx.layer_id_at(pos).is_none_or(|l| l.order == egui::Order::Background)
            && !sp.grips.iter().any(|g| g.contains(pos))
            && let Some(q) = sp.panes.iter().position(|p| p.rect.contains(pos))
            && q != sp.focus
        {
            let tab = sp.panes[q].active;
            self.focus_pane_tab(q, tab);
            return;
        }
        let Some(sp) = &mut self.split else { return };
        let f = sp.focus.min(sp.panes.len() - 1);
        sp.focus = f;
        if self.active >= self.tabs.len() {
            self.active = sp.panes[f].active.min(self.tabs.len() - 1);
        }
        let a = self.active;
        if sp.panes[f].active == a && sp.live_pane(a) == Some(f) {
            return;
        }
        // Le groupe qui a la vue vivante : c'est elle qui vient de servir (curseur posé…).
        match sp.live_pane(a) {
            Some(q) => {
                sp.focus = q;
                sp.panes[q].active = a;
            }
            None => {
                // Inconnu des groupes (ne devrait pas arriver) : dans le groupe actif.
                sp.panes[f].tabs.push(a);
                sp.panes[f].active = a;
            }
        }
        if let Some(Tab::Editor(t)) = self.tabs.get_mut(a) {
            t.view.focus();
        }
    }

    /// La zone d'édition divisée : séparateurs, puis chaque groupe (barre d'onglets et onglet
    /// affiché), le groupe actif en dernier (sa vue reste la vivante pour la suite de l'image).
    pub(super) fn split_ui(&mut self, ctx: &egui::Context, ui: &mut Ui, metrics: &Metrics, area: &mut AreaOut, prof: &mut Option<crate::prof::Frame>) {
        let full = ui.max_rect();
        let Some(sp) = &mut self.split else { return };
        let (mut leaves, mut seps) = (Vec::new(), Vec::new());
        sp.root.layout(full, &mut Vec::new(), &mut leaves, &mut seps);
        let focus_id = sp.panes[sp.focus].id;
        let mut order: Vec<(u64, Rect)> = leaves.iter().copied().filter(|(id, _)| *id != focus_id).collect();
        order.extend(leaves.iter().copied().filter(|(id, _)| *id == focus_id));
        let style = TabStyle::parse(self.tab_style_preview.as_deref().unwrap_or(&self.settings.tab_style));
        for (id, rect) in order {
            let Some(sp) = &mut self.split else { break };
            let Some(p) = sp.index_of(id) else { continue };
            sp.panes[p].rect = rect;
            let tab = sp.panes[p].active;
            if tab >= self.tabs.len() {
                continue;
            }
            self.make_live(p, tab);
            self.active = tab;
            let focused = self.split.as_ref().is_some_and(|sp| sp.focus == p);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("pane", id)));
            child.set_clip_rect(rect.intersect(ui.clip_rect()));
            let bar = Rect::from_min_size(rect.min, vec2(rect.width(), BAR_H));
            child.painter().rect_filled(bar, 0.0, theme::FIELD);
            let mut bar_ui = child.new_child(egui::UiBuilder::new().max_rect(bar).id_salt("bar"));
            self.tab_bar(ctx, &mut bar_ui, Some(id));
            // Le groupe actif : un trait d'accent sous sa barre (sauf le style « chrome », dont
            // l'onglet actif se fond déjà dans l'éditeur).
            if focused && style != TabStyle::Chrome {
                child.painter().hline(bar.x_range(), bar.bottom() - 0.5, Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.55)));
            }
            // La barre a pu fermer l'onglet, le groupe, ou la division.
            let Some(sp) = &self.split else { break };
            let Some(p) = sp.index_of(id) else { continue };
            let tab = sp.panes[p].active;
            if tab >= self.tabs.len() {
                continue;
            }
            self.make_live(p, tab);
            self.active = tab;
            let focused = self.split.as_ref().is_some_and(|sp| sp.focus == p);
            // Un tableau colle au bord gauche du groupe (sa gouttière en est le bord).
            let left = if matches!(self.tabs.get(tab), Some(Tab::Sheet(_))) { 0.0 } else { 5.0 };
            let body = Rect::from_min_max(pos2(rect.left() + left, bar.bottom()), rect.max);
            let mut body_ui = child.new_child(egui::UiBuilder::new().max_rect(body).id_salt("body"));
            body_ui.set_clip_rect(body.intersect(child.clip_rect()));
            self.editor_area(ctx, &mut body_ui, metrics, focused, area, prof);
        }
        // Le groupe actif, dessiné en dernier : sa vue reste la vivante pour la suite.
        if let Some(sp) = &self.split {
            let f = sp.focus.min(sp.panes.len() - 1);
            let tab = sp.panes[f].active;
            if tab < self.tabs.len() {
                self.make_live(f, tab);
                self.active = tab;
            }
        }
        self.tab_drop_ui(ctx, ui);
        // Séparateurs, après les groupes (ils passent devant eux pour la souris) : glisser change
        // la proportion.
        let Some(sp) = &mut self.split else { return };
        sp.grips = seps.iter().map(|s| s.3).collect();
        for (path, side, parent, grip) in &seps {
            let id = ui.scope_id().with(("split-sep", path));
            let resp = ui.interact(*grip, id, Sense::drag());
            let hot = resp.hovered() || resp.dragged();
            if hot {
                ctx.set_cursor_icon(if *side { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical });
            }
            if resp.dragged()
                && let Some(p) = resp.interact_pointer_pos()
                && let Some(Node::Split { ratio, .. }) = sp.root.at_path(path)
            {
                let r = if *side { (p.x - parent.left()) / parent.width().max(1.0) } else { (p.y - parent.top()) / parent.height().max(1.0) };
                *ratio = r.clamp(0.1, 0.9);
            }
            let c = if hot { theme::ACCENT.gamma_multiply(0.8) } else { theme::BORDER_STRONG };
            let mid = grip.center();
            if *side {
                ui.painter().vline(mid.x.round() + 0.5, grip.y_range(), Stroke::new(1.0, c));
            } else {
                ui.painter().hline(grip.x_range(), mid.y.round() + 0.5, Stroke::new(1.0, c));
            }
        }
    }

    /// Échange l'état de la barre d'onglets d'`App` et celui du groupe `id` (avant et après son
    /// dessin).
    pub(super) fn swap_bar_state(&mut self, id: u64) {
        let Some(sp) = &mut self.split else { return };
        let Some(p) = sp.index_of(id) else { return };
        let b = &mut sp.panes[p].bar;
        std::mem::swap(&mut self.tabs_overflow, &mut b.overflow);
        std::mem::swap(&mut self.tabs_revealed, &mut b.revealed);
        std::mem::swap(&mut self.tab_menu, &mut b.menu);
        std::mem::swap(&mut self.tab_menu_scroll, &mut b.menu_scroll);
    }

    /// Les onglets du groupe `id` (toute la liste sans division).
    pub(super) fn bar_tabs(&self, pane: Option<u64>) -> Vec<usize> {
        match (pane, &self.split) {
            (Some(id), Some(sp)) => sp.index_of(id).map(|p| sp.panes[p].tabs.clone()).unwrap_or_default(),
            _ => (0..self.tabs.len()).collect(),
        }
    }

    /// Un onglet cliqué dans la barre du groupe `pane`.
    pub(super) fn bar_focus(&mut self, pane: Option<u64>, tab: usize) {
        match (pane, &self.split) {
            (Some(id), Some(sp)) => {
                if let Some(p) = sp.index_of(id) {
                    self.focus_pane_tab(p, tab);
                }
            }
            _ => {
                self.active = tab;
                if let Some(Tab::Editor(t)) = self.tabs.get_mut(tab) {
                    t.view.focus();
                }
            }
        }
    }

    // ---------------------------------------------------------------- glisser un onglet

    /// Le groupe et le bord sous le pointeur, pour un onglet lâché dans la zone d'édition.
    fn drop_target(&self, pos: egui::Pos2, area: Rect) -> Option<(Option<u64>, Option<Edge>)> {
        let (id, r) = match &self.split {
            Some(sp) => sp.panes.iter().find(|p| p.rect.contains(pos)).map(|p| (Some(p.id), p.rect))?,
            None => area.contains(pos).then_some((None, area))?,
        };
        // La barre d'onglets du groupe : pas un dépôt.
        let body = Rect::from_min_max(pos2(r.left(), r.top() + if self.split.is_some() { BAR_H } else { 0.0 }), r.max);
        if !body.contains(pos) {
            return None;
        }
        let (fx, fy) = ((pos.x - body.left()) / body.width().max(1.0), (pos.y - body.top()) / body.height().max(1.0));
        let edge = [(fx, Edge::Left), (1.0 - fx, Edge::Right), (fy, Edge::Top), (1.0 - fy, Edge::Bottom)].into_iter().filter(|(d, _)| *d < 0.25).min_by(|a, b| a.0.total_cmp(&b.0)).map(|(_, e)| e);
        Some((id, edge))
    }

    /// Le rectangle que prendrait l'onglet lâché là.
    fn drop_rect(&self, target: (Option<u64>, Option<Edge>), area: Rect) -> Rect {
        let r = match (target.0, &self.split) {
            (Some(id), Some(sp)) => sp.index_of(id).map_or(area, |p| sp.panes[p].rect),
            _ => area,
        };
        let r = Rect::from_min_max(pos2(r.left(), r.top() + if self.split.is_some() { BAR_H } else { 0.0 }), r.max);
        match target.1 {
            None => r,
            Some(Edge::Left) => Rect::from_min_max(r.min, pos2(r.center().x, r.bottom())),
            Some(Edge::Right) => Rect::from_min_max(pos2(r.center().x, r.top()), r.max),
            Some(Edge::Top) => Rect::from_min_max(r.min, pos2(r.right(), r.center().y)),
            Some(Edge::Bottom) => Rect::from_min_max(pos2(r.left(), r.center().y), r.max),
        }
    }

    /// Pendant le glisser d'un onglet : la zone de dépôt en surbrillance ; lâché, l'onglet va
    /// dans ce groupe, ou dans un nouveau groupe au bord visé.
    pub(super) fn tab_drop_ui(&mut self, ctx: &egui::Context, ui: &mut Ui) {
        let Some((from, tab)) = self.tab_drag else { return };
        let area = ui.max_rect();
        let pos = ctx.pointer_latest_pos();
        let released = ctx.input(|i| i.pointer.any_released() || !i.pointer.any_down());
        let target = pos.and_then(|p| self.drop_target(p, area));
        // Sans division, seul un bord a un sens (le milieu : le groupe d'où il vient).
        let target = target.filter(|t| t.1.is_some() || t.0.is_some_and(|id| id != from));
        if !released {
            if let Some(t) = target {
                let r = self.drop_rect(t, area).shrink(4.0);
                let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("tenet-tab-drop"));
                let pt = ctx.layer_painter(layer);
                pt.rect(r, 8.0, theme::ACCENT.gamma_multiply(0.14), Stroke::new(1.5, theme::ACCENT.gamma_multiply(0.7)), egui::StrokeKind::Inside);
            }
            ctx.request_repaint();
            return;
        }
        self.tab_drag = None;
        let Some((to, edge)) = target else { return };
        if tab >= self.tabs.len() {
            return;
        }
        self.ensure_split();
        let Some(sp) = &mut self.split else { return };
        // Sans division, le groupe unique a l'id 1.
        let from_p = sp.index_of(if from == 0 { 1 } else { from }).unwrap_or(0);
        let to_p = to.and_then(|id| sp.index_of(id)).unwrap_or(0);
        match edge {
            None => self.move_tab(from_p, to_p, tab),
            Some(e) => {
                let side = matches!(e, Edge::Left | Edge::Right);
                let first = matches!(e, Edge::Left | Edge::Top);
                // Le fichier reste dans son groupe s'il y est seul (deuxième vue), sinon il part.
                let alone = sp.panes[from_p].tabs.len() < 2;
                let target_id = sp.panes[to_p].id;
                let id = sp.new_id();
                sp.root.split_leaf(target_id, id, side);
                if first && let Some(Node::Split { a, b, .. }) = Self::find_split_of(&mut sp.root, target_id, id) {
                    std::mem::swap(a, b);
                }
                sp.panes.push(Pane::new(id, Vec::new(), tab));
                let new = sp.panes.len() - 1;
                let is_editor = matches!(self.tabs.get(tab), Some(Tab::Editor(_)));
                if alone && is_editor {
                    let parked = self.new_view(tab);
                    let Some(sp) = &mut self.split else { return };
                    sp.panes[new].tabs.push(tab);
                    if let Some(parked) = parked {
                        sp.panes[new].parked.insert(tab, parked);
                    }
                    self.focus_pane_tab(new, tab);
                } else if alone {
                    // Rien à déplacer : la division est défaite.
                    let Some(sp) = &mut self.split else { return };
                    sp.root.remove_leaf(id);
                    sp.panes.pop();
                    if sp.panes.len() < 2 {
                        self.unsplit(true);
                    }
                } else {
                    self.move_tab(from_p, new, tab);
                }
            }
        }
    }

    /// La division qui vient de mettre `a` et `b` côte à côte.
    fn find_split_of(node: &mut Node, a: u64, b: u64) -> Option<&mut Node> {
        let hit = matches!(node, Node::Split { a: x, b: y, .. } if **x == Node::Leaf(a) && **y == Node::Leaf(b));
        if hit {
            return Some(node);
        }
        match node {
            Node::Split { a: x, b: y, .. } => {
                if let Some(n) = Self::find_split_of(x, a, b) {
                    return Some(n);
                }
                Self::find_split_of(y, a, b)
            }
            Node::Leaf(_) => None,
        }
    }

    // ---------------------------------------------------------------- session

    pub(super) fn split_session(&self) -> Option<crate::settings::SplitSession> {
        let sp = self.split.as_ref()?;
        let path_of = |i: usize| -> Option<PathBuf> {
            match self.tabs.get(i)? {
                Tab::Editor(t) => t.doc.path.clone(),
                Tab::Sheet(s) if !s.big_text => s.path().map(Path::to_path_buf),
                Tab::Media(m) => Some(m.path.clone()),
                Tab::Hex(h) => Some(h.path.clone()),
                _ => None,
            }
        };
        let ids: Vec<u64> = sp.panes.iter().map(|p| p.id).collect();
        let groups = sp
            .panes
            .iter()
            .map(|p| crate::settings::GroupSession { files: p.tabs.iter().filter_map(|&i| path_of(i)).collect(), active: path_of(p.active) })
            .collect();
        Some(crate::settings::SplitSession { layout: sp.root.to_session(&ids), groups, focus: sp.focus })
    }

    /// Rétablit les groupes d'une session (les fichiers sont déjà ouverts).
    pub(super) fn restore_split(&mut self, s: &crate::settings::SplitSession) {
        if let Some(old) = self.split.take() {
            for pane in old.panes {
                for (i, parked) in pane.parked {
                    if let Some(Tab::Editor(t)) = self.tabs.get_mut(i) {
                        t.doc.remove_view(parked.key);
                    }
                }
            }
        }
        let find = |tabs: &[Tab], path: &Path| {
            tabs.iter().position(|t| match t {
                Tab::Editor(e) => e.doc.path.as_deref() == Some(path),
                Tab::Sheet(s) => s.path().is_some_and(|p| p == path || std::fs::canonicalize(path).is_ok_and(|c| c == p)),
                Tab::Media(m) => m.path == path,
                Tab::Hex(h) => h.path == path,
                _ => false,
            })
        };
        let groups: Vec<Vec<usize>> = s.groups.iter().map(|g| g.files.iter().filter_map(|f| find(&self.tabs, f)).collect::<Vec<_>>()).collect();
        if groups.iter().filter(|g| !g.is_empty()).count() < 2 {
            return;
        }
        let mut panes: Vec<Pane> = Vec::new();
        let mut next_id = 0;
        for (g, list) in s.groups.iter().zip(&groups) {
            next_id += 1;
            let mut list = list.clone();
            list.dedup();
            let active = g.active.as_deref().and_then(|a| find(&self.tabs, a)).filter(|a| list.contains(a)).or(list.first().copied()).unwrap_or(0);
            panes.push(Pane::new(next_id, list, active));
        }
        // Un onglet hors des groupes (session ancienne) : dans le premier.
        for i in 0..self.tabs.len() {
            if !panes.iter().any(|p| p.tabs.contains(&i)) {
                panes[0].tabs.push(i);
            }
        }
        let mut root = Self::layout_from(&s.layout, s.groups.len());
        for (k, p) in panes.iter().enumerate() {
            if p.tabs.is_empty() {
                root.remove_leaf(k as u64 + 1);
            }
        }
        let focus_id = panes.get(s.focus).filter(|p| !p.tabs.is_empty()).map_or(0, |p| p.id);
        panes.retain(|p| !p.tabs.is_empty());
        let mut have = Vec::new();
        root.leaves(&mut have);
        if have.len() != panes.len() || panes.iter().any(|p| !have.contains(&p.id)) {
            // Disposition illisible : les groupes côte à côte.
            root = Node::Leaf(panes[0].id);
            for w in panes.windows(2) {
                root.split_leaf(w[0].id, w[1].id, true);
            }
        }
        let focus = panes.iter().position(|p| p.id == focus_id).unwrap_or(0);
        self.split = Some(Split { panes, focus, root, next_id: next_id + 1, grips: Vec::new() });
        // Le premier groupe qui montre un fichier en a la vue vivante, les autres une copie.
        let n = self.split.as_ref().map_or(0, |sp| sp.panes.len());
        let mut seen = HashSet::new();
        for p in 0..n {
            let tabs = self.split.as_ref().map(|sp| sp.panes[p].tabs.clone()).unwrap_or_default();
            for tab in tabs {
                if !seen.insert(tab) {
                    let parked = self.new_view(tab);
                    if let (Some(sp), Some(parked)) = (&mut self.split, parked) {
                        sp.panes[p].parked.insert(tab, parked);
                    }
                }
            }
        }
        if let Some(sp) = &self.split {
            let tab = sp.panes[focus].active;
            self.focus_pane_tab(focus, tab);
        }
    }

    fn layout_from(l: &crate::settings::SplitLayout, n: usize) -> Node {
        match l {
            crate::settings::SplitLayout::Group(g) => Node::Leaf((*g).min(n.saturating_sub(1)) as u64 + 1),
            crate::settings::SplitLayout::Split { side, ratio, a, b } => Node::Split { side: *side, ratio: ratio.clamp(0.1, 0.9), a: Box::new(Self::layout_from(a, n)), b: Box::new(Self::layout_from(b, n)) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::bench::Harness;
    use super::*;
    use std::time::Duration;

    fn project(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tenet-split-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "un\ndeux\ntrois\nquatre\n").unwrap();
        std::fs::write(&b, "alpha\nbeta\n").unwrap();
        (dir, a, b)
    }

    fn text_of(h: &Harness, path: &Path) -> String {
        h.app.tabs.iter().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(path) => Some(e.doc.rope.to_string()),
            _ => None,
        }).unwrap_or_default()
    }

    fn panes(h: &Harness) -> Vec<Vec<usize>> {
        h.app.split.as_ref().map(|sp| sp.panes.iter().map(|p| p.tabs.clone()).collect()).unwrap_or_default()
    }

    /// Chaque onglet est dans un groupe au moins, et chaque fichier montré par plusieurs groupes
    /// a exactement une vue vivante ; l'onglet actif est celui du groupe actif.
    fn check(h: &Harness) {
        let Some(sp) = &h.app.split else { return };
        assert!(sp.panes.len() >= 2);
        for i in 0..h.app.tabs.len() {
            let holders = sp.panes.iter().filter(|p| p.tabs.contains(&i)).count();
            assert!(holders >= 1, "onglet {i} dans aucun groupe");
            let live = sp.panes.iter().filter(|p| p.tabs.contains(&i) && !p.parked.contains_key(&i)).count();
            assert_eq!(live, 1, "onglet {i} : {live} vues vivantes");
            if let Tab::Editor(t) = &h.app.tabs[i] {
                assert_eq!(t.doc.views.len(), holders - 1, "onglet {i} : vues rangées");
            }
        }
        assert_eq!(sp.panes[sp.focus].active, h.app.active);
        let mut ids = Vec::new();
        sp.root.leaves(&mut ids);
        assert_eq!(ids.len(), sp.panes.len());
    }

    /// Diviser : le même document dans deux groupes ; taper dans l'un se voit dans l'autre ; les
    /// curseurs restent à chacun ; fermer une vue garde l'autre ; fermer le dernier groupe défait
    /// la division.
    #[test]
    fn split_shares_the_document_and_keeps_views_apart() {
        let (dir, a, b) = project("share");
        let mut h = Harness::new(&dir, Some(&a));
        h.open(&a);
        h.open(&b);
        h.open(&a);
        h.settle(Duration::from_secs(5));
        assert!(h.app.split.is_none());
        let ia = h.app.active;
        h.cmd(Cmd::SplitRight);
        h.frame(Vec::new());
        check(&h);
        assert_eq!(panes(&h).len(), 2);
        assert_eq!(h.app.split.as_ref().unwrap().focus, 1);
        assert_eq!(panes(&h)[1], vec![ia]);
        // Le nouveau groupe : curseur en fin de fichier, et frappe.
        let t = h.app.editor().unwrap();
        let end = t.doc.rope.len_chars();
        t.doc.set_cursor(end, false);
        h.text("cinq");
        assert!(text_of(&h, &a).ends_with("quatre\ncinq"), "{:?}", text_of(&h, &a));
        // Un clic dans l'autre groupe l'active : même texte, son curseur au début (là où il
        // était, le clic tombant après la fin du texte… ou au début : il reste dans le premier
        // groupe).
        let left = h.app.split.as_ref().unwrap().panes[0].rect;
        assert!(left.width() > 100.0, "{left:?}");
        h.click(egui::pos2(left.center().x, left.bottom() - 20.0));
        h.frame(Vec::new());
        check(&h);
        assert_eq!(h.app.split.as_ref().unwrap().focus, 0, "le clic n'a pas activé le groupe");
        h.app.editor().unwrap().doc.set_cursor(0, false);
        h.frame(Vec::new());
        // Et retour au second par la commande, puis au premier.
        h.cmd(Cmd::NextGroup);
        h.frame(Vec::new());
        assert_eq!(h.app.split.as_ref().unwrap().focus, 1);
        assert!(h.app.editor().unwrap().doc.primary().head > 0);
        h.cmd(Cmd::NextGroup);
        h.frame(Vec::new());
        check(&h);
        assert_eq!(h.app.split.as_ref().unwrap().focus, 0);
        assert_eq!(h.app.active, ia);
        assert_eq!(h.app.editor().unwrap().doc.primary().head, 0);
        h.text("zéro ");
        assert!(text_of(&h, &a).starts_with("zéro un"));
        // Retour : le curseur du second groupe a suivi la frappe faite avant lui.
        h.cmd(Cmd::NextGroup);
        h.frame(Vec::new());
        let t = h.app.editor().unwrap();
        assert_eq!(t.doc.primary().head, t.doc.rope.len_chars());
        // Un fichier ouvert depuis le second groupe y va.
        h.open(&b);
        h.frame(Vec::new());
        check(&h);
        // b était déjà dans le premier groupe : c'est lui qui s'active.
        assert_eq!(h.app.split.as_ref().unwrap().focus, 0);
        // Fermer a dans le premier groupe : le second le montre encore.
        h.cmd(Cmd::NextGroup);
        h.frame(Vec::new());
        h.cmd(Cmd::NextGroup);
        h.frame(Vec::new());
        h.app.focus_pane_tab(0, ia);
        h.frame(Vec::new());
        h.cmd(Cmd::CloseTab);
        h.frame(Vec::new());
        check(&h);
        assert!(h.app.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_deref() == Some(a.as_path()))), "a fermé partout");
        assert_eq!(text_of(&h, &a).lines().next(), Some("zéro un"));
        // Fermer le groupe : ses onglets rejoignent l'autre, la division disparaît.
        h.cmd(Cmd::CloseGroup);
        h.frame(Vec::new());
        assert!(h.app.split.is_none());
        assert_eq!(h.app.tabs.len(), 2);
        for t in &h.app.tabs {
            if let Tab::Editor(e) = t {
                assert!(e.doc.views.is_empty());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Déplacer un onglet dans l'autre groupe, diviser en bas, et la session qui retient groupes
    /// et proportions.
    #[test]
    fn move_tab_and_session_roundtrip() {
        let (dir, a, b) = project("session");
        let mut h = Harness::new(&dir, Some(&a));
        h.open(&a);
        h.open(&b);
        h.settle(Duration::from_secs(5));
        let ib = h.app.active;
        // Sans division : déplacer crée le second groupe à droite, avec b seul.
        h.cmd(Cmd::MoveTabToOtherGroup);
        h.frame(Vec::new());
        check(&h);
        assert_eq!(panes(&h).len(), 2);
        assert_eq!(panes(&h)[1], vec![ib]);
        assert_eq!(panes(&h)[0].len(), 1);
        // Diviser en bas depuis b : trois groupes.
        h.cmd(Cmd::SplitDown);
        h.frame(Vec::new());
        check(&h);
        assert_eq!(panes(&h).len(), 3);
        if let Some(sp) = &mut h.app.split
            && let Node::Split { ratio, .. } = &mut sp.root
        {
            *ratio = 0.3;
        }
        // La session : trois groupes, la disposition et la proportion.
        let s = h.app.session();
        let sp = s.split.clone().expect("groupes absents de la session");
        assert_eq!(sp.groups.len(), 3);
        assert_eq!(sp.groups[1].files, vec![b.clone()]);
        assert_eq!(sp.groups[2].files, vec![b.clone()]);
        assert!(matches!(sp.layout, crate::settings::SplitLayout::Split { side: true, ratio, .. } if (ratio - 0.3).abs() < 1e-6));
        // Rejouée comme au lancement (onglets fermés, session relue de state.json) : mêmes
        // groupes, une vue rangée pour b.
        let json = serde_json::to_string(&s).unwrap();
        let back: crate::settings::ProjectSession = serde_json::from_str(&json).unwrap();
        assert_eq!(back.split, s.split);
        h.app.clear_tabs();
        h.app.active = 0;
        h.app.state.sessions.insert(dir.clone(), back);
        let ctx = h.ctx.clone();
        h.app.restore_session(&ctx);
        h.frame(Vec::new());
        h.frame(Vec::new());
        check(&h);
        assert_eq!(panes(&h).len(), 3);
        assert_eq!(h.app.split.as_ref().unwrap().focus, 2);
        // Déplacer b du troisième groupe vers le premier (suivant dans l'ordre) : il y rejoint a.
        h.cmd(Cmd::MoveTabToOtherGroup);
        h.frame(Vec::new());
        check(&h);
        assert_eq!(panes(&h).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un onglet glissé au bord droit d'un éditeur seul divise la zone.
    #[test]
    fn dragging_a_tab_to_an_edge_splits() {
        let (dir, a, b) = project("drag");
        let mut h = Harness::new(&dir, Some(&a));
        h.open(&a);
        h.open(&b);
        h.settle(Duration::from_secs(5));
        let ib = h.app.active;
        // Bouton enfoncé (le glisser commence dans la barre), puis au bord droit de la zone
        // d'édition, et lâché.
        let start = h.editor_point();
        h.frame(vec![egui::Event::PointerMoved(start)]);
        h.frame(vec![egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        h.app.tab_drag = Some((0, ib));
        let p = egui::pos2(1480.0, 500.0);
        h.frame(vec![egui::Event::PointerMoved(p)]);
        assert!(h.app.tab_drag.is_some());
        h.frame(vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.frame(Vec::new());
        check(&h);
        assert_eq!(panes(&h).len(), 2, "pas de division");
        assert_eq!(panes(&h)[1], vec![ib]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Le séparateur se glisse : la proportion suit, et le groupe actif ne change pas.
    #[test]
    fn separator_resizes_groups() {
        let (dir, a, _) = project("grip");
        let mut h = Harness::new(&dir, Some(&a));
        h.open(&a);
        h.settle(Duration::from_secs(5));
        h.cmd(Cmd::SplitRight);
        h.frame(Vec::new());
        h.frame(Vec::new());
        let grip = h.app.split.as_ref().unwrap().grips[0];
        let before = h.app.split.as_ref().unwrap().panes[0].rect.width();
        let (from, to) = (grip.center(), grip.center() + vec2(-200.0, 0.0));
        let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        h.frame(vec![egui::Event::PointerMoved(from)]);
        h.frame(vec![button(from, true)]);
        for k in 1..=10 {
            h.frame(vec![egui::Event::PointerMoved(from + (to - from) * (k as f32 / 10.0))]);
        }
        h.frame(vec![button(to, false)]);
        h.frame(Vec::new());
        let sp = h.app.split.as_ref().unwrap();
        let after = sp.panes[0].rect.width();
        assert!((before - after - 200.0).abs() < 8.0, "{before} → {after}");
        assert_eq!(sp.focus, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
