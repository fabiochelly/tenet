//! The SQL editor: highlighting from the lexer, line numbers, the statement under the cursor
//! underlined, and completion of columns, tables, databases, functions and keywords.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::text::{ByteIndex as B, CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{Align2, Color32, FontFamily, FontId, Galley, Id, Key, Modifiers, Pos2, Rect, RichText, Sense, Shape, Stroke, Ui, Vec2, pos2, vec2};

use tenet_db::catalog::Catalog;
use tenet_db::sql::complete::{Completion, ItemKind, complete};
use tenet_db::sql::lexer::scan;
use tenet_db::sql::split::{editor_statements, statement_at, statement_in};

use crate::icons::{self, Icon};
use crate::theme;

struct Popup {
    completion: Completion,
    selected: usize,
    /// Scroll to the selection on the next frame.
    reveal: bool,
}

/// Where a launched statement stands, for its ▶ in the margin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkStatus {
    Queued,
    Running,
    Ok,
    Error,
    /// Stopped, or not run after an error.
    Stopped,
}

/// A launched statement, found again in the text by its words.
#[derive(Clone, Debug)]
pub struct RunMark {
    pub text: String,
    pub status: MarkStatus,
}

pub struct Editor {
    pub text: String,
    id: Id,
    /// (text hash, font size) → job, so the lexer runs only when the text changes.
    job: Option<(u64, u32, Arc<LayoutJob>)>,
    /// The text as laid out last, given again as long as nothing it depends on has changed.
    laid_out: Option<LaidOut>,
    popup: Option<Popup>,
    /// Byte offsets of the cursor and selection, after the last frame.
    pub cursor: usize,
    pub selection: Option<std::ops::Range<usize>>,
    /// Set on the frame the text changed.
    pub changed: bool,
    request_focus: bool,
    /// Completion found nothing because a schema was still loading: retried when it arrives.
    awaiting: bool,
    seen_epoch: u64,
    /// (text hash, statements), found again only when the text changes.
    stmts: (u64, Vec<std::ops::Range<usize>>),
    /// INSERT column/value pair under the cursor, for (text hash, cursor): offsets in the text.
    pair: (u64, usize, Option<tenet_db::sql::insert_pairs::Pair>),
    /// Values of the INSERT under the cursor that look wrong for their column, for (text hash,
    /// catalog epoch, statement start).
    warns: (u64, u64, usize, Vec<(std::ops::Range<usize>, String, bool)>),
    /// A ▶ of the margin was clicked: the cursor is in its statement, to be run.
    pub run_request: bool,
    /// A database the INSERT under the cursor names whose tables are not loaded yet.
    pub want_db: Option<String>,
    /// The text fits again: the scroll area goes back to the top on the next frame.
    pub scroll_top: bool,
    /// When the text last changed (egui time): unclosed `(` or `'` wait for a pause.
    edited_at: f64,
}

/// A galley of the editor and what it was made for. A long script has a section per token:
/// handing its job to egui at each frame means copying and hashing all of them.
struct LaidOut {
    text_hash: u64,
    size_key: u32,
    wrap: f32,
    scale: f32,
    /// A one-letter galley out of egui's own cache: when egui hands out another one, it has
    /// dropped its galleys (fonts changed, glyph atlas rebuilt) and this one is stale too.
    witness: Arc<Galley>,
    galley: Arc<Galley>,
}

fn hash(text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

fn byte_of(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map_or(text.len(), |(b, _)| b)
}

fn char_of(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

pub(crate) fn highlight(text: &str, size: f32) -> LayoutJob {
    let font = FontId::new(size, FontFamily::Monospace);
    let mut job = LayoutJob { text: text.to_owned(), ..Default::default() };
    let mut last = 0;
    scan(text, |t| {
        if t.start > last {
            job.sections.push(egui::text::LayoutSection { leading_space: 0.0, wrap_indent: 0.0, byte_range: B(last)..B(t.start), format: TextFormat::simple(font.clone(), theme::TEXT) });
        }
        let (color, italics) = theme::syntax(t.kind);
        let format = if italics && crate::fonts::has_code_italic() {
            TextFormat { font_id: FontId::new(size, FontFamily::Name(crate::fonts::CODE_ITALIC_FAMILY.into())), color, ..Default::default() }
        } else {
            TextFormat { font_id: font.clone(), color, italics, ..Default::default() }
        };
        job.sections.push(egui::text::LayoutSection { leading_space: 0.0, wrap_indent: 0.0, byte_range: B(t.start)..B(t.end), format });
        last = t.end;
    });
    // Also for an empty text: without a section, its one row would have no height, and the
    // line number would sit on the top edge, half hidden.
    if last < text.len() || job.sections.is_empty() {
        job.sections.push(egui::text::LayoutSection { leading_space: 0.0, wrap_indent: 0.0, byte_range: B(last)..B(text.len()), format: TextFormat::simple(font, theme::TEXT) });
    }
    job
}

fn kind_badge(kind: ItemKind) -> (&'static str, Color32) {
    match kind {
        ItemKind::Column => ("c", theme::CYAN),
        ItemKind::Table => ("t", theme::ACCENT),
        ItemKind::View => ("v", theme::TEAL),
        ItemKind::Database => ("d", theme::YELLOW),
        ItemKind::Function => ("ƒ", theme::GREEN),
        ItemKind::Keyword => ("k", theme::PURPLE),
        ItemKind::Type => ("τ", theme::ORANGE),
        ItemKind::Snippet => ("*", theme::PINK),
    }
}

impl Editor {
    pub fn new(id: &str, text: String) -> Self {
        Self { text, id: Id::unique(("sql-editor", id)), job: None, laid_out: None, popup: None, cursor: 0, selection: None, changed: false, request_focus: true, awaiting: false, seen_epoch: 0, stmts: (u64::MAX, Vec::new()), pair: (u64::MAX, usize::MAX, None), warns: (u64::MAX, 0, usize::MAX, Vec::new()), run_request: false, want_db: None, scroll_top: false, edited_at: f64::NEG_INFINITY }
    }

    pub fn popup_open(&self) -> bool {
        self.popup.is_some()
    }

    /// The text a run takes: the selection, else the statement under the cursor.
    pub fn target(&self) -> Option<(std::ops::Range<usize>, String)> {
        if let Some(sel) = self.selection.clone().filter(|r| !self.text[r.clone()].trim().is_empty()) {
            return Some((sel.clone(), self.text[sel].to_string()));
        }
        statement_at(&self.text, self.cursor).map(|r| (r.clone(), self.text[r].to_string()))
    }

    /// Inserts `s` at the cursor (from the tree: a table name…).
    pub fn insert(&mut self, ctx: &egui::Context, s: &str) {
        let at = self.cursor.min(self.text.len());
        self.text.insert_str(at, s);
        self.set_cursor(ctx, at + s.len());
        self.changed = true;
        self.request_focus = true;
    }

    pub fn replace_all(&mut self, ctx: &egui::Context, s: String) {
        self.text = s;
        let end = self.text.len();
        self.set_cursor(ctx, end);
        self.request_focus = true;
    }

    #[cfg(test)]
    pub(crate) fn id(&self) -> Id {
        self.id
    }

    /// Replaces `range` with `s` as one step of the field's undo (Ctrl+Z gives the text back),
    /// the cursor after it.
    pub fn replace_range(&mut self, ctx: &egui::Context, range: std::ops::Range<usize>, s: &str) {
        let mut state = egui::text_edit::TextEditState::load(ctx, self.id).unwrap_or_default();
        let mut undoer = state.undoer();
        let before = state.cursor.char_range().unwrap_or_else(|| CCursorRange::one(CCursor::new(char_of(&self.text, self.cursor))));
        undoer.add_undo(&(before, self.text.clone()));
        self.text.replace_range(range.clone(), s);
        let end = range.start + s.len();
        let after = CCursorRange::one(CCursor::new(char_of(&self.text, end)));
        undoer.add_undo(&(after, self.text.clone()));
        state.set_undoer(undoer);
        state.cursor.set_char_range(Some(after));
        state.store(ctx, self.id);
        self.cursor = end;
        self.selection = None;
        self.changed = true;
        self.request_focus = true;
    }

    pub(crate) fn set_cursor(&mut self, ctx: &egui::Context, byte: usize) {
        let mut state = egui::text_edit::TextEditState::load(ctx, self.id).unwrap_or_default();
        state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(char_of(&self.text, byte)))));
        state.store(ctx, self.id);
        self.cursor = byte;
    }

    /// The completion list, as Ctrl+Space opens it (tests, captures).
    pub(crate) fn complete_now(&mut self, catalog: &Catalog) {
        self.refresh(catalog, true);
    }

    fn refresh(&mut self, catalog: &Catalog, force: bool) {
        let c = complete(&self.text, self.cursor, catalog);
        let after_dot = self.text[..self.cursor].ends_with('.');
        // `db.` or `db.ab` with db not loaded: wait for its tables.
        self.awaiting = c.items.is_empty() && !tenet_db::sql::complete::wanted_databases(&self.text, self.cursor, catalog).is_empty();
        // A whole record to propose (`INSERT INTO t (`, `UPDATE t SET `): open by itself.
        let snippet = c.items.first().is_some_and(|i| i.kind == ItemKind::Snippet);
        if c.items.is_empty() || (!force && c.prefix.is_empty() && !after_dot && !snippet) {
            self.popup = None;
            return;
        }
        // An exact, complete match alone: nothing left to propose.
        if !force && c.items.len() == 1 && c.items[0].label.eq_ignore_ascii_case(&c.prefix) {
            self.popup = None;
            return;
        }
        let selected = match &self.popup {
            Some(p) => p.completion.items.get(p.selected).and_then(|old| c.items.iter().position(|i| i.label == old.label && i.kind == old.kind)).unwrap_or(0),
            None => 0,
        };
        self.popup = Some(Popup { completion: c, selected, reveal: true });
    }

    fn accept(&mut self, ctx: &egui::Context) {
        let Some(p) = self.popup.take() else { return };
        let Some(item) = p.completion.items.get(p.selected) else { return };
        let r = p.completion.replace.clone();
        self.text.replace_range(r.clone(), &item.insert);
        self.set_cursor(ctx, r.start + item.insert.len());
        self.changed = true;
    }

    /// Keys the popup takes before the text field sees them.
    fn popup_keys(&mut self, ui: &Ui, catalog: &Catalog) {
        let ctx = ui.ctx().clone();
        if ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Space)) {
            self.refresh(catalog, true);
            return;
        }
        let Some(p) = self.popup.as_mut() else { return };
        let n = p.completion.items.len();
        let take = |k: Key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        if take(Key::ArrowDown) {
            p.selected = (p.selected + 1) % n;
            p.reveal = true;
        } else if take(Key::ArrowUp) {
            p.selected = (p.selected + n - 1) % n;
            p.reveal = true;
        } else if take(Key::PageDown) {
            p.selected = (p.selected + 10).min(n - 1);
            p.reveal = true;
        } else if take(Key::PageUp) {
            p.selected = p.selected.saturating_sub(10);
            p.reveal = true;
        } else if take(Key::Escape) {
            self.popup = None;
        } else if take(Key::Enter) || take(Key::Tab) {
            self.accept(&ctx);
        }
    }

    /// `epoch` changes when the schema known changes (tables arrived).
    pub fn show(&mut self, ui: &mut Ui, catalog: &Catalog, font_size: f32, epoch: u64, marks: &[RunMark]) {
        self.changed = false;
        if epoch != self.seen_epoch {
            self.seen_epoch = epoch;
            if self.awaiting {
                self.refresh(catalog, false);
            }
        }
        let has_focus = ui.memory(|m| m.has_focus(self.id));
        if has_focus {
            self.popup_keys(ui, catalog);
        }
        let size_key = (font_size * 10.0) as u32;
        let digits = (self.text.lines().count().max(1).ilog10() + 1).max(3) as f32;
        let char_w = ui.fonts_mut(|f| f.glyph_width(&FontId::new(font_size, FontFamily::Monospace), '0'));
        // Line numbers, and on the left the ▶ of each statement.
        let gutter = digits * char_w + 22.0 + 20.0;
        // Background and current line go under the text: their slots come first.
        let bg_slot = ui.painter().add(Shape::Noop);
        let gutter_slot = ui.painter().add(Shape::Noop);
        let line_slot = ui.painter().add(Shape::Noop);
        let stmt_slot = ui.painter().add(Shape::Noop);
        let pair_slot = ui.painter().add(Shape::Noop);
        let warn_slot = ui.painter().add(Shape::Noop);
        let job_cache = &mut self.job;
        let laid_out = &mut self.laid_out;
        let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, wrap: f32| -> Arc<Galley> {
            let text = buf.as_str();
            let h = hash(text);
            let scale = ui.pixels_per_point();
            let witness = ui.fonts_mut(|f| f.layout_job(LayoutJob::simple_singleline("0".to_owned(), FontId::new(font_size, FontFamily::Monospace), theme::TEXT)));
            if let Some(last) = laid_out.as_ref()
                && last.text_hash == h
                && last.size_key == size_key
                && last.wrap == wrap
                && last.scale == scale
                && Arc::ptr_eq(&last.witness, &witness)
            {
                return last.galley.clone();
            }
            let job = match job_cache {
                Some((jh, js, job)) if *jh == h && *js == size_key => job.clone(),
                _ => {
                    let job = Arc::new(highlight(text, font_size));
                    *job_cache = Some((h, size_key, job.clone()));
                    job
                }
            };
            let mut job = (*job).clone();
            job.wrap.max_width = wrap;
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            *laid_out = Some(LaidOut { text_hash: h, size_key, wrap, scale, witness, galley: galley.clone() });
            galley
        };
        // The margin of line numbers: room taken before the field (a frameless field has no margin).
        let output = ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(gutter);
            egui::TextEdit::multiline(&mut self.text)
            .id(self.id)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin { left: 0, right: 8, top: 8, bottom: 8 })
            .desired_width(f32::INFINITY)
            .desired_rows(1)
            // The field's own margins (top 8, bottom 8) come on top: without them, a short text
            // would still scroll by their height and hide the first line.
            .min_size(vec2(0.0, (ui.available_height() - 16.0).max(0.0)))
            .lock_focus(true)
            .code_editor()
            .layouter(&mut layouter)
            .show(ui)
        })
        .inner;
        let response = output.response.response.clone();
        if self.request_focus {
            response.request_focus();
            self.request_focus = false;
        }
        let galley = output.galley.clone();
        let origin = output.galley_pos;
        let painter = ui.painter();
        let rect = Rect::from_min_max(pos2(response.rect.min.x - gutter, response.rect.min.y), response.rect.max);
        painter.set(bg_slot, Shape::rect_filled(rect, 0.0, theme::BG));
        // The margin, from where the text really starts.
        let gx = origin.x;
        painter.set(gutter_slot, Shape::rect_filled(Rect::from_min_max(rect.min, pos2(gx - 8.0, rect.max.y)), 0.0, theme::mix(theme::BG, theme::PANEL, 0.6)));

        // Cursor and selection, as byte offsets.
        if let Some(range) = output.cursor_range {
            let [a, b] = range.sorted_cursors();
            let (a, b) = (byte_of(&self.text, a.index.0), byte_of(&self.text, b.index.0));
            self.cursor = byte_of(&self.text, range.primary.index.0);
            self.selection = (a != b).then_some(a..b);
        }
        let cursor_pos = galley.pos_from_cursor(CCursor::new(char_of(&self.text, self.cursor)));

        // Line numbers, the current one brighter.
        let font = FontId::new(font_size * 0.86, FontFamily::Monospace);
        let current_line = self.text[..self.cursor.min(self.text.len())].matches('\n').count();
        let mut line = 0;
        let mut new_paragraph = true;
        let clip = ui.clip_rect();
        for row in &galley.rows {
            let r = row.rect().translate(origin.to_vec2());
            if new_paragraph && r.max.y >= clip.min.y && r.min.y <= clip.max.y {
                let color = if line == current_line { theme::TEXT_DIM } else { theme::mix(theme::FAINT, theme::BG, 0.25) };
                painter.text(pos2(gx - 16.0, r.center().y), Align2::RIGHT_CENTER, (line + 1).to_string(), font.clone(), color);
            }
            if row.ends_with_newline {
                line += 1;
                new_paragraph = true;
            } else {
                new_paragraph = false;
            }
        }
        if response.has_focus() {
            let y = cursor_pos.translate(origin.to_vec2());
            painter.set(line_slot, Shape::rect_filled(Rect::from_min_max(pos2(gx - 8.0, y.min.y), pos2(rect.max.x, y.max.y)), 0.0, theme::CURRENT_LINE));
        }
        // Statements: a thin line between two of them, a ▶ on the first line of each.
        // The layouter has just hashed this very text.
        let h = self.job.as_ref().map_or_else(|| hash(&self.text), |job| job.0);
        if self.stmts.0 != h {
            self.stmts = (h, editor_statements(&self.text));
        }
        let stmts = std::mem::take(&mut self.stmts.1);
        let current = if self.selection.is_none() { statement_in(&stmts, &self.text, self.cursor) } else { None };
        // Offsets are asked in rising order: the characters are counted on from the last one.
        let text = &self.text;
        let mut counted = (0usize, 0usize);
        let mut at = |byte: usize| {
            let byte = byte.min(text.len());
            if byte < counted.0 {
                counted = (0, 0);
            }
            counted.1 += text[counted.0..byte].chars().count();
            counted.0 = byte;
            galley.pos_from_cursor(CCursor::new(counted.1)).translate(origin.to_vec2())
        };
        // The first statement not wholly above the view, by bisection: a long script costs what
        // is in view, not what is above it.
        let (mut first, mut end) = (0, stmts.len());
        while first < end {
            let mid = (first + end) / 2;
            let above = at(stmts[mid].end).max.y < clip.min.y - 40.0 && stmts.get(mid + 1).is_none_or(|n| at(n.start).min.y < clip.min.y);
            if above { first = mid + 1 } else { end = mid }
        }
        // INSERT: the column under the cursor and its values, or the value and its column.
        if self.pair.0 != h || self.pair.1 != self.cursor {
            let found = current.as_ref().and_then(|r| {
                let head = self.text[r.clone()].trim_start();
                let w = head.get(..7).unwrap_or(head);
                if !(w.eq_ignore_ascii_case("insert ") || w.eq_ignore_ascii_case("replace")) {
                    return None;
                }
                let mut p = tenet_db::sql::insert_pairs::pair_at(&self.text[r.clone()], self.cursor - r.start)?;
                let shift = |x: &mut std::ops::Range<usize>| *x = x.start + r.start..x.end + r.start;
                if let Some(c) = p.column.as_mut() {
                    shift(c);
                }
                p.values.iter_mut().for_each(shift);
                p.mismatched.iter_mut().for_each(|m| shift(&mut m.0));
                Some(p)
            });
            self.pair = (h, self.cursor, found);
        }
        // Mistakes seen without a server, over the whole script: syntax (red) and INSERT values
        // whose look does not fit their column's type (orange: a shifted column, typically).
        if self.warns.0 != h || self.warns.1 != epoch {
            let mut warns: Vec<(std::ops::Range<usize>, String, bool)> =
                tenet_db::sql::lint::check(&self.text, &stmts).into_iter().map(|d| (d.range, d.message, d.error)).collect();
            for r in stmts.iter().take(500) {
                let head = self.text[r.clone()].trim_start();
                let w = head.get(..7).unwrap_or(head);
                if !(w.eq_ignore_ascii_case("insert ") || w.eq_ignore_ascii_case("replace")) {
                    continue;
                }
                let src = &self.text[r.clone()];
                let Some(ins) = tenet_db::sql::insert_pairs::parse(src) else { continue };
                let db = ins.schema.as_deref().or(catalog.current.as_deref());
                if let Some(db) = db
                    && !catalog.loaded(db)
                    && catalog.database(db).is_some()
                {
                    self.want_db.get_or_insert_with(|| db.to_string());
                }
                let Some(t) = ins.table.as_deref().and_then(|t| catalog.table(db, t)) else { continue };
                let cols: Vec<Option<&tenet_db::catalog::Column>> = if ins.columns.is_empty() {
                    t.columns.iter().map(Some).collect()
                } else {
                    ins.columns
                        .iter()
                        .map(|c| {
                            let name = tenet_db::sql::lexer::unquote(src[c.clone()].trim());
                            t.columns.iter().find(|tc| tc.name.eq_ignore_ascii_case(&name))
                        })
                        .collect()
                };
                for c in &ins.columns {
                    let name = tenet_db::sql::lexer::unquote(src[c.clone()].trim());
                    if !t.columns.iter().any(|tc| tc.name.eq_ignore_ascii_case(&name)) {
                        warns.push((c.start + r.start..c.end + r.start, format!("colonne « {name} » inconnue dans {}", t.name), true));
                    }
                }
                for (_, vals) in &ins.rows {
                    for (k, v) in vals.iter().enumerate() {
                        if v.is_empty() {
                            continue;
                        }
                        if let Some(Some(c)) = cols.get(k)
                            && let Some(why) = tenet_db::sql::insert_pairs::suspicious(&src[v.clone()], &c.column_type, c.nullable, &c.key)
                        {
                            warns.push((v.start + r.start..v.end + r.start, format!("{} : {why}", c.name), false));
                        }
                    }
                }
            }
            self.warns = (h, epoch, 0, warns);
        }
        // A note under the value at the cursor: its column (when none are listed) and what
        // looks wrong with it. Drawn last, over the text.
        let mut note: Vec<(String, Color32)> = Vec::new();
        let mut note_at: Option<Rect> = None;
        if !self.warns.3.is_empty() {
            let mut shapes = Vec::new();
            let hover = response.hover_pos();
            let mut tip = None;
            // Not yet closed where one is typing: shown after a short pause, not at each key.
            const PAUSE: f64 = 0.8;
            let since = ui.input(|i| i.time) - self.edited_at;
            let typing_in = if since < PAUSE { current.clone() } else { None };
            if since < PAUSE {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(PAUSE - since + 0.01));
            }
            let mut warns: Vec<&(std::ops::Range<usize>, String, bool)> = self
                .warns
                .3
                .iter()
                .filter(|w| !(w.2 && typing_in.as_ref().is_some_and(|r| r.start <= w.0.start && w.0.start <= self.cursor && self.cursor <= r.end + 1)))
                .collect();
            warns.sort_by_key(|w| w.0.start);
            for (r, why, error) in warns {
                let color = if *error { theme::ERROR } else { theme::ORANGE };
                let a = at(r.start);
                if a.max.y < clip.min.y || a.min.y > clip.max.y {
                    continue;
                }
                let b = at(r.end);
                // On one line, or the first line of a longer range.
                let end_x = if (a.center().y - b.center().y).abs() < 1.0 { b.max.x } else { rect.max.x - 10.0 };
                let q = Rect::from_min_max(a.min, pos2(end_x.max(a.min.x + 6.0), a.max.y)).expand2(vec2(2.0, 0.0));
                shapes.push(Shape::rect_filled(q, 3.0, theme::mix(theme::BG, color, 0.16)));
                let y = q.max.y;
                if *error {
                    // A wave, as spell checkers draw it.
                    let mut pts = Vec::new();
                    let mut x = q.min.x;
                    let mut up = true;
                    while x <= q.max.x {
                        pts.push(pos2(x, if up { y - 1.5 } else { y + 0.5 }));
                        up = !up;
                        x += 2.5;
                    }
                    shapes.push(Shape::line(pts, Stroke::new(1.3, color)));
                } else {
                    let mut x = q.min.x;
                    while x < q.max.x {
                        shapes.push(Shape::line_segment([pos2(x, y), pos2((x + 2.5).min(q.max.x), y)], Stroke::new(1.5, color)));
                        x += 4.5;
                    }
                }
                // A dot in the margin, before the line number.
                shapes.push(Shape::circle_filled(pos2(rect.min.x + 26.0, a.center().y), 3.0, color));
                if hover.is_some_and(|p| q.contains(p)) || (r.start <= self.cursor && self.cursor <= r.end) {
                    tip = Some((q, why.clone(), color));
                }
            }
            if let Some((q, why, color)) = tip {
                note.push((why, color));
                note_at = Some(q);
            }
            painter.set(warn_slot, Shape::Vec(shapes));
        }
        if let Some(p) = &self.pair.2 {
            let mut shapes = Vec::new();
            let fill = theme::mix(theme::BG, theme::ACCENT, 0.22);
            let edge = Stroke::new(1.0, theme::mix(theme::BG, theme::ACCENT, 0.7));
            let mark = |shapes: &mut Vec<Shape>, r: &std::ops::Range<usize>, at: &mut dyn FnMut(usize) -> Rect| {
                let (a, b) = (at(r.start), at(r.end));
                if (a.center().y - b.center().y).abs() < 1.0 {
                    let q = Rect::from_min_max(pos2(a.min.x, a.min.y), pos2(b.max.x.max(a.min.x + 4.0), b.max.y)).expand2(vec2(2.0, 0.0));
                    shapes.push(Shape::rect_filled(q, 3.0, fill));
                    shapes.push(Shape::rect_stroke(q, 3.0, edge, egui::StrokeKind::Outside));
                } else {
                    shapes.push(Shape::rect_filled(Rect::from_min_max(a.min, pos2(rect.max.x - 10.0, a.max.y)), 3.0, fill));
                    shapes.push(Shape::rect_filled(Rect::from_min_max(pos2(gx, b.min.y), b.max), 3.0, fill));
                }
            };
            let mut points: Vec<&std::ops::Range<usize>> = p.column.iter().chain(p.values.iter()).collect();
            points.sort_by_key(|r| r.start);
            for r in points {
                mark(&mut shapes, r, &mut at);
            }
            // Without a column list, the name from the catalog over the value.
            if p.column.is_none()
                && let Some(v) = p.values.first()
                && let Some(t) = p.table.as_deref().and_then(|t| catalog.table(p.schema.as_deref().or(catalog.current.as_deref()), t))
            {
                let (a, b) = (at(v.start), at(v.end));
                let (label, color) = match t.columns.get(p.index) {
                    Some(c) => (format!("{} · {}", c.name, c.column_type), theme::TEXT),
                    None => (format!("colonne {} en trop ({} dans {})", p.index + 1, t.columns.len(), t.name), theme::ERROR),
                };
                note.insert(0, (label, color));
                note_at.get_or_insert(Rect::from_min_max(a.min, pos2(b.max.x.max(a.min.x), b.max.y)));
            }
            painter.set(pair_slot, Shape::Vec(shapes));
        }
        if let Some(q) = note_at
            && !note.is_empty()
        {
            let small = FontId::new(font_size * 0.8, FontFamily::Proportional);
            let gs: Vec<_> = note.into_iter().map(|(t, c)| ui.fonts_mut(|f| f.layout_no_wrap(t, small.clone(), c))).collect();
            let w = gs.iter().map(|g| g.size().x).fold(0.0, f32::max);
            let h: f32 = gs.iter().map(|g| g.size().y).sum::<f32>() + 2.0 * (gs.len() as f32 - 1.0);
            let b = Rect::from_min_size(pos2(q.min.x, q.max.y + 5.0), vec2(w + 12.0, h + 6.0));
            let mut shapes = vec![
                Shape::rect_filled(b, 5.0, theme::RAISED),
                Shape::rect_stroke(b, 5.0, Stroke::new(1.0, theme::BORDER), egui::StrokeKind::Inside),
            ];
            let mut y = b.min.y + 3.0;
            for g in gs {
                let gh = g.size().y;
                shapes.push(Shape::galley(pos2(b.min.x + 6.0, y), g, theme::TEXT));
                y += gh + 2.0;
            }
            ui.painter().clone().with_layer_id(egui::LayerId::new(egui::Order::Foreground, self.id.with("note"))).add(Shape::Vec(shapes));
        }
        let sep = Stroke::new(1.0, theme::mix(theme::BORDER, theme::BG, 0.2));
        let time = ui.input(|i| i.time);
        let mut animating = false;
        for (k, r) in stmts.iter().enumerate().skip(first) {
            let top = at(r.start);
            let bottom = at(r.end);
            let next_top = stmts.get(k + 1).map(|n| at(n.start));
            if bottom.max.y < clip.min.y - 40.0 && next_top.is_none_or(|n| n.min.y < clip.min.y) {
                continue;
            }
            if top.min.y > clip.max.y {
                break;
            }
            // Between this statement and the next, when they are on different lines (right on the
            // boundary of two adjacent lines).
            if let Some(n) = next_top
                && n.min.y >= bottom.max.y - 0.5
            {
                let y = ((bottom.max.y + n.min.y) / 2.0).round() + 0.5;
                painter.line_segment([pos2(gx - 8.0, y), pos2(rect.max.x - 10.0, y)], sep);
            }
            // The statement Ctrl+Enter would run: a thin bar in the gutter.
            if current.as_ref() == Some(r) {
                let x = gx - 4.0;
                painter.set(stmt_slot, Shape::line_segment([pos2(x, top.min.y + 1.0), pos2(x, bottom.max.y - 1.0)], Stroke::new(2.0, theme::mix(theme::ACCENT, theme::BG, 0.35))));
            }
            let zone = Rect::from_min_max(pos2(rect.min.x, top.min.y), pos2(rect.min.x + 22.0, top.max.y));
            let resp = ui.interact(zone, self.id.with(("run", k)), Sense::click());
            let side = (top.height() * 0.62).clamp(10.0, 15.0);
            let icon = Rect::from_center_size(pos2(rect.min.x + 12.0, top.center().y), vec2(side, side));
            let text = self.text[r.clone()].trim();
            let status = marks.iter().rev().find(|m| m.text == text).map(|m| m.status);
            let color = match status {
                Some(MarkStatus::Running) => {
                    animating = true;
                    let t = (0.5 + 0.5 * (time * 6.0).sin()) as f32;
                    Some(theme::mix(theme::YELLOW, theme::ORANGE, t))
                }
                Some(MarkStatus::Queued) => Some(theme::TEXT_DIM),
                Some(MarkStatus::Ok) => Some(theme::GREEN),
                Some(MarkStatus::Error) => Some(theme::ERROR),
                Some(MarkStatus::Stopped) => Some(theme::FAINT),
                None if resp.hovered() => Some(theme::ACCENT),
                None if current.as_ref() == Some(r) => Some(theme::mix(theme::ACCENT, theme::BG, 0.55)),
                None => None,
            };
            if let Some(color) = color {
                if resp.hovered() {
                    painter.rect_filled(icon.expand(3.0), 4.0, theme::HOVER);
                }
                icons::paint(painter, Icon::Play, icon, color);
            }
            let tip = match status {
                Some(MarkStatus::Running) => "En cours…",
                Some(MarkStatus::Queued) => "En attente",
                Some(MarkStatus::Ok) => "Exécutée · clic : relancer",
                Some(MarkStatus::Error) => "En erreur · clic : relancer",
                Some(MarkStatus::Stopped) => "Non exécutée · clic : lancer",
                None => "Exécuter cette requête",
            };
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip);
            if resp.clicked() {
                self.cursor = r.start;
                self.selection = None;
                self.run_request = true;
            }
        }
        self.stmts.1 = stmts;
        if animating {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }

        // Completion follows typing.
        if output.response.response.changed() {
            self.changed = true;
            self.edited_at = ui.input(|i| i.time);
            let before = self.text[..self.cursor].chars().next_back();
            // `(` and a space can open a whole-record proposal (INSERT … (, UPDATE … SET ).
            let typing = before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '`' || c == '(' || c == ' ');
            if typing {
                self.refresh(catalog, false);
            } else {
                self.popup = None;
            }
        } else if let Some(p) = &self.popup {
            // The cursor left the word.
            let r = &p.completion.replace;
            if self.cursor < r.start || self.cursor > r.start + p.completion.prefix.len().max(r.len()) || (!response.has_focus() && !ui.ctx().is_pointer_over_egui()) {
                self.popup = None;
            }
        }
        if response.has_focus() || self.popup.is_some() {
            let anchor = cursor_pos.translate(origin.to_vec2()).left_bottom() + vec2(-4.0, 4.0);
            self.show_popup(ui, anchor, font_size);
        }
    }

    fn show_popup(&mut self, ui: &Ui, anchor: Pos2, font_size: f32) {
        let ctx = ui.ctx().clone();
        let Some(p) = self.popup.as_mut() else { return };
        let row_h = (font_size * 1.65).round();
        let visible = p.completion.items.len().min(12);
        let width = 460.0;
        // Above the cursor when there is no room below.
        let screen = ctx.content_rect();
        let height = visible as f32 * row_h + 10.0;
        let pos = if anchor.y + height > screen.max.y { pos2(anchor.x, anchor.y - height - row_h - 8.0) } else { anchor };
        let pos = pos2(pos.x.min(screen.max.x - width - 8.0), pos.y);
        let mut clicked = None;
        egui::Area::new(self.id.with("completion")).order(egui::Order::Foreground).fixed_pos(pos).show(&ctx, |ui| {
            egui::Frame::popup(ui.style()).fill(theme::RAISED).inner_margin(egui::Margin::same(4)).corner_radius(8).show(ui, |ui| {
                ui.set_width(width);
                egui::ScrollArea::vertical().max_height(visible as f32 * row_h + 2.0).auto_shrink([false, true]).show_rows(ui, row_h, p.completion.items.len(), |ui, range| {
                    for i in range {
                        let item = &p.completion.items[i];
                        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                        let painter = ui.painter();
                        let selected = i == p.selected;
                        if selected {
                            painter.rect_filled(rect, 5.0, theme::SELECTION);
                            if p.reveal {
                                ui.scroll_to_rect(rect, None);
                            }
                        } else if resp.hovered() {
                            painter.rect_filled(rect, 5.0, theme::HOVER);
                        }
                        let (badge, color) = kind_badge(item.kind);
                        let b = Rect::from_center_size(pos2(rect.min.x + 14.0, rect.center().y), Vec2::splat(row_h - 8.0));
                        painter.rect_filled(b, 4.0, theme::mix(theme::RAISED, color, 0.18));
                        painter.text(b.center(), Align2::CENTER_CENTER, badge, FontId::new(font_size * 0.8, FontFamily::Monospace), color);
                        // The label, matched letters in the accent colour.
                        let mut job = LayoutJob::default();
                        let mono = FontId::new(font_size, FontFamily::Monospace);
                        for (bi, ch) in item.label.char_indices() {
                            let hit = item.matched.contains(&bi);
                            let fmt = TextFormat { font_id: mono.clone(), color: if hit { theme::ACCENT } else { theme::TEXT }, underline: if hit { Stroke::new(1.0, theme::mix(theme::ACCENT, theme::RAISED, 0.4)) } else { Stroke::NONE }, ..Default::default() };
                            job.append(&ch.to_string(), 0.0, fmt);
                        }
                        let galley = painter.layout_job(job);
                        painter.galley(pos2(rect.min.x + 30.0, rect.center().y - galley.size().y / 2.0), galley, theme::TEXT);
                        painter.text(rect.right_center() - vec2(8.0, 0.0), Align2::RIGHT_CENTER, &item.detail, FontId::new(font_size * 0.82, FontFamily::Proportional), theme::TEXT_DIM);
                        if resp.clicked() {
                            clicked = Some(i);
                        }
                    }
                });
                p.reveal = false;
                let hint = RichText::new("↵ / Tab insérer · Échap fermer · Ctrl+Espace ouvrir").size(font_size * 0.75).color(theme::FAINT);
                ui.add_space(2.0);
                ui.label(hint);
            });
        });
        if let Some(i) = clicked {
            if let Some(p) = self.popup.as_mut() {
                p.selected = i;
            }
            self.accept(&ctx);
            self.request_focus = true;
        }
    }
}
