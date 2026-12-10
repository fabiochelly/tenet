//! What the window hosting the module lends it: the translation of the texts and the AI that
//! answers (Tenet's choice: its local model, Gemini or Claude). Alone, the module stays in
//! French and without AI.

use std::sync::{Arc, RwLock};

/// What a running answer has said so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub text: String,
    pub done: bool,
    pub error: Option<String>,
    /// The step shown while waiting (« chargement du modèle… »).
    pub phase: String,
}

/// A running answer. Its producer asks for a repaint when it has something new; dropping it
/// stops it.
pub trait AiRun: Send {
    fn snapshot(&self) -> Snapshot;
    fn cancel(&self);
}

pub trait Host: Send + Sync {
    /// A text of the interface in the chosen language (the French text when unknown).
    fn tr(&self, fr: &'static str) -> &'static str;
    /// Who answers: « Tenet » (local model), « Gemini », « Claude ».
    fn writer(&self) -> String;
    /// « Answer in English. »: added to the instructions.
    fn answer_language(&self) -> String;
    /// Sends a question; the answer streams.
    fn ask(&self, ctx: &egui::Context, system: String, user: String) -> Result<Box<dyn AiRun>, String>;
}

static HOST: RwLock<Option<Arc<dyn Host>>> = RwLock::new(None);

/// Set by Tenet when it opens the module, and again when its settings change.
pub fn set_host(host: Arc<dyn Host>) {
    *HOST.write().unwrap_or_else(|e| e.into_inner()) = Some(host);
}

pub fn host() -> Option<Arc<dyn Host>> {
    HOST.read().ok().and_then(|h| h.clone())
}

/// A text of the interface, translated by the host.
pub fn t(fr: &'static str) -> &'static str {
    match HOST.read().ok().as_ref().and_then(|h| h.as_ref()) {
        Some(h) => h.tr(fr),
        None => fr,
    }
}
