//! L'habillage des diagnostics : pastille de gravité dessinée (pas de glyphe : elle reste nette à
//! toutes les tailles), carte de survol (gravité, source, code, message où les noms sont en
//! police de code, conseils et liens à part) et compteurs de la barre d'état.

use egui::text::{LayoutJob, TextFormat};
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::editor::{Diagnostic, Related, Severity};
use crate::i18n::t;
use crate::theme;
use crate::widgets;

/// Un message découpé : le texte, le code de la règle (« [class.notFound] » en fin de première
/// ligne) et les lignes de conseil (« → … », ou les lignes suivantes du message).
pub struct Parts<'a> {
    pub text: &'a str,
    pub code: Option<&'a str>,
    pub notes: Vec<&'a str>,
}

pub fn parts(message: &str) -> Parts<'_> {
    let mut lines = message.lines();
    let first = lines.next().unwrap_or("").trim_end();
    let (text, code) = match first.strip_suffix(']').and_then(|s| s.rfind(" [").map(|i| (s, i))) {
        Some((s, i)) if !s[i + 2..].contains(' ') && i + 2 < s.len() => (s[..i].trim_end(), Some(&s[i + 2..])),
        _ => (first, None),
    };
    let notes = lines.map(|l| l.trim().trim_start_matches('→').trim()).filter(|l| !l.is_empty()).collect();
    Parts { text, code, notes }
}

pub fn label(s: Severity) -> &'static str {
    match s {
        Severity::Error => t("Erreur"),
        Severity::Warning => t("Avertissement"),
        Severity::Weak => t("Avertissement faible"),
        Severity::Info => t("Information"),
    }
}

/// La pastille : rond plein marqué d'une croix (erreur), triangle arrondi marqué d'un point
/// d'exclamation (avertissement), rond marqué d'un « i » (information).
pub fn badge(p: &Painter, c: Pos2, size: f32, sev: Severity) {
    let color = theme::mix(sev.color(), Color32::WHITE, 0.12);
    let ink = theme::mix(theme::BG, color, 0.12);
    let r = size / 2.0;
    match sev {
        Severity::Error => {
            p.circle_filled(c, r, color);
            let k = r * 0.38;
            let s = Stroke::new((size * 0.13).max(1.3), ink);
            p.line_segment([c + vec2(-k, -k), c + vec2(k, k)], s);
            p.line_segment([c + vec2(-k, k), c + vec2(k, -k)], s);
        }
        Severity::Warning => {
            // Même géométrie que sev-warning.svg : le triangle tient dans le cercle des autres
            // gravités (contour compris), sans déborder ni paraître plus gros.
            let (top, bl, br) = (c + vec2(0.0, -r * 0.84), c + vec2(-r * 0.9, r * 0.78), c + vec2(r * 0.9, r * 0.78));
            p.add(Shape::convex_polygon(vec![top, br, bl], color, Stroke::new(r * 0.18, color)));
            let s = Stroke::new((size * 0.12).max(1.2), ink);
            p.line_segment([c + vec2(0.0, -r * 0.3), c + vec2(0.0, r * 0.2)], s);
            p.circle_filled(c + vec2(0.0, r * 0.5), s.width * 0.6, ink);
        }
        Severity::Info | Severity::Weak => {
            p.circle_filled(c, r, color);
            let s = Stroke::new((size * 0.13).max(1.3), ink);
            p.line_segment([c + vec2(0.0, -r * 0.08), c + vec2(0.0, r * 0.5)], s);
            p.circle_filled(c + vec2(0.0, -r * 0.45), s.width * 0.6, ink);
        }
    }
}

/// Le message en texte riche : ce qui est entre guillemets, apostrophes, accents graves ou
/// chevrons, et les $variables, passe en police de code et en couleur d'accent.
fn rich(text: &str, size: f32, color: Color32, wrap: f32) -> LayoutJob {
    let mut job = LayoutJob { wrap: egui::text::TextWrapping { max_width: wrap, ..Default::default() }, ..Default::default() };
    job.wrap.break_anywhere = false;
    let plain = TextFormat { font_id: FontId::proportional(size), color, ..Default::default() };
    let code = TextFormat { font_id: FontId::monospace(size - 0.5), color: theme::ACCENT_TEXT, background: theme::mix(theme::SOLID, theme::ACCENT, 0.10), ..Default::default() };
    let link = TextFormat { underline: Stroke::new(1.0, theme::ACCENT_TEXT.gamma_multiply(0.5)), color: theme::ACCENT_TEXT, ..plain.clone() };
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    let mut start = 0;
    let push = |job: &mut LayoutJob, s: &str, f: &TextFormat| {
        if !s.is_empty() {
            job.append(s, 0.0, f.clone());
        }
    };
    while i < chars.len() {
        let (at, ch) = chars[i];
        // Lien
        if text[at..].starts_with("http://") || text[at..].starts_with("https://") {
            let end = text[at..].find(char::is_whitespace).map_or(text.len(), |e| at + e);
            let end = at + text[at..end].trim_end_matches(['.', ',', ')', ';']).len();
            push(&mut job, &text[start..at], &plain);
            push(&mut job, &text[at..end], &link);
            start = end;
            while i < chars.len() && chars[i].0 < end {
                i += 1;
            }
            continue;
        }
        let close = match ch {
            '\'' | '"' | '`' => Some(ch),
            '«' => Some('»'),
            '‘' => Some('’'),
            '“' => Some('”'),
            _ => None,
        };
        // Une apostrophe dans un mot (« don't », « l'objet ») n'ouvre rien.
        let in_word = i > 0 && chars[i - 1].1.is_alphanumeric();
        if let Some(close) = close.filter(|_| !(ch == '\'' && in_word)) {
            if let Some(j) = (i + 1..chars.len()).find(|&j| chars[j].1 == close) {
                let inner_start = at + ch.len_utf8();
                let inner = text[inner_start..chars[j].0].trim();
                if !inner.is_empty() && chars[j].0 - inner_start <= 80 {
                    push(&mut job, &text[start..at], &plain);
                    push(&mut job, &format!(" {inner} "), &code);
                    start = chars[j].0 + close.len_utf8();
                    i = j + 1;
                    continue;
                }
            }
        }
        if ch == '$' && chars.get(i + 1).is_some_and(|c| c.1.is_alphabetic() || c.1 == '_') {
            let j = (i + 1..chars.len()).find(|&j| !(chars[j].1.is_alphanumeric() || chars[j].1 == '_')).unwrap_or(chars.len());
            let end = chars.get(j).map_or(text.len(), |c| c.0);
            push(&mut job, &text[start..at], &plain);
            let mut f = code.clone();
            f.background = Color32::TRANSPARENT;
            push(&mut job, &text[at..end], &f);
            start = end;
            i = j;
            continue;
        }
        i += 1;
    }
    push(&mut job, &text[start..], &plain);
    job
}

/// Un texte sur une ligne, noms en police de code (étiquettes des étapes dans l'éditeur).
pub fn rich_line(text: &str, size: f32, color: Color32) -> LayoutJob {
    rich(text, size, color, f32::INFINITY)
}

/// Où est une étape : « ligne 12 » dans le fichier du diagnostic, « Foo.php:12 » ailleurs.
pub fn step_place(r: &Related) -> String {
    match r.path.as_deref().and_then(|p| p.file_name()) {
        Some(f) => format!("{}:{}", f.to_string_lossy(), r.line + 1),
        None => crate::i18n::tr!("ligne {}", r.line + 1),
    }
}

/// Au plus ce nombre d'étapes dans la carte.
const CARD_STEPS: usize = 8;

/// La carte de survol des diagnostics `list` (les plus graves d'abord), posée sous `anchor`
/// et gardée dans l'écran.
pub fn card(ui: &Ui, anchor: Pos2, list: &[&Diagnostic]) {
    if list.is_empty() {
        return;
    }
    let ctx = ui.ctx();
    let screen = ctx.content_rect();
    let width = 520.0f32.min(screen.width() - 24.0);
    let pad = vec2(14.0, 10.0);
    let inner = width - pad.x * 2.0 - 4.0;
    struct Block {
        sev: Severity,
        source: &'static str,
        code: Option<String>,
        text: std::sync::Arc<egui::Galley>,
        notes: Vec<std::sync::Arc<egui::Galley>>,
        /// Les étapes : libellé et lieu.
        steps: Vec<(std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>)>,
        /// Étapes non montrées.
        more: usize,
    }
    let blocks: Vec<Block> = list
        .iter()
        .map(|d| {
            let p = parts(&d.message);
            let text = ctx.fonts_mut(|f| f.layout_job(rich(p.text, 13.5, theme::TEXT, inner)));
            let notes = p.notes.iter().map(|n| ctx.fonts_mut(|f| f.layout_job(rich(n, 12.5, theme::MUTED, inner - 14.0)))).collect();
            let steps = d
                .related
                .iter()
                .take(CARD_STEPS)
                .map(|r| {
                    let place = ctx.fonts_mut(|f| f.layout_no_wrap(step_place(r), FontId::monospace(11.0), theme::FAINT));
                    let label = ctx.fonts_mut(|f| f.layout_job(rich(&r.label, 12.5, theme::TEXT, (inner - 26.0 - place.size().x - 10.0).max(120.0))));
                    (label, place)
                })
                .collect();
            Block { sev: d.severity, source: d.source, code: p.code.map(str::to_string), text, notes, steps, more: d.related.len().saturating_sub(CARD_STEPS) }
        })
        .collect();
    let head_h = 20.0;
    // L'en-tête : gravité à gauche ; code de la règle (puce) et source à droite.
    let label_w = |b: &Block| ctx.fonts_mut(|f| f.layout_no_wrap(label(b.sev).to_string(), widgets::semibold(12.5), theme::TEXT).size().x) + 20.0;
    let right_w = |b: &Block| {
        let code = b.code.as_ref().map_or(0.0, |c| ctx.fonts_mut(|f| f.layout_no_wrap(c.clone(), FontId::monospace(11.5), theme::MUTED).size().x) + 12.0 + 8.0);
        code + ctx.fonts_mut(|f| f.layout_no_wrap(b.source.to_string(), widgets::medium(12.0), theme::FAINT).size().x)
    };
    let head_w = |b: &Block| label_w(b) + 24.0 + right_w(b);
    // Trop large pour une ligne : code et source sur la ligne suivante.
    let two_lines = |b: &Block| head_w(b) > inner;
    let steps_h = |b: &Block| if b.steps.is_empty() { 0.0 } else { 10.0 + 18.0 + b.steps.iter().map(|(l, _)| l.size().y.max(18.0) + 3.0).sum::<f32>() + if b.more > 0 { 18.0 } else { 0.0 } };
    let block_h = |b: &Block| head_h + if two_lines(b) { head_h } else { 0.0 } + 6.0 + b.text.size().y + b.notes.iter().map(|n| n.size().y + 4.0).sum::<f32>() + if b.notes.is_empty() { 0.0 } else { 6.0 } + steps_h(b);
    let content_w = blocks
        .iter()
        .map(|b| b.text.size().x.max(b.notes.iter().map(|n| n.size().x + 14.0).fold(0.0, f32::max)).max(b.steps.iter().map(|(l, p)| l.size().x + p.size().x + 36.0).fold(0.0, f32::max)).max(260.0).max(if two_lines(b) { label_w(b).max(right_w(b)) } else { head_w(b) }))
        .fold(0.0, f32::max)
        .min(inner);
    let w = content_w + pad.x * 2.0 + 4.0;
    // Une inspection avec code : comment changer sa gravité ; un chemin : comment le parcourir.
    let hint_text = if blocks.iter().any(|b| !b.steps.is_empty()) {
        Some(t("Alt-Entrée : le chemin en multibuffer, ou la gravité"))
    } else {
        blocks.iter().any(|b| b.code.is_some()).then(|| t("Alt-Entrée ou clic droit dans Problèmes : changer la gravité"))
    };
    let hint = hint_text.map(|h| ctx.fonts_mut(|f| f.layout_no_wrap(h.to_string(), FontId::proportional(11.5), theme::FAINT)));
    let h = blocks.iter().map(block_h).sum::<f32>() + (blocks.len() - 1) as f32 * 17.0 + pad.y * 2.0 + hint.as_ref().map_or(0.0, |g| g.size().y + 10.0);
    let mut min = anchor + vec2(-8.0, 6.0);
    min.x = min.x.min(screen.right() - w - 8.0).max(screen.left() + 8.0);
    if min.y + h > screen.bottom() - 8.0 {
        min.y = (anchor.y - h - 30.0).max(screen.top() + 8.0);
    }
    let r = Rect::from_min_size(min, vec2(w, h));
    let layer = egui::LayerId::new(egui::Order::Tooltip, ui.scope_id().with("diag-card"));
    let p = ctx.layer_painter(layer);
    let worst = blocks[0].sev.color();
    p.add(egui::Shadow { offset: [0, 10], blur: 28, spread: 0, color: Color32::from_black_alpha(150) }.as_shape(r, 8.0));
    p.rect(r, 8.0, theme::mix(theme::SOLID, worst, 0.035), Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
    // Liseré de gravité à gauche, dans l'arrondi.
    p.rect_filled(Rect::from_min_size(r.min + vec2(1.0, 1.0), vec2(3.0, r.height() - 2.0)), egui::CornerRadius { nw: 7, sw: 7, ne: 0, se: 0 }, worst);
    let x0 = r.left() + pad.x + 4.0;
    let mut y = r.top() + pad.y;
    for (k, b) in blocks.iter().enumerate() {
        if k > 0 {
            y += 8.0;
            p.hline(x0..=r.right() - pad.x, y, Stroke::new(1.0, theme::BORDER));
            y += 9.0;
        }
        let color = b.sev.color();
        let cy = y + head_h / 2.0;
        badge(&p, pos2(x0 + 7.0, cy), 13.0, b.sev);
        p.text(pos2(x0 + 20.0, cy), Align2::LEFT_CENTER, label(b.sev), widgets::semibold(12.5), color);
        // À droite : le code de la règle (puce) puis la source ; sur la ligne suivante si
        // l'en-tête ne tient pas.
        let cy = if two_lines(b) {
            y += head_h;
            y + head_h / 2.0
        } else {
            cy
        };
        let mut right = r.right() - pad.x;
        if let Some(code) = &b.code {
            let g = ctx.fonts_mut(|f| f.layout_no_wrap(code.clone(), FontId::monospace(11.5), theme::MUTED));
            let cr = Rect::from_min_size(pos2(right - g.size().x - 12.0, cy - 9.0), vec2(g.size().x + 12.0, 18.0));
            p.rect(cr, 5.0, theme::RAISE_2, Stroke::new(1.0, theme::BORDER_STRONG), StrokeKind::Inside);
            p.galley(pos2(cr.left() + 6.0, cy - g.size().y / 2.0), g, theme::MUTED);
            right = cr.left() - 8.0;
        }
        p.text(pos2(right, cy), Align2::RIGHT_CENTER, b.source, widgets::medium(12.0), theme::FAINT);
        y += head_h + 6.0;
        p.galley(pos2(x0, y), b.text.clone(), theme::TEXT);
        y += b.text.size().y;
        if !b.notes.is_empty() {
            y += 6.0;
            for n in &b.notes {
                // Conseil : flèche discrète en retrait.
                p.text(pos2(x0, y + 1.0), Align2::LEFT_TOP, "→", FontId::proportional(12.5), theme::FAINT);
                p.galley(pos2(x0 + 14.0, y), n.clone(), theme::MUTED);
                y += n.size().y + 4.0;
            }
        }
        if !b.steps.is_empty() {
            // Le chemin : des pastilles numérotées reliées par un fil, le lieu à droite.
            y += 10.0;
            p.text(pos2(x0, y + 9.0), Align2::LEFT_CENTER, t("Chemin du problème"), widgets::semibold(11.5), theme::MUTED);
            y += 18.0;
            let color = b.sev.color();
            let cx = x0 + 8.0;
            let first_c = y + 9.0;
            let mut last_c = first_c;
            let mut rows = Vec::new();
            for (k, (label, place)) in b.steps.iter().enumerate() {
                let h = label.size().y.max(18.0);
                rows.push((k + 1, y, label, place));
                last_c = y + 9.0;
                y += h + 3.0;
            }
            if rows.len() > 1 {
                p.vline(cx, first_c..=last_c, Stroke::new(1.5, widgets::alpha(color, 0.35)));
            }
            for (k, ry, label, place) in rows {
                let c = pos2(cx, ry + 9.0);
                p.circle_filled(c, 7.5, color);
                p.text(c, Align2::CENTER_CENTER, k.to_string(), widgets::semibold(10.0), theme::SOLID);
                p.galley(pos2(x0 + 22.0, ry + (18.0 - label.rows.first().map_or(label.size().y, |r| r.height())) / 2.0), label.clone(), theme::TEXT);
                p.galley(pos2(r.right() - pad.x - place.size().x, ry + (18.0 - place.size().y) / 2.0), place.clone(), theme::FAINT);
            }
            if b.more > 0 {
                p.text(pos2(x0 + 22.0, y + 8.0), Align2::LEFT_CENTER, crate::i18n::tr!("… et {} autres étapes", b.more), FontId::proportional(11.5), theme::FAINT);
                y += 18.0;
            }
        }
    }
    if let Some(g) = hint {
        p.galley(pos2(x0, y + 8.0), g, theme::FAINT);
    }
}

/// Les compteurs de la barre d'état : pastille et nombre, en sourdine à zéro. Renvoie la zone.
/// L'icône d'une gravité : au trait fin, pâle, quand elle n'est pas active (rien à
/// signaler, message passé) ; pleine et plus lumineuse quand elle l'est.
pub fn sev_icon(p: &Painter, rect: Rect, sev: Severity, active: bool) {
    if active {
        badge(p, rect.center(), rect.width().min(rect.height()) - 1.0, sev);
    } else {
        let icon = match sev {
            Severity::Error => crate::icons::Icon::SevError,
            Severity::Warning => crate::icons::Icon::SevWarning,
            _ => crate::icons::Icon::SevInfo,
        };
        crate::icons::paint(p, icon, rect, theme::mix(theme::MUTED, sev.color(), 0.45));
    }
}

pub fn counters(ui: &mut Ui, errors: usize, warnings: usize) -> egui::Response {
    let font = widgets::medium(12.0);
    let ge = ui.fonts_mut(|f| f.layout_no_wrap(errors.to_string(), font.clone(), theme::TEXT));
    let gw = ui.fonts_mut(|f| f.layout_no_wrap(warnings.to_string(), font.clone(), theme::TEXT));
    let w = 8.0 + 12.0 + 5.0 + ge.size().x + 12.0 + 12.0 + 5.0 + gw.size().x + 8.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 20.0), egui::Sense::click());
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(rect, 5.0, theme::RAISE);
    }
    let cy = rect.center().y;
    let mut x = rect.left() + 8.0;
    for (n, g, sev) in [(errors, ge, Severity::Error), (warnings, gw, Severity::Warning)] {
        let quiet = n == 0;
        let c = pos2(x + 6.0, cy);
        // À zéro : l'icône au trait, pâle ; sinon pleine.
        sev_icon(p, Rect::from_center_size(c, vec2(13.0, 13.0)), sev, !quiet);
        x += 17.0;
        let w = g.size().x;
        p.galley(pos2(x, cy - g.size().y / 2.0), g, if quiet { theme::FAINT } else { theme::TEXT });
        x += w + 12.0;
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_code_and_notes() {
        let p = parts("Call to method bar() on an unknown class Foo. [class.notFound]\n→ Learn more at https://phpstan.org/x");
        assert_eq!(p.text, "Call to method bar() on an unknown class Foo.");
        assert_eq!(p.code, Some("class.notFound"));
        assert_eq!(p.notes, vec!["Learn more at https://phpstan.org/x"]);
        let p = parts("Undefined function 'undefined_fn'.");
        assert_eq!((p.text, p.code, p.notes.len()), ("Undefined function 'undefined_fn'.", None, 0));
        // Des crochets qui ne sont pas un code restent dans le texte.
        assert_eq!(parts("Expected type [int, string]").code, None);
    }

    #[test]
    fn quotes_become_code() {
        let job = rich("Undefined function 'undefined_fn' in l'objet $foo, see https://x.y/z.", 13.0, theme::TEXT, 400.0);
        let pieces: Vec<&str> = job.sections.iter().map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0]).collect();
        assert!(pieces.contains(&" undefined_fn "), "{pieces:?}");
        assert!(pieces.contains(&"$foo"), "{pieces:?}");
        assert!(pieces.contains(&"https://x.y/z"), "{pieces:?}");
        assert!(pieces.iter().any(|p| p.contains("l'objet")), "{pieces:?}");
    }
}
