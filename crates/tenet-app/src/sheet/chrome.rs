//! Autour de la grille : le bandeau du haut (menu, recherche et ses options, Enregistrer),
//! la barre des filtres actifs, la barre d'état (formats, compteurs, bascules), le menu de
//! l'onglet et les messages.
//!
//! Motion: hover fills ease in, chips and the Save badge pop, the counts run to their new
//! values, toasts rise and slide away. Each asks for frames only while it moves.

use crate::i18n::{t, tr};
use crate::sheet::app::{Dialog, Sheet as App};
use crate::sheet::grid::{fmt_int, semibold};
use crate::sheet::icons::{self, Icon};
use crate::sheet::theme::{alpha, Palette as Colors};
use crate::sheet::tools;
use crate::sheet::widgets::{blend as mix, ease, snap};
use tenet_grid_engine::{Enc, RowId};
use eframe::egui;
use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontId, Id, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::collections::HashMap;

/// Les raccourcis de la grille (F1), écrits en français : la fenêtre les traduit avec `t`
/// (les touches avec `i18n::shortcut`).
pub const SHORTCUTS: &[(&str, &str)] = &[
    ("Ctrl-S / Ctrl-Maj-S", "Enregistrer / enregistrer sous"),
    ("Ctrl-Z / Ctrl-Y, Ctrl-Maj-Z", "Annuler / rétablir"),
    ("Ctrl-F, F3 / Maj-F3", "Rechercher et remplacer, occurrence suivante / précédente"),
    ("Ctrl-C / Ctrl-V", "Copier / coller une plage (format Excel)"),
    ("Ctrl-A, flèches, Maj-flèches", "Sélectionner"),
    ("Ctrl-flèches", "Jusqu'à la première / dernière ligne ou colonne"),
    ("PgPréc / PgSuiv", "Une page plus haut / plus bas"),
    ("Début / Fin, Ctrl-Début / Ctrl-Fin", "Première / dernière cellule de la ligne, du fichier"),
    ("Échap", "Fermer la barre de recherche, puis la sélection"),
    ("Entrée, F2, double-clic ou frappe", "Modifier la cellule"),
    ("Maj-Entrée (en modification)", "Un retour à la ligne dans la valeur"),
    ("Entrée / Ctrl-Entrée (sur un bloc)", "La valeur dans chaque cellule sélectionnée / une série à partir d'elle"),
    ("Suppr", "Vider les cellules sélectionnées"),
    ("Ctrl-D", "Prolonger une série dans la sélection (1, 2, 3… ou la même valeur)"),
    ("Ctrl-E", "Remplir d'après un exemple : un ou deux résultats tapés, la colonne suit"),
    ("Ctrl-I", "Fiche de la ligne"),
    ("Alt-↑ / Alt-↓", "Fiche de la ligne : ligne précédente / suivante"),
    ("Ctrl-G", "Aller à une ligne"),
    ("Ctrl-B", "Marquer la ligne de départ d'une plage (encore : retirer la marque)"),
    ("Ctrl-Maj-B", "Sélectionner de la ligne de départ jusqu'au curseur"),
    ("Ctrl-Maj-A", "Sélectionner le bloc autour du curseur, jusqu'aux lignes vides"),
    ("Ctrl-Maj-Suppr", "Supprimer les lignes sélectionnées"),
    ("F1", "Ces raccourcis"),
];

/// La souris sur les colonnes.
pub const MOUSE: &[(&str, &str)] = &[
    ("Clic sur un titre", "Trier ; encore : inverser"),
    ("Maj-clic sur un titre", "Trier par une colonne de plus"),
    ("Double-clic sur un titre", "Renommer la colonne"),
    ("Glisser un titre", "Déplacer la colonne"),
    ("Double-clic sur le bord d'un titre", "Ajuster la colonne à son contenu"),
    ("Clic droit sur un titre", "Le menu de la colonne"),
    ("Glisser un numéro de ligne", "Déplacer la ligne"),
    ("Clic droit sur un numéro de ligne", "Le menu de la ligne"),
    ("Clic droit sur une cellule", "Le menu de la cellule : copier, filtrer par elle, remplir…"),
    ("Pointer une cellule tronquée", "Sa valeur entière"),
    ("Glisser le coin de la sélection", "Prolonger une série (Ctrl-glisser : copier les valeurs)"),
    ("Ctrl-clic sur un lien", "L'ouvrir"),
];

/// Les touches d'une commande de la grille (« Ctrl+Shift+B »), écrites comme celles de tenet
/// (« Ctrl-Maj-B ») et dans la langue choisie.
pub fn keys_label(keys: &str) -> String {
    let fr = keys.replace('+', "-").replace("Shift", "Maj").replace("Delete", "Suppr");
    crate::i18n::shortcut(&fr)
}

fn ui_font(size: f32) -> FontId {
    FontId::proportional(size)
}

fn medium(size: f32) -> FontId {
    crate::sheet::widgets::medium(size)
}

pub fn fmt_size(b: u64) -> String {
    match b {
        b if b >= 1 << 30 => tr!("{} Go", format!("{:.1}", b as f64 / (1u64 << 30) as f64)),
        b if b >= 1 << 20 => tr!("{} Mo", format!("{:.0}", b as f64 / (1u64 << 20) as f64)),
        b if b >= 1 << 10 => tr!("{} Ko", format!("{:.0}", b as f64 / 1024.0)),
        b => tr!("{} o", b),
    }
}

// ---------------------------------------------------------------- top band

/// An icon-only control over `r`; `draw` gets the hover share (0 → 1, eased).
fn icon_button_at(ui: &mut Ui, r: Rect, id: Id, tip: &str, draw: impl FnOnce(&egui::Painter, Rect, f32)) -> egui::Response {
    let resp = ui.interact(r, id, Sense::click());
    let h = ease(ui.ctx(), resp.id, resp.hovered());
    draw(ui.painter(), r, h);
    resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand)
}


/// One button of a joined outline group: fill `surf_2` easing in on hover (`surf_3` pressed),
/// border `brd` → `brd_2`, or `color` when given (the Save group with pending edits).
fn seg(ui: &Ui, p: &Colors, r: Rect, resp: &egui::Response, cr: CornerRadius, color: Option<Color32>) {
    let h = ease(ui.ctx(), resp.id, resp.hovered());
    let fill = if resp.is_pointer_button_down_on() { p.surf_3 } else { p.surf_2.gamma_multiply(h) };
    let brd = color.unwrap_or(mix(p.brd_2, p.brd, h));
    ui.painter().rect(r, cr, fill, Stroke::new(1.0, brd), StrokeKind::Inside);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// When each filter chip first showed (by its label), for the pop.
#[derive(Clone, Default)]
struct Born(HashMap<String, f64>);

/// A filter in force, as its chip says it: (what, value, kind, column).
type Chip = (String, String, u8, usize);

/// A chip's width: 9 + what (ui 600 12) + 6 + value (ui 12) + 4 + × 18 + 3.
fn chip_w(pt: &egui::Painter, p: &Colors, c: &Chip) -> f32 {
    let v = chip_value(&c.1);
    let gw = pt.layout_no_wrap(c.0.clone(), semibold(12.0), p.txt_strong).size().x;
    let gv = if v.is_empty() { 0.0 } else { 6.0 + pt.layout_no_wrap(v, ui_font(12.0), p.txt_hi).size().x };
    (9.0 + gw + gv + 4.0 + 18.0 + 3.0).round()
}

fn chip_value(v: &str) -> String {
    if v.chars().count() > 28 { v.chars().take(28).collect::<String>() + "…" } else { v.to_string() }
}

/// The filters in force, as chips.
fn filter_chips(tab: &crate::sheet::tab::Tab) -> Vec<Chip> {
    let mut chips: Vec<Chip> = Vec::new();
    if !tab.filter.global.is_empty() {
        chips.push((if tab.expr_mode { t("Expression").into() } else { t("Recherche").into() }, tab.filter.global.clone(), 0, 0));
    }
    let heads = tab.heads();
    for (c, f) in tab.col_filters.iter().enumerate() {
        if !f.is_empty() {
            chips.push((heads.get(c).cloned().unwrap_or_default(), f.clone(), 1, c));
        }
    }
    // Values hidden from a column's panel, a chart's part or a cell's menu.
    for (c, set) in &tab.filter.hidden {
        if set.is_empty() { continue; }
        let what = match (set.len(), set.iter().next()) {
            (1, Some(v)) if v.is_empty() => t("non vide").to_string(),
            (1, Some(v)) => format!("≠ {v}"),
            (n, _) => tr!("{} valeurs masquées", fmt_int(n)),
        };
        chips.push((heads.get(*c).cloned().unwrap_or_default(), what, 3, *c));
    }
    // Values kept: a chart's part, a cell's value.
    for pk in &tab.filter.picks {
        let what = match &pk.keep {
            tenet_grid_engine::view::Keeps::Values(v) if v.len() == 1 => match v.iter().next().map(String::as_str) { Some("") => t("vide").to_string(), Some(v) => format!("= {v}"), None => String::new() },
            tenet_grid_engine::view::Keeps::Values(v) => tr!("{} valeurs", fmt_int(v.len())),
            tenet_grid_engine::view::Keeps::Range { label, .. } => label.to_string(),
            tenet_grid_engine::view::Keeps::Part(..) => t("une part de graphique").to_string(),
        };
        chips.push((heads.get(pk.col).cloned().unwrap_or_default(), what, 3, pk.col));
    }
    if let Some(r) = &tab.restrict {
        chips.push((r.label.clone(), String::new(), 2, 0));
    }
    chips
}

/// The band above the grid (look.md, "Top band"), laid out by hand: the right group and the
/// toggles are measured first; the search field keeps its width while the tabs can shrink,
/// the tabs given what is left, 150 px at least; under that the field shrinks to 110, and
/// Save loses its label. Tabs left, the search group right.
pub fn top_band(app: &mut App, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let (p, m) = (app.p.clone(), app.m.clone());
    let mut refresh = false;
    let mut cmd: Option<&str> = None;
    let focus = std::mem::take(&mut app.focus_search);
    let mut menu_run: Option<fn(&mut tools::Cx)> = None;
    let mut dialog = None;
    let saving = app.saving();
    let frame = egui::Frame::new().fill(p.bg_deep).inner_margin(egui::Margin::symmetric(m.band_pad_x as i8, 0));
    egui::Panel::top("sheet-band").exact_size(m.band_h).frame(frame).show_separator_line(false).show(ui, |ui| {
        let bar = ui.max_rect();
        let full = bar.x_range().expand(m.band_pad_x);
        ui.painter().hline(full, ui.painter().round_to_pixel_center(bar.max.y - 0.5), Stroke::new(1.0, p.brd));
        // The progress line: 2 px of `prim` with its glow along the bottom edge while a file
        // is read, a view computed or a file written.
        if let Some(tab) = Some(&app.tab).filter(|t| t.busy() || saving) {
            let w = full.max - full.min;
            let t = ctx.input(|i| i.time) as f32;
            let (a, b) = match tab.load_progress() {
                Some(f) => (0.0, w * f.clamp(0.0, 1.0)),
                None => {
                    let x = (t * 0.9).fract() * (w + 240.0) - 240.0;
                    (x.max(0.0), (x + 240.0).min(w))
                }
            };
            let line = Rect::from_min_max(pos2(full.min + a, bar.max.y - 2.0), pos2(full.min + b, bar.max.y));
            ui.painter().add(egui::Shadow { offset: [0, 0], blur: 8, spread: 0, color: alpha(p.prim, 0.7) }.as_shape(line, 1));
            ui.painter().rect_filled(line, 1.0, p.prim);
            // A busy line: 30 frames a second (not every frame the screen can draw).
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
        let cy = (bar.center().y - 0.5).round();
        let gap = m.band_gap;
        let at = |x: f32, w: f32, h: f32| Rect::from_min_size(pos2(x, (cy - h / 2.0).round()), vec2(w, h));

        // Menu button: quiet, it fills on hover or open.
        let mr = at(bar.min.x, 32.0, 32.0);
        let resp = ui.interact(mr, Id::unique("tb-menu"), Sense::click());
        let open = egui::Popup::is_id_open(&ctx, egui::Popup::default_response_id(&resp));
        let h = ease(&ctx, resp.id, resp.hovered() || open);
        if h > 0.0 { ui.painter().rect_filled(mr, m.r_tab, p.surf_2.gamma_multiply(h)); }
        icons::hamburger(ui.painter(), Rect::from_center_size(mr.center(), vec2(18.0, 18.0)), mix(p.txt_hi, p.txt_mut, h));
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        egui::Popup::menu(&resp).frame(crate::sheet::theme::menu_frame(&p, &m)).show(|ui| {
            main_menu(ui, app, &p, &mut cmd, &mut menu_run, &mut dialog);
        });

        // Le nom du fichier, de là jusqu'au groupe de la recherche (sa largeur fixée d'abord).
        let tabs_x = mr.max.x + gap;
        let tab = &app.tab;
        let pt = ui.painter().clone();
        // The right group: [Discard]  [Save n | ▾], with or without labels (Extract is in ▾).
        let dirty = tab.dirty();
        let n = tab.table.as_ref().map_or(0, |t| t.pending_edits());
        let badge = (dirty && n > 0).then(|| fmt_int(n));
        let label_w = |s: &str| pt.layout_no_wrap(s.to_string(), medium(13.0), p.txt).size().x;
        let bw = badge.as_ref().map_or(0.0, |b| pt.layout_no_wrap(b.clone(), semibold(11.0), p.on_warn).size().x + 12.0 + 8.0);
        let save_full = (36.0 + label_w(t("Enregistrer")) + bw + 14.0).round();
        let discard_w = if dirty { 34.0 + 10.0 } else { 0.0 };
        let right_w = |compact: bool| discard_w + if compact { 34.0 + 30.0 - 1.0 } else { save_full + 30.0 - 1.0 };
        let field_pref = if tab.expr_mode { m.search_expr_w } else { m.search_w };
        // The search is one frame: the field and the toggles, and ƒx (the functions) in
        // expression mode only; Save stands further off.
        let (fx_w, tgl_w, save_gap) = (if tab.expr_mode { 36.0 } else { 0.0 }, 4.0 * 26.0 + 4.0, gap + 6.0);
        // Width for the tabs and the field: past the ƒx button, the toggles, the right group.
        let room = |compact: bool| (bar.max.x - tabs_x - gap - fx_w - tgl_w - save_gap - right_w(compact)).max(0.0);
        let name_g = pt.layout_no_wrap(tab.name.clone(), semibold(13.5), p.txt_hi);
        let tabs_min = name_g.size().x.min(260.0) + 12.0;
        let compact = room(false) - tabs_min < 200.0;
        let field_w = (room(compact) - tabs_min).clamp(110.0_f32.min(room(compact)), field_pref).round();

        // Search group: ƒx, field and toggles in one frame, then Save, against the right edge.
        let group_x = bar.max.x - right_w(compact) - save_gap - tgl_w - field_w - fx_w;
        let name_r = Rect::from_x_y_ranges(tabs_x..=group_x - gap, bar.y_range());
        pt.with_clip_rect(name_r).galley(pos2(name_r.min.x + 4.0, snap(&ctx, cy - name_g.size().y / 2.0)), name_g, p.txt_hi);
        let tab = &mut app.tab;
        let fr = at(group_x, fx_w, m.input_h);
        let sr = at(fr.max.x, field_w, m.input_h);
        let id = Id::unique("global-search");
        let focused = ctx.memory(|mem| mem.has_focus(id));
        let ff = ease(&ctx, id.with("ring"), focused);
        let bad = tab.filter_error.is_some() && tab.filter_error_col.is_none();
        let group = Rect::from_min_max(fr.min, pos2(sr.max.x + tgl_w, sr.max.y));
        let sh = ease(&ctx, id.with("hover"), ui.rect_contains_pointer(group));
        if ff > 0.0 {
            ui.painter().rect_stroke(group, 6.0, Stroke::new(4.0, p.focus_ring.gamma_multiply(ff)), StrokeKind::Outside);
        }
        let brd = if bad { p.danger } else { mix(p.prim, mix(p.brd_2, p.brd, sh), ff) };
        ui.painter().rect(group, 6.0, p.bg, Stroke::new(1.0, brd), StrokeKind::Inside);
        if tab.expr_mode {
            let fx = ui.interact(fr, Id::unique("tb-fx"), Sense::click());
            let fh = ease(&ctx, fx.id, fx.hovered());
            if fh > 0.0 {
                ui.painter().rect_filled(fr.shrink(1.0), CornerRadius { nw: 5, sw: 5, ne: 0, se: 0 }, alpha(p.accent, 0.1 * fh));
            }
            icons::fx(ui.painter(), Rect::from_center_size(fr.center(), vec2(22.0, 19.0)), 1.8, mix(p.txt_hi, p.txt_mut, fh));
            if fx.on_hover_text(t("Insérer une fonction : filtrer avec une formule")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                menu_run = Some(crate::sheet::tools::fx_picker::open_search);
            }
        }
        crate::sheet::tools::formula::search_keys(ui, tab);
        let font = if tab.expr_mode { FontId::monospace(13.0) } else { ui_font(14.0) };
        let te = egui::TextEdit::singleline(&mut tab.filter.global)
            .id(id)
            .font(font.clone())
            .text_color(p.txt_hi)
            .hint_text(RichText::new(if tab.expr_mode { "num({Amount}) > 1000" } else { t("Filtrer…") }).font(font).color(p.txt_sub))
            .frame(egui::Frame::NONE);
        let r = crate::sheet::widgets::centered_edit(ui, sr.with_min_x(sr.min.x + if tab.expr_mode { 2.0 } else { 12.0 }).with_max_x(sr.max.x - 6.0), te);
        crate::sheet::tools::formula::search_assist(ui, tab, &r, &p, &m);
        if focus {
            r.request_focus();
        }
        if r.changed() {
            refresh = true;
        }
        if let (Some(e), None) = (&tab.filter_error, tab.filter_error_col) {
            r.on_hover_text(e.clone());
        }

        // Toggles: ignore accents, regex, invert, expression (no transition: they switch at once).
        let tr = at(sr.max.x, tgl_w, 26.0);
        let toggles: [(&str, bool, Color32); 4] = [
            (t("Respecter les accents et la casse"), tab.filter.match_case, p.accent_2),
            (t("Expression régulière"), tab.filter.regex, p.accent_2),
            (t("Inverser : les lignes qui NE correspondent PAS"), tab.filter.invert, p.orange_txt),
            (t("Expression : num({Amount}) > 1000 && contains({City}, \"lyon\")"), tab.expr_mode, p.accent_2),
        ];
        for (k, (tip, on, oncol)) in toggles.into_iter().enumerate() {
            let r = Rect::from_min_size(pos2(tr.min.x + k as f32 * 26.0, tr.min.y), vec2(26.0, 26.0));
            let resp = ui.interact(r, Id::unique(("tgl", k)), Sense::click());
            let c = if on { oncol } else if resp.hovered() { p.txt_hi } else { p.txt_dim };
            let g = Rect::from_center_size(r.center(), vec2(18.0, 18.0));
            match k {
                0 => icons::accent_e(ui.painter(), g, c, if on { p.danger_txt } else { p.tgl_acc_off }),
                1 => icons::regex(ui.painter(), g, 1.35, c),
                2 => icons::not_equal(ui.painter(), g, 1.35, c),
                _ => icons::paint(ui.painter(), Icon::Fx, Rect::from_center_size(r.center(), vec2(20.0, 17.0)), c),
            }
            if resp.has_focus() {
                ui.painter().rect_stroke(r, 4.0, Stroke::new(2.0, alpha(p.prim, 0.45)), StrokeKind::Inside);
            }
            if resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                match k {
                    0 => tab.filter.match_case = !tab.filter.match_case,
                    1 => tab.filter.regex = !tab.filter.regex,
                    2 => tab.filter.invert = !tab.filter.invert,
                    _ => tab.expr_mode = !tab.expr_mode,
                }
                refresh = true;
            }
        }

        // Right group: [Discard]  [Save n | ▾], joined (1 px over each other).
        let now = ctx.input(|i| i.time);
        let warn = if dirty { p.warn } else { p.txt };
        // The badge runs to its new count and pops when it changes.
        let bid = Id::unique(("save-badge", tab.uid));
        let shown_n = ctx.animate_value_with_time(bid, n as f32, if crate::sheet::widgets::reduced_motion(&ctx) { 0.0 } else { 0.35 });
        let shown_n = if (shown_n - n as f32).abs() < 0.5 { n } else { shown_n.round() as usize };
        let (last_n, changed_at) = ctx.data(|d| d.get_temp::<(usize, f64)>(bid)).unwrap_or((n, f64::NEG_INFINITY));
        let changed_at = if last_n != n { now } else { changed_at };
        ctx.data_mut(|d| d.insert_temp(bid, (n, changed_at)));
        let pop = (((now - changed_at) / 0.25) as f32).clamp(0.0, 1.0);
        if pop < 1.0 {
            ctx.request_repaint();
        }
        let save_w = if compact { 34.0 } else { save_full };
        let gx = bar.max.x - (save_w + 30.0 - 1.0);
        let save_r = at(gx, save_w, m.btn_h);
        let more_r = at(save_r.max.x - 1.0, 30.0, m.btn_h);
        let save = ui.interact(save_r, Id::unique("tb-save"), Sense::click());
        let more = ui.interact(more_r, Id::unique("tb-save-more"), Sense::click());
        let colored = dirty.then_some(p.warn);
        seg(ui, &p, save_r, &save, CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 }, colored);
        seg(ui, &p, more_r, &more, CornerRadius { nw: 0, sw: 0, ne: 6, se: 6 }, colored);
        let icon_at = |r: Rect| if compact { Rect::from_center_size(r.center(), vec2(16.0, 16.0)) } else { Rect::from_min_size(pos2(r.min.x + 14.0, r.center().y - 8.0), vec2(16.0, 16.0)) };
        icons::paint(&pt, Icon::Save, icon_at(save_r), warn);
        if !compact {
            pt.text(pos2(save_r.min.x + 36.0, save_r.center().y), Align2::LEFT_CENTER, t("Enregistrer"), medium(13.0), warn);
        }
        if let Some(b) = &badge {
            let s = 1.0 + 0.18 * (1.0 - egui::emath::easing::cubic_out(pop));
            let (font, h) = if compact { (semibold(9.5), 14.0) } else { (semibold(11.0), 18.0) };
            let gb = pt.layout_no_wrap(fmt_int(shown_n), font.clone(), p.on_warn);
            let full_w = (pt.layout_no_wrap(b.clone(), font, p.on_warn).size().x + if compact { 8.0 } else { 12.0 }).max(h);
            // Beside "Save"; compact, on the icon's top-right corner, ringed with the band.
            let c = if compact { pos2(save_r.center().x + 7.0 + full_w / 2.0 - 4.0, save_r.min.y + 6.0) } else { pos2(save_r.min.x + 36.0 + label_w(t("Enregistrer")) + 8.0 + full_w / 2.0, save_r.center().y) };
            let br = Rect::from_center_size(c, vec2(full_w, h) * s);
            if compact {
                pt.rect_filled(br.expand(1.5), h / 2.0 + 1.5, p.bg_deep);
            }
            pt.rect_filled(br, h / 2.0 * s, p.warn);
            pt.galley(pos2(snap(&ctx, c.x - gb.size().x / 2.0), snap(&ctx, c.y - gb.size().y / 2.0)), gb, p.on_warn);
        }
        icons::paint(&pt, Icon::ChevronDownWide, Rect::from_center_size(more_r.center(), vec2(16.0, 12.0)), warn);
        egui::Popup::menu(&more).frame(crate::sheet::theme::menu_frame(&p, &m)).show(|ui| {
            crate::sheet::widgets::width(ui, 230.0);
            if crate::sheet::widgets::Item::new(t("Enregistrer sous…")).icon(Icon::Save).keys("Ctrl+Shift+S").show(ui, &p).clicked() {
                cmd = Some("save_as");
                ui.close();
            }
            for c in tools::commands().into_iter().filter(|c| c.group == "Save") {
                if command_item(c.name, c.keys.unwrap_or("")).enabled((c.enabled)(tab)).show(ui, &p).clicked() {
                    menu_run = Some(c.run);
                    ui.close();
                }
            }
        });
        let save_tip = match (&badge, compact) {
            (Some(b), _) => if n == 1 { tr!("Enregistrer {} modification (Ctrl-S)", b) } else { tr!("Enregistrer {} modifications (Ctrl-S)", b) },
            _ => t("Enregistrer (Ctrl-S)").to_string(),
        };
        // Labelled, it says it all; compact (the icon alone), the tip names it.
        let save = if compact { save.on_hover_text(save_tip) } else { save };
        if save.clicked() {
            cmd = Some("save");
        }
        if dirty {
            let r = at(gx - 10.0 - 34.0, 34.0, m.btn_h);
            let d = ui.interact(r, Id::unique("tb-discard"), Sense::click());
            let h = ease(&ctx, d.id, d.hovered());
            pt.rect(r, 6.0, alpha(p.danger, 0.12 * h), Stroke::new(1.0, mix(p.danger, alpha(p.danger, 0.5), h)), StrokeKind::Inside);
            icons::paint(&pt, Icon::Discard, Rect::from_center_size(r.center(), vec2(16.0, 16.0)), p.danger);
            if d.on_hover_text(t("Abandonner les modifications : relire le fichier")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                cmd = Some("discard");
            }
        }
    });
    if let Some(d) = dialog {
        app.dialog = Some(d);
    }
    if refresh {
        app.tab.refresh(&ctx);
    }
    if let Some(run) = menu_run {
        app.run_command(run, &ctx);
    }
    match cmd {
        Some("save") => app.save(None, false, &ctx),
        Some("save_as") => app.save_as(&ctx),
        Some("undo") => app.undo(false, &ctx),
        Some("redo") => app.undo(true, &ctx),
        Some("card") => app.card.toggle(),
        Some("discard") => app.open_tool(tools::export::discard()),
        Some("filters") => app.tab.show_filters = !app.tab.show_filters,
        Some("totals") => app.tab.show_totals = !app.tab.show_totals,
        Some("shortcuts") => app.dialog = Some(Dialog::Shortcuts),
        Some(d) => {
            if let Some(i) = crate::sheet::theme::DENSITIES.iter().position(|x| x.0 == d) {
                app.m.set_density(i);
            }
        }
        None => {}
    }
}

/// The filter chips' thin bar under the band (look.md, "Filter bar"), there only while a
/// filter is in force. Each chip pops in (scale .96 → 1, fade, 150 ms); those that do not fit
/// fold into "+N", which lists them; with two or more, a clear-all at the end.
pub fn filter_bar(app: &mut App, ui: &mut Ui) {
    let Some(tab) = Some(&mut app.tab) else { return };
    let chips = filter_chips(tab);
    if chips.is_empty() { return; }
    let ctx = ui.ctx().clone();
    let (p, m) = (app.p, &app.m);
    let mut refresh = false;
    // What each one keeps, said in full on hover when the chip cuts it short.
    // The search's options said too (as the web's chips): regex, case and accents, inverted.
    let f = &tab.filter;
    let opts: String = [(f.regex, t("expression régulière")), (f.match_case, t("accents et casse respectés")), (f.invert, t("inversé : les lignes qui NE correspondent PAS"))].iter().filter(|o| o.0).map(|o| format!(" · {}", o.1)).collect();
    let tips: Vec<String> = chips.iter().map(|(what, value, kind, _)| match kind {
        0 if tab.expr_mode => tr!("Lignes où : {}{}", value, if f.invert { format!(" · {}", t("inversé")) } else { String::new() }),
        0 => tr!("Lignes contenant : {}{}", value, opts),
        1 => tr!("La colonne « {} » contient : {}{}", what, value, opts),
        3 => tr!("Colonne « {} » : {} — défini dans son panneau ou un graphique", what, value),
        _ => tr!("Seulement les lignes : {}", what),
    }).collect();
    let frame = egui::Frame::new().fill(mix(p.accent, p.surf, 0.05)).inner_margin(egui::Margin::symmetric(m.band_pad_x as i8, 0));
    egui::Panel::top("chips").exact_size(m.chips_h).frame(frame).show_separator_line(false).show(ui, |ui| {
        let bar = ui.max_rect();
        ui.painter().hline(bar.x_range().expand(m.band_pad_x), ui.painter().round_to_pixel_center(bar.max.y - 0.5), Stroke::new(1.0, p.brd));
        let cy = (bar.center().y - 0.5).round();
        let at = |x: f32, w: f32, h: f32| Rect::from_min_size(pos2(x, (cy - h / 2.0).round()), vec2(w, h));
        let pt = ui.painter().clone();
        let widths: Vec<f32> = chips.iter().map(|c| chip_w(&pt, p, c)).collect();
        let clear_w = if chips.len() >= 2 { 6.0 + 24.0 } else { 0.0 };
        let chips_need = widths.iter().sum::<f32>() + 6.0 * (chips.len() - 1) as f32 + clear_w;
        let more_chip_w = 52.0;
        let room = bar.width();
        // The chips that fit (the others fold into "+N").
        let fits = if chips_need <= room + 0.5 {
            chips.len()
        } else {
            let budget = room - clear_w - more_chip_w - 6.0;
            let mut used = 0.0;
            widths.iter().take_while(|w| {
                used += *w + 6.0;
                used - 6.0 <= budget
            }).count()
        };
        let mut x = bar.min.x;
        let now = ctx.input(|i| i.time);
        let born_id = Id::unique("chip-born");
        let mut born = ctx.data(|d| d.get_temp::<Born>(born_id)).unwrap_or_default();
        born.0.retain(|k, _| chips.iter().any(|c| format!("{}{}{}", c.2, c.3, c.0) == *k));
        let mut popping = false;
        let mut remove = None;
        for (k, (what, value, kind, c)) in chips.iter().enumerate().take(fits) {
            let t0 = *born.0.entry(format!("{kind}{c}{what}")).or_insert(now);
            let e = if crate::sheet::widgets::reduced_motion(&ctx) { 1.0 } else { egui::emath::easing::cubic_out((((now - t0) / 0.15) as f32).clamp(0.0, 1.0)) };
            popping |= e < 1.0;
            let v = chip_value(value);
            let cut = v != *value;
            let gw = pt.layout_no_wrap(what.clone(), semibold(12.0), p.txt_strong).size().x;
            let slot = at(x, widths[k], m.chip_h);
            x = slot.max.x + 6.0;
            let r = Rect::from_center_size(slot.center(), slot.size() * (0.96 + 0.04 * e));
            let fade = |col: Color32| col.gamma_multiply(e);
            // A test Invert flips: its chip outlined in the Invert toggle's orange.
            let flipped = tab.filter.invert && *kind <= 1;
            pt.rect(r, 13.0, fade(p.chip_bg), Stroke::new(1.0, fade(if flipped { p.orange_txt } else { p.chip_brd })), StrokeKind::Inside);
            pt.text(pos2(r.min.x + 9.0, r.center().y), Align2::LEFT_CENTER, what, semibold(12.0), fade(p.txt_strong));
            if !v.is_empty() {
                pt.text(pos2(r.min.x + 9.0 + gw + 6.0, r.center().y), Align2::LEFT_CENTER, v, ui_font(12.0), fade(p.txt_hi));
            }
            if cut || (*kind <= 1 && !opts.is_empty()) { let _ = ui.interact(r, Id::unique(("chip", k)), Sense::hover()).on_hover_text(&tips[k]); }
            let xr = Rect::from_center_size(pos2(r.max.x - 3.0 - 9.0, r.center().y), vec2(18.0, 18.0));
            let xresp = ui.interact(xr, Id::unique(("chip-x", k)), Sense::click());
            let xh = ease(&ctx, xresp.id, xresp.hovered());
            if xh > 0.0 {
                pt.circle_filled(xr.center(), 9.0, alpha(p.danger, 0.15 * xh));
            }
            icons::cross(&pt, xr.shrink(3.0), 2.0, fade(mix(p.danger_txt, p.txt_mut, xh)));
            if xresp.on_hover_text(t("Retirer ce filtre")).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                remove = Some((*kind, *c));
            }
        }
        if fits < chips.len() {
            let r = at(x, more_chip_w, m.chip_h);
            x = r.max.x + 6.0;
            let resp = ui.interact(r, Id::unique("chip-more"), Sense::click());
            let open = egui::Popup::is_id_open(&ctx, egui::Popup::default_response_id(&resp));
            let h = ease(&ctx, resp.id, resp.hovered() || open);
            pt.rect(r, 13.0, mix(alpha(p.accent, 0.18), p.chip_bg, h), Stroke::new(1.0, if open { p.prim } else { p.chip_brd }), StrokeKind::Inside);
            pt.text(r.center(), Align2::CENTER_CENTER, format!("+{}", chips.len() - fits), semibold(12.0), p.txt_strong);
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            egui::Popup::menu(&resp).frame(crate::sheet::theme::menu_frame(p, m)).show(|ui| {
                crate::sheet::widgets::width(ui, 260.0);
                crate::sheet::widgets::head(ui, p, t("Filtres · cliquer pour retirer"));
                for (what, value, kind, c) in chips.iter().skip(fits) {
                    let label = if value.is_empty() { what.clone() } else { format!("{what}  {}", chip_value(value)) };
                    if crate::sheet::widgets::Item::new(&label).icon(Icon::Cross).show(ui, p).clicked() {
                        remove = Some((*kind, *c));
                        ui.close();
                    }
                }
            });
        }
        ctx.data_mut(|d| d.insert_temp(born_id, born));
        if popping {
            ctx.request_repaint();
        }
        if chips.len() >= 2 {
            let r = at(x, 24.0, 24.0);
            let resp = icon_button_at(ui, r, Id::unique("chip-clear"), t("Retirer tous les filtres"), |pt, r, h| {
                icons::paint(pt, Icon::FunnelX, Rect::from_center_size(r.center(), vec2(16.0, 16.0)), mix(p.danger_txt, p.txt_mut, h));
            });
            if resp.clicked() {
                remove = Some((9, 0));
            }
        }
        if let Some((kind, c)) = remove {
            match kind {
                0 => tab.filter.global.clear(),
                1 => tab.col_filters[c].clear(),
                // Leaving the marked rows keeps their tints (the status bar's ◆ chip drops them).
                2 => tab.restrict = None,
                3 => {
                    tab.filter.hidden.retain(|(hc, _)| *hc != c);
                    tab.filter.picks.retain(|pk| pk.col != c);
                }
                _ => {
                    tab.filter.global.clear();
                    tab.col_filters.iter_mut().for_each(|s| s.clear());
                    tab.filter.hidden.clear();
                    tab.filter.picks.clear();
                    tab.restrict = None;
                }
            }
            refresh = true;
        }
    });
    if refresh {
        tab.refresh(&ctx);
    }
}

/// The web menu's icon for a tool command.
fn command_icon(name: &str) -> Option<Icon> {
    Some(match name {
        "Fill series down" => Icon::FillDown,
        "Show or hide columns…" => Icon::Columns,
        "Convert formats…" => Icon::Convert,
        "Look up from another tab…" => Icon::Link,
        "Merge columns…" => Icon::MergeColumns,
        "Split column…" => Icon::SplitColumn,
        "Computed column…" => Icon::Formula,
        "Find & replace" => Icon::Find,
        "Review changes…" => Icon::FileDiff,
        "Compare with another tab or file…" => Icon::Compare,
        "Delete hidden rows" => Icon::EyeOff,
        "Edit filtered rows…" => Icon::Edit,
        "Fill by example" => Icon::Sparkle,
        "Mark duplicates…" | "Remove duplicates…" | "Show only the duplicate rows" => Icon::Duplicates,
        "Discard all edits and reload from disk" => Icon::Discard,
        "Extract the rows shown to a new file" => Icon::Extract,
        "Save as Excel workbook" | "Save as SQLite database" | "Save as Parquet file" => Icon::File,
        "Anonymise…" => Icon::Anonymise,
        "Clean up…" => Icon::Clean,
        "Combine files…" => Icon::CombineFiles,
        "Remove noise words…" => Icon::Noise,
        "Split into files…" => Icon::SplitFiles,
        "Insert a function (ƒx)" => Icon::Fx,
        _ => return None,
    })
}

/// A menu item for a tool command, with its icon.
fn command_item(name: &'static str, keys: &'static str) -> crate::sheet::widgets::Item<'static> {
    let it = crate::sheet::widgets::Item::new(tools::label(name)).keys(keys);
    match command_icon(name) {
        Some(i) => it.icon(i),
        None => it,
    }
}

/// Leaving a tool's rows also drops its marks; the duplicates' have their own chip.
fn drop_marks(tab: &mut crate::sheet::tab::Tab) {
    let dups = tab.marks.dups.clone();
    tab.marks = std::sync::Arc::new(crate::sheet::tab::Marks { dups, ..Default::default() });
}

/// The main menu (docs/look.md, "Main menu"): the shell's own items, then the tools' by group.
/// Le menu de l'onglet : aller à une ligne, annuler, chercher, puis les outils par groupe.
fn main_menu(ui: &mut Ui, app: &App, p: &Colors, cmd: &mut Option<&str>, run: &mut Option<fn(&mut tools::Cx)>, dialog: &mut Option<Dialog>) {
    use crate::sheet::widgets::{sep, width, Item};
    width(ui, 300.0);
    let tab = &app.tab;
    let has = tab.table.is_some();
    let table = tab.table.as_ref();
    let all = tools::commands();
    let find = |name: &str| all.iter().find(|c| c.name == name);
    let ok = |name: &str| find(name).is_some_and(|c| (c.enabled)(tab));
    let mut go = |name: &str| {
        if let Some(c) = find(name) {
            *run = Some(c.run);
        }
    };
    match crate::sheet::widgets::row_buttons(ui, p, Some(Icon::Row), t("Ligne"), &[(Some(Icon::Goto), t("Aller à…"), has), (Some(Icon::Card), t("Fiche"), has)]) {
        Some(0) => {
            *dialog = Some(Dialog::GoTo(String::new()));
            ui.close();
        }
        Some(_) => {
            *cmd = Some("card");
            ui.close();
        }
        None => {}
    }
    let (u, r) = (table.is_some_and(|t| t.can_undo()), table.is_some_and(|t| t.can_redo()));
    match crate::sheet::widgets::row_buttons(ui, p, Some(Icon::History), t("Édition"), &[(Some(Icon::Undo), t("Annuler"), u), (Some(Icon::Redo), t("Rétablir"), r)]) {
        Some(0) => {
            *cmd = Some("undo");
            ui.close();
        }
        Some(_) => {
            *cmd = Some("redo");
            ui.close();
        }
        None => {}
    }
    if Item::new(tools::label("Review changes…")).icon(Icon::FileDiff).enabled(ok("Review changes…")).show(ui, p).clicked() {
        go("Review changes…");
        ui.close();
    }
    if Item::new(tools::label("Find & replace")).icon(Icon::Find).keys("Ctrl+F").enabled(ok("Find & replace")).show(ui, p).clicked() {
        go("Find & replace");
        ui.close();
    }
    sep(ui, p);
    // The tools' groups, as submenus.
    for g in ["Transform the file", "Columns", "Rows", "View"] {
        let icon = match g {
            "Columns" => Icon::Columns,
            "Rows" => Icon::Rows,
            "View" => Icon::Eye,
            _ => Icon::File,
        };
        let resp = Item::new(tools::label(g)).icon(icon).submenu().show(ui, p);
        egui::containers::menu::SubMenu::new().show(ui, &resp, |ui| {
            width(ui, 260.0);
            for c in all.iter().filter(|c| c.group == g) {
                let enabled = (c.enabled)(tab);
                if command_item(c.name, c.keys.unwrap_or("")).enabled(enabled).show(ui, p).clicked() {
                    *run = Some(c.run);
                    ui.close();
                }
            }
            // The bands, on and off (also in the status bar).
            if g == "Columns" {
                sep(ui, p);
                for (label, on, key) in [(t("Ligne des filtres"), tab.show_filters, "filters"), (t("Ligne des totaux"), tab.show_totals, "totals")] {
                    if Item::new(label).checked(on).show(ui, p).clicked() {
                        *cmd = Some(key);
                        ui.close();
                    }
                }
            }
        });
    }
    sep(ui, p);
    let resp = Item::new(t("Densité")).icon(Icon::Rows).submenu().show(ui, p);
    egui::containers::menu::SubMenu::new().show(ui, &resp, |ui| {
        width(ui, 200.0);
        for (k, (name, _)) in crate::sheet::theme::DENSITIES.iter().enumerate() {
            if Item::new(t(*name)).checked(k == app.m.density()).show(ui, p).clicked() {
                *cmd = Some(*name);
                ui.close();
            }
        }
    });
    if Item::new(t("Raccourcis clavier")).icon(Icon::Keyboard).keys("F1").show(ui, p).clicked() {
        *cmd = Some("shortcuts");
        ui.close();
    }
}

// ---------------------------------------------------------------- status bar

/// A format pill: rounded, coloured by what it says, its fill easing up on hover,
/// a `prim` ring while its menu is open.
#[allow(clippy::too_many_arguments)]
fn pill(ui: &mut Ui, id: &str, cap: Option<&str>, text: &str, auto: bool, fg: Color32, bg: Color32, brd: Color32, h: f32) -> egui::Response {
    let font = medium(11.5);
    let tw = ui.painter().layout_no_wrap(text.to_string(), font.clone(), fg).size().x;
    let capw = cap.map_or(0.0, |c| ui.painter().layout_no_wrap(c.to_string(), FontId::monospace(12.0), fg).size().x.max(8.0) + 8.0 + 6.0);
    let aw = if auto { ui.painter().layout_no_wrap("AUTO".into(), semibold(9.5), fg).size().x + 6.0 + 2.4 } else { 0.0 };
    let (r, resp) = ui.allocate_exact_size(vec2((11.0 + capw + tw + aw + 11.0).round(), h), Sense::click());
    let ctx = ui.ctx().clone();
    let hot = ease(&ctx, resp.id, resp.hovered());
    let open = egui::Popup::is_id_open(&ctx, egui::Popup::default_response_id(&resp));
    let (ring, prim) = ui.ctx().data(|d| d.get_temp::<(Color32, Color32)>(Id::unique("pill-ring"))).unwrap_or((Color32::TRANSPARENT, fg));
    if open {
        ui.painter().rect_stroke(r, h / 2.0, Stroke::new(3.0, ring), StrokeKind::Outside);
    }
    ui.painter().rect(r, h / 2.0, mix(bg.gamma_multiply(1.8), bg, hot), Stroke::new(1.0, if open { prim } else { mix(brd.gamma_multiply(1.6), brd, hot) }), StrokeKind::Inside);
    let cy = r.center().y;
    let mut x = r.min.x + 11.0;
    if let Some(c) = cap {
        let cr = Rect::from_min_size(pos2(x, cy - 7.0), vec2(capw - 6.0, 14.0));
        ui.painter().rect_stroke(cr, 4.0, Stroke::new(1.0, alpha(fg, 0.45)), StrokeKind::Inside);
        ui.painter().text(cr.center(), Align2::CENTER_CENTER, c, FontId::new(12.0, egui::FontFamily::Name(crate::fonts::MONO_BOLD.into())), fg);
        x += capw;
    }
    ui.painter().text(pos2(x, cy), Align2::LEFT_CENTER, text, font, fg);
    x += tw + 6.0;
    if auto {
        let mut job = egui::text::LayoutJob::simple_singleline("AUTO".into(), semibold(9.5), alpha(fg, 0.6));
        job.sections[0].format.extra_letter_spacing = 0.57;
        let g = ui.painter().layout_job(job);
        ui.painter().galley(pos2(x, snap(&ctx, cy - g.size().y / 2.0)), g, alpha(fg, 0.6));
    }
    let _ = id;
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// `n` running from its last value to the new one (350 ms); the first time a tab is seen,
/// from 0 (the counts fill up as the file opens).
fn counting(ctx: &egui::Context, id: Id, n: usize) -> usize {
    let dur = if crate::sheet::widgets::reduced_motion(ctx) { 0.0 } else { 0.35 };
    if ctx.data(|d| d.get_temp::<bool>(id.with("seen")).is_none()) {
        ctx.data_mut(|d| d.insert_temp(id.with("seen"), true));
        ctx.animate_value_with_time(id, 0.0, dur);
    }
    let v = ctx.animate_value_with_time(id, n as f32, dur);
    // f32 holds every count up to 2^24 exactly; past it the run ends on the exact value.
    if (v - n as f32).abs() < 0.5 { n } else { v.max(0.0).round() as usize }
}

/// How many columns the grid hides (the grid's hidden-columns set).
fn hidden_columns(tab: &crate::sheet::tab::Tab) -> usize {
    tab.grid.hidden.len()
}

/// A small busy ring: a 3/4 arc of `prim` turning, 14 px.
fn spinner(ui: &mut Ui, p: &Colors) {
    let (r, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    let t = ui.input(|i| i.time) as f32;
    let c = r.center();
    ui.painter().circle_stroke(c, 5.5, Stroke::new(1.6, alpha(p.prim, 0.18)));
    let a0 = t * 5.5;
    let pts: Vec<egui::Pos2> = (0..=20).map(|k| {
        let a = a0 + k as f32 / 20.0 * std::f32::consts::PI * 1.4;
        c + vec2(a.cos(), a.sin()) * 5.5
    }).collect();
    ui.painter().add(egui::Shape::line(pts, Stroke::new(1.6, p.prim)));
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}

/// The colour level switch, as its level: `ALL` the palette's hues around the disc from the
/// top, clockwise, each blended into the next (`.sb-kcol`'s conic gradient); `NO_TYPES` the disc
/// halved, grey and blue; `RAW` grey, "raw" across it in white. Ringed in each case.
fn look_switch(pt: &egui::Painter, r: Rect, level: u8, p: &Colors) {
    let (c, rad) = (r.center(), r.width() / 2.0);
    match level {
        crate::sheet::theme::ALL => {
            let hues = [p.danger_txt, p.orange_txt, p.warn, p.ok_txt, p.cyan_txt, p.prim, p.violet_txt, p.pink_txt];
            let at = |t: f32| {
                let f = t * hues.len() as f32;
                let (i, u) = (f.floor() as usize % hues.len(), f.fract());
                mix(hues[(i + 1) % hues.len()], hues[i], u)
            };
            // Wedges, each with its own centre in its middle hue: the hues meet at the centre unblurred.
            const STEPS: usize = 64;
            let rim = |t: f32| { let a = std::f32::consts::TAU * t - std::f32::consts::FRAC_PI_2; c + vec2(a.cos(), a.sin()) * rad };
            let mut mesh = egui::Mesh::default();
            for k in 0..STEPS {
                let (t0, t1) = (k as f32 / STEPS as f32, (k + 1) as f32 / STEPS as f32);
                let n = mesh.vertices.len() as u32;
                mesh.colored_vertex(c, at((t0 + t1) / 2.0));
                mesh.colored_vertex(rim(t0), at(t0));
                mesh.colored_vertex(rim(t1), at(t1));
                mesh.add_triangle(n, n + 1, n + 2);
            }
            pt.add(egui::Shape::mesh(mesh));
        }
        crate::sheet::theme::NO_TYPES => {
            pt.circle_filled(c, rad, p.gray_hi);
            // The right half, blue: a half disc from the top round to the bottom.
            let mut pts: Vec<egui::Pos2> = (0..=24).map(|k| {
                let a = std::f32::consts::PI * (-0.5 + k as f32 / 24.0);
                c + vec2(a.cos(), a.sin()) * rad
            }).collect();
            pts.push(c);
            pt.add(egui::Shape::convex_polygon(pts, p.prim, Stroke::NONE));
        }
        _ => {
            pt.circle_filled(c, rad, p.gray);
            pt.text(c + vec2(0.0, 0.5), Align2::CENTER_CENTER, t("brut"), semibold(r.width() * 0.4), Color32::WHITE);
        }
    }
    pt.circle_stroke(c, rad, Stroke::new(1.0, alpha(p.hi, 0.3)));
}

/// What the status bar must have left for its density control to show: the control and the
/// pills, counts and a message's worth beside it.
const DENSITY_ROOM: f32 = 900.0;

/// The density's segmented control: its names side by side, the one in force lit. Returns the one clicked.
fn density_seg(ui: &mut Ui, p: &Colors, on: usize) -> Option<usize> {
    let font = medium(11.5);
    let ws = crate::sheet::theme::DENSITIES.map(|d| (ui.painter().layout_no_wrap(t(d.0).to_string(), font.clone(), p.txt).size().x + 16.0).round());
    let (r, _) = ui.allocate_exact_size(vec2(ws.iter().sum::<f32>() + 2.0 * 2.0 + 2.0, 24.0), Sense::hover());
    ui.painter().rect_filled(r, 7.0, alpha(p.gray, 0.12));
    let mut x = r.min.x + 2.0;
    let mut pick = None;
    for (k, (name, _)) in crate::sheet::theme::DENSITIES.iter().enumerate() {
        let b = Rect::from_min_size(pos2(x, r.min.y + 2.0), vec2(ws[k], 20.0));
        x = b.max.x + 1.0;
        let resp = ui.interact(b, Id::unique(("density", k)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if k == on { ui.painter().rect_filled(b, 5.0, p.surf_3); }
        ui.painter().text(b.center(), Align2::CENTER_CENTER, t(*name), font.clone(), if k == on { p.txt_hi } else if resp.hovered() { p.txt } else { p.txt_mut });
        if resp.clicked() && k != on { pick = Some(k); }
    }
    pick
}

pub fn status_bar(app: &mut App, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let (p, m) = (app.p.clone(), app.m.clone());
    let saving = app.saving();
    // Another encoding or delimiter picked on a tab with unsaved edits: asked first.
    let mut reread_ask: Option<(crate::sheet::tab::Choice<Enc>, crate::sheet::tab::Choice<u8>)> = None;
    let mut open_clean = false;
    let mut follow_toggle = false;
    let mut density_pick = None;
    let big_text = app.big;
    let frame = egui::Frame::new().inner_margin(egui::Margin { left: 18, right: 12, top: 0, bottom: 0 });
    egui::Panel::bottom("sheet-status").exact_size(m.status_h).frame(frame).show_separator_line(false).show(ui, |ui| {
        let r = ui.max_rect().expand2(vec2(18.0, 0.0));
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(r.left_top(), p.status_a);
        mesh.colored_vertex(r.right_top(), p.status_a);
        mesh.colored_vertex(r.right_bottom(), p.status_b);
        mesh.colored_vertex(r.left_bottom(), p.status_b);
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        ui.painter().add(egui::Shape::mesh(mesh));
        ui.painter().hline(r.x_range(), ui.painter().round_to_pixel_center(r.min.y + 0.5), Stroke::new(1.0, p.status_brd));
        // The pills' open ring, in this theme's colours.
        ctx.data_mut(|d| d.insert_temp(Id::unique("pill-ring"), (p.focus_ring_sm, p.prim)));
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 14.0;
            ui.style_mut().override_font_id = Some(ui_font(12.0));
            let tab = &mut app.tab;
            let Some(t) = &tab.table else {
                let line = match &tab.error {
                    Some(e) => tr!("Impossible de lire {} ({})", tab.name, e),
                    None if tab.path.is_none() => String::new(),
                    None => tr!("Lecture de {}…", tab.name),
                };
                ui.label(RichText::new(line).color(if tab.error.is_some() { p.danger_txt } else { p.status_fg }));
                return;
            };
            let st = t.st.clone();
            // Message: the file, the selection and what its numbers add up to.
            let mut msg = egui::text::LayoutJob::default();
            let tf = |c: Color32, f: FontId| egui::TextFormat::simple(f, c);
            msg.append(&tab.name, 0.0, tf(p.status_fg, ui_font(12.0)));
            let sepc = alpha(p.status_fg, 0.45);
            // Raw text: Ln / Col as an editor says it (tabs to the next multiple of 4).
            if st.base.dialect.lines {
                let line_of = |id: RowId| id as usize + 1;
                let pos = if let Some(e) = &tab.grid.editing {
                    let caret = egui::TextEdit::load_state(&ctx, Id::unique("cell-editor")).and_then(|s| s.cursor.char_range());
                    caret.map(|r| {
                        let (pi, si): (usize, usize) = (r.primary.index.into(), r.secondary.index.into());
                        let (a, b) = (pi.min(si), pi.max(si));
                        let before: String = e.text.chars().take(a).collect();
                        let extra = before.matches('\n').count();
                        let col = before.rsplit('\n').next().unwrap_or("").chars().fold(0, |c, ch| if ch == '\t' { (c / 4 + 1) * 4 } else { c + 1 });
                        tr!("Ligne {}, col. {}{}", fmt_int(line_of(e.id) + extra), fmt_int(col + 1), if b > a { format!(" ({})", tr!("{} sélectionnés", fmt_int(b - a))) } else { String::new() })
                    })
                } else {
                    tab.grid.range().filter(|(r, _)| *r.start() < tab.shown()).map(|(r, _)| {
                        let n = r.end() - r.start() + 1;
                        tr!("Ligne {}, col. 1{}", fmt_int(line_of(tab.shown_id(*r.start()))), if n > 1 { format!(" ({})", tr!("{} lignes sélectionnées", fmt_int(n))) } else { String::new() })
                    })
                };
                if let Some(pos) = pos {
                    msg.append("  |  ", 0.0, tf(sepc, ui_font(12.0)));
                    msg.append(&pos, 0.0, tf(p.txt_hi, ui_font(12.0)));
                }
            }
            // A message for this tab (Undo's, Redo's): 8 s, in place of the selection's numbers.
            let now = ctx.input(|i| i.time);
            let line = app.status.as_ref().filter(|(_, at)| now - at < 8.0).map(|(s, at)| (s.clone(), *at));
            if let Some((s, at)) = line {
                msg.append("  |  ", 0.0, tf(sepc, ui_font(12.0)));
                msg.append(&s, 0.0, tf(p.txt_hi, ui_font(12.0)));
                ctx.request_repaint_after(std::time::Duration::from_secs_f64((at + 8.0 - now).max(0.0)));
            } else if tab.grid.editing.is_some() {
                // Typing in a cell: what the keys do (as the web's hint).
                let n = tab.grid.range().map_or(1, |(r, c)| (r.end() - r.start() + 1) * (c.end() - c.start() + 1));
                let hint = if n > 1 {
                    tr!("Entrée : cette valeur dans les {} cellules sélectionnées · Ctrl-Entrée : une série · Maj-Entrée : un retour à la ligne · Échap : annuler", fmt_int(n))
                } else {
                    if st.base.dialect.lines { crate::i18n::t("Entrée : garder · Maj-Entrée : un retour à la ligne · Tab : une tabulation · Échap : annuler") } else { crate::i18n::t("Entrée : garder · Maj-Entrée : un retour à la ligne · Échap : annuler") }.to_string()
                };
                msg.append("  |  ", 0.0, tf(sepc, ui_font(12.0)));
                msg.append(&hint, 0.0, tf(p.status_fg, ui_font(12.0)));
            } else if let Some((rows, cols)) = tab.grid.range() {
                // The columns shown only (hidden ones are not copied, not summed).
                let (nr, nc) = (rows.end() - rows.start() + 1, cols.filter(|c| !tab.grid.hidden.contains(c)).count());
                if nr * nc > 1 {
                    msg.append("  |  ", 0.0, tf(sepc, ui_font(12.0)));
                    msg.append(&format!("{} × {}", fmt_int(nr), fmt_int(nc)), 0.0, tf(p.txt_hi, semibold(12.0)));
                    msg.append(&format!(" {}", crate::i18n::t("sélectionnées")), 0.0, tf(p.status_fg, ui_font(12.0)));
                    // Worked out in the background (a million cells at most), as the web's.
                    if let Some((sum, n)) = tab.selection_numbers(&ctx) {
                        {
                            for (k, v) in [(crate::i18n::t("Somme"), tenet_grid_engine::stats::fmt_num(sum, 0, 2, true)), (crate::i18n::t("Moyenne"), tenet_grid_engine::stats::fmt_num(sum / n as f64, 0, 2, true))] {
                                msg.append("  ·  ", 0.0, tf(sepc, ui_font(12.0)));
                                msg.append(&format!("{k} "), 0.0, tf(p.txt_dim, ui_font(12.0)));
                                msg.append(&v, 0.0, tf(p.num_txt, semibold(12.0)));
                            }
                            msg.append("  ·  ", 0.0, tf(sepc, ui_font(12.0)));
                            msg.append(&tr!("{} nombres", fmt_int(n)), 0.0, tf(p.status_fg, ui_font(12.0)));
                        }
                    }
                }
            } else if let Some(e) = &tab.filter_error {
                // A filter that does not compile: the rows of the last one that did stay; said.
                msg.append("  |  ", 0.0, tf(sepc, ui_font(12.0)));
                msg.append(&tr!("Filtre non appliqué — {}", e), 0.0, tf(p.danger_txt, ui_font(12.0)));
            } else if tab.narrowed() {
                msg.append("  |  ", 0.0, tf(sepc, ui_font(12.0)));
                msg.append(crate::i18n::t("filtré"), 0.0, tf(p.stat_filt, ui_font(12.0)));
            } else if !tab.sort.is_empty() {
                msg.append("  |  ", 0.0, tf(sepc, ui_font(12.0)));
                msg.append(crate::i18n::t("trié"), 0.0, tf(p.stat_filt, ui_font(12.0)));
            }
            // The expression filter's rows in error: hidden, and said (as the web's).
            if let Some((n, first)) = tab.expr_errors.lock().ok().and_then(|e| e.clone()).filter(|_| tab.expr_mode) {
                msg.append("  |  ", 0.0, tf(sepc, ui_font(12.0)));
                msg.append(&if n > 1 { tr!("{} lignes en erreur, masquées ({})", fmt_int(n), first) } else { tr!("{} ligne en erreur, masquée ({})", fmt_int(n), first) }, 0.0, tf(p.warn, ui_font(12.0)));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Switches, right to left: theme, type colours, charts, filter row, totals, spaced
                // as the web's (#sb-fmt gap 8 + margin 6; 4 before the theme); sizes as its icons.
                ui.spacing_mut().item_spacing.x = 0.0;
                let switch = |ui: &mut Ui, size: f32, grow: f32, on: bool, tip: &str, draw: &dyn Fn(&egui::Painter, Rect, Color32)| -> bool {
                    let (r, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
                    let h = ease(&ctx, resp.id, resp.hovered());
                    let r2 = Rect::from_center_size(r.center(), r.size() * (1.0 + grow * h));
                    draw(ui.painter(), r2, if on { Color32::WHITE } else { alpha(p.gray_hi, 0.45 + 0.25 * h) });
                    resp.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
                };
                // The colour level, three steps a click goes through: every colour (a wheel of the
                // palette's hues), no type colours (a disc half grey, half blue), raw values (a grey
                // disc reading "raw").
                let lv = crate::sheet::theme::look();
                let tip = match lv {
                    crate::sheet::theme::ALL => crate::i18n::t("Toutes les couleurs · clic : sans les couleurs des types"),
                    crate::sheet::theme::NO_TYPES => crate::i18n::t("Sans les couleurs des types · clic : valeurs brutes"),
                    _ => crate::i18n::t("Valeurs brutes : ni couleurs, ni points, ni liens, ni échelles · clic : toutes les couleurs"),
                };
                if switch(ui, 18.0, 0.1, true, tip, &|pt, r, _| look_switch(pt, r, lv, &p)) {
                    let next = if lv == crate::sheet::theme::RAW { crate::sheet::theme::ALL } else { lv - 1 };
                    crate::sheet::theme::set_look(next);
                }
                ui.add_space(14.0);
                if switch(ui, 15.0, 0.12, tab.show_filters, crate::i18n::t("Ligne des filtres"), &|pt, r, c| icons::funnel(pt, r, true, if c == Color32::WHITE { p.accent_2 } else { c })) {
                    tab.show_filters = !tab.show_filters;
                }
                ui.add_space(14.0);
                if switch(ui, 15.0, 0.12, tab.show_totals, crate::i18n::t("Ligne des totaux"), &|pt, r, c| icons::sigma(pt, r, if c == Color32::WHITE { p.orange_txt } else { c })) {
                    tab.show_totals = !tab.show_totals;
                }
                ui.add_space(14.0);
                // The rows' density; a narrow bar leaves it to the menu, the pills go first.
                if ui.available_width() > DENSITY_ROOM {
                    density_pick = density_seg(ui, &p, m.density());
                    ui.add_space(14.0);
                }

                // Format pills (right to left): line breaks, titles, encoding, delimiter.
                ui.spacing_mut().item_spacing.x = 8.0;
                let gray = (p.txt_mut, alpha(p.gray, 0.12), alpha(p.gray, 0.25));
                // Line endings: the file's, or the one chosen for the next save; a click switches
                // LF ↔ CRLF, an undoable edit written at the next save.
                let cur = st.eol.unwrap_or(st.base.eol);
                let eol = match cur {
                    b"\r\n" => "CRLF",
                    b"\r" => "CR",
                    _ => "LF",
                };
                let next: &'static [u8] = if cur == b"\r\n" { b"\n" } else { b"\r\n" };
                let er = pill(ui, "eol", None, eol, false, gray.0, gray.1, gray.2, m.sb_pill_h)
                    .on_hover_text(tr!("Fins de ligne · clic : passer en {}", if next == b"\n" { "LF" } else { "CRLF" }));
                let toggle_eol = er.clicked().then_some(next);
                let head = if st.header { crate::i18n::t("Titres sur la ligne 1") } else { crate::i18n::t("Sans titres") };
                let detected = tenet_grid_engine::table::detected_header(&st.base);
                // Auto, titles, numbered: as the web's menu (a text file has no titles: no pill).
                let mut set_header: Option<bool> = None;
                if !st.base.dialect.lines {
                let hr = pill(ui, "head", None, head, st.header == detected, gray.0, gray.1, gray.2, m.sb_pill_h);
                egui::Popup::menu(&hr).frame(crate::sheet::theme::menu_frame(&p, &m)).show(|ui| {
                    crate::sheet::widgets::width(ui, 240.0);
                    crate::sheet::widgets::head(ui, &p, crate::i18n::t("Ligne 1"));
                    let auto = tr!("Auto (détecté : {})", if detected { crate::i18n::t("titres") } else { crate::i18n::t("données") });
                    if crate::sheet::widgets::Item::new(&auto).checked(st.header == detected).show(ui, &p).clicked() { set_header = Some(detected); ui.close(); }
                    if crate::sheet::widgets::Item::new(crate::i18n::t("Titres sur la ligne 1")).checked(st.header).show(ui, &p).clicked() { set_header = Some(true); ui.close(); }
                    if crate::sheet::widgets::Item::new(crate::i18n::t("Sans titres (colonnes numérotées)")).checked(!st.header).show(ui, &p).clicked() { set_header = Some(false); ui.close(); }
                });
                }
                let toggle_header = set_header.is_some_and(|h| h != st.header);
                let enc = st.base.enc;
                let (ef, eb) = match enc {
                    Enc::Utf8 => (p.ok_txt, p.ok_rgb),
                    Enc::Windows1252 | Enc::Latin1 | Enc::Latin9 => (p.warn, p.warn_rgb),
                    Enc::MacRoman => (p.cyan_txt, p.cyan),
                    e if e.wide() => (p.accent_2, p.accent),
                    _ => (p.violet_txt, p.violet),
                };
                let etext = if st.base.bom && enc == Enc::Utf8 { "UTF-8 BOM".to_string() } else { enc.label().to_string() };
                let er = pill(ui, "enc", None, &etext, tab.open_opts.enc.is_none(), ef, alpha(eb, 0.13), alpha(eb, 0.4), m.sb_pill_h);
                let mut reopen: (crate::sheet::tab::Choice<Enc>, crate::sheet::tab::Choice<u8>) = (None, None);
                let enc_auto = tab.open_opts.enc.is_none();
                egui::Popup::menu(&er).frame(crate::sheet::theme::menu_frame(&p, &m)).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                    crate::sheet::widgets::width(ui, 230.0);
                    crate::sheet::widgets::head(ui, &p, crate::i18n::t("Lire comme"));
                    // What was detected, named (as the web's "Auto (UTF-8 BOM)") while it is in force.
                    let auto_l = if enc_auto { tr!("Auto ({})", etext) } else { crate::i18n::t("Auto (détecté)").to_string() };
                    if crate::sheet::widgets::Item::new(&auto_l).checked(enc_auto).show(ui, &p).clicked() {
                        if !enc_auto { reopen.0 = Some(None); }
                        ui.close();
                    }
                    if let Some(e) = crate::sheet::widgets::enc_list(ui, &p, (!enc_auto).then_some(enc)) {
                        reopen.0 = Some(Some(e));
                        ui.close();
                    }
                });
                let d = if st.base.dialect.lines { 0 } else { st.base.dialect.delim };
                let (cap, name, fg, bg) = match d {
                    b',' => (",", crate::i18n::t("Virgule"), p.cyan_txt, p.cyan),
                    b';' => (";", crate::i18n::t("Point-virgule"), p.violet_txt, p.violet),
                    b'\t' => ("⇥", crate::i18n::t("Tabulation"), p.orange_txt, p.orange),
                    0 => ("¶", crate::i18n::t("Texte brut"), p.ok_txt, p.ok_rgb),
                    b'|' => ("|", crate::i18n::t("Barre verticale"), p.pink_txt, p.pink),
                    _ => ("?", crate::i18n::t("Autre"), p.pink_txt, p.pink),
                };
                // Raw text says its language (as the web's "Raw text · Python").
                let lang = crate::sheet::syntax::lang_of(&tab.name).label;
                let shown = if d == 0 && lang != "Text" { format!("{name} · {}", if lang == "Log" { crate::i18n::t("Journal") } else { lang }) } else { name.to_string() };
                let dr = pill(ui, "delim", Some(cap), &shown, tab.open_opts.delim.is_none(), fg, alpha(bg, 0.13), alpha(bg, 0.4), m.sb_pill_h);
                egui::Popup::menu(&dr).frame(crate::sheet::theme::menu_frame(&p, &m)).show(|ui| {
                    crate::sheet::widgets::width(ui, 210.0);
                    crate::sheet::widgets::head(ui, &p, crate::i18n::t("Séparer sur"));
                    let auto = tab.open_opts.delim.is_none();
                    let auto_l = if auto { tr!("Auto ({})", name.to_lowercase()) } else { crate::i18n::t("Auto (détecté)").to_string() };
                    if crate::sheet::widgets::Item::new(&auto_l).checked(auto).show(ui, &p).clicked() {
                        if !auto { reopen.1 = Some(None); }
                        ui.close();
                    }
                    for (b, l) in [(b',', crate::i18n::t("Virgule ,")), (b';', crate::i18n::t("Point-virgule ;")), (b'\t', crate::i18n::t("Tabulation ⇥")), (b'|', crate::i18n::t("Barre verticale |")), (0u8, crate::i18n::t("Texte brut ¶"))] {
                        if crate::sheet::widgets::Item::new(l).checked(!auto && b == d).show(ui, &p).clicked() {
                            reopen.1 = Some(Some(b));
                            ui.close();
                        }
                    }
                });
                ui.spacing_mut().item_spacing.x = 14.0;
                let (sr, _) = ui.allocate_exact_size(vec2(5.0, 14.0), Sense::hover());
                ui.painter().vline(ui.painter().round_to_pixel_center(sr.center().x), sr.y_range(), Stroke::new(1.0, p.status_sep));

                // Counts, as a dashboard: the figures in ui 600, running to their new values;
                // under a filter, a slim gauge of the share shown.
                let (shown, total) = (tab.shown(), st.len());
                let total_a = counting(&ctx, Id::unique(("sb-total", tab.uid)), total);
                let shown_a = counting(&ctx, Id::unique(("sb-shown", tab.uid)), shown);
                let mut job = egui::text::LayoutJob::default();
                let part = tab.filtered() && shown != total;
                if part {
                    job.append(&fmt_int(shown_a), 0.0, tf(p.stat_filt, semibold(12.0)));
                    job.append(" / ", 0.0, tf(sepc, ui_font(12.0)));
                }
                job.append(&fmt_int(total_a), 0.0, tf(p.stat_total, semibold(12.0)));
                job.append(&format!(" {}  ·  ", crate::i18n::t(if total == 1 { "ligne" } else { "lignes" })), 0.0, tf(p.status_fg, ui_font(12.0)));
                job.append(&st.ncols.to_string(), 0.0, tf(p.txt_hi, semibold(12.0)));
                job.append(&format!(" {}", crate::i18n::t(if st.ncols == 1 { "colonne" } else { "colonnes" })), 0.0, tf(p.status_fg, ui_font(12.0)));
                let hidden = hidden_columns(tab);
                if hidden > 0 {
                    job.append(&format!(" ({})", tr!("{} masquées", fmt_int(hidden))), 0.0, tf(p.txt_dim, ui_font(12.0)));
                }
                ui.label(job).on_hover_text(tr!(
                    "{} · lu en {} ms{} · index {} · modifications {}",
                    fmt_size(st.base.size),
                    format!("{:.0}", st.base.load_time.as_secs_f64() * 1e3),
                    tab.view_time.map_or(String::new(), |v| format!(" · {}", tr!("vue en {} ms", format!("{:.0}", v.as_secs_f64() * 1e3)))),
                    fmt_size(st.base.heap_bytes() as u64),
                    fmt_size(st.edit_bytes() as u64),
                ));
                if part && total > 0 {
                    let share = ctx.animate_value_with_time(Id::unique(("sb-share", tab.uid)), shown as f32 / total as f32, 0.35);
                    let (g, _) = ui.allocate_exact_size(vec2(36.0, 4.0), Sense::hover());
                    ui.painter().rect_filled(g, 2.0, alpha(p.stat_filt, 0.18));
                    ui.painter().rect_filled(Rect::from_min_size(g.min, vec2((g.width() * share).max(2.0), g.height())), 2.0, p.stat_filt);
                }
                if let Some(c) = tab.grid.cursor {
                    let mut job = egui::text::LayoutJob::default();
                    job.append(&format!("{} ", crate::i18n::t("Ligne")), 0.0, tf(p.txt_dim, ui_font(12.0)));
                    job.append(&fmt_int(c.row + 1), 0.0, tf(p.status_fg, medium(12.0)));
                    job.append(&format!("  {} ", crate::i18n::t("Col.")), 0.0, tf(p.txt_dim, ui_font(12.0)));
                    job.append(&(c.col + 1).to_string(), 0.0, tf(p.status_fg, medium(12.0)));
                    ui.label(job);
                }
                if saving || tab.busy() {
                    spinner(ui, &p);
                }

                // Chips: irregular rows, quote errors.
                // Quote errors alone are said too (as the web's): an unclosed quote may swallow
                // the rest of the file into one field.
                if !st.base.odd.is_empty() || st.base.qerr > 0 {
                    let n = st.base.odd.len();
                    let on = tab.restrict.as_ref().is_some_and(|r| r.label == crate::i18n::t("Lignes irrégulières"));
                    let q = st.base.qerr as usize;
                    let qs = if q > 1 { tr!("{} erreurs de guillemets", fmt_int(q)) } else { tr!("{} erreur de guillemets", fmt_int(q)) };
                    let irr = if n > 1 { tr!("{} lignes irrégulières", fmt_int(n)) } else { tr!("{} ligne irrégulière", fmt_int(n)) };
                    let text = match (n, q) {
                        (0, _) => qs,
                        (_, 0) => irr,
                        _ => format!("{irr} · {qs}"),
                    };
                    let tip = if n == 0 { crate::i18n::t("Un guillemet ouvert dans un champ n'est pas fermé là où il devrait l'être : ce qui le suit, jusqu'au guillemet suivant, est lu comme un seul champ.") } else { crate::i18n::t("Les lignes dont le nombre de champs diffère de celui des titres. Cliquer pour n'afficher qu'elles.") };
                    let r = pill(ui, "irr", None, &text, false, if on { p.on_warn } else { p.warn }, if on { p.warn } else { alpha(p.warn_rgb, 0.08) }, alpha(p.warn_rgb, 0.45), 20.0)
                        .on_hover_text(tip);
                    if r.clicked() && n > 0 {
                        if on {
                            tab.restrict = None;
                            tab.refresh(&ctx);
                        } else {
                            let h = st.header as RowId;
                            let ids: Vec<RowId> = st.base.odd.iter().map(|&(r, _)| r).filter(|&r| r >= h).collect();
                            tab.restrict_to(crate::i18n::t("Lignes irrégulières"), ids, &ctx);
                        }
                    }
                }
                // A log (raw text): following it is offered here, as the web's pill.
                if crate::sheet::tools::tail::state(tab.uid).is_none() && st.base.dialect.lines && tab.path.is_some() {
                    if pill(ui, "follow-offer", None, crate::i18n::t("Suivre"), false, p.txt_mut, alpha(p.hi, 0.04), alpha(p.hi, 0.15), 20.0).on_hover_text(crate::i18n::t("Suivre la fin du fichier (tail -f) : les nouvelles lignes à mesure qu'elles sont écrites")).clicked() {
                        follow_toggle = true;
                    }
                }
                if let Some(f) = crate::sheet::tools::tail::state(tab.uid) {
                    let (text, fg, bg) = match f {
                        crate::sheet::tools::tail::Follow::On => (crate::i18n::t("Suivi en cours"), p.ok_txt, p.ok_rgb),
                        crate::sheet::tools::tail::Follow::Paused => (crate::i18n::t("Suivi : en pause"), p.warn, p.warn_rgb),
                        _ => (crate::i18n::t("Suivi : erreur"), p.danger_txt, p.danger),
                    };
                    if pill(ui, "follow", None, text, false, fg, alpha(bg, 0.12), alpha(bg, 0.4), 20.0).clicked() {
                        follow_toggle = true;
                    }
                }
                // Un gros fichier texte : ni coloration de l'éditeur, ni analyse, ni index.
                if big_text {
                    pill(ui, "big", None, crate::i18n::t("Gros fichier, analyse désactivée"), false, p.txt_mut, alpha(p.hi, 0.04), alpha(p.hi, 0.15), 20.0)
                        .on_hover_text(crate::i18n::t("Ouvert sans être chargé en entier : pas d'analyse, de linter, d'index ni d'historique local. Lecture, recherche, aller à la ligne et modification restent possibles."));
                }
                // Garbled accents: a chip, a click opens Clean up (as the web's).
                if tab.garbled(&ctx) {
                    let r = pill(ui, "moji", None, crate::i18n::t("⚠ Accents abîmés"), false, p.warn, alpha(p.warn_rgb, 0.12), alpha(p.warn_rgb, 0.4), 20.0).on_hover_text(crate::i18n::t("Ã© au lieu de é : cliquer pour réparer (Nettoyer)"));
                    if r.clicked() { open_clean = true; }
                }
                // Rows a tool marked (review, compare, schema, Insights): only them or all rows,
                // the tints kept; right-click drops the marks (as the web's ◆ chip).
                let marked = tab.marks.rows.len();
                if marked > 0 {
                    let label = if tab.marks_label.is_empty() { crate::i18n::t("lignes marquées").to_string() } else { tab.marks_label.clone() };
                    // Their view: named after them (with their count, from Insights).
                    let only = tab.restrict.as_ref().is_some_and(|r| r.label.eq_ignore_ascii_case(&label) || r.label.ends_with(&format!(" {label}")));
                    let text = format!("◆ {} {label}", fmt_int(marked));
                    let r = pill(ui, "marks", None, &text, false, if only { p.txt_strong } else { p.accent_2 }, if only { alpha(p.prim, 0.3) } else { alpha(p.prim, 0.08) }, alpha(p.prim, 0.45), 20.0)
                        .on_hover_text(tr!("Clic : {} · clic droit : retirer les marques", if only { crate::i18n::t("de nouveau toutes les lignes, teintes conservées") } else { crate::i18n::t("seulement ces lignes") }));
                    if r.clicked() {
                        if only {
                            tab.restrict = None;
                            tab.refresh(&ctx);
                        } else if let Some(st) = tab.st().cloned() {
                            let ids: Vec<RowId> = st.in_order(&tab.marks.rows);
                            let l = if tab.marks_label.is_empty() { crate::i18n::t("Lignes marquées").to_string() } else { tab.marks_label.clone() };
                            tab.restrict_to(l, ids, &ctx);
                        }
                    }
                    if r.secondary_clicked() {
                        if only { tab.restrict = None; }
                        drop_marks(tab);
                        tab.refresh(&ctx);
                    }
                }
                // The start row (Ctrl+B): a click shows it, the cursor left where it is; right-click removes it.
                if let Some(text) = crate::sheet::tools::range::status(tab) {
                    let r = pill(ui, "start-row", None, &text, false, p.accent_2, alpha(p.accent, 0.08), alpha(p.accent, 0.45), 20.0)
                        .on_hover_text(crate::i18n::t("Clic : aller à la ligne de départ · clic droit : la retirer · Ctrl-Maj-B : sélectionner d'elle jusqu'au curseur"));
                    if r.clicked() { if let Err(e) = crate::sheet::tools::range::show_mark(tab) { tab.grid.notice = Some(e); } }
                    if r.secondary_clicked() { tab.grid.mark = None; }
                }
                if let Some((text, on, tip)) = crate::sheet::tools::dupes::chip(tab) {
                    let r = pill(ui, "dups", None, &text, false, if on { p.txt_strong } else { p.violet_txt }, if on { alpha(p.violet, 0.3) } else { alpha(p.violet, 0.08) }, alpha(p.violet, 0.45), 20.0).on_hover_text(tip);
                    if r.clicked() {
                        crate::sheet::tools::dupes::toggle_view(tab, &ctx);
                    }
                    if r.secondary_clicked() {
                        crate::sheet::tools::dupes::clear(tab, &ctx);
                    }
                }
                if toggle_header {
                    if let Some(t) = &mut tab.table {
                        t.set_header(!st.header);
                    }
                    tab.after_edit(true, &ctx);
                }
                if let Some(e) = toggle_eol {
                    if let Some(t) = &mut tab.table { t.set_eol(e); }
                    tab.after_edit(false, &ctx);
                    tab.grid.notice = Some(tr!("Fins de ligne réglées sur {} — écrites au prochain enregistrement.", if e == b"\r\n" { "CRLF" } else { "LF" }));
                }
                if reopen.0.is_some() || reopen.1.is_some() {
                    if tab.dirty() { reread_ask = Some(reopen); } else { tab.reopen_with(reopen.0, reopen.1, &ctx); }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(msg).truncate());
                });
            });
        });
    });
    if let Some(d) = density_pick {
        app.m.set_density(d);
    }
    if open_clean {
        if let Some(c) = tools::commands().iter().find(|c| c.name == "Clean up…") {
            app.run_command(c.run, &ctx);
        }
    }
    if let Some((enc, delim)) = reread_ask {
        app.dialog = Some(Dialog::Reread { enc, delim });
    }
    if follow_toggle {
        app.run_command(
            |cx| {
                if let Some(t) = crate::sheet::tools::tail::toggle(cx) {
                    cx.out.push(tools::Cmd::Tool(t))
                }
            },
            &ctx,
        );
    }
}


// ---------------------------------------------------------------- toasts

/// A toast's kind, read from its words (the app passes plain text).
fn toast_kind(text: &str, p: &Colors) -> (Color32, Icon) {
    let t = text.to_lowercase();
    // Les mots de la phrase disent sa couleur, en anglais, en français et en espagnol.
    if ["could not", "cannot", "can't", "error", "failed", "invalid", "impossible", "erreur", "échec", "échoué", "invalide", "no se pudo", "no se puede", "fall", "inválid"].iter().any(|w| t.contains(w)) {
        (p.danger, Icon::Warning)
    } else if ["deleted", "removed", "supprimé", "retiré", "eliminad", "quitad"].iter().any(|w| t.contains(w)) {
        (p.danger, Icon::ToastDanger)
    } else if ["warning", "nothing", "no ", "skipped", "irregular", "written in utf-8", "attention", "rien", "aucun", "ignoré", "irrégul", "aviso", "nada", "ningún", "ninguna", "omitid"].iter().any(|w| t.starts_with(w) || t.contains(&format!(" {w}"))) {
        (p.warn, Icon::ToastWarn)
    } else if ["saved", "written", "copied", "done", "added", "created", "replaced", "merged", "split", "filled", "enregistré", "écrit", "copié", "fait", "ajouté", "créé", "remplacé", "fusionné", "scindé", "découpé", "rempli", "guardad", "escrit", "copiad", "hecho", "añadid", "cread", "reemplazad", "combinad", "dividid", "rellenad"].iter().any(|w| t.contains(w)) {
        (p.ok, Icon::ToastOk)
    } else {
        (p.prim, Icon::ToastInfo)
    }
}

/// Toasts, bottom right above the status bar, newest at the bottom: each rises 12 px with a
/// slight overshoot as it fades in (260 ms), slides 24 px right as it fades out (200 ms), and
/// the others glide to make room. Also runs the menus' and windows' pop (`widgets::motion`):
/// this is drawn last in the frame.
pub fn toasts(app: &mut App, ctx: &egui::Context) {
    crate::sheet::widgets::motion(ctx);
    let now = ctx.input(|i| i.time);
    let born_id = Id::unique("toast-born");
    let gone_id = Id::unique("toast-dismissed");
    let key = |t: &crate::sheet::app::Toast| t.id.to_string();
    // Dismissed by their ×: they leave as when their time is up.
    let mut gone = ctx.data(|d| d.get_temp::<Born>(gone_id)).unwrap_or_default();
    app.toasts.retain(|t| t.until > now && gone.0.get(&key(t)).is_none_or(|&d| now < d + 0.2));
    gone.0.retain(|k, _| app.toasts.iter().any(|t| key(t) == *k));
    if app.toasts.is_empty() {
        ctx.data_mut(|d| {
            d.remove::<Born>(born_id);
            d.remove::<Born>(gone_id);
        });
        return;
    }
    let p = app.p.clone();
    let reduced = crate::sheet::widgets::reduced_motion(ctx);
    let mut born = ctx.data(|d| d.get_temp::<Born>(born_id)).unwrap_or_default();
    born.0.retain(|k, _| app.toasts.iter().any(|t| key(t) == *k));
    let screen = ctx.content_rect();
    let mut y = screen.max.y - 48.0;
    let mut moving = false;
    let mut wake = f64::INFINITY;
    let mut dismiss = None;
    let mut undo = None;
    let mut hold = Vec::new();
    for (k, t) in app.toasts.iter().enumerate().rev() {
        let t0 = *born.0.entry(key(t)).or_insert(now);
        let tin = if reduced { 1.0 } else { (((now - t0) / 0.26) as f32).clamp(0.0, 1.0) };
        let out_at = gone.0.get(&key(t)).copied().unwrap_or(t.until - 0.2).min(t.until - 0.2);
        let tout = if reduced { 0.0 } else { (((now - out_at) / 0.2) as f32).clamp(0.0, 1.0) };
        wake = wake.min(out_at - now);
        let g = ctx.fonts_mut(|f| f.layout(t.text.clone(), ui_font(13.0), p.txt_hi, 400.0));
        let h = (g.size().y + 20.0).max(40.0);
        let uw = if t.undo.is_some() { 58.0 } else { 0.0 };
        let w = (g.size().x + 12.0 + 16.0 + 10.0 + 10.0 + 20.0 + 8.0 + uw).clamp(260.0, 440.0 + uw).round();
        // The stack glides when a toast comes or goes.
        let ty = ctx.animate_value_with_time(Id::unique(("toast-y", key(t))), y, if reduced { 0.0 } else { 0.2 });
        moving |= tin < 1.0 || tout > 0.0 || (ty - y).abs() > 0.1;
        let dy = 12.0 * (1.0 - egui::emath::easing::back_out(tin));
        let dx = 24.0 * egui::emath::easing::cubic_in(tout);
        let a = egui::emath::easing::quadratic_out(tin) * (1.0 - tout);
        let r = Rect::from_min_size(pos2(screen.max.x - 16.0 - w + dx, ty - h + dy), vec2(w, h));
        let (kc, icon) = toast_kind(&t.text, &p);
        egui::Area::new(Id::unique(("toast", key(t)))).fixed_pos(r.min).order(egui::Order::Tooltip).fade_in(false).show(ctx, |ui| {
            ui.multiply_opacity(a);
            // Sized by what it holds: an empty area would stay in egui's invisible sizing pass.
            let (r, body) = ui.allocate_exact_size(r.size(), Sense::hover());
            // Read while hovered: it stays, and leaves 2.5 s after the pointer does.
            if body.hovered() && tout <= 0.0 { hold.push(k); }
            let pt = ui.painter();
            pt.add(egui::Shadow { offset: [0, 12], blur: 32, spread: 0, color: Color32::from_black_alpha(if crate::sheet::widgets::is_dark(&p) { 115 } else { 40 }) }.as_shape(r, 9));
            // The 3 px left border in the kind's colour, following the corner's curve.
            pt.rect_filled(r, 9.0, kc);
            pt.rect_filled(Rect::from_min_max(pos2(r.min.x + 3.0, r.min.y), r.max), CornerRadius { nw: 7, sw: 7, ne: 9, se: 9 }, p.surf);
            pt.rect_stroke(r, 9.0, Stroke::new(1.0, p.brd), StrokeKind::Inside);
            icons::paint(pt, icon, Rect::from_min_size(pos2(r.min.x + 12.0, snap(ctx, r.center().y - 8.0)), vec2(16.0, 16.0)), kc);
            pt.galley(pos2(r.min.x + 12.0 + 16.0 + 10.0, snap(ctx, r.center().y - g.size().y / 2.0)), g, p.txt_hi);
            let xr = Rect::from_center_size(pos2(r.max.x - 10.0 - 10.0, r.center().y), vec2(20.0, 20.0));
            let xresp = ui.interact(xr, Id::unique(("toast-x", k)), Sense::click());
            let xh = ease(ctx, xresp.id, xresp.hovered());
            if xh > 0.0 {
                ui.painter().rect_filled(xr, 5.0, p.surf_2.gamma_multiply(xh));
            }
            icons::cross(ui.painter(), xr.shrink(5.0), 2.0, mix(p.txt_hi, p.txt_dim, xh));
            if t.undo.is_some() {
                // Undo: a small outline button before the ×.
                let ur = Rect::from_min_max(pos2(xr.min.x - 8.0 - 50.0, r.center().y - 12.0), pos2(xr.min.x - 8.0, r.center().y + 12.0));
                let uresp = ui.interact(ur, Id::unique(("toast-undo", key(t))), Sense::click());
                let uh = ease(ctx, uresp.id, uresp.hovered());
                ui.painter().rect(ur, 6.0, mix(p.surf, p.surf_2, uh), Stroke::new(1.0, mix(p.brd_2, p.prim, uh)), StrokeKind::Inside);
                ui.painter().text(ur.center(), egui::Align2::CENTER_CENTER, crate::i18n::t("Annuler"), ui_font(12.5), mix(p.accent_2, p.txt_hi, uh));
                if uresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    undo = Some(k);
                }
            }
            if xresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                dismiss = Some(k);
            }
        });
        y -= h + 8.0;
    }
    ctx.data_mut(|d| d.insert_temp(born_id, born));
    for k in hold {
        let t = &mut app.toasts[k];
        t.until = t.until.max(now + 2.5);
    }
    // Undo once: the toast leaves as by its ×, its button no longer answers.
    let undo = undo.filter(|&k| !gone.0.contains_key(&key(&app.toasts[k]))).and_then(|k| {
        gone.0.insert(key(&app.toasts[k]), now);
        app.toasts[k].undo
    });
    if let Some(k) = dismiss {
        gone.0.entry(key(&app.toasts[k])).or_insert(now);
    }
    ctx.data_mut(|d| d.insert_temp(gone_id, gone));
    if let Some(u) = undo { app.undo_from_toast(u, ctx); }
    if moving || dismiss.is_some() || undo.is_some() {
        ctx.request_repaint();
    } else {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(wake.max(0.0)));
    }
}

