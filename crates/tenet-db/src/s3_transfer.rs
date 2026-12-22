//! The long S3 jobs: downloads, uploads, deletions, visibility and sizes, whole branches
//! included. Files go in parallel, big ones in parts that go in parallel too, while the listing
//! is still running. As rsync does, what is already the same on the other side is not sent again.

use std::collections::HashMap;
use std::fs::File;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use md5::{Digest, Md5};
use reqwest::{Method, StatusCode};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

use crate::s3::{Cancel, Client, Error, Object, Request, Res, TRIES, network, pause, runtime};

const MIB: u64 = 1 << 20;
/// Files in hand, and requests carrying data, at the same time.
const FILES: usize = 48;
const REQUESTS: usize = 32;
/// What the parts being sent may hold in memory, in KiB.
const MEMORY: usize = 192 * 1024;
/// A file is downloaded in parts of this size, in parallel; a smaller one in one piece.
const GET_PART: u64 = 16 * MIB;
/// Up to this size a file is sent in one request.
const PUT_WHOLE: u64 = 16 * MIB;
const DELETE_PARALLEL: usize = 12;
/// Errors kept to be shown; the others are only counted.
const ERRORS_KEPT: usize = 200;

#[derive(Default)]
pub struct Progress {
    /// The listing still runs: the totals still grow.
    pub listing: AtomicBool,
    pub files: AtomicU64,
    pub files_total: AtomicU64,
    pub bytes: AtomicU64,
    pub bytes_total: AtomicU64,
    /// Already the same on the other side.
    pub skipped: AtomicU64,
    pub failed: AtomicU64,
    pub errors: Mutex<Vec<String>>,
}

impl Progress {
    fn fail(&self, what: &str, why: impl std::fmt::Display) {
        self.failed.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut e) = self.errors.lock()
            && e.len() < ERRORS_KEPT
        {
            e.push(format!("{what} : {why}"));
        }
    }
    fn found(&self, bytes: u64) {
        self.files_total.fetch_add(1, Ordering::Relaxed);
        self.bytes_total.fetch_add(bytes, Ordering::Relaxed);
    }
    fn end(&self, what: &str, r: Result<Done, String>, size: u64) {
        match r {
            Ok(Done::Sent) => {
                self.files.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Done::Same) => {
                self.skipped.fetch_add(1, Ordering::Relaxed);
                self.bytes_total.fetch_sub(size, Ordering::Relaxed);
            }
            Err(e) => self.fail(what, e),
        }
    }
}

enum Done {
    Sent,
    Same,
}

/// Number of objects and bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub objects: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub enum Task {
    /// Objects and branches of `base` into the folder `dest`.
    Download { items: Vec<Object>, base: String, dest: PathBuf },
    /// One object under a name of its own.
    DownloadAs { item: Object, path: PathBuf },
    /// Files and folders under `prefix`.
    Upload { paths: Vec<PathBuf>, prefix: String, public: bool },
    Delete { items: Vec<Object> },
    Visibility { items: Vec<Object>, public: bool },
}

/// Runs a task to its end, or to the cancellation. The failures of single files are in
/// `progress`; an error here stopped the whole.
pub async fn run(client: Client, bucket: String, task: Task, progress: Arc<Progress>, cancel: Arc<Cancel>) -> Result<(), String> {
    let job = Job { client, bucket: bucket.into(), progress, files: Arc::new(Semaphore::new(FILES)), requests: Arc::new(Semaphore::new(REQUESTS)), memory: Arc::new(Semaphore::new(MEMORY)), hashes: Arc::new(Semaphore::new(4)) };
    let work = async {
        match task {
            Task::Download { items, base, dest } => job.download(items, base, dest).await,
            Task::DownloadAs { item, path } => {
                job.progress.found(item.size);
                let r = job.get_file(&item, &path, true).await;
                job.progress.end(&item.key, r.map_err(String::from), item.size);
                Ok(())
            }
            Task::Upload { paths, prefix, public } => job.upload(paths, prefix, public).await,
            Task::Delete { items } => job.delete(items).await,
            Task::Visibility { items, public } => job.visibility(items, public).await,
        }
    };
    // Dropped where it stands: the requests stop, the half-written files go away.
    tokio::select! {
        r = work => r.map_err(String::from),
        _ = cancel.wait() => Err("arrêté".into()),
    }
}

/// The size of a branch, and of each of its folders of the first level.
pub async fn measure(client: Client, bucket: String, prefix: String, seen: Arc<Progress>, cancel: Arc<Cancel>) -> Result<(Size, HashMap<String, Size>), String> {
    let work = async {
        let (tx, mut rx) = mpsc::channel(64);
        let walk = client.walk(&bucket, &prefix, false, tx);
        let sum = async {
            let mut total = Size::default();
            let mut children: HashMap<String, Size> = HashMap::new();
            while let Some(page) = rx.recv().await {
                for o in &page {
                    total.objects += 1;
                    total.bytes += o.size;
                    if let Some(i) = o.key.get(prefix.len()..).and_then(|r| r.find('/')) {
                        let child = &o.key[..prefix.len() + i + 1];
                        // The name is only allocated the first time.
                        let s = match children.get_mut(child) {
                            Some(s) => s,
                            None => children.entry(child.to_string()).or_default(),
                        };
                        s.objects += 1;
                        s.bytes += o.size;
                    }
                }
                seen.files.store(total.objects, Ordering::Relaxed);
                seen.bytes.store(total.bytes, Ordering::Relaxed);
            }
            (total, children)
        };
        let (walked, sums) = tokio::join!(walk, sum);
        walked.map(|()| sums).map_err(String::from)
    };
    tokio::select! {
        r = work => r,
        _ = cancel.wait() => Err("arrêté".into()),
    }
}

/// The visibility of each object, told as it comes: a request each, in parallel. A storage that
/// refuses them all is not asked to the end.
pub async fn visibilities(client: Client, bucket: String, keys: Vec<String>, cancel: Arc<Cancel>, told: impl Fn(String, Result<bool, String>)) -> Result<(), String> {
    let work = async {
        let bucket: Arc<str> = bucket.into();
        let mut set = JoinSet::new();
        let mut keys = keys.into_iter();
        let (mut good, mut bad) = (0u64, 0u64);
        loop {
            while set.len() < FILES
                && let Some(k) = keys.next()
            {
                let (client, bucket) = (client.clone(), bucket.clone());
                set.spawn(async move {
                    let r = client.is_public(&bucket, &k).await.map_err(String::from);
                    (k, r)
                });
            }
            let Some(done) = set.join_next().await else { return Ok(()) };
            let (k, r) = done.map_err(|e| e.to_string())?;
            match &r {
                Ok(_) => good += 1,
                Err(e) => {
                    bad += 1;
                    if good == 0 && bad >= 20 {
                        return Err(e.clone());
                    }
                }
            }
            told(k, r);
        }
    };
    tokio::select! {
        r = work => r,
        _ = cancel.wait() => Err("arrêté".into()),
    }
}

/// Where an object goes under `dest`: never above it, whatever its key says.
fn local_path(dest: &Path, rel: &str) -> Option<PathBuf> {
    let mut out = dest.to_path_buf();
    for part in rel.split('/') {
        if part.is_empty() || part.contains('\0') || cfg!(windows) && (part.contains(['\\', ':', '*', '?', '"', '<', '>', '|']) || part.ends_with(['.', ' '])) {
            return None;
        }
        let mut c = Path::new(part).components();
        if !matches!((c.next(), c.next()), (Some(Component::Normal(_)), None)) {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

fn seconds(t: std::io::Result<SystemTime>) -> i64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

/// The size of the parts of an upload: S3 takes ten thousand at most.
fn put_part(len: u64) -> u64 {
    (8 * MIB).max(len.div_ceil(10_000).div_ceil(MIB) * MIB)
}

fn write_at(f: &File, buf: &[u8], at: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::FileExt::write_all_at(f, buf, at);
    #[cfg(windows)]
    {
        let (mut buf, mut at) = (buf, at);
        while !buf.is_empty() {
            let n = std::os::windows::fs::FileExt::seek_write(f, buf, at)?;
            buf = &buf[n..];
            at += n as u64;
        }
        Ok(())
    }
}

fn read_at(path: &Path, at: u64, len: usize) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(at))?;
    let mut buf = vec![0; len];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> Res<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| Error::local(e.to_string()))?.map_err(|e| Error::local(e.to_string()))
}

/// Whether a local file is what the object holds: its MD5 when the tag is one (or is made of
/// those of our parts), else its dates, as `aws s3 sync` does.
fn same_content(path: &Path, len: u64, modified: i64, o: &Object) -> std::io::Result<bool> {
    use std::io::Read;
    if len != o.size {
        return Ok(false);
    }
    let (tag, parts) = match o.etag.split_once('-') {
        Some((t, n)) => (t, n.parse::<u64>().ok()),
        None => (o.etag.as_str(), Some(0)),
    };
    let part = put_part(len);
    let readable = tag.len() == 32 && tag.bytes().all(|b| b.is_ascii_hexdigit());
    if !readable || !(parts == Some(0) || parts == Some(len.div_ceil(part))) {
        return Ok(o.modified > 0 && o.modified >= modified);
    }
    let whole = parts == Some(0);
    let mut f = File::open(path)?;
    let mut buf = vec![0; 256 << 10];
    let (mut all, mut one, mut in_part) = (Md5::new(), Md5::new(), 0u64);
    loop {
        let want = if whole { buf.len() } else { buf.len().min((part - in_part) as usize) };
        let n = f.read(&mut buf[..want])?;
        if n > 0 {
            one.update(&buf[..n]);
            in_part += n as u64;
        }
        if !whole && (in_part == part || n == 0 && in_part > 0) {
            all.update(one.finalize_reset());
            in_part = 0;
        }
        if n == 0 {
            break;
        }
    }
    let sum = if whole { one.finalize() } else { all.finalize() };
    let hex: String = sum.iter().map(|b| format!("{b:02x}")).collect();
    Ok(hex.eq_ignore_ascii_case(tag))
}

/// What a browser is told of a file: a public link then shows it instead of saving it.
fn content_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase());
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "xml" => "application/xml",
        "txt" | "log" | "md" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "wasm" => "application/wasm",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        _ => "application/octet-stream",
    }
}

/// A file being written beside its final name; gone if it never gets it.
struct Partial(PathBuf);

impl Drop for Partial {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Multipart uploads left unfinished are kept, and billed, by the storage: told to forget them.
struct Multipart {
    client: Client,
    bucket: Arc<str>,
    key: String,
    id: String,
    done: bool,
}

static ABORTING: AtomicUsize = AtomicUsize::new(0);

impl Drop for Multipart {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        ABORTING.fetch_add(1, Ordering::SeqCst);
        let (client, bucket, key, id) = (self.client.clone(), self.bucket.clone(), std::mem::take(&mut self.key), std::mem::take(&mut self.id));
        runtime().spawn(async move {
            let _ = client.multipart_abort(&bucket, &key, &id).await;
            ABORTING.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// Before leaving: the time for the cancelled uploads to be forgotten by the storage, `most` at
/// the longest.
pub fn settle(most: Duration) {
    let started = std::time::Instant::now();
    // The cancelled tasks first have to be dropped.
    std::thread::sleep(Duration::from_millis(50));
    while ABORTING.load(Ordering::SeqCst) > 0 && started.elapsed() < most {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A local file to send.
struct Local {
    path: PathBuf,
    key: String,
    len: u64,
    modified: i64,
    /// Chosen itself, not found in a folder whose branch was listed: the storage has to be asked
    /// whether it is already there.
    alone: bool,
}

#[derive(Clone)]
struct Job {
    client: Client,
    bucket: Arc<str>,
    progress: Arc<Progress>,
    files: Arc<Semaphore>,
    requests: Arc<Semaphore>,
    memory: Arc<Semaphore>,
    hashes: Arc<Semaphore>,
}

impl Job {
    /// The objects themselves, and all those of the branches, as the listing finds them.
    fn expand(&self, items: Vec<Object>) -> (mpsc::Receiver<Vec<Object>>, JoinSet<Res<()>>) {
        let (tx, rx) = mpsc::channel(32);
        let mut set = JoinSet::new();
        let (client, bucket, progress) = (self.client.clone(), self.bucket.clone(), self.progress.clone());
        progress.listing.store(true, Ordering::Relaxed);
        set.spawn(async move {
            let (branches, objects): (Vec<_>, Vec<_>) = items.into_iter().partition(|o| o.prefix);
            if !objects.is_empty() {
                let _ = tx.send(objects).await;
            }
            for b in branches {
                client.walk(&bucket, &b.key, false, tx.clone()).await?;
            }
            Ok(())
        });
        (rx, set)
    }

    async fn listed(&self, mut set: JoinSet<Res<()>>) -> Res<()> {
        while let Some(r) = set.join_next().await {
            r.map_err(|e| Error::local(e.to_string()))??;
        }
        self.progress.listing.store(false, Ordering::Relaxed);
        Ok(())
    }

    /// Starts `f` once a place is free among the files in hand.
    async fn spawn<F: Future<Output = ()> + Send + 'static>(&self, set: &mut JoinSet<()>, f: F) {
        let place = self.files.clone().acquire_owned().await.expect("never closed");
        while set.try_join_next().is_some() {}
        set.spawn(async move {
            f.await;
            drop(place);
        });
    }

    async fn download(&self, items: Vec<Object>, base: String, dest: PathBuf) -> Res<()> {
        let (mut rx, listing) = self.expand(items);
        let mut set = JoinSet::new();
        while let Some(page) = rx.recv().await {
            let page: Vec<Object> = page.into_iter().filter(|o| !(o.key.ends_with('/') && o.size == 0)).collect();
            page.iter().for_each(|o| self.progress.found(o.size));
            for o in page {
                // `/var/x` goes to `var/x` in the folder chosen.
                let rel = o.key.strip_prefix(&base).unwrap_or(&o.key).trim_start_matches('/');
                let Some(path) = local_path(&dest, rel) else {
                    self.progress.fail(&o.key, "ce nom ne peut pas être celui d'un fichier ici");
                    continue;
                };
                let me = self.clone();
                self.spawn(&mut set, async move {
                    let r = me.get_file(&o, &path, false).await;
                    me.progress.end(&o.key, r.map_err(String::from), o.size);
                })
                .await;
            }
        }
        let listed = self.listed(listing).await;
        // What was found before a failure of the listing still gets here.
        while set.join_next().await.is_some() {}
        listed
    }

    async fn get_file(&self, o: &Object, path: &Path, again: bool) -> Res<Done> {
        if !again && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == o.size && o.modified > 0 && seconds(m.modified()) == o.modified) {
            return Ok(Done::Same);
        }
        let io = |e: std::io::Error| Error::local(e.to_string());
        let dir = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(io)?;
        let part = Partial(dir.join(format!(".tenet-{}.part", crate::config::new_id())));
        let file = Arc::new(File::options().write(true).create_new(true).open(&part.0).map_err(io)?);
        if o.size <= GET_PART {
            self.get_range(o, &file, 0, o.size).await?;
        } else {
            file.set_len(o.size).map_err(io)?;
            let mut set = JoinSet::new();
            let mut at = 0;
            while at < o.size {
                let end = (at + GET_PART).min(o.size);
                let (me, o, file) = (self.clone(), o.clone(), file.clone());
                set.spawn(async move { me.get_range(&o, &file, at, end).await });
                at = end;
            }
            while let Some(r) = set.join_next().await {
                r.map_err(|e| Error::local(e.to_string()))??;
            }
        }
        if o.modified > 0 {
            // The date of the object: what tells, next time, that it has not changed.
            let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(o.modified as u64));
        }
        drop(file);
        std::fs::rename(&part.0, path).map_err(io)?;
        Ok(Done::Sent)
    }

    /// Bytes `start..end` into the file, taken up where they stopped after a cut.
    async fn get_range(&self, o: &Object, file: &File, start: u64, end: u64) -> Res<()> {
        let _place = self.requests.acquire().await.expect("never closed");
        let mut at = start;
        let mut tries = 0;
        loop {
            let ranged = at > 0 || end < o.size;
            let mut r = Request::new(Method::GET, &self.bucket, &o.key);
            if ranged {
                r = r.header("range", format!("bytes={at}-{}", end - 1));
                if !o.etag.is_empty() {
                    r = r.header("if-match", format!("\"{}\"", o.etag));
                }
            }
            let mut resp = self.client.send(r).await?;
            if ranged && resp.status() != StatusCode::PARTIAL_CONTENT {
                return Err(Error::local("ce serveur ne sait pas envoyer un morceau de fichier"));
            }
            let failure = loop {
                match resp.chunk().await {
                    Ok(Some(c)) => {
                        if at + c.len() as u64 > end {
                            return Err(Error::local("l'objet a changé pendant la lecture"));
                        }
                        write_at(file, &c, at).map_err(|e| Error::local(e.to_string()))?;
                        at += c.len() as u64;
                        self.progress.bytes.fetch_add(c.len() as u64, Ordering::Relaxed);
                        tries = 0;
                    }
                    Ok(None) if at == end => return Ok(()),
                    Ok(None) => break Error::local("l'objet est plus court qu'annoncé"),
                    Err(e) => break network(e),
                }
            };
            if at == end {
                return Ok(());
            }
            tries += 1;
            if tries >= TRIES {
                return Err(failure);
            }
            pause(tries).await;
        }
    }

    async fn upload(&self, paths: Vec<PathBuf>, prefix: String, public: bool) -> Res<()> {
        self.progress.listing.store(true, Ordering::Relaxed);
        // What is already there under the folders sent.
        let mut there: HashMap<String, Object> = HashMap::new();
        for p in paths.iter().filter(|p| p.is_dir()) {
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else { continue };
            let (tx, mut rx) = mpsc::channel(64);
            let branch = format!("{prefix}{name}/");
            let walk = self.client.walk(&self.bucket, &branch, false, tx);
            let keep = async {
                while let Some(page) = rx.recv().await {
                    there.extend(page.into_iter().map(|o| (o.key.clone(), o)));
                }
            };
            tokio::join!(walk, keep).0?;
        }
        let (tx, mut rx) = mpsc::channel::<Local>(1024);
        let progress = self.progress.clone();
        let mut scan = JoinSet::new();
        scan.spawn_blocking(move || {
            for p in paths {
                match p.file_name().and_then(|n| n.to_str()) {
                    Some(name) => {
                        let key = format!("{prefix}{name}");
                        scan_local(&p, key, true, &tx, &progress);
                    }
                    None => progress.fail(&p.display().to_string(), "nom illisible (pas de l'UTF-8)"),
                }
            }
        });
        let mut set = JoinSet::new();
        while let Some(f) = rx.recv().await {
            let known = there.remove(&f.key);
            let me = self.clone();
            self.spawn(&mut set, async move {
                let r = me.put_file(&f, known, public).await;
                me.progress.end(&f.key, r.map_err(String::from), f.len);
            })
            .await;
        }
        self.progress.listing.store(false, Ordering::Relaxed);
        while set.join_next().await.is_some() {}
        Ok(())
    }

    async fn put_file(&self, f: &Local, known: Option<Object>, public: bool) -> Res<Done> {
        let known = match known {
            Some(o) => Some(o),
            None if f.alone => self.client.head(&self.bucket, &f.key).await.ok().flatten().map(|(size, etag)| Object { key: f.key.clone(), size, modified: 0, etag, prefix: false }),
            None => None,
        };
        let mut public = public;
        if let Some(o) = known {
            let (path, len, modified) = (f.path.clone(), f.len, f.modified);
            let same = {
                let _place = self.hashes.acquire().await.expect("never closed");
                blocking(move || same_content(&path, len, modified, &o)).await?
            };
            if same && !public {
                return Ok(Done::Same);
            }
            // Written again, an object becomes private: a public one stays so.
            let was_public = self.client.is_public(&self.bucket, &f.key).await.unwrap_or(false);
            if same && was_public {
                return Ok(Done::Same);
            }
            public |= was_public;
        }
        let mut headers = vec![("content-type", content_type(&f.key).to_string())];
        if public {
            headers.push(("x-amz-acl", "public-read".into()));
        }
        if f.len <= PUT_WHOLE {
            self.put_bytes(f, 0, f.len, |body| {
                let mut r = Request::new(Method::PUT, &self.bucket, &f.key).body(body);
                r.headers = headers.clone();
                r
            })
            .await?;
        } else {
            self.put_parts(f, &headers).await?;
        }
        let now = std::fs::metadata(&f.path).map_err(|e| Error::local(e.to_string()))?;
        if now.len() != f.len || seconds(now.modified()) != f.modified {
            return Err(Error::local("modifié pendant l'envoi : à renvoyer"));
        }
        Ok(Done::Sent)
    }

    /// Reads a piece of a file and sends it; the tag the storage gave it.
    async fn put_bytes<'a>(&self, f: &Local, at: u64, len: u64, request: impl FnOnce(Bytes) -> Request<'a>) -> Res<String> {
        let kib = (len.div_ceil(1024) as usize).clamp(1, MEMORY) as u32;
        let _memory = self.memory.acquire_many(kib).await.expect("never closed");
        let _place = self.requests.acquire().await.expect("never closed");
        let path = f.path.clone();
        let body = blocking(move || read_at(&path, at, len as usize)).await?;
        let resp = self.client.send(request(body.into())).await?;
        self.progress.bytes.fetch_add(len, Ordering::Relaxed);
        Ok(resp.headers().get("etag").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string())
    }

    async fn put_parts(&self, f: &Local, headers: &[(&'static str, String)]) -> Res<()> {
        let id = self.client.multipart_start(&self.bucket, &f.key, headers).await?;
        // Before the parts: dropped after them, the upload is forgotten once they have stopped.
        let mut upload = Multipart { client: self.client.clone(), bucket: self.bucket.clone(), key: f.key.clone(), id, done: false };
        let part = put_part(f.len);
        let count = f.len.div_ceil(part);
        let mut tags = vec![String::new(); count as usize];
        let mut set = JoinSet::new();
        for i in 0..count {
            let me = self.clone();
            let (id, at) = (upload.id.clone(), i * part);
            let len = part.min(f.len - at);
            let f = Local { path: f.path.clone(), key: f.key.clone(), len: f.len, modified: f.modified, alone: f.alone };
            set.spawn(async move {
                let tag = me.put_bytes(&f, at, len, |body| Request::new(Method::PUT, &me.bucket, &f.key).query("partNumber", (i + 1).to_string()).query("uploadId", id).body(body)).await?;
                Ok::<_, Error>((i as usize, tag))
            });
        }
        while let Some(r) = set.join_next().await {
            let (i, tag) = r.map_err(|e| Error::local(e.to_string()))??;
            tags[i] = tag;
        }
        self.client.multipart_end(&self.bucket, &f.key, &upload.id, &tags).await?;
        upload.done = true;
        Ok(())
    }

    async fn delete(&self, items: Vec<Object>) -> Res<()> {
        let (mut rx, listing) = self.expand(items);
        let mut set: JoinSet<(usize, Res<Vec<(String, String)>>)> = JoinSet::new();
        let mut wait: Vec<String> = Vec::with_capacity(1000);
        let mut open = true;
        let mut fatal = None;
        let done = |r: Result<(usize, Res<Vec<(String, String)>>), tokio::task::JoinError>| -> Res<()> {
            let (n, r) = r.map_err(|e| Error::local(e.to_string()))?;
            let refused = r?;
            self.progress.files.fetch_add((n - refused.len().min(n)) as u64, Ordering::Relaxed);
            refused.iter().for_each(|(k, why)| self.progress.fail(k, why));
            Ok(())
        };
        while open && fatal.is_none() {
            match rx.recv().await {
                Some(page) => {
                    for o in page {
                        self.progress.found(o.size);
                        wait.push(o.key);
                    }
                }
                None => open = false,
            }
            while wait.len() >= 1000 || !open && !wait.is_empty() {
                let keys: Vec<String> = wait.drain(..wait.len().min(1000)).collect();
                if set.len() >= DELETE_PARALLEL
                    && let Some(r) = set.join_next().await
                    && let Err(e) = done(r)
                {
                    fatal = Some(e);
                    break;
                }
                let me = self.clone();
                set.spawn(async move { (keys.len(), me.client.delete(&me.bucket, &keys).await) });
            }
        }
        while let Some(r) = set.join_next().await {
            if let Err(e) = done(r) {
                fatal.get_or_insert(e);
            }
        }
        match fatal {
            Some(e) => Err(e),
            None => self.listed(listing).await,
        }
    }

    async fn visibility(&self, items: Vec<Object>, public: bool) -> Res<()> {
        let (mut rx, listing) = self.expand(items);
        let mut set = JoinSet::new();
        while let Some(page) = rx.recv().await {
            page.iter().for_each(|_| self.progress.found(0));
            for o in page {
                let me = self.clone();
                self.spawn(&mut set, async move {
                    let r = me.client.set_public(&me.bucket, &o.key, public).await;
                    me.progress.end(&o.key, r.map(|()| Done::Sent).map_err(String::from), 0);
                })
                .await;
            }
        }
        let listed = self.listed(listing).await;
        while set.join_next().await.is_some() {}
        listed
    }
}

/// The files under `path`. Links to folders are not followed (they can go round in circles).
fn scan_local(path: &Path, key: String, top: bool, tx: &mpsc::Sender<Local>, progress: &Progress) {
    if tx.is_closed() {
        return;
    }
    let shown = || path.display().to_string();
    let link = !top && std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() && link => progress.fail(&shown(), "lien vers un dossier, non suivi"),
        Ok(m) if m.is_dir() => match std::fs::read_dir(path) {
            Ok(entries) => {
                for e in entries.flatten() {
                    match e.file_name().to_str() {
                        Some(n) => scan_local(&e.path(), format!("{key}/{n}"), false, tx, progress),
                        None => progress.fail(&e.path().display().to_string(), "nom illisible (pas de l'UTF-8)"),
                    }
                }
            }
            Err(e) => progress.fail(&shown(), e),
        },
        Ok(m) if m.is_file() => {
            progress.found(m.len());
            let _ = tx.blocking_send(Local { path: path.to_path_buf(), key, len: m.len(), modified: seconds(m.modified()), alone: top });
        }
        // Sockets, pipes…: nothing to send.
        Ok(_) => {}
        Err(e) => progress.fail(&shown(), e),
    }
}

#[cfg(test)]
#[path = "s3_tests.rs"]
mod tests;
