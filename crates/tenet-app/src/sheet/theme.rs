//! Les couleurs et les mesures de la grille de données : une variable de couleur par champ de
//! `Palette`, résolue une fois (les mélanges calculés ici, jamais au dessin), accordée à Tenet :
//! ses fonds, textes et accent (Graphite), les couleurs de Tokyo Night pour les types et la syntaxe.

use eframe::egui;
use egui::epaint::{Margin, Shadow, Stroke};
use egui::Color32;
use std::sync::LazyLock;

/// `c` at opacity `a` (CSS `rgba(r, g, b, a)`, or `color-mix(c a, transparent)`).
pub fn alpha(c: Color32, a: f32) -> Color32 {
    let [r, g, b, _] = c.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(r, g, b, (a * 255.0).round() as u8)
}

/// CSS `color-mix(in srgb, a p, b)`: `p` of `a`, the rest of `b`, both opaque.
pub fn mix(a: Color32, b: Color32, p: f32) -> Color32 {
    let (a, b) = (a.to_srgba_unmultiplied(), b.to_srgba_unmultiplied());
    let m = |i: usize| (a[i] as f32 * p + b[i] as f32 * (1.0 - p)).round() as u8;
    Color32::from_rgb(m(0), m(1), m(2))
}

const fn h(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Palette {
    // Backgrounds, darkest to lightest on the dark themes.
    pub bg: Color32,
    pub bg_deep: Color32,
    pub surf: Color32,
    pub surf_2: Color32,
    pub surf_3: Color32,
    pub bar_2: Color32,
    /// A button joined to a field (the ƒx before the search box).
    pub addon_bg: Color32,
    pub brd: Color32,
    pub brd_2: Color32,
    pub scroll: Color32,
    // Text, strongest to faintest: strong > hi > txt > mut > sub > dim > faint.
    pub txt: Color32,
    pub txt_hi: Color32,
    pub txt_strong: Color32,
    pub txt_mut: Color32,
    pub txt_sub: Color32,
    pub txt_dim: Color32,
    pub txt_faint: Color32,
    pub tip_bg: Color32,
    pub tip_fg: Color32,
    pub tip_brd: Color32,
    pub prim: Color32,
    pub prim_hover: Color32,
    pub on_prim: Color32,
    /// `--accent-rgb`: the tints of selection, hover, active row.
    pub accent: Color32,
    pub accent_2: Color32,
    pub warn: Color32,
    pub warn_hover: Color32,
    /// `--warn-rgb`: not always `warn` (GitHub Light's is lighter).
    pub warn_rgb: Color32,
    pub on_warn: Color32,
    pub mark_txt: Color32,
    pub danger: Color32,
    pub danger_hover: Color32,
    pub danger_txt: Color32,
    pub on_danger: Color32,
    pub ok: Color32,
    /// `--ok-rgb`: darker than `ok` on GitHub Dark.
    pub ok_rgb: Color32,
    pub ok_txt: Color32,
    pub ok_subtle: Color32,
    pub ok_border_subtle: Color32,
    pub ok_emph: Color32,
    pub danger_subtle: Color32,
    pub danger_border_subtle: Color32,
    pub danger_emph: Color32,
    pub diff_txt: Color32,
    pub orange: Color32,
    pub orange_txt: Color32,
    pub violet: Color32,
    pub violet_txt: Color32,
    pub cyan: Color32,
    pub cyan_txt: Color32,
    pub pink: Color32,
    pub pink_txt: Color32,
    pub gray: Color32,
    pub gray_hi: Color32,
    /// The overlay colour (white on dark themes, near black on light ones).
    pub hi: Color32,
    pub menu_bg_hover: Color32,
    /// The status bar: a vertical gradient from `status_a` to `status_b`.
    pub status_a: Color32,
    pub status_b: Color32,
    pub status_brd: Color32,
    pub status_sep: Color32,
    pub status_fg: Color32,
    pub stat_filt: Color32,
    pub stat_total: Color32,
    /// Rows of an odd record id: the editor's background.
    pub row_bg: Color32,
    /// Rows of an even record id: the stripe, a slight lift of the editor's background.
    pub row_alt: Color32,
    // Syntax colours of the raw text mode.
    pub sy_kw: Color32,
    pub sy_ctl: Color32,
    pub sy_str: Color32,
    pub sy_num: Color32,
    pub sy_com: Color32,
    pub sy_fn: Color32,
    pub sy_type: Color32,
    pub sy_var: Color32,
    pub sy_prop: Color32,
    pub sy_re: Color32,
    pub sy_tag: Color32,
    pub sy_attr: Color32,
    pub sy_esc: Color32,
    pub sy_const: Color32,
    pub sy_err: Color32,
    pub sy_wrn: Color32,
    pub sy_inf: Color32,
    pub sy_dbg: Color32,

    // ---- Derived (computed by `derived()`): the mixes app.css makes ----
    /// Hovered row, opaque: 7 % accent into `row_bg` / `row_alt`.
    pub row_hover_bg: Color32,
    pub row_hover_alt: Color32,
    /// The active cell's row: the editor's text selection (`theme::selection`).
    pub row_cur_bg: Color32,
    pub row_cur_alt: Color32,
    /// Selected cells, opaque: the editor's selection.
    pub sel_fill: Color32,
    /// Selected cells of a frozen column, opaque: the editor's selection.
    pub sel_frz_bg: Color32,
    pub sel_frz_alt: Color32,
    /// The row numbers' gutter, as the editor's: its background, its numbers, the active one's.
    pub gutter_bg: Color32,
    pub gutter_num: Color32,
    pub gutter_num_hi: Color32,
    /// The active cell's 2 px inset frame, the fill handle: the editor's selection outline.
    pub cursor: Color32,
    /// Fill-drag preview: accent .08, its 1 px frame accent .6.
    pub fill_preview: Color32,
    pub fill_preview_brd: Color32,
    /// Marked cells (review, compare): warn .16; a cell just edited flashes at .38.
    pub mark_fill: Color32,
    pub flash_fill: Color32,
    /// Highlight of a filter's match in a cell (`mark`): warn .25 under `mark_txt`; a find's: ok .3.
    pub match_bg: Color32,
    pub find_bg: Color32,
    /// The rule after the last frozen column, the line between groups of a sorted view.
    pub frz_rule: Color32,
    pub group_line: Color32,
    /// Numbers and dates in the grid (type colours on).
    pub num_txt: Color32,
    pub date_txt: Color32,
    /// Category pills, in the column chart's ribbon order; `pill_other` for the rest.
    pub pill: [Color32; 5],
    pub pill_other: Color32,
    /// The column chart band: a vertical gradient `surf` → `spk_bottom`.
    pub spk_bottom: Color32,
    /// Chart gauge: filled, empty; ribbon: other values, empty cells.
    pub gauge_fill: Color32,
    pub gauge_empty: Color32,
    pub ribbon_other: Color32,
    pub ribbon_empty: Color32,
    /// Scroll strip thumb: fill and 1 px frame, then on hover / drag.
    pub thumb: Color32,
    pub thumb_brd: Color32,
    pub thumb_hot: Color32,
    pub thumb_hot_brd: Color32,
    /// Focus ring around a field (4 px outside its border), and the lighter 3 px one of small fields.
    pub focus_ring: Color32,
    pub focus_ring_sm: Color32,
    /// Filter chips: prim .12 fill, .4 border.
    pub chip_bg: Color32,
    pub chip_brd: Color32,
    /// Tooltip box: `tip_bg` at .72, frame `tip_brd` at .7.
    pub tip_fill: Color32,
    pub tip_stroke: Color32,
    /// The accent of the "ignore accents" toggle while off.
    pub tgl_acc_off: Color32,
    /// Dim layer behind dialogs: `bg_deep` at .45.
    pub backdrop: Color32,
}

impl Palette {
    /// The colours app.css mixes from the base ones.
    fn derived(mut self, selection: &str) -> Self {
        let a = self.accent;
        // La sélection de texte de l'éditeur (`editor::SelStyle`) : son fond, opaque, pour la
        // ligne courante et les cellules choisies ; son contour pour la cellule active.
        let (sel, _, _) = crate::theme::selection_colors(selection);
        self.row_hover_bg = mix(a, self.row_bg, 0.07);
        self.row_hover_alt = mix(a, self.row_alt, 0.07);
        self.row_cur_bg = sel;
        self.row_cur_alt = sel;
        self.sel_fill = sel;
        self.sel_frz_bg = sel;
        self.sel_frz_alt = sel;
        // La gouttière : sur le fond de l'éditeur, des numéros plus lisibles que les siens.
        self.gutter_bg = crate::theme::EDITOR_BG;
        self.gutter_num = crate::theme::MUTED;
        self.gutter_num_hi = crate::theme::TEXT;
        self.cursor = crate::theme::selection_stroke(selection);
        self.fill_preview = alpha(a, 0.08);
        self.fill_preview_brd = alpha(a, 0.6);
        self.mark_fill = alpha(self.warn_rgb, 0.16);
        self.flash_fill = alpha(self.warn_rgb, 0.38);
        self.match_bg = alpha(self.warn_rgb, 0.25);
        self.find_bg = alpha(self.ok_rgb, 0.3);
        self.frz_rule = alpha(a, 0.6);
        self.group_line = alpha(a, 0.55);
        self.num_txt = self.cyan_txt;
        self.date_txt = self.violet_txt;
        self.pill = [self.accent_2, self.pink_txt, self.orange_txt, self.ok_txt, self.warn];
        self.pill_other = self.gray_hi;
        self.spk_bottom = mix(self.surf, self.bg, 0.55);
        self.gauge_fill = alpha(self.ok_rgb, 0.45);
        self.gauge_empty = alpha(self.gray, 0.22);
        self.ribbon_other = alpha(self.gray, 0.42);
        self.ribbon_empty = alpha(self.gray, 0.16);
        self.thumb = alpha(self.gray, 0.28);
        self.thumb_brd = alpha(self.hi, 0.18);
        self.thumb_hot = alpha(a, 0.35);
        self.thumb_hot_brd = alpha(a, 0.7);
        self.focus_ring = alpha(self.prim, 0.25);
        self.focus_ring_sm = alpha(self.prim, 0.22);
        self.chip_bg = alpha(self.prim, 0.12);
        self.chip_brd = alpha(self.prim, 0.4);
        self.tip_fill = alpha(self.tip_bg, 0.72);
        self.tip_stroke = alpha(self.tip_brd, 0.7);
        self.tgl_acc_off = mix(self.danger_txt, self.txt_dim, 0.45);
        self.backdrop = alpha(self.bg_deep, 0.45);
        self
    }

    /// A row's background: `even` is the record id's parity (not the view's), as the web app stripes.
    pub fn row_fill(&self, even: bool, hovered: bool, current: bool) -> Color32 {
        match (current, hovered, even) {
            (true, _, true) => self.row_cur_alt,
            (true, _, false) => self.row_cur_bg,
            (false, true, true) => self.row_hover_alt,
            (false, true, false) => self.row_hover_bg,
            (false, false, true) => self.row_alt,
            (false, false, false) => self.row_bg,
        }
    }

    /// A pill's text colour and fill (the fill is its colour at .17).
    pub fn pill_colors(&self, slot: Option<usize>) -> (Color32, Color32) {
        let c = slot.and_then(|i| self.pill.get(i).copied()).unwrap_or(self.pill_other);
        (c, alpha(c, 0.17))
    }
}


/// La palette de la grille, pour l'apparence de sélection en cours de l'éditeur (une par
/// apparence, faites une fois : les cellules choisies ont le fond et le contour de la sélection
/// de texte).
pub fn palette() -> &'static Palette {
    static P: LazyLock<Vec<Palette>> = LazyLock::new(|| crate::theme::SELECTION_STYLES.iter().map(|s| build(s)).collect());
    &P[crate::theme::selection_style().min(P.len() - 1)]
}

fn build(selection: &str) -> Palette {
        use crate::theme as t;
        Palette {
            bg: t::EDITOR_BG, bg_deep: t::BG, surf: t::SOLID, surf_2: t::RAISE,
            surf_3: t::RAISE_2, bar_2: t::SOLID, brd: t::BORDER,
            brd_2: t::BORDER_STRONG, scroll: t::BORDER_STRONG, txt: h(0xc0caf5), txt_hi: t::TEXT,
            txt_strong: h(0xffffff), txt_mut: t::MUTED, txt_sub: h(0x7d8090), txt_dim: t::FAINT,
            txt_faint: h(0x4a4d56), tip_bg: h(0x0c0d11), tip_fg: t::TEXT, tip_brd: t::BORDER_STRONG,
            prim: t::ACCENT_FILL, prim_hover: t::ACCENT, on_prim: h(0xffffff), accent_2: t::ACCENT_TEXT,
            warn: t::WARNING, warn_hover: h(0xd6a25a), on_warn: h(0x101014), mark_txt: h(0xe0af68),
            danger: t::DANGER, danger_hover: h(0xff8ea2), danger_txt: t::DANGER, on_danger: h(0x101014),
            ok: t::SUCCESS, ok_txt: h(0x9ece6a), ok_subtle: h(0x051b11), ok_border_subtle: h(0x0f5132),
            ok_emph: h(0x75b798), danger_subtle: h(0x2c0b0e), danger_border_subtle: h(0x842029), danger_emph: h(0xea868f),
            diff_txt: h(0xea868f), orange: h(0xff9e64), orange_txt: h(0xff9e64), violet_txt: h(0xbb9af7),
            cyan_txt: h(0x7dcfff), pink_txt: h(0xff75b5), menu_bg_hover: t::RAISE_2,
            status_a: t::SOLID, status_b: t::SOLID, status_brd: t::BORDER,
            status_sep: t::BORDER_STRONG, status_fg: t::MUTED, stat_filt: h(0xff9e64), stat_total: h(0x9ece6a),
            row_alt: t::mix(t::EDITOR_BG, t::TEXT, 0.07), sy_kw: h(0x9d7cd8),
            sy_ctl: h(0xbb9af7), sy_str: h(0x9ece6a), sy_num: h(0xff9e64), sy_com: h(0x565f89),
            sy_fn: h(0x7aa2f7), sy_type: h(0x2ac3de), sy_var: h(0xe0af68), sy_prop: h(0x73daca),
            sy_re: h(0xb4f9f8), sy_tag: h(0xf7768e), sy_attr: h(0xbb9af7), sy_esc: h(0x89ddff),
            sy_const: h(0xff9e64), sy_err: h(0xf7768e), sy_wrn: h(0xe0af68), sy_inf: h(0x7aa2f7),
            sy_dbg: h(0x565f89), accent: t::ACCENT, warn_rgb: h(0xe0af68), ok_rgb: h(0x9ece6a),
            violet: h(0xbb9af7), cyan: h(0x7dcfff), pink: h(0xff75b5), gray: h(0x565f89),
            gray_hi: h(0xa9b1d6), hi: h(0xc0caf5), row_bg: t::EDITOR_BG, addon_bg: t::FIELD,
            ..Default::default()
        }
        .derived(selection)
}


/// Every size the grid and the chrome need, in logical px (CSS px = egui points),
/// read from app.css. Heights include the 1 px rule that closes a band.
#[derive(Clone, Debug, PartialEq)]
pub struct Metrics {
    // ---- Grid ----
    /// A data row, its 1 px bottom rule included.
    pub row_h: f32,
    /// The titles' line: 32 + 1 (its rule only when no chart follows).
    pub header_h: f32,
    /// The column charts under the titles, one block with them (68 tall together): 34 + 1 (hidden: 0).
    pub spk_h: f32,
    /// The row-number gutter: 70 + 2 × 10 padding + its 2 px `prim` rule on the right.
    pub gutter_w: f32,
    pub gutter_rule_w: f32,
    /// Horizontal padding of a cell (also the title's), each side.
    pub cell_pad_x: f32,
    /// A column's automatic width: its widest value of the first 80 rows + 21, clamped to these;
    /// fitted on demand (double-click on the resize handle) up to `col_fit_max`.
    pub col_min_w: f32,
    pub col_auto_max: f32,
    pub col_fit_max: f32,
    /// The resize handle at a title's right edge.
    pub resize_w: f32,
    /// The ▾ panel button at a title's right: 20 px square, 7 px from the edge; the title text stops 26 px before the edge.
    pub col_menu: f32,
    pub col_title_pad_r: f32,
    /// Type icon before a title (Aa, #, calendar): 16 px tall, min 16 wide, 7 px gap after.
    pub type_icon: f32,
    /// Column chart box: 27 px tall, padding 1 top / 7 bottom / 10 sides.
    pub spk_box_h: f32,
    /// Gauge / ribbon at the box's bottom: 4 px, radius 2; the curve stops 3 px above it.
    pub spk_gauge_h: f32,
    /// Category dot: 7 px across, 6 px before its text.
    pub dot_d: f32,
    /// The scroll strips over the scrollbars (vertical width, horizontal height).
    pub strip_w: f32,
    // ---- Chrome ----
    /// The top band (menu, tabs, search, Save): 46 px including its bottom rule, padding 0 12, gap 8.
    pub band_h: f32,
    pub band_pad_x: f32,
    pub band_gap: f32,
    pub tab_h: f32,
    pub tab_max_w: f32,
    /// The filter chips' bar, shown while a filter is in force: 34 px including its bottom rule.
    pub chips_h: f32,
    /// The column inspector, docked at the right.
    pub inspector_w: f32,
    /// Status bar: 36 px including its top rule, padding 0 12 0 18, gap 14.
    pub status_h: f32,
    /// Buttons (`.btn`): padding 6 × 14 → 30 px tall; fields (`.bs-input`, 14 px text): padding 6 × 12 → 31 px.
    pub btn_h: f32,
    pub btn_pad_x: f32,
    pub input_h: f32,
    pub input_pad_x: f32,
    pub search_w: f32,
    pub search_expr_w: f32,
    /// Filter chip: 26 px with its border, radius 12; status bar pill: 22 px, radius 11.
    pub chip_h: f32,
    pub sb_pill_h: f32,
    /// Native scrollbars elsewhere: 12 px, the thumb 6 px inside a 3 px transparent border.
    pub scrollbar_w: f32,
    // ---- Radii ----
    pub r_btn: u8,
    pub r_input: u8,
    pub r_menu: u8,
    pub r_dialog: u8,
    pub r_tip: u8,
    pub r_tab: u8,
    pub r_menu_item: u8,
    // ---- Fonts (px) ----
    /// The cells, in the monospace font.
    pub font_grid: f32,
    /// The chrome: buttons, menus, dialogs' body.
    pub font_ui: f32,
    /// Titles of the grid (weight 600), tabs.
    pub font_header: f32,
    /// Status bar, filter boxes, chips, field labels.
    pub font_small: f32,
    /// Tooltips, pills, chart labels, menu shortcuts.
    pub font_tip: f32,
    /// Column numbers, tab meta, menu section heads.
    pub font_tiny: f32,
    /// Scroll strip labels (weight 600).
    pub font_micro: f32,
    /// A dialog's message (weight 600).
    pub font_title: f32,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            row_h: 32.0,
            header_h: 33.0,
            spk_h: 35.0,
            gutter_w: 92.0,
            gutter_rule_w: 2.0,
            cell_pad_x: 10.0,
            col_min_w: 60.0,
            col_auto_max: 480.0,
            col_fit_max: 900.0,
            resize_w: 5.0,
            col_menu: 20.0,
            col_title_pad_r: 26.0,
            type_icon: 16.0,
            spk_box_h: 27.0,
            spk_gauge_h: 4.0,
            dot_d: 7.0,
            strip_w: 24.0,
            band_h: 52.0,
            band_pad_x: 14.0,
            band_gap: 10.0,
            tab_h: 32.0,
            tab_max_w: 250.0,
            chips_h: 34.0,
            inspector_w: 320.0,
            status_h: 36.0,
            btn_h: 30.0,
            btn_pad_x: 14.0,
            input_h: 31.0,
            input_pad_x: 12.0,
            search_w: 260.0,
            search_expr_w: 340.0,
            chip_h: 26.0,
            sb_pill_h: 22.0,
            scrollbar_w: 12.0,
            r_btn: 6,
            r_input: 6,
            r_menu: 8,
            r_dialog: 10,
            r_tip: 5,
            r_tab: 7,
            r_menu_item: 5,
            font_grid: 13.0,
            font_ui: 13.0,
            font_header: 12.5,
            font_small: 12.0,
            font_tip: 11.5,
            font_tiny: 11.0,
            font_micro: 9.0,
            font_title: 14.5,
        }
    }
}

fn shadow(y: i8, blur: u8, a: f32) -> Shadow {
    Shadow { offset: [0, y], blur, spread: 0, color: Color32::from_black_alpha((a * 255.0) as u8) }
}


/// A menu or context menu (`.dd-menu`): `surf`, 1 px `brd`, radius 8, padding 6, shadow 0 10 30 / .5.
pub fn menu_frame(p: &Palette, m: &Metrics) -> egui::Frame {
    egui::Frame::new()
        .fill(p.surf)
        .stroke(Stroke::new(1.0, p.brd))
        .corner_radius(m.r_menu)
        .inner_margin(6)
        .shadow(shadow(10, 30, 0.5))
}

/// A dialog (`#dlg`, `.modal-box`): `surf`, 1 px `brd`, radius 10, padding 22 / 18 at the bottom.
pub fn dialog_frame(p: &Palette, m: &Metrics) -> egui::Frame {
    egui::Frame::new()
        .fill(p.surf)
        .stroke(Stroke::new(1.0, p.brd))
        .corner_radius(m.r_dialog)
        .inner_margin(Margin { left: 22, right: 22, top: 22, bottom: 18 })
        .shadow(shadow(18, 50, 0.55))
}

/// A tooltip (`#tip`): `tip_bg` at .72 (the web blurs what is under it), `tip_brd` at .7, radius 5, padding 4 × 8.
pub fn tooltip_frame(p: &Palette, m: &Metrics) -> egui::Frame {
    egui::Frame::new()
        .fill(p.tip_fill)
        .stroke(Stroke::new(1.0, p.tip_stroke))
        .corner_radius(m.r_tip)
        .inner_margin(Margin::symmetric(8, 4))
        .shadow(shadow(4, 14, 0.35))
}


#[cfg(test)]
mod tests {
    use crate::theme as t;

    /// Les cellules choisies et la ligne courante ont le fond de la sélection de texte de
    /// l'éditeur (son apparence en cours), la cellule active son contour ; la gouttière des
    /// numéros lisibles ; la rayure se voit.
    #[test]
    fn the_grid_takes_the_editor_selection() {
        for style in t::SELECTION_STYLES {
            let p = super::build(style);
            let (fill, _, _) = t::selection_colors(style);
            assert_eq!((p.sel_fill, p.row_cur_bg, p.sel_frz_bg), (fill, fill, fill), "{style}");
            assert_eq!(p.sel_fill.a(), 255, "opaque : {style}");
            assert_eq!(p.cursor, t::selection_stroke(style));
            assert_ne!(p.cursor, fill, "{style}");
        }
        // (La palette en cours suit l'apparence que l'éditeur pose à chaque image : les tests de
        // l'application tournent en parallèle, elle n'est pas lue ici.)
        let p = super::build("outline");
        assert_eq!((p.gutter_num, p.gutter_num_hi), (t::MUTED, t::TEXT));
        let gap = |a: egui::Color32, b: egui::Color32| (a.r() as i32 - b.r() as i32).abs() + (a.g() as i32 - b.g() as i32).abs() + (a.b() as i32 - b.b() as i32).abs();
        assert!(gap(p.row_alt, p.row_bg) >= 30, "rayure trop pâle : {:?} / {:?}", p.row_alt, p.row_bg);
    }
}
