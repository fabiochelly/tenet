//! What the window hosting the module lends it: the translation of the texts and the AI that
//! answers (Tenet's choice: its local model, Gemini or Claude). Alone, the module stays in
//! French and without AI.

use std::sync::{Arc, Mutex, RwLock};

use egui::{Painter, Rect, Shape};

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

/// The measures of a tab in the style chosen in Tenet's settings.
#[derive(Clone, Copy, Debug)]
pub struct TabLook {
    pub height: f32,
    pub gap: f32,
    /// The names of the other tabs fade further back.
    pub quiet: bool,
}

/// A tab whose background is to be drawn.
pub struct TabPaint {
    pub rect: Rect,
    pub bar: Rect,
    pub active: bool,
    /// 0 to 1.
    pub hover: f32,
    /// The tab before this one is the active one (or there is none).
    pub prev_active: bool,
    /// The middle of the name, across.
    pub name_center: f32,
}

pub trait Host: Send + Sync {
    fn tab_look(&self) -> TabLook;
    /// Where a tab goes in its bar.
    fn place_tab(&self, r: Rect, bar: Rect) -> Rect;
    fn paint_tab(&self, pt: &Painter, tab: &TabPaint);
    /// What the style puts behind all the tabs (`span`), if anything.
    fn tabs_ground(&self, span: Rect, active: Option<Rect>, bar: Rect, clip: Rect) -> Option<Shape>;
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

static POSTS: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());

/// A message for Tenet's message list (`true`: an error), rather than for the module's bar.
pub fn post(text: String, error: bool) {
    POSTS.lock().unwrap_or_else(|e| e.into_inner()).push((text, error));
}

/// Taken by Tenet after each frame of the module.
pub fn take_posts() -> Vec<(String, bool)> {
    std::mem::take(&mut *POSTS.lock().unwrap_or_else(|e| e.into_inner()))
}
