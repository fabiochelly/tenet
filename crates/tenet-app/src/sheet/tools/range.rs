//! Ranges of rows chosen without dragging: a start row marked (Ctrl+B) that stays put while
//! the cursor moves, finds and jumps, then everything from it to the cursor selected
//! (Ctrl+Shift+B); the block around the cursor, up to the blank line above and the one below
//! (Ctrl+Shift+A); and the selected rows deleted (Ctrl+Shift+Delete).

use super::edit_kit as form;
use super::{has_table, Cmd, Command, Cx, Tool};
use crate::i18n::tr;
use crate::sheet::grid::{fmt_int, Action, Cell};
use crate::sheet::job::Job;
use crate::sheet::tab::Tab;
use tenet_grid_engine::blocks;
use std::time::Duration;

pub fn commands() -> Vec<Command> {
    // Ctrl+Shift+B before Ctrl+B: a shortcut's Ctrl+B also matches with Shift held.
    vec![
        Command { name: "Select from the start row to here", group: "Rows", keys: Some("Ctrl+Shift+B"), enabled: |t| has_table(t) && t.grid.mark.is_some(), run: |cx| { let r = here(cx.tab); let m = select_to_mark(cx.tab, r); say(cx, m) } },
        Command { name: "Mark the start row", group: "Rows", keys: Some("Ctrl+B"), enabled: has_table, run: |cx| { let r = here(cx.tab); let m = toggle_mark(cx.tab, r); say(cx, m) } },
        Command { name: "Show the start row", group: "Rows", keys: None, enabled: |t| has_table(t) && t.grid.mark.is_some(), run: |cx| { if let Err(e) = show_mark(cx.tab) { cx.toast(e) } } },
        Command { name: "Delete from the start row to here", group: "Rows", keys: None, enabled: |t| has_table(t) && t.grid.mark.is_some(), run: |cx| {
            let r = here(cx.tab);
            match select_to_mark(cx.tab, r) { Ok(_) => delete_selected(cx), Err(e) => cx.toast(e) }
        } },
        Command { name: "Delete the selected rows", group: "Rows", keys: Some("Ctrl+Shift+Delete"), enabled: |t| has_table(t) && t.grid.cursor.is_some(), run: delete_selected },
        Command { name: "Select block", group: "Rows", keys: Some("Ctrl+Shift+A"), enabled: has_table, run: |cx| { let r = here(cx.tab); cx.out.push(Cmd::Tool(Box::new(SelectBlock::at(r)))) } },
    ]
}

/// The cursor's row (the first row on screen without one).
fn here(t: &Tab) -> usize {
    t.grid.cursor.map_or(t.grid.top, |c| c.row)
}

fn say(cx: &mut Cx, r: Result<String, String>) {
    cx.toast(r.unwrap_or_else(|e| e));
}

/// A row's number as the gutter shows it ("+" for one added here).
fn number(t: &Tab, id: tenet_grid_engine::RowId) -> String {
    let Some(st) = t.st() else { return String::new() };
    if (id as usize) < st.base.n { fmt_int((id as usize + 1).saturating_sub(st.header as usize)) } else { "+".into() }
}

/// Ctrl+B: row `row` becomes the start row; on the start row already, the mark goes.
pub fn toggle_mark(t: &mut Tab, row: usize) -> Result<String, String> {
    if row >= t.shown() { return Err(crate::i18n::t("Aucune ligne à marquer ici.").into()); }
    let id = t.shown_id(row);
    if t.grid.mark == Some(id) {
        t.grid.mark = None;
        return Ok(crate::i18n::t("Ligne de départ retirée.").into());
    }
    t.grid.mark = Some(id);
    Ok(tr!("Ligne de départ : {}. Allez à la dernière ligne (flèches, Ctrl-F, Ctrl-G), puis Ctrl-Maj-B sélectionne la plage ; Ctrl-Maj-Suppr la supprime.", number(t, id)))
}

/// Where the start row is shown, or why it is not.
fn mark_pos(t: &mut Tab) -> Result<usize, String> {
    let Some(id) = t.grid.mark else { return Err(crate::i18n::t("Pas de ligne de départ : Ctrl-B sur la première ligne de la plage.").into()) };
    match t.position_of(id) {
        Some(p) => Ok(p),
        None if t.narrowed() => Err(tr!("La ligne de départ ({}) est masquée par les filtres.", number(t, id))),
        None => {
            t.grid.mark = None;
            Err(crate::i18n::t("La ligne de départ a été supprimée : marquez-en une autre avec Ctrl-B.").into())
        }
    }
}

/// Ctrl+Shift+B: every row from the start row to `row` selected, whole.
pub fn select_to_mark(t: &mut Tab, row: usize) -> Result<String, String> {
    let from = mark_pos(t)?;
    let row = row.min(t.shown().saturating_sub(1));
    let ncols = t.st().map_or(1, |st| st.ncols);
    t.grid.anchor = Some(Cell { row: from, col: 0 });
    t.grid.cursor = Some(Cell { row, col: ncols.saturating_sub(1) });
    let n = from.abs_diff(row) + 1;
    Ok(match (n == 1, t.filtered()) {
        (true, false) => tr!("{} ligne sélectionnée.", fmt_int(n)),
        (false, false) => tr!("{} lignes sélectionnées.", fmt_int(n)),
        (true, true) => tr!("{} ligne sélectionnée (dans l'ordre affiché : les lignes que les filtres masquent restent).", fmt_int(n)),
        (false, true) => tr!("{} lignes sélectionnées (dans l'ordre affiché : les lignes que les filtres masquent restent).", fmt_int(n)),
    })
}

/// The start row scrolled into view, the cursor left where it is.
pub fn show_mark(t: &mut Tab) -> Result<(), String> {
    let p = mark_pos(t)?;
    let page = t.grid.page.max(1);
    t.grid.set_top(p.saturating_sub(page / 3));
    Ok(())
}

/// The selected rows, whole, deleted (several: asked first; Ctrl+Z brings them back).
pub fn delete_selected(cx: &mut Cx) {
    let Some((r, _)) = cx.tab.grid.range() else { return cx.toast(crate::i18n::t("Sélectionnez d'abord les lignes à supprimer.")) };
    let n = cx.tab.shown();
    let ids: Vec<_> = r.filter(|&p| p < n).map(|p| cx.tab.shown_id(p)).collect();
    if !ids.is_empty() { cx.out.push(Cmd::Act(Action::DeleteRows(ids))); }
}

/// The start row's line for the status bar: its number and, the cursor elsewhere, the rows
/// from it to the cursor.
pub fn status(t: &Tab) -> Option<String> {
    let id = t.grid.mark?;
    let mut s = tr!("Ligne de départ {}", number(t, id));
    // Found once per view and version (a filtered view of millions is looked through).
    let key = (id, t.view.as_ref().map_or(0, |v| std::sync::Arc::as_ptr(v) as usize), t.table.as_ref().map_or(0, |t| t.version()), t.shown());
    let pos = match t.grid.mark_at.get() {
        Some((k, p)) if k == key => p,
        _ => { let p = t.position_of(id); t.grid.mark_at.set(Some((key, p))); p }
    };
    match pos {
        None => s.push_str(&format!(" ({})", crate::i18n::t("masquée"))),
        Some(p) => if let Some(c) = t.grid.cursor.filter(|c| c.row != p) {
            s.push_str(&format!(" · {}", tr!("{} lignes jusqu'ici", fmt_int(p.abs_diff(c.row) + 1))));
        },
    }
    Some(s)
}

/// Selects the block around a row, in the order shown: up to the blank row above and the
/// one below. Found in the background (a block can be millions of lines); a note with
/// Cancel if it takes a while.
pub struct SelectBlock {
    row: usize,
    job: Option<Job<Option<(usize, usize)>>>,
    key: (u64, usize),
}

impl SelectBlock {
    pub fn at(row: usize) -> Self {
        SelectBlock { row, job: None, key: (0, 0) }
    }
}

/// What the block was looked for in: the table's version and the view.
fn view_key(t: &Tab) -> (u64, usize) {
    (t.table.as_ref().map_or(0, |t| t.version()), t.view.as_ref().map_or(0, |v| std::sync::Arc::as_ptr(v) as usize))
}

impl Tool for SelectBlock {
    fn single(&self) -> Option<&'static str> {
        Some("select-block")
    }

    fn show(&mut self, cx: &mut Cx) -> bool {
        if self.job.is_none() {
            let Some(st) = cx.tab.st().cloned() else { return false };
            self.key = view_key(cx.tab);
            let (row, ids) = (self.row, cx.tab.shown_ids());
            self.job = Some(Job::spawn(cx.ctx, move |cancel, _| {
                let mut tmp = Vec::new();
                blocks::block_at(ids.len(), row, |i| blocks::blank_row(&st, ids[i], &mut tmp), cancel)
            }));
        }
        let job = self.job.as_mut().unwrap();
        let Some(r) = job.poll() else {
            if job.elapsed() > Duration::from_millis(300) {
                cx.ctx.request_repaint_after(Duration::from_millis(100));
                if form::message(cx.ctx, cx.p, cx.m, "select-block", crate::i18n::t("Recherche du bloc…"), crate::i18n::t("Interrompre"), None, false).is_some() {
                    job.cancel();
                    return false;
                }
            }
            return true;
        };
        let t = &mut *cx.tab;
        if view_key(t) != self.key {
            cx.toast(crate::i18n::t("Les lignes ont changé entre-temps : réessayez."));
            return false;
        }
        match r {
            None => cx.toast(crate::i18n::t("Une ligne vide : placez le curseur sur une ligne du bloc.")),
            Some((start, end)) => {
                let ncols = t.st().map_or(1, |st| st.ncols);
                t.grid.anchor = Some(Cell { row: start, col: 0 });
                t.grid.cursor = Some(Cell { row: end, col: ncols.saturating_sub(1) });
                // Its first line on screen, near the top.
                t.grid.set_top(start.saturating_sub(2));
                let n = end - start + 1;
                let (first, last) = (number(t, t.shown_id(start)), number(t, t.shown_id(end)));
                cx.toast(if n == 1 { tr!("Lignes {} à {} sélectionnées ({} ligne). Ctrl-Maj-Suppr les supprime.", first, last, fmt_int(n)) } else { tr!("Lignes {} à {} sélectionnées ({} lignes). Ctrl-Maj-Suppr les supprime.", first, last, fmt_int(n)) });
            }
        }
        false
    }
}

/// The right-click menus' entries for row `pos` (the cell's and the row number's): mark it,
/// the range from the start row to it, and its block.
pub fn menu_items(ui: &mut eframe::egui::Ui, t: &mut Tab, pos: usize, p: &crate::sheet::theme::Palette, actions: &mut Vec<Action>) {
    use crate::sheet::icons::Icon;
    use crate::sheet::widgets::{sep, Item};
    if pos >= t.shown() { return; }
    let id = t.shown_id(pos);
    sep(ui, p);
    let on = t.grid.mark == Some(id);
    if Item::new(if on { crate::i18n::t("Retirer la ligne de départ") } else { crate::i18n::t("Marquer comme ligne de départ") }).icon(Icon::Goto).keys("Ctrl+B").show(ui, p).clicked() {
        t.grid.notice = Some(toggle_mark(t, pos).unwrap_or_else(|e| e));
        ui.close();
    }
    if t.grid.mark.is_some() && !on {
        if Item::new(crate::i18n::t("Sélectionner de la ligne de départ jusqu'ici")).icon(Icon::Rows).keys("Ctrl+Shift+B").show(ui, p).clicked() {
            t.grid.notice = Some(select_to_mark(t, pos).unwrap_or_else(|e| e));
            ui.close();
        }
        if Item::new(crate::i18n::t("Supprimer de la ligne de départ jusqu'ici")).icon(Icon::Trash).danger().show(ui, p).clicked() {
            match select_to_mark(t, pos) {
                Ok(_) => if let Some((r, _)) = t.grid.range() { actions.push(Action::DeleteRows(r.map(|q| t.shown_id(q)).collect())) },
                Err(e) => t.grid.notice = Some(e),
            }
            ui.close();
        }
    }
    if Item::new(crate::i18n::t("Sélectionner le bloc")).icon(Icon::Rows).keys("Ctrl+Shift+A").show(ui, p).clicked() {
        actions.push(Action::Tool(Box::new(SelectBlock::at(pos))));
        ui.close();
    }
}
