//! Mise en page d'une ligne de code en un seul passage du façonnage : egui façonne (harfrust)
//! chaque section de couleur à part, et c'est ce passage, pas les glyphes, qui coûte
//! (≈ 100 000 instructions par section, contre ≈ 4 000 par glyphe ; une ligne de PHP a une
//! section par mot coloré). Les sections qui ne diffèrent que par la couleur sont fusionnées,
//! la ligne est mise en page une fois, puis chaque glyphe est recoloré : mêmes glyphes aux
//! mêmes places, mêmes couleurs. Sert aux lignes de la recherche et à celles de l'éditeur.

use std::sync::Arc;

use egui::text::{LayoutJob, LayoutSection, TextFormat};
use egui::{Color32, Galley, Stroke};

/// Deux caractères voisins que la police de code peut dessiner ensemble (ligatures et
/// variantes selon le contexte de Cascadia Code, Fira Code… : `=>`, `!=`, `2*3`, `A:B`,
/// `0x1F`, `#_`). Deux sections ainsi bordées ne se fusionnent pas : egui les façonne à part,
/// sans ligature entre elles, et la ligne doit rester dessinée de même.
pub(crate) fn may_join(a: u8, b: u8) -> bool {
    let sign = |c: u8| c.is_ascii_punctuation();
    let digit = |c: u8| c.is_ascii_digit();
    (sign(a) || digit(a)) && (sign(b) || digit(b))
        || (a == b':' && b.is_ascii_uppercase())
        || (b == b':' && a.is_ascii_uppercase())
        || (digit(a) && b.is_ascii_alphabetic())
        || (a.is_ascii_alphabetic() && digit(b))
}

/// Met en page `job` comme `lay` (la mise en page d'egui), mais en un seul passage du façonnage
/// par suite de sections qui ne diffèrent que par la couleur, puis en recolorant chaque glyphe.
///
/// Seules se fusionnent des sections de texte ASCII imprimable (un glyphe par caractère, de
/// gauche à droite ; les retours à la ligne d'un `job` qui coupe ses rangées dessus en plus,
/// sans glyphe), sans fond, soulignement ni barré, à la même police, au même espacement, à la
/// même hauteur de ligne et au même alignement ; une section fusionnée à la précédente n'a pas
/// d'espace de tête (celui de la première reste au début de la section fusionnée). Une mise en
/// page dont les glyphes ne correspondent pas un à un aux caractères est refaite comme avant.
pub(crate) fn layout(job: LayoutJob, lay: &mut dyn FnMut(LayoutJob) -> Arc<Galley>) -> Arc<Galley> {
    let newline_ok = job.break_on_newline;
    let printable = |b: u8| (0x20..0x7f).contains(&b) || (newline_ok && b == b'\n');
    let plain = |s: &LayoutSection, text: &str| {
        let f = &s.format;
        f.background == Color32::TRANSPARENT && f.background_stroke.is_empty() && f.underline == Stroke::NONE && f.strikethrough == Stroke::NONE && f.extra_letter_spacing == 0.0 && text.bytes().all(printable)
    };
    let same = |a: &TextFormat, b: &TextFormat| TextFormat { color: a.color, ..b.clone() } == *a;
    let text_of = |s: &LayoutSection| &job.text[s.byte_range.start.0..s.byte_range.end.0];
    // Les sections se suivent et couvrent tout le texte (`LayoutJob::append`).
    let contiguous = job.sections.first().is_some_and(|s| s.byte_range.start.0 == 0)
        && job.sections.windows(2).all(|w| w[0].byte_range.end == w[1].byte_range.start)
        && job.sections.last().is_some_and(|s| s.byte_range.end.0 == job.text.len());
    let mergeable = |k: usize| {
        let (a, b) = (&job.sections[k - 1], &job.sections[k]);
        b.leading_space == 0.0
            && a.wrap_indent == b.wrap_indent
            && plain(a, text_of(a))
            && plain(b, text_of(b))
            && same(&a.format, &b.format)
            && text_of(a).bytes().last().zip(text_of(b).bytes().next()).is_none_or(|(x, y)| !may_join(x, y))
    };
    if !contiguous || (!newline_ok && job.text.contains('\n')) || !(1..job.sections.len()).any(mergeable) {
        return lay(job);
    }
    // Le caractère et la couleur de chaque glyphe attendu (pas de glyphe pour un retour à la
    // ligne), et les sections fusionnées.
    let mut chars: Vec<(char, Color32)> = Vec::with_capacity(job.text.len());
    let mut merged = LayoutJob { text: job.text.clone(), sections: Vec::with_capacity(job.sections.len()), ..job.clone() };
    for (k, s) in job.sections.iter().enumerate() {
        let color = s.format.color;
        chars.extend(text_of(s).chars().filter(|&c| !(newline_ok && c == '\n')).map(|c| (c, color)));
        match merged.sections.last_mut() {
            Some(last) if k > 0 && mergeable(k) => last.byte_range.end = s.byte_range.end,
            _ => merged.sections.push(s.clone()),
        }
    }
    let wrap = merged.wrap.clone();
    let g = lay(merged.clone());
    // Un glyphe par caractère, dans l'ordre ; coupée (…), le dernier glyphe est le caractère de
    // débordement.
    let glyphs: usize = g.rows.iter().map(|r| r.glyphs.len()).sum();
    let overflow = job.wrap.overflow_character;
    let in_order = |n: usize| g.rows.iter().flat_map(|r| r.glyphs.iter()).take(n).zip(&chars).all(|(gl, c)| gl.chr == c.0);
    let ok = if g.elided {
        glyphs <= chars.len() + 1 && g.rows.last().and_then(|r| r.glyphs.last()).map(|gl| Some(gl.chr)) == Some(overflow) && in_order(glyphs.saturating_sub(1))
    } else {
        glyphs == chars.len() && in_order(glyphs)
    };
    if !ok {
        return lay(job);
    }
    // Sa couleur, chez egui : celle du dernier caractère gardé, ou, si la place du « … » a
    // fait retirer des caractères, celle du premier retiré. Seulement s'ils diffèrent : la
    // ligne coupée sans caractère de débordement dit combien la rangée en avait.
    let kept = glyphs.saturating_sub(1);
    let mut overflow_color = chars.get(kept.saturating_sub(1).min(chars.len().saturating_sub(1))).map_or(Color32::TRANSPARENT, |c| c.1);
    if g.elided && kept < chars.len() && chars[kept].1 != overflow_color {
        merged.wrap = egui::text::TextWrapping { overflow_character: None, ..wrap };
        let row: usize = lay(merged).rows.iter().map(|r| r.glyphs.len()).sum();
        if row > kept {
            overflow_color = chars[kept].1;
        }
    }
    let mut g = (*g).clone();
    let mut k = 0;
    for placed in &mut g.rows {
        let row = Arc::make_mut(&mut placed.row);
        let mesh = &mut row.visuals.mesh;
        for glyph in &row.glyphs {
            let color = if g.elided && k == kept { overflow_color } else { chars[k].1 };
            k += 1;
            if glyph.uv_rect.is_nothing() {
                continue;
            }
            let v = glyph.first_vertex as usize;
            for vert in mesh.vertices.iter_mut().skip(v).take(4) {
                vert.color = color;
            }
        }
    }
    Arc::new(g)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme;

    /// Les ligatures de la police de code (Cascadia Code…) : chaque paire de caractères, et
    /// chaque suite de trois caractères dont au moins deux signes ou chiffres, coupée entre
    /// deux couleurs, dessinée comme avant (≈ 15 s, d'où `#[ignore]`).
    #[test]
    #[ignore]
    fn ligatures_across_colours() {
        let ctx = egui::Context::default();
        crate::fonts::install(&ctx, None, None);
        theme::apply_style(&ctx, 15.0, 14.0);
        let printable: Vec<char> = (b' '..=b'~').map(char::from).collect();
        let mut cases: Vec<(String, usize)> = Vec::new();
        for &a in &printable {
            for &b in &printable {
                for ctx_s in [("x", "x"), ("1", "2"), (" ", " ")] {
                    let t = format!("{}{a}{b}{}", ctx_s.0, ctx_s.1);
                    cases.push((t, 2));
                }
            }
        }
        for &a in &printable {
            for &b in &printable {
                for &c in &printable {
                    if [a, b, c].iter().filter(|c| c.is_ascii_punctuation() || c.is_ascii_digit() || **c == ':').count() < 2 {
                        continue;
                    }
                    let t = format!("x{a}{b}{c}x");
                    cases.push((t.clone(), 2));
                    cases.push((t, 3));
                }
            }
        }
        let mut differ = Vec::new();
        let font = egui::FontId::monospace(14.0);
        let _ = ctx.run_pass(egui::RawInput::default(), |ctx| {
            let pt = ctx.layer_painter(egui::LayerId::background());
            for (t, cut) in &cases {
                let mut job = LayoutJob::default();
                job.append(&t[..*cut], 0.0, egui::TextFormat { font_id: font.clone(), color: egui::Color32::RED, ..Default::default() });
                job.append(&t[*cut..], 0.0, egui::TextFormat { font_id: font.clone(), color: egui::Color32::GREEN, ..Default::default() });
                let a = pt.layout_job(job.clone());
                let b = layout(job, &mut |j| pt.layout_job(j));
                let g = |x: &egui::Galley| x.rows.iter().flat_map(|r| r.glyphs.iter().map(|g| (g.chr, g.pos, g.uv_rect.min, g.uv_rect.size))).collect::<Vec<_>>();
                if g(&a) != g(&b) {
                    differ.push(format!("{:?}|{:?}", &t[..*cut], &t[*cut..]));
                }
            }
        });
        let class = |c: char| if c.is_ascii_alphabetic() || c == '_' { 'a' } else if c.is_ascii_digit() { '9' } else if c == ' ' { ' ' } else { '!' };
        let mut kinds = std::collections::BTreeMap::<String, usize>::new();
        for d in &differ {
            let (l, r) = d.split_once('|').unwrap();
            let l: String = serde_json::from_str(l).unwrap();
            let r: String = serde_json::from_str(r).unwrap();
            let (x, y) = (l.chars().last().unwrap(), r.chars().next().unwrap());
            *kinds.entry(format!("{}{}", class(x), class(y))).or_default() += 1;
            if class(x) != '!' || class(y) != '!' {
                eprintln!("hors signes : {l:?}|{r:?}");
            }
        }
        eprintln!("{} cas, {} différents : {kinds:?}", cases.len(), differ.len());
        assert!(differ.is_empty());
    }
}
