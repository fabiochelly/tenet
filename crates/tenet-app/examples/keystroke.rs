//! Coût d'une frappe au milieu d'un fichier PHP : édition + réanalyse Tree-sitter incrémentale
//! + coloration et mise en page des 60 lignes visibles. Même protocole que le banc egui TextEdit.
//! cargo run --profile fast --example keystroke -- fichier.php

use std::time::Instant;

use tenet_core::{Document, Language};
use egui::text::{LayoutJob, TextFormat};

fn main() {
    let path = std::env::args().nth(1).expect("fichier");
    let base = std::fs::read_to_string(&path).unwrap();
    let ctx = egui::Context::default();
    let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
    let font = egui::FontId::monospace(15.0);
    for target in [1458usize, 4749, 10842, 20000] {
        let mut lines: Vec<&str> = base.lines().collect();
        while lines.len() < target {
            let l = lines.clone();
            lines.extend(l);
        }
        lines.truncate(target);
        let mut doc = Document::new(&lines.join("\n"), Language::Php);
        let mid_line = target / 2;
        let p = doc.line_end(mid_line);
        doc.set_cursor(p, false);
        let mut times = Vec::new();
        let mut edits = Vec::new();
        for k in 0..42 {
            let t = Instant::now();
            doc.type_text(if k % 2 == 0 { "a" } else { "b" });
            let edit = t.elapsed().as_secs_f64() * 1000.0;
            let visible = mid_line.saturating_sub(30)..(mid_line + 30).min(doc.len_lines());
            let spans = doc.highlight_lines(visible.clone());
            for (i, line) in visible.enumerate() {
                let text = doc.line_text(line).into_owned();
                let mut job = LayoutJob::default();
                let mut at = 0;
                let byte = |c: usize| text.char_indices().nth(c).map_or(text.len(), |(b, _)| b);
                for &(s, e, _) in &spans[i] {
                    job.append(&text[byte(at)..byte(s)], 0.0, TextFormat::simple(font.clone(), egui::Color32::WHITE));
                    job.append(&text[byte(s)..byte(e)], 0.0, TextFormat::simple(font.clone(), egui::Color32::LIGHT_BLUE));
                    at = e;
                }
                job.append(&text[byte(at)..], 0.0, TextFormat::simple(font.clone(), egui::Color32::WHITE));
                std::hint::black_box(ctx.fonts_mut(|f| f.layout_job(job)));
            }
            if k >= 2 {
                edits.push(edit);
                times.push(t.elapsed().as_secs_f64() * 1000.0);
            }
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        edits.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("{target:>6} lignes : médiane {:.3} ms (dont édition + Tree-sitter {:.3} ms), pire {:.3} ms", times[times.len() / 2], edits[edits.len() / 2], times[times.len() - 1]);
    }
}
