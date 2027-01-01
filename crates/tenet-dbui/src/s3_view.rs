//! An object storage (S3): its buckets, a branch at a time, and what is done to it — search,
//! downloads, uploads, visibility, links, sizes, deletions. The work is in `tenet_db::s3` and
//! `tenet_db::s3_transfer`; nothing here waits for the network.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Align, Align2, Color32, FontId, Frame, Key, Layout, Margin, Modifiers, Panel, RichText, Sense, Stroke, Ui, pos2, vec2};
use tenet_db::config::S3Account;
use tenet_db::s3::{self, Cancel, Client, Object};
use tenet_db::s3_transfer::{self, Progress, Size, Task};
use tenet_db::sql::complete::group_digits;
use tenet_db::vault::Vault;

use super::{App, Toast};
use crate::menu::{self, Tone};
use crate::icons::{self, Icon};
use crate::theme;
use crate::view::{contains_ci, natural};
use crate::widgets::{self, checkbox, dialog_frame, field_label, human_bytes, human_duration, icon_button, labeled_button, medium, plain_button, semibold};

/// Results a search stops at: beyond, the words have to be more precise.
const MAX_FOUND: usize = 50_000;
const ROW: f32 = 26.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    Name,
    Size,
    Access,
    Date,
}

/// The visibility of files being read, one request each; dropped, it stops.
struct Access {
    told: Arc<Mutex<Vec<(String, Result<bool, String>)>>>,
    seen: usize,
    total: usize,
    cancel: Arc<Cancel>,
    rx: Receiver<Result<(), String>>,
}

impl Drop for Access {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Default)]
struct Incoming {
    entries: Vec<Object>,
    seen: u64,
    /// More were found than are shown.
    full: bool,
    done: Option<Result<(), String>>,
}

/// A listing or a search on its way; dropped, it stops.
struct Listing {
    shared: Arc<Mutex<Incoming>>,
    cancel: Arc<Cancel>,
}

impl Drop for Listing {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

type Measured = Result<(Size, HashMap<String, Size>), String>;

/// The size of a branch being added up; dropped, it stops.
struct Measure {
    prefix: String,
    progress: Arc<Progress>,
    cancel: Arc<Cancel>,
    rx: Receiver<Measured>,
}

impl Drop for Measure {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct JobRow {
    title: String,
    /// Counts bytes, not only objects.
    data: bool,
    changes: bool,
    /// What it deletes, or makes public or private.
    touched: Option<(Vec<Object>, Option<bool>)>,
    bucket: String,
    progress: Arc<Progress>,
    cancel: Arc<Cancel>,
    rx: Receiver<Result<(), String>>,
    started: Instant,
    done: Option<(Result<(), String>, Instant)>,
}

impl Drop for JobRow {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct Confirm {
    title: String,
    text: String,
    button: &'static str,
    danger: bool,
    /// Objects already known, and branches being counted.
    known: Size,
    counting: Vec<Measure>,
    count_error: Option<String>,
    job: String,
    task: Task,
}

struct LinkDialog {
    objects: Vec<Object>,
    /// Seconds; None: for ever, the objects made public.
    life: Option<u64>,
    attachment: bool,
}

enum Picked {
    Upload(Vec<PathBuf>),
    Folder(Vec<Object>, PathBuf),
    File(Object, PathBuf),
}

pub(super) struct S3Session {
    pub account: S3Account,
    client: Result<Client, String>,
    ctx: egui::Context,
    pub buckets: Vec<String>,
    buckets_rx: Option<Receiver<Result<Vec<String>, String>>>,
    pub error: Option<String>,
    pub folded: bool,
    pub bucket: Option<String>,
    prefix: String,
    rows: Vec<Object>,
    /// The rows shown, in order.
    order: Vec<u32>,
    stale: bool,
    ordered: (Instant, Duration),
    sort: (Column, bool),
    selected: HashSet<u32>,
    anchor: Option<usize>,
    filter: String,
    /// The rows are what this search found under the branch.
    search: Option<String>,
    seen: u64,
    full: bool,
    listing: Option<Listing>,
    sizes: HashMap<String, Size>,
    measures: Vec<Measure>,
    access: Vec<Access>,
    /// The visibility of the objects looked at; None: being asked.
    public: HashMap<String, Option<Result<bool, String>>>,
    public_rx: Vec<Receiver<(String, String, Result<bool, String>)>>,
    jobs: Vec<JobRow>,
    confirm: Option<Confirm>,
    link: Option<LinkDialog>,
    new_folder: Option<String>,
    folder_rx: Option<Receiver<Result<(), String>>>,
    picking: Option<Receiver<Option<Picked>>>,
    notes: Vec<Toast>,
    offset: i64,
    /// Clicked last: the keys without a modifier are for this page, not for the terminal.
    focus: bool,
}

enum Act {
    Open(String),
    Download,
    Link,
    Public(bool),
    Measure,
    Delete,
    CopyKey,
}

fn name_of(key: &str) -> &str {
    // A key may start with `/`: its first folder has no name.
    key.trim_end_matches('/').rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("/")
}

fn parent_of(prefix: &str) -> &str {
    prefix.trim_end_matches('/').rfind('/').map_or("", |i| &prefix[..i + 1])
}

/// `*.pdf` on the whole name; anything else: a piece of the path, whatever the case.
fn matches(path: &str, words: &str) -> bool {
    if !words.contains(['*', '?']) {
        return contains_ci(path, &words.to_lowercase());
    }
    let text: Vec<char> = name_of(path).to_lowercase().chars().collect();
    let pat: Vec<char> = words.to_lowercase().chars().collect();
    let (mut t, mut p, mut back) = (0, 0, None);
    while t < text.len() {
        if p < pat.len() && pat[p] == '*' {
            back = Some((p, t));
            p += 1;
        } else if p < pat.len() && (pat[p] == '?' || pat[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some((bp, bt)) = back {
            back = Some((bp, bt + 1));
            p = bp + 1;
            t = bt + 1;
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|c| *c == '*')
}

fn objects_text(n: u64) -> String {
    format!("{} objet{}", group_digits(n), if n > 1 { "s" } else { "" })
}

impl S3Session {
    pub fn open(account: S3Account, vault: Option<&Vault>, ctx: &egui::Context) -> Self {
        let secret = match (&account.secret, vault) {
            (Some(s), Some(v)) => v.unseal(s),
            (Some(_), None) => Err("trousseau indisponible : clé secrète illisible".into()),
            (None, _) => Err("pas de clé secrète enregistrée".into()),
        };
        let client = secret.and_then(|s| Client::new(&account, s));
        if let Err(e) = &client {
            crate::host::post(format!("{} : {e}", account.name), true);
        }
        let mut s = Self {
            error: client.as_ref().err().cloned(),
            client,
            ctx: ctx.clone(),
            buckets: Vec::new(),
            buckets_rx: None,
            folded: false,
            bucket: None,
            prefix: String::new(),
            rows: Vec::new(),
            order: Vec::new(),
            stale: false,
            ordered: (Instant::now(), Duration::ZERO),
            sort: (Column::Name, false),
            selected: HashSet::new(),
            anchor: None,
            filter: String::new(),
            search: None,
            seen: 0,
            full: false,
            listing: None,
            sizes: HashMap::new(),
            measures: Vec::new(),
            access: Vec::new(),
            public: HashMap::new(),
            public_rx: Vec::new(),
            jobs: Vec::new(),
            confirm: None,
            link: None,
            new_folder: None,
            folder_rx: None,
            picking: None,
            notes: Vec::new(),
            focus: true,
            offset: tenet_db::config::local_offset_secs(),
            account,
        };
        if s.account.bucket.is_empty() {
            s.load_buckets();
        } else {
            let b = s.account.bucket.clone();
            s.buckets = vec![b.clone()];
            s.enter(Some(b), String::new());
        }
        s
    }

    /// Runs on the S3 threads; the answer comes with a repaint.
    fn ask<T: Send + 'static>(&self, f: impl Future<Output = T> + Send + 'static) -> Receiver<T> {
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        s3::runtime().spawn(async move {
            let _ = tx.send(f.await);
            ctx.request_repaint();
        });
        rx
    }

    fn load_buckets(&mut self) {
        let Ok(client) = self.client.clone() else { return };
        self.error = None;
        self.buckets_rx = Some(self.ask(async move { client.buckets().await.map_err(String::from) }));
    }

    pub fn connecting(&self) -> bool {
        self.buckets_rx.is_some()
    }

    pub fn busy(&self) -> bool {
        self.jobs.iter().any(|j| j.done.is_none())
    }

    /// Stops the transfers; whether there were any.
    pub fn stop(&self) -> bool {
        self.jobs.iter().filter(|j| j.done.is_none()).map(|j| j.cancel.cancel()).count() > 0
    }

    pub fn enter(&mut self, bucket: Option<String>, prefix: String) {
        if self.bucket != bucket {
            self.sizes.clear();
            self.measures.clear();
            self.public.clear();
        }
        self.access.clear();
        self.bucket = bucket;
        self.prefix = prefix;
        self.filter.clear();
        self.search = None;
        self.reload();
    }

    fn reload(&mut self) {
        self.rows.clear();
        self.order.clear();
        self.selected.clear();
        self.anchor = None;
        self.seen = 0;
        self.full = false;
        self.listing = None;
        let (Ok(client), Some(bucket)) = (self.client.clone(), self.bucket.clone()) else { return };
        self.error = None;
        let shared: Arc<Mutex<Incoming>> = Arc::default();
        let cancel: Arc<Cancel> = Arc::default();
        self.listing = Some(Listing { shared: shared.clone(), cancel: cancel.clone() });
        let (prefix, search, ctx) = (self.prefix.clone(), self.search.clone(), self.ctx.clone());
        s3::runtime().spawn(async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel(16);
            let walk = client.walk(&bucket, &prefix, search.is_none(), tx);
            let sort = async {
                let mut rx_open = true;
                let mut found = 0;
                while rx_open && let Some(mut page) = rx.recv().await {
                    let seen = page.len() as u64;
                    // The marker of the folder itself is not one of its files.
                    page.retain(|o| o.key != prefix && o.key.starts_with(&prefix) && search.as_ref().is_none_or(|w| matches(&o.key[prefix.len()..], w)));
                    if search.is_some() {
                        page.truncate(MAX_FOUND - found);
                        found += page.len();
                        rx_open = found < MAX_FOUND;
                    }
                    if let Ok(mut s) = shared.lock() {
                        s.seen += seen;
                        s.entries.append(&mut page);
                        s.full = !rx_open;
                    }
                    ctx.request_repaint_after(Duration::from_millis(40));
                }
                // Closed: the listing stops.
                drop(rx);
            };
            let r = tokio::select! {
                (r, ()) = async { tokio::join!(walk, sort) } => r.map_err(String::from),
                _ = cancel.wait() => return,
            };
            if let Ok(mut s) = shared.lock() {
                s.done = Some(r);
            }
            ctx.request_repaint();
        });
    }

    pub fn poll(&mut self) -> Vec<Toast> {
        if let Some(rx) = &self.buckets_rx
            && let Ok(r) = rx.try_recv()
        {
            self.buckets_rx = None;
            match r {
                Ok(b) => {
                    if b.len() == 1 && self.bucket.is_none() {
                        self.enter(Some(b[0].clone()), String::new());
                    }
                    self.buckets = b;
                }
                Err(e) => {
                    crate::host::post(format!("{} : {e}", self.account.name), true);
                    self.error = Some(format!("Buckets : {e}. Si la clé n'a droit qu'à un bucket, indiquez-le dans la connexion."));
                }
            }
        }
        if let Some(l) = &self.listing {
            let mut done = None;
            if let Ok(mut s) = l.shared.lock() {
                if !s.entries.is_empty() {
                    self.rows.append(&mut s.entries);
                    self.stale = true;
                }
                (self.seen, self.full) = (s.seen, s.full);
                done = s.done.take();
            }
            if let Some(r) = done {
                self.listing = None;
                self.stale = true;
                self.error = r.err();
            }
        }
        let mut measured = Vec::new();
        self.measures.retain(|m| match m.rx.try_recv() {
            Ok(r) => {
                measured.push((m.prefix.clone(), r));
                false
            }
            Err(e) => e == std::sync::mpsc::TryRecvError::Empty,
        });
        for (prefix, r) in measured {
            match r {
                Ok((total, children)) => {
                    self.sizes.extend(children);
                    self.sizes.insert(prefix, total);
                    self.stale |= self.sort.0 == Column::Size;
                }
                Err(e) => self.notes.push(Toast::Error(format!("Taille de {prefix} : {e}"))),
            }
        }
        let mut told = Vec::new();
        let notes = &mut self.notes;
        self.access.retain_mut(|a| {
            // Whether it is over first: what it told last is then already there.
            let over = a.rx.try_recv();
            let new = a.told.lock().map(|mut t| std::mem::take(&mut *t)).unwrap_or_default();
            a.seen += new.len();
            told.extend(new);
            if let Ok(Err(e)) = &over {
                notes.push(Toast::Error(format!("Accès des fichiers : {e}")));
            }
            over == Err(std::sync::mpsc::TryRecvError::Empty)
        });
        self.stale |= !told.is_empty() && self.sort.0 == Column::Access;
        self.public.extend(told.into_iter().map(|(k, r)| (k, Some(r))));
        for rx in std::mem::take(&mut self.public_rx) {
            match rx.try_recv() {
                Ok((bucket, key, r)) if Some(&bucket) == self.bucket.as_ref() => {
                    self.public.insert(key, Some(r));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => self.public_rx.push(rx),
                _ => {}
            }
        }
        if let Some(rx) = &self.folder_rx
            && let Ok(r) = rx.try_recv()
        {
            self.folder_rx = None;
            match r {
                Ok(()) => self.reload(),
                Err(e) => self.notes.push(Toast::Error(format!("Dossier non créé : {e}"))),
            }
        }
        if let Some(rx) = &self.picking {
            match rx.try_recv() {
                Ok(p) => {
                    self.picking = None;
                    if let Some(p) = p {
                        self.picked(p);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.picking = None,
                Err(_) => {}
            }
        }
        let (mut changed, mut resize) = (false, false);
        for j in &mut self.jobs {
            if j.done.is_none()
                && let Ok(r) = j.rx.try_recv()
            {
                j.done = Some((r, Instant::now()));
                if !j.changes || self.bucket.as_ref() != Some(&j.bucket) {
                    continue;
                }
                changed = true;
                // What was read of the visibility stays right for the others.
                let made = j.touched.as_ref().and_then(|t| t.1);
                resize |= made.is_none();
                if let Some((items, _)) = &j.touched {
                    let whole = j.progress.failed.load(Ordering::Relaxed) == 0 && matches!(j.done, Some((Ok(()), _)));
                    let of = |k: &str| items.iter().any(|o| if o.prefix { k.starts_with(&o.key) } else { k == o.key });
                    match made.filter(|_| whole) {
                        Some(public) => self.public.iter_mut().filter(|(k, _)| of(k)).for_each(|(_, v)| *v = Some(Ok(public))),
                        None => self.public.retain(|k, _| !of(k)),
                    }
                }
            }
        }
        if changed {
            if resize {
                self.sizes.clear();
            }
            self.reload();
        }
        // What went well leaves by itself.
        self.jobs.retain(|j| !matches!(&j.done, Some((Ok(()), at)) if j.progress.failed.load(Ordering::Relaxed) == 0 && at.elapsed().as_secs() >= 8));
        if self.busy() || !self.measures.is_empty() || !self.access.is_empty() || self.confirm.as_ref().is_some_and(|c| !c.counting.is_empty()) {
            self.ctx.request_repaint_after(Duration::from_millis(120));
        } else if !self.jobs.is_empty() {
            self.ctx.request_repaint_after(Duration::from_secs(1));
        }
        std::mem::take(&mut self.notes)
    }

    /// Filters and sorts the rows: at once for a usual folder; while a very long one arrives,
    /// only now and then, so that it never takes more than a tenth of the time.
    fn arrange(&mut self) {
        if !self.stale {
            return;
        }
        if self.listing.is_some() && self.ordered.0.elapsed() < self.ordered.1 * 10 {
            self.ctx.request_repaint_after(self.ordered.1 * 10);
            return;
        }
        let started = Instant::now();
        self.stale = false;
        let (rows, sizes, public, n) = (&self.rows, &self.sizes, &self.public, self.prefix.len());
        let words = self.filter.trim();
        let filtering = self.search.is_none() && !words.is_empty();
        self.order = (0..rows.len() as u32).filter(|i| !filtering || matches(&rows[*i as usize].key[n..], words)).collect();
        let plain = rows.len() > 20_000;
        let (column, down) = self.sort;
        let size = |o: &Object| if o.prefix { sizes.get(&o.key).map_or(0, |s| s.bytes) } else { o.size };
        // Public, private, not known.
        let access = |o: &Object| match public.get(&o.key) {
            Some(Some(Ok(true))) => 2,
            Some(Some(Ok(false))) => 1,
            _ => 0,
        };
        self.order.sort_unstable_by(|a, b| {
            let (a, b) = (&rows[*a as usize], &rows[*b as usize]);
            let names = || if plain { a.key.cmp(&b.key) } else { natural(&a.key[n..], &b.key[n..]).then_with(|| a.key.cmp(&b.key)) };
            let by = match column {
                Column::Name => names(),
                Column::Size => size(a).cmp(&size(b)).then_with(names),
                Column::Access => access(a).cmp(&access(b)).then_with(names),
                Column::Date => a.modified.cmp(&b.modified).then_with(names),
            };
            b.prefix.cmp(&a.prefix).then(if down { by.reverse() } else { by })
        });
        self.ordered = (Instant::now(), started.elapsed());
    }

    fn chosen(&self) -> Vec<Object> {
        let mut v: Vec<u32> = self.selected.iter().copied().collect();
        v.sort_unstable();
        v.into_iter().filter_map(|i| self.rows.get(i as usize).cloned()).collect()
    }

    fn start(&mut self, title: String, task: Task) {
        let (Ok(client), Some(bucket)) = (self.client.clone(), self.bucket.clone()) else { return };
        let changes = !matches!(task, Task::Download { .. } | Task::DownloadAs { .. });
        if changes && self.account.read_only {
            self.notes.push(Toast::Error(format!("« {} » est en lecture seule.", self.account.name)));
            return;
        }
        let data = !matches!(task, Task::Delete { .. } | Task::Visibility { .. });
        let touched = match &task {
            Task::Delete { items } => Some((items.clone(), None)),
            Task::Visibility { items, public } => Some((items.clone(), Some(*public))),
            _ => None,
        };
        let (progress, cancel): (Arc<Progress>, Arc<Cancel>) = Default::default();
        let rx = self.ask(s3_transfer::run(client, bucket.clone(), task, progress.clone(), cancel.clone()));
        self.jobs.push(JobRow { title, data, changes, touched, bucket, progress, cancel, rx, started: Instant::now(), done: None });
    }

    fn measure(&self, prefix: &str) -> Option<Measure> {
        let (Ok(client), Some(bucket)) = (self.client.clone(), self.bucket.clone()) else { return None };
        let (progress, cancel): (Arc<Progress>, Arc<Cancel>) = Default::default();
        let rx = self.ask(s3_transfer::measure(client, bucket, prefix.to_string(), progress.clone(), cancel.clone()));
        Some(Measure { prefix: prefix.to_string(), progress, cancel, rx })
    }

    fn measure_shown(&mut self, prefix: String) {
        if !self.measures.iter().any(|m| m.prefix == prefix) {
            self.measures.extend(self.measure(&prefix));
        }
    }

    /// Reads who may see these files.
    fn read_access(&mut self, keys: Vec<String>) {
        let (Ok(client), Some(bucket)) = (self.client.clone(), self.bucket.clone()) else { return };
        if keys.is_empty() {
            return;
        }
        let (told, cancel): (Arc<Mutex<Vec<_>>>, Arc<Cancel>) = Default::default();
        let (total, sink) = (keys.len(), told.clone());
        let rx = self.ask(s3_transfer::visibilities(client, bucket, keys, cancel.clone(), move |k, r| {
            if let Ok(mut t) = sink.lock() {
                t.push((k, r));
            }
        }));
        self.access.push(Access { told, seen: 0, total, cancel, rx });
    }

    /// The gauge: the sizes of the folders and the access of the files shown.
    fn gauge(&mut self) {
        self.measure_shown(self.prefix.clone());
        self.access.clear();
        let keys = self.order.iter().map(|i| &self.rows[*i as usize]).filter(|o| !o.prefix).map(|o| o.key.clone()).collect();
        self.read_access(keys);
    }

    /// A file dialog, off the thread of the window (macOS wants it on it).
    fn pick(&mut self, f: impl FnOnce() -> Option<Picked> + Send + 'static) {
        let (tx, rx) = channel();
        self.picking = Some(rx);
        let ctx = self.ctx.clone();
        let run = move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        };
        if cfg!(target_os = "macos") {
            run();
        } else {
            std::thread::spawn(run);
        }
    }

    fn picked(&mut self, p: Picked) {
        match p {
            Picked::Upload(paths) => self.upload(paths),
            Picked::File(item, path) => self.start(format!("Télécharger {}", name_of(&item.key)), Task::DownloadAs { item, path }),
            Picked::Folder(items, dest) => {
                let title = match items.as_slice() {
                    [one] => format!("Télécharger {}", name_of(&one.key)),
                    v => format!("Télécharger {} éléments", v.len()),
                };
                let n = self.prefix.len();
                let taken: Vec<&str> = items.iter().map(|o| o.key[n..].trim_start_matches('/').split('/').next().unwrap_or_default()).filter(|k| !k.is_empty() && dest.join(k).exists()).collect::<HashSet<_>>().into_iter().take(3).collect();
                let base = self.prefix.clone();
                if taken.is_empty() {
                    self.start(title, Task::Download { items, base, dest });
                } else {
                    let text = format!("Déjà dans {} : {}. Les fichiers identiques seront passés, ceux qui diffèrent remplacés par ceux du bucket.", dest.display(), taken.join(", "));
                    self.confirm = Some(Confirm { title: "Remplacer des fichiers locaux ?".into(), text, button: "Télécharger", danger: false, known: Size::default(), counting: Vec::new(), count_error: None, job: title, task: Task::Download { items, base, dest } });
                }
            }
        }
    }

    fn upload(&mut self, paths: Vec<PathBuf>) {
        if self.bucket.is_none() || paths.is_empty() {
            return;
        }
        let names: Vec<String> = paths.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
        let title = match names.as_slice() {
            [one] => format!("Envoyer {one}"),
            v => format!("Envoyer {} éléments", v.len()),
        };
        let task = Task::Upload { paths, prefix: self.prefix.clone(), public: false };
        // A search or a listing still running does not know every name.
        let sure = self.search.is_none() && self.listing.is_none();
        let there: HashSet<&str> = self.rows.iter().map(|o| name_of(&o.key)).collect();
        let taken: Vec<&str> = names.iter().map(String::as_str).filter(|n| there.contains(n)).take(3).collect();
        if sure && taken.is_empty() && !self.account.production {
            self.start(title, task);
            return;
        }
        let place = format!("{}/{}", self.bucket.as_deref().unwrap_or_default(), self.prefix);
        let mut text = format!("Vers {place}.");
        if !taken.is_empty() {
            text.push_str(&format!(" Déjà là : {}.", taken.join(", ")));
        }
        if !taken.is_empty() || !sure {
            text.push_str(" Les fichiers identiques ne seront pas renvoyés, ceux qui diffèrent remplaceront ceux du bucket.");
        }
        self.confirm = Some(Confirm { title: format!("{title} ?"), text, button: "Envoyer", danger: false, known: Size::default(), counting: Vec::new(), count_error: None, job: title, task });
    }

    fn act(&mut self, a: Act) {
        let items = self.chosen();
        let label = match items.as_slice() {
            [one] => name_of(&one.key).to_string(),
            v => format!("{} éléments", v.len()),
        };
        match a {
            Act::Open(key) => {
                let b = self.bucket.clone();
                self.enter(b, key);
            }
            _ if items.is_empty() => {}
            Act::CopyKey => self.ctx.copy_text(items.iter().map(|o| o.key.as_str()).collect::<Vec<_>>().join("\n")),
            Act::Download => match items.as_slice() {
                [one] if !one.prefix => {
                    let (one, name) = (one.clone(), name_of(&one.key).to_string());
                    self.pick(move || rfd::FileDialog::new().set_file_name(name).save_file().map(|p| Picked::File(one, p)));
                }
                _ => self.pick(move || rfd::FileDialog::new().set_title("Télécharger dans…").pick_folder().map(|d| Picked::Folder(items, d))),
            },
            Act::Measure => {
                let (folders, files): (Vec<_>, Vec<_>) = items.into_iter().partition(|o| o.prefix);
                folders.into_iter().for_each(|o| self.measure_shown(o.key));
                self.read_access(files.into_iter().map(|o| o.key).collect());
            }
            Act::Link => {
                let objects: Vec<Object> = items.into_iter().filter(|o| !o.prefix).collect();
                if !objects.is_empty() {
                    self.link = Some(LinkDialog { objects, life: Some(86_400), attachment: true });
                }
            }
            Act::Public(public) => {
                let title = format!("{} {label}", if public { "Rendre public" } else { "Rendre privé" });
                let branches = items.iter().any(|o| o.prefix);
                let task = Task::Visibility { items: items.clone(), public };
                if branches || public || self.account.production {
                    let text = if public { "N'importe qui pourra lire ces objets avec leur adresse, sans clé." } else { "Les adresses publiques de ces objets ne marcheront plus." };
                    self.confirm(format!("{title} ?"), text.into(), if public { "Rendre public" } else { "Rendre privé" }, public, title, items, task);
                } else {
                    self.start(title, task);
                }
            }
            Act::Delete => {
                let title = format!("Supprimer {label}");
                let task = Task::Delete { items: items.clone() };
                self.confirm(format!("{title} ?"), "Suppression définitive, sous-dossiers compris (sauf si le bucket garde les versions).".into(), "Supprimer", true, title, items, task);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn confirm(&mut self, title: String, text: String, button: &'static str, danger: bool, job: String, items: Vec<Object>, task: Task) {
        let mut known = Size::default();
        for o in items.iter().filter(|o| !o.prefix) {
            known.objects += 1;
            known.bytes += o.size;
        }
        let counting = items.iter().filter(|o| o.prefix).filter_map(|o| self.measure(&o.key)).collect();
        self.confirm = Some(Confirm { title, text, button, danger, known, counting, count_error: None, job, task });
    }

    fn ask_public(&mut self, key: &str) {
        if self.public.contains_key(key) {
            return;
        }
        let (Ok(client), Some(bucket)) = (self.client.clone(), self.bucket.clone()) else { return };
        self.public.insert(key.to_string(), None);
        let key = key.to_string();
        let rx = self.ask(async move {
            let r = client.is_public(&bucket, &key).await.map_err(String::from);
            (bucket, key, r)
        });
        self.public_rx.push(rx);
    }

    // ── Page ────────────────────────────────────────────────────────────────

    pub fn show(&mut self, ui: &mut Ui) {
        let page = ui.max_rect();
        if self.account.production {
            ui.painter().rect_filled(egui::Rect::from_min_size(page.min, vec2(page.width(), 3.0)), 0.0, theme::ERROR);
        }
        let dialog = self.confirm.is_some() || self.link.is_some() || self.new_folder.is_some();
        Panel::top("s3-bar").frame(Frame::new().fill(theme::BG).inner_margin(Margin::symmetric(10, 6))).show_separator_line(false).show(ui, |ui| self.bar(ui));
        if !self.jobs.is_empty() {
            Panel::bottom("s3-jobs").frame(Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(12, 8))).show_separator_line(true).show(ui, |ui| self.jobs_view(ui));
        }
        let mut act = None;
        if !self.selected.is_empty() {
            Panel::bottom("s3-selection").frame(Frame::new().fill(theme::PANEL).inner_margin(Margin::symmetric(12, 5))).show_separator_line(true).show(ui, |ui| self.selection_bar(ui, &mut act));
        }
        egui::CentralPanel::default().frame(Frame::new().fill(theme::BG).inner_margin(Margin::symmetric(10, 0))).show(ui, |ui| {
            if let Some(e) = &self.error {
                ui.add_space(6.0);
                ui.label(RichText::new(e).color(theme::ERROR));
            }
            // An identity of its own: the bars that come and go below must not change that of the
            // rows (a click lost, the list back to its top).
            let id = egui::Id::unique(("s3-table", &self.account.id));
            ui.scope_builder(egui::UiBuilder::new().scope_id(id), |ui| if self.bucket.is_some() { self.table(ui, &mut act) } else { self.bucket_list(ui) });
        });
        if let Some(p) = ui.input(|i| i.pointer.interact_pos().filter(|_| i.pointer.any_pressed())) {
            self.focus = page.contains(p);
        }
        if !dialog {
            self.keys(ui, &mut act);
            let dropped: Vec<PathBuf> = ui.input(|i| if i.pointer.hover_pos().is_some_and(|p| page.contains(p)) { i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect() } else { Vec::new() });
            self.upload(dropped);
        }
        if let Some(a) = act {
            self.act(a);
        }
        let ctx = self.ctx.clone();
        self.confirm_dialog(&ctx);
        self.link_dialog(&ctx);
        self.folder_dialog(&ctx);
    }

    fn keys(&mut self, ui: &Ui, act: &mut Option<Act>) {
        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F5)) {
            if self.bucket.is_some() { self.reload() } else { self.load_buckets() }
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::F)) {
            ui.memory_mut(|m| m.request_focus(egui::Id::unique("s3-filter")));
        }
        // A text field, the terminal: the keys are theirs.
        if !self.focus || ui.memory(|m| m.focused().is_some()) {
            return;
        }
        let (all, del, up, open) = ui.input_mut(|i| (i.consume_key(Modifiers::CTRL, Key::A), i.consume_key(Modifiers::NONE, Key::Delete), i.consume_key(Modifiers::NONE, Key::Backspace), i.consume_key(Modifiers::NONE, Key::Enter)));
        if all {
            self.selected = self.order.iter().copied().collect();
        }
        if del && !self.account.read_only {
            *act = Some(Act::Delete);
        }
        if up && !self.prefix.is_empty() {
            *act = Some(Act::Open(parent_of(&self.prefix).to_string()));
        }
        if open
            && let [one] = self.chosen().as_slice()
            && one.prefix
        {
            *act = Some(Act::Open(one.key.clone()));
        }
    }

    fn bar(&mut self, ui: &mut Ui) {
        let writable = !self.account.read_only && self.bucket.is_some();
        let mut go = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            // The path, each step a link.
            let crumb = |ui: &mut Ui, text: &str, last: bool| {
                let g = ui.painter().layout_no_wrap(text.to_string(), medium(13.0), Color32::PLACEHOLDER);
                let (r, resp) = ui.allocate_exact_size(vec2(g.size().x + 10.0, 30.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, 6.0, theme::HOVER);
                }
                ui.painter().galley(pos2(r.min.x + 5.0, r.center().y - g.size().y / 2.0), g, if last { theme::TEXT } else { theme::TEXT_DIM });
                resp.clicked()
            };
            let width = ui.available_width();
            ui.allocate_ui_with_layout(vec2((width - 470.0).max(120.0), 30.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
                if let Some(b) = self.bucket.clone() {
                    if self.account.bucket.is_empty() && icon_button(ui, Icon::Bucket, "Tous les buckets", true, None).clicked() {
                        go = Some((None, String::new()));
                    }
                    if crumb(ui, &b, self.prefix.is_empty()) {
                        go = Some((Some(b.clone()), String::new()));
                    }
                    let parts: Vec<(usize, &str)> = self.prefix.match_indices('/').scan(0, |from, (i, _)| Some((i + 1, &self.prefix[std::mem::replace(from, i + 1)..i]))).collect();
                    // Deep: the first steps fold into dots.
                    let skip = parts.len().saturating_sub(4);
                    if skip > 0 {
                        ui.label(RichText::new("/").color(theme::FAINT));
                        if crumb(ui, "…", false) {
                            go = Some((Some(b.clone()), self.prefix[..parts[skip - 1].0].to_string()));
                        }
                    }
                    for (k, (end, name)) in parts.iter().enumerate().skip(skip) {
                        ui.label(RichText::new("/").color(theme::FAINT));
                        if crumb(ui, if name.is_empty() { "(sans nom)" } else { name }, k + 1 == parts.len()) {
                            go = Some((Some(b.clone()), self.prefix[..*end].to_string()));
                        }
                    }
                } else {
                    ui.label(RichText::new("Buckets").font(medium(13.0)));
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if icon_button(ui, Icon::Reload, "Rafraîchir (F5)", true, None).clicked() {
                    if self.bucket.is_some() { self.reload() } else { self.load_buckets() }
                }
                if self.bucket.is_none() {
                    return;
                }
                if icon_button(ui, Icon::Gauge, "Calculer la taille des dossiers et l'accès (public ou privé) des fichiers", true, None).clicked() {
                    self.gauge();
                }
                if icon_button(ui, Icon::Folder, "Nouveau dossier", writable, None).clicked() {
                    self.new_folder = Some(String::new());
                }
                let free = writable && self.picking.is_none();
                if icon_button(ui, Icon::FolderOpen, "Envoyer un dossier : seulement ce qui a changé", free, None).clicked() {
                    self.pick(|| rfd::FileDialog::new().set_title("Envoyer des dossiers").pick_folders().map(Picked::Upload));
                }
                if icon_button(ui, Icon::Upload, "Envoyer des fichiers (ou les déposer ici)", free, None).clicked() {
                    self.pick(|| rfd::FileDialog::new().set_title("Envoyer des fichiers").pick_files().map(Picked::Upload));
                }
                ui.add_space(6.0);
                let field = ui.add(egui::TextEdit::singleline(&mut self.filter).id(egui::Id::unique("s3-filter")).hint_text("Filtrer · Entrée : sous-dossiers aussi").desired_width(270.0)).on_hover_text("Un morceau du chemin, ou un modèle comme *.pdf.\nEntrée cherche dans tous les sous-dossiers.");
                if field.changed() {
                    self.selected.clear();
                    self.stale = true;
                    if self.filter.trim().is_empty() && self.search.take().is_some() {
                        self.reload();
                    }
                }
                if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.filter.trim().is_empty() {
                    self.search = Some(self.filter.trim().to_string());
                    self.reload();
                }
            });
        });
        if let Some((b, p)) = go {
            self.enter(b, p);
        }
    }

    fn bucket_list(&mut self, ui: &mut Ui) {
        if self.connecting() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Connexion…").color(theme::TEXT_DIM));
            });
        }
        let mut open = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, ROW, self.buckets.len(), |ui, range| {
            for b in &self.buckets[range] {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, 6.0, theme::HOVER);
                }
                icons::paint(ui.painter(), Icon::Bucket, icons::square(pos2(r.min.x + 14.0, r.center().y), 15.0), theme::ORANGE);
                widgets::text_clipped(ui.painter(), r, pos2(r.min.x + 30.0, r.center().y), Align2::LEFT_CENTER, b, medium(13.0), theme::TEXT);
                if resp.clicked() {
                    open = Some(b.clone());
                }
            }
        });
        if open.is_some() {
            self.enter(open, String::new());
        }
    }

    fn table(&mut self, ui: &mut Ui, act: &mut Option<Act>) {
        self.arrange();
        // What is shown, in one dim line.
        ui.horizontal(|ui| {
            ui.set_height(22.0);
            let small = |t: String| RichText::new(t).size(12.0).color(theme::TEXT_DIM);
            let n = self.order.len() as u64;
            let mut text = match &self.search {
                Some(w) => format!("« {w} » : {} trouvé(s) sur {} lus{}", group_digits(n), group_digits(self.seen), if self.full { " — arrêté là, précisez" } else { "" }),
                None => format!("{} élément{}", group_digits(n), if n > 1 { "s" } else { "" }),
            };
            if let Some(m) = self.measures.iter().find(|m| m.prefix == self.prefix) {
                text.push_str(&format!(" · calcul : {}, {}", objects_text(m.progress.files.load(Ordering::Relaxed)), human_bytes(m.progress.bytes.load(Ordering::Relaxed))));
            } else if let Some(s) = self.sizes.get(&self.prefix) {
                text.push_str(&format!(" · en tout {}, {}", objects_text(s.objects), human_bytes(s.bytes)));
            }
            if !self.access.is_empty() {
                let (seen, total) = self.access.iter().fold((0, 0), |s, a| (s.0 + a.seen, s.1 + a.total));
                text.push_str(&format!(" · accès : {} / {}", group_digits(seen as u64), group_digits(total as u64)));
            }
            ui.label(small(text));
            if self.listing.is_some() {
                ui.add(egui::Spinner::new().size(12.0));
            }
        });
        let full = ui.available_width();
        let (size_w, access_w, date_w) = (110.0, 80.0, 140.0);
        // Everything after the size.
        let after = access_w + date_w;
        // The headers sort.
        let (head, _) = ui.allocate_exact_size(vec2(full, 24.0), Sense::hover());
        let right = head.max.x - 10.0;
        let cols = [(Column::Name, "Nom", head.min.x, right - size_w - after), (Column::Size, "Taille", right - size_w - after, right - after), (Column::Access, "Accès", right - after, right - date_w), (Column::Date, "Modifié", right - date_w, right)];
        for (c, label, x0, x1) in cols {
            let r = egui::Rect::from_min_max(pos2(x0, head.min.y), pos2(x1, head.max.y));
            let resp = ui.interact(r, ui.scope_id().with(("s3-head", label)), Sense::click());
            let on = self.sort.0 == c;
            let color = if on || resp.hovered() { theme::TEXT } else { theme::TEXT_DIM };
            let text = format!("{label}{}", if !on { "" } else if self.sort.1 { " ↓" } else { " ↑" });
            let (at, anchor) = if c == Column::Name { (pos2(x0 + 30.0, r.center().y), Align2::LEFT_CENTER) } else { (pos2(x1 - 6.0, r.center().y), Align2::RIGHT_CENTER) };
            ui.painter().text(at, anchor, text, medium(12.0), color);
            if resp.clicked() {
                // Sizes and dates: the biggest, the latest first.
                self.sort = if on { (c, !self.sort.1) } else { (c, c != Column::Name) };
                self.stale = true;
                self.arrange();
            }
        }
        ui.painter().line_segment([head.left_bottom(), head.right_bottom()], Stroke::new(1.0, theme::BORDER));
        let up = usize::from(!self.prefix.is_empty() && self.search.is_none());
        let mods = ui.input(|i| i.modifiers);
        let mut click = None;
        let mut menu = None;
        egui::ScrollArea::vertical().id_salt(("s3-rows", &self.bucket, &self.prefix)).auto_shrink([false, false]).show_rows(ui, ROW, self.order.len() + up, |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut row_icons = icons::Batch::default();
            for k in range {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                let p = ui.painter();
                let mid = r.center().y;
                if k < up {
                    if resp.hovered() {
                        p.rect_filled(r, 6.0, theme::HOVER);
                    }
                    p.text(pos2(r.min.x + 30.0, mid), Align2::LEFT_CENTER, "..", FontId::proportional(13.0), theme::TEXT_DIM);
                    if resp.clicked() {
                        *act = Some(Act::Open(parent_of(&self.prefix).to_string()));
                    }
                    continue;
                }
                let k = k - up;
                let i = self.order[k];
                let o = &self.rows[i as usize];
                let on = self.selected.contains(&i);
                if on || resp.hovered() {
                    p.rect_filled(r, 6.0, if on { theme::SELECTION } else { theme::HOVER });
                }
                let (icon, tint) = if o.prefix { (Icon::Folder, theme::ACCENT) } else { (Icon::File, theme::TEXT_DIM) };
                row_icons.add(p, icon, icons::square(pos2(r.min.x + 14.0, mid), 14.0), tint);
                let right = r.max.x - 10.0;
                let name = Some(o.key[self.prefix.len()..].trim_end_matches('/')).filter(|n| !n.is_empty()).unwrap_or("/");
                let clip = egui::Rect::from_min_max(r.min, pos2(right - size_w - after, r.max.y));
                widgets::text_clipped(p, clip, pos2(r.min.x + 30.0, mid), Align2::LEFT_CENTER, name, FontId::proportional(13.0), theme::TEXT);
                let size = if !o.prefix {
                    human_bytes(o.size)
                } else if let Some(s) = self.sizes.get(&o.key) {
                    human_bytes(s.bytes)
                } else if let Some(m) = self.measures.iter().find(|m| m.prefix == o.key) {
                    format!("{}…", human_bytes(m.progress.bytes.load(Ordering::Relaxed)))
                } else {
                    String::new()
                };
                if let Some(Some(a)) = self.public.get(&o.key) {
                    let (text, color) = match a {
                        Ok(true) => ("Public", theme::YELLOW),
                        Ok(false) => ("Privé", theme::TEXT_DIM),
                        Err(_) => ("?", theme::FAINT),
                    };
                    p.text(pos2(right - date_w - 6.0, mid), Align2::RIGHT_CENTER, text, FontId::proportional(12.5), color);
                }
                p.text(pos2(right - after - 6.0, mid), Align2::RIGHT_CENTER, size, FontId::proportional(12.5), theme::TEXT_DIM);
                if o.modified > 0 {
                    p.text(pos2(right - 6.0, mid), Align2::RIGHT_CENTER, s3::show_date(o.modified, self.offset), FontId::proportional(12.5), theme::TEXT_DIM);
                }
                if resp.double_clicked() {
                    *act = if o.prefix { Some(Act::Open(o.key.clone())) } else { Some(Act::Download) };
                } else if resp.clicked() {
                    click = Some((k, i));
                }
                if resp.secondary_clicked() && !on {
                    menu = Some((k, i));
                }
                resp.context_menu(|ui| {
                    menu::width(ui, 240.0);
                    if o.prefix {
                        if menu::item(ui, Icon::FolderOpen, Tone::See, "Ouvrir", "") {
                            *act = Some(Act::Open(o.key.clone()));
                        }
                        menu::sep(ui);
                    }
                    self.menu(ui, act);
                });
            }
            row_icons.paint(ui.painter());
        });
        if let Some((k, i)) = menu {
            self.selected = HashSet::from([i]);
            self.anchor = Some(k);
        }
        if let Some((k, i)) = click {
            // The list takes the keys back from the filter.
            ui.memory_mut(|m| {
                if let Some(f) = m.focused() {
                    m.surrender_focus(f);
                }
            });
            match self.anchor.filter(|a| mods.shift && *a < self.order.len()) {
                Some(a) => self.selected = self.order[a.min(k)..=a.max(k)].iter().copied().collect(),
                None => {
                    if !mods.command {
                        self.selected.clear();
                        self.selected.insert(i);
                    } else if !self.selected.remove(&i) {
                        self.selected.insert(i);
                    }
                    self.anchor = Some(k);
                }
            }
        }
    }

    /// The actions on the selection.
    fn menu(&self, ui: &mut Ui, act: &mut Option<Act>) {
        let of = |prefix: bool| self.selected.iter().any(|i| self.rows.get(*i as usize).is_some_and(|o| o.prefix == prefix));
        let (folders, files) = (of(true), of(false));
        let writable = !self.account.read_only;
        let mut item = |ui: &mut Ui, icon: Icon, tone: Tone, label: &str, keys: &str, a: Act| {
            if menu::item(ui, icon, tone, label, keys) {
                *act = Some(a);
            }
        };
        item(ui, Icon::Download, Tone::Transfer, "Télécharger…", "", Act::Download);
        if files {
            item(ui, Icon::Link, Tone::Transfer, "Lien de téléchargement…", "", Act::Link);
        }
        menu::sep(ui);
        item(ui, Icon::Gauge, Tone::See, if !files { "Calculer la taille" } else if !folders { "Lire l'accès" } else { "Calculer taille et accès" }, "", Act::Measure);
        item(ui, Icon::Copy, Tone::Plain, "Copier la clé", "", Act::CopyKey);
        if writable {
            menu::sep(ui);
            item(ui, Icon::Globe, Tone::Edit, "Rendre public…", "", Act::Public(true));
            item(ui, Icon::Lock, Tone::Edit, "Rendre privé…", "", Act::Public(false));
            menu::sep(ui);
            item(ui, Icon::Trash, Tone::Danger, "Supprimer…", "Suppr", Act::Delete);
        }
    }

    fn selection_bar(&mut self, ui: &mut Ui, act: &mut Option<Act>) {
        let (mut objects, mut folders, mut bytes, mut one) = (0u64, 0u64, 0u64, None);
        for i in &self.selected {
            let Some(o) = self.rows.get(*i as usize) else { continue };
            if o.prefix {
                folders += 1;
                bytes += self.sizes.get(&o.key).map_or(0, |s| s.bytes);
            } else {
                objects += 1;
                bytes += o.size;
                one = Some(o.key.clone());
            }
        }
        let single = one.filter(|_| objects == 1 && folders == 0);
        if let Some(k) = &single {
            self.ask_public(k);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let mut text = Vec::new();
            if folders > 0 {
                text.push(format!("{} dossier{}", group_digits(folders), if folders > 1 { "s" } else { "" }));
            }
            if objects > 0 {
                text.push(objects_text(objects));
            }
            if bytes > 0 {
                text.push(human_bytes(bytes));
            }
            ui.label(RichText::new(text.join(" · ")).size(12.5).color(theme::TEXT_DIM));
            if let Some(r) = single.as_ref().and_then(|k| self.public.get(k)) {
                let (text, color, tip) = match r {
                    None => ("…", theme::FAINT, String::new()),
                    Some(Ok(true)) => ("Public", theme::YELLOW, "Lisible par tous, sans clé".to_string()),
                    Some(Ok(false)) => ("Privé", theme::GREEN, "D'après les droits de l'objet ; la politique du bucket peut en décider autrement".to_string()),
                    Some(Err(e)) => ("Visibilité inconnue", theme::FAINT, e.clone()),
                };
                let resp = ui.label(RichText::new(text).size(12.5).color(color));
                if !tip.is_empty() {
                    resp.on_hover_text(tip);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let w = !self.account.read_only;
                let is_public = single.as_ref().and_then(|k| self.public.get(k)).is_some_and(|r| matches!(r, Some(Ok(true))));
                if icon_button(ui, Icon::Trash, "Supprimer (Suppr)", w, Some(theme::ERROR).filter(|_| w)).clicked() {
                    *act = Some(Act::Delete);
                }
                if icon_button(ui, if is_public { Icon::Lock } else { Icon::View }, if is_public { "Rendre privé" } else { "Rendre public" }, w, None).clicked() {
                    *act = Some(Act::Public(!is_public));
                }
                if icon_button(ui, Icon::Gauge, "Calculer la taille des dossiers et l'accès des fichiers choisis", true, None).clicked() {
                    *act = Some(Act::Measure);
                }
                if icon_button(ui, Icon::Link, "Lien de téléchargement", objects > 0, None).clicked() {
                    *act = Some(Act::Link);
                }
                if icon_button(ui, Icon::Download, "Télécharger", self.picking.is_none(), None).clicked() {
                    *act = Some(Act::Download);
                }
            });
        });
    }

    fn jobs_view(&mut self, ui: &mut Ui) {
        let mut close = None;
        egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
            for (i, j) in self.jobs.iter().enumerate() {
                let p = &j.progress;
                let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
                let (files, files_total, bytes, bytes_total, skipped, failed) = (get(&p.files), get(&p.files_total), get(&p.bytes), get(&p.bytes_total), get(&p.skipped), get(&p.failed));
                let elapsed = j.done.as_ref().map_or_else(Instant::now, |d| d.1).duration_since(j.started);
                let mut line = if j.done.is_none() { format!("{} / {}{}", group_digits(files + skipped), group_digits(files_total), if p.listing.load(Ordering::Relaxed) { "…" } else { "" }) } else { objects_text(files) };
                if j.data {
                    line.push_str(&format!(" · {}", human_bytes(bytes)));
                    let secs = elapsed.as_secs_f64();
                    if secs > 0.5 && bytes > 0 {
                        line.push_str(&format!(" · {}/s", human_bytes((bytes as f64 / secs) as u64)));
                    }
                }
                if skipped > 0 {
                    line.push_str(&format!(" · {} déjà à jour", group_digits(skipped)));
                }
                let (icon, color) = match &j.done {
                    None => (Icon::Reload, theme::ACCENT),
                    Some((Ok(()), _)) if failed == 0 => (Icon::Check, theme::GREEN),
                    _ => (Icon::Warning, theme::ERROR),
                };
                if j.done.is_some() {
                    line.push_str(&format!(" · {}", human_duration(elapsed)));
                }
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::paint(ui.painter(), icon, r, color);
                    ui.label(RichText::new(&j.title).size(12.5));
                    ui.label(RichText::new(line).size(12.0).color(theme::TEXT_DIM));
                    if let Some((Err(e), _)) = &j.done {
                        ui.label(RichText::new(e).size(12.0).color(theme::ERROR));
                    }
                    if failed > 0 {
                        let errors = p.errors.lock().map(|e| e.clone()).unwrap_or_default();
                        let shown = errors.iter().take(12).cloned().collect::<Vec<_>>().join("\n");
                        let text = RichText::new(format!("{} échec{}", group_digits(failed), if failed > 1 { "s" } else { "" })).size(12.0).color(theme::ERROR);
                        if ui.add(egui::Label::new(text).sense(Sense::click())).on_hover_text(format!("{shown}\n\nClic : copier la liste")).clicked() {
                            ui.ctx().copy_text(errors.join("\n"));
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let tip = if j.done.is_some() { "Fermer" } else { "Arrêter" };
                        if icon_button(ui, if j.done.is_some() { Icon::Cross } else { Icon::Stop }, tip, true, None).clicked() {
                            if j.done.is_some() { close = Some(i) } else { j.cancel.cancel() }
                        }
                    });
                });
                if j.done.is_none() {
                    let f = if j.data && bytes_total > 0 { bytes as f32 / bytes_total as f32 } else { (files + skipped) as f32 / files_total.max(1) as f32 };
                    ui.add(egui::ProgressBar::new(f.clamp(0.0, 1.0)).desired_height(4.0).fill(theme::ACCENT));
                }
            }
        });
        if let Some(i) = close {
            self.jobs.remove(i);
        }
    }

    // ── Dialogs ─────────────────────────────────────────────────────────────

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(c) = &mut self.confirm else { return };
        let (known, error) = (&mut c.known, &mut c.count_error);
        c.counting.retain(|m| match m.rx.try_recv() {
            Ok(Ok((s, _))) => {
                known.objects += s.objects;
                known.bytes += s.bytes;
                false
            }
            Ok(Err(e)) => {
                *error = Some(e);
                false
            }
            Err(_) => true,
        });
        let mut choice = None;
        egui::Modal::new(egui::Id::unique("s3-confirm")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.horizontal(|ui| {
                if c.danger {
                    let (r, _) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::hover());
                    icons::paint(ui.painter(), Icon::Warning, r, theme::YELLOW);
                }
                ui.add(egui::Label::new(RichText::new(&c.title).font(semibold(16.0))).wrap());
            });
            ui.add_space(8.0);
            if self.account.production {
                ui.label(RichText::new(format!("« {} » est une connexion de PRODUCTION.", self.account.name)).color(theme::ERROR));
            }
            ui.label(RichText::new(&c.text).color(theme::TEXT_DIM));
            let so_far = c.counting.iter().fold(c.known, |s, m| Size { objects: s.objects + m.progress.files.load(Ordering::Relaxed), bytes: s.bytes + m.progress.bytes.load(Ordering::Relaxed) });
            if so_far.objects > 0 || !c.counting.is_empty() {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} · {}", objects_text(so_far.objects), human_bytes(so_far.bytes))).font(semibold(14.0)));
                    if !c.counting.is_empty() {
                        ui.spinner();
                    }
                });
            }
            if let Some(e) = &c.count_error {
                ui.label(RichText::new(format!("Décompte incomplet : {e}")).color(theme::ERROR));
            }
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if labeled_button(ui, if c.danger { Icon::Warning } else { Icon::Check }, c.button, true).clicked() {
                    choice = Some(true);
                }
                if labeled_button(ui, Icon::Cross, "Annuler", false).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    choice = Some(false);
                }
            });
        });
        if let Some(go) = choice
            && let Some(c) = self.confirm.take()
            && go
        {
            self.start(c.job, c.task);
        }
    }

    fn link_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.link else { return };
        let mut choice = None;
        let writable = !self.account.read_only;
        egui::Modal::new(egui::Id::unique("s3-link")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(480.0);
            let title = match d.objects.as_slice() {
                [one] => format!("Lien vers {}", name_of(&one.key)),
                v => format!("Liens vers {} objets", v.len()),
            };
            ui.add(egui::Label::new(RichText::new(title).font(semibold(16.0))).wrap());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                for (label, life) in [("1 heure", Some(3600)), ("1 jour", Some(86_400)), ("7 jours", Some(s3::MAX_LINK_SECS)), ("Permanent", None)] {
                    if life.is_some() || writable {
                        ui.selectable_value(&mut d.life, life, label);
                    }
                }
            });
            ui.add_space(6.0);
            if d.life.is_some() {
                checkbox(ui, &mut d.attachment, "Télécharger au lieu d'afficher");
                ui.label(RichText::new("Toute personne qui a le lien peut télécharger, jusqu'à son terme. L'objet reste privé.").size(12.0).color(theme::TEXT_DIM));
            } else {
                ui.label(RichText::new("L'objet devient public : lisible par tous, sans limite de temps.").size(12.0).color(theme::YELLOW));
            }
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if d.life.is_none() { "Rendre public et copier" } else { "Copier" };
                if labeled_button(ui, Icon::Copy, label, true).clicked() || ui.input(|i| d.life.is_some() && i.key_pressed(Key::Enter)) {
                    choice = Some(true);
                }
                if labeled_button(ui, Icon::Cross, "Annuler", false).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    choice = Some(false);
                }
            });
        });
        let Some(go) = choice else { return };
        let Some(d) = self.link.take() else { return };
        let (Ok(client), Some(bucket)) = (&self.client, &self.bucket) else { return };
        if go {
            let links: Vec<String> = d.objects.iter().map(|o| d.life.map_or_else(|| client.url(bucket, &o.key), |s| client.link(bucket, &o.key, s, d.attachment))).collect();
            ctx.copy_text(links.join("\n"));
            self.notes.push(Toast::Info(if links.len() > 1 { format!("{} liens copiés", links.len()) } else { "Lien copié".into() }));
            if d.life.is_none() {
                self.start("Rendre public".into(), Task::Visibility { items: d.objects, public: true });
            }
        }
    }

    fn folder_dialog(&mut self, ctx: &egui::Context) {
        let Some(name) = &mut self.new_folder else { return };
        let mut choice = None;
        egui::Modal::new(egui::Id::unique("s3-folder")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(380.0);
            ui.label(RichText::new("Nouveau dossier").font(semibold(16.0)));
            ui.add_space(10.0);
            let field = ui.add(egui::TextEdit::singleline(name).desired_width(f32::INFINITY));
            if !field.has_focus() && !field.lost_focus() {
                field.request_focus();
            }
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let ok = !name.trim().trim_matches('/').is_empty();
                if widgets::accent_button(ui, Icon::Check, "Créer", ok).clicked() || ok && ui.input(|i| i.key_pressed(Key::Enter)) {
                    choice = Some(true);
                }
                if labeled_button(ui, Icon::Cross, "Annuler", false).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    choice = Some(false);
                }
            });
        });
        let Some(go) = choice else { return };
        let name = self.new_folder.take().unwrap_or_default();
        if go
            && let (Ok(client), Some(bucket)) = (self.client.clone(), self.bucket.clone())
        {
            let key = format!("{}{}/", self.prefix, name.trim().trim_matches('/'));
            self.folder_rx = Some(self.ask(async move { client.create_folder(&bucket, &key).await.map_err(String::from) }));
        }
    }

    pub fn status(&self) -> (String, Color32) {
        // A failure shows in the view and in Tenet's messages, not in the bar.
        match self.connecting() {
            true => (format!("Connexion à {}…", self.account.summary()), theme::TEXT_DIM),
            false => (self.account.summary(), theme::TEXT_DIM),
        }
    }
}

// ── The account's dialog ────────────────────────────────────────────────────

/// Who speaks S3, the address where it does (`{}`: the region) and its usual region.
const PROVIDERS: [(&str, &str, &str); 5] = [
    ("AWS", "", "eu-west-3"),
    ("Scaleway", "https://s3.{}.scw.cloud", "fr-par"),
    ("OVH", "https://s3.{}.io.cloud.ovh.net", "gra"),
    ("Cloudflare R2", "https://<compte>.r2.cloudflarestorage.com", "auto"),
    ("Autre (MinIO…)", "http://127.0.0.1:9000", "us-east-1"),
];

pub(super) struct S3Dialog {
    draft: S3Account,
    secret: String,
    provider: usize,
    is_new: bool,
    error: Option<String>,
    testing: Option<Receiver<Result<String, String>>>,
    tested: Option<Result<String, String>>,
}

impl S3Dialog {
    pub fn new(draft: S3Account, is_new: bool) -> Self {
        let e = draft.endpoint.as_str();
        let provider = if e.is_empty() {
            0
        } else if e.contains(".scw.cloud") {
            1
        } else if e.contains(".cloud.ovh.") {
            2
        } else if e.contains(".r2.cloudflarestorage.com") {
            3
        } else {
            4
        };
        Self { draft, secret: String::new(), provider, is_new, error: None, testing: None, tested: None }
    }
}

impl App {
    pub(super) fn open_s3(&mut self, ctx: &egui::Context, id: &str) {
        if let Some(i) = self.s3.iter().position(|s| s.account.id == id) {
            self.s3_active = Some(i);
            return;
        }
        let Some(a) = self.config.s3.iter().find(|a| a.id == id).cloned() else { return };
        // As for the databases: the keyring first.
        if self.vault_rx.is_some() {
            if !self.waiting_vault.iter().any(|w| w == id) {
                self.waiting_vault.push(id.to_string());
            }
            return;
        }
        self.s3.push(S3Session::open(a, self.vault.as_ref(), ctx));
        self.s3_active = Some(self.s3.len() - 1);
    }

    pub(super) fn close_s3(&mut self, i: usize) {
        if i < self.s3.len() {
            self.s3.remove(i);
            self.s3_active = match self.s3_active {
                Some(a) if a == i => None,
                Some(a) if a > i => Some(a - 1),
                a => a,
            };
        }
    }

    pub(super) fn edit_s3(&mut self, id: &str) {
        if let Some(a) = self.config.s3.iter().find(|a| a.id == id).cloned() {
            self.s3_dialog = Some(S3Dialog::new(a, false));
        }
    }

    /// The dialog on a copy, secret key included.
    fn clone_s3(&mut self, id: &str) {
        if let Some(a) = self.config.s3.iter().find(|a| a.id == id) {
            let name = tenet_db::config::copy_name(&a.name, self.config.s3.iter().map(|a| a.name.as_str()));
            self.s3_dialog = Some(S3Dialog::new(S3Account { id: tenet_db::config::new_id(), name, ..a.clone() }, true));
        }
    }

    pub(super) fn new_s3(&mut self) {
        self.s3_dialog = Some(S3Dialog::new(S3Account::new("Nouveau stockage"), true));
    }

    /// The accounts and their buckets, under the databases in the tree.
    pub(super) fn s3_tree(&mut self, ui: &mut Ui, row_icons: &mut icons::Batch, filter: &str) {
        if self.config.s3.is_empty() {
            return;
        }
        let ctx = ui.ctx().clone();
        ui.add_space(4.0);
        ui.label(RichText::new("STOCKAGE S3").size(10.5).color(theme::FAINT));
        let (mut open, mut edit, mut clone, mut delete, mut bucket, mut fold) = (None, None, None, None, None, None);
        for a in &self.config.s3 {
            let at = self.s3.iter().position(|s| s.account.id == a.id);
            let active = at.is_some() && at == self.s3_active;
            let tint = super::storage_color(a);
            let resp = super::tree_row(ui, row_icons, 0, Icon::S3, &a.name, if at.is_some() { tint } else { theme::mix(tint, theme::PANEL, 0.35) }, active, at.is_some(), a.production.then_some("PROD"), &[]).on_hover_text(a.summary());
            if resp.clicked() {
                if active { fold = at } else { open = Some(a.id.clone()) }
            }
            resp.context_menu(|ui| {
                menu::width(ui, 240.0);
                if menu::item(ui, Icon::Plug, Tone::See, "Ouvrir", "") {
                    open = Some(a.id.clone());
                }
                if menu::item(ui, Icon::Sliders, Tone::Edit, "Modifier la connexion…", "") {
                    edit = Some(a.id.clone());
                }
                if menu::item(ui, Icon::Duplicate, Tone::Add, "Cloner la connexion…", "") {
                    clone = Some(a.id.clone());
                }
                menu::sep(ui);
                if menu::item(ui, Icon::Trash, Tone::Danger, "Retirer la connexion", "") {
                    delete = Some(a.id.clone());
                }
            });
            let Some(i) = at else { continue };
            let s = &self.s3[i];
            if s.folded && filter.is_empty() {
                continue;
            }
            for b in s.buckets.iter().filter(|b| filter.is_empty() || contains_ci(b, filter)) {
                let current = active && s.bucket.as_ref() == Some(b);
                if super::tree_row(ui, row_icons, 1, Icon::Folder, b, if current { theme::YELLOW } else { theme::TEXT_DIM }, current, true, None, &[]).clicked() {
                    bucket = Some((i, b.clone()));
                }
            }
        }
        if let Some(i) = fold {
            self.s3[i].folded = !self.s3[i].folded;
        }
        if let Some((i, b)) = bucket {
            self.s3_active = Some(i);
            self.s3[i].enter(Some(b), String::new());
        }
        if let Some(id) = open {
            self.open_s3(&ctx, &id);
        }
        if let Some(id) = edit {
            self.edit_s3(&id);
        }
        if let Some(id) = clone {
            self.clone_s3(&id);
        }
        if let Some(id) = delete {
            if let Some(i) = self.s3.iter().position(|s| s.account.id == id) {
                self.close_s3(i);
            }
            self.config.s3.retain(|a| a.id != id);
            self.save_config();
        }
    }

    pub(super) fn s3_account_dialog(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.s3_dialog else { return };
        let mut save = None;
        let mut test = false;
        if let Some(rx) = &d.testing
            && let Ok(r) = rx.try_recv()
        {
            d.testing = None;
            d.tested = Some(r);
        }
        egui::Modal::new(egui::Id::unique("s3-account")).frame(dialog_frame()).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new(if d.is_new { "Nouveau stockage S3" } else { "Modifier le stockage S3" }).font(semibold(17.0)));
            ui.add_space(10.0);
            let a = &mut d.draft;
            egui::Grid::new("s3-grid").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                let field = |ui: &mut Ui, label: &str, v: &mut String, hint: &str| {
                    field_label(ui, label);
                    let r = ui.add(egui::TextEdit::singleline(v).hint_text(hint).desired_width(380.0));
                    ui.end_row();
                    r
                };
                field(ui, "Nom", &mut a.name, "");
                field_label(ui, "Fournisseur");
                let mut chosen = false;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for (i, p) in PROVIDERS.iter().enumerate() {
                        if ui.selectable_label(d.provider == i, p.0).clicked() && d.provider != i {
                            d.provider = i;
                            chosen = true;
                        }
                    }
                });
                ui.end_row();
                let (_, address, region) = PROVIDERS[d.provider];
                if chosen {
                    a.region = region.into();
                }
                let moved = field(ui, "Région", &mut a.region, "").changed();
                if chosen || moved && address.contains("{}") {
                    a.endpoint = address.replace("{}", a.region.trim());
                }
                if d.provider != 0 {
                    field(ui, "Adresse", &mut a.endpoint, "https://…");
                }
                field(ui, "Clé d'accès", &mut a.access_key, "");
                field_label(ui, "Clé secrète");
                let hint = if a.secret.is_some() { "enregistrée (chiffrée) — laisser vide pour garder" } else { "" };
                ui.add(egui::TextEdit::singleline(&mut d.secret).password(true).hint_text(hint).desired_width(380.0));
                ui.end_row();
                field(ui, "Bucket", &mut a.bucket, "vide : tous ceux de la clé");
                field_label(ui, "Options");
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        checkbox(ui, &mut a.read_only, "Lecture seule");
                        checkbox(ui, &mut a.production, "Production (confirmer les écritures)");
                    });
                    checkbox(ui, &mut a.virtual_host, "Bucket dans le nom d'hôte (rarement utile)");
                });
                ui.end_row();
            });
            let outcome = match (&d.error, &d.tested) {
                (Some(e), _) | (None, Some(Err(e))) => Some((e, theme::ERROR)),
                (None, Some(Ok(t))) => Some((t, theme::GREEN)),
                _ => None,
            };
            if let Some((text, color)) = outcome {
                ui.add_space(8.0);
                ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if plain_button(ui, Icon::Plug, if d.testing.is_some() { "Test en cours…" } else { "Tester" }, d.testing.is_none()).clicked() {
                    test = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if labeled_button(ui, Icon::Save, "Enregistrer", true).clicked() {
                        save = Some(true);
                    }
                    if labeled_button(ui, Icon::Cross, "Annuler", false).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                        save = Some(false);
                    }
                });
            });
        });
        if test {
            let secret = match (d.secret.is_empty(), &d.draft.secret, &self.vault) {
                (false, ..) => Ok(d.secret.clone()),
                (true, Some(s), Some(v)) => v.unseal(s),
                _ => Err("Clé secrète manquante".into()),
            };
            d.error = None;
            d.tested = None;
            match secret.and_then(|s| Client::new(&d.draft, s)) {
                Ok(client) => {
                    let (tx, rx) = channel();
                    let (ctx, bucket) = (ctx.clone(), d.draft.bucket.trim().to_string());
                    s3::runtime().spawn(async move {
                        let started = Instant::now();
                        let r = if bucket.is_empty() { client.buckets().await.map(|b| format!("{} bucket(s) visibles", b.len())) } else { client.can_list(&bucket).await.map(|()| format!("bucket {bucket} lisible")) };
                        let _ = tx.send(match r {
                            Ok(t) => Ok(format!("Connexion réussie en {} · {t}", human_duration(started.elapsed()))),
                            Err(e) if bucket.is_empty() && e.code == "AccessDenied" => Err("Cette clé ne peut pas lister les buckets : indiquez le nom du bucket.".into()),
                            Err(e) => Err(e.to_string()),
                        });
                        ctx.request_repaint();
                    });
                    d.testing = Some(rx);
                }
                Err(e) => d.error = Some(e),
            }
        }
        match save {
            Some(false) => self.s3_dialog = None,
            Some(true) => {
                let mut a = d.draft.clone();
                for v in [&mut a.name, &mut a.endpoint, &mut a.region, &mut a.access_key, &mut a.bucket] {
                    *v = v.trim().to_string();
                }
                if a.endpoint.contains('<') {
                    d.error = Some("Remplacez <compte> par l'identifiant de votre compte dans l'adresse.".into());
                    return;
                }
                if let Err(e) = Client::new(&a, String::new()) {
                    d.error = Some(e);
                    return;
                }
                if !d.secret.is_empty() {
                    match &self.vault {
                        Some(v) => a.secret = Some(v.seal(d.secret.trim())),
                        None => {
                            d.error = Some("Trousseau indisponible : impossible de chiffrer la clé secrète.".into());
                            return;
                        }
                    }
                }
                let id = a.id.clone();
                match self.config.s3.iter_mut().find(|x| x.id == id) {
                    Some(old) => *old = a,
                    None => self.config.s3.push(a),
                }
                self.s3_dialog = None;
                self.save_config();
                if let Some(i) = self.s3.iter().position(|s| s.account.id == id) {
                    self.close_s3(i);
                }
                self.open_s3(ctx, &id);
            }
            None => {}
        }
    }
}

#[cfg(test)]
#[path = "s3_view_tests.rs"]
mod tests;
