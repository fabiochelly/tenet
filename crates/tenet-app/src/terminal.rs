//! Terminal intégré : un shell dans un pseudo-terminal, émulé par alacritty_terminal et dessiné
//! avec la police de code. Sert aussi à lancer Claude Code dans le projet : les fichiers qu'il
//! modifie sont rechargés dans l'éditeur par la synchronisation avec le disque.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event as TermEvent, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use egui::{Color32, Event, EventFilter, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::theme;

/// Les 16 couleurs ANSI (Tokyo Night).
const ANSI: [Color32; 16] = [
    Color32::from_rgb(0x15, 0x16, 0x1e),
    Color32::from_rgb(0xf7, 0x76, 0x8e),
    Color32::from_rgb(0x9e, 0xce, 0x6a),
    Color32::from_rgb(0xe0, 0xaf, 0x68),
    Color32::from_rgb(0x7a, 0xa2, 0xf7),
    Color32::from_rgb(0xbb, 0x9a, 0xf7),
    Color32::from_rgb(0x7d, 0xcf, 0xff),
    Color32::from_rgb(0xa9, 0xb1, 0xd6),
    Color32::from_rgb(0x41, 0x48, 0x68),
    Color32::from_rgb(0xff, 0x7a, 0x93),
    Color32::from_rgb(0xb9, 0xf2, 0x7c),
    Color32::from_rgb(0xff, 0x9e, 0x64),
    Color32::from_rgb(0x7d, 0xa6, 0xff),
    Color32::from_rgb(0xbb, 0x9a, 0xf7),
    Color32::from_rgb(0x0d, 0xb9, 0xd7),
    Color32::from_rgb(0xc0, 0xca, 0xf5),
];

#[derive(Default)]
struct Shared {
    title: Option<String>,
    exited: bool,
    clipboard: Option<String>,
}

#[derive(Clone)]
struct Listener {
    ctx: egui::Context,
    shared: Arc<Mutex<Shared>>,
    sender: Arc<Mutex<Option<EventLoopSender>>>,
}

impl Listener {
    fn write(&self, s: String) {
        if let Some(tx) = self.sender.lock().unwrap().as_ref() {
            let _ = tx.send(Msg::Input(Cow::Owned(s.into_bytes())));
        }
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::Wakeup => self.ctx.request_repaint(),
            TermEvent::Title(t) => self.shared.lock().unwrap().title = Some(t),
            TermEvent::ResetTitle => self.shared.lock().unwrap().title = None,
            TermEvent::ChildExit(_) | TermEvent::Exit => {
                self.shared.lock().unwrap().exited = true;
                self.ctx.request_repaint();
            }
            TermEvent::ClipboardStore(_, s) => self.shared.lock().unwrap().clipboard = Some(s),
            TermEvent::PtyWrite(s) => self.write(s),
            TermEvent::ColorRequest(i, f) => {
                let c = palette(i);
                self.write(f(Rgb { r: c.r(), g: c.g(), b: c.b() }));
            }
            TermEvent::TextAreaSizeRequest(f) => {
                let _ = f;
            }
            _ => {}
        }
    }
}

/// La couleur d'un index de palette : 16 ANSI, cube 6×6×6, gris ; 256 et plus : texte, fond.
fn palette(i: usize) -> Color32 {
    match i {
        0..=15 => ANSI[i],
        16..=231 => {
            let i = i - 16;
            let v = |n: usize| if n == 0 { 0 } else { (55 + n * 40) as u8 };
            Color32::from_rgb(v(i / 36), v(i / 6 % 6), v(i % 6))
        }
        232..=255 => {
            let g = (8 + (i - 232) * 10) as u8;
            Color32::from_rgb(g, g, g)
        }
        257 => theme::BG,
        _ => theme::CODE_TEXT,
    }
}

pub struct Terminal {
    pub id: u64,
    name: String,
    term: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    shared: Arc<Mutex<Shared>>,
    size: (usize, usize),
    cell: (f32, f32),
    selecting: bool,
    /// Le dernier dessin (zone, formes) et le nombre d'images de suite où il a été repris : quand
    /// le lecteur tient le terminal (il analyse jusqu'à 1 Mo d'un coup pendant un flot), l'image
    /// reprend le dessin précédent au lieu d'attendre.
    last: Option<(Rect, Vec<egui::epaint::ClippedShape>)>,
    replayed: u32,
}

impl Terminal {
    /// Un shell dans `dir` ; `command` est tapé dedans au démarrage (le shell reste ensuite).
    pub fn spawn(ctx: &egui::Context, id: u64, dir: &Path, name: &str, command: Option<&str>) -> std::io::Result<Self> {
        let shell = crate::platform::default_shell();
        let mut env = HashMap::new();
        env.insert("TERM".to_string(), "xterm-256color".to_string());
        env.insert("COLORTERM".to_string(), "truecolor".to_string());
        env.insert("TERM_PROGRAM".to_string(), "tenet".to_string());
        // Lancé depuis le bureau, Tenet n'a souvent ni LANG ni LC_* : le shell et les programmes
        // (Claude Code…) se croiraient en ASCII et casseraient les accents et les symboles.
        if let Some(lang) = utf8_locale() {
            env.insert("LANG".to_string(), lang);
        }
        let options = tty::Options { shell: Some(tty::Shell::new(shell, Vec::new())), working_directory: Some(dir.to_path_buf()), drain_on_exit: true, env, ..Default::default() };
        let (cols, lines) = (100usize, 24usize);
        let window = WindowSize { num_lines: lines as u16, num_cols: cols as u16, cell_width: 8, cell_height: 16 };
        let pty = tty::new(&options, window, id)?;
        let shared = Arc::new(Mutex::new(Shared::default()));
        let sender_slot = Arc::new(Mutex::new(None));
        let listener = Listener { ctx: ctx.clone(), shared: shared.clone(), sender: sender_slot.clone() };
        let config = Config { scrolling_history: 10_000, ..Default::default() };
        let term = Arc::new(FairMutex::new(Term::new(config, &TermSize::new(cols, lines), listener.clone())));
        let event_loop = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let sender = event_loop.channel();
        *sender_slot.lock().unwrap() = Some(sender.clone());
        event_loop.spawn();
        let t = Self { id, name: name.to_string(), term, sender, shared, size: (cols, lines), cell: (8.0, 16.0), selecting: false, last: None, replayed: 0 };
        if let Some(c) = command {
            t.write(format!("{c}\r").into_bytes());
        }
        Ok(t)
    }

    pub fn title(&self) -> String {
        let s = self.shared.lock().unwrap();
        let base = s.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| self.name.clone());
        if s.exited { format!("{base} ✕") } else { base }
    }

    /// Le nom donné à l'ouverture (ou par un renommage), sans le titre posé par le programme.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn rename(&mut self, name: &str) {
        self.name = name.to_string();
    }

    pub fn exited(&self) -> bool {
        self.shared.lock().unwrap().exited
    }

    fn write(&self, bytes: Vec<u8>) {
        let _ = self.sender.send(Msg::Input(Cow::Owned(bytes)));
    }

    /// Envoie du texte comme s'il était tapé (collé, entre crochets si le programme le veut).
    pub fn paste(&mut self, text: &str) {
        let bracketed = self.term.lock().mode().contains(TermMode::BRACKETED_PASTE);
        let text = text.replace("\r\n", "\n").replace('\n', "\r");
        let s = if bracketed { format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")) } else { text };
        self.to_bottom();
        self.write(s.into_bytes());
    }

    /// Le texte visible (banc d'essai).
    #[cfg(test)]
    pub fn screen_text(&self) -> String {
        let term = self.term.lock();
        let mut s = String::new();
        let mut line = None;
        for c in term.renderable_content().display_iter {
            if line.is_some_and(|l| l != c.point.line) {
                s.push('\n');
            }
            line = Some(c.point.line);
            s.push(c.c);
        }
        s
    }

    #[cfg(test)]
    pub fn scroll_to_bottom(&mut self) {
        self.to_bottom();
    }

    fn to_bottom(&mut self) {
        self.term.lock().scroll_display(Scroll::Bottom);
    }

    /// Dessine le terminal dans `rect` et traite le clavier et la souris. Renvoie vrai s'il a
    /// le focus.
    pub fn show(&mut self, ui: &mut Ui, rect: Rect, font: &FontId, focus_now: bool) -> bool {
        let id = ui.scope_id().with(("terminal", self.id));
        let resp = ui.interact(rect, id, Sense::click_and_drag());
        if resp.clicked() || resp.drag_started() || focus_now {
            resp.request_focus();
        }
        let focused = ui.memory(|m| m.focused() == Some(id));
        if focused {
            ui.memory_mut(|m| m.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true }));
        }

        // Taille des cellules et de la grille.
        let (cw, ch) = {
            let g = ui.painter().layout_no_wrap("MMMMMMMMMM".into(), font.clone(), Color32::WHITE);
            (g.size().x / 10.0, ui.fonts_mut(|f| f.row_height(font)).ceil())
        };
        self.cell = (cw, ch);
        let pad = 6.0;
        let cols = (((rect.width() - 2.0 * pad) / cw).floor() as usize).max(10);
        let lines = (((rect.height() - 2.0 * pad) / ch).floor() as usize).max(3);
        // Le terminal occupé (voir `last`) : redimensionné à une image suivante.
        let handle = self.term.clone();
        let resize = if (cols, lines) == self.size {
            None
        } else if self.replayed < 8 {
            handle.try_lock_unfair()
        } else {
            Some(handle.lock())
        };
        if let Some(mut term) = resize {
            self.size = (cols, lines);
            term.resize(TermSize::new(cols, lines));
            drop(term);
            let _ = self.sender.send(Msg::Resize(WindowSize { num_lines: lines as u16, num_cols: cols as u16, cell_width: cw as u16, cell_height: ch as u16 }));
        }
        let origin = pos2(rect.min.x + pad, rect.min.y + pad);

        let point_at = |p: Pos2, offset: usize| -> (Point, Side) {
            let col = ((p.x - origin.x) / cw).max(0.0);
            let line = (((p.y - origin.y) / ch).floor() as i32).clamp(0, lines as i32 - 1);
            let side = if col.fract() < 0.5 { Side::Left } else { Side::Right };
            (Point::new(Line(line - offset as i32), Column((col as usize).min(cols - 1))), side)
        };

        // ---- souris : sélection, molette
        let (wheel, hover) = ui.input(|i| {
            let mut lines_f = 0.0;
            for e in &i.raw.events {
                if let Event::MouseWheel { unit, delta, modifiers, .. } = e
                    && !modifiers.ctrl
                {
                    lines_f += match unit {
                        egui::MouseWheelUnit::Line => delta.y * 3.0,
                        egui::MouseWheelUnit::Page => delta.y * lines as f32,
                        egui::MouseWheelUnit::Point => delta.y / ch,
                    };
                }
            }
            (lines_f, i.pointer.hover_pos())
        });
        if hover.is_some_and(|p| rect.contains(p)) && wheel != 0.0 {
            let mut term = self.term.lock();
            let lines_n = wheel.round() as i32;
            let lines_n = if lines_n == 0 { wheel.signum() as i32 } else { lines_n };
            if term.mode().contains(TermMode::ALT_SCREEN) {
                // Programme plein écran (less, vim, claude…) : la molette devient des flèches.
                let app = term.mode().contains(TermMode::APP_CURSOR);
                drop(term);
                let seq = match (lines_n > 0, app) {
                    (true, true) => "\x1bOA",
                    (true, false) => "\x1b[A",
                    (false, true) => "\x1bOB",
                    (false, false) => "\x1b[B",
                };
                self.write(seq.repeat(lines_n.unsigned_abs() as usize).into_bytes());
            } else {
                term.scroll_display(Scroll::Delta(lines_n));
            }
        }
        if resp.drag_started()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let mut term = self.term.lock();
            let (pt, side) = point_at(p, term.grid().display_offset());
            term.selection = Some(Selection::new(SelectionType::Simple, pt, side));
            self.selecting = true;
        } else if self.selecting && resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                let mut term = self.term.lock();
                let (pt, side) = point_at(p, term.grid().display_offset());
                if let Some(sel) = term.selection.as_mut() {
                    sel.update(pt, side);
                }
            }
        } else if resp.drag_stopped() {
            self.selecting = false;
        } else if resp.clicked() {
            self.term.lock().selection = None;
        }
        if resp.double_clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let mut term = self.term.lock();
            let (pt, side) = point_at(p, term.grid().display_offset());
            term.selection = Some(Selection::new(SelectionType::Semantic, pt, side));
        }

        // ---- clavier
        if focused {
            let events = ui.input(|i| i.events.clone());
            for e in events {
                self.event(ui, &e);
            }
        }
        if let Some(s) = self.shared.lock().unwrap().clipboard.take() {
            ui.ctx().copy_text(s);
        }

        // ---- dessin
        let painter = ui.painter_at(rect);
        let layer = painter.layer_id();
        let start = ui.ctx().graphics(|g| g.get(layer).map_or(0, |l| l.next_idx().0));
        let mut term = match self.term.try_lock_unfair() {
            Some(t) => t,
            // Occupé : le dessin précédent s'il est au même endroit, sinon le fond seul (au plus
            // quelques images de suite, pour que l'écran suive quand même un flot continu).
            None if self.replayed < 8 => {
                self.replayed += 1;
                painter.rect_filled(rect, 0.0, theme::BG);
                if let Some((r, shapes)) = &self.last
                    && *r == rect
                {
                    ui.ctx().graphics_mut(|g| {
                        let list = g.entry(layer);
                        for c in shapes {
                            list.add(c.clip_rect, c.shape.clone());
                        }
                    });
                }
                ui.ctx().request_repaint();
                return focused;
            }
            None => self.term.lock(),
        };
        self.replayed = 0;
        painter.rect_filled(rect, 0.0, theme::BG);
        // alacritty_terminal 0.25 laisse parfois le défilement au-delà de l'historique
        // (redimensionnement, sortie de l'écran alternatif, région de défilement) : parcourir la
        // grille paniquerait (« positive < self.len »). Remis dans les bornes avant chaque dessin.
        term.scroll_display(Scroll::Delta(0));
        sanitize_cursor(&mut term);
        let content = term.renderable_content();
        let offset = content.display_offset as i32;
        let colors = content.colors;
        let color_of = |c: Color, fg: bool| -> Color32 {
            match c {
                Color::Spec(rgb) => Color32::from_rgb(rgb.r, rgb.g, rgb.b),
                Color::Indexed(i) => colors[i as usize].map_or_else(|| palette(i as usize), |rgb| Color32::from_rgb(rgb.r, rgb.g, rgb.b)),
                Color::Named(n) => {
                    if let Some(rgb) = colors[n] {
                        return Color32::from_rgb(rgb.r, rgb.g, rgb.b);
                    }
                    match n {
                        NamedColor::Foreground | NamedColor::BrightForeground => theme::CODE_TEXT,
                        NamedColor::DimForeground => theme::MUTED,
                        NamedColor::Background => theme::BG,
                        NamedColor::Cursor => theme::ACCENT,
                        n if (n as usize) < 16 => ANSI[n as usize],
                        n if (n as usize) >= NamedColor::DimBlack as usize && (n as usize) <= NamedColor::DimWhite as usize => ANSI[n as usize - NamedColor::DimBlack as usize].gamma_multiply(0.7),
                        _ => if fg { theme::CODE_TEXT } else { theme::BG },
                    }
                }
            }
        };
        let selection = content.selection;
        let cursor = content.cursor;
        let show_cursor = content.mode.contains(TermMode::SHOW_CURSOR);
        let mut rows: Vec<Vec<(usize, char, Color32, Color32, Flags)>> = vec![Vec::new(); lines];
        for cell in content.display_iter {
            let row = cell.point.line.0 + offset;
            if row < 0 || row as usize >= lines {
                continue;
            }
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let mut fg_c = cell.fg;
            // Gras sur une couleur de base : sa version claire, comme les terminaux usuels.
            if cell.flags.contains(Flags::BOLD)
                && let Color::Named(n) = fg_c
                && (n as usize) < 8
            {
                fg_c = Color::Indexed(n as u8 + 8);
            }
            let mut fg = color_of(fg_c, true);
            let mut bg = color_of(cell.bg, false);
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cell.flags.contains(Flags::DIM) {
                fg = fg.gamma_multiply(0.65);
            }
            if selection.is_some_and(|s| s.contains(cell.point)) {
                bg = theme::mix(theme::BG, theme::ACCENT, 0.35);
            }
            let c = if cell.flags.contains(Flags::HIDDEN) { ' ' } else { cell.c };
            rows[row as usize].push((cell.point.column.0, c, fg, bg, cell.flags));
        }
        let italic = FontId::new(font.size, egui::FontFamily::Name(crate::fonts::CODE_ITALIC.into()));
        for (r, cells) in rows.iter().enumerate() {
            let y = origin.y + r as f32 * ch;
            // Fonds : par plages de même couleur.
            let mut k = 0;
            while k < cells.len() {
                let bg = cells[k].3;
                let start = cells[k].0;
                let mut end = start + if cells[k].4.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
                let mut j = k + 1;
                while j < cells.len() && cells[j].3 == bg && cells[j].0 == end {
                    end = cells[j].0 + if cells[j].4.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
                    j += 1;
                }
                if bg != theme::BG {
                    painter.rect_filled(Rect::from_min_max(pos2(origin.x + start as f32 * cw, y), pos2(origin.x + end as f32 * cw, y + ch)), 0.0, bg);
                }
                k = j;
            }
            // Texte : chaque caractère à sa colonne (les polices n'ont pas toutes la même chasse
            // pour les symboles), regroupé par plages contiguës de même style.
            let mut k = 0;
            while k < cells.len() {
                let (col, _, fg, _, flags) = cells[k];
                let mut s = String::new();
                let mut j = k;
                let mut next = col;
                while j < cells.len() && cells[j].2 == fg && cells[j].4.intersection(Flags::ITALIC | Flags::BOLD | Flags::ALL_UNDERLINES | Flags::STRIKEOUT) == flags.intersection(Flags::ITALIC | Flags::BOLD | Flags::ALL_UNDERLINES | Flags::STRIKEOUT) && cells[j].0 == next && cells[j].1.is_ascii() {
                    s.push(cells[j].1);
                    next += 1;
                    j += 1;
                }
                if j == k {
                    // Un caractère non ASCII : seul, à sa place.
                    s.push(cells[k].1);
                    j = k + 1;
                }
                if !s.trim().is_empty() || flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT) {
                    let f = if flags.contains(Flags::ITALIC) { italic.clone() } else { font.clone() };
                    let x = origin.x + col as f32 * cw;
                    let g = painter.layout_no_wrap(s.clone(), f, fg);
                    painter.galley(pos2(x, y + (ch - g.size().y) / 2.0), g, fg);
                    if flags.contains(Flags::BOLD) {
                        let g = painter.layout_no_wrap(s.clone(), font.clone(), fg);
                        painter.galley(pos2(x + 0.6, y + (ch - g.size().y) / 2.0), g, fg);
                    }
                    let w = s.chars().count() as f32 * cw;
                    if flags.intersects(Flags::ALL_UNDERLINES) {
                        painter.hline(x..=x + w, y + ch - 2.0, Stroke::new(1.0, fg));
                    }
                    if flags.contains(Flags::STRIKEOUT) {
                        painter.hline(x..=x + w, y + ch / 2.0, Stroke::new(1.0, fg));
                    }
                }
                k = j;
            }
        }
        // Curseur.
        let cursor_row = cursor.point.line.0 + offset;
        if show_cursor && cursor.shape != CursorShape::Hidden && cursor_row >= 0 && (cursor_row as usize) < lines {
            let r = Rect::from_min_size(pos2(origin.x + cursor.point.column.0 as f32 * cw, origin.y + cursor_row as f32 * ch), vec2(cw, ch));
            let c = theme::ACCENT;
            match (focused, cursor.shape) {
                (true, CursorShape::Beam) => {
                    painter.rect_filled(Rect::from_min_size(r.min, vec2(2.0, ch)), 0.0, c);
                }
                (true, CursorShape::Underline) => {
                    painter.rect_filled(Rect::from_min_size(pos2(r.min.x, r.max.y - 2.0), vec2(cw, 2.0)), 0.0, c);
                }
                (true, _) => {
                    painter.rect_filled(r, 1.0, c.gamma_multiply(0.85));
                    // Le caractère sous le curseur, lisible.
                    if let Some((_, ch_, _, _, _)) = rows[cursor_row as usize].iter().find(|x| x.0 == cursor.point.column.0)
                        && !ch_.is_whitespace()
                    {
                        let g = painter.layout_no_wrap(ch_.to_string(), font.clone(), theme::BG);
                        painter.galley(pos2(r.min.x, r.min.y + (ch - g.size().y) / 2.0), g, theme::BG);
                    }
                }
                (false, _) => {
                    painter.rect_stroke(r, 1.0, Stroke::new(1.0, c.gamma_multiply(0.7)), StrokeKind::Inside);
                }
            }
        }
        // Historique : où l'on est.
        if offset > 0 {
            let total = term.grid().total_lines().max(1) as f32;
            let h = (lines as f32 / total * rect.height()).max(20.0);
            let top = rect.max.y - h - (offset as f32 / total) * rect.height();
            painter.rect_filled(Rect::from_min_size(pos2(rect.max.x - 5.0, top.max(rect.min.y)), vec2(3.0, h)), 2.0, theme::BORDER_STRONG);
        }
        drop(term);
        // Gardé pour les images où le terminal est occupé (voir `last`).
        let shapes = ui.ctx().graphics(|g| g.get(layer).map(|l| l.all_entries().skip(start).cloned().collect()).unwrap_or_default());
        self.last = Some((rect, shapes));
        focused
    }

    fn event(&mut self, ui: &Ui, e: &Event) {
        match e {
            Event::Text(t) => {
                self.to_bottom();
                self.write(t.as_bytes().to_vec());
            }
            Event::Paste(t) => self.paste(t),
            Event::Copy => {
                let mut term = self.term.lock();
                match term.selection_to_string().filter(|s| !s.is_empty()) {
                    Some(s) => {
                        ui.ctx().copy_text(s);
                        term.selection = None;
                    }
                    // Ctrl-C sans sélection : interrompre. (macOS : Cmd-C ne fait que copier,
                    // Ctrl-C arrive comme une touche.)
                    None if !cfg!(target_os = "macos") => {
                        drop(term);
                        self.to_bottom();
                        self.write(vec![3]);
                    }
                    None => {}
                }
            }
            Event::Cut if !cfg!(target_os = "macos") => self.write(vec![0x18]),
            Event::Key { key, pressed: true, modifiers, .. } => {
                // Ctrl-Maj-C : copier.
                if modifiers.ctrl && modifiers.shift && *key == Key::C {
                    if let Some(s) = self.term.lock().selection_to_string() {
                        ui.ctx().copy_text(s);
                    }
                    return;
                }
                // Maj-PgUp / Maj-PgDn : l'historique.
                if modifiers.shift && !modifiers.ctrl && matches!(key, Key::PageUp | Key::PageDown) {
                    self.term.lock().scroll_display(if *key == Key::PageUp { Scroll::PageUp } else { Scroll::PageDown });
                    return;
                }
                let app_cursor = self.term.lock().mode().contains(TermMode::APP_CURSOR);
                if let Some(bytes) = key_bytes(*key, *modifiers, app_cursor) {
                    self.to_bottom();
                    self.term.lock().selection = None;
                    self.write(bytes);
                }
            }
            _ => {}
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.sender.send(Msg::Shutdown);
    }
}

/// Les octets d'une touche (hors texte, déjà envoyé par Event::Text).
fn key_bytes(key: Key, m: Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    let modcode = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.ctrl as u8;
    let csi = |final_: char| -> Vec<u8> {
        if modcode > 1 {
            format!("\x1b[1;{modcode}{final_}").into_bytes()
        } else if app_cursor && "ABCDHF".contains(final_) {
            format!("\x1bO{final_}").into_bytes()
        } else {
            format!("\x1b[{final_}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> { if modcode > 1 { format!("\x1b[{n};{modcode}~").into_bytes() } else { format!("\x1b[{n}~").into_bytes() } };
    let esc = |mut v: Vec<u8>| -> Vec<u8> {
        if m.alt {
            v.insert(0, 0x1b);
        }
        v
    };
    Some(match key {
        Key::Enter => esc(vec![b'\r']),
        Key::Backspace => esc(if m.ctrl { vec![0x08] } else { vec![0x7f] }),
        Key::Tab if m.shift => b"\x1b[Z".to_vec(),
        Key::Tab => vec![b'\t'],
        Key::Escape => vec![0x1b],
        Key::ArrowUp => csi('A'),
        Key::ArrowDown => csi('B'),
        Key::ArrowRight => csi('C'),
        Key::ArrowLeft => csi('D'),
        Key::Home => csi('H'),
        Key::End => csi('F'),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::F1 => b"\x1bOP".to_vec(),
        Key::F2 => b"\x1bOQ".to_vec(),
        Key::F3 => b"\x1bOR".to_vec(),
        Key::F4 => b"\x1bOS".to_vec(),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        _ if m.ctrl && !m.shift => {
            // Ctrl-lettre : le caractère de contrôle (Ctrl-A = 1…).
            let name = key.name();
            let c = name.chars().next().filter(|_| name.chars().count() == 1)?;
            let b = match c {
                'A'..='Z' => c as u8 - b'A' + 1,
                '[' => 0x1b,
                '\\' => 0x1c,
                ']' => 0x1d,
                ' ' => 0,
                _ => return None,
            };
            esc(vec![b])
        }
        Key::Space if m.ctrl => vec![0],
        // Alt-lettre : Échap ici, la lettre suit par Event::Text.
        _ if m.alt && !m.ctrl => vec![0x1b],
        _ => return None,
    })
}

/// alacritty_terminal 0.25 peut laisser, après un redimensionnement, la moitié droite d'un
/// caractère large en colonne 0, sous le curseur : le rendu recule alors le curseur d'une colonne,
/// sous zéro. Cette moitié orpheline ne vaut rien : sa marque est retirée.
fn sanitize_cursor<T>(term: &mut Term<T>) {
    let point = term.grid().cursor.point;
    if point.column.0 == 0 && term.grid()[point].flags.contains(Flags::WIDE_CHAR_SPACER) {
        term.grid_mut()[point].flags.remove(Flags::WIDE_CHAR_SPACER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_to_bytes() {
        assert_eq!(key_bytes(Key::C, Modifiers::CTRL, false), Some(vec![3]));
        assert_eq!(key_bytes(Key::ArrowUp, Modifiers::NONE, false), Some(b"\x1b[A".to_vec()));
        assert_eq!(key_bytes(Key::ArrowUp, Modifiers::NONE, true), Some(b"\x1bOA".to_vec()));
        assert_eq!(key_bytes(Key::ArrowLeft, Modifiers::CTRL, false), Some(b"\x1b[1;5D".to_vec()));
        assert_eq!(key_bytes(Key::Enter, Modifiers::NONE, false), Some(vec![b'\r']));
        assert_eq!(key_bytes(Key::Backspace, Modifiers::ALT, false), Some(vec![0x1b, 0x7f]));
        assert_eq!(palette(196), Color32::from_rgb(255, 0, 0));
    }

    #[test]
    fn shell_runs_a_command() {
        let ctx = egui::Context::default();
        let dir = std::env::temp_dir();
        let t = Terminal::spawn(&ctx, 1, &dir, "test", Some("echo tenet-$((40+2))")).unwrap();
        // PowerShell démarre lentement sur les machines de la CI Windows : 10 s ne suffisaient pas.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut found = false;
        while std::time::Instant::now() < until && !found {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let term = t.term.lock();
            let text: String = term.renderable_content().display_iter.map(|c| c.c).collect();
            found = text.contains("tenet-42");
        }
        assert!(found);
    }
}

/// Une locale UTF-8 pour le terminal quand l'environnement n'en donne pas : celle du système
/// (/etc/locale.conf), sinon C.UTF-8. None : l'environnement en a déjà une.
fn utf8_locale() -> Option<String> {
    let is_utf8 = |v: &str| {
        let v = v.to_ascii_lowercase();
        v.contains("utf-8") || v.contains("utf8")
    };
    for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
        if let Ok(v) = std::env::var(var)
            && !v.is_empty()
        {
            return if is_utf8(&v) { None } else { Some("C.UTF-8".into()) };
        }
    }
    let system = std::fs::read_to_string("/etc/locale.conf").ok().and_then(|t| {
        t.lines().find_map(|l| l.trim().strip_prefix("LANG=").map(|v| v.trim_matches('"').to_string()))
    });
    Some(system.filter(|v| is_utf8(v)).unwrap_or_else(|| "C.UTF-8".into()))
}

#[cfg(test)]
mod resize_stress {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};

    /// Redimensionner pendant qu'un programme plein écran (Claude Code) écrit : caractères
    /// larges, symboles, couleurs, effacements, sauts de curseur, défilement. Sans les deux
    /// garde-fous du dessin, alacritty_terminal 0.25.1 panique ici en moins de 3 000 tours (Tenet
    /// a planté ainsi en redimensionnant le terminal où tournait Claude Code). Les opérations
    /// qui précèdent un échec sont affichées.
    #[test]
    fn resizing_while_a_tui_writes_never_panics() {
        let mut term = Term::new(Config::default(), &TermSize::new(120, 40), VoidListener);
        let mut parser: Processor<StdSyncHandler> = Processor::new();
        let mut seed = 0x2545F4914F6CDD1Du64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let pieces: &[&str] = &[
            "⏵⏵ auto mode on", "✻ Thinking…", "日本語のテキスト", "🙂🚀", "│ ", "╭──────╮", "\x1b[38;5;208m", "\x1b[1;7m", "\x1b[0m",
            "\r\n", "\x1b[2K", "\x1b[J", "\x1b[3A", "\x1b[10C", "\x1b[H", "\x1b[999;999H", "\x1b[?25l", "\x1b[?25h", "\x1b7", "\x1b8",
            "\x1b[5;20r", "\x1b[r", "\x1b[2S", "\x1b[3L", "\x1b[2M", "\x1b[4P", "\x1b[3@", "\x1b[?1049h", "\x1b[?1049l", "\x1b[?2004h",
            "abcdefghijklmnopqrstuvwxyz0123456789", "\t", "\x1b[?7l", "\x1b[?7h", "\x1b[6n", "\x1b[s", "\x1b[u", "\x1bM", "\x1bD",
        ];
        let mut log: Vec<String> = Vec::new();
        for round in 0..std::env::var("STRESS_ROUNDS").ok().and_then(|r| r.parse().ok()).unwrap_or(8000) {
            for _ in 0..rnd(20) {
                let p = pieces[rnd(pieces.len() as u64) as usize];
                log.push(format!("{p:?}"));
                parser.advance(&mut term, p.as_bytes());
            }
            if round % 3 == 0 {
                let cols = 2 + rnd(220) as usize;
                let lines = 1 + rnd(80) as usize;
                log.push(format!("RESIZE {cols}x{lines} (offset {})", term.grid().display_offset()));
                term.resize(TermSize::new(cols, lines));
            }
            if round % 50 == 0 {
                let d = rnd(40) as i32 - 20;
                log.push(format!("SCROLL {d}"));
                term.scroll_display(alacritty_terminal::grid::Scroll::Delta(d));
            }
            // Le dessin parcourt la grille visible.
            use alacritty_terminal::grid::Dimensions;
            let info = format!("grid {}x{} history {} offset {} alt {}", term.columns(), term.screen_lines(), term.grid().history_size(), term.grid().display_offset(), term.mode().contains(alacritty_terminal::term::TermMode::ALT_SCREEN));
            // Comme le dessin du terminal : le défilement remis dans les bornes.
            if std::env::var_os("STRESS_RAW").is_none() {
                term.scroll_display(alacritty_terminal::grid::Scroll::Delta(0));
                super::sanitize_cursor(&mut term);
            }
            let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let content = term.renderable_content();
                for cell in content.display_iter {
                    let _ = cell.c;
                }
            }));
            if ok.is_err() {
                let n = log.len();
                panic!("round {round}, {info}\n{}", log[n.saturating_sub(25)..].join("\n"));
            }
        }
    }
}
