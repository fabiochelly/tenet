//! Fenêtre d'un bloc git (clic sur une marque de la gouttière) : l'ancien code, celui de HEAD,
//! et lui seul (le nouveau est dans l'éditeur, juste à côté), les mots changés un peu surlignés ;
//! on y sélectionne et copie du texte. Une correction proposée par l'IA, dont le code n'est pas
//! encore dans l'éditeur, se montre en comparaison unifiée : lignes retirées sur fond rouge,
//! ajoutées sur fond vert.

use tenet_core::diff::{ChangeKind, DiffOptions, LineChange, diff_lines, diff_tokens};
use tenet_core::{Document, Highlight, Language};
use tenet_core::wrap;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, pos2, vec2};

use crate::editor::Metrics;
use crate::i18n::{t, tr};
use crate::textsel::{self, TextSel};
use crate::theme;
use crate::widgets;

type Spans = Vec<(usize, usize, Highlight)>;

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Old,
    New,
    Same,
}

#[derive(Clone)]
struct Line {
    side: Side,
    old_no: Option<usize>,
    new_no: Option<usize>,
    text: String,
    syntax: Spans,
    /// Octets changés dans la ligne (mots ajoutés, retirés ou remplacés).
    changed: Vec<std::ops::Range<usize>>,
}

/// Tout ce que la fenêtre affiche, calculé une fois à l'ouverture.
#[derive(Clone)]
pub struct Hunk {
    pub change: LineChange,
    pub old: Vec<String>,
    pub version: u64,
    pub at: Pos2,
    /// Rang du bloc dans le fichier et nombre de blocs (navigation).
    pub index: usize,
    pub count: usize,
    lines: Vec<Line>,
    removed: usize,
    added: usize,
    /// Correction proposée par l'IA (et non bloc git) : « Appliquer » au lieu d'« Annuler », et
    /// le problème corrigé en pied.
    pub ai: Option<String>,
    sel: TextSel,
}

pub enum HunkAction {
    None,
    Close,
    Revert,
    Go(usize),
}

fn highlight(lines: &[String], lang: Language) -> Vec<Spans> {
    if lines.is_empty() {
        return Vec::new();
    }
    let doc = Document::new(&lines.join("\n"), lang);
    doc.highlight_lines(0..lines.len())
}

impl Hunk {
    pub fn new(change: LineChange, old: Vec<String>, new: Vec<String>, lang: Language, version: u64, at: Pos2, index: usize, count: usize) -> Self {
        let clean = |v: &[String]| v.iter().map(|l| l.trim_end_matches('\r').to_string()).collect::<Vec<_>>();
        let (old_c, new_c) = (clean(&old), clean(&new));
        let (hl_old, hl_new) = (highlight(&old_c, lang), highlight(&new_c, lang));
        let result = diff_lines(&old_c, &new_c, DiffOptions::default());
        let mut lines = Vec::new();
        let (mut removed, mut added) = (0, 0);
        // Les lignes d'un même bloc : toutes les retirées, puis toutes les ajoutées.
        let mut pending_old: Vec<Line> = Vec::new();
        let mut pending_new: Vec<Line> = Vec::new();
        let flush = |lines: &mut Vec<Line>, o: &mut Vec<Line>, n: &mut Vec<Line>| {
            lines.append(o);
            lines.append(n);
        };
        for row in &result.rows {
            let pair = row.pair.and_then(|p| result.spans.get(p as usize));
            if row.block.is_none() {
                flush(&mut lines, &mut pending_old, &mut pending_new);
                if let (Some(l), Some(r)) = (row.left, row.right) {
                    lines.push(Line {
                        side: Side::Same,
                        old_no: Some(change.old.start + l as usize),
                        new_no: Some(change.lines.start + r as usize),
                        text: new_c[r as usize].clone(),
                        syntax: hl_new.get(r as usize).cloned().unwrap_or_default(),
                        changed: Vec::new(),
                    });
                }
                continue;
            }
            if let Some(l) = row.left {
                removed += 1;
                pending_old.push(Line {
                    side: Side::Old,
                    old_no: Some(change.old.start + l as usize),
                    new_no: None,
                    text: old_c[l as usize].clone(),
                    syntax: hl_old.get(l as usize).cloned().unwrap_or_default(),
                    changed: pair.map(|p| p.left.iter().map(|s| s.range.start as usize..s.range.end as usize).collect()).unwrap_or_default(),
                });
            }
            if let Some(r) = row.right {
                added += 1;
                pending_new.push(Line {
                    side: Side::New,
                    old_no: None,
                    new_no: Some(change.lines.start + r as usize),
                    text: new_c[r as usize].clone(),
                    syntax: hl_new.get(r as usize).cloned().unwrap_or_default(),
                    changed: pair.map(|p| p.right.iter().map(|s| s.range.start as usize..s.range.end as usize).collect()).unwrap_or_default(),
                });
            }
        }
        flush(&mut lines, &mut pending_old, &mut pending_new);
        // Une ligne entière ajoutée ou retirée n'a pas de mots « changés » : tout l'est déjà.
        let _ = diff_tokens;
        Self { change, old, version, at, index, count, lines, removed, added, ai: None, sel: TextSel::default() }
    }

    /// Dessine la fenêtre ; renvoie ce que l'utilisateur a demandé.
    pub fn show(&mut self, ctx: &egui::Context) -> HunkAction {
        let mut action = HunkAction::None;
        let (revert_key, up, down) = ctx.input_mut(|i| {
            let apply = if self.ai.is_some() { i.consume_key(Modifiers::COMMAND, Key::Enter) } else { i.consume_key(Modifiers::COMMAND | Modifiers::ALT, Key::Z) };
            (apply, i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown))
        });
        if revert_key {
            action = HunkAction::Revert;
        }
        if up && self.index > 0 {
            action = HunkAction::Go(self.index - 1);
        }
        if down && self.index + 1 < self.count {
            action = HunkAction::Go(self.index + 1);
        }

        let font = FontId::monospace(12.5);
        let char_w = ctx.fonts_mut(|f| f.glyph_width(&font, 'M'));
        // L'ancien code seul, sauf pour une correction proposée (pas encore dans l'éditeur).
        let unified = self.ai.is_some();
        let gutter = if unified { 92.0 } else { 44.0 };
        let shown = || self.lines.iter().filter(|l| unified || l.side != Side::New);
        let longest = shown().map(|l| l.text.chars().map(|c| if c == '\t' { tenet_core::document::TAB } else { 1 }).sum::<usize>()).max().unwrap_or(20);
        let screen = ctx.content_rect();
        let width = (longest as f32 * char_w + 120.0).clamp(460.0, (screen.width() - 40.0).min(980.0));
        // Une ligne trop longue passe à la rangée suivante.
        let cols = ((width - gutter - 22.0) / char_w).floor().max(20.0) as usize;
        let rows: Vec<(&Line, wrap::Breaks)> = shown().map(|l| (l, wrap::breaks(&l.text, cols))).collect();
        let n_rows: usize = rows.iter().map(|r| r.1.rows()).sum();
        let mut sel = std::mem::take(&mut self.sel);
        // Sous le bloc (`at` : son bord bas), ou au-dessus s'il n'y a pas la place.
        let est_h = 42.0 + 26.0 + 12.0 + n_rows.clamp(1, 22) as f32 * 20.0;
        let y = if self.at.y + 4.0 + est_h > screen.bottom() - 8.0 { (self.at.y - est_h - 28.0).max(screen.top() + 40.0) } else { self.at.y + 4.0 };
        let pos = pos2((self.at.x + 14.0).min(screen.right() - width - 8.0).max(screen.left() + 4.0), y);
        let (kind_label, kind_color) = match self.change.kind {
            _ if self.ai.is_some() => (t("Correction proposée"), theme::ACCENT_TEXT),
            ChangeKind::Added => (t("Ajout"), theme::GIT_ADDED),
            ChangeKind::Deleted => (t("Suppression"), theme::GIT_DELETED),
            ChangeKind::Modified => (t("Modification"), theme::GIT_MODIFIED),
        };
        let frame = egui::Frame::new().fill(theme::SOLID).stroke(Stroke::new(1.0, theme::BORDER_STRONG)).corner_radius(12).inner_margin(0).shadow(egui::Shadow {
            offset: [0, 18],
            blur: 48,
            spread: 0,
            color: Color32::from_black_alpha(140),
        });
        let resp = egui::Area::new(egui::Id::unique("git-hunk")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);

                // ---- en-tête : nature, lignes, compte -/+, navigation, annuler, fermer
                let (bar, _) = ui.allocate_exact_size(vec2(width, 42.0), Sense::hover());
                let pt = ui.painter().clone();
                let cy = bar.center().y;
                let chip_g = pt.layout_no_wrap(kind_label.to_string(), widgets::semibold(11.5), kind_color);
                let chip = Rect::from_min_size(pos2(bar.min.x + 12.0, cy - 11.0), vec2(chip_g.size().x + 24.0, 22.0));
                pt.rect_filled(chip, 11.0, kind_color.gamma_multiply(0.16));
                pt.circle_filled(pos2(chip.min.x + 10.0, cy), 3.5, kind_color);
                pt.galley(pos2(chip.min.x + 18.0, cy - chip_g.size().y / 2.0), chip_g, kind_color);
                let range = if self.change.lines.is_empty() {
                    tr!("après la ligne {}", self.change.lines.start)
                } else if self.change.lines.len() == 1 {
                    tr!("ligne {}", self.change.lines.start + 1)
                } else {
                    tr!("lignes {}–{}", self.change.lines.start + 1, self.change.lines.end)
                };
                let mut job = LayoutJob::default();
                job.append(&range, 0.0, TextFormat::simple(FontId::proportional(12.5), theme::MUTED));
                if unified && self.removed > 0 {
                    job.append(&format!("   −{}", self.removed), 0.0, TextFormat::simple(widgets::semibold(12.0), theme::DANGER));
                }
                if unified && self.added > 0 {
                    job.append(&format!("   +{}", self.added), 0.0, TextFormat::simple(widgets::semibold(12.0), theme::SUCCESS));
                }
                let g = pt.layout_job(job);
                pt.galley(pos2(chip.max.x + 12.0, cy - g.size().y / 2.0), g, theme::MUTED);

                // À droite : fermer, annuler, navigation.
                let mut rx = bar.max.x - 10.0;
                let close = Rect::from_center_size(pos2(rx - 12.0, cy), vec2(24.0, 24.0));
                let cresp = ui.interact(close, egui::Id::unique("hunk-close"), Sense::click());
                if cresp.hovered() {
                    pt.rect_filled(close, 6.0, theme::RAISE_2);
                }
                let s = Stroke::new(1.4, if cresp.hovered() { theme::TEXT } else { theme::FAINT });
                pt.line_segment([close.center() + vec2(-4.0, -4.0), close.center() + vec2(4.0, 4.0)], s);
                pt.line_segment([close.center() + vec2(-4.0, 4.0), close.center() + vec2(4.0, -4.0)], s);
                if cresp.clicked() {
                    action = HunkAction::Close;
                }
                rx = close.min.x - 8.0;
                let (rlabel, rtip) = if self.ai.is_some() { (t("Appliquer"), t("Remplacer ces lignes par la correction (Ctrl-Entrée) ; Ctrl-Z l'annule")) } else { (t("Annuler la modification"), t("Remettre ces lignes comme dans HEAD (Ctrl-Alt-Z)")) };
                let rg = pt.layout_no_wrap(rlabel.to_string(), widgets::semibold(12.0), theme::TEXT);
                let rb = Rect::from_min_max(pos2(rx - rg.size().x - 34.0, cy - 13.0), pos2(rx, cy + 13.0));
                let rresp = ui.interact(rb, egui::Id::unique("hunk-revert"), Sense::click()).on_hover_text(rtip);
                pt.rect(rb, 7.0, if rresp.hovered() { theme::RAISE_2 } else { theme::RAISE }, Stroke::new(1.0, theme::BORDER_STRONG), egui::StrokeKind::Inside);
                let ic = pos2(rb.min.x + 14.0, cy);
                let st = Stroke::new(1.5, theme::ACCENT_TEXT);
                if self.ai.is_some() {
                    // Coche « appliquer ».
                    pt.add(egui::Shape::line(vec![ic + vec2(-4.0, 0.0), ic + vec2(-1.0, 3.0), ic + vec2(4.5, -3.5)], Stroke::new(1.6, theme::SUCCESS)));
                } else {
                    // Flèche « retour ».
                    pt.add(egui::Shape::line(vec![ic + vec2(5.0, 4.0), ic + vec2(5.0, 0.0), ic + vec2(-4.0, 0.0)], st));
                    pt.line_segment([ic + vec2(-4.0, 0.0), ic + vec2(-1.0, -3.0)], st);
                    pt.line_segment([ic + vec2(-4.0, 0.0), ic + vec2(-1.0, 3.0)], st);
                }
                pt.galley(pos2(rb.min.x + 26.0, cy - rg.size().y / 2.0), rg, theme::TEXT);
                if rresp.clicked() {
                    action = HunkAction::Revert;
                }
                rx = rb.min.x - 10.0;
                if self.count > 1 {
                    let ng = pt.layout_no_wrap(format!("{}/{}", self.index + 1, self.count), FontId::proportional(11.5), theme::FAINT);
                    let next = Rect::from_center_size(pos2(rx - 12.0, cy), vec2(22.0, 22.0));
                    let label_x = next.min.x - 6.0 - ng.size().x;
                    let prev = Rect::from_center_size(pos2(label_x - 16.0, cy), vec2(22.0, 22.0));
                    for (r, up, enabled, id) in [(prev, true, self.index > 0, "hunk-prev"), (next, false, self.index + 1 < self.count, "hunk-next")] {
                        let resp = ui.interact(r, egui::Id::unique(id), Sense::click()).on_hover_text(if up { t("Bloc précédent (↑)") } else { t("Bloc suivant (↓)") });
                        if resp.hovered() && enabled {
                            pt.rect_filled(r, 6.0, theme::RAISE_2);
                        }
                        let c = if enabled { theme::MUTED } else { theme::BORDER_STRONG };
                        let d = if up { -1.0 } else { 1.0 };
                        let m = r.center();
                        pt.add(egui::Shape::line(vec![m + vec2(-4.0, -2.0 * d), m + vec2(0.0, 2.0 * d), m + vec2(4.0, -2.0 * d)], Stroke::new(1.5, c)));
                        if resp.clicked() && enabled {
                            action = HunkAction::Go(if up { self.index - 1 } else { self.index + 1 });
                        }
                    }
                    pt.galley(pos2(label_x, cy - ng.size().y / 2.0), ng, theme::FAINT);
                }
                pt.hline(bar.x_range(), pt.round_to_pixel_center(bar.max.y - 0.5), Stroke::new(1.0, theme::BORDER));

                // ---- comparaison
                let m = Metrics::new(ui, 12.5, 1.6);
                egui::ScrollArea::vertical().id_salt("hunk-lines").max_height(440.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.add_space(6.0);
                    if rows.is_empty() {
                        let (r, _) = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover());
                        ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, t("Rien avant : ces lignes sont nouvelles"), FontId::proportional(12.5), theme::FAINT);
                    }
                    let total_h = rows.iter().map(|(_, b)| b.rows() as f32 * m.line_h).sum::<f32>();
                    let (area, resp) = ui.allocate_exact_size(vec2(width, total_h), Sense::click_and_drag());
                    let pt = ui.painter().clone();
                    let view = ui.clip_rect();
                    let nf = FontId::monospace(11.0);
                    let mut drawn = Vec::new();
                    let mut y = area.min.y;
                    for (i, (l, breaks)) in rows.iter().enumerate() {
                        let r = Rect::from_min_size(pos2(area.min.x, y), vec2(width, breaks.rows() as f32 * m.line_h));
                        y = r.max.y;
                        if r.max.y < view.top() || r.min.y > view.bottom() {
                            continue;
                        }
                        let cy = r.min.y + m.line_h / 2.0;
                        let num = |n: Option<usize>| n.map(|n| (n + 1).to_string()).unwrap_or_default();
                        let hot = if unified {
                            let (bg, sign, sign_c, hot) = match l.side {
                                Side::Old => (Color32::from_rgba_unmultiplied(0xf0, 0x6a, 0x6f, 26), "−", theme::DANGER, Color32::from_rgba_unmultiplied(0xf0, 0x6a, 0x6f, 95)),
                                Side::New => (Color32::from_rgba_unmultiplied(0x4c, 0xc3, 0x8a, 24), "+", theme::SUCCESS, Color32::from_rgba_unmultiplied(0x4c, 0xc3, 0x8a, 85)),
                                Side::Same => (Color32::TRANSPARENT, " ", theme::FAINT, Color32::TRANSPARENT),
                            };
                            pt.rect_filled(r, 0.0, bg);
                            if l.side != Side::Same {
                                pt.rect_filled(Rect::from_min_size(r.min, vec2(3.0, r.height())), 0.0, sign_c.gamma_multiply(0.8));
                            }
                            pt.text(pos2(r.min.x + 66.0, cy), egui::Align2::RIGHT_CENTER, num(l.new_no), nf.clone(), theme::FAINT);
                            pt.text(pos2(r.min.x + gutter - 10.0, cy), egui::Align2::CENTER_CENTER, sign, font.clone(), sign_c);
                            hot
                        } else {
                            widgets::alpha(theme::GIT_MODIFIED, 0.35)
                        };
                        pt.text(pos2(r.min.x + 36.0, cy), egui::Align2::RIGHT_CENTER, num(l.old_no), nf.clone(), theme::FAINT);
                        let d = textsel::lay(ui, &m, i, &l.text, &l.syntax, breaks, pos2(r.min.x + gutter + 6.0, r.min.y), 0..0, (view.top(), view.bottom()));
                        let col = |b: usize| l.text.get(..b.min(l.text.len())).map_or(0, |t| t.chars().count());
                        for c in l.changed.iter().filter(|c| !c.is_empty()) {
                            for r in d.rects(col(c.start), col(c.end)) {
                                pt.rect_filled(r.shrink2(vec2(0.0, 1.0)), 3.0, hot);
                            }
                        }
                        d.paint(&pt, Some(&sel));
                        drawn.push(d);
                    }
                    let line = |i: usize| rows.get(i).map(|(l, _)| l.text.as_str());
                    let push = sel.mouse(ui, &resp, view.intersect(area), &drawn, &line);
                    if push != 0.0 {
                        ui.scroll_with_delta(vec2(0.0, -push * m.line_h));
                    }
                    sel.keys(ctx, rows.len(), &line);
                    sel.menu(&resp, rows.len(), &line);
                    ui.add_space(6.0);
                });
                // Pied : raccourcis.
                let (foot, _) = ui.allocate_exact_size(vec2(width, 26.0), Sense::hover());
                let pt = ui.painter();
                pt.hline(foot.x_range(), pt.round_to_pixel_center(foot.min.y + 0.5), Stroke::new(1.0, theme::BORDER));
                let hint = if let Some(problem) = &self.ai {
                    let p: String = problem.lines().next().unwrap_or("").chars().take(90).collect();
                    tr!("{}   ·   Ctrl-Entrée : appliquer   ·   Échap : rejeter", p)
                } else if self.count > 1 { t("↑ ↓ : autres blocs   ·   Ctrl-Alt-Z : annuler la modification   ·   Échap : fermer").to_string() } else { t("Ctrl-Alt-Z : annuler la modification   ·   Échap : fermer").to_string() };
                pt.text(pos2(foot.min.x + 14.0, foot.center().y), egui::Align2::LEFT_CENTER, hint, FontId::proportional(11.0), theme::FAINT);
            });
        });
        // Un clic dans le menu « Copier », au-dessus, n'est pas un clic dehors.
        let menu = egui::Popup::is_any_open(ctx);
        self.sel = sel;
        if matches!(action, HunkAction::None) && self.ai.is_none() && !menu && ctx.input(|i| i.pointer.any_pressed()) && !resp.response.contains_pointer() {
            action = HunkAction::Close;
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_lines_with_word_changes() {
        let change = LineChange { kind: ChangeKind::Modified, lines: 3..5, old: 3..4 };
        let h = Hunk::new(change, vec!["    $y = 2;".into()], vec!["    $y = 20;".into(), "    $z = 3;".into()], Language::Php, 1, Pos2::ZERO, 0, 1);
        let sides: Vec<bool> = h.lines.iter().map(|l| l.side == Side::Old).collect();
        assert_eq!(sides, [true, false, false]);
        assert_eq!((h.removed, h.added), (1, 2));
        // « 2 » → « 20 » : un mot changé de chaque côté.
        assert!(!h.lines[0].changed.is_empty());
        assert!(!h.lines[1].changed.is_empty());
        assert_eq!(h.lines[0].old_no, Some(3));
        assert_eq!(h.lines[1].new_no, Some(3));
    }

    /// Un bloc git montre l'ancien code seul, et on le copie tel quel, tabulations comprises.
    #[test]
    fn old_code_alone_is_shown_and_copied() {
        let change = LineChange { kind: ChangeKind::Modified, lines: 3..5, old: 3..5 };
        let mut h = Hunk::new(change, vec!["\t$y = 2;".into(), "\tancien();".into()], vec!["\t$y = 20;".into(), "\tnouveau();".into()], Language::Php, 1, pos2(100.0, 100.0), 0, 1);
        let mut d = crate::textsel::drive::Driver::new(vec2(1000.0, 700.0));
        // Sous l'en-tête (42) et la marge (6) : deux lignes de 20.
        let (a, b) = (pos2(150.0, 162.0), pos2(500.0, 182.0));
        let copied = d.drag_copy(a, b, &mut |ui| {
            assert!(matches!(h.show(ui.ctx()), HunkAction::None));
        });
        assert_eq!(copied.as_deref(), Some("\t$y = 2;\n\tancien();"));
    }
}
