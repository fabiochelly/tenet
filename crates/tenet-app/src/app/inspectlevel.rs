//! Changer la gravité d'une inspection depuis un diagnostic (Alt-Entrée, menu du panneau
//! Problèmes), comme « Edit inspection profile setting » d'IntelliJ : le choix s'écrit dans
//! `inspection_levels` de settings.json (tous les projets) ou de `.tenet/inspections.json` (ce
//! projet), par jsonedit ; revenir à la gravité par défaut retire l'entrée. L'effet est
//! immédiat, et la barre d'état propose « Annuler ».

use super::settingsform::{Change, apply_change, level_changes};
use super::*;
use crate::inspectlist;

/// Le choix fait : code, gravité, gravité par défaut, pour ce projet seulement.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LevelPick {
    pub code: String,
    pub level: String,
    pub default: String,
    pub project: bool,
}

/// De quoi annuler : le fichier, son texte d'avant et celui écrit, le message affiché.
pub(super) struct LevelUndo {
    pub file: PathBuf,
    pub before: String,
    pub after: String,
    pub project: bool,
    pub message: String,
}

/// La gravité d'un diagnostic, en mot de réglage.
pub(super) fn level_of(s: Severity) -> &'static str {
    match s {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Weak => "weak",
        _ => "info",
    }
}

/// Les gravités en vigueur pour `code` : (tous les projets, ce projet), et le défaut. `seen` :
/// la gravité du diagnostic tel qu'il est montré (défaut d'un code inconnu).
pub(super) fn levels_for(settings: &Settings, root: &Path, code: &str, seen: Severity) -> (String, Option<String>, String) {
    let default = inspectlist::find(code).map_or_else(|| level_of(seen).to_string(), |k| k.default.to_string());
    let global = inspectlist::chosen(&settings.inspection_levels, &settings.disabled_inspections, code).unwrap_or_else(|| default.clone());
    let project = std::fs::read_to_string(crate::diagfilter::project_file(root)).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).and_then(|v| {
        let levels: BTreeMap<String, String> = v.get("inspection_levels")?.as_object().map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default();
        let off: Vec<String> = v.get("disabled_inspections").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        inspectlist::chosen(&levels, &off, code)
    });
    (global, project, default)
}

/// Les entrées « Gravité de « code » : … · portée » : (libellé, choix), la gravité en vigueur
/// cochée (tests : les crans permis, pour chaque portée).
#[cfg(test)]
pub(super) fn entries(code: &str, global: &str, project: Option<&str>, default: &str) -> Vec<(String, LevelPick)> {
    let mut out = Vec::new();
    for (proj, cur) in [(false, global), (true, project.unwrap_or(global))] {
        let scope = if proj { t("ce projet") } else { t("tous les projets") };
        for l in inspectlist::allowed_levels(code) {
            let mark = if l == cur { "✓ " } else { "" };
            let def = if l == default { format!(" ({})", t("défaut")) } else { String::new() };
            out.push((format!("{mark}{}{def} · {scope}", tr!("Gravité de « {} » : {}", code, inspectlist::level_label(l))), LevelPick { code: code.into(), level: l.into(), default: default.into(), project: proj }));
        }
    }
    out
}

/// La gravité d'une inspection, réglable dans la fenêtre d'Alt-Entrée : un curseur sur les
/// crans permis, et la portée (tous les projets / ce projet).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LevelBox {
    pub code: String,
    pub global: String,
    pub project_level: Option<String>,
    pub default: String,
    /// La portée choisie : ce projet seulement.
    pub project: bool,
}

impl LevelBox {
    pub fn new(code: &str, global: String, project_level: Option<String>, default: String) -> Option<Self> {
        (!inspectlist::allowed_levels(code).is_empty()).then(|| LevelBox { code: code.into(), project: project_level.is_some(), global, project_level, default })
    }

    /// La gravité en vigueur dans la portée choisie.
    pub fn current(&self) -> &str {
        if self.project { self.project_level.as_deref().unwrap_or(&self.global) } else { &self.global }
    }

    /// Le choix pour `level` dans la portée choisie, et la gravité retenue ensuite.
    pub fn pick(&mut self, level: &str) -> LevelPick {
        if self.project {
            self.project_level = Some(level.into());
        } else {
            self.global = level.into();
        }
        LevelPick { code: self.code.clone(), level: level.into(), default: self.default.clone(), project: self.project }
    }

    /// Le bloc « Gravité de « code » » : portée et curseur. Le cran choisi.
    pub fn show(&mut self, ui: &mut Ui) -> Option<LevelPick> {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            ui.label(egui::RichText::new(tr!("Gravité de « {} »", self.code)).size(12.5).color(theme::MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(8.0);
                for (proj, label) in [(true, t("ce projet")), (false, t("tous les projets"))] {
                    let on = self.project == proj;
                    let text = egui::RichText::new(label).size(11.5).color(if on { theme::ACCENT_TEXT } else { theme::FAINT });
                    if ui.add(egui::Button::new(text).frame(on).small()).clicked() {
                        self.project = proj;
                    }
                }
            });
        });
        let steps: Vec<(String, String)> = inspectlist::allowed_levels(&self.code).into_iter().map(|l| (l.to_string(), inspectlist::level_label(l).to_string())).collect();
        let current = self.current().to_string();
        let mut hits = Vec::new();
        let chosen = ui.horizontal(|ui| {
            ui.add_space(6.0);
            super::settingsform::notches(ui, "intention-level", &steps, &current, &self.default, None, false, &mut hits)
        }).inner;
        ui.add_space(4.0);
        chosen.map(|l| self.pick(&l))
    }
}

/// La gravité dans un menu contextuel : le même curseur, sans sous-menu ; le choix fait. La
/// portée choisie est gardée d'une image à l'autre.
pub(super) fn level_menu(ui: &mut Ui, code: &str, global: &str, project: Option<&str>, default: &str) -> Option<LevelPick> {
    let id = ui.scope_id().with(("level-menu", code));
    let mut b = ui.data(|d| d.get_temp::<LevelBox>(id)).filter(|b| b.global == global && b.project_level.as_deref() == project).or_else(|| LevelBox::new(code, global.into(), project.map(String::from), default.into()))?;
    widgets::width(ui, 360.0);
    let pick = b.show(ui);
    ui.data_mut(|d| d.insert_temp(id, b));
    pick
}

/// Le nouveau texte du fichier après ce choix.
pub(super) fn rewrite(text: &str, p: &LevelPick) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok().unwrap_or_else(|| serde_json::json!({}));
    let disabled: Vec<String> = v.get("disabled_inspections").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    // Le code tel qu'il est déjà écrit (casse comprise), sinon tel quel.
    let code = v.get("inspection_levels").and_then(|o| o.as_object()).and_then(|o| o.keys().find(|k| k.eq_ignore_ascii_case(&p.code)).cloned()).unwrap_or_else(|| p.code.clone());
    let changes: Vec<Change> = level_changes(false, &code, &p.level, &p.default, &disabled);
    let mut out = text.to_string();
    for c in &changes {
        out = apply_change(&out, c)?;
    }
    Some(out)
}

impl App {
    /// Le fichier à écrire et son texte actuel (l'onglet ouvert s'il y en a un).
    fn level_file(&self, project: bool) -> Option<(PathBuf, String)> {
        let file = if project { crate::diagfilter::project_file(&self.root) } else { crate::settings::path()? };
        let open = self.tabs.iter().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(file.as_path()) => Some(e.doc.rope.to_string()),
            _ => None,
        });
        let text = open.or_else(|| std::fs::read_to_string(&file).ok()).filter(|t| crate::jsonedit::root(t).is_some()).unwrap_or_else(|| "{}\n".into());
        Some((file, text))
    }

    /// Écrit le texte, met à jour l'onglet ouvert et applique tout de suite.
    fn write_level_file(&mut self, ctx: &egui::Context, file: &Path, text: &str, project: bool) -> bool {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(file, text) {
            self.message = Some((tr!("Réglages : {}", e), true));
            return false;
        }
        for tab in &mut self.tabs {
            if let Tab::Editor(e) = tab
                && e.doc.path.as_deref() == Some(file)
            {
                e.doc.reload_from(text);
                let _ = e.doc.save();
            }
        }
        if project {
            self.reset_diag_rules();
            self.refilter_all();
        } else {
            self.reload_settings(ctx);
        }
        true
    }

    /// Écrit dans settings.json un réglage changé depuis un menu (minimap, sticky scroll…), pour
    /// qu'il tienne d'un lancement sur l'autre. Le reste du fichier est gardé tel quel ; les
    /// réglages ne sont pas relus (le zoom en cours resterait sinon perdu).
    pub(super) fn persist_setting(&mut self, key: &str, value: bool) {
        self.persist_json(key, if value { "true" } else { "false" });
    }

    /// Le même, pour une valeur déjà écrite en JSON.
    pub(super) fn persist_json(&mut self, key: &str, value: &str) {
        let Some((file, before)) = self.level_file(false) else { return };
        let Some(after) = crate::jsonedit::set(&before, &[key], Some(value)) else { return };
        if after == before {
            return;
        }
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&file, &after) {
            self.message = Some((tr!("Réglages : {}", e), true));
            return;
        }
        for tab in &mut self.tabs {
            if let Tab::Editor(e) = tab
                && e.doc.path.as_deref() == Some(file.as_path())
            {
                e.doc.reload_from(&after);
                let _ = e.doc.save();
            }
        }
    }

    /// Applique un choix de gravité.
    pub(super) fn set_inspection_level(&mut self, ctx: &egui::Context, p: &LevelPick) {
        let Some((file, before)) = self.level_file(p.project) else { return };
        let Some(after) = rewrite(&before, p) else { return };
        if after == before || !self.write_level_file(ctx, &file, &after, p.project) {
            return;
        }
        let scope = if p.project { t("ce projet") } else { t("tous les projets") };
        let message = tr!("Gravité de « {} » : {} ({})", p.code, inspectlist::level_label(&p.level), scope);
        self.message = Some((message.clone(), false));
        self.level_undo = Some(inspectlevel::LevelUndo { file, before, after, project: p.project, message });
    }

    /// « Annuler » de la barre d'état : l'ancien texte revient, si le fichier n'a pas changé
    /// depuis.
    pub(super) fn undo_inspection_level(&mut self, ctx: &egui::Context) {
        let Some(u) = self.level_undo.take() else { return };
        let now = self.level_file(u.project).map(|f| f.1);
        if now.as_deref() != Some(u.after.as_str()) {
            self.message = Some((t("Le fichier a changé depuis : rien n'est annulé").into(), true));
            return;
        }
        if self.write_level_file(ctx, &u.file, &u.before, u.project) {
            self.message = Some((t("Gravité rétablie").into(), false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(code: &str, level: &str, project: bool) -> LevelPick {
        let default = inspectlist::find(code).map_or("warning", |k| k.default).to_string();
        LevelPick { code: code.into(), level: level.into(), default, project }
    }

    #[test]
    fn entries_cover_both_scopes_and_check_the_current_level() {
        let e = entries("unreachable", "off", None, "warning");
        assert_eq!(e.len(), 10);
        assert!(e[0].0.starts_with("✓ ") && !e[0].1.project && e[0].1.level == "off");
        assert!(e[2].0.contains(t("défaut")) && e[2].1.level == "warning");
        assert!(e[5].0.starts_with("✓ ") && e[5].1.project);
        assert!(e.iter().filter(|x| x.0.starts_with('✓')).count() == 2);
    }

    #[test]
    fn a_pick_is_written_and_the_default_removes_it() {
        let src = "{\n  \"tab_style\": \"pill\"\n}\n";
        let t = rewrite(src, &pick("unreachable", "weak", false)).unwrap();
        assert_eq!(t, "{\n  \"tab_style\": \"pill\",\n  \"inspection_levels\": {\n    \"unreachable\": \"weak\"\n  }\n}\n");
        let t2 = rewrite(&t, &pick("unreachable", "off", false)).unwrap();
        assert!(t2.contains("\"unreachable\": \"off\""));
        assert_eq!(rewrite(&t2, &pick("unreachable", "warning", false)).unwrap(), src);
        // Un code désactivé par disabled_inspections : rétabli au défaut, il sort de la liste.
        let off = "{\n  \"disabled_inspections\": [\"unreachable\"]\n}\n";
        assert_eq!(rewrite(off, &pick("unreachable", "warning", false)).unwrap(), "{\n  \"disabled_inspections\": []\n}\n");
    }

    /// Alt-Entrée sur un diagnostic avec code : les gravités sont proposées ; le choix « ce
    /// projet » écrit `.tenet/inspections.json`, « tous les projets » settings.json ; l'effet est
    /// immédiat, et « Annuler » remet l'ancien texte.
    #[test]
    fn alt_enter_changes_the_level_in_the_right_file() {
        use super::super::bench::Harness;
        use std::time::Duration;
        let dir = std::env::temp_dir().join(format!("tenet-level-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.php");
        std::fs::write(&file, "<?php\necho 1;\n").unwrap();
        let settings = crate::settings::path().unwrap();
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        // Le fichier de réglages des tests est partagé ; « fr » : la langue des autres tests.
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::write(&settings, "{\n  \"language\": \"fr\"\n}\n").unwrap();
        let mut h = Harness::new(&dir, Some(&file));
        h.open(&file);
        h.settle(Duration::from_secs(5));
        let d = Diagnostic { line: 1, col: 0, end_line: 1, end_col: 4, severity: Severity::Warning, message: "Code jamais atteint [unreachable]".into(), source: "tenet", related: Vec::new() };
        h.app.raw_diags.entry(file.clone()).or_default().insert("tenet", vec![d.clone()]);
        h.app.tool_diags.entry(file.clone()).or_default().insert("tenet", vec![d]);
        let t = h.app.editor().unwrap();
        let p = t.doc.pos(1, 1);
        t.doc.set_cursor(p, false);
        h.frame(Vec::new());
        h.cmd(Cmd::ShowIntentions);
        let mut b = match &h.app.overlay {
            Overlay::Intentions { levels, .. } => levels.clone().expect("pas de curseur de gravité"),
            _ => panic!("pas de menu d'Alt-Entrée"),
        };
        assert_eq!(b.current(), "warning");
        // Une erreur sûre : seulement aucun / erreur, pour chaque portée.
        assert_eq!(entries("unknown-function", "error", None, "error").len(), 4);
        assert!(entries("syntax", "error", None, "error").is_empty());
        // Ce projet : « Faible ».
        let ctx = h.ctx.clone();
        b.project = true;
        let weak = b.pick("weak");
        h.app.overlay = Overlay::None;
        h.app.set_inspection_level(&ctx, &weak);
        let proj = std::fs::read_to_string(crate::diagfilter::project_file(&dir)).unwrap();
        assert!(proj.contains("\"unreachable\": \"weak\""), "{proj}");
        assert!(!std::fs::read_to_string(&settings).unwrap().contains("unreachable"));
        assert_eq!(h.app.tool_diags[&file]["tenet"][0].severity, Severity::Weak, "pas appliqué tout de suite");
        // Tous les projets : « Erreur », puis « Annuler ».
        b.project = false;
        let err = b.pick("error");
        h.app.set_inspection_level(&ctx, &err);
        assert!(std::fs::read_to_string(&settings).unwrap().contains("\"unreachable\": \"error\""));
        assert!(h.app.level_undo.is_some());
        h.app.undo_inspection_level(&ctx);
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), "{\n  \"language\": \"fr\"\n}\n");
        // Retour au défaut pour le projet : l'entrée part.
        b.project = true;
        let back = b.pick("warning");
        h.app.set_inspection_level(&ctx, &back);
        assert!(!std::fs::read_to_string(crate::diagfilter::project_file(&dir)).unwrap().contains("unreachable"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
