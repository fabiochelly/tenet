//! The context menus: 30 px lines, a coloured icon, the label, the shortcut on the right. The
//! colour tells the kind of action, the same in every menu of Tenet (`Tone` in
//! `tenet-app/src/widgets.rs`). The order too: what is done most on top, what destroys alone at
//! the bottom.

use egui::{Align2, Color32, FontId, Rect, Sense, Stroke, Ui, pos2, vec2};

use crate::icons::{self, Icon};
use crate::theme;

/// The kind of an action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Opens, shows, filters.
    See,
    /// Adds, runs.
    Add,
    Edit,
    /// Structure, comparison, AI.
    Structure,
    /// In or out of the server.
    Transfer,
    /// Copies, hides: changes nothing.
    Plain,
    /// Loses data.
    Danger,
}

impl Tone {
    fn color(self) -> Color32 {
        match self {
            Tone::See => theme::ACCENT_TEXT,
            Tone::Add => theme::GREEN,
            Tone::Edit => theme::YELLOW,
            Tone::Structure => theme::PURPLE,
            Tone::Transfer => theme::TEAL,
            Tone::Plain => theme::TEXT_DIM,
            Tone::Danger => theme::ERROR,
        }
    }
}

/// The content's width, and lines that touch.
pub fn width(ui: &mut Ui, w: f32) {
    ui.set_min_width(w);
    ui.set_max_width(w);
    ui.spacing_mut().item_spacing.y = 0.0;
}

fn line(ui: &mut Ui, icon: Icon, tone: Tone, label: &str, keys: &str, submenu: bool) -> egui::Response {
    let w = ui.available_width().max(ui.min_size().x);
    let (r, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let hot = resp.hovered() || resp.has_focus();
    let painter = ui.painter();
    if hot {
        painter.rect_filled(r, 5.0, if tone == Tone::Danger { theme::mix(theme::RAISED, theme::ERROR, 0.18) } else { theme::HOVER });
    }
    let y = r.center().y;
    icons::paint(painter, icon, icons::square(pos2(r.min.x + 18.0, y), 16.0), tone.color());
    let mut right = r.max.x - 10.0;
    if submenu {
        icons::paint(painter, Icon::ChevronRight, icons::square(pos2(right - 6.0, y), 14.0), theme::FAINT);
        right -= 20.0;
    } else if !keys.is_empty() {
        right = painter.text(pos2(right, y), Align2::RIGHT_CENTER, keys, FontId::proportional(11.5), theme::FAINT).min.x - 10.0;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), FontId::proportional(13.0), theme::TEXT);
    job.wrap = egui::text::TextWrapping { max_width: right - r.min.x - 36.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let g = painter.layout_job(job);
    painter.galley(pos2(r.min.x + 36.0, y - g.size().y / 2.0), g, theme::TEXT);
    resp
}

/// An action; true when chosen (the menu closes).
pub fn item(ui: &mut Ui, icon: Icon, tone: Tone, label: &str, keys: &str) -> bool {
    let clicked = line(ui, icon, tone, label, keys, false).clicked();
    if clicked {
        ui.close();
    }
    clicked
}

/// A submenu of width `w`.
pub fn sub(ui: &mut Ui, icon: Icon, tone: Tone, label: &str, w: f32, content: impl FnOnce(&mut Ui)) {
    let resp = line(ui, icon, tone, label, "", true);
    egui::containers::menu::SubMenu::new().show(ui, &resp, |ui| {
        width(ui, w);
        content(ui);
    });
}

pub fn sep(ui: &mut Ui) {
    let w = ui.available_width().max(ui.min_size().x);
    let (r, _) = ui.allocate_exact_size(vec2(w, 11.0), Sense::hover());
    ui.painter().hline(r.min.x + 4.0..=r.max.x - 4.0, ui.painter().round_to_pixel_center(r.center().y), Stroke::new(1.0, theme::BORDER));
}

/// A line that explains, not clickable.
pub fn note(ui: &mut Ui, text: &str) {
    let g = ui.painter().layout(text.to_string(), FontId::proportional(12.0), theme::FAINT, ui.available_width() - 20.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.size().y + 10.0), Sense::hover());
    ui.painter().galley(Rect::from_min_size(r.min + vec2(10.0, 5.0), g.size()).min, g, theme::FAINT);
}
