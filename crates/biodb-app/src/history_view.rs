//! The query history of a connection: searched in fuzzy (letters found underlined), newest
//! first, with when, where, how long and how many rows; errors in red. Enter or a double click
//! puts the statement in the editor, Ctrl+Enter runs it.

use egui::{Align2, FontId, Key, Modifiers, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::{App, Side};
use crate::icons::{self, Icon};
use crate::session::HistoryState;
use crate::theme;
use crate::widgets::{self, human_duration};

#[derive(Default)]
pub struct HistoryUi {
    pub query: String,
    pub selected: usize,
    pub focus: bool,
    /// Matches for (query, entries, connection).
    cache: Option<(String, usize, String, Vec<(usize, Vec<usize>)>)>,
}

/// The id of the search field: Enter and Ctrl+Enter act on the list while it has the focus.
pub fn search_id() -> egui::Id {
    egui::Id::unique("history-search")
}

enum Act {
    Insert(String),
    Forget(usize),
}

impl App {
    pub(super) fn history_view(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let Some(s) = self.sessions.get_mut(self.active) else { return };
        let h = &mut self.history_ui;
        let mut act = None;
        // The search.
        egui::Frame::new().inner_margin(egui::Margin { left: 14, right: 14, top: 10, bottom: 6 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(18.0, 28.0), Sense::hover());
                icons::paint(ui.painter(), Icon::History, icons::square(r.center(), 16.0), theme::PURPLE);
                let edit = ui.add(egui::TextEdit::singleline(&mut h.query).id(search_id()).hint_text("Rechercher dans l'historique (fuzzy)…").desired_width(420.0));
                if std::mem::take(&mut h.focus) {
                    edit.request_focus();
                }
                if edit.changed() {
                    h.selected = 0;
                }
                let note = match &s.history_state {
                    HistoryState::Loading => "chargement…".to_string(),
                    HistoryState::Failed(e) => format!("illisible : {e}"),
                    HistoryState::Ready => format!("{} requête{}", s.history.len(), if s.history.len() > 1 { "s" } else { "" }),
                };
                ui.label(RichText::new(note).size(12.0).color(theme::TEXT_DIM));
                ui.label(RichText::new("Entrée : dans l'éditeur · Ctrl+Entrée : exécuter · Suppr : oublier").size(11.5).color(theme::FAINT));
            });
        });
        let key = (h.query.trim().to_string(), s.history.len(), s.conn.id.clone());
        if h.cache.as_ref().is_none_or(|c| (c.0.as_str(), c.1, c.2.as_str()) != (key.0.as_str(), key.1, key.2.as_str())) {
            let hits = biodb_core::history::search(&s.history, &key.0);
            h.cache = Some((key.0, key.1, key.2, hits));
        }
        let hits = &h.cache.as_ref().unwrap().3;
        if !hits.is_empty() {
            h.selected = h.selected.min(hits.len() - 1);
        }
        let focused = ctx.memory(|m| m.has_focus(search_id()));
        let mut moved = false;
        if focused && !hits.is_empty() {
            let (down, up, enter, del) = ctx.input_mut(|i| {
                (i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::Enter), i.consume_key(Modifiers::SHIFT, Key::Delete) || (h.query.is_empty() && i.consume_key(Modifiers::NONE, Key::Delete)))
            });
            if down {
                h.selected = (h.selected + 1).min(hits.len() - 1);
                moved = true;
            }
            if up {
                h.selected = h.selected.saturating_sub(1);
                moved = true;
            }
            if enter {
                act = Some(Act::Insert(s.history[hits[h.selected].0].sql.clone()));
            }
            if del {
                act = Some(Act::Forget(hits[h.selected].0));
            }
        }
        let now = biodb_core::history::now_ms();
        let row_h = 52.0;
        let mono = FontId::monospace(12.5);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, row_h, hits.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for k in range {
                let (i, marks) = &hits[k];
                let e = &s.history[*i];
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                let p = ui.painter();
                let sel = k == h.selected;
                let inner = rect.shrink2(vec2(12.0, 2.0));
                if sel {
                    p.rect_filled(inner, 8.0, theme::SELECTION);
                } else if resp.hovered() {
                    p.rect_filled(inner, 8.0, theme::HOVER);
                }
                if sel && moved {
                    ui.scroll_to_rect(rect, None);
                }
                let ok = e.ok();
                icons::paint(p, if ok { Icon::Check } else { Icon::Warning }, icons::square(pos2(inner.min.x + 16.0, inner.min.y + 16.0), 14.0), if ok { theme::GREEN } else { theme::ERROR });
                // The SQL on one line, the letters found in the accent.
                let one: String = e.sql.chars().take(400).map(|c| if c == '\n' || c == '\t' || c == '\r' { ' ' } else { c }).collect();
                let mut job = egui::text::LayoutJob::default();
                for (bi, ch) in one.char_indices() {
                    let hit = marks.contains(&bi);
                    let mut f = egui::text::TextFormat::simple(mono.clone(), if hit { theme::ACCENT } else { theme::TEXT });
                    if hit {
                        f.underline = Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.6));
                    }
                    job.append(ch.encode_utf8(&mut [0; 4]), 0.0, f);
                }
                job.wrap = egui::text::TextWrapping { max_width: inner.width() - 80.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                let g = p.layout_job(job);
                p.galley(pos2(inner.min.x + 32.0, inner.min.y + 16.0 - g.size().y / 2.0), g, theme::TEXT);
                // When, where, how long, how many.
                let mut meta = vec![crate::hist::relative(e.started_at, now)];
                if let Some(db) = &e.db {
                    meta.push(db.clone());
                }
                meta.push(human_duration(std::time::Duration::from_millis(e.elapsed_ms)));
                if let Some(n) = e.rows {
                    meta.push(format!("{} ligne{}", biodb_core::sql::complete::group_digits(n), if n > 1 { "s" } else { "" }));
                }
                if let Some(n) = e.affected {
                    meta.push(format!("{n} affectée{}", if n > 1 { "s" } else { "" }));
                }
                let meta = meta.join(" · ");
                let mg = p.layout_no_wrap(meta, FontId::proportional(12.0), theme::TEXT_DIM);
                let mw = mg.size().x;
                p.galley(pos2(inner.min.x + 32.0, inner.min.y + 36.0 - mg.size().y / 2.0), mg, theme::TEXT_DIM);
                if let Some(err) = &e.error {
                    let clip = egui::Rect::from_min_max(pos2(inner.min.x + 44.0 + mw, inner.min.y), pos2(inner.max.x - 40.0, inner.max.y));
                    widgets::text_clipped(p, clip, pos2(clip.min.x, inner.min.y + 36.0), Align2::LEFT_CENTER, err.lines().next().unwrap_or(""), FontId::proportional(12.0), theme::ERROR);
                }
                // A trash can on the row under the pointer or selected.
                if resp.hovered() || sel {
                    let tr = icons::square(pos2(inner.max.x - 18.0, inner.center().y), 15.0);
                    let over = resp.hover_pos().is_some_and(|q| tr.expand(5.0).contains(q));
                    if over {
                        p.rect_filled(tr.expand(5.0), 6.0, theme::BORDER);
                    }
                    icons::paint(p, Icon::Trash, tr, if over { theme::ERROR } else { theme::TEXT_DIM });
                    if over && resp.clicked() {
                        act = Some(Act::Forget(*i));
                        continue;
                    }
                }
                let resp = if let Some(err) = &e.error { resp.on_hover_text(RichText::new(err).color(theme::ERROR)) } else { resp.on_hover_text(e.sql.chars().take(2000).collect::<String>()) };
                if resp.clicked() {
                    h.selected = k;
                    h.focus = true;
                }
                if resp.double_clicked() {
                    act = Some(Act::Insert(e.sql.clone()));
                }
            }
        });
        if hits.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| {
                let text = if s.history.is_empty() { "Aucune requête exécutée sur cette connexion pour l'instant." } else { "Aucune requête ne correspond." };
                ui.label(RichText::new(text).color(theme::FAINT));
            });
        }
        match act {
            Some(Act::Insert(sql)) => self.history_insert(&ctx, sql, false),
            Some(Act::Forget(i)) => {
                if let Some(s) = self.sessions.get_mut(self.active) {
                    s.forget(i);
                }
            }
            None => {}
        }
    }

    /// Ctrl+Enter in the search: the selected statement, run.
    pub(super) fn history_run_selected(&mut self, ctx: &egui::Context) {
        let Some(s) = self.sessions.get(self.active) else { return };
        let Some(hits) = self.history_ui.cache.as_ref().map(|c| &c.3) else { return };
        let Some((i, _)) = hits.get(self.history_ui.selected) else { return };
        let sql = s.history[*i].sql.clone();
        self.history_insert(ctx, sql, true);
    }

    /// Puts a statement at the end of the editor, and runs it if asked.
    fn history_insert(&mut self, ctx: &egui::Context, sql: String, run: bool) {
        let Some(s) = self.sessions.get_mut(self.active) else { return };
        let mut text = s.editor.text.trim_end().to_string();
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        let stmt = sql.trim().trim_end_matches(';').to_string();
        text.push_str(&stmt);
        text.push(';');
        s.editor.replace_all(ctx, text);
        self.side = Side::None;
        if run {
            self.run_list(vec![stmt]);
        }
    }
}
