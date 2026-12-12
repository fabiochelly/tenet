//! La fenêtre « Validation du débogage » : les étapes de [`super::check`], cochées ou non, et
//! de quoi compléter ce qui manque. Les vérifications et les actions tournent sur un fil.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Color32, RichText, Ui, vec2};

use super::check::{self, Fix, Mark, Step};
use super::launch::Lang;
use crate::i18n::{t, tr};
use crate::icons::{self, Icon};
use crate::{theme, widgets};

/// Ce que la fenêtre demande à l'application.
#[derive(Clone, Debug, PartialEq)]
pub enum CheckAction {
    /// Ouvrir le terminal intégré avec cette ligne.
    Terminal(String),
    /// Démarrer l'écoute d'Xdebug.
    Listen,
}

type Slot<T> = Arc<Mutex<Option<T>>>;

#[derive(Default)]
pub struct Checker {
    pub open: bool,
    root: PathBuf,
    lang: Option<Lang>,
    listening: bool,
    steps: Vec<Step>,
    running: Option<Slot<Vec<Step>>>,
    /// Une action en cours (pkexec, téléchargement) : son résultat.
    job: Option<Slot<Result<String, String>>>,
    note: Option<(String, bool)>,
    /// Le téléchargement en attente d'accord (indice de l'étape).
    confirm: Option<usize>,
}

fn lang_name(l: Lang) -> &'static str {
    match l {
        Lang::Php => "PHP",
        Lang::Python => "Python",
        Lang::Js => "Node.js",
        Lang::Rust => "Rust",
    }
}

impl Checker {
    /// Ouvre la fenêtre et lance les vérifications.
    pub fn show(&mut self, ctx: &egui::Context, root: &Path, lang: Lang, listening: bool) {
        self.open = true;
        self.root = root.to_path_buf();
        if self.lang != Some(lang) {
            self.steps.clear();
        }
        self.lang = Some(lang);
        self.listening = listening;
        self.note = None;
        self.recheck(ctx);
    }

    fn recheck(&mut self, ctx: &egui::Context) {
        let Some(lang) = self.lang else { return };
        let slot: Slot<Vec<Step>> = Arc::default();
        self.running = Some(slot.clone());
        self.confirm = None;
        let (root, listening, ctx) = (self.root.clone(), self.listening, ctx.clone());
        std::thread::spawn(move || {
            let steps = check::steps(&root, lang, listening);
            if let Ok(mut s) = slot.lock() {
                *s = Some(steps);
            }
            ctx.request_repaint();
        });
    }

    fn spawn_job(&mut self, ctx: &egui::Context, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        let slot: Slot<Result<String, String>> = Arc::default();
        self.job = Some(slot.clone());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = f();
            if let Ok(mut s) = slot.lock() {
                *s = Some(r);
            }
            ctx.request_repaint();
        });
    }

    pub fn ui(&mut self, ctx: &egui::Context) -> Option<CheckAction> {
        if !self.open {
            return None;
        }
        if let Some(done) = self.running.as_ref().and_then(|s| s.lock().ok().and_then(|mut s| s.take())) {
            self.steps = done;
            self.running = None;
        }
        if let Some(r) = self.job.as_ref().and_then(|s| s.lock().ok().and_then(|mut s| s.take())) {
            self.job = None;
            self.note = Some(match r {
                Ok(m) => (m, true),
                Err(e) => (e, false),
            });
            // Après l'action : revérifier d'emblée.
            self.recheck(ctx);
        }
        let mut action = None;
        let mut open = self.open;
        let title = tr!("Validation du débogage — {}", self.lang.map(lang_name).unwrap_or(""));
        egui::Window::new(title).id(egui::Id::unique("dbg-check")).open(&mut open).frame(widgets::menu_frame().inner_margin(14)).default_width(640.0).default_height(520.0).resizable(true).collapsible(false).show(ctx, |ui| {
            action = self.body(ui);
        });
        self.open = open && self.open;
        action
    }

    fn body(&mut self, ui: &mut Ui) -> Option<CheckAction> {
        let mut action = None;
        let busy = self.running.is_some();
        ui.horizontal(|ui| {
            for l in [Lang::Php, Lang::Python, Lang::Js, Lang::Rust] {
                if ui.selectable_label(self.lang == Some(l), lang_name(l)).clicked() && self.lang != Some(l) {
                    self.lang = Some(l);
                    self.steps.clear();
                    self.recheck(ui.ctx());
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::action_button(ui, t("Revérifier"), false).clicked() && !busy {
                    self.note = None;
                    self.recheck(ui.ctx());
                }
            });
        });
        ui.add_space(6.0);
        if let Some((m, ok)) = &self.note {
            ui.label(RichText::new(m).size(12.5).color(if *ok { theme::SUCCESS } else { theme::DANGER }));
            ui.add_space(4.0);
        }
        if self.job.is_some() {
            ui.label(RichText::new(t("Action en cours…")).size(12.5).color(theme::MUTED));
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if self.steps.is_empty() && busy {
                mark_row(ui, Mark::Pending, t("Vérification…"), "");
            }
            let steps = self.steps.clone();
            for (i, s) in steps.iter().enumerate() {
                let mark = if busy { Mark::Pending } else { s.mark };
                mark_row(ui, mark, &s.title, &s.detail);
                if s.mark == Mark::Ok && s.fixes.iter().all(|f| *f != Fix::Listen) {
                    continue;
                }
                ui.indent(("dbg-check-step", i), |ui| {
                    if !s.help.is_empty() && s.mark != Mark::Ok {
                        ui.add(egui::Label::new(RichText::new(&s.help).size(12.5).color(theme::TEXT)).wrap());
                    }
                    if !s.code.is_empty() && s.mark != Mark::Ok {
                        code_block(ui, i, &s.code);
                    }
                    ui.horizontal_wrapped(|ui| {
                        for f in &s.fixes {
                            if let Some(a) = self.fix_button(ui, i, f) {
                                action = Some(a);
                            }
                        }
                    });
                });
                ui.add_space(6.0);
            }
        });
        action
    }

    fn fix_button(&mut self, ui: &mut Ui, i: usize, f: &Fix) -> Option<CheckAction> {
        let enabled = self.job.is_none() && self.running.is_none();
        match f {
            Fix::Run { label, argv } => {
                if widgets::action_button(ui, label, false).clicked() && enabled {
                    let argv = argv.clone();
                    self.spawn_job(ui.ctx(), move || {
                        let out = crate::platform::command(&argv[0]).args(&argv[1..]).stdin(std::process::Stdio::null()).output().map_err(|e| format!("{} : {e}", argv[0]))?;
                        if out.status.success() {
                            Ok(t("Commande exécutée ; nouvelle vérification.").into())
                        } else {
                            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                            Err(if err.is_empty() { t("Commande annulée ou refusée.").into() } else { err })
                        }
                    });
                }
            }
            Fix::Terminal { label, line } => {
                if widgets::action_button(ui, label, false).clicked() {
                    return Some(CheckAction::Terminal(line.clone()));
                }
            }
            Fix::Listen => {
                if !self.listening && widgets::action_button(ui, t("Écouter les connexions Xdebug"), false).clicked() {
                    self.listening = true;
                    return Some(CheckAction::Listen);
                }
            }
            Fix::Tool(id) => {
                if widgets::action_button(ui, t("Installer"), false).clicked() {
                    crate::tools::want(id, t("Débogage"));
                    self.note = Some((t("Acceptez la proposition en bas à droite ; revérifiez ensuite.").into(), true));
                }
            }
            Fix::Download { url, dest } => {
                if self.confirm == Some(i) {
                    ui.label(RichText::new(tr!("Télécharger {} dans {} ?", url, dest.display())).size(12.5).color(theme::WARNING));
                    if widgets::action_button(ui, t("Oui, télécharger"), false).clicked() && enabled {
                        self.confirm = None;
                        let (url, dest) = (url.clone(), dest.clone());
                        self.spawn_job(ui.ctx(), move || {
                            let bytes = reqwest::blocking::get(&url).and_then(|r| r.error_for_status()).and_then(|r| r.bytes()).map_err(|e| e.to_string())?;
                            std::fs::write(&dest, &bytes).map_err(|e| tr!("{} : {}", dest.display(), e))?;
                            Ok(tr!("{} enregistré ; ajoutez la ligne zend_extension à php.ini.", dest.display()))
                        });
                    }
                    if ui.button(t("Annuler")).clicked() {
                        self.confirm = None;
                    }
                } else if widgets::action_button(ui, t("Télécharger la DLL"), false).clicked() {
                    self.confirm = Some(i);
                }
            }
        }
        None
    }
}

fn mark_row(ui: &mut Ui, mark: Mark, title: &str, detail: &str) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
        let (icon, color): (Icon, Color32) = match mark {
            Mark::Ok => (Icon::Check, theme::SUCCESS),
            Mark::Missing => (Icon::Cross, theme::DANGER),
            Mark::Warn => (Icon::Warning, theme::WARNING),
            Mark::Pending => (Icon::History, theme::MUTED),
        };
        icons::paint(ui.painter(), icon, rect, color);
        ui.label(RichText::new(title).size(13.0).color(theme::TEXT).strong());
        if !detail.is_empty() {
            ui.add(egui::Label::new(RichText::new(detail).size(12.5).color(theme::MUTED)).wrap());
        }
    });
}

fn code_block(ui: &mut Ui, i: usize, code: &str) {
    egui::Frame::new().fill(theme::FIELD).stroke(egui::Stroke::new(1.0, theme::BORDER)).corner_radius(theme::RADIUS_SM).inner_margin(8).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.add(egui::Label::new(RichText::new(code).monospace().size(12.0).color(theme::TEXT)).selectable(true));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                if ui.small_button(t("Copier")).on_hover_text(t("Copier dans le presse-papiers")).clicked() {
                    ui.ctx().copy_text(code.to_string());
                }
                let _ = i;
            });
        });
    });
    ui.add_space(4.0);
}
