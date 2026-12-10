//! « Corriger avec l'IA » on a failed query: the statement, the server's error and version, and
//! the structure (SHOW CREATE TABLE, never data) of the tables it names go to the AI chosen in
//! Tenet; its explanation streams into a card under the error, then the corrected query can
//! replace the failed one in the editor (Ctrl+Z undoes it), be run, or be copied.
//!
//! TENET_TEST_AI_ANSWER: a canned answer streamed instead of asking an AI (tests, captures);
//! `\n` in it is a line break.

use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Color32, FontId, Margin, RichText, Sense, Stroke, Ui, vec2};

use tenet_db::ai::{Task, build_prompt_in, extract_sql};
use tenet_db::sql::split::editor_statements;

use crate::host::{AiRun, Snapshot, t};
use crate::icons::{self, Icon};
use crate::theme;
use crate::widgets::{labeled_button, medium};

/// A statement that failed, as typed, and what the server said.
#[derive(Debug, PartialEq, Eq)]
pub struct Failed {
    pub sql: String,
    pub error: String,
    /// The editor's database when it ran.
    pub db: Option<String>,
}

/// What the server gave for the prompt: its version, the CREATE of the tables found, and
/// whether a named table was missing.
#[derive(Clone, Debug, Default)]
pub struct Schema {
    pub version: String,
    /// (table, CREATE statement)
    pub ddl: Vec<(String, String)>,
    pub missing: bool,
}

pub enum Stage {
    /// The structure is being read.
    Schema,
    Asking(Box<dyn AiRun>),
    Done,
    Failed(String),
}

pub struct AiFix {
    pub failed: Arc<Failed>,
    pub epoch: u64,
    pub stage: Stage,
    /// The answer so far.
    pub text: String,
    pub phase: String,
    pub writer: String,
    /// The tables whose structure was sent.
    pub tables: Vec<String>,
    pub started: Instant,
    /// The corrected query, once the answer is complete.
    pub proposed: Option<String>,
    /// It replaced the failed one in the editor.
    pub applied: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixAction {
    Replace,
    ReplaceRun,
    Copy,
    Stop,
    Close,
}

impl AiFix {
    pub fn new(failed: Arc<Failed>, epoch: u64) -> Self {
        let writer = if canned().is_some() { "Test".into() } else { crate::host::host().map_or_else(String::new, |h| h.writer()) };
        Self { failed, epoch, stage: Stage::Schema, text: String::new(), phase: t("lecture de la structure…").into(), writer, tables: Vec::new(), started: Instant::now(), proposed: None, applied: false }
    }

    pub fn running(&self) -> bool {
        matches!(self.stage, Stage::Schema | Stage::Asking(_))
    }

    /// The structure has arrived: the question goes to the AI.
    pub fn ask(&mut self, ctx: &egui::Context, schema: Schema, known_tables: Vec<String>) {
        self.tables = schema.ddl.iter().map(|d| d.0.clone()).collect();
        let task = task(&self.failed, schema, known_tables);
        let language = crate::host::host().map(|h| h.answer_language()).unwrap_or_default();
        let prompt = build_prompt_in(&task, &language);
        self.started = Instant::now();
        self.phase = t("réflexion…").into();
        let run = match canned() {
            Some(answer) => Ok(Box::new(Canned::start(ctx, answer)) as Box<dyn AiRun>),
            None => match crate::host::host() {
                Some(h) => h.ask(ctx, prompt.system, prompt.user),
                None => Err(t("Aucune IA disponible ici : ouvrez la base de données depuis Tenet.").to_string()),
            },
        };
        self.stage = match run {
            Ok(r) => Stage::Asking(r),
            Err(e) => Stage::Failed(e),
        };
    }

    /// Reads the answer so far (at each frame shown).
    pub fn refresh(&mut self) {
        let Stage::Asking(run) = &self.stage else { return };
        let Snapshot { text, done, error, phase } = run.snapshot();
        self.text = text;
        if !phase.is_empty() {
            self.phase = phase;
        }
        if done {
            self.stage = match error {
                Some(e) => Stage::Failed(e),
                None => {
                    self.proposed = extract_sql(&self.text).map(|s| s.trim().trim_end_matches(';').trim_end().to_string());
                    Stage::Done
                }
            };
        }
    }

    pub fn stop(&mut self) {
        if let Stage::Asking(run) = &self.stage {
            run.cancel();
        }
        self.stage = Stage::Failed(t("arrêté").into());
    }
}

/// The question for a failed statement.
pub fn task(failed: &Failed, schema: Schema, known_tables: Vec<String>) -> Task {
    Task::ExplainError {
        sql: failed.sql.clone(),
        error: failed.error.clone(),
        server_version: schema.version,
        schema_ddl: schema.ddl.into_iter().map(|d| tenet_db::ai::structure_only(&d.1)).collect(),
        known_tables: if schema.missing { known_tables } else { Vec::new() },
    }
}

fn canned() -> Option<String> {
    std::env::var("TENET_TEST_AI_ANSWER").ok().filter(|a| !a.is_empty()).map(|a| a.replace("\\n", "\n"))
}

/// A canned answer, streamed in small pieces as an AI would.
struct Canned {
    shared: Arc<Mutex<Snapshot>>,
}

impl Canned {
    fn start(ctx: &egui::Context, answer: String) -> Self {
        let shared = Arc::new(Mutex::new(Snapshot { phase: "Test…".into(), ..Default::default() }));
        let (sh, ctx) = (shared.clone(), ctx.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            let chars: Vec<char> = answer.chars().collect();
            for piece in chars.chunks(14) {
                std::thread::sleep(Duration::from_millis(35));
                let Ok(mut s) = sh.lock() else { return };
                if s.done {
                    return;
                }
                s.text.extend(piece);
                drop(s);
                ctx.request_repaint();
            }
            if let Ok(mut s) = sh.lock() {
                s.done = true;
            }
            ctx.request_repaint();
        });
        Self { shared }
    }
}

impl AiRun for Canned {
    fn snapshot(&self) -> Snapshot {
        self.shared.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn cancel(&self) {
        if let Ok(mut s) = self.shared.lock() {
            s.done = true;
        }
    }
}

// ---------------------------------------------------------------- Editor text

/// Where the failed statement `old` is in the editor's `text` (the one nearest the cursor), and
/// what replaces it: `new` without its final `;` (the editor keeps its own).
pub fn replace_statement(text: &str, cursor: usize, old: &str, new: &str) -> Option<(Range<usize>, String)> {
    let squash = |s: &str| s.trim().trim_end_matches(';').split_whitespace().collect::<Vec<_>>().join(" ");
    let want = squash(old);
    if want.is_empty() {
        return None;
    }
    let distance = |r: &Range<usize>| if cursor < r.start { r.start - cursor } else { cursor.saturating_sub(r.end) };
    let mut found: Vec<Range<usize>> = editor_statements(text).into_iter().filter(|r| squash(&text[r.clone()]) == want).collect();
    if found.is_empty() {
        // Part of a selection the splitter cuts otherwise: the text as it was.
        let old = old.trim();
        found = text.match_indices(old).map(|(k, _)| k..k + old.len()).collect();
    }
    let r = found.into_iter().min_by_key(distance)?;
    // Only the statement's own text: the spaces around it stay.
    let inner = &text[r.clone()];
    let start = r.start + (inner.len() - inner.trim_start().len());
    let end = r.start + inner.trim_end().len();
    let had_semi = text[start..end].ends_with(';');
    let mut new = new.trim().trim_end_matches(';').trim_end().to_string();
    if had_semi {
        new.push(';');
    }
    Some((start..end, new))
}

/// A line diff of two short texts: ('-', line), ('+', line) or (' ', line).
pub fn line_diff<'a>(old: &'a str, new: &'a str) -> Vec<(char, &'a str)> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a.len() * b.len() > 250_000 {
        return a.iter().map(|l| ('-', *l)).chain(b.iter().map(|l| ('+', *l))).collect();
    }
    // Longest common subsequence, from the end.
    let mut lcs = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i][j] = if a[i].trim_end() == b[j].trim_end() { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::with_capacity(a.len() + b.len());
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i].trim_end() == b[j].trim_end() {
            out.push((' ', b[j]));
            i += 1;
            j += 1;
        } else if i < a.len() && (j == b.len() || lcs[i + 1][j] >= lcs[i][j + 1]) {
            out.push(('-', a[i]));
            i += 1;
        } else {
            out.push(('+', b[j]));
            j += 1;
        }
    }
    out
}

/// The answer cut into prose and code blocks (an unclosed block runs to the end).
fn segments(answer: &str) -> Vec<(bool, String)> {
    let mut out: Vec<(bool, String)> = Vec::new();
    let mut code = false;
    let mut cur = String::new();
    for line in answer.lines() {
        if line.trim_start().starts_with("```") {
            if !cur.trim().is_empty() {
                out.push((code, std::mem::take(&mut cur).trim_end().to_string()));
            }
            cur.clear();
            code = !code;
            continue;
        }
        cur.push_str(line);
        cur.push('\n');
    }
    if !cur.trim().is_empty() {
        out.push((code, cur.trim_end().to_string()));
    }
    out
}

// ---------------------------------------------------------------- The card

/// The card under the failed statement's error.
pub fn show(ui: &mut Ui, fix: &mut AiFix, font_size: f32) -> Option<FixAction> {
    fix.refresh();
    let mut action = None;
    let running = fix.running();
    card_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        // ---- header: who answers, the wait, Stop or close.
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            icons::paint(ui.painter(), Icon::Sparkles, r, theme::PURPLE);
            ui.label(RichText::new(t("Correction par l'IA")).font(medium(13.0)).color(theme::TEXT));
            if !fix.writer.is_empty() {
                ui.label(RichText::new(format!("· {}", fix.writer)).size(12.5).color(theme::TEXT_DIM));
            }
            if running {
                ui.add_space(6.0);
                ui.spinner();
                ui.label(RichText::new(format!("{}  {} s", fix.phase, fix.started.elapsed().as_secs())).size(12.5).color(theme::YELLOW));
                // The seconds move on: one frame a second, no more.
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if running {
                    if labeled_button(ui, Icon::Stop, t("Arrêter"), false).clicked() {
                        action = Some(FixAction::Stop);
                    }
                } else if crate::widgets::icon_button(ui, Icon::Cross, t("Fermer"), true, None).clicked() {
                    action = Some(FixAction::Close);
                }
            });
        });
        if !fix.tables.is_empty() {
            let names = fix.tables.join(", ");
            ui.label(RichText::new(t("Structure envoyée (sans données) : {}").replace("{}", &names)).size(11.5).color(theme::FAINT));
        }
        // ---- the explanation, then the code it gives.
        let shown = segments(&fix.text);
        let done = matches!(fix.stage, Stage::Done);
        egui::ScrollArea::vertical().id_salt(("ai-fix-text", fix.epoch)).max_height(280.0).auto_shrink([false, true]).show(ui, |ui| {
            for (code, part) in &shown {
                // The corrected query is shown as a diff below, once complete.
                if *code && done && fix.proposed.is_some() {
                    continue;
                }
                if *code {
                    code_block(ui, part, font_size);
                } else {
                    ui.add(egui::Label::new(RichText::new(part.replace("**", "")).size(13.0).color(theme::TEXT)).wrap());
                }
            }
        });
        match &fix.stage {
            Stage::Failed(e) => {
                ui.label(RichText::new(e).size(12.5).color(theme::ERROR));
            }
            Stage::Done if fix.proposed.is_none() => {
                ui.label(RichText::new(t("La réponse ne contient pas de requête corrigée.")).size(12.5).color(theme::YELLOW));
            }
            _ => {}
        }
        // ---- before / after, and what to do with it.
        let Some(new) = fix.proposed.clone().filter(|_| done) else { return };
        diff_block(ui, &fix.failed.sql, &new, font_size);
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if fix.applied {
                let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Check, r, theme::GREEN);
                ui.label(RichText::new(t("Requête remplacée dans l'éditeur (Ctrl+Z l'annule)")).size(12.5).color(theme::GREEN));
            } else {
                if labeled_button(ui, Icon::Edit, t("Remplacer la requête"), true).clicked() {
                    action = Some(FixAction::Replace);
                }
                if labeled_button(ui, Icon::Play, t("Remplacer et exécuter"), false).clicked() {
                    action = Some(FixAction::ReplaceRun);
                }
            }
            if labeled_button(ui, Icon::Copy, t("Copier"), false).clicked() {
                action = Some(FixAction::Copy);
            }
        });
    });
    action
}

fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(theme::RAISED)
        .stroke(Stroke::new(1.0, theme::PURPLE.gamma_multiply(0.45)))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(14, 10))
        .outer_margin(Margin { left: 38, right: 14, top: 0, bottom: 10 })
}

fn code_frame() -> egui::Frame {
    egui::Frame::new().fill(theme::INPUT).stroke(Stroke::new(1.0, theme::BORDER)).corner_radius(7).inner_margin(Margin::symmetric(10, 6))
}

fn code_block(ui: &mut Ui, code: &str, font_size: f32) {
    code_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        let job = crate::editor::highlight(code, (font_size - 1.0).max(10.0));
        ui.add(egui::Label::new(job).wrap());
    });
}

/// The failed query and the corrected one, line by line.
fn diff_block(ui: &mut Ui, old: &str, new: &str, font_size: f32) {
    let size = (font_size - 1.0).max(10.0);
    code_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        for (tag, line) in line_diff(old.trim(), new.trim()) {
            let (color, fill) = match tag {
                '-' => (theme::ERROR, theme::ERROR.gamma_multiply(0.12)),
                '+' => (theme::GREEN, theme::GREEN.gamma_multiply(0.12)),
                _ => (theme::TEXT_DIM, Color32::TRANSPARENT),
            };
            egui::Frame::new().fill(fill).inner_margin(Margin::symmetric(4, 1)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(RichText::new(format!("{tag} {line}")).font(FontId::monospace(size)).color(if tag == ' ' { theme::TEXT_DIM } else { color })).wrap());
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_the_failed_statement_nearest_the_cursor() {
        let text = "SELECT 1;\n\nSELEC *\n  FROM clients;\n\nSELECT 2;\nSELEC * FROM clients;\n";
        // The cursor in the second copy: that one is replaced, the `;` after it left alone.
        let cursor = text.rfind("FROM").unwrap();
        let (r, new) = replace_statement(text, cursor, "SELEC * FROM clients", "SELECT *\nFROM clients;").unwrap();
        assert_eq!(&text[r.clone()], "SELEC * FROM clients");
        assert_eq!(new, "SELECT *\nFROM clients");
        // The cursor at the top: the first copy, written on two lines.
        let (r, new) = replace_statement(text, 0, "SELEC * FROM clients", "SELECT * FROM clients").unwrap();
        assert_eq!(&text[r.clone()], "SELEC *\n  FROM clients");
        let mut out = text.to_string();
        out.replace_range(r, &new);
        assert_eq!(out, "SELECT 1;\n\nSELECT * FROM clients;\n\nSELECT 2;\nSELEC * FROM clients;\n");
        // Without `;` in the editor, none added.
        let (r, new) = replace_statement("  SELEC 1  ", 0, "SELEC 1", "SELECT 1;").unwrap();
        assert_eq!((r, new.as_str()), (2..9, "SELECT 1"));
        // Gone from the editor: nothing replaced.
        assert!(replace_statement("SELECT 3", 0, "SELEC 1", "SELECT 1").is_none());
    }

    #[test]
    fn diff_and_segments() {
        let d = line_diff("SELECT a\nFROM t\nWHERE x = 1", "SELECT a\nFROM t2\nWHERE x = 1");
        assert_eq!(d, vec![(' ', "SELECT a"), ('-', "FROM t"), ('+', "FROM t2"), (' ', "WHERE x = 1")]);
        let s = segments("La colonne n'existe pas.\n\n```sql\nSELECT nom FROM t;\n```\nVoilà.");
        assert_eq!(s, vec![(false, "La colonne n'existe pas.".to_string()), (true, "SELECT nom FROM t;".to_string()), (false, "Voilà.".to_string())]);
        // Still streaming: the open block is code.
        assert_eq!(segments("Cause.\n```sql\nSELECT")[1], (true, "SELECT".to_string()));
    }

    /// The question names the tables the query reads and carries their structure only.
    #[test]
    fn task_from_failed_statement() {
        let failed = Failed { sql: "SELECT nom FROM clients c JOIN commandes o ON o.client = c.id".into(), error: "Unknown column 'nom' in 'field list'".into(), db: Some("shop".into()) };
        assert_eq!(tenet_db::ai::referenced_tables(&failed.sql), vec![(None, "clients".to_string()), (None, "commandes".to_string())]);
        let schema = Schema { version: "11.4.2-MariaDB".into(), ddl: vec![("clients".into(), "CREATE TABLE `clients` (`id` int, `name` varchar(50)) AUTO_INCREMENT=77".into())], missing: true };
        let task = task(&failed, schema, vec!["clients".into(), "commande".into()]);
        let p = build_prompt_in(&task, "Answer in English.");
        assert!(p.user.contains("SELECT nom FROM clients c JOIN commandes"));
        assert!(p.user.contains("Unknown column 'nom'"));
        assert!(p.user.contains("11.4.2-MariaDB"));
        assert!(p.user.contains("`name` varchar(50));"));
        assert!(!p.user.contains("AUTO_INCREMENT=77"));
        assert!(p.user.contains("clients, commande"));
        assert!(p.system.contains("Answer in English."));
    }

    /// The replacement is one step of the editor's undo.
    #[test]
    fn replacement_is_undoable() {
        let ctx = egui::Context::default();
        let mut ed = crate::editor::Editor::new("t", "SELECT 1;\nSELEC 2;".into());
        let (r, new) = replace_statement(&ed.text, 12, "SELEC 2", "SELECT 2").unwrap();
        ed.replace_range(&ctx, r, &new);
        assert_eq!(ed.text, "SELECT 1;\nSELECT 2;");
        let state = egui::text_edit::TextEditState::load(&ctx, ed.id()).unwrap();
        let mut undoer = state.undoer();
        let current = (state.cursor.char_range().unwrap(), ed.text.clone());
        assert_eq!(undoer.undo(&current).map(|s| s.1.as_str()), Some("SELECT 1;\nSELEC 2;"));
    }
}
