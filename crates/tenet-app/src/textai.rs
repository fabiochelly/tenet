//! Qui rédige les textes : le modèle local, Gemini ou Claude, choisi séparément pour les textes
//! courants (`doc_model` : PHPDoc, corriger, expliquer, failles) et pour les messages de commit
//! (`commit_model`). L'autocomplétion a son propre choix (`ai_completion_provider`, voir `aicloud`).

use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Doc,
    Commit,
}

/// Un rédacteur distant (le local passe par `aiask` / `commitgen`).
#[derive(Clone, Debug, PartialEq)]
pub enum Remote {
    Gemini(crate::gemini::Config),
    Claude(String),
}

static CONFIG: Mutex<[Option<Remote>; 2]> = Mutex::new([None, None]);

pub fn configure(s: &crate::settings::Settings) {
    let key = if s.gemini_key.trim().is_empty() { std::env::var("GEMINI_API_KEY").unwrap_or_default() } else { s.gemini_key.trim().to_string() };
    let or = |v: &str, d: &str| if v.trim().is_empty() { d.to_string() } else { v.trim().to_string() };
    let pick = |choice: &str, gemini: String, claude: String| match choice.trim().to_lowercase().as_str() {
        "gemini" => Some(Remote::Gemini(crate::gemini::Config { key: key.clone(), model: gemini })),
        "claude" => Some(Remote::Claude(claude)),
        _ => None,
    };
    *CONFIG.lock().unwrap() = [
        pick(&s.doc_model, or(&s.gemini_model, crate::gemini::DEFAULT_MODEL), or(&s.claude_doc_model, crate::claude::DEFAULT_DOC_MODEL)),
        pick(&s.commit_model, or(&s.gemini_commit_model, crate::gemini::DEFAULT_COMMIT_MODEL), or(&s.claude_commit_model, crate::claude::DEFAULT_COMMIT_MODEL)),
    ];
}

/// Le rédacteur distant choisi pour cet usage (aucun : le modèle local).
pub fn active(u: Use) -> Option<Remote> {
    CONFIG.lock().unwrap()[u as usize].clone()
}

/// Qui rédige pour cet usage : son icône (en couleurs) et son nom.
pub fn writer(u: Use) -> (crate::icons::Icon, &'static str) {
    match active(u) {
        Some(Remote::Gemini(_)) => (crate::icons::Icon::AiGemini, "Gemini"),
        Some(Remote::Claude(_)) => (crate::icons::Icon::AiClaude, "Claude"),
        None => (crate::icons::Icon::AiTenet, "Tenet"),
    }
}

impl Remote {
    /// « Gemini… », « Claude… » : l'étape affichée pendant l'attente.
    pub fn phase(&self) -> &'static str {
        match self {
            Remote::Gemini(_) => "Gemini…",
            Remote::Claude(_) => "Claude…",
        }
    }

    pub fn run(&self, system: &str, user: &str, max_tokens: usize, cancel: &AtomicBool, on_piece: &mut dyn FnMut(&str)) -> Result<(), String> {
        match self {
            Remote::Gemini(cfg) => crate::gemini::stream(cfg, system, user, max_tokens, cancel, on_piece),
            Remote::Claude(model) => crate::claude::run(model, system, user, cancel, on_piece),
        }
    }
}
