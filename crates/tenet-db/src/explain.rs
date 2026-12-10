//! Execution plans made readable: `EXPLAIN FORMAT=JSON` (MySQL 8 and MariaDB), the tabular
//! EXPLAIN of older servers, and the tree of MySQL's `EXPLAIN ANALYZE`, as one list of nodes
//! (a tree flattened with depths) plus simple advice.

use serde_json::Value;

/// How a table is read, from worst to best.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// A full scan (ALL), a filesort, a temporary table.
    Bad,
    /// A full index scan, a range, ref_or_null…
    Warn,
    Good,
    Neutral,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub depth: usize,
    /// "clients", "Tri (ORDER BY)", "-> Table scan on clients"…
    pub label: String,
    /// A table read: its name.
    pub table: Option<String>,
    /// ALL, index, range, ref, eq_ref, const…
    pub access: Option<String>,
    pub key: Option<String>,
    pub possible_keys: Vec<String>,
    pub rows: Option<f64>,
    pub filtered: Option<f64>,
    pub cost: Option<f64>,
    /// EXPLAIN ANALYZE: rows really read, and time in ms.
    pub actual_rows: Option<f64>,
    pub actual_ms: Option<f64>,
    pub loops: Option<f64>,
    pub condition: Option<String>,
    /// "Using filesort", "Using temporary", "Using index"…
    pub flags: Vec<String>,
}

impl Node {
    pub fn severity(&self) -> Severity {
        match self.access.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("all") => Severity::Bad,
            Some("index") | Some("range") | Some("index_merge") | Some("ref_or_null") | Some("fulltext") => Severity::Warn,
            Some(_) => Severity::Good,
            None if self.label.contains("Table scan") => Severity::Bad,
            None if self.label.contains("Index scan") || self.label.contains("Index range scan") => Severity::Warn,
            None if self.label.contains("lookup") => Severity::Good,
            None => Severity::Neutral,
        }
    }

    /// The access type in words.
    pub fn access_text(&self) -> Option<String> {
        let a = self.access.as_deref()?;
        let words = match a.to_ascii_lowercase().as_str() {
            "all" => "parcours complet",
            "index" => "parcours de l'index entier",
            "range" => "plage d'index",
            "ref" => "recherche par index",
            "eq_ref" => "une ligne par clé (jointure)",
            "const" | "system" => "une seule ligne (constante)",
            "ref_or_null" => "index + NULL",
            "index_merge" => "fusion d'index",
            "fulltext" => "index FULLTEXT",
            "unique_subquery" | "index_subquery" => "sous-requête par index",
            _ => "",
        };
        Some(if words.is_empty() { a.to_string() } else { format!("{a} · {words}") })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub nodes: Vec<Node>,
    /// The whole query's estimated cost.
    pub cost: Option<f64>,
    pub advice: Vec<(Severity, String)>,
    /// The tree text of EXPLAIN ANALYZE, as the server gave it.
    pub raw: String,
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The label of an operation key of the JSON plan.
fn op_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "ordering_operation" => "Tri (ORDER BY)",
        "grouping_operation" => "Regroupement (GROUP BY)",
        "duplicates_removal" => "Dédoublonnage (DISTINCT)",
        "nested_loop" => "Jointure (boucles imbriquées)",
        "union_result" => "UNION",
        "windowing" => "Fonctions de fenêtrage",
        "materialized_from_subquery" => "Sous-requête matérialisée",
        "attached_subqueries" | "subqueries" => "Sous-requêtes",
        "optimized_away_subqueries" => "Sous-requêtes éliminées",
        "filesort" => "Tri (filesort)",
        "temporary_table" => "Table temporaire",
        "read_sorted_file" => "Lecture du tri",
        "block-nl-join" => "Jointure par blocs",
        _ => return None,
    })
}

/// Parses `EXPLAIN FORMAT=JSON` (or MariaDB's `ANALYZE FORMAT=JSON`).
pub fn parse_json(json: &str) -> Result<Plan, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("plan JSON illisible : {e}"))?;
    let mut plan = Plan::default();
    if let Some(qb) = v.get("query_block") {
        plan.cost = qb.get("cost_info").and_then(|c| c.get("query_cost")).and_then(num).or_else(|| qb.get("cost").and_then(num));
    }
    walk(&v, 0, &mut plan.nodes);
    advise(&mut plan);
    Ok(plan)
}

fn walk(v: &Value, depth: usize, out: &mut Vec<Node>) {
    match v {
        Value::Array(items) => {
            for i in items {
                walk(i, depth, out);
            }
        }
        Value::Object(map) => {
            if let Some(name) = map.get("table_name").and_then(text) {
                let mut n = Node { depth, label: name.clone(), table: Some(name), ..Default::default() };
                n.access = map.get("access_type").and_then(text);
                n.key = map.get("key").and_then(text);
                n.possible_keys = map.get("possible_keys").and_then(|p| p.as_array()).map(|a| a.iter().filter_map(text).collect()).unwrap_or_default();
                n.rows = map.get("rows_examined_per_scan").or_else(|| map.get("rows")).and_then(num);
                n.filtered = map.get("filtered").and_then(num);
                n.cost = map.get("cost_info").and_then(|c| c.get("prefix_cost").or_else(|| c.get("read_cost"))).and_then(num);
                n.actual_rows = map.get("r_rows").and_then(num);
                n.actual_ms = map.get("r_total_time_ms").and_then(num);
                n.loops = map.get("r_loops").and_then(num);
                n.condition = map.get("attached_condition").and_then(text);
                if map.get("using_index").and_then(Value::as_bool) == Some(true) {
                    n.flags.push("Using index".into());
                }
                if map.get("using_join_buffer").is_some() {
                    n.flags.push("Using join buffer".into());
                }
                out.push(n);
                for (k, child) in map {
                    if child.is_object() || child.is_array() {
                        walk_key(k, child, depth + 1, out);
                    }
                }
                return;
            }
            for (k, child) in map {
                walk_key(k, child, depth, out);
            }
        }
        _ => {}
    }
}

fn walk_key(key: &str, child: &Value, depth: usize, out: &mut Vec<Node>) {
    if !(child.is_object() || child.is_array()) {
        return;
    }
    if key == "query_block" || key == "query_specifications" || key == "query_plan" {
        let id = child.get("select_id").and_then(num);
        if key == "query_block" && depth > 0 {
            out.push(Node { depth, label: format!("SELECT #{}", id.map_or("?".into(), |i| i.to_string())), ..Default::default() });
            walk(child, depth + 1, out);
        } else {
            walk(child, depth, out);
        }
        return;
    }
    if let Some(label) = op_label(key) {
        let mut n = Node { depth, label: label.into(), ..Default::default() };
        if child.get("using_filesort").and_then(Value::as_bool) == Some(true) || key == "filesort" {
            n.flags.push("Using filesort".into());
        }
        if child.get("using_temporary_table").and_then(Value::as_bool) == Some(true) || key == "temporary_table" {
            n.flags.push("Using temporary".into());
        }
        // A nested loop or a list adds nothing by itself if it has one child.
        out.push(n);
        walk(child, depth + 1, out);
        return;
    }
    walk(child, depth, out);
}

/// The tabular EXPLAIN: one row per table, columns by name (id, select_type, table, type,
/// possible_keys, key, rows, filtered, Extra).
pub fn from_rows(header: &[String], rows: &[Vec<Option<String>>]) -> Plan {
    let col = |name: &str| header.iter().position(|h| h.eq_ignore_ascii_case(name));
    let get = |r: &Vec<Option<String>>, name: &str| col(name).and_then(|i| r.get(i).cloned().flatten());
    let mut plan = Plan::default();
    for r in rows {
        let table = get(r, "table").unwrap_or_default();
        let mut n = Node { depth: 0, label: table.clone(), table: Some(table), ..Default::default() };
        n.access = get(r, "type");
        n.key = get(r, "key");
        n.possible_keys = get(r, "possible_keys").map(|p| p.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
        n.rows = get(r, "rows").and_then(|s| s.parse().ok());
        n.filtered = get(r, "filtered").and_then(|s| s.parse().ok());
        n.actual_rows = get(r, "r_rows").and_then(|s| s.parse().ok());
        if let Some(extra) = get(r, "Extra") {
            for part in extra.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                if part.starts_with("Using where") {
                    continue;
                }
                n.flags.push(part.to_string());
            }
        }
        plan.nodes.push(n);
    }
    advise(&mut plan);
    plan
}

/// The tree of MySQL's EXPLAIN ANALYZE (`-> Table scan on t  (cost=… rows=…) (actual time=a..b rows=r loops=l)`).
pub fn parse_analyze_tree(tree: &str) -> Plan {
    let mut plan = Plan { raw: tree.to_string(), ..Default::default() };
    for line in tree.lines() {
        let Some(at) = line.find("->") else { continue };
        let depth = line[..at].chars().count() / 4;
        let body = line[at + 2..].trim();
        let label_end = body.find("  (").or_else(|| body.find(" (cost=")).or_else(|| body.find(" (actual")).unwrap_or(body.len());
        let label = body[..label_end].trim().to_string();
        let mut n = Node { depth, label: label.clone(), ..Default::default() };
        let field = |name: &str, part: &str| -> Option<f64> {
            let i = part.find(name)?;
            let rest = &part[i + name.len()..];
            let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == 'e' || c == '+' || c == '-')).unwrap_or(rest.len());
            rest[..end].parse().ok()
        };
        if let Some(i) = body.find("(cost=") {
            let part = &body[i..body[i..].find(')').map_or(body.len(), |k| i + k)];
            n.cost = field("cost=", part);
            n.rows = field("rows=", part);
        }
        if let Some(i) = body.find("(actual time=") {
            let part = &body[i..body[i..].find(')').map_or(body.len(), |k| i + k)];
            // time=first..last: the last row's time, per loop.
            if let Some(t) = part.find("..") {
                n.actual_ms = field("", &part[t + 2..]);
            }
            n.actual_rows = field("rows=", part);
            n.loops = field("loops=", part);
        }
        // The table of a scan or a lookup: "… on clients" (then "using idx").
        if let Some(i) = label.find(" on ") {
            let rest = &label[i + 4..];
            let name = rest.split_whitespace().next().unwrap_or("").trim_matches('`').to_string();
            if !name.is_empty() {
                n.table = Some(name);
            }
            if let Some(k) = rest.find(" using ") {
                n.key = rest[k + 7..].split_whitespace().next().map(|s| s.trim_end_matches(')').to_string());
            }
        }
        if label.starts_with("Sort") {
            n.flags.push("Using filesort".into());
        }
        if label.contains("Temporary table") || label.contains("temporary table") {
            n.flags.push("Using temporary".into());
        }
        if let Some(i) = label.find("Filter: ") {
            n.condition = Some(label[i + 8..].to_string());
        }
        plan.nodes.push(n);
    }
    // A filter's condition belongs to the scan below it.
    for k in 0..plan.nodes.len() {
        if plan.nodes[k].condition.is_some()
            && let Some(child) = plan.nodes.get(k + 1).filter(|c| c.depth == plan.nodes[k].depth + 1 && c.table.is_some()).map(|_| k + 1)
            && plan.nodes[child].condition.is_none()
        {
            plan.nodes[child].condition = plan.nodes[k].condition.clone();
        }
    }
    plan.cost = plan.nodes.first().and_then(|n| n.cost);
    advise(&mut plan);
    plan
}

/// Column names of `table` in a condition: `` `db`.`t`.`col` ``, `t`.`col` or t.col.
pub fn condition_columns(condition: &str, table: &str) -> Vec<String> {
    let b = condition.as_bytes();
    let mut i = 0;
    let mut out: Vec<String> = Vec::new();
    while i < b.len() {
        // A dotted name, parts quoted or not.
        let mut parts: Vec<String> = Vec::new();
        let mut j = i;
        loop {
            if j < b.len() && b[j] == b'`' {
                let end = condition[j + 1..].find('`').map_or(b.len(), |k| j + 1 + k);
                parts.push(condition[j + 1..end.min(b.len())].to_string());
                j = (end + 1).min(b.len());
            } else if j < b.len() && (b[j].is_ascii_alphabetic() || b[j] == b'_' || b[j] >= 0x80) && (j == 0 || !(b[j - 1].is_ascii_alphanumeric() || b[j - 1] == b'_')) {
                let start = j;
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] == b'$' || b[j] >= 0x80) {
                    j += 1;
                }
                parts.push(condition[start..j].to_string());
            } else {
                break;
            }
            if j < b.len() && b[j] == b'.' {
                j += 1;
            } else {
                break;
            }
        }
        if parts.len() >= 2 && parts[parts.len() - 2].eq_ignore_ascii_case(table) {
            let c = parts[parts.len() - 1].clone();
            if !out.contains(&c) {
                out.push(c);
            }
        }
        i = if j > i { j } else { i + 1 };
        // Skip string literals.
        if i < b.len() && (b[i] == b'\'' || b[i] == b'"') {
            let q = b[i];
            i += 1;
            while i < b.len() && b[i] != q {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i += 1;
        }
    }
    out
}

fn fmt_rows(n: f64) -> String {
    crate::sql::complete::group_digits(n.round().max(0.0) as u64)
}

fn advise(plan: &mut Plan) {
    let mut advice = Vec::new();
    for n in &plan.nodes {
        let Some(table) = &n.table else {
            if n.flags.iter().any(|f| f == "Using filesort") {
                advice.push((Severity::Warn, "Tri sans index (filesort) : un index sur les colonnes de l'ORDER BY, dans l'ordre, l'éviterait.".to_string()));
            }
            if n.flags.iter().any(|f| f == "Using temporary") {
                advice.push((Severity::Warn, "Table temporaire : GROUP BY ou DISTINCT sans index adapté.".to_string()));
            }
            continue;
        };
        let rows = n.rows.map(fmt_rows).map(|r| format!(" (~{r} lignes)")).unwrap_or_default();
        if n.severity() == Severity::Bad {
            let cols = n.condition.as_deref().map(|c| condition_columns(c, table)).unwrap_or_default();
            if !cols.is_empty() {
                let list = cols.iter().map(|c| format!("{table}.{c}")).collect::<Vec<_>>().join(", ");
                let or = n.condition.as_deref().is_some_and(|c| c.to_ascii_lowercase().contains(" or "));
                let kind = match (cols.len() > 1, or) {
                    (false, _) => "un index",
                    (true, false) => "un index composé",
                    (true, true) => "un index sur chacune (conditions en OR)",
                };
                advice.push((Severity::Bad, format!("Aucun index utilisé sur {list} : envisager {kind}{rows}.")));
            } else if !n.possible_keys.is_empty() {
                advice.push((Severity::Bad, format!("Parcours complet de {table}{rows} : index possibles ({}) non retenus, l'optimiseur les juge peu sélectifs.", n.possible_keys.join(", "))));
            } else {
                advice.push((Severity::Bad, format!("Parcours complet de {table}{rows} : normal sans WHERE ; sinon, un index sur les colonnes filtrées.")));
            }
        } else if n.severity() == Severity::Warn
            && (n.access.as_deref().is_some_and(|a| a.eq_ignore_ascii_case("index")) || n.label.starts_with("Index scan"))
            && let Some(cols) = n.condition.as_deref().map(|c| condition_columns(c, table)).filter(|c| !c.is_empty())
        {
            let list = cols.iter().map(|c| format!("{table}.{c}")).collect::<Vec<_>>().join(", ");
            advice.push((Severity::Warn, format!("{table} : l'index {} est lu en entier{rows} ; le filtre sur {list} n'a pas d'index.", n.key.as_deref().unwrap_or("?"))));
        } else if n.access.as_deref().is_some_and(|a| a.eq_ignore_ascii_case("index")) && !n.flags.iter().any(|f| f == "Using index") {
            advice.push((Severity::Warn, format!("{table} : l'index {} est lu en entier{rows}.", n.key.as_deref().unwrap_or("?"))));
        }
        if let (Some(f), Some(r)) = (n.filtered, n.rows)
            && f < 20.0
            && r >= 1000.0
        {
            advice.push((Severity::Warn, format!("{table} : seules ~{f:.0} % des lignes lues sont gardées ; un index sur le filtre réduirait la lecture.")));
        }
        for f in &n.flags {
            if f.starts_with("Using filesort") {
                advice.push((Severity::Warn, format!("{table} : tri sans index (filesort).")));
            } else if f.starts_with("Using temporary") {
                advice.push((Severity::Warn, format!("{table} : table temporaire (GROUP BY / DISTINCT).")));
            }
        }
    }
    advice.dedup();
    if advice.is_empty() && !plan.nodes.is_empty() {
        advice.push((Severity::Good, "Rien d'alarmant : chaque table est lue par un index.".into()));
    }
    plan.advice = advice;
}

#[cfg(test)]
mod tests {
    use super::*;

    const MYSQL: &str = r#"{
      "query_block": {
        "select_id": 1,
        "cost_info": { "query_cost": "1012.25" },
        "ordering_operation": {
          "using_filesort": true,
          "nested_loop": [
            { "table": { "table_name": "clients", "access_type": "ALL", "rows_examined_per_scan": 10000, "rows_produced_per_join": 1000, "filtered": "10.00",
                         "cost_info": { "read_cost": "900.00", "eval_cost": "100.00", "prefix_cost": "1000.00" },
                         "attached_condition": "(`shop`.`clients`.`email` = 'a@b.c')" } },
            { "table": { "table_name": "commandes", "access_type": "ref", "possible_keys": ["client_id"], "key": "client_id",
                         "rows_examined_per_scan": 3, "filtered": "100.00", "cost_info": { "prefix_cost": "1012.25" } } }
          ]
        }
      }
    }"#;

    #[test]
    fn mysql_json_plan() {
        let p = parse_json(MYSQL).unwrap();
        assert_eq!(p.cost, Some(1012.25));
        let labels: Vec<&str> = p.nodes.iter().map(|n| n.label.as_str()).collect();
        assert_eq!(labels, ["Tri (ORDER BY)", "Jointure (boucles imbriquées)", "clients", "commandes"]);
        assert_eq!(p.nodes[0].flags, ["Using filesort"]);
        let c = &p.nodes[2];
        assert_eq!((c.depth, c.access.as_deref(), c.rows, c.filtered), (2, Some("ALL"), Some(10000.0), Some(10.0)));
        assert_eq!(c.severity(), Severity::Bad);
        assert_eq!(p.nodes[3].key.as_deref(), Some("client_id"));
        assert_eq!(p.nodes[3].severity(), Severity::Good);
        assert!(p.advice.iter().any(|(s, a)| *s == Severity::Bad && a.contains("clients.email") && a.contains("envisager un index")), "{:?}", p.advice);
        assert!(p.advice.iter().any(|(_, a)| a.contains("filesort")));
    }

    #[test]
    fn mariadb_json_plan() {
        let j = r#"{"query_block":{"select_id":1,"r_loops":1,"r_total_time_ms":0.05,
          "filesort":{"sort_key":"t.nom","temporary_table":{"table":{"table_name":"t","access_type":"ALL","r_loops":1,"rows":5,"r_rows":5,"r_total_time_ms":0.01,"filtered":100,"r_filtered":40,"attached_condition":"t.ca > 10"}}}}}"#;
        let p = parse_json(j).unwrap();
        let t = p.nodes.iter().find(|n| n.table.is_some()).unwrap();
        assert_eq!((t.rows, t.actual_rows, t.actual_ms), (Some(5.0), Some(5.0), Some(0.01)));
        assert!(p.nodes.iter().any(|n| n.flags.contains(&"Using filesort".to_string())));
        assert!(p.advice.iter().any(|(_, a)| a.contains("t.ca")));
    }

    #[test]
    fn tabular_plan() {
        let header: Vec<String> = ["id", "select_type", "table", "type", "possible_keys", "key", "key_len", "ref", "rows", "Extra"].iter().map(|s| s.to_string()).collect();
        let rows = vec![vec![Some("1".into()), Some("SIMPLE".into()), Some("t".into()), Some("index".into()), None, Some("PRIMARY".into()), Some("4".into()), None, Some("50".into()), Some("Using where; Using temporary; Using filesort".into())]];
        let p = from_rows(&header, &rows);
        assert_eq!(p.nodes[0].flags, ["Using temporary", "Using filesort"]);
        assert_eq!(p.nodes[0].severity(), Severity::Warn);
        assert!(p.advice.iter().any(|(_, a)| a.contains("filesort")));
    }

    #[test]
    fn analyze_tree() {
        let tree = "-> Sort: clients.nom  (cost=1.25 rows=10) (actual time=0.10..0.11 rows=4 loops=1)\n    -> Filter: (clients.email = 'x')  (cost=1.25 rows=10) (actual time=0.05..0.08 rows=4 loops=1)\n        -> Table scan on clients  (cost=1.25 rows=10) (actual time=0.04..0.07 rows=10 loops=1)\n";
        let p = parse_analyze_tree(tree);
        assert_eq!(p.nodes.len(), 3);
        assert_eq!(p.nodes[2].depth, 2);
        assert_eq!(p.nodes[2].table.as_deref(), Some("clients"));
        assert_eq!(p.nodes[2].actual_rows, Some(10.0));
        assert_eq!(p.nodes[2].actual_ms, Some(0.07));
        assert_eq!(p.nodes[2].severity(), Severity::Bad);
        assert!(p.nodes[0].flags.contains(&"Using filesort".to_string()));
        assert!(p.advice.iter().any(|(_, a)| a.contains("clients.email")), "{:?}", p.advice);
    }

    #[test]
    fn columns_of_a_condition() {
        assert_eq!(condition_columns("((`db`.`c`.`email` = 'x.y') and (`db`.`c`.`age` > 3) and (`db`.`o`.`id` = 1))", "c"), ["email", "age"]);
        assert_eq!(condition_columns("c.nom like 'a.b%' or c.ville = o.ville", "c"), ["nom", "ville"]);
    }
}
