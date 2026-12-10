//! Loading a SQL file through the SSH session with the server's own client: the file goes
//! compressed (zstd if the host has it, else gzip) through one channel into `zstd -dc | mariadb`
//! (or `mysql`) on the SSH host, which
//! reaches the database as the tunnel does. Only compressed bytes cross the network, and the
//! statements run next to the server, without a round trip each.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::GzEncoder;
use russh::ChannelMsg;
use tokio::io::AsyncWriteExt;

use crate::config::Connection;
use crate::load::{Format, Progress};
use crate::ssh::{self, SshSecrets};

/// `s` in single quotes for a POSIX shell.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The remote command: the password through the environment, never on the command line.
pub fn command(conn: &Connection, password: Option<&str>, database: &str, wire: Format) -> String {
    let mut c = String::new();
    if let Some(pw) = password {
        c.push_str(&format!("MYSQL_PWD={}; export MYSQL_PWD; ", sh_quote(pw)));
    }
    c.push_str("C=$(command -v mariadb || command -v mysql) || { echo 'ni mariadb ni mysql sur cet hôte' >&2; exit 127; }; ");
    c.push_str(&format!(
        "{} | \"$C\" --protocol=TCP -h {} -P {} -u {} --default-character-set=utf8mb4 {}",
        if wire == Format::Zstd { "zstd -dc" } else { "gzip -dc" },
        sh_quote(&conn.host),
        conn.port,
        sh_quote(&conn.user),
        sh_quote(database)
    ));
    c
}

/// Counts the file's bytes as they are read.
struct Counting<R> {
    inner: R,
    progress: Arc<Progress>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.progress.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

pub struct RemoteReport {
    pub elapsed: Duration,
    pub sent: u64,
    pub output: String,
}

pub async fn ssh_load(conn: &Connection, password: Option<String>, secrets: SshSecrets, database: &str, path: PathBuf, progress: Arc<Progress>, cancel: Arc<AtomicBool>) -> Result<RemoteReport, String> {
    let started = Instant::now();
    let ssh_conf = conn.ssh.as_ref().ok_or("cette connexion n'a pas de tunnel SSH")?;
    let session = ssh::connect(ssh_conf, &secrets).await?;
    // zstd on the host? Faster to compress and to decompress than gzip.
    let wire = {
        let mut probe = session.channel_open_session().await.map_err(|e| format!("SSH : {e}"))?;
        probe.exec(true, "command -v zstd >/dev/null 2>&1 && echo zstd").await.map_err(|e| format!("SSH : {e}"))?;
        let mut out = Vec::new();
        while let Some(msg) = probe.wait().await {
            if let ChannelMsg::Data { data } = msg {
                out.extend_from_slice(&data);
            }
        }
        if String::from_utf8_lossy(&out).contains("zstd") { Format::Zstd } else { Format::Gzip }
    };
    let channel = session.channel_open_session().await.map_err(|e| format!("SSH : {e}"))?;
    channel.exec(true, command(conn, password.as_deref(), database, wire)).await.map_err(|e| format!("SSH : {e}"))?;
    let (mut read_half, write_half) = channel.split();

    // File → gzip (unless it already is) → chunks, on a thread of its own.
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
    let p = progress.clone();
    let c = cancel.clone();
    let producer = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut file = std::fs::File::open(&path).map_err(|e| format!("{} : {e}", path.display()))?;
        p.file_bytes.store(file.metadata().map(|m| m.len()).unwrap_or(0), Ordering::Relaxed);
        let mut head = [0u8; 4];
        let n = file.read(&mut head).map_err(|e| e.to_string())?;
        let format = Format::sniff(&head[..n]);
        drop(file);
        let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
        let counted = Counting { inner: std::io::BufReader::with_capacity(1 << 20, file), progress: p.clone() };
        // Already in the wire's format: sent as is. Otherwise decoded, and encoded for the wire.
        let mut input: Box<dyn Read> = match format {
            f if f == wire => Box::new(counted),
            Format::Gzip => Box::new(flate2::read::MultiGzDecoder::new(counted)),
            Format::Zstd => Box::new(zstd::stream::read::Decoder::new(counted).map_err(|e| e.to_string())?),
            Format::Plain => Box::new(counted),
        };
        enum Enc {
            Raw,
            Gz(GzEncoder<Vec<u8>>),
            Zs(zstd::stream::write::Encoder<'static, Vec<u8>>),
        }
        let mut enc = if format == wire {
            Enc::Raw
        } else if wire == Format::Zstd {
            Enc::Zs(zstd::stream::write::Encoder::new(Vec::with_capacity(1 << 20), 1).map_err(|e| e.to_string())?)
        } else {
            Enc::Gz(GzEncoder::new(Vec::with_capacity(1 << 20), Compression::new(1)))
        };
        let mut buf = vec![0u8; 1 << 20];
        loop {
            if c.load(Ordering::Relaxed) {
                return Err("annulé".into());
            }
            let len = input.read(&mut buf).map_err(|e| e.to_string())?;
            if len == 0 {
                break;
            }
            let chunk = match &mut enc {
                Enc::Raw => buf[..len].to_vec(),
                Enc::Gz(e) => {
                    std::io::Write::write_all(e, &buf[..len]).map_err(|e| e.to_string())?;
                    std::mem::take(e.get_mut())
                }
                Enc::Zs(e) => {
                    std::io::Write::write_all(e, &buf[..len]).map_err(|e| e.to_string())?;
                    std::mem::take(e.get_mut())
                }
            };
            if !chunk.is_empty() && tx.blocking_send(chunk).is_err() {
                return Ok(());
            }
        }
        let rest = match enc {
            Enc::Raw => Vec::new(),
            Enc::Gz(e) => e.finish().map_err(|e| e.to_string())?,
            Enc::Zs(e) => e.finish().map_err(|e| e.to_string())?,
        };
        if !rest.is_empty() {
            let _ = tx.blocking_send(rest);
        }
        Ok(())
    });

    let sender = async {
        let mut writer = write_half.make_writer();
        let mut sent = 0u64;
        while let Some(chunk) = rx.recv().await {
            sent += chunk.len() as u64;
            writer.write_all(&chunk).await.map_err(|e| format!("SSH : {e}"))?;
        }
        writer.flush().await.map_err(|e| format!("SSH : {e}"))?;
        drop(writer);
        write_half.eof().await.map_err(|e| format!("SSH : {e}"))?;
        Ok::<u64, String>(sent)
    };
    let receiver = async {
        let mut output = Vec::new();
        let mut status = None;
        while let Some(msg) = read_half.wait().await {
            match msg {
                ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                    if output.len() < 64 * 1024 {
                        output.extend_from_slice(&data);
                    }
                }
                ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
                _ => {}
            }
        }
        (status, String::from_utf8_lossy(&output).trim().to_string())
    };
    let (sent, (status, output)) = tokio::join!(sender, receiver);
    let produced = producer.await.map_err(|e| e.to_string())?;
    let _ = session.disconnect(russh::Disconnect::ByApplication, "", "fr").await;
    produced?;
    let sent = sent?;
    match status {
        Some(0) => Ok(RemoteReport { elapsed: started.elapsed(), sent, output }),
        Some(code) => Err(if output.is_empty() { format!("le client distant a échoué (code {code})") } else { output }),
        None => Err(if output.is_empty() { "session SSH interrompue".into() } else { output }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("a'b"), r"'a'\''b'");
        let mut c = Connection::new("x");
        c.user = "u".into();
        let cmd = command(&c, Some("p'w"), "db", Format::Zstd);
        assert!(cmd.contains("zstd -dc |"));
        assert!(cmd.starts_with(r"MYSQL_PWD='p'\''w'; export MYSQL_PWD;"));
        assert!(cmd.ends_with("-u 'u' --default-character-set=utf8mb4 'db'"));
    }
}
