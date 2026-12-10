//! Tools: the dialogs and panels built on the engine's features (find &
//! replace, duplicates, pivot, Insights…). Each lives in its own file, owns
//! its state, and talks to the app through `Cx`: the active tab (its table,
//! view and edits) and a list of requests the app carries out after the frame.
//!
//! A tool is opened by a `Command` (main menu, command palette, shortcut) and
//! drawn every frame until `show` returns false. Long work goes through
//! `crate::sheet::job::Job`, never on the UI thread.

pub mod fill_example;
pub mod find;
pub mod bulk;
pub mod clean;
pub mod columns;
pub mod convert;
pub mod edit_kit;
pub mod lookup;
pub mod noise;
pub mod rows;
pub mod range;
pub mod formula;
pub mod fx_picker;
pub mod import;
pub mod form;
pub mod export;
pub mod split;
pub mod combine;
pub mod anonymize;
pub mod review;
pub mod compare;
pub mod tail;
pub mod dupes;
pub mod diagnose;
pub mod analysis_kit;
pub mod names;
pub use names::label;

use crate::sheet::tab::Tab;
use crate::sheet::theme::{Metrics, Palette};
use eframe::egui;
use std::path::PathBuf;

/// What a tool sees of the app while it is drawn.
pub struct Cx<'a> {
    pub ctx: &'a egui::Context,
    /// The tab the tool was opened on.
    pub tab: &'a mut Tab,
    pub p: &'a Palette,
    pub m: &'a Metrics,
    /// Requests the app carries out after the frame.
    pub out: &'a mut Vec<Cmd>,
}

impl Cx<'_> {
    pub fn toast(&mut self, msg: impl Into<String>) {
        self.out.push(Cmd::Toast(msg.into()));
    }
}

/// What a tool asks of the app.
pub enum Cmd {
    /// Open a file in a new tab (or switch to it).
    Open(PathBuf),
    /// Open a file in a tab behind the active one (it stays active).
    OpenBehind(PathBuf),
    Toast(String),
    /// The file was written by a save of ours: (its stamp as read, the one written, the
    /// sample of what was written: `base::file_sample`).
    Wrote(Option<tenet_grid_engine::Stamp>, tenet_grid_engine::Stamp, Option<u64>),
    /// Open another tool on the active tab.
    Tool(Box<dyn Tool>),
    /// A grid action on the active tab, as the grid's own (a deletion is asked about first).
    Act(crate::sheet::grid::Action),
}

pub trait Tool {
    /// Draws the tool (usually an `egui::Window` or `egui::Modal` with
    /// `theme::dialog_frame`). Returns false once it is closed.
    fn show(&mut self, cx: &mut Cx) -> bool;

    /// A tool open at most once per tab: opening it again replaces the one open.
    fn single(&self) -> Option<&'static str> {
        None
    }
}

/// An entry of the main menu and the command palette.
pub struct Command {
    pub name: &'static str,
    /// The menu section it belongs to ("File", "Rows", "Columns", "Look", "Transform"…).
    pub group: &'static str,
    /// Shown beside the name, e.g. "Ctrl+H".
    pub keys: Option<&'static str>,
    /// Whether it applies to this tab (most need a loaded table).
    pub enabled: fn(&Tab) -> bool,
    pub run: fn(&mut Cx),
}

/// A table to work on: read whole (while a big file loads, its first rows show and can be
/// edited, but a tool or a save would only see those).
pub fn has_table(t: &Tab) -> bool {
    t.table.is_some() && !t.partial()
}

/// Every tool's commands, in menu order: made once (the menu, the palette and the shortcuts
/// read them every frame).
pub fn commands() -> &'static [Command] {
    static ALL: std::sync::OnceLock<Vec<Command>> = std::sync::OnceLock::new();
    ALL.get_or_init(all_commands)
}

fn all_commands() -> Vec<Command> {
    let mut v = Vec::new();
    // Each tool module adds its own: `v.extend(module::commands());`
    v.extend(find::commands());
    v.extend(bulk::commands());
    v.extend(clean::commands());
    v.extend(noise::commands());
    v.extend(columns::commands());
    v.extend(lookup::commands());
    v.extend(convert::commands());
    v.extend(dupes::commands());
    v.extend(diagnose::commands());
    v.extend(formula::commands());
    v.extend(fill_example::commands());
    v.extend(fx_picker::commands());
    v.extend(export::commands());
    v.extend(review::commands());
    v.extend(anonymize::commands());
    v.extend(split::commands());
    v.extend(combine::commands());
    v.extend(compare::commands());
    v.extend(tail::commands());
    v.extend(rows::commands());
    v.extend(range::commands());
    v
}
