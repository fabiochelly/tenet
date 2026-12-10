//! Refactorisations (Ctrl-Alt-V, Ctrl-Alt-C, Ctrl-Alt-M, Ctrl-Alt-Maj-N, Ctrl-F6, F6) : les
//! fenêtres (nom, choix de l'expression, signature, déplacement) et l'application des
//! remplacements, annulables par fichier. La logique est dans `tenet_core::refactor`.

use super::*;
use tenet_core::intentions::Intention;
use tenet_core::refactor as rf;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Variable,
    Constant,
    Method,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::Variable => "Extraire une variable…",
            Kind::Constant => "Extraire une constante…",
            Kind::Method => "Extraire une méthode…",
        }
    }
}

/// Une ligne de la fenêtre « Changer la signature ».
#[derive(Clone)]
struct Row {
    origin: Option<usize>,
    text: String,
    value: String,
}

pub(super) struct SigDialog {
    path: PathBuf,
    lang: Language,
    sig: rf::Signature,
    name: String,
    rows: Vec<Row>,
    fresh: bool,
}

pub(super) struct MoveDialog {
    class: rf::ClassMove,
    source: PathBuf,
    target: String,
    version: u64,
    fresh: bool,
}

/// Les remplacements d'un fichier, calculés en arrière-plan sur `original`.
pub(super) struct FileEdits {
    path: PathBuf,
    original: String,
    /// Version de l'onglet ouvert au moment du calcul.
    version: Option<u64>,
    edits: rf::Edits,
    calls: usize,
    skipped: usize,
}

type SigSlot = Arc<Mutex<Option<Vec<FileEdits>>>>;

pub(super) enum Dialog {
    /// Plusieurs expressions possibles autour du curseur : choisir.
    Pick { kind: Kind, items: Vec<rf::Candidate>, selected: usize, version: u64, at: egui::Pos2 },
    /// Le nom de ce qu'on extrait, et « remplacer les N occurrences ».
    Name { kind: Kind, range: Range<usize>, name: String, count: usize, all: bool, version: u64, fresh: bool },
    Signature(Box<SigDialog>),
    /// Recherche des appels dans le projet.
    Running { name: String, slot: SigSlot },
    Move(Box<MoveDialog>),
    /// Après un déplacement : les require/include du fichier d'origine, à vérifier.
    Includes { file: String, job: Job<Hit> },
}

pub(super) enum Done {
    Pick(Kind, Range<usize>, u64),
    Name(Kind, Range<usize>, String, bool, u64),
    Signature(Box<SigDialog>),
    Apply(String, Vec<FileEdits>),
    Move(Box<MoveDialog>),
    Open(PathBuf, usize),
}

/// Les refactorisations d'Alt-Entrée : des actions sans remplacement, qui lancent la commande.
pub(super) fn intentions(doc: &Document) -> Vec<Intention> {
    let Some(tree) = doc.tree() else { return Vec::new() };
    if !rf::supported(doc.language) {
        return Vec::new();
    }
    let src = doc.rope.to_string();
    let s = doc.primary();
    let sel = doc.rope.char_to_byte(s.start())..doc.rope.char_to_byte(s.end());
    rf::available(doc.language, tree.root_node(), src.as_bytes(), sel).into_iter().map(|title| Intention { title, edits: Vec::new(), caret: None }).collect()
}

/// La commande d'une action d'Alt-Entrée qui est une refactorisation.
pub(super) fn command_of(it: &Intention) -> Option<Cmd> {
    if !it.edits.is_empty() {
        return None;
    }
    [Cmd::ExtractVariable, Cmd::ExtractConstant, Cmd::ExtractMethod, Cmd::InlineVariable, Cmd::ChangeSignature, Cmd::MoveClass, Cmd::ImportClass].into_iter().find(|c| commands::entry(*c).fr == it.title)
}

/// Écrit un fichier en passant par un fichier temporaire (droits gardés).
fn write_file(path: &Path, text: &str) -> bool {
    let tmp = path.with_extension("tenet-tmp");
    let perms = std::fs::metadata(path).map(|m| m.permissions()).ok();
    let ok = std::fs::write(&tmp, text).is_ok() && perms.is_none_or(|p| std::fs::set_permissions(&tmp, p).is_ok()) && std::fs::rename(&tmp, path).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
    }
    ok
}

/// Même famille de langage (les appels d'une fonction PHP sont dans des fichiers PHP).
fn same_family(a: Language, b: Language) -> bool {
    let js = |l: Language| matches!(l, Language::JavaScript | Language::TypeScript | Language::Tsx);
    a == b || (js(a) && js(b))
}

impl App {
    /// Le document actif : langage, arbre, texte, sélection (octets), version.
    fn refactor_source(&mut self) -> Option<(Language, rf::Tree, String, Range<usize>, u64)> {
        let t = self.editor()?;
        let tree = t.doc.tree()?;
        let s = t.doc.primary();
        let sel = t.doc.rope.char_to_byte(s.start())..t.doc.rope.char_to_byte(s.end());
        Some((t.doc.language, tree, t.doc.rope.to_string(), sel, t.doc.version()))
    }

    fn refactor_apply(&mut self, it: Intention, version: u64) -> bool {
        match self.editor() {
            Some(t) if t.doc.version() == version => {
                t.doc.apply_intention(&it);
                t.view.reveal();
                t.view.focus();
                true
            }
            _ => {
                self.message = Some((t("Le fichier a changé entre-temps : recommencez").into(), true));
                false
            }
        }
    }

    /// Une commande du groupe Refactoriser.
    pub(super) fn refactor(&mut self, ctx: &egui::Context, cmd: Cmd) {
        let Some((lang, tree, src, sel, version)) = self.refactor_source() else { return };
        if !rf::supported(lang) {
            self.message = Some((t("Refactorisations : PHP, JavaScript, TypeScript et Python").into(), false));
            return;
        }
        let root = tree.root_node();
        let b = src.as_bytes();
        let fail = |app: &mut Self, why: &'static str| app.message = Some((t(why).into(), false));
        match cmd {
            Cmd::ExtractVariable => {
                let items = rf::expression_candidates(lang, root, b, sel);
                match items.len() {
                    0 => fail(self, "Aucune expression à extraire ici"),
                    1 => self.refactor_done(ctx, Done::Pick(Kind::Variable, items[0].range.clone(), version)),
                    _ => {
                        let at = self.editor().map_or(egui::Pos2::ZERO, |t| t.view.caret_screen);
                        self.overlay = Overlay::Refactor(Box::new(Dialog::Pick { kind: Kind::Variable, items, selected: 0, version, at }));
                    }
                }
            }
            Cmd::ExtractConstant => match rf::literal_at(lang, root, b, sel) {
                Some(lit) => self.refactor_done(ctx, Done::Pick(Kind::Constant, lit, version)),
                None => fail(self, "Placez le curseur sur un littéral (chaîne, nombre)"),
            },
            Cmd::ExtractMethod => {
                if sel.is_empty() {
                    return fail(self, "Sélectionnez les instructions à extraire");
                }
                let name = rf::suggest_method(lang, root, b, sel.clone());
                match rf::extract_method(lang, root, b, sel.clone(), &name) {
                    Ok(_) => self.overlay = Overlay::Refactor(Box::new(Dialog::Name { kind: Kind::Method, range: sel, name, count: 1, all: false, version, fresh: true })),
                    Err(e) => fail(self, e),
                }
            }
            Cmd::InlineVariable => match rf::inline_variable(lang, root, b, sel.start) {
                Ok(it) => {
                    let n = it.edits.len().saturating_sub(1);
                    if self.refactor_apply(it, version) {
                        self.message = Some((tr!("Variable intégrée ({} usage(s))", n), false));
                    }
                }
                Err(e) => fail(self, e),
            },
            Cmd::ChangeSignature => self.start_change_signature(lang, &tree, &src, sel.start),
            Cmd::MoveClass => {
                let Some(path) = self.editor().and_then(|t| t.doc.path.clone()) else { return };
                if lang != Language::Php {
                    return fail(self, "Déplacer une classe : PHP seulement");
                }
                let Some(class) = rf::class_to_move(lang, root, b, sel.start) else {
                    return fail(self, "Placez le curseur dans une classe");
                };
                let stem = path.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                if class.alone && stem == class.name.to_ascii_lowercase() {
                    return fail(self, "La classe est déjà seule dans son fichier");
                }
                let dir = path.parent().unwrap_or(&self.root);
                let target = dir.join(format!("{}.php", class.name));
                let target = target.strip_prefix(&self.root).unwrap_or(&target).display().to_string();
                self.overlay = Overlay::Refactor(Box::new(Dialog::Move(Box::new(MoveDialog { class, source: path, target, version, fresh: true }))));
            }
            _ => {}
        }
    }

    /// Ctrl-F6 : la déclaration sous le curseur (ou celle de la fonction appelée), puis la fenêtre.
    fn start_change_signature(&mut self, lang: Language, tree: &rf::Tree, src: &str, pos: usize) {
        let root = tree.root_node();
        let here = self.editor().and_then(|t| t.doc.path.clone()).unwrap_or_default();
        let mut found = None;
        if let Some(name) = rf::called_name_at(lang, root, src.as_bytes(), pos) {
            let decls: Vec<(PathBuf, usize)> = self.indexer.current().map(|i| i.lookup(&name).into_iter().filter(|s| matches!(s.kind, SymbolKind::Method | SymbolKind::Function)).map(|s| (self.root.join(&s.path), s.line)).collect()).unwrap_or_default();
            if decls.len() > 1 {
                self.message = Some((tr!("{} déclarations de « {} » : la première est modifiée", decls.len(), name), false));
            }
            if let Some((path, line)) = decls.into_iter().next() {
                let open = self.tabs.iter().find_map(|t| match t {
                    Tab::Editor(e) if e.doc.path.as_deref() == Some(&path) => Some(e.doc.rope.to_string()),
                    _ => None,
                });
                if let Some(text) = open.or_else(|| std::fs::read_to_string(&path).ok())
                    && let Some(tree) = rf::parse(Language::from_path(&path), &text)
                    && let Some(sig) = rf::signature_on_line(Language::from_path(&path), tree.root_node(), text.as_bytes(), line, &name)
                {
                    found = Some((path.clone(), Language::from_path(&path), sig));
                }
            }
        }
        if found.is_none() {
            found = rf::signature_at(lang, root, src.as_bytes(), pos).map(|s| (here, lang, s));
        }
        let Some((path, lang, sig)) = found else {
            self.message = Some((t("Placez le curseur dans une fonction ou sur un appel").into(), false));
            return;
        };
        let rows = sig.params.iter().enumerate().map(|(i, p)| Row { origin: Some(i), text: p.text.clone(), value: String::new() }).collect();
        let name = sig.name.clone();
        self.overlay = Overlay::Refactor(Box::new(Dialog::Signature(Box::new(SigDialog { path, lang, sig, name, rows, fresh: true }))));
    }

    /// La suite d'une fenêtre de refactorisation.
    pub(super) fn refactor_done(&mut self, ctx: &egui::Context, done: Done) {
        match done {
            Done::Open(path, line) => self.open(ctx, &path, Some((line, 0))),
            Done::Pick(kind, range, version) => {
                let Some((lang, tree, src, _, v)) = self.refactor_source() else { return };
                if v != version {
                    return;
                }
                let (root, b) = (tree.root_node(), src.as_bytes());
                let (name, count) = match kind {
                    Kind::Variable => (rf::suggest_variable(lang, root, b, range.clone()), rf::count_occurrences(lang, root, b, range.clone())),
                    Kind::Constant => (rf::suggest_constant(lang, root, b, range.clone()), rf::count_literals(lang, root, b, range.clone())),
                    Kind::Method => (rf::suggest_method(lang, root, b, range.clone()), 1),
                };
                self.overlay = Overlay::Refactor(Box::new(Dialog::Name { kind, range, name, count, all: false, version, fresh: true }));
            }
            Done::Name(kind, range, name, all, version) => {
                let Some((lang, tree, src, _, v)) = self.refactor_source() else { return };
                if v != version {
                    return;
                }
                let (root, b) = (tree.root_node(), src.as_bytes());
                let res = match kind {
                    Kind::Variable => rf::extract_variable(lang, root, b, range, &name, all),
                    Kind::Constant => rf::extract_constant(lang, root, b, range, &name, all),
                    Kind::Method => rf::extract_method(lang, root, b, range, &name),
                };
                match res {
                    Ok(it) => {
                        self.refactor_apply(it, version);
                    }
                    Err(e) => self.message = Some((t(e).into(), true)),
                }
            }
            Done::Signature(d) => self.run_change_signature(ctx, *d),
            Done::Apply(name, files) => self.apply_file_edits(&name, files),
            Done::Move(m) => self.move_class(ctx, *m),
        }
    }

    /// Calcule en arrière-plan les remplacements de la déclaration et de tous les appels.
    fn run_change_signature(&mut self, ctx: &egui::Context, d: SigDialog) {
        let params: Vec<rf::NewParam> = d.rows.iter().filter(|r| !r.text.trim().is_empty()).map(|r| rf::NewParam { origin: r.origin, text: r.text.clone(), value: r.value.clone() }).collect();
        if params.iter().any(|p| p.origin.is_none() && p.value.trim().is_empty() && !p.text.contains('=')) {
            self.message = Some((t("Un paramètre ajouté sans valeur par défaut demande une valeur pour les appels").into(), true));
            return;
        }
        let Some(index) = self.indexer.current() else {
            self.message = Some((t("Indexation en cours…").into(), false));
            return;
        };
        let mut files: Vec<PathBuf> = index.files.keys().map(|p| self.root.join(p)).filter(|p| same_family(Language::from_path(p), d.lang)).collect();
        if !files.contains(&d.path) {
            files.push(d.path.clone());
        }
        let open: HashMap<PathBuf, (String, u64)> = self
            .tabs
            .iter()
            .filter_map(|t| match t {
                Tab::Editor(e) => e.doc.path.clone().filter(|p| files.contains(p)).map(|p| (p, (e.doc.rope.to_string(), e.doc.version()))),
                _ => None,
            })
            .collect();
        let slot: SigSlot = Default::default();
        let (out, ctx2) = (slot.clone(), ctx.clone());
        let new_name = if d.name.trim().is_empty() { d.sig.name.clone() } else { d.name.trim().to_string() };
        let shown = new_name.clone();
        std::thread::spawn(move || {
            let needle = d.sig.name.to_ascii_lowercase();
            let mut result = Vec::new();
            for path in files {
                let (text, version) = match open.get(&path) {
                    Some((t, v)) => (t.clone(), Some(*v)),
                    None => match std::fs::read_to_string(&path) {
                        Ok(t) => (t, None),
                        Err(_) => continue,
                    },
                };
                let is_decl = path == d.path;
                if !is_decl && !text.to_ascii_lowercase().contains(&needle) {
                    continue;
                }
                let lang = Language::from_path(&path);
                let Some(tree) = rf::parse(lang, &text) else { continue };
                let (root, b) = (tree.root_node(), text.as_bytes());
                let (mut edits, calls, skipped) = rf::change_signature_calls(lang, root, b, &d.sig, &new_name, &params);
                if is_decl {
                    // La déclaration, relue dans ce texte (il a pu bouger depuis la fenêtre).
                    let line = text[..d.sig.name_range.start.min(text.len())].matches('\n').count();
                    let sig = rf::signature_on_line(lang, root, b, line, &d.sig.name).unwrap_or_else(|| d.sig.clone());
                    edits = merge_edits(b, rf::change_signature_declaration(lang, root, b, &sig, &new_name, &params), edits);
                }
                if !edits.is_empty() || skipped > 0 {
                    result.push(FileEdits { path, original: text, version, edits, calls, skipped });
                }
            }
            *out.lock().unwrap() = Some(result);
            ctx2.request_repaint();
        });
        self.overlay = Overlay::Refactor(Box::new(Dialog::Running { name: shown, slot }));
    }

    /// Applique des remplacements calculés : dans l'onglet ouvert (Ctrl-Z possible), sinon sur
    /// le disque (l'ancienne version reste dans l'historique local).
    fn apply_file_edits(&mut self, name: &str, files: Vec<FileEdits>) {
        let (mut calls, mut skipped, mut changed, mut stale) = (0, 0, 0, Vec::new());
        for fe in files {
            skipped += fe.skipped;
            if fe.edits.is_empty() {
                continue;
            }
            let it = Intention { title: "Changer la signature…", edits: fe.edits, caret: None };
            let tab = self.tabs.iter_mut().find_map(|t| match t {
                Tab::Editor(e) if e.doc.path.as_deref() == Some(&fe.path) => Some(e),
                _ => None,
            });
            let ok = match tab {
                Some(e) => {
                    let same = fe.version == Some(e.doc.version()) || (fe.version.is_none() && e.doc.rope == fe.original.as_str());
                    if same {
                        e.doc.apply_intention(&it);
                    }
                    same
                }
                None => {
                    let same = std::fs::read_to_string(&fe.path).is_ok_and(|t| t == fe.original);
                    let ok = same && write_file(&fe.path, &rf::apply(&fe.original, &it.edits));
                    if ok {
                        crate::history::record(&fe.path, fe.original.clone());
                        self.indexer.update_file(&self.root, &fe.path);
                    }
                    ok
                }
            };
            if ok {
                calls += fe.calls;
                changed += 1;
            } else {
                stale.push(fe.path.strip_prefix(&self.root).unwrap_or(&fe.path).display().to_string());
            }
        }
        let mut msg = tr!("Signature de « {} » changée : {} appel(s) dans {} fichier(s)", name, calls, changed);
        if skipped > 0 {
            msg.push_str(&tr!(" ; {} appel(s) laissé(s) tels quels (arguments dépliés)", skipped));
        }
        if !stale.is_empty() {
            msg.push_str(&tr!(" ; fichiers modifiés entre-temps, non changés : {}", stale.join(", ")));
        }
        self.message = Some((msg, !stale.is_empty()));
    }

    /// F6 : la classe dans le fichier cible (créé, ou complété), retirée de son fichier.
    fn move_class(&mut self, ctx: &egui::Context, m: MoveDialog) {
        let target = PathBuf::from(m.target.trim());
        let target = if target.is_absolute() { target } else { self.root.join(target) };
        if target == m.source || m.target.trim().is_empty() {
            self.message = Some((t("Choisissez un autre fichier").into(), true));
            return;
        }
        if self.editor().and_then(|t| t.doc.path.clone()) != Some(m.source.clone()) || self.editor().is_none_or(|t| t.doc.version() != m.version) {
            self.message = Some((t("Le fichier a changé entre-temps : recommencez").into(), true));
            return;
        }
        let open_target = self.tabs.iter_mut().find_map(|t| match t {
            Tab::Editor(e) if e.doc.path.as_deref() == Some(&target) => Some(e),
            _ => None,
        });
        let written = match open_target {
            Some(e) => {
                let old = e.doc.rope.to_string();
                let new = rf::append_class(&old, &m.class);
                let it = Intention { title: "Déplacer la classe dans son fichier…", edits: vec![(0..old.len(), new)], caret: None };
                e.doc.apply_intention(&it);
                true
            }
            None if target.exists() => match std::fs::read_to_string(&target) {
                Ok(old) => {
                    crate::history::record(&target, old.clone());
                    write_file(&target, &rf::append_class(&old, &m.class))
                }
                Err(_) => false,
            },
            None => target.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&target, rf::new_class_file(&m.class)).is_ok(),
        };
        if !written {
            self.message = Some((tr!("Impossible d'écrire {}", target.display()), true));
            return;
        }
        self.indexer.update_file(&self.root, &target);
        let it = Intention { title: "Déplacer la classe dans son fichier…", edits: vec![(m.class.range.clone(), String::new())], caret: None };
        self.refactor_apply(it, m.version);
        let rel = target.strip_prefix(&self.root).unwrap_or(&target).display().to_string();
        self.message = Some((tr!("Classe « {} » déplacée dans {} (le fichier d'origine reste à enregistrer)", m.class.name, rel), false));
        // Les require/include du fichier d'origine : signalés, pas corrigés.
        let file = m.source.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let job = search::grep(ctx, &self.root, &file, true, false, None, &self.settings, &self.excluded);
        self.overlay = Overlay::Refactor(Box::new(Dialog::Includes { file, job }));
    }
}

/// Réunit les remplacements de la déclaration et ceux des appels du même fichier : un
/// paramètre renommé dans un appel récursif est renommé dans le nouveau texte de l'appel.
fn merge_edits(src: &[u8], decl: rf::Edits, calls: rf::Edits) -> rf::Edits {
    let mut out: rf::Edits = Vec::new();
    let mut decl_left = decl;
    for (r, mut text) in calls {
        let inner: Vec<(Range<usize>, String)> = decl_left.iter().filter(|(d, _)| d.start >= r.start && d.end <= r.end).cloned().collect();
        decl_left.retain(|(d, _)| !(d.start >= r.start && d.end <= r.end));
        for (d, new) in inner {
            let old = String::from_utf8_lossy(&src[d]).into_owned();
            let re = regex::Regex::new(&format!(r"{}\b", regex::escape(&old))).expect("motif échappé");
            text = re.replace_all(&text, regex::NoExpand(&new)).into_owned();
        }
        out.push((r, text));
    }
    // Les autres chevauchements (rares) : la déclaration l'emporte.
    out.retain(|(r, _)| !decl_left.iter().any(|(d, _)| d.start < r.end && r.start < d.end));
    out.extend(decl_left);
    out.sort_by_key(|e| e.0.start);
    out
}

// ------------------------------------------------------------------ fenêtres

fn centered(ctx: &egui::Context, id: &str, width: f32, add: impl FnOnce(&mut Ui)) -> egui::Response {
    let screen = ctx.content_rect();
    let width = width.min(screen.width() - 40.0);
    egui::Area::new(egui::Id::unique(id))
        .fixed_pos(pos2(screen.center().x - width / 2.0, screen.top() + 64.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            overlay_frame().show(ui, |ui| {
                ui.set_width(width);
                add(ui);
            });
        })
        .response
}

/// Un champ sur une ligne ; au premier affichage, focus et texte sélectionné (sans le `$`).
fn name_field(ui: &mut Ui, id: &str, value: &mut String, fresh: &mut bool, hint: &str) -> egui::Response {
    let id = egui::Id::unique(id);
    let out = egui::TextEdit::singleline(value).id(id).hint_text(hint).desired_width(f32::INFINITY).font(FontId::monospace(15.0)).show(ui);
    if std::mem::take(fresh) {
        let mut state = out.state.clone();
        let from = usize::from(value.starts_with('$'));
        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(from), egui::text::CCursor::new(value.chars().count()))));
        state.store(ui.ctx(), id);
        out.response.request_focus();
    }
    out.response.response.clone()
}

/// Dessine la fenêtre ; renvoie la suite quand l'utilisateur valide.
pub(super) fn show(ctx: &egui::Context, root: &Path, dialog: &mut Dialog) -> Option<Done> {
    match dialog {
        Dialog::Pick { kind, items, selected, version, at } => {
            let n = items.len();
            let (up, down, enter) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowUp), i.consume_key(Modifiers::NONE, Key::ArrowDown), i.consume_key(Modifiers::NONE, Key::Enter)));
            if down {
                *selected = (*selected + 1) % n;
            }
            if up {
                *selected = (*selected + n - 1) % n;
            }
            let mut clicked = None;
            let screen = ctx.content_rect();
            let pos = pos2(at.x.min(screen.right() - 520.0).max(screen.left() + 4.0), at.y + 2.0);
            egui::Area::new(egui::Id::unique("refactor-pick")).fixed_pos(pos).order(egui::Order::Foreground).show(ctx, |ui| {
                overlay_frame().inner_margin(4).show(ui, |ui| {
                    ui.set_min_width(300.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    ui.label(RichText::new(t("Expression à extraire")).size(11.5).color(theme::MUTED));
                    for (i, c) in items.iter().enumerate() {
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(300.0), 24.0), Sense::click());
                        if resp.hovered() && ui.input(|inp| inp.pointer.delta() != egui::Vec2::ZERO) {
                            *selected = i;
                        }
                        if i == *selected {
                            ui.painter().rect_filled(r, 6.0, theme::PAIR_FILL);
                        }
                        ui.painter().text(pos2(r.left() + 10.0, r.center().y), egui::Align2::LEFT_CENTER, &c.label, FontId::monospace(13.0), theme::TEXT);
                        if resp.clicked() {
                            clicked = Some(i);
                        }
                    }
                });
            });
            clicked.or(enter.then_some(*selected)).and_then(|i| items.get(i)).map(|c| Done::Pick(*kind, c.range.clone(), *version))
        }
        Dialog::Name { kind, range, name, count, all, version, fresh } => {
            let (enter, toggle) = ctx.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::Enter), i.consume_key(Modifiers::ALT, Key::A)));
            if toggle && *count > 1 {
                *all = !*all;
            }
            centered(ctx, "refactor-name", 480.0, |ui| {
                ui.label(RichText::new(t(kind.title())).size(12.0).color(theme::MUTED));
                name_field(ui, "refactor-name-field", name, fresh, t("Nom"));
                if *count > 1 {
                    ui.add_space(4.0);
                    ui.checkbox(all, tr!("Remplacer les {} occurrences (Alt-A)", count));
                }
                ui.label(RichText::new(t("Entrée : extraire — Échap : annuler")).size(11.5).color(theme::FAINT));
            });
            enter.then(|| Done::Name(*kind, range.clone(), name.clone(), *all, *version))
        }
        Dialog::Signature(d) => signature_ui(ctx, d),
        Dialog::Running { name, slot } => {
            if let Some(files) = slot.lock().unwrap().take() {
                return Some(Done::Apply(name.clone(), files));
            }
            centered(ctx, "refactor-running", 420.0, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(tr!("Recherche des appels de « {} » dans le projet…", name));
                });
            });
            None
        }
        Dialog::Move(m) => {
            let enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            centered(ctx, "refactor-move", 560.0, |ui| {
                ui.label(RichText::new(tr!("Déplacer la classe « {} » vers le fichier", m.class.name)).size(12.0).color(theme::MUTED));
                name_field(ui, "refactor-move-field", &mut m.target, &mut m.fresh, t("Chemin dans le projet"));
                let exists = root.join(m.target.trim()).exists();
                let hint = if exists { t("Le fichier existe : la classe sera ajoutée à la fin") } else { t("Nouveau fichier") };
                ui.label(RichText::new(hint).size(11.5).color(theme::FAINT));
                ui.label(RichText::new(t("Entrée : déplacer — Échap : annuler")).size(11.5).color(theme::FAINT));
            });
            if enter {
                let taken = std::mem::replace(m, Box::new(MoveDialog { class: m.class.clone(), source: m.source.clone(), target: String::new(), version: m.version, fresh: false }));
                return Some(Done::Move(taken));
            }
            None
        }
        Dialog::Includes { file, job } => {
            let (items, done) = {
                let s = job.shared.lock().unwrap();
                let items: Vec<Hit> = s
                    .items
                    .iter()
                    .filter(|h| {
                        let l = h.text.to_ascii_lowercase();
                        l.contains("require") || l.contains("include")
                    })
                    .cloned()
                    .collect();
                (items, s.done)
            };
            let mut open = None;
            centered(ctx, "refactor-includes", 640.0, |ui| {
                if !done {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(tr!("Recherche des require/include de « {} »…", file));
                    });
                } else if items.is_empty() {
                    ui.label(tr!("Aucun require/include de « {} » : rien à vérifier", file));
                } else {
                    ui.label(RichText::new(tr!("{} require/include de « {} » à vérifier (non modifiés) :", items.len(), file)).color(theme::WARNING));
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        for h in &items {
                            let label = format!("{}:{}  {}", h.path.display(), h.line + 1, h.text.trim());
                            if ui.add(egui::Label::new(RichText::new(label).monospace().size(12.5)).sense(Sense::click())).clicked() {
                                open = Some(Done::Open(root.join(&h.path), h.line));
                            }
                        }
                    });
                }
                ui.label(RichText::new(t("Échap : fermer")).size(11.5).color(theme::FAINT));
            });
            open
        }
    }
}

fn signature_ui(ctx: &egui::Context, d: &mut SigDialog) -> Option<Done> {
    let enter = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
    let mut go = enter;
    let mut action: Option<(usize, i32)> = None; // (ligne, -1 monter / 1 descendre / 0 retirer)
    let mut add = false;
    centered(ctx, "refactor-signature", 640.0, |ui| {
        ui.label(RichText::new(tr!("Changer la signature de « {} »", d.sig.name)).size(12.0).color(theme::MUTED));
        ui.horizontal(|ui| {
            ui.label(t("Nom"));
            let resp = ui.add(egui::TextEdit::singleline(&mut d.name).desired_width(f32::INFINITY).font(FontId::monospace(14.0)));
            if std::mem::take(&mut d.fresh) {
                resp.request_focus();
            }
        });
        ui.add_space(6.0);
        ui.label(RichText::new(t("Paramètres (déclaration ; valeur passée aux appels existants pour un paramètre ajouté)")).size(11.5).color(theme::FAINT));
        let n = d.rows.len();
        for (i, row) in d.rows.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let w = if row.origin.is_none() { 330.0 } else { 500.0 };
                ui.add(egui::TextEdit::singleline(&mut row.text).desired_width(w).font(FontId::monospace(13.5)));
                if row.origin.is_none() {
                    ui.add(egui::TextEdit::singleline(&mut row.value).hint_text(t("valeur aux appels")).desired_width(160.0).font(FontId::monospace(13.5)));
                }
                if ui.add_enabled(i > 0, egui::Button::new("↑").small()).clicked() {
                    action = Some((i, -1));
                }
                if ui.add_enabled(i + 1 < n, egui::Button::new("↓").small()).clicked() {
                    action = Some((i, 1));
                }
                if ui.button("✕").on_hover_text(t("Retirer")).clicked() {
                    action = Some((i, 0));
                }
            });
        }
        if ui.button(t("+ Ajouter un paramètre")).clicked() {
            add = true;
        }
        ui.add_space(6.0);
        let preview = format!("{}({})", if d.name.trim().is_empty() { &d.sig.name } else { d.name.trim() }, d.rows.iter().map(|r| r.text.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", "));
        ui.label(RichText::new(preview).monospace().color(theme::ACCENT_TEXT));
        ui.horizontal(|ui| {
            if ui.button(t("Refactoriser")).clicked() {
                go = true;
            }
            ui.label(RichText::new(t("Ctrl-Entrée : appliquer à la déclaration et aux appels du projet — Échap : annuler")).size(11.5).color(theme::FAINT));
        });
    });
    match action {
        Some((i, 0)) => {
            d.rows.remove(i);
        }
        Some((i, dir)) => {
            let j = (i as i32 + dir) as usize;
            d.rows.swap(i, j);
        }
        None => {}
    }
    if add {
        let text = if d.lang == Language::Php { "$param".to_string() } else { "param".to_string() };
        d.rows.push(Row { origin: None, text, value: String::new() });
    }
    if go {
        let taken = SigDialog { path: d.path.clone(), lang: d.lang, sig: d.sig.clone(), name: d.name.clone(), rows: d.rows.clone(), fresh: false };
        return Some(Done::Signature(Box::new(taken)));
    }
    None
}
