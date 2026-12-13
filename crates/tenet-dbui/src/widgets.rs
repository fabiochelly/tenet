//! Small pieces shared by the views.

use egui::{Color32, FontFamily, FontId, Response, Sense, Ui, Vec2, pos2, vec2};

use crate::icons::{self, Icon};
use crate::theme;

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(crate::fonts::UI_MEDIUM.into()))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(crate::fonts::UI_SEMIBOLD.into()))
}

/// A square button with an icon, its tooltip naming the action and its shortcut.
pub fn icon_button(ui: &mut Ui, icon: Icon, tip: &str, enabled: bool, tint: Option<Color32>) -> Response {
    let size = Vec2::splat(30.0);
    let (rect, resp) = ui.allocate_exact_size(size, if enabled { Sense::click() } else { Sense::hover() });
    let painter = ui.painter();
    if enabled && resp.hovered() {
        painter.rect_filled(rect, 7.0, theme::HOVER);
    }
    let color = if !enabled {
        theme::mix(theme::FAINT, theme::PANEL, 0.4)
    } else {
        tint.unwrap_or(if resp.hovered() { theme::TEXT } else { theme::TEXT_DIM })
    };
    icons::paint(painter, icon, icons::square(rect.center(), 17.0), color);
    resp.on_hover_text(tip)
}

/// A button with an icon and a label.
pub fn labeled_button(ui: &mut Ui, icon: Icon, label: &str, primary: bool) -> Response {
    let font = medium(13.0);
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, Color32::PLACEHOLDER);
    let size = vec2(galley.size().x + 44.0, 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let painter = ui.painter();
    let (fill, fg) = if primary {
        (if resp.hovered() { theme::mix(theme::ACCENT, Color32::WHITE, 0.12) } else { theme::ACCENT }, theme::BG)
    } else {
        (if resp.hovered() { theme::HOVER } else { theme::RAISED }, theme::TEXT)
    };
    painter.rect(rect, 7.0, fill, egui::Stroke::new(1.0, if primary { fill } else { theme::BORDER }), egui::StrokeKind::Inside);
    icons::paint(painter, icon, icons::square(egui::pos2(rect.min.x + 18.0, rect.center().y), 15.0), fg);
    painter.galley(egui::pos2(rect.min.x + 32.0, rect.center().y - galley.size().y / 2.0), galley, fg);
    resp
}

/// A galley that must not leave `clip`. A clip rectangle of its own makes a mesh and a draw
/// call of its own (a grid has a thousand cells in view): only what would overflow gets one.
pub fn galley_clipped(painter: &egui::Painter, clip: egui::Rect, pos: egui::Pos2, galley: std::sync::Arc<egui::Galley>, color: Color32) {
    if clip.contains_rect(egui::Rect::from_min_size(pos, galley.size())) {
        painter.galley(pos, galley, color);
    } else {
        painter.with_clip_rect(clip).galley(pos, galley, color);
    }
}

/// [`egui::Painter::text`], kept inside `clip` as [`galley_clipped`] does.
pub fn text_clipped(painter: &egui::Painter, clip: egui::Rect, pos: egui::Pos2, anchor: egui::Align2, text: impl ToString, font: FontId, color: Color32) {
    let galley = painter.layout_no_wrap(text.to_string(), font, color);
    let rect = anchor.anchor_size(pos, galley.size());
    galley_clipped(painter, clip, rect.min, galley, color);
}

pub fn dialog_frame() -> egui::Frame {
    egui::Frame::new().fill(theme::RAISED).stroke(egui::Stroke::new(1.0, theme::BORDER)).corner_radius(12).inner_margin(egui::Margin::same(22)).shadow(egui::Shadow {
        offset: [0, 18],
        blur: 50,
        spread: 0,
        color: Color32::from_black_alpha(110),
    })
}

pub fn field_label(ui: &mut Ui, text: &str) {
    ui.label(egui::RichText::new(text).color(theme::TEXT_DIM).size(12.0));
}

/// Bytes as "12,4 Mo".
pub fn human_bytes(n: u64) -> String {
    let units = ["o", "Ko", "Mo", "Go", "To"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} o") } else { format!("{v:.1} {}", units[u]).replace('.', ",") }
}

pub fn human_duration(d: std::time::Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 1.0 {
        format!("{:.0} µs", ms * 1000.0)
    } else if ms < 1000.0 {
        format!("{ms:.0} ms")
    } else if ms < 60_000.0 {
        format!("{:.2} s", ms / 1000.0).replace('.', ",")
    } else {
        let s = d.as_secs();
        format!("{} min {:02} s", s / 60, s % 60)
    }
}

/// A soft elliptic light: bright at the centre, gone at the edge.
pub fn glow(pt: &egui::Painter, c: egui::Pos2, rad: Vec2, col: Color32) {
    let mut m = egui::Mesh::default();
    let rings = [(0.35, 0.72), (0.65, 0.3), (1.0, 0.0)];
    const SEG: u32 = 48;
    m.colored_vertex(c, col);
    for &(f, a) in &rings {
        for k in 0..SEG {
            let th = k as f32 / SEG as f32 * std::f32::consts::TAU;
            m.colored_vertex(c + vec2(th.cos() * rad.x, th.sin() * rad.y) * f, col.gamma_multiply(a));
        }
    }
    for k in 0..SEG {
        let n = (k + 1) % SEG;
        m.add_triangle(0, 1 + k, 1 + n);
        for ring in 0..2u32 {
            let (a, b) = (1 + ring * SEG, 1 + (ring + 1) * SEG);
            m.add_triangle(a + k, a + n, b + k);
            m.add_triangle(a + n, b + n, b + k);
        }
    }
    pt.add(m);
}

/// A rounded square shaded from `from` (top left) to `to` (bottom right), with a light rim.
pub fn gradient_tile(pt: &egui::Painter, r: egui::Rect, radius: f32, from: Color32, to: Color32) {
    // A fan over the rounded outline, each point coloured by its diagonal position.
    let mut mesh = egui::Mesh::default();
    let pts = rounded_points(r, radius);
    let span = (r.width() + r.height()).max(1.0);
    let center = r.center();
    let color_at = |p: egui::Pos2| theme::mix(from, to, ((p.x - r.min.x) + (p.y - r.min.y)) / span);
    mesh.colored_vertex(center, color_at(center));
    for p in &pts {
        mesh.colored_vertex(*p, color_at(*p));
    }
    let n = pts.len() as u32;
    for k in 0..n {
        mesh.add_triangle(0, 1 + k, 1 + (k + 1) % n);
    }
    pt.add(mesh);
    pt.rect_stroke(r, radius, egui::Stroke::new(1.0, Color32::WHITE.gamma_multiply(0.18)), egui::StrokeKind::Inside);
}

fn rounded_points(r: egui::Rect, radius: f32) -> Vec<egui::Pos2> {
    let rad = radius.min(r.width() / 2.0).min(r.height() / 2.0);
    let corners = [
        (pos2(r.max.x - rad, r.min.y + rad), -90.0f32),
        (pos2(r.max.x - rad, r.max.y - rad), 0.0),
        (pos2(r.min.x + rad, r.max.y - rad), 90.0),
        (pos2(r.min.x + rad, r.min.y + rad), 180.0),
    ];
    let mut out = Vec::with_capacity(40);
    for (c, start) in corners {
        for k in 0..=8 {
            let a = (start + k as f32 * 90.0 / 8.0).to_radians();
            out.push(c + vec2(a.cos(), a.sin()) * rad);
        }
    }
    out
}

#[derive(Clone, Default)]
struct ComboState {
    open: bool,
    query: String,
    selected: usize,
    just_opened: bool,
}

/// A drop-down list filtered as you type (fuzzy): click or Enter/Space opens it, the letters typed
/// filter, ↑↓ move, Enter picks, Escape closes. Returns the item picked this frame.
pub fn search_combo(ui: &mut Ui, id_salt: impl std::hash::Hash + std::fmt::Debug, current: &str, items: &[String], width: f32, icon: Option<(Icon, Color32)>) -> Option<String> {
    let id = ui.make_persistent_id(id_salt);
    let mut st: ComboState = ui.data_mut(|d| d.get_temp(id)).unwrap_or_default();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click());
    let painter = ui.painter();
    let h = ui.ctx().animate_bool_with_time(resp.id, resp.hovered() || st.open, 0.1);
    painter.rect(rect, 7.0, theme::mix(theme::RAISED, theme::HOVER, h), egui::Stroke::new(1.0, if st.open { theme::ACCENT.gamma_multiply(0.7) } else { theme::BORDER }), egui::StrokeKind::Inside);
    let mut x = rect.min.x + 10.0;
    if let Some((icon, color)) = icon {
        icons::paint(painter, icon, icons::square(pos2(x + 7.0, rect.center().y), 15.0), color);
        x += 22.0;
    }
    text_clipped(painter, rect.shrink2(vec2(6.0, 0.0)), pos2(x, rect.center().y), egui::Align2::LEFT_CENTER, current, medium(13.0), theme::TEXT);
    icons::paint(painter, Icon::ChevronDown, icons::square(pos2(rect.max.x - 16.0, rect.center().y), 13.0), theme::TEXT_DIM);
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        st.open = !st.open;
        st.query.clear();
        st.selected = items.iter().position(|i| i == current).unwrap_or(0);
        st.just_opened = true;
    }
    let mut picked = None;
    if st.open {
        // The list, filtered and ranked.
        let mut shown: Vec<(usize, Vec<usize>)> = if st.query.trim().is_empty() {
            (0..items.len()).map(|i| (i, Vec::new())).collect()
        } else {
            // Ce qui contient le texte (casse ignorée), ce qui commence par lui d'abord.
            let q = st.query.trim().to_lowercase();
            let mut v: Vec<(i32, usize, Vec<usize>)> = items.iter().enumerate().filter_map(|(i, s)| tenet_db::fuzzy::contains_at(&q, s).map(|p| (i32::from(p.first() == Some(&0)), i, p))).collect();
            v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            v.into_iter().map(|(_, i, p)| (i, p)).collect()
        };
        shown.truncate(500);
        let ctx = ui.ctx().clone();
        let take = |k: egui::Key| ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
        if take(egui::Key::ArrowDown) && !shown.is_empty() {
            st.selected = (st.selected + 1).min(shown.len() - 1);
        }
        if take(egui::Key::ArrowUp) {
            st.selected = st.selected.saturating_sub(1);
        }
        if take(egui::Key::Escape) {
            st.open = false;
        }
        if take(egui::Key::Enter) {
            if let Some((i, _)) = shown.get(st.selected.min(shown.len().saturating_sub(1))) {
                picked = Some(items[*i].clone());
            }
            st.open = false;
        }
        let row_h = 26.0;
        let area = egui::Area::new(id.with("list")).order(egui::Order::Foreground).fixed_pos(rect.left_bottom() + vec2(0.0, 4.0)).show(&ctx, |ui| {
            egui::Frame::popup(ui.style()).fill(theme::RAISED).corner_radius(10).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                ui.set_width(width.max(260.0));
                let edit = ui.add(egui::TextEdit::singleline(&mut st.query).hint_text("Filtrer…").desired_width(f32::INFINITY));
                if st.just_opened {
                    edit.request_focus();
                    st.just_opened = false;
                }
                if edit.changed() {
                    st.selected = 0;
                }
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(row_h * 14.0).auto_shrink([false, true]).show_rows(ui, row_h, shown.len(), |ui, range| {
                    for k in range {
                        let (i, marks) = &shown[k];
                        let (r, rr) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                        let sel = k == st.selected;
                        if sel {
                            ui.painter().rect_filled(r, 6.0, theme::SELECTION);
                        } else if rr.hovered() {
                            ui.painter().rect_filled(r, 6.0, theme::HOVER);
                        }
                        let name = &items[*i];
                        let mut job = egui::text::LayoutJob::default();
                        for (bi, ch) in name.char_indices() {
                            let hit = marks.contains(&bi);
                            let color = if hit { theme::ACCENT } else if name == current { theme::YELLOW } else { theme::TEXT };
                            job.append(ch.encode_utf8(&mut [0; 4]), 0.0, egui::text::TextFormat::simple(FontId::proportional(13.0), color));
                        }
                        let g = ui.painter().layout_job(job);
                        ui.painter().galley(pos2(r.min.x + 10.0, r.center().y - g.size().y / 2.0), g, theme::TEXT);
                        if sel && (ctx.input(|i| i.key_down(egui::Key::ArrowDown) || i.key_down(egui::Key::ArrowUp))) {
                            ui.scroll_to_rect(r, None);
                        }
                        if rr.clicked() {
                            picked = Some(name.clone());
                            st.open = false;
                        }
                    }
                });
                if shown.is_empty() {
                    ui.label(egui::RichText::new("Aucun résultat").color(theme::FAINT));
                }
            });
        });
        // A click elsewhere closes it.
        if ctx.input(|i| i.pointer.any_pressed()) && !resp.hovered() && !area.response.hovered() && !area.response.rect.contains(ctx.pointer_interact_pos().unwrap_or_default()) {
            st.open = false;
        }
    }
    ui.data_mut(|d| d.insert_temp(id, st));
    picked
}

/// The primary button, greyed out when not `enabled`.
pub fn accent_button(ui: &mut Ui, icon: Icon, label: &str, enabled: bool) -> Response {
    ui.add_enabled_ui(enabled, |ui| labeled_button(ui, icon, label, true)).inner
}

/// A secondary button, greyed out when not `enabled`.
pub fn plain_button(ui: &mut Ui, icon: Icon, label: &str, enabled: bool) -> Response {
    ui.add_enabled_ui(enabled, |ui| labeled_button(ui, icon, label, false)).inner
}

/// The icon of a drop-down list: the database module's chevron, never egui's filled triangle.
pub fn combo_chevron(ui: &Ui, rect: egui::Rect, visuals: &egui::style::WidgetVisuals, _open: bool) {
    icons::paint(ui.painter(), Icon::ChevronDown, icons::square(rect.center(), rect.height().min(14.0)), visuals.fg_stroke.color);
}

/// A check box as Bootstrap draws it: a rounded square, filled with the accent and a bold
/// white tick when checked. Clicking the label toggles it too.
pub fn checkbox(ui: &mut Ui, value: &mut bool, label: impl Into<egui::WidgetText>) -> Response {
    let text: egui::WidgetText = label.into();
    let galley = text.into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body);
    let side = 17.0;
    let gap = if galley.size().x > 0.0 { 8.0 } else { 0.0 };
    let size = vec2(side + gap + galley.size().x, side.max(galley.size().y).max(22.0));
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *value = !*value;
        resp.mark_changed();
    }
    let p = ui.painter();
    let b = egui::Rect::from_center_size(egui::pos2(rect.min.x + side / 2.0, rect.center().y), vec2(side, side));
    let hover = resp.hovered();
    if *value {
        p.rect_filled(b, 4.5, if hover { theme::mix(theme::ACCENT, Color32::WHITE, 0.12) } else { theme::ACCENT });
        let pts = [b.min + vec2(4.4, 8.9), b.min + vec2(7.4, 11.9), b.min + vec2(12.8, 5.6)];
        let stroke = egui::Stroke::new(2.4, Color32::WHITE);
        p.line(pts.to_vec(), stroke);
        for q in pts {
            p.circle_filled(q, 1.15, Color32::WHITE);
        }
    } else {
        p.rect(b, 4.5, theme::INPUT, egui::Stroke::new(1.4, if hover { theme::ACCENT } else { theme::TEXT_DIM }), egui::StrokeKind::Inside);
    }
    if gap > 0.0 {
        p.galley(egui::pos2(b.max.x + gap, rect.center().y - galley.size().y / 2.0), galley, theme::TEXT);
    }
    resp
}
