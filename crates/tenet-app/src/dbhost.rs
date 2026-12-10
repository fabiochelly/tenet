//! Ce que Tenet prête au module base de données : la traduction de ses textes et l'IA des
//! textes courants (`doc_model` : Gemini, Claude, sinon le modèle local « instruct »), comme
//! pour « Corriger avec l'IA » dans l'éditeur.

use std::sync::Arc;

use tenet_dbui::host::{AiRun, Host, Snapshot};

struct DbHost {
    local_model: String,
}

struct JobRun(crate::aiask::Job);

impl AiRun for JobRun {
    fn snapshot(&self) -> Snapshot {
        self.0.shared.lock().map(|s| Snapshot { text: s.text.clone(), done: s.done, error: s.error.clone(), phase: s.phase.clone() }).unwrap_or_default()
    }

    fn cancel(&self) {
        self.0.cancel();
    }
}

impl Host for DbHost {
    fn tr(&self, fr: &'static str) -> &'static str {
        crate::i18n::t(fr)
    }

    fn writer(&self) -> String {
        crate::textai::writer(crate::textai::Use::Doc).1.to_string()
    }

    fn answer_language(&self) -> String {
        crate::aiask::answer_language().to_string()
    }

    fn ask(&self, ctx: &egui::Context, system: String, user: String) -> Result<Box<dyn AiRun>, String> {
        crate::aiask::ask_streaming(ctx, &self.local_model, system, user, 1500).map(|j| Box::new(JobRun(j)) as Box<dyn AiRun>)
    }
}

/// À l'ouverture du module, et quand les réglages changent.
pub fn install(settings: &crate::settings::Settings) {
    tenet_dbui::host::set_host(Arc::new(DbHost { local_model: settings.local_model.clone() }));
}
