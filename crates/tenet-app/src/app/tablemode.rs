//! Un tableau (CSV, TSV…) en deux modes, dans le même onglet : « Texte », l'éditeur de Tenet,
//! et le tableur (`sheet`). Le sélecteur « Texte | CSV » est au début de la barre d'état dans
//! les deux modes ; un onglet de données y montre son propre pied (une seule barre).

use super::*;

/// Le nom du mode tableur d'après le fichier : « CSV », « TSV »… ; « Tableau » sinon.
fn table_label(path: &Path) -> String {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some(e @ ("csv" | "tsv" | "psv")) => e.to_ascii_uppercase(),
        Some("tab") => "TSV".into(),
        _ => t("Tableau").into(),
    }
}

/// Un fichier qu'on peut voir des deux façons : un tableau texte (pas un classeur, une base ou
/// du Parquet, convertis avant d'être ouverts).
pub(super) fn has_text_mode(path: &Path) -> bool {
    crate::sheet::is_table(path) && tenet_grid_engine::convert::import_format(path).is_none()
}

impl App {
    /// Le sélecteur « Texte | CSV » du fichier `path`, `text` : le mode Texte est le mode
    /// actuel. Un clic sur l'autre mode y passe.
    pub(super) fn table_mode_switch(&mut self, ui: &mut Ui, path: &Path, text: bool) {
        let labels = [t("Texte").to_string(), table_label(path)];
        let pick = widgets::segments(ui, egui::Id::unique("table-mode"), &[&labels[0], &labels[1]], if text { 0 } else { 1 });
        if let Some(k) = pick {
            let ctx = ui.ctx().clone();
            self.request_table_mode(&ctx, k == 0);
        }
    }

    /// Demande le passage de l'onglet actif en mode Texte (`to_text`) ou tableur. Un tableau
    /// modifié s'enregistre d'abord (le passage suit, `Sheet::mode_after_save`) ; un document
    /// modifié aussi, tout de suite.
    pub(super) fn request_table_mode(&mut self, ctx: &egui::Context, to_text: bool) {
        match self.tabs.get_mut(self.active) {
            Some(Tab::Sheet(s)) => {
                if !s.switch_mode(to_text, ctx) {
                    return;
                }
            }
            Some(Tab::Editor(e)) => {
                if e.doc.is_dirty() && e.doc.path.is_some() && !self.save_tab(ctx, self.active) {
                    return;
                }
            }
            _ => return,
        }
        self.switch_table_mode(ctx, to_text);
    }

    /// Remplace l'onglet actif (un tableau ou l'éditeur d'un tableau) par le même fichier dans
    /// l'autre mode, à la même place ; le curseur suit à peu près (la ligne du fichier). Rien
    /// n'est lu ici sur le fil de l'interface que ce qu'une ouverture lit déjà.
    pub(super) fn switch_table_mode(&mut self, ctx: &egui::Context, to_text: bool) {
        let index = self.active;
        let (path, line) = match self.tabs.get(index) {
            Some(Tab::Sheet(s)) => (s.path().map(Path::to_path_buf), s.cursor_line()),
            // La ligne 0 du fichier est celle des titres : la ligne L est l'enregistrement L.
            Some(Tab::Editor(e)) => (e.doc.path.clone(), Some(e.doc.line_of(e.doc.primary().head).saturating_sub(1))),
            _ => return,
        };
        let Some(path) = path else { return };
        self.open_as_text = to_text;
        self.open(ctx, &path, line.map(|l| (l, 0)));
        let new = self.active;
        // Ouvert juste après (à droite dans le même groupe) : l'ancien retiré, le nouveau prend sa
        // place. Déjà ouvert ailleurs dans ce mode : on y va, l'ancien est retiré.
        if new != index && index < self.tabs.len() {
            drop_later(self.remove_tab(index));
            self.active = if new > index { new - 1 } else { new };
            if let Some(sp) = &mut self.split {
                sp.panes[sp.focus].active = self.active;
            }
        }
    }

    /// La barre d'état d'un onglet de données : les groupes d'icônes de Tenet, le sélecteur
    /// « Texte | CSV », puis le pied du tableau à la place de celui de Tenet.
    pub(super) fn sheet_status_ui(&mut self, ui: &mut Ui) {
        self.log_message();
        let mut open_message = false;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            self.footer_groups(ui);
            let r = ui.min_rect();
            // Le trait à 8 px des icônes, comme l'écart entre leurs groupes.
            let x = ui.cursor().min.x;
            ui.painter().vline(x.round() + 0.5, (r.top() + 2.0)..=(r.bottom() - 2.0), Stroke::new(1.0, theme::BORDER));
            ui.add_space(10.0);
            open_message = self.message_bubble(ui);
            let Some(Tab::Sheet(s)) = self.tabs.get(self.active) else { return };
            // Un gros fichier en texte brut ouvert par le moteur : le mode Texte d'un tableau trop
            // gros pour l'éditeur ; un autre gros fichier n'a pas d'autre mode.
            if let Some(path) = s.path().filter(|p| has_text_mode(p)).map(Path::to_path_buf) {
                let text = s.big_text;
                self.table_mode_switch(ui, &path, text);
            }
            if let Some(Tab::Sheet(s)) = self.tabs.get_mut(self.active) {
                crate::sheet::chrome::status_bar(s, ui);
            }
        });
        if open_message {
            self.toggle_messages();
        }
        self.message_detail(ui.ctx(), ui.max_rect());
    }
}

#[cfg(test)]
mod tests {
    use super::super::bench::Harness;
    use super::*;
    use egui::{Key, Modifiers};
    use std::time::Duration;

    /// Un dossier de projet neuf avec un petit CSV (3 colonnes, 30 lignes).
    fn project(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tenet-tablemode-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut csv = String::from("id,nom,montant\n");
        for i in 1..=30 {
            csv.push_str(&format!("{i},ligne {i},{}\n", i * 10));
        }
        let path = dir.join("data.csv");
        std::fs::write(&path, csv).unwrap();
        (dir, path)
    }

    /// Des images jusqu'à `done` (au plus `max`).
    fn wait(h: &mut Harness, max: Duration, mut done: impl FnMut(&mut Harness) -> bool) -> bool {
        let end = std::time::Instant::now() + max;
        while std::time::Instant::now() < end {
            h.frame(Vec::new());
            if done(h) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn sheet(h: &mut Harness) -> &mut crate::sheet::Sheet {
        match h.app.tabs.get_mut(h.app.active) {
            Some(Tab::Sheet(s)) => s,
            _ => panic!("l'onglet actif n'est pas un tableau"),
        }
    }

    fn loaded(h: &mut Harness) -> bool {
        matches!(h.app.tabs.get(h.app.active), Some(Tab::Sheet(s)) if s.tab.table.is_some() && !s.tab.busy())
    }

    /// Texte | CSV : le même onglet, à la même place, passe de la grille à l'éditeur et
    /// revient ; la ligne du curseur suit.
    #[test]
    fn text_and_table_modes_switch_in_place() {
        let (dir, path) = project("switch");
        let mut h = Harness::new(&dir, None);
        h.open(&path);
        assert!(wait(&mut h, Duration::from_secs(10), loaded));
        let (count, at) = (h.app.tabs.len(), h.app.active);
        assert!(has_text_mode(&path) && !has_text_mode(Path::new("a.xlsx")));
        // Le curseur sur le 5e enregistrement : la 6e ligne du fichier (après les titres).
        sheet(&mut h).tab.grid.select(crate::sheet::grid::Cell { row: 4, col: 1 }, false);
        let ctx = h.ctx.clone();
        h.app.request_table_mode(&ctx, true);
        h.frame(Vec::new());
        assert_eq!((h.app.tabs.len(), h.app.active), (count, at));
        let Some(Tab::Editor(e)) = h.app.tabs.get(h.app.active) else { panic!("pas l'éditeur") };
        assert!(e.doc.path.as_deref().is_some_and(|p| p.ends_with("data.csv")));
        assert_eq!(e.doc.line_of(e.doc.primary().head), 5);
        // En mode Texte, chaque colonne a sa couleur (comme Rainbow CSV), le séparateur à part.
        assert_eq!(e.doc.table_delimiter(), Some(b','));
        let spans = e.doc.highlight_lines(1..2).pop().unwrap();
        let colors: Vec<_> = spans.iter().filter(|s| s.2 != tenet_core::syntax::Highlight::Punctuation).map(|s| s.2).collect();
        assert_eq!(colors.len(), 3, "{spans:?}");
        assert!(colors[0] != colors[1] && colors[1] != colors[2]);
        // Et retour au tableur, sur le même enregistrement.
        h.app.request_table_mode(&ctx, false);
        assert!(wait(&mut h, Duration::from_secs(10), loaded));
        assert_eq!((h.app.tabs.len(), h.app.active), (count, at));
        assert_eq!(sheet(&mut h).tab.grid.cursor.map(|c| c.row), Some(4));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Un tableau modifié : enregistré d'abord, puis le passage en mode Texte (le texte montre
    /// la modification).
    #[test]
    fn a_modified_table_is_saved_before_text_mode() {
        let (dir, path) = project("dirty");
        let mut h = Harness::new(&dir, None);
        h.open(&path);
        assert!(wait(&mut h, Duration::from_secs(10), loaded));
        let ctx = h.ctx.clone();
        let s = sheet(&mut h);
        let id = s.tab.shown_id(0);
        s.tab.table.as_mut().unwrap().set_cells(&[(id, 1, "changé".into())]);
        s.tab.after_edit(false, &ctx);
        assert!(s.dirty());
        // Le message d'une modification : au pied, pas de bulle avec « Annuler » (Ctrl-Z suffit).
        s.toast("1 cellule modifiée", &ctx);
        assert!(s.toasts.is_empty());
        assert_eq!(s.status.as_ref().map(|m| m.0.as_str()), Some("1 cellule modifiée"));
        h.app.request_table_mode(&ctx, true);
        assert!(wait(&mut h, Duration::from_secs(10), |h| matches!(h.app.tabs.get(h.app.active), Some(Tab::Editor(_)))));
        assert!(std::fs::read_to_string(&path).unwrap().contains("1,changé,10"));
        assert_eq!(h.app.tabs.iter().filter(|t| matches!(t, Tab::Sheet(_))).count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ctrl-S (l'enregistrement de Tenet) sur un tableau : le formulaire, pas l'écriture.
    #[test]
    fn save_opens_the_form() {
        let (dir, path) = project("save");
        let before = std::fs::read(&path).unwrap();
        let mut h = Harness::new(&dir, None);
        h.open(&path);
        assert!(wait(&mut h, Duration::from_secs(10), loaded));
        assert!(sheet(&mut h).tools.is_empty());
        h.key(Key::S, Modifiers::COMMAND);
        h.frame(Vec::new());
        assert_eq!(sheet(&mut h).tools.len(), 1, "le formulaire d'enregistrement");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Une seule barre en bas : la grille descend jusqu'à la barre d'état de Tenet (36 px),
    /// qui montre le pied du tableau.
    #[test]
    fn one_status_bar_under_a_table() {
        let (dir, path) = project("status");
        let mut h = Harness::new(&dir, None);
        h.open(&path);
        assert!(wait(&mut h, Duration::from_secs(10), loaded));
        h.frame(Vec::new());
        let screen = h.ctx.content_rect().max.y;
        let bottom = sheet(&mut h).tab.grid.bottom;
        assert!((screen - 36.0 - bottom).abs() <= 1.0, "bas de la grille {bottom}, écran {screen}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// La palette (Ctrl-Maj-A) : les commandes du tableau quand il est l'onglet actif, absentes
    /// sinon.
    #[test]
    fn the_palette_lists_table_commands_on_a_table_only() {
        let _lock = crate::i18n::TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, path) = project("palette");
        let other = dir.join("notes.txt");
        std::fs::write(&other, "bonjour\n").unwrap();
        let mut h = Harness::new(&dir, None);
        h.open(&path);
        assert!(wait(&mut h, Duration::from_secs(10), loaded));
        let pick = |h: &mut Harness, q: &str| {
            h.cmd(crate::commands::Cmd::Palette);
            h.text(q);
            h.frame(Vec::new());
            h.key(Key::Enter, Modifiers::NONE);
            h.frame(Vec::new());
        };
        pick(&mut h, "Marquer les doublons");
        assert_eq!(sheet(&mut h).tools.len(), 1, "l'outil des doublons");
        // Une commande grisée (aucune colonne masquée) : rien.
        sheet(&mut h).tools.clear();
        pick(&mut h, "Afficher les colonnes masquées");
        assert!(sheet(&mut h).tools.is_empty() && sheet(&mut h).tab.grid.hidden.is_empty());
        // Hors tableau : pas de commande du tableau.
        h.open(&other);
        h.frame(Vec::new());
        assert!(matches!(h.app.tabs.get(h.app.active), Some(Tab::Editor(_))));
        pick(&mut h, "Marquer les doublons");
        assert!(h.app.tabs.iter().all(|t| !matches!(t, Tab::Sheet(s) if !s.tools.is_empty())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
