//! L'IA locale dans l'éditeur : « Corriger avec l'IA » (Alt-Entrée sur un problème, ou sur une
//! faille trouvée), corriger la sélection, expliquer le code, chercher des failles. Les
//! demandes partent sur un autre fil (`aiask`), la carte `aiview` montre l'attente et les
//! réponses, une correction s'ouvre en aperçu (avant / après) à accepter ou rejeter.

use super::*;
use crate::aiask::{self, Region};
use crate::aiview::{Outcome, Panel, PanelAction, Purpose};

/// Une correction proposée, en attente d'acceptation.
pub(super) struct AiFix {
    pub hunk: crate::hunkview::Hunk,
    pub file: Option<PathBuf>,
    pub region: Region,
    pub new: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Query {
    Explain,
    FixSelection,
    Security,
}

impl App {
    fn ai_path(&self) -> Option<PathBuf> {
        match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) => t.doc.path.clone(),
            _ => None,
        }
    }

    fn ai_start(&mut self, ctx: &egui::Context, title: String, purpose: Purpose, region: Region, version: u64, prompt: (String, String), max_tokens: usize) {
        let file = self.ai_path();
        let (job, outcome) = match aiask::ask(ctx, &self.settings.commit_model, prompt.0, prompt.1, max_tokens) {
            Ok(j) => (Some(j), Outcome::Waiting),
            Err(e) => (None, Outcome::Error(e)),
        };
        self.ai_panel = Some(Panel { title, file, purpose, region, version, job, outcome, tenet: Vec::new(), timing: (0, 0), drawn: 0 });
    }

    /// Demande la correction du problème `problem` de la ligne `line` du fichier actif.
    pub(super) fn ai_fix(&mut self, ctx: &egui::Context, line: usize, problem: String) {
        let root = self.root.clone();
        let Some(tab) = self.editor() else { return };
        let doc = &tab.doc;
        let line = line.min(doc.len_lines().saturating_sub(1));
        let region = aiask::fix_region(doc, line);
        // Zone plus petite que sa fonction : la signature de celle-ci, pour le contexte.
        let context = match aiask::enclosing_function(doc, line, usize::MAX) {
            Some((a, _)) if a < region.start => doc.line_text(a).trim_end().to_string(),
            _ => String::new(),
        };
        let path = aiask::shown_path(doc.path.as_deref(), &root);
        let prompt = aiask::fix_prompt(&path, doc.language, &problem, line, &doc.line_text(line), &region, &context);
        let version = doc.version();
        let tokens = (region.text.len() / 2 + 200).min(3000);
        self.ai_start(ctx, t("Corriger avec l'IA").to_string(), Purpose::Fix { problem }, region, version, prompt, tokens);
    }

    pub(super) fn ai_query(&mut self, ctx: &egui::Context, q: Query) {
        let root = self.root.clone();
        let Some(tab) = self.editor() else { return };
        let doc = &tab.doc;
        let path = aiask::shown_path(doc.path.as_deref(), &root);
        let version = doc.version();
        let lang = doc.language;
        match q {
            Query::FixSelection => {
                let s = doc.primary();
                let (la, lb) = if s.is_empty() {
                    let r = aiask::fix_region(doc, doc.line_of(s.head));
                    (r.start, r.end)
                } else {
                    (doc.line_of(s.start()), doc.line_of(s.end().saturating_sub(1)).max(doc.line_of(s.start())) + 1)
                };
                let region = aiask::region(doc, la, lb.min(la + 200));
                let prompt = aiask::fix_selection_prompt(&path, lang, &region);
                let tokens = (region.text.len() / 2 + 200).min(3000);
                self.ai_start(ctx, t("Corriger la sélection avec l'IA").to_string(), Purpose::FixSelection, region, version, prompt, tokens);
            }
            Query::Explain => {
                let (region, _) = aiask::scan_region(doc);
                let prompt = aiask::explain_prompt(&path, lang, &region);
                self.ai_start(ctx, t("Explication du code").to_string(), Purpose::Explain, region, version, prompt, 500);
            }
            Query::Security => {
                let (region, truncated) = aiask::scan_region(doc);
                let prompt = aiask::security_prompt(&path, lang, &region);
                // Les failles déjà trouvées par les inspections de tenet, sûres, en tête.
                let mut tenet: Vec<aiask::Finding> = self
                    .active_diagnostics()
                    .into_iter()
                    .filter(|d| d.line >= region.start && d.line < region.end)
                    .filter(|d| crate::suppress::code_of(d).is_some_and(|c| matches!(c, "sql-injection" | "xss" | "command-injection" | "path-injection" | "code-injection")))
                    .map(|d| aiask::Finding { line: d.line, level: 2, problem: crate::diagview::parts(&d.message).text.to_string(), fix: String::new(), tenet: true })
                    .collect();
                tenet.extend(aiask::static_security(&region));
                tenet.sort_by_key(|f| f.line);
                self.ai_start(ctx, t("Failles de sécurité").to_string(), Purpose::Security { truncated }, region, version, prompt, 400);
                if let Some(p) = &mut self.ai_panel {
                    p.tenet = tenet;
                }
            }
        }
    }

    /// À chaque image : réponse arrivée, carte affichée, ses actions.
    pub(super) fn ai_poll(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.ai_panel else { return };
        if let Some(job) = p.job.as_ref().filter(|j| j.done()) {
            let s = job.shared.lock().map(|s| (s.text.clone(), s.error.clone(), s.load_ms, s.gen_ms)).unwrap_or_default();
            let (text, error, load, gen_ms) = s;
            p.timing = (load, gen_ms);
            p.job = None;
            let fix = match &p.purpose {
                Purpose::Fix { problem, .. } => Some(Some(problem.clone())),
                Purpose::FixSelection => Some(None),
                _ => None,
            };
            let outcome = match error {
                Some(e) => Outcome::Error(e),
                None => match &p.purpose {
                    Purpose::Explain => Outcome::Text(text.trim().replace("**", "").replace("### ", "").replace("## ", "")),
                    Purpose::Security { .. } => Outcome::Findings(aiask::parse_findings(&text, &p.region)),
                    _ => Outcome::Waiting,
                },
            };
            let outcome = match (fix, &outcome) {
                (Some(problem), Outcome::Waiting) => self.ai_proposal(&text, problem),
                _ => outcome,
            };
            if let Some(p) = &mut self.ai_panel {
                p.outcome = outcome;
            }
        }
        let Some(p) = &mut self.ai_panel else { return };
        match p.show(ctx) {
            PanelAction::None => {}
            PanelAction::Close => self.ai_panel = None,
            PanelAction::Goto(line) => {
                if let Some(tab) = self.editor() {
                    let at = tab.doc.line_start(line.min(tab.doc.len_lines().saturating_sub(1)));
                    tab.doc.set_cursor(at, false);
                    tab.doc.reveal_cursors();
                    tab.view.reveal();
                    tab.view.focus();
                }
            }
            PanelAction::Fix(line, problem) => self.ai_fix(ctx, line, problem),
        }
    }

    /// La réponse du modèle en aperçu, si elle change quelque chose.
    fn ai_proposal(&mut self, answer: &str, problem: Option<String>) -> Outcome {
        let Some(p) = &self.ai_panel else { return Outcome::Waiting };
        let (region, version, file) = (p.region.clone(), p.version, p.file.clone());
        let Some(new) = aiask::extract_code(answer, &region.text) else { return Outcome::Error(t("le modèle n'a rien proposé").into()) };
        if new.trim_end() == region.text.trim_end() {
            return Outcome::Error(t("Le modèle ne propose aucun changement.").into());
        }
        let Some(tab) = self.editor() else { return Outcome::Waiting };
        if tab.doc.path != file {
            return Outcome::Error(crate::i18n::t("Le fichier n'est plus affiché : redemandez la correction.").into());
        }
        let _ = version;
        let old: Vec<String> = region.text.lines().map(String::from).collect();
        let new_lines: Vec<String> = new.lines().map(String::from).collect();
        let change = tenet_core::diff::LineChange { kind: tenet_core::diff::ChangeKind::Modified, lines: region.start..region.start + new_lines.len(), old: region.start..region.end };
        let at = tab.view.caret_screen;
        let mut hunk = crate::hunkview::Hunk::new(change, old, new_lines, tab.doc.language, tab.doc.version(), at, 0, 1);
        hunk.ai = Some(problem.unwrap_or_else(|| crate::i18n::t("Bugs de la sélection").to_string()));
        self.overlay = Overlay::AiFix(Box::new(AiFix { hunk, file, region, new }));
        Outcome::Proposed
    }

    /// Applique la correction acceptée : un seul remplacement, annulable par Ctrl-Z. Refusé si
    /// les lignes ont changé entre-temps.
    pub(super) fn ai_apply(&mut self, fix: &AiFix) {
        let Some(tab) = self.editor() else { return };
        if tab.doc.path != fix.file {
            return;
        }
        let r = &fix.region;
        let now = aiask::region(&tab.doc, r.start, r.end);
        if now.text != r.text {
            self.message = Some((t("Le code a changé depuis la demande : correction non appliquée").into(), true));
            return;
        }
        let start = tab.doc.line_start(r.start);
        let end = tab.doc.line_end(r.end.saturating_sub(1).max(r.start));
        tab.doc.seal_history();
        tab.doc.apply(vec![(start..end, fix.new.clone())], Kind::Other);
        tab.doc.seal_history();
        tab.doc.set_cursor(start, false);
        tab.view.reveal();
        tab.view.focus();
        self.ai_panel = None;
        self.message = Some((t("Correction appliquée (Ctrl-Z pour l'annuler)").into(), false));
    }
}
