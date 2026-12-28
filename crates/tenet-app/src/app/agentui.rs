//! L'agent local dans l'application : ouvrir sa carte (commande « IA : agent local… »), lancer
//! la demande avec le texte des onglets ouverts, comparer la proposition d'un fichier
//! (à gauche) au fichier actuel (à droite, les flèches reprennent un bloc), tout appliquer dans
//! les onglets (non enregistré, Ctrl-Z possible).

use super::*;
use crate::agent::forms::{Kind as FormKind, Mode};
use crate::agentview::{AgentAction, AgentPanel};

impl App {
    /// Ouvre la carte de l'agent (ou la remet au premier plan si une demande tourne).
    pub(super) fn agent_open(&mut self) {
        self.agent_open_with(false);
    }

    /// `selection` : partir de la sélection (le ✦ posé à côté d'elle) plutôt que de la fonction
    /// qui entoure le curseur.
    pub(super) fn agent_open_with(&mut self, selection: bool) {
        if let Some(p) = &mut self.agent
            && (p.running() || p.job.is_some())
        {
            return;
        }
        let root = self.root.clone();
        let cursor = self.editor().and_then(|tab| {
            let doc = &tab.doc;
            let path = doc.path.as_deref()?;
            let rel = path.strip_prefix(&root).ok()?.to_string_lossy().replace('\\', "/");
            let sel = doc.primary();
            if selection && sel.anchor != sel.head {
                let (s, e) = (sel.anchor.min(sel.head), sel.anchor.max(sel.head));
                let a = doc.line_of(s);
                // Une fin de sélection en début de ligne n'en prend pas la ligne.
                let mut b = doc.line_of(e);
                if b > a && doc.line_start(b) == e {
                    b -= 1;
                }
                let text = crate::aiask::region(doc, a, b + 1).text;
                return Some(crate::agent::Cursor { selection: true, rel, start: a + 1, end: b + 1, text });
            }
            let line = doc.line_of(sel.head);
            let (a, b) = crate::aiask::enclosing_function(doc, line, 400)?;
            let text = crate::aiask::region(doc, a, b).text;
            Some(crate::agent::Cursor { selection: false, rel, start: a + 1, end: b, text })
        });
        let model = crate::agent::model(&self.settings.agent_model);
        // Les alertes déjà connues dans la fonction : des défauts trouvés sans le modèle.
        let known = cursor.as_ref().map_or_else(Vec::new, |c| {
            let diags = self.active_diagnostics();
            let here = diags.iter().filter(|d| d.severity >= Severity::Warning && (c.start..=c.end).contains(&(d.line + 1)));
            here.map(|d| (d.line + 1, d.message.lines().next().unwrap_or("").to_string(), d.source)).take(12).collect()
        });
        // Le fichier et la ligne du curseur, et le nom sous le curseur : pour ajouter et renommer.
        let mut word = None;
        let at = self.editor().and_then(|tab| {
            let doc = &tab.doc;
            let rel = doc.path.as_deref()?.strip_prefix(&root).ok()?.to_string_lossy().replace('\\', "/");
            let head = doc.primary().head;
            word = Some(doc.rope.slice(doc.word_at(head)).to_string()).filter(|w| w.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$'));
            Some((rel, doc.line_of(head) + 1))
        });
        let before = self.agent.take();
        let mut panel = AgentPanel::new(cursor, model, crate::agent::models());
        if let Some(p) = before {
            panel.prompt = p.prompt;
            panel.form = p.form;
        }
        panel.form.at = at;
        if let Some(w) = word {
            panel.form.texts[FormKind::Rename as usize][0] = w;
        }
        panel.form.known = known;
        self.agent = Some(panel);
    }

    /// Le texte actuel d'un fichier : son onglet s'il est ouvert, sinon le disque.
    fn agent_current(&self, path: &Path) -> Option<String> {
        self.tabs
            .iter()
            .find_map(|t| match t {
                Tab::Editor(e) if e.doc.path.as_deref() == Some(path) => Some(e.doc.rope.to_string()),
                _ => None,
            })
            .or_else(|| std::fs::read_to_string(path).ok())
    }

    /// À chaque image : la carte et ses actions.
    pub(super) fn agent_poll(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.agent else { return };
        match p.show(ctx) {
            AgentAction::None => {}
            AgentAction::Close => {
                if let Some(j) = &p.job {
                    j.cancel();
                }
                self.agent = None;
            }
            AgentAction::Start => {
                let mode = if p.form.kind == FormKind::Free { Mode::Free } else { Mode::Prepare(p.form.clone()) };
                self.agent_start(ctx, mode);
            }
            AgentAction::Fix(chosen, copies) => {
                let form = p.form.clone();
                self.agent_start(ctx, Mode::Fix { chosen, copies, form });
            }
            AgentAction::Goto(rel, line) => {
                let path = self.root.join(&rel);
                if path.is_file() {
                    self.open(ctx, &path, Some((line, 0)));
                }
            }
            AgentAction::Model(path) => {
                let path = path.to_string_lossy().into_owned();
                self.persist_json("agent_model", &serde_json::Value::from(path.as_str()).to_string());
                self.settings.agent_model = path;
            }
            AgentAction::Compare(i) => self.agent_compare(i),
            AgentAction::ApplyAll => self.agent_apply_all(ctx),
        }
    }

    fn agent_start(&mut self, ctx: &egui::Context, mode: Mode) {
        let buffers: HashMap<PathBuf, String> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                Tab::Editor(e) => e.doc.path.clone().map(|p| (p, e.doc.rope.to_string())),
                _ => None,
            })
            .collect();
        let root = self.root.clone();
        let model = self.settings.agent_model.clone();
        let Some(p) = &mut self.agent else { return };
        let req = crate::agent::Request { root, mode, task: p.prompt.trim().to_string(), cursor: if p.use_cursor || p.form.kind != FormKind::Free { p.cursor.clone() } else { None }, buffers };
        let fixing = matches!(req.mode, Mode::Fix { .. });
        match crate::agent::start(ctx, &model, req) {
            Ok(job) => {
                // Le diagnostic reste à portée : une correction refusée, et on y revient.
                p.diagnosis = if fixing { p.job.take() } else { None };
                p.error = None;
                p.applied.clear();
                p.job = Some(job);
            }
            Err(e) => p.error = Some(e),
        }
    }

    fn agent_proposal(&self, i: usize) -> Option<crate::agent::Proposal> {
        let j = self.agent.as_ref()?.job.as_ref()?;
        j.shared.lock().ok()?.proposals.get(i).cloned()
    }

    /// La proposition d'un fichier, à gauche, et son texte actuel, à droite.
    fn agent_compare(&mut self, i: usize) {
        let Some(prop) = self.agent_proposal(i) else { return };
        let current = self.agent_current(&prop.path).unwrap_or_default();
        let name = prop.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tab = DiffTab::new(tr!("{} ↔ agent", name), prop.path.clone(), t("Proposition de l'agent").to_string(), &prop.proposed, t("version actuelle").to_string(), &current, Language::from_path(&prop.path));
        let existing = self.tabs.iter().position(|t| matches!(t, Tab::Diff(d) if d.path == prop.path));
        match existing {
            Some(at) => {
                self.tabs[at] = Tab::Diff(Box::new(tab));
                self.active = at;
            }
            None => {
                let at = (self.active + 1).min(self.tabs.len());
                self.insert_tab(at, Tab::Diff(Box::new(tab)));
                self.active = at;
            }
        }
    }

    /// Chaque fichier proposé, dans son onglet : refusé si le fichier a changé depuis la demande.
    fn agent_apply_all(&mut self, ctx: &egui::Context) {
        let n = self.agent.as_ref().and_then(|p| p.job.as_ref()).and_then(|j| j.shared.lock().ok().map(|s| s.proposals.len())).unwrap_or(0);
        let (mut done, mut stale) = (0, Vec::new());
        for i in 0..n {
            if self.agent.as_ref().is_some_and(|p| p.applied.get(i).copied().unwrap_or(false)) {
                continue;
            }
            let Some(prop) = self.agent_proposal(i) else { continue };
            if self.agent_current(&prop.path).as_deref() != Some(prop.original.as_str()) {
                stale.push(prop.rel.clone());
                continue;
            }
            self.open(ctx, &prop.path, None);
            let Some(tab) = self.editor() else { continue };
            if tab.doc.path.as_deref() != Some(prop.path.as_path()) {
                continue;
            }
            let len = tab.doc.rope.len_chars();
            tab.doc.seal_history();
            tab.doc.apply(vec![(0..len, prop.proposed.clone())], Kind::Other);
            tab.doc.seal_history();
            done += 1;
            if let Some(p) = &mut self.agent
                && let Some(a) = p.applied.get_mut(i)
            {
                *a = true;
            }
        }
        self.message = Some(if stale.is_empty() {
            (tr!("Modifications de l'agent appliquées dans {} onglet(s) : non enregistrées, Ctrl-Z possible", done), false)
        } else {
            (tr!("Fichiers modifiés depuis la demande, non appliqués : {}", stale.join(", ")), true)
        });
    }
}
