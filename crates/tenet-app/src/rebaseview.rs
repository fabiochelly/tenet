//! La fenêtre du rebase interactif : les commits du plus ancien au plus récent, réordonnables
//! par glisser ou Alt-↑↓, chacun avec son action (pick, reword, edit, squash, fixup, drop) ; le
//! message se modifie en bas pour reword et squash. « Lancer » passe le plan à `gitops`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use egui::{Align, Align2, Color32, FontId, Key, Layout, Modifiers, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::gitops::{Action, Base, Item};
use crate::i18n::{t, tr};
use crate::{theme, widgets};

type Loading = Arc<Mutex<Option<Result<Vec<Item>, String>>>>;

/// Le cadre des fenêtres git (comme les autres fenêtres par-dessus l'éditeur).
pub fn frame() -> egui::Frame {
    egui::Frame::new().fill(theme::SOLID).stroke(Stroke::new(1.0, theme::BORDER_STRONG)).corner_radius(theme::RADIUS + 3).inner_margin(16).shadow(egui::Shadow { offset: [0, 16], blur: 40, spread: 0, color: Color32::from_black_alpha(190) })
}

/// La couleur d'une action.
pub fn action_color(a: Action) -> Color32 {
    match a {
        Action::Pick => theme::MUTED,
        Action::Reword => theme::ACCENT_TEXT,
        Action::Edit => theme::WARNING,
        Action::Squash | Action::Fixup => theme::GOLD,
        Action::Drop => theme::DANGER,
    }
}

pub struct RebaseDialog {
    pub top: PathBuf,
    pub base: Base,
    loading: Option<Loading>,
    pub items: Vec<Item>,
    pub error: Option<String>,
    pub selected: usize,
    /// Le commit qu'on glisse.
    drag: Option<usize>,
}

pub enum Outcome {
    None,
    Cancel,
    Start,
}

impl RebaseDialog {
    pub fn new(ctx: &egui::Context, top: &Path, base: Base) -> Self {
        let slot: Loading = Default::default();
        let (s, c, t2, b) = (slot.clone(), ctx.clone(), top.to_path_buf(), base.clone());
        std::thread::spawn(move || {
            let r = crate::gitops::items(&t2, &b);
            *s.lock().unwrap() = Some(r);
            c.request_repaint();
        });
        Self { top: top.to_path_buf(), base, loading: Some(slot), items: Vec::new(), error: None, selected: 0, drag: None }
    }

    /// Ce commit prend cette action ; reword et squash reçoivent un message de départ.
    pub fn set_action(&mut self, i: usize, a: Action) {
        let Some(it) = self.items.get(i) else { return };
        if it.action == a {
            return;
        }
        let was_meld = it.action == Action::Squash;
        self.items[i].action = a;
        match a {
            Action::Reword if was_meld || self.items[i].message.trim().is_empty() => self.items[i].message = self.items[i].original.clone(),
            Action::Squash => self.items[i].message = crate::gitops::squash_message(&self.items, i),
            _ => {}
        }
        self.error = crate::gitops::check(&self.items);
    }

    /// Déplace un commit (le plan change d'ordre).
    pub fn move_item(&mut self, from: usize, to: usize) {
        if from >= self.items.len() || to >= self.items.len() || from == to {
            return;
        }
        let it = self.items.remove(from);
        self.items.insert(to, it);
        self.selected = to;
        self.error = crate::gitops::check(&self.items);
    }

    fn title(&self) -> String {
        match &self.base {
            Base::Onto(b) => tr!("Rebase interactif sur {}", b),
            Base::From(h) => tr!("Rebase interactif depuis {}", &h[..h.len().min(8)]),
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Outcome {
        if let Some(slot) = &self.loading {
            let r = slot.lock().unwrap().take();
            if let Some(r) = r {
                self.loading = None;
                match r {
                    Ok(v) if v.is_empty() => self.error = Some(t("aucun commit à rejouer").to_string()),
                    Ok(v) => self.items = v,
                    Err(e) => self.error = Some(e),
                }
            }
        }
        let mut out = Outcome::None;
        let typing = ctx.memory(|m| m.focused().is_some_and(|id| id == egui::Id::unique("tenet-rebase-message")));
        let n = self.items.len();
        if n > 0 {
            let (up, down, alt_up, alt_down, start, letters) = ctx.input_mut(|i| {
                let mut letter = None;
                if !typing {
                    for (k, a) in [(Key::P, Action::Pick), (Key::R, Action::Reword), (Key::E, Action::Edit), (Key::S, Action::Squash), (Key::F, Action::Fixup), (Key::D, Action::Drop)] {
                        if i.consume_key(Modifiers::NONE, k) {
                            letter = Some(a);
                        }
                    }
                    if letter.is_some() {
                        i.events.retain(|e| !matches!(e, egui::Event::Text(_)));
                    }
                }
                // Alt d'abord : consume_key sans modificateur prendrait aussi Alt-↑.
                let (alt_up, alt_down) = (i.consume_key(Modifiers::ALT, Key::ArrowUp), i.consume_key(Modifiers::ALT, Key::ArrowDown));
                (!typing && i.consume_key(Modifiers::NONE, Key::ArrowUp), !typing && i.consume_key(Modifiers::NONE, Key::ArrowDown), alt_up, alt_down, i.consume_key(Modifiers::COMMAND, Key::Enter), letter)
            });
            if up {
                self.selected = self.selected.saturating_sub(1);
            }
            if down {
                self.selected = (self.selected + 1).min(n - 1);
            }
            if alt_up && self.selected > 0 {
                self.move_item(self.selected, self.selected - 1);
            }
            if alt_down && self.selected + 1 < n {
                self.move_item(self.selected, self.selected + 1);
            }
            if let Some(a) = letters {
                self.set_action(self.selected, a);
            }
            if start && self.error.is_none() {
                out = Outcome::Start;
            }
        }
        let screen = ctx.content_rect();
        let width = 780.0f32.min(screen.width() - 40.0);
        egui::Area::new(egui::Id::unique("tenet-rebase")).anchor(Align2::CENTER_TOP, vec2(0.0, screen.height() * 0.08)).order(egui::Order::Foreground).show(ctx, |ui| {
            crate::widgets::capture_input(ui);
            frame().show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    crate::icons::paint(ui.painter(), crate::icons::Icon::GitBranch, r, theme::ACCENT_TEXT);
                    ui.label(RichText::new(self.title()).font(widgets::medium(15.0)).color(theme::TEXT));
                    if n > 0 {
                        ui.label(RichText::new(tr!("{} commit(s), du plus ancien au plus récent", n)).size(12.0).color(theme::FAINT));
                    }
                });
                ui.add_space(4.0);
                if self.loading.is_some() {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(12.0));
                        ui.label(RichText::new(t("Lecture des commits…")).color(theme::MUTED));
                    });
                }
                self.list(ui);
                // Le message du commit choisi, pour reword et squash.
                if let Some(it) = self.items.get_mut(self.selected)
                    && it.action.has_message()
                {
                    ui.add_space(4.0);
                    let label = if it.action == Action::Squash { t("Message du commit réuni (squash) :") } else { t("Nouveau message (reword) :") };
                    ui.label(RichText::new(label).size(12.0).color(theme::MUTED));
                    let te = egui::TextEdit::multiline(&mut it.message).id(egui::Id::unique("tenet-rebase-message")).desired_rows(4).desired_width(width).font(FontId::monospace(12.5)).margin(vec2(8.0, 6.0));
                    ui.add(te);
                }
                ui.add_space(6.0);
                if let Some(e) = &self.error {
                    ui.label(RichText::new(e).size(12.0).color(theme::DANGER));
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t("Glisser ou Alt-↑↓ : déplacer  ·  P R E S F D : action  ·  Ctrl-Entrée : lancer")).size(11.5).color(theme::FAINT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let ready = self.error.is_none() && n > 0;
                        let go = ui.add_enabled_ui(ready, |ui| widgets::action_button(ui, t("Lancer le rebase"), false)).inner;
                        if go.clicked() {
                            out = Outcome::Start;
                        }
                        if widgets::action_button(ui, t("Annuler"), false).clicked() {
                            out = Outcome::Cancel;
                        }
                    });
                });
            });
        });
        out
    }

    fn list(&mut self, ui: &mut egui::Ui) {
        let row_h = 30.0;
        let mut rows: Vec<Rect> = Vec::with_capacity(self.items.len());
        let mut set: Option<(usize, Action)> = None;
        let mut click = None;
        let mut drag_start = None;
        let mut drop_at: Option<usize> = None;
        let pointer = ui.ctx().pointer_interact_pos();
        egui::ScrollArea::vertical().id_salt("rebase-list").max_height(380.0).auto_shrink([false, true]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (i, it) in self.items.iter().enumerate() {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click_and_drag());
                rows.push(r);
                let pt = ui.painter().clone();
                let sel = i == self.selected;
                let fill = if self.drag == Some(i) {
                    theme::RAISE_2
                } else if sel {
                    theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.2)
                } else if resp.hovered() {
                    theme::RAISE
                } else {
                    theme::EDITOR_BG
                };
                pt.rect(r, 6.0, fill, Stroke::new(1.0, if sel { theme::ACCENT.gamma_multiply(0.5) } else { theme::BORDER }), StrokeKind::Inside);
                // Poignée : six points.
                for (dx, dy) in [(0.0, -4.0), (0.0, 0.0), (0.0, 4.0), (4.0, -4.0), (4.0, 0.0), (4.0, 4.0)] {
                    pt.circle_filled(pos2(r.min.x + 10.0 + dx, r.center().y + dy), 1.2, theme::FAINT);
                }
                // L'action : une liste déroulante.
                let ar = Rect::from_min_size(pos2(r.min.x + 24.0, r.min.y + 3.0), vec2(96.0, row_h - 6.0));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(ar).layout(Layout::left_to_right(Align::Center)));
                let color = action_color(it.action);
                egui::ComboBox::from_id_salt(("rebase-action", i)).width(88.0).selected_text(RichText::new(it.action.word()).monospace().color(color)).show_ui(&mut child, |ui| {
                    for a in Action::ALL {
                        let shortcut = a.word()[..1].to_uppercase();
                        if ui.selectable_label(it.action == a, RichText::new(format!("{}   {}", a.word(), shortcut)).monospace().color(action_color(a))).on_hover_text(a.help()).clicked() {
                            set = Some((i, a));
                        }
                    }
                });
                let x = ar.max.x + 10.0;
                pt.text(pos2(x, r.center().y), Align2::LEFT_CENTER, &it.hash[..it.hash.len().min(8)], FontId::monospace(12.0), theme::FAINT);
                let mut job = egui::text::LayoutJob::simple_singleline(it.subject.clone(), FontId::proportional(13.0), if it.action == Action::Drop { theme::FAINT } else { theme::TEXT });
                job.wrap = egui::text::TextWrapping { max_width: (r.max.x - x - 90.0).max(40.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                if it.action == Action::Drop {
                    job.sections[0].format.strikethrough = Stroke::new(1.0, theme::FAINT);
                }
                let g = pt.layout_job(job);
                pt.galley(pos2(x + 74.0, r.center().y - g.size().y / 2.0), g, theme::TEXT);
                if it.action.melds() {
                    pt.text(pos2(r.max.x - 10.0, r.center().y), Align2::RIGHT_CENTER, "↑", widgets::semibold(13.0), theme::GOLD);
                }
                if resp.clicked() {
                    click = Some(i);
                }
                if resp.drag_started() {
                    drag_start = Some(i);
                }
                if resp.drag_stopped() {
                    drop_at = Some(i);
                }
            }
        });
        if let Some(i) = click {
            self.selected = i;
        }
        if let Some(i) = drag_start {
            self.drag = Some(i);
            self.selected = i;
        }
        // Pendant le glisser : un trait à la place visée.
        let target = |y: f32| rows.iter().position(|r| y < r.center().y).unwrap_or(rows.len()).min(rows.len());
        if let (Some(from), Some(p)) = (self.drag, pointer) {
            let k = target(p.y);
            let y = if k < rows.len() { rows[k].min.y - 1.0 } else { rows.last().map_or(0.0, |r| r.max.y + 1.0) };
            if let Some(r) = rows.first() {
                ui.painter().hline(r.min.x..=r.max.x, y, Stroke::new(2.0, theme::ACCENT));
            }
            if drop_at.is_some() {
                let to = if k > from { k - 1 } else { k };
                self.drag = None;
                self.move_item(from, to.min(self.items.len().saturating_sub(1)));
            }
        } else if drop_at.is_some() {
            self.drag = None;
        }
        if let Some((i, a)) = set {
            self.selected = i;
            self.set_action(i, a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog(subjects: &[&str]) -> RebaseDialog {
        let items = subjects.iter().map(|s| Item { hash: format!("{s}0000000"), subject: s.to_string(), original: s.to_string(), action: Action::Pick, message: s.to_string() }).collect();
        RebaseDialog { top: PathBuf::new(), base: Base::Onto("main".into()), loading: None, items, error: None, selected: 0, drag: None }
    }

    #[test]
    fn actions_fill_messages_and_moves_reorder() {
        let mut d = dialog(&["A", "B", "C"]);
        d.set_action(0, Action::Squash);
        assert!(d.error.is_some(), "le premier ne peut pas être fondu");
        d.set_action(0, Action::Pick);
        assert!(d.error.is_none());
        d.set_action(2, Action::Squash);
        assert_eq!(d.items[2].message, "B\n\nC");
        d.move_item(2, 0);
        assert_eq!(d.items.iter().map(|i| i.subject.as_str()).collect::<Vec<_>>(), ["C", "A", "B"]);
        assert_eq!(d.selected, 0);
        assert!(d.error.is_some(), "squash en tête");
    }
}
