//! Ce que Tenet prête au module base de données : la traduction de ses textes et l'IA des
//! textes courants (`doc_model` : Gemini, Claude, sinon le modèle local « instruct »), comme
//! pour « Corriger avec l'IA » dans l'éditeur.

use std::sync::{Arc, Mutex};

use egui::{Painter, Rect, Shape};
use tenet_dbui::host::{AiRun, Host, Snapshot, TabLook, TabPaint};

use crate::app::{TabStyle, paint_minimal_line, paint_tab, tabs_ground};

/// Le style d'onglets en cours, aperçu des réglages compris.
static TAB_STYLE: Mutex<TabStyle> = Mutex::new(TabStyle::Neon);

/// À chaque image du module, avant son dessin.
pub fn set_tab_style(style: TabStyle) {
    *TAB_STYLE.lock().unwrap_or_else(|e| e.into_inner()) = style;
}

fn tab_style() -> TabStyle {
    *TAB_STYLE.lock().unwrap_or_else(|e| e.into_inner())
}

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

    fn tab_look(&self) -> TabLook {
        let s = tab_style();
        TabLook { height: s.height(), gap: s.gap(), quiet: s == TabStyle::Minimal }
    }

    fn place_tab(&self, r: Rect, bar: Rect) -> Rect {
        tab_style().place(r, bar)
    }

    fn paint_tab(&self, pt: &Painter, t: &TabPaint) {
        let style = tab_style();
        paint_tab(pt, style, t.rect, t.bar, t.active, t.hover, t.prev_active);
        if style == TabStyle::Minimal && (t.active || t.hover > 0.0) {
            paint_minimal_line(pt, t.name_center, t.bar, (!t.active).then_some(t.hover));
        }
    }

    fn tabs_ground(&self, span: Rect, active: Option<Rect>, bar: Rect, clip: Rect) -> Option<Shape> {
        tabs_ground(tab_style(), Some(span), active, bar, clip)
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
