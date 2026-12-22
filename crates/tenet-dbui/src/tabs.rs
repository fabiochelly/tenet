//! The tabs of the open connections and storages, drawn by Tenet in the style of the editor's
//! (setting `tab_style`). Without a host, a plain rounded background.

use std::sync::Arc;

use egui::{Color32, FontId, Painter, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::host::{Host, TabLook, TabPaint, host};
use crate::icons::{self, Icon};
use crate::theme;
use crate::widgets::medium;

/// The height of the bar holding them: the editor's.
pub const BAR_H: f32 = 40.0;

pub struct Tab<'a> {
    pub name: &'a str,
    /// The kind: MySQL, MariaDB or S3.
    pub icon: (Icon, Color32),
    /// The state of the connection, a dot on the icon's corner.
    pub state: Color32,
    pub active: bool,
    /// Production: the name in red.
    pub production: bool,
}

/// The tabs being drawn, from left to right.
pub struct Strip {
    host: Option<Arc<dyn Host>>,
    look: TabLook,
    bar: Rect,
    ground: egui::layers::ShapeIdx,
    span: Option<Rect>,
    active: Option<Rect>,
    prev_active: bool,
}

impl Strip {
    pub fn new(ui: &mut Ui, bar: Rect) -> Self {
        let host = host();
        let look = host.as_ref().map_or(TabLook { height: 28.0, gap: 3.0, quiet: false }, |h| h.tab_look());
        Self { host, look, bar, ground: ui.painter().add(Shape::Noop), span: None, active: None, prev_active: true }
    }

    /// Draws a tab; the second value tells that it is to be closed.
    pub fn tab(&mut self, ui: &mut Ui, tab: Tab) -> (Response, bool) {
        ui.spacing_mut().item_spacing.x = self.look.gap;
        let layout = |font: FontId| ui.painter().layout_no_wrap(tab.name.to_string(), font, theme::TEXT);
        // As wide as the name in medium: opening a tab does not move the next ones.
        let wide = layout(medium(12.5));
        let name = if tab.active { wide.clone() } else { layout(FontId::proportional(12.5)) };
        let (r, resp) = ui.allocate_exact_size(vec2(32.0 + wide.size().x + 32.0, self.look.height), Sense::click());
        let r = self.host.as_ref().map_or(r, |h| h.place_tab(r, self.bar));
        let cy = r.center().y.round();
        let hover = ui.ctx().animate_bool_with_time(resp.id.with("hover"), resp.hovered() && !tab.active, 0.09);
        let pt = ui.painter().clone();
        let x = r.min.x + 32.0;
        match &self.host {
            Some(h) => h.paint_tab(&pt, &TabPaint { rect: r, bar: self.bar, active: tab.active, hover, prev_active: self.prev_active, name_center: x + name.size().x / 2.0 }),
            None => plain(&pt, r, tab.active, hover),
        }
        let at = pos2(r.min.x + 17.0, cy);
        icons::paint(&pt, tab.icon.0, icons::square(at, 17.0), tab.icon.1);
        // Ringed in the bar's colour, to stand apart from the icon.
        let dot = at + vec2(8.0, 6.5);
        pt.circle_filled(dot, 4.5, theme::PANEL);
        pt.circle_filled(dot, 3.0, tab.state);
        let rest = if self.look.quiet { theme::FAINT } else { theme::TEXT_DIM };
        let color = match (tab.production, tab.active) {
            (true, true) => theme::mix(theme::ERROR, theme::TEXT, 0.15),
            (true, false) => theme::mix(theme::ERROR, theme::TEXT, 0.12 * hover),
            (false, true) => theme::TEXT,
            (false, false) => theme::mix(rest, theme::TEXT, hover),
        };
        pt.galley_with_override_text_color(pos2(x, cy - name.size().y / 2.0), name, color);
        // The cross: on the active tab, or under the pointer.
        let xr = Rect::from_center_size(pos2(r.max.x - 16.0, cy), vec2(18.0, 18.0));
        let xresp = ui.interact(xr, resp.id.with("x"), Sense::click());
        if xresp.hovered() {
            pt.rect_filled(xr, 6.0, theme::TEXT.gamma_multiply(0.12));
        }
        if tab.active || resp.hovered() || xresp.hovered() {
            icons::paint(&pt, Icon::Cross, icons::square(xr.center(), 12.0), if xresp.hovered() { theme::TEXT } else { theme::TEXT_DIM });
        }
        self.span = Some(self.span.map_or(r, |s| s.union(r)));
        if tab.active {
            self.active = Some(r);
        }
        self.prev_active = tab.active;
        let close = xresp.clicked() || resp.middle_clicked();
        (resp, close)
    }

    pub fn end(self, ui: &Ui) {
        if let (Some(h), Some(span)) = (&self.host, self.span)
            && let Some(s) = h.tabs_ground(span, self.active, self.bar, ui.clip_rect())
        {
            ui.painter().set(self.ground, s);
        }
    }
}

fn plain(pt: &Painter, r: Rect, active: bool, hover: f32) {
    if active {
        pt.rect(r, 7.0, theme::HOVER, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
    } else if hover > 0.0 {
        pt.rect_filled(r, 7.0, theme::RAISED.gamma_multiply(hover));
    }
}
