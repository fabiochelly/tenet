//! Écrire du code à la place de l'utilisateur : Générer (Alt-Inser) avec ses cases à cocher,
//! Entourer de (Ctrl-Alt-T), Insérer un modèle (Ctrl-Alt-J), Importer la classe (Alt-Entrée)
//! et Optimiser les imports (Ctrl-Alt-O). La logique est dans `tenet_core` (`generate`,
//! `templates`, `imports`) ; ici, les fenêtres et l'application en une seule étape d'annulation.

use super::*;
use tenet_core::generate;
use tenet_core::templates::{self, Template};

pub(super) enum Dialog {
    /// Alt-Inser : ce qui peut être généré ici.
    Menu { entries: Vec<generate::Entry>, selected: usize, version: u64, at: egui::Pos2 },
    /// Les champs ou méthodes à cocher, et les options.
    Choose { entry: generate::Entry, checks: Vec<bool>, options: Vec<bool>, selected: usize, version: u64 },
    /// Ctrl-Alt-T : entourer les lignes choisies.
    Surround { selected: usize, version: u64, at: egui::Pos2 },
    /// Ctrl-Alt-J : un modèle de code à insérer (autour de la sélection s'il en prend une).
    Template { items: Vec<Template>, selected: usize, version: u64, at: egui::Pos2 },
    /// Plusieurs classes de ce nom : laquelle importer ?
    Import { name: String, choices: Vec<(String, crate::smart::Import)>, selected: usize, version: u64, at: egui::Pos2 },
}

pub(super) enum Done {
    Entry(generate::Entry, u64),
    Generate(generate::Kind, Vec<bool>, Vec<bool>, u64),
    Surround(usize, u64),
    Template(Box<Template>, u64),
    Import(crate::smart::Import, u64),
}

/// L'action d'Alt-Entrée qui importe la classe sous le curseur.
pub(super) const IMPORT_TITLE: &str = "Importer la classe…";

/// Une liste sous le curseur : flèches, Entrée, clic. Renvoie la ligne choisie.
fn list(ctx: &egui::Context, id: &str, title: &str, rows: &[(String, String)], selected: &mut usize, at: egui::Pos2) -> Option<usize> {
    let n = rows.len().max(1);
    let (up, down, enter) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::Enter)));
    if down {
        *selected = (*selected + 1) % n;
    }
    if up {
        *selected = (*selected + n - 1) % n;
    }
    let mut clicked = None;
    let screen = ctx.content_rect();
    let pos = pos2(at.x.min(screen.right() - 420.0).max(screen.left() + 4.0), (at.y + 2.0).min(screen.bottom() - 40.0 - 26.0 * rows.len() as f32).max(screen.top() + 4.0));
    egui::Area::new(egui::Id::unique(id)).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
        overlay_frame().inner_margin(4).show(ui, |ui| {
            ui.set_min_width(320.0);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            ui.add_space(2.0);
            ui.label(RichText::new(format!("  {title}")).size(11.5).color(theme::MUTED));
            ui.add_space(2.0);
            let detail_font = FontId::proportional(11.5);
            for (i, (label, detail)) in rows.iter().enumerate() {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(320.0), 26.0), Sense::click());
                if resp.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                    *selected = i;
                }
                if i == *selected {
                    ui.painter().rect_filled(r, 6.0, theme::PAIR_FILL);
                }
                let g = ui.painter().text(pos2(r.left() + 10.0, r.center().y), egui::Align2::LEFT_CENTER, label, FontId::proportional(13.5), theme::TEXT);
                if !detail.is_empty() {
                    let x = (g.right() + 16.0).max(r.left() + 150.0);
                    let mut job = egui::text::LayoutJob::simple_singleline(detail.clone(), detail_font.clone(), theme::FAINT);
                    job.wrap = egui::text::TextWrapping { max_width: (r.right() - x - 8.0).max(40.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                    let dg = ui.painter().layout_job(job);
                    ui.painter().galley(pos2(x, r.center().y - dg.size().y / 2.0), dg, theme::FAINT);
                }
                if resp.clicked() {
                    clicked = Some(i);
                }
            }
        });
    });
    clicked.or(enter.then_some(*selected)).filter(|&i| i < rows.len())
}

/// Dessine la fenêtre ; renvoie la suite quand l'utilisateur valide.
pub(super) fn show(ctx: &egui::Context, lang: Language, dialog: &mut Dialog) -> Option<Done> {
    match dialog {
        Dialog::Menu { entries, selected, version, at } => {
            let rows: Vec<(String, String)> = entries.iter().map(|e| (t(e.kind.title()).to_string(), String::new())).collect();
            list(ctx, "codegen-menu", t("Générer"), &rows, selected, *at).map(|i| Done::Entry(entries[i].clone(), *version))
        }
        Dialog::Surround { selected, version, at } => {
            let rows: Vec<(String, String)> = templates::surrounds(lang).iter().map(|s| (s.title.to_string(), String::new())).collect();
            list(ctx, "codegen-surround", t("Entourer de"), &rows, selected, *at).map(|i| Done::Surround(i, *version))
        }
        Dialog::Template { items, selected, version, at } => {
            let rows: Vec<(String, String)> = items.iter().map(|t| (t.abbr.clone(), t.desc.clone())).collect();
            list(ctx, "codegen-template", t("Insérer un modèle"), &rows, selected, *at).map(|i| Done::Template(Box::new(items[i].clone()), *version))
        }
        Dialog::Import { name, choices, selected, version, at } => {
            let rows: Vec<(String, String)> = choices.iter().map(|(label, _)| (label.clone(), String::new())).collect();
            list(ctx, "codegen-import", &tr!("Importer « {} »", name), &rows, selected, *at).map(|i| Done::Import(choices[i].1.clone(), *version))
        }
        Dialog::Choose { entry, checks, options, selected, version } => {
            let n = checks.len();
            let (up, down, space, enter, all) = ctx.input_mut(|i| {
                (
                    i.consume_key(Modifiers::NONE, Key::ArrowUp),
                    i.consume_key(Modifiers::NONE, Key::ArrowDown),
                    i.consume_key(Modifiers::NONE, Key::Space),
                    i.consume_key(Modifiers::NONE, Key::Enter),
                    i.consume_key(Modifiers::COMMAND, Key::A),
                )
            });
            if n > 0 {
                if down {
                    *selected = (*selected + 1) % n;
                }
                if up {
                    *selected = (*selected + n - 1) % n;
                }
                if space {
                    checks[*selected] = !checks[*selected];
                }
                if all {
                    let on = !checks.iter().all(|c| *c);
                    checks.iter_mut().for_each(|c| *c = on);
                }
            }
            let mut ok = enter;
            centered(ctx, "codegen-choose", 520.0, |ui| {
                ui.label(RichText::new(t(entry.kind.title())).size(12.0).color(theme::MUTED));
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    for (i, item) in entry.items.iter().enumerate() {
                        let row = ui.horizontal(|ui| {
                            crate::widgets::checkbox(ui, &mut checks[i], RichText::new(&item.label).monospace().size(13.0).color(theme::TEXT));
                            if !item.detail.is_empty() {
                                ui.label(RichText::new(&item.detail).size(11.5).color(theme::FAINT));
                            }
                        });
                        if i == *selected {
                            ui.painter().rect_stroke(row.response.rect.expand(2.0), 5.0, Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
                        }
                    }
                });
                if !entry.options.is_empty() {
                    ui.add_space(6.0);
                    for (k, (label, _)) in entry.options.iter().enumerate() {
                        crate::widgets::checkbox(ui, &mut options[k], RichText::new(t(label)).size(12.0).color(theme::MUTED));
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if widgets::action_button(ui, t("Générer"), false).clicked() {
                        ok = true;
                    }
                    ui.label(RichText::new(t("Espace : cocher — Ctrl-A : tout — Entrée : générer — Échap : annuler")).size(11.5).color(theme::FAINT));
                });
            });
            ok.then(|| Done::Generate(entry.kind, checks.clone(), options.clone(), *version))
        }
    }
}

fn centered(ctx: &egui::Context, id: &str, width: f32, add: impl FnOnce(&mut Ui)) {
    let screen = ctx.content_rect();
    let width = width.min(screen.width() - 40.0);
    egui::Area::new(egui::Id::unique(id)).fixed_pos(pos2(screen.center().x - width / 2.0, screen.top() + 64.0)).order(egui::Order::Foreground).show(ctx, |ui| {
        overlay_frame().show(ui, |ui| {
            ui.set_width(width);
            add(ui);
        });
    });
}

/// Remplacements en octets du texte de `doc` → en caractères.
fn to_chars(doc: &Document, edits: &[(Range<usize>, String)]) -> Vec<(Range<usize>, String)> {
    edits.iter().map(|(r, t)| (doc.rope.byte_to_char(r.start)..doc.rope.byte_to_char(r.end), t.clone())).collect()
}

impl App {
    /// Le document actif : langage, texte, curseur (octet), version, position à l'écran.
    fn codegen_source(&mut self) -> Option<(Language, String, usize, u64, egui::Pos2)> {
        let t = self.editor()?;
        let pos = t.doc.rope.char_to_byte(t.doc.primary().head);
        Some((t.doc.language, t.doc.rope.to_string(), pos, t.doc.version(), t.view.caret_screen))
    }

    /// Alt-Inser.
    pub(super) fn start_generate(&mut self) {
        let Some((lang, src, pos, version, at)) = self.codegen_source() else { return };
        let index = self.indexer.current();
        let empty = crate::project::ProjectIndex::default();
        let project: &crate::project::ProjectIndex = index.as_deref().unwrap_or(&empty);
        let entries = generate::entries(lang, &src, pos, project);
        if entries.is_empty() {
            self.message = Some((t("Rien à générer ici (curseur dans une classe ou une fonction)").into(), false));
            return;
        }
        self.overlay = Overlay::Codegen(Box::new(Dialog::Menu { entries, selected: 0, version, at }));
    }

    /// Ctrl-Alt-T.
    pub(super) fn start_surround(&mut self) {
        let Some((lang, _, _, version, at)) = self.codegen_source() else { return };
        if templates::surrounds(lang).is_empty() {
            self.message = Some((t("Rien pour entourer dans ce langage").into(), false));
            return;
        }
        self.overlay = Overlay::Codegen(Box::new(Dialog::Surround { selected: 0, version, at }));
    }

    /// Ctrl-Alt-J : avec une sélection, les modèles qui l'entourent.
    pub(super) fn start_template(&mut self) {
        let Some((lang, _, _, version, at)) = self.codegen_source() else { return };
        let has_sel = self.editor().is_some_and(|t| !t.doc.primary().is_empty());
        let items: Vec<Template> = crate::snippets::for_language(lang).into_iter().filter(|t| !has_sel || t.body.contains("$SELECTION$")).collect();
        if items.is_empty() {
            self.message = Some((t("Aucun modèle de code pour ce langage").into(), false));
            return;
        }
        self.overlay = Overlay::Codegen(Box::new(Dialog::Template { items, selected: 0, version, at }));
    }

    /// Ouvre templates.json (créé avec les modèles par défaut s'il n'existe pas).
    pub(super) fn edit_templates(&mut self, ctx: &egui::Context) {
        let _ = crate::snippets::for_language(Language::Php);
        if let Some(p) = crate::snippets::path() {
            self.open(ctx, &p, None);
            if let Some(e) = crate::snippets::error() {
                self.message = Some((tr!("templates.json : {}", e), true));
            }
        }
    }

    /// Les classes du projet qui portent ce nom court, et ce qu'il faut importer pour chacune.
    fn import_candidates(&mut self, lang: Language, name: &str) -> Vec<(String, crate::smart::Import)> {
        let Some(index) = self.indexer.current() else { return Vec::new() };
        let current = self.editor().and_then(|t| t.doc.path.clone()).map(|p| p.strip_prefix(&self.root).map(Path::to_path_buf).unwrap_or(p));
        let mut out: Vec<(String, crate::smart::Import)> = Vec::new();
        match lang {
            Language::Php => {
                for (_, c) in index.php_type_classes() {
                    if c.name.eq_ignore_ascii_case(name) && c.fqn.contains('\\') && !out.iter().any(|(l, _)| l.eq_ignore_ascii_case(&c.fqn)) {
                        out.push((c.fqn.clone(), crate::smart::Import::Php { fqn: c.fqn.clone() }));
                    }
                }
            }
            Language::Python | Language::JavaScript | Language::TypeScript | Language::Tsx => {
                let py = lang == Language::Python;
                for s in index.symbols.iter().filter(|s| *s.name == *name && s.container.is_none()) {
                    if current.as_deref() == Some(&*s.path) {
                        continue;
                    }
                    let ext = s.path.extension().and_then(|e| e.to_str()).unwrap_or("");
                    if py != matches!(ext, "py" | "pyi") {
                        continue;
                    }
                    let imp = if py {
                        let m = s.path.with_extension("");
                        let mut parts: Vec<String> = m.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                        if parts.last().is_some_and(|l| l == "__init__") {
                            parts.pop();
                        }
                        crate::smart::Import::Py { module: parts.join("."), name: s.name.to_string() }
                    } else {
                        crate::smart::Import::Js { source: crate::smart::js_relative(current.as_deref(), &s.path), name: s.name.to_string() }
                    };
                    let label = match &imp {
                        crate::smart::Import::Py { module, name } => format!("from {module} import {name}"),
                        crate::smart::Import::Js { source, name } => format!("import {{ {name} }} from '{source}'"),
                        crate::smart::Import::Php { fqn } => fqn.clone(),
                    };
                    if !out.iter().any(|(l, _)| *l == label) {
                        out.push((label, imp));
                    }
                }
            }
            _ => {}
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Le nom de classe (ou de symbole) sous le curseur qui n'est pas importé.
    fn unimported_name(&mut self) -> Option<(Language, String)> {
        let t = self.editor()?;
        let lang = t.doc.language;
        let src = t.doc.rope.to_string();
        let pos = t.doc.rope.char_to_byte(t.doc.primary().head);
        match lang {
            Language::Php => {
                // L'arbre du document, s'il est à jour : analyser 200 Ko de PHP deux fois de plus
                // coûtait 70 à 90 ms à chaque Alt-Entrée.
                let tree = (!t.doc.syntax_pending()).then(|| t.doc.tree()).flatten();
                let (_, name) = match &tree {
                    Some(tree) => tenet_core::imports::php_class_name_at_in(tree.root_node(), &src, pos)?,
                    None => tenet_core::imports::php_class_name_at(&src, pos)?,
                };
                let local = match &tree {
                    Some(tree) => tenet_core::imports::php_local_names_in(tree.root_node(), &src),
                    None => tenet_core::imports::php_local_names(&src),
                };
                if name.contains('\\') || local.contains(&name.to_ascii_lowercase()) {
                    return None;
                }
                Some((lang, name))
            }
            Language::Python | Language::JavaScript | Language::TypeScript | Language::Tsx => {
                let w = t.doc.word_at(t.doc.primary().head);
                let name: String = t.doc.rope.slice(w).to_string();
                if name.is_empty() || !name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                    return None;
                }
                let py = lang == Language::Python;
                let defined = if py {
                    [format!("def {name}("), format!("class {name}"), format!("import {name}"), format!(", {name}"), format!("{name} =")].iter().any(|p| src.contains(p.as_str()))
                } else {
                    [format!("function {name}("), format!("class {name}"), format!("{{ {name}"), format!(", {name}"), format!("import {name}"), format!("const {name}"), format!("let {name}")].iter().any(|p| src.contains(p.as_str()))
                };
                (!defined).then_some((lang, name))
            }
            _ => None,
        }
    }

    /// L'action « Importer la classe… » d'Alt-Entrée, si elle a un sens ici.
    pub(super) fn import_intention(&mut self) -> Option<tenet_core::intentions::Intention> {
        let (lang, name) = self.unimported_name()?;
        (!self.import_candidates(lang, &name).is_empty()).then(|| tenet_core::intentions::Intention { title: IMPORT_TITLE, edits: Vec::new(), caret: None })
    }

    /// Importer la classe sous le curseur (un choix s'il y en a plusieurs).
    pub(super) fn import_class(&mut self) {
        let Some((lang, name)) = self.unimported_name() else {
            self.message = Some((t("Rien à importer sous le curseur").into(), false));
            return;
        };
        let choices = self.import_candidates(lang, &name);
        let Some((_, _, _, version, at)) = self.codegen_source() else { return };
        match choices.len() {
            0 => self.message = Some((tr!("Aucune déclaration de « {} » dans le projet", name), false)),
            1 => self.apply_import(&choices[0].1, version),
            _ => self.overlay = Overlay::Codegen(Box::new(Dialog::Import { name, choices, selected: 0, version, at })),
        }
    }

    fn apply_import(&mut self, imp: &crate::smart::Import, version: u64) {
        let Some(tab) = self.editor() else { return };
        if tab.doc.version() != version {
            return;
        }
        let src = tab.doc.rope.to_string();
        match crate::smart::import_edit(tab.doc.language, &src, imp) {
            Some(edit) => {
                tab.doc.seal_history();
                tab.doc.apply(vec![edit], tenet_core::history::Kind::Other);
                tab.doc.seal_history();
            }
            None => self.message = Some((t("Déjà importé").into(), false)),
        }
    }

    /// Ctrl-Alt-O.
    pub(super) fn optimize_imports(&mut self) {
        let Some(tab) = self.editor() else { return };
        let src = tab.doc.rope.to_string();
        let init = tab.doc.path.as_ref().and_then(|p| p.file_name()).is_some_and(|n| n == "__init__.py");
        match tenet_core::imports::optimize(tab.doc.language, &src, !init) {
            Ok(edits) if edits.is_empty() => self.message = Some((t("Imports déjà en ordre").into(), false)),
            Ok(edits) => {
                let edits = to_chars(&tab.doc, &edits);
                tab.doc.seal_history();
                tab.doc.apply(edits, tenet_core::history::Kind::Other);
                tab.doc.seal_history();
                self.message = Some((t("Imports optimisés").into(), false));
            }
            Err(e) => self.message = Some((t(e).into(), false)),
        }
    }

    pub(super) fn codegen_done(&mut self, ctx: &egui::Context, done: Done) {
        self.overlay = Overlay::None;
        let index = self.indexer.current();
        match done {
            Done::Entry(entry, version) => {
                if entry.items.is_empty() {
                    let options: Vec<bool> = entry.options.iter().map(|o| o.1).collect();
                    self.codegen_done(ctx, Done::Generate(entry.kind, Vec::new(), options, version));
                } else {
                    let checks = entry.items.iter().map(|i| i.checked).collect();
                    let options = entry.options.iter().map(|o| o.1).collect();
                    self.overlay = Overlay::Codegen(Box::new(Dialog::Choose { entry, checks, options, selected: 0, version }));
                }
            }
            Done::Generate(kind, chosen, options, version) => {
                let Some(tab) = self.editor() else { return };
                if tab.doc.version() != version {
                    return;
                }
                let src = tab.doc.rope.to_string();
                let pos = tab.doc.rope.char_to_byte(tab.doc.primary().head);
                let empty = crate::project::ProjectIndex::default();
                let project: &crate::project::ProjectIndex = index.as_deref().unwrap_or(&empty);
                let Some(out) = generate::generate(tab.doc.language, &src, pos, kind, &chosen, &options, project) else {
                    self.message = Some((t("Rien à générer").into(), false));
                    return;
                };
                let edits = to_chars(&tab.doc, &out.edits);
                tab.doc.seal_history();
                tab.doc.apply(edits, tenet_core::history::Kind::Other);
                tab.doc.seal_history();
                if let Some(c) = out.caret {
                    let c = tab.doc.rope.byte_to_char(c.min(tab.doc.rope.len_bytes()));
                    tab.doc.set_cursor(c, false);
                }
                tab.view.reveal();
                if kind == generate::Kind::PhpDoc {
                    self.doc_fill_start(ctx);
                }
            }
            Done::Surround(i, version) => {
                let Some(t) = self.editor() else { return };
                if t.doc.version() != version {
                    return;
                }
                let lang = t.doc.language;
                let Some(s) = templates::surrounds(lang).get(i) else { return };
                // Les lignes entières de la sélection (la ligne du curseur sans sélection).
                let sel = t.doc.primary();
                let first = t.doc.line_of(sel.start());
                let mut last = t.doc.line_of(sel.end());
                if last > first && t.doc.line_start(last) == sel.end() {
                    last -= 1;
                }
                let start = t.doc.line_start(first);
                let end = if last + 1 < t.doc.rope.len_lines() { t.doc.line_start(last + 1) } else { t.doc.rope.len_chars() };
                let lines: String = t.doc.rope.slice(start..end).to_string();
                let unit = generate::indent_unit(&t.doc.rope.to_string());
                let exp = templates::surround(s, lang, &lines, &unit);
                t.view.insert_expansion(&mut t.doc, start..end, exp);
                t.view.reveal();
            }
            Done::Template(tpl, version) => {
                let Some(t) = self.editor() else { return };
                if t.doc.version() != version {
                    return;
                }
                let sel = t.doc.primary();
                let range = sel.start()..sel.end();
                let selection: String = t.doc.rope.slice(range.clone()).to_string();
                let line = t.doc.line_text(t.doc.line_of(range.start));
                let indent: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
                let unit = generate::indent_unit(&t.doc.rope.to_string());
                let exp = templates::expand_template(&tpl, &indent, &unit, (!selection.is_empty()).then_some(selection.as_str()));
                t.view.insert_expansion(&mut t.doc, range, exp);
                t.view.reveal();
            }
            Done::Import(imp, version) => self.apply_import(&imp, version),
        }
    }
}
