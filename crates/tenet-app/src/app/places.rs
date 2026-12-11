//! Emplacements récents (Ctrl-Maj-E) : les endroits où l'on a modifié le code ou d'où l'on
//! est parti, chacun avec un extrait, filtrables ; et le fil d'Ariane (espace de noms ›
//! classe › méthode) au-dessus de l'éditeur, cliquable.

use super::*;

/// Un emplacement récent : fichier, ligne, position (caractères), modifié ?
#[derive(Clone, Debug)]
pub(super) struct Loc {
    pub path: PathBuf,
    pub line: usize,
    pub pos: usize,
    pub edited: bool,
}

/// Un emplacement prêt à afficher.
pub(super) struct LocView {
    loc: Loc,
    name: String,
    context: String,
    /// (numéro de ligne, texte) autour de la ligne visée.
    snippet: Vec<(usize, String)>,
    /// Texte en minuscules pour le filtre.
    hay: String,
}

pub(super) enum LocOutcome {
    None,
    Open(PathBuf, usize),
}

/// La fonction ou méthode qui contient la ligne, d'après la structure : « Classe::méthode ».
fn context_of(outline: &[tenet_core::outline::OutlineItem], line: usize) -> String {
    let mut chain: Vec<&tenet_core::outline::OutlineItem> = outline.iter().filter(|i| i.top_line <= line && line <= i.end_line).collect();
    chain.sort_by_key(|i| i.depth);
    chain.iter().map(|i| i.name.as_str()).collect::<Vec<_>>().join("::")
}

impl App {
    /// Retient un emplacement (le plus récent d'abord ; un voisin du même fichier est remplacé).
    pub(super) fn note_location(&mut self, path: &Path, line: usize, pos: usize, edited: bool) {
        if let Some(i) = self.recent_locs.iter().position(|l| l.path == path && l.line.abs_diff(line) <= 4) {
            let mut l = self.recent_locs.remove(i);
            l.edited |= edited;
            (l.line, l.pos) = (line, pos);
            self.recent_locs.insert(0, l);
        } else {
            self.recent_locs.insert(0, Loc { path: path.to_path_buf(), line, pos, edited });
            self.recent_locs.truncate(80);
        }
    }

    /// Chaque image : une modification du document actif est un emplacement modifié.
    pub(super) fn track_edits(&mut self) {
        let cur = match self.tabs.get(self.active) {
            Some(Tab::Editor(t)) => t.doc.path.clone().map(|p| (p, t.doc.version(), t.doc.line_of(t.doc.primary().head), t.doc.primary().head)),
            _ => None,
        };
        let Some((p, v, line, pos)) = cur else { return };
        if let Some((lp, lv)) = &self.loc_edit
            && *lp == p
            && *lv != v
        {
            self.note_location(&p, line, pos, true);
        }
        self.loc_edit = Some((p, v));
    }

    /// Ctrl-Maj-E : la liste, avec un extrait de chaque emplacement (onglets ouverts, sinon
    /// le fichier sur le disque). Une deuxième fois : seulement les modifications.
    pub(super) fn open_recent_locations(&mut self) {
        if let Overlay::RecentLocs { edited_only, selected, .. } = &mut self.overlay {
            *edited_only = !*edited_only;
            *selected = 0;
            return;
        }
        if let Some(Tab::Editor(t)) = self.tabs.get(self.active)
            && let Some(p) = t.doc.path.clone()
        {
            let (line, pos) = (t.doc.line_of(t.doc.primary().head), t.doc.primary().head);
            self.note_location(&p, line, pos, false);
        }
        let mut disk: HashMap<PathBuf, Option<Vec<String>>> = HashMap::new();
        let root = self.root.clone();
        let mut items = Vec::new();
        for loc in self.recent_locs.clone() {
            let tab = self.tabs.iter_mut().find_map(|t| match t {
                Tab::Editor(e) if e.doc.path.as_deref() == Some(loc.path.as_path()) => Some(e),
                _ => None,
            });
            let (snippet, context) = match tab {
                Some(e) => {
                    let n = e.doc.len_lines();
                    let line = loc.line.min(n.saturating_sub(1));
                    let snip: Vec<(usize, String)> = (line.saturating_sub(1)..(line + 2).min(n)).map(|l| (l, e.doc.line_text(l).trim_end_matches(['\n', '\r']).to_string())).collect();
                    (snip, context_of(e.doc.outline(), line))
                }
                None => {
                    let lines = disk.entry(loc.path.clone()).or_insert_with(|| std::fs::read_to_string(&loc.path).ok().map(|t| t.lines().map(str::to_string).collect()));
                    let Some(lines) = lines else { continue };
                    let line = loc.line.min(lines.len().saturating_sub(1));
                    ((line.saturating_sub(1)..(line + 2).min(lines.len())).map(|l| (l, lines[l].clone())).collect(), String::new())
                }
            };
            let rel = loc.path.strip_prefix(&root).unwrap_or(&loc.path);
            let name = rel.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let hay = format!("{} {} {}", rel.display(), context, snippet.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join(" ")).to_lowercase();
            items.push(LocView { loc, name, context, snippet, hay });
        }
        // L'emplacement actuel est le premier : le précédent est présélectionné.
        let selected = usize::from(items.len() > 1);
        self.overlay = Overlay::RecentLocs { query: String::new(), selected, edited_only: false, items };
    }

    /// Le fil d'Ariane de l'onglet actif : fichier › espace de noms › classe › méthode.
    pub(super) fn breadcrumbs(&mut self, ui: &mut Ui) {
        let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active) else { return };
        if tenet_core::hierarchy::Family::of(t.doc.language).is_none() || !self.settings.breadcrumbs {
            return;
        }
        let line = t.doc.line_of(t.doc.primary().head);
        let name = t.doc.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let namespace = if t.doc.language == Language::Php {
            (0..t.doc.len_lines().min(60)).find_map(|l| {
                let s = t.doc.line_text(l);
                s.trim().strip_prefix("namespace ").map(|n| n.trim().trim_end_matches(['{', ';']).trim().to_string())
            })
        } else {
            None
        };
        let mut chain: Vec<(ItemKind, String, usize)> = t.doc.outline().iter().filter(|i| i.top_line <= line && line <= i.end_line).map(|i| (i.kind, i.name.clone(), i.line)).collect();
        chain.sort_by_key(|c| c.2);
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
        let pt = ui.painter().clone();
        pt.rect_filled(bar, 0.0, theme::EDITOR_BG);
        pt.hline(bar.x_range(), pt.round_to_pixel_center(bar.max.y - 0.5), Stroke::new(1.0, theme::BORDER));
        let mut x = bar.min.x + 8.0;
        let cy = bar.center().y;
        let mut goto: Option<usize> = None;
        let mut reveal: Option<PathBuf> = None;
        // Les dossiers depuis la racine du projet, puis le fichier : un clic les montre dans
        // l'explorateur. Ensuite, la structure : un clic y amène le curseur.
        let file = t.doc.path.clone();
        let mut places: Vec<Option<PathBuf>> = Vec::new();
        let mut segs: Vec<(Option<Icon>, String, Option<usize>)> = Vec::new();
        if let Some(f) = &file
            && let Ok(rel) = f.strip_prefix(&self.root)
        {
            let mut at = self.root.clone();
            for c in rel.parent().into_iter().flat_map(|p| p.components()) {
                at.push(c);
                segs.push((Some(Icon::IjFolder), c.as_os_str().to_string_lossy().into_owned(), None));
                places.push(Some(at.clone()));
            }
        }
        segs.push((Some(icons::file_icon(&name)), name, None));
        places.push(file.clone());
        if let Some(ns) = namespace {
            segs.push((Some(Icon::IjModule), ns, None));
        }
        for (kind, n, l) in chain {
            let icon = match kind {
                ItemKind::Class => Icon::IjClass,
                ItemKind::Method => Icon::IjMethod,
                ItemKind::Function => Icon::IjFunction,
                ItemKind::Selector => Icon::IjCss,
                ItemKind::AtRule => Icon::IjModule,
            };
            segs.push((Some(icon), n, Some(l)));
        }
        let last = segs.len() - 1;
        for (k, (icon, label, target)) in segs.into_iter().enumerate() {
            if k > 0 {
                icons::paint(&pt, Icon::ChevronRight, Rect::from_center_size(pos2(x + 5.0, cy), vec2(9.0, 9.0)), theme::FAINT);
                x += 14.0;
            }
            let color = if k == last { theme::TEXT } else { theme::MUTED };
            let g = pt.layout_no_wrap(label, FontId::proportional(12.0), color);
            let w = g.size().x + if icon.is_some() { 20.0 } else { 0.0 };
            let r = Rect::from_min_size(pos2(x - 3.0, bar.min.y + 2.0), vec2(w + 6.0, bar.height() - 4.0));
            if r.min.x > bar.max.x {
                break;
            }
            let place = places.get(k).cloned().flatten();
            let clickable = target.is_some() || place.is_some();
            let resp = ui.interact(r, egui::Id::unique("crumb").with(k), if clickable { Sense::click() } else { Sense::hover() });
            if resp.hovered() && clickable {
                pt.rect_filled(r, 4.0, theme::RAISE);
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if let Some(i) = icon {
                icons::paint_color(&pt, i, Rect::from_center_size(pos2(x + 7.0, cy), vec2(14.0, 14.0)));
                x += 20.0;
            }
            pt.galley(pos2(x, cy - g.size().y / 2.0), g, color);
            x += w - if icon.is_some() { 20.0 } else { 0.0 } + 6.0;
            if resp.clicked() {
                goto = target;
                reveal = place;
            }
        }
        if let Some(p) = reveal {
            self.reveal_in_tree(&p);
        }
        if let Some(l) = goto
            && let Some(Tab::Editor(t)) = self.tabs.get_mut(self.active)
        {
            let text = t.doc.line_text(l).into_owned();
            let name = t.doc.outline().iter().find(|i| i.line == l).map(|i| i.name.clone()).unwrap_or_default();
            let col = text.find(&name).map_or(0, |b| text[..b].chars().count());
            let p = t.doc.pos(l, col);
            t.doc.set_cursor(p, false);
            t.doc.reveal_cursors();
            t.view.reveal();
            t.view.focus();
        }
    }
}

/// La liste des emplacements récents.
pub(super) fn recent_ui(ctx: &egui::Context, query: &mut String, selected: &mut usize, edited_only: bool, items: &[LocView], mono: &FontId) -> LocOutcome {
    const ROW: f32 = 84.0;
    let q = query.trim().to_lowercase();
    let shown: Vec<usize> = (0..items.len()).filter(|&i| (!edited_only || items[i].loc.edited) && (q.is_empty() || q.split_whitespace().all(|w| items[i].hay.contains(w)))).collect();
    let (up, down, enter) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::Enter)));
    let n = shown.len();
    if down {
        *selected = (*selected + 1).min(n.saturating_sub(1));
    }
    if up {
        *selected = selected.saturating_sub(1);
    }
    *selected = (*selected).min(n.saturating_sub(1));
    let screen = ctx.content_rect();
    let width = 820.0f32.min(screen.width() - 40.0);
    let top = screen.top() + (screen.height() * 0.09).round();
    let list_h = (screen.height() * 0.68).min(ROW * 7.0);
    let mut out = LocOutcome::None;
    let mut changed = false;
    egui::Area::new(egui::Id::unique("recent-locations")).fixed_pos(pos2(screen.center().x - width / 2.0, top)).order(egui::Order::Foreground).show(ctx, |ui| {
        overlay_frame().inner_margin(Margin::ZERO).show(ui, |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let (row, _) = ui.allocate_exact_size(vec2(width, 48.0), Sense::hover());
            let pt = ui.painter().clone();
            icons::paint(&pt, Icon::History, Rect::from_center_size(pos2(row.min.x + 24.0, row.center().y), vec2(17.0, 17.0)), theme::ACCENT_TEXT);
            let title = if edited_only { t("Modifications récentes") } else { t("Emplacements récents") };
            let tg = pt.layout_no_wrap(title.to_string(), widgets::semibold(13.0), theme::TEXT);
            pt.galley(pos2(row.min.x + 44.0, row.center().y - tg.size().y / 2.0), tg.clone(), theme::TEXT);
            let hint = tr!("{} · Ctrl-Maj-E : {}", n, if edited_only { t("tous les emplacements") } else { t("modifications seulement") });
            let esc = widgets::key_cap(&pt, row.max.x - 16.0, row.center().y, "Échap");
            let hg = pt.layout_no_wrap(hint, FontId::proportional(11.5), theme::FAINT);
            pt.galley(pos2(esc.min.x - 12.0 - hg.size().x, row.center().y - hg.size().y / 2.0), hg.clone(), theme::FAINT);
            let field = Rect::from_min_max(pos2(row.min.x + 60.0 + tg.size().x, row.min.y + 10.0), pos2(esc.min.x - 24.0 - hg.size().x, row.max.y - 10.0));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(field).layout(Layout::left_to_right(Align::Center)));
            let edit = child.add(egui::TextEdit::singleline(query).font(FontId::proportional(14.0)).text_color(theme::TEXT).frame(Frame::NONE).margin(Margin::ZERO).desired_width(field.width()).hint_text(RichText::new(t("Filtrer…")).color(theme::FAINT)));
            keep_focus(&edit);
            changed = edit.changed();
            pt.hline(row.x_range(), pt.round_to_pixel_center(row.max.y - 0.5), Stroke::new(1.0, theme::BORDER));
            egui::ScrollArea::vertical().max_height(list_h).auto_shrink([false, true]).show(ui, |ui| {
                if shown.is_empty() {
                    let (r, _) = ui.allocate_exact_size(vec2(width, 70.0), Sense::hover());
                    ui.painter().text(r.center(), egui::Align2::CENTER_CENTER, t("Rien à afficher"), FontId::proportional(13.0), theme::FAINT);
                }
                for (k, &i) in shown.iter().enumerate() {
                    let it = &items[i];
                    let (r, resp) = ui.allocate_exact_size(vec2(width, ROW), Sense::click());
                    if k == *selected && (up || down) {
                        ui.scroll_to_rect(r, None);
                    }
                    let sel = k == *selected;
                    let pt = ui.painter();
                    let card = r.shrink2(vec2(8.0, 3.0));
                    if sel {
                        pt.rect_filled(card, 8.0, theme::mix(theme::SOLID, theme::ACCENT, 0.16));
                    } else if resp.hovered() {
                        pt.rect_filled(card, 8.0, theme::RAISE);
                    }
                    let hy = card.min.y + 13.0;
                    icons::paint_color(pt, icons::file_icon(&it.name), Rect::from_center_size(pos2(card.min.x + 16.0, hy), vec2(15.0, 15.0)));
                    let mut job = egui::text::LayoutJob::simple_singleline(format!("{}:{}", it.name, it.loc.line + 1), widgets::semibold(12.5), theme::TEXT);
                    if !it.context.is_empty() {
                        job.append(&format!("   {}", it.context), 0.0, egui::text::TextFormat::simple(FontId::proportional(12.0), theme::MUTED));
                    }
                    let g = pt.layout_job(job);
                    pt.galley(pos2(card.min.x + 30.0, hy - g.size().y / 2.0), g, theme::TEXT);
                    if it.loc.edited {
                        let bg = pt.layout_no_wrap(t("modifié").to_string(), widgets::semibold(10.0), theme::ORANGE);
                        let br = Rect::from_min_size(pos2(card.max.x - bg.size().x - 18.0, hy - 8.0), vec2(bg.size().x + 10.0, 16.0));
                        pt.rect_filled(br, 8.0, crate::widgets::alpha(theme::ORANGE, 0.15));
                        pt.galley(pos2(br.min.x + 5.0, hy - bg.size().y / 2.0), bg, theme::ORANGE);
                    }
                    // L'extrait : la ligne visée plus claire.
                    let code = Rect::from_min_max(pos2(card.min.x + 30.0, card.min.y + 25.0), pos2(card.max.x - 8.0, card.max.y - 4.0));
                    pt.rect_filled(code, 5.0, theme::EDITOR_BG);
                    let lh = (code.height() - 6.0) / 3.0;
                    let indent = it.snippet.iter().filter(|(_, s)| !s.trim().is_empty()).map(|(_, s)| s.chars().take_while(|c| c.is_whitespace()).count()).min().unwrap_or(0);
                    for (j, (ln, text)) in it.snippet.iter().enumerate() {
                        let y = code.min.y + 3.0 + j as f32 * lh;
                        let target = *ln == it.loc.line;
                        if target {
                            pt.rect_filled(Rect::from_min_size(pos2(code.min.x, y), vec2(code.width(), lh)), 0.0, theme::mix(theme::EDITOR_BG, theme::ACCENT, 0.10));
                        }
                        let num = pt.layout_no_wrap(format!("{:>5}", ln + 1), mono.clone(), theme::LINE_NUMBER);
                        pt.galley(pos2(code.min.x + 4.0, y + (lh - num.size().y) / 2.0), num, theme::LINE_NUMBER);
                        let shown_text: String = text.chars().skip(indent).take(140).collect::<String>().replace('\t', "    ");
                        let mut job = egui::text::LayoutJob::simple_singleline(shown_text, mono.clone(), if target { theme::CODE_TEXT } else { theme::MUTED });
                        job.wrap = egui::text::TextWrapping { max_width: code.width() - 60.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                        let g = pt.layout_job(job);
                        pt.galley(pos2(code.min.x + 52.0, y + (lh - g.size().y) / 2.0), g, theme::CODE_TEXT);
                    }
                    if resp.clicked() {
                        out = LocOutcome::Open(it.loc.path.clone(), it.loc.pos);
                    }
                }
            });
        });
    });
    if changed {
        *selected = 0;
    }
    if enter && let Some(&i) = shown.get(*selected) {
        out = LocOutcome::Open(items[i].loc.path.clone(), items[i].loc.pos);
    }
    out
}
