//! Le choix d'un dossier de projet, dans Tenet : un arbre de dossiers à dérouler, un champ où
//! taper un chemin, des boutons `~` et `/`. Les dossiers cachés (`.secondary`) y sont, ce que
//! le dialogue du système (portail, Folio) ne permet pas de demander.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};

use egui::{Align, Key, Layout, Modifiers, RichText, Sense, Ui, vec2};

use crate::i18n::t;
use crate::icons::{self, Icon};
use crate::theme;
use crate::widgets;

/// Ce que le dialogue rend : un dossier à ouvrir (true : dans une nouvelle fenêtre), ou rien.
pub enum Outcome {
    Open(PathBuf, bool),
    Cancel,
}

pub struct FolderPick {
    /// Le haut de l'arbre : le dossier personnel, ou / pour un chemin hors de lui.
    top: PathBuf,
    expanded: HashSet<PathBuf>,
    /// Les sous-dossiers déjà lus (triés comme `ls`, cachés compris).
    children: HashMap<PathBuf, Vec<PathBuf>>,
    selected: PathBuf,
    /// Le champ du chemin (`~/…` accepté).
    typed: String,
    show_hidden: bool,
    /// Faire défiler l'arbre jusqu'au dossier choisi (après un saut).
    reveal: bool,
    focus_field: bool,
    /// Les lignes de l'arbre, refaites seulement après un changement (déroulé, masqué, haut).
    rows: Option<Vec<(PathBuf, usize)>>,
    /// Dépôts git déjà repérés (un accès au disque par dossier, une fois).
    git: HashMap<PathBuf, bool>,
    /// Les raccourcis de la colonne de gauche : ~, ~/Work, les dossiers des projets récents.
    places: Vec<PathBuf>,
    /// Favoris de la colonne de gauche (gardés dans l'état de Tenet par l'application).
    pub bookmarks: Vec<PathBuf>,
    /// Seulement les dossiers qui mènent à un dépôt git.
    pub git_only: bool,
    /// Favoris ou filtre changés : à enregistrer.
    pub dirty: bool,
    /// La génération des recherches de dépôts vue au dernier calcul de l'arbre.
    git_gen: u64,
    /// L'utilisateur a bougé dans l'arbre (clavier, clic, molette) : on ne le recentre plus.
    touched: bool,
    ctx: Option<egui::Context>,
    /// La sélection a bougé au clavier : la garder visible.
    follow: bool,
    /// Les lignes montrées à l'image précédente.
    seen: std::ops::Range<usize>,
    /// Pour désigner un dossier, pas ouvrir un projet : ni nouvelle fenêtre, ni filtre git.
    choosing: bool,
}

fn home() -> PathBuf {
    crate::platform::home().unwrap_or_else(|| PathBuf::from("/"))
}

/// `~/x` → `/home/u/x`.
pub(crate) fn expand(text: &str) -> PathBuf {
    let text = text.trim();
    match text.strip_prefix('~') {
        Some(rest) => PathBuf::from(format!("{}{rest}", home().display())),
        None => PathBuf::from(text),
    }
}

/// `/home/u/x` → `~/x`.
fn shown(path: &Path) -> String {
    let h = home();
    match path.strip_prefix(&h) {
        Ok(rest) if rest.as_os_str().is_empty() => "~/".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn is_hidden(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))
}

/// Les sous-dossiers de `dir` (liens vers des dossiers compris), triés sans tenir compte de la
/// casse, cachés compris (en tête, comme `ls`).
fn read_children(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || (t.is_symlink() && e.path().is_dir())))
        .map(|e| (e.file_name().to_string_lossy().to_lowercase(), e.path()))
        .collect();
    out.sort();
    out.into_iter().map(|(_, p)| p).collect()
}

/// Dossiers jamais parcourus pour trouver un dépôt : lourds, et sans projets.
const GIT_SKIP: &[&str] = &[".git", "node_modules", "vendor", "target", ".cache", ".npm", ".cargo", ".rustup", ".venv", "venv", "__pycache__", ".gradle", ".m2", ".nuget", ".mozilla", ".thunderbird", ".steam", ".var", ".wine", "snap", ".local", ".tenet", ".idea", "dist"];
/// Au-delà de cette profondeur, un dépôt ne compte plus ; au-delà de ce nombre de dossiers, la recherche s'arrête et le
/// dossier reste montré (on ne sait pas : mieux vaut le laisser traversable).
const GIT_DEPTH: usize = 6;
const GIT_BUDGET: usize = 4000;

/// « Mène à un dépôt git » : le dossier en contient un (`.git`) ou l'un de ses descendants.
/// Mémorisé pour la session, partagé par tous les dialogues ; calculé sur des fils à part.
struct GitLeads {
    known: Mutex<HashMap<PathBuf, bool>>,
    pending: Mutex<HashSet<PathBuf>>,
    tx: Mutex<Option<mpsc::Sender<PathBuf>>>,
    /// Change à chaque résultat : l'arbre se refait.
    generation: AtomicU64,
    repaint: Mutex<Option<egui::Context>>,
}

fn leads() -> &'static GitLeads {
    static L: OnceLock<GitLeads> = OnceLock::new();
    L.get_or_init(|| GitLeads { known: Mutex::default(), pending: Mutex::default(), tx: Mutex::new(None), generation: AtomicU64::new(0), repaint: Mutex::new(None) })
}

/// Ce qu'on sait de `dir` : Some(mène à git), None (pas encore : demandé).
fn git_lead(ctx: &egui::Context, dir: &Path) -> Option<bool> {
    let l = leads();
    if let Some(v) = l.known.lock().unwrap().get(dir) {
        return Some(*v);
    }
    if !l.pending.lock().unwrap().insert(dir.to_path_buf()) {
        return None;
    }
    *l.repaint.lock().unwrap() = Some(ctx.clone());
    let mut tx = l.tx.lock().unwrap();
    let sender = tx.get_or_insert_with(|| {
        let (tx, rx) = mpsc::channel::<PathBuf>();
        let rx = std::sync::Arc::new(Mutex::new(rx));
        for k in 0..4 {
            let rx = rx.clone();
            let _ = std::thread::Builder::new().name(format!("git-leads-{k}")).spawn(move || {
                loop {
                    let Ok(dir) = rx.lock().unwrap().recv() else { break };
                    // Déjà su entre-temps (par la recherche d'un parent) : rien à faire.
                    if !leads().known.lock().unwrap().contains_key(&dir) {
                        scan_git(&dir);
                    }
                    let l = leads();
                    l.pending.lock().unwrap().remove(&dir);
                    l.generation.fetch_add(1, Ordering::Relaxed);
                    if let Some(c) = l.repaint.lock().unwrap().as_ref() {
                        c.request_repaint();
                    }
                }
            });
        }
        tx
    });
    let _ = sender.send(dir.to_path_buf());
    None
}

/// Cherche un `.git` sous `root`, en largeur (les dépôts sont rarement profonds), arrêtée au
/// premier trouvé. Ce qu'elle apprend sert aux autres dossiers : les dossiers entre `root` et
/// le dépôt trouvé y mènent ; une recherche complète sans dépôt écarte tous ceux parcourus.
fn scan_git(root: &Path) {
    // Un dossier qu'on ne parcourt jamais (node_modules, vendor…) : sans dépôt à lui, il n'en
    // mène à aucun.
    if root.file_name().is_some_and(|n| GIT_SKIP.iter().any(|s| n == *s)) && !root.join(".git").exists() {
        leads().known.lock().unwrap().insert(root.to_path_buf(), false);
        return;
    }
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0usize)]);
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut complete = true;
    let mut truncated: Vec<PathBuf> = Vec::new();
    let known = |p: &Path| leads().known.lock().unwrap().get(p).copied();
    while let Some((dir, depth)) = queue.pop_front() {
        let found = if dir.join(".git").exists() { true } else { known(&dir).unwrap_or(false) && dir != root };
        if found {
            let mut k = leads().known.lock().unwrap();
            for a in dir.ancestors() {
                k.insert(a.to_path_buf(), true);
                if a == root {
                    break;
                }
            }
            return;
        }
        seen.push(dir.clone());
        if seen.len() >= GIT_BUDGET {
            complete = false;
            break;
        }
        // Trop profond : un dépôt plus bas ne compte pas (sinon tout dossier un peu profond,
        // comme ~/.vscode ou ~/.claude, resterait montré). Ce dossier et ses parents ne sont
        // pas notés « sans dépôt » : cherchés pour eux-mêmes, ils iront plus loin.
        if depth >= GIT_DEPTH {
            truncated.push(dir);
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            // Pas les liens : ni boucles, ni détours hors de l'arbre.
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = e.file_name();
            if GIT_SKIP.iter().any(|s| name == *s) {
                continue;
            }
            let p = e.path();
            // Un sous-dossier déjà connu sans dépôt : inutile d'y redescendre.
            if known(&p) == Some(false) {
                continue;
            }
            queue.push_back((p, depth + 1));
        }
    }
    let mut k = leads().known.lock().unwrap();
    if complete {
        let partial: HashSet<PathBuf> = truncated.iter().flat_map(|t| t.ancestors().take_while(|a| *a != root).map(Path::to_path_buf).collect::<Vec<_>>()).collect();
        for d in seen {
            if d == root || !partial.contains(&d) {
                k.insert(d, false);
            }
        }
    } else {
        // Trop grand pour conclure : montré (on peut toujours y aller).
        k.insert(root.to_path_buf(), true);
    }
}

impl FolderPick {
    /// Ouvert sur `start` (le dossier qui contient le projet ouvert) : l'arbre déroulé jusqu'à lui.
    pub fn new(start: &Path, recent: &[PathBuf], bookmarks: Vec<PathBuf>, git_only: bool) -> Self {
        let h = home();
        let mut places = vec![h.clone()];
        for p in std::iter::once(h.join("Work")).chain(recent.iter().filter_map(|r| r.parent().map(Path::to_path_buf))) {
            // Pas les dossiers temporaires, ni ceux qui contiennent le dossier personnel.
            let tmp = p.starts_with(std::env::temp_dir()) || p.starts_with("/tmp") || h.starts_with(&p);
            if !tmp && p.is_dir() && !places.contains(&p) && places.len() < 12 {
                places.push(p);
            }
        }
        let mut me = Self { top: h, expanded: HashSet::new(), children: HashMap::new(), selected: start.to_path_buf(), typed: String::new(), show_hidden: true, reveal: true, focus_field: true, rows: None, git: HashMap::new(), places, follow: false, seen: 0..0, bookmarks, git_only, dirty: false, git_gen: 0, touched: false, ctx: None, choosing: false };
        me.go(start);
        me
    }

    /// Le même dialogue pour désigner un dossier depuis une autre fenêtre (déploiements), dont
    /// il passe au-dessus.
    pub fn to_choose(start: &Path, recent: &[PathBuf], bookmarks: Vec<PathBuf>) -> Self {
        let mut me = Self { choosing: true, ..Self::new(start, recent, bookmarks, false) };
        // Le dossier de départ est déroulé : on vient le plus souvent choisir dedans.
        me.expanded.insert(start.to_path_buf());
        me.rows = None;
        me
    }

    fn is_git(&mut self, p: &Path) -> bool {
        *self.git.entry(p.to_path_buf()).or_insert_with(|| p.join(".git").exists())
    }

    /// Tab dans le champ : le nom complété jusqu'au plus long début commun des sous-dossiers
    /// qui commencent par ce qui est tapé (casse ignorée, cachés compris) ; un seul : `/` ajouté.
    fn complete(&mut self) {
        let typed = self.typed.clone();
        let (dir_text, prefix) = match typed.rfind('/') {
            Some(i) => (&typed[..=i], &typed[i + 1..]),
            None => return,
        };
        let dir = expand(dir_text);
        let low = prefix.to_lowercase();
        let names: Vec<String> = self.kids(&dir).iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).filter(|n| n.to_lowercase().starts_with(&low)).collect();
        let Some(first) = names.first() else { return };
        let mut common: String = first.clone();
        for n in &names[1..] {
            let len = common.chars().zip(n.chars()).take_while(|(a, b)| a.eq_ignore_ascii_case(b)).count();
            common = common.chars().take(len).collect();
        }
        let mut text = format!("{dir_text}{}", if common.len() >= prefix.len() { common } else { prefix.to_string() });
        if names.len() == 1 {
            text.push('/');
        }
        let p = expand(&text);
        if p.is_dir() {
            self.go(&p);
        }
        self.typed = text;
    }

    /// Choisit `path` : l'arbre part de ~ s'il y est (de / sinon), ses parents sont déroulés.
    fn go(&mut self, path: &Path) {
        let h = home();
        self.top = if path.starts_with(&h) { h } else { PathBuf::from("/") };
        let mut p = path.parent();
        while let Some(d) = p {
            if !d.starts_with(&self.top) {
                break;
            }
            self.expanded.insert(d.to_path_buf());
            p = d.parent();
        }
        // Un dossier caché choisi se voit, même si on les masquait.
        if path.ancestors().any(is_hidden) {
            self.show_hidden = true;
        }
        self.selected = path.to_path_buf();
        self.typed = shown(path);
        if path.is_dir() && !self.typed.ends_with('/') {
            self.typed.push('/');
        }
        self.reveal = true;
        self.rows = None;
    }

    fn kids(&mut self, dir: &Path) -> Vec<PathBuf> {
        let list = self.children.entry(dir.to_path_buf()).or_insert_with(|| read_children(dir));
        let list: Vec<PathBuf> = if self.show_hidden { list.clone() } else { list.iter().filter(|p| !is_hidden(p)).cloned().collect() };
        if !self.git_only {
            return list;
        }
        // Avec git seulement : un dossier reste tant qu'on ne sait pas, ou s'il y mène ; le
        // dossier choisi et ses parents restent toujours.
        let ctx = self.ctx.clone();
        list.into_iter()
            .filter(|p| p.file_name().is_none_or(|n| n != ".git"))
            .filter(|p| self.selected.starts_with(p) || ctx.as_ref().is_none_or(|c| git_lead(c, p) != Some(false)))
            .collect()
    }

    fn toggle_bookmark(&mut self, p: &Path) {
        if let Some(i) = self.bookmarks.iter().position(|b| b == p) {
            self.bookmarks.remove(i);
        } else {
            self.bookmarks.push(p.to_path_buf());
        }
        self.dirty = true;
    }

    /// Les lignes visibles de l'arbre : (dossier, profondeur), le haut compris.
    fn rows(&mut self) -> Vec<(PathBuf, usize)> {
        if let Some(r) = &self.rows {
            return r.clone();
        }
        let mut out = vec![(self.top.clone(), 0)];
        let mut stack: Vec<(PathBuf, usize)> = Vec::new();
        for k in self.kids(&self.top.clone()).into_iter().rev() {
            stack.push((k, 1));
        }
        while let Some((p, depth)) = stack.pop() {
            if self.expanded.contains(&p) {
                for k in self.kids(&p).into_iter().rev() {
                    stack.push((k, depth + 1));
                }
            }
            out.push((p, depth));
            if out.len() > 20_000 {
                break;
            }
        }
        self.rows = Some(out.clone());
        out
    }

    pub fn show(&mut self, ctx: &egui::Context, frame: egui::Frame) -> Option<Outcome> {
        let mut outcome = None;
        if self.ctx.is_none() {
            if self.choosing {
                ctx.move_to_top(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("folderpick")));
            }
            self.ctx = Some(ctx.clone());
            self.rows = None;
        }
        // De nouveaux dépôts trouvés (ou écartés) : l'arbre se refait.
        let g = leads().generation.load(Ordering::Relaxed);
        if self.git_only && g != self.git_gen {
            self.git_gen = g;
            self.rows = None;
            // L'arbre a rétréci : le dossier choisi reste au milieu, tant qu'on n'a pas bougé.
            if !self.touched {
                self.reveal = true;
            }
        }
        if ctx.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO || i.pointer.any_pressed()) {
            self.touched = true;
        }
        // Ctrl-D : le dossier choisi en favori (ou retiré).
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::D)) {
            let p = self.selected.clone();
            self.toggle_bookmark(&p);
        }
        let rows = self.rows();
        let at = rows.iter().position(|(p, _)| *p == self.selected);
        // Clavier : ↑↓ et Entrée partout (le champ a le focus dès l'ouverture) ; → ← dans
        // l'arbre ; Tab complète le chemin ; une lettre tapée dans l'arbre revient au champ.
        let field_id = egui::Id::new("folderpick-path");
        let typing = ctx.memory(|m| m.has_focus(field_id));
        let (up, down, enter, shift_enter, tab) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.consume_key(Modifiers::SHIFT, Key::Enter),
                typing && i.consume_key(Modifiers::NONE, Key::Tab),
            )
        });
        let i = at.unwrap_or(0);
        if up && i > 0 {
            self.select(&rows[i - 1].0);
        }
        if down && i + 1 < rows.len() {
            self.select(&rows[i + 1].0);
        }
        if tab {
            self.complete();
            self.focus_field = true;
        }
        if enter || shift_enter {
            let p = if typing { expand(&self.typed) } else { self.selected.clone() };
            if p.is_dir() {
                outcome = Some(Outcome::Open(p, shift_enter));
            }
        }
        if !typing {
            let (right, left, text) = ctx.input_mut(|i| {
                let text: String = i.events.iter().filter_map(|e| if let egui::Event::Text(t) = e { Some(t.as_str()) } else { None }).collect();
                (i.consume_key(Modifiers::NONE, Key::ArrowRight), i.consume_key(Modifiers::NONE, Key::ArrowLeft), text)
            });
            if right {
                let sel = self.selected.clone();
                if self.expanded.insert(sel.clone()) {
                    self.rows = None;
                } else if let Some(first) = self.kids(&sel).first().cloned() {
                    self.select(&first);
                }
            }
            if left {
                let sel = self.selected.clone();
                if self.expanded.remove(&sel) {
                    self.rows = None;
                } else if let Some(parent) = sel.parent().map(Path::to_path_buf) {
                    if sel == self.top {
                        self.top = parent.clone();
                        self.expanded.insert(parent.clone());
                        self.rows = None;
                    }
                    self.select(&parent);
                }
            }
            if !text.is_empty() {
                self.typed.push_str(&text);
                self.focus_field = true;
            }
        }
        let rows = self.rows();
        let screen = ctx.content_rect();
        let width = (screen.width() - 60.0).clamp(420.0, 720.0);
        let height = (screen.height() * 0.62).clamp(260.0, 640.0);
        let resp = egui::Area::new(egui::Id::new("folderpick")).anchor(egui::Align2::CENTER_TOP, vec2(0.0, screen.height() * 0.12)).order(egui::Order::Foreground).show(ctx, |ui| {
            if self.choosing {
                widgets::capture_input(ui);
            }
            frame.inner_margin(14).show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                ui.label(RichText::new(if self.choosing { t("Choisir un dossier local") } else { t("Ouvrir un projet") }).font(widgets::medium(15.0)).color(theme::TEXT));
                // ~, /, le chemin.
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("~").monospace()).on_hover_text(t("Dossier personnel")).clicked() {
                        let h = home();
                        self.go(&h);
                        self.expanded.insert(h);
                        self.rows = None;
                        self.focus_field = true;
                    }
                    if ui.button(RichText::new("/").monospace()).on_hover_text(t("Racine du système")).clicked() {
                        self.top = PathBuf::from("/");
                        self.expanded.insert(self.top.clone());
                        self.rows = None;
                        self.select(&PathBuf::from("/"));
                        self.focus_field = true;
                    }
                    let edit = egui::TextEdit::singleline(&mut self.typed).id(field_id).font(egui::TextStyle::Monospace).hint_text(t("Chemin du dossier (~/…)")).desired_width(f32::INFINITY);
                    let r = ui.add(edit);
                    if std::mem::take(&mut self.focus_field) {
                        r.request_focus();
                        // Curseur à la fin, sans tout sélectionner : on continue le chemin.
                        let end = egui::text::CCursor::new(self.typed.chars().count());
                        if let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), field_id) {
                            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
                            st.store(ui.ctx(), field_id);
                        }
                    }
                    // Un chemin qui existe : montré dans l'arbre à mesure qu'on tape.
                    if r.changed() {
                        let p = expand(&self.typed);
                        let p = if p.is_dir() { Some(p) } else { p.parent().filter(|d| d.is_dir()).map(Path::to_path_buf) };
                        if let Some(p) = p {
                            let typed = self.typed.clone();
                            self.go(&p);
                            self.typed = typed;
                        }
                    }

                });
                ui.horizontal(|ui| {
                    if !self.choosing {
                        if crate::widgets::checkbox(ui, &mut self.git_only, t("Avec git seulement")).on_hover_text(t("Seulement les dossiers qui contiennent un dépôt git, à n'importe quelle profondeur")).changed() {
                            self.rows = None;
                            self.dirty = true;
                        }
                        ui.add_space(12.0);
                    }
                    let toggled = crate::widgets::checkbox(ui, &mut self.show_hidden, t("Dossiers cachés")).changed();
                    if toggled {
                        self.rows = None;
                    }
                    if toggled && !self.show_hidden && self.selected.ancestors().any(is_hidden) {
                        let visible = self.selected.ancestors().find(|a| !a.ancestors().any(is_hidden)).map(Path::to_path_buf);
                        if let Some(v) = visible {
                            self.select(&v);
                        }
                    }
                });
                // L'arbre.
                let row_h = 22.0;
                let sel_i = rows.iter().position(|(p, _)| *p == self.selected);
                let mut offset = std::mem::take(&mut self.reveal).then_some(sel_i).flatten().map(|i| (i as f32 * row_h - height / 2.0).max(0.0));
                // Au clavier : juste assez pour que la ligne choisie reste visible.
                if std::mem::take(&mut self.follow)
                    && offset.is_none()
                    && let Some(i) = sel_i
                    && !self.seen.is_empty()
                {
                    let n = self.seen.len().saturating_sub(1).max(1);
                    if i < self.seen.start + 1 {
                        offset = Some((i as f32 * row_h).max(0.0));
                    } else if i + 1 >= self.seen.end {
                        offset = Some(((i + 1).saturating_sub(n) as f32 * row_h).max(0.0));
                    }
                }
                let tree_w = width - 160.0;
                ui.horizontal_top(|ui| {
                // Raccourcis : ~, ~/Work, les dossiers des projets récents.
                ui.vertical(|ui| {
                    ui.set_width(150.0);
                    ui.label(RichText::new(t("Favoris")).size(11.0).color(theme::FAINT));
                    let mut remove = None;
                    for p in self.bookmarks.clone() {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| shown(&p));
                        let on = self.selected == p;
                        let r = ui.add(egui::Button::selectable(on, RichText::new(format!("★ {name}")).size(12.5)).min_size(vec2(150.0, 22.0))).on_hover_text(shown(&p));
                        // La croix au survol : retirer.
                        let x = egui::Rect::from_center_size(egui::pos2(r.rect.right() - 11.0, r.rect.center().y), vec2(16.0, 16.0));
                        let xr = ui.interact(x, r.id.with("unbookmark"), Sense::click());
                        if r.hovered() || xr.hovered() {
                            icons::paint(ui.painter(), Icon::Cross, x.shrink(3.0), if xr.hovered() { theme::TEXT } else { theme::DECOR });
                        }
                        if xr.on_hover_text(t("Retirer des favoris")).clicked() {
                            remove = Some(p.clone());
                        } else if r.clicked() {
                            self.go(&p);
                            self.expanded.insert(p.clone());
                            self.rows = None;
                            self.focus_field = true;
                        }
                        r.context_menu(|ui| {
                            crate::widgets::width(ui, 220.0);
                            if crate::widgets::Item::new(t("Retirer des favoris")).icon(Some(crate::icons::Icon::Cross)).show(ui).clicked() {
                                remove = Some(p.clone());
                                ui.close();
                            }
                        });
                    }
                    if let Some(p) = remove {
                        self.toggle_bookmark(&p);
                    }
                    let marked = self.bookmarks.contains(&self.selected);
                    if !marked && ui.add(egui::Button::new(RichText::new(t("☆ Ajouter le dossier choisi")).size(12.0).color(theme::MUTED)).frame(false)).on_hover_text(crate::i18n::shortcut("Ctrl-D")).clicked() {
                        let p = self.selected.clone();
                        self.toggle_bookmark(&p);
                    }
                    ui.add_space(8.0);
                    ui.label(RichText::new(t("Raccourcis")).size(11.0).color(theme::FAINT));
                    for p in self.places.clone() {
                        let name = if p == home() { "~".to_string() } else { p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string()) };
                        let on = self.selected == p;
                        let r = ui.add(egui::Button::selectable(on, RichText::new(name).size(12.5)).min_size(vec2(150.0, 22.0))).on_hover_text(shown(&p));
                        if r.clicked() {
                            self.go(&p);
                            self.expanded.insert(p.clone());
                            self.rows = None;
                            self.focus_field = true;
                        }
                    }
                });
                // L'arbre se pose de haut en bas (sinon la rangée qui le contient aligne ses
                // lignes côte à côte).
                ui.vertical(|ui| {
                ui.set_width(tree_w);
                egui::Frame::new().fill(theme::FIELD).corner_radius(6).inner_margin(4).show(ui, |ui| {
                    ui.set_width(tree_w - 8.0);
                    // Lignes jointives : le défilement se calcule en hauteurs de ligne exactes.
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let mut scroll = egui::ScrollArea::vertical().id_salt("folderpick-tree").max_height(height).auto_shrink([false, false]);
                    if let Some(o) = offset.map(|o| o.min((rows.len() as f32 * row_h - height).max(0.0))) {
                        scroll = scroll.vertical_scroll_offset(o);
                    }
                    scroll.show_rows(ui, row_h, rows.len(), |ui, range| {
                        self.seen = range.clone();
                        for i in range {
                            let (path, depth) = &rows[i];
                            self.row(ui, path, *depth, row_h, &mut outcome);
                        }
                    });
                });
                });
                });
                let help = if self.choosing { t("↑↓ : choisir  ·  → ← : dérouler, replier  ·  Entrée ou double-clic : valider  ·  Ctrl-D : favori") } else { t("↑↓ : choisir  ·  → ← : dérouler, replier  ·  Entrée ou double-clic : ouvrir  ·  Maj : nouvelle fenêtre  ·  Ctrl-D : favori") };
                ui.label(RichText::new(help).size(11.5).color(theme::FAINT));
                ui.add_space(4.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ok = self.selected.is_dir();
                    if ui.add_enabled_ui(ok, |ui| widgets::action_button(ui, if self.choosing { t("Choisir ce dossier") } else { t("Ouvrir") }, false)).inner.clicked() {
                        outcome = Some(Outcome::Open(self.selected.clone(), false));
                    }
                    if !self.choosing && ui.add_enabled_ui(ok, |ui| widgets::action_button(ui, t("Nouvelle fenêtre"), false)).inner.clicked() {
                        outcome = Some(Outcome::Open(self.selected.clone(), true));
                    }
                    if widgets::action_button(ui, t("Annuler"), false).clicked() {
                        outcome = Some(Outcome::Cancel);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(shown(&self.selected)).monospace().size(12.0).color(theme::MUTED)).truncate());
                    });
                });
            });
        });
        if outcome.is_none() && ctx.input(|i| i.pointer.any_pressed()) && !resp.response.contains_pointer() {
            outcome = Some(Outcome::Cancel);
        }
        outcome
    }

    fn select(&mut self, p: &Path) {
        self.touched = true;
        self.selected = p.to_path_buf();
        self.typed = shown(p);
        if !self.typed.ends_with('/') {
            self.typed.push('/');
        }
        self.follow = true;
    }

    fn row(&mut self, ui: &mut Ui, path: &Path, depth: usize, h: f32, outcome: &mut Option<Outcome>) {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
        let selected = *path == self.selected;
        let p = ui.painter().clone();
        if selected {
            p.rect_filled(r, 4.0, theme::mix(theme::FIELD, theme::ACCENT, 0.28));
        } else if resp.hovered() {
            p.rect_filled(r, 4.0, theme::mix(theme::FIELD, theme::TEXT, 0.06));
        }
        let x = r.left() + 6.0 + depth as f32 * 16.0;
        let open = self.expanded.contains(path);
        // Le triangle : dérouler ou replier.
        let arrow = egui::Rect::from_center_size(egui::pos2(x + 6.0, r.center().y), vec2(14.0, h));
        let arrow_resp = ui.interact(arrow, ui.id().with(("fp-arrow", path)), Sense::click());
        // Un chevron fin (pas un triangle plein), plus net au survol.
        let chevron_color = if arrow_resp.hovered() { theme::TEXT } else { theme::FAINT };
        icons::paint(&p, if open { Icon::ChevronDown } else { Icon::ChevronRight }, egui::Rect::from_center_size(arrow.center(), vec2(12.0, 12.0)), chevron_color);
        let icon = egui::Rect::from_min_size(egui::pos2(x + 16.0, r.center().y - 8.0), vec2(16.0, 16.0));
        icons::paint_color(&p, if open { Icon::IjFolderOpen } else { Icon::IjFolder }, icon);
        let name = if depth == 0 { shown(path) } else { path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string()) };
        // Avec git seulement : atténué tant que la recherche n'a pas conclu.
        let pending = self.git_only && depth > 0 && self.ctx.as_ref().is_some_and(|c| git_lead(c, path).is_none());
        let color = if is_hidden(path) || pending { theme::MUTED } else { theme::TEXT };
        let g = p.layout_no_wrap(name, egui::FontId::proportional(13.0), color);
        let text_x = icon.right() + 6.0;
        let gw = g.size().x;
        p.galley(egui::pos2(text_x, r.center().y - g.size().y / 2.0), g, color);
        if self.is_git(path) {
            p.text(egui::pos2(text_x + gw + 8.0, r.center().y), egui::Align2::LEFT_CENTER, "git", egui::FontId::proportional(11.0), theme::ACCENT_TEXT);
        }
        if arrow_resp.clicked() {
            if open {
                self.expanded.remove(path);
            } else {
                self.expanded.insert(path.to_path_buf());
            }
            self.rows = None;
        } else if resp.double_clicked() {
            *outcome = Some(Outcome::Open(path.to_path_buf(), ui.input(|i| i.modifiers.shift)));
        } else if resp.clicked() {
            self.select(path);
            ui.ctx().memory_mut(|m| m.surrender_focus(egui::Id::new("folderpick-path")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_reveals_hidden_folders_and_paths() {
        let dir = home().join(format!(".cache/tenet-folderpick-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["devs/.secondary/cream", "devs/visible"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let mut f = FolderPick::new(&dir.join("devs/.secondary/cream"), &[dir.join("devs/.secondary/cream")], Vec::new(), false);
        assert_eq!(f.top, home());
        assert_eq!(f.typed, format!("~/{}/", dir.join("devs/.secondary/cream").strip_prefix(home()).unwrap().display()));
        assert!(f.places.contains(&dir.join("devs/.secondary")));
        let rows: Vec<PathBuf> = f.rows().into_iter().map(|r| r.0).collect();
        // Les parents déroulés : .secondary (caché, en tête comme ls) puis visible.
        let i = rows.iter().position(|p| *p == dir.join("devs/.secondary")).unwrap();
        assert_eq!(rows[i + 1], dir.join("devs/.secondary/cream"));
        assert_eq!(rows[i + 2], dir.join("devs/visible"));
        // Masqués : .secondary disparaît.
        f.show_hidden = false;
        f.rows = None;
        let rows: Vec<PathBuf> = f.rows().into_iter().map(|r| r.0).collect();
        assert!(!rows.contains(&dir.join("devs/.secondary")));
        assert_eq!(expand("~/x"), home().join("x"));
        // Tab : « .se » → « .secondary/ », sélectionné dans l'arbre.
        f.show_hidden = true;
        f.typed = format!("{}/.se", shown(&dir.join("devs")).trim_end_matches('/'));
        f.complete();
        assert!(f.typed.ends_with("/devs/.secondary/"), "{}", f.typed);
        assert_eq!(f.selected, dir.join("devs/.secondary"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod git_tests {
    use super::*;

    /// Un dossier mène à git si un `.git` est dessous, à n'importe quelle profondeur ; une
    /// recherche vide écarte aussi les sous-dossiers parcourus.
    #[test]
    fn git_leads_through_intermediate_folders() {
        let dir = std::env::temp_dir().join(format!("tenet-gitleads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["a/b/c/repo/.git", "a/empty/x", "solo/.git", "none/y/z", "a/node_modules/m/.git"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let k = |p: &str| leads().known.lock().unwrap().get(&dir.join(p)).copied();
        scan_git(&dir.join("a"));
        assert_eq!(k("a"), Some(true));
        assert_eq!(k("a/b"), Some(true));
        assert_eq!(k("a/b/c/repo"), Some(true));
        scan_git(&dir.join("none"));
        assert_eq!(k("none"), Some(false));
        assert_eq!(k("none/y/z"), Some(false));
        scan_git(&dir.join("a/empty"));
        assert_eq!(k("a/empty"), Some(false));
        // node_modules n'est pas parcouru : son .git ne compte pas.
        scan_git(&dir.join("a/node_modules"));
        assert_eq!(k("a/node_modules"), Some(false));
        scan_git(&dir.join("solo"));
        assert_eq!(k("solo"), Some(true));
        // Profond sans dépôt (comme ~/.vscode) : écarté, pas montré « faute de savoir ».
        std::fs::create_dir_all(dir.join("deep/1/2/3/4/5/6/7/8/9")).unwrap();
        scan_git(&dir.join("deep"));
        assert_eq!(k("deep"), Some(false));
        // Ses sous-dossiers coupés par la limite ne sont pas notés : cherchés pour eux-mêmes.
        assert_eq!(k("deep/1"), None);
        std::fs::create_dir_all(dir.join("deep/1/2/3/4/5/6/7/8/.git")).unwrap();
        scan_git(&dir.join("deep/1/2/3"));
        assert_eq!(k("deep/1/2/3"), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
