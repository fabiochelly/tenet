//! Résolution des conflits git en trois volets : à gauche notre version (HEAD), à droite la
//! leur (la branche fusionnée), au centre le résultat. Chaque conflit se règle d'un clic
//! (garder la nôtre, la leur, les deux) ; le texte commun entre les conflits est replié.
//! « Enregistrer et marquer résolu » écrit le fichier et le passe à `git add`.

use std::path::PathBuf;

use tenet_core::{Document, Highlight, Language};
use egui::{Align2, Color32, FontId, Key, Modifiers, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::editor::{Metrics, layout_line};
use crate::i18n::{t, tr};
use crate::{icons, theme, widgets};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Ours,
    Theirs,
    OursThenTheirs,
    TheirsThenOurs,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Segment {
    Common(Vec<String>),
    Conflict { ours: Vec<String>, base: Option<Vec<String>>, theirs: Vec<String>, choice: Option<Choice> },
}

/// Découpe un fichier aux marqueurs de conflit (`<<<<<<<`, `|||||||`, `=======`, `>>>>>>>`).
/// Renvoie les segments et les noms des deux côtés.
pub fn parse(text: &str) -> (Vec<Segment>, String, String) {
    let mut out = Vec::new();
    let mut common = Vec::new();
    let (mut ours_name, mut theirs_name) = (String::new(), String::new());
    let mut lines = text.split('\n').peekable();
    while let Some(l) = lines.next() {
        let Some(name) = l.strip_prefix("<<<<<<<") else {
            common.push(l.to_string());
            continue;
        };
        if ours_name.is_empty() {
            ours_name = name.trim().to_string();
        }
        let (mut ours, mut base, mut theirs) = (Vec::new(), None::<Vec<String>>, Vec::new());
        let mut part = 0; // 0 nôtre, 1 base, 2 leur
        let mut closed = false;
        for l in lines.by_ref() {
            if l.starts_with("|||||||") && part == 0 {
                part = 1;
                base = Some(Vec::new());
            } else if l.starts_with("=======") && part < 2 {
                part = 2;
            } else if let Some(n) = l.strip_prefix(">>>>>>>").filter(|_| part == 2) {
                if theirs_name.is_empty() {
                    theirs_name = n.trim().to_string();
                }
                closed = true;
                break;
            } else {
                match part {
                    0 => ours.push(l.to_string()),
                    1 => base.get_or_insert_with(Vec::new).push(l.to_string()),
                    _ => theirs.push(l.to_string()),
                }
            }
        }
        if !closed {
            // Marqueur sans fin : on garde le texte tel quel.
            common.push(l.to_string());
            common.extend(ours);
            continue;
        }
        if !common.is_empty() {
            out.push(Segment::Common(std::mem::take(&mut common)));
        }
        out.push(Segment::Conflict { ours, base, theirs, choice: None });
    }
    out.push(Segment::Common(common));
    (out, ours_name, theirs_name)
}

/// Le texte du fichier ; un conflit non réglé garde ses marqueurs.
pub fn assemble(segs: &[Segment], ours_name: &str, theirs_name: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for s in segs {
        match s {
            Segment::Common(c) => lines.extend(c.iter().cloned()),
            Segment::Conflict { ours, base, theirs, choice } => match choice {
                Some(Choice::Ours) => lines.extend(ours.iter().cloned()),
                Some(Choice::Theirs) => lines.extend(theirs.iter().cloned()),
                Some(Choice::OursThenTheirs) => lines.extend(ours.iter().chain(theirs).cloned()),
                Some(Choice::TheirsThenOurs) => lines.extend(theirs.iter().chain(ours).cloned()),
                None => {
                    lines.push(format!("<<<<<<< {ours_name}"));
                    lines.extend(ours.iter().cloned());
                    if let Some(b) = base {
                        lines.push("|||||||".into());
                        lines.extend(b.iter().cloned());
                    }
                    lines.push("=======".into());
                    lines.extend(theirs.iter().cloned());
                    lines.push(format!(">>>>>>> {theirs_name}"));
                }
            },
        }
    }
    lines.join("\n")
}

type Spans = Vec<(usize, usize, Highlight)>;

pub struct MergeTab {
    pub title: String,
    pub path: PathBuf,
    lang: Language,
    segs: Vec<Segment>,
    ours_name: String,
    theirs_name: String,
    /// Couleurs par (segment, côté) : 0 nôtre, 1 leur, 2 résultat, 3 commun.
    spans: std::collections::HashMap<(usize, u8), std::sync::Arc<Vec<Spans>>>,
    current: usize,
    scroll_to: Option<usize>,
    /// Demandes à l'application : enregistrer ce texte et marquer le fichier résolu.
    pub save_request: Option<String>,
    pub open_request: bool,
}

impl MergeTab {
    pub fn new(path: PathBuf, text: &str) -> Self {
        let (segs, ours_name, theirs_name) = parse(text);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut tab = Self {
            title: tr!("{} — conflits", name),
            lang: Language::from_path(&path),
            path,
            segs,
            ours_name,
            theirs_name,
            spans: Default::default(),
            current: 0,
            scroll_to: None,
            save_request: None,
            open_request: false,
        };
        tab.scroll_to = tab.conflicts().first().copied();
        tab
    }

    fn conflicts(&self) -> Vec<usize> {
        self.segs.iter().enumerate().filter(|(_, s)| matches!(s, Segment::Conflict { .. })).map(|(i, _)| i).collect()
    }

    pub fn remaining(&self) -> usize {
        self.segs.iter().filter(|s| matches!(s, Segment::Conflict { choice: None, .. })).count()
    }

    fn set_all(&mut self, c: Choice) {
        for s in &mut self.segs {
            if let Segment::Conflict { choice, .. } = s
                && choice.is_none()
            {
                *choice = Some(c);
            }
        }
        self.spans.retain(|k, _| k.1 != 2);
    }

    /// Les couleurs de ces lignes, calculées une fois (partagées ensuite, pas copiées).
    fn lines_spans<S: AsRef<str>>(&mut self, key: (usize, u8), lines: &[S]) -> std::sync::Arc<Vec<Spans>> {
        if let Some(s) = self.spans.get(&key) {
            return s.clone();
        }
        let text = lines.iter().map(AsRef::as_ref).collect::<Vec<&str>>().join("\n");
        let doc = Document::new(&text, self.lang);
        let s = std::sync::Arc::new(doc.highlight_lines(0..lines.len()));
        self.spans.insert(key, s.clone());
        s
    }

    pub fn show(&mut self, ui: &mut Ui, m: &Metrics) {
        let ctx = ui.ctx().clone();
        let full = ui.available_rect_before_wrap();
        let pad = 10.0;
        let conflicts = self.conflicts();
        let remaining = self.remaining();

        // Clavier : ↑ ↓ conflit précédent / suivant ; ← nôtre, → leur.
        let free = ctx.memory(|mm| mm.focused().is_none());
        if free && !conflicts.is_empty() {
            let (up, down, left, right) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::ArrowLeft), i.consume_key(Modifiers::NONE, Key::ArrowRight)));
            if up && self.current > 0 {
                self.current -= 1;
                self.scroll_to = Some(conflicts[self.current]);
            }
            if down && self.current + 1 < conflicts.len() {
                self.current += 1;
                self.scroll_to = Some(conflicts[self.current]);
            }
            let pick = if left { Some(Choice::Ours) } else if right { Some(Choice::Theirs) } else { None };
            if let Some(c) = pick
                && let Some(Segment::Conflict { choice, .. }) = self.segs.get_mut(conflicts[self.current.min(conflicts.len() - 1)])
            {
                *choice = Some(c);
                self.spans.retain(|k, _| k.1 != 2);
                // Puis le conflit suivant non réglé.
                if let Some(k) = (0..conflicts.len()).find(|&k| matches!(self.segs[conflicts[k]], Segment::Conflict { choice: None, .. })) {
                    self.current = k;
                    self.scroll_to = Some(conflicts[k]);
                }
            }
        }

        // ---- en-tête
        let hr = Rect::from_min_size(pos2(full.min.x + pad, full.min.y + pad), vec2(full.width() - 2.0 * pad, 52.0));
        let pt = ui.painter().clone();
        pt.rect(hr, 8.0, theme::SOLID, Stroke::new(1.0, theme::BORDER), StrokeKind::Inside);
        let cy = hr.center().y;
        let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        icons::paint_color(&pt, icons::file_icon(&name), Rect::from_min_size(pos2(hr.min.x + 14.0, cy - 8.0), vec2(16.0, 16.0)));
        let g = pt.layout_no_wrap(name, widgets::medium(14.0), theme::TEXT);
        let gw = g.size().x;
        pt.galley(pos2(hr.min.x + 40.0, cy - g.size().y / 2.0), g, theme::TEXT);
        let (label, color) = if remaining == 0 { (t("Tous les conflits sont réglés").to_string(), theme::SUCCESS) } else { (tr!("{} conflit(s) à régler sur {}", remaining, conflicts.len()), theme::WARNING) };
        let lg = pt.layout_no_wrap(label, widgets::semibold(12.0), color);
        let pill = Rect::from_min_size(pos2(hr.min.x + 52.0 + gw, cy - 11.0), vec2(lg.size().x + 18.0, 22.0));
        pt.rect_filled(pill, 11.0, color.gamma_multiply(0.16));
        pt.galley(pos2(pill.min.x + 9.0, cy - lg.size().y / 2.0), lg, color);
        let mut rx = hr.max.x - 10.0;
        let mut button = |label: &str, primary: bool, enabled: bool, id: &str| -> bool {
            let g = pt.layout_no_wrap(label.to_string(), widgets::semibold(12.0), theme::TEXT);
            let r = Rect::from_min_max(pos2(rx - g.size().x - 24.0, cy - 14.0), pos2(rx, cy + 14.0));
            let resp = ui.interact(r, ui.scope_id().with(id), if enabled { Sense::click() } else { Sense::hover() });
            let h = widgets::ease(&ctx, resp.id, resp.hovered() && enabled);
            let (fill, border, text) = if primary && enabled { (theme::mix(theme::ACCENT, theme::ACCENT_TEXT, h * 0.25), theme::ACCENT, Color32::WHITE) } else { (theme::mix(theme::RAISE, theme::RAISE_2, h), theme::BORDER_STRONG, if enabled { theme::TEXT } else { theme::FAINT }) };
            pt.rect(r, 7.0, fill, Stroke::new(1.0, border), StrokeKind::Inside);
            pt.galley(pos2(r.min.x + 12.0, cy - g.size().y / 2.0), g, text);
            rx = r.min.x - 8.0;
            enabled && resp.clicked()
        };
        if button(t("Enregistrer et marquer résolu"), true, remaining == 0, "merge-save") {
            self.save_request = Some(assemble(&self.segs, &self.ours_name, &self.theirs_name));
        }
        if button(t("Tout prendre à droite"), false, remaining > 0, "merge-theirs") {
            self.set_all(Choice::Theirs);
        }
        if button(t("Tout prendre à gauche"), false, remaining > 0, "merge-ours") {
            self.set_all(Choice::Ours);
        }
        if button(t("Ouvrir dans l'éditeur"), false, true, "merge-open") {
            self.open_request = true;
        }

        // ---- titres des volets
        let body = Rect::from_min_max(pos2(full.min.x + pad, hr.max.y + 8.0), pos2(full.max.x - pad, full.max.y - pad - 24.0));
        let gap = 10.0;
        let col_w = ((body.width() - 2.0 * gap) / 3.0).floor();
        let xs = [body.min.x, body.min.x + col_w + gap, body.min.x + 2.0 * (col_w + gap)];
        let titles = [
            (tr!("Notre version ({})", if self.ours_name.is_empty() { "HEAD" } else { &self.ours_name }), theme::ACCENT_TEXT),
            (t("Résultat").to_string(), theme::TEXT),
            (tr!("Leur version ({})", if self.theirs_name.is_empty() { "?" } else { &self.theirs_name }), Color32::from_rgb(0xbb, 0x9a, 0xf7)),
        ];
        for (k, (title, c)) in titles.iter().enumerate() {
            let r = Rect::from_min_size(pos2(xs[k], body.min.y), vec2(col_w, 26.0));
            pt.rect_filled(r, 6.0, theme::RAISE);
            let mut job = egui::text::LayoutJob::simple_singleline(title.clone(), widgets::semibold(12.0), *c);
            job.wrap = egui::text::TextWrapping { max_width: col_w - 20.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            let g = pt.layout_job(job);
            pt.galley(pos2(r.min.x + 10.0, r.center().y - g.size().y / 2.0), g, *c);
        }
        let list = Rect::from_min_max(pos2(body.min.x, body.min.y + 32.0), body.max);
        let foot = pos2(full.min.x + pad + 4.0, full.max.y - pad - 10.0);
        pt.text(foot, Align2::LEFT_CENTER, t("↑ ↓ : conflit précédent / suivant  ·  ← : garder la nôtre  ·  → : garder la leur  ·  le texte commun est replié"), FontId::proportional(11.5), theme::FAINT);

        // ---- segments
        let line_h = m.line_h;
        // Emprunté le temps du dessin (et non copié : toutes les lignes du fichier à chaque image).
        let segs = std::mem::take(&mut self.segs);
        let mut set: Option<(usize, Option<Choice>)> = None;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list));
        let mut area = egui::ScrollArea::vertical().id_salt("merge-scroll").auto_shrink([false, false]);
        // Hauteurs connues d'avance (sans rien mettre en page) : on peut viser un conflit, et
        // seuls les segments visibles sont parcourus (des milliers de conflits).
        let mut tops: Vec<f32> = Vec::with_capacity(segs.len() + 1);
        let mut y = 0.0f32;
        for (i, s) in segs.iter().enumerate() {
            tops.push(y);
            y += self.seg_height(s, i, segs.len(), line_h) + 8.0;
        }
        let total_h = (y - 8.0).max(0.0);
        tops.push(y);
        if let Some(target) = self.scroll_to.take()
            && let Some(&ty) = tops.get(target)
        {
            area = area.vertical_scroll_offset((ty - 40.0).max(0.0));
        }
        area.show_viewport(&mut child, |ui, vp| {
            ui.set_min_size(vec2(list.width(), total_h));
            let origin = ui.max_rect().min;
            let first = tops.partition_point(|&t| t <= vp.min.y).saturating_sub(1);
            for (i, s) in segs.iter().enumerate().skip(first) {
                if tops[i] > vp.max.y {
                    break;
                }
                let h = tops[i + 1] - tops[i] - 8.0;
                let r = Rect::from_min_size(origin + vec2(0.0, tops[i]), vec2(list.width(), h));
                if !ui.is_rect_visible(r) {
                    continue;
                }
                // Les lignes d'un long conflit : seulement celles qui peuvent se voir.
                let clip = ui.clip_rect();
                let shown = |top: f32, n: usize| -> std::ops::Range<usize> {
                    let a = (((clip.top() - top) / line_h).floor().max(0.0) as usize).min(n);
                    let z = ((((clip.bottom() - top) / line_h).ceil().max(0.0) as usize) + 1).min(n);
                    a..z.max(a)
                };
                let x = |k: usize| r.min.x + (xs[k] - list.min.x);
                match s {
                    Segment::Common(lines) => {
                        // Contexte : 3 lignes au plus de chaque côté d'un conflit.
                        let shown = context_lines(lines, i, segs.len());
                        let spans = self.lines_spans((i, 3), lines);
                        let mut y = r.min.y;
                        for item in shown {
                            match item {
                                Some(li) => {
                                    for k in 0..3 {
                                        let cr = Rect::from_min_size(pos2(x(k), y), vec2(col_w, line_h));
                                        draw_line(ui, m, cr, &lines[li], spans.get(li).map_or(&[][..], |v| v.as_slice()), None);
                                    }
                                }
                                None => {
                                    let hidden = lines.len().saturating_sub(6);
                                    for k in 0..3 {
                                        let cr = Rect::from_min_size(pos2(x(k), y), vec2(col_w, line_h));
                                        ui.painter().rect_filled(cr, 4.0, theme::SOLID);
                                        ui.painter().text(cr.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, tr!("{} lignes communes", hidden), FontId::proportional(11.5), theme::FAINT);
                                    }
                                }
                            }
                            y += line_h;
                        }
                    }
                    Segment::Conflict { ours, theirs, choice, .. } => {
                        let k_index = conflicts.iter().position(|&c| c == i).unwrap_or(0);
                        let cur = k_index == self.current;
                        let ours_c = theme::ACCENT;
                        let theirs_c = Color32::from_rgb(0xbb, 0x9a, 0xf7);
                        let resolved = choice.is_some();
                        let frame_c = if resolved { theme::SUCCESS } else { theme::WARNING };
                        // Fond des trois volets.
                        for (k, c) in [(0usize, ours_c), (1, frame_c), (2, theirs_c)] {
                            let cr = Rect::from_min_size(pos2(x(k), r.min.y), vec2(col_w, h));
                            ui.painter().rect(cr, 6.0, c.gamma_multiply(if cur { 0.13 } else { 0.08 }), Stroke::new(if cur { 1.5 } else { 1.0 }, c.gamma_multiply(if cur { 0.9 } else { 0.5 })), StrokeKind::Inside);
                        }
                        let ours_sp = self.lines_spans((i, 0), ours);
                        let theirs_sp = self.lines_spans((i, 1), theirs);
                        let top = r.min.y + 30.0;
                        for li in shown(top, ours.len()) {
                            draw_line(ui, m, Rect::from_min_size(pos2(x(0), top + li as f32 * line_h), vec2(col_w, line_h)), &ours[li], &ours_sp[li], None);
                        }
                        for li in shown(top, theirs.len()) {
                            draw_line(ui, m, Rect::from_min_size(pos2(x(2), top + li as f32 * line_h), vec2(col_w, line_h)), &theirs[li], &theirs_sp[li], None);
                        }
                        // Boutons des volets latéraux.
                        let btn = |rect: Rect, label: &str, id: (usize, u8), tint: Color32| -> bool {
                            let resp = ui.interact(rect, ui.scope_id().with(("merge-btn", id)), Sense::click());
                            let hh = widgets::ease(&ctx, resp.id, resp.hovered());
                            ui.painter().rect(rect, 5.0, theme::mix(theme::RAISE, tint.gamma_multiply(0.35), hh), Stroke::new(1.0, tint.gamma_multiply(0.7)), StrokeKind::Inside);
                            ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, widgets::semibold(11.5), theme::TEXT);
                            resp.clicked()
                        };
                        let bw = 150.0f32.min(col_w / 2.0 - 8.0);
                        if btn(Rect::from_min_size(pos2(x(0) + col_w - bw - 6.0, r.min.y + 4.0), vec2(bw, 22.0)), t("Garder la nôtre →"), (i, 0), ours_c) {
                            set = Some((i, Some(Choice::Ours)));
                        }
                        if btn(Rect::from_min_size(pos2(x(2) + 6.0, r.min.y + 4.0), vec2(bw, 22.0)), t("← Garder la leur"), (i, 1), theirs_c) {
                            set = Some((i, Some(Choice::Theirs)));
                        }
                        ui.painter().text(pos2(x(0) + 10.0, r.min.y + 15.0), Align2::LEFT_CENTER, tr!("Conflit {}", k_index + 1), widgets::semibold(11.5), ours_c);
                        // Centre : le résultat, ou les choix.
                        match choice {
                            Some(c) => {
                                let res: Vec<&String> = match c {
                                    Choice::Ours => ours.iter().collect(),
                                    Choice::Theirs => theirs.iter().collect(),
                                    Choice::OursThenTheirs => ours.iter().chain(theirs).collect(),
                                    Choice::TheirsThenOurs => theirs.iter().chain(ours).collect(),
                                };
                                let sp = self.lines_spans((i, 2), &res);
                                for li in shown(top, res.len()) {
                                    draw_line(ui, m, Rect::from_min_size(pos2(x(1), top + li as f32 * line_h), vec2(col_w, line_h)), res[li], &sp[li], None);
                                }
                                let what = match c {
                                    Choice::Ours => t("nôtre"),
                                    Choice::Theirs => t("leur"),
                                    Choice::OursThenTheirs => t("les deux (nôtre puis leur)"),
                                    Choice::TheirsThenOurs => t("les deux (leur puis nôtre)"),
                                };
                                ui.painter().text(pos2(x(1) + 10.0, r.min.y + 15.0), Align2::LEFT_CENTER, tr!("Réglé : {}", what), widgets::semibold(11.5), theme::SUCCESS);
                                if btn(Rect::from_min_size(pos2(x(1) + col_w - 86.0, r.min.y + 4.0), vec2(80.0, 22.0)), t("Annuler§défaire"), (i, 2), theme::BORDER_STRONG) {
                                    set = Some((i, None));
                                }
                            }
                            None => {
                                ui.painter().text(pos2(x(1) + 10.0, r.min.y + 15.0), Align2::LEFT_CENTER, t("À régler"), widgets::semibold(11.5), theme::WARNING);
                                let w = (col_w - 20.0).min(260.0);
                                let cx = x(1) + col_w / 2.0;
                                let mut y = top + 4.0;
                                for (label, c, id) in [
                                    (t("Les deux : nôtre puis leur"), Choice::OursThenTheirs, 3u8),
                                    (t("Les deux : leur puis nôtre"), Choice::TheirsThenOurs, 4u8),
                                ] {
                                    if y + 24.0 > r.max.y {
                                        break;
                                    }
                                    if btn(Rect::from_center_size(pos2(cx, y + 11.0), vec2(w, 22.0)), label, (i, id), theme::BORDER_STRONG) {
                                        set = Some((i, Some(c)));
                                    }
                                    y += 28.0;
                                }
                            }
                        }
                    }
                }
            }
        });
        self.segs = segs;
        if let Some((i, c)) = set {
            if let Some(Segment::Conflict { choice, .. }) = self.segs.get_mut(i) {
                *choice = c;
            }
            self.spans.retain(|k, _| !(k.0 == i && k.1 == 2));
            if let Some(k) = conflicts.iter().position(|&x| x == i) {
                self.current = k;
            }
        }
    }

    fn seg_height(&self, s: &Segment, i: usize, n: usize, line_h: f32) -> f32 {
        match s {
            Segment::Common(lines) => {
                // Comme `context_lines`, sans rien allouer.
                let (head, tail) = (if i == 0 { 0 } else { 3 }, if i + 1 == n { 0 } else { 3 });
                let len = lines.len();
                let count = if len <= head + tail + 1 { len } else { head + tail + 1 };
                count as f32 * line_h
            }
            Segment::Conflict { ours, theirs, choice, .. } => {
                let res = match choice {
                    Some(Choice::Ours) => ours.len(),
                    Some(Choice::Theirs) => theirs.len(),
                    Some(_) => ours.len() + theirs.len(),
                    None => 2,
                };
                34.0 + (ours.len().max(theirs.len()).max(res).max(2) as f32) * line_h + 8.0
            }
        }
    }
}

/// Les lignes communes affichées : 3 au plus de part et d'autre (rien avant le premier
/// conflit ni après le dernier, au-delà de ces 3), `None` pour la rangée « N lignes communes ».
fn context_lines(lines: &[String], i: usize, n: usize) -> Vec<Option<usize>> {
    let len = lines.len();
    let (head, tail) = (if i == 0 { 0 } else { 3 }, if i + 1 == n { 0 } else { 3 });
    if len <= head + tail + 1 {
        return (0..len).map(Some).collect();
    }
    let mut v: Vec<Option<usize>> = (0..head).map(Some).collect();
    v.push(None);
    v.extend((len - tail..len).map(Some));
    v
}

fn draw_line(ui: &Ui, m: &Metrics, r: Rect, text: &str, spans: &[(usize, usize, Highlight)], _bg: Option<Color32>) {
    let laid = layout_line(ui, m, text, spans);
    let p = ui.painter().with_clip_rect(r.shrink2(vec2(6.0, 0.0)).intersect(ui.clip_rect()));
    p.galley(pos2(r.min.x + 10.0, r.min.y + (r.height() - laid.galley.size().y) / 2.0), laid.galley, theme::CODE_TEXT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_assemble_conflicts() {
        let text = "a\n<<<<<<< HEAD\nnous\n=======\neux\n>>>>>>> feature\nb\n<<<<<<< HEAD\nx\n||||||| base\nbase\n=======\ny\n>>>>>>> feature\nc";
        let (mut segs, o, th) = parse(text);
        assert_eq!((o.as_str(), th.as_str()), ("HEAD", "feature"));
        assert_eq!(segs.iter().filter(|s| matches!(s, Segment::Conflict { .. })).count(), 2);
        // Sans choix : le texte est rendu tel quel (marqueurs de base compris, sans leur nom).
        assert!(assemble(&segs, &o, &th).contains("<<<<<<< HEAD\nnous\n=======\neux\n>>>>>>> feature"));
        if let Segment::Conflict { choice, .. } = &mut segs[1] {
            *choice = Some(Choice::Theirs);
        }
        if let Segment::Conflict { choice, base, .. } = &mut segs[3] {
            assert_eq!(base.as_deref(), Some(&["base".to_string()][..]));
            *choice = Some(Choice::OursThenTheirs);
        }
        assert_eq!(assemble(&segs, &o, &th), "a\neux\nb\nx\ny\nc");
    }
}
