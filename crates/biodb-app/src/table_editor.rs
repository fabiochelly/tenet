//! Structure editing: a table's columns, indexes and foreign keys as fields, and the ALTER (or
//! CREATE) that the changes make, live; schema and table operations (create, rename, copy,
//! empty, drop) in a smaller dialog; the full DDL of a table or a schema, to copy or open.
//! Nothing runs without a click, and a run goes through the usual production checks.

use std::sync::mpsc::{Receiver, channel};

use biodb_core::structure::{self, TableDef};
use biodb_core::table_edit::{COMMON_TYPES, ColumnDef, Default_, Edit, FK_ACTIONS, ForeignKeyDef, IndexDef, IndexKind, Item, ObjectOp, TableModel};
use egui::{Align, Color32, Layout, RichText, Sense, Stroke, Ui, vec2};

use super::App;
use crate::icons::{self, Icon};
use crate::theme;
use crate::widgets::{self, dialog_frame, icon_button, semibold};

/// Where the table editor opens, and what it does first.
#[derive(Clone, Debug)]
pub enum Focus {
    Table,
    Column(String),
    DropColumn(String),
    /// A new column, after this one (None: at the end).
    AddColumn(Option<String>),
    /// A new index, on this column if any.
    AddIndex(Option<String>),
    AddForeignKey(Option<String>),
}

/// What the tree asks for.
#[derive(Clone, Debug)]
pub enum Action {
    EditTable { db: String, table: String, focus: Focus },
    NewTable { db: String },
    Object(ObjectOp),
    /// The DDL of a table, or of the whole schema; copied, or opened in the editor.
    Ddl { db: String, table: Option<String>, to_editor: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Columns,
    Indexes,
    ForeignKeys,
    Table,
}

pub struct TableEditor {
    conn_id: String,
    db: String,
    table: String,
    focus: Option<Focus>,
    rx: Option<Receiver<Result<TableDef, String>>>,
    edit: Option<Edit>,
    error: Option<String>,
    tab: Tab,
    selected: Option<usize>,
}

pub struct ObjectDialog {
    conn_id: String,
    op: ObjectOp,
    /// For what destroys data: the name typed again.
    confirm: String,
}

type Ddl = Result<(String, bool), String>;

#[derive(Default)]
pub struct StructureState {
    pub editor: Option<TableEditor>,
    pub object: Option<ObjectDialog>,
    ddl: Option<Receiver<Ddl>>,
    /// After a run: (connection, schema to reload or all of them, the run was seen going).
    refresh: Option<(String, Option<String>, bool)>,
    /// BIODB_STRUCTURE (tests): already opened.
    pub tested: bool,
}

impl App {
    pub(super) fn structure_action(&mut self, ctx: &egui::Context, si: usize, action: Action) {
        let Some(s) = self.sessions.get(si) else { return };
        let conn_id = s.conn.id.clone();
        match action {
            Action::EditTable { db, table, focus } => {
                let Some(server) = s.server.clone() else { return };
                let (tx, rx) = channel();
                let repaint = ctx.clone();
                let (d, t) = (db.clone(), table.clone());
                self.rt.spawn(async move {
                    let r = structure::fetch(&server, &d, Some(std::slice::from_ref(&t))).await.and_then(|v| v.into_iter().next().ok_or_else(|| format!("Table « {t} » introuvable dans {d}.")));
                    let _ = tx.send(r);
                    repaint.request_repaint();
                });
                self.structure.editor = Some(TableEditor { conn_id, db, table, focus: Some(focus), rx: Some(rx), edit: None, error: None, tab: Tab::Columns, selected: None });
            }
            Action::NewTable { db } => {
                let edit = Edit::new_table(&db);
                self.structure.editor = Some(TableEditor { conn_id, db, table: String::new(), focus: None, rx: None, edit: Some(edit), error: None, tab: Tab::Table, selected: None });
            }
            Action::Object(mut op) => {
                if let ObjectOp::RenameSchema { old, tables, .. } = &mut op {
                    *tables = s.catalog.databases.iter().find(|d| &d.name == old).and_then(|d| d.tables.as_ref()).map(|t| t.iter().filter(|t| !t.is_view).map(|t| t.name.clone()).collect()).unwrap_or_default();
                }
                self.structure.object = Some(ObjectDialog { conn_id, op, confirm: String::new() });
            }
            Action::Ddl { db, table, to_editor } => {
                let Some(server) = s.server.clone() else { return };
                let (tx, rx) = channel();
                let repaint = ctx.clone();
                self.rt.spawn(async move {
                    let r = async {
                        let only = table.clone().map(|t| vec![t]);
                        let defs = structure::fetch(&server, &db, only.as_deref()).await?;
                        Ok(match table {
                            Some(t) => {
                                let d = defs.first().ok_or_else(|| format!("« {t} » introuvable"))?;
                                format!("{};\n", d.create.trim_end().trim_end_matches(';'))
                            }
                            None => {
                                use mysql_async::prelude::Queryable;
                                let mut c = server.pooled().await?;
                                let cs: Option<(String, String)> = c
                                    .exec_first("SELECT DEFAULT_CHARACTER_SET_NAME, DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = ?", (db.as_str(),))
                                    .await
                                    .map_err(|e| e.to_string())?;
                                let (charset, collation) = cs.unwrap_or_default();
                                biodb_core::table_edit::schema_ddl(&db, &charset, &collation, &defs)
                            }
                        })
                    }
                    .await;
                    let _ = tx.send(r.map(|ddl: String| (ddl, to_editor)));
                    repaint.request_repaint();
                });
                self.structure.ddl = Some(rx);
            }
        }
    }

    /// Runs `sql` on the connection `conn_id`, or puts it in its editor; the tree is read again
    /// once the run is over.
    fn structure_apply(&mut self, ctx: &egui::Context, conn_id: &str, sql: &[String], run: bool, reload: Option<String>) {
        let Some(i) = self.sessions.iter().position(|s| s.conn.id == conn_id) else { return };
        self.active = i;
        let script = sql.join("\n\n");
        if run {
            self.run_list(sql.to_vec());
            self.structure.refresh = Some((conn_id.to_string(), reload, false));
        } else {
            let s = &mut self.sessions[i];
            let sep = if s.editor.text.trim().is_empty() { "" } else { "\n\n" };
            s.editor.cursor = s.editor.text.len();
            s.editor.selection = None;
            s.editor.insert(ctx, &format!("{sep}{script}"));
            self.info("Requête ajoutée à l'éditeur");
        }
    }

    pub(super) fn structure_dialogs(&mut self, ctx: &egui::Context) {
        // The DDL asked for.
        if let Some(rx) = &self.structure.ddl
            && let Ok(r) = rx.try_recv()
        {
            self.structure.ddl = None;
            match r {
                Ok((ddl, false)) => {
                    let lines = ddl.lines().count();
                    ctx.copy_text(ddl);
                    self.info(format!("DDL copié dans le presse-papiers ({lines} lignes)"));
                }
                Ok((ddl, true)) => {
                    if let Some(s) = self.sessions.get_mut(self.active) {
                        let sep = if s.editor.text.trim().is_empty() { "" } else { "\n\n" };
                        s.editor.cursor = s.editor.text.len();
                        s.editor.selection = None;
                        s.editor.insert(ctx, &format!("{sep}{ddl}"));
                    }
                }
                Err(e) => self.error(format!("DDL : {e}")),
            }
        }
        // The tree, read again after a structure change.
        if let Some((id, db, seen)) = self.structure.refresh.clone()
            && let Some(s) = self.sessions.iter_mut().find(|s| s.conn.id == id)
        {
            if s.is_running() {
                self.structure.refresh = Some((id, db, true));
            } else if seen {
                self.structure.refresh = None;
                match db {
                    Some(db) => s.reload_tables(&db),
                    None => s.refresh_databases(),
                }
            }
        }
        self.table_editor_ui(ctx);
        self.object_dialog_ui(ctx);
    }

    fn table_editor_ui(&mut self, ctx: &egui::Context) {
        let Some(te) = &mut self.structure.editor else { return };
        if let Some(rx) = &te.rx
            && let Ok(r) = rx.try_recv()
        {
            te.rx = None;
            match r {
                Ok(def) if def.is_view => te.error = Some(format!("« {} » est une vue : sa structure vient de sa requête.", def.name)),
                Ok(def) => {
                    let mut edit = Edit::existing(&te.db, TableModel::from_def(&def));
                    apply_focus(te, &mut edit);
                    te.edit = Some(edit);
                }
                Err(e) => te.error = Some(e),
            }
        }
        let production = self.sessions.iter().find(|s| s.conn.id == te.conn_id).is_some_and(|s| s.conn.production);
        let screen = ctx.content_rect();
        let (w, h) = ((screen.width() * 0.94).min(1500.0) - 44.0, (screen.height() * 0.92).min(980.0) - 44.0);
        let mut close = false;
        let mut apply: Option<bool> = None;
        let te = self.structure.editor.as_mut().unwrap();
        let sql = te.edit.as_ref().map(|e| e.sql()).unwrap_or_default();
        let problems = te.edit.as_ref().map(problems).unwrap_or_default();
        egui::Modal::new(egui::Id::unique("table-editor")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(w);
            ui.set_height(h);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                icons::paint(ui.painter(), Icon::Table, r, theme::ACCENT);
                let title = if te.table.is_empty() { format!("Nouvelle table dans {}", te.db) } else { format!("Structure de {}.{}", te.db, te.table) };
                ui.label(RichText::new(title).font(semibold(18.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, Icon::Cross, "Fermer (Échap)", true, None).clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(8.0);
            let Some(edit) = te.edit.as_mut() else {
                match &te.error {
                    Some(e) => ui.label(RichText::new(e).color(theme::ERROR)),
                    None => ui.label(RichText::new("Lecture de la structure…").color(theme::FAINT)),
                };
                return;
            };
            ui.horizontal(|ui| {
                let n = |v: usize| Some(v.to_string());
                for (tab, label, count) in [(Tab::Columns, "Colonnes", n(edit.columns.len())), (Tab::Indexes, "Index", n(edit.indexes.len())), (Tab::ForeignKeys, "Clés étrangères", n(edit.foreign_keys.len())), (Tab::Table, "Table", None)] {
                    if super::pill(ui, label, count.as_deref(), theme::ACCENT, te.tab == tab).clicked() {
                        te.tab = tab;
                    }
                }
            });
            ui.add_space(8.0);
            let sql_h = 170.0;
            let body_h = (ui.available_height() - sql_h - 70.0).max(120.0);
            egui::ScrollArea::vertical().id_salt("te-body").max_height(body_h).min_scrolled_height(body_h).auto_shrink([false, false]).show(ui, |ui| match te.tab {
                Tab::Columns => columns_tab(ui, edit, &mut te.selected),
                Tab::Indexes => indexes_tab(ui, edit),
                Tab::ForeignKeys => foreign_keys_tab(ui, edit),
                Tab::Table => table_tab(ui, edit),
            });
            ui.add_space(6.0);
            for p in &problems {
                ui.label(RichText::new(format!("⚠ {p}")).color(theme::ORANGE).size(12.5));
            }
            let script = if sql.is_empty() { "-- Aucune modification".to_string() } else { sql.join("\n\n") };
            super::diff_view::sql_panel(ui, &script, sql_h);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let ok = !sql.is_empty() && problems.is_empty();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if production { "Exécuter (PRODUCTION)" } else { "Exécuter" };
                    if widgets::accent_button(ui, Icon::Play, label, ok).clicked() {
                        apply = Some(true);
                    }
                    if widgets::plain_button(ui, Icon::FileText, "Ouvrir dans l'éditeur", !sql.is_empty()).clicked() {
                        apply = Some(false);
                    }
                    if widgets::plain_button(ui, Icon::Copy, "Copier le SQL", !sql.is_empty()).clicked() {
                        ui.ctx().copy_text(script.clone());
                    }
                });
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !egui::Popup::is_any_open(ctx) {
            close = true;
        }
        if let Some(run) = apply {
            let te = self.structure.editor.as_ref().unwrap();
            let (id, db) = (te.conn_id.clone(), te.db.clone());
            self.structure_apply(ctx, &id, &sql, run, Some(db));
            close = true;
        }
        if close {
            self.structure.editor = None;
        }
    }

    fn object_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(od) = &mut self.structure.object else { return };
        let production = self.sessions.iter().find(|s| s.conn.id == od.conn_id).is_some_and(|s| s.conn.production);
        let schemas: Vec<String> = self.sessions.iter().find(|s| s.conn.id == od.conn_id).map(|s| s.catalog.databases.iter().map(|d| d.name.clone()).collect()).unwrap_or_default();
        let mut close = false;
        let mut apply: Option<bool> = None;
        let sql = od.op.sql();
        let target = match &od.op {
            ObjectOp::DropSchema { name } => name.clone(),
            ObjectOp::DropTable { table, .. } | ObjectOp::TruncateTable { table, .. } => table.clone(),
            ObjectOp::RenameSchema { old, drop_old: true, .. } => old.clone(),
            _ => String::new(),
        };
        let confirmed = !od.op.destructive() || od.confirm.trim() == target;
        egui::Modal::new(egui::Id::unique("object-dialog")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(od.op.title()).font(semibold(18.0)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon_button(ui, Icon::Cross, "Fermer (Échap)", true, None).clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(10.0);
            let field = |ui: &mut Ui, label: &str, value: &mut String, hint: &str| {
                widgets::field_label(ui, label);
                ui.add(egui::TextEdit::singleline(value).hint_text(hint).desired_width(f32::INFINITY));
                ui.add_space(6.0);
            };
            match &mut od.op {
                ObjectOp::CreateSchema { name, charset, collation } => {
                    field(ui, "Nom", name, "nouveau_schema");
                    field(ui, "Jeu de caractères", charset, "utf8mb4 (défaut du serveur si vide)");
                    field(ui, "Collation", collation, "utf8mb4_0900_ai_ci");
                }
                ObjectOp::AlterSchema { name, charset, collation } => {
                    ui.label(format!("Schéma : {name}"));
                    ui.add_space(6.0);
                    field(ui, "Jeu de caractères par défaut", charset, "utf8mb4");
                    field(ui, "Collation par défaut", collation, "utf8mb4_0900_ai_ci");
                    ui.label(RichText::new("Ne change que le défaut des futures tables, pas les tables existantes.").color(theme::FAINT).size(12.0));
                }
                ObjectOp::RenameSchema { old, new, tables, drop_old } => {
                    field(ui, &format!("Nouveau nom de « {old} »"), new, "");
                    ui.label(RichText::new(format!("MySQL ne sait pas renommer un schéma : un nouveau est créé et ses {} table(s) y sont déplacées. Vues, routines, triggers et événements ne suivent pas.", tables.len())).color(theme::FAINT).size(12.0));
                    ui.add_space(6.0);
                    crate::widgets::checkbox(ui, drop_old, "Supprimer ensuite l'ancien schéma");
                }
                ObjectOp::DropSchema { name } => {
                    ui.label(RichText::new(format!("Le schéma « {name} » et toutes ses tables seront supprimés.")).color(theme::ERROR));
                }
                ObjectOp::RenameTable { db: _, old, new_db, new } => {
                    field(ui, &format!("Nouveau nom de « {old} »"), new, "");
                    widgets::field_label(ui, "Schéma");
                    if let Some(p) = widgets::search_combo(ui, "rename-target-db", new_db, &schemas, 300.0, Some((Icon::Database, theme::YELLOW))) {
                        *new_db = p;
                    }
                    ui.add_space(6.0);
                }
                ObjectOp::CopyTable { table, new, with_data, .. } => {
                    field(ui, &format!("Nom de la copie de « {table} »"), new, "");
                    crate::widgets::checkbox(ui, with_data, "Copier aussi les données");
                }
                ObjectOp::TruncateTable { table, .. } => {
                    ui.label(RichText::new(format!("Toutes les lignes de « {table} » seront supprimées ; la structure reste.")).color(theme::ERROR));
                }
                ObjectOp::DropTable { table, is_view, .. } => {
                    let what = if *is_view { "La vue" } else { "La table et ses données" };
                    ui.label(RichText::new(format!("{what} « {table} » seront supprimées.")).color(theme::ERROR));
                }
            }
            if od.op.destructive() {
                ui.add_space(8.0);
                widgets::field_label(ui, &format!("Tapez « {target} » pour confirmer"));
                ui.add(egui::TextEdit::singleline(&mut od.confirm).desired_width(f32::INFINITY));
            }
            ui.add_space(10.0);
            let script = if sql.is_empty() { "-- Renseignez les champs".to_string() } else { sql.join("\n\n") };
            super::diff_view::sql_panel(ui, &script, 130.0);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if production { "Exécuter (PRODUCTION)" } else { "Exécuter" };
                    if widgets::accent_button(ui, Icon::Play, label, !sql.is_empty() && confirmed).clicked() {
                        apply = Some(true);
                    }
                    if widgets::plain_button(ui, Icon::FileText, "Ouvrir dans l'éditeur", !sql.is_empty()).clicked() {
                        apply = Some(false);
                    }
                    if widgets::plain_button(ui, Icon::Copy, "Copier le SQL", !sql.is_empty()).clicked() {
                        ui.ctx().copy_text(script.clone());
                    }
                });
            });
        });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !egui::Popup::is_any_open(ctx) {
            close = true;
        }
        if let Some(run) = apply {
            let od = self.structure.object.as_ref().unwrap();
            let id = od.conn_id.clone();
            let reload = match &od.op {
                ObjectOp::RenameTable { db, new_db, .. } if db == new_db => Some(db.clone()),
                ObjectOp::CopyTable { db, .. } | ObjectOp::TruncateTable { db, .. } | ObjectOp::DropTable { db, .. } => Some(db.clone()),
                _ => None,
            };
            self.structure_apply(ctx, &id, &sql, run, reload);
            close = true;
        }
        if close {
            self.structure.object = None;
        }
    }
}

fn apply_focus(te: &mut TableEditor, edit: &mut Edit) {
    let pos = |edit: &Edit, name: &str| edit.columns.iter().position(|c| c.def.name == name);
    match te.focus.take() {
        Some(Focus::Column(name)) => te.selected = pos(edit, &name),
        Some(Focus::DropColumn(name)) => {
            if let Some(i) = pos(edit, &name) {
                edit.columns.remove(i);
                // Its indexes lose it: the server drops them with it when it was alone.
                edit.indexes.retain(|x| !(x.def.columns.split(',').count() == 1 && x.def.columns.contains(&format!("`{name}`"))));
            }
        }
        Some(Focus::AddColumn(after)) => {
            let at = after.and_then(|a| pos(edit, &a)).map_or(edit.columns.len(), |i| i + 1);
            edit.columns.insert(at, Item { def: ColumnDef::new(&unused(edit, "nouvelle_colonne"), "varchar(255)"), orig: None });
            te.selected = Some(at);
        }
        Some(Focus::AddIndex(col)) => {
            te.tab = Tab::Indexes;
            let name = unused_index(edit, &format!("ix_{}", col.clone().unwrap_or_else(|| te.table.clone())));
            edit.indexes.push(Item { def: IndexDef { name, kind: IndexKind::Index, columns: col.unwrap_or_default(), rest: String::new() }, orig: None });
        }
        Some(Focus::AddForeignKey(col)) => {
            te.tab = Tab::ForeignKeys;
            let base = format!("fk_{}_{}", te.table, col.clone().unwrap_or_default());
            edit.foreign_keys.push(Item { def: ForeignKeyDef { name: base.trim_end_matches('_').to_string(), columns: col.unwrap_or_default(), ..Default::default() }, orig: None });
        }
        Some(Focus::Table) | None => {}
    }
}

fn unused(edit: &Edit, base: &str) -> String {
    let taken = |n: &str| edit.columns.iter().any(|c| c.def.name.eq_ignore_ascii_case(n));
    if !taken(base) {
        return base.into();
    }
    (2..).map(|i| format!("{base}_{i}")).find(|n| !taken(n)).unwrap()
}

fn unused_index(edit: &Edit, base: &str) -> String {
    let taken = |n: &str| edit.indexes.iter().any(|c| c.def.name.eq_ignore_ascii_case(n));
    if !taken(base) {
        return base.into();
    }
    (2..).map(|i| format!("{base}_{i}")).find(|n| !taken(n)).unwrap()
}

/// What the server would refuse, found before sending.
fn problems(edit: &Edit) -> Vec<String> {
    let mut out = Vec::new();
    if edit.name.trim().is_empty() {
        out.push("la table n'a pas de nom".into());
    }
    if edit.columns.is_empty() {
        out.push("une table a au moins une colonne".into());
    }
    let mut seen = std::collections::HashSet::new();
    for c in &edit.columns {
        if c.def.name.trim().is_empty() {
            out.push("une colonne n'a pas de nom".into());
        } else if !seen.insert(c.def.name.to_lowercase()) {
            out.push(format!("deux colonnes s'appellent « {} »", c.def.name));
        }
        if c.def.data_type.trim().is_empty() {
            out.push(format!("« {} » n'a pas de type", c.def.name));
        }
    }
    if edit.columns.iter().filter(|c| c.def.auto_increment).count() > 1 {
        out.push("une seule colonne AUTO_INCREMENT par table".into());
    }
    if edit.indexes.iter().filter(|x| x.def.kind == IndexKind::Primary).count() > 1 {
        out.push("une seule clé primaire par table".into());
    }
    for x in &edit.indexes {
        if x.def.columns.trim().is_empty() {
            out.push(format!("l'index « {} » n'a pas de colonne", x.def.name));
        }
        if x.def.kind != IndexKind::Primary && x.def.name.trim().is_empty() {
            out.push("un index n'a pas de nom".into());
        }
    }
    for f in &edit.foreign_keys {
        if f.def.name.trim().is_empty() || f.def.columns.trim().is_empty() || f.def.ref_table.trim().is_empty() || f.def.ref_columns.trim().is_empty() {
            out.push(format!("la clé étrangère « {} » est incomplète", f.def.name));
        }
    }
    out.dedup();
    out
}

/// A cell of exactly `w` points, so that rows and their header line up.
fn cell<R>(ui: &mut Ui, w: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(vec2(w, 26.0), Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_width(w);
        ui.set_max_width(w);
        add(ui)
    })
    .inner
}

fn header(ui: &mut Ui, cols: &[(&str, f32)]) {
    ui.horizontal(|ui| {
        for (label, w) in cols {
            let (r, _) = ui.allocate_exact_size(vec2(*w, 18.0), Sense::hover());
            ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, *label, egui::FontId::proportional(11.5), theme::FAINT);
        }
    });
}

fn text(ui: &mut Ui, value: &mut String, width: f32, hint: &str, mono: bool) -> egui::Response {
    let mut t = egui::TextEdit::singleline(value).desired_width(width).hint_text(hint);
    if mono {
        t = t.font(egui::TextStyle::Monospace);
    }
    ui.add(t)
}

/// A colour stripe: green for added, orange for changed.
fn stripe(ui: &mut Ui, color: Option<Color32>) {
    let (r, _) = ui.allocate_exact_size(vec2(4.0, 24.0), Sense::hover());
    if let Some(c) = color {
        ui.painter().rect_filled(r, 2.0, c);
    }
}

/// A menu of the table's columns: the one picked is added to `list`.
fn column_menu(ui: &mut Ui, columns: &[String], list: &mut String) {
    ui.menu_button("+", |ui| {
        for c in columns {
            if ui.button(c).clicked() {
                if !list.trim().is_empty() {
                    list.push_str(", ");
                }
                list.push_str(c);
                ui.close();
            }
        }
    })
    .response
    .on_hover_text("Ajouter une colonne");
}

fn columns_tab(ui: &mut Ui, edit: &mut Edit, selected: &mut Option<usize>) {
    header(ui, &[("", 24.0), ("", 64.0), ("Nom", 170.0), ("Type", 206.0), ("NULL", 40.0), ("A_I", 40.0), ("Défaut", 262.0), ("Commentaire", 200.0)]);
    let n = edit.columns.len();
    let mut action: Option<(usize, i32)> = None; // (row, -1 up / +1 down / 0 delete)
    for i in 0..n {
        let changed = edit.column_changed(i);
        let color = if edit.columns[i].orig.is_none() {
            Some(theme::GREEN)
        } else if changed {
            Some(theme::ORANGE)
        } else {
            None
        };
        let is_sel = *selected == Some(i);
        let row = egui::Frame::new().fill(if is_sel { theme::mix(theme::BG, theme::ACCENT, 0.10) } else { Color32::TRANSPARENT }).corner_radius(6).show(ui, |ui| {
            ui.horizontal(|ui| {
                stripe(ui, color);
                cell(ui, 64.0, |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if icon_button(ui, Icon::ChevronUp, "Monter", i > 0, None).clicked() {
                        action = Some((i, -1));
                    }
                    if icon_button(ui, Icon::ChevronDown, "Descendre", i + 1 < n, None).clicked() {
                        action = Some((i, 1));
                    }
                });
                let c = &mut edit.columns[i].def;
                let r = cell(ui, 170.0, |ui| text(ui, &mut c.name, 170.0, "nom", true));
                if r.gained_focus() {
                    *selected = Some(i);
                }
                cell(ui, 206.0, |ui| {
                let r = text(ui, &mut c.data_type, 170.0, "type", true);
                if r.gained_focus() {
                    *selected = Some(i);
                }
                ui.menu_button("…", |ui| {
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for t in COMMON_TYPES {
                            if ui.button(*t).clicked() {
                                c.data_type = t.to_string();
                                ui.close();
                            }
                        }
                    });
                })
                .response
                .on_hover_text("Types courants");
                });
                cell(ui, 40.0, |ui| crate::widgets::checkbox(ui, &mut c.nullable, "").on_hover_text("Accepte NULL"));
                cell(ui, 40.0, |ui| crate::widgets::checkbox(ui, &mut c.auto_increment, "").on_hover_text("AUTO_INCREMENT"));
                cell(ui, 262.0, |ui| default_editor(ui, i, c));
                text(ui, &mut c.comment, (ui.available_width() - 40.0).max(80.0), "", false);
                if icon_button(ui, Icon::Trash, "Supprimer la colonne", true, Some(theme::ERROR)).clicked() {
                    action = Some((i, 0));
                }
            });
        });
        if row.response.interact(Sense::click()).clicked() {
            *selected = Some(i);
        }
    }
    match action {
        Some((i, 0)) => {
            edit.columns.remove(i);
            *selected = None;
        }
        Some((i, d)) => {
            let j = (i as i32 + d) as usize;
            edit.columns.swap(i, j);
            *selected = Some(j);
        }
        None => {}
    }
    ui.add_space(6.0);
    if widgets::plain_button(ui, Icon::Plus, "Ajouter une colonne", true).clicked() {
        let name = unused(edit, "nouvelle_colonne");
        edit.columns.push(Item { def: ColumnDef::new(&name, "varchar(255)"), orig: None });
        *selected = Some(edit.columns.len() - 1);
    }
    // The selected column's less common settings.
    if let Some(i) = *selected
        && let Some(item) = edit.columns.get_mut(i)
    {
        ui.add_space(10.0);
        ui.separator();
        ui.label(RichText::new(format!("Détails de « {} »", item.def.name)).font(semibold(13.5)));
        ui.add_space(4.0);
        let c = &mut item.def;
        let pair = |ui: &mut Ui, label: &str, value: &mut String, hint: &str| {
            cell(ui, 150.0, |ui| ui.label(label));
            cell(ui, 300.0, |ui| text(ui, value, 290.0, hint, true));
        };
        ui.horizontal(|ui| {
            pair(ui, "Jeu de caractères", &mut c.charset, "celui de la table");
            pair(ui, "Collation", &mut c.collation, "celle de la table");
        });
        ui.horizontal(|ui| {
            pair(ui, "ON UPDATE", &mut c.on_update, "CURRENT_TIMESTAMP");
            pair(ui, "Autres attributs", &mut c.rest, "INVISIBLE…");
        });
        ui.horizontal(|ui| {
            pair(ui, "Colonne générée", &mut c.generated, "GENERATED ALWAYS AS (…) STORED");
        });
    }
}

fn default_editor(ui: &mut Ui, i: usize, c: &mut ColumnDef) {
    let kinds = ["Aucun", "NULL", "Valeur", "Expression"];
    let current = match &c.default {
        Default_::None => 0,
        Default_::Null => 1,
        Default_::Value(_) => 2,
        Default_::Expr(_) => 3,
    };
    let mut pick = current;
    egui::ComboBox::from_id_salt(("default-kind", i)).icon(crate::widgets::combo_chevron).width(104.0).selected_text(kinds[current]).show_ui(ui, |ui| {
        for (k, label) in kinds.iter().enumerate() {
            ui.selectable_value(&mut pick, k, *label);
        }
    });
    if pick != current {
        let carried = match &c.default {
            Default_::Value(v) | Default_::Expr(v) => v.clone(),
            _ => String::new(),
        };
        c.default = match pick {
            0 => Default_::None,
            1 => Default_::Null,
            2 => Default_::Value(carried),
            _ => Default_::Expr(if carried.is_empty() { "CURRENT_TIMESTAMP".into() } else { carried }),
        };
    }
    match &mut c.default {
        Default_::Value(v) => {
            text(ui, v, 150.0, "valeur", true);
        }
        Default_::Expr(v) => {
            text(ui, v, 150.0, "expression", true);
        }
        _ => {}
    }
}

fn indexes_tab(ui: &mut Ui, edit: &mut Edit) {
    let names: Vec<String> = edit.columns.iter().map(|c| c.def.name.clone()).collect();
    header(ui, &[("", 4.0), ("Nom", 200.0), ("Type", 130.0), ("Colonnes", 360.0), ("Options", 200.0)]);
    let mut remove = None;
    for (i, item) in edit.indexes.iter_mut().enumerate() {
        let color = if item.orig.is_none() {
            Some(theme::GREEN)
        } else if edit.original.as_ref().and_then(|o| item.orig.and_then(|k| o.indexes.get(k))) != Some(&item.def) {
            Some(theme::ORANGE)
        } else {
            None
        };
        ui.horizontal(|ui| {
            stripe(ui, color);
            let x = &mut item.def;
            cell(ui, 200.0, |ui| ui.add_enabled_ui(x.kind != IndexKind::Primary, |ui| text(ui, &mut x.name, 190.0, "nom", true)));
            cell(ui, 130.0, |ui| {
                egui::ComboBox::from_id_salt(("ix-kind", i)).icon(crate::widgets::combo_chevron).width(118.0).selected_text(x.kind.label()).show_ui(ui, |ui| {
                    for k in IndexKind::ALL {
                        ui.selectable_value(&mut x.kind, k, k.label());
                    }
                })
            });
            if x.kind == IndexKind::Primary {
                x.name = "PRIMARY".into();
            }
            cell(ui, 360.0, |ui| {
                text(ui, &mut x.columns, 320.0, "a, b(10)", true);
                column_menu(ui, &names, &mut x.columns);
            });
            text(ui, &mut x.rest, (ui.available_width() - 40.0).max(80.0), "USING BTREE, COMMENT '…'", true);
            if icon_button(ui, Icon::Trash, "Supprimer l'index", true, Some(theme::ERROR)).clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        edit.indexes.remove(i);
    }
    ui.add_space(6.0);
    if widgets::plain_button(ui, Icon::Plus, "Ajouter un index", true).clicked() {
        let name = unused_index(edit, &format!("ix_{}", edit.name));
        edit.indexes.push(Item { def: IndexDef { name, ..Default::default() }, orig: None });
    }
}

fn foreign_keys_tab(ui: &mut Ui, edit: &mut Edit) {
    let names: Vec<String> = edit.columns.iter().map(|c| c.def.name.clone()).collect();
    header(ui, &[("", 4.0), ("Nom", 190.0), ("Colonnes", 200.0), ("Table référencée", 200.0), ("Colonnes réf.", 160.0), ("ON DELETE", 130.0), ("ON UPDATE", 130.0)]);
    let mut remove = None;
    for (i, item) in edit.foreign_keys.iter_mut().enumerate() {
        let color = if item.orig.is_none() {
            Some(theme::GREEN)
        } else if edit.original.as_ref().and_then(|o| item.orig.and_then(|k| o.foreign_keys.get(k))) != Some(&item.def) {
            Some(theme::ORANGE)
        } else {
            None
        };
        ui.horizontal(|ui| {
            stripe(ui, color);
            let f = &mut item.def;
            cell(ui, 190.0, |ui| text(ui, &mut f.name, 182.0, "nom", true));
            cell(ui, 200.0, |ui| {
                text(ui, &mut f.columns, 160.0, "colonne", true);
                column_menu(ui, &names, &mut f.columns);
            });
            cell(ui, 200.0, |ui| text(ui, &mut f.ref_table, 192.0, "table", true));
            cell(ui, 160.0, |ui| text(ui, &mut f.ref_columns, 152.0, "id", true));
            for (salt, v) in [("on-delete", &mut f.on_delete), ("on-update", &mut f.on_update)] {
                egui::ComboBox::from_id_salt((salt, i)).icon(crate::widgets::combo_chevron).icon(crate::widgets::combo_chevron).width(122.0).selected_text(if v.is_empty() { "(défaut)" } else { v.as_str() }).show_ui(ui, |ui| {
                    ui.selectable_value(v, String::new(), "(défaut)");
                    for a in FK_ACTIONS {
                        ui.selectable_value(v, a.to_string(), a);
                    }
                });
            }
            if icon_button(ui, Icon::Trash, "Supprimer la clé étrangère", true, Some(theme::ERROR)).clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        edit.foreign_keys.remove(i);
    }
    ui.add_space(6.0);
    if widgets::plain_button(ui, Icon::Plus, "Ajouter une clé étrangère", true).clicked() {
        edit.foreign_keys.push(Item { def: ForeignKeyDef { name: format!("fk_{}_", edit.name), ..Default::default() }, orig: None });
    }
}

fn table_tab(ui: &mut Ui, edit: &mut Edit) {
    egui::Grid::new("table-tab").num_columns(2).spacing(vec2(14.0, 8.0)).show(ui, |ui| {
        ui.label("Nom");
        text(ui, &mut edit.name, 320.0, "nom_de_la_table", true);
        ui.end_row();
        ui.label("Moteur");
        text(ui, &mut edit.engine, 320.0, "InnoDB", true);
        ui.end_row();
        ui.label("Commentaire");
        text(ui, &mut edit.comment, 520.0, "", false);
        ui.end_row();
    });
    if let Some(o) = &edit.original
        && (!o.charset.is_empty() || !o.collation.is_empty())
    {
        ui.add_space(6.0);
        ui.label(RichText::new(format!("Jeu de caractères {} · collation {}", o.charset, if o.collation.is_empty() { "par défaut" } else { &o.collation })).color(theme::FAINT).size(12.0));
    }
    let _ = Stroke::NONE;
}
