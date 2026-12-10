//! What the server holds, as far as the completion and the tree need: databases, their tables
//! and views, and the columns of each. Loaded once per database in one query, and kept.

use std::collections::HashMap;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// As the server writes it: `varchar(255)`, `int(10) unsigned`…
    pub column_type: String,
    /// PRI, UNI, MUL or empty.
    pub key: String,
    pub nullable: bool,
    pub comment: String,
    /// The default, as the server gives it (None: no default).
    pub default: Option<String>,
    /// `auto_increment`, `VIRTUAL GENERATED`, `on update CURRENT_TIMESTAMP`…
    pub extra: String,
}

impl Column {
    pub fn auto_increment(&self) -> bool {
        self.extra.to_ascii_lowercase().contains("auto_increment")
    }

    pub fn generated(&self) -> bool {
        self.extra.to_ascii_uppercase().contains("GENERATED")
    }

    /// Must be given a value in an INSERT: NOT NULL, no default, not filled by the server.
    pub fn required(&self) -> bool {
        !self.nullable && self.default.is_none() && !self.auto_increment() && !self.generated()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub name: String,
    pub is_view: bool,
    pub rows_estimate: Option<u64>,
    pub columns: Vec<Column>,
}

#[derive(Clone, Debug, Default)]
pub struct Database {
    pub name: String,
    /// None until loaded.
    pub tables: Option<Vec<Table>>,
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub databases: Vec<Database>,
    /// The database statements run in (USE).
    pub current: Option<String>,
    /// lower-case "db\0table" → (database index, table index).
    index: HashMap<String, (usize, usize)>,
}

fn key(db: &str, table: &str) -> String {
    let mut k = String::with_capacity(db.len() + table.len() + 1);
    k.push_str(&db.to_lowercase());
    k.push('\0');
    k.push_str(&table.to_lowercase());
    k
}

impl Catalog {
    pub fn set_databases(&mut self, names: Vec<String>) {
        let mut old: HashMap<String, Database> = self.databases.drain(..).map(|d| (d.name.clone(), d)).collect();
        self.databases = names.into_iter().map(|name| old.remove(&name).unwrap_or(Database { name, tables: None })).collect();
        self.reindex();
    }

    pub fn set_tables(&mut self, db: &str, tables: Vec<Table>) {
        if let Some(d) = self.databases.iter_mut().find(|d| d.name == db) {
            d.tables = Some(tables);
        } else {
            self.databases.push(Database { name: db.to_string(), tables: Some(tables) });
        }
        self.reindex();
    }

    fn reindex(&mut self) {
        self.index.clear();
        for (di, d) in self.databases.iter().enumerate() {
            for (ti, t) in d.tables.iter().flatten().enumerate() {
                self.index.insert(key(&d.name, &t.name), (di, ti));
            }
        }
    }

    pub fn database(&self, name: &str) -> Option<&Database> {
        self.databases.iter().find(|d| d.name.eq_ignore_ascii_case(name))
    }

    /// A table by name, in `db` or else the current database.
    pub fn table(&self, db: Option<&str>, name: &str) -> Option<&Table> {
        let db = db.or(self.current.as_deref())?;
        let (di, ti) = *self.index.get(&key(db, name))?;
        self.databases[di].tables.as_ref()?.get(ti)
    }

    pub fn tables_of(&self, db: Option<&str>) -> &[Table] {
        db.or(self.current.as_deref())
            .and_then(|db| self.database(db))
            .and_then(|d| d.tables.as_deref())
            .unwrap_or(&[])
    }

    /// Whether the tables of the current database (or `db`) are known.
    pub fn loaded(&self, db: &str) -> bool {
        self.database(db).is_some_and(|d| d.tables.is_some())
    }
}
