//! Rows: delete the rows the filters hide (asked first), and the paste that
//! grows the table (Ctrl+V, called by the app).

use super::edit_kit::{self as form, Snap};
use super::{has_table, Cmd, Command, Cx, Tool};
use crate::i18n::{t, tr};
use crate::sheet::grid::Cell;
use crate::sheet::job::Job;
use crate::sheet::tab::Tab;
use tenet_grid_engine::edit::clipboard::{apply_paste, parse_tsv, paste as plan_paste};
use tenet_grid_engine::edit::replace::{hidden_confirm, hidden_done, hidden_rows};
use tenet_grid_engine::edit::series::Rect;
use tenet_grid_engine::view;
use tenet_grid_engine::RowId;
use eframe::egui;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

pub fn commands() -> Vec<Command> {
    vec![
        Command { name: "Delete hidden rows", group: "Rows", keys: None, enabled: has_table, run: |cx| cx.out.push(Cmd::Tool(Box::new(DeleteHidden::default()))) },
        Command {
            name: "Clear all filters",
            group: "Rows",
            keys: None,
            enabled: |t| t.table.is_some() && (!t.filter.is_empty() || t.col_filters.iter().any(|s| !s.is_empty()) || t.restrict.is_some()),
            run: |cx| {
                clear_filters(cx.tab);
                cx.tab.refresh(cx.ctx);
            },
        },
        // A click on a title sorts the view only: this makes its order the file's.
        Command { name: "Write the sorted order to the file", group: "Rows", keys: None, enabled: |t| t.table.is_some() && !t.sort.is_empty(), run: |cx| cx.out.push(Cmd::Tool(Box::new(WriteSort::default()))) },
        Command { name: "Fill empty cells from above", group: "Rows", keys: None, enabled: has_table, run: fill_blanks },
        // Ctrl+D is the grid's own (it reads the selection there): these ask it for one.
        // Offered without a selection too: it then says what to select (as the web's).
        Command { name: "Fill series down", group: "Rows", keys: Some("Ctrl+D"), enabled: |t| t.table.is_some(), run: |cx| cx.tab.grid.want_fill_down = true },
        Command { name: "Show or hide columns…", group: "Columns", keys: None, enabled: has_table, run: |cx| cx.tab.grid.open_manager = true },
        Command { name: "Freeze the first column", group: "Columns", keys: None, enabled: |t| t.table.is_some() && t.grid.frozen == 0, run: |cx| crate::sheet::grid::freeze_to(cx.tab, 0) },
        Command { name: "Unfreeze the columns", group: "Columns", keys: None, enabled: |t| t.table.is_some() && t.grid.frozen > 0, run: |cx| cx.tab.grid.frozen = 0 },
        Command {
            name: "Fit every column to its content",
            group: "Columns",
            keys: None,
            enabled: has_table,
            run: |cx| {
                let Some(st) = cx.tab.st().cloned() else { return };
                for c in cx.tab.grid.shown_cols(st.ncols) {
                    let to = crate::sheet::grid::fit_width(cx.ctx, &st, cx.tab, c, cx.m);
                    if let Some(w) = cx.tab.grid.widths.get_mut(c) { *w = to; }
                }
            },
        },
        Command {
            name: "Reset the column widths",
            group: "Columns",
            keys: None,
            enabled: has_table,
            run: |cx| {
                if let Some(st) = cx.tab.st().cloned() { cx.tab.grid.reset_widths(&st, cx.ctx, cx.m); cx.toast(t("Largeur des colonnes rétablie.")); }
            },
        },
    ]
}

/// Fill empty cells from above (13-editor-series.js `fillBlanks`): the layout of exports
/// and pivot tables, where a category is written once at the top of its group. In the
/// selected columns (one selected cell: its whole column), in the order shown, each
/// blank cell takes the nearest value above it — above the selection too; blanks before
/// any value stay blank. One undo step.
/// Fill empty cells from above, in a job (`series::fill_blanks`, in parallel; the cells made a
/// patch there): the UI thread never walks a whole column.
fn fill_blanks(cx: &mut Cx) {
    let Some((rows, cols)) = cx.tab.grid.range() else {
        cx.out.push(Cmd::Toast(t("Sélectionnez d'abord la colonne à remplir : une cellule sélectionne toute sa colonne, une plage limite le remplissage à ses lignes.").into()));
        return;
    };
    let Some(st) = cx.tab.st().cloned() else { return };
    let n = cx.tab.shown();
    if n == 0 { return; }
    let sel = Rect { r0: *rows.start(), r1: (*rows.end()).min(n - 1), c0: *cols.start(), c1: *cols.end() };
    let vis = cx.tab.grid.shown_cols(st.ncols);
    let view = cx.tab.view.clone();
    let job = Job::spawn(cx.ctx, move |cancel, _| {
        let ids: Vec<RowId> = match &view { Some(v) => v.to_vec(), None => (0..st.len()).map(|p| st.data_id(p)).collect() };
        tenet_grid_engine::edit::series::fill_blanks(&st, &ids, &vis, sel, cancel).map(|r| r.map(|ch| (ch.len(), tenet_grid_engine::table::Patch::new(&ch))))
    });
    cx.out.push(Cmd::Tool(Box::new(FillBlanks { job, version: cx.tab.table.as_ref().map(|t| t.version()) })));
}

/// The fill under way: applied once ready, unless the table changed meanwhile.
struct FillBlanks {
    job: Job<Option<Result<(usize, tenet_grid_engine::table::Patch), &'static str>>>,
    version: Option<u64>,
}

impl Tool for FillBlanks {
    fn show(&mut self, cx: &mut Cx) -> bool {
        let Some(r) = self.job.poll() else { return true };
        match r {
            Some(Ok((k, patch))) if k > 0 && cx.tab.table.as_ref().map(|t| t.version()) == self.version => {
                cx.tab.apply_patch(patch, cx.ctx);
                cx.toast(if k > 1 { tr!("{} cellules vides remplies avec celle du dessus", crate::sheet::grid::fmt_int(k)) } else { tr!("{} cellule vide remplie avec celle du dessus", crate::sheet::grid::fmt_int(k)) });
            }
            Some(Ok(_)) => cx.toast(tenet_grid_engine::edit::series::NO_BLANK_TO_FILL),
            Some(Err(e)) => cx.toast(e),
            None => {}
        }
        false
    }
}

type Hidden = Result<HashSet<RowId>, &'static str>;

/// Keeps only the rows shown, once confirmed; the filters are then cleared
/// (they would now match every row, and leaving them on would hide that).
#[derive(Default)]
pub struct DeleteHidden {
    job: Option<Job<Option<Hidden>>>,
    found: Option<Hidden>,
    started: bool,
}

impl Tool for DeleteHidden {
    fn show(&mut self, cx: &mut Cx) -> bool {
        let Some(snap) = Snap::of(cx.tab) else { return false };
        let shown = cx.tab.shown();
        if !self.started {
            self.started = true;
            let filtered = shown < snap.st.len();
            self.job = Some(Job::spawn(cx.ctx, move |c, _| hidden_rows(&snap.st, &snap.rows(), filtered, c)));
        }
        if let Some(r) = self.job.as_mut().and_then(|j| j.poll()) {
            self.job = None;
            match r {
                Some(h) => self.found = Some(h),
                None => return false,
            }
        }
        let (p, m) = (cx.p, cx.m);
        match &self.found {
            None => true,
            Some(Err(msg)) => form::message(cx.ctx, p, m, "hidden", msg, t("OK"), None, false).is_none(),
            Some(Ok(set)) => match form::message(cx.ctx, p, m, "hidden", &hidden_confirm(set.len(), shown), t("Supprimer les lignes"), Some(t("Ne rien changer")), true) {
                None => true,
                Some(1) => false,
                Some(_) => {
                    let n = set.len();
                    let tab = &mut *cx.tab;
                    // Undo brings the filters back with the rows (and Redo clears them again).
                    let mut before = tab.col_view();
                    before.rest = Some((tab.filter.global.clone(), tab.expr_mode, tab.restrict.clone()));
                    if let Some(v) = tab.table.as_ref().map(|t| t.version()) { tab.keep_col_view(v, before); }
                    if let Some(t) = &mut tab.table {
                        t.delete_rows(set);
                    }
                    clear_filters(tab);
                    let mut after = tab.col_view();
                    after.rest = Some((String::new(), tab.expr_mode, None));
                    if let Some(v) = tab.table.as_ref().map(|t| t.version()) { tab.keep_col_view(v, after); }
                    tab.after_edit(true, cx.ctx);
                    let kept = tab.st().map_or(0, |s| s.len());
                    cx.toast(hidden_done(n, kept));
                    false
                }
            },
        }
    }
}

/// The sort shown, written as the rows' order: every row — the filters hide some, they
/// move too — sorted in the background, then one undo step. The view's sort is done
/// with: the rows now are in its order.
#[derive(Default)]
pub struct WriteSort {
    /// The table's version it sorted: an edit meanwhile, and the order is not applied.
    job: Option<(u64, Job<Option<Vec<RowId>>>)>,
    started: bool,
}

impl Tool for WriteSort {
    fn show(&mut self, cx: &mut Cx) -> bool {
        let Some(snap) = Snap::of(cx.tab) else { return false };
        let Some(version) = cx.tab.table.as_ref().map(|t| t.version()) else { return false };
        if !self.started {
            self.started = true;
            let (keys, kinds) = (cx.tab.sort.clone(), cx.tab.kinds.clone());
            if keys.is_empty() { return false; }
            self.job = Some((version, Job::spawn(cx.ctx, move |c, _| {
                let mut ids = snap.all();
                view::sort(&snap.st, &mut ids, &keys, &kinds, c).then_some(ids)
            })));
        }
        let Some((v, job)) = &mut self.job else { return false };
        let Some(r) = job.poll() else { return true };
        let Some(ids) = r else { return false };
        if *v != version {
            cx.toast(t("Le tableau a changé pendant le tri : l'ordre n'a pas été écrit."));
            return false;
        }
        let heads = cx.tab.st().map(|st| st.headers()).unwrap_or_default();
        let by: Vec<String> = cx.tab.sort.iter().map(|k| {
            let h = heads.get(k.col).cloned().unwrap_or_default();
            if k.desc { tr!("« {} » (décroissant)", h) } else { tr!("« {} »", h) }
        }).collect();
        let tab = &mut *cx.tab;
        let moved = tab.table.as_mut().is_some_and(|t| {
            let before = t.version();
            t.reorder(&ids) && t.version() != before
        });
        tab.sort.clear();
        tab.after_edit(true, cx.ctx);
        let name = tab.name.clone();
        cx.toast(if moved {
            format!("{name} | {}", tr!("{} — pas encore écrit dans le fichier, utilisez Enregistrer.", tr!("lignes triées par {}", by.join(t(", puis ")))))
        } else {
            tr!("{} | les lignes étaient déjà dans cet ordre.", name)
        });
        false
    }
}

pub(crate) fn clear_filters(tab: &mut Tab) {
    tab.filter.global.clear();
    tab.filter.hidden.clear();
    tab.filter.picks.clear();
    tab.col_filters.iter_mut().for_each(String::clear);
    tab.restrict = None;
    tab.grid.scroll = 0.0;
    tab.grid.cursor = None;
    tab.grid.anchor = None;
}

/// Ctrl+V at the selection: one value fills the whole selection; a block starts
/// at its top-left cell, and — when no filter or sort reorders the rows — adds
/// the rows and columns it needs past the end of the table. One undo step;
/// the selection then covers what was pasted. Returns the status line (None:
/// nothing selected).
///
/// For app.rs: `Action::Paste(text) => if let Some(s) = tools::rows::paste(tab, &text, ctx) { toast(s) }`.
pub fn paste(tab: &mut Tab, text: &str, ctx: &egui::Context) -> Option<String> {
    let (rows, cols) = tab.grid.range()?;
    let grid = parse_tsv(text);
    // One value: the whole selection takes it, as one text (a big selection in a job, its
    // line told when it is in).
    if let [line] = grid.as_slice() {
        if let [v] = line.as_slice() {
            let a = crate::sheet::grid::fill_selection(tab, v.clone(), true, ctx)?;
            let crate::sheet::grid::Action::Patch { patch, .. } = a else { return None };
            let n = patch.cells();
            if n == 0 { return Some(t("Rien n'a changé.").into()); }
            tab.apply_patch(patch, ctx);
            return Some(tr!("{} — pas encore écrit dans le fichier, utilisez Enregistrer.", tr!("{} cellules collées", tenet_grid_engine::edit::fmt_int(n))));
        }
    }
    let st = tab.st()?.clone();
    let can_grow = tab.view.is_none();
    let widest = grid.iter().map(Vec::len).max().unwrap_or(0);
    // Hidden columns are stepped over, as in the web: a block lands on the columns shown.
    let shown: Vec<usize> = (0..st.ncols).filter(|c| !tab.grid.hidden.contains(c)).collect();
    // Columns past the last one: added (titled "Column N") when the table may grow.
    let room = shown.iter().filter(|&&c| c >= *cols.start()).count();
    let need = if grid.len() > 1 || widest > 1 { widest.saturating_sub(room) } else { 0 };
    let extra = if can_grow { need } else { 0 };
    let vis: Vec<usize> = shown.into_iter().chain(st.ncols..st.ncols + extra).collect();
    let sel = Rect { r0: *rows.start(), r1: *rows.end(), c0: *cols.start(), c1: *cols.end() };
    // The rows the block reaches only (not every id shown), the plan made from its first one.
    let r0 = sel.r0.min(tab.shown());
    let ids: Vec<_> = (r0..(r0 + grid.len().max(sel.r1 + 1 - sel.r0)).min(tab.shown())).map(|p| tab.shown_id(p)).collect();
    let local = Rect { r0: sel.r0 - r0, r1: sel.r1 - r0, ..sel };
    let mut plan = plan_paste(&st, &ids, &vis, local, &grid, false, can_grow, &AtomicBool::new(false))?;
    plan.end.0 += r0;
    let end = plan.end;
    let added = plan.new_rows.len();
    let t = tab.table.as_mut()?;
    let old_n = t.st.ncols;
    let mut msg = String::new();
    t.batch(|t| {
        msg = apply_paste(t, plan, "pasted");
        if t.st.header && t.st.ncols > old_n {
            let h = t.st.all_id(0);
            let titles: Vec<_> = (old_n..t.st.ncols).map(|c| (h, c, format!("Column {}", c + 1))).collect();
            t.set_cells(&titles);
        }
    });
    let grew = tab.st().map_or(0, |s| s.ncols) > old_n;
    tab.after_edit(grew || added > 0, ctx);
    if grid.len() > 1 || widest > 1 {
        // A block's last columns empty add no column: the selection stops at the last there is.
        let last = tab.st().map_or(0, |s| s.ncols.saturating_sub(1));
        tab.grid.anchor = Some(Cell { row: sel.r0, col: sel.c0.min(last) });
        tab.grid.cursor = Some(Cell { row: end.0, col: end.1.min(last) });
    }
    Some(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A context whose fonts are loaded (a tab measures its columns).
    fn ctx() -> egui::Context {
        let ctx = egui::Context::default();
        // The first pass uploads the font atlas: hand its texture changes over, as a renderer would.
        ctx.run_ui(Default::default(), |_| {}).textures_delta.clear();
        ctx
    }

    fn cells(tab: &Tab) -> Vec<Vec<String>> {
        let st = tab.st().unwrap();
        let mut out = vec![st.headers()];
        for p in 0..st.len() {
            out.push((0..st.ncols).map(|c| st.cell(st.data_id(p), c)).collect());
        }
        out
    }

    #[test]
    fn paste_grows_rows_and_columns() {
        let ctx = ctx();
        let m = crate::sheet::theme::Metrics::default();
        let mut tab = Tab::memory("t".into(), b"a,b\n1,2\n3,4\n".to_vec(), &ctx, &m);
        tab.grid.select(Cell { row: 1, col: 1 }, false);
        let msg = paste(&mut tab, "x\ty\nz\tw\n", &ctx).unwrap();
        assert!(msg.starts_with("4 cells pasted, 1 rows added"), "{msg}");
        assert_eq!(cells(&tab), [vec!["a", "b", "Column 3"], vec!["1", "2", ""], vec!["3", "x", "y"], vec!["", "z", "w"]]);
        assert_eq!(tab.grid.cursor, Some(Cell { row: 2, col: 2 }));
        // One undo step takes it all back.
        tab.table.as_mut().unwrap().undo();
        assert_eq!(cells(&tab), [vec!["a", "b"], vec!["1", "2"], vec!["3", "4"]]);
    }

    #[test]
    fn one_value_fills_the_selection() {
        let ctx = ctx();
        let m = crate::sheet::theme::Metrics::default();
        let mut tab = Tab::memory("t".into(), b"a,b\n1,2\n3,4\n".to_vec(), &ctx, &m);
        tab.grid.select(Cell { row: 0, col: 0 }, false);
        tab.grid.select(Cell { row: 1, col: 1 }, true);
        paste(&mut tab, "z", &ctx).unwrap();
        assert_eq!(cells(&tab)[1..], [vec!["z", "z"], vec!["z", "z"]]);
    }

    /// A hidden column is stepped over: the block lands on the columns shown.
    #[test]
    fn paste_skips_hidden_columns() {
        let ctx = ctx();
        let m = crate::sheet::theme::Metrics::default();
        let mut tab = Tab::memory("t".into(), b"a,b,c\n1,2,3\n".to_vec(), &ctx, &m);
        tab.grid.hidden.insert(1);
        tab.grid.select(Cell { row: 0, col: 0 }, false);
        paste(&mut tab, "x\ty\n", &ctx).unwrap();
        assert_eq!(cells(&tab), [vec!["a", "b", "c"], vec!["x", "2", "y"]]);
    }
}
