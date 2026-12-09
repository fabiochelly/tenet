//! The query history's file work, on a thread of its own and in order: appends as statements
//! finish, loads when a connection opens, removals. Nothing of it on the interface's thread.

use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};

use biodb_core::history::{Entry, History};

enum Op {
    Append(String, Entry),
    Load(String, Box<dyn FnOnce(Result<Vec<Entry>, String>) + Send>),
    Remove(String, Entry),
}

static WORKER: Mutex<Option<Sender<Op>>> = Mutex::new(None);

fn send(op: Op) {
    let Ok(mut slot) = WORKER.lock() else { return };
    if slot.is_none() {
        let (tx, rx) = channel::<Op>();
        let spawned = std::thread::Builder::new().name("biodb-history".into()).spawn(move || {
            let history = History::default();
            for op in rx {
                match op {
                    Op::Append(conn, entry) => {
                        let _ = history.append(&conn, &entry);
                    }
                    Op::Load(conn, reply) => reply(history.load(&conn)),
                    Op::Remove(conn, entry) => {
                        // Found again by content: the file may have grown since it was loaded.
                        if let Ok(all) = history.load(&conn)
                            && let Some(i) = all.iter().position(|e| e.started_at == entry.started_at && e.sql == biodb_core::history::sanitize(&entry).sql)
                        {
                            let _ = history.remove(&conn, &[i]);
                        }
                    }
                }
            }
        });
        if spawned.is_err() {
            return;
        }
        *slot = Some(tx);
    }
    if let Some(tx) = slot.as_ref() {
        let _ = tx.send(op);
    }
}

pub fn append(conn_id: &str, entry: Entry) {
    send(Op::Append(conn_id.to_string(), entry));
}

pub fn load(conn_id: &str, reply: impl FnOnce(Result<Vec<Entry>, String>) + Send + 'static) {
    send(Op::Load(conn_id.to_string(), Box::new(reply)));
}

pub fn remove(conn_id: &str, entry: Entry) {
    send(Op::Remove(conn_id.to_string(), entry));
}

/// "il y a 5 min", "hier 14:02", "12/11 09:30".
pub fn relative(started_ms: i64, now_ms: i64) -> String {
    let s = (now_ms - started_ms).max(0) / 1000;
    if s < 45 {
        return "à l'instant".into();
    }
    if s < 3600 {
        return format!("il y a {} min", (s + 30) / 60);
    }
    if s < 6 * 3600 {
        return format!("il y a {} h", s / 3600);
    }
    // Local time from the offset of `date +%z` is not at hand: the TZ offset of libc.
    let local = |ms: i64| -> (i64, i64, i64, i64, i64) {
        let off = local_offset_secs();
        let t = ms / 1000 + off;
        let days = t.div_euclid(86_400);
        let secs = t.rem_euclid(86_400);
        let z = days + 719_468;
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        (days, m, d, secs / 3600, secs % 3600 / 60)
    };
    let (day, m, d, h, min) = local(started_ms);
    let (today, ..) = local(now_ms);
    match today - day {
        0 => format!("aujourd'hui {h:02}:{min:02}"),
        1 => format!("hier {h:02}:{min:02}"),
        _ => format!("{d:02}/{m:02} {h:02}:{min:02}"),
    }
}

fn local_offset_secs() -> i64 {
    #[cfg(unix)]
    // SAFETY: localtime_r writes into the tm given; time_t from the current time.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if !libc::localtime_r(&now, &mut tm).is_null() {
            return tm.tm_gmtoff;
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_dates() {
        let now = 1_765_000_000_000;
        assert_eq!(relative(now - 10_000, now), "à l'instant");
        assert_eq!(relative(now - 5 * 60_000, now), "il y a 5 min");
        assert_eq!(relative(now - 2 * 3_600_000, now), "il y a 2 h");
        assert!(relative(now - 30 * 86_400_000, now).contains('/'));
    }
}
