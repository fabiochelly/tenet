//! Curseurs multiples d'un extrait à l'autre : F4 et « toutes les occurrences » passent d'un
//! fichier au suivant, Alt-clic ajoute un curseur dans un autre extrait. Les extraits réunis
//! (`joined`) reçoivent chacun toutes les frappes ; le clavier appartient alors à l'onglet et non
//! à une vue, pour que la saisie continue quand l'extrait d'origine sort de l'écran.
//!
//! Chaque extrait garde son historique ; une saisie commune y est repérée (`Step`), et s'annule
//! d'un coup partout, même après la fin des curseurs multiples.

use egui::Event;

use super::*;
use crate::commands::Cmd;

/// Une modification faite dans plusieurs extraits à la fois.
struct Step {
    docs: Vec<StepDoc>,
}

/// Un extrait de cette modification : ses étapes annulables avant et après. `epoch` : son
/// historique est toujours le même (un extrait relu du fichier repart de zéro).
struct StepDoc {
    id: u64,
    epoch: u64,
    before: usize,
    after: usize,
}

#[derive(Default)]
pub(super) struct Shared {
    /// L'extrait du curseur principal.
    lead: u64,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

/// Les occurrences de `needle` (casse comprise) dans un extrait, en caractères.
fn hits(doc: &Document, needle: &str) -> Vec<Range<usize>> {
    let text = doc.rope.to_string();
    let len = needle.chars().count();
    let (mut at, mut last) = (0, 0);
    text.match_indices(needle)
        .map(|(b, _)| {
            at += text[last..b].chars().count();
            last = b;
            at..at + len
        })
        .collect()
}

fn select(doc: &mut Document, r: &Range<usize>) {
    doc.sels = vec![Selection::new(r.start, r.end)];
    doc.primary = 0;
}

impl MultiBuffer {
    /// Des curseurs dans plusieurs extraits.
    pub fn grouped(&self) -> bool {
        self.excerpts.iter().any(|e| e.joined)
    }

    /// (curseurs, extraits) réunis.
    pub fn shared_count(&self) -> (usize, usize) {
        self.excerpts.iter().filter(|e| e.joined).fold((0, 0), |(c, n), e| (c + e.doc.sels.len(), n + 1))
    }

    fn members(&self) -> Vec<usize> {
        (0..self.excerpts.len()).filter(|&i| self.excerpts[i].joined).collect()
    }

    pub(super) fn lead(&self) -> Option<usize> {
        let joined = |e: &Excerpt| e.joined;
        self.excerpts.iter().position(|e| e.joined && e.id == self.shared.lead).or_else(|| self.excerpts.iter().position(joined))
    }

    /// Après un changement des extraits réunis. Un seul : ce n'est plus un groupe, sa vue
    /// reprend le clavier.
    pub(super) fn regroup(&mut self, lead: usize) {
        if let [only] = self.members()[..] {
            let ex = &mut self.excerpts[only];
            ex.joined = false;
            ex.view.shared_caret = false;
            ex.view.focus();
            return;
        }
        self.shared.lead = self.excerpts[lead].id;
        for ex in &mut self.excerpts {
            if ex.joined && !ex.view.shared_caret {
                // La saisie commune ne se mêle pas, à l'annulation, à celle d'avant.
                ex.doc.seal_history();
            }
            ex.view.shared_caret = ex.joined;
            ex.view.blur();
            ex.view.close_popups();
        }
    }

    /// Fin des curseurs multiples ; seul l'extrait `keep` garde ses sélections.
    pub(super) fn dissolve(&mut self, keep: Option<usize>) {
        for (i, ex) in self.excerpts.iter_mut().enumerate() {
            if std::mem::take(&mut ex.joined) {
                ex.view.shared_caret = false;
                if keep != Some(i) {
                    let head = ex.doc.primary().head;
                    ex.doc.set_cursor(head, false);
                }
            }
        }
    }

    /// Alt-clic dans l'extrait `i` alors que `prev` avait le clavier.
    pub(super) fn join(&mut self, i: usize, prev: Option<usize>) {
        if !self.grouped() {
            let Some(p) = prev.filter(|&p| p != i) else { return };
            self.excerpts[p].joined = true;
        }
        let ex = &mut self.excerpts[i];
        if !ex.joined {
            // Seulement le curseur posé, pas celui qui traînait là.
            ex.doc.sels = vec![ex.doc.primary()];
            ex.doc.primary = 0;
            ex.joined = true;
        }
        self.regroup(i);
    }

    /// F4 : le mot sous le curseur, puis son occurrence suivante, d'un extrait à l'autre.
    pub fn next_occurrence(&mut self) {
        let Some(i) = self.focused() else { return };
        let doc = &mut self.excerpts[i].doc;
        if doc.primary().is_empty() {
            doc.select_next_occurrence();
            return;
        }
        let needle = doc.rope.slice(doc.primary().range()).to_string();
        let from = doc.sels.iter().map(|s| s.end()).max().unwrap_or(0);
        let n = self.excerpts.len();
        // La fin de cet extrait, les suivants, les premiers, puis le début de cet extrait.
        let found = (0..=n).find_map(|k| {
            let j = (i + k) % n;
            let ex = &self.excerpts[j];
            let taken: &[Selection] = if ex.joined || j == i { &ex.doc.sels } else { &[] };
            hits(&ex.doc, &needle).into_iter().find(|r| (k > 0 || r.start >= from) && !taken.iter().any(|s| s.start() < r.end && r.start < s.end())).map(|r| (j, r))
        });
        let Some((j, r)) = found else { return };
        if j == i || self.excerpts[j].joined {
            self.excerpts[j].doc.add_selection(r);
        } else {
            select(&mut self.excerpts[j].doc, &r);
            self.excerpts[i].joined = true;
            self.excerpts[j].joined = true;
        }
        if self.grouped() {
            self.regroup(j);
        }
    }

    /// Ctrl-J : toutes les occurrences, dans tous les extraits.
    pub fn all_occurrences(&mut self) {
        let Some(i) = self.focused() else { return };
        let doc = &self.excerpts[i].doc;
        let p = doc.primary();
        let origin = if p.is_empty() { doc.word_at(p.head) } else { p.range() };
        if origin.is_empty() {
            return;
        }
        let needle = doc.rope.slice(origin.clone()).to_string();
        self.dissolve(Some(i));
        for (j, ex) in self.excerpts.iter_mut().enumerate() {
            let found = hits(&ex.doc, &needle);
            if found.is_empty() {
                continue;
            }
            ex.doc.primary = if j == i { found.iter().position(|r| r.start == origin.start).unwrap_or(0) } else { 0 };
            ex.doc.sels = found.iter().map(|r| Selection::new(r.start, r.end)).collect();
            ex.joined = true;
        }
        self.regroup(i);
    }

    /// Fait la même chose dans tous les extraits réunis, en une étape d'annulation commune.
    pub fn edit_all(&mut self, mut f: impl FnMut(&mut Excerpt)) {
        let mut docs = Vec::new();
        let (mut changed, mut deeper) = (false, false);
        for ex in self.excerpts.iter_mut().filter(|e| e.joined) {
            let (before, version) = (ex.doc.undo_depth(), ex.doc.version());
            f(ex);
            let after = ex.doc.undo_depth();
            changed |= ex.doc.version() != version;
            deeper |= after > before;
            docs.push(StepDoc { id: ex.id, epoch: ex.epoch, before, after });
        }
        if changed {
            self.shared.redo.clear();
        }
        // Sinon la frappe s'est ajoutée à l'étape en cours, dans chaque extrait.
        if deeper {
            self.shared.undo.push(Step { docs });
        }
    }

    /// Annule (ou refait) la dernière modification commune, si c'est bien la dernière de
    /// l'extrait actif. Faux : rien de commun à annuler ici.
    pub fn undo_shared(&mut self, redo: bool) -> bool {
        let Some(i) = self.focused() else { return false };
        let fits = |ex: &Excerpt, d: &StepDoc| d.id == ex.id && d.epoch == ex.epoch && ex.doc.undo_depth() == if redo { d.before } else { d.after };
        let ex = &self.excerpts[i];
        let stack = if redo { &mut self.shared.redo } else { &mut self.shared.undo };
        let at = stack.iter().rposition(|s| s.docs.iter().any(|d| d.id == ex.id)).filter(|&k| stack[k].docs.iter().any(|d| fits(ex, d)));
        let Some(at) = at else {
            // Des curseurs réunis sans modification commune : l'extrait principal seul.
            if self.grouped() {
                let doc = &mut self.excerpts[i].doc;
                if redo { doc.redo() } else { doc.undo() };
                return true;
            }
            return false;
        };
        let step = stack.remove(at);
        self.dissolve(None);
        for ex in &mut self.excerpts {
            // Un extrait modifié seul depuis garde ses modifications.
            let Some(d) = step.docs.iter().find(|d| fits(ex, d)) else { continue };
            if redo {
                while ex.doc.undo_depth() < d.after && ex.doc.redo() {}
            } else {
                while ex.doc.undo_depth() > d.before && ex.doc.undo() {}
            }
            ex.joined = true;
        }
        if redo { &mut self.shared.undo } else { &mut self.shared.redo }.push(step);
        self.regroup(i);
        true
    }

    /// Le texte à copier : une ligne par sélection, ou les lignes entières des curseurs.
    pub fn copy_shared(&self) -> String {
        let lines = self.only_carets();
        let parts: Vec<String> = self.excerpts.iter().filter(|e| e.joined && (lines || e.doc.sels.iter().any(|s| !s.is_empty()))).map(|e| e.doc.copy().0).collect();
        parts.join(if lines { "" } else { "\n" })
    }

    pub fn cut_shared(&mut self) -> String {
        let text = self.copy_shared();
        let lines = self.only_carets();
        self.edit_all(|ex| {
            if lines || ex.doc.sels.iter().any(|s| !s.is_empty()) {
                ex.doc.cut();
            }
        });
        text
    }

    fn only_carets(&self) -> bool {
        self.excerpts.iter().filter(|e| e.joined).all(|e| e.doc.sels.iter().all(|s| s.is_empty()))
    }

    /// Autant de lignes que de curseurs : une chacun ; sinon le même texte partout.
    pub fn paste_shared(&mut self, text: &str) {
        let clean = text.replace("\r\n", "\n");
        let pieces: Vec<&str> = clean.trim_end_matches('\n').split('\n').collect();
        if pieces.len() != self.shared_count().0 {
            self.edit_all(|ex| ex.doc.paste(text));
            return;
        }
        let mut pieces = pieces.into_iter();
        self.edit_all(|ex| {
            let edits = ex.doc.sels.iter().zip(pieces.by_ref().take(ex.doc.sels.len())).map(|(s, p)| (s.range(), p.to_string())).collect();
            ex.doc.apply(edits, EditKind::Other);
        });
    }

    /// Une entrée clavier pour les extraits réunis. Vrai si elle a servi.
    fn shared_input(&mut self, ui: &Ui, event: &Event) -> bool {
        match event {
            Event::Copy => ui.ctx().copy_text(self.copy_shared()),
            Event::Cut => {
                let text = self.cut_shared();
                ui.ctx().copy_text(text);
            }
            Event::Paste(t) => self.paste_shared(t),
            Event::Key { key: Key::Escape, pressed: true, .. } => {
                let lead = self.lead();
                self.dissolve(None);
                if let Some(i) = lead {
                    self.excerpts[i].view.focus();
                }
            }
            Event::Text(_) | Event::Ime(egui::ImeEvent::Commit(_)) | Event::Key { pressed: true, .. } => {
                let mut used = false;
                self.edit_all(|ex| used |= ex.view.shared_event(ui, &mut ex.doc, event));
                return used;
            }
            _ => return false,
        }
        true
    }

    /// Le clavier, avant le dessin des extraits : les raccourcis qui passent d'un extrait à
    /// l'autre et, si des extraits sont réunis (`id` a le clavier), toute la saisie. Vrai si
    /// quelque chose a changé.
    pub(super) fn keyboard(&mut self, ui: &Ui, id: egui::Id) -> bool {
        let in_view = |b: &Self| b.excerpts.iter().any(|e| e.view.focus_id.is_some_and(|f| ui.memory(|m| m.has_focus(f))));
        // Réunis par une commande du menu ou de la palette : la vue rend le clavier.
        if self.grouped() && (in_view(self) || ui.memory(|m| m.focused().is_none())) {
            ui.memory_mut(|m| m.request_focus(id));
        }
        let mine = if self.grouped() { ui.memory(|m| m.has_focus(id)) } else { in_view(self) };
        if !mine {
            return false;
        }
        let mut used = Vec::new();
        for (k, event) in ui.input(|i| i.events.clone()).iter().enumerate() {
            let cmd = match event {
                Event::Key { key, pressed: true, modifiers, .. } => crate::keymap::current().editor_command(*key, *modifiers),
                _ => None,
            };
            let done = match cmd {
                Some(Cmd::NextOccurrence) => {
                    self.next_occurrence();
                    true
                }
                Some(Cmd::AllOccurrences) => {
                    self.all_occurrences();
                    true
                }
                Some(Cmd::Undo) => self.undo_shared(false),
                Some(Cmd::Redo) => self.undo_shared(true),
                _ => self.grouped() && self.shared_input(ui, event),
            };
            if done {
                used.push(k);
            }
        }
        if used.is_empty() {
            return false;
        }
        // Une vue ne doit pas les refaire.
        ui.input_mut(|i| {
            let mut k = 0;
            i.events.retain(|_| {
                k += 1;
                used.binary_search(&(k - 1)).is_err()
            });
        });
        true
    }
}

/// L'onglet tient le clavier pour les extraits réunis.
pub(super) fn hold_focus(ui: &Ui, area: Rect, id: egui::Id) {
    ui.interact(area, id, Sense::focusable_noninteractive());
    ui.memory_mut(|m| {
        m.request_focus(id);
        m.set_focus_lock_filter(id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tenet_core::Language;

    struct Mem(HashMap<PathBuf, Document>);

    impl Sources for Mem {
        fn doc(&mut self, path: &Path) -> Option<&mut Document> {
            self.0.get_mut(path)
        }
    }

    /// Deux extraits de `a` (lignes 0 et 4), un de `b` ; le premier est l'extrait actif.
    fn setup() -> (MultiBuffer, Mem) {
        let mut src = Mem(HashMap::new());
        src.0.insert("a".into(), Document::new("foo one\n1\n2\n3\ntwo foo foo\n5", Language::Plain));
        src.0.insert("b".into(), Document::new("none\nfoo\nend", Language::Plain));
        let span = |p: &str, lines: Range<usize>| Span { path: p.into(), anchor: lines.start, lines, marks: Vec::new() };
        let mut b = MultiBuffer::new(vec![span("a", 0..1), span("a", 4..5), span("b", 0..3)], &mut src);
        b.excerpts[0].joined = true;
        b.shared.lead = b.excerpts[0].id;
        b.excerpts[0].doc.set_cursor(1, false);
        (b, src)
    }

    fn text(src: &mut Mem, p: &str) -> String {
        src.doc(Path::new(p)).unwrap().rope.to_string()
    }

    fn type_all(b: &mut MultiBuffer, t: &str) {
        b.edit_all(|e| e.doc.type_text(t));
    }

    #[test]
    fn next_occurrence_walks_the_excerpts() {
        let (mut b, _) = setup();
        b.next_occurrence();
        assert_eq!(b.excerpts[0].doc.primary().range(), 0..3);
        for want in [(2, 2), (3, 2), (4, 3), (4, 3)] {
            b.next_occurrence();
            assert_eq!(b.shared_count(), want);
        }
    }

    #[test]
    fn typing_everywhere_then_one_undo() {
        let (mut b, mut src) = setup();
        let (a0, b0) = (text(&mut src, "a"), text(&mut src, "b"));
        b.all_occurrences();
        assert_eq!(b.shared_count(), (4, 3));
        for t in ["x", "y", "\n"] {
            type_all(&mut b, t);
            b.sync(&mut src);
        }
        assert_eq!(text(&mut src, "a"), "xy\n one\n1\n2\n3\ntwo xy\n xy\n\n5");
        assert_eq!(text(&mut src, "b"), "none\nxy\n\nend");
        // Le second extrait de a : une ligne plus bas, deux de plus.
        assert_eq!(b.excerpts.iter().map(|e| e.lines.clone()).collect::<Vec<_>>(), vec![0..2, 5..8, 0..4]);
        for e in &b.excerpts {
            let doc = src.0.get(&e.path).unwrap();
            assert_eq!(lines_text(&doc.rope, &e.lines), e.doc.rope.to_string());
        }
        // Même après la fin des curseurs multiples, Ctrl-Z annule partout, et refaire refait.
        let after = text(&mut src, "a");
        b.dissolve(Some(0));
        b.excerpts[0].joined = true;
        while b.undo_shared(false) && text(&mut src, "a") != a0 {
            b.sync(&mut src);
        }
        b.sync(&mut src);
        assert_eq!((text(&mut src, "a"), text(&mut src, "b")), (a0, b0));
        assert_eq!(b.shared_count(), (4, 3));
        while text(&mut src, "a") != after {
            assert!(b.undo_shared(true));
            b.sync(&mut src);
        }
        assert_eq!(text(&mut src, "b"), "none\nxy\n\nend");
    }

    #[test]
    fn copy_and_paste_one_line_per_cursor() {
        let (mut b, mut src) = setup();
        b.all_occurrences();
        assert_eq!(b.copy_shared(), "foo\nfoo\nfoo\nfoo");
        b.paste_shared("A\nB\nC\nD");
        b.sync(&mut src);
        assert_eq!(text(&mut src, "a"), "A one\n1\n2\n3\ntwo B C\n5");
        assert_eq!(text(&mut src, "b"), "none\nD\nend");
    }

    #[test]
    fn an_edit_made_alone_is_not_undone_with_the_others() {
        let (mut b, mut src) = setup();
        b.all_occurrences();
        type_all(&mut b, "x");
        b.dissolve(None);
        let d = &mut b.excerpts[2].doc;
        d.set_cursor(0, false);
        d.type_text("Z");
        b.excerpts[0].joined = true;
        assert!(b.undo_shared(false));
        b.sync(&mut src);
        assert_eq!(text(&mut src, "a"), "foo one\n1\n2\n3\ntwo foo foo\n5");
        assert_eq!(text(&mut src, "b"), "Znone\nx\nend");
    }
}
