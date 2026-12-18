//! Les failles connues des dépendances (`advisories`) et « Vérifier avec l'IA » (`aitriage`)
//! dans l'application : la vérification en arrière-plan et ses diagnostics, la demande au
//! modèle sur Alt-Entrée et le verdict sur le constat.

use super::*;
use crate::aiask;
use crate::aitriage::{self, Kind, Pending, Verdict};

/// La fonction envoyée au modèle : au plus ce nombre de lignes (sinon les lignes autour).
const MAX_FN_LINES: usize = 160;

/// Une signature lisible : `Classe::nom(type $a = 1, …): retour`.
fn sig_text(s: &tenet_core::signature::Signature) -> String {
    let params: Vec<String> = s
        .params
        .iter()
        .map(|p| {
            let mut x = String::new();
            if !p.ty.is_empty() {
                x.push_str(&p.ty);
                x.push(' ');
            }
            if p.variadic {
                x.push_str("...");
            }
            x.push_str(&p.name);
            if !p.default.is_empty() {
                x.push_str(" = ");
                x.push_str(&p.default);
            }
            x
        })
        .collect();
    let owner = if s.container.is_empty() { String::new() } else { format!("{}::", s.container) };
    let ret = if s.ret.is_empty() { String::new() } else { format!(": {}", s.ret) };
    format!("{owner}{}({}){ret}", s.name, params.join(", "))
}

impl App {
    /// À chaque image : la vérification des dépendances du projet (une fois), et son résultat.
    pub(super) fn poll_advisories(&mut self, ctx: &egui::Context) {
        if self.frame_nr <= 2 {
            return;
        }
        self.advisories.ensure(ctx, &self.root, self.settings.dependency_advisories);
        let Some(r) = self.advisories.poll() else { return };
        match r {
            Ok(Some(rep)) => {
                if rep.root != self.root {
                    return;
                }
                for name in ["composer.json", "composer.lock"] {
                    let path = rep.root.join(name);
                    let text = match self.tabs.iter().find_map(|t| match t {
                        Tab::Editor(e) if e.doc.path.as_deref() == Some(path.as_path()) => Some(e.doc.rope.to_string()),
                        _ => None,
                    }) {
                        Some(t) => t,
                        None => std::fs::read_to_string(&path).unwrap_or_default(),
                    };
                    let list = crate::advisories::diagnostics(&path, &text, &rep.hits);
                    self.put_diags(path, crate::advisories::SOURCE, list);
                }
                crate::ai::trace(&format!("avis de sécurité : {} paquets, {} avis touchent les versions installées{}", rep.packages, rep.hits.len(), if rep.cached { " (cache du jour)" } else { "" }));
                let n = rep.hits.iter().map(|h| &h.package).collect::<HashSet<_>>().len();
                if !rep.hits.is_empty() {
                    // Trouvé en arrière-plan au lancement : seulement dans l'historique des
                    // messages, en alerte (les constats sont dans composer.json et le panneau
                    // Problèmes) ; dans le pied, seulement pour une vérification demandée.
                    let msg = tr!("Failles connues : {} avis touchent {} paquets installés (voir composer.json et le panneau Problèmes)", rep.hits.len(), n);
                    if rep.forced {
                        self.message = Some((msg, true));
                    } else {
                        self.note(msg, true);
                    }
                } else if rep.forced {
                    self.message = Some((tr!("Aucune faille connue dans les {} paquets installés", rep.packages), false));
                }
            }
            Ok(None) => {}
            Err(e) => {
                // En arrière-plan, une panne de réseau ne mérite pas d'interrompre : seulement
                // dans le journal, sauf vérification demandée.
                crate::ai::trace(&format!("avis de sécurité : {e}"));
                if self.advisories.forced {
                    self.message = Some((tr!("Failles des dépendances : Packagist injoignable ({})", e), true));
                }
            }
        }
    }

    /// Le constat sur la ligne du curseur que l'IA peut juger : un avertissement ou une
    /// erreur qui porte un code, le plus grave.
    pub(super) fn triage_target(&self, here: &[Diagnostic]) -> Option<(usize, String, String)> {
        here.iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Warning) && d.source != crate::runtime::SOURCE && d.source != crate::advisories::SOURCE)
            .filter_map(|d| Some((d.line, crate::suppress::code_of(d)?.to_string(), d.message.lines().next().unwrap_or("").to_string())))
            .next()
    }

    /// La clé du verdict pour ce constat : (fichier, code, empreinte de la fonction).
    fn triage_key(&mut self, line: usize, code: &str) -> Option<(String, aiask::Region)> {
        let root = self.root.clone();
        let t = self.editor()?;
        let doc = &t.doc;
        let line = line.min(doc.len_lines().saturating_sub(1));
        let (a, b) = aiask::enclosing_function(doc, line, MAX_FN_LINES).unwrap_or((line.saturating_sub(15), line + 16));
        let region = aiask::region(doc, a, b);
        let rel = aiask::shown_path(doc.path.as_deref(), &root);
        Some((aitriage::key(&rel, code, aitriage::fingerprint(&region.text)), region))
    }

    /// Le verdict déjà rendu pour ce constat, sans rien demander.
    pub(super) fn triage_known(&mut self, line: usize, code: &str) -> Option<Verdict> {
        let (key, _) = self.triage_key(line, code)?;
        let v = self.triage.get(&key)?;
        if let Some(p) = self.editor().and_then(|t| t.doc.path.clone()) {
            self.triage_shown.insert((p, line, code.to_string()), v.clone());
        }
        Some(v)
    }

    /// « Vérifier avec l'IA » : le verdict gardé s'il existe, sinon une demande au modèle.
    pub(super) fn triage_start(&mut self, ctx: &egui::Context, line: usize, code: String, problem: String) {
        if let Some(v) = self.triage_known(line, &code) {
            self.message = Some((v.note(), false));
            return;
        }
        if self.triage_job.is_some() {
            self.message = Some((t("Une vérification par l'IA est déjà en cours").into(), true));
            return;
        }
        let Some((key, region)) = self.triage_key(line, &code) else { return };
        let root = self.root.clone();
        let index = self.indexer.current();
        let Some(tab) = self.editor() else { return };
        let doc = &tab.doc;
        let Some(path) = doc.path.clone() else { return };
        let rel = aiask::shown_path(Some(&path), &root);
        // Les signatures des fonctions appelées dans la fonction : celles du fichier, sinon
        // celles du projet (une seule par nom, pour rester court).
        let local = doc.signatures();
        let mut sigs = Vec::new();
        for name in aitriage::called_names(&region.text) {
            if let Some(s) = local.iter().find(|s| s.name.eq_ignore_ascii_case(&name)) {
                sigs.push(sig_text(s));
            } else if let Some(ix) = &index
                && let Some((_, s)) = ix.signatures(&name).first()
            {
                sigs.push(sig_text(s));
            }
            if sigs.len() >= 12 {
                break;
            }
        }
        let (system, user) = aitriage::prompt(&rel, doc.language.name(), &problem, line, region.start, &region.text, &sigs);
        // Jamais de chargement du gros modèle pour ça : Gemini ou Claude s'ils sont choisis ;
        // sinon le gros modèle local seulement s'il tourne déjà pour l'agent. Pas le petit
        // modèle local : il raisonne trop mal pour juger un constat (il ferait du bruit).
        let job = if crate::textai::active(crate::textai::Use::Doc).is_some() {
            aiask::ask(ctx, &self.settings.local_model, system, user, 400)
        } else if let Some(addr) = crate::agent::ready_server() {
            Ok(aiask::ask_server(ctx, addr, system, user, 400))
        } else {
            Err(t("Vérification par l'IA : choisissez Gemini ou Claude pour le texte, ou chargez le modèle de l'agent (il n'est jamais chargé pour ça)").to_string())
        };
        match job {
            Ok(job) => {
                self.triage_job = Some(Pending { job, path, line, code, key });
                self.message = Some((t("Vérification par l'IA…").into(), false));
            }
            Err(e) => self.message = Some((e, true)),
        }
    }

    /// La réponse arrivée : le verdict gardé et montré sur le constat.
    pub(super) fn poll_triage(&mut self) {
        if !self.triage_job.as_ref().is_some_and(|p| p.job.done()) {
            return;
        }
        let Some(p) = self.triage_job.take() else { return };
        let (text, error) = p.job.shared.lock().map(|s| (s.text.clone(), s.error.clone())).unwrap_or_default();
        if let Some(e) = error {
            self.message = Some((tr!("Vérification par l'IA : {}", e), true));
            return;
        }
        let Some(v) = aitriage::parse_reply(&text) else {
            self.message = Some((t("Vérification par l'IA : réponse illisible").into(), true));
            return;
        };
        self.triage.put(p.key, v.clone());
        self.message = Some((v.note(), v.kind == Kind::Real));
        self.triage_shown.insert((p.path, p.line, p.code), v);
    }

    /// Ajoute aux constats du fichier les verdicts déjà rendus (ligne de note de la carte).
    pub(super) fn triage_notes(&self, path: &Path, out: &mut [Diagnostic]) {
        if self.triage_shown.is_empty() {
            return;
        }
        for d in out.iter_mut() {
            let Some(code) = crate::suppress::code_of(d) else { continue };
            if let Some(v) = self.triage_shown.get(&(path.to_path_buf(), d.line, code.to_string())) {
                d.message = format!("{}\n→ {}", d.message, v.note());
            }
        }
    }
}
