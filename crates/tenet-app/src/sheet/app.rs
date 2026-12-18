//! Un onglet de données : un fichier (tableau ou gros texte) lu par le moteur, sa grille, les
//! outils ouverts dessus, l'enregistrement, l'annulation, les actions que la grille demande et
//! les dialogues de l'onglet. Ce que l'onglet demande à Tenet (ouvrir un autre fichier) passe
//! par `requests`.

use crate::i18n::{t, tr};
use crate::sheet::grid::{self, Action};
use crate::sheet::job::Job;
use crate::sheet::tab::Tab;
use crate::sheet::theme::{self, Metrics, Palette};
use crate::sheet::tools::{self, Cmd, Cx, Tool};
use egui::{Key, KeyboardShortcut, Modifiers, RichText};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use tenet_grid_engine::RowId;
use tenet_grid_engine::base::OpenOptions;
use tenet_grid_engine::save::{self, SaveError, SaveOptions};

/// Libère `x` dans un fil à part : la dernière référence à un gros fichier fermé ou relu
/// (des centaines de Mo démappés, son index libéré) ne coûte rien au fil de l'interface.
pub fn drop_later<T: Send + 'static>(x: T) {
    static TX: std::sync::Mutex<Option<std::sync::mpsc::Sender<Box<dyn Send>>>> = std::sync::Mutex::new(None);
    let mut tx = TX.lock().unwrap_or_else(|e| e.into_inner());
    let tx = tx.get_or_insert_with(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn Send>>();
        let _ = std::thread::Builder::new().name("tenet-grid-drop".into()).spawn(move || {
            for x in rx {
                drop(x)
            }
        });
        tx
    });
    let _ = tx.send(Box::new(x));
}

pub enum Dialog {
    GoTo(String),
    Rename { col: usize, text: String },
    /// A column inserted at `at` once named (as the web's prompt).
    InsertColumn { at: usize, text: String },
    Message(String),
    ReplaceChanged,
    /// Another program changed the file, cut it short or removed it, seen while open.
    OnDisk(OnDisk),
    /// Saving in the file's own single-byte encoding would write `n` cells' characters
    /// (the first `c`) as "?"; `force`: overwrite a file changed on disk.
    Lossy { what: tools::export::Lossy, force: bool },
    /// Read the file again in another encoding or with another delimiter, losing its edits.
    Reread { enc: crate::sheet::tab::Choice<tenet_grid_engine::Enc>, delim: crate::sheet::tab::Choice<u8> },
    /// A deletion asked about first: its question, its button, then the action (taken on OK).
    Confirm { title: String, sub: String, ok: String, then: Option<Action> },
    Shortcuts,
}

/// What another program did to an open file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OnDisk {
    Changed,
    /// Truncated under the map: the bytes past its new end read as zeros (mapguard).
    Cut,
    Gone,
}

/// Les fichiers ouverts dans les onglets de données : (onglet, chemin, nom), pour qu'un outil
/// qui écrit un fichier refuse celui qu'un autre onglet tient (il ne lui correspondrait plus).
static OPEN: std::sync::Mutex<Vec<(u64, PathBuf, String)>> = std::sync::Mutex::new(Vec::new());

/// Le nom de l'onglet autre que `uid` qui tient `path`, s'il y en a un.
pub fn open_elsewhere(path: &std::path::Path, uid: u64) -> Option<String> {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    OPEN.lock().ok()?.iter().find(|(u, p, _)| *u != uid && *p == canon).map(|x| x.2.clone())
}

/// Ce que chaque modification annoncée a fait, par (onglet, version) : Annuler et Rétablir le
/// redisent, la revue des modifications le liste.
pub mod edit_what {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static WHAT: Mutex<Option<HashMap<(u64, u64), String>>> = Mutex::new(None);

    pub fn note(key: (u64, u64), what: String) {
        if let Ok(mut m) = WHAT.lock() {
            m.get_or_insert_with(HashMap::new).insert(key, what);
        }
    }

    pub fn get(key: (u64, u64)) -> Option<String> {
        WHAT.lock().ok()?.as_ref()?.get(&key).cloned()
    }
}

struct Saving {
    version: u64,
    job: Job<Result<Saved, SaveFail>>,
    path: PathBuf,
    same_file: bool,
    force: bool,
    /// Written in this encoding, not the file's.
    to: Option<tenet_grid_engine::Enc>,
}

impl<X> crate::sheet::job::Failed for Result<X, SaveFail> {
    fn failed(msg: &str) -> Self {
        Err(SaveFail::Save(SaveError::Io(std::io::Error::other(msg.to_string()))))
    }
}

/// What a save wrote: the file's stamp and sample (`base::file_sample`), the file as read
/// again (when the save could tell its index), the rows' new ids (`tab::renumbering`).
type Saved = (tenet_grid_engine::Stamp, Option<u64>, Option<crate::sheet::tab::Ready>, Option<Arc<Vec<u32>>>);

/// The stamps the file is known to have from us: (its stamp as read, the one we wrote or
/// found again on our content, the sample of that content).
type Written = (Option<tenet_grid_engine::Stamp>, tenet_grid_engine::Stamp, Option<u64>);

/// Why a save wrote nothing.
enum SaveFail {
    Save(SaveError),
    /// Edits hold characters the file's single-byte encoding cannot write: (cells, the first).
    Lossy(tools::export::Lossy),
}

pub struct Toast {
    pub text: String,
    pub until: f64,
    /// Its own: the animations follow it while its time is pushed back (hovered).
    pub id: u64,
    /// The edit it tells about, still undoable from it: (tab, table version).
    pub undo: Option<(u64, u64)>,
}

impl Toast {
    pub fn new(text: String, until: f64) -> Toast {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Toast { text, until, id: N.fetch_add(1, std::sync::atomic::Ordering::Relaxed), undo: None }
    }
}

/// Ce que l'onglet demande à Tenet.
pub enum Request {
    /// Ouvrir ce fichier dans un onglet (ou y aller s'il l'est déjà).
    Open(PathBuf),
}

pub struct Sheet {
    pub tab: Tab,
    pub p: &'static Palette,
    pub m: Metrics,
    pub dialog: Option<Dialog>,
    saving: Option<Saving>,
    /// A big selection being copied (its text built off the UI thread).
    copying: Option<Job<Option<tenet_grid_engine::edit::clipboard::Copied>>>,
    pub toasts: Vec<Toast>,
    /// The table's version at the end of the last frame: a toast following an edit made
    /// since offers to undo it.
    seen: (u64, u64),
    /// The file's stamp before a save of ours and the one it wrote: while the table still
    /// stands on that older read, the file on disk is expected to be ours.
    written: Option<Written>,
    /// A look at whether a file whose stamp changed still holds our content (`Stamp::holds`):
    /// (the stamp found, the job: the sample if it does).
    disk_job: Option<(tenet_grid_engine::Stamp, Job<Option<u64>>)>,
    /// The change on disk already told about (not asked again for the same).
    told: Option<Option<tenet_grid_engine::Stamp>>,
    /// When the file was last looked at, and the cuts counted then (mapguard).
    disk_at: f64,
    cuts_seen: usize,
    /// Tools open on the tab.
    pub tools: Vec<Box<dyn Tool>>,
    pending: Vec<Cmd>,
    /// A row to go to once the view is computed again (its filters just cleared).
    pending_goto: Option<RowId>,
    /// A field had the keyboard last frame: an Escape now was its own (egui drops the focus
    /// before the frame runs), not the grid's.
    focus_last: bool,
    /// A line for the status bar, after the file's name: (text, when).
    pub status: Option<(String, f64)>,
    /// Commands to run after the grid's actions.
    deferred: Vec<Box<dyn FnOnce(&mut Cx)>>,
    /// Ce que l'onglet demande à Tenet, relevé après chaque image.
    pub requests: Vec<Request>,
    /// Un gros fichier texte ouvert ici plutôt que dans l'éditeur : l'analyse est désactivée.
    pub big_text: bool,
    /// Au-delà de `sheet::BIG_FILE` (un gros texte, ou un gros tableau) : la barre d'état le dit.
    pub big: bool,
    /// Une ligne où aller (ouvert depuis un résultat de recherche) dès que le fichier est lu.
    pending_line: Option<usize>,
    /// Fermer l'onglet une fois enregistré (Tenet enregistre ce qu'on ferme, comme IntelliJ).
    close_when_saved: bool,
    /// Passer en mode Texte (true) une fois enregistré, plutôt que fermer : Tenet le relève
    /// avec `closable`.
    pub mode_after_save: Option<bool>,
}

/// Les commandes de Tenet que l'onglet de données reprend à son compte.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Save,
    SaveAs,
    Undo,
    Redo,
    Find,
    GoTo,
    /// Les raccourcis clavier de la grille (F1).
    Shortcuts,
}

impl Drop for Sheet {
    fn drop(&mut self) {
        let uid = self.tab.uid;
        if let Ok(mut o) = OPEN.lock() {
            o.retain(|x| x.0 != uid);
        }
        tools::lookup::unpublish(uid);
        // Le fichier mappé et son index sont libérés hors du fil de l'interface.
        drop_later(self.tab.table.take());
    }
}

impl Sheet {
    /// Ouvre `path` : un tableau (CSV, TSV…), un classeur ou une base convertis d'abord en CSV
    /// à côté (`tools::import`), ou, `text`, un fichier lu ligne à ligne (texte brut).
    pub fn open(path: PathBuf, text: bool, ctx: &egui::Context) -> Sheet {
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let mut tools: Vec<Box<dyn Tool>> = Vec::new();
        let tab = if !text && tenet_grid_engine::convert::import_format(&path).is_some() {
            // Un classeur, une base, du JSON ou du Parquet : converti en CSV à côté d'abord.
            if let Some(t) = tools::import::open(path.clone()) {
                tools.push(t);
            }
            let mut t = Tab::blank();
            t.name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            t
        } else {
            Tab::open_with(path.clone(), open_options(&path, text), None, ctx)
        };
        let s = Sheet {
            tab,
            p: theme::palette(),
            m: Metrics::default(),
            dialog: None,
            saving: None,
            copying: None,
            toasts: Vec::new(),
            seen: (0, 0),
            written: None,
            disk_job: None,
            told: None,
            disk_at: 0.0,
            cuts_seen: 0,
            tools,
            pending: Vec::new(),
            pending_goto: None,
            focus_last: false,
            status: None,
            deferred: Vec::new(),
            requests: Vec::new(),
            big_text: text,
            big: text || crate::sheet::is_big(&path),
            pending_line: None,
            close_when_saved: false,
            mode_after_save: None,
        };
        s.note_open();
        s
    }

    pub fn path(&self) -> Option<&std::path::Path> {
        self.tab.path.as_deref()
    }

    pub fn title(&self) -> String {
        self.tab.name.clone()
    }

    /// Une commande de Tenet (menu, palette) sur l'onglet.
    pub fn command(&mut self, c: Command, ctx: &egui::Context) {
        match c {
            // Enregistrer ouvre le formulaire (nom, format, séparateur, encodage, BOM, lignes
            // affichées) : « Enregistrer » y écrit le fichier à sa place quand rien ne change.
            Command::Save | Command::SaveAs => self.save_as(ctx),
            Command::Undo => self.undo(false, ctx),
            Command::Redo => self.undo(true, ctx),
            Command::Find => {
                if tools::has_table(&self.tab) {
                    self.run_command(tools::find::open, ctx);
                }
            }
            Command::GoTo => self.dialog = Some(Dialog::GoTo(String::new())),
            Command::Shortcuts => self.dialog = Some(Dialog::Shortcuts),
        }
    }

    /// Va à la ligne `line` (0 : la première) dès que le fichier est lu : celle du fichier pour
    /// un texte, l'enregistrement pour un tableau.
    pub fn go_to_line(&mut self, line: usize) {
        self.pending_line = Some(line);
    }

    /// Fermer l'onglet : `true` s'il peut l'être tout de suite ; sinon ses modifications
    /// s'enregistrent, et `closable` le dira une fois fait.
    pub fn close(&mut self, ctx: &egui::Context) -> bool {
        if !self.dirty() && self.saving.is_none() {
            return true;
        }
        if self.tab.path.is_none() {
            return !self.dirty();
        }
        self.close_when_saved = true;
        if self.saving.is_none() {
            self.save(None, false, ctx);
        }
        false
    }

    /// L'enregistrement demandé par `close` est fini et a réussi. Raté : la fermeture est
    /// abandonnée (le message de l'échec reste à l'écran).
    pub fn closable(&mut self) -> bool {
        if !self.close_when_saved || self.saving.is_some() {
            return false;
        }
        self.close_when_saved = false;
        if self.dirty() {
            self.mode_after_save = None;
        }
        !self.dirty()
    }

    /// Passer à l'autre mode (Texte : l'éditeur de Tenet ; sinon le tableau) : `true` si c'est
    /// possible tout de suite. Des modifications : elles s'enregistrent d'abord, comme à la
    /// fermeture, et Tenet fait le passage une fois l'enregistrement réussi.
    pub fn switch_mode(&mut self, to_text: bool, ctx: &egui::Context) -> bool {
        if self.close(ctx) {
            return true;
        }
        if self.close_when_saved {
            self.mode_after_save = Some(to_text);
        }
        false
    }

    /// Le numéro (à partir de 0) de la ligne du fichier où est le curseur, à peu près : celle
    /// de son enregistrement (la ligne des titres compte : c'est la ligne 0 ; une valeur sur
    /// plusieurs lignes décale la suite).
    pub fn cursor_line(&self) -> Option<usize> {
        let c = self.tab.grid.cursor?;
        (c.row < self.tab.shown()).then(|| self.tab.shown_id(c.row) as usize)
    }

    /// En quittant : les modifications écrites sur place, tout de suite (rien n'est perdu).
    pub fn save_on_exit(&mut self) {
        let t = &mut self.tab;
        if !t.dirty() || t.partial() {
            return;
        }
        let (Some(table), Some(path)) = (&t.table, t.path.clone()) else { return };
        let expect = expected(&self.written, t);
        let _ = save::save_indexed(&table.st, &path, &SaveOptions::default(), expect, &mut t.backed_up);
    }

    pub fn dirty(&self) -> bool {
        self.tab.dirty()
    }

    /// Un travail en cours (lecture, vue, enregistrement) : l'onglet se redessine pour le suivre.
    pub fn busy(&self) -> bool {
        self.tab.busy() || self.saving.is_some()
    }

    pub fn toast(&mut self, msg: impl Into<String>, ctx: &egui::Context) {
        let mut t = Toast::new(msg.into(), ctx.input(|i| i.time) + 5.0);
        let now = self.version_now();
        if now.0 == self.seen.0 && now.1 != self.seen.1 && self.tab.table.as_ref().is_some_and(|t| t.can_undo()) {
            t.undo = Some(now);
            // "Row 3 moved to 7 — not written yet…": what the edit did, for Undo's line.
            let what = t.text.split(" — ").next().unwrap_or(&t.text).trim_end_matches('.').to_string();
            edit_what::note(now, what);
        }
        self.toasts.push(t);
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    pub fn saving(&self) -> bool {
        self.saving.is_some()
    }

    pub fn save(&mut self, as_path: Option<PathBuf>, force: bool, ctx: &egui::Context) {
        // Save in place with nothing pending: nothing to write (as the web's).
        if as_path.is_none() && !force && self.tab.path.is_some() && self.tab.table.is_some() && !self.tab.dirty() {
            self.status = Some((t("Rien à enregistrer.").into(), ctx.input(|i| i.time)));
            return;
        }
        self.save_checked(as_path, force, false, None, ctx);
    }

    /// `save`; `lossy_ok`: characters the encoding cannot hold were already accepted as "?";
    /// `to`: written in this encoding, with its BOM, not the file's.
    fn save_checked(&mut self, as_path: Option<PathBuf>, force: bool, lossy_ok: bool, to: Option<tenet_grid_engine::Enc>, ctx: &egui::Context) {
        if self.saving.is_some() {
            return;
        }
        // Over a file another tab holds: refused (that tab would no longer match its file).
        if let Some(p) = &as_path {
            self.note_open();
            if let Some(o) = open_elsewhere(p, self.tab.uid) {
                self.dialog = Some(Dialog::Message(tr!("{} est ouvert dans un autre onglet — fermez-le d'abord.", o)));
                return;
            }
        }
        let tab = &mut self.tab;
        if tab.partial() {
            self.status = Some((t("Le fichier est encore en lecture : enregistrez une fois qu'il est lu en entier.").into(), ctx.input(|i| i.time)));
            return;
        }
        let Some(table) = &tab.table else { return };
        let Some(path) = as_path.or_else(|| tab.path.clone()) else {
            self.save_as(ctx);
            return;
        };
        let st = table.st.clone();
        let version = table.version();
        let same_file = Some(&path) == tab.path.as_ref();
        let expect = if force || !same_file { None } else { expected(&self.written, tab) };
        let mut backed = if same_file { tab.backed_up } else { true };
        // An edit beyond what the encoding holds is said before it is written as "?" (rows
        // untouched since reading need no look).
        let check = !lossy_ok && tab.dirty() && st.base.enc.limited();
        let opts = SaveOptions { enc: to, bom: to.map(|_| true), ..Default::default() };
        let p2 = path.clone();
        let job = Job::spawn(ctx, move |cancel, _| {
            if check && let Some(l) = tools::export::unencodable(&st, st.base.enc, None, cancel).filter(|l| l.chars > 0) {
                return Err(SaveFail::Lossy(l));
            }
            // The saved file's index comes from the save itself: nothing is read again.
            save::save_indexed(&st, &p2, &opts, expect, &mut backed)
                .map(|(stamp, b)| (stamp, tenet_grid_engine::base::file_sample(&p2, stamp.len), b.map(|b| crate::sheet::tab::Ready::saved(&st, b)), crate::sheet::tab::renumbering(&st)))
                .map_err(SaveFail::Save)
        });
        self.saving = Some(Saving { version, job, path, same_file, force, to });
    }

    /// Another program changed the open file, cut it short or removed it: told once per
    /// change, with Reload. Looked at when the window comes back to the front, and at most
    /// every 2 s while it is used — never by waking an idle window.
    fn check_disk(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let back = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(true))));
        let used = ctx.input(|i| !i.events.is_empty() || i.pointer.any_pressed());
        let cuts = tenet_grid_engine::mapguard::cuts();
        if !(back || cuts != self.cuts_seen || (used && now - self.disk_at > 2.0)) {
            return;
        }
        // A file cut short is told even over "changed on disk" (it was that change, seen first).
        let open = !matches!(self.dialog, None | Some(Dialog::OnDisk(OnDisk::Changed)));
        if open || self.saving.is_some() {
            return;
        }
        self.disk_at = now;
        self.cuts_seen = cuts;
        let t = &self.tab;
        if t.st().is_some_and(|st| st.base.cut_short()) && !matches!(self.told, Some(None)) {
            self.told = Some(None);
            self.dialog = Some(Dialog::OnDisk(OnDisk::Cut));
            return;
        }
        if self.dialog.is_some() {
            return;
        }
        let Some(path) = &t.path else { return };
        if t.table.is_none() || t.busy() {
            return;
        }
        let Some(want) = expected(&self.written, t) else { return };
        let on_disk = tenet_grid_engine::Stamp::of(path);
        if on_disk == Some(want.stamp) {
            self.told = None;
            return;
        }
        if self.told.is_some_and(|s| s == on_disk) {
            return;
        }
        // Another stamp, the same size: a sync client rewriting our own save, perhaps — the
        // content says (read in the background, as the web app's fingerprint).
        if let Some(now) = on_disk.filter(|n| n.len == want.stamp.len) {
            if self.disk_job.as_ref().is_some_and(|(s, _)| *s == now) {
                return;
            }
            let (base, path) = (t.st().unwrap().base.clone(), path.clone());
            self.disk_job = Some((
                now,
                Job::spawn(ctx, move |_, _| {
                    let sample = want.sample.or_else(|| (base.stamp == Some(want.stamp)).then(|| base.sample()).flatten())?;
                    want.stamp.holds(&now, &path, || Some(sample)).then_some(sample)
                }),
            ));
            return;
        }
        self.told = Some(on_disk);
        self.dialog = Some(Dialog::OnDisk(if on_disk.is_none() { OnDisk::Gone } else { OnDisk::Changed }));
    }

    /// The answer of `disk_job`: our content under another stamp is taken as ours (expected from
    /// now on); another content is told, as any change.
    fn poll_disk_job(&mut self) {
        let Some(r) = self.disk_job.as_mut().and_then(|j| j.1.poll()) else { return };
        let (now, _) = self.disk_job.take().unwrap();
        let read = self.tab.st().and_then(|st| st.base.stamp);
        match r {
            Some(sample) => self.written = Some((read, now, Some(sample))),
            None if self.dialog.is_none() => {
                self.told = Some(Some(now));
                self.dialog = Some(Dialog::OnDisk(OnDisk::Changed));
            }
            None => {}
        }
    }

    /// Reads the file again, its edits dropped (filters and sort stay).
    pub fn reload(&mut self, ctx: &egui::Context) {
        let tab = &mut self.tab;
        tab.table = None;
        tab.marks = Default::default();
        tab.reload(ctx);
        self.written = None;
        self.told = None;
    }

    fn poll_save(&mut self, ctx: &egui::Context) {
        let Some(r) = self.saving.as_mut().and_then(|s| s.job.poll()) else { return };
        let s = self.saving.take().unwrap();
        match r {
            Ok((stamp, sample, ready, renumber)) => {
                let mut msg = tr!("Enregistré : {}", s.path.display());
                let tab = &mut self.tab;
                // As the web's: in place, how many rows, and the backup the first save keeps.
                if s.same_file {
                    let rows = tab.st().map_or(0, |st| st.len());
                    msg = if tab.backed_up { tr!("Enregistré sur place — {} lignes écrites", grid::fmt_int(rows)) } else { tr!("Enregistré sur place — {} lignes écrites · l'original est gardé en .bak daté à côté", grid::fmt_int(rows)) };
                }
                if let Some(t) = &mut tab.table {
                    t.mark_saved_at(s.version);
                }
                // The file is ours now, even while the table stands on the read before
                // (edits made during the save keep it): no "changed on disk" for it.
                self.written = Some((tab.st().and_then(|st| st.base.stamp), stamp, sample));
                self.told = None;
                // Its .bak is made: later saves this session overwrite without another.
                if s.same_file {
                    tab.backed_up = true;
                }
                // Written in another encoding: the next read must agree.
                if let Some(e) = s.to {
                    tab.open_opts.enc = Some(e);
                }
                let renamed = tab.path.as_ref() != Some(&s.path);
                tab.path = Some(s.path.clone());
                tab.name = s.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                // The file on disk is the new reference: read it again (filters and sort stay);
                // the rows a tool showed or marked follow their new ids.
                if !tab.dirty() || renamed {
                    tab.renumber = renumber;
                }
                match ready {
                    Some(r) if !tab.dirty() => tab.adopt(r, ctx, &self.m),
                    _ if !tab.dirty() || renamed => tab.reload(ctx),
                    _ => {}
                }
                self.note_open();
                self.toast(msg, ctx);
            }
            Err(SaveFail::Save(SaveError::Changed)) => self.dialog = Some(Dialog::ReplaceChanged),
            Err(SaveFail::Save(e)) => self.dialog = Some(Dialog::Message(tr!("Impossible d'écrire « {} » : {}. Le fichier d'origine est intact.", s.path.display(), e))),
            Err(SaveFail::Lossy(what)) => self.dialog = Some(Dialog::Lossy { what, force: s.force }),
        }
    }

    /// The save dialog (name, format, encoding, the rows shown only): tools::export.
    pub fn save_as(&mut self, ctx: &egui::Context) {
        if self.tab.table.is_none() {
            return;
        }
        if self.tab.partial() {
            self.status = Some((t("Le fichier est encore en lecture : enregistrez une fois qu'il est lu en entier.").into(), ctx.input(|i| i.time)));
            return;
        }
        let tool = tools::export::save_as(&self.tab);
        self.open_tool(tool);
    }

    pub fn open_tool(&mut self, tool: Box<dyn Tool>) {
        if let Some(k) = tool.single() {
            self.tools.retain(|t| t.single() != Some(k));
        }
        self.tools.push(tool);
    }

    /// Runs a command of the menu on the tab.
    pub fn run_command(&mut self, run: fn(&mut Cx), ctx: &egui::Context) {
        self.run_with(Box::new(run), ctx);
    }

    /// Note le fichier que tient l'onglet (`open_elsewhere`).
    fn note_open(&self) {
        if let Ok(mut o) = OPEN.lock() {
            o.retain(|x| x.0 != self.tab.uid);
            if let Some(p) = &self.tab.path {
                o.push((self.tab.uid, p.clone(), self.tab.name.clone()));
            }
        }
    }

    fn run_with(&mut self, run: Box<dyn FnOnce(&mut Cx)>, ctx: &egui::Context) {
        self.note_open();
        let mut out = Vec::new();
        run(&mut Cx { ctx, tab: &mut self.tab, p: self.p, m: &self.m, out: &mut out });
        self.pending.extend(out);
    }

    pub fn apply(&mut self, actions: Vec<Action>, ctx: &egui::Context) {
        let m = self.m.clone();
        let mut deferred = Vec::new();
        let tab = &mut self.tab;
        for a in actions {
            let Some(table) = &mut tab.table else { return };
            // Deletions are asked about first (several rows, any column), as in the web.
            let (a, sure) = match a {
                Action::Sure(a) => (*a, true),
                a => (a, false),
            };
            let a = match a {
                Action::DeleteRows(ids) if !sure && ids.len() > 1 => {
                    let n = grid::fmt_int(ids.len());
                    self.dialog = Some(Dialog::Confirm { title: tr!("Supprimer les {} lignes sélectionnées ?", n), sub: t("Ctrl+Z les ramène.").into(), ok: tr!("Supprimer {} lignes", n), then: Some(Action::DeleteRows(ids)) });
                    return;
                }
                Action::DeleteColumns(mut cols) if !sure => {
                    // A selection spanning several columns, this one among them: they all go.
                    if let (&[c], Some((_, cs))) = (cols.as_slice(), tab.grid.range())
                        && cs.contains(&c)
                        && cs.end() > cs.start()
                    {
                        cols = cs.filter(|k| !tab.grid.hidden.contains(k)).collect();
                    }
                    let heads = table.st.headers();
                    let names: Vec<String> = cols.iter().take(8).map(|&c| tr!("« {} »", heads.get(c).map_or("", |s| s.as_str()))).collect();
                    let (title, ok) = if cols.len() == 1 { (tr!("Supprimer définitivement la colonne {} ?", names[0]), t("Supprimer la colonne").to_string()) } else { (tr!("Supprimer les {} colonnes sélectionnées ?", cols.len()), tr!("Supprimer {} colonnes", cols.len())) };
                    let sub = if cols.len() == 1 {
                        t("Ses valeurs partent avec elle ; Ctrl+Z la ramène.").into()
                    } else if cols.len() > 8 {
                        tr!("{} et {} autres. Ctrl+Z les ramène.", names.join(", "), cols.len() - 8)
                    } else {
                        tr!("{}. Ctrl+Z les ramène.", names.join(", "))
                    };
                    self.dialog = Some(Dialog::Confirm { title, sub, ok, then: Some(Action::DeleteColumns(cols)) });
                    return;
                }
                a => a,
            };
            match a {
                Action::SetCells(ch) => {
                    // One cell typed: no toast (one per keystroke would be noise); a block says what it did.
                    if ch.len() > 1 {
                        let n = grid::fmt_int(ch.len());
                        self.pending.push(Cmd::Toast(if ch.iter().all(|c| c.2.is_empty()) { tr!("{} cellules vidées", n) } else { tr!("{} cellules modifiées", n) }));
                    }
                    if let Some(c) = crate::sheet::tools::fill_example::typed(tab, &ch, ctx) {
                        self.pending.push(c);
                    }
                    tab.apply_changes(&ch, ctx);
                }
                Action::Patch { patch, pasted } => {
                    let n = patch.cells();
                    let fmt = tenet_grid_engine::edit::fmt_int;
                    // As the changes it stands for would say it (a paste's line, a block's count).
                    let msg = if pasted {
                        Some(if n == 0 { t("Rien n'a changé.").to_string() } else { tr!("{} cellules collées — pas encore écrites, utilisez Enregistrer.", fmt(n)) })
                    } else {
                        (n > 1).then(|| if patch.blank() { tr!("{} cellules vidées", grid::fmt_int(n)) } else { tr!("{} cellules modifiées", grid::fmt_int(n)) })
                    };
                    if let Some(m) = msg {
                        self.pending.push(Cmd::Toast(m));
                    }
                    if !patch.is_empty() {
                        tab.apply_patch(patch, ctx);
                    }
                }
                Action::Sort(s) => {
                    // Said as the web's: by what, which way, read as what.
                    let heads = table.st.headers();
                    let kind = |c: usize| match tab.kinds.get(c) {
                        Some(tenet_grid_engine::view::Kind::Number) => t("nombres"),
                        Some(tenet_grid_engine::view::Kind::Date) => t("dates"),
                        _ => t("texte"),
                    };
                    let keys: Vec<String> = s.iter().map(|k| format!("{} {} ({})", heads.get(k.col).map_or("", |h| h.as_str()), if k.desc { "↓" } else { "↑" }, kind(k.col))).collect();
                    let line = if keys.is_empty() { t("Tri retiré : les lignes dans l'ordre du fichier.").to_string() } else { tr!("Trié par {} — la vue seulement : Enregistrer garde l'ordre du fichier (Lignes › Écrire l'ordre trié dans le fichier).", keys.join(format!(", {} ", t("puis")).as_str())) };
                    self.status = Some((line, ctx.input(|i| i.time)));
                    tab.sort = s;
                    tab.refresh(ctx);
                }
                Action::MoveRow { id, target, after } => {
                    let before = tab.table.as_ref().map(|t| t.version());
                    let view = tab.col_view();
                    let moved = tab.table.as_mut().and_then(|t| t.move_row(id, target, after));
                    if let Some((from, to)) = moved {
                        // A sort would put it back: the order is now the file's; Undo brings it back.
                        let sorted = !tab.sort.is_empty();
                        if let Some(v) = before.filter(|_| sorted) {
                            tab.keep_col_view(v, view);
                        }
                        tab.sort.clear();
                        if sorted {
                            let after = tab.col_view();
                            if let Some(v) = tab.table.as_ref().map(|t| t.version()) {
                                tab.keep_col_view(v, after);
                            }
                        }
                        // The same rows and columns: the kinds stand; the view follows the new
                        // order (filtered or sorted), else it is the file's order already.
                        tab.after_edit(false, ctx);
                        if sorted || tab.narrowed() {
                            tab.refresh(ctx);
                        }
                        // The row selected where it landed (under a filter its place is the view's to say).
                        if !tab.filtered() {
                            let last = tab.table.as_ref().map_or(0, |t| t.st.ncols.saturating_sub(1));
                            tab.grid.anchor = Some(grid::Cell { row: to, col: 0 });
                            tab.grid.cursor = Some(grid::Cell { row: to, col: last });
                        }
                        let (from, to) = (grid::fmt_int(from + 1), grid::fmt_int(to + 1));
                        self.pending.push(Cmd::Toast(if sorted { tr!("Ligne {} déplacée en {} (le tri est retiré) — pas encore écrite, utilisez Enregistrer.", from, to) } else { tr!("Ligne {} déplacée en {} — pas encore écrite, utilisez Enregistrer.", from, to) }));
                    }
                }
                Action::InsertRows { before, count } => {
                    self.pending.push(Cmd::Toast(if count == 1 { t("Ligne insérée").into() } else { tr!("{} lignes insérées", grid::fmt_int(count)) }));
                    // Before the row shown at `before`, in file order.
                    let len = table.st.len();
                    // Unfiltered and unsorted, the row shown at `before` is the file's: no look for it.
                    let pos = if tab.view.is_none() {
                        before.min(len)
                    } else if before < tab.shown() {
                        file_pos(tab, tab.shown_id(before))
                    } else {
                        len
                    };
                    let ids = tab.table.as_mut().unwrap().insert_rows(pos, count);
                    if let Some(v) = &mut tab.view {
                        *v = Arc::new(tenet_grid_engine::table::splice_ids(v, before, &ids));
                    }
                    tab.generation += 1;
                }
                Action::DeleteRows(ids) => {
                    self.pending.push(Cmd::Toast(if ids.len() == 1 { t("Ligne supprimée").into() } else { tr!("{} lignes supprimées", grid::fmt_int(ids.len())) }));
                    let mask = tenet_grid_engine::table::RowMask::new(ids.iter().copied());
                    if !ids.is_empty() {
                        table.delete_mask(&mask);
                    }
                    // The view without them: one pass, a bit per row (a view of millions).
                    if let Some(v) = &mut tab.view {
                        *v = Arc::new(v.iter().copied().filter(|&id| !mask.contains(id)).collect());
                    }
                    tab.grid.anchor = tab.grid.cursor;
                    tab.grid.clamp(tab.shown());
                    if tab.grid.mark.is_some_and(|id| mask.contains(id)) {
                        tab.grid.mark = None;
                    }
                    tab.generation += 1;
                }
                Action::InsertColumn(at) if !sure => {
                    self.dialog = Some(Dialog::InsertColumn { at, text: t("Nouvelle_colonne").into() });
                    return;
                }
                Action::InsertColumn(at) => {
                    let name = tab.new_col_name.take().unwrap_or_else(|| format!("Column {}", at + 1));
                    self.pending.push(Cmd::Toast(tr!("Colonne « {} » insérée", name)));
                    let old_n = table.st.ncols;
                    table.insert_column(at, &name);
                    tools::edit_kit::remap_columns(tab, old_n, |c| Some(tools::edit_kit::after_insert(at, 1, c)), ctx);
                }
                Action::DeleteColumns(cols) => {
                    let heads = table.st.headers();
                    self.pending.push(Cmd::Toast(match cols.as_slice() {
                        [c] => tr!("Colonne « {} » supprimée", heads.get(*c).map_or("", |s| s.as_str())),
                        _ => tr!("{} colonnes supprimées", cols.len()),
                    }));
                    let old_n = table.st.ncols;
                    table.delete_columns(&cols);
                    tools::edit_kit::remap_columns(tab, old_n, |c| tools::edit_kit::after_delete(&cols, c), ctx);
                }
                Action::GoToRow { id, clear } => {
                    if clear {
                        tools::rows::clear_filters(tab);
                        tab.refresh(ctx);
                        self.pending_goto = Some(id);
                    } else {
                        select_id(tab, id);
                    }
                }
                Action::RenameColumn(col) => {
                    let text = table.st.headers().get(col).cloned().unwrap_or_default();
                    self.dialog = Some(Dialog::Rename { col, text });
                    return;
                }
                // A value filter on the exact text, as the web's (not the column box: Invert
                // leaves it alone, case and accents count).
                Action::FilterValue { col, value, keep } => {
                    let head = table.st.headers().get(col).cloned().unwrap_or_default();
                    let shown = if value.is_empty() { t("(vide)").to_string() } else { value.clone() };
                    if keep {
                        tab.keep_values(col, Some(tenet_grid_engine::view::Keeps::Values(Arc::new([value].into_iter().collect()))), ctx);
                    } else {
                        let mut set: std::collections::HashSet<String> = tab.filter.hidden.iter().find(|(hc, _)| *hc == col).map(|(_, s)| (**s).clone()).unwrap_or_default();
                        set.insert(value);
                        tab.hide_values(col, set, ctx);
                    }
                    let line = if keep {
                        tr!("{} : seulement « {} » — le panneau de la colonne ou Effacer tous les filtres les ramène.", head, shown)
                    } else {
                        tr!("{} : sans « {} » — le panneau de la colonne ou Effacer tous les filtres les ramène.", head, shown)
                    };
                    self.status = Some((line, ctx.input(|i| i.time)));
                }
                Action::Copy => match copy_selection(tab, ctx) {
                    Ok(c) => self.pending.push(Cmd::Toast(copied(&c))),
                    Err(job) => self.copying = job,
                },
                Action::Paste(text) => {
                    if let Some(msg) = tools::rows::paste(tab, &text, ctx) {
                        self.pending.push(Cmd::Toast(msg));
                    }
                }
                Action::RequestPaste => ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste),
                Action::RenameTo(col, text) => {
                    let old = table.st.headers().get(col).cloned().unwrap_or_default();
                    self.pending.push(Cmd::Toast(tr!("Colonne « {} » renommée en « {} »", old, text)));
                    tab.rename_column(col, text, ctx);
                }
                Action::RunCommand(name) => {
                    if let Some(c) = tools::commands().iter().find(|c| c.name == name && (c.enabled)(tab)) {
                        deferred.push(Box::new(c.run) as Box<dyn FnOnce(&mut Cx)>);
                    }
                }
                Action::Dup(act) => deferred.push(Box::new(move |cx: &mut Cx| tools::dupes::apply(cx, act))),
                Action::Tool(t) => self.pending.push(Cmd::Tool(t)),
                // The column tools act on the column under the cursor: put it there, then run the tool's command.
                Action::SplitColumn(c) | Action::MergeColumns(c) | Action::ConvertColumn(c) => {
                    let prefix = match a {
                        Action::SplitColumn(_) => "Split",
                        Action::MergeColumns(_) => "Merge",
                        _ => "Convert",
                    };
                    let row = tab.grid.cursor.map_or(tab.grid.top, |x| x.row);
                    tab.grid.select(grid::Cell { row, col: c }, false);
                    if let Some(run) = column_command(prefix) {
                        deferred.push(Box::new(run));
                    }
                }
                // Unwrapped above; a Sure inside a Sure is never made.
                Action::Sure(_) => {}
                Action::FitWidth(c) => {
                    let st = table.st.clone();
                    grid::fit_column(tab, &st, ctx, c, &m);
                }
            }
        }
        self.deferred.extend(deferred);
    }

    /// Ctrl+G: row `n` as the gutter numbers it — its place in the file, whatever the
    /// filters and the sort. Hidden by the filters: asks to clear them; past the end or
    /// deleted: says so.
    pub fn go_to_number(&mut self, n: usize, ctx: &egui::Context) {
        let t = &mut self.tab;
        let Some(st) = t.st().cloned() else { return };
        let id = (n + st.header as usize).checked_sub(1).map_or(RowId::MAX, |i| i.min(RowId::MAX as usize) as RowId);
        if n > 0 && select_id(t, id) {
            return;
        }
        // A row added here numbers past the file's records (as the gutter shows it).
        let exists = n > 0
            && match &st.order {
                None => (id as usize) < st.base.n,
                Some(o) => o.contains(&id),
            };
        if !exists {
            let msg = if n > 0 && (id as usize) < st.base.n { tr!("La ligne {} a été supprimée", grid::fmt_int(n)) } else { tr!("Pas de ligne {} : le fichier a {} lignes", grid::fmt_int(n), grid::fmt_int(st.len())) };
            self.toast(msg, ctx);
        } else {
            // `t` is the tab here: the translation by its full path.
            self.dialog = Some(Dialog::Confirm { title: tr!("La ligne {} est masquée par les filtres", grid::fmt_int(n)), sub: crate::i18n::t("Effacer les filtres pour l'afficher ?").into(), ok: crate::i18n::t("Effacer les filtres").into(), then: Some(Action::GoToRow { id, clear: true }) });
        }
    }

    /// The tab and its table's version.
    fn version_now(&self) -> (u64, u64) {
        (self.tab.uid, self.tab.table.as_ref().map_or(0, |x| x.version()))
    }

    /// A toast's Undo: only while that edit is still the last (else it would undo another).
    pub fn undo_from_toast(&mut self, (uid, version): (u64, u64), ctx: &egui::Context) {
        if self.tab.uid == uid && self.tab.table.as_ref().is_some_and(|x| x.version() == version && x.can_undo()) {
            self.undo(false, ctx);
        } else {
            self.toast(t("Cette modification n'est plus la dernière : utilisez Ctrl+Z pour revenir jusqu'à elle."), ctx);
        }
    }

    pub fn undo(&mut self, redo: bool, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let tab = &mut self.tab;
        let uid = tab.uid;
        let Some(t) = &mut tab.table else { return };
        let before = t.version();
        let r = if redo { t.redo() } else { t.undo() };
        // As the web's status line: what was undone and how many are left.
        let lower = |s: &str| {
            let mut c = s.chars();
            c.next().map_or(String::new(), |f| f.to_lowercase().collect::<String>() + c.as_str())
        };
        let line = match (&r, redo) {
            // `t` is the table here: the translation by its full path.
            (None, false) => crate::i18n::t("Rien à annuler.").to_string(),
            (None, true) => crate::i18n::t("Rien à rétablir.").to_string(),
            (Some(_), false) => {
                let what = edit_what::get((uid, before)).map_or(crate::i18n::t("la dernière modification").to_string(), |w| lower(&w));
                if t.dirty() { tr!("Annulé : {} — encore {} à annuler.", what, grid::fmt_int(t.undo_depth())) } else { tr!("Annulé : {} — retour au fichier enregistré.", what) }
            }
            (Some(_), true) => {
                let what = edit_what::get((uid, t.version())).map_or(crate::i18n::t("la modification").to_string(), |w| lower(&w));
                if t.redo_depth() > 0 { tr!("Rétabli : {} — encore {} à rétablir.", what, grid::fmt_int(t.redo_depth())) } else { tr!("Rétabli : {}.", what) }
            }
        };
        self.status = Some((line, now));
        if let Some(touched) = r {
            let structure = matches!(touched, tenet_grid_engine::table::Touched::Structure);
            // Columns added, removed or moved: their settings as they were at this version.
            let ncols = tab.st().map_or(0, |s| s.ncols);
            let v = tab.table.as_ref().map_or(0, |t| t.version());
            if let Some(cv) = tab.col_views.get(&v).filter(|cv| structure && cv.widths.len() == ncols).cloned() {
                tab.set_col_view(cv);
            }
            tab.after_edit(structure, ctx);
        }
    }

    /// Les raccourcis propres à l'onglet. Les communs (enregistrer, rechercher, aller à la
    /// ligne) sont ceux de la carte des touches de Tenet, qui les fait suivre (`command`) ;
    /// annuler et rétablir aussi, lus ici dans la carte (ce sont des touches d'édition).
    fn shortcuts(&mut self, ctx: &egui::Context) {
        let sc = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(m, k)));
        // In a text field, Ctrl+Z / Ctrl+Y are the field's own (its typing), not the table's.
        let in_field = ctx.memory(|m| m.focused()).is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some());
        if !in_field {
            let keymap = crate::keymap::current();
            let mut hit = None;
            ctx.input_mut(|i| {
                i.events.retain(|e| {
                    let egui::Event::Key { key, pressed: true, modifiers, .. } = e else { return true };
                    match keymap.editor_command(*key, *modifiers) {
                        Some(c @ (crate::commands::Cmd::Undo | crate::commands::Cmd::Redo)) if hit.is_none() => {
                            hit = Some(c == crate::commands::Cmd::Redo);
                            false
                        }
                        _ => true,
                    }
                })
            });
            if let Some(redo) = hit {
                self.undo(redo, ctx);
            }
        }
        if sc(Modifiers::NONE, Key::F1) {
            self.dialog = Some(Dialog::Shortcuts);
        }
        // Outside any field, menu or edit: Escape closes the find bar, then drops the selection.
        let free = ctx.memory(|m| m.focused().is_none()) && !egui::Popup::is_any_open(ctx);
        let t = &mut self.tab;
        if free && t.grid.editing.is_none() && !self.focus_last && ctx.input(|i| i.key_pressed(Key::Escape)) {
            if t.find.open {
                t.find.open = false;
            } else {
                t.grid.cursor = None;
                t.grid.anchor = None;
            }
        }
        // Tool shortcuts (Ctrl+H…), from the registry: their keys read once.
        static KEYS: OnceLock<Vec<(Modifiers, Key, &'static tools::Command)>> = OnceLock::new();
        let keys = KEYS.get_or_init(|| tools::commands().iter().filter_map(|c| c.keys.and_then(parse_keys).map(|k| (k.0, k.1, c))).collect());
        for &(m, k, c) in keys {
            if (c.enabled)(&self.tab) && sc(m, k) {
                self.run_command(c.run, ctx);
            }
        }
    }

    fn carry_out(&mut self, ctx: &egui::Context) {
        // Un JSON que l'import a choisi d'ouvrir en texte brut : dans cet onglet, encore vide.
        for p in tools::import::take_text_opens() {
            if self.tab.path.is_none() && self.tab.table.is_none() {
                self.tab = Tab::open_with(p.clone(), OpenOptions { delim: Some(0), ..Default::default() }, None, ctx);
                self.note_open();
            } else {
                self.requests.push(Request::Open(p));
            }
        }
        for cmd in std::mem::take(&mut self.pending) {
            match cmd {
                // Le CSV d'un import, dans cet onglet encore vide ; tout autre fichier, dans un onglet de Tenet.
                Cmd::Open(p) | Cmd::OpenBehind(p) => {
                    if self.tab.path.is_none() && self.tab.table.is_none() {
                        let p = std::fs::canonicalize(&p).unwrap_or(p);
                        self.tab = Tab::open_with(p.clone(), open_options(&p, false), None, ctx);
                        self.note_open();
                    } else {
                        self.requests.push(Request::Open(p));
                    }
                }
                Cmd::Toast(t) => self.toast(t, ctx),
                Cmd::Wrote(read, ours, sample) => {
                    self.written = Some((read, ours, sample));
                    self.told = None;
                }
                Cmd::Tool(t) => self.open_tool(t),
                Cmd::Act(a) => self.apply(vec![a], ctx),
            }
        }
    }

    fn show_tools(&mut self, ctx: &egui::Context) {
        self.note_open();
        let (p, m) = (self.p, &self.m);
        let mut out = Vec::new();
        let mut tools = std::mem::take(&mut self.tools);
        let tab = &mut self.tab;
        tools.retain_mut(|tool| tool.show(&mut Cx { ctx, tab, p, m, out: &mut out }));
        tools.append(&mut self.tools);
        self.tools = tools;
        self.pending.extend(out);
    }

    /// Une image de l'onglet, dans `ui` (la zone centrale de Tenet).
    pub fn show(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let m = self.m.clone();
        self.tab.poll(&ctx, &m);
        if let Some(n) = self.tab.note.take() {
            self.toast(n, &ctx);
        }
        self.poll_save(&ctx);
        self.poll_disk_job();
        self.check_disk(&ctx);
        if let Some(n) = self.tab.grid.notice.take() {
            self.toast(n, &ctx);
        }
        if let Some(id) = self.pending_goto
            && !self.tab.busy()
        {
            select_id(&mut self.tab, id);
            self.pending_goto = None;
        }
        if let Some(r) = self.copying.as_mut().and_then(|j| j.poll()) {
            self.copying = None;
            if let Some(mut c) = r {
                ctx.copy_text(std::mem::take(&mut c.text));
                self.toast(copied(&c), &ctx);
            }
        }
        if let Some(line) = self.pending_line
            && self.tab.table.is_some()
            && !self.tab.busy()
        {
            self.pending_line = None;
            self.go_to_number(line + 1, &ctx);
        }
        if self.dialog.is_none() {
            self.shortcuts(&ctx);
        }

        // Le pied de l'onglet est dessiné par Tenet, dans sa propre barre d'état (une seule
        // barre en bas) : `chrome::status_bar`.
        crate::sheet::chrome::busy_line(self, ui);
        crate::sheet::chrome::top_band(self, ui);
        crate::sheet::chrome::filter_bar(self, ui);
        crate::sheet::tools::find::bar(self, ui);
        let mut actions = Vec::new();
        let p = self.p;
        egui::CentralPanel::no_frame().show(ui, |ui| {
            let tab = &mut self.tab;
            if tab.table.is_none() {
                if let Some(e) = &tab.error {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| ui.label(RichText::new(tr!("Impossible d'ouvrir {} : {}", tab.name, e)).color(p.danger_txt)));
                } else if tab.path.is_some() {
                    let f = tab.load_progress().unwrap_or(0.0);
                    ui.add_space(ui.available_height() / 3.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(tr!("Lecture de {}…", tab.name)).size(15.0).color(p.txt_hi));
                        ui.add(egui::ProgressBar::new(f.min(1.0)).desired_width(360.0));
                    });
                }
                return;
            }
            crate::sheet::tools::fill_example::keys(tab, &ctx);
            actions.extend(grid::show(ui, tab, p, &m));
        });
        self.apply(actions, &ctx);
        // What the grid said this frame (an edit's toast carries its Undo).
        if let Some(n) = self.tab.grid.notice.take() {
            self.toast(n, &ctx);
        }
        for run in std::mem::take(&mut self.deferred) {
            self.run_with(run, &ctx);
        }
        self.show_tools(&ctx);
        self.dialogs(&ctx);
        crate::sheet::chrome::toasts(self, &ctx);
        self.carry_out(&ctx);
        self.seen = self.version_now();
        self.focus_last = ctx.memory(|m| m.focused().is_some());
        // A job that panicked was caught (job.rs): it stopped as on a failure; say so.
        for m in crate::sheet::job::take_failures() {
            self.toast(tr!("Une tâche de fond a échoué et s'est arrêtée ({}). Votre fichier et vos modifications sont intacts.", m), &ctx);
        }
        if self.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(d) = &mut self.dialog else { return };
        let (p, m) = (self.p, &self.m);
        let tab = &self.tab;
        let mut close = false;
        let mut after: Option<Box<dyn FnOnce(&mut Sheet)>> = None;
        let modal = crate::sheet::widgets::modal(ctx, egui::Id::unique("sheet-dialog"), p, theme::dialog_frame(p, m), |ui| {
            ui.set_width(396.0);
            let head = |ui: &mut egui::Ui, t: &str| {
                ui.label(RichText::new(t).font(grid::semibold(14.5)).color(p.txt_hi));
                ui.add_space(8.0);
            };
            let buttons = |ui: &mut egui::Ui, ok: &str, danger: bool| -> (bool, bool) {
                ui.add_space(20.0);
                let mut r = (false, false);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let fill = if danger { p.danger } else { p.prim };
                    let fg = if danger { p.on_danger } else { p.on_prim };
                    r.0 = ui.add(egui::Button::new(RichText::new(ok).color(fg)).fill(fill)).clicked();
                    r.1 = ui.button(t("Ne rien changer")).clicked();
                });
                r
            };
            // Up to three: (`ok` in colour, unless empty; `extra`; `cancel`) clicked.
            let buttons3 = |ui: &mut egui::Ui, ok: &str, danger: bool, extra: Option<&str>, cancel: &str| -> (bool, bool, bool) {
                ui.add_space(20.0);
                let mut r = (false, false, false);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !ok.is_empty() {
                        let (fill, fg) = if danger { (p.danger, p.on_danger) } else { (p.prim, p.on_prim) };
                        r.0 = ui.add(egui::Button::new(RichText::new(ok).color(fg)).fill(fill)).clicked();
                    }
                    if let Some(x) = extra {
                        r.1 = ui.button(x).clicked();
                    }
                    r.2 = ui.button(cancel).clicked();
                });
                r
            };
            match d {
                Dialog::GoTo(text) => {
                    head(ui, t("Aller à la ligne"));
                    let records = tab.st().map_or(0, |st| st.len());
                    let hint = tr!("Son numéro dans le fichier : de 1 à {}", grid::fmt_int(records));
                    crate::sheet::widgets::keep_focus(&ui.add(egui::TextEdit::singleline(text).hint_text(hint).desired_width(f32::INFINITY)));
                    let (ok, cancel) = buttons(ui, t("Aller"), false);
                    if ok || ui.input(|i| i.key_pressed(Key::Enter)) {
                        let ctx = ctx.clone();
                        // Digits grouped as people write them: "1 234", "1,234", "1.234".
                        match text.trim().replace(['\u{202f}', ' ', '\u{a0}', ',', '.', '\''], "").parse::<usize>() {
                            Ok(n) => after = Some(Box::new(move |s: &mut Sheet| s.go_to_number(n, &ctx))),
                            Err(_) if text.trim().is_empty() => {}
                            Err(_) => {
                                let msg = tr!("« {} » n'est pas un numéro de ligne : tapez son numéro dans le fichier, de 1 à {}.", text.trim(), grid::fmt_int(records));
                                after = Some(Box::new(move |s: &mut Sheet| s.toast(msg, &ctx)));
                            }
                        }
                        close = true;
                    }
                    close |= cancel;
                }
                Dialog::InsertColumn { at, text } => {
                    head(ui, t("Insérer une colonne"));
                    crate::sheet::widgets::keep_focus(&ui.add(egui::TextEdit::singleline(text).hint_text(t("Son nom")).desired_width(f32::INFINITY)));
                    let (ok, cancel) = buttons(ui, t("Insérer"), false);
                    if (ok || ui.input(|i| i.key_pressed(Key::Enter))) && !text.trim().is_empty() {
                        let (at, name, ctx) = (*at, text.trim().to_string(), ctx.clone());
                        after = Some(Box::new(move |s: &mut Sheet| {
                            s.tab.new_col_name = Some(name);
                            s.apply(vec![Action::Sure(Box::new(Action::InsertColumn(at)))], &ctx);
                        }));
                        close = true;
                    }
                    close |= cancel;
                }
                Dialog::Rename { col, text } => {
                    head(ui, t("Renommer la colonne"));
                    let titled = tab.st().is_none_or(|st| st.header);
                    if !titled {
                        // Line 1 is data here: renaming must not turn it into titles.
                        ui.label(RichText::new(t("Ce fichier n'a pas de ligne de titres : une est ajoutée au-dessus de la première ligne, les autres colonnes nommées Column 1, Column 2…")).color(p.txt_mut));
                        ui.add_space(6.0);
                    }
                    crate::sheet::widgets::keep_focus(&ui.add(egui::TextEdit::singleline(text).desired_width(f32::INFINITY)));
                    let (ok, cancel) = buttons(ui, t("Renommer"), false);
                    if (ok || ui.input(|i| i.key_pressed(Key::Enter))) && !text.trim().is_empty() {
                        let (col, text) = (*col, text.clone());
                        let ctx2 = ctx.clone();
                        after = Some(Box::new(move |s: &mut Sheet| s.tab.rename_column(col, text, &ctx2)));
                        close = true;
                    }
                    close |= cancel;
                }
                Dialog::ReplaceChanged => {
                    head(ui, t("Le fichier a changé sur le disque"));
                    ui.label(RichText::new(t("Un autre programme a modifié ce fichier depuis son ouverture. L'écraser avec votre version (la sienne est gardée en .bak daté à côté), ou le recharger (vos modifications sont abandonnées) ?")).color(p.txt_mut));
                    let (ok, reload, cancel) = buttons3(ui, t("Écraser"), true, Some(t("Recharger")), t("Ne rien changer"));
                    if ok {
                        let ctx = ctx.clone();
                        // Their version is kept too: a new dated .bak before it is overwritten.
                        after = Some(Box::new(move |s: &mut Sheet| {
                            s.tab.backed_up = false;
                            s.save(None, true, &ctx);
                        }));
                        close = true;
                    }
                    if reload {
                        let ctx = ctx.clone();
                        after = Some(Box::new(move |s: &mut Sheet| s.reload(&ctx)));
                        close = true;
                    }
                    close |= cancel;
                }
                Dialog::OnDisk(what) => {
                    let name = tab.name.clone();
                    let dirty = tab.dirty();
                    let (title, text, ok, keep) = match what {
                        OnDisk::Changed => (
                            tr!("{} a changé sur le disque", name),
                            if dirty { t("Un autre programme a modifié ce fichier pendant que vous le modifiiez. Rechargez-le pour voir sa nouvelle version (vos modifications sont abandonnées), ou gardez la vôtre : l'enregistrement demandera avant d'écraser.") } else { t("Un autre programme a modifié ce fichier. Rechargez-le pour voir sa nouvelle version.") },
                            t("Recharger"),
                            if dirty { t("Garder la mienne") } else { t("Garder cette vue") },
                        ),
                        OnDisk::Cut => (
                            tr!("{} a été raccourci par un autre programme", name),
                            t("Une partie de ce qui a été lu n'est plus dans le fichier : elle apparaît vide ici et ne peut pas être réécrite. Rechargez pour voir le fichier tel qu'il est maintenant."),
                            t("Recharger"),
                            t("Plus tard"),
                        ),
                        OnDisk::Gone => (tr!("{} a été supprimé ou déplacé", name), t("Un autre programme a retiré ce fichier. Ses lignes restent ici : Enregistrer l'écrit de nouveau là où il était."), "", "OK"),
                    };
                    head(ui, &title);
                    ui.label(RichText::new(text).color(p.txt_mut));
                    let (reload, _, keep_hit) = buttons3(ui, ok, dirty, None, keep);
                    if reload {
                        let ctx = ctx.clone();
                        after = Some(Box::new(move |s: &mut Sheet| s.reload(&ctx)));
                        close = true;
                    }
                    close |= keep_hit;
                }
                Dialog::Lossy { what, force } => {
                    let enc = tab.st().map_or(tenet_grid_engine::Enc::Utf8, |st| st.base.enc);
                    head(ui, &what.say(enc));
                    ui.label(RichText::new(t("L'UTF-8 les contient tous. Remplacé, chacun est écrit « ? » et perdu.")).color(p.txt_mut));
                    let (replace, utf8, cancel) = buttons3(ui, t("Remplacer par « ? »"), true, Some(t("Enregistrer en UTF-8")), t("Ne rien changer"));
                    if replace || utf8 {
                        let (force, ctx) = (*force, ctx.clone());
                        after = Some(Box::new(move |s: &mut Sheet| s.save_checked(None, force, true, utf8.then_some(tenet_grid_engine::Enc::Utf8), &ctx)));
                        close = true;
                    }
                    close |= cancel;
                }
                Dialog::Reread { enc, delim } => {
                    let how = match (*enc, *delim) {
                        (Some(Some(e)), _) => tr!("Relire le fichier en {} ?", e.label()),
                        (Some(None), _) => t("Relire le fichier avec son encodage détecté ?").into(),
                        (_, Some(Some(0))) => t("Relire le fichier en brut coloré ?").into(),
                        (_, Some(Some(b'\t'))) => t("Relire le fichier avec la tabulation comme séparateur ?").into(),
                        (_, Some(Some(d))) => tr!("Relire le fichier avec « {} » comme séparateur ?", d as char),
                        (_, Some(None)) => t("Relire le fichier avec son séparateur détecté ?").into(),
                        _ => t("Relire le fichier ?").into(),
                    };
                    head(ui, &how);
                    ui.label(RichText::new(t("Le fichier est relu depuis le disque : les modifications pas encore enregistrées sont perdues.")).color(p.txt_mut));
                    let (ok, cancel) = buttons(ui, t("Abandonner les modifications et relire"), true);
                    if ok {
                        let (enc, delim, ctx) = (*enc, *delim, ctx.clone());
                        after = Some(Box::new(move |s: &mut Sheet| s.tab.reopen_with(enc, delim, &ctx)));
                        close = true;
                    }
                    close |= cancel;
                }
                Dialog::Confirm { title, sub, ok, then } => {
                    head(ui, title.as_str());
                    ui.label(RichText::new(sub.as_str()).color(p.txt_mut));
                    let (yes, cancel) = buttons(ui, ok.as_str(), true);
                    // Enter confirms, as the web's dialogs.
                    if yes || ui.input(|i| i.key_pressed(Key::Enter)) {
                        if let Some(act) = then.take() {
                            let ctx = ctx.clone();
                            after = Some(Box::new(move |s: &mut Sheet| s.apply(vec![Action::Sure(Box::new(act))], &ctx)));
                        }
                        close = true;
                    }
                    close |= cancel;
                }
                Dialog::Message(msg) => {
                    head(ui, msg.as_str());
                    ui.add_space(12.0);
                    if ui.button("OK").clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                        close = true;
                    }
                }
                Dialog::Shortcuts => {
                    head(ui, t("Raccourcis clavier"));
                    ui.set_width(560.0);
                    egui::ScrollArea::vertical().max_height(520.0).show(ui, |ui| {
                        egui::Grid::new("keys").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                            for (k, what) in crate::sheet::chrome::SHORTCUTS {
                                ui.label(RichText::new(crate::i18n::shortcut(k)).monospace().color(p.accent_2));
                                ui.label(crate::i18n::t(what));
                                ui.end_row();
                            }
                        });
                        ui.add_space(12.0);
                        ui.label(RichText::new(t("Colonnes, à la souris")).font(grid::semibold(13.0)).color(p.txt_hi));
                        ui.add_space(6.0);
                        egui::Grid::new("mouse").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
                            for (k, what) in crate::sheet::chrome::MOUSE {
                                ui.label(RichText::new(crate::i18n::t(k)).color(p.accent_2));
                                ui.label(crate::i18n::t(what));
                                ui.end_row();
                            }
                        });
                    });
                    ui.add_space(12.0);
                    if ui.button(t("Fermer")).clicked() {
                        close = true;
                    }
                }
            }
        });
        if modal.should_close() {
            close = true;
        }
        if close {
            self.dialog = None;
            if let Some(f) = after {
                f(self);
            }
        }
    }
}

/// Comment lire `path` : un tableau par son nom (CSV, TSV…), sinon du texte brut, comme un
/// journal ou du code dont les virgules ne doivent pas couper les lignes en colonnes. Les
/// fichiers .txt et .dat sont des tableaux aussi souvent que non : lus d'après leur contenu.
/// Un `.gz` d'après ce qu'il contient (`data.csv.gz`, `dump.sql.gz`).
fn open_options(path: &std::path::Path, text: bool) -> OpenOptions {
    if text {
        return OpenOptions { delim: Some(0), ..Default::default() };
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let inner = std::path::Path::new(tenet_grid_engine::packfile::inner_name(name)).extension().and_then(|e| e.to_str());
    let table = inner.is_some_and(|e| ["csv", "tsv", "tab", "psv", "txt", "dat"].contains(&e.to_ascii_lowercase().as_str())) || (inner.is_none() && tenet_grid_engine::packfile::is_packed(path));
    if table { OpenOptions::default() } else { OpenOptions { delim: Some(0), ..Default::default() } }
}

/// The stamp the file should have on disk: the one it was read with, or the one our last
/// save gave it while the table still stands on that read.
fn expected(written: &Option<Written>, tab: &Tab) -> Option<tenet_grid_engine::Expect> {
    let read = tab.st()?.base.stamp;
    match written {
        Some((before, ours, sample)) if *before == read => Some(tenet_grid_engine::Expect { stamp: *ours, sample: *sample }),
        _ => read.map(Into::into),
    }
}

/// Puts the cursor on row `id` if it is shown, scrolled into the middle.
fn select_id(t: &mut Tab, id: RowId) -> bool {
    let Some(row) = t.position_of(id) else { return false };
    t.grid.select(grid::Cell { row, col: t.grid.cursor.map_or(0, |c| c.col) }, false);
    t.grid.set_top(row.saturating_sub(t.grid.page / 2));
    true
}

/// The tool command of the Columns group whose name starts with `prefix` ("Split", "Merge", "Convert").
fn column_command(prefix: &str) -> Option<fn(&mut Cx)> {
    tools::commands().iter().find(|c| c.name.starts_with(prefix) && c.group == "Columns").map(|c| c.run)
}

/// "Ctrl+Shift+H" → the shortcut.
fn parse_keys(s: &str) -> Option<(Modifiers, Key)> {
    let mut m = Modifiers::NONE;
    let mut key = None;
    for part in s.split('+') {
        match part {
            "Ctrl" | "Cmd" => m |= Modifiers::COMMAND,
            "Shift" => m |= Modifiers::SHIFT,
            "Alt" => m |= Modifiers::ALT,
            k => key = Key::from_name(k),
        }
    }
    Some((m, key?))
}

/// A row's position in file order (data rows).
fn file_pos(tab: &Tab, id: RowId) -> usize {
    let st = &tab.table.as_ref().unwrap().st;
    match &st.order {
        None => (id as usize).saturating_sub(st.header as usize),
        Some(o) => o.iter().position(|&x| x == id).unwrap_or(o.len()).saturating_sub(st.header as usize),
    }
}

/// The copy's toast: the engine's rows and columns (a cell holding a line break is one cell).
fn copied(c: &tenet_grid_engine::edit::clipboard::Copied) -> String {
    if c.rows * c.cols == 1 { t("Cellule copiée.").to_string() } else { tr!("{} × {} cellules copiées.", grid::fmt_int(c.rows), grid::fmt_int(c.cols)) }
}

/// The selection as tab-separated values, as Excel and Google Sheets paste them. A big
/// one (whole columns of a big file) is built in a job: the text goes to the clipboard
/// when it is ready, the window never waits for it.
/// Ok: copied at once (a small selection); Err: being built in a job (None: nothing to copy).
#[allow(clippy::type_complexity)]
fn copy_selection(tab: &Tab, ctx: &egui::Context) -> Result<tenet_grid_engine::edit::clipboard::Copied, Option<Job<Option<tenet_grid_engine::edit::clipboard::Copied>>>> {
    let (Some(t), Some((rows, cols))) = (&tab.table, tab.grid.range()) else { return Err(None) };
    let vis = tab.grid.shown_cols(t.st.ncols);
    let sel = tenet_grid_engine::edit::series::Rect { r0: *rows.start(), r1: *rows.end(), c0: *cols.start(), c1: *cols.end() };
    let (st, view) = (t.st.clone(), tab.view.clone());
    let copy = move |cancel: &std::sync::atomic::AtomicBool| {
        // The rows of the selection only (not a copy of every id shown).
        let ids: Vec<RowId> = (sel.r0..=sel.r1).map(|p| view.as_ref().map_or_else(|| st.data_id(p), |v| v[p])).collect();
        let sel = tenet_grid_engine::edit::series::Rect { r0: 0, r1: sel.r1 - sel.r0, ..sel };
        tenet_grid_engine::edit::clipboard::copy(&st, &ids, &vis, sel, cancel)
    };
    if (sel.r1 - sel.r0 + 1) * (sel.c1 - sel.c0 + 1) <= 50_000 {
        let Some(mut c) = copy(&std::sync::atomic::AtomicBool::new(false)) else { return Err(None) };
        ctx.copy_text(std::mem::take(&mut c.text));
        return Ok(c);
    }
    Err(Some(Job::spawn(ctx, move |cancel, _| copy(cancel))))
}
