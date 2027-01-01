//! Sélection de texte dans les vues en lecture seule (comparaison, version passée, ancien code
//! d'un bloc git) : glisser, double-clic (mot), triple-clic (ligne), Maj-clic, Ctrl-A, Ctrl-C et
//! clic droit. Une vue met ses lignes en page avec `lay` et rend celles qu'elle a dessinées à
//! `TextSel::mouse`, qui retrouve le caractère sous la souris.

use egui::text::CCursor;
use egui::{Color32, Key, Modifiers, Painter, Pos2, Rect, Response, Ui, pos2, vec2};
use tenet_core::Highlight;
use tenet_core::wrap::Breaks;

use crate::commands::Cmd;
use crate::editor::{LONG_LINE, LaidLine, LineExtras, Metrics, clip_spans, from_display, is_word_char, layout_line_ex, line_window, to_display};
use crate::{theme, widgets};

/// Un endroit du texte : ligne, colonne (en caractères).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct At {
    pub line: usize,
    pub col: usize,
}

/// Le texte d'une ligne ; None : une ligne que la sélection saute.
pub type Line<'a> = &'a dyn Fn(usize) -> Option<&'a str>;

#[derive(Clone, Default)]
pub struct TextSel {
    /// Ce qu'a pris le premier clic (un point, un mot ou une ligne) et ce qui est sous la souris.
    anchor: (At, At),
    head: (At, At),
    held: bool,
    clicks: u8,
    last: Option<(f64, Pos2)>,
}

impl TextSel {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn range(&self) -> Option<(At, At)> {
        let (a, z) = (self.anchor.0.min(self.head.0), self.anchor.1.max(self.head.1));
        (a < z).then_some((a, z))
    }

    pub fn select_all(&mut self, total: usize, line: Line) {
        let last = total.saturating_sub(1);
        self.anchor = (At::default(), At::default());
        let end = At { line: last, col: line(last).map_or(0, |t| t.chars().count()) };
        self.head = (end, end);
    }

    /// Les colonnes prises sur une ligne de `len` caractères, et si la fin de ligne l'est aussi.
    fn on(&self, line: usize, len: usize) -> Option<(usize, usize, bool)> {
        let (a, z) = self.range()?;
        if line < a.line || line > z.line {
            return None;
        }
        let from = if line == a.line { a.col.min(len) } else { 0 };
        let (to, eol) = if line == z.line { (z.col.min(len), false) } else { (len, true) };
        (from < to || eol).then_some((from, to, eol))
    }

    pub fn text(&self, line: Line) -> Option<String> {
        let (a, z) = self.range()?;
        let mut out: Vec<String> = Vec::new();
        for l in a.line..=z.line {
            let Some(t) = line(l) else { continue };
            let from = if l == a.line { a.col } else { 0 };
            let to = if l == z.line { z.col } else { usize::MAX };
            out.push(t.chars().skip(from).take(to.saturating_sub(from)).collect());
        }
        Some(out.join("\n"))
    }

    pub fn copy(&self, ctx: &egui::Context, line: Line) {
        if let Some(t) = self.text(line) {
            ctx.copy_text(t);
        }
    }

    /// Ce qu'un clic simple, double ou triple prend à cet endroit.
    fn unit(&self, at: At, line: Line) -> (At, At) {
        let text = line(at.line).unwrap_or("");
        match self.clicks {
            0 | 1 => (at, at),
            2 => {
                let chars: Vec<char> = text.chars().collect();
                let class = |c: char| if is_word_char(c) { 0 } else if c.is_whitespace() { 1 } else { 2 };
                let Some(k) = chars.get(at.col).or(chars.last()).map(|&c| class(c)) else { return (at, at) };
                let i = at.col.min(chars.len() - 1);
                let a = chars[..i].iter().rposition(|&c| class(c) != k).map_or(0, |p| p + 1);
                let z = chars[i..].iter().position(|&c| class(c) != k).map_or(chars.len(), |p| i + p);
                (At { line: at.line, col: a }, At { line: at.line, col: z })
            }
            _ => (At { line: at.line, col: 0 }, At { line: at.line, col: text.chars().count() }),
        }
    }

    /// La souris sur `area`, où sont dessinées les lignes `drawn`. Renvoie de combien de lignes
    /// défiler quand on glisse au-delà d'un bord.
    pub fn mouse(&mut self, ui: &Ui, resp: &Response, area: Rect, drawn: &[Drawn], line: Line) -> f32 {
        let ctx = ui.ctx();
        let (pos, pressed, down, shift, time) = ctx.input(|i| (i.pointer.interact_pos(), i.pointer.primary_pressed(), i.pointer.primary_down(), i.modifiers.shift, i.time));
        let Some(pos) = pos else { return 0.0 };
        if resp.hovered() && area.contains(pos) {
            ctx.set_cursor_icon(egui::CursorIcon::Text);
        }
        if pressed && resp.is_pointer_button_down_on() && area.contains(pos) {
            let Some(at) = hit(drawn, pos) else { return 0.0 };
            // Le clavier revient à la vue : Ctrl-C copie d'ici, pas d'un champ quitté.
            ctx.memory_mut(|m| {
                if let Some(f) = m.focused() {
                    m.surrender_focus(f);
                }
            });
            let again = self.last.is_some_and(|(t, p)| time - t < 0.4 && p.distance(pos) < 5.0);
            self.clicks = if again { self.clicks % 3 + 1 } else { 1 };
            self.last = Some((time, pos));
            self.held = true;
            self.head = self.unit(at, line);
            if !shift || again {
                self.anchor = self.head;
            }
            ctx.request_repaint();
            return 0.0;
        }
        if !down {
            self.held = false;
        }
        if !self.held {
            return 0.0;
        }
        if let Some(at) = hit(drawn, pos) {
            let head = self.unit(at, line);
            if head != self.head {
                self.head = head;
                ctx.request_repaint();
            }
        }
        let out = if pos.y < area.top() { pos.y - area.top() } else { (pos.y - area.bottom()).max(0.0) };
        if out != 0.0 {
            ctx.request_repaint();
        }
        (out / 40.0).clamp(-3.0, 3.0)
    }

    /// Ctrl-A et Ctrl-C, quand aucun champ n'a le clavier.
    pub fn keys(&mut self, ctx: &egui::Context, total: usize, line: Line) {
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
            self.select_all(total, line);
        }
        if self.range().is_some() && take_copy(ctx) {
            self.copy(ctx, line);
        }
    }

    /// Clic droit : copier, tout sélectionner.
    pub fn menu(&mut self, resp: &Response, total: usize, line: Line) {
        resp.context_menu(|ui| {
            widgets::width(ui, 240.0);
            for cmd in [Cmd::Copy, Cmd::SelectAll] {
                let on = cmd == Cmd::SelectAll || self.range().is_some();
                if widgets::Item::new(crate::commands::entry(cmd).label()).command(cmd).enabled(on).show(ui).clicked() {
                    match cmd {
                        Cmd::Copy => self.copy(ui.ctx(), line),
                        _ => self.select_all(total, line),
                    }
                    ui.close();
                }
            }
        });
    }
}

/// Ctrl-C a été pressé : l'événement est pris.
fn take_copy(ctx: &egui::Context) -> bool {
    ctx.input_mut(|i| {
        let n = i.events.len();
        i.events.retain(|e| !matches!(e, egui::Event::Copy));
        i.events.len() < n
    })
}

/// Le fond de la sélection : celui de l'éditeur, plus soutenu pour ressortir sur les zones
/// teintées.
fn fill() -> Color32 {
    let name = theme::SELECTION_STYLES[theme::selection_style().min(theme::SELECTION_STYLES.len() - 1)];
    theme::mix(theme::selection_colors(name).0, theme::selection_stroke(name), 0.35)
}

/// Une ligne mise en page et placée.
pub struct Drawn {
    pub line: usize,
    pub laid: LaidLine,
    pub origin: Pos2,
    /// Longueur de la ligne, et colonnes mises en page (une ligne démesurée ne l'est qu'en partie).
    len: usize,
    c0: usize,
    c1: usize,
    /// Coupures, relatives à `c0`.
    starts: Vec<usize>,
    /// Haut de la ligne, haut de la première rangée mise en page, bas de la ligne.
    top: f32,
    y: f32,
    bottom: f32,
    row_h: f32,
}

/// Met en page `text`, son début en `at`. `cols` : colonnes visibles (sans retour à la ligne) ;
/// `view` : haut et bas de la zone visible.
#[allow(clippy::too_many_arguments)]
pub fn lay(ui: &Ui, m: &Metrics, line: usize, text: &str, spans: &[(usize, usize, Highlight)], breaks: &Breaks, at: Pos2, cols: std::ops::Range<usize>, view: (f32, f32)) -> Drawn {
    let len = text.chars().count();
    let row = |y: f32| ((y - at.y) / m.line_h).floor().max(0.0) as usize;
    let win = if text.len() <= LONG_LINE { None } else { line_window(len, breaks, cols, row(view.0)..row(view.1) + 1) };
    let (c0, c1, k0) = win.map_or((0, len, 0), |w| (w.c0, w.c1, w.k0));
    let byte = |c: usize| if c >= len { text.len() } else { text.char_indices().nth(c).map_or(text.len(), |(b, _)| b) };
    let part = if win.is_some() { &text[byte(c0)..byte(c1)] } else { text };
    let clipped = win.map(|w| clip_spans(spans, &w));
    let starts: Vec<usize> = breaks.starts.iter().filter(|&&b| b > c0 && b < c1).map(|&b| b - c0).collect();
    let wrapped = breaks.rows() > 1;
    let extras = LineExtras { wrap: wrapped.then_some((starts.as_slice(), breaks.indent, m.line_h)), lead: if k0 > 0 { breaks.indent as f32 * m.char_w } else { 0.0 }, ..Default::default() };
    let laid = layout_line_ex(ui, m, part, clipped.as_deref().unwrap_or(spans), &extras);
    let y = at.y + k0 as f32 * m.line_h;
    let x = at.x + if wrapped { 0.0 } else { c0 as f32 * m.char_w };
    let origin = pos2(x, y + ((starts.len() + 1) as f32 * m.line_h - laid.galley.size().y) / 2.0);
    Drawn { line, laid, origin, len, c0, c1, starts, top: at.y, y, bottom: at.y + breaks.rows() as f32 * m.line_h, row_h: m.line_h }
}

impl Drawn {
    /// Largeur du texte, estimée pour une ligne mise en page en partie.
    pub fn width(&self, m: &Metrics) -> f32 {
        if self.c1 - self.c0 < self.len { self.len as f32 * m.char_w } else { self.laid.galley.size().x }
    }

    fn x(&self, shown: usize) -> f32 {
        self.origin.x + self.laid.galley.pos_from_cursor(CCursor::new(shown)).min.x
    }

    /// Les rectangles des colonnes `a..z`, un par rangée ; `a == z` : un rectangle sans largeur.
    pub fn rects(&self, a: usize, z: usize) -> Vec<Rect> {
        if z < self.c0 || a > self.c1 {
            return Vec::new();
        }
        let (a, z) = (a.clamp(self.c0, self.c1) - self.c0, z.clamp(self.c0, self.c1) - self.c0);
        let last = self.starts.len();
        let mut out = Vec::new();
        for r in 0..=last {
            let from = if r == 0 { 0 } else { self.starts[r - 1] };
            let to = if r == last { self.c1 - self.c0 } else { self.starts[r] };
            let (s, e) = (a.max(from), z.min(to));
            // Un point sur une coupure est au début de la rangée suivante.
            if s > e || s == e && (a < z || r < last && s == to) {
                continue;
            }
            let end = if e == to && r < last { self.laid.rows[r].1 } else { to_display(&self.laid.map, e) };
            let y = self.y + r as f32 * self.row_h;
            out.push(Rect::from_min_max(pos2(self.x(to_display(&self.laid.map, s)), y), pos2(self.x(end), y + self.row_h)));
        }
        out
    }

    /// La colonne sous `p`.
    fn col_at(&self, p: Pos2) -> usize {
        let last = self.starts.len();
        let r = (((p.y - self.y) / self.row_h).floor().max(0.0) as usize).min(last);
        let y = self.y + (r as f32 + 0.5) * self.row_h - self.origin.y;
        let mut d: usize = self.laid.galley.cursor_from_pos(vec2(p.x - self.origin.x, y)).index.0;
        if let Some(&(a, z)) = self.laid.rows.get(r) {
            d = d.clamp(a, z);
            if d == z && r < last {
                return self.c0 + self.starts[r];
            }
        }
        self.c0 + from_display(&self.laid.map, d).min(self.c1 - self.c0)
    }

    /// Le fond de la partie choisie, puis le texte et ses emoji.
    pub fn paint(&self, pt: &Painter, sel: Option<&TextSel>) {
        if let Some((a, z, eol)) = sel.and_then(|s| s.on(self.line, self.len)) {
            let mut rects = self.rects(a, z);
            if eol {
                // La fin de ligne : un petit bout de plus (seul, sur une ligne vide).
                match rects.last_mut() {
                    Some(r) => r.max.x += self.row_h * 0.3,
                    None => rects.extend(self.rects(self.len, self.len).into_iter().map(|r| Rect::from_min_max(r.min, r.max + vec2(self.row_h * 0.3, 0.0)))),
                }
            }
            for r in rects {
                pt.rect_filled(r, 0.0, fill());
            }
        }
        pt.galley(self.origin, self.laid.galley.clone(), theme::CODE_TEXT);
        for &(d, c) in &self.laid.emoji {
            if let Some(tex) = crate::emoji::texture(pt.ctx(), c) {
                let a = self.laid.galley.pos_from_cursor(CCursor::new(d));
                let b = self.laid.galley.pos_from_cursor(CCursor::new(d + 1));
                let r = Rect::from_center_size(self.origin + vec2((a.min.x + b.min.x) / 2.0, a.center().y), egui::Vec2::splat(self.row_h * 0.8));
                pt.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
        }
    }
}

/// L'endroit du texte sous `p` : la ligne à cette hauteur, sinon la plus proche.
fn hit(drawn: &[Drawn], p: Pos2) -> Option<At> {
    match drawn.iter().find(|d| p.y < d.bottom) {
        Some(d) if p.y < d.top => Some(At { line: d.line, col: 0 }),
        Some(d) => Some(At { line: d.line, col: d.col_at(p) }),
        None => drawn.last().map(|d| At { line: d.line, col: d.len }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(line: usize, col: usize) -> At {
        At { line, col }
    }

    #[test]
    fn words_lines_and_skipped_lines() {
        let lines = ["let été = 1;", "\tretiré", "ajouté"];
        let line = |l: usize| lines.get(l).copied();
        let mut s = TextSel { clicks: 2, ..Default::default() };
        s.anchor = s.unit(at(0, 5), &line);
        s.head = s.anchor;
        assert_eq!(s.text(&line).as_deref(), Some("été"));
        s.head = s.unit(at(1, 3), &line);
        assert_eq!(s.text(&line).as_deref(), Some("été = 1;\n\tretiré"));
        s.select_all(3, &line);
        assert_eq!(s.text(&|l| if l == 1 { None } else { line(l) }).as_deref(), Some("let été = 1;\najouté"));
        s.clear();
        assert_eq!(s.text(&line), None);
    }

    /// Ligne coupée, avec une tabulation : le point au milieu d'un caractère redonne sa colonne.
    #[test]
    fn wrapped_columns_round_trip() {
        let text = "\tun deux trois quatre cinq six sept huit";
        let breaks = tenet_core::wrap::breaks(text, 16);
        assert!(breaks.rows() > 2);
        drive::Driver::new(vec2(800.0, 600.0)).frame(Vec::new(), &mut |ui| {
            let m = Metrics::new(ui, 13.0, 1.5);
            let d = lay(ui, &m, 0, text, &[], &breaks, pos2(10.0, 20.0), 0..0, (0.0, 500.0));
            for c in 0..text.chars().count() {
                let r = d.rects(c, c + 1);
                assert_eq!(r.len(), 1, "colonne {c}");
                assert_eq!(d.col_at(pos2(r[0].left() + 1.0, r[0].center().y)), c);
            }
            assert_eq!(d.rects(0, d.len).len(), breaks.rows());
        });
    }
}

/// Une vue pilotée à la souris et au clavier, sans fenêtre.
#[cfg(test)]
pub(crate) mod drive {
    use super::*;

    pub struct Driver {
        pub ctx: egui::Context,
        size: egui::Vec2,
        time: f64,
    }

    impl Driver {
        pub fn new(size: egui::Vec2) -> Self {
            let ctx = egui::Context::default();
            crate::fonts::install(&ctx, None, None);
            Self { ctx, size, time: 0.0 }
        }

        /// Une image ; rend le texte copié.
        pub fn frame(&mut self, events: Vec<egui::Event>, view: &mut dyn FnMut(&mut Ui)) -> Option<String> {
            self.time += 0.1;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)), time: Some(self.time), max_texture_side: Some(16384), events, ..Default::default() };
            let mut out = self.ctx.run_ui(input, |ui| view(ui));
            out.textures_delta.clear();
            out.platform_output.commands.into_iter().find_map(|c| match c {
                egui::OutputCommand::CopyText(t) => Some(t),
                _ => None,
            })
        }

        /// Glisse de `a` à `b`, puis Ctrl-C.
        pub fn drag_copy(&mut self, a: Pos2, b: Pos2, view: &mut dyn FnMut(&mut Ui)) -> Option<String> {
            // Loin du clic d'avant : pas un double-clic.
            self.time += 1.0;
            let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            for e in [vec![], vec![egui::Event::PointerMoved(a)], vec![button(a, true)], vec![egui::Event::PointerMoved(b)], vec![button(b, false)]] {
                assert_eq!(self.frame(e, view), None);
            }
            self.frame(vec![egui::Event::Copy], view)
        }
    }
}
