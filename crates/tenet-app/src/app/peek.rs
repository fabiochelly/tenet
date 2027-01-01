//! Le « peek » : la définition (Ctrl-I) ou les usages (Ctrl-Alt-F7) du nom sous le curseur
//! dans un encart ouvert sous sa ligne, sans quitter le fichier. Son contenu est un multibuffer
//! compact : modifiable en place, curseurs multiples, enregistré avec le reste.
//!
//! La recherche de la définition est celle de Ctrl-B (`goto_declaration`) : une demande en
//! attente (`Peeks::from`) en détourne l'arrivée ([`App::peek_instead`]).

use super::*;
use crate::multibuffer::{Action as MultiAction, Loc, MultiTab, Origin};
use crate::search::{Hit, Job};

/// D'où le peek est demandé : le fichier, la position du nom.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct From {
    path: PathBuf,
    pos: usize,
}

pub(super) struct Peek {
    pub from: From,
    pub multi: Box<MultiTab>,
    /// L'image où il a été dessiné : le même fichier dans deux groupes ne le montre qu'une fois.
    drawn: u32,
}

/// Le peek ouvert, et ceux qui se préparent.
#[derive(Default)]
pub(super) struct Peeks {
    pub open: Option<Peek>,
    /// Une définition cherchée (le serveur de langage peut répondre plus tard).
    from: Option<From>,
    /// Des usages cherchés : leur titre, la recherche.
    usages: Option<(From, String, Job<Hit>)>,
}

/// Ce qu'un multibuffer en préparation deviendra : un encart. `whole` : montrer toute la
/// fonction de chaque endroit.
#[derive(Clone)]
pub(super) struct Plan {
    from: From,
    pub whole: bool,
}

/// Au plus ces lignes d'une définition (les boutons ↑ ↓ en montrent davantage).
const MAX_BODY: usize = 40;
/// Une classe, une constante : ces lignes à partir de la sienne.
const HEAD_LINES: usize = 10;

/// Les lignes à montrer d'une déclaration à la ligne `line` : sa fonction, sinon ses premières.
pub(super) fn body_lines(doc: &mut Document, line: usize) -> Range<usize> {
    let len = doc.len_lines().max(1);
    let line = line.min(len - 1);
    match doc.member_at(line) {
        // La ligne est bien l'en-tête de cette fonction, pas une ligne de son corps.
        Some((a, b)) if line < a + MAX_BODY && doc.outline().iter().any(|i| i.top_line == a && i.line == line) => a..(b + 1).min(a + MAX_BODY).max(line + 1).min(len),
        _ => line..(line + HEAD_LINES).min(len),
    }
}

/// Dessine l'encart par-dessus l'espace que l'éditeur (`area`) lui a laissé, `full`.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(peek: &mut Peek, frame: u32, full: Rect, area: Rect, tabs: &mut [Tab], ctx: &egui::Context, root: &Path, metrics: &Metrics, opts: &ViewOptions, diags: &dyn Fn(&Path) -> Vec<Diagnostic>) -> Vec<MultiAction> {
    peek.drawn = frame;
    let shown = full.intersect(area);
    if !shown.is_positive() {
        return Vec::new();
    }
    // Son propre calque : les clics et la molette sur l'encart ne vont pas à l'éditeur.
    // Seulement sa partie visible, pour ne rien prendre à ce qui entoure l'éditeur.
    egui::Area::new(egui::Id::unique("peek"))
        .order(egui::Order::Middle)
        .fixed_pos(shown.min)
        .constrain(false)
        .show(ctx, |ui| {
            ui.allocate_exact_size(shown.size(), egui::Sense::hover());
            let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(full));
            inner.set_clip_rect(shown);
            let actions = peek.multi.show(&mut inner, root, metrics, opts, diags, &mut multi::TabDocs([tabs, &mut []]));
            // Deux filets d'accent : l'encart se détache du code.
            for y in [full.top() + 0.5, full.bottom() - 0.5] {
                inner.painter().hline(full.x_range(), y, Stroke::new(1.0, theme::ACCENT));
            }
            actions
        })
        .inner
}

impl App {
    /// Le fichier et la position du curseur de l'onglet actif.
    fn peek_origin(&mut self) -> Option<From> {
        let t = self.editor()?;
        Some(From { path: t.doc.path.clone()?, pos: t.doc.primary().head })
    }

    /// Ctrl-I : la définition, ou referme l'encart ouvert.
    pub(super) fn peek_definition(&mut self, ctx: &egui::Context) {
        if self.close_peek_here(ctx) {
            return;
        }
        let Some(from) = self.peek_origin() else { return };
        self.peek_definition_of(ctx, from);
    }

    /// Ctrl-Maj-clic : la définition du nom cliqué, à la place de l'encart ouvert ; sur le nom
    /// que l'encart montre déjà, le referme.
    pub(super) fn peek_click(&mut self, ctx: &egui::Context, pos: usize) {
        let Some(path) = self.editor().and_then(|t| t.doc.path.clone()) else { return };
        let shown = self.peeks.open.as_ref().is_some_and(|p| p.from.path == path);
        if shown && self.editor().is_some_and(|t| t.doc.pin.is_some_and(|p| t.doc.word_at(p) == t.doc.word_at(pos))) {
            self.close_peek(ctx, true);
            return;
        }
        self.peek_definition_of(ctx, From { path, pos });
    }

    /// Un seul encart, une seule demande : l'ouvert se ferme (et s'enregistre) d'abord.
    fn replace_peek(&mut self, ctx: &egui::Context) {
        self.close_peek(ctx, false);
        self.peeks.from = None;
        self.peeks.usages = None;
    }

    fn peek_definition_of(&mut self, ctx: &egui::Context, from: From) {
        self.replace_peek(ctx);
        self.peeks.from = Some(from.clone());
        self.goto_declaration_inner(ctx, from.pos);
        // Rien trouvé (un message le dit) : la demande ne doit pas détourner la suivante.
        if self.lsp.definition_pending().is_none() {
            self.peeks.from = None;
        }
    }

    /// Ctrl-Alt-F7 : les usages, ou referme l'encart ouvert.
    pub(super) fn peek_usages(&mut self, ctx: &egui::Context) {
        if self.close_peek_here(ctx) {
            return;
        }
        if let Some(from) = self.peek_origin() {
            self.replace_peek(ctx);
            self.peek_usages_of(ctx, from);
        }
    }

    fn close_peek_here(&mut self, ctx: &egui::Context) -> bool {
        let active = self.editor().and_then(|t| t.doc.path.clone());
        let here = self.peeks.open.as_ref().is_some_and(|p| Some(&p.from.path) == active.as_ref());
        if here {
            self.close_peek(ctx, true);
        }
        here
    }

    /// Une demande de peek en attente, que l'appelant va servir.
    pub(super) fn take_peek_from(&mut self) -> Option<From> {
        self.peeks.from.take()
    }

    /// Une nouvelle navigation remplace un peek encore attendu.
    pub(super) fn forget_peek_from(&mut self) {
        self.peeks.from = None;
    }

    /// Une déclaration trouvée (fichier, ligne, nom) : dans l'encart s'il est demandé. Faux :
    /// à l'appelant d'y aller.
    pub(super) fn peek_instead(&mut self, items: Vec<(PathBuf, usize, String)>) -> bool {
        let Some(from) = self.take_peek_from() else { return false };
        let title = match items.first() {
            Some((_, _, name)) if !name.is_empty() => tr!("Déclaration de « {} »", name),
            Some((p, ..)) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            None => return true,
        };
        let locs = items
            .into_iter()
            .map(|(path, line, name)| {
                let (line, col) = if name.is_empty() { (line, 0) } else { self.resolve_name(&path, line, &name) };
                let marks = if name.is_empty() { Vec::new() } else { vec![(line, col..col + name.chars().count())] };
                Loc { path, lines: line..line + 1, marks }
            })
            .collect();
        self.multibuffer_at(title, Origin::Search, locs, HashMap::new(), Some(Plan { from, whole: true }));
        true
    }

    pub(super) fn peek_usages_of(&mut self, ctx: &egui::Context, from: From) {
        if let Some((name, hits)) = self.local_const_usages(from.pos) {
            if hits.is_empty() {
                self.message = Some((t("Aucun usage trouvé").into(), false));
                return;
            }
            let locs = self.hit_locs(&hits);
            self.multibuffer_at(tr!("Usages de « {} »", name), Origin::Search, locs, HashMap::new(), Some(Plan { from, whole: false }));
            return;
        }
        if let Some((target, label)) = self.usage_target(from.pos) {
            let Some(job) = self.usages_job(ctx, target) else { return };
            self.peeks.usages = Some((from, tr!("Usages de « {} »", label), job));
            return;
        }
        let Some(word) = self.word_at(from.pos) else {
            self.message = Some((t("Aucun symbole sous le curseur").into(), false));
            return;
        };
        let title = tr!("Usages de « {} »", word);
        // Une variable PHP : dans sa fonction.
        if word.starts_with('$') && word != "$this" {
            let Some(t) = self.editor() else { return };
            let (a, b) = t.doc.member_at(t.doc.line_of(from.pos)).unwrap_or((0, usize::MAX));
            let n = word.chars().count();
            let locs = t
                .doc
                .find_all(&word_regex(&word), usize::MAX)
                .into_iter()
                .map(|r| t.doc.line_col(r.start))
                .filter(|(l, _)| (a..=b).contains(l))
                .map(|(l, c)| Loc { path: from.path.clone(), lines: l..l + 1, marks: vec![(l, c..c + n)] })
                .collect();
            self.multibuffer_at(title, Origin::Search, locs, HashMap::new(), Some(Plan { from, whole: false }));
            return;
        }
        let q = crate::search::Query { text: word, case: true, word: true, ..Default::default() };
        let job = search::grep_query(ctx, &self.root, &q, None, None, &self.settings, &self.excluded);
        self.peeks.usages = Some((from, title, job));
    }

    /// Avant le dessin : les usages trouvés, une demande sans réponse, un fichier fermé.
    pub(super) fn poll_peek(&mut self, ctx: &egui::Context) {
        if self.peeks.from.is_some() && self.lsp.definition_pending().is_none() {
            self.peeks.from = None;
        }
        if self.peeks.usages.as_ref().is_some_and(|u| u.2.shared.lock().unwrap().done)
            && let Some((from, title, job)) = self.peeks.usages.take()
        {
            let hits = job.take_new().0;
            if hits.is_empty() {
                self.message = Some((t("Aucun usage trouvé").into(), false));
            } else {
                let locs = self.hit_locs(&hits);
                self.multibuffer_at(title, Origin::Search, locs, HashMap::new(), Some(Plan { from, whole: false }));
            }
        }
        if let Some(p) = &self.peeks.open
            && !self.tabs.iter().any(|t| matches!(t, Tab::Editor(e) if e.doc.path.as_ref() == Some(&p.from.path)))
        {
            self.close_peek(ctx, false);
        }
    }

    /// Le multibuffer d'un peek est prêt : l'encart s'ouvre sous la ligne du nom.
    pub(super) fn show_peek(&mut self, plan: Plan, mut multi: MultiTab) {
        let From { path, pos } = &plan.from;
        // Le fichier d'origine n'est plus là, ou aucun extrait lisible.
        let Some(tab) = self.tabs.iter_mut().find_map(|t| if let Tab::Editor(e) = t { (e.doc.path.as_ref() == Some(path)).then_some(e) } else { None }) else { return };
        if multi.buf.excerpts.is_empty() {
            self.message = Some((t("Rien à montrer en multibuffer").into(), false));
            return;
        }
        tab.doc.pin = Some((*pos).min(tab.doc.rope.len_chars()));
        tab.view.reveal_inset = true;
        multi.compact = true;
        multi.buf.start_on_mark();
        multi.show_caret = true;
        self.message = None;
        self.peeks.open = Some(Peek { from: plan.from, multi: Box::new(multi), drawn: 0 });
    }

    /// Ferme l'encart ; ce qu'il a modifié dans des fichiers sans onglet est enregistré, comme à
    /// la fermeture d'un multibuffer. `focus` : le clavier revient à l'éditeur.
    pub(super) fn close_peek(&mut self, ctx: &egui::Context, focus: bool) {
        if self.peeks.open.is_none() {
            return;
        }
        self.sync_multis();
        if self.peeks.open.as_ref().is_some_and(|p| p.multi.dirty()) {
            self.save_multi_docs(ctx);
        }
        let Some(p) = self.peeks.open.take() else { return };
        for t in &mut self.tabs {
            if let Tab::Editor(e) = t
                && e.doc.path.as_ref() == Some(&p.from.path)
            {
                e.doc.pin = None;
                e.view.inset = None;
                if focus {
                    e.view.focus();
                }
            }
        }
        // L'enregistrement a échoué (le message le dit) : rien n'est perdu, il devient un onglet.
        if p.multi.dirty() {
            self.peek_to_tab(*p.multi);
        }
        ctx.request_repaint();
    }

    fn peek_to_tab(&mut self, mut multi: MultiTab) {
        multi.compact = false;
        if let Some(i) = multi.buf.focused().or((!multi.buf.excerpts.is_empty()).then_some(0)) {
            multi.buf.excerpts[i].view.focus();
        }
        self.push_tab(Tab::Multi(Box::new(multi)));
        self.active = self.tabs.len() - 1;
    }

    /// L'encart a le clavier : les commandes d'édition sont pour lui.
    pub(super) fn peek_has_keys(&self) -> bool {
        let Some(Tab::Editor(t)) = self.tabs.get(self.active) else { return false };
        !t.view.has_focus() && self.peeks.open.as_ref().is_some_and(|p| t.doc.path.as_ref() == Some(&p.from.path) && p.multi.buf.focused().is_some())
    }

    /// Le multibuffer que visent les commandes : l'encart qui a le clavier, sinon l'onglet.
    pub(super) fn keyed_multi(&mut self) -> Option<&mut MultiTab> {
        if self.peek_has_keys() {
            return self.peeks.open.as_mut().map(|p| &mut *p.multi);
        }
        match self.tabs.get_mut(self.active) {
            Some(Tab::Multi(m)) => Some(m),
            _ => None,
        }
    }

    /// Avant l'éditeur : la place de l'encart dans l'onglet actif.
    pub(super) fn reserve_peek(&mut self, metrics: &Metrics, height: f32) {
        let frame = self.frame_nr;
        let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) else { return };
        t.view.inset = match &self.peeks.open {
            Some(p) if t.doc.path.as_ref() == Some(&p.from.path) && p.drawn != frame && t.doc.pin.is_some() => Some(p.multi.height(metrics).min(height * 0.55).max(110.0).round()),
            _ => None,
        };
    }

    /// Ce que demande l'encart dessiné ; `escape` : Échap le ferme.
    pub(super) fn peek_actions(&mut self, ctx: &egui::Context, actions: Vec<MultiAction>, escape: bool) {
        if escape {
            self.close_peek(ctx, true);
            return;
        }
        for a in actions {
            match a {
                MultiAction::Close => self.close_peek(ctx, true),
                MultiAction::ToTab => {
                    if let Some(p) = self.peeks.open.take() {
                        for t in &mut self.tabs {
                            if let Tab::Editor(e) = t {
                                e.doc.pin = None;
                                e.view.inset = None;
                            }
                        }
                        self.peek_to_tab(*p.multi);
                    }
                }
                // Y aller : l'encart a fait son office.
                MultiAction::Open(p, line, col) => {
                    self.close_peek(ctx, false);
                    self.open(ctx, &p, Some((line, col)));
                }
                MultiAction::Menu(cmd) => self.run(ctx, cmd),
            }
        }
    }

    /// Échap est libre : ni l'encart ni l'éditeur n'ont de liste, de bulle ou de curseurs
    /// multiples à fermer d'abord. À demander avant leur dessin, qui consomme la touche.
    pub(super) fn escape_closes_peek(&self, ctx: &egui::Context) -> bool {
        let (Some(p), Some(Tab::Editor(t))) = (&self.peeks.open, self.tabs.get(self.active)) else { return false };
        if !ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return false;
        }
        if t.view.has_focus() {
            return t.view.escape_is_free(&t.doc);
        }
        self.peek_has_keys() && !p.multi.buf.grouped() && p.multi.buf.focused().is_some_and(|i| p.multi.buf.excerpts[i].view.escape_is_free(&p.multi.buf.excerpts[i].doc))
    }
}

#[cfg(test)]
mod tests {
    use super::super::bench::Harness;
    use super::*;
    use egui::{Key, Modifiers};

    fn wait(h: &mut Harness, what: &str, ok: impl Fn(&Harness) -> bool) {
        let start = Instant::now();
        while !ok(h) {
            assert!(start.elapsed() < Duration::from_secs(10), "{what} : {:?}", h.app.message);
            h.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..4 {
            h.frame(Vec::new());
        }
    }

    fn open(h: &Harness) -> bool {
        h.app.peeks.open.is_some()
    }

    fn cursor(h: &mut Harness, line: usize, text: &str) {
        let t = h.app.editor().unwrap();
        let col = t.doc.line_text(line).find(text).unwrap();
        let p = t.doc.pos(line, col + 1);
        t.doc.set_cursor(p, false);
        t.view.focus();
        h.frame(Vec::new());
    }

    /// Définition puis usages dans l'encart : les lignes du dessous descendent et un clic y
    /// tombe juste, une frappe va dans l'autre fichier, Échap referme et enregistre.
    #[test]
    fn definition_and_usages_in_place() {
        let dir = std::env::temp_dir().join(format!("tenet-peek-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.php"), dir.join("b.php"));
        let filler = (0..12).map(|i| format!("// ligne {i}\n")).collect::<String>();
        std::fs::write(&a, format!("<?php\nfunction peek_me($x)\n{{\n    return $x + 1;\n}}\n")).unwrap();
        std::fs::write(&b, format!("<?php\n// avant\necho peek_me(2);\n{filler}")).unwrap();
        let mut h = Harness::new(&dir, None);
        h.settle(Duration::from_secs(10));
        h.open(&b);
        h.settle(Duration::from_secs(5));
        // Le point de l'écran de la ligne 6, sans encart.
        let spot = |h: &mut Harness, line: usize| {
            let lh = h.app.editor().unwrap().view.line_height();
            h.app.editor().unwrap().view.spots.0 + vec2(0.0, lh * line as f32)
        };
        cursor(&mut h, 2, "peek_me");
        h.key(Key::I, Modifiers::COMMAND);
        wait(&mut h, "définition", open);
        assert_eq!(h.app.tabs.len(), 1, "la définition s'ouvre sans onglet");
        {
            let m = &h.app.peeks.open.as_ref().unwrap().multi;
            assert_eq!((m.buf.excerpts.len(), m.buf.excerpts[0].lines.clone()), (1, 1..5));
            assert_eq!(m.buf.focused(), Some(0));
        }
        assert!(h.app.peek_has_keys());
        // L'espace commence sous la ligne 2 ; une ligne plus bas est décalée d'autant.
        let (rect, gap) = { let v = &h.app.editor().unwrap().view; (v.inset_rect, v.inset.unwrap()) };
        assert!(rect.height() > 100.0 && (rect.height() - gap).abs() < 1.0);
        let below = spot(&mut h, 6) + vec2(0.0, gap);
        // La frappe va dans a.php ; Ctrl-S l'enregistre.
        h.key(Key::Home, Modifiers::NONE);
        h.text("/**/");
        assert!(h.app.peeks.open.as_ref().unwrap().multi.own[&a].line_text(1).starts_with("/**/function"));
        assert!(!h.app.editor().unwrap().doc.is_dirty());
        h.key(Key::S, Modifiers::COMMAND);
        assert!(std::fs::read_to_string(&a).unwrap().contains("\n/**/function"));
        h.text("x");
        h.key(Key::Backspace, Modifiers::NONE);
        h.text(" ");
        // Un clic sous l'encart : la bonne ligne, et le clavier revient à l'éditeur.
        h.click(below);
        assert_eq!({ let t = h.app.editor().unwrap(); t.doc.line_of(t.doc.primary().head) }, 6);
        assert!(!h.app.peek_has_keys());
        // Une ligne ajoutée au-dessus : l'encart suit la sienne.
        let t = h.app.editor().unwrap();
        t.doc.apply(vec![(6..6, "// de plus\n".into())], Kind::Other);
        h.frame(Vec::new());
        let t = h.app.editor().unwrap();
        assert_eq!(t.doc.line_of(t.doc.pin.unwrap()), 3);
        h.key(Key::Escape, Modifiers::NONE);
        assert!(!open(&h));
        assert!(h.app.editor().unwrap().view.inset.is_none());
        assert!(std::fs::read_to_string(&a).unwrap().contains("\n/**/ function"), "enregistré à la fermeture");
        // Les usages, depuis l'appel ; Échap depuis l'encart rend le clavier à l'éditeur.
        cursor(&mut h, 3, "peek_me");
        h.key(Key::F7, Modifiers::COMMAND | Modifiers::ALT);
        wait(&mut h, "usages", open);
        assert!(h.app.peeks.open.as_ref().unwrap().multi.buf.excerpts.iter().any(|e| e.path == b));
        assert!(!h.app.tabs.iter().any(|t| matches!(t, Tab::Search(_))));
        h.key(Key::Escape, Modifiers::NONE);
        h.frame(Vec::new());
        assert!(!open(&h));
        assert!(h.app.editor().unwrap().view.has_focus());
        // Ctrl-B, lui, ouvre toujours le fichier.
        cursor(&mut h, 3, "peek_me");
        h.cmd(Cmd::GotoDeclaration);
        wait(&mut h, "déclaration", |h| h.app.tabs.len() == 2);
        assert!(!open(&h));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ctrl-Maj-clic : l'encart du nom cliqué ; sur un autre nom ou depuis un autre fichier, il
    /// prend la place du premier, dont les modifications sont enregistrées ; sur le même, il se
    /// ferme.
    #[test]
    fn ctrl_shift_click_peeks() {
        let dir = std::env::temp_dir().join(format!("tenet-peek-click-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let [a, b, c, d] = ["a.php", "b.php", "c.php", "d.php"].map(|n| dir.join(n));
        std::fs::write(&a, "<?php\nfunction first_one($x)\n{\n    return $x + 1;\n}\n").unwrap();
        std::fs::write(&b, "<?php\nfunction second_one($x)\n{\n    return $x + 2;\n}\n").unwrap();
        std::fs::write(&c, "<?php\n$r = second_one(1);\n$s = first_one(2);\n").unwrap();
        std::fs::write(&d, "<?php\n$t = second_one(3);\n").unwrap();
        let mut h = Harness::new(&dir, None);
        h.settle(Duration::from_secs(10));
        h.open(&c);
        h.settle(Duration::from_secs(5));
        let click = |h: &mut Harness, line: usize| {
            let v = &h.app.editor().unwrap().view;
            let p = v.spots.0 + vec2(75.0, v.line_height() * line as f32);
            let mods = Modifiers::COMMAND | Modifiers::CTRL | Modifiers::SHIFT;
            h.move_to(p);
            h.frame(vec![egui::Event::ModifiersChanged(mods)]);
            for pressed in [true, false] {
                h.frame(vec![egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: mods }]);
            }
            h.frame(vec![egui::Event::ModifiersChanged(Modifiers::NONE)]);
        };
        let shows = |h: &Harness, p: &Path| h.app.peeks.open.as_ref().is_some_and(|k| k.multi.buf.excerpts[0].path == p);
        click(&mut h, 2);
        wait(&mut h, "premier", |h| shows(h, &a));
        assert_eq!(h.app.tabs.len(), 1);
        assert!(h.app.editor().unwrap().doc.primary().is_empty(), "rien n'est sélectionné");
        assert!(h.app.peek_has_keys());
        // Une modification, puis l'autre nom (au-dessus de l'encart).
        h.key(Key::Home, Modifiers::NONE);
        h.text("/*1*/");
        click(&mut h, 1);
        wait(&mut h, "second", |h| shows(h, &b));
        assert!(std::fs::read_to_string(&a).unwrap().contains("/*1*/function"), "le premier est enregistré");
        // Depuis un autre fichier, encart ouvert et modifié dans celui-ci.
        h.key(Key::Home, Modifiers::NONE);
        h.text("/*2*/");
        h.open(&d);
        h.settle(Duration::from_secs(5));
        assert!(open(&h));
        click(&mut h, 1);
        wait(&mut h, "autre fichier", |h| h.app.peeks.open.as_ref().is_some_and(|k| k.from.path == d));
        assert!(std::fs::read_to_string(&b).unwrap().contains("/*2*/function"));
        assert!(h.app.tabs.iter().all(|t| !matches!(t, Tab::Editor(e) if e.doc.path.as_ref() == Some(&c) && e.doc.pin.is_some())));
        // Le même nom : fermé.
        click(&mut h, 1);
        assert!(!open(&h));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Coût d'une image et d'une frappe, encart fermé, avec la définition, avec 60 usages.
    /// `cargo test --profile fast -p tenet-app --bin tenet peek_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn peek_cost() {
        let dir = std::env::temp_dir().join(format!("tenet-peek-cost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.php"), dir.join("b.php"));
        std::fs::write(&a, "<?php\nfunction peek_me($x)\n{\n    return $x + 1;\n}\n").unwrap();
        let body = (0..5000).map(|i| if i % 85 == 0 { format!("echo peek_me({i});\n") } else { format!("$v{i} = strlen('ligne {i}') + {i};\n") }).collect::<String>();
        std::fs::write(&b, format!("<?php\n// avant\n{body}")).unwrap();
        let mut h = Harness::new(&dir, None);
        h.settle(Duration::from_secs(10));
        h.open(&b);
        h.settle(Duration::from_secs(5));
        let stats = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            format!("médiane {:.2} ms, p95 {:.2} ms", v[v.len() / 2], v[v.len() * 95 / 100])
        };
        let mut measure = |h: &mut Harness, what: &str| {
            for _ in 0..30 {
                h.frame(Vec::new());
            }
            let mut time = |f: &mut dyn FnMut(&mut Harness)| (0..300).map(|_| { let t = Instant::now(); f(h); t.elapsed().as_secs_f64() * 1e3 }).collect::<Vec<_>>();
            let idle = stats(time(&mut |h| { h.frame(Vec::new()); }));
            let typed = stats(time(&mut |h| { h.app.editor().unwrap().view.focus(); h.text("x"); }));
            println!("{what} : image {idle} ; frappe {typed}");
        };
        for round in 0..2 {
            cursor(&mut h, 2, "peek_me");
            measure(&mut h, &format!("[{round}] fermé"));
            for (what, key, mods) in [("définition", Key::I, Modifiers::COMMAND), ("usages", Key::F7, Modifiers::COMMAND | Modifiers::ALT)] {
                // Les frappes de la mesure sont annulées : le nom est de nouveau entier.
                while h.app.editor().unwrap().doc.undo() {}
                h.settle(Duration::from_secs(5));
                cursor(&mut h, 2, "peek_me");
                let t = Instant::now();
                h.key(key, mods);
                while !open(&h) {
                    assert!(t.elapsed() < Duration::from_secs(10), "{what} : {:?}", h.app.message);
                    h.frame(Vec::new());
                }
                println!("[{round}] {what} ouvert en {:.1} ms, {} extraits", t.elapsed().as_secs_f64() * 1e3, h.app.peeks.open.as_ref().unwrap().multi.buf.excerpts.len());
                measure(&mut h, &format!("[{round}] {what}"));
                let ctx = h.ctx.clone();
                h.app.close_peek(&ctx, true);
            }
            while h.app.editor().unwrap().doc.undo() {}
            h.settle(Duration::from_secs(5));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
