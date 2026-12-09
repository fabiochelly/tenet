//! The same statements on many databases at once: `workers` connections per server, each taking
//! the next database from a shared queue (USE, then the statements), so 50 schemas cost about
//! five rounds of 10 instead of 50 one after the other.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mysql_async::prelude::Queryable;
use mysql_async::{Row, Value};
use tokio::sync::Mutex;

use crate::db::{Cells, ColumnInfo, Server, column_info};
use crate::sql::complete::quote_ident;

/// What one statement gave on one database.
pub enum Outcome {
    Rows { columns: Vec<ColumnInfo>, cells: Cells, truncated: bool },
    Affected { affected: u64, info: String },
}

/// News of one database.
pub enum Update {
    Running,
    Done { result: Result<Vec<Outcome>, String>, elapsed: Duration },
    /// Stopped before its turn.
    Skipped,
}

/// Runs `statements` on each database, `limit` rows kept per result set. `on(index, update)`
/// is called from the workers, `index` being the database's place in `dbs`.
pub async fn run_many(server: Arc<Server>, dbs: Vec<(usize, String)>, statements: Arc<Vec<String>>, limit: usize, workers: usize, cancel: Arc<AtomicBool>, on: Arc<dyn Fn(usize, Update) + Send + Sync>) {
    let queue = Arc::new(Mutex::new(dbs.into_iter().collect::<VecDeque<_>>()));
    let n = workers.max(1).min(queue.lock().await.len().max(1));
    let mut handles = Vec::with_capacity(n);
    for _ in 0..n {
        let (server, queue, statements, cancel, on) = (server.clone(), queue.clone(), statements.clone(), cancel.clone(), on.clone());
        handles.push(tokio::spawn(async move {
            // Its own connection: real parallelism, whatever the pool's size.
            let mut conn = server.new_conn().await;
            loop {
                let Some((i, db)) = queue.lock().await.pop_front() else { break };
                if cancel.load(Ordering::Relaxed) {
                    on(i, Update::Skipped);
                    continue;
                }
                on(i, Update::Running);
                let started = Instant::now();
                let result = match &mut conn {
                    Ok(c) => on_database(c, &db, &statements, limit).await,
                    Err(e) => Err(format!("connexion : {e}")),
                };
                // A broken connection is replaced for the next database.
                if result.as_ref().is_err_and(|e| e.contains("connexion") || e.contains("Connection")) {
                    conn = server.new_conn().await;
                }
                on(i, Update::Done { result, elapsed: started.elapsed() });
            }
            if let Ok(c) = conn {
                let _ = c.disconnect().await;
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }
}

async fn on_database(conn: &mut mysql_async::Conn, db: &str, statements: &[String], limit: usize) -> Result<Vec<Outcome>, String> {
    conn.query_drop(format!("USE {}", quote_ident(db))).await.map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (k, sql) in statements.iter().enumerate() {
        let label = |e: mysql_async::Error| if statements.len() > 1 { format!("requête {} : {e}", k + 1) } else { e.to_string() };
        let mut result = conn.query_iter(sql.as_str()).await.map_err(label)?;
        while let Some(columns) = result.columns() {
            if columns.is_empty() {
                out.push(Outcome::Affected { affected: result.affected_rows(), info: result.info().into_owned() });
                result.next().await.map_err(label)?;
                continue;
            }
            let infos: Vec<ColumnInfo> = columns.iter().map(column_info).collect();
            let binary: Vec<bool> = infos.iter().map(|c| c.binary).collect();
            let mut cells = Cells::new(binary.len());
            let mut truncated = false;
            // At the end of a set, `next` also steps to the following one.
            while let Some(row) = result.next().await.map_err(label)? {
                let row: Row = row;
                if cells.rows() >= limit {
                    truncated = true;
                    continue;
                }
                for (i, b) in binary.iter().enumerate() {
                    cells.push_value(row.as_ref(i).unwrap_or(&Value::NULL), *b);
                }
            }
            out.push(Outcome::Rows { columns: infos, cells, truncated });
        }
    }
    Ok(out)
}
