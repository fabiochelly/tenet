//! Editing a result in place: which results can be edited (one table, its key in the result),
//! the changes kept until applied, and the UPDATE / INSERT / DELETE they make.

use std::collections::{BTreeMap, BTreeSet};

use biodb_core::db::{Cells, ColumnInfo};
use biodb_core::export::{is_number_literal, quote_ident, quote_string};

/// The table a result comes from, and the columns that find a row in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub schema: String,
    pub table: String,
    /// Positions in the result of the key's columns.
    pub key: Vec<usize>,
    /// PRIMARY, or the unique index used.
    pub key_name: String,
    /// Columns of the result that belong to the table (others are expressions: read only).
    pub editable: Vec<bool>,
}

impl Target {
    pub fn qualified(&self) -> String {
        format!("{}.{}", quote_ident(&self.schema), quote_ident(&self.table))
    }
}

/// Whether a result may be edited, as known so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Editable {
    #[default]
    Unknown,
    Checking,
    No(String),
    Yes(Target),
}

/// The table every column comes from, or why there is none. Columns of no table (expressions)
/// are allowed, read only.
pub fn single_table(columns: &[ColumnInfo]) -> Result<(String, String), String> {
    let mut found: Option<(&str, &str)> = None;
    for c in columns {
        if c.table.is_empty() {
            continue;
        }
        match found {
            None => found = Some((&c.schema, &c.table)),
            Some((s, t)) if s == c.schema && t == c.table => {}
            Some(_) => return Err("le résultat mêle plusieurs tables".into()),
        }
    }
    let (s, t) = found.ok_or("aucune colonne ne vient d'une table")?;
    if s.is_empty() {
        return Err("base de la table inconnue".into());
    }
    Ok((s.to_string(), t.to_string()))
}

/// One index of the table: (name, unique, columns in order, all NOT NULL).
pub type Index = (String, bool, Vec<String>, bool);

/// Picks the key: the primary key, else a unique index of NOT NULL columns, all in the result.
pub fn choose_key(schema: &str, table: &str, columns: &[ColumnInfo], indexes: &[Index]) -> Result<Target, String> {
    let pos = |name: &str| columns.iter().position(|c| c.table == table && c.org_name.eq_ignore_ascii_case(name));
    let mut ordered: Vec<&Index> = indexes.iter().filter(|i| i.1).collect();
    ordered.sort_by_key(|i| (i.0 != "PRIMARY", i.2.len()));
    if ordered.is_empty() {
        return Err(format!("{table} n'a ni clé primaire ni index unique"));
    }
    for (name, _, cols, not_null) in &ordered {
        if !not_null {
            continue;
        }
        let key: Option<Vec<usize>> = cols.iter().map(|c| pos(c)).collect();
        if let Some(key) = key {
            if key.iter().any(|&k| columns[k].binary) {
                continue;
            }
            let editable = columns.iter().map(|c| c.table == table && !c.org_name.is_empty() && !c.binary).collect();
            return Ok(Target { schema: schema.into(), table: table.into(), key, key_name: name.clone(), editable });
        }
    }
    let first = ordered[0];
    Err(format!("la clé de {table} ({}) n'est pas dans le résultat", first.2.join(", ")))
}

/// Changes waiting to be applied. New rows are appended to the cells (from `base_rows` on).
#[derive(Clone, Debug, Default)]
pub struct Edits {
    pub base_rows: usize,
    /// (row, column) → new value (None = NULL).
    pub changes: BTreeMap<(usize, usize), Option<String>>,
    pub deleted: BTreeSet<usize>,
}

impl Edits {
    pub fn new(base_rows: usize) -> Self {
        Self { base_rows, ..Default::default() }
    }

    pub fn is_empty(&self, rows: usize) -> bool {
        self.changes.is_empty() && self.deleted.is_empty() && rows <= self.base_rows
    }

    pub fn is_new(&self, row: usize) -> bool {
        row >= self.base_rows
    }

    /// The value shown: the change if any, else the cell.
    pub fn value<'a>(&'a self, cells: &'a Cells, row: usize, col: usize) -> Option<&'a str> {
        match self.changes.get(&(row, col)) {
            Some(v) => v.as_deref(),
            None => cells.get(row, col),
        }
    }

    /// Sets a cell; back to its original value, the change goes.
    pub fn set(&mut self, cells: &Cells, row: usize, col: usize, value: Option<String>) {
        if !self.is_new(row) && cells.get(row, col) == value.as_deref() {
            self.changes.remove(&(row, col));
        } else {
            self.changes.insert((row, col), value);
        }
    }

    /// How many statements the changes make.
    pub fn count(&self, rows: usize) -> usize {
        let updated: BTreeSet<usize> = self.changes.keys().map(|(r, _)| *r).filter(|r| *r < self.base_rows && !self.deleted.contains(r)).collect();
        let inserted = (self.base_rows..rows).filter(|r| !self.deleted.contains(r)).count();
        updated.len() + inserted + self.deleted.iter().filter(|r| **r < self.base_rows).count()
    }
}

/// A value as a literal of the column's type.
fn literal(col: &ColumnInfo, v: Option<&str>) -> String {
    match v {
        None => "NULL".into(),
        Some(s) if col.numeric && is_number_literal(s.trim()) => s.trim().to_string(),
        Some(s) => quote_string(s),
    }
}

fn where_key(t: &Target, columns: &[ColumnInfo], cells: &Cells, row: usize) -> Result<String, String> {
    let mut parts = Vec::new();
    for &k in &t.key {
        let v = cells.get(row, k).ok_or_else(|| format!("ligne {} : clé NULL", row + 1))?;
        if cells.is_cut(row, k) {
            return Err(format!("ligne {} : valeur de clé tronquée", row + 1));
        }
        parts.push(format!("{} = {}", quote_ident(&columns[k].org_name), literal(&columns[k], Some(v))));
    }
    Ok(parts.join(" AND "))
}

/// The statements, in order: UPDATEs, INSERTs, then DELETEs; each UPDATE and DELETE on one row
/// (WHERE on the key, LIMIT 1).
pub fn statements(t: &Target, columns: &[ColumnInfo], cells: &Cells, edits: &Edits) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let table = t.qualified();
    let mut by_row: BTreeMap<usize, Vec<(usize, &Option<String>)>> = BTreeMap::new();
    for ((r, c), v) in &edits.changes {
        by_row.entry(*r).or_default().push((*c, v));
    }
    for (&r, sets) in &by_row {
        if edits.is_new(r) || edits.deleted.contains(&r) {
            continue;
        }
        let mut assign = Vec::new();
        for (c, v) in sets {
            if !t.editable.get(*c).copied().unwrap_or(false) {
                return Err(format!("colonne {} en lecture seule", columns[*c].name));
            }
            assign.push(format!("{} = {}", quote_ident(&columns[*c].org_name), literal(&columns[*c], v.as_deref())));
        }
        out.push(format!("UPDATE {table} SET {} WHERE {} LIMIT 1;", assign.join(", "), where_key(t, columns, cells, r)?));
    }
    for r in edits.base_rows..cells.rows() {
        if edits.deleted.contains(&r) {
            continue;
        }
        let set: Vec<(usize, &Option<String>)> = by_row.get(&r).cloned().unwrap_or_default();
        if set.is_empty() {
            out.push(format!("INSERT INTO {table} () VALUES ();"));
        } else {
            let names: Vec<String> = set.iter().map(|(c, _)| quote_ident(&columns[*c].org_name)).collect();
            let values: Vec<String> = set.iter().map(|(c, v)| literal(&columns[*c], v.as_deref())).collect();
            out.push(format!("INSERT INTO {table} ({}) VALUES ({});", names.join(", "), values.join(", ")));
        }
    }
    for &r in &edits.deleted {
        if !edits.is_new(r) {
            out.push(format!("DELETE FROM {table} WHERE {} LIMIT 1;", where_key(t, columns, cells, r)?));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols() -> Vec<ColumnInfo> {
        let c = |name: &str, org: &str, numeric: bool| ColumnInfo { name: name.into(), org_name: org.into(), table: "clients".into(), schema: "shop".into(), numeric, type_name: if numeric { "int" } else { "varchar" }, ..Default::default() };
        vec![c("id", "id", true), c("nom", "nom", false), c("chiffre", "ca", true), ColumnInfo { name: "n".into(), ..Default::default() }]
    }

    fn cells() -> Cells {
        let mut c = Cells::new(4);
        for (id, nom) in [("1", "O'Brien"), ("2", "Zoé")] {
            c.push_text(id);
            c.push_text(nom);
            c.push_text("10.50");
            c.push_text("x");
        }
        c
    }

    fn indexes() -> Vec<Index> {
        vec![("uniq_nom".into(), true, vec!["nom".into()], false), ("PRIMARY".into(), true, vec!["id".into()], true), ("idx_ca".into(), false, vec!["ca".into()], false)]
    }

    #[test]
    fn key_is_found() {
        let t = choose_key("shop", "clients", &cols(), &indexes()).unwrap();
        assert_eq!((t.key.clone(), t.key_name.as_str()), (vec![0], "PRIMARY"));
        assert_eq!(t.editable, [true, true, true, false]);
        // Without the id: the unique index on nom is nullable, so no key.
        let mut c = cols();
        c.remove(0);
        let e = choose_key("shop", "clients", &c, &indexes()).unwrap_err();
        assert!(e.contains("n'est pas dans le résultat"), "{e}");
        assert!(choose_key("shop", "clients", &cols(), &[]).unwrap_err().contains("ni clé primaire"));
        assert_eq!(single_table(&cols()).unwrap(), ("shop".into(), "clients".into()));
        let mut two = cols();
        two[1].table = "autre".into();
        assert!(single_table(&two).is_err());
    }

    #[test]
    fn sql_of_the_changes() {
        let t = choose_key("shop", "clients", &cols(), &indexes()).unwrap();
        let mut cells = cells();
        let mut e = Edits::new(cells.rows());
        e.set(&cells, 0, 1, Some("D'Arc".into()));
        e.set(&cells, 0, 2, None);
        e.set(&cells, 1, 1, Some("Zoé".into()));
        assert_eq!(e.changes.len(), 2, "a value set back to the original is no change");
        e.deleted.insert(1);
        for _ in 0..4 {
            cells.push_null();
        }
        e.set(&cells, 2, 1, Some("Nouveau".into()));
        e.set(&cells, 2, 2, Some("12.5".into()));
        for _ in 0..4 {
            cells.push_null();
        }
        assert_eq!(e.count(cells.rows()), 4);
        let sql = statements(&t, &cols(), &cells, &e).unwrap();
        assert_eq!(
            sql,
            [
                "UPDATE `shop`.`clients` SET `nom` = 'D\\'Arc', `ca` = NULL WHERE `id` = 1 LIMIT 1;",
                "INSERT INTO `shop`.`clients` (`nom`, `ca`) VALUES ('Nouveau', 12.5);",
                "INSERT INTO `shop`.`clients` () VALUES ();",
                "DELETE FROM `shop`.`clients` WHERE `id` = 2 LIMIT 1;",
            ]
        );
        // A changed key: found by its old value.
        let cells = self::cells();
        let mut e = Edits::new(2);
        e.set(&cells, 0, 0, Some("7".into()));
        assert_eq!(statements(&t, &cols(), &cells, &e).unwrap(), ["UPDATE `shop`.`clients` SET `id` = 7 WHERE `id` = 1 LIMIT 1;"]);
        // An expression column cannot be written.
        let mut e = Edits::new(2);
        e.set(&cells, 0, 3, Some("y".into()));
        assert!(statements(&t, &cols(), &cells, &e).is_err());
    }
}
